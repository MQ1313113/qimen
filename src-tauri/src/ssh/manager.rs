//! 会话管理与前端命令：打开 / 输入 / 调整大小 / 关闭 / 背压确认 / 回答提示。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use serde::Deserialize;
use tauri::ipc::{Channel as IpcChannel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::client::{self, AuthSpec, ConnectCtx, HopSpec, Link, SecretSaver};
use super::known_hosts::KnownHosts;
use super::prompt::{Answer, UiAsker};
use super::session::{self, CloseReason, Flow, Input, PtyOptions, SessionEvent};
use super::sftp;
use crate::commands::AppState;
use crate::error::{AppError, AppResult};
use crate::model::{Connection, ConnectionKind, SecretField};
use crate::tunnel::{self, ForwardSpec};

/// 跳板链最大层数（防止配置错误导致无限递归）
const MAX_HOPS: usize = 8;
const DEFAULT_KEEPALIVE_SECS: u64 = 30;

struct SessionHandle {
    input: mpsc::Sender<Input>,
    flow: Arc<Flow>,
    link: Arc<Mutex<Option<Arc<Link>>>>,
    abort: tokio::task::AbortHandle,
    encoding: String,
    /// 首次使用时打开，之后复用；会话结束随 handle 一起丢弃
    sftp: Arc<tokio::sync::Mutex<Option<Arc<sftp::SftpHandle>>>>,
}

pub struct SshManager {
    sessions: Mutex<HashMap<String, SessionHandle>>,
    pub asker: Arc<UiAsker>,
    pub known_hosts: Arc<KnownHosts>,
    transfers: sftp::Transfers,
}

impl SshManager {
    pub fn new(app: AppHandle, known_hosts_file: std::path::PathBuf) -> Self {
        Self {
            sessions: Default::default(),
            asker: Arc::new(UiAsker::new(app)),
            known_hosts: Arc::new(KnownHosts::new(known_hosts_file)),
            transfers: Default::default(),
        }
    }

    fn with<T>(&self, id: &str, f: impl FnOnce(&SessionHandle) -> T) -> AppResult<T> {
        let s = self.sessions.lock().map_err(|_| AppError::Internal("会话表锁已损坏".into()))?;
        s.get(id).map(f).ok_or_else(|| AppError::NotFound(format!("会话 {id}")))
    }

    fn remove(&self, id: &str) {
        if let Ok(mut s) = self.sessions.lock() {
            s.remove(id);
        }
    }

    /// 已连接会话的连接链（SFTP、同步目录复用）
    pub fn link(&self, id: &str) -> AppResult<Arc<Link>> {
        self.with(id, |h| h.link.lock().ok().and_then(|l| l.clone()))?
            .ok_or_else(|| AppError::Ssh("会话尚未连接".into()))
    }

    /// 取得（必要时打开）会话的 SFTP；SFTP 通道断了会重新打开
    async fn sftp(&self, id: &str) -> AppResult<Arc<sftp::SftpHandle>> {
        let (slot, encoding) = self.with(id, |h| (h.sftp.clone(), h.encoding.clone()))?;
        let link = self.link(id)?;
        let mut guard = slot.lock().await;
        if let Some(h) = guard.as_ref()
            && !link.is_closed()
            && h.session.canonicalize(".").await.is_ok()
        {
            return Ok(h.clone());
        }
        let h = Arc::new(sftp::open(&link, &encoding).await?);
        *guard = Some(h.clone());
        Ok(h)
    }
}

/// 连接设置里的端口转发列表；格式不对的条目跳过
/// 连接设置里的远程转发（存于 options.remoteForwards）
fn remote_forward_specs(c: &Connection) -> Vec<crate::tunnel::RemoteForwardSpec> {
    c.options
        .get("remoteForwards")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| serde_json::from_value(x.clone()).ok()).collect())
        .unwrap_or_default()
}

fn socks_spec(c: &Connection) -> Option<crate::tunnel::SocksSpec> {
    socks_of(&c.options)
}

/// 连接设置里的动态转发（options.socks：没启用是 null）
fn socks_of(options: &serde_json::Value) -> Option<crate::tunnel::SocksSpec> {
    let v = options.get("socks")?;
    if v.is_null() || v == &serde_json::Value::Bool(false) {
        return None;
    }
    // 端口是 0（界面上留空）= 让系统挑一个，实际用的端口在状态里显示。
    // 原来这里把 0 滤掉了：勾了「启用 SOCKS5 代理」、端口留空（界面上写着「留空则由系统分配」），结果是根本没启动、也不报错
    serde_json::from_value(v.clone()).ok()
}

fn forward_specs(c: &Connection) -> Vec<ForwardSpec> {
    c.options
        .get("forwards")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| serde_json::from_value(x.clone()).ok()).collect())
        .unwrap_or_default()
}

fn opt_str(c: &Connection, key: &str) -> String {
    c.options.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

/// 已保存连接 → 一跳的连接参数（按需解密凭据）
fn hop_from_connection(state: &AppState, c: &Connection) -> AppResult<HopSpec> {
    if c.kind != ConnectionKind::Ssh {
        return Err(AppError::Invalid(format!("「{}」不是 SSH 连接", c.name)));
    }
    let secret = |f: SecretField| -> AppResult<Option<Zeroizing<String>>> {
        if !c.saved_secrets.contains(&f) {
            return Ok(None);
        }
        let vault = state.vault()?;
        state.store()?.get_secret(&vault, &c.id, f)
    };
    // 只解密这种认证方式用得到的那一项
    let (password, passphrase) = match opt_str(c, "auth").as_str() {
        "key" => (None, secret(SecretField::Passphrase)?),
        "agent" => (None, None),
        _ => (secret(SecretField::Password)?, None),
    };
    let mut hop = hop_from_parts(c, password, passphrase);
    hop.conn_id = Some(c.id.clone());
    Ok(hop)
}

/// 连接设置 + 已经拿到手的凭据 → 一跳的连接参数。`conn_id` 留空（不触发「记住密码」），
/// 「测试连接」用它来测还没保存的设置。
pub fn hop_from_parts(c: &Connection, password: Option<Zeroizing<String>>, passphrase: Option<Zeroizing<String>>) -> HopSpec {
    let auth = match opt_str(c, "auth").as_str() {
        "key" => AuthSpec::Key { path: opt_str(c, "privateKeyPath"), passphrase },
        "agent" => AuthSpec::Agent,
        "interactive" => AuthSpec::Interactive { saved_password: password },
        _ => AuthSpec::Password { saved: password },
    };
    let keepalive = c.options.get("keepaliveSecs").and_then(|v| v.as_u64()).unwrap_or(DEFAULT_KEEPALIVE_SECS);
    HopSpec {
        conn_id: None,
        name: c.name.clone(),
        host: c.host.clone(),
        port: c.port.unwrap_or(22),
        username: if c.username.is_empty() { "root".into() } else { c.username.clone() },
        auth,
        keepalive_secs: keepalive,
    }
}

/// 只查跳板链本身有没有问题（成环、太长、中间有不是 SSH 的连接），**不读任何保存的密码**。
/// 给「只想知道能不能执行」的检查用：那种时候不该去碰系统凭据库
pub fn check_chain(state: &AppState, conn_id: &str) -> AppResult<()> {
    let mut seen = HashSet::new();
    let mut next = Some(conn_id.to_string());
    let mut hops = 0;
    while let Some(id) = next {
        if !seen.insert(id.clone()) {
            return Err(AppError::Invalid("跳板机设置成环（A 经由 B、B 又经由 A），请检查连接设置".into()));
        }
        if hops >= MAX_HOPS {
            return Err(AppError::Invalid(format!("跳板层数超过 {MAX_HOPS} 层")));
        }
        let c = state.store()?.get_connection(&id)?;
        if c.kind != ConnectionKind::Ssh {
            return Err(AppError::Invalid(format!("「{}」不是 SSH 连接", c.name)));
        }
        next = c.tunnel_id.clone();
        hops += 1;
    }
    Ok(())
}

/// 沿 tunnel_id 向上解析出完整跳板链（第一跳在前，目标在最后）
pub fn resolve_chain(state: &AppState, conn_id: &str) -> AppResult<Vec<HopSpec>> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut next = Some(conn_id.to_string());
    while let Some(id) = next {
        if !seen.insert(id.clone()) {
            return Err(AppError::Invalid("跳板机设置成环（A 经由 B、B 又经由 A），请检查连接设置".into()));
        }
        if chain.len() >= MAX_HOPS {
            return Err(AppError::Invalid(format!("跳板层数超过 {MAX_HOPS} 层")));
        }
        let c = state.store()?.get_connection(&id)?;
        next = c.tunnel_id.clone();
        chain.push(hop_from_connection(state, &c)?);
    }
    chain.reverse();
    Ok(chain)
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum OpenTarget {
    Saved {
        conn_id: String,
    },
    /// 快速连接（不保存）：密码在连接时询问
    Adhoc {
        host: String,
        port: Option<u16>,
        username: String,
    },
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn ssh_open(
    app: AppHandle,
    state: State<'_, AppState>,
    ssh: State<'_, SshManager>,
    session_id: String,
    target: OpenTarget,
    cols: u32,
    rows: u32,
    output: IpcChannel<InvokeResponseBody>,
) -> AppResult<()> {
    let (hops, encoding, forwards, remote_forwards, socks) = match &target {
        OpenTarget::Saved { conn_id } => {
            let hops = resolve_chain(&state, conn_id)?;
            let c = state.store()?.get_connection(conn_id)?;
            let enc = opt_str(&c, "encoding");
            (hops, if enc.is_empty() { "UTF-8".to_string() } else { enc }, forward_specs(&c), remote_forward_specs(&c), socks_spec(&c))
        }
        OpenTarget::Adhoc { host, port, username } => {
            if host.trim().is_empty() {
                return Err(AppError::Invalid("主机不能为空".into()));
            }
            let hop = HopSpec {
                conn_id: None,
                name: host.clone(),
                host: host.trim().to_string(),
                port: port.unwrap_or(22),
                username: if username.is_empty() { "root".into() } else { username.clone() },
                auth: AuthSpec::Password { saved: None },
                keepalive_secs: DEFAULT_KEEPALIVE_SECS,
            };
            (vec![hop], "UTF-8".to_string(), Vec::new(), Vec::new(), None)
        }
    };

    let event_name = format!("ssh://session/{session_id}");
    let emitter = app.clone();
    let events: Arc<dyn Fn(SessionEvent) + Send + Sync> = Arc::new(move |e| {
        let _ = emitter.emit(&event_name, e);
    });
    let saver_app = app.clone();
    let save_secret: SecretSaver = Arc::new(move |conn_id, field, value| {
        let st = saver_app.state::<AppState>();
        let r = st.vault().and_then(|v| st.store()?.set_secret(&v, conn_id, field, value));
        if let Err(e) = r {
            tracing::warn!("保存凭据失败：{e}");
        }
    });
    let progress_events = events.clone();
    // 远程转发：连接时就给 SSH 层这个路由器，服务器转回来的连接由它连到本机目标
    let router = tunnel::ForwardRouter::new();
    let ctx = ConnectCtx {
        session_id: session_id.clone(),
        forwarded: Some(router.clone()),
        known_hosts: ssh.known_hosts.clone(),
        asker: ssh.asker.clone(),
        save_secret: Some(save_secret),
        progress: Arc::new(move |m| progress_events(SessionEvent::Progress { message: m })),
    };

    let (tx, rx) = mpsc::channel(256);
    let flow = Arc::new(Flow::default());
    let link_slot: Arc<Mutex<Option<Arc<Link>>>> = Default::default();
    let download_dir = app.path().download_dir().unwrap_or_else(|_| std::env::temp_dir());
    let opts = PtyOptions {
        cols,
        rows,
        encoding: encoding.clone(),
        session_tag: session_id.clone(),
        download_dir,
        asker: ssh.asker.clone(),
    };

    // 内层任务做实际工作；外层任务等待它结束并汇报结果。
    // 内层 panic 或被中止（用户在连接阶段关闭标签）都只影响本会话。
    let inner = tokio::spawn({
        let (events, flow, link_slot) = (events.clone(), flow.clone(), link_slot.clone());
        let (router, remote_forwards, socks) = (router.clone(), remote_forwards.clone(), socks.clone());
        async move {
            let link = match client::connect_chain(&hops, &ctx).await {
                Ok(l) => Arc::new(l),
                Err(e) => return (CloseReason::Failed, e.to_string(), Some(e.code())),
            };
            if let Ok(mut s) = link_slot.lock() {
                *s = Some(link.clone());
            }
            // 端口转发与会话同生命周期：_running 在会话结束时丢弃，监听随之关闭
            let (mut running, mut items) = if forwards.is_empty() {
                (Vec::new(), Vec::new())
            } else {
                tunnel::start_forwards(link.clone(), &forwards).await
            };
            // 远程转发（服务器上监听 → 本机）和动态转发（本地 SOCKS5）
            let mut remote = Vec::new();
            if !remote_forwards.is_empty() {
                let (r, s) = tunnel::start_remote_forwards(link.clone(), &remote_forwards, &router).await;
                remote = r;
                items.extend(s);
            }
            let _socks = match &socks {
                None => None,
                Some(sp) => {
                    let label = sp.label();
                    match tunnel::start_socks(link.clone(), sp.bind_host.trim(), sp.bind_port).await {
                        Ok(f) => {
                            items.push(tunnel::ForwardStatus { label, local_port: Some(f.local_addr.port()), error: None, kind: "socks".into(), server_port: None });
                            Some(f)
                        }
                        Err(e) => {
                            items.push(tunnel::ForwardStatus { label, local_port: None, error: Some(e.to_string()), kind: "socks".into(), server_port: None });
                            None
                        }
                    }
                }
            };
            for it in items.iter().filter(|i| i.error.is_some()) {
                tracing::warn!("端口 / 转发 {} 启动失败：{:?}", it.label, it.error);
            }
            if !items.is_empty() {
                events(SessionEvent::Forwards { items });
            }
            // 远程转发的句柄也要活到会话结束（丢弃时会请服务器停止监听）
            let _remote = remote;
            running.append(&mut Vec::new());
            let r = session::run_shell(link.clone(), opts, output, events, flow, rx).await;
            link.disconnect().await;
            (r.0, r.1, None)
        }
    });
    let abort = inner.abort_handle();
    tokio::spawn({
        let (events, app, sid) = (events.clone(), app.clone(), session_id.clone());
        async move {
            let (reason, message, code) = match inner.await {
                Ok(r) => r,
                Err(e) if e.is_cancelled() => (CloseReason::Closed, "已取消".to_string(), None),
                Err(e) => {
                    tracing::error!(session = %sid, "会话任务异常：{e}");
                    (CloseReason::Failed, "内部错误，会话已结束（详情见日志）".to_string(), Some("internal"))
                }
            };
            tracing::info!(session = %sid, ?reason, "SSH 会话结束：{message}");
            events(SessionEvent::Closed { reason, message, code });
            app.state::<SshManager>().remove(&sid);
        }
    });

    let handle = SessionHandle { input: tx, flow, link: link_slot, abort, encoding, sftp: Default::default() };
    ssh.sessions.lock().map_err(|_| AppError::Internal("会话表锁已损坏".into()))?.insert(session_id, handle);
    Ok(())
}

#[tauri::command]
pub async fn ssh_write(ssh: State<'_, SshManager>, session_id: String, data: String) -> AppResult<()> {
    let tx = ssh.with(&session_id, |h| h.input.clone())?;
    tx.send(Input::Data(data.into_bytes())).await.map_err(|_| AppError::Ssh("会话已结束".into()))
}

#[tauri::command]
pub async fn ssh_resize(ssh: State<'_, SshManager>, session_id: String, cols: u32, rows: u32) -> AppResult<()> {
    let tx = ssh.with(&session_id, |h| h.input.clone())?;
    let _ = tx.try_send(Input::Resize { cols, rows });
    Ok(())
}

#[tauri::command]
pub async fn ssh_ack(ssh: State<'_, SshManager>, session_id: String, bytes: u64) -> AppResult<()> {
    // 会话已结束时静默忽略
    let _ = ssh.with(&session_id, |h| h.flow.ack(bytes));
    Ok(())
}

#[tauri::command]
pub async fn ssh_close(ssh: State<'_, SshManager>, session_id: String) -> AppResult<()> {
    let Ok((tx, connected, abort)) = ssh
        .with(&session_id, |h| (h.input.clone(), h.link.lock().map(|l| l.is_some()).unwrap_or(false), h.abort.clone()))
    else {
        return Ok(());
    };
    if connected {
        let _ = tx.send(Input::Close).await;
    } else {
        // 还在连接 / 等待用户输入：直接中止
        abort.abort();
    }
    Ok(())
}

#[tauri::command]
pub async fn ssh_answer(ssh: State<'_, SshManager>, prompt_id: String, answer: Answer) -> AppResult<bool> {
    Ok(ssh.asker.answer(&prompt_id, answer))
}

// ---------------- SFTP ----------------

#[tauri::command]
pub async fn sftp_home(ssh: State<'_, SshManager>, session_id: String) -> AppResult<String> {
    let h = ssh.sftp(&session_id).await?;
    sftp::home(&h).await
}

#[tauri::command]
pub async fn sftp_list(ssh: State<'_, SshManager>, session_id: String, path: String) -> AppResult<sftp::Listing> {
    let h = ssh.sftp(&session_id).await?;
    sftp::list(&h, &path).await
}

#[tauri::command]
pub async fn sftp_mkdir(ssh: State<'_, SshManager>, session_id: String, path: String) -> AppResult<()> {
    let h = ssh.sftp(&session_id).await?;
    sftp::mkdir(&h, &path).await
}

#[tauri::command]
pub async fn sftp_rename(ssh: State<'_, SshManager>, session_id: String, from: String, to: String) -> AppResult<()> {
    let h = ssh.sftp(&session_id).await?;
    sftp::rename(&h, &from, &to).await
}

#[tauri::command]
pub async fn sftp_remove(ssh: State<'_, SshManager>, session_id: String, path: String) -> AppResult<()> {
    let h = ssh.sftp(&session_id).await?;
    sftp::remove(&h, &path).await
}

#[tauri::command]
pub async fn sftp_chmod(ssh: State<'_, SshManager>, session_id: String, path: String, mode: u32) -> AppResult<()> {
    let h = ssh.sftp(&session_id).await?;
    sftp::chmod(&h, &path, mode).await
}

/// 启动一次传输；进度经 `progress` 推送。返回后立即开始，用 `transfer_id` 取消。
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn sftp_transfer(
    app: AppHandle,
    ssh: State<'_, SshManager>,
    session_id: String,
    transfer_id: String,
    direction: sftp::Direction,
    local: String,
    remote: String,
    on_exists: sftp::OnExists,
    progress: IpcChannel<sftp::TransferEvent>,
) -> AppResult<()> {
    let h = ssh.sftp(&session_id).await?;
    let req = sftp::TransferRequest { direction, local: std::path::PathBuf::from(local), remote, on_exists };
    let ch = progress.clone();
    let task = tokio::spawn(async move { sftp::run_transfer(h, req, ch).await });
    ssh.transfers.insert(transfer_id.clone(), task.abort_handle());
    tokio::spawn(async move {
        if let Err(e) = task.await
            && e.is_cancelled()
        {
            let _ = progress.send(sftp::TransferEvent::Cancelled { transferred: 0 });
        }
        app.state::<SshManager>().transfers.remove(&transfer_id);
    });
    Ok(())
}

#[tauri::command]
pub async fn sftp_cancel(ssh: State<'_, SshManager>, transfer_id: String) -> AppResult<bool> {
    Ok(ssh.transfers.cancel(&transfer_id))
}

/// 查询终端 shell 当前所在目录（不注入命令；仅 Linux 有效）
#[tauri::command]
pub async fn ssh_detect_cwd(ssh: State<'_, SshManager>, session_id: String) -> AppResult<Option<String>> {
    let link = ssh.link(&session_id)?;
    let encoding = ssh.with(&session_id, |h| h.encoding.clone())?;
    sftp::detect_cwd(&link, sftp::Names::new(&encoding), &session_id).await
}

/// 终端底部监控栏用：取一次服务器的运行状态（另开通道执行固定的只读脚本，不碰用户的 shell）
#[tauri::command]
pub async fn ssh_monitor(ssh: State<'_, SshManager>, session_id: String) -> AppResult<super::monitor::Sample> {
    let link = ssh.link(&session_id)?;
    super::monitor::sample(&link).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn socks_with_the_port_left_empty_still_starts() {
        // 没启用
        assert_eq!(socks_of(&json!({})), None);
        assert_eq!(socks_of(&json!({ "socks": null })), None);
        assert_eq!(socks_of(&json!({ "socks": false })), None);
        // 填了端口
        let s = socks_of(&json!({ "socks": { "bindHost": "0.0.0.0", "bindPort": 1080 } })).unwrap();
        assert_eq!((s.bind_host.as_str(), s.bind_port), ("0.0.0.0", 1080));
        // 勾了、端口留空（界面上写着「留空则由系统分配」）：端口是 0，照样启动——原来被当成没启用
        let s = socks_of(&json!({ "socks": { "bindHost": "127.0.0.1", "bindPort": 0 } })).unwrap();
        assert_eq!((s.bind_host.as_str(), s.bind_port), ("127.0.0.1", 0));
        // 写得不对的不启动
        assert_eq!(socks_of(&json!({ "socks": { "bindPort": "abc" } })), None);
    }
}
