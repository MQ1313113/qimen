//! Redis 客户端（M2）：会话管理、SCAN 浏览、类型化读写、命令行。
//!
//! 一个连接 ID 对应一个会话；会话里持有 `ConnectionManager`（断线自动重连）
//! 和可选的 SSH 隧道租约（经 `TunnelManager`，与终端共享同一套跳板逻辑）。
//! 所有命令串行执行：SELECT 会改变共享连接的状态，串行能保证库切换和读写不互相干扰。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
/// 单次取值最多取多少条（Hash / List / Set / ZSet / Stream），避免大 key 卡住界面
const VALUE_LIMIT: usize = 1000;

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
async fn set_keeping_ttl(c: &mut Conn, key: &str, value: &str, keepttl: bool) -> AppResult<()> {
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
                let (cursor, keys) = c.scan(cursor, &pattern, count).await?;
                Ok(ScanPage { cursor, keys })
            })
        })
        .await
    }


    pub async fn key_info(&self, conn_id: String, key: String) -> AppResult<KeyInfo> {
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
    pub async fn key_value(&self, conn_id: String, key: String, filter: Option<String>) -> AppResult<J> {
        let filter = filter.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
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
                /// 收集到超过 `cap` 条就停（多出来的那部分用来判断是否截断）
                async fn scan_collect(c: &mut Conn, scan: &str, key: &str, filter: Option<&str>, cap: usize) -> AppResult<Vec<Value>> {
                    let mut out = Vec::new();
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
                            out.extend(ms)
                        }
                        cur = as_str(items.pop().unwrap_or(Value::Int(0))).parse().unwrap_or(0);
                        if cur == 0 || out.len() > cap {
                            break;
                        }
                    }
                    Ok(out)
                }
                let glob = filter.as_ref().map(|f| if f.contains('*') || f.contains('?') { f.clone() } else { format!("*{f}*") });
                let (v, truncated): (Value, bool) = match kind.as_str() {
                    "none" => (Value::Nil, false),
                    "string" => (cmd("GET").arg(&key).query_async(c).await.map_err(redis_err)?, false),
                    "hash" => {
                        // HSCAN 返回 [字段, 值, 字段, 值…] 的平铺数组
                        let mut flat = scan_collect(c, "HSCAN", &key, glob.as_deref(), VALUE_LIMIT * 2).await?;
                        let tr = flat.len() > VALUE_LIMIT * 2;
                        flat.truncate(VALUE_LIMIT * 2);
                        (Value::Array(flat), tr)
                    }
                    "list" => {
                        // 列表不在这里筛选：界面上「修改 / 删除」是按下标做的（LSET / 按下标删），
                        // 筛掉一部分之后剩下的行重新从 0 编号，改的、删的就成了另一个元素。筛选由界面在编好号之后做
                        let all: Value = cmd("LRANGE").arg(&key).arg(0).arg((VALUE_LIMIT - 1) as i64).query_async(c).await.map_err(redis_err)?;
                        (all, total.unwrap_or(0) > VALUE_LIMIT as i64)
                    }
                    "set" => {
                        let mut out = scan_collect(c, "SSCAN", &key, glob.as_deref(), VALUE_LIMIT).await?;
                        let tr = out.len() > VALUE_LIMIT;
                        out.truncate(VALUE_LIMIT);
                        (Value::Array(out), tr)
                    }
                    "zset" => {
                        if glob.is_some() {
                            // ZSCAN 返回 [成员, 分数…]
                            let mut flat = scan_collect(c, "ZSCAN", &key, glob.as_deref(), VALUE_LIMIT * 2).await?;
                            let tr = flat.len() > VALUE_LIMIT * 2;
                            flat.truncate(VALUE_LIMIT * 2);
                            (Value::Array(flat), tr)
                        } else {
                            let v: Value = cmd("ZRANGE").arg(&key).arg(0).arg((VALUE_LIMIT - 1) as i64).arg("WITHSCORES").query_async(c).await.map_err(redis_err)?;
                            (v, total.unwrap_or(0) > VALUE_LIMIT as i64)
                        }
                    }
                    "stream" => {
                        let v: Value = cmd("XRANGE").arg(&key).arg("-").arg("+").arg("COUNT").arg(100).query_async(c).await.map_err(redis_err)?;
                        (v, total.unwrap_or(0) > 100)
                    }
                    _ => (Value::Nil, false),
                };
                Ok(json!({ "type": kind, "ttl": ttl, "total": total, "truncated": truncated, "value": value_json(&v) }))
            })
        })
        .await
    }

    /// 新建键：按类型用一条命令写入；键已存在时拒绝（避免误覆盖）
    pub async fn key_create(&self, conn_id: String, key: String, kind: String, value: J, ttl: Option<i64>) -> AppResult<()> {
        if key.is_empty() {
            return Err(AppError::Invalid("键名不能为空".into()));
        }
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let exists: i64 = cmd("EXISTS").arg(&key).query_async(c).await.map_err(redis_err)?;
                if exists > 0 {
                    return Err(AppError::Invalid(format!("键「{key}」已存在")));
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
                let mut cur: u64 = 0;
                let mut more = false;
                loop {
                    let (next, page) = c.scan(cur, &pattern, 1000).await?;
                    for k in page {
                        if keys.len() >= limit {
                            more = true;
                            break;
                        }
                        keys.push(k);
                    }
                    cur = next;
                    if cur == 0 || more {
                        break;
                    }
                }
                Ok(json!({ "keys": keys, "more": more }))
            })
        })
        .await
    }

    /// 删除一组键（用 UNLINK 异步释放，老版本回退 DEL）。前端需已让用户确认。
    pub async fn keys_delete(&self, conn_id: String, keys: Vec<String>) -> AppResult<u64> {
        if keys.is_empty() {
            return Ok(0);
        }
        with_conn(self, &conn_id, move |c| Box::pin(async move { c.delete_keys(&keys).await })).await
    }

    /// 某个连接是否为生产环境（危险命令需确认）
    pub fn is_protected(&self, conn_id: &str) -> AppResult<bool> {
        Ok(self.get(conn_id)?.protected)
    }


    pub async fn key_delete(&self, conn_id: String, key: String) -> AppResult<u64> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("DEL").arg(&key).query_async(c).await.map_err(redis_err) })
        })
        .await
    }


    /// 改名。新名字已经有键占着就不改：`RENAME` 会把那个键整个顶掉（它的值没了，没有任何提示），所以用 `RENAMENX`
    pub async fn key_rename(&self, conn_id: String, key: String, new_key: String) -> AppResult<()> {
        if new_key.trim().is_empty() {
            return Err(AppError::Invalid("新的键名不能为空".into()));
        }
        if key == new_key {
            return Ok(());
        }
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                match cmd("RENAMENX").arg(&key).arg(&new_key).query_async::<i64>(c).await {
                    Ok(1) => Ok(()),
                    Ok(_) => Err(AppError::Redis(format!("已经有一个叫「{new_key}」的键了，没有改名。要用这个名字，先把原来那个键删掉或者改成别的名字"))),
                    Err(e) => {
                        let text = e.to_string().to_ascii_lowercase();
                        if text.contains("no such key") {
                            Err(AppError::Redis(format!("键「{key}」已经不在了（可能过期了，或者被别的程序删掉了），没有改名")))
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
        with_conn(self, &conn_id, move |c| Box::pin(async move { set_keeping_ttl(c, &key, &value, true).await })).await
    }

    /// 同上，但不用 KEEPTTL：走老版本服务器（6.0 之前）的那条路。只给集成测试用
    #[cfg(test)]
    pub async fn string_set_keep_ttl_legacy(&self, conn_id: String, key: String, value: String) -> AppResult<()> {
        with_conn(self, &conn_id, move |c| Box::pin(async move { set_keeping_ttl(c, &key, &value, false).await })).await
    }

    pub async fn hash_set(&self, conn_id: String, key: String, field: String, value: String) -> AppResult<()> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("HSET").arg(&key).arg(&field).arg(&value).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn hash_del(&self, conn_id: String, key: String, field: String) -> AppResult<()> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("HDEL").arg(&key).arg(&field).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn list_push(&self, conn_id: String, key: String, value: String, left: bool) -> AppResult<()> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                cmd(if left { "LPUSH" } else { "RPUSH" }).arg(&key).arg(&value).query_async::<()>(c).await.map_err(redis_err)
            })
        })
        .await
    }


    pub async fn list_set(&self, conn_id: String, key: String, index: i64, value: String) -> AppResult<()> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("LSET").arg(&key).arg(index).arg(&value).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn list_remove(&self, conn_id: String, key: String, index: i64) -> AppResult<()> {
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
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("SADD").arg(&key).arg(&member).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn set_remove(&self, conn_id: String, key: String, member: String) -> AppResult<()> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("SREM").arg(&key).arg(&member).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn zset_add(&self, conn_id: String, key: String, member: String, score: f64) -> AppResult<()> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("ZADD").arg(&key).arg(score).arg(&member).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn zset_remove(&self, conn_id: String, key: String, member: String) -> AppResult<()> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("ZREM").arg(&key).arg(&member).query_async::<()>(c).await.map_err(redis_err) })
        })
        .await
    }


    /// 命令行：执行用户输入的一行命令（支持引号，按 shell 规则拆分）
    pub async fn exec(&self, conn_id: String, line: String, confirmed: bool) -> AppResult<J> {
        let args = split_command(&line)?;
        if args.is_empty() {
            return Err(AppError::Invalid("命令不能为空".into()));
        }
        let name = args[0].to_ascii_uppercase();
        if !confirmed && self.is_protected(&conn_id)? && DANGEROUS.contains(&name.as_str()) {
            return Err(AppError::NeedsConfirm(format!("生产环境执行 {name} 需要确认")));
        }
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let mut command = cmd(&args[0]);
                for a in &args[1..] {
                    command.arg(a);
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
pub async fn redis_key_value(mgr: State<'_, RedisManager>, conn_id: String, key: String, filter: Option<String>) -> AppResult<J> {
    mgr.key_value(conn_id, key, filter).await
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
pub async fn redis_keys_delete(mgr: State<'_, RedisManager>, conn_id: String, keys: Vec<String>) -> AppResult<u64> {
    mgr.keys_delete(conn_id, keys).await
}
#[tauri::command]
pub async fn redis_key_delete(mgr: State<'_, RedisManager>, conn_id: String, key: String) -> AppResult<u64> {
    mgr.key_delete(conn_id, key).await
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

/// 把一行命令拆成参数：支持单/双引号和反斜杠转义
pub fn split_command(line: &str) -> AppResult<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut has = false;
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else if ch == '\\' && q == '"' {
                    if let Some(n) = chars.next() {
                        cur.push(match n {
                            'n' => '\n',
                            'r' => '\r',
                            't' => '\t',
                            other => other,
                        });
                    }
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    has = true;
                }
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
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
                    cur.push(c);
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
    fn splits_commands_like_a_shell() {
        assert_eq!(split_command("SET a b").unwrap(), ["SET", "a", "b"]);
        assert_eq!(split_command("  SET   'hello world'  ").unwrap(), ["SET", "hello world"]);
        assert_eq!(split_command(r#"SET a "line\nnext""#).unwrap(), ["SET", "a", "line\nnext"]);
        assert_eq!(split_command(r#"GET a\ b"#).unwrap(), ["GET", "a b"]);
        assert_eq!(split_command("GET \"\"").unwrap(), ["GET", ""]);
        assert_eq!(split_command("   ").unwrap(), Vec::<String>::new());
        assert!(matches!(split_command("GET 'x"), Err(AppError::Invalid(_))));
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
