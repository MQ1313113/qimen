//! 串口日志（挂机抓日志）：从 UartLogger v2.0.0（用户之前做的 Go / Windows 工具）搬过来。
//! 原工具的三件事照搬：实时落盘（每 2 秒刷盘）、断线自动重连、按大小 / 时间分割；
//! 外加关键字告警、事件记录、标记、HEX / 文本、GBK / UTF-8、发送数据。
//!
//! Qimen 的 WebView 没有 Web Serial，所以串口读写、写文件、定时都在后端这个模块里；
//! 界面（`src/features/uartlog/`）只管设置、显示和事件列表，设置存在本机（localStorage）。
//!
//! 业务逻辑是 [`UartManager`] 的普通方法，`#[tauri::command]` 只是薄封装（集成测试直接调方法）。
//! 显示和保存分开：屏幕只留最近一段（[`DISPLAY_MAX_BYTES`]），日志文件始终完整。
//! 没搬的：Windows 专属的「挂机环境检查 / 一键优化电源 / 开机自动启动」和命令行版（Qimen 本身是图形程序）。

pub mod files;
pub mod logger;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use serialport::{DataBits, FlowControl, Parity, SerialPort, StopBits};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::error::{AppError, AppResult};
use logger::Logger;

/// 往界面推东西的事件名
pub const PUSH_EVENT: &str = "uartlog://push";
/// 屏幕显示区在内存里最多留多少字节（原工具默认 50 万字符；文件不受影响）
const DISPLAY_MAX_BYTES: usize = 800_000;
/// 事件列表留多少条（事件文件里是完整的）
const EVENT_RING: usize = 2000;

// ======================================================================
// 设置
// ======================================================================

fn d_baud() -> u32 {
    115200
}
fn d_bits() -> u8 {
    8
}
fn d_parity() -> String {
    "N".into()
}
fn d_stop() -> String {
    "1".into()
}
fn d_true() -> bool {
    true
}
fn d_encoding() -> String {
    "gbk".into()
}

/// 界面传过来的设置（字段名和 localStorage 里的一样）
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UartOptions {
    #[serde(default)]
    pub port: String,
    #[serde(default = "d_baud")]
    pub baud: u32,
    #[serde(default = "d_bits")]
    pub data_bits: u8,
    /// N（无）/ E（偶）/ O（奇）
    #[serde(default = "d_parity")]
    pub parity: String,
    /// 1 / 2
    #[serde(default = "d_stop")]
    pub stop_bits: String,
    #[serde(default = "d_true")]
    pub dtr: bool,
    #[serde(default = "d_true")]
    pub rts: bool,
    /// 留空 = 文稿 / Qimen串口日志；相对路径也放在文稿下面
    #[serde(default)]
    pub log_dir: String,
    /// 单个文件最大 MB，0 = 不按大小分割
    #[serde(default)]
    pub split_mb: u64,
    /// 每 N 小时分割，0 = 不按时间分割
    #[serde(default)]
    pub split_hours: u32,
    /// 最多保留几个文件，0 = 全部保留
    #[serde(default)]
    pub keep_files: u32,
    #[serde(default = "d_true")]
    pub timestamp: bool,
    #[serde(default)]
    pub hex: bool,
    #[serde(default)]
    pub save_raw: bool,
    /// gbk / utf8（只影响屏幕显示和关键字匹配；文件始终按设备原样保存）
    #[serde(default = "d_encoding")]
    pub encoding: String,
    /// 多个用 | 分隔，不分大小写
    #[serde(default)]
    pub keywords: String,
    #[serde(default = "d_true")]
    pub log_tx: bool,
    #[serde(default = "d_true")]
    pub beep: bool,
}

impl Default for UartOptions {
    fn default() -> Self {
        UartOptions {
            port: String::new(),
            baud: d_baud(),
            data_bits: d_bits(),
            parity: d_parity(),
            stop_bits: d_stop(),
            dtr: true,
            rts: true,
            log_dir: String::new(),
            split_mb: 0,
            split_hours: 0,
            keep_files: 0,
            timestamp: true,
            hex: false,
            save_raw: false,
            encoding: d_encoding(),
            keywords: String::new(),
            log_tx: true,
            beep: true,
        }
    }
}

/// 校验过、整理过的设置
#[derive(Debug, Clone)]
pub struct UartConfig {
    pub port: String,
    pub baud: u32,
    pub data_bits: u8,
    pub parity: Parity,
    pub parity_code: &'static str,
    pub stop_bits: StopBits,
    pub stop_code: &'static str,
    pub dtr: bool,
    pub rts: bool,
    pub log_dir: String,
    pub split_mb: u64,
    pub split_hours: u32,
    pub keep_files: u32,
    pub timestamp: bool,
    pub hex: bool,
    pub save_raw: bool,
    pub encoding: String,
    pub keywords: String,
    pub log_tx: bool,
    pub beep: bool,
}

impl Default for UartConfig {
    fn default() -> Self {
        UartConfig {
            port: String::new(),
            baud: 115200,
            data_bits: 8,
            parity: Parity::None,
            parity_code: "N",
            stop_bits: StopBits::One,
            stop_code: "1",
            dtr: true,
            rts: true,
            log_dir: String::new(),
            split_mb: 0,
            split_hours: 0,
            keep_files: 0,
            timestamp: true,
            hex: false,
            save_raw: false,
            encoding: "gbk".into(),
            keywords: String::new(),
            log_tx: true,
            beep: true,
        }
    }
}

impl UartConfig {
    /// 和原工具一样：波特率-数据位 校验位 停止位，如 115200-8N1
    pub fn frame_string(&self) -> String {
        format!("{}-{}{}{}", self.baud, self.data_bits, self.parity_code, self.stop_code)
    }

    pub fn keyword_list(&self) -> Vec<String> {
        self.keywords.split('|').map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect()
    }
}

pub fn parse_options(o: &UartOptions) -> Result<UartConfig, String> {
    let mut port = o.port.trim().to_string();
    if port.is_empty() {
        return Err("还没有选串口（也可以直接填串口名，如 COM5）".into());
    }
    if port.to_uppercase().starts_with("COM") {
        port = port.to_uppercase();
    }
    if o.baud == 0 {
        return Err("波特率要大于 0".into());
    }
    if !(5..=8).contains(&o.data_bits) {
        return Err(format!("数据位只能是 5～8（现在是 {}）", o.data_bits));
    }
    let (parity, parity_code) = match o.parity.trim().to_uppercase().as_str() {
        "N" | "" => (Parity::None, "N"),
        "E" => (Parity::Even, "E"),
        "O" => (Parity::Odd, "O"),
        other => return Err(format!("校验位只支持 N（无）/ E（偶）/ O（奇），现在是 {other}")),
    };
    let (stop_bits, stop_code) = match o.stop_bits.trim() {
        "1" | "" => (StopBits::One, "1"),
        "2" => (StopBits::Two, "2"),
        other => return Err(format!("停止位只支持 1 / 2（现在是 {other}）")),
    };
    let enc = o.encoding.to_lowercase().replace('-', "");
    let encoding = match enc.as_str() {
        "gbk" | "gb2312" | "gb18030" | "ansi" | "" => "gbk",
        "utf8" => "utf8",
        other => return Err(format!("编码只支持 GBK 或 UTF-8（现在是 {other}）")),
    };
    if o.split_mb > 100_000 || o.split_hours > 24 * 365 || o.keep_files > 100_000 {
        return Err("分割 / 保留的数字太大了".into());
    }
    Ok(UartConfig {
        port,
        baud: o.baud,
        data_bits: o.data_bits,
        parity,
        parity_code,
        stop_bits,
        stop_code,
        dtr: o.dtr,
        rts: o.rts,
        log_dir: o.log_dir.trim().to_string(),
        split_mb: o.split_mb,
        split_hours: o.split_hours,
        keep_files: o.keep_files,
        timestamp: o.timestamp,
        hex: o.hex,
        save_raw: o.save_raw,
        encoding: encoding.into(),
        keywords: o.keywords.clone(),
        log_tx: o.log_tx,
        beep: o.beep,
    })
}

// ======================================================================
// 状态 / 快照 / 推给界面的东西
// ======================================================================

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UartStatus {
    pub running: bool,
    pub connected: bool,
    /// 没连上时在等什么（"正在打开串口" / "串口被占用…" / "设备已断开，正在自动重连"）
    pub wait_reason: String,
    pub rx: u64,
    pub tx: u64,
    pub hits: u64,
    pub disconnects: u64,
    pub seconds: u64,
    pub file: String,
    pub size: u64,
    pub parts: u32,
    pub total_write: u64,
    pub events_file: String,
    pub has_events: bool,
    pub log_dir: String,
    pub disk_free: Option<u64>,
    pub port: String,
    pub frame: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UartNotice {
    /// hit（关键字命中）/ alert（断开、警告）/ error / ok / info
    pub level: String,
    pub text: String,
    pub beep: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UartSnapshot {
    pub status: UartStatus,
    pub display: String,
    pub events: Vec<UartNotice>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Push {
    Data { text: String },
    Notice { level: String, text: String, beep: bool },
}

struct Live {
    running: bool,
    connected: bool,
    wait_reason: String,
    rx: u64,
    tx: u64,
    disconnects: u64,
    started: Instant,
    stopped_secs: Option<u64>,
    disk_free: Option<u64>,
}

impl Live {
    fn elapsed_secs(&self) -> u64 {
        if self.running {
            self.started.elapsed().as_secs()
        } else {
            self.stopped_secs.unwrap_or_else(|| self.started.elapsed().as_secs())
        }
    }
}

/// 采集线程和命令层共用的一份
struct Shared {
    app: Option<AppHandle>,
    live: Mutex<Live>,
    display: Mutex<String>,
    events: Mutex<Vec<UartNotice>>,
    port: Mutex<Option<Box<dyn SerialPort>>>,
    stop: AtomicBool,
}

impl Shared {
    fn new(app: Option<AppHandle>) -> Self {
        Shared {
            app,
            live: Mutex::new(Live {
                running: true,
                connected: false,
                wait_reason: "正在打开串口".into(),
                rx: 0,
                tx: 0,
                disconnects: 0,
                started: Instant::now(),
                stopped_secs: None,
                disk_free: None,
            }),
            display: Mutex::new(String::new()),
            events: Mutex::new(Vec::new()),
            port: Mutex::new(None),
            stop: AtomicBool::new(false),
        }
    }

    fn with_live(&self, f: impl FnOnce(&mut Live)) {
        f(&mut self.live.lock().unwrap());
    }

    fn is_running(&self) -> bool {
        self.live.lock().unwrap().running
    }

    fn emit(&self, p: Push) {
        if let Some(app) = &self.app {
            let _ = app.emit(PUSH_EVENT, p);
        }
    }

    /// 往数据区加一段文字（只留最近 DISPLAY_MAX_BYTES）
    fn push_display(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        {
            let mut d = self.display.lock().unwrap();
            d.push_str(text);
            if d.len() > DISPLAY_MAX_BYTES {
                let mut cut = d.len() - DISPLAY_MAX_BYTES;
                while cut < d.len() && !d.is_char_boundary(cut) {
                    cut += 1;
                }
                d.drain(..cut);
            }
        }
        self.emit(Push::Data { text: text.to_string() });
    }

    /// 往事件列表加一条（最多 EVENT_RING 条）
    fn push_notice(&self, level: &str, text: &str, beep: bool) {
        {
            let mut e = self.events.lock().unwrap();
            e.push(UartNotice { level: level.to_string(), text: text.to_string(), beep });
            if e.len() > EVENT_RING {
                let cut = e.len() - EVENT_RING;
                e.drain(..cut);
            }
        }
        self.emit(Push::Notice { level: level.to_string(), text: text.to_string(), beep });
    }
}

/// 日志模块往外送东西时用：数据区 / 工具提示走 display，事件走 events
struct SharedSink(Arc<Shared>);

impl logger::Sink for SharedSink {
    fn text(&self, s: &str) {
        self.0.push_display(s);
    }
    fn msg(&self, text: &str, _level: &'static str) {
        self.0.push_display(&format!("{text}\n"));
    }
    fn event(&self, line: &str, level: &'static str, beep: bool) {
        self.0.push_notice(level, line, beep);
    }
}

// ======================================================================
// 采集
// ======================================================================

struct UartRun {
    shared: Arc<Shared>,
    logger: Arc<Mutex<Logger>>,
    cfg: UartConfig,
    handle: Option<JoinHandle<()>>,
}

impl UartRun {
    fn status(&self) -> UartStatus {
        let (stats, has_events, events_file, log_dir, files) = {
            let lg = self.logger.lock().unwrap();
            (lg.stats(), lg.has_events(), lg.events_file().display().to_string(), lg.dir().display().to_string(), lg.files())
        };
        let live = self.shared.live.lock().unwrap();
        UartStatus {
            running: live.running,
            connected: live.connected,
            wait_reason: live.wait_reason.clone(),
            rx: live.rx,
            tx: live.tx,
            hits: stats.hits,
            disconnects: live.disconnects,
            seconds: live.elapsed_secs(),
            file: stats.file,
            size: stats.size,
            parts: stats.parts,
            total_write: stats.total,
            events_file,
            has_events,
            log_dir,
            disk_free: live.disk_free,
            port: self.cfg.port.clone(),
            frame: self.cfg.frame_string(),
            files,
        }
    }

    fn snapshot(&self) -> UartSnapshot {
        UartSnapshot {
            status: self.status(),
            display: self.shared.display.lock().unwrap().clone(),
            events: self.shared.events.lock().unwrap().clone(),
        }
    }
}

pub struct UartManager {
    inner: Mutex<Option<UartRun>>,
    /// 上一次采集的最终状态（停了之后界面还能看）
    last: Mutex<Option<UartSnapshot>>,
}

impl Default for UartManager {
    fn default() -> Self {
        Self::new()
    }
}

impl UartManager {
    pub fn new() -> Self {
        UartManager { inner: Mutex::new(None), last: Mutex::new(None) }
    }

    pub fn start(&self, app: &AppHandle, options: UartOptions) -> AppResult<UartStatus> {
        self.start_with(Some(app.clone()), options)
    }

    fn start_with(&self, app: Option<AppHandle>, options: UartOptions) -> AppResult<UartStatus> {
        let mut cfg = parse_options(&options).map_err(AppError::Invalid)?;
        cfg.log_dir = resolve_dir(app.as_ref(), &cfg.log_dir).display().to_string();
        let mut inner = self.inner.lock().unwrap();
        if let Some(run) = inner.as_mut() {
            if run.shared.is_running() {
                return Err(AppError::Invalid("串口日志正在采集中，先停止再重新开始".into()));
            }
            if let Some(h) = run.handle.take() {
                let _ = h.join();
            }
            *inner = None;
        }
        let shared = Arc::new(Shared::new(app));
        let sink: Arc<dyn logger::Sink> = Arc::new(SharedSink(shared.clone()));
        let log = Logger::open(cfg.clone(), sink).map_err(AppError::Invalid)?;
        let log = Arc::new(Mutex::new(log));
        *self.last.lock().unwrap() = None;
        let sh = shared.clone();
        let lg = log.clone();
        let c = cfg.clone();
        let handle = std::thread::Builder::new()
            .name("qimen-uart-log".into())
            .spawn(move || run_capture(sh, lg, c))
            .map_err(|e| AppError::Internal(format!("起不了串口日志线程：{e}")))?;
        let run = UartRun { shared, logger: log, cfg, handle: Some(handle) };
        let st = run.status();
        *inner = Some(run);
        Ok(st)
    }

    /// 停止并等采集线程收尾（写完「停止记录」、刷盘、关文件）
    pub fn stop(&self) -> UartStatus {
        let run = self.inner.lock().unwrap().take();
        if let Some(mut run) = run {
            run.shared.stop.store(true, Ordering::SeqCst);
            if let Some(h) = run.handle.take() {
                let _ = h.join();
            }
            let snap = run.snapshot();
            let st = snap.status.clone();
            *self.last.lock().unwrap() = Some(snap);
            return st;
        }
        self.last.lock().unwrap().as_ref().map(|s| s.status.clone()).unwrap_or_default()
    }

    pub fn status(&self) -> UartStatus {
        let g = self.inner.lock().unwrap();
        if let Some(run) = g.as_ref() {
            return run.status();
        }
        drop(g);
        self.last.lock().unwrap().as_ref().map(|s| s.status.clone()).unwrap_or_default()
    }

    pub fn snapshot(&self) -> UartSnapshot {
        let g = self.inner.lock().unwrap();
        if let Some(run) = g.as_ref() {
            return run.snapshot();
        }
        drop(g);
        self.last.lock().unwrap().clone().unwrap_or_default()
    }

    fn run_of(&self) -> Option<(Arc<Shared>, Arc<Mutex<Logger>>, UartConfig)> {
        let g = self.inner.lock().unwrap();
        let run = g.as_ref()?;
        if !run.shared.is_running() {
            return None;
        }
        Some((run.shared.clone(), run.logger.clone(), run.cfg.clone()))
    }

    pub fn send(&self, text: &str, hex: bool, eol: &str, escape: bool) -> AppResult<()> {
        let (shared, log, cfg) = self.run_of().ok_or_else(|| AppError::Invalid("请先开始采集，再发送数据".into()))?;
        let gbk = cfg.encoding == "gbk";
        let enc = |s: &str| if gbk { encoding_rs::GB18030.encode(s).0.into_owned() } else { s.as_bytes().to_vec() };
        let (data, show) = files::build_send(text, hex, eol, escape, enc).map_err(AppError::Invalid)?;
        if data.is_empty() {
            return Ok(());
        }
        {
            let mut p = shared.port.lock().unwrap();
            let port = p.as_mut().ok_or_else(|| AppError::Invalid("串口当前还没连上（正在自动重连）".into()))?;
            port.write_all(&data).map_err(|e| AppError::Invalid(format!("发送失败：{e}")))?;
        }
        shared.with_live(|l| l.tx += data.len() as u64);
        log.lock().unwrap().tx(&show, &data);
        Ok(())
    }

    pub fn mark(&self, text: &str) -> AppResult<()> {
        let (_, log, _) = self.run_of().ok_or_else(|| AppError::Invalid("请先开始采集，再插入标记".into()))?;
        let t = text.trim();
        let t = if t.is_empty() { "手动标记" } else { t };
        log.lock().unwrap().event(&format!("标记: {t}"), false);
        Ok(())
    }

    pub fn new_file(&self) -> AppResult<()> {
        let (_, log, _) = self.run_of().ok_or_else(|| AppError::Invalid("请先开始采集，再新建文件".into()))?;
        log.lock().unwrap().rotate_now();
        Ok(())
    }
}

// ======================================================================
// Tauri 命令（薄封装）
// ======================================================================

#[tauri::command]
pub fn uartlog_start(app: AppHandle, mgr: State<'_, UartManager>, options: UartOptions) -> AppResult<UartStatus> {
    mgr.start(&app, options)
}

#[tauri::command]
pub fn uartlog_stop(mgr: State<'_, UartManager>) -> AppResult<UartStatus> {
    Ok(mgr.stop())
}

#[tauri::command]
pub fn uartlog_status(mgr: State<'_, UartManager>) -> UartStatus {
    mgr.status()
}

#[tauri::command]
pub fn uartlog_snapshot(mgr: State<'_, UartManager>) -> UartSnapshot {
    mgr.snapshot()
}

/// 发一条数据；hex / eol / escape 和原工具发送区一样
#[tauri::command]
pub fn uartlog_send(mgr: State<'_, UartManager>, text: String, hex: bool, eol: String, escape: bool) -> AppResult<()> {
    mgr.send(&text, hex, &eol, escape)
}

/// 插标记：日志里一行醒目分隔 + 写进事件文件
#[tauri::command]
pub fn uartlog_mark(mgr: State<'_, UartManager>, text: String) -> AppResult<()> {
    mgr.mark(&text)
}

#[tauri::command]
pub fn uartlog_new_file(mgr: State<'_, UartManager>) -> AppResult<()> {
    mgr.new_file()
}

// ======================================================================
// 采集线程
// ======================================================================

fn resolve_dir(app: Option<&AppHandle>, given: &str) -> PathBuf {
    let g = given.trim();
    if !g.is_empty() {
        let p = PathBuf::from(g);
        if p.is_absolute() {
            return p;
        }
        // 相对路径放在「文稿」下面（原工具是相对程序所在目录）
        if let Some(a) = app
            && let Ok(d) = a.path().document_dir()
        {
            return d.join(p);
        }
        if let Ok(d) = std::env::current_dir() {
            return d.join(p);
        }
        return p;
    }
    if let Some(a) = app
        && let Ok(d) = a.path().document_dir()
    {
        return d.join("Qimen串口日志");
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).join("Qimen串口日志")
}

fn run_capture(shared: Arc<Shared>, log: Arc<Mutex<Logger>>, cfg: UartConfig) {
    let _awake = KeepAwake::start();
    shared.push_display("==================================================================\n");
    shared.push_display(&format!("开始采集 {} {}，日志文件：{}\n", cfg.port, cfg.frame_string(), log.lock().unwrap().current_file()));
    if cfg.hex && !cfg.keyword_list().is_empty() {
        shared.push_display("[提示] HEX 模式下不做关键字匹配\n");
    }
    log.lock().unwrap().start();

    let mut opened: u32 = 0;
    let mut last_tick = Instant::now();
    let mut last_wall = SystemTime::now();
    let mut last_err = String::new();
    while !shared.stop.load(Ordering::SeqCst) {
        match open_port(&cfg) {
            Ok(port) => {
                last_err.clear();
                *shared.port.lock().unwrap() = Some(port);
                shared.with_live(|l| {
                    l.connected = true;
                    l.wait_reason.clear();
                });
                opened += 1;
                let msg = if opened == 1 {
                    format!("串口 {} 已打开 ({})，开始接收", cfg.port, cfg.frame_string())
                } else {
                    format!("串口 {} 已重新连接（第 {} 次重连）", cfg.port, opened - 1)
                };
                log.lock().unwrap().event(&msg, false);

                // 拔出检测（部分 USB 转串口驱动拔出后读不报错，只是一直没数据）：打开时它在系统里才启用。
                // macOS 上程序还开着串口时拔掉，/dev 下的文件会一直留到关掉串口为止，光看文件在不在发现不了——
                // 所以同时看系统的串口列表（IOKit）里还有没有它
                let in_list = port_listed(&cfg.port) == Some(true);
                let listed = in_list || port_present(&cfg.port) == Some(true);
                let mut last_presence = Instant::now();
                let mut buf = vec![0u8; 64 * 1024];
                let reason: String = 'read: loop {
                    if shared.stop.load(Ordering::SeqCst) {
                        break 'read String::new();
                    }
                    let r = {
                        let mut g = shared.port.lock().unwrap();
                        match g.as_mut() {
                            Some(p) => p.read(&mut buf),
                            None => break 'read String::new(),
                        }
                    };
                    match r {
                        Ok(n) if n > 0 => {
                            shared.with_live(|l| l.rx += n as u64);
                            log.lock().unwrap().handle_rx(&buf[..n]);
                        }
                        // 等到了「可读」却读出 0 个字节 = 对端没了（没数据时库报的是超时，不是 0）
                        Ok(_) => break 'read "设备断开了（串口被拔出或模组重启）".into(),
                        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                        Err(e) => {
                            if shared.stop.load(Ordering::SeqCst) {
                                break 'read String::new();
                            }
                            break 'read explain_read_err(&e);
                        }
                    }
                    tick(&shared, &log, &mut last_tick, &mut last_wall);
                    if listed && last_presence.elapsed() >= Duration::from_secs(2) {
                        last_presence = Instant::now();
                        if port_present(&cfg.port) == Some(false) || (in_list && port_listed(&cfg.port) == Some(false)) {
                            break 'read "设备已从系统中移除".into();
                        }
                    }
                };
                // 关掉串口：断了或要停了
                shared.port.lock().unwrap().take();
                shared.with_live(|l| l.connected = false);
                if shared.stop.load(Ordering::SeqCst) {
                    break;
                }
                shared.with_live(|l| {
                    l.disconnects += 1;
                    l.wait_reason = "设备已断开，正在自动重连".into();
                });
                let why = if reason.is_empty() { "连接已断开".to_string() } else { reason };
                log.lock().unwrap().event(&format!("串口 {} 断开：{why} —— 自动重连中", cfg.port), true);
                idle_wait(&shared, &log, Duration::from_millis(500), &mut last_tick, &mut last_wall);
            }
            Err(reason) => {
                shared.with_live(|l| {
                    l.connected = false;
                    l.wait_reason = reason.clone();
                });
                if reason != last_err {
                    last_err = reason.clone();
                    shared.push_display(&format!("[等待] 打不开 {}：{reason} —— 每秒自动重试，设备就绪后会自动开始记录\n", cfg.port));
                }
                idle_wait(&shared, &log, Duration::from_secs(1), &mut last_tick, &mut last_wall);
            }
        }
    }

    shared.port.lock().unwrap().take();
    let (stats, secs) = {
        let mut lg = log.lock().unwrap();
        lg.close();
        let stats = lg.stats();
        let secs = {
            let mut live = shared.live.lock().unwrap();
            let s = live.elapsed_secs();
            live.running = false;
            live.connected = false;
            live.stopped_secs = Some(s);
            s
        };
        (stats, secs)
    };
    let disconnects = shared.live.lock().unwrap().disconnects;
    let rx = shared.live.lock().unwrap().rx;
    shared.push_display(&format!(
        "采集已停止。运行 {}，接收 {}，日志文件 {} 个，关键字命中 {} 次，断开 {} 次。日志目录：{}\n",
        logger::human_duration(Duration::from_secs(secs)),
        logger::human_bytes(rx),
        stats.parts,
        stats.hits,
        disconnects,
        cfg.log_dir
    ));
}

fn tick(shared: &Shared, log: &Arc<Mutex<Logger>>, last_tick: &mut Instant, last_wall: &mut SystemTime) {
    if last_tick.elapsed() < Duration::from_secs(1) {
        return;
    }
    *last_tick = Instant::now();
    let now = SystemTime::now();
    let mut gap = None;
    if let Ok(d) = now.duration_since(*last_wall)
        && d > Duration::from_secs(20)
    {
        gap = Some(d);
    }
    *last_wall = now;
    let (sync, check_disk, dir) = {
        let mut lg = log.lock().unwrap();
        if let Some(d) = gap {
            let msg = format!("注意：程序约 {} 没有运行（电脑睡眠/休眠/待机或被系统挂起），这段时间的串口数据可能缺失", logger::human_duration(d));
            lg.event(&msg, true);
        }
        let (sync, check_disk) = lg.periodic();
        (sync, check_disk, if check_disk { Some(lg.dir().to_path_buf()) } else { None })
    };
    // Sync 放在锁外，别卡住串口读取（文件可能刚好被分割关掉，失败不管）
    for f in sync {
        let _ = f.sync_data();
    }
    if let (true, Some(d)) = (check_disk, dir)
        && let Some(free) = disk_free(&d)
    {
        shared.with_live(|l| l.disk_free = Some(free));
        log.lock().unwrap().disk_checked(free);
    }
}

fn idle_wait(shared: &Shared, log: &Arc<Mutex<Logger>>, total: Duration, last_tick: &mut Instant, last_wall: &mut SystemTime) {
    let end = Instant::now() + total;
    while !shared.stop.load(Ordering::SeqCst) && Instant::now() < end {
        let left = end.saturating_duration_since(Instant::now());
        std::thread::sleep(Duration::from_millis(50).min(left));
        tick(shared, log, last_tick, last_wall);
    }
}

fn open_port(cfg: &UartConfig) -> Result<Box<dyn SerialPort>, String> {
    let b = serialport::new(&cfg.port, cfg.baud)
        .data_bits(match cfg.data_bits {
            5 => DataBits::Five,
            6 => DataBits::Six,
            7 => DataBits::Seven,
            _ => DataBits::Eight,
        })
        .parity(cfg.parity)
        .stop_bits(cfg.stop_bits)
        .flow_control(FlowControl::None)
        .timeout(Duration::from_millis(80))
        .dtr_on_open(cfg.dtr);
    let mut port = match b.clone().open() {
        Ok(p) => p,
        // 伪终端（socat 之类建出来的虚拟串口）在 macOS 上设不了波特率，报 ENOTTY：不设波特率再开一次。
        // 真的串口不会报这个
        Err(e) if cfg!(unix) && e.to_string().to_lowercase().contains("typewriter") => b.baud_rate(0).open().map_err(|e| explain_open_err(&e))?,
        Err(e) => return Err(explain_open_err(&e)),
    };
    // RTS 在打开之后设（库的 builder 没有 RTS 选项）；部分虚拟串口不支持控制线，设不上不管
    let _ = port.write_request_to_send(cfg.rts);
    let _ = port.write_data_terminal_ready(cfg.dtr);
    Ok(port)
}

fn explain_open_err(e: &serialport::Error) -> String {
    let desc = e.to_string();
    let low = desc.to_lowercase();
    match e.kind() {
        serialport::ErrorKind::NoDevice => {
            if low.contains("busy") || low.contains("lock") || low.contains("access") || low.contains("denied") || low.contains("占用") {
                "串口被占用（其他软件正在使用它，请先关掉）".into()
            } else {
                "串口不存在或打不开（设备未插入、已断开、正在重启枚举，或者正被其他软件占用）".into()
            }
        }
        serialport::ErrorKind::InvalidInput => format!("串口参数设置失败（这个串口可能不支持这个波特率 / 数据格式）：{desc}"),
        serialport::ErrorKind::Io(std::io::ErrorKind::PermissionDenied) => "串口被占用或没有权限打开".into(),
        serialport::ErrorKind::Io(std::io::ErrorKind::NotFound) => "串口不存在（设备未插入、已断开或正在重启枚举）".into(),
        _ => format!("打不开串口：{desc}"),
    }
}

fn explain_read_err(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => "没有权限读这个串口".into(),
        std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::UnexpectedEof => "设备断开了（串口被拔出或模组重启）".into(),
        _ => format!("读串口出错：{e}"),
    }
}

/// 串口在不在系统的串口列表里（macOS 是 IOKit 注册表，Windows 是注册表，Linux 是 /sys）。
/// 伪终端这类不在列表里的口是 Some(false)，所以只有「打开时在列表里」的才拿它判断拔出。None = 列不出来
fn port_listed(path: &str) -> Option<bool> {
    let ports = serialport::available_ports().ok()?;
    #[cfg(windows)]
    let hit = ports.iter().any(|p| p.port_name.eq_ignore_ascii_case(path));
    #[cfg(not(windows))]
    let hit = {
        // macOS 上 cu.xxx 和 tty.xxx 是同一个设备，列表里两个都有；按名字后半截比
        let tail = |p: &str| p.rsplit('/').next().unwrap_or(p).trim_start_matches("cu.").trim_start_matches("tty.").to_string();
        let me = tail(path);
        ports.iter().any(|p| p.port_name == path || tail(&p.port_name) == me)
    };
    Some(hit)
}

/// 串口名还在不在系统里（None = 查不出来，不启用拔出检测）
fn port_present(path: &str) -> Option<bool> {
    #[cfg(unix)]
    {
        Some(Path::new(path).exists())
    }
    #[cfg(windows)]
    {
        serialport::available_ports().ok().map(|ps| ps.iter().any(|p| p.port_name.eq_ignore_ascii_case(path)))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// 磁盘剩余空间（字节）
fn disk_free(dir: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(dir.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
        if rc == 0 {
            Some(st.f_bavail as u64 * st.f_frsize as u64)
        } else {
            None
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let w: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        let mut avail: u64 = 0;
        let ok = unsafe { windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, std::ptr::null_mut(), std::ptr::null_mut()) };
        if ok != 0 {
            Some(avail)
        } else {
            None
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = dir;
        None
    }
}

/// 采集期间阻止电脑自动睡眠（原工具「挂机保护」里那一条）：macOS 用 caffeinate，Windows 用 SetThreadExecutionState。
/// 保持屏幕常亮 / 开机自动启动 / 电源设置优化是原工具（Windows 独立程序）自己的功能，没搬。
struct KeepAwake {
    #[cfg(target_os = "macos")]
    child: Option<std::process::Child>,
}

impl KeepAwake {
    fn start() -> Self {
        #[cfg(target_os = "macos")]
        {
            use std::process::{Command, Stdio};
            let child = Command::new("caffeinate").args(["-i", "-s"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().ok();
            KeepAwake { child }
        }
        #[cfg(windows)]
        {
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
            }
            KeepAwake {}
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            KeepAwake {}
        }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            if let Some(mut c) = self.child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        #[cfg(windows)]
        {
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS);
            }
        }
    }
}

#[cfg(windows)]
const ES_CONTINUOUS: u32 = 0x8000_0000;
#[cfg(windows)]
const ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;

#[cfg(windows)]
unsafe extern "system" {
    fn SetThreadExecutionState(flags: u32) -> u32;
}

// ======================================================================
// 测试
// ======================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_until(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + timeout;
        loop {
            if f() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn options_are_validated() {
        assert!(parse_options(&UartOptions::default()).unwrap_err().contains("串口"));
        let ok = UartOptions { port: " com5 ".into(), parity: "e".into(), stop_bits: "2".into(), encoding: "utf-8".into(), ..Default::default() };
        let c = parse_options(&ok).unwrap();
        assert_eq!(c.port, "COM5");
        assert_eq!(c.frame_string(), "115200-8E2");
        assert_eq!(c.encoding, "utf8");
        let bad = |o: UartOptions| parse_options(&o).unwrap_err();
        assert!(bad(UartOptions { port: "/dev/x".into(), baud: 0, ..Default::default() }).contains("波特率"));
        assert!(bad(UartOptions { port: "/dev/x".into(), data_bits: 9, ..Default::default() }).contains("数据位"));
        assert!(bad(UartOptions { port: "/dev/x".into(), parity: "M".into(), ..Default::default() }).contains("校验位"));
        assert!(bad(UartOptions { port: "/dev/x".into(), stop_bits: "1.5".into(), ..Default::default() }).contains("停止位"));
        assert!(bad(UartOptions { port: "/dev/x".into(), encoding: "latin1".into(), ..Default::default() }).contains("编码"));
        let k = parse_options(&UartOptions { port: "/dev/x".into(), keywords: " ERROR | assert||".into(), ..Default::default() }).unwrap();
        assert_eq!(k.keyword_list(), vec!["ERROR", "assert"]);
    }

    #[test]
    fn waits_for_a_missing_port_and_stops_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = UartManager::new();
        let opts = UartOptions { port: "/dev/qimen-no-such-port".into(), log_dir: dir.path().display().to_string(), split_mb: 100, encoding: "utf8".into(), ..Default::default() };
        let st = mgr.start_with(None, opts.clone()).unwrap();
        assert!(st.running && !st.connected);
        assert!(wait_until(Duration::from_secs(3), || !mgr.status().wait_reason.is_empty() && mgr.status().wait_reason != "正在打开串口"));
        // 再开一次要拒绝
        assert!(mgr.start_with(None, opts.clone()).is_err());
        let st = mgr.stop();
        assert!(!st.running && st.seconds <= 60);
        // 停了之后状态 / 快照还在
        let snap = mgr.snapshot();
        assert!(!snap.status.running);
        assert!(snap.status.file.ends_with("_part001.log"));
        assert!(std::fs::read_to_string(&snap.status.file).unwrap().contains("停止记录"));
        assert!(snap.display.contains("采集已停止"));
        // 可以再开始一次
        let st = mgr.start_with(None, opts).unwrap();
        assert!(st.running);
        mgr.stop();
    }

    #[cfg(unix)]
    #[test]
    fn real_pty_capture_marks_sends_and_reports_disconnect() {
        use std::io::{Read, Write};
        let (mut master, slave) = serialport::TTYPort::pair().unwrap();
        let dev = slave.name().unwrap();
        drop(slave);
        let dir = tempfile::tempdir().unwrap();
        // 经一个软链接去开：删掉链接 = 「设备从系统里没了」（/dev 下的伪终端删不掉）
        let link = dir.path().join("cu.fake-usb");
        std::os::unix::fs::symlink(&dev, &link).unwrap();
        let path = link.display().to_string();
        let mgr = UartManager::new();
        let opts = UartOptions {
            port: path.clone(),
            log_dir: dir.path().display().to_string(),
            timestamp: false,
            keywords: "ERR".into(),
            log_tx: true,
            split_mb: 100,
            encoding: "utf8".into(),
            ..Default::default()
        };
        mgr.start_with(None, opts).unwrap();
        assert!(wait_until(Duration::from_secs(5), || mgr.status().connected), "没连上：{:?}", mgr.status().wait_reason);
        master.write_all(b"boot ok\r\nERR reset\r\n").unwrap();
        assert!(wait_until(Duration::from_secs(3), || mgr.status().hits == 1), "没命中关键字");
        mgr.mark("复现").unwrap();
        mgr.send("AT", false, "crlf", false).unwrap();
        // 对端收到发送的字节
        let mut got = Vec::new();
        let end = Instant::now() + Duration::from_secs(2);
        while Instant::now() < end && !got.ends_with(b"AT\r\n") {
            let mut b = [0u8; 64];
            match master.read(&mut b) {
                Ok(n) if n > 0 => got.extend_from_slice(&b[..n]),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => break,
            }
        }
        assert!(got.ends_with(b"AT\r\n"), "对端收到的：{got:?}");
        // 新建文件（分割）
        mgr.new_file().unwrap();
        master.write_all(b"second part\n").unwrap();
        assert!(wait_until(Duration::from_secs(2), || mgr.status().size > 0 && mgr.status().parts == 2));
        // 拔掉：设备名从系统里没了（部分 USB 转串口驱动拔出后读也不报错，靠每 2 秒看一眼设备还在不在）。
        // 要记一次断开、进入自动重连
        std::fs::remove_file(&link).unwrap();
        assert!(wait_until(Duration::from_secs(5), || mgr.status().disconnects == 1), "没记断开：{:?}", mgr.status());
        assert!(!mgr.status().connected);
        // 插回来：自动重连上，接着记在同一个文件里
        std::os::unix::fs::symlink(&dev, &link).unwrap();
        assert!(wait_until(Duration::from_secs(5), || mgr.status().connected), "没重连上：{:?}", mgr.status());
        master.write_all(b"after reconnect\n").unwrap();
        assert!(wait_until(Duration::from_secs(3), || std::fs::read_to_string(mgr.status().file).unwrap_or_default().contains("after reconnect")));
        drop(master);
        let st = mgr.stop();
        assert_eq!(st.tx, 4);
        let snap = mgr.snapshot();
        assert!(snap.status.files.len() == 2, "{:?}", snap.status.files);
        let first = std::fs::read_to_string(&snap.status.files[0]).unwrap();
        assert!(first.contains("boot ok") && first.contains("ERR reset") && first.contains("===== 标记: 复现 ====="), "{first}");
        assert!(first.contains(">>> AT"), "{first}");
        let second = std::fs::read_to_string(&snap.status.files[1]).unwrap();
        assert!(second.contains("second part") && second.contains("续接"), "{second}");
        assert!(second.contains("已重新连接（第 1 次重连）") && second.contains("after reconnect"), "{second}");
        let ev = std::fs::read_to_string(&snap.status.events_file).unwrap();
        assert!(ev.starts_with('\u{feff}'));
        assert!(ev.contains("命中关键字 [ERR]") && ev.contains("第 2 行"), "{ev}");
        assert!(ev.contains("标记: 复现"), "{ev}");
        assert!(ev.contains("断开") && ev.contains("自动重连中"), "{ev}");
        assert_eq!(snap.events.iter().filter(|e| e.level == "hit").count(), 1);
        assert!(snap.events.iter().any(|e| e.level == "alert" && e.text.contains("断开")));
        assert!(snap.display.contains("boot ok") && snap.display.contains("ERR reset"));
        // events 文件只有一份（重复打开是追加不是覆盖）
        assert!(ev.matches("事件记录").count() == 1);
    }
}
