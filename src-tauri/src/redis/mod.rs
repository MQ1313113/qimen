//! Redis 客户端（M2）：会话管理、SCAN 浏览、类型化读写、命令行。
//!
//! 一个连接 ID 对应一个会话；会话里持有 `ConnectionManager`（断线自动重连）
//! 和可选的 SSH 隧道租约（经 `TunnelManager`，与终端共享同一套跳板逻辑）。
//! 所有命令串行执行：SELECT 会改变共享连接的状态，串行能保证库切换和读写不互相干扰。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use redis::{cmd, ConnectionAddr, IntoConnectionInfo, RedisConnectionInfo, Value};
use serde::Serialize;
use serde_json::{json, Value as J};
use tauri::State;
use tokio::sync::Mutex as AsyncMutex;

use crate::commands::AppState;
use crate::error::{io_to_app, AppError, AppResult};
use crate::model::{ConnectionKind, SecretField};
use crate::ssh::client::{connect_chain, ConnectCtx};
use crate::ssh::SshManager;
use crate::tunnel::{TunnelLease, TunnelManager};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const CMD_TIMEOUT: Duration = Duration::from_secs(30);
/// 单次取值最多取多少条（Hash / List / Set / ZSet / Stream），避免大 key 卡住界面
const VALUE_LIMIT: usize = 1000;

type Conn = redis::aio::ConnectionManager;

#[cfg(all(test, unix))]
mod itest;

pub struct Session {
    conn: AsyncMutex<Conn>,
    /// 经 SSH 隧道时持有租约；连接断开或会话关闭时自动释放
    _tunnel: Option<TunnelLease>,
}

#[derive(Default)]
pub struct RedisManager {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    tunnels: Arc<TunnelManager>,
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

    fn remove(&self, conn_id: &str) {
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
}

fn redis_err(e: redis::RedisError) -> AppError {
    let text = e.to_string();
    let lower = text.to_ascii_lowercase();
    if e.is_timeout() {
        return AppError::Timeout(format!("Redis 响应超时（{text}）"));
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
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<zeroize::Zeroizing<String>>,
    pub db: i64,
    pub tls: bool,
}

/// 建立 Redis 会话。`tunnel` 不为空时实际连本地转发端口。
pub async fn open_session(spec: &RedisSpec, tunnel: Option<TunnelLease>) -> AppResult<(Session, RedisInfo)> {
    let (host, port) = match &tunnel {
        Some(t) => ("127.0.0.1".to_string(), t.local_port),
        None => (spec.host.trim().to_string(), spec.port),
    };
    let addr = if spec.tls {
        ConnectionAddr::TcpTls { host, port, insecure: false, tls_params: None }
    } else {
        ConnectionAddr::Tcp(host, port)
    };
    let mut auth = RedisConnectionInfo::default().set_db(spec.db);
    if !spec.username.trim().is_empty() {
        auth = auth.set_username(spec.username.trim());
    }
    if let Some(p) = spec.password.as_deref() {
        auth = auth.set_password(p);
    }
    let info = ConnectionAddr::into_connection_info(addr).map_err(redis_err)?.set_redis_settings(auth);
    let client = redis::Client::open(info).map_err(redis_err)?;
    let conn = tokio::time::timeout(CONNECT_TIMEOUT, Conn::new(client))
        .await
        .map_err(|_| AppError::Timeout(format!("连接 Redis {}:{} 超时", spec.host, spec.port)))?
        .map_err(redis_err)?;

    // 先验证一下连接真的可用（认证错误在这里暴露），顺便拿版本和键数
    let mut c0 = conn.clone();
    let version = timed(async { cmd("INFO").arg("server").query_async::<String>(&mut c0).await.map_err(redis_err) })
        .await?
        .lines()
        .find_map(|l| l.strip_prefix("redis_version:").map(|v| v.trim().to_string()))
        .unwrap_or_default();
    let mut c1 = conn.clone();
    let db_size = timed(async { cmd("DBSIZE").query_async::<u64>(&mut c1).await.map_err(redis_err) }).await.unwrap_or(0);

    let via_tunnel = tunnel.is_some();
    let info = RedisInfo { version, db_size, db: spec.db, via_tunnel };
    Ok((Session { conn: AsyncMutex::new(conn), _tunnel: tunnel }, info))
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
    if c.kind != ConnectionKind::Redis {
        return Err(AppError::Invalid(format!("「{}」不是 Redis 连接", c.name)));
    }
    if c.host.trim().is_empty() {
        return Err(AppError::Invalid("Redis 主机地址不能为空".into()));
    }
    let mode = opt_str(&c, "mode");
    if mode == "cluster" || mode == "sentinel" {
        return Err(AppError::Invalid(format!(
            "{} 模式将在后续版本支持，当前请使用单机模式",
            if mode == "cluster" { "集群" } else { "哨兵" }
        )));
    }
    let password = if c.saved_secrets.contains(&SecretField::Password) {
        let vault = state.vault()?;
        state.store()?.get_secret(&vault, &c.id, SecretField::Password)?
    } else {
        None
    };
    let spec = RedisSpec {
        host: c.host.clone(),
        port: c.port.unwrap_or(6379),
        username: c.username.clone(),
        password,
        db: c.options.get("db").and_then(|v| v.as_i64()).unwrap_or(0).clamp(0, i64::from(i32::MAX)),
        tls: c.options.get("tls").and_then(|v| v.as_bool()).unwrap_or(false),
    };

    // 经 SSH 隧道：在本地开一个转发端口，Redis 客户端连 127.0.0.1
    let tunnel = match c.tunnel_id.as_deref() {
        Some(tid) => {
            let hops = crate::ssh::manager::resolve_chain(&state, tid)?;
            let ctx = ConnectCtx {
                session_id: format!("redis-tunnel-{conn_id}"),
                known_hosts: ssh.known_hosts.clone(),
                asker: ssh.asker.clone(),
                save_secret: None,
                progress: Arc::new(|_: String| {}),
            };
            Some(mgr.tunnels.forward(tid, &spec.host, spec.port, || connect_chain(&hops, &ctx)).await?)
        }
        None => None,
    };
    let (session, info) = open_session(&spec, tunnel).await?;
    mgr.put(&conn_id, Arc::new(session))?;
    tracing::info!(conn = %conn_id, db = info.db, via_tunnel = info.via_tunnel, "Redis 连接就绪");
    Ok(info)
}

// ---------------- 辅助 ----------------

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
                let v: Value = cmd("SCAN")
                    .arg(cursor)
                    .arg("MATCH")
                    .arg(&pattern)
                    .arg("COUNT")
                    .arg(count)
                    .query_async(c)
                    .await
                    .map_err(redis_err)?;
                let Value::Array(items) = v else {
                    return Err(AppError::Redis("SCAN 返回了意外的结果".into()));
                };
                let mut it = items.into_iter();
                let next = it.next().map(as_str).and_then(|s| s.parse().ok()).unwrap_or(0);
                let keys = match it.next() {
                    Some(Value::Array(ks)) => ks.into_iter().map(as_str).collect(),
                    _ => Vec::new(),
                };
                Ok(ScanPage { cursor: next, keys })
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
                Ok(KeyInfo { kind, ttl, encoding, len })
            })
        })
        .await
    }


    /// 按类型读取完整值（大 key 只取前 VALUE_LIMIT 条）
    pub async fn key_value(&self, conn_id: String, key: String) -> AppResult<J> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let info = {
                    let kind = as_str(cmd("TYPE").arg(&key).query_async::<Value>(c).await.map_err(redis_err)?);
                    (kind, cmd("TTL").arg(&key).query_async::<i64>(c).await.map_err(redis_err)?)
                };
                let (kind, ttl) = info;
                let v: Value = match kind.as_str() {
                    "none" => Value::Nil,
                    "string" => cmd("GET").arg(&key).query_async(c).await.map_err(redis_err)?,
                    "hash" => cmd("HGETALL").arg(&key).query_async(c).await.map_err(redis_err)?,
                    "list" => cmd("LRANGE").arg(&key).arg(0).arg((VALUE_LIMIT - 1) as i64).query_async(c).await.map_err(redis_err)?,
                    "set" => {
                        // SSCAN 循环取前 VALUE_LIMIT 个
                        let mut out = Vec::new();
                        let mut cur: u64 = 0;
                        loop {
                            let page: Value = cmd("SSCAN").arg(&key).arg(cur).arg("COUNT").arg(500).query_async(c).await.map_err(redis_err)?;
                            let Value::Array(mut items) = page else { break };
                            if items.len() != 2 { break }
                            let members = items.pop().unwrap_or(Value::Array(vec![]));
                            if let Value::Array(ms) = members { out.extend(ms) }
                            cur = as_str(items.pop().unwrap_or(Value::Int(0))).parse().unwrap_or(0);
                            if cur == 0 || out.len() >= VALUE_LIMIT { break }
                        }
                        out.truncate(VALUE_LIMIT);
                        Value::Array(out)
                    }
                    "zset" => cmd("ZRANGE").arg(&key).arg(0).arg((VALUE_LIMIT - 1) as i64).arg("WITHSCORES").query_async(c).await.map_err(redis_err)?,
                    "stream" => cmd("XRANGE").arg(&key).arg("-").arg("+").arg("COUNT").arg(100).query_async(c).await.map_err(redis_err)?,
                    _ => Value::Nil,
                };
                Ok(json!({ "type": kind, "ttl": ttl, "value": value_json(&v) }))
            })
        })
        .await
    }


    pub async fn key_delete(&self, conn_id: String, key: String) -> AppResult<u64> {
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("DEL").arg(&key).query_async(c).await.map_err(redis_err) })
        })
        .await
    }


    pub async fn key_rename(&self, conn_id: String, key: String, new_key: String) -> AppResult<()> {
        if new_key.trim().is_empty() {
            return Err(AppError::Invalid("新的键名不能为空".into()));
        }
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move { cmd("RENAME").arg(&key).arg(&new_key).query_async::<()>(c).await.map_err(redis_err) })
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
    pub async fn exec(&self, conn_id: String, line: String) -> AppResult<J> {
        let args = split_command(&line)?;
        if args.is_empty() {
            return Err(AppError::Invalid("命令不能为空".into()));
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
pub async fn redis_key_value(mgr: State<'_, RedisManager>, conn_id: String, key: String) -> AppResult<J> {
    mgr.key_value(conn_id, key).await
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
pub async fn redis_string_set(mgr: State<'_, RedisManager>, conn_id: String, key: String, value: String, ttl: Option<i64>) -> AppResult<()> {
    mgr.string_set(conn_id, key, value, ttl).await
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
pub async fn redis_exec(mgr: State<'_, RedisManager>, conn_id: String, line: String) -> AppResult<J> {
    mgr.exec(conn_id, line).await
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
