//! 压测：照 DeskBoxSim（用户给的 Windows 压测工具）重做的「并发测试」和「整机模拟」。
//!
//! - **并发测试**（`run_load`）：N 台假设备，每台用 MAC 当 ClientID 连 MQTT broker，错开时间发起连接；
//!   连上后订阅 `/sensor/<MAC>`、报设备信息（0x25）、按间隔发 0x30 实时帧、每 30 秒发业务心跳、回云端 0x25 查询；
//!   断了等 10 秒重连。每 500ms 发一次统计（`StressEvent::Stats`），界面拿相邻两次的差画曲线。
//! - **整机模拟**（`run_device`）：一台设备（A 板 HC32F4A0 的数据 + B 板 ESP32 的 MQTT 行为）：
//!   每 2 秒实时帧、每 60 秒分钟帧、报警时发报警帧、回设备信息 / 心跳、处理云端查询和参数下发（`FC id val`）。
//!   界面上还可以「模拟云端」往 `/sensor/<MAC>` 发一条报文，看设备怎么回。
//!
//! 帧的字节位置在 `frames.rs`（对照 A 板源码）；MQTT 协议在 `mqtt.rs`（自己写的最小客户端）。
//! 没做：串口连真实 B 板、旧版分钟帧（1237B）/ SOS 帧 / A0 消息（固件里没在用）。

pub mod frames;
pub mod mqtt;

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::State;
use tauri::ipc::Channel as IpcChannel;
use tokio::sync::{mpsc, watch};

use crate::error::{AppError, AppResult};
use mqtt::{Incoming, MqttConn, Packet};

/// 连接超时（TCP 连上 + 等到 CONNACK）
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 断了之后等多久重连
const RECONNECT_WAIT: Duration = Duration::from_secs(10);
/// 业务心跳间隔
const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);
/// MQTT 心跳（PINGREQ）间隔
const PING_EVERY: Duration = Duration::from_secs(30);
/// 统计多久发一次
const STATS_EVERY: Duration = Duration::from_millis(500);
/// 同时最多多少台
pub const MAX_CLIENTS: u32 = 10_000;

// ---------------------------------------------------------------- 事件

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum StressEvent {
    Log { at: String, text: String, level: &'static str },
    Stats(Stats),
    Device(DeviceStatus),
}

fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

fn unix_secs() -> u64 {
    chrono::Utc::now().timestamp().max(0) as u64
}

type Emit = Arc<dyn Fn(StressEvent) + Send + Sync>;

fn log(emit: &Emit, level: &'static str, text: impl Into<String>) {
    emit(StressEvent::Log { at: now_hms(), text: text.into(), level });
}

/// 等 `d`，中途被叫停就返回 true
async fn sleep_or_stop(d: Duration, stop: &mut watch::Receiver<bool>) -> bool {
    if *stop.borrow() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(d) => *stop.borrow(),
        _ = stop.changed() => true,
    }
}

// ---------------------------------------------------------------- 并发测试

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub running: bool,
    pub clients: u64,
    pub online: u64,
    pub connecting: u64,
    pub waiting: u64,
    /// 连上过的累计次数（含重连）
    pub connected_total: u64,
    /// 连接失败的累计次数
    pub failed: u64,
    /// 发出去的 PUBLISH 条数（数据帧、设备信息、心跳）
    pub sent: u64,
    /// 收到的 PUBLISH 条数（云端下发的）
    pub received: u64,
    pub sent_bytes: u64,
    pub recv_bytes: u64,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadConfig {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    pub count: u32,
    /// 第一台的 MAC（12 位十六进制），后面的依次加 1
    pub start_mac: String,
    #[serde(default = "d_report")]
    pub report_interval_ms: u64,
    #[serde(default = "d_connect")]
    pub connect_interval_ms: u64,
    /// 连上后报一次设备信息（0x25）
    #[serde(default)]
    pub device_info: bool,
    /// 每 30 秒发业务心跳
    #[serde(default)]
    pub heartbeat: bool,
    /// 收到云端 0x25 查询时回复设备信息
    #[serde(default)]
    pub reply_query: bool,
    /// 运行多久后自己停（秒）；0 = 一直跑，手动停
    #[serde(default)]
    pub duration_secs: u64,
    /// 上报的帧用「整机模拟」面板上的参数（开始那一刻抄一份，之后改面板不影响这次）
    #[serde(default)]
    pub sensor: frames::Sensor,
    #[serde(default = "d_server_topic")]
    pub server_topic: String,
    /// 订阅 `<prefix><MAC>`
    #[serde(default = "d_sub_prefix")]
    pub subscribe_prefix: String,
}

fn d_report() -> u64 {
    2000
}
fn d_connect() -> u64 {
    50
}
fn d_server_topic() -> String {
    "/server/4g".into()
}
fn d_sub_prefix() -> String {
    "/sensor/".into()
}

fn check_common(host: &str, port: u16, server_topic: &str, subscribe: &str) -> AppResult<(String, String)> {
    let host = host.trim().to_string();
    if host.is_empty() {
        return Err(AppError::Invalid("Broker 地址没有填".into()));
    }
    if port == 0 {
        return Err(AppError::Invalid("Broker 端口不对".into()));
    }
    let server_topic = server_topic.trim().to_string();
    if server_topic.is_empty() || server_topic.contains(['+', '#']) {
        return Err(AppError::Invalid("发布 Topic 不能为空，也不能带通配符".into()));
    }
    let subscribe = subscribe.trim().to_string();
    if subscribe.is_empty() {
        return Err(AppError::Invalid("订阅 Topic 不能为空".into()));
    }
    Ok((host, server_topic))
}

/// 检查并整理并发测试的参数（前端也会先检查一遍，这里是兜底）
pub fn check_load(mut cfg: LoadConfig) -> AppResult<LoadConfig> {
    let (host, server_topic) = check_common(&cfg.host, cfg.port, &cfg.server_topic, &cfg.subscribe_prefix)?;
    cfg.host = host;
    cfg.server_topic = server_topic;
    if cfg.count == 0 || cfg.count > MAX_CLIENTS {
        return Err(AppError::Invalid(format!("客户端数量要在 1～{MAX_CLIENTS} 之间")));
    }
    let start = frames::DeviceId::parse(&cfg.start_mac).ok_or_else(|| AppError::Invalid("起始 MAC 不对：要 12 位十六进制，如 000000000000".into()))?;
    cfg.start_mac = start.text();
    if cfg.report_interval_ms < 200 {
        return Err(AppError::Invalid("数据上报间隔不能小于 200 毫秒".into()));
    }
    if cfg.connect_interval_ms > 60_000 {
        return Err(AppError::Invalid("连接发起间隔太大了".into()));
    }
    if !cfg.subscribe_prefix.ends_with('/') {
        cfg.subscribe_prefix.push('/');
    }
    Ok(cfg)
}

#[derive(Default)]
struct Counters {
    online: AtomicU64,
    connecting: AtomicU64,
    waiting: AtomicU64,
    connected_total: AtomicU64,
    failed: AtomicU64,
    sent: AtomicU64,
    received: AtomicU64,
    sent_bytes: AtomicU64,
    recv_bytes: AtomicU64,
    online_logged: AtomicU32,
    fail_logged: AtomicU32,
    last_fail: Mutex<String>,
}

struct LoadCtx {
    cfg: LoadConfig,
    start_id: frames::DeviceId,
    counters: Counters,
    emit: Emit,
    started: Instant,
}

impl LoadCtx {
    fn snapshot(&self, running: bool) -> Stats {
        let c = &self.counters;
        Stats {
            running,
            clients: self.cfg.count as u64,
            online: c.online.load(Ordering::Relaxed),
            connecting: c.connecting.load(Ordering::Relaxed),
            waiting: c.waiting.load(Ordering::Relaxed),
            connected_total: c.connected_total.load(Ordering::Relaxed),
            failed: c.failed.load(Ordering::Relaxed),
            sent: c.sent.load(Ordering::Relaxed),
            received: c.received.load(Ordering::Relaxed),
            sent_bytes: c.sent_bytes.load(Ordering::Relaxed),
            recv_bytes: c.recv_bytes.load(Ordering::Relaxed),
            elapsed_ms: self.started.elapsed().as_millis() as u64,
        }
    }

    fn log_online(&self, idx: u32, mac: &str) {
        let n = self.counters.online_logged.fetch_add(1, Ordering::Relaxed);
        if n < 20 {
            log(&self.emit, "ok", format!("客户端上线 {}/{} (MAC={mac})", idx + 1, self.cfg.count));
        }
    }

    fn log_fail(&self, idx: u32, mac: &str, why: &str) {
        let n = self.counters.fail_logged.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut last) = self.counters.last_fail.lock() {
            *last = why.to_string();
        }
        if n < 20 || n.is_multiple_of(200) {
            log(&self.emit, "error", format!("客户端 {} 连接失败 (MAC={mac}): {why}", idx + 1));
        }
    }
}

/// 一台假设备：连 → 订阅 → 报设备信息 → 循环上报 / 心跳 / 回查询 → 断了等 10 秒重连。直到被叫停
async fn device_loop(ctx: Arc<LoadCtx>, idx: u32, delay: Duration, mut stop: watch::Receiver<bool>) {
    let c = &ctx.counters;
    let cfg = &ctx.cfg;
    let mac = ctx.start_id.nth(idx as u64).text();
    let topic = format!("{}{}", cfg.subscribe_prefix, mac);
    let user = if cfg.username.is_empty() { None } else { Some(cfg.username.as_str()) };
    let pass = if cfg.password.is_empty() { None } else { Some(cfg.password.as_str()) };
    let mut sensor = cfg.sensor.clone();
    if !delay.is_zero() && sleep_or_stop(delay, &mut stop).await {
        return;
    }
    let id = frames::DeviceId::parse(&mac).unwrap_or(ctx.start_id);
    loop {
        if *stop.borrow() {
            return;
        }
        c.connecting.fetch_add(1, Ordering::Relaxed);
        let conn = tokio::select! {
            _ = stop.changed() => { c.connecting.fetch_sub(1, Ordering::Relaxed); return; }
            r = MqttConn::connect(&cfg.host, cfg.port, &mac, user, pass, CONNECT_TIMEOUT) => r,
        };
        let mut conn = match conn {
            Ok(c) => c,
            Err(why) => {
                c.connecting.fetch_sub(1, Ordering::Relaxed);
                c.failed.fetch_add(1, Ordering::Relaxed);
                c.waiting.fetch_add(1, Ordering::Relaxed);
                ctx.log_fail(idx, &mac, &why);
                if sleep_or_stop(RECONNECT_WAIT, &mut stop).await {
                    c.waiting.fetch_sub(1, Ordering::Relaxed);
                    return;
                }
                c.waiting.fetch_sub(1, Ordering::Relaxed);
                continue;
            }
        };
        c.connecting.fetch_sub(1, Ordering::Relaxed);
        c.online.fetch_add(1, Ordering::Relaxed);
        c.connected_total.fetch_add(1, Ordering::Relaxed);
        ctx.log_online(idx, &mac);

        let mut why = String::new();
        let mut stop_hit = false;
        let mut next_report = Instant::now() + Duration::from_millis(cfg.report_interval_ms);
        let mut next_hb = Instant::now() + HEARTBEAT_EVERY;
        let mut next_ping = Instant::now() + PING_EVERY;
        if let Err(e) = conn.subscribe(&topic).await {
            why = e;
        } else if cfg.device_info {
            if let Err(e) = conn.publish(&cfg.server_topic, frames::device_info(&mac, unix_secs(), "0", "0.3.1", idx).as_bytes(), 0).await {
                why = e;
            } else {
                c.sent.fetch_add(1, Ordering::Relaxed);
            }
        }
        while why.is_empty() && !stop_hit {
            let next = next_report.min(next_hb).min(next_ping);
            let wait = next.saturating_duration_since(Instant::now());
            let ev = tokio::select! {
                _ = stop.changed() => { stop_hit = true; break; }
                r = conn.read(wait) => r,
            };
            match ev {
                Incoming::Packet(Packet::Publish { payload, qos, packet_id, .. }) => {
                    c.received.fetch_add(1, Ordering::Relaxed);
                    if qos == 1 && let Some(id) = packet_id && let Err(e) = conn.puback(id).await {
                        why = e;
                    }
                    match frames::parse_downlink(&payload) {
                        frames::Downlink::Query { seq } if cfg.reply_query => {
                            if let Err(e) = conn.publish(&cfg.server_topic, frames::device_info(&mac, unix_secs(), &seq, "0.3.1", idx).as_bytes(), 0).await {
                                why = e;
                            } else {
                                c.sent.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                        frames::Downlink::Param { id: 0x16, value } => sensor.breath_th = value,
                        frames::Downlink::Param { .. } => {}
                        _ => {}
                    }
                }
                Incoming::Packet(_) => {}
                Incoming::Timeout => {}
                Incoming::Closed(e) => why = e,
            }
            let now = Instant::now();
            if now >= next_report {
                let f = frames::realtime(&sensor, id);
                let msg = frames::passthrough(&mac, unix_secs(), &f);
                if let Err(e) = conn.publish(&cfg.server_topic, msg.as_bytes(), 0).await {
                    why = e;
                } else {
                    c.sent.fetch_add(1, Ordering::Relaxed);
                }
                next_report = now + Duration::from_millis(cfg.report_interval_ms);
            }
            if now >= next_hb {
                if cfg.heartbeat {
                    let msg = frames::heartbeat(&mac, unix_secs());
                    if let Err(e) = conn.publish(&cfg.server_topic, msg.as_bytes(), 0).await {
                        why = e;
                    } else {
                        c.sent.fetch_add(1, Ordering::Relaxed);
                    }
                }
                next_hb = now + HEARTBEAT_EVERY;
            }
            if now >= next_ping {
                if let Err(e) = conn.ping().await {
                    why = e;
                }
                next_ping = now + PING_EVERY;
            }
        }
        c.sent_bytes.fetch_add(conn.sent_bytes, Ordering::Relaxed);
        c.recv_bytes.fetch_add(conn.recv_bytes, Ordering::Relaxed);
        c.online.fetch_sub(1, Ordering::Relaxed);
        conn.close().await;
        if stop_hit {
            return;
        }
        c.waiting.fetch_add(1, Ordering::Relaxed);
        if sleep_or_stop(RECONNECT_WAIT, &mut stop).await {
            c.waiting.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        c.waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

/// 跑一次并发测试，直到被叫停或者到运行时长。`tx` 用来停；`on_stats` 每次统计都会调一下
pub async fn run_load(cfg: LoadConfig, tx: watch::Sender<bool>, emit: Emit, on_stats: Arc<dyn Fn(Stats) + Send + Sync>) -> Stats {
    let start_id = frames::DeviceId::parse(&cfg.start_mac).unwrap_or(frames::DeviceId([0; 6]));
    let count = cfg.count;
    let connect_gap = Duration::from_millis(cfg.connect_interval_ms);
    let duration = cfg.duration_secs;
    let ctx = Arc::new(LoadCtx { cfg, start_id, counters: Counters::default(), emit: emit.clone(), started: Instant::now() });
    log(&emit, "info", format!("开始并发测试: 客户端数={} 起始MAC={} 结束MAC={} Broker={}:{} 上报间隔={}ms", count, ctx.start_id.text(), ctx.start_id.nth(count as u64 - 1).text(), ctx.cfg.host, ctx.cfg.port, ctx.cfg.report_interval_ms));

    let mut tasks = Vec::with_capacity(count as usize);
    for i in 0..count {
        let rx = tx.subscribe();
        // 错开各台发起连接的时间：第 i 台先等 i × 间隔
        tasks.push(tokio::spawn(device_loop(ctx.clone(), i, connect_gap * i, rx)));
    }

    let stats_task = {
        let ctx = ctx.clone();
        let on_stats = on_stats.clone();
        let mut rx = tx.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = rx.changed() => break,
                    _ = tokio::time::sleep(STATS_EVERY) => {
                        let s = ctx.snapshot(true);
                        on_stats(s.clone());
                        (ctx.emit)(StressEvent::Stats(s));
                    }
                }
            }
        })
    };
    let timer_task = if duration > 0 {
        let tx = tx.clone();
        Some(tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(duration)).await;
            let _ = tx.send(true);
        }))
    } else {
        None
    };
    for t in tasks {
        let _ = t.await;
    }
    let _ = tx.send(true);
    let _ = stats_task.await;
    if let Some(t) = timer_task {
        t.abort();
    }
    let final_stats = ctx.snapshot(false);
    log(&emit, "info", format!("并发测试已停止: 累计连上 {} 次，失败 {} 次，发送 {} 条，接收 {} 条", final_stats.connected_total, final_stats.failed, final_stats.sent, final_stats.received));
    on_stats(final_stats.clone());
    (ctx.emit)(StressEvent::Stats(final_stats.clone()));
    final_stats
}

// ---------------------------------------------------------------- 整机模拟

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParamValue {
    pub id: u8,
    pub value: u8,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastFrame {
    /// realtime / minute / alarm
    pub kind: String,
    pub at: String,
    pub bytes: usize,
    pub rate: u8,
    pub state_in_bed: u8,
    pub body_movement: u8,
    pub merged_alarm: u8,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceStatus {
    pub running: bool,
    /// connecting / online / waiting / stopped
    pub phase: String,
    pub mac: String,
    pub broker: String,
    pub subscribe: String,
    pub error: Option<String>,
    pub connected_at: Option<String>,
    /// 发出的 0x30 数据帧数（实时 + 分钟 + 报警）
    pub frames: u64,
    pub last: Option<LastFrame>,
    pub params: Vec<ParamValue>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceConfig {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    pub mac: String,
    /// 留空 = `/sensor/<MAC>`
    #[serde(default)]
    pub subscribe: String,
    #[serde(default = "d_server_topic")]
    pub server_topic: String,
    #[serde(default = "d_report")]
    pub report_interval_ms: u64,
    #[serde(default = "d_minute")]
    pub minute_interval_ms: u64,
    /// 自动实时帧 / 自动分钟帧
    #[serde(default = "d_true")]
    pub auto_realtime: bool,
    #[serde(default = "d_true")]
    pub auto_minute: bool,
    #[serde(default)]
    pub sensor: frames::Sensor,
}

fn d_minute() -> u64 {
    60_000
}
fn d_true() -> bool {
    true
}

pub fn check_device(mut cfg: DeviceConfig) -> AppResult<DeviceConfig> {
    let id = frames::DeviceId::parse(&cfg.mac).ok_or_else(|| AppError::Invalid("设备 ID（MAC）不对：要 12 位十六进制".into()))?;
    cfg.mac = id.text();
    if cfg.subscribe.trim().is_empty() {
        cfg.subscribe = format!("/sensor/{}", cfg.mac);
    }
    let (host, server_topic) = check_common(&cfg.host, cfg.port, &cfg.server_topic, &cfg.subscribe)?;
    cfg.host = host;
    cfg.server_topic = server_topic;
    cfg.subscribe = cfg.subscribe.trim().to_string();
    if cfg.report_interval_ms < 200 {
        return Err(AppError::Invalid("实时帧间隔不能小于 200 毫秒".into()));
    }
    if cfg.minute_interval_ms < 500 {
        return Err(AppError::Invalid("分钟帧间隔不能小于 500 毫秒".into()));
    }
    if cfg.sensor.version == [0, 0, 0] {
        cfg.sensor.version = [5, 1, 2];
    }
    if cfg.sensor.bed_type != 66 && cfg.sensor.bed_type != 67 {
        cfg.sensor.bed_type = 66;
    }
    Ok(cfg)
}

struct DeviceShared {
    status: Mutex<DeviceStatus>,
    emit: Emit,
    tx: Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// 界面上改了 A 板面板：下一轮循环换上（最多晚 1 秒）
    sensor: Mutex<Option<frames::Sensor>>,
}

impl DeviceShared {
    fn update(&self, f: impl FnOnce(&mut DeviceStatus)) {
        let snap = {
            let mut st = match self.status.lock() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            f(&mut st);
            st.clone()
        };
        (self.emit)(StressEvent::Device(snap));
    }
}

/// 一台整机（A 板数据 + B 板 MQTT），直到被叫停
async fn run_device(cfg: DeviceConfig, mut stop: watch::Receiver<bool>, emit: Emit, shared: Arc<DeviceShared>) {
    let id = frames::DeviceId::parse(&cfg.mac).unwrap_or(frames::DeviceId([0; 6]));
    let mac = id.text();
    let user = if cfg.username.is_empty() { None } else { Some(cfg.username.as_str()) };
    let pass = if cfg.password.is_empty() { None } else { Some(cfg.password.as_str()) };
    let mut sensor = cfg.sensor.clone();
    let mut params: Vec<ParamValue> = Vec::new();
    let mut frames_sent: u64 = 0;
    let mut seed: u64 = 1;
    let mut last_alarm_sent = false;
    let mut last_body = sensor.body_movement_flag;

    shared.update(|s| {
        s.running = true;
        s.phase = "connecting".into();
        s.mac = mac.clone();
        s.broker = format!("{}:{}", cfg.host, cfg.port);
        s.subscribe = cfg.subscribe.clone();
        s.error = None;
        s.connected_at = None;
        s.frames = 0;
        s.last = None;
        s.params.clear();
    });

    loop {
        if *stop.borrow() {
            break;
        }
        shared.update(|s| {
            s.phase = "connecting".into();
            s.error = None;
        });
        log(&emit, "info", format!("MQTT 正在连接 {}:{} (ClientID={mac})", cfg.host, cfg.port));
        let conn = tokio::select! {
            _ = stop.changed() => break,
            r = MqttConn::connect(&cfg.host, cfg.port, &mac, user, pass, CONNECT_TIMEOUT) => r,
        };
        let mut conn = match conn {
            Ok(c) => c,
            Err(why) => {
                log(&emit, "error", format!("连接失败: {why}"));
                shared.update(|s| {
                    s.phase = "waiting".into();
                    s.error = Some(why.clone());
                });
                log(&emit, "info", "MQTT 断开，10s 后自动重连");
                if sleep_or_stop(RECONNECT_WAIT, &mut stop).await {
                    break;
                }
                continue;
            }
        };
        log(&emit, "ok", "MQTT CONNACK 成功");
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        if let Ok(mut g) = shared.tx.lock() {
            *g = Some(tx);
        }
        let mut why = String::new();
        let mut stop_hit = false;
        if let Err(e) = conn.subscribe(&cfg.subscribe).await {
            why = e;
        } else {
            log(&emit, "info", format!("MQTT 订阅: {}", cfg.subscribe));
            let info = frames::device_info(&mac, unix_secs(), "0", "0.3.1", id.to_u64() as u32);
            if let Err(e) = conn.publish(&cfg.server_topic, info.as_bytes(), 0).await {
                why = e;
            } else {
                log(&emit, "ok", "已上报设备信息(0x25)");
                shared.update(|s| {
                    s.phase = "online".into();
                    s.connected_at = Some(now_hms());
                    s.error = None;
                });
            }
        }
        let mut next_realtime = Instant::now() + Duration::from_millis(cfg.report_interval_ms);
        let mut next_minute = Instant::now() + Duration::from_millis(cfg.minute_interval_ms);
        let mut next_hb = Instant::now() + HEARTBEAT_EVERY;
        let mut next_ping = Instant::now() + PING_EVERY;
        let mut next_status = Instant::now() + Duration::from_secs(1);

        while why.is_empty() && !stop_hit {
            let next = next_realtime.min(next_minute).min(next_hb).min(next_ping).min(next_status);
            let wait = next.saturating_duration_since(Instant::now());
            enum Wake {
                Net(Incoming),
                Cloud(Option<String>),
                Stop,
            }
            let wake = tokio::select! {
                _ = stop.changed() => Wake::Stop,
                r = conn.read(wait) => Wake::Net(r),
                m = rx.recv() => Wake::Cloud(m),
            };
            match wake {
                Wake::Stop => {
                    stop_hit = true;
                    break;
                }
                Wake::Cloud(Some(text)) => {
                    log(&emit, "info", format!("云端下发 → 发布到 {}: {text}", cfg.subscribe));
                    if let Err(e) = conn.publish(&cfg.subscribe, text.as_bytes(), 0).await {
                        why = e;
                    }
                }
                Wake::Cloud(None) => {}
                Wake::Net(Incoming::Packet(Packet::Publish { payload, qos, packet_id, .. })) => {
                    if qos == 1 && let Some(pid) = packet_id && let Err(e) = conn.puback(pid).await {
                        why = e;
                    }
                    match frames::parse_downlink(&payload) {
                        frames::Downlink::Query { seq } => {
                            log(&emit, "info", format!("收到云端查询 0x25 seq={seq}"));
                            let info = frames::device_info(&mac, unix_secs(), &seq, "0.3.1", id.to_u64() as u32);
                            if let Err(e) = conn.publish(&cfg.server_topic, info.as_bytes(), 0).await {
                                why = e;
                            } else {
                                log(&emit, "ok", format!("回复云端查询(0x25) seq={seq}"));
                            }
                        }
                        frames::Downlink::Param { id: pid, value } => {
                            log(&emit, "info", format!("参数下发 0xFC {pid:02X} {value:02X} → {} = {value}", frames::param_name(pid)));
                            match params.iter_mut().find(|p| p.id == pid) {
                                Some(p) => p.value = value,
                                None => params.push(ParamValue { id: pid, value, name: frames::param_name(pid).to_string() }),
                            }
                            if pid == 0x16 {
                                sensor.breath_th = value;
                            }
                            let list = params.clone();
                            shared.update(|s| s.params = list);
                        }
                        frames::Downlink::Passthrough { command, seq, data } => {
                            log(&emit, "info", format!("云端透传指令 cmd={command} seq={seq} data={}（模拟器不执行）", frames::hex(&data)));
                        }
                        frames::Downlink::Other(what) => {
                            log(&emit, "info", format!("收到未处理的 MQTT 命令: {what}"));
                        }
                    }
                }
                Wake::Net(Incoming::Packet(_)) => {}
                Wake::Net(Incoming::Timeout) => {}
                Wake::Net(Incoming::Closed(e)) => why = e,
            }
            if let Some(s) = shared.sensor.lock().ok().and_then(|mut g| g.take()) {
                sensor = s;
            }
            let now = Instant::now();
            // 报警帧：merged_alarm 是 10 / 14 时发一次，等它回到 0 才能再发（A 板 app.c 的逻辑）
            let alarm_due = frames::alarm_due(&sensor);
            if alarm_due && !last_alarm_sent {
                let m = frames::matrix(sensor.pattern, seed);
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let f = frames::alarm(&sensor, &m);
                let msg = frames::passthrough(&mac, unix_secs(), &f);
                if let Err(e) = conn.publish(&cfg.server_topic, msg.as_bytes(), 0).await {
                    why = e;
                } else {
                    frames_sent += 1;
                    log(&emit, "ok", format!("报警帧 {}B 报警={} 体动={}", f.len(), sensor.merged_alarm, sensor.body_movement_flag));
                    let lf = LastFrame { kind: "alarm".into(), at: now_hms(), bytes: f.len(), rate: sensor.rate, state_in_bed: sensor.state_in_bed, body_movement: sensor.body_movement, merged_alarm: sensor.merged_alarm };
                    shared.update(|s| {
                        s.frames = frames_sent;
                        s.last = Some(lf);
                    });
                }
            }
            if alarm_due {
                last_alarm_sent = true;
            } else if sensor.merged_alarm == 0 {
                last_alarm_sent = false;
            }
            // 大体动结束（1 → 0）也发一次报警帧
            if last_body == 1 && sensor.body_movement_flag == 0 && !alarm_due && !last_alarm_sent {
                let m = frames::matrix(sensor.pattern, seed);
                let f = frames::alarm(&sensor, &m);
                let msg = frames::passthrough(&mac, unix_secs(), &f);
                if let Err(e) = conn.publish(&cfg.server_topic, msg.as_bytes(), 0).await {
                    why = e;
                } else {
                    frames_sent += 1;
                    log(&emit, "ok", format!("报警帧 {}B 体动结束 报警={}", f.len(), sensor.merged_alarm));
                }
                last_alarm_sent = true;
            }
            last_body = sensor.body_movement_flag;

            if cfg.auto_minute && now >= next_minute {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let m = frames::matrix(sensor.pattern, seed);
                let f = frames::minute(&sensor, id, &m);
                let msg = frames::passthrough(&mac, unix_secs(), &f);
                if let Err(e) = conn.publish(&cfg.server_topic, msg.as_bytes(), 0).await {
                    why = e;
                } else {
                    frames_sent += 1;
                    log(&emit, "ok", format!("分钟帧 {}B 呼吸={} 在床={} 床型={}", f.len(), sensor.rate_minute, sensor.onbed_state, sensor.bed_type));
                    let lf = LastFrame { kind: "minute".into(), at: now_hms(), bytes: f.len(), rate: sensor.rate_minute, state_in_bed: sensor.onbed_state, body_movement: sensor.body_movement, merged_alarm: sensor.merged_alarm };
                    shared.update(|s| {
                        s.frames = frames_sent;
                        s.last = Some(lf);
                    });
                }
                next_minute = now + Duration::from_millis(cfg.minute_interval_ms);
                // 出分钟帧的那个周期不再单发实时帧（A 板就是这样）
                next_realtime = now + Duration::from_millis(cfg.report_interval_ms);
            } else if cfg.auto_realtime && now >= next_realtime {
                let f = frames::realtime(&sensor, id);
                let msg = frames::passthrough(&mac, unix_secs(), &f);
                if let Err(e) = conn.publish(&cfg.server_topic, msg.as_bytes(), 0).await {
                    why = e;
                } else {
                    frames_sent += 1;
                    log(&emit, "ok", format!("实时帧 {}B 呼吸={} 在床={} 体动={} 报警={}", f.len(), sensor.rate, sensor.state_in_bed, sensor.body_movement, sensor.merged_alarm));
                    let lf = LastFrame { kind: "realtime".into(), at: now_hms(), bytes: f.len(), rate: sensor.rate, state_in_bed: sensor.state_in_bed, body_movement: sensor.body_movement, merged_alarm: sensor.merged_alarm };
                    shared.update(|s| {
                        s.frames = frames_sent;
                        s.last = Some(lf);
                    });
                }
                next_realtime = now + Duration::from_millis(cfg.report_interval_ms);
            }
            if now >= next_hb {
                let msg = frames::heartbeat(&mac, unix_secs());
                if let Err(e) = conn.publish(&cfg.server_topic, msg.as_bytes(), 0).await {
                    why = e;
                }
                next_hb = now + HEARTBEAT_EVERY;
            }
            if now >= next_ping {
                if let Err(e) = conn.ping().await {
                    why = e;
                }
                next_ping = now + PING_EVERY;
            }
            if now >= next_status {
                shared.update(|_| {});
                next_status = now + Duration::from_secs(1);
            }
        }
        if let Ok(mut g) = shared.tx.lock() {
            *g = None;
        }
        conn.close().await;
        if stop_hit {
            break;
        }
        log(&emit, "error", format!("MQTT 连接断开: {why}"));
        shared.update(|s| {
            s.phase = "waiting".into();
            s.error = Some(why.clone());
        });
        log(&emit, "info", "MQTT 断开，10s 后自动重连");
        if sleep_or_stop(RECONNECT_WAIT, &mut stop).await {
            break;
        }
    }
    shared.update(|s| {
        s.running = false;
        s.phase = "stopped".into();
    });
    log(&emit, "info", "整机模拟已停止");
}

// ---------------------------------------------------------------- 管理器 / 命令

pub struct StressManager {
    load: Mutex<Option<LoadHandle>>,
    device: Mutex<Option<DeviceHandle>>,
}

struct LoadHandle {
    stop: watch::Sender<bool>,
    stats: Arc<Mutex<Stats>>,
}

struct DeviceHandle {
    stop: watch::Sender<bool>,
    shared: Arc<DeviceShared>,
}

impl StressManager {
    pub fn new() -> Self {
        Self { load: Mutex::new(None), device: Mutex::new(None) }
    }
}

#[tauri::command]
pub async fn stress_load_start(mgr: State<'_, StressManager>, config: LoadConfig, events: IpcChannel<StressEvent>) -> AppResult<Stats> {
    let cfg = check_load(config)?;
    let emit: Emit = Arc::new(move |e| {
        let _ = events.send(e);
    });
    let stats = Arc::new(Mutex::new(Stats::default()));
    let (tx, rx) = watch::channel(false);
    {
        let mut g = mgr.load.lock().map_err(|_| AppError::Internal("并发测试的状态坏了".into()))?;
        if g.is_some() {
            return Err(AppError::Invalid("并发测试已经在运行，先停止它".into()));
        }
        *g = Some(LoadHandle { stop: tx.clone(), stats: stats.clone() });
    }
    let _guard = StopOnDrop(tx.clone());
    let stats_out = stats.clone();
    let on_stats: Arc<dyn Fn(Stats) + Send + Sync> = Arc::new(move |s| {
        if let Ok(mut g) = stats_out.lock() {
            *g = s;
        }
    });
    let result = run_load(cfg, tx, emit, on_stats).await;
    drop(_guard);
    if let Ok(mut g) = mgr.load.lock() {
        *g = None;
    }
    let _ = rx;
    Ok(result)
}

/// 命令层出错 / 任务被取消时也要把还在跑的停掉
struct StopOnDrop(watch::Sender<bool>);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

#[tauri::command]
pub fn stress_load_stop(mgr: State<'_, StressManager>) -> AppResult<()> {
    let g = mgr.load.lock().map_err(|_| AppError::Internal("并发测试的状态坏了".into()))?;
    match g.as_ref() {
        Some(h) => {
            let _ = h.stop.send(true);
            Ok(())
        }
        None => Err(AppError::Invalid("并发测试没有在运行".into())),
    }
}

#[tauri::command]
pub fn stress_load_status(mgr: State<'_, StressManager>) -> AppResult<Option<Stats>> {
    let g = mgr.load.lock().map_err(|_| AppError::Internal("并发测试的状态坏了".into()))?;
    Ok(g.as_ref().and_then(|h| h.stats.lock().ok().map(|s| s.clone())))
}

#[tauri::command]
pub async fn stress_device_start(mgr: State<'_, StressManager>, config: DeviceConfig, events: IpcChannel<StressEvent>) -> AppResult<()> {
    let cfg = check_device(config)?;
    let emit: Emit = Arc::new(move |e| {
        let _ = events.send(e);
    });
    let shared = Arc::new(DeviceShared { status: Mutex::new(DeviceStatus { phase: "connecting".into(), ..DeviceStatus::default() }), emit: emit.clone(), tx: Mutex::new(None), sensor: Mutex::new(None) });
    let (tx, rx) = watch::channel(false);
    {
        let mut g = mgr.device.lock().map_err(|_| AppError::Internal("整机模拟的状态坏了".into()))?;
        if g.is_some() {
            return Err(AppError::Invalid("整机模拟已经在运行，先停止它".into()));
        }
        *g = Some(DeviceHandle { stop: tx.clone(), shared: shared.clone() });
    }
    let _guard = StopOnDrop(tx.clone());
    run_device(cfg, rx, emit, shared).await;
    drop(_guard);
    if let Ok(mut g) = mgr.device.lock() {
        *g = None;
    }
    Ok(())
}

#[tauri::command]
pub fn stress_device_stop(mgr: State<'_, StressManager>) -> AppResult<()> {
    let g = mgr.device.lock().map_err(|_| AppError::Internal("整机模拟的状态坏了".into()))?;
    match g.as_ref() {
        Some(h) => {
            let _ = h.stop.send(true);
            Ok(())
        }
        None => Err(AppError::Invalid("整机模拟没有在运行".into())),
    }
}

#[tauri::command]
pub fn stress_device_status(mgr: State<'_, StressManager>) -> AppResult<Option<DeviceStatus>> {
    let g = mgr.device.lock().map_err(|_| AppError::Internal("整机模拟的状态坏了".into()))?;
    Ok(g.as_ref().and_then(|h| h.shared.status.lock().ok().map(|s| s.clone())))
}

/// 整机模拟运行中改 A 板面板上的值（下一帧起生效）
#[tauri::command]
pub fn stress_device_sensor(mgr: State<'_, StressManager>, sensor: frames::Sensor) -> AppResult<()> {
    let g = mgr.device.lock().map_err(|_| AppError::Internal("整机模拟的状态坏了".into()))?;
    let h = g.as_ref().ok_or_else(|| AppError::Invalid("整机模拟没有在运行".into()))?;
    if let Ok(mut s) = h.shared.sensor.lock() {
        *s = Some(sensor);
    }
    Ok(())
}

/// 模拟云端：把一条报文发到设备订阅的 Topic（设备收到后按自己的逻辑处理）
#[tauri::command]
pub fn stress_device_publish(mgr: State<'_, StressManager>, text: String) -> AppResult<()> {
    let g = mgr.device.lock().map_err(|_| AppError::Internal("整机模拟的状态坏了".into()))?;
    let h = g.as_ref().ok_or_else(|| AppError::Invalid("整机模拟没有在运行".into()))?;
    let tx = h.shared.tx.lock().map_err(|_| AppError::Internal("整机模拟的状态坏了".into()))?.clone();
    match tx {
        Some(t) => t.send(text).map_err(|_| AppError::Invalid("MQTT 还没连上，云端指令没发出去".into())),
        None => Err(AppError::Invalid("MQTT 还没连上，云端指令没发出去".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc as tmpsc;

    type Seen = Arc<Mutex<Vec<(String, String, Vec<u8>)>>>;

    /// 假的 broker：回 CONNACK / SUBACK / PINGRESP，记下每台客户端（按 ClientID）发来的 PUBLISH，
    /// 记下各自订阅的 Topic；`push` 能往某台客户端推一条消息（像云端下发）。`deny` 里的 ClientID 回 CONNACK 5
    struct FakeBroker {
        port: u16,
        seen: Seen,
        subs: Arc<Mutex<HashMap<String, String>>>,
        push: Arc<Mutex<HashMap<String, tmpsc::UnboundedSender<Vec<u8>>>>>,
    }

    impl FakeBroker {
        fn from(&self, id: &str) -> Vec<(String, Vec<u8>)> {
            self.seen.lock().unwrap().iter().filter(|x| x.0 == id).map(|x| (x.1.clone(), x.2.clone())).collect()
        }
        fn send_to(&self, id: &str, topic: &str, text: &str) {
            let g = self.push.lock().unwrap();
            g.get(id).expect("这台没连上").send(mqtt::publish_packet(topic, text.as_bytes(), 0, 0)).unwrap();
        }
    }

    /// 从缓冲区头部切一个原始报文：(第一个字节, 报文体, 总长)
    fn split(buf: &[u8]) -> Option<(u8, Vec<u8>, usize)> {
        let (len, n) = mqtt::decode_len(buf.get(1..)?).ok()??;
        let total = 1 + n + len;
        (buf.len() >= total).then(|| (buf[0], buf[1 + n..total].to_vec(), total))
    }

    fn str_at(b: &[u8]) -> String {
        let n = u16::from_be_bytes([b[0], b[1]]) as usize;
        String::from_utf8_lossy(&b[2..2 + n]).to_string()
    }

    async fn fake_broker(deny: Vec<String>) -> FakeBroker {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let subs = Arc::new(Mutex::new(HashMap::new()));
        let push: Arc<Mutex<HashMap<String, tmpsc::UnboundedSender<Vec<u8>>>>> = Arc::new(Mutex::new(HashMap::new()));
        let deny = Arc::new(deny);
        let (s2, u2, p2) = (seen.clone(), subs.clone(), push.clone());
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let (seen, subs, push, deny) = (s2.clone(), u2.clone(), p2.clone(), deny.clone());
                tokio::spawn(async move {
                    let (mut rd, mut wr) = sock.into_split();
                    let (tx, mut rx) = tmpsc::unbounded_channel::<Vec<u8>>();
                    let mut buf = Vec::new();
                    let mut id = String::new();
                    loop {
                        while let Some((first, body, used)) = split(&buf) {
                            let raw = buf[..used].to_vec();
                            buf.drain(..used);
                            match first >> 4 {
                                1 => {
                                    id = str_at(&body[10..]);
                                    if deny.contains(&id) {
                                        let _ = wr.write_all(&[0x20, 2, 0, 5]).await;
                                        return;
                                    }
                                    push.lock().unwrap().insert(id.clone(), tx.clone());
                                    let _ = wr.write_all(&[0x20, 2, 0, 0]).await;
                                }
                                8 => {
                                    subs.lock().unwrap().insert(id.clone(), str_at(&body[2..]));
                                    let _ = wr.write_all(&[0x90, 3, body[0], body[1], 0]).await;
                                }
                                3 => {
                                    if let Ok(Some((Packet::Publish { topic, payload, .. }, _))) = mqtt::parse(&raw) {
                                        // 像真的 broker 一样转给订阅了这个 Topic 的客户端
                                        let to: Vec<String> = subs.lock().unwrap().iter().filter(|(_, t)| **t == topic).map(|(c, _)| c.clone()).collect();
                                        for c in to {
                                            if let Some(p) = push.lock().unwrap().get(&c) {
                                                let _ = p.send(mqtt::publish_packet(&topic, &payload, 0, 0));
                                            }
                                        }
                                        seen.lock().unwrap().push((id.clone(), topic, payload));
                                    }
                                }
                                12 => {
                                    let _ = wr.write_all(&[0xD0, 0]).await;
                                }
                                14 => return,
                                _ => {}
                            }
                        }
                        let mut tmp = [0u8; 4096];
                        tokio::select! {
                            r = rd.read(&mut tmp) => match r {
                                Ok(0) | Err(_) => return,
                                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                            },
                            m = rx.recv() => if let Some(m) = m { let _ = wr.write_all(&m).await; },
                        }
                    }
                });
            }
        });
        FakeBroker { port, seen, subs, push }
    }

    fn collect() -> (Emit, Arc<Mutex<Vec<String>>>) {
        let logs = Arc::new(Mutex::new(Vec::new()));
        let l2 = logs.clone();
        let emit: Emit = Arc::new(move |e| {
            if let StressEvent::Log { text, .. } = e {
                l2.lock().unwrap().push(text);
            }
        });
        (emit, logs)
    }

    fn json(b: &[u8]) -> serde_json::Value {
        serde_json::from_slice(b).unwrap()
    }

    fn load_cfg(port: u16, count: u32) -> LoadConfig {
        LoadConfig {
            host: "127.0.0.1".into(),
            port,
            username: "admin".into(),
            password: "public".into(),
            count,
            start_mac: "0000000000fe".into(),
            report_interval_ms: 200,
            connect_interval_ms: 20,
            device_info: true,
            heartbeat: true,
            reply_query: true,
            duration_secs: 0,
            sensor: frames::Sensor { rate: 21, ..frames::Sensor::default() },
            server_topic: "/server/4g".into(),
            subscribe_prefix: "/sensor".into(),
        }
    }

    async fn wait_for(mut f: impl FnMut() -> bool) {
        for _ in 0..300 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("等不到");
    }

    #[test]
    fn load_config_is_checked() {
        let c = check_load(load_cfg(1883, 3)).unwrap();
        assert_eq!(c.start_mac, "0000000000FE");
        assert_eq!(c.subscribe_prefix, "/sensor/");
        assert!(check_load(LoadConfig { count: 0, ..load_cfg(1883, 1) }).is_err());
        assert!(check_load(LoadConfig { count: MAX_CLIENTS + 1, ..load_cfg(1883, 1) }).is_err());
        assert!(check_load(LoadConfig { start_mac: "12345".into(), ..load_cfg(1883, 1) }).is_err());
        assert!(check_load(LoadConfig { host: " ".into(), ..load_cfg(1883, 1) }).is_err());
        assert!(check_load(LoadConfig { report_interval_ms: 50, ..load_cfg(1883, 1) }).is_err());
        assert!(check_load(LoadConfig { server_topic: "/server/#".into(), ..load_cfg(1883, 1) }).is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn many_devices_connect_report_and_answer_queries() {
        let broker = fake_broker(vec!["000000000100".into()]).await;
        let cfg = check_load(load_cfg(broker.port, 4)).unwrap();
        let (emit, logs) = collect();
        let (tx, _rx) = watch::channel(false);
        let last = Arc::new(Mutex::new(Stats::default()));
        let l2 = last.clone();
        let task = tokio::spawn(run_load(cfg, tx.clone(), emit, Arc::new(move |s| *l2.lock().unwrap() = s)));

        // 4 台：FE、FF、100（被拒绝）、101
        wait_for(|| broker.from("000000000101").len() >= 3).await;
        assert_eq!(broker.subs.lock().unwrap().get("0000000000FE").map(String::as_str), Some("/sensor/0000000000FE"));
        let fe = broker.from("0000000000FE");
        // 第一条是设备信息（0x25），之后是 0x30 实时帧
        let first = json(&fe[0].1);
        assert_eq!(fe[0].0, "/server/4g");
        assert_eq!(first["Command"], "0x25");
        assert!(first["DataSum"].as_str().unwrap().contains("\"DeviceID\":\"0000000000FE\""));
        let rt = json(&fe[1].1);
        assert_eq!(rt["PkgType"], "Passthrough");
        assert_eq!(rt["IMEI"], "0000000000FE");
        let data = frames::unhex(rt["DataSum"].as_str().unwrap()).unwrap();
        assert_eq!(data.len(), 56);
        assert_eq!(data[1], 21, "用的是面板上的参数");
        assert_eq!(&data[7..13], &[0, 0, 0, 0, 0, 0xFE], "帧里的设备 ID 是各自的 MAC");
        let d101 = frames::unhex(json(&broker.from("000000000101")[1].1)["DataSum"].as_str().unwrap()).unwrap();
        assert_eq!(&d101[7..13], &[0, 0, 0, 0, 1, 1]);
        assert!(broker.from("000000000100").is_empty());

        // 云端查询：回设备信息，Seq 照抄
        broker.send_to("0000000000FF", "/sensor/0000000000FF", r#"{"PkgType":"NonPassthrough","Command":"0x25","Seq":"9","DataSum":""}"#);
        wait_for(|| broker.from("0000000000FF").iter().any(|m| json(&m.1)["Seq"] == "9")).await;

        wait_for(|| last.lock().unwrap().online == 3).await;
        let s = last.lock().unwrap().clone();
        assert!(s.running);
        assert_eq!(s.clients, 4);
        assert!(s.failed >= 1, "被拒绝的那台算连接失败");
        assert!(s.waiting >= 1, "失败的那台在等重连");
        assert!(s.received >= 1);

        let _ = tx.send(true);
        let fin = tokio::time::timeout(Duration::from_secs(5), task).await.expect("停得下来").unwrap();
        assert!(!fin.running);
        assert_eq!(fin.online, 0);
        assert_eq!(fin.connecting + fin.waiting, 0);
        assert_eq!(fin.connected_total, 3);
        assert!(fin.sent >= 6 && fin.sent_bytes > 0 && fin.recv_bytes > 0);
        let logs = logs.lock().unwrap().join("\n");
        assert!(logs.contains("开始并发测试: 客户端数=4 起始MAC=0000000000FE 结束MAC=000000000101"), "{logs}");
        assert!(logs.contains("客户端 3 连接失败 (MAC=000000000100): 没有权限"), "{logs}");
        assert!(logs.contains("并发测试已停止"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn load_test_stops_by_itself_after_its_duration() {
        let broker = fake_broker(vec![]).await;
        let cfg = check_load(LoadConfig { duration_secs: 1, ..load_cfg(broker.port, 2) }).unwrap();
        let (emit, _) = collect();
        let (tx, _rx) = watch::channel(false);
        let t0 = Instant::now();
        let fin = tokio::time::timeout(Duration::from_secs(5), run_load(cfg, tx, emit, Arc::new(|_| {}))).await.expect("到时间自己停");
        assert!(t0.elapsed() >= Duration::from_millis(900));
        assert_eq!(fin.connected_total, 2);
        assert_eq!(fin.online, 0);
    }

    fn dev_cfg(port: u16) -> DeviceConfig {
        DeviceConfig {
            host: "127.0.0.1".into(),
            port,
            username: String::new(),
            password: String::new(),
            mac: "a1b2c3d4e5f6".into(),
            subscribe: String::new(),
            server_topic: "/server/4g".into(),
            report_interval_ms: 200,
            minute_interval_ms: 700,
            auto_realtime: true,
            auto_minute: true,
            sensor: frames::Sensor { merged_alarm: 10, ..frames::Sensor::default() },
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_device_reports_every_kind_of_frame_and_takes_cloud_commands() {
        let broker = fake_broker(vec![]).await;
        let cfg = check_device(dev_cfg(broker.port)).unwrap();
        assert_eq!(cfg.subscribe, "/sensor/A1B2C3D4E5F6");
        let (emit, logs) = collect();
        let shared = Arc::new(DeviceShared { status: Mutex::new(DeviceStatus::default()), emit: emit.clone(), tx: Mutex::new(None), sensor: Mutex::new(None) });
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(run_device(cfg, rx, emit, shared.clone()));
        const ID: &str = "A1B2C3D4E5F6";
        let kinds = |b: &FakeBroker| -> Vec<u8> {
            b.from(ID).iter().filter_map(|m| frames::unhex(json(&m.1)["DataSum"].as_str()?)).filter(|d| d.len() >= 56).map(|d| d[0]).collect()
        };
        // 实时帧（0）、分钟帧（1）、报警帧（2，只一次）
        wait_for(|| {
            let k = kinds(&broker);
            k.contains(&0) && k.contains(&1)
        })
        .await;
        assert_eq!(kinds(&broker).iter().filter(|&&k| k == 2).count(), 1, "合并报警一直是 10 时只发一次报警帧");
        let minute = broker.from(ID).iter().filter_map(|m| frames::unhex(json(&m.1)["DataSum"].as_str()?)).find(|d| d.len() == 1108).unwrap();
        assert_eq!(&minute[7..13], &[0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6]);
        assert!(shared.status.lock().unwrap().phase == "online");

        // 面板改了值：报警先回到 0 再变成 14，会再发一次报警帧（固件「回 0 才解锁」）
        *shared.sensor.lock().unwrap() = Some(frames::Sensor { merged_alarm: 0, ..frames::Sensor::default() });
        tokio::time::sleep(Duration::from_millis(400)).await;
        *shared.sensor.lock().unwrap() = Some(frames::Sensor { merged_alarm: 14, ..frames::Sensor::default() });
        wait_for(|| kinds(&broker).iter().filter(|&&k| k == 2).count() == 2).await;

        // 参数下发：FC 16 09 → breath_th = 9，之后的实时帧 reserved[3] 跟着变
        broker.send_to(ID, "/sensor/A1B2C3D4E5F6", r#"{"PkgType":"Passthrough","Command":"0x30","Seq":"1","DataSum":"FC1609"}"#);
        wait_for(|| shared.status.lock().unwrap().params.iter().any(|p| p.id == 0x16 && p.value == 9)).await;
        wait_for(|| broker.from(ID).iter().filter_map(|m| frames::unhex(json(&m.1)["DataSum"].as_str()?)).any(|d| d.len() == 56 && d[49] == 9)).await;

        // 「模拟云端」：经设备自己的连接发到它订阅的 Topic，设备收到查询再回设备信息
        let sender = shared.tx.lock().unwrap().clone().unwrap();
        sender.send(r#"{"PkgType":"NonPassthrough","Command":"0x25","Seq":"5","DataSum":""}"#.into()).unwrap();
        wait_for(|| broker.from(ID).iter().any(|m| m.0 == "/server/4g" && json(&m.1)["Seq"] == "5")).await;
        assert!(broker.from(ID).iter().any(|m| m.0 == "/sensor/A1B2C3D4E5F6"));

        let _ = tx.send(true);
        tokio::time::timeout(Duration::from_secs(5), task).await.expect("停得下来").unwrap();
        let st = shared.status.lock().unwrap().clone();
        assert!(!st.running);
        assert_eq!(st.phase, "stopped");
        assert!(st.frames >= 3);
        let logs = logs.lock().unwrap().join("\n");
        assert!(logs.contains("参数下发 0xFC 16 09 → 呼吸门限 breath_th = 9"), "{logs}");
        assert!(logs.contains("回复云端查询(0x25) seq=5"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_device_that_cannot_connect_says_why_and_keeps_waiting() {
        // 拿一个没人听的端口
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let (emit, logs) = collect();
        let shared = Arc::new(DeviceShared { status: Mutex::new(DeviceStatus::default()), emit: emit.clone(), tx: Mutex::new(None), sensor: Mutex::new(None) });
        let (tx, rx) = watch::channel(false);
        let task = tokio::spawn(run_device(check_device(dev_cfg(port)).unwrap(), rx, emit, shared.clone()));
        wait_for(|| shared.status.lock().unwrap().phase == "waiting").await;
        assert!(shared.status.lock().unwrap().error.as_deref().unwrap_or("").contains("连不上"));
        let _ = tx.send(true);
        tokio::time::timeout(Duration::from_secs(3), task).await.expect("等重连时也停得下来").unwrap();
        assert!(logs.lock().unwrap().iter().any(|l| l.contains("10s 后自动重连")));
    }
}
