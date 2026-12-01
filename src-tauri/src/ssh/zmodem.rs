//! 终端内 rz / sz（ZMODEM）文件传输。
//!
//! 服务器上执行 `sz 文件` 时，输出流里会出现 ZRQINIT 头（`**\x18B00…`）；执行 `rz` 时出现 ZRINIT（`**\x18B01…`）。
//! [`Detector`] 在输出写入终端之前识别这两个标记，会话随即切换到传输模式：
//! 后续字节交给 `zmodem2` 的状态机，进度以文字形式写到终端，结束后恢复普通模式。
//! 保存位置 / 要发送的文件通过 [`Prompt`] 询问用户。

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use zmodem2::{Action, Event, FileInfo, Position, Receiver, Sender};

use super::prompt::{Answer, Asker, Prompt};
use crate::error::{AppError, AppResult};

/// ZPAD ZPAD ZDLE ZHEX + 帧类型（两位十六进制）
const ZRQINIT_MARK: &[u8] = b"**\x18B00";
const ZRINIT_MARK: &[u8] = b"**\x18B01";
/// 五个 CAN 加退格：标准的 ZMODEM 中止序列
const ABORT: &[u8] = b"\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08";
/// 一段时间没有收到任何字节就通知状态机超时（它会重发上一帧）；多次仍无响应则放弃
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_IDLE_TIMEOUTS: u32 = 6;
const READ_CHUNK: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 远端 sz → 我们接收（保存到本地）
    Receive,
    /// 远端 rz → 我们发送（上传本地文件）
    Send,
}

/// 在输出流中寻找 ZMODEM 起始标记。标记可能被拆在两个数据包里，所以保留一小段尾巴。
#[derive(Default)]
pub struct Detector {
    tail: Vec<u8>,
}

#[derive(Debug)]
pub struct Detected {
    pub mode: Mode,
    /// 标记之前的普通输出（应照常写到终端）
    pub before: Vec<u8>,
    /// 从标记开始的字节（交给状态机）
    pub rest: Vec<u8>,
}

impl Detector {
    /// 返回 Ok(可写到终端的字节) 或 Err(检测结果)
    pub fn feed(&mut self, data: &[u8]) -> Result<Vec<u8>, Detected> {
        let mut buf = std::mem::take(&mut self.tail);
        buf.extend_from_slice(data);
        let hit = [(ZRQINIT_MARK, Mode::Receive), (ZRINIT_MARK, Mode::Send)]
            .into_iter()
            .filter_map(|(m, mode)| find(&buf, m).map(|i| (i, mode)))
            .min_by_key(|(i, _)| *i);
        if let Some((i, mode)) = hit {
            let rest = buf.split_off(i);
            return Err(Detected { mode, before: buf, rest });
        }
        // 保留可能是标记前缀的尾巴（最多 5 字节）
        let keep = (1..=5.min(buf.len()))
            .rev()
            .find(|&n| {
                let t = &buf[buf.len() - n..];
                ZRQINIT_MARK.starts_with(t) || ZRINIT_MARK.starts_with(t)
            })
            .unwrap_or(0);
        self.tail = buf.split_off(buf.len() - keep);
        Ok(buf)
    }

    /// 会话结束时把保留的尾巴吐出来
    pub fn drain(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.tail)
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// 传输过程写给终端的文字
pub enum Note {
    Line(String),
    /// 覆盖当前行（进度）
    Progress(String),
}

pub struct Outcome {
    pub ok: bool,
    pub files: usize,
    pub bytes: u64,
    pub message: String,
}

/// 状态机需要的外部 I/O
pub trait Wire {
    fn send(&mut self, bytes: &[u8]) -> impl Future<Output = AppResult<()>> + Send;
    /// 等待下一段输入；None 表示连接已断开；超时返回 Some(空)
    fn recv(&mut self, timeout: Duration) -> impl Future<Output = Option<Vec<u8>>> + Send;
    fn note(&mut self, n: Note);
}

fn human(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    }
}

fn progress_line(name: &str, done: u64, total: u64, started: Instant) -> String {
    let pct = if total > 0 { (done as f64 / total as f64 * 100.0).min(100.0) } else { 0.0 };
    let secs = started.elapsed().as_secs_f64().max(0.001);
    let speed = done as f64 / secs;
    let bar: String = (0..20).map(|i| if (i as f64) < pct / 5.0 { '█' } else { '░' }).collect();
    format!("{name}  {bar} {pct:5.1}%  {} / {}  {}/s", human(done), human(total), human(speed as u64))
}

/// 接收：sz 发来的每个文件保存到 `dir`。目标已存在且更短时续传，否则覆盖。
pub async fn receive<W: Wire>(
    wire: &mut W,
    initial: &[u8],
    asker: &dyn Asker,
    session_id: &str,
    default_dir: &Path,
) -> Outcome {
    match receive_inner(wire, initial, asker, session_id, default_dir).await {
        Ok(o) => o,
        Err(e) => {
            let _ = wire.send(ABORT).await;
            Outcome { ok: false, files: 0, bytes: 0, message: e.to_string() }
        }
    }
}

async fn receive_inner<W: Wire>(
    wire: &mut W,
    initial: &[u8],
    asker: &dyn Asker,
    session_id: &str,
    default_dir: &Path,
) -> AppResult<Outcome> {
    let mut rx = Receiver::new().map_err(zerr)?;
    rx.set_manual_file_accept(true);
    let mut dir: Option<PathBuf> = None;
    let mut file: Option<tokio::fs::File> = None;
    let mut cur_name = String::new();
    let mut cur_total = 0u64;
    let mut cur_done = 0u64;
    let mut started = Instant::now();
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut inbox: Vec<u8> = initial.to_vec();
    let mut idle = 0u32;
    let mut last_progress = Instant::now();

    loop {
        match rx.poll() {
            Action::WriteWire(b) => {
                let b = b.to_vec();
                wire.send(&b).await?;
                rx.wire_written(b.len());
            }
            Action::WriteFile(data) => {
                let data = data.to_vec();
                let f = file.as_mut().ok_or_else(|| AppError::Internal("收到数据但文件未打开".into()))?;
                f.write_all(&data).await?;
                cur_done += data.len() as u64;
                rx.file_written(data.len()).map_err(zerr)?;
                if last_progress.elapsed() >= Duration::from_millis(200) {
                    last_progress = Instant::now();
                    wire.note(Note::Progress(progress_line(&cur_name, cur_done, cur_total, started)));
                }
            }
            Action::Event(Event::FileStarted(info)) => {
                let name = sanitize_name(&String::from_utf8_lossy(info.name));
                let total = info.size.map(|p| p.get() as u64).unwrap_or(0);
                if dir.is_none() {
                    let ans = asker
                        .ask(
                            session_id,
                            Prompt::ZmodemReceive {
                                file_name: name.clone(),
                                size: total,
                                default_dir: default_dir.to_string_lossy().into_owned(),
                            },
                        )
                        .await?;
                    match ans {
                        Answer::Text { value, .. } if !value.is_empty() => dir = Some(PathBuf::from(value.as_str())),
                        _ => return Err(AppError::Cancelled),
                    }
                }
                let d = dir.clone().unwrap();
                tokio::fs::create_dir_all(&d).await?;
                let path = d.join(&name);
                let existing = tokio::fs::metadata(&path).await.ok().map(|m| m.len()).unwrap_or(0);
                let offset = if existing > 0 && existing < total { existing } else { 0 };
                let mut f =
                    tokio::fs::OpenOptions::new().create(true).write(true).truncate(offset == 0).open(&path).await?;
                if offset > 0 {
                    f.seek(std::io::SeekFrom::Start(offset)).await?;
                }
                file = Some(f);
                cur_name = name.clone();
                cur_total = total;
                cur_done = offset;
                started = Instant::now();
                wire.note(Note::Line(format!(
                    "接收 {name}（{}）→ {}{}",
                    human(total),
                    path.display(),
                    if offset > 0 { format!("，从 {} 续传", human(offset)) } else { String::new() }
                )));
                // 文件大小超过 u32 时 ZMODEM 无法表示偏移，仍从 0 开始
                let off = u32::try_from(offset).unwrap_or(0);
                rx.accept_file_at(off).map_err(zerr)?;
            }
            Action::Event(Event::FileCompleted) => {
                if let Some(mut f) = file.take() {
                    f.flush().await?;
                }
                wire.note(Note::Progress(progress_line(
                    &cur_name,
                    cur_total.max(cur_done),
                    cur_total.max(cur_done),
                    started,
                )));
                wire.note(Note::Line(String::new()));
                files += 1;
                bytes += cur_done;
            }
            Action::Event(Event::SessionCompleted) => {
                drain_outgoing(wire, |p| rx.poll_wire(p)).await?;
                return Ok(Outcome {
                    ok: true,
                    files,
                    bytes,
                    message: format!("接收完成：{files} 个文件，{}", human(bytes)),
                });
            }
            Action::Event(Event::Aborted) => {
                drain_outgoing(wire, |p| rx.poll_wire(p)).await?;
                return Ok(Outcome { ok: false, files, bytes, message: "传输被对方中止".into() });
            }
            Action::Event(_) => {}
            Action::Idle => {
                if inbox.is_empty() {
                    match wire.recv(IDLE_TIMEOUT).await {
                        None => return Err(AppError::Ssh("传输中连接断开".into())),
                        Some(d) if d.is_empty() => {
                            idle += 1;
                            if idle >= MAX_IDLE_TIMEOUTS {
                                return Err(AppError::Timeout("对方长时间无响应，传输已取消".into()));
                            }
                            rx.timeout().map_err(zerr)?;
                            continue;
                        }
                        Some(d) => {
                            idle = 0;
                            inbox = d;
                        }
                    }
                }
                let n = rx.submit_wire(&inbox).map_err(zerr)?;
                inbox.drain(..n);
                if n == 0 && !inbox.is_empty() {
                    // 半个帧：等更多字节再解析，避免空转
                    match wire.recv(IDLE_TIMEOUT).await {
                        None => return Err(AppError::Ssh("传输中连接断开".into())),
                        Some(d) if d.is_empty() => {
                            idle += 1;
                            if idle >= MAX_IDLE_TIMEOUTS {
                                return Err(AppError::Timeout("对方长时间无响应，传输已取消".into()));
                            }
                            rx.timeout().map_err(zerr)?;
                        }
                        Some(d) => {
                            idle = 0;
                            inbox.extend_from_slice(&d);
                        }
                    }
                }
            }
            other => return Err(AppError::Internal(format!("ZMODEM 接收状态异常：{other:?}"))),
        }
    }
}

/// 发送：把用户选择的本地文件交给远端 rz
pub async fn send<W: Wire>(wire: &mut W, initial: &[u8], asker: &dyn Asker, session_id: &str) -> Outcome {
    match send_inner(wire, initial, asker, session_id).await {
        Ok(o) => o,
        Err(e) => {
            let _ = wire.send(ABORT).await;
            Outcome { ok: false, files: 0, bytes: 0, message: e.to_string() }
        }
    }
}

async fn send_inner<W: Wire>(wire: &mut W, initial: &[u8], asker: &dyn Asker, session_id: &str) -> AppResult<Outcome> {
    let paths: Vec<PathBuf> = match asker.ask(session_id, Prompt::ZmodemSend).await? {
        Answer::Texts { values } if !values.is_empty() => values.iter().map(|v| PathBuf::from(v.as_str())).collect(),
        Answer::Text { value, .. } if !value.is_empty() => vec![PathBuf::from(value.as_str())],
        _ => return Err(AppError::Cancelled),
    };
    // 先确认文件都能读，再开始协议
    let mut queue = Vec::new();
    for p in paths {
        let meta =
            tokio::fs::metadata(&p).await.map_err(|e| AppError::Ssh(format!("无法读取 {}：{e}", p.display())))?;
        if !meta.is_file() {
            return Err(AppError::Invalid(format!("{} 不是文件（rz 不支持目录）", p.display())));
        }
        if meta.len() > u32::MAX as u64 {
            return Err(AppError::Invalid(format!("{} 超过 4GB，ZMODEM 无法传输，请用 SFTP", p.display())));
        }
        queue.push((p, meta.len()));
    }

    let mut tx = Sender::new().map_err(zerr)?;
    let mut inbox: Vec<u8> = initial.to_vec();
    let mut file: Option<tokio::fs::File> = None;
    let mut cur_name = String::new();
    let mut cur_total = 0u64;
    let mut started = Instant::now();
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut idle = 0u32;
    let mut last_progress = Instant::now();
    let mut next = 0usize;
    let mut read_buf = vec![0u8; READ_CHUNK];

    // 排队第一个文件
    let start_next =
        |tx: &mut Sender, next: &mut usize, queue: &[(PathBuf, u64)]| -> AppResult<Option<(PathBuf, u64)>> {
            if *next >= queue.len() {
                tx.finish().map_err(zerr)?;
                return Ok(None);
            }
            let (p, len) = &queue[*next];
            *next += 1;
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
            let modified = std::fs::metadata(p)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as u32);
            let mut info = FileInfo::new(name.as_bytes(), Some(Position::new(*len as u32)));
            if let Some(m) = modified {
                info = info.with_modified(m);
            }
            tx.start_file(info).map_err(zerr)?;
            if *next == queue.len() {
                tx.finish().map_err(zerr)?;
            }
            Ok(Some((p.clone(), *len)))
        };

    if let Some((p, len)) = start_next(&mut tx, &mut next, &queue)? {
        file = Some(tokio::fs::File::open(&p).await?);
        cur_name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        cur_total = len;
        started = Instant::now();
        wire.note(Note::Line(format!("发送 {cur_name}（{}）", human(len))));
    }

    loop {
        match tx.poll() {
            Action::WriteWire(b) => {
                let b = b.to_vec();
                wire.send(&b).await?;
                tx.wire_written(b.len());
            }
            Action::ReadFile { offset, max_len } => {
                let f = file.as_mut().ok_or_else(|| AppError::Internal("请求读取但文件未打开".into()))?;
                let off = offset.get() as u64;
                f.seek(std::io::SeekFrom::Start(off)).await?;
                let want = max_len.min(read_buf.len());
                let n = f.read(&mut read_buf[..want]).await?;
                if n == 0 {
                    return Err(AppError::Ssh(format!("{cur_name} 读取到意外的文件结尾（文件在传输中被修改？）")));
                }
                tx.submit_file(&read_buf[..n]).map_err(zerr)?;
                if last_progress.elapsed() >= Duration::from_millis(200) {
                    last_progress = Instant::now();
                    wire.note(Note::Progress(progress_line(&cur_name, off + n as u64, cur_total, started)));
                }
            }
            Action::Event(Event::FileCompleted) => {
                wire.note(Note::Progress(progress_line(&cur_name, cur_total, cur_total, started)));
                wire.note(Note::Line(String::new()));
                files += 1;
                bytes += cur_total;
                file = None;
                if let Some((p, len)) = start_next(&mut tx, &mut next, &queue)? {
                    file = Some(tokio::fs::File::open(&p).await?);
                    cur_name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    cur_total = len;
                    started = Instant::now();
                    wire.note(Note::Line(format!("发送 {cur_name}（{}）", human(len))));
                }
            }
            Action::Event(Event::SessionCompleted) => {
                drain_outgoing(wire, |p| tx.poll_wire(p)).await?;
                return Ok(Outcome {
                    ok: true,
                    files,
                    bytes,
                    message: format!("发送完成：{files} 个文件，{}", human(bytes)),
                });
            }
            Action::Event(Event::Aborted) => {
                drain_outgoing(wire, |p| tx.poll_wire(p)).await?;
                return Ok(Outcome { ok: false, files, bytes, message: "传输被对方中止".into() });
            }
            Action::Event(_) => {}
            Action::Idle => {
                if inbox.is_empty() {
                    match wire.recv(IDLE_TIMEOUT).await {
                        None => return Err(AppError::Ssh("传输中连接断开".into())),
                        Some(d) if d.is_empty() => {
                            idle += 1;
                            if idle >= MAX_IDLE_TIMEOUTS {
                                return Err(AppError::Timeout("对方长时间无响应，传输已取消".into()));
                            }
                            tx.timeout().map_err(zerr)?;
                            continue;
                        }
                        Some(d) => {
                            idle = 0;
                            inbox = d;
                        }
                    }
                }
                let n = tx.submit_wire(&inbox).map_err(zerr)?;
                inbox.drain(..n);
                if n == 0 && !inbox.is_empty() {
                    match wire.recv(IDLE_TIMEOUT).await {
                        None => return Err(AppError::Ssh("传输中连接断开".into())),
                        Some(d) if d.is_empty() => {
                            idle += 1;
                            if idle >= MAX_IDLE_TIMEOUTS {
                                return Err(AppError::Timeout("对方长时间无响应，传输已取消".into()));
                            }
                            tx.timeout().map_err(zerr)?;
                        }
                        Some(d) => {
                            idle = 0;
                            inbox.extend_from_slice(&d);
                        }
                    }
                }
            }
            other => return Err(AppError::Internal(format!("ZMODEM 发送状态异常：{other:?}"))),
        }
    }
}

/// 状态机的 poll 封装：只取 WriteWire，其他动作视为结束
trait PollWire {
    fn poll_wire(&mut self, out: &mut Vec<u8>) -> bool;
}

impl PollWire for Receiver {
    fn poll_wire(&mut self, out: &mut Vec<u8>) -> bool {
        match self.poll() {
            Action::WriteWire(b) => {
                out.extend_from_slice(b);
                let n = b.len();
                self.wire_written(n);
                true
            }
            _ => false,
        }
    }
}

impl PollWire for Sender {
    fn poll_wire(&mut self, out: &mut Vec<u8>) -> bool {
        match self.poll() {
            Action::WriteWire(b) => {
                out.extend_from_slice(b);
                let n = b.len();
                self.wire_written(n);
                true
            }
            _ => false,
        }
    }
}

/// 会话结束后把待发送的字节（ZFIN 应答、OO）全部写出，否则对端会一直等
async fn drain_outgoing<W: Wire>(wire: &mut W, mut poll: impl FnMut(&mut Vec<u8>) -> bool) -> AppResult<()> {
    let mut out = Vec::new();
    for _ in 0..16 {
        if !poll(&mut out) {
            break;
        }
    }
    if !out.is_empty() {
        wire.send(&out).await?;
    }
    Ok(())
}

fn zerr(e: zmodem2::Error) -> AppError {
    AppError::Ssh(format!("ZMODEM 协议错误：{e:?}"))
}

/// 只保留文件名部分，去掉路径分隔符，防止 `../` 写到别处
fn sanitize_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();
    let cleaned: String = base.chars().filter(|c| !c.is_control()).collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." { "unnamed".into() } else { cleaned }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detector_finds_marks_and_keeps_prefix_across_chunks() {
        let mut d = Detector::default();
        assert_eq!(d.feed(b"hello").unwrap(), b"hello");
        // 标记被拆开：第一段以 "**" 结尾，应先扣住
        assert_eq!(d.feed(b"abc**").unwrap(), b"abc");
        let hit = d.feed(b"\x18B00000000000000\r\n").unwrap_err();
        assert_eq!(hit.mode, Mode::Receive);
        assert!(hit.before.is_empty());
        assert!(hit.rest.starts_with(ZRQINIT_MARK));

        let mut d = Detector::default();
        let hit = d.feed(b"prompt$ rz\r\nrz waiting to receive.**\x18B0100000023be50\r\n\x11").unwrap_err();
        assert_eq!(hit.mode, Mode::Send);
        assert_eq!(hit.before, b"prompt$ rz\r\nrz waiting to receive.");
        assert!(hit.rest.starts_with(ZRINIT_MARK));
    }

    #[test]
    fn detector_does_not_hold_ordinary_stars() {
        let mut d = Detector::default();
        // 普通文本里的星号原样通过；只有结尾可能是标记前缀的部分才暂扣
        assert_eq!(d.feed(b"a * b ** c").unwrap(), b"a * b ** c");
        assert_eq!(d.feed(b"x **").unwrap(), b"x ");
        assert_eq!(d.drain(), b"**");
        let mut d = Detector::default();
        assert_eq!(d.feed(b"**\x18B02").unwrap(), b"**\x18B02");
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name("C:\\Users\\x\\报表.xlsx"), "报表.xlsx");
        assert_eq!(sanitize_name(".."), "unnamed");
        assert_eq!(sanitize_name("a\x00b"), "ab");
    }
}
