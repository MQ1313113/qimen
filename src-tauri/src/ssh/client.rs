//! 建立 SSH 连接：算法协商、主机指纹、四种认证、多级跳板。

use std::borrow::Cow;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, AuthResult, Handle, KeyboardInteractiveAuthResponse};
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::AgentClient;
use russh::keys::{Algorithm, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{MethodKind, MethodSet, Preferred, cipher, kex, mac};
use zeroize::Zeroizing;

use super::known_hosts::{self, HostKeyStatus, KnownHosts};
use super::prompt::{Answer, Asker, KiPrompt, Prompt};
use crate::error::{AppError, AppResult, io_to_app};
use crate::model::SecretField;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 认证阶段（含等待用户输入）的总时限由 prompt 自己控制；这里只限制单次网络往返
const AUTH_STEP_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PASSWORD_TRIES: usize = 3;

#[derive(Clone)]
pub enum AuthSpec {
    Password {
        saved: Option<Zeroizing<String>>,
    },
    Key {
        path: String,
        passphrase: Option<Zeroizing<String>>,
    },
    Agent,
    /// 键盘交互；若保存了密码，自动回答第一个密码提示
    Interactive {
        saved_password: Option<Zeroizing<String>>,
    },
}

/// 一跳的连接参数
#[derive(Clone)]
pub struct HopSpec {
    /// 已保存连接的 ID（临时连接为 None），用于「记住密码」
    pub conn_id: Option<String>,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: AuthSpec,
    pub keepalive_secs: u64,
}

/// 用户勾选「记住」时调用，把凭据加密保存
pub type SecretSaver = Arc<dyn Fn(&str, SecretField, &str) + Send + Sync>;

pub struct ConnectCtx {
    pub session_id: String,
    /// 服务器转发回来的连接交给谁（远程转发）。连接时就要给：之后服务器每转来一个连接，
    /// SSH 层的回调会直接问它。不设的话一律拒绝（默认拒绝比默认放行安全）
    pub forwarded: Option<Arc<crate::tunnel::ForwardRouter>>,
    pub known_hosts: Arc<KnownHosts>,
    pub asker: Arc<dyn Asker>,
    pub save_secret: Option<SecretSaver>,
    /// 进度提示（显示在终端里）
    pub progress: Arc<dyn Fn(String) + Send + Sync>,
}

/// 现代算法在前；老算法放在最后，只有服务器不支持新算法时才会选中
fn preferred() -> Preferred {
    let d = Preferred::DEFAULT;
    let mut kex_list: Vec<kex::Name> = d.kex.iter().copied().filter(|n| !is_ext(n)).collect();
    kex_list.extend([kex::ECDH_SHA2_NISTP256, kex::ECDH_SHA2_NISTP384, kex::ECDH_SHA2_NISTP521]);
    kex_list.extend([kex::DH_G14_SHA1, kex::DH_GEX_SHA1, kex::DH_G1_SHA1]);
    // 扩展标记必须保留（ext-info-c 让服务器告诉我们支持 rsa-sha2；strict-kex 防 Terrapin 攻击）
    kex_list.extend(d.kex.iter().copied().filter(is_ext));

    let mut key: Vec<Algorithm> = d.key.to_vec();
    key.push(Algorithm::Dsa);

    let mut ciphers: Vec<cipher::Name> = d.cipher.to_vec();
    ciphers.extend([cipher::AES_128_GCM]);
    ciphers.extend([cipher::AES_256_CBC, cipher::AES_192_CBC, cipher::AES_128_CBC, cipher::TRIPLE_DES_CBC]);

    let mut macs: Vec<mac::Name> = d.mac.to_vec();
    macs.extend([mac::HMAC_SHA1_ETM, mac::HMAC_SHA1]);

    Preferred {
        kex: Cow::Owned(kex_list),
        key: Cow::Owned(key),
        cipher: Cow::Owned(ciphers),
        mac: Cow::Owned(macs),
        ..d
    }
}

fn is_ext(n: &kex::Name) -> bool {
    [
        kex::EXTENSION_SUPPORT_AS_CLIENT,
        kex::EXTENSION_SUPPORT_AS_SERVER,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
    ]
    .contains(n)
}

fn config(keepalive_secs: u64) -> Arc<client::Config> {
    Arc::new(client::Config {
        preferred: preferred(),
        keepalive_interval: (keepalive_secs > 0).then(|| Duration::from_secs(keepalive_secs)),
        keepalive_max: 3,
        inactivity_timeout: None,
        nodelay: true,
        ..Default::default()
    })
}

/// russh 的事件回调：校验主机指纹、收集登录横幅
pub struct Client {
    host: String,
    port: u16,
    session_id: String,
    forwarded: Option<Arc<crate::tunnel::ForwardRouter>>,
    known_hosts: Arc<KnownHosts>,
    asker: Arc<dyn Asker>,
    rejected: Arc<Mutex<Option<AppError>>>,
    banner: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn auth_banner(&mut self, banner: &str, _session: &mut client::Session) -> Result<(), Self::Error> {
        if let Ok(mut b) = self.banner.lock() {
            *b = Some(banner.to_string());
        }
        Ok(())
    }

    /// 远程转发：服务器上有连接进来时把它交出去（连本机目标）。没配置的时候拒绝
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<russh::client::Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        match &self.forwarded {
            Some(router) => router.handle(channel, reply, connected_port),
            None => reply.reject(russh::ChannelOpenFailure::AdministrativelyProhibited).await,
        }
        Ok(())
    }

    async fn check_server_key(&mut self, server_key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_key else {
            self.reject(AppError::Ssh("服务器出示了主机证书，Qimen 暂不支持主机证书校验".into()));
            return Ok(false);
        };
        let status = self.known_hosts.check(&self.host, self.port, key);
        let (status_name, old) = match &status {
            HostKeyStatus::Trusted => return Ok(true),
            HostKeyStatus::Unknown => ("unknown", None),
            HostKeyStatus::Changed { old_fingerprint } => ("changed", Some(old_fingerprint.clone())),
            HostKeyStatus::Revoked => {
                self.reject(AppError::Ssh("该主机密钥已被吊销（known_hosts 中标记为 @revoked），拒绝连接".into()));
                return Ok(false);
            }
        };
        let prompt = Prompt::HostKey {
            host: self.host.clone(),
            port: self.port,
            algorithm: key.algorithm().as_str().to_string(),
            fingerprint: known_hosts::fingerprint(key),
            status: status_name,
            old_fingerprint: old,
        };
        match self.asker.ask(&self.session_id, prompt).await {
            Ok(Answer::Accept { save }) => {
                if save && let Err(e) = self.known_hosts.save(&self.host, self.port, key) {
                    tracing::warn!(host = %self.host, "保存主机指纹失败：{e}");
                }
                Ok(true)
            }
            Ok(_) => {
                self.reject(AppError::HostKeyRejected);
                Ok(false)
            }
            Err(e) => {
                self.reject(e);
                Ok(false)
            }
        }
    }
}

impl Client {
    fn reject(&self, e: AppError) {
        if let Ok(mut r) = self.rejected.lock() {
            *r = Some(e);
        }
    }
}

/// 已建立的连接。跳板链上的所有连接都要保持存活，目标连接在最后。
pub struct Link {
    hops: Vec<Handle<Client>>,
    names: Vec<String>,
    pub banner: Option<String>,
}

impl Link {
    pub fn target(&self) -> &Handle<Client> {
        self.hops.last().expect("Link 至少有一跳")
    }

    /// 跳板链描述，如「跳板机 → 内网机」
    pub fn route(&self) -> String {
        self.names.join(" → ")
    }

    pub fn is_closed(&self) -> bool {
        self.hops.iter().any(|h| h.is_closed())
    }

    pub async fn disconnect(&self) {
        for h in self.hops.iter().rev() {
            let _ = h.disconnect(russh::Disconnect::ByApplication, "", "zh-CN").await;
        }
    }
}

/// 依次连接每一跳：第一跳走 TCP，之后每跳经上一跳的 direct-tcpip 通道
pub async fn connect_chain(hops: &[HopSpec], ctx: &ConnectCtx) -> AppResult<Link> {
    if hops.is_empty() {
        return Err(AppError::Invalid("没有要连接的主机".into()));
    }
    let mut link = Link { hops: Vec::new(), names: Vec::new(), banner: None };
    for (i, hop) in hops.iter().enumerate() {
        let via = if i == 0 { String::new() } else { format!("（经由 {}）", hops[i - 1].name) };
        (ctx.progress)(format!("正在连接 {}:{}{via} …", hop.host, hop.port));
        let rejected = Arc::new(Mutex::new(None));
        let banner = Arc::new(Mutex::new(None));
        let handler = Client {
            host: hop.host.clone(),
            port: hop.port,
            session_id: ctx.session_id.clone(),
            // 只有最后一跳（真正连的那台）才会把连接转回来
            forwarded: if i + 1 == hops.len() { ctx.forwarded.clone() } else { None },
            known_hosts: ctx.known_hosts.clone(),
            asker: ctx.asker.clone(),
            rejected: rejected.clone(),
            banner: banner.clone(),
        };
        let cfg = config(hop.keepalive_secs);
        let result = match link.hops.last() {
            None => connect_tcp(cfg, hop, handler).await,
            Some(prev) => {
                let ch = tokio::time::timeout(
                    CONNECT_TIMEOUT,
                    prev.channel_open_direct_tcpip(hop.host.clone(), hop.port as u32, "127.0.0.1", 0),
                )
                .await
                .map_err(|_| AppError::Timeout(format!("跳板机无法连到 {}:{}", hop.host, hop.port)))?
                .map_err(|e| match e {
                    russh::Error::ChannelOpenFailure(_) => AppError::Ssh(format!(
                        "跳板机 {} 无法连到 {}:{}（地址不可达，或跳板机禁止了端口转发 AllowTcpForwarding）",
                        hops[i - 1].name,
                        hop.host,
                        hop.port
                    )),
                    other => other.into(),
                })?;
                handshake(client::connect_stream(cfg, ch.into_stream(), handler)).await
            }
        };
        let mut handle = match result {
            Ok(h) => h,
            // 主机指纹被拒绝时 russh 只报一个笼统错误，用 handler 记下的原因替换
            Err(e) => return Err(rejected.lock().ok().and_then(|mut r| r.take()).unwrap_or(e)),
        };
        authenticate(&mut handle, hop, ctx).await?;
        if let Ok(mut b) = banner.lock()
            && let Some(b) = b.take()
        {
            link.banner = Some(b);
        }
        link.names.push(hop.name.clone());
        link.hops.push(handle);
    }
    Ok(link)
}

async fn handshake(fut: impl Future<Output = Result<Handle<Client>, russh::Error>>) -> AppResult<Handle<Client>> {
    // 握手时间包含等待用户确认主机指纹，由 prompt 的 3 分钟超时兜底；这里不另设上限
    fut.await.map_err(AppError::from)
}

async fn connect_tcp(cfg: Arc<client::Config>, hop: &HopSpec, handler: Client) -> AppResult<Handle<Client>> {
    let addrs: Vec<_> = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((hop.host.as_str(), hop.port)))
        .await
        .map_err(|_| AppError::Timeout(format!("解析域名 {} 超时", hop.host)))?
        .map_err(|_| AppError::Ssh(format!("域名解析失败：{}", hop.host)))?
        .collect();
    // 多个地址（IPv4/IPv6）逐个尝试，与 OpenSSH 一致
    let mut last_err = None;
    for addr in addrs {
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return handshake(client::connect_stream(cfg, stream, handler)).await;
            }
            Ok(Err(e)) => last_err = Some(io_to_app(&e)),
            Err(_) => last_err = Some(AppError::Timeout(format!("连接 {addr} 超过 15 秒无响应"))),
        }
    }
    Err(last_err.unwrap_or_else(|| AppError::Ssh(format!("域名解析失败：{}", hop.host))))
}

fn expand_tilde(path: &str) -> std::path::PathBuf {
    match (path.strip_prefix("~/").or(path.strip_prefix("~\\")), std::env::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if path == "~" => std::env::home_dir().unwrap_or_default(),
        _ => std::path::PathBuf::from(path),
    }
}

fn has(methods: &MethodSet, m: MethodKind) -> bool {
    methods.contains(&m)
}

/// 主认证方式；遇到多因素（partial success）时自动继续键盘交互或密码
async fn authenticate(h: &mut Handle<Client>, hop: &HopSpec, ctx: &ConnectCtx) -> AppResult<()> {
    let first = match &hop.auth {
        AuthSpec::Password { saved } => auth_password(h, hop, ctx, saved.clone()).await?,
        AuthSpec::Key { path, passphrase } => auth_key(h, hop, ctx, path, passphrase.clone()).await?,
        AuthSpec::Agent => auth_agent(h, hop).await?,
        AuthSpec::Interactive { saved_password } => auth_interactive(h, hop, ctx, saved_password.clone()).await?,
    };
    let mut result = first;
    // 多因素：最多再走两步（如 公钥 → OTP → 密码）
    for _ in 0..2 {
        match result {
            AuthResult::Success => return Ok(()),
            AuthResult::Failure { remaining_methods, partial_success: true } => {
                (ctx.progress)("服务器要求进一步验证 …".into());
                result = if has(&remaining_methods, MethodKind::KeyboardInteractive) {
                    auth_interactive(h, hop, ctx, None).await?
                } else if has(&remaining_methods, MethodKind::Password) {
                    auth_password(h, hop, ctx, None).await?
                } else {
                    return Err(AppError::AuthFailed(format!(
                        "服务器要求的验证方式暂不支持：{:?}",
                        &*remaining_methods
                    )));
                };
            }
            AuthResult::Failure { remaining_methods, .. } => {
                return Err(AppError::AuthFailed(format!(
                    "服务器拒绝登录（可用方式：{}）",
                    method_names(&remaining_methods)
                )));
            }
        }
    }
    match result {
        AuthResult::Success => Ok(()),
        _ => Err(AppError::AuthFailed("多步验证未完成".into())),
    }
}

fn method_names(m: &MethodSet) -> String {
    let names: Vec<&str> = m.iter().map(<&str>::from).collect();
    if names.is_empty() { "无".into() } else { names.join(", ") }
}

async fn step<T>(fut: impl Future<Output = Result<T, russh::Error>>) -> AppResult<T> {
    tokio::time::timeout(AUTH_STEP_TIMEOUT, fut)
        .await
        .map_err(|_| AppError::Timeout("服务器认证响应超时".into()))?
        .map_err(AppError::from)
}

async fn auth_password(
    h: &mut Handle<Client>,
    hop: &HopSpec,
    ctx: &ConnectCtx,
    saved: Option<Zeroizing<String>>,
) -> AppResult<AuthResult> {
    let mut password = saved;
    let mut retry = false;
    for _ in 0..MAX_PASSWORD_TRIES {
        let (pw, remember) = match password.take() {
            Some(p) => (p, false),
            None => {
                let prompt = Prompt::Password { host: hop.host.clone(), username: hop.username.clone(), retry };
                match ctx.asker.ask(&ctx.session_id, prompt).await? {
                    Answer::Text { value, remember } => (value, remember),
                    _ => return Err(AppError::Cancelled),
                }
            }
        };
        let r = step(h.authenticate_password(hop.username.clone(), pw.as_str())).await?;
        match r {
            AuthResult::Success => {
                remember_secret(ctx, hop, SecretField::Password, remember, &pw);
                return Ok(r);
            }
            AuthResult::Failure { ref remaining_methods, partial_success } => {
                if partial_success {
                    return Ok(r);
                }
                // 服务器禁用了 password 方式但开了键盘交互（常见于 PAM），改用键盘交互并代填密码
                if !has(remaining_methods, MethodKind::Password)
                    && has(remaining_methods, MethodKind::KeyboardInteractive)
                {
                    let r = auth_interactive(h, hop, ctx, Some(pw.clone())).await?;
                    if matches!(r, AuthResult::Success) {
                        remember_secret(ctx, hop, SecretField::Password, remember, &pw);
                    }
                    return Ok(r);
                }
                if !has(remaining_methods, MethodKind::Password) {
                    return Ok(r);
                }
                retry = true;
            }
        }
    }
    Err(AppError::AuthFailed("密码错误次数过多".into()))
}

fn remember_secret(ctx: &ConnectCtx, hop: &HopSpec, field: SecretField, remember: bool, value: &str) {
    if let (true, Some(id), Some(save)) = (remember, &hop.conn_id, &ctx.save_secret) {
        save(id, field, value);
    }
}

async fn auth_key(
    h: &mut Handle<Client>,
    hop: &HopSpec,
    ctx: &ConnectCtx,
    path: &str,
    passphrase: Option<Zeroizing<String>>,
) -> AppResult<AuthResult> {
    if path.trim().is_empty() {
        return Err(AppError::AuthFailed("没有设置私钥文件".into()));
    }
    let full = expand_tilde(path.trim());
    let text = Zeroizing::new(
        std::fs::read_to_string(&full)
            .map_err(|e| AppError::AuthFailed(format!("无法读取私钥文件 {}：{e}", full.display())))?,
    );
    let encrypted = is_encrypted_key(&text);
    let mut pass = passphrase;
    let mut remember = false;
    let mut tries = 0;
    let key = loop {
        match decode_key(&text, pass.as_deref().map(|s| s.as_str())) {
            Ok(k) => break k,
            // 加密私钥解析失败 = 缺口令或口令错误（不同格式报的错误不同，统一按口令处理）
            Err(e) if encrypted || matches!(e, russh::keys::Error::KeyIsEncrypted) => {
                if tries >= MAX_PASSWORD_TRIES {
                    return Err(AppError::AuthFailed("私钥口令错误次数过多".into()));
                }
                tries += 1;
                let prompt = Prompt::Passphrase { key_path: path.to_string(), retry: pass.is_some() };
                match ctx.asker.ask(&ctx.session_id, prompt).await? {
                    Answer::Text { value, remember: r } => {
                        pass = Some(value);
                        remember = r;
                    }
                    _ => return Err(AppError::Cancelled),
                }
            }
            Err(e) => return Err(e.into()),
        }
    };
    let hash = if key.algorithm().is_rsa() { step(h.best_supported_rsa_hash()).await?.flatten() } else { None };
    let r =
        step(h.authenticate_publickey(hop.username.clone(), PrivateKeyWithHashAlg::new(Arc::new(key), hash))).await?;
    match &r {
        AuthResult::Success => {
            if let Some(p) = &pass {
                remember_secret(ctx, hop, SecretField::Passphrase, remember, p);
            }
            Ok(r)
        }
        AuthResult::Failure { partial_success: true, .. } => Ok(r),
        AuthResult::Failure { .. } => Err(AppError::AuthFailed(format!(
            "服务器不接受该私钥（请确认公钥已加入 {}@{} 的 ~/.ssh/authorized_keys）",
            hop.username, hop.host
        ))),
    }
}

/// 解析私钥；russh 不认的写法先经 keyfix 转换
pub fn decode_key(text: &str, passphrase: Option<&str>) -> Result<russh::keys::PrivateKey, russh::keys::Error> {
    match russh::keys::decode_secret_key(text, passphrase) {
        Ok(k) => Ok(k),
        Err(e) => match super::keyfix::normalize_explicit_ec(text, passphrase) {
            Some(pem) => russh::keys::decode_secret_key(&pem, None),
            None => Err(e),
        },
    }
}

fn is_encrypted_key(text: &str) -> bool {
    text.contains("ENCRYPTED") // PEM: Proc-Type: 4,ENCRYPTED / PKCS#8: ENCRYPTED PRIVATE KEY
        || text.contains("Encryption: aes") // PuTTY
        || is_encrypted_openssh(text)
}

/// OpenSSH 新格式私钥的加密标记在 base64 内部：cipher 名不是 "none" 即为加密
fn is_encrypted_openssh(text: &str) -> bool {
    use base64::Engine;
    let body: String = text.lines().filter(|l| !l.starts_with("-----")).flat_map(|l| l.trim().chars()).collect();
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(body) else { return false };
    let magic = b"openssh-key-v1\0";
    if !bytes.starts_with(magic) || bytes.len() < magic.len() + 4 {
        return false;
    }
    let len_bytes: [u8; 4] = bytes[magic.len()..magic.len() + 4].try_into().unwrap_or_default();
    let len = u32::from_be_bytes(len_bytes) as usize;
    bytes.get(magic.len() + 4..magic.len() + 4 + len).is_some_and(|c| c != b"none")
}

type BoxedAgent = AgentClient<Box<dyn russh::keys::agent::client::AgentStream + Send + Unpin + 'static>>;

async fn connect_agent() -> AppResult<BoxedAgent> {
    #[cfg(unix)]
    {
        let a = AgentClient::connect_env()
            .await
            .map_err(|_| AppError::AuthFailed("找不到 SSH Agent（SSH_AUTH_SOCK 未设置或 agent 未运行）".into()))?;
        Ok(AgentClient::connect(a.into_inner()))
    }
    #[cfg(windows)]
    {
        if let Ok(a) = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await {
            return Ok(AgentClient::connect(a.into_inner()));
        }
        let a = AgentClient::connect_pageant().await.map_err(|_| {
            AppError::AuthFailed("找不到 SSH Agent（Windows OpenSSH Agent 服务未启动，Pageant 也未运行）".into())
        })?;
        Ok(AgentClient::connect(a.into_inner()))
    }
}

async fn auth_agent(h: &mut Handle<Client>, hop: &HopSpec) -> AppResult<AuthResult> {
    let mut agent = connect_agent().await?;
    let ids =
        agent.request_identities().await.map_err(|e| AppError::AuthFailed(format!("读取 Agent 密钥失败：{e}")))?;
    let keys: Vec<_> = ids
        .into_iter()
        .filter_map(|id| match id {
            AgentIdentity::PublicKey { key, .. } => Some(key),
            _ => None,
        })
        .collect();
    if keys.is_empty() {
        return Err(AppError::AuthFailed("SSH Agent 里没有密钥（可用 ssh-add 添加）".into()));
    }
    let rsa_hash = step(h.best_supported_rsa_hash()).await?.flatten();
    let mut last = None;
    for key in keys {
        let hash = if key.algorithm().is_rsa() { rsa_hash } else { None };
        let r = tokio::time::timeout(
            AUTH_STEP_TIMEOUT,
            h.authenticate_publickey_with(hop.username.clone(), key, hash, &mut agent),
        )
        .await
        .map_err(|_| AppError::Timeout("服务器认证响应超时".into()))?
        .map_err(|e| AppError::AuthFailed(format!("Agent 签名失败：{e}")))?;
        match r {
            AuthResult::Success | AuthResult::Failure { partial_success: true, .. } => return Ok(r),
            f => last = Some(f),
        }
    }
    match last {
        Some(AuthResult::Failure { .. }) | None => Err(AppError::AuthFailed("服务器不接受 Agent 中的任何密钥".into())),
        Some(r) => Ok(r),
    }
}

async fn auth_interactive(
    h: &mut Handle<Client>,
    hop: &HopSpec,
    ctx: &ConnectCtx,
    mut auto_password: Option<Zeroizing<String>>,
) -> AppResult<AuthResult> {
    let mut resp = step(h.authenticate_keyboard_interactive_start(hop.username.clone(), None::<String>)).await?;
    // 防止服务器无限循环发提示
    for _ in 0..20 {
        match resp {
            KeyboardInteractiveAuthResponse::Success => return Ok(AuthResult::Success),
            KeyboardInteractiveAuthResponse::Failure { remaining_methods, partial_success } => {
                return Ok(AuthResult::Failure { remaining_methods, partial_success });
            }
            KeyboardInteractiveAuthResponse::InfoRequest { name, instructions, prompts } => {
                let answers: Vec<String> = if prompts.is_empty() {
                    vec![]
                } else if prompts.len() == 1
                    && !prompts[0].echo
                    && prompts[0].prompt.to_lowercase().contains("password")
                    && let Some(pw) = auto_password.take()
                {
                    // 已保存的密码只自动填一次，被拒后会再次提示用户
                    vec![pw.to_string()]
                } else {
                    let prompt = Prompt::KeyboardInteractive {
                        host: hop.host.clone(),
                        username: hop.username.clone(),
                        name,
                        instructions,
                        prompts: prompts.iter().map(|p| KiPrompt { text: p.prompt.clone(), echo: p.echo }).collect(),
                    };
                    match ctx.asker.ask(&ctx.session_id, prompt).await? {
                        Answer::Texts { values } if values.len() == prompts.len() => {
                            values.iter().map(|v| v.to_string()).collect()
                        }
                        Answer::Text { value, .. } if prompts.len() == 1 => vec![value.to_string()],
                        _ => return Err(AppError::Cancelled),
                    }
                };
                resp = step(h.authenticate_keyboard_interactive_respond(answers)).await?;
            }
        }
    }
    Err(AppError::AuthFailed("键盘交互认证轮次过多".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferred_has_modern_first_and_legacy_last() {
        let p = preferred();
        assert_eq!(p.kex[0], Preferred::DEFAULT.kex[0]);
        let pos = |n: kex::Name| p.kex.iter().position(|x| *x == n).unwrap();
        assert!(pos(kex::CURVE25519) < pos(kex::DH_G14_SHA1));
        assert!(pos(kex::DH_G14_SHA1) < pos(kex::DH_G1_SHA1));
        // 扩展标记在最后，且都保留
        assert!(p.kex.iter().rev().take(4).all(is_ext));
        assert_eq!(p.cipher[0], cipher::CHACHA20_POLY1305);
        assert_eq!(*p.cipher.last().unwrap(), cipher::TRIPLE_DES_CBC);
        assert!(p.mac.contains(&mac::HMAC_SHA1));
        assert!(p.key.contains(&Algorithm::Dsa));
    }

    #[test]
    fn tilde_expansion() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(expand_tilde("~/.ssh/id_rsa"), home.join(".ssh/id_rsa"));
        assert_eq!(expand_tilde("/abs/key"), std::path::PathBuf::from("/abs/key"));
    }

    use crate::ssh::testkeys;

    fn key_file(name: &str) -> String {
        testkeys::read(name)
    }

    #[test]
    fn detects_encrypted_keys() {
        for f in ["ed25519_enc", "rsa_pem_enc", "ecdsa_pkcs8_enc"] {
            assert!(is_encrypted_key(&key_file(f)), "{f}");
        }
        for f in ["ed25519_plain", "rsa_pem_plain", "ed25519_plain.ppk"] {
            assert!(!is_encrypted_key(&key_file(f)), "{f}");
        }
    }

    #[test]
    fn decodes_all_key_formats() {
        let decode_secret_key = decode_key;
        for f in ["ed25519_plain", "rsa_pem_plain", "ed25519_plain.ppk"] {
            decode_secret_key(&key_file(f), None).unwrap_or_else(|e| panic!("{f}: {e}"));
        }
        let mut encrypted = vec!["ed25519_enc", "rsa_pem_enc", "ecdsa_pkcs8_enc"];
        if testkeys::has("rsa_pkcs8_3des_enc") {
            encrypted.push("rsa_pkcs8_3des_enc");
        }
        for f in encrypted {
            assert!(decode_secret_key(&key_file(f), None).is_err(), "{f} 无口令应失败");
            assert!(decode_secret_key(&key_file(f), Some("wrong")).is_err(), "{f} 错误口令应失败");
            decode_secret_key(&key_file(f), Some("test-pass")).unwrap_or_else(|e| panic!("{f}: {e}"));
        }
        // 转换后的私钥必须与 ssh-keygen 输出的公钥一致（确认没有解错曲线）
        for f in ["ecdsa_pkcs8_enc", "ed25519_enc", "rsa_pem_enc"] {
            let k = decode_secret_key(&key_file(f), Some("test-pass")).unwrap();
            let pubkey =
                russh::keys::parse_public_key_base64(key_file(&format!("{f}.pub")).split_whitespace().nth(1).unwrap())
                    .unwrap();
            assert_eq!(k.public_key().key_data(), pubkey.key_data(), "{f}");
        }
        // PPK 解出的公钥与 OpenSSH 版一致
        let a = decode_secret_key(&key_file("ed25519_plain"), None).unwrap();
        let b = decode_secret_key(&key_file("ed25519_plain.ppk"), None).unwrap();
        assert_eq!(a.public_key().key_data(), b.public_key().key_data());
    }
}
