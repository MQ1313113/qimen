//! Redis 客户端（M2）：会话管理、SCAN 浏览、类型化读写、命令行。
//!
//! 一个连接 ID 对应一个会话；会话里持有 `ConnectionManager`（断线自动重连）
//! 和可选的 SSH 隧道租约（经 `TunnelManager`，与终端共享同一套跳板逻辑）。
//! 所有命令串行执行：SELECT 会改变共享连接的状态，串行能保证库切换和读写不互相干扰。

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use redis::{cmd, Value};
use serde::Serialize;
use serde_json::{json, Value as J};
use tauri::State;
use tokio::sync::Mutex as AsyncMutex;

use crate::commands::AppState;
use crate::error::{io_to_app, AppError, AppResult};
use crate::model::{ConnectionKind, SecretField};
use crate::ssh::client::{connect_chain, ConnectCtx};
use crate::ssh::SshManager;
use crate::tunnel::TunnelManager;

pub mod backend;
pub mod decode;
pub mod monitor;
pub mod pubsub;
pub use backend::{Forwarder, Mode, TlsMaterial, TlsVerify};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const CMD_TIMEOUT: Duration = Duration::from_secs(30);
/// 保活的 PING 等多久算没有回应
const PING_TIMEOUT: Duration = Duration::from_secs(10);
/// 单次取值最多取多少条（Hash / List / Set / ZSet / Stream），避免大 key 卡住界面
const VALUE_LIMIT: usize = 1000;
/// 用户点「再多显示一些」时，一个集合类的键最多取这么多项（再多界面也摆不下，用命令行按范围看）
const VALUE_LIMIT_MAX: usize = 20_000;
/// 扫描键：带着匹配模式时一次 SCAN 可能一个都不匹配。攒够这么多个、或者花了这么久、或者扫完了才回一页
const SCAN_ENOUGH: usize = 200;
const SCAN_BUDGET: Duration = Duration::from_secs(1);

type Conn = backend::Backend;

#[cfg(all(test, unix))]
mod itest;

pub struct Session {
    /// 隧道租约在 `Backend` 里（每个节点一个），会话关闭时一起释放
    conn: AsyncMutex<Conn>,
    /// 生产环境标记：危险命令（FLUSHALL / FLUSHDB / 批量删除等）需要前端明确确认
    pub protected: bool,
}

/// 生产环境下必须经前端确认才能执行的命令（大小写不敏感）
const DANGEROUS: &[&str] = &["FLUSHALL", "FLUSHDB", "DEBUG", "SHUTDOWN", "CONFIG", "SCRIPT", "SLAVEOF", "REPLICAOF", "MIGRATE", "SWAPDB"];

#[derive(Default)]
pub struct RedisManager {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    pub tunnels: Arc<TunnelManager>,
    /// 进行中的订阅（订阅 ID → 句柄）
    subs: pubsub::Subs,
    sub_seq: std::sync::atomic::AtomicU64,
    /// 删除键之前留下的快照（「撤销删除」用；只在内存里，按「组」留着最近几次）
    undo: Mutex<VecDeque<UndoSlot>>,
}

impl RedisManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&self, conn_id: &str) -> AppResult<Arc<Session>> {
        self.sessions
            .lock()
            .map_err(|_| AppError::Internal("Redis 会话锁已损坏".into()))?
            .get(conn_id)
            .cloned()
            .ok_or_else(|| AppError::NotFound("Redis 连接尚未建立，请重新连接".into()))
    }

    fn put(&self, conn_id: &str, session: Arc<Session>) -> AppResult<()> {
        let old = self
            .sessions
            .lock()
            .map_err(|_| AppError::Internal("Redis 会话锁已损坏".into()))?
            .insert(conn_id.to_string(), session);
        drop(old);
        Ok(())
    }

    fn next_token(&self) -> u64 {
        self.sub_seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    fn remove(&self, conn_id: &str) {
        // 连接关了，它名下的订阅也停掉
        pubsub::cancel_for_conn(&self.subs, conn_id);
        if let Ok(mut m) = self.sessions.lock()
            && let Some(s) = m.remove(conn_id)
        {
            drop(s);
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisInfo {
    pub version: String,
    pub db_size: u64,
    pub db: i64,
    pub via_tunnel: bool,
    /// 生产环境：危险操作需二次确认
    pub protected: bool,
    /// standalone / sentinel / cluster
    pub mode: String,
    /// 实际读写的数据节点：单机 1 个；哨兵是当前主节点；集群是全部主节点
    pub nodes: Vec<String>,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScanPage {
    /// 0 表示本轮扫描结束
    pub cursor: u64,
    /// 键名的编号（见 `key_out`）：是文本的就是键名本身
    pub keys: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyInfo {
    /// string / hash / list / set / zset / stream / none
    pub kind: String,
    /// -1 永不过期
    pub ttl: i64,
    pub encoding: Option<String>,
    /// 元素个数（string 为字节长度；不存在为 null）
    pub len: Option<i64>,
    /// MEMORY USAGE 字节数（Redis 4+；不支持时为 null）
    pub memory: Option<i64>,
}

fn redis_err(e: redis::RedisError) -> AppError {
    // backend 里包进来的我们自己的错误：原样取出说明
    if e.kind() == redis::ErrorKind::Client
        && let Some(d) = e.detail()
    {
        return AppError::Redis(d.to_string());
    }
    let text = e.to_string();
    let lower = text.to_ascii_lowercase();
    if e.is_timeout() {
        return AppError::Timeout(format!("Redis 响应超时（{text}）"));
    }
    if let Some(msg) = tls_problem(&lower) {
        return AppError::Redis(format!("{msg}（{text}）"));
    }
    if e.is_io_error() {
        return io_to_app(&std::io::Error::new(std::io::ErrorKind::ConnectionReset, text));
    }
    if lower.contains("wrongpass") || lower.contains("noauth") || lower.contains("authentication") {
        return AppError::AuthFailed("Redis 认证失败，请检查密码（和 Redis 6+ 的 ACL 用户名）".into());
    }
    if lower.contains("noper")
        || lower.contains("permission")
        || lower.contains("denied")
        || lower.contains("readonly")
    {
        return AppError::Redis(format!("Redis 拒绝执行：{text}"));
    }
    AppError::Redis(text)
}

/// TLS 握手失败时把原因说成人话（原文是 rustls 的英文枚举名）
fn tls_problem(lower: &str) -> Option<&'static str> {
    let has = |s: &str| lower.contains(s);
    if has("unknownissuer") || has("unknown issuer") || has("unknownca") || has("unknown ca") {
        Some("TLS 证书校验失败：证书不是受信任的机构签发的。自签或内部 CA 请在连接设置里填「CA 证书文件」")
    } else if has("notvalidforname") || has("not valid for name") {
        Some("TLS 证书校验失败：证书里的主机名和连接地址对不上。可以在连接设置里把证书校验改成「不校验主机名」")
    } else if has("expired") {
        Some("TLS 证书校验失败：证书已过期")
    } else if has("notvalidyet") {
        Some("TLS 证书校验失败：证书还没到生效时间（检查本机时间）")
    } else if has("certificaterequired") || has("certificate required") || has("handshakefailure") || has("handshake failure") {
        Some("TLS 握手被服务器拒绝：服务器可能要求客户端证书（双向认证），请在连接设置里填客户端证书和私钥")
    } else if has("invalidcontenttype") || has("corrupt message") || has("invalid content type") {
        Some("这个端口没有启用 TLS（收到的不是 TLS 数据）。请确认端口，或在连接设置里取消「使用 TLS 连接」")
    } else if has("invalid peer certificate") || has("certificate") && has("invalid") {
        Some("TLS 证书校验失败")
    } else {
        None
    }
}

async fn timed<T>(fut: impl std::future::Future<Output = AppResult<T>>) -> AppResult<T> {
    tokio::time::timeout(CMD_TIMEOUT, fut)
        .await
        .map_err(|_| AppError::Timeout("Redis 操作超时".into()))?
}

fn opt_str(c: &crate::model::Connection, key: &str) -> String {
    c.options.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

/// 一次连接所需的全部参数（命令层从配置库解出；集成测试直接构造）
pub struct RedisSpec {
    /// 单机：服务器地址；哨兵：哨兵的地址；集群：任意一个节点的地址
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<zeroize::Zeroizing<String>>,
    pub db: i64,
    pub tls: bool,
    /// `tls` 为真时才用到
    pub tls_opts: TlsOptions,
    pub mode: Mode,
}

/// 连接设置里的 TLS 选项（证书是文件路径，连接时才读）
#[derive(Debug, Clone, Default)]
pub struct TlsOptions {
    pub verify: TlsVerify,
    pub ca_path: Option<String>,
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
}

fn read_pem(what: &str, path: &str) -> AppResult<Vec<u8>> {
    let p = path.trim();
    let expanded = match p.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| std::path::Path::new(&h).join(rest)).unwrap_or_else(|| p.into()),
        None => std::path::PathBuf::from(p),
    };
    let bytes = std::fs::read(&expanded).map_err(|e| AppError::Invalid(format!("{what}读不了（{}）：{e}", expanded.display())))?;
    if !bytes.windows(10).any(|w| w == b"-----BEGIN") {
        return Err(AppError::Invalid(format!("{what}不是 PEM 格式（应该是以 -----BEGIN 开头的文本文件）。DER / PFX 请先用 openssl 转成 PEM")));
    }
    Ok(bytes)
}

/// 读入证书文件。只在 `tls` 为真时调用
pub fn load_tls(o: &TlsOptions) -> AppResult<TlsMaterial> {
    let path = |p: &Option<String>| p.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let ca = match path(&o.ca_path) {
        Some(p) => Some(read_pem("CA 证书文件", &p)?),
        None => None,
    };
    let client = match (path(&o.cert_path), path(&o.key_path)) {
        (Some(c), Some(k)) => {
            let key = zeroize::Zeroizing::new(read_pem("客户端私钥文件", &k)?);
            if key.windows(9).any(|w| w == b"ENCRYPTED") {
                return Err(AppError::Invalid("客户端私钥带口令，暂不支持。请先去掉口令：openssl pkey -in 原私钥 -out 新私钥".into()));
            }
            Some((read_pem("客户端证书文件", &c)?, key))
        }
        (None, None) => None,
        _ => return Err(AppError::Invalid("客户端证书和客户端私钥要一起填（或者都不填）".into())),
    };
    Ok(TlsMaterial { verify: o.verify, ca, client })
}

/// 建立 Redis 会话。`forwarder` 不为空时，每个节点都经它开一个本地转发端口再连。
#[cfg(test)]
pub async fn open_session(spec: &RedisSpec, forwarder: Option<Forwarder>) -> AppResult<(Session, RedisInfo)> {
    open_session_with(spec, forwarder, false).await
}

pub async fn open_session_with(spec: &RedisSpec, forwarder: Option<Forwarder>, protected: bool) -> AppResult<(Session, RedisInfo)> {
    let via_tunnel = forwarder.is_some();
    let tls = if spec.tls { Some(load_tls(&spec.tls_opts)?) } else { None };
    let opener = backend::Opener { username: spec.username.clone(), password: spec.password.clone(), tls, forwarder };
    let db = if spec.mode == Mode::Cluster { 0 } else { spec.db };
    let mut conn = tokio::time::timeout(CONNECT_TIMEOUT * 2, Conn::connect(opener, &spec.mode, spec.host.trim(), spec.port, db))
        .await
        .map_err(|_| {
            // 没开 TLS 的端口收到 TLS 握手不会回应，只会一直等：超时是这种情况下唯一的表现
            let hint = if spec.tls { "。已勾选「使用 TLS 连接」：如果这个端口没有启用 TLS，也会表现为超时" } else { "" };
            AppError::Timeout(format!("连接 Redis {}:{} 超时{hint}", spec.host, spec.port))
        })?
        .map_err(|e| match e {
            // 只开了 TLS 的端口收到明文命令会直接断开
            AppError::Ssh(m) if !spec.tls && m.contains("中断") => AppError::Ssh(format!("{m}。如果服务器只接受 TLS 连接，请在连接设置里勾选「使用 TLS 连接」")),
            e => e,
        })?;

    // 先验证一下连接真的可用（认证错误在这里暴露），顺便拿版本和键数
    let version = timed(async { cmd("INFO").arg("server").query_async::<String>(&mut conn).await.map_err(redis_err) })
        .await?
        .lines()
        .find_map(|l| l.strip_prefix("redis_version:").map(|v| v.trim().to_string()))
        .unwrap_or_default();
    let db_size = timed(async { cmd("DBSIZE").query_async::<u64>(&mut conn).await.map_err(redis_err) }).await.unwrap_or(0);

    let info = RedisInfo { version, db_size, db, via_tunnel, protected, mode: conn.mode().to_string(), nodes: conn.data_nodes() };
    Ok((Session { conn: AsyncMutex::new(conn), protected }, info))
}

/// 连接设置 → 连接参数（`redis_connect` 和「测试连接」共用）
pub fn spec_from_connection(c: &crate::model::Connection, password: Option<zeroize::Zeroizing<String>>) -> AppResult<RedisSpec> {
    if c.kind != ConnectionKind::Redis {
        return Err(AppError::Invalid(format!("「{}」不是 Redis 连接", c.name)));
    }
    if c.host.trim().is_empty() {
        return Err(AppError::Invalid("Redis 主机地址不能为空".into()));
    }
    let mode = match opt_str(c, "mode").as_str() {
        "cluster" => Mode::Cluster,
        "sentinel" => {
            let master = opt_str(c, "sentinelMaster").trim().to_string();
            if master.is_empty() {
                return Err(AppError::Invalid("哨兵模式要填主节点名称（哨兵配置里 sentinel monitor 后面的名字，常见的是 mymaster）".into()));
            }
            Mode::Sentinel { master }
        }
        _ => Mode::Standalone,
    };
    Ok(RedisSpec {
        mode,
        host: c.host.clone(),
        // 哨兵的默认端口是 26379
        port: c.port.unwrap_or(if opt_str(c, "mode") == "sentinel" { 26379 } else { 6379 }),
        username: c.username.clone(),
        password,
        db: c.options.get("db").and_then(|v| v.as_i64()).unwrap_or(0).clamp(0, i64::from(i32::MAX)),
        tls: c.options.get("tls").and_then(|v| v.as_bool()).unwrap_or(false),
        tls_opts: TlsOptions {
            verify: match opt_str(c, "tlsVerify").as_str() {
                "chain" => TlsVerify::ChainOnly,
                "none" => TlsVerify::None,
                _ => TlsVerify::Full,
            },
            ca_path: Some(opt_str(c, "tlsCaPath")),
            cert_path: Some(opt_str(c, "tlsCertPath")),
            key_path: Some(opt_str(c, "tlsKeyPath")),
        },
    })
}

/// 建立会话（已存在则替换）。密码只在内存里，不写日志。
#[tauri::command]
pub async fn redis_connect(
    state: State<'_, AppState>,
    ssh: State<'_, SshManager>,
    mgr: State<'_, RedisManager>,
    conn_id: String,
) -> AppResult<RedisInfo> {
    let c = state.store()?.get_connection(&conn_id)?;
    let password = if c.saved_secrets.contains(&SecretField::Password) {
        let vault = state.vault()?;
        state.store()?.get_secret(&vault, &c.id, SecretField::Password)?
    } else {
        None
    };
    let spec = spec_from_connection(&c, password)?;

    // 经 SSH 隧道：每个要连的节点各开一个本地转发端口，Redis 客户端连 127.0.0.1
    let forwarder = match c.tunnel_id.as_deref() {
        Some(tid) => {
            let hops = crate::ssh::manager::resolve_chain(&state, tid)?;
            Some(tunnel_forwarder(mgr.tunnels.clone(), tid.to_string(), hops, format!("redis-tunnel-{conn_id}"), ssh.known_hosts.clone(), ssh.asker.clone()))
        }
        None => None,
    };
    let protected = c.env == crate::model::Env::Prod;
    let (session, info) = open_session_with(&spec, forwarder, protected).await?;
    mgr.put(&conn_id, Arc::new(session))?;
    tracing::info!(conn = %conn_id, db = info.db, mode = %info.mode, nodes = info.nodes.len(), via_tunnel = info.via_tunnel, "Redis 连接就绪");
    Ok(info)
}

/// 用已保存的 SSH 连接（跳板链）做转发：连接池按 `tunnel_id` 共用同一条 SSH 连接，每个目标各占一个本地端口
pub fn tunnel_forwarder(
    tunnels: Arc<TunnelManager>,
    tunnel_id: String,
    hops: Vec<crate::ssh::client::HopSpec>,
    session_id: String,
    known_hosts: Arc<crate::ssh::known_hosts::KnownHosts>,
    asker: Arc<dyn crate::ssh::prompt::Asker>,
) -> Forwarder {
    Arc::new(move |host: String, port: u16| {
        let (tunnels, tunnel_id, hops) = (tunnels.clone(), tunnel_id.clone(), hops.clone());
        let ctx = ConnectCtx { session_id: session_id.clone(), forwarded: None, known_hosts: known_hosts.clone(), asker: asker.clone(), save_secret: None, progress: Arc::new(|_: String| {}) };
        Box::pin(async move { tunnels.forward(&tunnel_id, &host, port, || connect_chain(&hops, &ctx)).await })
    })
}

// ---------------- 辅助 ----------------

/// `SET` 一个新值，过期时间不动。Redis 6.0 起有 `KEEPTTL`，一步到位；更老的服务器不认这个选项
/// （回 syntax error），退回「先记下还剩多久，写完再设回去」——两步之间键刚好过期的话，新值就是永久的，
/// 老版本只能做到这样
async fn set_keeping_ttl(c: &mut Conn, key: &[u8], value: &str, keepttl: bool) -> AppResult<()> {
    if keepttl {
        match cmd("SET").arg(key).arg(value).arg("KEEPTTL").query_async::<()>(c).await {
            Ok(()) => return Ok(()),
            Err(e) if e.to_string().to_ascii_lowercase().contains("syntax error") => {}
            Err(e) => return Err(redis_err(e)),
        }
    }
    let left: i64 = cmd("PTTL").arg(key).query_async(c).await.map_err(redis_err)?;
    cmd("SET").arg(key).arg(value).query_async::<()>(c).await.map_err(redis_err)?;
    if left > 0 {
        cmd("PEXPIRE").arg(key).arg(left).query_async::<()>(c).await.map_err(redis_err)?;
    }
    Ok(())
}

async fn with_conn<T, F>(mgr: &RedisManager, conn_id: &str, f: F) -> AppResult<T>
where
    T: Send,
    F: for<'c> FnOnce(&'c mut Conn) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<T>> + Send + 'c>>,
{
    let session = mgr.get(conn_id)?;
    let mut conn = session.conn.lock().await;
    timed(f(&mut conn)).await
}


fn as_str(v: Value) -> String {
    match v {
        Value::BulkString(b) => String::from_utf8_lossy(&b).into_owned(),
        Value::SimpleString(s) => s,
        Value::Okay => "OK".into(),
        other => format!("{other:?}"),
    }
}

/// 「撤销删除」记住的最近几组（单键删除一组、一次批量删除的几批算一组）最多留这么多
const UNDO_KEEP: usize = 12;
/// 一次删除最多给这么多个键拍快照、一共不超过这么多字节、单个键不超过这么多：太大的不留（占内存），撤销时也就恢复不了
const UNDO_MAX_KEYS: usize = 2000;
const UNDO_MAX_BYTES: usize = 8 * 1024 * 1024;
const UNDO_MAX_ONE: usize = 4 * 1024 * 1024;

/// 删之前一个键的样子：用 DUMP 导出的内容 + 还剩多少毫秒过期
struct UndoEntry {
    key: Vec<u8>,
    dump: Vec<u8>,
    /// -1 = 没有过期时间
    ttl_ms: i64,
    at: Instant,
}

struct UndoSlot {
    conn_id: String,
    group: String,
    entries: Vec<UndoEntry>,
}

/// 给即将删除的键拍快照（DUMP + PTTL）。已经不在的、读不出来的、太大的跳过。
async fn snapshot_keys(c: &mut Conn, keys: &[Vec<u8>]) -> Vec<UndoEntry> {
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for key in keys {
        if out.len() >= UNDO_MAX_KEYS || bytes >= UNDO_MAX_BYTES {
            break;
        }
        let ttl: i64 = match cmd("PTTL").arg(key).query_async::<i64>(c).await {
            Ok(v) => v,
            Err(_) => continue,
        };
        if ttl == -2 {
            continue; // 已经不在了（过期了、被别的程序删了）
        }
        let dump: Option<Vec<u8>> = match cmd("DUMP").arg(key).query_async::<Option<Vec<u8>>>(c).await {
            Ok(d) => d,
            Err(_) => continue,
        };
        let Some(dump) = dump else { continue };
        if dump.len() > UNDO_MAX_ONE || bytes + dump.len() > UNDO_MAX_BYTES {
            continue;
        }
        bytes += dump.len();
        out.push(UndoEntry { key: key.clone(), dump, ttl_ms: ttl, at: Instant::now() });
    }
    out
}

/// 键名在界面和后端之间怎么传。
///
/// 键名是一串字节，不一定是文本（Java 的序列化器、带长度前缀的二进制键…）。原来一律按 UTF-8 转成字符串，
/// 转不了的字节变成 �——名字回不到服务器上去，这种键在界面上打不开、删不掉、改不了名。
/// 现在：是 UTF-8 文本的照原样传（绝大多数键，和原来一样）；不是的（以及极少见的、正好以这个标记开头的）
/// 传成「标记 + 十六进制」，来回都是同一串字节。界面把它当成一个不透明的编号，显示时自己换成 `\xHH` 的写法
const KEY_HEX: &str = "\u{1}hex:";

/// 服务器给的键名 → 交给界面的编号
pub(crate) fn key_out(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(s) if !s.starts_with(KEY_HEX) => s.to_string(),
        _ => format!("{KEY_HEX}{}", raw.iter().map(|b| format!("{b:02x}")).collect::<String>()),
    }
}

/// 界面给的编号 → 发给服务器的键名
pub(crate) fn key_in(id: &str) -> AppResult<Vec<u8>> {
    let Some(hex) = id.strip_prefix(KEY_HEX) else { return Ok(id.as_bytes().to_vec()) };
    let bad = || AppError::Invalid("键名的写法不对（二进制键名的十六进制不完整）".into());
    if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| bad())).collect()
}

/// 给人看的键名（报错里用）：文本照原样；不是文本的，认不出来的字节写成 `\xHH`（redis-cli 的写法），
/// 反斜杠本身写成两个。界面上显示键名用的是同一套规则（`src/features/redis/keyName.ts`）
pub(crate) fn key_show(raw: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(raw)
        && !s.starts_with(KEY_HEX)
    {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = raw;
    while !rest.is_empty() {
        // 开头能按 UTF-8 读出来的那一段
        let good = match std::str::from_utf8(rest) {
            Ok(s) => s,
            Err(e) => std::str::from_utf8(&rest[..e.valid_up_to()]).unwrap_or_default(),
        };
        for ch in good.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                c if c.is_control() => {
                    let mut buf = [0u8; 4];
                    for b in c.encode_utf8(&mut buf).bytes() {
                        out.push_str(&format!("\\x{b:02x}"));
                    }
                }
                c => out.push(c),
            }
        }
        rest = &rest[good.len()..];
        // 后面跟着一个读不出来的字节
        if let Some((b, tail)) = rest.split_first() {
            out.push_str(&format!("\\x{b:02x}"));
            rest = tail;
        }
    }
    out
}

/// 把一页 SCAN 出来的键并进来。同一个键只要一次：SCAN 不保证不重复（服务器正在给哈希表扩容时同一个键会出现在两页里），
/// 不去重的话批量删除的预览里「匹配 N 个键」会多数。已经有 `limit` 个、后面还有新的 → 不再要了，返回 true（还有更多）
fn merge_keys(keys: &mut Vec<String>, seen: &mut std::collections::HashSet<String>, page: Vec<String>, limit: usize) -> bool {
    for k in page {
        if !seen.insert(k.clone()) {
            continue;
        }
        if keys.len() >= limit {
            return true;
        }
        keys.push(k);
    }
    false
}

/// 把一页 HSCAN / SSCAN / ZSCAN 的结果并进来，已经有了的（按名字）不再要。`width`：一项占几个值。
/// SCAN 一族不保证每项只给一次：服务器正在给哈希表扩容时，同一项会出现在两页里
/// （在真的 redis-server 上，刚写进去 400 个成员的 ZSet 扫回来是 408 个）——不去重的话界面上同一个字段 / 成员会有两行
fn merge_scan_page(out: &mut Vec<Value>, seen: &mut std::collections::HashSet<Vec<u8>>, page: Vec<Value>, width: usize) {
    let mut it = page.into_iter();
    while let Some(name) = it.next() {
        let rest: Vec<Value> = it.by_ref().take(width.saturating_sub(1)).collect();
        let id = match &name {
            Value::BulkString(b) => b.clone(),
            other => format!("{other:?}").into_bytes(),
        };
        if seen.insert(id) {
            out.push(name);
            out.extend(rest);
        }
    }
}

/// ZSCAN 取回来的 [成员, 分数, 成员, 分数…] 按分数排好（分数一样的按成员的字节序——和 ZRANGE 给的顺序一样）。
/// ZSCAN 自己的先后是服务器内部的存放顺序，等于乱的
fn sort_by_score(flat: Vec<Value>, reverse: bool) -> Vec<Value> {
    fn score(v: &Value) -> f64 {
        match v {
            Value::BulkString(b) => std::str::from_utf8(b).ok().and_then(|s| s.trim().parse().ok()),
            Value::SimpleString(s) => s.trim().parse().ok(),
            Value::Double(f) => Some(*f),
            Value::Int(i) => Some(*i as f64),
            _ => None,
        }
        .unwrap_or(f64::NAN)
    }
    fn member(v: &Value) -> &[u8] {
        match v {
            Value::BulkString(b) => b,
            Value::SimpleString(s) => s.as_bytes(),
            _ => &[],
        }
    }
    let mut pairs: Vec<(Value, Value)> = Vec::with_capacity(flat.len() / 2);
    let mut it = flat.into_iter();
    while let (Some(m), Some(s)) = (it.next(), it.next()) {
        pairs.push((m, s));
    }
    pairs.sort_by(|a, b| score(&a.1).total_cmp(&score(&b.1)).then_with(|| member(&a.0).cmp(member(&b.0))));
    if reverse {
        pairs.reverse();
    }
    pairs.into_iter().flat_map(|(m, s)| [m, s]).collect()
}


/// 二进制值：合法 UTF-8 直接显示，否则给出十六进制，避免界面出现乱码
fn bytes_json(b: &[u8]) -> J {
    match std::str::from_utf8(b) {
        Ok(s) => J::String(s.to_string()),
        Err(_) => json!({ "$binaryHex": b.iter().map(|x| format!("{x:02x}")).collect::<String>() }),
    }
}


pub fn value_json(v: &Value) -> J {
    match v {
        Value::Nil => J::Null,
        Value::Int(i) => json!(i),
        Value::BulkString(b) => bytes_json(b),
        Value::SimpleString(s) => J::String(s.clone()),
        Value::Okay => J::String("OK".into()),
        Value::Array(items) | Value::Set(items) | Value::Push { data: items, .. } => {
            J::Array(items.iter().map(value_json).collect())
        }
        Value::Map(pairs) => {
            let mut obj = serde_json::Map::new();
            let mut all_str = true;
            for (k, val) in pairs {
                let key = match k {
                    Value::BulkString(b) => std::str::from_utf8(b).ok().map(str::to_string),
                    Value::SimpleString(s) => Some(s.clone()),
                    _ => None,
                };
                match key {
                    Some(s) => {
                        obj.insert(s, value_json(val));
                    }
                    None => all_str = false,
                }
            }
            if all_str {
                J::Object(obj)
            } else {
                J::Array(pairs.iter().map(|(k, v)| json!({ "key": value_json(k), "value": value_json(v) })).collect())
            }
        }
        Value::Double(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Number),
        Value::Boolean(b) => J::Bool(*b),
        Value::VerbatimString { text, .. } => J::String(text.clone()),
        Value::BigNumber(n) => bytes_json(n),
        Value::Attribute { data, .. } => value_json(data),
        Value::ServerError(e) => json!({ "error": e.to_string() }),
        // Value 是 #[non_exhaustive]：redis 库新增的变体暂按空值展示
        _ => J::Null,
    }
}

impl RedisManager {
    pub async fn close(&self, conn_id: String) -> AppResult<()> {
        self.remove(&conn_id);
        Ok(())
    }


    pub async fn select(&self, conn_id: String, db: i64) -> AppResult<()> {
        if !(0..=i64::from(i32::MAX)).contains(&db) {
            return Err(AppError::Invalid("数据库编号无效".into()));
        }
        with_conn(self, &conn_id, |c| {
            Box::pin(async move { cmd("SELECT").arg(db).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn dbsize(&self, conn_id: String) -> AppResult<u64> {
        with_conn(self, &conn_id, |c| {
            Box::pin(async move { cmd("DBSIZE").query_async::<u64>(c).await.map_err(redis_err) })
        })
        .await
    }


    /// SCAN <cursor> MATCH <pattern> COUNT <n>
    pub async fn scan(&self, conn_id: String, cursor: u64, pattern: String, count: u32) -> AppResult<ScanPage> {
        let pattern = if pattern.trim().is_empty() { "*".to_string() } else { pattern };
        let count = count.clamp(10, 5000);
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                // 一次 SCAN 只看 count 个键：带着匹配模式、库又大的时候，看过的这一批里常常一个都不匹配。
                // 原来就这么回一页空的，界面上是「没有匹配的键」加一个小小的「加载更多」，其实库里大部分还没看。
                // 现在接着扫：攒够一页、扫了一秒、或者整个库扫完了才回（SCAN 可能把同一个键给两次，去掉重复的）
                let started = tokio::time::Instant::now();
                let mut seen = std::collections::HashSet::new();
                let mut keys = Vec::new();
                let mut cursor = cursor;
                loop {
                    let (next, page) = c.scan(cursor, &pattern, count).await?;
                    merge_keys(&mut keys, &mut seen, page, usize::MAX);
                    cursor = next;
                    if cursor == 0 || keys.len() >= SCAN_ENOUGH || started.elapsed() >= SCAN_BUDGET {
                        break;
                    }
                }
                Ok(ScanPage { cursor, keys })
            })
        })
        .await
    }


    pub async fn key_info(&self, conn_id: String, key: String) -> AppResult<KeyInfo> {
        let key = key_in(&key)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let kind = as_str(cmd("TYPE").arg(&key).query_async::<Value>(c).await.map_err(redis_err)?);
                let ttl: i64 = cmd("TTL").arg(&key).query_async(c).await.map_err(redis_err)?;
                let encoding: Option<String> = cmd("OBJECT").arg("ENCODING").arg(&key)
                    .query_async::<Option<String>>(c)
                    .await
                    .ok()
                    .flatten();
                let len = match kind.as_str() {
                    "none" => None,
                    "string" => {
                        let v: Value = cmd("STRLEN").arg(&key).query_async(c).await.map_err(redis_err)?;
                        match v { Value::Int(i) => Some(i), _ => None }
                    }
                    "list" => Some(cmd("LLEN").arg(&key).query_async(c).await.map_err(redis_err)?),
                    "set" => Some(cmd("SCARD").arg(&key).query_async(c).await.map_err(redis_err)?),
                    "zset" => Some(cmd("ZCARD").arg(&key).query_async(c).await.map_err(redis_err)?),
                    "hash" => Some(cmd("HLEN").arg(&key).query_async(c).await.map_err(redis_err)?),
                    "stream" => Some(cmd("XLEN").arg(&key).query_async(c).await.map_err(redis_err)?),
                    _ => None,
                };
                let memory: Option<i64> = if kind == "none" {
                    None
                } else {
                    cmd("MEMORY").arg("USAGE").arg(&key).arg("SAMPLES").arg(0).query_async::<Option<i64>>(c).await.ok().flatten()
                };
                Ok(KeyInfo { kind, ttl, encoding, len, memory })
            })
        })
        .await
    }


    /// 按类型读取完整值（大 key 只取前 VALUE_LIMIT 条）
    /// 读取值。`filter` 非空时对 Hash / Set / ZSet 用 *SCAN MATCH 只取匹配的成员（List 不在这里筛选，由界面在编好下标之后做）。
    /// 返回 `total`（元素总数）和 `truncated`（是否只取了前 VALUE_LIMIT 条）。
    #[cfg(test)]
    pub async fn key_value(&self, conn_id: String, key: String, filter: Option<String>) -> AppResult<J> {
        self.key_value_upto(conn_id, key, filter, None, false, false).await
    }

    /// 同 `key_value`；`limit` 是集合类最多取多少项（界面上点「再多显示一些」时调大，不给就是 VALUE_LIMIT）；
    /// `reverse` 只对 ZSet 有用：分数从高到低（排行榜要看的多半是最高的那几个，原来只能从最低的看起）；
    /// `tail` 只对 List 有用：取最后的那一批（队列里刚推进来的在尾巴上，原来只能从头看起，长一点的队列根本到不了尾巴）。
    /// 返回里的 `offset` 是 List 第一项的下标（从头取是 0）
    pub async fn key_value_upto(&self, conn_id: String, key: String, filter: Option<String>, limit: Option<usize>, reverse: bool, tail: bool) -> AppResult<J> {
        let key = key_in(&key)?;
        let filter = filter.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
        let cap = limit.unwrap_or(VALUE_LIMIT).clamp(VALUE_LIMIT, VALUE_LIMIT_MAX);
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let kind = as_str(cmd("TYPE").arg(&key).query_async::<Value>(c).await.map_err(redis_err)?);
                let ttl = cmd("TTL").arg(&key).query_async::<i64>(c).await.map_err(redis_err)?;
                let total: Option<i64> = match kind.as_str() {
                    "list" => Some(cmd("LLEN").arg(&key).query_async(c).await.map_err(redis_err)?),
                    "set" => Some(cmd("SCARD").arg(&key).query_async(c).await.map_err(redis_err)?),
                    "zset" => Some(cmd("ZCARD").arg(&key).query_async(c).await.map_err(redis_err)?),
                    "hash" => Some(cmd("HLEN").arg(&key).query_async(c).await.map_err(redis_err)?),
                    "stream" => Some(cmd("XLEN").arg(&key).query_async(c).await.map_err(redis_err)?),
                    _ => None,
                };
                // 用 SCAN 族取前 VALUE_LIMIT 条（可带 MATCH）
                /// 收集到超过 `cap` 个值就停（多出来的那部分用来判断是否截断）。`width`：一项占几个值（HSCAN / ZSCAN 是「名字, 值」两个）
                async fn scan_collect(c: &mut Conn, scan: &str, key: &[u8], filter: Option<&str>, cap: usize, width: usize) -> AppResult<Vec<Value>> {
                    let mut out = Vec::new();
                    let mut seen = std::collections::HashSet::new();
                    let mut cur: u64 = 0;
                    loop {
                        let mut q = cmd(scan);
                        q.arg(key).arg(cur);
                        if let Some(f) = filter {
                            q.arg("MATCH").arg(f);
                        }
                        q.arg("COUNT").arg(500);
                        let page: Value = q.query_async(c).await.map_err(redis_err)?;
                        let Value::Array(mut items) = page else { break };
                        if items.len() != 2 {
                            break;
                        }
                        let members = items.pop().unwrap_or(Value::Array(vec![]));
                        if let Value::Array(ms) = members {
                            merge_scan_page(&mut out, &mut seen, ms, width);
                        }
                        cur = as_str(items.pop().unwrap_or(Value::Int(0))).parse().unwrap_or(0);
                        if cur == 0 || out.len() > cap {
                            break;
                        }
                    }
                    Ok(out)
                }
                let glob = filter.as_ref().map(|f| if f.contains('*') || f.contains('?') { f.clone() } else { format!("*{f}*") });
                let mut offset = 0usize;
                let (v, truncated): (Value, bool) = match kind.as_str() {
                    "none" => (Value::Nil, false),
                    "string" => (cmd("GET").arg(&key).query_async(c).await.map_err(redis_err)?, false),
                    "hash" => {
                        // HSCAN 返回 [字段, 值, 字段, 值…] 的平铺数组
                        let mut flat = scan_collect(c, "HSCAN", &key, glob.as_deref(), cap * 2, 2).await?;
                        let tr = flat.len() > cap * 2;
                        flat.truncate(cap * 2);
                        (Value::Array(flat), tr)
                    }
                    "list" => {
                        // 列表不在这里筛选：界面上「修改 / 删除」是按下标做的（LSET / 按下标删），
                        // 筛掉一部分之后剩下的行重新从 0 编号，改的、删的就成了另一个元素。筛选由界面在编好号之后做
                        // 从尾巴看：取最后的 cap 项。按确定的下标取（不用负下标）——界面上「修改 / 删除」是按下标做的，
                        // 这样取回来的每一项是第几个是确定的，不会因为取的那一刻列表又长了而对不上
                        let len = total.unwrap_or(0).max(0) as usize;
                        if tail {
                            offset = len.saturating_sub(cap);
                        }
                        let all: Value = cmd("LRANGE").arg(&key).arg(offset as i64).arg((offset + cap - 1) as i64).query_async(c).await.map_err(redis_err)?;
                        (all, len > cap)
                    }
                    "set" => {
                        let mut out = scan_collect(c, "SSCAN", &key, glob.as_deref(), cap, 1).await?;
                        let tr = out.len() > cap;
                        out.truncate(cap);
                        (Value::Array(out), tr)
                    }
                    "zset" => {
                        if glob.is_some() {
                            // ZSCAN 返回 [成员, 分数…]，先后等于乱的：按分数排好再给界面
                            let mut flat = scan_collect(c, "ZSCAN", &key, glob.as_deref(), cap * 2, 2).await?;
                            let tr = flat.len() > cap * 2;
                            flat.truncate(cap * 2);
                            (Value::Array(sort_by_score(flat, reverse)), tr)
                        } else {
                            // 倒序用 ZREVRANGE（最老的服务器也有），不用 `ZRANGE … REV`（6.2 才有）
                            let verb = if reverse { "ZREVRANGE" } else { "ZRANGE" };
                            let v: Value = cmd(verb).arg(&key).arg(0).arg((cap - 1) as i64).arg("WITHSCORES").query_async(c).await.map_err(redis_err)?;
                            (v, total.unwrap_or(0) > cap as i64)
                        }
                    }
                    "stream" => {
                        // 最新的 100 条，新的在前（原来是最早的 100 条：流一般是不停往后追加的，要看的多半是刚进来的）
                        let v: Value = cmd("XREVRANGE").arg(&key).arg("+").arg("-").arg("COUNT").arg(100).query_async(c).await.map_err(redis_err)?;
                        (v, total.unwrap_or(0) > 100)
                    }
                    _ => (Value::Nil, false),
                };
                Ok(json!({ "type": kind, "ttl": ttl, "total": total, "truncated": truncated, "value": value_json(&v), "offset": offset }))
            })
        })
        .await
    }

    /// 新建键：按类型用一条命令写入；键已存在时拒绝（避免误覆盖）
    pub async fn key_create(&self, conn_id: String, key: String, kind: String, value: J, ttl: Option<i64>) -> AppResult<()> {
        let key = key_in(&key)?;
        if key.is_empty() {
            return Err(AppError::Invalid("键名不能为空".into()));
        }
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let exists: i64 = cmd("EXISTS").arg(&key).query_async(c).await.map_err(redis_err)?;
                if exists > 0 {
                    return Err(AppError::Invalid(format!("键「{}」已存在", key_show(&key))));
                }
                let text = |v: &J| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
                match kind.as_str() {
                    "string" => {
                        cmd("SET").arg(&key).arg(text(&value)).query_async::<()>(c).await.map_err(redis_err)?;
                    }
                    "hash" => {
                        let obj = value.as_object().ok_or_else(|| AppError::Invalid("Hash 的值应为 {字段: 值}".into()))?;
                        if obj.is_empty() {
                            return Err(AppError::Invalid("Hash 至少要有一个字段".into()));
                        }
                        let mut q = cmd("HSET");
                        q.arg(&key);
                        for (k, v) in obj {
                            q.arg(k).arg(text(v));
                        }
                        q.query_async::<()>(c).await.map_err(redis_err)?;
                    }
                    "list" | "set" => {
                        let arr = value.as_array().ok_or_else(|| AppError::Invalid("List / Set 的值应为数组".into()))?;
                        if arr.is_empty() {
                            return Err(AppError::Invalid("至少要有一个元素".into()));
                        }
                        let mut q = cmd(if kind == "list" { "RPUSH" } else { "SADD" });
                        q.arg(&key);
                        for v in arr {
                            q.arg(text(v));
                        }
                        q.query_async::<()>(c).await.map_err(redis_err)?;
                    }
                    "zset" => {
                        let obj = value.as_object().ok_or_else(|| AppError::Invalid("ZSet 的值应为 {成员: 分数}".into()))?;
                        if obj.is_empty() {
                            return Err(AppError::Invalid("ZSet 至少要有一个成员".into()));
                        }
                        let mut q = cmd("ZADD");
                        q.arg(&key);
                        for (m, sc) in obj {
                            let score = sc.as_f64().or_else(|| sc.as_str().and_then(|s| s.parse().ok()))
                                .ok_or_else(|| AppError::Invalid(format!("成员「{m}」的分数不是数字")))?;
                            q.arg(score).arg(m);
                        }
                        q.query_async::<()>(c).await.map_err(redis_err)?;
                    }
                    other => return Err(AppError::Invalid(format!("不支持新建 {other} 类型"))),
                }
                if let Some(secs) = ttl.filter(|s| *s > 0) {
                    cmd("EXPIRE").arg(&key).arg(secs).query_async::<()>(c).await.map_err(redis_err)?;
                }
                Ok(())
            })
        })
        .await
    }

    /// 按模式列出将被删除的键（预览，最多 `limit` 条）；返回 (键列表, 是否还有更多)
    pub async fn keys_preview(&self, conn_id: String, pattern: String, limit: u32) -> AppResult<J> {
        let pattern = pattern.trim().to_string();
        if pattern.is_empty() || pattern == "*" {
            return Err(AppError::Invalid("批量删除不允许用空模式或 *（请用 FLUSHDB 并确认）".into()));
        }
        let limit = limit.clamp(1, 10_000) as usize;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let mut keys: Vec<String> = Vec::new();
                let mut seen = std::collections::HashSet::new();
                let mut cur: u64 = 0;
                let more = loop {
                    let (next, page) = c.scan(cur, &pattern, 1000).await?;
                    if merge_keys(&mut keys, &mut seen, page, limit) {
                        break true;
                    }
                    cur = next;
                    if cur == 0 {
                        break false;
                    }
                };
                Ok(json!({ "keys": keys, "more": more }))
            })
        })
        .await
    }

    /// 删除一组键（用 UNLINK 异步释放，老版本回退 DEL）。前端需已让用户确认。
    /// `group` 是「撤销」用的组号：删之前给每个键拍一份快照（DUMP + PTTL），同一组（一次批量删除的几批）一起恢复。
    pub async fn keys_delete(&self, conn_id: String, keys: Vec<String>, group: Option<String>) -> AppResult<u64> {
        if keys.is_empty() {
            return Ok(0);
        }
        let keys = keys.iter().map(|k| key_in(k)).collect::<AppResult<Vec<_>>>()?;
        let (n, snap) = with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let snap = snapshot_keys(c, &keys).await;
                let n = c.delete_keys(&keys).await?;
                Ok((n, snap))
            })
        })
        .await?;
        self.remember_undo(&conn_id, group.as_deref().unwrap_or(""), snap);
        Ok(n)
    }

    /// 某个连接是否为生产环境（危险命令需确认）
    pub fn is_protected(&self, conn_id: &str) -> AppResult<bool> {
        Ok(self.get(conn_id)?.protected)
    }


    pub async fn key_delete(&self, conn_id: String, key: String, group: Option<String>) -> AppResult<u64> {
        let key = key_in(&key)?;
        let (n, snap) = with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let keys = vec![key];
                let snap = snapshot_keys(c, &keys).await;
                let n: u64 = cmd("DEL").arg(&keys[0]).query_async(c).await.map_err(redis_err)?;
                Ok((n, snap))
            })
        })
        .await?;
        self.remember_undo(&conn_id, group.as_deref().unwrap_or(""), snap);
        Ok(n)
    }

    /// 记下删之前的快照。`group` 空 = 记不住（不提供撤销）
    fn remember_undo(&self, conn_id: &str, group: &str, entries: Vec<UndoEntry>) {
        if group.is_empty() || entries.is_empty() {
            return;
        }
        let Ok(mut q) = self.undo.lock() else { return };
        q.push_back(UndoSlot { conn_id: conn_id.to_string(), group: group.to_string(), entries });
        while q.len() > UNDO_KEEP {
            q.pop_front();
        }
    }

    /// 撤销删除：把这一组（同一次删除 / 同一轮批量删除）记下的键用 RESTORE 放回去。
    /// 已经有同名的键（后来又建了）不动它；等的这段时间里已经过期的也不再放回。
    /// 返回 { restored: 恢复了几个, total: 这一组记下了几个 }
    pub async fn undo_delete(&self, conn_id: String, group: String) -> AppResult<J> {
        let entries: Vec<UndoEntry> = {
            let mut q = self.undo.lock().map_err(|_| AppError::Internal("Redis 会话锁已损坏".into()))?;
            let mut mine = Vec::new();
            let mut keep = VecDeque::with_capacity(q.len());
            while let Some(mut s) = q.pop_front() {
                if s.conn_id == conn_id && s.group == group {
                    mine.append(&mut s.entries);
                } else {
                    keep.push_back(s);
                }
            }
            *q = keep;
            mine
        };
        let total = entries.len();
        if total == 0 {
            return Ok(json!({ "restored": 0, "total": 0 }));
        }
        let restored = with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let mut ok = 0u64;
                for e in &entries {
                    let ttl = if e.ttl_ms < 0 {
                        0
                    } else {
                        let left = e.ttl_ms - e.at.elapsed().as_millis() as i64;
                        if left <= 0 {
                            continue;
                        }
                        left
                    };
                    match cmd("RESTORE").arg(&e.key).arg(ttl).arg(&e.dump[..]).query_async::<()>(c).await {
                        Ok(()) => ok += 1,
                        Err(err) => {
                            let text = err.to_string().to_ascii_lowercase();
                            // 同名的键已经有了（删掉之后又建了一个）：不覆盖，跳过
                            if !text.contains("busykey") {
                                tracing::warn!("恢复键「{}」失败：{}", key_show(&e.key), err);
                            }
                        }
                    }
                }
                Ok(ok)
            })
        })
        .await?;
        Ok(json!({ "restored": restored, "total": total }))
    }


    /// 改名。新名字已经有键占着就不改：`RENAME` 会把那个键整个顶掉（它的值没了，没有任何提示），所以用 `RENAMENX`
    pub async fn key_rename(&self, conn_id: String, key: String, new_key: String) -> AppResult<()> {
        if new_key.trim().is_empty() {
            return Err(AppError::Invalid("新的键名不能为空".into()));
        }
        let (key, new_key) = (key_in(&key)?, key_in(&new_key)?);
        if key == new_key {
            return Ok(());
        }
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                match cmd("RENAMENX").arg(&key).arg(&new_key).query_async::<i64>(c).await {
                    Ok(1) => Ok(()),
                    Ok(_) => Err(AppError::Redis(format!("已经有一个叫「{}」的键了，没有改名。要用这个名字，先把原来那个键删掉或者改成别的名字", key_show(&new_key)))),
                    Err(e) => {
                        let text = e.to_string().to_ascii_lowercase();
                        if text.contains("no such key") {
                            Err(AppError::Redis(format!("键「{}」已经不在了（可能过期了，或者被别的程序删掉了），没有改名", key_show(&key))))
                        } else if text.contains("crossslot") {
                            Err(AppError::Redis(
                                "集群里改名要求新旧两个键名落在同一个槽位，这两个名字不在同一个槽位，没有改名。可以用花括号指定按哪一段算槽位，比如 {user}:a 和 {user}:b".into(),
                            ))
                        } else {
                            Err(redis_err(e))
                        }
                    }
                }
            })
        })
        .await
    }


    /// ttl 为 None 表示永不过期，否则为秒数
    pub async fn key_expire(&self, conn_id: String, key: String, ttl: Option<i64>) -> AppResult<()> {
        let key = key_in(&key)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                match ttl {
                    Some(0) | None => cmd("PERSIST").arg(&key).query_async::<()>(c).await.map_err(redis_err),
                    Some(secs) if secs > 0 => cmd("EXPIRE").arg(&key).arg(secs).query_async::<()>(c).await.map_err(redis_err),
                    Some(_) => Err(AppError::Invalid("过期时间必须是正数秒".into())),
                }
            })
        })
        .await
    }


    pub async fn string_set(&self, conn_id: String, key: String, value: String, ttl: Option<i64>) -> AppResult<()> {
        let key = key_in(&key)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                cmd("SET").arg(&key).arg(&value).query_async::<()>(c).await.map_err(redis_err)?;
                if let Some(secs) = ttl.filter(|s| *s > 0) {
                    cmd("EXPIRE").arg(&key).arg(secs).query_async::<()>(c).await.map_err(redis_err)?;
                }
                Ok(())
            })
        })
        .await
    }


    /// 保存字符串的值，过期时间原样留着（界面上只改了值、没动 TTL 那一格时走这里）。
    /// 原来保存时会把 TTL 重设成「打开这个键那一刻」的秒数：编辑了一分半钟再保存，本来只剩 30 秒的键又变回 120 秒
    pub async fn string_set_keep_ttl(&self, conn_id: String, key: String, value: String) -> AppResult<()> {
        let key = key_in(&key)?;
        with_conn(self, &conn_id, move |c| Box::pin(async move { set_keeping_ttl(c, &key, &value, true).await })).await
    }

    /// 同上，但不用 KEEPTTL：走老版本服务器（6.0 之前）的那条路。只给集成测试用
    #[cfg(test)]
    pub async fn string_set_keep_ttl_legacy(&self, conn_id: String, key: String, value: String) -> AppResult<()> {
        let key = key_in(&key)?;
        with_conn(self, &conn_id, move |c| Box::pin(async move { set_keeping_ttl(c, &key, &value, false).await })).await
    }

    /// `field` 和键名一样是编号（见 `key_in`）：字段名不是文本的也能改它的值
    pub async fn hash_set(&self, conn_id: String, key: String, field: String, value: String) -> AppResult<()> {
        let key = key_in(&key)?;
        let field = key_in(&field)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("HSET").arg(&key).arg(&field).arg(&value).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn hash_del(&self, conn_id: String, key: String, field: String) -> AppResult<()> {
        let key = key_in(&key)?;
        let field = key_in(&field)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("HDEL").arg(&key).arg(&field).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn list_push(&self, conn_id: String, key: String, value: String, left: bool) -> AppResult<()> {
        let key = key_in(&key)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                cmd(if left { "LPUSH" } else { "RPUSH" }).arg(&key).arg(&value).query_async::<()>(c).await.map_err(redis_err)
            })
        })
        .await
    }


    pub async fn list_set(&self, conn_id: String, key: String, index: i64, value: String) -> AppResult<()> {
        let key = key_in(&key)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("LSET").arg(&key).arg(index).arg(&value).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn list_remove(&self, conn_id: String, key: String, index: i64) -> AppResult<()> {
        let key = key_in(&key)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                // 用标记值 LSET 再 LREM，保证按下标删除且不影响其他元素
                let marker = format!("__qimen_removed_{}__", uuid::Uuid::new_v4());
                cmd("LSET").arg(&key).arg(index).arg(&marker).query_async::<()>(c).await.map_err(redis_err)?;
                cmd("LREM").arg(&key).arg(1).arg(&marker).query_async::<()>(c).await.map_err(redis_err)?;
                Ok(())
            })
        })
        .await
    }


    pub async fn set_add(&self, conn_id: String, key: String, member: String) -> AppResult<()> {
        let key = key_in(&key)?;
        let member = key_in(&member)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("SADD").arg(&key).arg(&member).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn set_remove(&self, conn_id: String, key: String, member: String) -> AppResult<()> {
        let key = key_in(&key)?;
        let member = key_in(&member)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("SREM").arg(&key).arg(&member).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn zset_add(&self, conn_id: String, key: String, member: String, score: f64) -> AppResult<()> {
        let key = key_in(&key)?;
        let member = key_in(&member)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("ZADD").arg(&key).arg(score).arg(&member).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn zset_remove(&self, conn_id: String, key: String, member: String) -> AppResult<()> {
        let key = key_in(&key)?;
        let member = key_in(&member)?;
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("ZREM").arg(&key).arg(&member).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    /// 保活 / 探测：发一个 PING，顺带报出现在读写的是哪几个节点（哨兵切了主节点之后界面跟着换）。
    /// 连接正忙（有别的命令在做）就跳过、回 `None`：那条命令自己会发现连接好不好。
    /// 等不到回应算连接断了——连接闲着的时候被防火墙 / NAT 悄悄丢掉的话，发出去的东西不会有任何回音
    pub async fn ping(&self, conn_id: String) -> AppResult<Option<Vec<String>>> {
        let session = self.get(&conn_id)?;
        let Ok(mut conn) = session.conn.try_lock() else { return Ok(None) };
        match tokio::time::timeout(PING_TIMEOUT, cmd("PING").query_async::<Value>(&mut *conn)).await {
            Ok(Ok(_)) => Ok(Some(conn.data_nodes())),
            Ok(Err(e)) => Err(match redis_err(e) {
                AppError::Timeout(_) => AppError::Ssh("Redis 没有回应，连接多半已经断了".into()),
                e => e,
            }),
            Err(_) => Err(AppError::Ssh(format!("Redis 在 {} 秒里没有回应，连接多半已经断了", PING_TIMEOUT.as_secs()))),
        }
    }

    /// 命令行：执行用户输入的一行命令（支持引号，按 shell 规则拆分）
    pub async fn exec(&self, conn_id: String, line: String, confirmed: bool) -> AppResult<J> {
        let args = split_command(&line)?;
        if args.is_empty() {
            return Err(AppError::Invalid("命令不能为空".into()));
        }
        // 判断是什么命令、该不该拦，看文本就够了；发给服务器的是原样的字节（参数里可以有 \xHH 写的二进制）
        let words: Vec<String> = args.iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect();
        let name = words[0].to_ascii_uppercase();
        if let Some(why) = console_refusal(&words) {
            return Err(AppError::Redis(why));
        }
        if !confirmed && self.is_protected(&conn_id)? && DANGEROUS.contains(&name.as_str()) {
            return Err(AppError::NeedsConfirm(format!("生产环境执行 {name} 需要确认")));
        }
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let mut command = cmd(&words[0]);
                for a in &args[1..] {
                    command.arg(a.as_slice());
                }
                let v: Value = command.query_async(c).await.map_err(redis_err)?;
                Ok(value_json(&v))
            })
        })
        .await
    }
}

// ---------------- Tauri 命令（薄封装） ----------------

#[tauri::command]
pub async fn redis_close(mgr: State<'_, RedisManager>, conn_id: String) -> AppResult<()> {
    mgr.close(conn_id).await
}
#[tauri::command]
pub async fn redis_select(mgr: State<'_, RedisManager>, conn_id: String, db: i64) -> AppResult<()> {
    mgr.select(conn_id, db).await
}
#[tauri::command]
pub async fn redis_dbsize(mgr: State<'_, RedisManager>, conn_id: String) -> AppResult<u64> {
    mgr.dbsize(conn_id).await
}
#[tauri::command]
pub async fn redis_scan(mgr: State<'_, RedisManager>, conn_id: String, cursor: u64, pattern: String, count: u32) -> AppResult<ScanPage> {
    mgr.scan(conn_id, cursor, pattern, count).await
}
#[tauri::command]
pub async fn redis_key_info(mgr: State<'_, RedisManager>, conn_id: String, key: String) -> AppResult<KeyInfo> {
    mgr.key_info(conn_id, key).await
}
#[tauri::command]
pub async fn redis_key_value(
    mgr: State<'_, RedisManager>,
    conn_id: String,
    key: String,
    filter: Option<String>,
    limit: Option<usize>,
    reverse: Option<bool>,
    tail: Option<bool>,
) -> AppResult<J> {
    mgr.key_value_upto(conn_id, key, filter, limit, reverse.unwrap_or(false), tail.unwrap_or(false)).await
}
/// 保活：`null` = 连接正忙、这次没问；否则是现在读写的节点
#[tauri::command]
pub async fn redis_ping(mgr: State<'_, RedisManager>, conn_id: String) -> AppResult<Option<Vec<String>>> {
    mgr.ping(conn_id).await
}

#[tauri::command]
pub async fn redis_key_create(mgr: State<'_, RedisManager>, conn_id: String, key: String, kind: String, value: J, ttl: Option<i64>) -> AppResult<()> {
    mgr.key_create(conn_id, key, kind, value, ttl).await
}

#[tauri::command]
pub async fn redis_keys_preview(mgr: State<'_, RedisManager>, conn_id: String, pattern: String, limit: u32) -> AppResult<J> {
    mgr.keys_preview(conn_id, pattern, limit).await
}

#[tauri::command]
pub async fn redis_keys_delete(mgr: State<'_, RedisManager>, conn_id: String, keys: Vec<String>, group: Option<String>) -> AppResult<u64> {
    mgr.keys_delete(conn_id, keys, group).await
}
#[tauri::command]
pub async fn redis_key_delete(mgr: State<'_, RedisManager>, conn_id: String, key: String, group: Option<String>) -> AppResult<u64> {
    mgr.key_delete(conn_id, key, group).await
}
/// 撤销删除（`group` = 删除时给的组号）：把那一组键恢复回来
#[tauri::command]
pub async fn redis_undo_delete(mgr: State<'_, RedisManager>, conn_id: String, group: String) -> AppResult<J> {
    mgr.undo_delete(conn_id, group).await
}
#[tauri::command]
pub async fn redis_key_rename(mgr: State<'_, RedisManager>, conn_id: String, key: String, new_key: String) -> AppResult<()> {
    mgr.key_rename(conn_id, key, new_key).await
}
#[tauri::command]
pub async fn redis_key_expire(mgr: State<'_, RedisManager>, conn_id: String, key: String, ttl: Option<i64>) -> AppResult<()> {
    mgr.key_expire(conn_id, key, ttl).await
}
#[tauri::command]
pub async fn redis_string_set(mgr: State<'_, RedisManager>, conn_id: String, key: String, value: String, ttl: Option<i64>, keep_ttl: Option<bool>) -> AppResult<()> {
    // keep_ttl：界面上没动 TTL 那一格——过期时间原样留着（不传的话和原来一样：按 ttl 重设，没给就是永久）
    if keep_ttl.unwrap_or(false) {
        mgr.string_set_keep_ttl(conn_id, key, value).await
    } else {
        mgr.string_set(conn_id, key, value, ttl).await
    }
}
#[tauri::command]
pub async fn redis_hash_set(mgr: State<'_, RedisManager>, conn_id: String, key: String, field: String, value: String) -> AppResult<()> {
    mgr.hash_set(conn_id, key, field, value).await
}
#[tauri::command]
pub async fn redis_hash_del(mgr: State<'_, RedisManager>, conn_id: String, key: String, field: String) -> AppResult<()> {
    mgr.hash_del(conn_id, key, field).await
}
#[tauri::command]
pub async fn redis_list_push(mgr: State<'_, RedisManager>, conn_id: String, key: String, value: String, left: bool) -> AppResult<()> {
    mgr.list_push(conn_id, key, value, left).await
}
#[tauri::command]
pub async fn redis_list_set(mgr: State<'_, RedisManager>, conn_id: String, key: String, index: i64, value: String) -> AppResult<()> {
    mgr.list_set(conn_id, key, index, value).await
}
#[tauri::command]
pub async fn redis_list_remove(mgr: State<'_, RedisManager>, conn_id: String, key: String, index: i64) -> AppResult<()> {
    mgr.list_remove(conn_id, key, index).await
}
#[tauri::command]
pub async fn redis_set_add(mgr: State<'_, RedisManager>, conn_id: String, key: String, member: String) -> AppResult<()> {
    mgr.set_add(conn_id, key, member).await
}
#[tauri::command]
pub async fn redis_set_remove(mgr: State<'_, RedisManager>, conn_id: String, key: String, member: String) -> AppResult<()> {
    mgr.set_remove(conn_id, key, member).await
}
#[tauri::command]
pub async fn redis_zset_add(mgr: State<'_, RedisManager>, conn_id: String, key: String, member: String, score: f64) -> AppResult<()> {
    mgr.zset_add(conn_id, key, member, score).await
}
#[tauri::command]
pub async fn redis_zset_remove(mgr: State<'_, RedisManager>, conn_id: String, key: String, member: String) -> AppResult<()> {
    mgr.zset_remove(conn_id, key, member).await
}
#[tauri::command]
pub async fn redis_exec(mgr: State<'_, RedisManager>, conn_id: String, line: String, confirmed: Option<bool>) -> AppResult<J> {
    mgr.exec(conn_id, line, confirmed.unwrap_or(false)).await
}

/// 命令行里不能执行的命令，返回拒绝的原因。
///
/// 命令行和界面共用一条连接，这些命令会把这条连接变成别的用途、或者一直占着它，之后界面上什么都做不了——
/// 在真的 redis-server 上试过：`SUBSCRIBE` 之后读键报「only (P|S)SUBSCRIBE … allowed in this context」，
/// `MONITOR` 之后报「Replica can't interact with the keyspace」，`MULTI` 之后界面发的命令全回 QUEUED，
/// `CLIENT REPLY OFF` 之后一直等不到回复。只能关掉标签重新打开
fn console_refusal(args: &[String]) -> Option<String> {
    const SHARED: &str = "命令行和界面共用一条连接";
    let name = args.first()?.to_ascii_uppercase();
    match name.as_str() {
        "SUBSCRIBE" | "PSUBSCRIBE" | "SSUBSCRIBE" | "UNSUBSCRIBE" | "PUNSUBSCRIBE" | "SUNSUBSCRIBE" => {
            Some(format!("{SHARED}，在这里订阅会让它只能收消息、别的什么都做不了，所以没有执行。订阅请用工具条上的「发布 / 订阅」"))
        }
        "MONITOR" | "SYNC" | "PSYNC" => Some(format!("{SHARED}，{name} 会让它变成一直往外吐数据的状态，界面就用不了了，所以没有执行")),
        "MULTI" | "EXEC" | "DISCARD" => Some(format!(
            "{SHARED}：界面每做一件事都会用它发命令，事务（MULTI … EXEC）会把这些命令也排进队里，所以在这里用不了。要一次原子地执行几条命令，可以用 EVAL 脚本"
        )),
        "QUIT" | "RESET" => Some(format!("{SHARED}，{name} 会把它断开、把登录状态和选的库清掉，所以没有执行。要断开连接，关掉这个标签就行")),
        "HELLO" => Some(format!("{SHARED}，HELLO 换了协议版本之后 Qimen 读不懂后面的回复，所以没有执行")),
        "CLIENT" if args.get(1).is_some_and(|a| a.eq_ignore_ascii_case("REPLY")) => Some(format!("{SHARED}，关掉回复之后界面等不到任何结果，会一直卡住，所以没有执行")),
        _ => blocking_refusal(&name, args),
    }
}

/// 会一直等到有数据才回的命令（BLPOP 这一类）：超时写 0（= 一直等）或者太长的不执行。
/// 它等着的时候，这条连接上别的命令都排在它后面，整个界面跟着卡住
fn blocking_refusal(name: &str, args: &[String]) -> Option<String> {
    const MAX_SECS: f64 = 20.0;
    let number = |a: Option<&String>| a.and_then(|a| a.parse::<f64>().ok());
    // 超时写在哪个参数上；写的是秒还是毫秒。参数不全、不是数字的不管（让服务器去报错）
    let secs = match name {
        "BLPOP" | "BRPOP" | "BRPOPLPUSH" | "BLMOVE" | "BZPOPMIN" | "BZPOPMAX" if args.len() > 2 => number(args.last())?,
        "BLMPOP" | "BZMPOP" => number(args.get(1))?,
        // 没写 BLOCK 的 XREAD 不等
        "XREAD" | "XREADGROUP" => number(args.get(args.iter().position(|a| a.eq_ignore_ascii_case("BLOCK"))? + 1))? / 1000.0,
        "WAIT" => number(args.get(2))? / 1000.0,
        "WAITAOF" => number(args.get(3))? / 1000.0,
        _ => return None,
    };
    if secs == 0.0 {
        Some(format!("这条 {name} 的超时写的是 0，意思是一直等到有数据为止。命令行和界面共用一条连接，它等着的时候整个界面都卡着，所以没有执行。把超时改成 {MAX_SECS:.0} 秒以内再试"))
    } else if secs > MAX_SECS {
        Some(format!("这条 {name} 最长要等 {secs:.0} 秒。命令行和界面共用一条连接，它等着的时候整个界面都卡着，所以没有执行。把超时改成 {MAX_SECS:.0} 秒以内再试"))
    } else {
        None
    }
}

/// 把一行命令拆成参数（和 redis-cli 一样）：单 / 双引号、反斜杠转义；双引号里 `\n \r \t` 和 `\xHH`（一个字节）。
/// 参数是字节不是文本：二进制的键名可以写成 `"\xff\xfecache"`（界面上「复制键名」给的就是这个写法）
pub fn split_command(line: &str) -> AppResult<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    let push = |cur: &mut Vec<u8>, ch: char| {
        let mut buf = [0u8; 4];
        cur.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    };
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if ch == '\\' && q == '"' {
                    match chars.next() {
                        Some('n') => cur.push(b'\n'),
                        Some('r') => cur.push(b'\r'),
                        Some('t') => cur.push(b'\t'),
                        // \xHH：后面正好跟着两位十六进制才算；不是的话照原来的规矩，反斜杠去掉、x 留着
                        Some('x') => {
                            let mut ahead = chars.clone();
                            match (ahead.next().and_then(|c| c.to_digit(16)), ahead.next().and_then(|c| c.to_digit(16))) {
                                (Some(hi), Some(lo)) => {
                                    cur.push((hi * 16 + lo) as u8);
                                    chars = ahead;
                                }
                                _ => cur.push(b'x'),
                            }
                        }
                        Some(other) => push(&mut cur, other),
                        None => {}
                    }
                } else {
                    push(&mut cur, ch);
                }
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    has = true;
                }
                '\\' => {
                    if let Some(n) = chars.next() {
                        push(&mut cur, n);
                        has = true;
                    }
                }
                c if c.is_whitespace() => {
                    if has {
                        out.push(std::mem::take(&mut cur));
                        has = false;
                    }
                }
                c => {
                    push(&mut cur, c);
                    has = true;
                }
            },
        }
    }
    if quote.is_some() {
        return Err(AppError::Invalid("引号没有闭合".into()));
    }
    if has {
        out.push(cur);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_console_refuses_commands_that_would_break_the_shared_connection() {
        let refused = |line: &str| console_refusal(&split_command(line).unwrap().iter().map(|a| String::from_utf8_lossy(a).into_owned()).collect::<Vec<_>>());
        // 会把这条连接变成别的用途的
        for (line, word) in [
            ("SUBSCRIBE news", "发布 / 订阅"),
            ("psubscribe n*", "发布 / 订阅"),
            ("MONITOR", "一直往外吐数据"),
            ("multi", "EVAL"),
            ("EXEC", "EVAL"),
            ("client reply off", "等不到任何结果"),
            ("RESET", "关掉这个标签"),
            ("quit", "关掉这个标签"),
            ("HELLO 3", "协议版本"),
        ] {
            let why = refused(line).unwrap_or_else(|| panic!("{line} 应该被拒绝"));
            assert!(why.contains(word) && why.contains("没有执行") || why.contains("用不了"), "{line}：{why}");
        }
        // 会一直等的：超时是 0、或者太长
        for line in ["BLPOP q 0", "brpop a b 0", "BLMOVE a b LEFT RIGHT 0", "BZPOPMIN z 0", "BLMPOP 0 1 q LEFT", "XREAD BLOCK 0 STREAMS s $", "xreadgroup GROUP g c block 0 STREAMS s >", "WAIT 1 0"] {
            assert!(refused(line).is_some_and(|w| w.contains("超时写的是 0")), "{line}");
        }
        assert!(refused("BLPOP q 3600").is_some_and(|w| w.contains("最长要等 3600 秒")));
        assert!(refused("XREAD BLOCK 60000 STREAMS s $").is_some_and(|w| w.contains("最长要等 60 秒")));
        // 别的照常：等得不久的、不等的、名字像但不是的、普通命令
        for line in ["BLPOP q 1", "BRPOP q 0.5", "XREAD COUNT 10 STREAMS s 0", "XREAD BLOCK 500 STREAMS s $", "WAIT 1 100", "CLIENT LIST", "CLIENT SETNAME x", "GET multi", "SET k SUBSCRIBE", "PUBLISH ch hello", "PUBSUB CHANNELS", "LPOP q", "BLPOP q", "BLPOP q abc"] {
            assert_eq!(refused(line), None, "{line}");
        }
    }

    #[test]
    fn splits_commands_like_a_shell() {
        let split = |line: &str| split_command(line).unwrap().into_iter().map(|a| String::from_utf8(a).expect("这几条都是文本")).collect::<Vec<_>>();
        assert_eq!(split("SET a b"), ["SET", "a", "b"]);
        assert_eq!(split("  SET   'hello world'  "), ["SET", "hello world"]);
        assert_eq!(split(r#"SET a "line\nnext""#), ["SET", "a", "line\nnext"]);
        assert_eq!(split(r#"GET a\ b"#), ["GET", "a b"]);
        assert_eq!(split("GET \"\""), ["GET", ""]);
        assert_eq!(split("SET 中文 '值 一'"), ["SET", "中文", "值 一"]);
        assert_eq!(split("   "), Vec::<String>::new());
        assert!(matches!(split_command("GET 'x"), Err(AppError::Invalid(_))));
        // 双引号里的 \xHH 是一个字节（二进制的键名就这么写）；单引号里、引号外面不认
        assert_eq!(split_command(r#"GET "\xff\xfecache:\x41""#).unwrap(), [b"GET".to_vec(), vec![0xff, 0xfe, b'c', b'a', b'c', b'h', b'e', b':', b'A']]);
        assert_eq!(split(r#"GET '\x41' \x41"#), ["GET", r"\x41", "x41"]);
        // 后面不是两位十六进制：和原来一样，反斜杠去掉
        assert_eq!(split(r#"GET "\xg1" "\x4" "a\\b" "say \"hi\"""#), ["GET", "xg1", "x4", r"a\b", r#"say "hi""#]);
    }

    #[test]
    fn key_names_survive_the_round_trip() {
        // 文本的键名：编号就是它自己，来回不变
        for name in ["user:1", "中文键", "a b", "", r"C:\temp", "tab\there", "emoji 🙂"] {
            assert_eq!(key_out(name.as_bytes()), name);
            assert_eq!(key_in(name).unwrap(), name.as_bytes());
            assert_eq!(key_show(name.as_bytes()), name);
        }
        // 不是 UTF-8 的：标记 + 十六进制，回来还是那几个字节（原来变成 �，回不去了）
        let raw = [0xff, 0xfe, b'c', b'a', b'c', b'h', b'e', b':', 0xe4, 0xb8, 0xad, b'\\', 0x00, 0xe4, 0xb8];
        let id = key_out(&raw);
        assert_eq!(id, "\u{1}hex:fffe63616368653ae4b8ad5c00e4b8");
        assert_eq!(key_in(&id).unwrap(), raw);
        // 给人看的写法：读得出来的字照常，别的字节 \xHH，反斜杠写成两个（才分得清哪个是原来就有的）
        assert_eq!(key_show(&raw), r"\xff\xfecache:中\\\x00\xe4\xb8");
        // 正好以标记开头的文本键：也走十六进制，不会和别的键混
        let odd = "\u{1}hex:zz";
        let id = key_out(odd.as_bytes());
        assert_ne!(id, odd);
        assert_eq!(key_in(&id).unwrap(), odd.as_bytes());
        // 写坏了的编号：拒绝，不去猜
        for bad in ["\u{1}hex:f", "\u{1}hex:zz", "\u{1}hex:ff中"] {
            assert!(matches!(key_in(bad), Err(AppError::Invalid(_))), "{bad:?}");
        }
        assert_eq!(key_in("\u{1}hex:").unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn scanned_keys_are_listed_once_and_stop_at_the_limit() {
        let page = |ks: &[&str]| ks.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        let (mut keys, mut seen) = (Vec::new(), std::collections::HashSet::new());
        // 第二页里又给了一次 a、b：不重复列
        assert!(!merge_keys(&mut keys, &mut seen, page(&["a", "b"]), 10));
        assert!(!merge_keys(&mut keys, &mut seen, page(&["b", "c", "a", "d"]), 10));
        assert_eq!(keys, ["a", "b", "c", "d"]);
        // 到数了：正好满的时候不算「还有更多」，再来一个新的才算；重复的不算新的
        let (mut keys, mut seen) = (Vec::new(), std::collections::HashSet::new());
        assert!(!merge_keys(&mut keys, &mut seen, page(&["a", "b", "a"]), 2));
        assert!(!merge_keys(&mut keys, &mut seen, page(&["b", "a"]), 2));
        assert!(merge_keys(&mut keys, &mut seen, page(&["a", "c", "d"]), 2));
        assert_eq!(keys, ["a", "b"]);
    }

    #[test]
    fn scan_pages_are_merged_without_repeats() {
        let b = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        // 成对的（HSCAN / ZSCAN）：第二页里又给了一次 f1，值跟着一起不要
        merge_scan_page(&mut out, &mut seen, vec![b("f1"), b("1"), b("f2"), b("2")], 2);
        merge_scan_page(&mut out, &mut seen, vec![b("f3"), b("3"), b("f1"), b("1"), b("f2"), b("2"), b("f4"), b("4")], 2);
        assert_eq!(out, vec![b("f1"), b("1"), b("f2"), b("2"), b("f3"), b("3"), b("f4"), b("4")]);
        // 值一样、名字不一样的都留着（去重只看名字）
        merge_scan_page(&mut out, &mut seen, vec![b("f5"), b("1")], 2);
        assert_eq!(out.len(), 10);
        // 单个的（SSCAN）
        let (mut out, mut seen) = (Vec::new(), std::collections::HashSet::new());
        merge_scan_page(&mut out, &mut seen, vec![b("a"), b("b"), b("a")], 1);
        merge_scan_page(&mut out, &mut seen, vec![b("b"), b("c")], 1);
        assert_eq!(out, vec![b("a"), b("b"), b("c")]);
    }

    #[test]
    fn filtered_zset_members_come_back_in_score_order() {
        let b = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let names = |v: Vec<Value>| v.into_iter().step_by(2).map(as_str).collect::<Vec<_>>();
        // ZSCAN 给的先后是乱的
        let flat = || vec![b("c"), b("3"), b("a"), b("-inf"), b("e"), b("inf"), b("b2"), b("1.5"), b("b1"), b("1.5"), b("d"), b("10")];
        assert_eq!(names(sort_by_score(flat(), false)), ["a", "b1", "b2", "c", "d", "e"]);
        assert_eq!(names(sort_by_score(flat(), true)), ["e", "d", "c", "b2", "b1", "a"]);
        // 分数跟着成员走
        assert_eq!(sort_by_score(vec![b("x"), b("2"), b("y"), b("1")], false), vec![b("y"), b("1"), b("x"), b("2")]);
        assert!(sort_by_score(Vec::new(), true).is_empty());
    }

    #[test]
    fn converts_values_for_json() {
        assert_eq!(value_json(&Value::Nil), J::Null);
        assert_eq!(value_json(&Value::Int(42)), json!(42));
        assert_eq!(value_json(&Value::Okay), json!("OK"));
        assert_eq!(value_json(&Value::BulkString(b"hi".to_vec())), json!("hi"));
        // 非 UTF-8 的二进制用十六进制表示
        assert_eq!(value_json(&Value::BulkString(vec![0xff, 0x00])), json!({ "$binaryHex": "ff00" }));
        assert_eq!(
            value_json(&Value::Array(vec![Value::Int(1), Value::BulkString(b"x".to_vec())])),
            json!([1, "x"])
        );
        assert_eq!(value_json(&Value::Boolean(true)), json!(true));
        assert_eq!(value_json(&Value::Double(1.5)), json!(1.5));
    }
}
