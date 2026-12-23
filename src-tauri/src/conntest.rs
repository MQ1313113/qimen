//! 连接对话框里的「测试连接」：用**还没保存**的设置真连一次，连上就断开，什么都不保存。
//!
//! - 凭据：对话框里刚填的优先；没填、且是在编辑已有连接、又没勾「清除」，就用已保存的那份（在后端解密，明文不回前端）。
//! - 经 SSH 隧道 / 跳板机的，隧道那一段用的是已保存的 SSH 连接；过程中的提问（主机指纹、密码、OTP）
//!   以会话 ID `conn-test-<testId>` 发给前端，由连接对话框里的 `PromptHost` 显示。
//! - SQLite 只读打开，文件不存在时不创建（正式打开才会新建）。

use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use tauri::State;
use zeroize::Zeroizing;

use crate::commands::AppState;
use crate::db::{self, DbManager, DbSpec};
use crate::error::{AppError, AppResult};
use crate::model::{Connection, ConnectionInput, ConnectionKind, DriverMode, SecretField};
use crate::redis::{self, Forwarder, RedisManager, RedisSpec};
use crate::ssh::SshManager;
use crate::ssh::client::{ConnectCtx, HopSpec, connect_chain};
use crate::ssh::manager::{hop_from_parts, resolve_chain};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TestOutcome {
    /// 给用户看的一句话，如「连接成功：MySQL 8.0.36」
    pub message: String,
    pub elapsed_ms: u64,
}

/// 用哪一份凭据：刚填的 > 已保存的（没勾清除时）> 没有
fn pick_secret(
    typed: Option<String>,
    cleared: bool,
    saved: impl FnOnce() -> AppResult<Option<Zeroizing<String>>>,
) -> AppResult<Option<Zeroizing<String>>> {
    match typed {
        Some(v) if !v.is_empty() => Ok(Some(Zeroizing::new(v))),
        _ if cleared => Ok(None),
        _ => saved(),
    }
}

/// SSH：登录成功即算通过，随后断开
pub async fn probe_ssh(hops: &[HopSpec], ctx: &ConnectCtx) -> AppResult<String> {
    let link = connect_chain(hops, ctx).await?;
    let route = link.route();
    link.disconnect().await;
    Ok(if hops.len() > 1 { format!("登录成功：{route}") } else { "登录成功".to_string() })
}

/// Redis：连上、认证通过、能执行命令。哨兵会连到当前主节点；集群会读到槽位分布并连上各主节点
pub async fn probe_redis(spec: &RedisSpec, forwarder: Option<Forwarder>) -> AppResult<String> {
    let (session, info) = redis::open_session_with(spec, forwarder, false).await?;
    drop(session);
    let via = if info.via_tunnel { "，经 SSH 隧道" } else { "" };
    let version = if info.version.is_empty() { String::new() } else { format!(" {}", info.version) };
    Ok(match info.mode.as_str() {
        "cluster" => format!("连接成功：Redis{version} 集群，{} 个主节点，共 {} 个键{via}", info.nodes.len(), info.db_size),
        "sentinel" => format!("连接成功：Redis{version}，当前主节点 {}，db{} 有 {} 个键{via}", info.nodes.join(""), info.db, info.db_size),
        _ => format!("连接成功：Redis{version}，db{} 有 {} 个键{via}", info.db, info.db_size),
    })
}

/// 数据库：连上并取到版本。`host` / `port` 是实际要连的地址（经隧道时是本地转发端口）
pub async fn probe_db(spec: &DbSpec, host: &str, port: u16, via_tunnel: bool) -> AppResult<String> {
    if spec.kind == ConnectionKind::Sqlite {
        return probe_sqlite(spec.database.as_deref().unwrap_or_default()).await;
    }
    let driver = db::open_driver(spec, host, port).await?;
    let ping = tokio::time::timeout(db::META_TIMEOUT, driver.ping()).await;
    driver.close().await;
    let (product, version, _) = ping.map_err(|_| AppError::Timeout("已连上，但读取服务器版本超时".into()))??;
    Ok(format!("连接成功：{product} {version}{}", if via_tunnel { "，经 SSH 隧道" } else { "" }))
}

async fn probe_sqlite(path: &str) -> AppResult<String> {
    let path = path.trim();
    if path.is_empty() {
        return Err(AppError::Invalid("SQLite 数据库文件路径不能为空".into()));
    }
    let p = std::path::Path::new(path);
    if p.is_dir() {
        return Err(AppError::Invalid("这个路径是文件夹，不是数据库文件".into()));
    }
    if !p.exists() {
        // 正式打开时会新建文件；测试不应该在磁盘上留下东西
        return match p.parent().filter(|d| !d.as_os_str().is_empty()) {
            Some(dir) if !dir.is_dir() => Err(AppError::Invalid(format!("文件不存在，所在文件夹也不存在：{}", dir.display()))),
            _ => Ok("文件还不存在：保存后第一次打开时会新建一个空数据库".into()),
        };
    }
    let driver = db::sqlite::SqliteDriver::connect(path, true).await?;
    // 只读打开一个不是数据库的文件也会成功，要真读一次才知道
    let ping = driver.ping().await;
    let tables = driver.tables("main").await;
    driver.close().await;
    let (product, version, _) = ping?;
    Ok(format!("打开成功：{product} {version}，{} 张表 / 视图", tables?.len()))
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn connection_test(
    state: State<'_, AppState>,
    ssh: State<'_, SshManager>,
    redis_mgr: State<'_, RedisManager>,
    db_mgr: State<'_, DbManager>,
    test_id: String,
    editing_id: Option<String>,
    input: ConnectionInput,
    password: Option<String>,
    passphrase: Option<String>,
    cleared: Option<Vec<SecretField>>,
) -> AppResult<TestOutcome> {
    let started = Instant::now();
    if input.port == Some(0) {
        return Err(AppError::Invalid("端口必须在 1–65535 之间".into()));
    }
    if input.driver_mode == DriverMode::Jdbc {
        return Err(AppError::Invalid("JDBC 驱动将在后续版本提供，暂时无法测试".into()));
    }
    let cleared = cleared.unwrap_or_default();
    let saved = |f: SecretField| -> AppResult<Option<Zeroizing<String>>> {
        let Some(id) = editing_id.as_deref() else { return Ok(None) };
        if !state.store()?.get_connection(id)?.saved_secrets.contains(&f) {
            return Ok(None);
        }
        let vault = state.vault()?;
        state.store()?.get_secret(&vault, id, f)
    };
    let password = pick_secret(password, cleared.contains(&SecretField::Password), || saved(SecretField::Password))?;
    let passphrase = pick_secret(passphrase, cleared.contains(&SecretField::Passphrase), || saved(SecretField::Passphrase))?;

    // 借用 Connection 的形状，复用正式连接时的参数解析（不落库）
    let draft = Connection {
        id: editing_id.clone().unwrap_or_default(),
        group_id: None,
        kind: input.kind,
        name: if input.name.trim().is_empty() { input.host.trim().to_string() } else { input.name.trim().to_string() },
        host: input.host.trim().to_string(),
        port: input.port,
        username: input.username.trim().to_string(),
        env: input.env,
        driver_mode: input.driver_mode,
        tunnel_id: input.tunnel_id.clone().filter(|t| !t.is_empty()),
        options: input.options.clone(),
        sort: 0,
        created_at: 0,
        updated_at: 0,
        saved_secrets: Vec::new(),
        deploy_project: None,
    };
    let ctx = ConnectCtx {
        session_id: format!("conn-test-{test_id}"),
        forwarded: None,
        known_hosts: ssh.known_hosts.clone(),
        asker: ssh.asker.clone(),
        save_secret: None,
        progress: Arc::new(|_: String| {}),
    };
    // 隧道 / 跳板这一段：已保存的 SSH 连接
    let via: Option<(String, Vec<HopSpec>)> = match draft.tunnel_id.as_deref() {
        Some(tid) => {
            if editing_id.as_deref() == Some(tid) {
                return Err(AppError::Invalid("不能把连接自己设成自己的跳板机".into()));
            }
            let hops = resolve_chain(&state, tid)?;
            if let Some(me) = editing_id.as_deref()
                && hops.iter().any(|h| h.conn_id.as_deref() == Some(me))
            {
                return Err(AppError::Invalid("跳板机设置成环（A 经由 B、B 又经由 A），请检查连接设置".into()));
            }
            Some((tid.to_string(), hops))
        }
        None => None,
    };

    let message = match draft.kind {
        ConnectionKind::Ssh => {
            if draft.host.is_empty() {
                return Err(AppError::Invalid("主机地址不能为空".into()));
            }
            let mut hops = via.map(|(_, h)| h).unwrap_or_default();
            hops.push(hop_from_parts(&draft, password, passphrase));
            probe_ssh(&hops, &ctx).await?
        }
        ConnectionKind::Redis => {
            let spec = redis::spec_from_connection(&draft, password)?;
            let forwarder = via.map(|(tid, hops)| redis::tunnel_forwarder(redis_mgr.tunnels.clone(), tid, hops, ctx.session_id.clone(), ctx.known_hosts.clone(), ctx.asker.clone()));
            probe_redis(&spec, forwarder).await?
        }
        _ => {
            let spec = db::spec_from_connection(&draft, password)?;
            let tunnel = match &via {
                Some((tid, hops)) if spec.kind != ConnectionKind::Sqlite => Some(db_mgr.tunnels.forward(tid, &spec.host, spec.port, || connect_chain(hops, &ctx)).await?),
                _ => None,
            };
            let (host, port) = match &tunnel {
                Some(t) => ("127.0.0.1".to_string(), t.local_port),
                None => (spec.host.clone(), spec.port),
            };
            probe_db(&spec, &host, port, tunnel.is_some()).await?
        }
    };
    Ok(TestOutcome { message, elapsed_ms: started.elapsed().as_millis() as u64 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_secret_wins_then_saved_unless_cleared() {
        let saved = || Ok(Some(Zeroizing::new("saved".to_string())));
        let get = |typed: Option<&str>, cleared: bool| pick_secret(typed.map(str::to_string), cleared, saved).unwrap().map(|z| z.to_string());
        assert_eq!(get(Some("typed"), false).as_deref(), Some("typed"));
        // 刚填的优先，哪怕同时勾了「清除」
        assert_eq!(get(Some("typed"), true).as_deref(), Some("typed"));
        assert_eq!(get(None, false).as_deref(), Some("saved"));
        // 空字符串等于没填
        assert_eq!(get(Some(""), false).as_deref(), Some("saved"));
        assert_eq!(get(None, true), None);
        // 勾了清除就不去读已保存的（不会为此弹钥匙串）
        let never = || -> AppResult<Option<Zeroizing<String>>> { panic!("不应读取已保存的凭据") };
        assert!(pick_secret(None, true, never).unwrap().is_none());
    }

    fn sqlite_spec(path: &str) -> DbSpec {
        DbSpec { kind: ConnectionKind::Sqlite, host: String::new(), port: 0, username: String::new(), password: None, database: Some(path.into()), tls: "prefer".into() }
    }

    #[tokio::test]
    async fn sqlite_probe_never_creates_files() {
        let dir = tempfile::tempdir().unwrap();
        // 不存在的文件：提示会新建，但测试本身不创建
        let missing = dir.path().join("new.db");
        let msg = probe_db(&sqlite_spec(missing.to_str().unwrap()), "", 0, false).await.unwrap();
        assert!(msg.contains("会新建"), "{msg}");
        assert!(!missing.exists(), "测试连接不应创建文件");
        // 文件夹不存在 / 路径是文件夹 / 路径为空
        let e = probe_db(&sqlite_spec(dir.path().join("nope/x.db").to_str().unwrap()), "", 0, false).await.unwrap_err();
        assert!(e.to_string().contains("文件夹也不存在"), "{e}");
        assert!(probe_db(&sqlite_spec(dir.path().to_str().unwrap()), "", 0, false).await.is_err());
        assert!(probe_db(&sqlite_spec("  "), "", 0, false).await.is_err());

        // 真的数据库：报版本和表数；只读打开，文件内容不变
        let real = dir.path().join("real.db");
        {
            let c = rusqlite::Connection::open(&real).unwrap();
            c.execute_batch("CREATE TABLE a (id INTEGER PRIMARY KEY); CREATE TABLE b (x TEXT); CREATE VIEW v AS SELECT * FROM a;").unwrap();
        }
        let before = std::fs::read(&real).unwrap();
        let msg = probe_db(&sqlite_spec(real.to_str().unwrap()), "", 0, false).await.unwrap();
        assert!(msg.starts_with("打开成功：SQLite 3.") && msg.contains("3 张表"), "{msg}");
        assert_eq!(std::fs::read(&real).unwrap(), before);

        // 不是数据库的文件：要报错，不能说成功
        let junk = dir.path().join("junk.db");
        let text = b"this is definitely not a sqlite database file, just some text....";
        std::fs::write(&junk, text).unwrap();
        let e = probe_db(&sqlite_spec(junk.to_str().unwrap()), "", 0, false).await.unwrap_err();
        assert!(!e.to_string().is_empty());
        assert_eq!(std::fs::read(&junk).unwrap(), text);
    }
}
