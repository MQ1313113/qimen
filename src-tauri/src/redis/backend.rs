//! Redis 的三种接入方式：单机、哨兵、集群。
//!
//! [`Backend`] 实现了 redis 库的 `ConnectionLike`，所以上层所有 `cmd(..).query_async(conn)` 的写法不用改：
//! - **单机**：一条 `ConnectionManager`（断线自动重连）。
//! - **哨兵**：向哨兵问出当前主节点再连过去；收到 READONLY（主节点已被降级）或连接断开时重新问哨兵、切到新主节点。
//! - **集群**：按键算槽位、找到负责的主节点；跟随 MOVED / ASK 重定向（和 `redis-cli -c` 一样）。
//!   没有键的命令发给第一个主节点；`DBSIZE` / `KEYS` / `FLUSHDB` / `FLUSHALL` 对所有主节点执行并合并结果。
//!
//! `SELECT` 不直接发给服务器，而是**带着新的库号重开连接**：`ConnectionManager` 自动重连后会回到建连时的库，
//! 如果只发 SELECT，一次断线重连就会悄悄回到原来的库，之后的读写全落在错的库里。
//!
//! 经 SSH 隧道时，每个要连的节点（哨兵、主节点、集群各节点）都各开一个本地转发端口。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use redis::aio::{ConnectionLike, ConnectionManager, MultiplexedConnection};
use redis::{cmd, Arg, Cmd, ConnectionAddr, ErrorKind, IntoConnectionInfo, Pipeline, RedisConnectionInfo, RedisError, RedisFuture, RedisResult, ServerErrorKind, Value};
use zeroize::Zeroizing;

use super::{redis_err, CONNECT_TIMEOUT};
use crate::error::{AppError, AppResult};
use crate::tunnel::TunnelLease;

/// 经 SSH 隧道把「远端主机:端口」映射成本地端口
pub type Forwarder = Arc<dyn Fn(String, u16) -> BoxFuture<'static, AppResult<TunnelLease>> + Send + Sync>;

/// 集群槽位总数
const SLOTS: u16 = 16384;
/// 最多跟随多少次重定向
const MAX_REDIRECTS: usize = 5;
/// 集群复合游标里，节点内游标占低 44 位（整体不超过 2^53，JS 的数字能精确表示）
const CURSOR_BITS: u32 = 44;
const CURSOR_MASK: u64 = (1 << CURSOR_BITS) - 1;

/// 服务器证书校验到什么程度
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TlsVerify {
    /// 证书链 + 主机名（默认）
    #[default]
    Full,
    /// 只校验证书链，不校验主机名（证书是给别的名字签的、或按 IP 连接时用）
    ChainOnly,
    /// 什么都不校验（只加密，防不了中间人）
    None,
}

/// 已经从文件读进来的证书材料（PEM）
#[derive(Clone, Default)]
pub struct TlsMaterial {
    pub verify: TlsVerify,
    /// 自己的 CA；填了就只信任它，不再用系统的根证书
    pub ca: Option<Vec<u8>>,
    /// 客户端证书和私钥（服务器要求双向认证时）
    pub client: Option<(Vec<u8>, Zeroizing<Vec<u8>>)>,
}

/// 怎么连一个节点：认证、TLS、是否走隧道
#[derive(Clone)]
pub struct Opener {
    pub username: String,
    pub password: Option<Zeroizing<String>>,
    /// `None` = 不用 TLS
    pub tls: Option<TlsMaterial>,
    pub forwarder: Option<Forwarder>,
}

impl Opener {
    fn client(&self, host: &str, port: u16, db: i64, with_auth: bool) -> AppResult<redis::Client> {
        let addr = match &self.tls {
            Some(t) => ConnectionAddr::TcpTls { host: host.to_string(), port, insecure: t.verify == TlsVerify::None, tls_params: None },
            None => ConnectionAddr::Tcp(host.to_string(), port),
        };
        let mut auth = RedisConnectionInfo::default().set_db(db);
        if with_auth {
            if !self.username.trim().is_empty() {
                auth = auth.set_username(self.username.trim());
            }
            if let Some(p) = self.password.as_deref() {
                auth = auth.set_password(p);
            }
        }
        let info = ConnectionAddr::into_connection_info(addr).map_err(redis_err)?.set_redis_settings(auth);
        let Some(t) = &self.tls else { return redis::Client::open(info).map_err(redis_err) };
        let mut client = if t.ca.is_some() || t.client.is_some() {
            let certs = redis::TlsCertificates {
                client_tls: t.client.as_ref().map(|(cert, key)| redis::ClientTlsConfig { client_cert: cert.clone(), client_key: key.to_vec() }),
                root_cert: t.ca.clone(),
            };
            redis::Client::build_with_tls(info, certs).map_err(|e| AppError::Invalid(format!("证书文件无法使用：{e}")))?
        } else {
            redis::Client::open(info).map_err(redis_err)?
        };
        // 经 SSH 隧道时实际连的是 127.0.0.1 的转发端口，证书里的主机名一定对不上：只校验证书链。
        // （redis 库不能把「连接地址」和「校验用的名字」分开指定）
        let skip_hostname = t.verify == TlsVerify::ChainOnly || (t.verify == TlsVerify::Full && self.forwarder.is_some());
        if skip_hostname {
            let info = client.get_connection_info().clone();
            let mut addr = info.addr().clone();
            addr.set_danger_accept_invalid_hostnames(true);
            client = redis::Client::open(info.set_addr(addr)).map_err(redis_err)?;
        }
        Ok(client)
    }

    /// 实际要连的地址（走隧道时是本地转发端口）
    async fn endpoint(&self, host: &str, port: u16) -> AppResult<(String, u16, Option<TunnelLease>)> {
        match &self.forwarder {
            Some(f) => {
                let lease = f(host.to_string(), port).await?;
                Ok(("127.0.0.1".to_string(), lease.local_port, Some(lease)))
            }
            None => Ok((host.to_string(), port, None)),
        }
    }

    async fn manager(&self, host: &str, port: u16, db: i64) -> AppResult<(ConnectionManager, Option<TunnelLease>)> {
        self.manager_with(host, port, db, false).await
    }

    /// `fail_fast`：断线后只快速重试一次就报错。哨兵和集群用它——节点挂了要尽快知道，
    /// 好去问「现在该连谁」，而不是对着一个已经不在的节点反复重连好几秒
    async fn manager_with(&self, host: &str, port: u16, db: i64, fail_fast: bool) -> AppResult<(ConnectionManager, Option<TunnelLease>)> {
        let (h, p, lease) = self.endpoint(host, port).await?;
        let client = self.client(&h, p, db, true)?;
        // 响应超时要自己设：redis 库的默认值只有 0.5 秒，稍大的键、慢一点的网络（VPN、跳板机）、
        // KEYS / FLUSHDB 这类命令都会被它掐掉——写命令多半其实已经在服务器上执行了，界面却报失败。
        // 用和上层同一个上限（`CMD_TIMEOUT`）
        let mut config = redis::aio::ConnectionManagerConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(10)))
            .set_response_timeout(Some(super::CMD_TIMEOUT));
        if fail_fast {
            config = config.set_number_of_retries(1).set_connection_timeout(Some(Duration::from_secs(3)));
        }
        let conn = tokio::time::timeout(CONNECT_TIMEOUT, ConnectionManager::new_with_config(client, config))
            .await
            .map_err(|_| {
                // 没开 TLS 的端口收到 TLS 握手不会回应，只会一直等：超时是这种情况下唯一的表现
                let hint = if self.tls.is_some() { "。已勾选「使用 TLS 连接」：如果这个端口没有启用 TLS，也会表现为超时" } else { "" };
                AppError::Timeout(format!("连接 Redis {host}:{port} 超时{hint}"))
            })?
            .map_err(redis_err)?;
        Ok((conn, lease))
    }

    /// 订阅专用的连接（进入订阅状态后不能执行普通命令，所以单独开一条）
    pub async fn pubsub(&self, host: &str, port: u16) -> AppResult<(redis::aio::PubSub, Option<TunnelLease>)> {
        let (h, p, lease) = self.endpoint(host, port).await?;
        let client = self.client(&h, p, 0, true)?;
        let ps = tokio::time::timeout(Duration::from_secs(15), client.get_async_pubsub())
            .await
            .map_err(|_| AppError::Timeout(format!("连接 Redis {host}:{port} 超时")))?
            .map_err(redis_err)?;
        Ok((ps, lease))
    }

    /// 连哨兵用的一次性连接。哨兵可能没设密码：先不带密码连，被要求认证时再带上
    async fn sentinel(&self, host: &str, port: u16) -> AppResult<(MultiplexedConnection, Option<TunnelLease>)> {
        let (h, p, lease) = self.endpoint(host, port).await?;
        let open = |with_auth: bool| {
            let client = self.client(&h, p, 0, with_auth);
            async move {
                let mut c = tokio::time::timeout(Duration::from_secs(5), client?.get_multiplexed_async_connection())
                    .await
                    .map_err(|_| AppError::Timeout(format!("连接哨兵 {host}:{port} 超时")))?
                    .map_err(redis_err)?;
                // 没认证时连接能建立，但第一条命令会报 NOAUTH：在这里就试出来
                cmd("PING").query_async::<Value>(&mut c).await.map_err(redis_err)?;
                Ok::<_, AppError>(c)
            }
        };
        let conn = match open(false).await {
            Ok(c) => c,
            Err(AppError::AuthFailed(_)) if self.password.is_some() => {
                // 哨兵一般没有 ACL 用户：只带密码
                let pw_only = Opener { username: String::new(), ..self.clone() };
                let client = pw_only.client(&h, p, 0, true)?;
                tokio::time::timeout(Duration::from_secs(5), client.get_multiplexed_async_connection())
                    .await
                    .map_err(|_| AppError::Timeout(format!("连接哨兵 {host}:{port} 超时")))?
                    .map_err(redis_err)?
            }
            Err(e) => return Err(e),
        };
        Ok((conn, lease))
    }
}

/// 把我们自己的错误包进 redis 库的错误类型（`redis_err` 里再原样取出来）
fn to_redis(e: AppError) -> RedisError {
    RedisError::from((ErrorKind::Client, "qimen", e.to_string()))
}

/// redis 库在这一层把服务器返回的错误（MOVED / ASK / READONLY …）当成普通返回值 `Value::ServerError` 交上来，
/// 到 `query_async` 才转成 `Err`。我们要在这一层就按错误种类做重定向和切换，所以先还原成 `Err`。
/// 只看最外层：数组里夹着的错误（如 EXEC 的结果）保持原样。
fn lift(r: RedisResult<Value>) -> RedisResult<Value> {
    match r {
        Ok(Value::ServerError(e)) => Err(e.into()),
        other => other,
    }
}

/// 命令的各个参数（第 0 个是命令名）
fn cmd_args(c: &Cmd) -> Vec<&[u8]> {
    c.args_iter().filter_map(|a| if let Arg::Simple(d) = a { Some(d) } else { None }).collect()
}

fn upper(b: &[u8]) -> String {
    String::from_utf8_lossy(b).to_ascii_uppercase()
}

/// `SELECT n` → Some(n)
fn select_target(args: &[&[u8]]) -> Option<i64> {
    if args.len() == 2 && upper(args[0]) == "SELECT" {
        return std::str::from_utf8(args[1]).ok()?.trim().parse().ok();
    }
    None
}

// ---------------- 单机 ----------------

pub struct Single {
    opener: Opener,
    host: String,
    port: u16,
    db: i64,
    conn: ConnectionManager,
    _lease: Option<TunnelLease>,
}

impl Single {
    async fn connect(opener: Opener, host: &str, port: u16, db: i64) -> AppResult<Self> {
        let (conn, lease) = opener.manager(host, port, db).await?;
        Ok(Self { opener, host: host.to_string(), port, db, conn, _lease: lease })
    }

    async fn select(&mut self, db: i64) -> AppResult<()> {
        if db != self.db {
            let (conn, lease) = self.opener.manager(&self.host, self.port, db).await?;
            self.conn = conn;
            self._lease = lease;
            self.db = db;
        }
        Ok(())
    }
}

// ---------------- 哨兵 ----------------

pub struct Sentinel {
    opener: Opener,
    /// 已知的哨兵地址；最近一次问成功的排在最前
    sentinels: Vec<(String, u16)>,
    master_name: String,
    master: (String, u16),
    db: i64,
    conn: ConnectionManager,
    _lease: Option<TunnelLease>,
}

/// 问一圈哨兵，得到当前主节点地址；顺带更新哨兵列表
async fn resolve_master(opener: &Opener, sentinels: &mut Vec<(String, u16)>, name: &str) -> AppResult<(String, u16)> {
    let mut last: Option<AppError> = None;
    for i in 0..sentinels.len() {
        let (h, p) = sentinels[i].clone();
        let (mut c, _lease) = match opener.sentinel(&h, p).await {
            Ok(x) => x,
            Err(e) => {
                last = Some(e);
                continue;
            }
        };
        let reply: RedisResult<Option<(String, u16)>> = cmd("SENTINEL").arg("get-master-addr-by-name").arg(name).query_async(&mut c).await;
        match reply {
            Ok(Some(addr)) => {
                // 记下它知道的其他哨兵：这一个挂了还能问别的
                if let Ok(others) = cmd("SENTINEL").arg("sentinels").arg(name).query_async::<Vec<HashMap<String, String>>>(&mut c).await {
                    for o in others {
                        if let (Some(ip), Some(port)) = (o.get("ip"), o.get("port").and_then(|x| x.parse::<u16>().ok()))
                            && !sentinels.iter().any(|s| s.0 == *ip && s.1 == port)
                        {
                            sentinels.push((ip.clone(), port));
                        }
                    }
                }
                sentinels.swap(0, i);
                return Ok(addr);
            }
            Ok(None) => {
                let known: Vec<String> = cmd("SENTINEL")
                    .arg("masters")
                    .query_async::<Vec<HashMap<String, String>>>(&mut c)
                    .await
                    .map(|ms| ms.into_iter().filter_map(|m| m.get("name").cloned()).collect())
                    .unwrap_or_default();
                let hint = if known.is_empty() { String::new() } else { format!("，它监控的是：{}", known.join("、")) };
                return Err(AppError::Invalid(format!("哨兵 {h}:{p} 不认识主节点名称「{name}」{hint}")));
            }
            Err(e) => {
                let text = e.to_string().to_ascii_lowercase();
                last = Some(if text.contains("unknown command") || text.contains("unknown subcommand") {
                    AppError::Invalid(format!("{h}:{p} 不是哨兵（它不认识 SENTINEL 命令）。哨兵模式下「主机」要填哨兵的地址，端口通常是 26379"))
                } else {
                    redis_err(e)
                });
            }
        }
    }
    Err(last.unwrap_or_else(|| AppError::Invalid("没有可用的哨兵地址".into())))
}

impl Sentinel {
    /// 连到当前主节点并确认它真的是主节点；故障切换刚发生时哨兵给的地址可能还没就绪，所以重试几次
    async fn open_master(opener: &Opener, sentinels: &mut Vec<(String, u16)>, name: &str, db: i64, attempts: usize) -> AppResult<((String, u16), ConnectionManager, Option<TunnelLease>)> {
        let mut last = AppError::Internal("未尝试连接".into());
        for i in 0..attempts.max(1) {
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(700)).await;
            }
            let addr = match resolve_master(opener, sentinels, name).await {
                Ok(a) => a,
                // 名称不对、地址不是哨兵：重试没有意义
                Err(e @ AppError::Invalid(_)) => return Err(e),
                Err(e) => {
                    last = e;
                    continue;
                }
            };
            match opener.manager_with(&addr.0, addr.1, db, true).await {
                Ok((mut conn, lease)) => {
                    // ROLE 是 2.8.12 加的；更老的服务器不认识就不查
                    let role: RedisResult<Value> = cmd("ROLE").query_async(&mut conn).await;
                    let is_master = match &role {
                        Ok(Value::Array(items)) => items.first().map(|v| super::as_str(v.clone())).is_none_or(|r| r == "master"),
                        _ => true,
                    };
                    if is_master {
                        return Ok((addr, conn, lease));
                    }
                    last = AppError::Redis(format!("哨兵给出的主节点 {}:{} 现在是从节点（故障切换还没完成）", addr.0, addr.1));
                }
                Err(e @ AppError::AuthFailed(_)) => return Err(e),
                Err(e) => last = AppError::Redis(format!("哨兵给出的主节点是 {}:{}，但连不上：{e}。如果这是内网地址，请经 SSH 隧道连接", addr.0, addr.1)),
            }
        }
        Err(last)
    }

    async fn connect(opener: Opener, host: &str, port: u16, name: &str, db: i64) -> AppResult<Self> {
        if name.trim().is_empty() {
            return Err(AppError::Invalid("哨兵模式要填主节点名称（哨兵配置里 sentinel monitor 后面的名字，常见的是 mymaster）".into()));
        }
        let mut sentinels = vec![(host.to_string(), port)];
        let (master, conn, lease) = Self::open_master(&opener, &mut sentinels, name.trim(), db, 3).await?;
        Ok(Self { opener, sentinels, master_name: name.trim().to_string(), master, db, conn, _lease: lease })
    }

    /// 重新问哨兵并切到当前主节点。`attempts`：等故障切换完成最多试几次
    async fn switch(&mut self, attempts: usize, force: bool) -> AppResult<()> {
        if !force {
            // 只问一次：地址没变就不动
            let addr = resolve_master(&self.opener, &mut self.sentinels, &self.master_name).await?;
            if addr == self.master {
                return Ok(());
            }
        }
        let (master, conn, lease) = Self::open_master(&self.opener, &mut self.sentinels, &self.master_name, self.db, attempts).await?;
        tracing::info!(from = %format!("{}:{}", self.master.0, self.master.1), to = %format!("{}:{}", master.0, master.1), "Redis 哨兵：切换到新的主节点");
        self.master = master;
        self.conn = conn;
        self._lease = lease;
        Ok(())
    }

    async fn select(&mut self, db: i64) -> AppResult<()> {
        if db != self.db {
            let (conn, lease) = self.opener.manager_with(&self.master.0, self.master.1, db, true).await?;
            self.conn = conn;
            self._lease = lease;
            self.db = db;
        }
        Ok(())
    }

    async fn request(&mut self, c: &Cmd) -> RedisResult<Value> {
        match lift(self.conn.req_packed_command(c).await) {
            // 这个节点已经被降级成从节点：命令没有执行，切到新主节点后重发是安全的
            Err(e) if e.kind() == ErrorKind::Server(ServerErrorKind::ReadOnly) => match self.switch(8, true).await {
                Ok(()) => self.conn.req_packed_command(c).await,
                Err(_) => Err(e),
            },
            // 不是服务器的回复（连接断了、重连失败、超时）：命令可能已经执行，不重发；只为后面的命令看一眼主节点是不是换了
            Err(e) if !matches!(e.kind(), ErrorKind::Server(_)) => {
                let _ = self.switch(1, false).await;
                Err(e)
            }
            other => other,
        }
    }
}

// ---------------- 集群 ----------------

struct Node {
    conn: ConnectionManager,
    _lease: Option<TunnelLease>,
}

pub struct Cluster {
    opener: Opener,
    seed: (String, u16),
    /// 已连上的节点，键是 `主机:端口`
    nodes: HashMap<String, Node>,
    /// (起始槽, 结束槽, 主节点地址)
    slots: Vec<(u16, u16, String)>,
    /// 全部主节点，按地址排序（扫描时按这个顺序逐个扫）
    masters: Vec<String>,
}

/// CRC16（XMODEM），Redis 集群算槽位用的那个
fn crc16(data: &[u8]) -> u16 {
    let mut crc: u16 = 0;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

/// 键 → 槽位。键里有 `{…}` 且花括号里不为空时，只用花括号里的部分算（hash tag）
pub fn key_slot(key: &[u8]) -> u16 {
    if let Some(open) = key.iter().position(|&b| b == b'{')
        && let Some(len) = key[open + 1..].iter().position(|&b| b == b'}')
        && len > 0
    {
        return crc16(&key[open + 1..open + 1 + len]) % SLOTS;
    }
    crc16(key) % SLOTS
}

#[derive(Debug, PartialEq)]
enum Route {
    /// 按这个键所在的槽位找节点
    Key(Vec<u8>),
    /// 没有键：发给第一个主节点
    First,
    /// 对所有主节点执行并合并结果
    All,
}

/// 这些命令没有键，或者说的是「这个节点」的事
const KEYLESS: &[&str] = &[
    "SCAN", "INFO", "CONFIG", "CLUSTER", "PING", "ECHO", "CLIENT", "SLOWLOG", "TIME", "ROLE", "COMMAND", "LATENCY", "DEBUG", "SCRIPT", "FUNCTION", "PUBLISH", "PUBSUB", "RANDOMKEY", "WAIT", "LASTSAVE", "SAVE",
    "BGSAVE", "BGREWRITEAOF", "MODULE", "ACL", "AUTH", "HELLO", "SELECT", "SWAPDB", "SHUTDOWN", "MONITOR", "READONLY", "READWRITE", "ASKING", "MULTI", "EXEC", "DISCARD", "UNWATCH", "QUIT", "RESET", "FAILOVER",
    "REPLICAOF", "SLAVEOF", "LOLWUT",
];

fn route(args: &[&[u8]]) -> Route {
    let Some(name) = args.first().map(|a| upper(a)) else { return Route::First };
    let key_at = |i: usize| args.get(i).map_or(Route::First, |k| Route::Key(k.to_vec()));
    match name.as_str() {
        "DBSIZE" | "KEYS" | "FLUSHDB" | "FLUSHALL" => Route::All,
        n if KEYLESS.contains(&n) => Route::First,
        // 这几个的键在第二个参数
        "MEMORY" if args.get(1).is_some_and(|a| upper(a) == "USAGE") => key_at(2),
        "MEMORY" => Route::First,
        "OBJECT" | "XINFO" | "BITOP" => key_at(2),
        // EVAL script numkeys key …
        "EVAL" | "EVALSHA" | "EVAL_RO" | "EVALSHA_RO" | "FCALL" | "FCALL_RO" => match args.get(2).and_then(|n| std::str::from_utf8(n).ok()).and_then(|n| n.parse::<usize>().ok()) {
            Some(n) if n > 0 => key_at(3),
            _ => Route::First,
        },
        "XREAD" | "XREADGROUP" => match args.iter().position(|a| upper(a) == "STREAMS") {
            Some(i) => key_at(i + 1),
            None => Route::First,
        },
        _ => key_at(1),
    }
}

fn split_addr(addr: &str) -> Option<(&str, u16)> {
    let (h, p) = addr.rsplit_once(':')?;
    Some((h, p.parse().ok()?))
}

/// 解析 `CLUSTER SLOTS`。节点没配置对外地址时 IP 可能是空的，这时用「问的那台」的主机名
fn parse_slots(v: Value, asked_host: &str) -> Vec<(u16, u16, String)> {
    let mut out = Vec::new();
    let Value::Array(ranges) = v else { return out };
    for r in ranges {
        let Value::Array(items) = r else { continue };
        let (Some(Value::Int(start)), Some(Value::Int(end)), Some(Value::Array(master))) = (items.first(), items.get(1), items.get(2)) else { continue };
        let host = match master.first() {
            Some(Value::BulkString(b)) if !b.is_empty() => String::from_utf8_lossy(b).into_owned(),
            Some(Value::SimpleString(s)) if !s.is_empty() => s.clone(),
            _ => asked_host.to_string(),
        };
        let Some(Value::Int(port)) = master.get(1) else { continue };
        if (0..i64::from(SLOTS)).contains(start) && (0..i64::from(SLOTS)).contains(end) && (1..=65535).contains(port) {
            out.push((*start as u16, *end as u16, format!("{host}:{port}")));
        }
    }
    out.sort();
    out
}

impl Cluster {
    async fn connect(opener: Opener, host: &str, port: u16) -> AppResult<Self> {
        let mut c = Self { opener, seed: (host.to_string(), port), nodes: HashMap::new(), slots: Vec::new(), masters: Vec::new() };
        c.refresh().await?;
        Ok(c)
    }

    async fn node(&mut self, addr: &str) -> AppResult<&mut ConnectionManager> {
        if !self.nodes.contains_key(addr) {
            let (h, p) = split_addr(addr).ok_or_else(|| AppError::Redis(format!("集群节点地址无效：{addr}")))?;
            let (conn, lease) = self.opener.manager_with(h, p, 0, true).await.map_err(|e| match e {
                e @ AppError::AuthFailed(_) => e,
                e => AppError::Redis(format!("连不上集群节点 {addr}：{e}。集群会把各节点自己登记的地址告诉客户端；如果那是内网地址，请经 SSH 隧道连接")),
            })?;
            self.nodes.insert(addr.to_string(), Node { conn, _lease: lease });
        }
        Ok(&mut self.nodes.get_mut(addr).expect("上面刚放进去").conn)
    }

    /// 重新读取槽位分布。先问已知的主节点，都不行再问最初填的那个地址
    async fn refresh(&mut self) -> AppResult<()> {
        let seed = format!("{}:{}", self.seed.0, self.seed.1);
        // 先问已经连着的节点：挂掉的节点要等连接超时才知道连不上，排到后面
        let mut candidates: Vec<String> = self.masters.iter().filter(|a| self.nodes.contains_key(*a)).cloned().collect();
        for a in self.masters.iter().chain(std::iter::once(&seed)) {
            if !candidates.contains(a) {
                candidates.push(a.clone());
            }
        }
        let mut last = AppError::Internal("没有可问的节点".into());
        for addr in candidates {
            let conn = match self.node(&addr).await {
                Ok(c) => c,
                Err(e) => {
                    last = e;
                    continue;
                }
            };
            match cmd("CLUSTER").arg("SLOTS").query_async::<Value>(conn).await {
                Ok(v) => {
                    let host = split_addr(&addr).map(|x| x.0.to_string()).unwrap_or_default();
                    let slots = parse_slots(v, &host);
                    if slots.is_empty() {
                        last = AppError::Redis(format!("集群节点 {addr} 没有返回任何槽位（集群可能还没初始化）"));
                        continue;
                    }
                    let mut masters: Vec<String> = slots.iter().map(|s| s.2.clone()).collect();
                    masters.sort();
                    masters.dedup();
                    // 不再是主节点的连接关掉（连同它的隧道端口）
                    self.nodes.retain(|a, _| masters.contains(a));
                    self.slots = slots;
                    self.masters = masters;
                    return Ok(());
                }
                Err(e) => {
                    let text = e.to_string().to_ascii_lowercase();
                    if text.contains("cluster support disabled") {
                        return Err(AppError::Invalid(format!("{addr} 没有开启集群模式，请把连接设置里的「模式」改成单机")));
                    }
                    self.nodes.remove(&addr);
                    last = redis_err(e);
                }
            }
        }
        Err(last)
    }

    fn master_for(&self, slot: u16) -> Option<String> {
        self.slots.iter().find(|s| s.0 <= slot && slot <= s.1).map(|s| s.2.clone())
    }

    fn first_master(&self) -> RedisResult<String> {
        self.masters.first().cloned().ok_or_else(|| to_redis(AppError::Redis("集群里没有可用的主节点".into())))
    }

    async fn on(&mut self, addr: &str, c: &Cmd) -> RedisResult<Value> {
        let conn = self.node(addr).await.map_err(to_redis)?;
        lift(conn.req_packed_command(c).await)
    }

    /// 按当前的槽位分布，这个槽位（没有键的命令传 None）该发给谁
    fn target(&self, slot: Option<u16>) -> RedisResult<String> {
        match slot.and_then(|s| self.master_for(s)) {
            Some(a) => Ok(a),
            None => self.first_master(),
        }
    }

    async fn request(&mut self, c: &Cmd) -> RedisResult<Value> {
        let args = cmd_args(c);
        let slot = match route(&args) {
            Route::All => return self.on_all(&upper(args[0]), c).await,
            Route::First => None,
            Route::Key(k) => Some(key_slot(&k)),
        };
        let mut addr = self.target(slot)?;
        let mut refreshed = false;
        for _ in 0..=MAX_REDIRECTS {
            // 连不上这个节点（多半是它挂了、从节点已被提升）：命令还没发出去，重读分布后换个节点发是安全的
            if let Err(e) = self.node(&addr).await {
                if !refreshed {
                    refreshed = true;
                    if self.refresh().await.is_ok() {
                        let next = self.target(slot)?;
                        if next != addr {
                            addr = next;
                            continue;
                        }
                    }
                }
                return Err(to_redis(e));
            }
            let err = match self.on(&addr, c).await {
                Ok(v) => return Ok(v),
                Err(e) => e,
            };
            let asking = err.kind() == ErrorKind::Server(ServerErrorKind::Ask);
            if let Some((target, _)) = err.redirect_node() {
                // 目标地址的主机可能是空的（`:6380`）：沿用当前节点的主机
                let target = match target.strip_prefix(':') {
                    Some(port) => format!("{}:{port}", split_addr(&addr).map(|x| x.0).unwrap_or("127.0.0.1")),
                    None => target.to_string(),
                };
                if asking {
                    // 槽位正在迁移：只这一次去目标节点，先发 ASKING
                    let conn = self.node(&target).await.map_err(to_redis)?;
                    cmd("ASKING").query_async::<Value>(conn).await?;
                    return lift(conn.req_packed_command(c).await);
                }
                // MOVED：命令没有执行。分布变了，重读一次；然后去它指的那个节点
                if !refreshed {
                    refreshed = true;
                    let _ = self.refresh().await;
                }
                addr = target;
                continue;
            }
            if !matches!(err.kind(), ErrorKind::Server(_)) {
                // 不是服务器的回复（连接断了、重连失败、超时）：这条命令可能已经执行，不重发。
                // 丢掉连接、重读分布，后面的命令会去新主节点
                self.nodes.remove(&addr);
                let _ = self.refresh().await;
            }
            return Err(err);
        }
        Err(to_redis(AppError::Redis(format!("集群重定向超过 {MAX_REDIRECTS} 次，槽位分布可能正在变化，请稍后再试"))))
    }

    /// 对所有主节点执行并合并：DBSIZE 求和，KEYS 拼接，FLUSH* 全部成功才算成功
    async fn on_all(&mut self, name: &str, c: &Cmd) -> RedisResult<Value> {
        let masters = self.masters.clone();
        let mut sum = 0i64;
        let mut keys = Vec::new();
        for addr in &masters {
            let v = self.on(addr, c).await.map_err(|e| {
                if e.kind() == ErrorKind::Client {
                    e
                } else {
                    to_redis(AppError::Redis(format!("节点 {addr}：{}", redis_err(e))))
                }
            })?;
            match v {
                Value::Int(n) => sum += n,
                Value::Array(items) => keys.extend(items),
                _ => {}
            }
        }
        Ok(match name {
            "DBSIZE" => Value::Int(sum),
            "KEYS" => Value::Array(keys),
            _ => Value::Okay,
        })
    }

    /// 逐个主节点扫描。游标 = 节点序号（高位）+ 该节点自己的游标（低 44 位）
    async fn scan(&mut self, cursor: u64, pattern: &str, count: u32) -> AppResult<(u64, Vec<String>)> {
        let idx = (cursor >> CURSOR_BITS) as usize;
        let Some(addr) = self.masters.get(idx).cloned() else { return Ok((0, Vec::new())) };
        let mut c = cmd("SCAN");
        c.arg(cursor & CURSOR_MASK).arg("MATCH").arg(pattern).arg("COUNT").arg(count);
        let (next, keys) = parse_scan(self.on(&addr, &c).await.map_err(redis_err)?)?;
        if next > CURSOR_MASK {
            return Err(AppError::Redis("这个节点的扫描游标超出了可表示的范围".into()));
        }
        let cursor = if next != 0 {
            ((idx as u64) << CURSOR_BITS) | next
        } else if idx + 1 < self.masters.len() {
            ((idx + 1) as u64) << CURSOR_BITS
        } else {
            0
        };
        Ok((cursor, keys))
    }
}

/// SCAN 的回复 → (下一个游标, 键)
fn parse_scan(v: Value) -> AppResult<(u64, Vec<String>)> {
    let Value::Array(items) = v else { return Err(AppError::Redis("SCAN 返回了意外的结果".into())) };
    let mut it = items.into_iter();
    let next = it.next().map(super::as_str).and_then(|s| s.parse().ok()).unwrap_or(0);
    // 键名交出去的是编号（`key_out`）：不是 UTF-8 文本的键名也能原样送回来
    let keys = match it.next() {
        Some(Value::Array(ks)) => ks
            .into_iter()
            .map(|k| match k {
                Value::BulkString(b) => super::key_out(&b),
                other => super::as_str(other),
            })
            .collect(),
        _ => Vec::new(),
    };
    Ok((next, keys))
}

// ---------------- 统一入口 ----------------

pub enum Backend {
    Single(Box<Single>),
    Sentinel(Box<Sentinel>),
    Cluster(Box<Cluster>),
}

/// 接入方式（来自连接设置）
#[derive(Debug, Clone, PartialEq)]
pub enum Mode {
    Standalone,
    Sentinel { master: String },
    Cluster,
}

impl Backend {
    pub async fn connect(opener: Opener, mode: &Mode, host: &str, port: u16, db: i64) -> AppResult<Self> {
        Ok(match mode {
            Mode::Standalone => Backend::Single(Box::new(Single::connect(opener, host, port, db).await?)),
            Mode::Sentinel { master } => Backend::Sentinel(Box::new(Sentinel::connect(opener, host, port, master, db).await?)),
            Mode::Cluster => Backend::Cluster(Box::new(Cluster::connect(opener, host, port).await?)),
        })
    }

    pub fn mode(&self) -> &'static str {
        match self {
            Backend::Single(_) => "standalone",
            Backend::Sentinel(_) => "sentinel",
            Backend::Cluster(_) => "cluster",
        }
    }

    /// 实际在读写的数据节点地址（哨兵：当前主节点；集群：全部主节点）
    pub fn data_nodes(&self) -> Vec<String> {
        match self {
            Backend::Single(s) => vec![format!("{}:{}", s.host, s.port)],
            Backend::Sentinel(s) => vec![format!("{}:{}", s.master.0, s.master.1)],
            Backend::Cluster(c) => c.masters.clone(),
        }
    }

    /// 订阅该连到哪里、怎么连：单机就是它自己；哨兵是当前主节点；集群是第一个主节点
    /// （集群里普通的 PUBLISH 会广播到所有节点，连哪个都收得到）
    pub fn pubsub_target(&self) -> AppResult<(Opener, String, u16)> {
        match self {
            Backend::Single(s) => Ok((s.opener.clone(), s.host.clone(), s.port)),
            Backend::Sentinel(s) => Ok((s.opener.clone(), s.master.0.clone(), s.master.1)),
            Backend::Cluster(c) => {
                let addr = c.masters.first().ok_or_else(|| AppError::Redis("集群里没有可用的主节点".into()))?;
                let (h, p) = split_addr(addr).ok_or_else(|| AppError::Redis(format!("集群节点地址无效：{addr}")))?;
                Ok((c.opener.clone(), h.to_string(), p))
            }
        }
    }

    /// 在每个数据节点上各执行一次（监控用）：单机 / 哨兵就是那一个节点，集群是每个主节点。
    /// 某个节点失败只影响它自己那一项
    pub async fn on_each_node(&mut self, c: &Cmd) -> Vec<(String, AppResult<Value>)> {
        if let Backend::Cluster(cl) = self {
            // 先看一眼分布：故障切换后节点名单可能已经变了
            let _ = cl.refresh().await;
            let mut out = Vec::with_capacity(cl.masters.len());
            for addr in cl.masters.clone() {
                let r = cl.on(&addr, c).await.map_err(redis_err);
                out.push((addr, r));
            }
            return out;
        }
        let node = self.data_nodes().into_iter().next().unwrap_or_default();
        let r = lift(self.request(c).await).map_err(redis_err);
        vec![(node, r)]
    }

    /// 一页 SCAN。集群会依次扫完每个主节点，游标里带着节点序号
    pub async fn scan(&mut self, cursor: u64, pattern: &str, count: u32) -> AppResult<(u64, Vec<String>)> {
        if let Backend::Cluster(c) = self {
            return c.scan(cursor, pattern, count).await;
        }
        let mut q = cmd("SCAN");
        q.arg(cursor).arg("MATCH").arg(pattern).arg("COUNT").arg(count);
        parse_scan(q.query_async::<Value>(self).await.map_err(redis_err)?)
    }

    /// 删除一组键：UNLINK（异步释放），老版本回退 DEL。集群里多键命令要求所有键在同一个槽位，所以逐个删
    pub async fn delete_keys(&mut self, keys: &[Vec<u8>]) -> AppResult<u64> {
        let per_command = if matches!(self, Backend::Cluster(_)) { 1 } else { 500 };
        let mut verb = "UNLINK";
        let mut n = 0u64;
        for chunk in keys.chunks(per_command) {
            loop {
                let mut q = cmd(verb);
                for k in chunk {
                    q.arg(k);
                }
                match q.query_async::<u64>(self).await {
                    Ok(x) => {
                        n += x;
                        break;
                    }
                    Err(e) if verb == "UNLINK" && e.to_string().to_lowercase().contains("unknown command") => verb = "DEL",
                    Err(e) => return Err(redis_err(e)),
                }
            }
        }
        Ok(n)
    }

    async fn request(&mut self, c: &Cmd) -> RedisResult<Value> {
        // SELECT：带着新库号重开连接（见文件头的说明）
        if let Some(db) = select_target(&cmd_args(c)) {
            if !(0..=i64::from(i32::MAX)).contains(&db) {
                return Err(to_redis(AppError::Invalid("数据库编号无效".into())));
            }
            return match self {
                Backend::Single(s) => s.select(db).await,
                Backend::Sentinel(s) => s.select(db).await,
                Backend::Cluster(_) if db == 0 => Ok(()),
                Backend::Cluster(_) => Err(AppError::Invalid("集群模式只有 db0，不能切换数据库".into())),
            }
            .map(|()| Value::Okay)
            .map_err(to_redis);
        }
        match self {
            Backend::Single(s) => s.conn.req_packed_command(c).await,
            Backend::Sentinel(s) => s.request(c).await,
            Backend::Cluster(cl) => cl.request(c).await,
        }
    }
}

impl ConnectionLike for Backend {
    fn req_packed_command<'a>(&'a mut self, cmd: &'a Cmd) -> RedisFuture<'a, Value> {
        Box::pin(self.request(cmd))
    }

    fn req_packed_commands<'a>(&'a mut self, pipeline: &'a Pipeline, offset: usize, count: usize) -> RedisFuture<'a, Vec<Value>> {
        Box::pin(async move {
            match self {
                Backend::Single(s) => s.conn.req_packed_commands(pipeline, offset, count).await,
                Backend::Sentinel(s) => s.conn.req_packed_commands(pipeline, offset, count).await,
                Backend::Cluster(cl) => {
                    // 集群里一批命令可能分属不同节点：逐条发。事务（MULTI / EXEC）跨不了节点，不支持
                    if offset != 0 {
                        return Err(to_redis(AppError::Invalid("集群模式不支持事务管道".into())));
                    }
                    let mut out = Vec::with_capacity(count);
                    for c in pipeline.cmd_iter().take(count) {
                        out.push(cl.request(c).await?);
                    }
                    Ok(out)
                }
            }
        })
    }

    fn get_db(&self) -> i64 {
        match self {
            Backend::Single(s) => s.db,
            Backend::Sentinel(s) => s.db,
            Backend::Cluster(_) => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_match_redis() {
        // 取自 Redis 文档和 `CLUSTER KEYSLOT` 的实际结果
        assert_eq!(crc16(b"123456789"), 0x31C3);
        assert_eq!(key_slot(b"foo"), 12182);
        assert_eq!(key_slot(b"bar"), 5061);
        assert_eq!(key_slot(b""), 0);
        // hash tag：只算花括号里的
        assert_eq!(key_slot(b"{user1000}.following"), key_slot(b"user1000"));
        assert_eq!(key_slot(b"{user1000}.followers"), key_slot(b"{user1000}.following"));
        // 空的花括号不算 tag，整个键参与计算；只认第一个 {
        assert_eq!(key_slot(b"foo{}{bar}"), crc16(b"foo{}{bar}") % SLOTS);
        assert_eq!(key_slot(b"foo{{bar}}zap"), key_slot(b"{bar"));
        assert_eq!(key_slot(b"foo{bar}{zap}"), key_slot(b"bar"));
        assert_eq!(key_slot("中文键".as_bytes()), crc16("中文键".as_bytes()) % SLOTS);
    }

    fn r(parts: &[&str]) -> Route {
        let v: Vec<&[u8]> = parts.iter().map(|p| p.as_bytes()).collect();
        route(&v)
    }
    fn key(k: &str) -> Route {
        Route::Key(k.as_bytes().to_vec())
    }

    #[test]
    fn routes_commands() {
        assert_eq!(r(&["GET", "a"]), key("a"));
        assert_eq!(r(&["hset", "h", "f", "v"]), key("h"));
        assert_eq!(r(&["TYPE", "k"]), key("k"));
        // 键不在第一个参数的
        assert_eq!(r(&["MEMORY", "USAGE", "k"]), key("k"));
        assert_eq!(r(&["memory", "usage", "k", "SAMPLES", "0"]), key("k"));
        assert_eq!(r(&["MEMORY", "STATS"]), Route::First);
        assert_eq!(r(&["OBJECT", "ENCODING", "k"]), key("k"));
        assert_eq!(r(&["XINFO", "STREAM", "s"]), key("s"));
        assert_eq!(r(&["EVAL", "return 1", "1", "k", "arg"]), key("k"));
        assert_eq!(r(&["EVAL", "return 1", "0"]), Route::First);
        assert_eq!(r(&["XREAD", "COUNT", "2", "STREAMS", "s", "0"]), key("s"));
        // 没有键的
        for c in [&["PING"][..], &["INFO", "server"], &["SCAN", "0", "MATCH", "*"], &["CONFIG", "GET", "maxmemory"], &["CLUSTER", "NODES"], &["SELECT", "0"]] {
            assert_eq!(r(c), Route::First, "{c:?}");
        }
        // 对所有节点的
        for c in [&["DBSIZE"][..], &["keys", "*"], &["FLUSHDB"], &["flushall", "ASYNC"]] {
            assert_eq!(r(c), Route::All, "{c:?}");
        }
        assert_eq!(r(&[]), Route::First);
        assert_eq!(r(&["GET"]), Route::First);
    }

    #[test]
    fn parses_cluster_slots() {
        let node = |ip: Value, port: i64| Value::Array(vec![ip, Value::Int(port), Value::BulkString(b"id".to_vec())]);
        let ip = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let v = Value::Array(vec![
            Value::Array(vec![Value::Int(5461), Value::Int(10922), node(ip("10.0.0.2"), 7001), node(ip("10.0.0.5"), 7004)]),
            Value::Array(vec![Value::Int(0), Value::Int(5460), node(ip("10.0.0.1"), 7000)]),
            // IP 为空 / 为 nil：用问的那台的主机
            Value::Array(vec![Value::Int(10923), Value::Int(12000), node(ip(""), 7002)]),
            Value::Array(vec![Value::Int(12001), Value::Int(16383), node(Value::Nil, 7002)]),
            // 格式不对的忽略
            Value::Array(vec![Value::Int(1), Value::Int(99999), node(ip("x"), 1)]),
            Value::Int(3),
        ]);
        assert_eq!(
            parse_slots(v, "seed.host"),
            vec![(0, 5460, "10.0.0.1:7000".to_string()), (5461, 10922, "10.0.0.2:7001".to_string()), (10923, 12000, "seed.host:7002".to_string()), (12001, 16383, "seed.host:7002".to_string())]
        );
        assert!(parse_slots(Value::Nil, "h").is_empty());
        assert_eq!(split_addr("10.0.0.1:7000"), Some(("10.0.0.1", 7000)));
        assert_eq!(split_addr("::1:7000"), Some(("::1", 7000)));
        assert_eq!(split_addr("nope"), None);
    }

    #[test]
    fn recognises_select() {
        let a = |parts: &[&str]| select_target(&parts.iter().map(|p| p.as_bytes()).collect::<Vec<_>>());
        assert_eq!(a(&["SELECT", "3"]), Some(3));
        assert_eq!(a(&["select", " 12 "]), Some(12));
        assert_eq!(a(&["SELECT", "x"]), None);
        assert_eq!(a(&["SELECT"]), None);
        assert_eq!(a(&["GET", "3"]), None);
    }
}
