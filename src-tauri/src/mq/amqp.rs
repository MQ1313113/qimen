//! RabbitMQ：AMQP 0-9-1 客户端（只做调试用得到的部分）。
//!
//! - 一条连接、一条通道（channel 1），打开 publisher confirms：发布等服务器的 `basic.ack` 才算成功，
//!   发到没有队列的路由键时（mandatory）服务器回 `basic.return`，按失败报给界面。
//! - 订阅队列：先被动声明（看队列在不在），不在就建一个非持久化的（durable=false, auto-delete=false），
//!   然后 `basic.consume`（自动确认）。队列参数冲突（406）会如实报错。
//! - 服务器关掉通道（如发到不存在的交换机、队列被删）：回 `channel.close-ok`，把原因报给正在等的那条命令，
//!   然后重开通道（channel.open + confirm.select），把之前订阅着的队列重新订阅上。
//! - 收到的消息按 `basic.deliver` + 内容头 + 内容体拼起来交给界面；内容头里的 content-type / headers 放进 detail。
//! - 心跳按协商的间隔发；服务器两个心跳周期没动静就当断了。

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout};

use super::{
    ACK_TIMEOUT, CONNECT_TIMEOUT, Emit, MqConfig, MqEvent, MqInfo, Reader, SessionHandle, Sessions, Writer, mk_message, open_stream,
    register_session,
};
use crate::error::{AppError, AppResult};

const PROTOCOL_HEADER: [u8; 8] = *b"AMQP\x00\x00\x09\x01";
const CHANNEL: u16 = 1;
const FRAME_METHOD: u8 = 1;
const FRAME_HEADER: u8 = 2;
const FRAME_BODY: u8 = 3;
const FRAME_HEARTBEAT: u8 = 8;
const FRAME_END: u8 = 0xCE;
/// 我们想要的帧上限、心跳间隔（秒）；和服务器协商时取小的
const WANT_FRAME_MAX: u32 = 131_072;
const WANT_HEARTBEAT: u16 = 30;

// ---------------------------------------------------------------- 发给后台循环的命令

pub(crate) enum Cmd {
    Publish { exchange: String, routing_key: String, payload: Vec<u8>, content_type: Option<String>, done: oneshot::Sender<Result<(), String>> },
    Consume { queue: String, done: oneshot::Sender<Result<Vec<u8>, String>> },
    Unconsume { queue: String, done: oneshot::Sender<Result<Vec<u8>, String>> },
    Disconnect,
}

// ---------------------------------------------------------------- 字节读写

struct Cur<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cur<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0 }
    }
    fn need(&self, n: usize) -> Result<(), String> {
        if self.i + n > self.b.len() { Err("报文太短".into()) } else { Ok(()) }
    }
    fn u8(&mut self) -> Result<u8, String> {
        self.need(1)?;
        let v = self.b[self.i];
        self.i += 1;
        Ok(v)
    }
    fn u16(&mut self) -> Result<u16, String> {
        self.need(2)?;
        let v = u16::from_be_bytes([self.b[self.i], self.b[self.i + 1]]);
        self.i += 2;
        Ok(v)
    }
    fn u32(&mut self) -> Result<u32, String> {
        self.need(4)?;
        let mut a = [0u8; 4];
        a.copy_from_slice(&self.b[self.i..self.i + 4]);
        self.i += 4;
        Ok(u32::from_be_bytes(a))
    }
    fn u64(&mut self) -> Result<u64, String> {
        self.need(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(&self.b[self.i..self.i + 8]);
        self.i += 8;
        Ok(u64::from_be_bytes(a))
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        self.need(n)?;
        let s = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(s)
    }
    fn short(&mut self) -> Result<&'a [u8], String> {
        let n = self.u8()? as usize;
        self.take(n)
    }
    fn long(&mut self) -> Result<&'a [u8], String> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn short_s(&mut self) -> Result<String, String> {
        Ok(String::from_utf8_lossy(self.short()?).to_string())
    }
    /// 字段表（RabbitMQ 的 header / 服务器属性）：解析成「键 → 给人看的文字」
    fn table(&mut self) -> Result<Vec<(String, String)>, String> {
        let len = self.u32()? as usize;
        self.need(len)?;
        let end = self.i + len;
        let mut out = Vec::new();
        while self.i < end {
            let k = self.short_s()?;
            let v = self.field(0)?;
            out.push((k, v));
        }
        self.i = end;
        Ok(out)
    }
    fn field(&mut self, depth: u8) -> Result<String, String> {
        if depth > 8 {
            return Err("字段表嵌套太深".into());
        }
        let t = self.u8()?;
        Ok(match t {
            b't' => {
                if self.u8()? != 0 { "true".into() } else { "false".into() }
            }
            b'b' => (self.u8()? as i8).to_string(),
            b'B' => self.u8()?.to_string(),
            b's' => (self.u16()? as i16).to_string(),
            b'u' => self.u16()?.to_string(),
            b'I' => (self.u32()? as i32).to_string(),
            b'i' => self.u32()?.to_string(),
            b'l' => (self.u64()? as i64).to_string(),
            b'L' => self.u64()?.to_string(),
            b'f' => f32::from_bits(self.u32()?).to_string(),
            b'd' => f64::from_bits(self.u64()?).to_string(),
            b'D' => {
                let scale = self.u8()?;
                let v = self.u32()? as i32;
                format!("{v}e-{scale}")
            }
            b'S' => String::from_utf8_lossy(self.long()?).to_string(),
            b'x' => format!("<{} 字节>", self.long()?.len()),
            b'T' => self.u64()?.to_string(),
            b'V' => String::new(),
            b'F' => {
                let t = self.table()?;
                format!("{{{}}}", fmt_pairs(&t))
            }
            b'A' => {
                let len = self.u32()? as usize;
                self.need(len)?;
                let end = self.i + len;
                let mut items = Vec::new();
                while self.i < end {
                    items.push(self.field(depth + 1)?);
                }
                format!("[{}]", items.join(", "))
            }
            other => return Err(format!("不认识的字段类型 0x{other:02x}")),
        })
    }
}

fn fmt_pairs(pairs: &[(String, String)]) -> String {
    pairs.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ")
}

fn put_short(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    let n = b.len().min(255);
    out.push(n as u8);
    out.extend_from_slice(&b[..n]);
}

fn put_long(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_be_bytes());
    out.extend_from_slice(b);
}

fn put_table(out: &mut Vec<u8>, pairs: &[(&str, &str)]) {
    let mut inner = Vec::new();
    for (k, v) in pairs {
        put_short(&mut inner, k);
        inner.push(b'S');
        put_long(&mut inner, v.as_bytes());
    }
    out.extend_from_slice(&(inner.len() as u32).to_be_bytes());
    out.extend_from_slice(&inner);
}

// ---------------------------------------------------------------- 帧

struct Frame {
    kind: u8,
    channel: u16,
    payload: Vec<u8>,
}

fn take_frame(buf: &mut Vec<u8>) -> Result<Option<Frame>, String> {
    if buf.len() < 7 {
        return Ok(None);
    }
    let kind = buf[0];
    let channel = u16::from_be_bytes([buf[1], buf[2]]);
    let size = u32::from_be_bytes([buf[3], buf[4], buf[5], buf[6]]) as usize;
    if size > 256 * 1024 * 1024 {
        return Err(format!("服务器发来的帧太大（{size} 字节）"));
    }
    if buf.len() < 7 + size + 1 {
        return Ok(None);
    }
    if buf[7 + size] != FRAME_END {
        return Err("服务器发来的帧结尾不对（不是 0xCE）".into());
    }
    let payload = buf[7..7 + size].to_vec();
    buf.drain(..8 + size);
    Ok(Some(Frame { kind, channel, payload }))
}

async fn write_frame(w: &mut Writer, kind: u8, channel: u16, payload: &[u8]) -> Result<(), String> {
    let mut v = Vec::with_capacity(payload.len() + 8);
    v.push(kind);
    v.extend_from_slice(&channel.to_be_bytes());
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.extend_from_slice(payload);
    v.push(FRAME_END);
    timeout(Duration::from_secs(10), w.write_all(&v)).await.map_err(|_| "发送超时".to_string())?.map_err(|e| format!("发送失败：{e}"))
}

async fn read_frame(r: &mut Reader, buf: &mut Vec<u8>) -> AppResult<Frame> {
    let mut tmp = vec![0u8; 16 * 1024];
    loop {
        if let Some(f) = take_frame(buf).map_err(|e| AppError::Mq(format!("AMQP 协议出错：{e}")))? {
            return Ok(f);
        }
        let n = r.read(&mut tmp).await.map_err(|e| AppError::Mq(format!("读取失败：{e}")))?;
        if n == 0 {
            return Err(AppError::Mq("服务器断开了连接".into()));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

/// 服务器关闭连接 / 通道时给的原因（中文 + 原文）
fn close_text(code: u16, text: &str) -> String {
    let what = match code {
        200 => "正常关闭",
        311 => "内容不对（CONTENT_TOO_LARGE）",
        312 => "没有队列接收（NO_ROUTE）",
        313 => "没有消费者（NO_CONSUMERS）",
        320 => "连接被服务器强制关闭（CONNECTION_FORCED）",
        402 => "无效的路径（INVALID_PATH）",
        403 => "没有权限（ACCESS_REFUSED）",
        404 => "不存在（NOT_FOUND）",
        405 => "被占用（RESOURCE_LOCKED）",
        406 => "和已有的设置冲突（PRECONDITION_FAILED）",
        501 => "帧格式不对（FRAME_ERROR）",
        502 => "语法不对（SYNTAX_ERROR）",
        503 => "命令不对（COMMAND_INVALID）",
        504 => "通道出错（CHANNEL_ERROR）",
        505 => "帧的顺序不对（UNEXPECTED_FRAME）",
        506 => "资源出错（RESOURCE_ERROR）",
        530 => "不允许（NOT_ALLOWED）",
        540 => "参数不对（NOT_IMPLEMENTED）",
        541 => "服务器内部错误（INTERNAL_ERROR）",
        _ => "出错",
    };
    format!("{what} {code} {text}")
}

fn with_hint(e: AppError, hint: &str) -> AppError {
    match e {
        AppError::Mq(m) => AppError::Mq(format!("{hint}：{m}")),
        other => other,
    }
}

// ---------------------------------------------------------------- 握手

struct Conn {
    reader: Reader,
    writer: Writer,
    buf: Vec<u8>,
}

impl Conn {
    async fn send(&mut self, kind: u8, channel: u16, payload: &[u8]) -> AppResult<()> {
        write_frame(&mut self.writer, kind, channel, payload).await.map_err(AppError::Mq)
    }
    async fn method(&mut self, channel: u16, class: u16, method: u16, args: &[u8]) -> AppResult<()> {
        let mut p = Vec::with_capacity(4 + args.len());
        p.extend_from_slice(&class.to_be_bytes());
        p.extend_from_slice(&method.to_be_bytes());
        p.extend_from_slice(args);
        self.send(FRAME_METHOD, channel, &p).await
    }
    /// 等服务器的一个方法帧。服务器回 Connection.Close 时翻成中文错误（`hint` 说明是哪一步）
    async fn expect_method(&mut self, class: u16, method: u16, hint: &str) -> AppResult<Vec<u8>> {
        loop {
            let f = read_frame(&mut self.reader, &mut self.buf).await?;
            if f.kind == FRAME_HEARTBEAT {
                continue;
            }
            if f.kind != FRAME_METHOD {
                return Err(AppError::Mq(format!("{hint}：服务器发来的不是方法帧")));
            }
            let mut c = Cur::new(&f.payload);
            let cl = c.u16().map_err(AppError::Mq)?;
            let me = c.u16().map_err(AppError::Mq)?;
            if f.channel == 0 && cl == 10 && me == 50 {
                let mut c = Cur::new(&f.payload[4..]);
                let code = c.u16().unwrap_or(0);
                let text = c.short_s().unwrap_or_default();
                return Err(AppError::Mq(format!("{hint}：{}", close_text(code, &text))));
            }
            if cl == class && me == method {
                return Ok(f.payload[4..].to_vec());
            }
            return Err(AppError::Mq(format!("{hint}：服务器回了意外的方法 {cl}.{me}")));
        }
    }
}

struct Handshaken {
    conn: Conn,
    frame_max: u32,
    heartbeat: u16,
    server: String,
}

async fn handshake(cfg: &MqConfig) -> AppResult<Handshaken> {
    let (reader, writer) = open_stream(cfg).await?;
    let mut c = Conn { reader, writer, buf: Vec::new() };
    timeout(Duration::from_secs(10), c.writer.write_all(&PROTOCOL_HEADER))
        .await
        .map_err(|_| AppError::Mq("发送 AMQP 协议头超时".into()))?
        .map_err(|e| AppError::Mq(format!("发送 AMQP 协议头失败：{e}")))?;

    // Connection.Start
    let args = c.expect_method(10, 10, "连接 RabbitMQ").await?;
    let mut cur = Cur::new(&args);
    let _major = cur.u8().map_err(AppError::Mq)?;
    let _minor = cur.u8().map_err(AppError::Mq)?;
    let props = cur.table().map_err(AppError::Mq)?;
    let mechs = String::from_utf8_lossy(cur.long().map_err(AppError::Mq)?).to_string();
    let _locales = cur.long().map_err(AppError::Mq)?;
    if !mechs.split_whitespace().any(|m| m == "PLAIN") {
        return Err(AppError::Mq(format!("这个服务器不支持 PLAIN 登录（支持：{mechs}）")));
    }
    let get = |k: &str| props.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
    let product = get("product");
    let version = get("version");
    let server = match (product.is_empty(), version.is_empty()) {
        (true, true) => "RabbitMQ".to_string(),
        (false, true) => product,
        (true, false) => format!("RabbitMQ {version}"),
        (false, false) => format!("{product} {version}"),
    };

    // Connection.Start-Ok（PLAIN）
    let mut a = Vec::new();
    put_table(&mut a, &[("product", "Qimen"), ("version", env!("CARGO_PKG_VERSION")), ("platform", "Rust"), ("information", "Qimen MQ 调试")]);
    put_short(&mut a, "PLAIN");
    let mut resp = Vec::with_capacity(cfg.username.len() + cfg.password.len() + 2);
    resp.push(0);
    resp.extend_from_slice(cfg.username.as_bytes());
    resp.push(0);
    resp.extend_from_slice(cfg.password.as_bytes());
    put_long(&mut a, &resp);
    put_short(&mut a, "en_US");
    c.method(0, 10, 11, &a).await?;

    // Connection.Tune
    let args = c.expect_method(10, 30, "登录").await.map_err(|e| with_hint(e, "登录被拒绝（用户名或密码不对，或者这个账号不让登录）"))?;
    let mut cur = Cur::new(&args);
    let ch_max = cur.u16().map_err(AppError::Mq)?;
    let fm = cur.u32().map_err(AppError::Mq)?;
    let hb = cur.u16().map_err(AppError::Mq)?;
    let frame_max = if fm == 0 { WANT_FRAME_MAX } else { fm.min(WANT_FRAME_MAX) };
    let heartbeat = if hb == 0 { WANT_HEARTBEAT } else { hb.min(WANT_HEARTBEAT) };
    let mut a = Vec::new();
    a.extend_from_slice(&ch_max.to_be_bytes());
    a.extend_from_slice(&frame_max.to_be_bytes());
    a.extend_from_slice(&heartbeat.to_be_bytes());
    c.method(0, 10, 31, &a).await?;

    // Connection.Open（虚拟主机）
    let mut a = Vec::new();
    put_short(&mut a, &cfg.vhost);
    put_short(&mut a, "");
    a.push(0);
    c.method(0, 10, 40, &a).await?;
    c.expect_method(10, 41, "打开虚拟主机").await.map_err(|e| with_hint(e, &format!("打开虚拟主机 \"{}\" 失败（虚拟主机不存在，或者这个账号没有权限）", cfg.vhost)))?;

    // Channel.Open + Confirm.Select
    let mut a = Vec::new();
    put_short(&mut a, "");
    c.method(CHANNEL, 20, 10, &a).await?;
    c.expect_method(20, 11, "打开通道").await?;
    c.method(CHANNEL, 85, 10, &[0]).await?;
    c.expect_method(85, 11, "打开发布确认").await?;

    Ok(Handshaken { conn: c, frame_max, heartbeat, server })
}

// ---------------------------------------------------------------- 连上

pub(crate) async fn connect(cfg: &MqConfig, emit: Emit, sessions: Sessions, session_id: String, token: u64) -> AppResult<MqInfo> {
    let host = cfg.host.clone();
    let port = cfg.port;
    let tls = cfg.tls;
    let hs = match timeout(CONNECT_TIMEOUT, handshake(cfg)).await {
        Ok(r) => r?,
        Err(_) => {
            let hint = if tls { "。已勾选 TLS：如果这个端口没有启用 TLS，也会表现为超时" } else { "" };
            return Err(AppError::Timeout(format!("连接 {host}:{port} 超时（10 秒）{hint}")));
        }
    };
    let (tx, rx) = mpsc::unbounded_channel();
    register_session(&sessions, &session_id, token, SessionHandle::Amqp(tx));
    let st = St {
        emit,
        sessions,
        session_id,
        token,
        frame_max: hs.frame_max,
        heartbeat: hs.heartbeat,
        next_seq: 1,
        pending: HashMap::new(),
        rpc: VecDeque::new(),
        asm: None,
        subs: Vec::new(),
        tags: HashMap::new(),
        redo: Vec::new(),
        returned: None,
        last_rx: Instant::now(),
    };
    tokio::spawn(run(st, rx, hs.conn.reader, hs.conn.writer, hs.conn.buf));
    Ok(MqInfo { protocol: "AMQP 0-9-1".into(), session_present: false, client_id: String::new(), server: Some(hs.server) })
}

// ---------------------------------------------------------------- 后台循环

struct Outgoing {
    exchange: String,
    routing_key: String,
    payload: Vec<u8>,
}

struct PendingPub {
    done: oneshot::Sender<Result<(), String>>,
    out: Outgoing,
}

enum Then {
    User(oneshot::Sender<Result<Vec<u8>, String>>),
    /// 通道被服务器关掉之后自动恢复的订阅：成败只发提醒
    Auto,
}

impl Then {
    fn ok(self) {
        if let Then::User(tx) = self {
            let _ = tx.send(Ok(vec![0]));
        }
    }
    fn fail(self, why: &str, emit: &Emit) {
        match self {
            Then::User(tx) => {
                let _ = tx.send(Err(why.to_string()));
            }
            Then::Auto => emit(MqEvent::notice(why.to_string())),
        }
    }
}

enum Rpc {
    Open,
    Confirm,
    Declare { queue: String, passive: bool, then: Then },
    Consume { queue: String, then: Then },
    Cancel { queue: String, done: oneshot::Sender<Result<Vec<u8>, String>> },
}

impl Rpc {
    fn fail(self, why: &str, emit: &Emit) {
        match self {
            Rpc::Declare { then, .. } | Rpc::Consume { then, .. } => then.fail(why, emit),
            Rpc::Cancel { done, .. } => {
                let _ = done.send(Err(why.to_string()));
            }
            Rpc::Open | Rpc::Confirm => {}
        }
    }
}

#[derive(Default)]
struct Props {
    content_type: Option<String>,
    headers: Vec<(String, String)>,
    delivery_mode: Option<u8>,
    correlation_id: Option<String>,
    reply_to: Option<String>,
    message_id: Option<String>,
    app_id: Option<String>,
}

enum AsmWhat {
    Deliver { consumer_tag: String, redelivered: bool, exchange: String, routing_key: String },
    Return { reply_code: u16, reply_text: String },
}

struct Asm {
    what: AsmWhat,
    props: Props,
    body_size: Option<u64>,
    body: Vec<u8>,
}

struct St {
    emit: Emit,
    sessions: Sessions,
    session_id: String,
    token: u64,
    frame_max: u32,
    heartbeat: u16,
    next_seq: u64,
    pending: HashMap<u64, PendingPub>,
    rpc: VecDeque<Rpc>,
    asm: Option<Asm>,
    /// 订阅着的队列（按订阅的先后）
    subs: Vec<String>,
    /// consumer tag → 队列
    tags: HashMap<String, String>,
    /// 通道重开之后要新建的队列（被动声明时 404）
    redo: Vec<(String, Then)>,
    /// 最近一次 basic.return（发到没有队列的路由键）
    returned: Option<(u16, String)>,
    last_rx: Instant,
}

async fn run(mut st: St, mut rx: mpsc::UnboundedReceiver<Cmd>, mut reader: Reader, mut writer: Writer, mut buf: Vec<u8>) {
    let mut tmp = vec![0u8; 16 * 1024];
    let mut user_closed = false;
    let mut reason: Option<String> = None;
    let hb_every = Duration::from_secs(st.heartbeat as u64);
    let mut next_hb = Instant::now() + hb_every;
    loop {
        // 先处理已经收全的帧
        loop {
            let f = match take_frame(&mut buf) {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(e) => {
                    reason = Some(format!("AMQP 协议出错：{e}"));
                    break;
                }
            };
            if let Err(e) = st.on_frame(f, &mut writer).await {
                reason = Some(e);
                break;
            }
        }
        if reason.is_some() {
            break;
        }
        if st.heartbeat > 0 && st.last_rx.elapsed() > hb_every * 2 {
            reason = Some(format!("服务器 {} 秒没有动静（两个心跳周期），连接可能已经断了", st.heartbeat as u64 * 2));
            break;
        }
        tokio::select! {
            biased;
            cmd = rx.recv() => {
                match cmd {
                    Some(Cmd::Disconnect) => {
                        let mut a = Vec::new();
                        a.extend_from_slice(&200u16.to_be_bytes());
                        put_short(&mut a, "Goodbye");
                        a.extend_from_slice(&0u16.to_be_bytes());
                        a.extend_from_slice(&0u16.to_be_bytes());
                        let _ = st.method(&mut writer, 0, 10, 50, &a).await;
                        user_closed = true;
                        break;
                    }
                    Some(c) => {
                        if let Err(e) = st.handle(&mut writer, c).await {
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
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    Err(e) => {
                        reason = Some(format!("读取失败：{e}"));
                        break;
                    }
                }
            }
            _ = tokio::time::sleep_until(next_hb), if st.heartbeat > 0 => {
                if let Err(e) = write_frame(&mut writer, FRAME_HEARTBEAT, 0, &[]).await {
                    reason = Some(e);
                    break;
                }
                next_hb = Instant::now() + hb_every;
            }
        }
    }
    let why = reason.clone().unwrap_or_else(|| "连接已关闭".into());
    for (_, p) in st.pending.drain() {
        let _ = p.done.send(Err(why.clone()));
    }
    for r in st.rpc.drain(..) {
        r.fail(&why, &st.emit);
    }
    for (_, then) in st.redo.drain(..) {
        then.fail(&why, &st.emit);
    }
    if !user_closed {
        (st.emit)(MqEvent::closed(reason.unwrap_or_else(|| "连接已关闭".into())));
    }
    drop(writer);
    drop(reader);
    if let Ok(mut g) = st.sessions.lock()
        && g.get(&st.session_id).is_some_and(|(t, _)| *t == st.token)
    {
        g.remove(&st.session_id);
    }
}

impl St {
    async fn method(&self, w: &mut Writer, channel: u16, class: u16, method: u16, args: &[u8]) -> Result<(), String> {
        let mut p = Vec::with_capacity(4 + args.len());
        p.extend_from_slice(&class.to_be_bytes());
        p.extend_from_slice(&method.to_be_bytes());
        p.extend_from_slice(args);
        write_frame(w, FRAME_METHOD, channel, &p).await
    }

    async fn handle(&mut self, w: &mut Writer, cmd: Cmd) -> Result<(), String> {
        match cmd {
            Cmd::Disconnect => Ok(()),
            Cmd::Publish { exchange, routing_key, payload, content_type, done } => {
                let seq = self.next_seq;
                self.next_seq += 1;
                self.pending.insert(seq, PendingPub { done, out: Outgoing { exchange: exchange.clone(), routing_key: routing_key.clone(), payload: payload.clone() } });
                let mut args = Vec::new();
                args.extend_from_slice(&0u16.to_be_bytes());
                put_short(&mut args, &exchange);
                put_short(&mut args, &routing_key);
                args.push(1); // mandatory：没有队列接收时服务器会回 basic.return
                self.method(w, CHANNEL, 60, 40, &args).await?;
                let hdr = content_header(payload.len() as u64, content_type.as_deref());
                write_frame(w, FRAME_HEADER, CHANNEL, &hdr).await?;
                let max = (self.frame_max as usize).saturating_sub(8).max(1024);
                for chunk in payload.chunks(max) {
                    write_frame(w, FRAME_BODY, CHANNEL, chunk).await?;
                }
                Ok(())
            }
            Cmd::Consume { queue, done } => {
                self.rpc.push_back(Rpc::Declare { queue: queue.clone(), passive: true, then: Then::User(done) });
                self.send_declare(w, &queue, true).await
            }
            Cmd::Unconsume { queue, done } => {
                let tag = self.tags.iter().find(|(_, q)| **q == queue).map(|(t, _)| t.clone());
                match tag {
                    Some(tag) => {
                        self.rpc.push_back(Rpc::Cancel { queue, done });
                        let mut args = Vec::new();
                        put_short(&mut args, &tag);
                        args.push(0);
                        self.method(w, CHANNEL, 60, 30, &args).await
                    }
                    None => {
                        self.subs.retain(|q| q != &queue);
                        let _ = done.send(Ok(vec![0]));
                        Ok(())
                    }
                }
            }
        }
    }

    async fn send_declare(&mut self, w: &mut Writer, queue: &str, passive: bool) -> Result<(), String> {
        let mut args = Vec::new();
        args.extend_from_slice(&0u16.to_be_bytes());
        put_short(&mut args, queue);
        // 位：passive=1、durable=2、exclusive=4、auto-delete=8、no-wait=16。
        // 被动查询只带 passive。自动建队列用「独占」：RabbitMQ 4.x 起默认不许声明非持久、非独占的
        // 队列（transient_nonexcl_queues）；独占队列在连接断开时自动删掉、不给服务器留垃圾。
        // 不能加 auto-delete：通道一关（比如发到不存在的交换机）队列就被删，通道重开之后订阅恢复不了。
        args.push(if passive { 1 } else { 4 });
        args.extend_from_slice(&0u32.to_be_bytes());
        self.method(w, CHANNEL, 50, 10, &args).await
    }

    async fn send_consume(&mut self, w: &mut Writer, queue: &str) -> Result<(), String> {
        let mut args = Vec::new();
        args.extend_from_slice(&0u16.to_be_bytes());
        put_short(&mut args, queue);
        put_short(&mut args, "");
        args.push(2); // no-ack：收到就算确认
        args.extend_from_slice(&0u32.to_be_bytes());
        self.method(w, CHANNEL, 60, 20, &args).await
    }

    /// 通道被服务器关掉之后重开：channel.open + confirm.select，然后恢复订阅
    async fn reopen(&mut self, w: &mut Writer) -> Result<(), String> {
        self.tags.clear();
        self.asm = None;
        self.next_seq = 1;
        self.rpc.push_back(Rpc::Open);
        let mut args = Vec::new();
        put_short(&mut args, "");
        self.method(w, CHANNEL, 20, 10, &args).await
    }

    async fn on_frame(&mut self, f: Frame, w: &mut Writer) -> Result<(), String> {
        self.last_rx = Instant::now();
        match f.kind {
            FRAME_HEARTBEAT => return Ok(()),
            FRAME_HEADER => return self.on_header(&f.payload),
            FRAME_BODY => return self.on_body(&f.payload),
            FRAME_METHOD => {}
            _ => return Ok(()),
        }
        let mut c = Cur::new(&f.payload);
        let class = c.u16()?;
        let method = c.u16()?;
        match (f.channel, class, method) {
            // ---- 连接级
            (0, 10, 50) => {
                let code = c.u16().unwrap_or(0);
                let text = c.short_s().unwrap_or_default();
                let _ = self.method(w, 0, 10, 51, &[]).await;
                return Err(format!("服务器关闭了连接：{}", close_text(code, &text)));
            }
            (0, 10, 51) => {}
            (0, 10, 60) => (self.emit)(MqEvent::notice("服务器资源告警（内存或磁盘不够），连接被阻塞，发布可能会卡住".into())),
            (0, 10, 61) => (self.emit)(MqEvent::notice("服务器资源恢复正常，连接不再阻塞".into())),
            // ---- 通道
            (_, 20, 11) => {
                let Some(Rpc::Open) = self.rpc.pop_front() else {
                    return Err("服务器回了意外的 Channel.Open-Ok".into());
                };
                self.rpc.push_back(Rpc::Confirm);
                self.method(w, CHANNEL, 85, 10, &[0]).await?;
            }
            (_, 85, 11) => {
                let Some(Rpc::Confirm) = self.rpc.pop_front() else {
                    return Err("服务器回了意外的 Confirm.Select-Ok".into());
                };
                // 恢复：先建新队列，再恢复原来的订阅
                let redo = std::mem::take(&mut self.redo);
                for (queue, then) in redo {
                    self.rpc.push_back(Rpc::Declare { queue: queue.clone(), passive: false, then });
                    self.send_declare(w, &queue, false).await?;
                }
                let subs = self.subs.clone();
                for queue in subs {
                    self.rpc.push_back(Rpc::Declare { queue: queue.clone(), passive: true, then: Then::Auto });
                    self.send_declare(w, &queue, true).await?;
                }
            }
            (_, 20, 40) => {
                let code = c.u16()?;
                let text = c.short_s()?;
                let _ = self.method(w, CHANNEL, 20, 41, &[]).await;
                let why = format!("通道被服务器关闭：{}", close_text(code, &text));
                for (_, p) in self.pending.drain() {
                    let _ = p.done.send(Err(why.clone()));
                }
                let front = self.rpc.pop_front();
                for r in self.rpc.drain(..) {
                    r.fail(&why, &self.emit);
                }
                match front {
                    Some(Rpc::Declare { queue, passive: true, then }) if code == 404 => {
                        // 队列不存在：重开通道之后建一个
                        match then {
                            Then::Auto => {
                                self.subs.retain(|q| q != &queue);
                                (self.emit)(MqEvent::notice(format!("队列 {queue} 已经不在了（被删掉了？），没法自动恢复订阅")));
                            }
                            Then::User(tx) => self.redo.push((queue, Then::User(tx))),
                        }
                    }
                    Some(r) => r.fail(&why, &self.emit),
                    None => {}
                }
                self.reopen(w).await?;
            }
            (_, 20, 41) => {}
            // ---- 队列 / 消费
            (_, 50, 11) => {
                let queue = match self.rpc.pop_front() {
                    Some(Rpc::Declare { queue, then, .. }) => {
                        self.rpc.push_back(Rpc::Consume { queue: queue.clone(), then });
                        queue
                    }
                    _ => return Err("服务器回了意外的 Queue.Declare-Ok".into()),
                };
                self.send_consume(w, &queue).await?;
            }
            (_, 60, 21) => {
                let tag = c.short_s()?;
                match self.rpc.pop_front() {
                    Some(Rpc::Consume { queue, then }) => {
                        self.tags.insert(tag, queue.clone());
                        if !self.subs.contains(&queue) {
                            self.subs.push(queue);
                        }
                        then.ok();
                    }
                    _ => return Err("服务器回了意外的 Basic.Consume-Ok".into()),
                }
            }
            (_, 60, 31) => {
                let _tag = c.short_s()?;
                if let Some(Rpc::Cancel { queue, done }) = self.rpc.pop_front() {
                    self.tags.retain(|_, q| *q != queue);
                    self.subs.retain(|q| *q != queue);
                    let _ = done.send(Ok(vec![0]));
                }
            }
            (_, 60, 30) => {
                // 服务器取消了消费者（队列被删掉了）
                let tag = c.short_s()?;
                let nowait = c.u8()? & 1 != 0;
                if let Some(queue) = self.tags.remove(&tag) {
                    self.subs.retain(|q| *q != queue);
                    (self.emit)(MqEvent::notice(format!("服务器取消了订阅：队列 {queue} 已经不在了（被删掉了？）")));
                }
                if !nowait {
                    let mut a = Vec::new();
                    put_short(&mut a, &tag);
                    let _ = self.method(w, CHANNEL, 60, 31, &a).await;
                }
            }
            // ---- 发布确认
            (_, 60, 80) => {
                let tag = c.u64()?;
                let multiple = c.u8()? & 1 != 0;
                self.on_confirm(tag, multiple, true, None);
            }
            (_, 60, 120) => {
                let tag = c.u64()?;
                let bits = c.u8()?;
                self.on_confirm(tag, bits & 1 != 0, false, Some(if bits & 2 != 0 { "服务器拒收了这条消息（nack，已放回队列）".into() } else { "服务器拒收了这条消息（nack）".into() }));
            }
            // ---- 收到的消息
            (_, 60, 60) => {
                let consumer_tag = c.short_s()?;
                let _delivery_tag = c.u64()?;
                let redelivered = c.u8()? & 1 != 0;
                let exchange = c.short_s()?;
                let routing_key = c.short_s()?;
                self.asm = Some(Asm { what: AsmWhat::Deliver { consumer_tag, redelivered, exchange, routing_key }, props: Props::default(), body_size: None, body: Vec::new() });
            }
            (_, 60, 50) => {
                let reply_code = c.u16()?;
                let reply_text = c.short_s()?;
                let _exchange = c.short_s()?;
                let _routing_key = c.short_s()?;
                self.asm = Some(Asm { what: AsmWhat::Return { reply_code, reply_text }, props: Props::default(), body_size: None, body: Vec::new() });
            }
            _ => {}
        }
        Ok(())
    }

    fn on_header(&mut self, payload: &[u8]) -> Result<(), String> {
        let Some(asm) = self.asm.as_mut() else {
            return Err("收到了意外的内容头帧".into());
        };
        let mut c = Cur::new(payload);
        let class = c.u16()?;
        let _weight = c.u16()?;
        let size = c.u64()?;
        asm.body_size = Some(size);
        if class == 60 {
            let flags = c.u16()?;
            if flags & 0x8000 != 0 {
                asm.props.content_type = Some(c.short_s()?);
            }
            if flags & 0x4000 != 0 {
                let _ = c.short_s()?;
            }
            if flags & 0x2000 != 0 {
                asm.props.headers = c.table()?;
            }
            if flags & 0x1000 != 0 {
                asm.props.delivery_mode = Some(c.u8()?);
            }
            if flags & 0x0800 != 0 {
                let _ = c.u8()?;
            }
            if flags & 0x0400 != 0 {
                asm.props.correlation_id = Some(c.short_s()?);
            }
            if flags & 0x0200 != 0 {
                asm.props.reply_to = Some(c.short_s()?);
            }
            if flags & 0x0100 != 0 {
                let _ = c.short_s()?;
            }
            if flags & 0x0080 != 0 {
                asm.props.message_id = Some(c.short_s()?);
            }
            if flags & 0x0040 != 0 {
                let _ = c.u64()?;
            }
            if flags & 0x0020 != 0 {
                let _ = c.short_s()?;
            }
            if flags & 0x0010 != 0 {
                let _ = c.short_s()?;
            }
            if flags & 0x0008 != 0 {
                asm.props.app_id = Some(c.short_s()?);
            }
        }
        if size == 0 {
            self.finish_asm();
        }
        Ok(())
    }

    fn on_body(&mut self, payload: &[u8]) -> Result<(), String> {
        let Some(asm) = self.asm.as_mut() else {
            return Err("收到了意外的内容体帧".into());
        };
        asm.body.extend_from_slice(payload);
        if asm.body_size.is_none_or(|n| asm.body.len() as u64 >= n) {
            self.finish_asm();
        }
        Ok(())
    }

    fn finish_asm(&mut self) {
        let Some(asm) = self.asm.take() else {
            return;
        };
        match asm.what {
            AsmWhat::Deliver { consumer_tag, redelivered, exchange, routing_key } => {
                let queue = self.tags.get(&consumer_tag).cloned();
                let topic = if routing_key.is_empty() { exchange.clone() } else { routing_key.clone() };
                let mut parts = Vec::new();
                if let Some(q) = queue {
                    parts.push(format!("队列 {q}"));
                }
                parts.push(if exchange.is_empty() { "默认交换机".to_string() } else { format!("交换机 {exchange}") });
                if !routing_key.is_empty() {
                    parts.push(format!("路由键 {routing_key}"));
                }
                if let Some(ct) = &asm.props.content_type {
                    parts.push(format!("类型 {ct}"));
                }
                if !asm.props.headers.is_empty() {
                    parts.push(format!("headers {{{}}}", fmt_pairs(&asm.props.headers)));
                }
                if let Some(dm) = asm.props.delivery_mode {
                    parts.push(if dm == 2 { "持久化".into() } else { "不持久化".into() });
                }
                if let Some(id) = &asm.props.message_id {
                    parts.push(format!("message-id {id}"));
                }
                if let Some(id) = &asm.props.correlation_id {
                    parts.push(format!("correlation-id {id}"));
                }
                if let Some(rt) = &asm.props.reply_to {
                    parts.push(format!("reply-to {rt}"));
                }
                if let Some(app) = &asm.props.app_id {
                    parts.push(format!("app-id {app}"));
                }
                if redelivered {
                    parts.push("重投递".into());
                }
                let m = mk_message("in", &topic, &asm.body, 0, false, redelivered, None, Some(parts.join(" · ")));
                (self.emit)(MqEvent::message(m));
            }
            AsmWhat::Return { reply_code, reply_text } => {
                self.returned = Some((reply_code, reply_text));
            }
        }
    }

    fn on_confirm(&mut self, tag: u64, multiple: bool, ok: bool, why: Option<String>) {
        let mut seqs: Vec<u64> = if multiple { self.pending.keys().copied().filter(|k| *k <= tag).collect() } else if self.pending.contains_key(&tag) { vec![tag] } else { Vec::new() };
        seqs.sort_unstable();
        let last = seqs.last().copied();
        let returned = self.returned.take();
        for s in seqs {
            let Some(p) = self.pending.remove(&s) else {
                continue;
            };
            if !ok {
                let _ = p.done.send(Err(why.clone().unwrap_or_else(|| "服务器拒收了这条消息".into())));
                continue;
            }
            if Some(s) == last
                && let Some((code, text)) = &returned
            {
                let _ = p.done.send(Err(format!("没有路由到任何队列：{}", close_text(*code, text))));
                continue;
            }
            let topic = if p.out.routing_key.is_empty() { p.out.exchange.clone() } else { p.out.routing_key.clone() };
            let mut parts = vec![if p.out.exchange.is_empty() { "默认交换机".to_string() } else { format!("交换机 {}", p.out.exchange) }];
            if !p.out.routing_key.is_empty() {
                parts.push(format!("路由键 {}", p.out.routing_key));
            }
            parts.push("已确认".into());
            let m = mk_message("out", &topic, &p.out.payload, 0, false, false, None, Some(parts.join(" · ")));
            (self.emit)(MqEvent::message(m));
            let _ = p.done.send(Ok(()));
        }
    }
}

fn content_header(body_size: u64, content_type: Option<&str>) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&60u16.to_be_bytes());
    p.extend_from_slice(&0u16.to_be_bytes());
    p.extend_from_slice(&body_size.to_be_bytes());
    match content_type {
        Some(ct) => {
            p.extend_from_slice(&0x8000u16.to_be_bytes());
            put_short(&mut p, ct);
        }
        None => p.extend_from_slice(&0u16.to_be_bytes()),
    }
    p
}

/// 内容类型按发布时选的数据格式定（hex / base64 是二进制，不写类型）
pub(crate) fn content_type_of(format: &str) -> Option<String> {
    match format {
        "json" => Some("application/json".into()),
        "text" => Some("text/plain".into()),
        _ => None,
    }
}

/// 发布确认最多等多久（manager 那边也会超时）
#[allow(dead_code)]
const _ACK: Duration = ACK_TIMEOUT;

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mq::MqMessage;
    use std::sync::Arc;
    use tokio::sync::mpsc as umpsc;

    #[test]
    fn frames_roundtrip_and_reject_bad_end() {
        let mut out = Vec::new();
        out.extend_from_slice(&[FRAME_METHOD, 0, 1]);
        out.extend_from_slice(&4u32.to_be_bytes());
        out.extend_from_slice(&[0, 10, 0, 10]);
        out.push(FRAME_END);
        let f = take_frame(&mut out).unwrap().unwrap();
        assert_eq!((f.kind, f.channel, f.payload), (FRAME_METHOD, 1, vec![0, 10, 0, 10]));
        assert!(out.is_empty());
        assert!(take_frame(&mut out).unwrap().is_none());

        let mut bad = vec![FRAME_METHOD, 0, 0, 0, 0, 0, 1, 9, 0];
        assert!(take_frame(&mut bad).is_err());
    }

    #[test]
    fn tables_and_content_header() {
        let mut buf = Vec::new();
        put_table(&mut buf, &[("product", "Qimen"), ("version", "0.1")]);
        let mut c = Cur::new(&buf);
        let t = c.table().unwrap();
        assert_eq!(t, vec![("product".to_string(), "Qimen".to_string()), ("version".to_string(), "0.1".to_string())]);

        let h = content_header(5, Some("application/json"));
        let mut c = Cur::new(&h);
        assert_eq!(c.u16().unwrap(), 60);
        assert_eq!(c.u16().unwrap(), 0);
        assert_eq!(c.u64().unwrap(), 5);
        assert_eq!(c.u16().unwrap(), 0x8000);
        assert_eq!(c.short_s().unwrap(), "application/json");
        let h = content_header(0, None);
        assert_eq!(h.len(), 14);
    }

    #[test]
    fn close_text_is_readable() {
        assert!(close_text(404, "NOT_FOUND - no queue").contains("不存在"));
        assert!(close_text(406, "PRECONDITION_FAILED").contains("冲突"));
        assert!(close_text(312, "NO_ROUTE").contains("没有队列接收"));
    }

    fn cfg(port: u16, password: &str, vhost: &str) -> MqConfig {
        MqConfig {
            kind: "rabbitmq".into(),
            host: "127.0.0.1".into(),
            port,
            client_id: String::new(),
            username: "guest".into(),
            password: password.into(),
            keep_alive: 60,
            clean_session: true,
            version: 4,
            tls: false,
            tls_verify: true,
            tls_ca_path: String::new(),
            vhost: vhost.into(),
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

    /// 对着真的 RabbitMQ 跑（QIMEN_RABBITMQ=host,port,user,pass[,vhost]；没设就跳过）
    fn live() -> Option<(String, u16, String, String, String)> {
        let v = std::env::var("QIMEN_RABBITMQ").ok()?;
        let p: Vec<&str> = v.split(',').collect();
        if p.len() < 4 {
            return None;
        }
        Some((p[0].to_string(), p[1].parse().ok()?, p[2].to_string(), p[3].to_string(), p.get(4).map(|s| s.to_string()).unwrap_or_else(|| "/".into())))
    }

    /// 等下一个消息事件。发布确认（out）和投递（in）谁先到不一定，`dir` 指定要哪一种，另一种跳过
    async fn next_dir(rx: &mut umpsc::UnboundedReceiver<MqEvent>, pending: &mut Vec<MqMessage>, dir: &str, ms: u64) -> Option<MqMessage> {
        if let Some(i) = pending.iter().position(|m| m.direction == dir) {
            return Some(pending.remove(i));
        }
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            match timeout(left, rx.recv()).await {
                Ok(Some(e)) => {
                    if let Some(m) = e.message {
                        if m.direction == dir {
                            return Some(m);
                        }
                        pending.push(m);
                    } else if e.kind == "closed" {
                        panic!("连接意外关闭：{:?}", e.reason);
                    }
                }
                _ => return None,
            }
        }
    }

    #[tokio::test]
    #[ignore]
    async fn rabbitmq_publish_consume_and_errors() {
        let Some((host, port, user, pass, vhost)) = live() else {
            eprintln!("没有 QIMEN_RABBITMQ，跳过");
            return;
        };
        let mgr = super::super::MqManager::new();
        let mut c = cfg(port, &pass, &vhost);
        c.host = host;
        c.username = user;
        let (emit, mut rx) = emit_into();
        let mut pending: Vec<MqMessage> = Vec::new();
        let info = mgr.connect("r1".into(), c.clone(), emit.clone()).await.unwrap();
        assert_eq!(info.protocol, "AMQP 0-9-1");
        assert!(info.server.as_deref().unwrap_or("").contains("RabbitMQ"), "server = {:?}", info.server);

        let q = format!("qimen.test.{}", std::process::id());
        mgr.subscribe("r1", q.clone(), 0, String::new()).await.unwrap();
        mgr.publish("r1", q.clone(), "hello amqp".into(), "text", 0, false, super::super::PublishOpts::default()).await.unwrap();
        let out = next_dir(&mut rx, &mut pending, "out", 3000).await.expect("没收到自己发的 out 消息");
        assert_eq!(out.topic, q);
        assert!(out.detail.unwrap_or_default().contains("已确认"));
        let m = next_dir(&mut rx, &mut pending, "in", 3000).await.expect("没收到队列里的消息");
        assert_eq!(m.direction, "in");
        assert_eq!(m.text.as_deref(), Some("hello amqp"));
        assert_eq!(m.topic, q);
        let d = m.detail.clone().unwrap_or_default();
        assert!(d.contains(&format!("队列 {q}")), "detail = {:?}", m.detail);

        // 二进制：hex 发、字节原样收到
        mgr.publish("r1", q.clone(), "00ff10".into(), "hex", 0, false, super::super::PublishOpts::default()).await.unwrap();
        let _ = next_dir(&mut rx, &mut pending, "out", 2000).await;
        let m = next_dir(&mut rx, &mut pending, "in", 3000).await.unwrap();
        assert_eq!(m.payload_hex, "00ff10");
        assert!(m.text.is_none());

        // 发到没有队列的路由键：basic.return → 报「没有路由到任何队列」
        let e = mgr.publish("r1", format!("qimen.no.such.queue.{}", std::process::id()), "x".into(), "text", 0, false, super::super::PublishOpts::default()).await.unwrap_err();
        assert!(e.to_string().contains("没有路由到任何队列"), "err = {e}");

        // 发到不存在的交换机：通道被关（404），报错，通道自动重开，订阅恢复
        let e = mgr.publish("r1", "k".into(), "x".into(), "text", 0, false, super::super::PublishOpts { exchange: "qimen-nope".into(), ..Default::default() }).await.unwrap_err();
        assert!(e.to_string().contains("不存在"), "err = {e}");
        tokio::time::sleep(Duration::from_millis(400)).await;
        mgr.publish("r1", q.clone(), "after reopen".into(), "text", 0, false, super::super::PublishOpts::default()).await.unwrap();
        let got = next_dir(&mut rx, &mut pending, "in", 3000).await;
        assert_eq!(got.and_then(|m| m.text).as_deref(), Some("after reopen"), "通道重开之后订阅没恢复");

        // 取消订阅之后收不到
        mgr.unsubscribe("r1", q.clone()).await.unwrap();
        mgr.publish("r1", q.clone(), "after cancel".into(), "text", 0, false, super::super::PublishOpts::default()).await.unwrap();
        let _ = next_dir(&mut rx, &mut pending, "out", 1500).await;
        assert!(next_dir(&mut rx, &mut pending, "in", 400).await.is_none(), "取消订阅之后还收到了消息");

        // 主动断开不发 closed
        mgr.disconnect("r1").unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        while let Ok(e) = rx.try_recv() {
            assert_ne!(e.kind, "closed", "主动断开不该发 closed");
        }

        // 密码不对
        let (emit2, _rx2) = emit_into();
        let e = mgr.connect("r2".into(), cfg(port, "wrong-password", "/"), emit2).await.unwrap_err();
        assert!(e.to_string().contains("登录被拒绝"), "err = {e}");

        // 虚拟主机不存在
        let (emit3, _rx3) = emit_into();
        let mut c3 = cfg(port, &pass, "/qimen-no-such-vhost");
        c3.host = c.host.clone();
        c3.username = c.username.clone();
        let e = mgr.connect("r3".into(), c3, emit3).await.unwrap_err();
        assert!(e.to_string().contains("虚拟主机"), "err = {e}");
    }
}
