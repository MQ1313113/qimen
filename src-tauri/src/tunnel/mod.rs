//! SSH 隧道：本地端口转发，以及供 Redis / 数据库复用的共享 SSH 连接池。
//!
//! - [`start_forward`]：在本地监听一个端口，每个进来的 TCP 连接经 SSH 的 direct-tcpip 通道转到远端。
//!   终端会话里配置的端口转发、以及 [`TunnelManager::forward`] 都用它。
//! - [`TunnelManager`]：按 SSH 连接 ID 复用已建立的连接（同一台跳板机只登录一次），
//!   引用计数归零后再保留 60 秒，期间有新用户可直接复用，避免频繁重新登录（尤其是需要 OTP 的堡垒机）。

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::error::{AppError, AppResult};
use crate::ssh::client::Link;

const IDLE_LINGER: Duration = Duration::from_secs(60);
/// 单个转发连接打开远端通道的超时
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

/// 连接设置里的一条本地端口转发（存于 SSH 连接的 options.forwards）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForwardSpec {
    #[serde(default = "default_bind_host")]
    pub bind_host: String,
    pub bind_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
}

fn default_bind_host() -> String {
    "127.0.0.1".into()
}

impl ForwardSpec {
    pub fn label(&self) -> String {
        format!("{}:{} → {}:{}", self.bind_host, self.bind_port, self.remote_host, self.remote_port)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardStatus {
    pub label: String,
    pub local_port: Option<u16>,
    pub error: Option<String>,
}

/// 运行中的端口转发；丢弃即停止监听，并断开经它建立的所有连接
pub struct Forward {
    pub local_addr: SocketAddr,
    _tasks: JoinSet<()>,
}

fn bind_error(addr: &str, e: &std::io::Error) -> AppError {
    use std::io::ErrorKind as K;
    let msg = match e.kind() {
        K::AddrInUse => format!("本地端口 {addr} 已被占用"),
        K::PermissionDenied => format!("没有权限监听 {addr}（1024 以下端口可能需要管理员权限）"),
        K::AddrNotAvailable => format!("本机没有地址 {addr}"),
        _ => format!("无法监听 {addr}：{e}"),
    };
    AppError::Ssh(msg)
}

/// 开始本地端口转发。`bind_port` 为 0 时由系统分配空闲端口。
pub async fn start_forward(
    link: Arc<Link>,
    bind_host: &str,
    bind_port: u16,
    remote_host: String,
    remote_port: u16,
) -> AppResult<Forward> {
    let addr = format!("{bind_host}:{bind_port}");
    let listener = TcpListener::bind(&addr).await.map_err(|e| bind_error(&addr, &e))?;
    let local_addr = listener.local_addr()?;
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        // 每个转发连接放在这个集合里：监听任务结束时（Forward 被丢弃）一并中止
        let mut conns = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let Ok((mut tcp, peer)) = accepted else { continue };
                    let _ = tcp.set_nodelay(true);
                    let (link, host) = (link.clone(), remote_host.clone());
                    conns.spawn(async move {
                        let ch = tokio::time::timeout(
                            OPEN_TIMEOUT,
                            link.target().channel_open_direct_tcpip(
                                host.clone(),
                                remote_port as u32,
                                peer.ip().to_string(),
                                peer.port() as u32,
                            ),
                        )
                        .await;
                        let ch = match ch {
                            Ok(Ok(ch)) => ch,
                            Ok(Err(e)) => {
                                tracing::warn!("端口转发到 {host}:{remote_port} 失败：{}", AppError::from(e));
                                return;
                            }
                            Err(_) => {
                                tracing::warn!("端口转发到 {host}:{remote_port} 超时");
                                return;
                            }
                        };
                        let mut stream = ch.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
                    });
                }
                // 回收已结束的连接，避免集合无限增长
                Some(_) = conns.join_next(), if !conns.is_empty() => {}
            }
            if link.is_closed() {
                break;
            }
        }
    });
    Ok(Forward { local_addr, _tasks: tasks })
}

/// 按配置启动一组端口转发。单条失败不影响其他条目。
pub async fn start_forwards(link: Arc<Link>, specs: &[ForwardSpec]) -> (Vec<Forward>, Vec<ForwardStatus>) {
    let mut running = Vec::new();
    let mut statuses = Vec::new();
    for s in specs {
        let label = s.label();
        if s.remote_host.trim().is_empty() || s.remote_port == 0 {
            statuses.push(ForwardStatus { label, local_port: None, error: Some("远程地址不完整".into()) });
            continue;
        }
        match start_forward(link.clone(), &s.bind_host, s.bind_port, s.remote_host.trim().to_string(), s.remote_port)
            .await
        {
            Ok(f) => {
                statuses.push(ForwardStatus { label, local_port: Some(f.local_addr.port()), error: None });
                running.push(f);
            }
            Err(e) => statuses.push(ForwardStatus { label, local_port: None, error: Some(e.to_string()) }),
        }
    }
    (running, statuses)
}

// ---------------- 共享连接池 ----------------

struct Slot {
    link: Option<Arc<Link>>,
    refs: usize,
    /// 每次引用归零都递增；延迟关闭任务据此判断期间是否被重新使用过
    generation: u64,
}

/// 共享连接的租约；丢弃时释放引用
pub struct LinkLease {
    pub link: Arc<Link>,
    conn_id: String,
    manager: Arc<PoolInner>,
}

impl Drop for LinkLease {
    fn drop(&mut self) {
        self.manager.release(&self.conn_id);
    }
}

/// 经共享连接建立的端口转发；持有它期间连接和转发都保持
#[allow(dead_code)] // M2 起由 Redis / 数据库连接使用
pub struct TunnelLease {
    pub local_port: u16,
    _forward: Forward,
    _link: LinkLease,
}

#[derive(Default)]
struct PoolInner {
    slots: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Slot>>>>,
}

impl PoolInner {
    fn slot(&self, conn_id: &str) -> Arc<tokio::sync::Mutex<Slot>> {
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        slots
            .entry(conn_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(Slot { link: None, refs: 0, generation: 0 })))
            .clone()
    }

    fn release(self: &Arc<Self>, conn_id: &str) {
        let slot = self.slot(conn_id);
        let me = self.clone();
        let id = conn_id.to_string();
        // Drop 不能 await：在运行时里异步处理
        tokio::spawn(async move {
            let generation = {
                let mut s = slot.lock().await;
                s.refs = s.refs.saturating_sub(1);
                if s.refs > 0 {
                    return;
                }
                s.generation += 1;
                s.generation
            };
            tokio::time::sleep(me.linger()).await;
            let mut s = slot.lock().await;
            if s.refs == 0
                && s.generation == generation
                && let Some(link) = s.link.take()
            {
                tracing::info!(conn = %id, "共享 SSH 连接空闲，已断开");
                link.disconnect().await;
            }
        });
    }

    fn linger(&self) -> Duration {
        #[cfg(test)]
        if let Some(d) = TEST_LINGER.get() {
            return *d;
        }
        IDLE_LINGER
    }
}

#[cfg(test)]
static TEST_LINGER: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();

#[derive(Clone, Default)]
pub struct TunnelManager {
    inner: Arc<PoolInner>,
}

#[allow(dead_code)] // M2 起由 Redis / 数据库连接使用
impl TunnelManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// 取得某个 SSH 连接的共享连接。已有可用连接则复用；否则调用 `connect` 建立。
    /// 同一连接的并发请求只会登录一次。
    pub async fn acquire<F, Fut>(&self, conn_id: &str, connect: F) -> AppResult<LinkLease>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = AppResult<Link>>,
    {
        let slot = self.inner.slot(conn_id);
        let mut s = slot.lock().await;
        let link = match &s.link {
            Some(l) if !l.is_closed() => l.clone(),
            _ => {
                let l = Arc::new(connect().await?);
                s.link = Some(l.clone());
                l
            }
        };
        s.refs += 1;
        Ok(LinkLease { link, conn_id: conn_id.to_string(), manager: self.inner.clone() })
    }

    /// 经 SSH 连接把 `remote_host:remote_port` 映射到本机 127.0.0.1 的随机端口
    pub async fn forward<F, Fut>(
        &self,
        conn_id: &str,
        remote_host: &str,
        remote_port: u16,
        connect: F,
    ) -> AppResult<TunnelLease>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = AppResult<Link>>,
    {
        let lease = self.acquire(conn_id, connect).await?;
        let forward = start_forward(lease.link.clone(), "127.0.0.1", 0, remote_host.to_string(), remote_port).await?;
        Ok(TunnelLease { local_port: forward.local_addr.port(), _forward: forward, _link: lease })
    }

    /// 当前持有共享连接的连接 ID（调试 / 状态显示用）
    pub async fn active(&self) -> Vec<(String, usize)> {
        let slots: Vec<_> = {
            let m = self.inner.slots.lock().unwrap_or_else(|p| p.into_inner());
            m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        let mut out = Vec::new();
        for (id, slot) in slots {
            let s = slot.lock().await;
            if s.link.as_ref().is_some_and(|l| !l.is_closed()) {
                out.push((id, s.refs));
            }
        }
        out
    }
}

#[cfg(test)]
pub fn set_test_linger(d: Duration) {
    let _ = TEST_LINGER.set(d);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_spec_defaults_and_label() {
        let s: ForwardSpec = serde_json::from_value(serde_json::json!({
            "bindPort": 13306, "remoteHost": "10.0.0.5", "remotePort": 3306
        }))
        .unwrap();
        assert_eq!(s.bind_host, "127.0.0.1");
        assert_eq!(s.label(), "127.0.0.1:13306 → 10.0.0.5:3306");
    }

    #[test]
    fn bind_error_messages() {
        let e = bind_error("127.0.0.1:80", &std::io::Error::from(std::io::ErrorKind::AddrInUse));
        assert!(e.to_string().contains("已被占用"));
    }
}
