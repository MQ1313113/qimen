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
    /// local / remote / socks
    pub kind: String,
    /// 远程转发：服务器上实际监听的端口
    #[serde(default)]
    pub server_port: Option<u32>,
}

/// 连接设置里的一条远程转发：在服务器上监听，把进来的连接转到本机
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RemoteForwardSpec {
    /// 在服务器上监听的地址（0.0.0.0 = 所有网卡，127.0.0.1 = 只有服务器自己能连）
    #[serde(default = "default_remote_bind")]
    pub bind_host: String,
    /// 服务器上监听的端口；0 = 交给服务器分配
    #[serde(default)]
    pub bind_port: u32,
    /// 本机的目标（通常是本机上的某个服务）
    #[serde(default = "default_local_host")]
    pub local_host: String,
    pub local_port: u16,
}

fn default_remote_bind() -> String {
    "127.0.0.1".into()
}
fn default_local_host() -> String {
    "127.0.0.1".into()
}

impl RemoteForwardSpec {
    pub fn label(&self) -> String {
        format!("服务器 {}:{} → 本机 {}:{}", self.bind_host, self.bind_port, self.local_host, self.local_port)
    }
}

/// 动态转发（SOCKS5）的设置
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SocksSpec {
    #[serde(default = "default_bind_host")]
    pub bind_host: String,
    /// 0 = 随机分配
    #[serde(default)]
    pub bind_port: u16,
}

impl SocksSpec {
    pub fn label(&self) -> String {
        format!("SOCKS5 {}:{}", self.bind_host, if self.bind_port == 0 { "<随机>".into() } else { self.bind_port.to_string() })
    }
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

// ---------------- 远程转发（服务器上监听 → 本机） ----------------

/// 服务器转发过来的连接交给谁：按服务器上的端口找到本机目标。
/// 连接建立时就给 SSH 层这个路由器，之后服务器每转来一个连接，这里都会收到。
#[derive(Default)]
pub struct ForwardRouter {
    /// (服务器端口, 本机地址, 本机端口)
    routes: Mutex<Vec<(u32, String, u16)>>,
}

impl ForwardRouter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn add(&self, port: u32, local_host: &str, local_port: u16) {
        if let Ok(mut r) = self.routes.lock() {
            r.push((port, local_host.to_string(), local_port));
        }
    }

    fn remove(&self, port: u32) {
        if let Ok(mut r) = self.routes.lock() {
            r.retain(|x| x.0 != port);
        }
    }

    fn target(&self, port: u32) -> Option<(String, u16)> {
        // 从后往前找：同一个连接上重新配置时，新的优先
        self.routes.lock().ok()?.iter().rev().find(|x| x.0 == port).map(|x| (x.1.clone(), x.2))
    }

    /// SSH 层收到 forwarded-tcpip 时调用：接受通道并连到本机目标；找不到对应配置就拒绝
    pub fn handle(&self, channel: russh::Channel<russh::client::Msg>, reply: russh::client::ChannelOpenHandle, connected_port: u32) {
        let Some((host, port)) = self.target(connected_port) else {
            tracing::warn!("服务器转来一个连接（端口 {connected_port}），但这个端口没有配置远程转发，已拒绝");
            tokio::spawn(async move { reply.reject(russh::ChannelOpenFailure::AdministrativelyProhibited).await });
            return;
        };
        tokio::spawn(async move {
            // 先连本机目标，连上了才接受通道：连不上就直接拒绝，服务器那边会立刻关掉这条连接，
            // 而不是先接受再默默丢掉（那样客户端会一直等）
            let tcp = match tokio::time::timeout(OPEN_TIMEOUT, tokio::net::TcpStream::connect(format!("{host}:{port}"))).await {
                Ok(Ok(t)) => t,
                other => {
                    let why = match other {
                        Ok(Err(e)) => e.to_string(),
                        Err(_) => "超时".into(),
                        _ => unreachable!(),
                    };
                    tracing::warn!("远程转发：连本机 {host}:{port} 失败：{why}");
                    reply.reject(russh::ChannelOpenFailure::ConnectFailed).await;
                    return;
                }
            };
            reply.accept().await;
            let mut tcp = tcp;
            let mut stream = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
        });
    }
}

/// 运行中的远程转发；丢弃时先从路由器上摘掉，再请服务器停止监听
pub struct RemoteForward {
    link: Arc<Link>,
    server_host: String,
    /// 服务器上实际监听的端口（请求 0 时由服务器分配）
    pub server_port: u32,
    router: Arc<ForwardRouter>,
}

impl Drop for RemoteForward {
    fn drop(&mut self) {
        self.router.remove(self.server_port);
        // Drop 不能 await：在运行时里异步取消
        let (link, host, port) = (self.link.clone(), self.server_host.clone(), self.server_port);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if tokio::time::timeout(Duration::from_secs(5), link.target().cancel_tcpip_forward(host, port)).await.is_err() {
                    tracing::warn!("取消远程转发（服务器端口 {port}）超时");
                }
            });
        }
    }
}

/// 在服务器上监听 `bind_host:bind_port`，把进来的连接转到本机 `local_host:local_port`。
/// `bind_port` 为 0 时服务器分配一个端口，实际端口在返回值里。
pub async fn start_remote_forward(
    link: Arc<Link>,
    server_host: &str,
    server_port: u32,
    local_host: &str,
    local_port: u16,
    router: &Arc<ForwardRouter>,
) -> AppResult<RemoteForward> {
    if local_port == 0 {
        return Err(AppError::Invalid("远程转发要填本机的目标端口".into()));
    }
    if local_host.trim().is_empty() {
        return Err(AppError::Invalid("远程转发要填本机的目标地址".into()));
    }
    let granted = tokio::time::timeout(
        Duration::from_secs(15),
        link.target().tcpip_forward(server_host.to_string(), server_port),
    )
    .await
    .map_err(|_| AppError::Timeout("服务器没有回应「开启远程转发」的请求".into()))?
    .map_err(|e| {
        let text = e.to_string();
        let lower = text.to_ascii_lowercase();
        // OpenSSH 对「不允许转发」和「绑定端口失败」都只回一个笼统的拒绝，只能按经验归类
        if lower.contains("administratively prohibited") || lower.contains("prohibited") || lower.contains("rejected by the other party") {
            AppError::Ssh(format!("服务器拒绝开启远程转发：sshd 配置里 AllowTcpForwarding 可能关了，或 GatewayPorts 不允许监听这个地址（服务器原话：{text}）"))
        } else if lower.contains("bind") {
            AppError::Ssh(format!("服务器无法在 {server_host}:{server_port} 上监听：{text}（端口被占用，或不允许监听这个地址）"))
        } else {
            AppError::Ssh(format!("服务器拒绝开启远程转发：{text}"))
        }
    })?;
    // 服务器可以分配不同的端口（请求 0 时）
    let port = if granted == 0 { server_port } else { granted };
    if port == 0 {
        return Err(AppError::Ssh("服务器接受了请求，但没有告诉实际监听的端口".into()));
    }
    router.add(port, local_host.trim(), local_port);
    Ok(RemoteForward { link, server_host: server_host.to_string(), server_port: port, router: router.clone() })
}

/// 按配置启动一组远程转发。单条失败不影响其他条目。
pub async fn start_remote_forwards(link: Arc<Link>, specs: &[RemoteForwardSpec], router: &Arc<ForwardRouter>) -> (Vec<RemoteForward>, Vec<ForwardStatus>) {
    let mut running = Vec::new();
    let mut statuses = Vec::new();
    for s in specs {
        let label = s.label();
        if s.local_port == 0 {
            statuses.push(ForwardStatus { label, local_port: None, error: Some("本机目标端口不能为空".into()), kind: "remote".into(), server_port: None });
            continue;
        }
        match start_remote_forward(link.clone(), s.bind_host.trim(), s.bind_port, &s.local_host, s.local_port, router).await {
            Ok(f) => {
                let label = format!("服务器 {}:{} → 本机 {}:{}", s.bind_host.trim(), f.server_port, s.local_host.trim(), s.local_port);
                statuses.push(ForwardStatus { label, local_port: None, error: None, kind: "remote".into(), server_port: Some(f.server_port) });
                running.push(f);
            }
            Err(e) => statuses.push(ForwardStatus { label, local_port: None, error: Some(e.to_string()), kind: "remote".into(), server_port: None }),
        }
    }
    (running, statuses)
}

// ---------------- 动态转发（SOCKS5） ----------------

/// SOCKS5 的握手 / 请求解析。返回解析好的结果或要回给客户端的错误码（第 2 个参数）。
/// 只做 CONNECT（TCP），不支持 BIND 和 UDP 中转。
pub mod socks {
    /// 解析客户端的第一段：`05 NMETHODS METHODS…`，返回选定的方法（0x00 = 无需认证，0xFF = 没有可接受的方法）
    pub fn greeting(buf: &[u8]) -> Result<u8, &'static str> {
        if buf.len() < 2 || buf[0] != 5 {
            return Err("不是 SOCKS5 客户端");
        }
        let n = buf[1] as usize;
        if buf.len() < 2 + n {
            return Err("握手数据不完整");
        }
        Ok(if buf[2..2 + n].contains(&0) { 0 } else { 0xFF })
    }

    /// IPv6 的 8 段 → 标准写法（RFC 5952）：连续的全零段（至少两段）压缩成 `::`
    pub fn fmt_ipv6(seg: [u16; 8]) -> String {
        let (mut best_start, mut best_len, mut run_start, mut run_len) = (0usize, 0usize, 0usize, 0usize);
        for (i, x) in seg.iter().enumerate() {
            if *x == 0 {
                if run_len == 0 {
                    run_start = i;
                }
                run_len += 1;
                if run_len > best_len {
                    best_start = run_start;
                    best_len = run_len;
                }
            } else {
                run_len = 0;
            }
        }
        let hex: Vec<String> = seg.iter().map(|x| format!("{x:x}")).collect();
        if best_len < 2 {
            return hex.join(":");
        }
        let head = hex[..best_start].join(":");
        let tail = hex[best_start + best_len..].join(":");
        format!("{head}::{tail}")
    }

    /// 解析连接请求：`05 01 00 ATYP ADDR PORT`。返回 (目标主机, 端口)；`Err((错误码, 说明))` 是要回给客户端的失败
    pub fn request(buf: &[u8]) -> Result<(String, u16), (u8, &'static str)> {
        if buf.len() < 4 || buf[0] != 5 {
            return Err((1, "请求格式不对"));
        }
        // 1 = CONNECT；2 = BIND，3 = UDP ASSOCIATE
        if buf[1] != 1 {
            return Err((7, "只支持 CONNECT"));
        }
        let (host, rest) = match buf[3] {
            1 => {
                if buf.len() < 4 + 4 + 2 {
                    return Err((1, "请求数据不完整"));
                }
                (format!("{}.{}.{}.{}", buf[4], buf[5], buf[6], buf[7]), &buf[8..])
            }
            3 => {
                let n = buf.get(4).copied().unwrap_or(0) as usize;
                if buf.len() < 5 + n + 2 {
                    return Err((1, "请求数据不完整"));
                }
                let host = String::from_utf8_lossy(&buf[5..5 + n]).into_owned();
                (host, &buf[5 + n..])
            }
            4 => {
                if buf.len() < 4 + 16 + 2 {
                    return Err((1, "请求数据不完整"));
                }
                let mut seg = [0u16; 8];
                for (i, x) in seg.iter_mut().enumerate() {
                    *x = u16::from_be_bytes([buf[4 + i * 2], buf[5 + i * 2]]);
                }
                (fmt_ipv6(seg), &buf[20..])
            }
            _ => return Err((8, "不支持的地址类型")),
        };
        if host.is_empty() {
            return Err((1, "目标主机为空"));
        }
        let port = u16::from_be_bytes([rest[0], rest[1]]);
        if port == 0 {
            return Err((1, "目标端口为空"));
        }
        Ok((host, port))
    }

    /// 成功回应（绑定地址写成 0.0.0.0:0，客户端不关心）
    pub fn ok_reply() -> [u8; 10] {
        [5, 0, 0, 1, 0, 0, 0, 0, 0, 0]
    }

    /// 失败回应
    pub fn err_reply(code: u8) -> [u8; 10] {
        [5, code, 0, 1, 0, 0, 0, 0, 0, 0]
    }
}

/// 开始动态转发（SOCKS5）：在本机监听 `bind_host:bind_port`，每个连接经 SSH 连到客户端要的地址
pub async fn start_socks(link: Arc<Link>, bind_host: &str, bind_port: u16) -> AppResult<Forward> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = format!("{bind_host}:{bind_port}");
    let listener = TcpListener::bind(&addr).await.map_err(|e| bind_error(&addr, &e))?;
    let local_addr = listener.local_addr()?;
    let mut tasks = JoinSet::new();
    tasks.spawn(async move {
        let mut conns = JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let Ok((mut tcp, peer)) = accepted else { continue };
                    let _ = tcp.set_nodelay(true);
                    let link = link.clone();
                    conns.spawn(async move {
                        // SOCKS5 握手：先回方法，再读请求，然后经 SSH 连过去
                        let mut head = [0u8; 2];
                        if tcp.read_exact(&mut head).await.is_err() || head[0] != 5 {
                            return;
                        }
                        let mut methods = vec![0u8; head[1] as usize];
                        if tcp.read_exact(&mut methods).await.is_err() {
                            return;
                        }
                        let mut first = head.to_vec();
                        first.extend_from_slice(&methods);
                        match socks::greeting(&first) {
                            Ok(0) => { if tcp.write_all(&[5, 0]).await.is_err() { return; } }
                            _ => { let _ = tcp.write_all(&[5, 0xFF]).await; return; }
                        }
                        // 请求头：VER CMD RSV ATYP，之后按地址类型读
                        let mut req = [0u8; 4];
                        if tcp.read_exact(&mut req).await.is_err() {
                            return;
                        }
                        let mut buf = req.to_vec();
                        match req[3] {
                            1 => { let mut a = [0u8; 6]; if tcp.read_exact(&mut a).await.is_err() { return; } buf.extend_from_slice(&a); }
                            4 => { let mut a = [0u8; 18]; if tcp.read_exact(&mut a).await.is_err() { return; } buf.extend_from_slice(&a); }
                            3 => {
                                let mut n = [0u8; 1];
                                if tcp.read_exact(&mut n).await.is_err() { return; }
                                let mut a = vec![0u8; n[0] as usize + 2];
                                if tcp.read_exact(&mut a).await.is_err() { return; }
                                buf.extend_from_slice(&n);
                                buf.extend_from_slice(&a);
                            }
                            _ => { let _ = tcp.write_all(&socks::err_reply(8)).await; return; }
                        }
                        let (host, port) = match socks::request(&buf) {
                            Ok(x) => x,
                            Err((code, _)) => { let _ = tcp.write_all(&socks::err_reply(code)).await; return; }
                        };
                        let ch = tokio::time::timeout(
                            OPEN_TIMEOUT,
                            link.target().channel_open_direct_tcpip(host.clone(), port as u32, peer.ip().to_string(), peer.port() as u32),
                        )
                        .await;
                        let ch = match ch {
                            Ok(Ok(ch)) => ch,
                            Ok(Err(e)) => {
                                tracing::warn!("SOCKS 连 {host}:{port} 失败：{e}");
                                let _ = tcp.write_all(&socks::err_reply(5)).await;
                                return;
                            }
                            Err(_) => { let _ = tcp.write_all(&socks::err_reply(6)).await; return; }
                        };
                        if tcp.write_all(&socks::ok_reply()).await.is_err() {
                            return;
                        }
                        let mut stream = ch.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut stream).await;
                    });
                }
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
            statuses.push(ForwardStatus { label, local_port: None, error: Some("远程地址不完整".into()), kind: "local".into(), server_port: None });
            continue;
        }
        match start_forward(link.clone(), &s.bind_host, s.bind_port, s.remote_host.trim().to_string(), s.remote_port)
            .await
        {
            Ok(f) => {
                statuses.push(ForwardStatus { label, local_port: Some(f.local_addr.port()), error: None, kind: "local".into(), server_port: None });
                running.push(f);
            }
            Err(e) => statuses.push(ForwardStatus { label, local_port: None, error: Some(e.to_string()), kind: "local".into(), server_port: None }),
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
    fn sock5_handshake_and_requests() {
        // 握手：只要客户端提供「无需认证」就选它
        assert_eq!(socks::greeting(&[5, 2, 0, 2]), Ok(0));
        assert_eq!(socks::greeting(&[5, 1, 2]), Ok(0xFF));
        assert_eq!(socks::greeting(&[4, 1, 0]), Err("不是 SOCKS5 客户端"));
        assert_eq!(socks::greeting(&[5, 3, 0]), Err("握手数据不完整"));
        // CONNECT IPv4
        assert_eq!(socks::request(&[5, 1, 0, 1, 10, 0, 0, 5, 0x1f, 0x90]), Ok(("10.0.0.5".into(), 8080)));
        // 域名：原样交给服务器解析（内网域名也能用）
        let mut r = vec![5, 1, 0, 3, 11];
        r.extend(b"db.internal");
        r.extend([0x00, 0x16]);
        assert_eq!(socks::request(&r), Ok(("db.internal".into(), 22)));
        // IPv6
        let mut r = vec![5, 1, 0, 4];
        r.extend([0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        r.extend([0x01, 0xbb]);
        assert_eq!(socks::request(&r), Ok(("2001:db8::1".into(), 443)));
        // 不支持的命令 / 地址类型 / 坏数据
        assert_eq!(socks::request(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 1]).unwrap_err().0, 7);
        assert_eq!(socks::request(&[5, 1, 0, 9, 0, 0, 0, 0, 0, 1]).unwrap_err().0, 8);
        assert_eq!(socks::request(&[5, 1]).unwrap_err().0, 1);
        assert_eq!(socks::request(&[5, 1, 0, 1, 1, 2]).unwrap_err().0, 1);
        // 端口为 0 / 主机为空
        assert_eq!(socks::request(&[5, 1, 0, 1, 1, 2, 3, 4, 0, 0]).unwrap_err().0, 1);
        assert_eq!(socks::request(&[5, 1, 0, 3, 0, 0, 80]).unwrap_err().0, 1);
        // IPv6 的写法：压缩连续的全零段（只压缩最长的那一段，只有一段 0 不压缩）
        assert_eq!(socks::fmt_ipv6([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1]), "2001:db8::1");
        assert_eq!(socks::fmt_ipv6([0, 0, 0, 0, 0, 0, 0, 1]), "::1");
        assert_eq!(socks::fmt_ipv6([1, 2, 3, 4, 5, 6, 7, 8]), "1:2:3:4:5:6:7:8");
        assert_eq!(socks::fmt_ipv6([1, 0, 2, 3, 4, 5, 6, 7]), "1:0:2:3:4:5:6:7", "一段 0 不压缩");
        assert_eq!(socks::fmt_ipv6([1, 0, 0, 2, 0, 0, 3, 4]), "1::2:0:0:3:4", "只压缩最长的一段");
        assert_eq!(socks::fmt_ipv6([1, 0, 0, 2, 0, 0, 0, 3]), "1:0:0:2::3");
        // 回应
        assert_eq!(socks::ok_reply(), [5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(socks::err_reply(5)[1], 5);
    }

    #[test]
    fn remote_and_socks_specs() {
        let r: RemoteForwardSpec = serde_json::from_value(serde_json::json!({ "bindPort": 8080, "localPort": 80 })).unwrap();
        assert_eq!((r.bind_host.as_str(), r.local_host.as_str()), ("127.0.0.1", "127.0.0.1"), "默认值：只给服务器自己用、转到本机");
        assert_eq!(r.label(), "服务器 127.0.0.1:8080 → 本机 127.0.0.1:80");
        let s: SocksSpec = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!((s.bind_host.as_str(), s.bind_port), ("127.0.0.1", 0));
        assert_eq!(s.label(), "SOCKS5 127.0.0.1:<随机>");
    }

    #[test]
    fn bind_error_messages() {
        let e = bind_error("127.0.0.1:80", &std::io::Error::from(std::io::ErrorKind::AddrInUse));
        assert!(e.to_string().contains("已被占用"));
    }
}
