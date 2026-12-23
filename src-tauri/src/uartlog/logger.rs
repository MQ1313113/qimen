//! 串口日志落盘：照 UartLogger v2.0.0（Go）的 logger.go 搬过来，行为保持一致：
//! - 每收到一块数据立刻 `write` 进文件（程序崩了也不丢），每 2 秒 `sync` 一次（断电最多丢 2 秒）；
//! - 文本模式每行加毫秒时间戳 `[2026-11-17 10:25:26.123] `，单独的 `\r` 也算行尾；
//! - 按大小（MB）/ 按时间（小时）分割成 part001、part002…；超过保留个数删最旧的（含关键字命中 / 断开事件的不删）；
//! - 关键字（`|` 分隔、不分大小写）按行匹配，命中记进 `<前缀>_events.txt`（带文件名和行号）；
//! - 文件按设备原样的编码保存（标记行按设置的编码写进去，GBK 设备的文件里不会混进 UTF-8）。
//!
//! 显示和保存分开：这里只往 [`Sink`] 里交「已经写进文件的那些字节」，界面怎么显示、跟不跟得上不影响文件。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use encoding_rs::{Decoder, Encoding, GB18030, UTF_8};

use super::UartConfig;

/// 每行时间戳的格式（和原工具一样到毫秒）
pub fn now_ts() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

/// 日志模块往外交东西的地方。实现不能阻塞（日志模块拿着自己的锁调它）
pub trait Sink: Send + Sync {
    /// 设备数据（已写进文件的那一版，含时间戳），已按设置的编码解码成文字：
    /// 控制字符换成 . 、换行统一成 \n（和原工具一样，二进制噪声不会把界面弄乱）
    fn text(&self, s: &str);
    /// 工具自己的一行提示（UTF-8）。level：info / ok / warn / error / mark / tx
    fn msg(&self, text: &str, level: &'static str);
    /// 写进 events 文件的每一条事件。level：hit / alert / error / ok / info；beep = 这一次该响一声
    fn event(&self, line: &str, level: &'static str, beep: bool);
}

/// 显示用：\r\n 和单独的 \r 统一成 \n，其余控制字符换成 .
fn sanitize_display(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{7f}' => out.push('.'),
            c => out.push(c),
        }
    }
    out
}

pub fn encoding_of(name: &str) -> &'static Encoding {
    if name == "utf8" { UTF_8 } else { GB18030 }
}

struct PartFile {
    log: PathBuf,
    raw: Option<PathBuf>,
    has_hit: bool,
    gone: bool,
}

struct Hit {
    kw: String,
    text: String,
    file: PathBuf,
    line: u64,
    at: String,
}

pub struct Logger {
    cfg: UartConfig,
    sink: Arc<dyn Sink>,
    enc: &'static Encoding,
    dec: Decoder,

    dir: PathBuf,
    /// 这次会话的文件名前缀（含目录），如 …/COM5_20261117_102526
    base: PathBuf,
    part: u32,
    parts: Vec<PartFile>,
    f: Option<File>,
    raw: Option<File>,
    ev: Option<File>,
    cur_size: u64,
    file_start: Instant,
    line_no: u64,

    at_line_start: bool,
    prev_cr: bool,
    line_buf: Vec<u8>,

    keywords: Vec<String>,
    keywords_or: Vec<String>,
    hits: Vec<Hit>,
    total_hits: u64,
    last_beep: Option<Instant>,

    dirty: bool,
    last_sync: Instant,
    last_err_show: Option<Instant>,
    last_disk: Option<Instant>,
    disk_warned: bool,
    total_write: u64,
}

/// 状态栏要的几样
#[derive(Debug, Clone, Default)]
pub struct LoggerStats {
    pub file: String,
    pub size: u64,
    pub parts: u32,
    pub hits: u64,
    pub total: u64,
}

fn safe_name(port: &str) -> String {
    let base = Path::new(port).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| port.to_string());
    let mut out = String::new();
    let mut last_bad = false;
    for c in base.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-' {
            out.push(c);
            last_bad = false;
        } else if !last_bad {
            out.push('_');
            last_bad = true;
        }
    }
    if out.is_empty() { "serial".into() } else { out }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

pub fn hex_spaced(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 3);
    for (i, x) in b.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{x:02X}"));
    }
    s
}

pub fn human_bytes(n: u64) -> String {
    let f = n as f64;
    if n >= 1 << 30 {
        format!("{:.2} GB", f / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.2} MB", f / (1u64 << 20) as f64)
    } else if n >= 1 << 10 {
        format!("{:.1} KB", f / 1024.0)
    } else {
        format!("{n} B")
    }
}

pub fn human_duration(d: Duration) -> String {
    let mut s = d.as_secs();
    let days = s / 86400;
    s %= 86400;
    if days > 0 {
        format!("{days}天{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{:02}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    }
}

impl Logger {
    /// 建目录、开第一个文件
    pub fn open(cfg: UartConfig, sink: Arc<dyn Sink>) -> Result<Logger, String> {
        let dir = PathBuf::from(&cfg.log_dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("建不了日志目录 {}：{e}", dir.display()))?;
        let base = dir.join(format!("{}_{}", safe_name(&cfg.port), chrono::Local::now().format("%Y%m%d_%H%M%S")));
        let mut keywords = Vec::new();
        let mut keywords_or = Vec::new();
        for k in cfg.keyword_list() {
            keywords.push(k.to_lowercase());
            keywords_or.push(k);
        }
        let enc = encoding_of(&cfg.encoding);
        let mut l = Logger {
            enc,
            dec: enc.new_decoder_without_bom_handling(),
            cfg,
            sink,
            dir,
            base,
            part: 0,
            parts: Vec::new(),
            f: None,
            raw: None,
            ev: None,
            cur_size: 0,
            file_start: Instant::now(),
            line_no: 0,
            at_line_start: true,
            prev_cr: false,
            line_buf: Vec::new(),
            keywords,
            keywords_or,
            hits: Vec::new(),
            total_hits: 0,
            last_beep: None,
            dirty: false,
            last_sync: Instant::now(),
            last_err_show: None,
            last_disk: None,
            disk_warned: false,
            total_write: 0,
        };
        l.open_part()?;
        Ok(l)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn events_file(&self) -> PathBuf {
        let mut s = self.base.clone().into_os_string();
        s.push("_events.txt");
        PathBuf::from(s)
    }

    pub fn has_events(&self) -> bool {
        self.events_file().exists()
    }

    pub fn current_file(&self) -> String {
        self.parts.last().map(|p| p.log.display().to_string()).unwrap_or_default()
    }

    pub fn stats(&self) -> LoggerStats {
        LoggerStats { file: self.current_file(), size: self.cur_size, parts: self.part, hits: self.total_hits, total: self.total_write }
    }

    /// 还在的日志文件（被「保留 N 个」删掉的不算）
    pub fn files(&self) -> Vec<String> {
        self.parts.iter().filter(|p| !p.gone).map(|p| p.log.display().to_string()).collect()
    }

    fn part_path(&self, n: u32, ext: &str) -> PathBuf {
        let mut s = self.base.clone().into_os_string();
        s.push(format!("_part{n:03}.{ext}"));
        PathBuf::from(s)
    }

    fn open_part(&mut self) -> Result<(), String> {
        let n = self.part + 1;
        let log = self.part_path(n, "log");
        let f = OpenOptions::new().create(true).append(true).open(&log).map_err(|e| format!("建不了日志文件 {}：{e}", log.display()))?;
        let mut raw_path = None;
        let mut raw = None;
        if self.cfg.save_raw {
            let p = self.part_path(n, "bin");
            raw = Some(OpenOptions::new().create(true).append(true).open(&p).map_err(|e| format!("建不了原始数据文件 {}：{e}", p.display()))?);
            raw_path = Some(p);
        }
        self.part = n;
        self.f = Some(f);
        self.raw = raw;
        self.cur_size = 0;
        self.line_no = 0;
        self.file_start = Instant::now();
        self.parts.push(PartFile { log, raw: raw_path, has_hit: false, gone: false });
        self.enforce_keep();
        Ok(())
    }

    fn enforce_keep(&mut self) {
        let keep = self.cfg.keep_files as usize;
        if keep == 0 {
            return;
        }
        let mut alive = self.parts.iter().filter(|p| !p.gone).count();
        let last = self.parts.len().saturating_sub(1);
        for i in 0..last {
            if alive <= keep {
                break;
            }
            let p = &mut self.parts[i];
            if p.gone || p.has_hit {
                continue;
            }
            let _ = std::fs::remove_file(&p.log);
            if let Some(r) = &p.raw {
                let _ = std::fs::remove_file(r);
            }
            p.gone = true;
            alive -= 1;
            let name = file_name(&p.log);
            self.sink.msg(&format!("[提示] 已按保留数量删除最旧的日志：{name}"), "info");
        }
    }

    fn rotate(&mut self, reason: &str) {
        let old = file_name(&self.parts.last().map(|p| p.log.clone()).unwrap_or_default());
        let next = file_name(&self.part_path(self.part + 1, "log"));
        self.write_marker(&format!("{reason}，后续日志见 {next}"));
        let of = self.f.take();
        let or = self.raw.take();
        if let Err(e) = self.open_part() {
            // 开不了新文件：接着写旧的
            self.f = of;
            self.raw = or;
            self.report_err(&e);
            return;
        }
        for f in [of, or].into_iter().flatten() {
            let _ = f.sync_all();
        }
        let frame = self.cfg.frame_string();
        self.write_marker(&format!("续接 {old}  ({} {frame})", self.cfg.port));
        let cur = self.current_file();
        self.sink.msg(&format!("[提示] 新建日志文件：{cur}"), "ok");
    }

    fn need_rotate(&self, pending: usize) -> bool {
        if self.cfg.split_mb > 0 && self.cur_size + pending as u64 >= self.cfg.split_mb << 20 {
            return true;
        }
        self.cfg.split_hours > 0 && self.file_start.elapsed() >= Duration::from_secs(self.cfg.split_hours as u64 * 3600)
    }

    fn write(&mut self, b: &[u8]) {
        if b.is_empty() {
            return;
        }
        let Some(f) = self.f.as_mut() else { return };
        let r = f.write_all(b);
        if r.is_ok() {
            self.cur_size += b.len() as u64;
            self.total_write += b.len() as u64;
        }
        self.dirty = true;
        if let Err(e) = r {
            self.report_err(&format!("写日志失败：{e}"));
        }
    }

    fn report_err(&mut self, e: &str) {
        if self.last_err_show.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
            self.last_err_show = Some(Instant::now());
            self.sink.msg(&format!("[错误] {e}"), "error");
            self.sink.event(&format!("[{}] [错误] {e}", now_ts()), "error", false);
        }
    }

    fn ts(&self) -> Vec<u8> {
        format!("[{}] ", now_ts()).into_bytes()
    }

    /// 工具自己写的文字（标记、发送记录）按设备的编码写进文件
    pub fn encode_str(&self, s: &str) -> Vec<u8> {
        if self.enc == UTF_8 {
            return s.as_bytes().to_vec();
        }
        self.enc.encode(s).0.into_owned()
    }

    /// 收到的一块串口数据
    pub fn handle_rx(&mut self, data: &[u8]) {
        if self.f.is_none() {
            return;
        }
        if let Some(r) = self.raw.as_mut()
            && let Err(e) = r.write_all(data)
        {
            self.report_err(&format!("写原始数据失败：{e}"));
        }
        if self.cfg.hex { self.handle_hex(data) } else { self.handle_text(data) }
        for h in std::mem::take(&mut self.hits) {
            self.process_hit(h);
        }
    }

    fn emit_raw(&mut self, b: &[u8]) {
        if b.is_empty() {
            return;
        }
        // 容量要够：最坏一个字节变成三个字节（替换字符）
        let mut s = String::with_capacity(b.len() * 3 + 16);
        let _ = self.dec.decode_to_string(b, &mut s, false);
        let out = sanitize_display(&s);
        self.sink.text(&out);
    }

    fn flush_out(&mut self, out: &mut Vec<u8>) {
        if !out.is_empty() {
            self.write(out);
            let b = std::mem::take(out);
            self.emit_raw(&b);
        }
    }

    fn handle_text(&mut self, data: &[u8]) {
        let mut out = Vec::with_capacity(data.len() + 64);
        for &b in data {
            if self.prev_cr && b != b'\n' {
                // 单独的 \r 当作行尾
                if self.cfg.timestamp {
                    out.push(b'\n');
                }
                self.end_line();
                self.at_line_start = true;
            }
            if self.at_line_start {
                if self.need_rotate(out.len()) {
                    self.flush_out(&mut out);
                    self.rotate("文件达到分割条件");
                }
                if self.cfg.timestamp {
                    out.extend_from_slice(&self.ts());
                }
                self.at_line_start = false;
            }
            out.push(b);
            self.prev_cr = b == b'\r';
            if b == b'\n' {
                self.end_line();
                self.at_line_start = true;
            } else if b != b'\r' && self.line_buf.len() < 64 * 1024 {
                self.line_buf.push(b);
            }
        }
        self.flush_out(&mut out);
        // 一直不换行的数据：超过分割大小 4MB 还没等到行首，就强制分割
        if self.cfg.split_mb > 0 && self.cur_size >= (self.cfg.split_mb << 20) + (4 << 20) {
            self.rotate("文件达到分割条件（长时间没有换行，强制分割）");
        }
    }

    fn end_line(&mut self) {
        self.line_no += 1;
        if !self.keywords.is_empty() && !self.line_buf.is_empty() {
            let (text, _) = self.enc.decode_without_bom_handling(&self.line_buf);
            let low = text.to_lowercase();
            if let Some(i) = self.keywords.iter().position(|k| low.contains(k.as_str())) {
                let file = self.parts.last().map(|p| p.log.clone()).unwrap_or_default();
                self.hits.push(Hit { kw: self.keywords_or[i].clone(), text: text.into_owned(), file, line: self.line_no, at: now_ts() });
                if let Some(p) = self.parts.last_mut() {
                    p.has_hit = true;
                }
            }
        }
        self.line_buf.clear();
    }

    fn handle_hex(&mut self, data: &[u8]) {
        let mut out = Vec::new();
        for chunk in data.chunks(32) {
            if self.need_rotate(out.len()) {
                self.flush_out(&mut out);
                self.rotate("文件达到分割条件");
            }
            if self.cfg.timestamp {
                out.extend_from_slice(&self.ts());
            }
            out.extend_from_slice(hex_spaced(chunk).as_bytes());
            out.extend_from_slice(b"\r\n");
            self.line_no += 1;
        }
        self.flush_out(&mut out);
    }

    /// 写工具自己的一行之前，先把设备那半行结束掉
    fn ensure_line_start(&mut self) {
        if !self.at_line_start {
            self.write(b"\r\n");
            self.end_line();
            self.at_line_start = true;
        }
        self.prev_cr = false;
    }

    fn write_marker(&mut self, text: &str) {
        self.ensure_line_start();
        let line = format!("[{}] ===== {text} =====", now_ts());
        let mut b = self.encode_str(&line);
        b.extend_from_slice(b"\r\n");
        self.write(&b);
        self.line_no += 1;
        self.sink.msg(&line, "mark");
    }

    /// 开始记录的那一行
    pub fn start(&mut self) {
        let frame = self.cfg.frame_string();
        self.write_marker(&format!("开始记录 {} {frame}  (Qimen 串口日志)", self.cfg.port));
    }


    /// 插入一条标记（不进事件文件）
    #[cfg(test)]
    pub fn marker(&mut self, text: &str) {
        if self.f.is_some() {
            self.write_marker(text);
        }
    }

    pub fn event(&mut self, text: &str, alert: bool) {
        if self.f.is_none() {
            return;
        }
        self.ensure_line_start();
        let at = now_ts();
        let line = format!("[{at}] ===== {text} =====");
        let mut b = self.encode_str(&line);
        b.extend_from_slice(b"\r\n");
        self.write(&b);
        self.line_no += 1;
        let cur = self.parts.last().map(|p| file_name(&p.log)).unwrap_or_default();
        let ev = format!("[{at}] {text}  (位置: {cur} 第 {} 行)", self.line_no);
        self.write_event(&ev);
        if alert {
            if let Some(p) = self.parts.last_mut() {
                p.has_hit = true;
            }
            let beep = self.should_beep();
            self.sink.msg(&line, "error");
            self.sink.event(&ev, "alert", beep);
        } else {
            self.sink.msg(&line, "ok");
            self.sink.event(&ev, "info", false);
        }
    }

    fn should_beep(&mut self) -> bool {
        if !self.cfg.beep || self.last_beep.is_some_and(|t| t.elapsed() <= Duration::from_secs(5)) {
            return false;
        }
        self.last_beep = Some(Instant::now());
        true
    }

    fn write_event(&mut self, s: &str) {
        if self.ev.is_none() {
            let p = self.events_file();
            match OpenOptions::new().create(true).append(true).open(&p) {
                Ok(mut f) => {
                    if f.metadata().map(|m| m.len() == 0).unwrap_or(false) {
                        // UTF-8 BOM：记事本直接打开不乱码
                        let head = format!("\u{feff}Qimen 串口日志 事件记录（关键字命中 / 串口断开重连 / 手动标记）\r\n串口 {} {}\r\n\r\n", self.cfg.port, self.cfg.frame_string());
                        let _ = f.write_all(head.as_bytes());
                    }
                    self.ev = Some(f);
                }
                Err(e) => {
                    self.report_err(&format!("建不了事件文件：{e}"));
                    return;
                }
            }
        }
        if let Some(f) = self.ev.as_mut() {
            let _ = f.write_all(format!("{}\r\n", s.replace('\n', "\r\n").replace("\r\r\n", "\r\n")).as_bytes());
        }
    }

    fn process_hit(&mut self, h: Hit) {
        self.total_hits += 1;
        let mut text = h.text.trim().to_string();
        if text.chars().count() > 300 {
            text = text.chars().take(300).collect::<String>() + "...";
        }
        let ev = format!("[{}] 命中关键字 [{}]  (位置: {} 第 {} 行)\n    {text}", h.at, h.kw, file_name(&h.file), h.line);
        self.write_event(&ev);
        let beep = self.should_beep();
        self.sink.event(&ev, "hit", beep);
    }

    /// 发出去的数据记一笔（设置里没勾「记录发送内容」时只显示、不写文件）
    pub fn tx(&mut self, text: &str, data: &[u8]) {
        if self.f.is_none() {
            return;
        }
        self.ensure_line_start();
        let line = if self.cfg.hex { format!("[{}] TX: {}", now_ts(), hex_spaced(data)) } else { format!("[{}] >>> {text}", now_ts()) };
        if self.cfg.log_tx {
            let mut b = self.encode_str(&line);
            b.extend_from_slice(b"\r\n");
            self.write(&b);
            self.line_no += 1;
        }
        self.sink.msg(&line, "tx");
    }

    /// 手动新建文件
    pub fn rotate_now(&mut self) {
        if self.f.is_some() {
            self.rotate("手动新建文件");
        }
    }

    /// 每秒调一次：按时间分割、该 sync 的拿出来（在锁外 sync）、隔 30 秒看一次磁盘
    pub fn periodic(&mut self) -> (Vec<File>, bool) {
        if self.f.is_none() {
            return (Vec::new(), false);
        }
        if self.cfg.split_hours > 0 && self.at_line_start && self.need_rotate(0) {
            let h = self.cfg.split_hours;
            self.rotate(&format!("已满 {h} 小时"));
        }
        let mut sync = Vec::new();
        if self.dirty && self.last_sync.elapsed() >= Duration::from_secs(2) {
            for f in [&self.f, &self.raw, &self.ev].into_iter().flatten() {
                if let Ok(c) = f.try_clone() {
                    sync.push(c);
                }
            }
            self.dirty = false;
            self.last_sync = Instant::now();
        }
        let check_disk = self.last_disk.is_none_or(|t| t.elapsed() > Duration::from_secs(30));
        if check_disk {
            self.last_disk = Some(Instant::now());
        }
        (sync, check_disk)
    }

    /// 磁盘剩余空间查出来之后：不到 1GB 提醒一次（回到 1GB 以上再掉下去会再提醒）
    pub fn disk_checked(&mut self, free: u64) {
        if free < 1 << 30 {
            if !self.disk_warned {
                self.disk_warned = true;
                let t = format!("[警告] 日志所在的磁盘只剩 {}，请尽快清理或换个日志目录（可以设「最多保留文件数」自动删旧文件）", human_bytes(free));
                self.sink.msg(&t, "error");
                let beep = self.should_beep();
                self.sink.event(&format!("[{}] {t}", now_ts()), "alert", beep);
            }
        } else {
            self.disk_warned = false;
        }
    }

    /// 停止：写「停止记录」、落盘、关文件
    pub fn close(&mut self) {
        if self.f.is_none() {
            return;
        }
        self.write_marker("停止记录");
        for f in [self.f.take(), self.raw.take(), self.ev.take()].into_iter().flatten() {
            let _ = f.sync_all();
        }
    }

    #[cfg(test)]
    pub fn total_hits(&self) -> u64 {
        self.total_hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Collect {
        pub text: Mutex<String>,
        pub msgs: Mutex<Vec<(String, &'static str)>>,
        pub events: Mutex<Vec<(String, &'static str, bool)>>,
    }
    impl Sink for Collect {
        fn text(&self, t: &str) {
            self.text.lock().unwrap().push_str(t);
        }
        fn msg(&self, t: &str, l: &'static str) {
            self.msgs.lock().unwrap().push((t.into(), l));
        }
        fn event(&self, line: &str, level: &'static str, beep: bool) {
            self.events.lock().unwrap().push((line.into(), level, beep));
        }
    }

    fn cfg(dir: &Path) -> UartConfig {
        UartConfig { port: "/dev/cu.usbserial-1".into(), log_dir: dir.display().to_string(), timestamp: false, encoding: "utf8".into(), ..UartConfig::default() }
    }
    fn read(p: &str) -> Vec<u8> {
        std::fs::read(p).unwrap()
    }
    /// 去掉标记行（带时间），只看设备数据
    fn body(b: &[u8]) -> String {
        String::from_utf8_lossy(b).lines().filter(|l| !l.contains("=====")).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn text_lines_timestamps_and_lone_cr() {
        let d = tempfile::tempdir().unwrap();
        let sink = Arc::new(Collect::default());
        let mut c = cfg(d.path());
        c.timestamp = true;
        let mut l = Logger::open(c, sink.clone()).unwrap();
        l.handle_rx(b"boot ok\r\nline2\rline3\nhalf");
        l.handle_rx(b" line\n");
        let file = l.current_file();
        l.close();
        let text = String::from_utf8(read(&file)).unwrap();
        let lines: Vec<&str> = text.lines().filter(|x| !x.contains("=====")).collect();
        assert_eq!(lines.len(), 4, "{text}");
        let re = regex::Regex::new(r"^\[\d{4}-\d\d-\d\d \d\d:\d\d:\d\d\.\d{3}\] (.*)$").unwrap();
        let got: Vec<String> = lines.iter().map(|x| re.captures(x).unwrap_or_else(|| panic!("{x}"))[1].trim_end_matches('\r').to_string()).collect();
        assert_eq!(got, ["boot ok", "line2", "line3", "half line"]);
        // 文件名：串口名_时间_part001.log
        assert!(regex::Regex::new(r"cu\.usbserial-1_\d{8}_\d{6}_part001\.log$").unwrap().is_match(&file), "{file}");
        // 交给显示的就是写进文件的设备数据（只是换行统一成了 \n；标记行走的是另一条路）
        let shown = sink.text.lock().unwrap().clone();
        assert_eq!(shown.lines().collect::<Vec<_>>(), body(&read(&file)).lines().map(|l| l.trim_end_matches('\r')).collect::<Vec<_>>());
    }

    #[test]
    fn half_line_is_closed_before_a_marker() {
        let d = tempfile::tempdir().unwrap();
        let mut l = Logger::open(cfg(d.path()), Arc::new(Collect::default())).unwrap();
        l.handle_rx(b"abc");
        l.marker("标记: 复现");
        l.handle_rx(b"def\n");
        let f = l.current_file();
        l.close();
        let text = String::from_utf8_lossy(&read(&f)).to_string();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "abc");
        assert!(lines[1].ends_with("===== 标记: 复现 ====="), "{text}");
        assert_eq!(lines[2], "def");
    }

    #[test]
    fn markers_follow_the_device_encoding() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cfg(d.path());
        c.encoding = "gbk".into();
        let mut l = Logger::open(c, Arc::new(Collect::default())).unwrap();
        l.marker("中文标记");
        let f = l.current_file();
        l.close();
        let b = read(&f);
        let gbk = GB18030.encode("中文标记").0;
        assert!(b.windows(gbk.len()).any(|w| w == &gbk[..]), "标记按 GBK 写");
        assert!(!b.windows(3).any(|w| w == "中".as_bytes()), "不能混进 UTF-8");
    }

    #[test]
    fn keyword_hits_go_to_the_events_file_with_line_numbers() {
        let d = tempfile::tempdir().unwrap();
        let sink = Arc::new(Collect::default());
        let mut c = cfg(d.path());
        c.keywords = "ERROR| assert ".into();
        c.encoding = "gbk".into();
        let mut l = Logger::open(c, sink.clone()).unwrap();
        l.handle_rx(b"ok\r\n");
        let mut line = GB18030.encode("模组 Error 重启").0.into_owned();
        line.extend_from_slice(b"\r\nfine\r\nASSERT x\r\n");
        l.handle_rx(&line);
        assert_eq!(l.total_hits(), 2);
        let ev = l.events_file();
        l.close();
        let text = String::from_utf8(std::fs::read(&ev).unwrap()).unwrap();
        assert!(text.starts_with('\u{feff}'));
        // 第 1 行是「开始记录」的标记……这里没调 start，所以设备的第 2 行就是第 2 行
        assert!(text.contains("命中关键字 [ERROR]"), "{text}");
        assert!(text.contains("第 2 行)\r\n    模组 Error 重启"), "{text}");
        assert!(text.contains("命中关键字 [assert]"), "{text}");
        assert!(text.contains("第 4 行"), "{text}");
        // 5 秒内只响一次
        let ev = sink.events.lock().unwrap();
        assert_eq!(ev.len(), 2);
        assert_eq!((ev[0].1, ev[0].2), ("hit", true));
        assert_eq!((ev[1].1, ev[1].2), ("hit", false));
    }

    #[test]
    fn split_by_size_keeps_lines_whole_and_names_the_next_file() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cfg(d.path());
        c.split_mb = 1;
        let mut l = Logger::open(c, Arc::new(Collect::default())).unwrap();
        let line = vec![b'x'; 1023];
        let mut chunk = Vec::new();
        for _ in 0..600 {
            chunk.extend_from_slice(&line);
            chunk.push(b'\n');
        }
        l.handle_rx(&chunk);
        l.handle_rx(&chunk);
        let files = l.files();
        l.close();
        assert_eq!(files.len(), 2, "{files:?}");
        let a = String::from_utf8(read(&files[0])).unwrap();
        let b = String::from_utf8(read(&files[1])).unwrap();
        assert!(a.trim_end().ends_with(&format!("后续日志见 {} =====", file_name(Path::new(&files[1])))), "{}", &a[a.len() - 200..]);
        assert!(b.lines().next().unwrap().contains("续接"));
        // 每一行都是整行，总行数一个不少
        let n = |s: &str| s.lines().filter(|l| !l.contains("=====")).inspect(|l| assert_eq!(l.len(), 1023)).count();
        assert_eq!(n(&a) + n(&b), 1200);
        // 只多出末尾那一行「后续日志见…」
        assert!(std::fs::metadata(&files[0]).unwrap().len() <= (1 << 20) + 200);
    }

    #[test]
    fn keep_files_removes_oldest_but_not_ones_with_hits() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cfg(d.path());
        c.keep_files = 2;
        c.keywords = "boom".into();
        let mut l = Logger::open(c, Arc::new(Collect::default())).unwrap();
        l.handle_rx(b"boom\n"); // part1 有命中，留着
        l.rotate_now();
        l.handle_rx(b"a\n"); // part2
        l.rotate_now(); // part3：超过 2 个，删 part2（part1 有命中）
        l.rotate_now(); // part4：再删……只剩 part1（有命中）和 part3 / part4，删 part3
        let names: Vec<String> = std::fs::read_dir(d.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| n.ends_with(".log")).collect();
        l.close();
        let mut parts: Vec<&str> = names.iter().map(|n| &n[n.len() - 11..n.len() - 4]).collect();
        parts.sort();
        assert_eq!(parts, ["part001", "part004"]);
    }

    #[test]
    fn hex_mode_32_bytes_per_line_and_raw_copy() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cfg(d.path());
        c.hex = true;
        c.save_raw = true;
        let mut l = Logger::open(c, Arc::new(Collect::default())).unwrap();
        let data: Vec<u8> = (0..40u8).collect();
        l.handle_rx(&data);
        let f = l.current_file();
        l.close();
        let text = String::from_utf8(read(&f)).unwrap();
        let lines: Vec<&str> = text.lines().filter(|x| !x.contains("=====")).collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("00 01 02") && lines[0].ends_with("1F"));
        assert_eq!(lines[1], "20 21 22 23 24 25 26 27");
        assert_eq!(read(&f.replace(".log", ".bin")), data);
    }

    #[test]
    fn tx_is_logged_only_when_asked() {
        let d = tempfile::tempdir().unwrap();
        let mut c = cfg(d.path());
        c.log_tx = false;
        let sink = Arc::new(Collect::default());
        let mut l = Logger::open(c, sink.clone()).unwrap();
        l.tx("AT", b"AT\r\n");
        let f = l.current_file();
        l.close();
        assert!(!String::from_utf8_lossy(&read(&f)).contains(">>> AT"));
        assert!(sink.msgs.lock().unwrap().iter().any(|(m, l)| m.ends_with(">>> AT") && *l == "tx"));
    }
}
