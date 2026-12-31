//! MQ 调试：类似 MQTTX 的 MQ 客户端。支持四类连接：
//! - MQTT（`mqtt`）/ EMQX（`emqx`，走标准 MQTT 协议）：MQTT 3.1.1 / 5.0，明文 TCP 或 TLS —— 本文件；
//! - RabbitMQ（`rabbitmq`）：AMQP 0-9-1 —— `amqp.rs`；
//! - RocketMQ（`rocketmq`）：remoting 协议（NameServer 9876 + Broker 10911）—— `rocket.rs`。
//!
//! 下面这些是 MQTT 的会话逻辑：
//!
//! - 一个 `session_id` 一条连接：`mq_connect` 连上并等到 CONNACK 之后在后台跑收发循环，
//!   服务器发来的消息和「连接断了」都经事件通道（`MqEvent`）送给界面。
//! - `mq_publish`：QoS 0 直接返回；QoS 1 等 PUBACK；QoS 2 等 PUBREC → 发 PUBREL → 等 PUBCOMP。
//!   发出去的消息也作为一条 `direction = "out"` 的 message 事件送回去（界面上和收到的排在一起）。
//! - `mq_subscribe` / `mq_unsubscribe` 等 SUBACK / UNSUBACK，把结果码交回界面。
//! - 收到的 QoS 1 回 PUBACK，QoS 2 回 PUBREC、收到 PUBREL 回 PUBCOMP（按报文编号去重）。
//! - 心跳：按连接时说的 keep-alive 发 PINGREQ。
//!
//! 协议报文在 `proto.rs`（纯函数、有单元测试）；这里管一条连接上的读写和命令。

pub mod amqp;
pub mod proto;
pub mod rocket;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use tauri::State;
use tauri::ipc::Channel as IpcChannel;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout};

use crate::error::{AppError, AppResult, io_to_app};
use proto::{AckKind, ConnectOpts, Packet, Version};

/// 连接超时（TCP + TLS 握手 + 等 CONNACK）
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 等服务器确认（PUBACK / SUBACK / 断线）多久算超时
pub(crate) const ACK_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------- 连接设置

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MqConfig {
    /// 连接类型："mqtt"（默认）/ "emqx"（走 MQTT 协议）/ "rabbitmq" / "rocketmq"
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub host: String,
    /// 0 = 按 TLS 用默认端口（1883 / 8883）
    #[serde(default)]
    pub port: u16,
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub username: String,
    /// 只在内存里用，不进日志、不回给界面
    #[serde(default)]
    pub password: String,
    #[serde(default = "default_keep_alive")]
    pub keep_alive: u16,
    #[serde(default = "default_true")]
    pub clean_session: bool,
    /// 4 = MQTT 3.1.1，5 = MQTT 5.0
    #[serde(default = "default_version")]
    pub version: u8,
    #[serde(default)]
    pub tls: bool,
    /// 开了 TLS 时校不校验证书（关掉 = 自签证书也能连）
    #[serde(default = "default_true")]
    pub tls_verify: bool,
    /// 自己的 CA 证书（PEM），可空
    #[serde(default)]
    pub tls_ca_path: String,
    /// RabbitMQ 的虚拟主机（留空 = "/"）
    #[serde(default)]
    pub vhost: String,
    /// RocketMQ 的消费组（留空 = "qimen-debug"）
    #[serde(default)]
    pub group: String,
}

/// 发布时的附加参数：RabbitMQ 用 `exchange`（交换机，留空 = 默认交换机）；RocketMQ 用 `tag` / `key`
#[derive(Default, Clone, Debug)]
pub struct PublishOpts {
    pub exchange: String,
    pub tag: String,
    pub key: String,
}

fn default_keep_alive() -> u16 {
    60
}
fn default_true() -> bool {
    true
}
fn default_version() -> u8 {
    4
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Mqtt,
    RabbitMq,
    RocketMq,
}

/// 连接类型：mqtt / emqx 走 MQTT 协议；rabbitmq 走 AMQP 0-9-1；rocketmq 走 RocketMQ remoting
pub(crate) fn kind_of(s: &str) -> AppResult<Kind> {
    match s.trim().to_ascii_lowercase().as_str() {
        "" | "mqtt" | "emqx" => Ok(Kind::Mqtt),
        "rabbitmq" | "rabbit" | "amqp" => Ok(Kind::RabbitMq),
        "rocketmq" | "rocket" => Ok(Kind::RocketMq),
        other => Err(AppError::Invalid(format!("不认识的连接类型：{other}"))),
    }
}

/// 校验并规整连接设置（各类型共用的部分：主机、端口默认值、RabbitMQ 的 vhost / 账号、RocketMQ 的消费组）
pub(crate) fn check_config(mut cfg: MqConfig) -> AppResult<MqConfig> {
    cfg.host = cfg.host.trim().to_string();
    if cfg.host.is_empty() {
        return Err(AppError::Invalid("服务器地址不能为空".into()));
    }
    if cfg.host.contains("://") {
        return Err(AppError::Invalid("服务器地址只填主机名（不要带 mqtt://、amqp:// 或 tcp:// 前缀）".into()));
    }
    let kind = kind_of(&cfg.kind)?;
    if cfg.port == 0 {
        cfg.port = match kind {
            Kind::Mqtt => {
                if cfg.tls {
                    8883
                } else {
                    1883
                }
            }
            Kind::RabbitMq => {
                if cfg.tls {
                    5671
                } else {
                    5672
                }
            }
            Kind::RocketMq => 9876,
        };
    }
    if kind == Kind::RabbitMq {
        cfg.vhost = cfg.vhost.trim().to_string();
        if cfg.vhost.is_empty() {
            cfg.vhost = "/".into();
        }
        cfg.username = cfg.username.trim().to_string();
        if cfg.username.is_empty() {
            cfg.username = "guest".into();
            if cfg.password.is_empty() {
                cfg.password = "guest".into();
            }
        }
    }
    if kind == Kind::RocketMq {
        cfg.group = cfg.group.trim().to_string();
        if cfg.group.is_empty() {
            cfg.group = "qimen-debug".into();
        }
    }
    Ok(cfg)
}

/// MQTT 的客户端 ID：留空换成自动生成的
fn mqtt_client_id(cfg: &MqConfig) -> AppResult<String> {
    let client_id = if cfg.client_id.trim().is_empty() { gen_client_id() } else { cfg.client_id.trim().to_string() };
    if client_id.len() > 65535 {
        return Err(AppError::Invalid("客户端 ID 太长了".into()));
    }
    Ok(client_id)
}

fn gen_client_id() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    format!("qimen-{:08x}{:04x}", (t & 0xffff_ffff) as u32, n as u16)
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MqInfo {
    /// "3.1.1" / "5.0" / "AMQP 0-9-1" / "RocketMQ"
    pub protocol: String,
    pub session_present: bool,
    pub client_id: String,
    /// 服务器的自我介绍（RabbitMQ 的产品和版本；MQTT 没有）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MqMessage {
    /// "in"（收到的）/ "out"（发出去的）
    pub direction: String,
    pub topic: String,
    /// 有效载荷的十六进制（小写）
    pub payload_hex: String,
    /// 有效载荷是合法 UTF-8 时给文本
    pub text: Option<String>,
    pub bytes: usize,
    pub qos: u8,
    pub retain: bool,
    pub dup: bool,
    pub packet_id: Option<u16>,
    /// 毫秒时间戳
    pub ts: i64,
    /// 附加说明（RabbitMQ：交换机 / 内容类型 / headers；RocketMQ：tag / key / 队列）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// 送给界面的事件：`{ kind: "message", message }` 或 `{ kind: "closed", reason }`
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MqEvent {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<MqMessage>,
}

impl MqEvent {
    pub(crate) fn closed(reason: String) -> Self {
        Self { kind: "closed".into(), reason: Some(reason), message: None }
    }
    pub(crate) fn message(m: MqMessage) -> Self {
        Self { kind: "message".into(), reason: None, message: Some(m) }
    }
    /// 不致命的提醒（如 RabbitMQ 关闭了通道、RocketMQ 拉取失败），连接还在
    pub(crate) fn notice(reason: String) -> Self {
        Self { kind: "notice".into(), reason: Some(reason), message: None }
    }
}

pub(crate) type Emit = Arc<dyn Fn(MqEvent) + Send + Sync>;

/// 拼一条消息记录（三种协议共用）
#[allow(clippy::too_many_arguments)]
pub(crate) fn mk_message(direction: &str, topic: &str, payload: &[u8], qos: u8, retain: bool, dup: bool, packet_id: Option<u16>, detail: Option<String>) -> MqMessage {
    MqMessage {
        direction: direction.to_string(),
        topic: topic.to_string(),
        payload_hex: hex_of(payload),
        text: String::from_utf8(payload.to_vec()).ok(),
        bytes: payload.len(),
        qos,
        retain,
        dup,
        packet_id,
        ts: now_ms(),
        detail,
    }
}

// ---------------------------------------------------------------- 命令（发给后台循环）

pub(crate) enum Cmd {
    Publish { topic: String, payload: Vec<u8>, qos: u8, retain: bool, done: oneshot::Sender<Result<(), String>> },
    Subscribe { topic: String, qos: u8, done: oneshot::Sender<Result<Vec<u8>, String>> },
    Unsubscribe { topic: String, done: oneshot::Sender<Result<Vec<u8>, String>> },
    Disconnect,
}

/// 等着服务器回的确认
enum Wait {
    Ack(oneshot::Sender<Result<(), String>>),
    PubRec(oneshot::Sender<Result<(), String>>),
    PubComp(oneshot::Sender<Result<(), String>>),
    SubAck(oneshot::Sender<Result<Vec<u8>, String>>),
    UnsubAck(oneshot::Sender<Result<Vec<u8>, String>>),
}

impl Wait {
    fn fail(self, why: &str) {
        match self {
            Wait::Ack(tx) | Wait::PubRec(tx) | Wait::PubComp(tx) => {
                let _ = tx.send(Err(why.to_string()));
            }
            Wait::SubAck(tx) | Wait::UnsubAck(tx) => {
                let _ = tx.send(Err(why.to_string()));
            }
        }
    }
}

// ---------------------------------------------------------------- 管理器

/// 一个连上的会话按协议分派（MQTT / RabbitMQ / RocketMQ 各有一套后台循环和命令）
#[derive(Clone)]
pub(crate) enum SessionHandle {
    Mqtt(mpsc::UnboundedSender<Cmd>),
    Amqp(mpsc::UnboundedSender<amqp::Cmd>),
    Rocket(mpsc::UnboundedSender<rocket::Cmd>),
}

pub(crate) type Sessions = Arc<Mutex<HashMap<String, (u64, SessionHandle)>>>;

fn gone() -> AppError {
    AppError::Mq("这个 MQ 连接还没有连上，或者已经断开了".into())
}

fn gone_publish() -> AppError {
    AppError::Mq("这个 MQ 连接已经断开了".into())
}

/// 把这次登录登记进管理器；同一个会话编号原来那个（旧的登录）叫它自己断开
pub(crate) fn register_session(sessions: &Sessions, session_id: &str, token: u64, handle: SessionHandle) {
    if let Ok(mut g) = sessions.lock()
        && let Some((_, old)) = g.insert(session_id.to_string(), (token, handle))
    {
        match old {
            SessionHandle::Mqtt(tx) => {
                let _ = tx.send(Cmd::Disconnect);
            }
            SessionHandle::Amqp(tx) => {
                let _ = tx.send(amqp::Cmd::Disconnect);
            }
            SessionHandle::Rocket(tx) => {
                let _ = tx.send(rocket::Cmd::Disconnect);
            }
        }
    }
}

pub struct MqManager {
    sessions: Sessions,
    next_token: AtomicU64,
}

impl MqManager {
    pub fn new() -> Self {
        Self { sessions: Arc::new(Mutex::new(HashMap::new())), next_token: AtomicU64::new(1) }
    }

    fn sender(&self, session_id: &str) -> AppResult<mpsc::UnboundedSender<Cmd>> {
        let g = self.sessions.lock().map_err(|_| AppError::Internal("MQ 连接状态坏了".into()))?;
        match g.get(session_id) {
            Some((_, SessionHandle::Mqtt(s))) => Ok(s.clone()),
            Some(_) => Err(AppError::Invalid("这个连接不是 MQTT 类型的".into())),
            None => Err(gone()),
        }
    }

    fn handle(&self, session_id: &str) -> AppResult<SessionHandle> {
        let g = self.sessions.lock().map_err(|_| AppError::Internal("MQ 连接状态坏了".into()))?;
        g.get(session_id).map(|(_, s)| s.clone()).ok_or_else(gone)
    }

    fn register(&self, session_id: &str, token: u64, handle: SessionHandle) {
        register_session(&self.sessions, session_id, token, handle);
    }

    pub async fn connect(&self, session_id: String, config: MqConfig, emit: Emit) -> AppResult<MqInfo> {
        if session_id.trim().is_empty() {
            return Err(AppError::Invalid("会话编号不能为空".into()));
        }
        let cfg = check_config(config)?;
        let kind = kind_of(&cfg.kind)?;
        if kind != Kind::Mqtt {
            let token = self.next_token.fetch_add(1, Ordering::Relaxed);
            // amqp / rocket 的 connect 握手成功之后自己登记（连不上就不登记）
            return match kind {
                Kind::RabbitMq => amqp::connect(&cfg, emit, self.sessions.clone(), session_id, token).await,
                Kind::RocketMq => rocket::connect(&cfg, emit, self.sessions.clone(), session_id, token).await,
                Kind::Mqtt => unreachable!(),
            };
        }
        let client_id = mqtt_client_id(&cfg)?;
        let version = Version::from_level(cfg.version).ok_or_else(|| AppError::Invalid("只支持 MQTT 3.1.1 和 5.0".into()))?;
        let host = cfg.host.clone();
        let port = cfg.port;
        let tls = cfg.tls;
        let connect = async {
            let (reader, writer, buf, session_present) = handshake(&cfg, version, &client_id).await?;
            Ok::<_, AppError>((reader, writer, buf, session_present))
        };
        let (reader, writer, buf, session_present) = match timeout(CONNECT_TIMEOUT, connect).await {
            Ok(r) => r?,
            Err(_) => {
                let hint = if tls { "。已勾选 TLS：如果这个端口没有启用 TLS，也会表现为超时" } else { "" };
                return Err(AppError::Timeout(format!("连接 {host}:{port} 超时（10 秒）{hint}")));
            }
        };
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        self.register(&session_id, token, SessionHandle::Mqtt(tx));
        let st = SessionState {
            buf,
            version,
            next_id: 1,
            pending: HashMap::new(),
            await_pubrel: HashSet::new(),
            emit,
            sessions: self.sessions.clone(),
            session_id,
            token,
        };
        tokio::spawn(run_session(st, rx, reader, writer, cfg.keep_alive));
        Ok(MqInfo { protocol: version.label().to_string(), session_present, client_id, server: None })
    }

#[allow(clippy::too_many_arguments)]
    pub async fn publish(&self, session_id: &str, topic: String, payload: String, format: &str, qos: u8, retain: bool, opts: PublishOpts) -> AppResult<()> {
        let topic = topic.trim().to_string();
        let handle = self.handle(session_id)?;
        let payload = decode_payload(&payload, format)?;
        match handle {
            SessionHandle::Amqp(tx) => {
                let exchange = opts.exchange.trim().to_string();
                if exchange.is_empty() && topic.is_empty() {
                    return Err(AppError::Invalid("用默认交换机时必须填路由键（队列名）".into()));
                }
                let (done, rx) = oneshot::channel();
                let content_type = amqp::content_type_of(format);
                tx.send(amqp::Cmd::Publish { exchange, routing_key: topic, payload, content_type, done }).map_err(|_| gone_publish())?;
                return wait_confirm(rx, "发布", "服务器没有确认收到这条消息").await;
            }
            SessionHandle::Rocket(tx) => {
                if topic.is_empty() {
                    return Err(AppError::Invalid("发布主题不能为空".into()));
                }
                let (done, rx) = oneshot::channel();
                tx.send(rocket::Cmd::Publish { topic, tag: opts.tag.trim().to_string(), key: opts.key.trim().to_string(), payload, done }).map_err(|_| gone_publish())?;
                return wait_confirm(rx, "发送", "服务器没有确认收到这条消息").await;
            }
            SessionHandle::Mqtt(_) => {}
        }
        if topic.is_empty() {
            return Err(AppError::Invalid("发布主题不能为空".into()));
        }
        if topic.contains('#') || topic.contains('+') {
            return Err(AppError::Invalid("发布主题不能带通配符 # 或 +".into()));
        }
        if qos > 2 {
            return Err(AppError::Invalid("QoS 只能是 0、1、2".into()));
        }
        let (done, rx) = oneshot::channel();
        let sender = self.sender(session_id)?;
        sender.send(Cmd::Publish { topic, payload, qos, retain, done }).map_err(|_| AppError::Mq("这个 MQ 连接已经断开了".into()))?;
        match timeout(ACK_TIMEOUT, rx).await {
            Ok(Ok(r)) => r.map_err(AppError::Mq),
            Ok(Err(_)) => Err(AppError::Mq("连接已经断开了，没有收到服务器的确认".into())),
            Err(_) => Err(AppError::Timeout("等服务器确认超时（10 秒）".into())),
        }
    }

    /// 订阅 / 开始接收。`tag` 只给 RocketMQ 用（按标签过滤，`*` 或留空 = 全部）
    pub async fn subscribe(&self, session_id: &str, topic: String, qos: u8, tag: String) -> AppResult<Vec<u8>> {
        let topic = topic.trim().to_string();
        let handle = self.handle(session_id)?;
        match handle {
            SessionHandle::Amqp(tx) => {
                if topic.is_empty() {
                    return Err(AppError::Invalid("要订阅的队列名不能为空".into()));
                }
                let (done, rx) = oneshot::channel::<Result<Vec<u8>, String>>();
                tx.send(amqp::Cmd::Consume { queue: topic, done }).map_err(|_| gone_publish())?;
                return wait_result(rx, "订阅", "连接已经断开了，没有收到订阅结果").await;
            }
            SessionHandle::Rocket(tx) => {
                if topic.is_empty() {
                    return Err(AppError::Invalid("订阅主题不能为空".into()));
                }
                let (done, rx) = oneshot::channel::<Result<Vec<u8>, String>>();
                tx.send(rocket::Cmd::Subscribe { topic, tag: tag.trim().to_string(), done }).map_err(|_| gone_publish())?;
                return wait_result(rx, "订阅", "连接已经断开了，没有收到订阅结果").await;
            }
            SessionHandle::Mqtt(_) => {}
        }
        if topic.is_empty() {
            return Err(AppError::Invalid("订阅主题不能为空".into()));
        }
        if qos > 2 {
            return Err(AppError::Invalid("QoS 只能是 0、1、2".into()));
        }
        let (done, rx) = oneshot::channel();
        let sender = self.sender(session_id)?;
        sender.send(Cmd::Subscribe { topic, qos, done }).map_err(|_| AppError::Mq("这个 MQ 连接已经断开了".into()))?;
        match timeout(ACK_TIMEOUT, rx).await {
            Ok(Ok(r)) => r.map_err(AppError::Mq),
            Ok(Err(_)) => Err(AppError::Mq("连接已经断开了，没有收到订阅结果".into())),
            Err(_) => Err(AppError::Timeout("等服务器回答订阅超时（10 秒）".into())),
        }
    }

    pub async fn unsubscribe(&self, session_id: &str, topic: String) -> AppResult<Vec<u8>> {
        let topic = topic.trim().to_string();
        let handle = self.handle(session_id)?;
        match handle {
            SessionHandle::Amqp(tx) => {
                if topic.is_empty() {
                    return Err(AppError::Invalid("要取消订阅的队列名不能为空".into()));
                }
                let (done, rx) = oneshot::channel::<Result<Vec<u8>, String>>();
                tx.send(amqp::Cmd::Unconsume { queue: topic, done }).map_err(|_| gone_publish())?;
                return wait_result(rx, "取消订阅", "连接已经断开了，没有收到取消订阅的结果").await;
            }
            SessionHandle::Rocket(tx) => {
                if topic.is_empty() {
                    return Err(AppError::Invalid("要取消订阅的主题不能为空".into()));
                }
                let (done, rx) = oneshot::channel::<Result<Vec<u8>, String>>();
                tx.send(rocket::Cmd::Unsubscribe { topic, done }).map_err(|_| gone_publish())?;
                return wait_result(rx, "取消订阅", "连接已经断开了，没有收到取消订阅的结果").await;
            }
            SessionHandle::Mqtt(_) => {}
        }
        if topic.is_empty() {
            return Err(AppError::Invalid("要取消订阅的主题不能为空".into()));
        }
        let (done, rx) = oneshot::channel();
        let sender = self.sender(session_id)?;
        sender.send(Cmd::Unsubscribe { topic, done }).map_err(|_| AppError::Mq("这个 MQ 连接已经断开了".into()))?;
        match timeout(ACK_TIMEOUT, rx).await {
            Ok(Ok(r)) => r.map_err(AppError::Mq),
            Ok(Err(_)) => Err(AppError::Mq("连接已经断开了，没有收到取消订阅的结果".into())),
            Err(_) => Err(AppError::Timeout("等服务器回答取消订阅超时（10 秒）".into())),
        }
    }

    pub fn disconnect(&self, session_id: &str) -> AppResult<()> {
        let mut g = self.sessions.lock().map_err(|_| AppError::Internal("MQ 连接状态坏了".into()))?;
        if let Some((_, h)) = g.remove(session_id) {
            match h {
                SessionHandle::Mqtt(tx) => {
                    let _ = tx.send(Cmd::Disconnect);
                }
                SessionHandle::Amqp(tx) => {
                    let _ = tx.send(amqp::Cmd::Disconnect);
                }
                SessionHandle::Rocket(tx) => {
                    let _ = tx.send(rocket::Cmd::Disconnect);
                }
            }
        }
        Ok(())
    }
}

/// 等「发布」的结果（RabbitMQ 的 confirm / RocketMQ 的发送应答）
async fn wait_confirm(rx: oneshot::Receiver<Result<(), String>>, what: &str, lost: &str) -> AppResult<()> {
    match timeout(ACK_TIMEOUT, rx).await {
        Ok(Ok(r)) => r.map_err(AppError::Mq),
        Ok(Err(_)) => Err(AppError::Mq(format!("连接已经断开了，没有等到{what}的结果（{lost}）"))),
        Err(_) => Err(AppError::Timeout(format!("等服务器确认{what}超时（10 秒）"))),
    }
}

async fn wait_result(rx: oneshot::Receiver<Result<Vec<u8>, String>>, what: &str, lost: &str) -> AppResult<Vec<u8>> {
    match timeout(ACK_TIMEOUT, rx).await {
        Ok(Ok(r)) => r.map_err(AppError::Mq),
        Ok(Err(_)) => Err(AppError::Mq(lost.to_string())),
        Err(_) => Err(AppError::Timeout(format!("等服务器回答{what}超时（10 秒）"))),
    }
}

// ---------------------------------------------------------------- 命令层（薄封装）

/// 连上 MQTT 服务器。成功时服务器已经回了 CONNACK；之后的消息和断线经 `events` 送来
#[tauri::command]
pub async fn mq_connect(mgr: State<'_, MqManager>, session_id: String, config: MqConfig, events: IpcChannel<MqEvent>) -> AppResult<MqInfo> {
    let emit: Emit = Arc::new(move |e| {
        let _ = events.send(e);
    });
    mgr.connect(session_id, config, emit).await
}

/// 发一条消息。`format`：text / json / hex / base64。
/// `exchange`（RabbitMQ 的交换机，留空 = 默认交换机）、`tag` / `key`（RocketMQ 的消息标签 / 业务键）
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn mq_publish(
    mgr: State<'_, MqManager>,
    session_id: String,
    topic: String,
    payload: String,
    format: String,
    qos: u8,
    retain: bool,
    exchange: Option<String>,
    tag: Option<String>,
    key: Option<String>,
) -> AppResult<()> {
    let opts = PublishOpts { exchange: exchange.unwrap_or_default(), tag: tag.unwrap_or_default(), key: key.unwrap_or_default() };
    mgr.publish(&session_id, topic, payload, &format, qos, retain, opts).await
}

/// 订阅一个主题（RabbitMQ：队列名；RocketMQ：主题，`tag` 按标签过滤）。返回服务器给的结果码（MQTT 成功是授予的 QoS，≥ 0x80 是失败）
#[tauri::command]
pub async fn mq_subscribe(mgr: State<'_, MqManager>, session_id: String, topic: String, qos: u8, tag: Option<String>) -> AppResult<Vec<u8>> {
    mgr.subscribe(&session_id, topic, qos, tag.unwrap_or_default()).await
}

#[tauri::command]
pub async fn mq_unsubscribe(mgr: State<'_, MqManager>, session_id: String, topic: String) -> AppResult<Vec<u8>> {
    mgr.unsubscribe(&session_id, topic).await
}

#[tauri::command]
pub fn mq_disconnect(mgr: State<'_, MqManager>, session_id: String) -> AppResult<()> {
    mgr.disconnect(&session_id)
}

// ---------------------------------------------------------------- 有效载荷

pub(crate) fn decode_payload(payload: &str, format: &str) -> AppResult<Vec<u8>> {
    match format {
        "hex" => {
            let clean: Vec<u8> = payload.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
            if !clean.len().is_multiple_of(2) {
                return Err(AppError::Invalid("十六进制数据的位数要是偶数（两个字符一个字节）".into()));
            }
            let mut out = Vec::with_capacity(clean.len() / 2);
            for pair in clean.chunks(2) {
                let hi = (pair[0] as char).to_digit(16);
                let lo = (pair[1] as char).to_digit(16);
                match (hi, lo) {
                    (Some(h), Some(l)) => out.push(((h << 4) | l) as u8),
                    _ => return Err(AppError::Invalid("十六进制数据里只能有 0-9、a-f、A-F（可以插空格换行）".into())),
                }
            }
            Ok(out)
        }
        "base64" => base64::engine::general_purpose::STANDARD.decode(payload.trim().as_bytes()).map_err(|_| AppError::Invalid("不是合法的 Base64".into())),
        "text" | "json" => Ok(payload.as_bytes().to_vec()),
        other => Err(AppError::Invalid(format!("不认识的数据格式：{other}"))),
    }
}

pub(crate) fn hex_of(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------- 哪条连接

pub(crate) type Reader = Box<dyn AsyncRead + Unpin + Send>;
pub(crate) type Writer = Box<dyn AsyncWrite + Unpin + Send>;

struct SessionState {
    buf: Vec<u8>,
    version: Version,
    next_id: u16,
    pending: HashMap<u16, Wait>,
    /// 服务器发来的 QoS 2 发布，已经回了 PUBREC、还在等 PUBREL 的报文编号
    await_pubrel: HashSet<u16>,
    emit: Emit,
    sessions: Sessions,
    session_id: String,
    token: u64,
}

struct Access<'a> {
    direction: &'a str,
    topic: &'a str,
    payload: &'a [u8],
    qos: u8,
    retain: bool,
    dup: bool,
    packet_id: Option<u16>,
}

fn emit_access(st: &SessionState, a: Access) {
    (st.emit)(MqEvent::message(mk_message(a.direction, a.topic, a.payload, a.qos, a.retain, a.dup, a.packet_id, None)));
}

async fn write_pkt(writer: &mut Writer, data: &[u8]) -> Result<(), String> {
    timeout(Duration::from_secs(10), writer.write_all(data)).await.map_err(|_| "发送超时".to_string())?.map_err(|e| format!("发送失败：{e}"))
}

fn alloc_id(st: &mut SessionState) -> u16 {
    for _ in 0..65535 {
        let id = st.next_id;
        st.next_id = st.next_id.wrapping_add(1).max(1);
        if !st.pending.contains_key(&id) {
            return id;
        }
    }
    st.next_id
}

async fn handle_cmd(st: &mut SessionState, writer: &mut Writer, cmd: Cmd) -> Result<(), String> {
    match cmd {
        Cmd::Disconnect => Ok(()),
        Cmd::Publish { topic, payload, qos, retain, done } => {
            let id = if qos > 0 { alloc_id(st) } else { 0 };
            let pkt = proto::publish_packet(&topic, &payload, qos, id, retain, st.version);
            if let Err(e) = write_pkt(writer, &pkt).await {
                let _ = done.send(Err(e));
                return Ok(());
            }
            emit_access(st, Access { direction: "out", topic: &topic, payload: &payload, qos, retain, dup: false, packet_id: (qos > 0).then_some(id) });
            match qos {
                0 => {
                    let _ = done.send(Ok(()));
                }
                1 => {
                    st.pending.insert(id, Wait::Ack(done));
                }
                _ => {
                    st.pending.insert(id, Wait::PubRec(done));
                }
            }
            Ok(())
        }
        Cmd::Subscribe { topic, qos, done } => {
            let id = alloc_id(st);
            write_pkt(writer, &proto::subscribe_packet(id, &topic, qos, st.version)).await?;
            st.pending.insert(id, Wait::SubAck(done));
            Ok(())
        }
        Cmd::Unsubscribe { topic, done } => {
            let id = alloc_id(st);
            write_pkt(writer, &proto::unsubscribe_packet(id, &topic, st.version)).await?;
            st.pending.insert(id, Wait::UnsubAck(done));
            Ok(())
        }
    }
}

async fn handle_packet(st: &mut SessionState, writer: &mut Writer, pkt: Packet) -> Result<(), String> {
    match pkt {
        Packet::Publish { topic, payload, qos, retain, dup, packet_id } => {
            emit_access(st, Access { direction: "in", topic: &topic, payload: &payload, qos, retain, dup, packet_id });
            match qos {
                1 => {
                    if let Some(id) = packet_id {
                        write_pkt(writer, &proto::ack_packet(AckKind::PubAck, id)).await?;
                    }
                }
                2 => {
                    if let Some(id) = packet_id
                        && st.await_pubrel.insert(id)
                    {
                        write_pkt(writer, &proto::ack_packet(AckKind::PubRec, id)).await?;
                    }
                }
                _ => {}
            }
            Ok(())
        }
        Packet::PubAck { kind, id, reason } => {
            let v5 = st.version.is_v5();
            let fail = format!("服务器没有接受这次发布：{}", proto::ack_reason_text(reason));
            match kind {
                AckKind::PubAck => {
                    if let Some(Wait::Ack(tx)) = st.pending.remove(&id) {
                        let _ = if v5 && proto::is_failure(reason) { tx.send(Err(fail)) } else { tx.send(Ok(())) };
                    }
                }
                AckKind::PubRec => {
                    if let Some(Wait::PubRec(tx)) = st.pending.remove(&id) {
                        if v5 && proto::is_failure(reason) {
                            let _ = tx.send(Err(fail));
                        } else {
                            write_pkt(writer, &proto::ack_packet(AckKind::PubRel, id)).await?;
                            st.pending.insert(id, Wait::PubComp(tx));
                        }
                    }
                }
                AckKind::PubRel => {
                    st.await_pubrel.remove(&id);
                    write_pkt(writer, &proto::ack_packet(AckKind::PubComp, id)).await?;
                }
                AckKind::PubComp => {
                    if let Some(Wait::PubComp(tx)) = st.pending.remove(&id) {
                        let _ = if v5 && proto::is_failure(reason) { tx.send(Err(fail)) } else { tx.send(Ok(())) };
                    }
                }
            }
            Ok(())
        }
        Packet::SubAck { id, codes } => {
            if let Some(Wait::SubAck(tx)) = st.pending.remove(&id) {
                let _ = tx.send(Ok(codes));
            }
            Ok(())
        }
        Packet::UnsubAck { id, codes } => {
            if let Some(Wait::UnsubAck(tx)) = st.pending.remove(&id) {
                let _ = tx.send(Ok(codes));
            }
            Ok(())
        }
        Packet::PingResp | Packet::ConnAck { .. } => Ok(()),
        Packet::Other { kind } => {
            if kind == 14 {
                Err("服务器主动断开了连接（DISCONNECT）".into())
            } else {
                Ok(())
            }
        }
    }
}

/// 把缓冲区里已经收全的报文都处理掉（一次读到好几个报文时也按顺序都走一遍）
async fn process_buffer(st: &mut SessionState, writer: &mut Writer) -> Result<(), String> {
    loop {
        match proto::parse(&st.buf, st.version) {
            Ok(Some((pkt, used))) => {
                st.buf.drain(..used);
                handle_packet(st, writer, pkt).await?;
            }
            Ok(None) => return Ok(()),
            Err(e) => return Err(format!("服务器发来的报文不对：{e}")),
        }
    }
}

async fn run_session(mut st: SessionState, mut rx: mpsc::UnboundedReceiver<Cmd>, mut reader: Reader, mut writer: Writer, keep_alive: u16) {
    let ka = keep_alive as u64;
    let mut next_ping = if ka > 0 { Some(Instant::now() + Duration::from_secs(ka)) } else { None };
    let mut tmp = vec![0u8; 16 * 1024];
    let mut user_closed = false;
    let mut reason: Option<String> = None;
    loop {
        if let Err(e) = process_buffer(&mut st, &mut writer).await {
            reason = Some(e);
            break;
        }
        let ping_at = next_ping.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        tokio::select! {
            biased;
            cmd = rx.recv() => {
                match cmd {
                    Some(Cmd::Disconnect) => {
                        let _ = write_pkt(&mut writer, &proto::disconnect_packet()).await;
                        user_closed = true;
                        break;
                    }
                    Some(c) => {
                        if let Err(e) = handle_cmd(&mut st, &mut writer, c).await {
                            reason = Some(e);
                            break;
                        }
                    }
                    None => {
                        user_closed = true;
                        break;
                    }
                }
            }
            r = reader.read(&mut tmp) => {
                match r {
                    Ok(0) => {
                        reason = Some("服务器断开了连接".into());
                        break;
                    }
                    Ok(n) => st.buf.extend_from_slice(&tmp[..n]),
                    Err(e) => {
                        reason = Some(format!("读取失败：{e}"));
                        break;
                    }
                }
            }
            _ = tokio::time::sleep_until(ping_at), if next_ping.is_some() => {
                if let Err(e) = write_pkt(&mut writer, &proto::pingreq_packet()).await {
                    reason = Some(e);
                    break;
                }
                next_ping = Some(Instant::now() + Duration::from_secs(ka));
            }
        }
    }
    // 还在等服务器确认的命令都说清楚
    let why = reason.clone().unwrap_or_else(|| "连接已关闭".into());
    for (_, w) in st.pending.drain() {
        w.fail(&why);
    }
    if !user_closed {
        (st.emit)(MqEvent::closed(reason.unwrap_or_else(|| "连接已关闭".into())));
    }
    drop(writer);
    // 从管理器里摘掉自己（只摘这一次登录的）
    if let Ok(mut g) = st.sessions.lock()
        && g.get(&st.session_id).is_some_and(|(t, _)| *t == st.token)
    {
        g.remove(&st.session_id);
    }
}

// ---------------------------------------------------------------- 连上（TCP / TLS + CONNECT / CONNACK）

/// 建 TCP 连接，勾了 TLS 就再做 TLS 握手（三种协议共用）
pub(crate) async fn open_stream(cfg: &MqConfig) -> AppResult<(Reader, Writer)> {
    let host = cfg.host.as_str();
    let port = cfg.port;
    let tcp = TcpStream::connect((host, port)).await.map_err(|e| AppError::Mq(format!("连不上 {host}:{port}：{}", io_to_app(&e))))?;
    let _ = tcp.set_nodelay(true);
    if cfg.tls {
        let tls_cfg = tls_config(cfg.tls_verify, &cfg.tls_ca_path)?;
        let name = ServerName::try_from(host.to_string()).map_err(|_| AppError::Invalid(format!("主机名不对，TLS 没法用它校验证书：{host}")))?;
        let tls = tokio_rustls::TlsConnector::from(Arc::new(tls_cfg)).connect(name, tcp).await.map_err(|e| {
            let hint = if cfg.tls_verify { "。自签证书请去掉「校验证书」或者填上 CA 证书" } else { "" };
            AppError::Mq(format!("TLS 握手失败：{e}{hint}"))
        })?;
        let (r, w) = tokio::io::split(tls);
        Ok((Box::new(r), Box::new(w)))
    } else {
        let (r, w) = tokio::io::split(tcp);
        Ok((Box::new(r), Box::new(w)))
    }
}

async fn handshake(cfg: &MqConfig, version: Version, client_id: &str) -> AppResult<(Reader, Writer, Vec<u8>, bool)> {
    let (mut reader, mut writer) = open_stream(cfg).await?;
    let user = if cfg.username.is_empty() && cfg.password.is_empty() { None } else { Some(cfg.username.as_str()) };
    let pass = if cfg.password.is_empty() { None } else { Some(cfg.password.as_str()) };
    let pkt = proto::connect_packet(&ConnectOpts { client_id, user, pass, keep_alive: cfg.keep_alive, clean_session: cfg.clean_session, version });
    writer.write_all(&pkt).await.map_err(|e| AppError::Mq(format!("发送 CONNECT 失败：{e}")))?;
    let mut buf: Vec<u8> = Vec::new();
    let mut tmp = [0u8; 512];
    loop {
        match proto::parse(&buf, version) {
            Ok(Some((Packet::ConnAck { reason, session_present }, used))) => {
                if reason != 0 {
                    return Err(AppError::Mq(format!("服务器拒绝了连接：{}", proto::connack_text(reason, version))));
                }
                buf.drain(..used);
                return Ok((reader, writer, buf, session_present));
            }
            Ok(Some((_, used))) => {
                buf.drain(..used);
            }
            Ok(None) => {}
            Err(e) => return Err(AppError::Mq(format!("服务器发来的 CONNACK 不对：{e}"))),
        }
        let n = reader.read(&mut tmp).await.map_err(|e| AppError::Mq(format!("等待 CONNACK 时连接出错：{e}")))?;
        if n == 0 {
            return Err(AppError::Mq("服务器在回答 CONNECT 之前就断开了连接".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

// ---------------------------------------------------------------- TLS

/// 不校验证书的验证器（点了「不校验证书」）：只加密，和 birds 无关
#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(&self, _e: &CertificateDer<'_>, _i: &[CertificateDer<'_>], _n: &ServerName<'_>, _o: &[u8], _t: UnixTime) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _m: &[u8], _c: &CertificateDer<'_>, _d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(&self, _m: &[u8], _c: &CertificateDer<'_>, _d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// 读 PEM 里的证书（一个文件可以有好几段 -----BEGIN CERTIFICATE-----）
fn read_ca_pem(path: &str) -> AppResult<Vec<Vec<u8>>> {
    let p = path.trim();
    let expanded = match p.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(|h| std::path::Path::new(&h).join(rest)).unwrap_or_else(|| p.into()),
        None => std::path::PathBuf::from(p),
    };
    let text = std::fs::read_to_string(&expanded).map_err(|e| AppError::Invalid(format!("CA 证书文件读不了（{}）：{e}", expanded.display())))?;
    let mut certs = Vec::new();
    let mut in_cert = false;
    let mut b64 = String::new();
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with("-----BEGIN CERTIFICATE-----") {
            in_cert = true;
            b64.clear();
        } else if l.starts_with("-----END CERTIFICATE-----") && in_cert {
            let der = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()).map_err(|_| AppError::Invalid("CA 证书文件不是合法的 PEM".into()))?;
            certs.push(der);
            in_cert = false;
        } else if in_cert {
            b64.push_str(l);
        }
    }
    if certs.is_empty() {
        return Err(AppError::Invalid("CA 证书文件里没有证书（要 PEM 格式，-----BEGIN CERTIFICATE----- 开头）".into()));
    }
    Ok(certs)
}

fn tls_config(verify: bool, ca_path: &str) -> AppResult<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| AppError::Internal(format!("TLS 初始化失败：{e}")))?;
    if verify {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        if !ca_path.trim().is_empty() {
            for der in read_ca_pem(ca_path)? {
                roots.add(CertificateDer::from(der)).map_err(|e| AppError::Invalid(format!("CA 证书用不了：{e}")))?;
            }
        }
        Ok(builder.with_root_certificates(roots).with_no_client_auth())
    } else {
        Ok(builder.dangerous().with_custom_certificate_verifier(Arc::new(NoVerify(provider))).with_no_client_auth())
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc as umpsc;

    enum BrokerOut {
        Send(Vec<u8>),
        Close,
    }

    /// 假的 MQTT 服务器（只接一条连接）：每收到一个报文就按原样交给测试，要回什么都由测试决定
    struct Broker {
        port: u16,
        incoming: umpsc::UnboundedReceiver<(u8, Vec<u8>)>,
        outgoing: umpsc::UnboundedSender<BrokerOut>,
    }

    impl Broker {
        async fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (in_tx, incoming) = umpsc::unbounded_channel();
            let (outgoing, mut out_rx) = umpsc::unbounded_channel::<BrokerOut>();
            tokio::spawn(async move {
                let Ok((sock, _)) = listener.accept().await else { return };
                let _ = sock.set_nodelay(true);
                let (mut r, mut w) = sock.into_split();
                let mut buf: Vec<u8> = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    tokio::select! {
                        m = out_rx.recv() => match m {
                            Some(BrokerOut::Send(b)) => {
                                if w.write_all(&b).await.is_err() {
                                    break;
                                }
                            }
                            Some(BrokerOut::Close) | None => {
                                let _ = w.shutdown().await;
                                break;
                            }
                        },
                        res = r.read(&mut tmp) => match res {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                buf.extend_from_slice(&tmp[..n]);
                                loop {
                                    if buf.len() < 2 {
                                        break;
                                    }
                                    let Ok(Some((len, used))) = proto::decode_len(&buf[1..]) else { break };
                                    let total = 1 + used + len;
                                    if buf.len() < total {
                                        break;
                                    }
                                    let raw = buf[..total].to_vec();
                                    let kind = raw[0] >> 4;
                                    buf.drain(..total);
                                    if in_tx.send((kind, raw)).is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            });
            Self { port, incoming, outgoing }
        }

        async fn next(&mut self) -> (u8, Vec<u8>) {
            timeout(Duration::from_secs(3), self.incoming.recv()).await.expect("等客户端发报文超时").expect("客户端这边关了")
        }

        fn send(&self, bytes: &[u8]) {
            let _ = self.outgoing.send(BrokerOut::Send(bytes.to_vec()));
        }

        fn close(&self) {
            let _ = self.outgoing.send(BrokerOut::Close);
        }
    }

    fn connack(version: Version, reason: u8) -> Vec<u8> {
        match version {
            Version::V3 => vec![0x20, 0x02, 0x00, reason],
            Version::V5 => vec![0x20, 0x03, 0x00, reason, 0x00],
        }
    }

    fn suback(version: Version, id: u16, codes: &[u8]) -> Vec<u8> {
        let mut body = id.to_be_bytes().to_vec();
        if version.is_v5() {
            body.push(0);
        }
        body.extend_from_slice(codes);
        let mut p = vec![0x90];
        p.push(body.len() as u8);
        p.extend_from_slice(&body);
        p
    }

    fn unsuback(version: Version, id: u16) -> Vec<u8> {
        match version {
            Version::V3 => vec![0xB0, 0x02, (id >> 8) as u8, id as u8],
            Version::V5 => {
                let mut p = vec![0xB0, 0x04, (id >> 8) as u8, id as u8, 0x00, 0x00];
                p[1] = 4;
                p
            }
        }
    }

    struct Sub {
        id: u16,
        topic: String,
        qos: u8,
    }

    fn read_sub(version: Version, raw: &[u8]) -> Sub {
        let (len, used) = proto::decode_len(&raw[1..]).unwrap().unwrap();
        let body = &raw[1 + used..1 + used + len];
        let id = u16::from_be_bytes([body[0], body[1]]);
        let rest = if version.is_v5() { &body[3..] } else { &body[2..] };
        let tl = u16::from_be_bytes([rest[0], rest[1]]) as usize;
        let topic = std::str::from_utf8(&rest[2..2 + tl]).unwrap().to_string();
        Sub { id, topic, qos: rest.get(2 + tl).copied().unwrap_or(0) }
    }

    fn cfg(port: u16, version: Version) -> MqConfig {
        MqConfig {
            kind: "mqtt".into(),
            host: "127.0.0.1".into(),
            port,
            client_id: "t1".into(),
            username: "u".into(),
            password: "p".into(),
            keep_alive: 60,
            clean_session: true,
            version: version.level(),
            tls: false,
            tls_verify: true,
            tls_ca_path: String::new(),
            vhost: String::new(),
            group: String::new(),
        }
    }

    fn emit_into() -> (Emit, umpsc::UnboundedReceiver<MqEvent>) {
        let (tx, rx) = umpsc::unbounded_channel();
        let emit: Emit = Arc::new(move |e| {
            let _ = tx.send(e);
        });
        (emit, rx)
    }

    async fn next_msg(rx: &mut umpsc::UnboundedReceiver<MqEvent>) -> MqMessage {
        loop {
            let e = timeout(Duration::from_secs(3), rx.recv()).await.expect("等事件超时").expect("事件通道关了");
            if let Some(m) = e.message {
                return m;
            }
            if e.kind == "closed" {
                panic!("连接意外关闭：{:?}", e.reason);
            }
        }
    }

    async fn next_closed(rx: &mut umpsc::UnboundedReceiver<MqEvent>) -> String {
        loop {
            let e = timeout(Duration::from_secs(3), rx.recv()).await.expect("等断线事件超时").expect("事件通道关了");
            if e.kind == "closed" {
                return e.reason.unwrap_or_default();
            }
        }
    }

    #[tokio::test]
    async fn v3_connect_subscribe_publish_receive_and_disconnect() {
        let mut broker = Broker::start().await;
        let port = broker.port;
        let mgr = Arc::new(MqManager::new());
        let (emit, mut ev) = emit_into();
        let m = mgr.clone();
        let h = tokio::spawn(async move { m.connect("s1".into(), cfg(port, Version::V3), emit).await });

        // CONNECT：带 MQTT 3.1.1 的协议头和客户端 ID / 用户名 / 密码
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 1);
        assert!(raw.windows(4).any(|w| w == b"MQTT"));
        assert!(raw.windows(2).any(|w| w == b"t1"));
        broker.send(&connack(Version::V3, 0));
        let info = h.await.unwrap().unwrap();
        assert_eq!((info.protocol.as_str(), info.session_present, info.client_id.as_str()), ("3.1.1", false, "t1"));

        // 订阅
        let m = mgr.clone();
        let h = tokio::spawn(async move { m.subscribe("s1", "a/+".into(), 1, String::new()).await });
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 8);
        let sub = read_sub(Version::V3, &raw);
        assert_eq!((sub.topic.as_str(), sub.qos), ("a/+", 1));
        broker.send(&suback(Version::V3, sub.id, &[1]));
        assert_eq!(h.await.unwrap().unwrap(), vec![1]);

        // 发布 QoS 1：等 PUBACK 之后才返回
        let m = mgr.clone();
        let h = tokio::spawn(async move { m.publish("s1", "t/x".into(), "hi".into(), "text", 1, false, PublishOpts::default()).await });
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 3);
        let Ok(Some((Packet::Publish { topic, payload, qos, packet_id, .. }, _))) = proto::parse(&raw, Version::V3) else { panic!("不是 PUBLISH") };
        assert_eq!((topic.as_str(), payload.as_slice(), qos), ("t/x", b"hi".as_slice(), 1));
        let id = packet_id.unwrap();
        assert!(!h.is_finished(), "没有等到 PUBACK 就不该返回");
        broker.send(&proto::ack_packet(AckKind::PubAck, id));
        h.await.unwrap().unwrap();
        let out = next_msg(&mut ev).await;
        assert_eq!((out.direction.as_str(), out.topic.as_str(), out.text.as_deref(), out.payload_hex.as_str()), ("out", "t/x", Some("hi"), "6869"));

        // 服务器发来 QoS 1 的消息：我们要回 PUBACK
        broker.send(&proto::publish_packet("a/b", b"{\"x\":1}", 1, 77, false, Version::V3));
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 4);
        assert_eq!(raw, vec![0x40, 2, 0, 77]);
        let inc = next_msg(&mut ev).await;
        assert_eq!((inc.direction.as_str(), inc.topic.as_str(), inc.text.as_deref(), inc.qos, inc.packet_id), ("in", "a/b", Some("{\"x\":1}"), 1, Some(77)));

        // 服务器发来 QoS 2 的消息：PUBREC → 收到 PUBREL → 回 PUBCOMP
        broker.send(&proto::publish_packet("a/c", &[0xff, 0x00], 2, 88, false, Version::V3));
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 5);
        assert_eq!(raw, vec![0x50, 2, 0, 88]);
        let inc = next_msg(&mut ev).await;
        assert_eq!((inc.direction.as_str(), inc.text.is_none(), inc.payload_hex.as_str()), ("in", true, "ff00"));
        broker.send(&proto::ack_packet(AckKind::PubRel, 88));
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 7);
        assert_eq!(raw, vec![0x70, 2, 0, 88]);

        // 取消订阅
        let m = mgr.clone();
        let h = tokio::spawn(async move { m.unsubscribe("s1", "a/+".into()).await });
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 10);
        let sub = read_sub(Version::V3, &raw);
        assert_eq!(sub.topic, "a/+");
        broker.send(&unsuback(Version::V3, sub.id));
        assert!(h.await.unwrap().unwrap().is_empty());

        // 断开：发 DISCONNECT，不给界面发「断了」
        mgr.disconnect("s1").unwrap();
        let (kind, _) = broker.next().await;
        assert_eq!(kind, 14);
        if let Ok(Some(e)) = timeout(Duration::from_millis(200), ev.recv()).await {
            panic!("主动断开之后不该再有事件：{e:?}");
        }
        let e = mgr.publish("s1", "x".into(), "y".into(), "text", 0, false, PublishOpts::default()).await.unwrap_err();
        assert!(e.to_string().contains("断开"), "{e}");
    }

#[tokio::test]
    async fn v5_properties_are_skipped_and_ack_reasons_are_reported() {
        let mut broker = Broker::start().await;
        let port = broker.port;
        let mgr = Arc::new(MqManager::new());
        let (emit, mut ev) = emit_into();
        let m = mgr.clone();
        let h = tokio::spawn(async move { m.connect("s1".into(), cfg(port, Version::V5), emit).await });
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 1);
        // 协议级别 5，keep alive 后面是属性长度 0
        let pos = raw.windows(4).position(|w| w == b"MQTT").unwrap();
        assert_eq!((raw[pos + 4], raw[pos + 5]), (5, 0xC2));
        broker.send(&connack(Version::V5, 0));
        let info = h.await.unwrap().unwrap();
        assert_eq!(info.protocol, "5.0");

        // 5.0 的 SUBSCRIBE 多一个属性长度 0；SUBACK 多一个属性长度 0 和原因码
        let m = mgr.clone();
        let h = tokio::spawn(async move { m.subscribe("s1", "a/b".into(), 2, String::new()).await });
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 8);
        let sub = read_sub(Version::V5, &raw);
        assert_eq!((sub.topic.as_str(), sub.qos), ("a/b", 2));
        broker.send(&suback(Version::V5, sub.id, &[2]));
        assert_eq!(h.await.unwrap().unwrap(), vec![2]);

        // 服务器发来的 5.0 PUBLISH（带属性）：正文在属性后面
        let mut body = Vec::new();
        body.extend_from_slice(&[0, 1, b'z']);
        body.push(0); // 编号 7 之后是属性长度 0
        // 手工拼：主题 "z"、编号 7、属性长度 0、正文 "ok"
        let mut p = vec![0x32, 0, 0, 1, b'z', 0, 7, 0];
        p.extend_from_slice(b"ok");
        p[1] = (p.len() - 2) as u8;
        broker.send(&p);
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 4); // 收到 qos1 回 PUBACK
        assert_eq!(raw, vec![0x40, 2, 0, 7]);
        let inc = next_msg(&mut ev).await;
        assert_eq!((inc.topic.as_str(), inc.text.as_deref(), inc.qos), ("z", Some("ok"), 1));

        // 发布 QoS 2：PUBLISH（带编号和属性长度 0）→ PUBREC → PUBREL → PUBCOMP
        let m = mgr.clone();
        let h = tokio::spawn(async move { m.publish("s1", "t".into(), "q2".into(), "json", 2, true, PublishOpts::default()).await });
        let (kind, raw) = broker.next().await;
        assert_eq!(kind, 3);
        let id = match proto::parse(&raw, Version::V5).unwrap().unwrap().0 {
            Packet::Publish { packet_id, qos, retain, payload, .. } => {
                assert_eq!((qos, retain, payload.as_slice()), (2, true, b"q2".as_slice()));
                packet_id.unwrap()
            }
            _ => panic!(),
        };
        broker.send(&[0x50, 2, (id >> 8) as u8, id as u8]); // PUBREC
        let (kind, raw) = broker.next().await;
        assert_eq!((kind, raw[0]), (6, 0x62)); // PUBREL
        assert_eq!(&raw[2..], &id.to_be_bytes());
        broker.send(&[0x70, 2, (id >> 8) as u8, id as u8]); // PUBCOMP
        h.await.unwrap().unwrap();

        // 5.0 的 PUBACK 带失败原因码：发布要报错，说清服务器给的原因
        let m = mgr.clone();
        let h = tokio::spawn(async move { m.publish("s1", "t".into(), "no".into(), "text", 1, false, PublishOpts::default()).await });
        let (_, raw) = broker.next().await;
        let id = match proto::parse(&raw, Version::V5).unwrap().unwrap().0 {
            Packet::Publish { packet_id, .. } => packet_id.unwrap(),
            _ => panic!(),
        };
        broker.send(&[0x40, 3, (id >> 8) as u8, id as u8, 0x87]);
        let e = h.await.unwrap().unwrap_err();
        assert!(e.to_string().contains("没有权限"), "{e}");
    }

    #[tokio::test]
    async fn connack_refusal_is_reported_in_chinese() {
        for (v, reason, want) in [(Version::V3, 5, "没有权限"), (Version::V5, 0x87, "重启")] {
            let mut broker = Broker::start().await;
            let port = broker.port;
            let mgr = Arc::new(MqManager::new());
            let (emit, _ev) = emit_into();
            let m = mgr.clone();
            let h = tokio::spawn(async move { m.connect("s1".into(), cfg(port, v), emit).await });
            let (kind, _) = broker.next().await;
            assert_eq!(kind, 1);
            broker.send(&connack(v, reason));
            let e = h.await.unwrap().unwrap_err();
            assert!(e.to_string().contains(want), "{e}");
        }
    }

    #[tokio::test]
    async fn server_closing_emits_closed_and_fails_pending_publish() {
        let mut broker = Broker::start().await;
        let port = broker.port;
        let mgr = Arc::new(MqManager::new());
        let (emit, mut ev) = emit_into();
        let m = mgr.clone();
        let h = tokio::spawn(async move { m.connect("s1".into(), cfg(port, Version::V3), emit).await });
        let _ = broker.next().await;
        broker.send(&connack(Version::V3, 0));
        h.await.unwrap().unwrap();

        let m = mgr.clone();
        let h = tokio::spawn(async move { m.publish("s1", "t".into(), "hi".into(), "text", 1, false, PublishOpts::default()).await });
        let (kind, _) = broker.next().await;
        assert_eq!(kind, 3);
        broker.close();
        let e = h.await.unwrap().unwrap_err();
        assert!(e.to_string().contains("断开") || e.to_string().contains("关闭"), "{e}");
        let reason = next_closed(&mut ev).await;
        assert!(reason.contains("断开"), "{reason}");
        // 管理器里也摘掉了
        let e = mgr.publish("s1", "t".into(), "hi".into(), "text", 0, false, PublishOpts::default()).await.unwrap_err();
        assert!(e.to_string().contains("断开"), "{e}");
    }

    #[test]
    fn payload_formats_decode() {
        assert_eq!(decode_payload("hi", "text").unwrap(), b"hi");
        assert_eq!(decode_payload("{\"a\":1}", "json").unwrap(), b"{\"a\":1}");
        assert_eq!(decode_payload("de ad\nbe ef", "hex").unwrap(), vec![0xde, 0xad, 0xbe, 0xef]);
        assert!(decode_payload("abc", "hex").is_err());
        assert!(decode_payload("zz", "hex").is_err());
        assert_eq!(decode_payload("aGk=", "base64").unwrap(), b"hi");
        assert!(decode_payload("不是base64", "base64").is_err());
        assert!(decode_payload("hi", "nope").is_err());
        assert_eq!(hex_of(&[0, 0xab, 0xff]), "00abff");
    }

    #[tokio::test]
    async fn config_is_checked_before_connecting() {
        let mgr = MqManager::new();
        let (emit, _ev) = emit_into();
        let e = mgr.connect("s".into(), MqConfig { host: "  ".into(), ..cfg(1, Version::V3) }, emit.clone()).await.unwrap_err();
        assert!(e.to_string().contains("服务器地址"), "{e}");
        let e = mgr.connect("s".into(), MqConfig { host: "mqtt://x".into(), ..cfg(1, Version::V3) }, emit.clone()).await.unwrap_err();
        assert!(e.to_string().contains("主机名"), "{e}");
        let e = mgr.connect("s".into(), MqConfig { version: 9, ..cfg(1, Version::V3) }, emit).await.unwrap_err();
        assert!(e.to_string().contains("3.1.1"), "{e}");
        // 没连上的会话发命令
        let e = mgr.publish("nope", "t".into(), "x".into(), "text", 0, false, PublishOpts::default()).await.unwrap_err();
        assert!(e.to_string().contains("还没有连上"), "{e}");
    }

    #[test]
    fn generated_client_ids_are_short_and_unique() {
        let a = gen_client_id();
        let b = gen_client_id();
        assert_ne!(a, b);
        assert!(a.starts_with("qimen-") && a.len() <= 23, "{a}");
    }
}
