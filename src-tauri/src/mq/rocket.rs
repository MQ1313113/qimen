//! RocketMQ：remoting 协议的调试客户端（NameServer 9876 + Broker 10911）。
//!
//! - 发消息：先向 NameServer 查主题路由（GET_ROUTEINFO_BY_TOPIC）；主题还不存在（17）时按 TBW102 的路由发给 Broker
//!   （服务器开了自动建主题才能这样），SEND_MESSAGE 成功就算发出去了。
//! - 订阅：查路由 → 对每个可读队列先问 GET_MAX_OFFSET 拿到当前最大偏移（从最新开始收）→
//!   每个队列一条长轮询（PULL_MESSAGE，suspendTimeoutMillis 15 秒）的后台任务；消息一到立刻返回。
//! - 长轮询要求消费组已经注册：每个队列任务用**同一条长连接**先发 HEART_BEAT 再拉取，之后每 20 秒再发一次心跳
//!   （消费组信息挂在连接上，连接一断服务器就把组信息删掉）。
//! - 每个请求用不同的 opaque，读回应时按 opaque 配对；Broker 主动发来的请求（flag 不带「回应」位，比如
//!   通知消费者变化）直接忽略。
//! - 不支持：ACL（需要签名）、TLS、按时间回溯（从最新开始收）、事务消息、广播消费。
//! - 消息属性在请求里是 `K1\x01V1\x02K2\x01V2` 的字符串；拉回来的 MessageExt 里属性也是这个格式。

use std::collections::HashMap;
use std::io::Read as _;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

use super::{CONNECT_TIMEOUT, Emit, MqConfig, MqEvent, MqInfo, SessionHandle, Sessions, mk_message, now_ms, register_session};
use crate::error::{AppError, AppResult, io_to_app};

const SEND_MESSAGE: i32 = 10;
const PULL_MESSAGE: i32 = 11;
const GET_MAX_OFFSET: i32 = 30;
const HEART_BEAT: i32 = 34;
const GET_ROUTEINFO_BY_TOPIC: i32 = 105;

/// 拉取的长轮询时长（毫秒）
const SUSPEND_MS: u64 = 15_000;
/// 心跳间隔
const HEARTBEAT_EVERY: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------- 命令

pub(crate) enum Cmd {
    Publish { topic: String, tag: String, key: String, payload: Vec<u8>, done: oneshot::Sender<Result<(), String>> },
    Subscribe { topic: String, tag: String, done: oneshot::Sender<Result<Vec<u8>, String>> },
    Unsubscribe { topic: String, done: oneshot::Sender<Result<Vec<u8>, String>> },
    Disconnect,
}

// ---------------------------------------------------------------- 报文

static NEXT_OPAQUE: AtomicI32 = AtomicI32::new(1);

fn next_opaque() -> i32 {
    NEXT_OPAQUE.fetch_add(1, Ordering::Relaxed)
}

fn code_text(code: i32) -> &'static str {
    match code {
        0 => "成功",
        1 => "服务器内部错误（SYSTEM_ERROR）",
        2 => "服务器忙（SYSTEM_BUSY）",
        10 => "刷盘超时（FLUSH_DISK_TIMEOUT）",
        11 => "从节点不可用（SLAVE_NOT_AVAILABLE）",
        12 => "从节点刷盘超时（FLUSH_SLAVE_TIMEOUT）",
        13 => "消息不合法（MESSAGE_ILLEGAL）",
        14 => "服务不可用（SERVICE_NOT_AVAILABLE）",
        15 => "版本不支持（VERSION_NOT_SUPPORTED）",
        16 => "没有权限（NO_PERMISSION）",
        17 => "主题不存在（TOPIC_NOT_EXIST）",
        19 => "没有新消息（PULL_NOT_FOUND）",
        20 => "马上重试（PULL_RETRY_IMMEDIATELY）",
        21 => "偏移量变了（PULL_OFFSET_MOVED）",
        24 => "订阅不存在（SUBSCRIPTION_NOT_EXIST）",
        25 => "订阅不是最新的（SUBSCRIPTION_NOT_LATEST）",
        26 => "消费组不存在（SUBSCRIPTION_GROUP_NOT_EXIST）",
        _ => "出错",
    }
}

#[derive(Deserialize)]
struct RespHead {
    code: Option<i32>,
    remark: Option<String>,
    #[serde(rename = "extFields")]
    ext_fields: Option<HashMap<String, String>>,
    flag: Option<i32>,
    opaque: Option<i32>,
}

struct Resp {
    code: i32,
    remark: String,
    ext: HashMap<String, String>,
    body: Vec<u8>,
}

fn encode_request(opaque: i32, code: i32, ext: &[(&str, String)], body: &[u8]) -> Vec<u8> {
    let mut ext_map = serde_json::Map::new();
    for (k, v) in ext {
        ext_map.insert((*k).to_string(), serde_json::Value::String(v.clone()));
    }
    let header = serde_json::json!({
        "code": code,
        "extFields": ext_map,
        "flag": 0,
        "language": "JAVA",
        "opaque": opaque,
        "serializeTypeCurrentRPC": "JSON",
        "version": 395,
    });
    let hb = header.to_string().into_bytes();
    let total = 4 + hb.len() + body.len();
    let mut out = Vec::with_capacity(4 + total);
    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&(hb.len() as u32).to_be_bytes()); // 最高 8 位是序列化方式（0 = JSON）
    out.extend_from_slice(&hb);
    out.extend_from_slice(body);
    out
}

async fn read_more(stream: &mut TcpStream, buf: &mut Vec<u8>, n: usize) -> Result<(), String> {
    let mut tmp = [0u8; 8192];
    while buf.len() < n {
        let k = stream.read(&mut tmp).await.map_err(|e| format!("读取失败：{e}"))?;
        if k == 0 {
            return Err("服务器断开了连接".into());
        }
        buf.extend_from_slice(&tmp[..k]);
    }
    Ok(())
}

/// 发一个请求并等对应的回应（按 opaque 配对；Broker 主动发来的请求跳过）
async fn exchange(stream: &mut TcpStream, buf: &mut Vec<u8>, code: i32, ext: &[(&str, String)], body: &[u8], wait: Duration) -> Result<Resp, String> {
    let opaque = next_opaque();
    stream.write_all(&encode_request(opaque, code, ext, body)).await.map_err(|e| format!("发送失败：{e}"))?;
    let fut = async {
        loop {
            read_more(stream, buf, 4).await?;
            let total = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
            if !(4..=64 * 1024 * 1024).contains(&total) {
                return Err(format!("服务器回应的长度不对（{total} 字节）"));
            }
            read_more(stream, buf, 4 + total).await?;
            let frame: Vec<u8> = buf.drain(..4 + total).collect();
            // frame = [total u32][header_len u32（最高 8 位是序列化方式）][header][body]
            let hl = (u32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]]) & 0xFFFFFF) as usize;
            if 8 + hl > frame.len() {
                return Err("服务器回应的头长度不对".into());
            }
            let head: RespHead = serde_json::from_slice(&frame[8..8 + hl]).map_err(|e| format!("服务器回应的头不是合法的 JSON：{e}"))?;
            let is_resp = head.flag.unwrap_or(0) & 1 != 0;
            if !is_resp {
                continue; // Broker 主动发来的请求（通知消费者变化之类），不管
            }
            if head.opaque.unwrap_or(-1) != opaque {
                continue; // 别的请求的回应（理论上不会有），跳过
            }
            return Ok(Resp {
                code: head.code.unwrap_or(-1),
                remark: head.remark.unwrap_or_default(),
                ext: head.ext_fields.unwrap_or_default(),
                body: frame[8 + hl..].to_vec(),
            });
        }
    };
    match timeout(wait, fut).await {
        Ok(r) => r,
        Err(_) => Err("等 RocketMQ 回应超时".into()),
    }
}

async fn dial(addr: &str) -> Result<TcpStream, String> {
    let s = TcpStream::connect(addr).await.map_err(|e| format!("连不上 {addr}：{}", io_to_app(&e)))?;
    let _ = s.set_nodelay(true);
    Ok(s)
}

// ---------------------------------------------------------------- 路由

#[derive(Deserialize, Default)]
struct TopicRouteData {
    #[serde(rename = "brokerDatas", default)]
    broker_datas: Vec<BrokerData>,
    #[serde(rename = "queueDatas", default)]
    queue_datas: Vec<QueueData>,
}

#[derive(Deserialize)]
struct BrokerData {
    #[serde(rename = "brokerName")]
    broker_name: String,
    #[serde(rename = "brokerAddrs", default)]
    broker_addrs: HashMap<String, String>,
}

#[derive(Deserialize)]
struct QueueData {
    #[serde(rename = "brokerName")]
    broker_name: String,
    #[serde(rename = "readQueueNums", default)]
    read_queue_nums: i32,
    #[serde(rename = "writeQueueNums", default)]
    write_queue_nums: i32,
    #[serde(default)]
    perm: i32,
}

impl TopicRouteData {
    fn master_addr(&self, broker_name: &str) -> Option<String> {
        self.broker_datas.iter().find(|b| b.broker_name == broker_name).and_then(|b| b.broker_addrs.get("0")).filter(|a| !a.is_empty()).cloned()
    }
    /// 能写的队列（perm 的写位是 2）
    fn write_target(&self) -> Option<(String, i32)> {
        for q in &self.queue_datas {
            if q.write_queue_nums > 0
                && q.perm & 2 != 0
                && let Some(addr) = self.master_addr(&q.broker_name)
            {
                return Some((addr, q.write_queue_nums));
            }
        }
        None
    }
    /// 能读的队列：每个队列一个（broker 地址, queueId）
    fn read_queues(&self) -> Vec<(String, i32)> {
        let mut out = Vec::new();
        for q in &self.queue_datas {
            if q.read_queue_nums > 0
                && q.perm & 4 != 0
                && let Some(addr) = self.master_addr(&q.broker_name)
            {
                for qid in 0..q.read_queue_nums {
                    out.push((addr.clone(), qid));
                }
            }
        }
        out
    }
}

/// 路由 JSON 里 `brokerAddrs` 的键是数字（fastjson 输出成 `{0:"ip:port"}`），给这些数字键加上引号才能解析
fn quote_numeric_keys(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 16);
    let mut i = 0;
    let mut in_str = false;
    let mut prev_sig = '\0';
    while i < chars.len() {
        let c = chars[i];
        if in_str {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == '"' {
                in_str = false;
                prev_sig = '"';
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            i += 1;
            continue;
        }
        if (c == '-' || c.is_ascii_digit()) && (prev_sig == '{' || prev_sig == ',') {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let mut j = i;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && chars[j] == ':' {
                out.push('"');
                out.extend(&chars[start..i]);
                out.push('"');
                prev_sig = '"';
                continue;
            }
            out.extend(&chars[start..i]);
            prev_sig = chars[i - 1];
            continue;
        }
        out.push(c);
        if !c.is_whitespace() {
            prev_sig = c;
        }
        i += 1;
    }
    out
}

/// 查主题路由；主题不存在返回 Ok(None)
async fn fetch_route(ns: &str, topic: &str) -> Result<Option<TopicRouteData>, String> {
    let mut s = dial(ns).await?;
    let mut buf = Vec::new();
    let resp = exchange(&mut s, &mut buf, GET_ROUTEINFO_BY_TOPIC, &[("topic", topic.to_string())], &[], Duration::from_secs(8)).await?;
    if resp.code == 17 {
        return Ok(None);
    }
    if resp.code != 0 {
        return Err(format!("查不到主题「{topic}」的路由（{} {}）：{}", resp.code, code_text(resp.code), resp.remark));
    }
    let text = String::from_utf8_lossy(&resp.body);
    let fixed = quote_numeric_keys(&text);
    let route: TopicRouteData = serde_json::from_str(&fixed).map_err(|e| format!("主题「{topic}」的路由读不出来：{e}"))?;
    Ok(Some(route))
}

// ---------------------------------------------------------------- 发消息

/// 发一条消息，成功返回（队列号, 队列偏移, msgId, 附加说明）
async fn send_message(cfg: &MqConfig, topic: &str, tag: &str, key: &str, payload: &[u8]) -> Result<(i32, i64, String, Option<String>), String> {
    let ns = format!("{}:{}", cfg.host, cfg.port);
    let route = match fetch_route(&ns, topic).await? {
        Some(r) => r,
        None => match fetch_route(&ns, "TBW102").await? {
            Some(r) => r,
            None => return Err(format!("主题「{topic}」不存在，而且服务器没有开启自动建主题（TBW102 的路由也没有）")),
        },
    };
    let (addr, queue_nums) = route.write_target().ok_or_else(|| format!("主题「{topic}」没有可写的队列（没有 broker 在线？）"))?;
    let mut s = dial(&addr).await?;
    let mut buf = Vec::new();
    let mut props = String::new();
    if !tag.is_empty() {
        // 属性名是 TAGS（MessageConst.PROPERTY_TAGS）：broker 按它算消费队列里的标签哈希，
        // 写成 TAG 的话消息照样能存、也能拉回来，但按标签过滤一条都匹配不上（实测 4.9.7）
        props.push_str(&format!("TAGS\x01{tag}\x02"));
    }
    if !key.is_empty() {
        props.push_str(&format!("KEYS\x01{key}\x02"));
    }
    let ext: Vec<(&str, String)> = vec![
        ("producerGroup", "qimen-debug".into()),
        ("topic", topic.to_string()),
        ("defaultTopic", "TBW102".into()),
        ("defaultTopicQueueNums", queue_nums.to_string()),
        ("queueId", "0".into()),
        ("sysFlag", "0".into()),
        ("bornTimestamp", now_ms().to_string()),
        ("flag", "0".into()),
        ("properties", props),
        ("reconsumeTimes", "0".into()),
        ("unitMode", "false".into()),
        ("batch", "false".into()),
    ];
    let resp = exchange(&mut s, &mut buf, SEND_MESSAGE, &ext, payload, Duration::from_secs(10)).await?;
    match resp.code {
        0 | 10 | 11 | 12 => {
            let qid = resp.ext.get("queueId").and_then(|v| v.parse().ok()).unwrap_or(0);
            let off = resp.ext.get("queueOffset").and_then(|v| v.parse().ok()).unwrap_or(0);
            let msg_id = resp.ext.get("msgId").cloned().unwrap_or_default();
            let note = if resp.code != 0 { Some(format!("{}，消息已经存下来了", code_text(resp.code))) } else { None };
            Ok((qid, off, msg_id, note))
        }
        c => Err(format!("RocketMQ 拒绝了消息（{c} {}）：{}", code_text(c), resp.remark)),
    }
}

// ---------------------------------------------------------------- 拉消息

async fn send_heartbeat(s: &mut TcpStream, buf: &mut Vec<u8>, client_id: &str, group: &str, topic: &str, tag: &str, sub_version: i64) -> Result<(), String> {
    // 按标签过滤时，broker 用消费组订阅里的 tagsSet 比对消息的标签（subString 是 "*" 才匹配全部）——
    // 只发 subString、tagsSet 留空的话一条都匹配不上（实测 4.9.7）。多个标签用 "||" 隔开。
    let tags: Vec<&str> = if tag.trim().is_empty() || tag.trim() == "*" { Vec::new() } else { tag.split("||").map(str::trim).filter(|t| !t.is_empty()).collect() };
    let body = serde_json::json!({
        "clientID": client_id,
        "consumerDataSet": [{
            "consumeFromWhere": "CONSUME_FROM_LAST_OFFSET",
            "consumeType": "CONSUME_PASSIVELY",
            "groupName": group,
            "messageModel": "CLUSTERING",
            "subscriptionDataSet": [{
                "classFilterMode": false,
                "codeSet": [],
                "expressionType": "TAG",
                "subString": tag,
                "subVersion": sub_version,
                "tagsSet": tags,
                "topic": topic,
            }],
            "unitMode": false,
        }],
        "producerDataSet": [],
    })
    .to_string();
    let resp = exchange(s, buf, HEART_BEAT, &[], body.as_bytes(), Duration::from_secs(10)).await?;
    if resp.code != 0 {
        return Err(format!("心跳被拒绝（{} {}）：{}", resp.code, code_text(resp.code), resp.remark));
    }
    Ok(())
}

struct Cur<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cur<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.i + n > self.b.len() {
            return Err("消息数据太短".into());
        }
        let s = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(s)
    }
    fn skip(&mut self, n: usize) -> Result<(), String> {
        self.take(n).map(|_| ())
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn i16(&mut self) -> Result<i16, String> {
        let s = self.take(2)?;
        Ok(i16::from_be_bytes([s[0], s[1]]))
    }
    fn i32(&mut self) -> Result<i32, String> {
        let s = self.take(4)?;
        Ok(i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn i64(&mut self) -> Result<i64, String> {
        let s = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(i64::from_be_bytes(a))
    }
}

struct RocketMsg {
    topic: String,
    body: Vec<u8>,
    props: HashMap<String, String>,
    queue_id: i32,
    queue_offset: i64,
    sys_flag: i32,
    reconsume_times: i32,
}

/// MessageExt 的二进制布局（RocketMQ 4.x 的 `MessageDecoder`）
fn parse_one(b: &[u8]) -> Result<RocketMsg, String> {
    let mut c = Cur::new(b);
    let _total = c.i32()?;
    let _magic = c.i32()?;
    let _crc = c.i32()?;
    let queue_id = c.i32()?;
    let _flag = c.i32()?;
    let queue_offset = c.i64()?;
    let _physical = c.i64()?;
    let sys_flag = c.i32()?;
    let _born_ts = c.i64()?;
    c.skip(if sys_flag & 16 != 0 { 20 } else { 8 })?; // bornHost：IPv6 是 16+4，IPv4 是 4+4
    let _store_ts = c.i64()?;
    c.skip(if sys_flag & 32 != 0 { 20 } else { 8 })?; // storeHost
    let reconsume_times = c.i32()?;
    let _prepared = c.i64()?;
    let body_len = c.i32()?;
    if body_len < 0 {
        return Err("消息体长度不对".into());
    }
    let mut body = c.take(body_len as usize)?.to_vec();
    let topic_len = c.u8()? as usize;
    let topic = String::from_utf8_lossy(c.take(topic_len)?).to_string();
    let props_len = c.i16()?;
    if props_len < 0 {
        return Err("消息属性长度不对".into());
    }
    let props_raw = c.take(props_len as usize)?;
    let mut props = HashMap::new();
    for part in props_raw.split(|&x| x == 2) {
        if part.is_empty() {
            continue;
        }
        if let Some(pos) = part.iter().position(|&x| x == 1) {
            let k = String::from_utf8_lossy(&part[..pos]).to_string();
            let v = String::from_utf8_lossy(&part[pos + 1..]).to_string();
            props.insert(k, v);
        }
    }
    if sys_flag & 1 != 0 {
        // 压缩过的消息（zlib）
        let mut d = flate2::read::ZlibDecoder::new(&body[..]);
        let mut plain = Vec::new();
        if d.read_to_end(&mut plain).is_ok() {
            body = plain;
        }
    }
    Ok(RocketMsg { topic, body, props, queue_id, queue_offset, sys_flag, reconsume_times })
}

fn parse_messages(body: &[u8]) -> (Vec<RocketMsg>, Option<String>) {
    let mut out = Vec::new();
    let mut p = 0usize;
    let mut err = None;
    while p + 4 <= body.len() {
        let total = i32::from_be_bytes([body[p], body[p + 1], body[p + 2], body[p + 3]]);
        if total < 40 || p + total as usize > body.len() {
            err = Some(format!("消息长度不对（totalSize = {total}）"));
            break;
        }
        match parse_one(&body[p..p + total as usize]) {
            Ok(m) => out.push(m),
            Err(e) => {
                err = Some(e);
                break;
            }
        }
        p += total as usize;
    }
    (out, err)
}

fn emit_in(emit: &Emit, m: &RocketMsg) {
    let mut parts = Vec::new();
    if let Some(t) = m.props.get("TAGS").or_else(|| m.props.get("TAG"))
        && !t.is_empty()
    {
        parts.push(format!("标签 {t}"));
    }
    if let Some(k) = m.props.get("KEYS")
        && !k.is_empty()
    {
        parts.push(format!("键 {k}"));
    }
    parts.push(format!("队列 {} · 偏移 {}", m.queue_id, m.queue_offset));
    if m.reconsume_times > 0 {
        parts.push(format!("重试 {} 次", m.reconsume_times));
    }
    if m.sys_flag & 1 != 0 {
        parts.push("原来压缩过（已解压）".into());
    }
    let topic = if m.topic.is_empty() { "?" } else { m.topic.as_str() };
    (emit)(MqEvent::message(mk_message("in", topic, &m.body, 0, false, false, None, Some(parts.join(" · ")))));
}

/// 停止信号到了没有；没到就等最多 `ms` 毫秒
async fn stop_after(stop: &mut watch::Receiver<bool>, ms: u64) -> bool {
    if *stop.borrow() {
        return true;
    }
    match timeout(Duration::from_millis(ms), stop.changed()).await {
        Ok(_) => true,
        Err(_) => *stop.borrow(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn pull_queue(cfg: MqConfig, addr: String, topic: String, queue_id: i32, mut offset: i64, tag: String, mut stop: watch::Receiver<bool>, emit: Emit) {
    let group = cfg.group.clone();
    let sub_version = now_ms();
    let mut last_notice = 0i64;
    let mut notice = |text: String| {
        if now_ms() - last_notice > 5000 {
            last_notice = now_ms();
            (emit)(MqEvent::notice(text));
        }
    };
    loop {
        if *stop.borrow() {
            return;
        }
        let mut s = match dial(&addr).await {
            Ok(s) => s,
            Err(e) => {
                notice(format!("{e}（{topic} 队列 {queue_id} 拉不了消息）"));
                if stop_after(&mut stop, 1000).await {
                    return;
                }
                continue;
            }
        };
        let client_id = match s.local_addr() {
            Ok(a) => format!("{}@qimen-debug", a.ip()),
            Err(_) => "127.0.0.1@qimen-debug".to_string(),
        };
        let mut buf = Vec::new();
        // 先发心跳注册消费组（组信息挂在这条连接上）
        if let Err(e) = send_heartbeat(&mut s, &mut buf, &client_id, &group, &topic, &tag, sub_version).await {
            notice(format!("注册消费组失败：{e}"));
            if stop_after(&mut stop, 1000).await {
                return;
            }
            continue;
        }
        let mut last_hb = Instant::now();
        loop {
            if *stop.borrow() {
                return;
            }
            if last_hb.elapsed() >= HEARTBEAT_EVERY {
                if let Err(e) = send_heartbeat(&mut s, &mut buf, &client_id, &group, &topic, &tag, sub_version).await {
                    notice(format!("心跳失败：{e}"));
                    break;
                }
                last_hb = Instant::now();
            }
            let ext: Vec<(&str, String)> = vec![
                ("consumerGroup", group.clone()),
                ("topic", topic.clone()),
                ("queueId", queue_id.to_string()),
                ("queueOffset", offset.to_string()),
                ("maxMsgNums", "32".into()),
                // 2 = suspend（长轮询）、4 = 带上 subscription：broker 只有看到这一位才会把 subscription 解析成
                // tag 的 codeSet 来做过滤；不带的话它用心跳登记的订阅，那份 codeSet 是空的，按标签过滤一条都匹配不上（实测 4.9.7）
                ("sysFlag", "6".into()),
                ("commitOffset", "0".into()),
                ("suspendTimeoutMillis", SUSPEND_MS.to_string()),
                ("subscription", tag.clone()),
                ("subVersion", sub_version.to_string()),
                ("expressionType", "TAG".into()),
            ];
            let started = Instant::now();
            let req = exchange(&mut s, &mut buf, PULL_MESSAGE, &ext, &[], Duration::from_secs(30));
            let resp = tokio::select! {
                _ = stop.changed() => return,
                r = req => match r {
                    Ok(r) => r,
                    Err(e) => {
                        notice(format!("拉取消息失败：{e}"));
                        break;
                    }
                },
            };
            let next = resp.ext.get("nextBeginOffset").and_then(|v| v.parse::<i64>().ok());
            match resp.code {
                0 => {
                    let (msgs, err) = parse_messages(&resp.body);
                    if let Some(e) = err {
                        notice(format!("解析消息失败：{e}"));
                    }
                    for m in &msgs {
                        emit_in(&emit, m);
                    }
                    offset = next.unwrap_or(offset + 1);
                }
                19 => {
                    // 没有新消息：偏移跟着服务器给的走；服务器没挂住（没长轮询）就歇一下，免得空转
                    if let Some(n) = next {
                        offset = n;
                    }
                    if started.elapsed() < Duration::from_millis(200) && stop_after(&mut stop, 200).await {
                        return;
                    }
                }
                20 => {
                    // 有消息但都不符合标签：偏移要跟着服务器给的走（跳过被过滤掉的），否则会一直从原地重拉
                    if let Some(n) = next {
                        offset = n;
                    }
                    if stop_after(&mut stop, 100).await {
                        return;
                    }
                }
                21 => match next {
                    Some(n) => offset = n,
                    None => {
                        if stop_after(&mut stop, 300).await {
                            return;
                        }
                    }
                },
                24 | 26 => {
                    // 服务器上没有这个消费组 / 订阅（可能重启过）：重新心跳注册
                    if let Err(e) = send_heartbeat(&mut s, &mut buf, &client_id, &group, &topic, &tag, sub_version).await {
                        notice(format!("心跳失败：{e}"));
                        break;
                    }
                    if stop_after(&mut stop, 500).await {
                        return;
                    }
                }
                c => {
                    notice(format!("拉取消息被拒绝（{c} {}）：{}", code_text(c), resp.remark));
                    if stop_after(&mut stop, 1000).await {
                        return;
                    }
                }
            }
        }
    }
}

async fn subscribe(cfg: &MqConfig, topic: &str, tag: &str, emit: &Emit) -> Result<(watch::Sender<bool>, Vec<JoinHandle<()>>), String> {
    let ns = format!("{}:{}", cfg.host, cfg.port);
    // 刚发出第一条消息时 broker 才自动建主题，要等它把路由登记到 NameServer（最多半分钟）——
    // 所以查不到时先等几秒再试，别让人刚发完消息就被告知「主题不存在」。
    let mut route = None;
    for i in 0..6 {
        match fetch_route(&ns, topic).await? {
            Some(r) => {
                route = Some(r);
                break;
            }
            None => {
                if i < 5 {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
    let route = match route {
        Some(r) => r,
        None => {
            return Err(format!(
                "主题「{topic}」不存在（还没有人往这个主题发过消息，或者没有开启自动建主题；刚发的第一条消息要等服务器把主题登记上来，最多半分钟，稍后再试）"
            ));
        }
    };
    let queues = route.read_queues();
    if queues.is_empty() {
        return Err(format!("主题「{topic}」没有可读的队列（没有 broker 在线？）"));
    }
    let mut starts = Vec::new();
    for (addr, qid) in queues {
        let mut s = dial(&addr).await?;
        let mut buf = Vec::new();
        let resp = exchange(&mut s, &mut buf, GET_MAX_OFFSET, &[("topic", topic.to_string()), ("queueId", qid.to_string())], &[], Duration::from_secs(5)).await?;
        let off = if resp.code == 0 { resp.ext.get("offset").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0) } else { 0 };
        starts.push((addr, qid, off));
    }
    let tag_expr = if tag.trim().is_empty() { "*".to_string() } else { tag.trim().to_string() };
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut tasks = Vec::new();
    for (addr, qid, off) in starts {
        tasks.push(tokio::spawn(pull_queue(cfg.clone(), addr, topic.to_string(), qid, off, tag_expr.clone(), stop_rx.clone(), emit.clone())));
    }
    Ok((stop_tx, tasks))
}

// ---------------------------------------------------------------- 连上

pub(crate) async fn connect(cfg: &MqConfig, emit: Emit, sessions: Sessions, session_id: String, token: u64) -> AppResult<MqInfo> {
    if cfg.tls {
        return Err(AppError::Invalid("RocketMQ 调试暂不支持 TLS".into()));
    }
    let ns = format!("{}:{}", cfg.host, cfg.port);
    let probe = async {
        let mut s = dial(&ns).await.map_err(AppError::Mq)?;
        let mut buf = Vec::new();
        // 随便问一下 TBW102 的路由：有回应就说明 NameServer 是好的（17 也算）
        exchange(&mut s, &mut buf, GET_ROUTEINFO_BY_TOPIC, &[("topic", "TBW102".to_string())], &[], Duration::from_secs(8)).await.map_err(AppError::Mq)
    };
    match timeout(CONNECT_TIMEOUT, probe).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(AppError::Timeout(format!("连 NameServer {ns} 超时（10 秒）"))),
    }
    let (tx, rx) = mpsc::unbounded_channel();
    register_session(&sessions, &session_id, token, SessionHandle::Rocket(tx));
    tokio::spawn(run(cfg.clone(), emit, sessions, session_id, token, rx));
    Ok(MqInfo { protocol: "RocketMQ".into(), session_present: false, client_id: ns, server: None })
}

async fn run(cfg: MqConfig, emit: Emit, sessions: Sessions, session_id: String, token: u64, mut rx: mpsc::UnboundedReceiver<Cmd>) {
    let mut subs: HashMap<String, (watch::Sender<bool>, Vec<JoinHandle<()>>)> = HashMap::new();
    loop {
        match rx.recv().await {
            Some(Cmd::Disconnect) | None => break,
            Some(Cmd::Publish { topic, tag, key, payload, done }) => {
                let r = send_message(&cfg, &topic, &tag, &key, &payload).await;
                match r {
                    Ok((qid, off, msg_id, note)) => {
                        let mut parts = Vec::new();
                        if !tag.is_empty() {
                            parts.push(format!("标签 {tag}"));
                        }
                        if !key.is_empty() {
                            parts.push(format!("键 {key}"));
                        }
                        parts.push(format!("队列 {qid} · 偏移 {off}"));
                        if !msg_id.is_empty() {
                            parts.push(format!("msgId {msg_id}"));
                        }
                        if let Some(n) = note {
                            parts.push(n);
                        }
                        (emit)(MqEvent::message(mk_message("out", &topic, &payload, 0, false, false, None, Some(parts.join(" · ")))));
                        let _ = done.send(Ok(()));
                    }
                    Err(e) => {
                        let _ = done.send(Err(e));
                    }
                }
            }
            Some(Cmd::Subscribe { topic, tag, done }) => {
                if let Some((tx, tasks)) = subs.remove(&topic) {
                    let _ = tx.send(true);
                    for t in tasks {
                        t.abort();
                    }
                }
                match subscribe(&cfg, &topic, &tag, &emit).await {
                    Ok((tx, tasks)) => {
                        subs.insert(topic, (tx, tasks));
                        let _ = done.send(Ok(vec![0]));
                    }
                    Err(e) => {
                        let _ = done.send(Err(e));
                    }
                }
            }
            Some(Cmd::Unsubscribe { topic, done }) => {
                if let Some((tx, tasks)) = subs.remove(&topic) {
                    let _ = tx.send(true);
                    for t in tasks {
                        t.abort();
                    }
                }
                let _ = done.send(Ok(vec![0]));
            }
        }
    }
    for (_, (tx, tasks)) in subs.drain() {
        let _ = tx.send(true);
        for t in tasks {
            t.abort();
        }
    }
    if let Ok(mut g) = sessions.lock()
        && g.get(&session_id).is_some_and(|(t, _)| *t == token)
    {
        g.remove(&session_id);
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mq::MqMessage;
    use std::sync::Arc;
    use tokio::sync::mpsc as umpsc;

    #[test]
    fn numeric_keys_get_quoted_outside_strings_only() {
        let raw = r#"{"brokerDatas":[{"brokerName":"broker-a","brokerAddrs":{0:"127.0.0.1:10911"}}],"queueDatas":[{"brokerName":"broker-a","readQueueNums":4,"writeQueueNums":4,"perm":6}],"note":"a,1:2"}"#;
        let fixed = quote_numeric_keys(raw);
        let v: serde_json::Value = serde_json::from_str(&fixed).unwrap();
        assert_eq!(v["brokerDatas"][0]["brokerAddrs"]["0"], "127.0.0.1:10911");
        assert_eq!(v["queueDatas"][0]["readQueueNums"], 4);
        assert_eq!(v["note"], "a,1:2");
        let route: TopicRouteData = serde_json::from_str(&fixed).unwrap();
        assert_eq!(route.master_addr("broker-a").as_deref(), Some("127.0.0.1:10911"));
        assert_eq!(route.read_queues().len(), 4);
        assert_eq!(route.write_target(), Some(("127.0.0.1:10911".to_string(), 4)));
    }

    /// 照实测从 broker 拉回来的一条消息拼的（sysFlag 0，IPv4 主机）
    fn sample_message(topic: &str, props: &str, body: &[u8], queue_offset: i64) -> Vec<u8> {
        let mut m = Vec::new();
        m.extend_from_slice(&0i32.to_be_bytes()); // totalSize 占位
        m.extend_from_slice(&0xdaa320a7u32.to_be_bytes()); // magic
        m.extend_from_slice(&0i32.to_be_bytes()); // bodyCRC
        m.extend_from_slice(&0i32.to_be_bytes()); // queueId
        m.extend_from_slice(&0i32.to_be_bytes()); // flag
        m.extend_from_slice(&queue_offset.to_be_bytes());
        m.extend_from_slice(&0i64.to_be_bytes()); // physicalOffset
        m.extend_from_slice(&0i32.to_be_bytes()); // sysFlag
        m.extend_from_slice(&1700000000000i64.to_be_bytes()); // bornTimestamp
        m.extend_from_slice(&[127, 0, 0, 1, 0, 0, 0x2a, 0x9f]); // bornHost
        m.extend_from_slice(&1700000000001i64.to_be_bytes()); // storeTimestamp
        m.extend_from_slice(&[127, 0, 0, 1, 0, 0, 0x2a, 0x9f]); // storeHost
        m.extend_from_slice(&0i32.to_be_bytes()); // reconsumeTimes
        m.extend_from_slice(&0i64.to_be_bytes()); // preparedTransactionOffset
        m.extend_from_slice(&(body.len() as i32).to_be_bytes());
        m.extend_from_slice(body);
        m.push(topic.len() as u8);
        m.extend_from_slice(topic.as_bytes());
        m.extend_from_slice(&(props.len() as i16).to_be_bytes());
        m.extend_from_slice(props.as_bytes());
        let total = m.len() as i32;
        m[..4].copy_from_slice(&total.to_be_bytes());
        m
    }

    #[test]
    fn parses_messag_ext_and_properties() {
        let one = sample_message("qimen_t", "KEYS\x01k1\x02TAGS\x01t1\x02CLUSTER\x01DefaultCluster", b"hello", 7);
        let two = sample_message("qimen_t", "TAGS\x01t2\x02", b"world", 8);
        let mut body = one.clone();
        body.extend_from_slice(&two);
        let (msgs, err) = parse_messages(&body);
        assert!(err.is_none());
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].body, b"hello");
        assert_eq!(msgs[0].props.get("TAGS").map(String::as_str), Some("t1"));
        assert_eq!(msgs[0].props.get("KEYS").map(String::as_str), Some("k1"));
        assert_eq!(msgs[0].queue_offset, 7);
        assert_eq!(msgs[0].topic, "qimen_t");
        assert_eq!(msgs[1].body, b"world");
        assert_eq!(msgs[1].queue_offset, 8);

        // 截断的给个错误，不 panic
        let (_, err) = parse_messages(&body[..body.len() - 3]);
        assert!(err.is_some());
    }

    #[test]
    fn code_text_is_readable() {
        assert!(code_text(17).contains("主题不存在"));
        assert!(code_text(19).contains("没有新消息"));
    }

    fn cfg(host: &str, port: u16, group: &str) -> MqConfig {
        MqConfig {
            kind: "rocketmq".into(),
            host: host.into(),
            port,
            client_id: String::new(),
            username: String::new(),
            password: String::new(),
            keep_alive: 60,
            clean_session: true,
            version: 4,
            tls: false,
            tls_verify: true,
            tls_ca_path: String::new(),
            vhost: String::new(),
            group: group.into(),
        }
    }

    fn emit_into() -> (Emit, umpsc::UnboundedReceiver<MqEvent>) {
        let (tx, rx) = umpsc::unbounded_channel();
        let emit: Emit = Arc::new(move |e| {
            let _ = tx.send(e);
        });
        (emit, rx)
    }

    /// 等下一个消息事件。发出去的（out）和收到的（in）谁先到不一定，`dir` 指定要哪一种，另一种跳过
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
                    }
                }
                _ => return None,
            }
        }
    }

    fn live() -> Option<(String, u16)> {
        let v = std::env::var("QIMEN_ROCKETMQ").ok()?;
        let (h, p) = v.rsplit_once(':')?;
        Some((h.to_string(), p.parse().ok()?))
    }

    #[tokio::test]
    #[ignore]
    async fn rocketmq_publish_subscribe_and_tag_filter() {
        let Some((host, port)) = live() else {
            eprintln!("没有 QIMEN_ROCKETMQ，跳过");
            return;
        };
        let mgr = super::super::MqManager::new();
        let pid = std::process::id();
        let topic = format!("qimen_test_{pid}");
        let c = cfg(&host, port, &format!("qimen-test-{pid}"));
        let (emit, mut rx) = emit_into();
        let mut pending: Vec<MqMessage> = Vec::new();
        let info = mgr.connect("k1".into(), c.clone(), emit.clone()).await.unwrap();
        assert_eq!(info.protocol, "RocketMQ");

        // 主题还不存在：订阅直接说清楚
        let e = mgr.subscribe("k1", topic.clone(), 0, "*".into()).await.unwrap_err();
        assert!(e.to_string().contains("不存在"), "err = {e}");

        // 发第一条（自动建主题）
        mgr.publish("k1", topic.clone(), "first".into(), "text", 0, false, super::super::PublishOpts { tag: "t1".into(), key: "k1".into(), ..Default::default() }).await.unwrap();
        let out = next_dir(&mut rx, &mut pending, "out", 2000).await.expect("没收到 out 消息");
        assert_eq!(out.topic, topic);
        assert!(out.detail.as_deref().unwrap_or("").contains("标签 t1"), "detail = {:?}", out.detail);
        assert!(out.detail.as_deref().unwrap_or("").contains("msgId"), "detail = {:?}", out.detail);

        // 订阅（从最新开始，收不到刚才那条）。新主题要等 broker 登记到 NameServer（最多 30 秒），失败就隔 4 秒再试
        let mut ok = false;
        let mut last_err = String::new();
        for _ in 0..10 {
            match mgr.subscribe("k1", topic.clone(), 0, "*".into()).await {
                Ok(_) => {
                    ok = true;
                    break;
                }
                Err(e) => {
                    last_err = e.to_string();
                    tokio::time::sleep(Duration::from_secs(4)).await;
                }
            }
        }
        assert!(ok, "订阅失败：{last_err}");
        assert!(next_dir(&mut rx, &mut pending, "in", 800).await.is_none(), "订阅之前发的消息不该收到");

        // 再发一条，长轮询应该很快送回来
        let t0 = Instant::now();
        mgr.publish("k1", topic.clone(), "second".into(), "text", 0, false, super::super::PublishOpts { tag: "t1".into(), key: "kk".into(), ..Default::default() }).await.unwrap();
        let _out = next_dir(&mut rx, &mut pending, "out", 2000).await.expect("没收到 out");
        let m = next_dir(&mut rx, &mut pending, "in", 5000).await.expect("没收到订阅的消息");
        assert_eq!(m.text.as_deref(), Some("second"));
        assert_eq!(m.topic, topic);
        let d = m.detail.unwrap_or_default();
        assert!(d.contains("标签 t1") && d.contains("键 kk"), "detail = {d}");
        assert!(t0.elapsed() < Duration::from_secs(5), "收到得太慢：{:?}", t0.elapsed());

        // 二进制
        mgr.publish("k1", topic.clone(), "00ff10".into(), "hex", 0, false, super::super::PublishOpts::default()).await.unwrap();
        let _out = next_dir(&mut rx, &mut pending, "out", 2000).await.unwrap();
        let m = next_dir(&mut rx, &mut pending, "in", 5000).await.expect("没收到二进制消息");
        assert_eq!(m.payload_hex, "00ff10");
        assert!(m.text.is_none());

        // 按标签过滤：只收 t2
        mgr.unsubscribe("k1", topic.clone()).await.unwrap();
        mgr.subscribe("k1", topic.clone(), 0, "t2".into()).await.unwrap();
        mgr.publish("k1", topic.clone(), "tagged t1".into(), "text", 0, false, super::super::PublishOpts { tag: "t1".into(), ..Default::default() }).await.unwrap();
        let _out = next_dir(&mut rx, &mut pending, "out", 2000).await.unwrap();
        assert!(next_dir(&mut rx, &mut pending, "in", 1000).await.is_none(), "标签对不上的消息不该收到");
        mgr.publish("k1", topic.clone(), "tagged t2".into(), "text", 0, false, super::super::PublishOpts { tag: "t2".into(), ..Default::default() }).await.unwrap();
        let _out = next_dir(&mut rx, &mut pending, "out", 2000).await.unwrap();
        let m = next_dir(&mut rx, &mut pending, "in", 5000).await.expect("标签 t2 的消息没收到");
        assert_eq!(m.text.as_deref(), Some("tagged t2"));
        assert!(m.detail.unwrap_or_default().contains("标签 t2"));

        mgr.unsubscribe("k1", topic.clone()).await.unwrap();
        mgr.disconnect("k1").unwrap();

        // 连不上 NameServer
        let (emit2, _rx2) = emit_into();
        let e = mgr.connect("k2".into(), cfg("127.0.0.1", 1, "g"), emit2).await.unwrap_err();
        assert!(e.to_string().contains("连不上"), "err = {e}");
    }
}
