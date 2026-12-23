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
/// 正在接收的文件用的临时名字（收完了才改成正式的）
const PART_SUFFIX: &str = ".qimen-part";
/// 写在第一个文件那一行后面：传输期间键盘不通向服务器，要让人知道怎么停
const STOP_HINT: &str = "　（按 Ctrl+C 取消）";
/// 五个 CAN 加退格：标准的 ZMODEM 中止序列
const ABORT: &[u8] = b"\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08";
/// 一段时间没有收到任何字节就通知状态机超时（它会重发上一帧）；多次仍无响应则放弃
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_IDLE_TIMEOUTS: u32 = 6;
const READ_CHUNK: usize = 8192;
/// 发送时每这么多个数据包（每个 1KB）等对方确认一次。
/// 这个数也是「对方的 rz 中途没了之后，最多还会有多少文件内容发过去」的上限——那些字节会落到 shell 手里
/// （传的要是脚本，里面的行会被当成命令执行），所以不能图快放得很大
const SEND_WINDOW: usize = 64;
/// 发送时对方发来的不是传输数据（杂七杂八的字节）、又一直不确认：等这么久就不等了。
/// 不能太短：`rz -v` 会往回打进度文字，慢的磁盘上它打完字过好几秒才确认是正常的
const JUNK_PATIENCE: Duration = Duration::from_secs(10);
/// 对方不确认期间它发来的东西最多留这么多（停下之后挑出 shell 的输出显示出来）
const JUNK_KEEP: usize = 64 * 1024;
/// 我们这边中止之后等对方停下来：每次等这么久，没有新的字节就看一眼是不是停稳了
const SETTLE_STEP: Duration = Duration::from_millis(300);
/// 一直没有新的字节到这么久，不管停在哪都算它停了
const SETTLE_QUIET: Duration = Duration::from_millis(2100);
/// 对方一直不停地发（没有理会中止）：最多陪它这么久
const SETTLE_MAX: Duration = Duration::from_secs(30);
/// 中止之后收到的东西只留最后这么多来找「shell 的输出从哪开始」
const SETTLE_KEEP: usize = 64 * 1024;
/// 等用户回答（存到哪 / 传哪些文件）的时候，隔这么久看一眼标签是不是已经关了
const ASK_POLL: Duration = Duration::from_millis(300);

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
    /// 传输结束（中止）之后对方发来的东西里，已经属于 shell 的那一截（提示符等）：要照常显示到终端里
    pub leftover: Vec<u8>,
}

/// 传输进行中用户要求停下
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// 只停这一次传输（Ctrl+C / Ctrl+X），会话接着用
    Cancel,
    /// 标签关了：连会话一起结束
    Close,
}

/// 对方中止了传输时说的话
pub const PEER_CANCELLED: &str = "传输被对方中止";

/// 数连着的 CAN：对方的中止序列是一串 CAN（lrzsz 发 10 个，至少认 5 个）。
/// 正常的协议数据里不会有连着的 CAN（它是转义符）。一串可能拆在两段数据里，所以带着状态
#[derive(Default)]
pub struct CancelWatch(usize);

impl CancelWatch {
    /// 接着前面看过的，这一段里有没有出现中止序列
    pub fn saw_cancel(&mut self, data: &[u8]) -> bool {
        for &b in data {
            if b == 0x18 {
                self.0 += 1;
                if self.0 >= 5 {
                    return true;
                }
            } else {
                self.0 = 0;
            }
        }
        false
    }
}

/// 状态机需要的外部 I/O
pub trait Wire {
    fn send(&mut self, bytes: &[u8]) -> impl Future<Output = AppResult<()>> + Send;
    /// 等待下一段输入；None 表示连接已断开；超时返回 Some(空)。
    /// 用户刚要求停下时也马上返回 Some(空)——是哪一种，接着问 [`Wire::stopped`]
    fn recv(&mut self, timeout: Duration) -> impl Future<Output = Option<Vec<u8>>> + Send;
    fn note(&mut self, n: Note);
    /// 用户有没有要求停下。传输期间会话的主循环停在传输上、不读键盘，所以由这里顺带去读
    fn stopped(&mut self) -> impl Future<Output = Option<Stop>> + Send;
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

/// 一次接收做到哪了（中途失败 / 被停下时，外面靠它说清楚、收拾没收完的那个文件）
#[derive(Default)]
struct Received {
    files: usize,
    bytes: u64,
    peer: Peer,
    /// 正在收的那个文件：(临时文件, 文件名)。收完改成正式的名字之后清空
    partial: Option<(PathBuf, String)>,
}

/// 接收：sz 发来的每个文件保存到 `dir`，已有同名文件的整个覆盖。
/// 每个文件先写到 `<名字>.qimen-part`，收完了才换成正式的名字：中途停下 / 断了的话，
/// 不会留下一个名字正常、内容只有一半的文件，原来的同名文件也还在
pub async fn receive<W: Wire>(
    wire: &mut W,
    initial: &[u8],
    asker: &dyn Asker,
    session_id: &str,
    default_dir: &Path,
) -> Outcome {
    let mut st = Received::default();
    let r = receive_inner(wire, initial, asker, session_id, default_dir, &mut st).await;
    let dropped = match st.partial.take() {
        Some((part, name)) => {
            let _ = tokio::fs::remove_file(&part).await;
            Some(name)
        }
        None => None,
    };
    let (mut message, leftover) = match r {
        Ok(o) if o.ok => return o,
        Ok(o) => (o.message, o.leftover),
        Err(e) => (e.to_string(), stop(wire, &e, &mut st.peer).await),
    };
    if st.files > 0 {
        message.push_str(&format!("。前面 {} 个文件已经收完", st.files));
    }
    if let Some(name) = dropped {
        message.push_str(&format!("{}没收完的「{name}」没有保留", if st.files > 0 { "；" } else { "。" }));
    }
    Outcome { ok: false, files: st.files, bytes: st.bytes, message, leftover }
}

/// 传输没做完：让对方也停下（发中止序列；是它自己中止的就不用说了——它的 sz / rz 已经不在了，
/// 再发过去只会落到 shell 的命令行上），然后等它真的停下来。返回之后属于 shell 的输出。
///
/// 对方要过一会儿才停——sz 这时候可能还在一个劲地发文件数据（路上的、它还没来得及看到中止的），
/// 这些字节要是当成终端的输出显示出来，就是一屏乱码，里面还可能带着改终端状态的控制序列。
/// 所以接着读：读到的东西里，传输数据不要，后面属于 shell 的输出（提示符等）交回去照常显示。
///
/// 什么时候算停下来了（对方停下时回不回一串 CAN，各个版本不一样，不能指望它——在真的 lrzsz 上看过）：
/// - 收到的东西停在一帧的结尾上（或者后面已经是 shell 的输出），又安静了一小会儿；
/// - 停在数据中间的，多半只是网络卡了一下：安静得久一点才算；
/// - 一个字节都没来：等这么久也就不等了（对方退出之后 shell 什么都没输出）。
async fn stop<W: Wire>(wire: &mut W, why: &AppError, peer: &mut Peer) -> Vec<u8> {
    wire.note(Note::Progress("正在停止传输…".into()));
    // （发的途中在别处发现对方中止了的，见 `ShellWire::send`）
    let gone = peer.gone || matches!(why, AppError::Ssh(m) if m == PEER_CANCELLED);
    if !gone {
        // 对方不读的话不能卡在这里
        let _ = tokio::time::timeout(Duration::from_secs(3), wire.send(ABORT)).await;
    }
    let seen = std::mem::take(&mut peer.last);
    let started = Instant::now();
    // 最近收到的。只留最后一段：更早的肯定是传输数据
    let mut recent: Vec<u8> = seen;
    // 对方已经不在了、手里又有它最后发来的东西：不用再等「停下之后的第一批数据」
    let mut got_any = gone && !recent.is_empty();
    let mut quiet = Duration::ZERO;
    loop {
        // 标签关了：不用等了，会话马上就要关。对方一直不停（没有理会中止）：不陪它了
        if wire.stopped().await == Some(Stop::Close) || started.elapsed() >= SETTLE_MAX {
            return Vec::new();
        }
        match wire.recv(SETTLE_STEP).await {
            None => return Vec::new(),
            Some(d) if d.is_empty() => {
                quiet += SETTLE_STEP;
                let (at, clean) = text_start(&recent);
                if (got_any && clean) || quiet >= SETTLE_QUIET {
                    return recent[at..].to_vec();
                }
            }
            Some(d) => {
                got_any = true;
                quiet = Duration::ZERO;
                recent.extend_from_slice(&d);
                if recent.len() > 2 * SETTLE_KEEP {
                    recent.drain(..recent.len() - SETTLE_KEEP);
                }
            }
        }
    }
}

const ZDLE: u8 = 0x18;
const XON: u8 = 0x11;

/// 跳过 n 个字节（解码之后的个数：被转义的字节前面多一个 ZDLE）
fn skip_escaped(t: &[u8], mut i: usize, n: usize) -> usize {
    for _ in 0..n {
        if t.get(i) == Some(&ZDLE) {
            i += 1;
        }
        i += 1;
    }
    i.min(t.len())
}

/// `i` 处的帧头（ZPAD 一两个 + ZDLE + A / B / C）
struct Header {
    end: usize,
    /// 帧的类型（读不出来是 None）
    kind: Option<u8>,
    /// 它后面的数据包用的校验是不是 CRC-32
    wide: bool,
}

fn header_at(t: &[u8], i: usize) -> Option<Header> {
    let pads = t.get(i..)?.iter().take_while(|&&b| b == b'*').count();
    if !(1..=2).contains(&pads) || t.get(i + pads) != Some(&ZDLE) {
        return None;
    }
    let body = i + pads + 2;
    let unescaped = |k: usize| match t.get(k) {
        Some(&ZDLE) => t.get(k + 1).map(|b| b ^ 0x40),
        b => b.copied(),
    };
    let (kind, end, wide) = match *t.get(i + pads + 1)? {
        // 十六进制的帧头：14 个十六进制字符，后面是回车换行，多数还跟一个 XON
        b'B' => {
            let hex = t[body.min(t.len())..].iter().take(14).take_while(|b| b.is_ascii_hexdigit()).count();
            let mut e = body + hex;
            for want in [[0x0d, 0x8d], [0x0a, 0x8a], [XON, XON]] {
                if t.get(e).is_some_and(|b| want.contains(b)) {
                    e += 1;
                }
            }
            let kind = t.get(body..body + 2).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
            (kind, e, false)
        }
        // 二进制的帧头：类型 1 + 内容 4 + 校验（A 是 2 个字节，C 是 4 个）
        b'A' => (unescaped(body), skip_escaped(t, body, 7), false),
        b'C' => (unescaped(body), skip_escaped(t, body, 9), true),
        _ => return None,
    };
    Some(Header { end: end.min(t.len()), kind, wide })
}

/// 中止之后收到的这一段里，shell 的输出从哪开始（前面的是传输数据，不要）；
/// 以及这一段是不是停在了一帧的结尾上（false = 停在数据中间，后面可能还有）。
///
/// 传输数据的样子：数据一直到「包结束」（ZDLE + h / i / j / k，后面是校验，k 后面还有一个 XON），
/// 一帧结束之后要么是下一个帧头，要么是对方的中止应答（一串 CAN 加退格），要么就没有了。
/// shell 的输出里不会有 ZDLE（0x18），所以最后一个包结束之前的都是传输数据
fn text_start(t: &[u8]) -> (usize, bool) {
    let mut i = 0;
    let mut clean = true;
    let last_end = (0..t.len().saturating_sub(1)).rev().find(|&k| t[k] == ZDLE && matches!(t[k + 1], b'h'..=b'k'));
    if let Some(p) = last_end {
        let kind = t[p + 1];
        // 校验是几个字节：k 后面跟着 XON，靠它认；认不出来看前面最近的帧头是哪一种，没有帧头按 CRC-32
        let wide = (0..p).rev().find_map(|k| header_at(t, k)).is_none_or(|h| h.wide);
        let (c32, c16) = (skip_escaped(t, p + 2, 4), skip_escaped(t, p + 2, 2));
        i = match (kind, t.get(c32) == Some(&XON), t.get(c16) == Some(&XON)) {
            (b'k', true, _) => c32 + 1,
            (b'k', false, true) => c16 + 1,
            _ if wide => c32,
            _ => c16,
        };
        // i / j：这一帧还没完，后面应该还有数据
        clean = matches!(kind, b'h' | b'k');
    }
    loop {
        if let Some(h) = header_at(t, i) {
            // ZRQINIT 只在一次新的 sz 开头才有（`sz a; sz b`）：从这里起留着，会话会照常接手
            if h.kind == Some(0) {
                break;
            }
            // 后面跟着数据包的几种帧（ZSINIT、ZFILE、ZDATA、ZCOMMAND、ZSTDERR）：数据还没来
            (i, clean) = (h.end, !matches!(h.kind, Some(2 | 4 | 10 | 18 | 19)));
            continue;
        }
        // 对方的中止应答：一串 CAN，后面跟着退格
        let cans = t[i..].iter().take_while(|&&b| b == ZDLE).count();
        if cans >= 2 {
            i += cans;
            i += t[i..].iter().take_while(|&&b| b == 0x08).count();
            clean = true;
            continue;
        }
        if t.get(i) == Some(&XON) {
            i += 1;
            continue;
        }
        // 往后还有 ZDLE：到它为止都不是给人看的（半个数据包、中止应答）。
        // 但前面隔着文字的 rz / sz 开头不算——那是下一次传输
        let rest = &t[i..];
        let next = [ZRQINIT_MARK, ZRINIT_MARK].iter().filter_map(|m| find(rest, m)).filter(|&m| m > 0).min();
        match rest[..next.unwrap_or(rest.len())].iter().rposition(|&b| b == ZDLE) {
            None => break,
            Some(k) => {
                let at = i + k;
                if at > 0 && t[at - 1] == ZDLE {
                    // 一串 CAN 的最后一个
                    i = at + 1;
                    i += t[i..].iter().take_while(|&&b| b == 0x08).count();
                    clean = true;
                } else {
                    i = (at + 2).min(t.len());
                    clean = false;
                }
            }
        }
    }
    (i, clean)
}

/// 对方中止之后，同一个数据包里跟在后面的：去掉开头剩下的 CAN、退格和传输数据，其余的是 shell 的输出
fn after_cancel(rest: &[u8]) -> Vec<u8> {
    let skip = rest.iter().take_while(|b| matches!(b, 0x18 | 0x08)).count();
    let rest = &rest[skip..];
    rest[text_start(rest).0..].to_vec()
}

/// 等对方数据时带着的状态
#[derive(Default)]
struct Peer {
    /// 连着几轮没等到
    idle: u32,
    watch: CancelWatch,
    /// 对方不在了（它自己中止了，或者发来的已经不是传输数据）：收尾时不用再给它发中止序列
    gone: bool,
    /// 对方最近发来的东西。传输没做完就停下时，从里面挑出已经属于 shell 的输出显示出来
    /// （对方的 sz / rz 自己没了的时候，它后面跟着的就是 shell 说的话和提示符）。
    /// 收文件时是最近的一段（不管是什么）；发文件时是状态机没有因此往前走的那些
    last: Vec<u8>,
    /// 我们是发文件的一方
    sending: bool,
    /// 发送时：从什么时候起对方发来了东西（流控字符不算）、状态机却没有往前走。
    /// 正常的时候它只发确认，一到手状态机就往前走了（见 [`Peer::progressed`]）
    talking_since: Option<tokio::time::Instant>,
}

impl Peer {
    /// 状态机往前走了（对方的确认到了）：前面记的都不算
    fn progressed(&mut self) {
        if self.talking_since.take().is_some() {
            self.last.clear();
        }
    }
}

/// 终端的流控字符（XON / XOFF，带不带最高位）。rz 收文件时终端开着流控，数据来得快就一直往回发这个
fn is_flow_control(b: u8) -> bool {
    matches!(b & 0x7f, 0x11 | 0x13)
}

/// 对方发来的这一段里，有没有既不是流控字符、也不是协议帧头的东西（文字、杂七杂八的字节）。
/// 帧头不算：它重复发一遍开场白（状态机不会因此往前走）之后慢一点才回下一句，是正常的
fn has_chatter(d: &[u8]) -> bool {
    let mut i = 0;
    while i < d.len() {
        if is_flow_control(d[i]) {
            i += 1;
            continue;
        }
        match header_at(d, i) {
            Some(h) if h.end > i => i = h.end,
            _ => return true,
        }
    }
    false
}

/// 发送时对方不确认、发来的又不是传输数据
const PEER_GONE: &str = "传输中断：对方发来的不是传输数据，也不再确认（它的 rz 可能已经退出了）";

/// 等对方的下一段数据。Ok(None) = 这一轮没等到（调用方让状态机把上一帧重发一遍）
async fn incoming<W: Wire>(wire: &mut W, peer: &mut Peer) -> AppResult<Option<Vec<u8>>> {
    // 对方的 rz 中途没了、又没有说一声（被结束时它一个字都不发就退出了——在真的 lrzsz 上看到的）：
    // 之后来的是 shell 的输出，状态机把它们当杂音一个个跳过。原来的结果是干等一分钟才说「对方长时间无响应」
    let mut wait = IDLE_TIMEOUT;
    if let Some(since) = peer.talking_since {
        let left = JUNK_PATIENCE.saturating_sub(since.elapsed());
        if left.is_zero() {
            peer.gone = true;
            return Err(AppError::Ssh(PEER_GONE.into()));
        }
        wait = wait.min(left);
    }
    match wire.recv(wait).await {
        None => Err(AppError::Ssh("传输中连接断开".into())),
        Some(d) if d.is_empty() => {
            // 不是没等到，是用户要停下
            if wire.stopped().await.is_some() {
                return Err(AppError::Cancelled);
            }
            // 只是「不是传输数据」的那个时限到了：回到上面去报
            if wait < IDLE_TIMEOUT {
                return Box::pin(incoming(wire, peer)).await;
            }
            peer.idle += 1;
            if peer.idle >= MAX_IDLE_TIMEOUTS {
                return Err(AppError::Timeout("对方长时间无响应，传输已取消".into()));
            }
            Ok(None)
        }
        Some(d) => {
            peer.idle = 0;
            // 对方不传了（它的 sz / rz 被结束、磁盘满了自己退出…）：退出之前它会发一串 CAN。
            // 状态机不认这个（它只认成帧的中止），原来的结果是：发文件时把对方后面的输出一直当成杂音跳过，
            // 等满一分钟才说「对方长时间无响应」——这一分钟里发过去的东西都落在 shell 手里
            if peer.watch.saw_cancel(&d) {
                peer.gone = true;
                peer.last.extend_from_slice(&d);
                return Err(AppError::Ssh(PEER_CANCELLED.into()));
            }
            let chatter = peer.sending && has_chatter(&d);
            if chatter {
                peer.talking_since.get_or_insert_with(tokio::time::Instant::now);
            }
            if chatter || !peer.sending {
                peer.last.extend_from_slice(&d);
                if peer.last.len() > 2 * JUNK_KEEP {
                    peer.last.drain(..peer.last.len() - JUNK_KEEP);
                }
            }
            Ok(Some(d))
        }
    }
}

/// 问用户（存到哪 / 传哪些文件）。等回答的时候标签关了就不等了——
/// 原来要等满提问的 3 分钟，这期间会话一直连着
async fn ask<W: Wire>(wire: &mut W, asker: &dyn Asker, session_id: &str, prompt: Prompt) -> AppResult<Answer> {
    let answer = asker.ask(session_id, prompt);
    tokio::pin!(answer);
    loop {
        tokio::select! {
            r = &mut answer => return r,
            _ = tokio::time::sleep(ASK_POLL) => {
                if wire.stopped().await == Some(Stop::Close) {
                    return Err(AppError::Cancelled);
                }
            }
        }
    }
}

/// 接收端的状态机。告诉对方「可以一直发、不用等确认」（缓冲长度报 0、带 CANOVIO）。
/// 库默认的写法（`Receiver::new()`）报的是「我只有 1KB 的缓冲」：lrzsz 的 sz 于是每发 1KB 就停下来等一次确认——
/// 每 1KB 一个来回，网络延迟 30 毫秒时一秒只有三十几 KB。我们是在 SSH 上收的（不丢字节、自带流控），
/// 收到就写盘，没有理由让它等
fn receiver() -> AppResult<Receiver> {
    Receiver::with_flow_control(0, true).map_err(zerr)
}

async fn receive_inner<W: Wire>(
    wire: &mut W,
    initial: &[u8],
    asker: &dyn Asker,
    session_id: &str,
    default_dir: &Path,
    st: &mut Received,
) -> AppResult<Outcome> {
    let mut rx = receiver()?;
    rx.set_manual_file_accept(true);
    let mut dir: Option<PathBuf> = None;
    let mut file: Option<tokio::fs::File> = None;
    let mut cur_name = String::new();
    let mut cur_path = PathBuf::new();
    let mut cur_total = 0u64;
    let mut cur_done = 0u64;
    let mut started = Instant::now();
    let mut inbox: Vec<u8> = initial.to_vec();
    let mut last_progress = Instant::now();

    loop {
        // 用户按了 Ctrl+C / 关了标签：不传了（外面会通知对方、收拾没收完的文件）
        if wire.stopped().await.is_some() {
            return Err(AppError::Cancelled);
        }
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
                    let prompt = Prompt::ZmodemReceive {
                        file_name: name.clone(),
                        size: total,
                        default_dir: default_dir.to_string_lossy().into_owned(),
                    };
                    match ask(wire, asker, session_id, prompt).await? {
                        Answer::Text { value, .. } if !value.is_empty() => dir = Some(PathBuf::from(value.as_str())),
                        _ => return Err(AppError::Cancelled),
                    }
                }
                let d = dir.clone().unwrap();
                tokio::fs::create_dir_all(&d).await?;
                let path = d.join(&name);
                // 已有同名文件：整个重新接收、覆盖，不续传。
                // 原来「本地那个比较小就接在它后面收」——只比了大小：文件夹里放着旧版本的同名文件时，
                // 得到的是「旧文件的开头 + 新文件的后半截」，不报错，文件是坏的（和 SFTP 的续传是同一个毛病）
                let existed = tokio::fs::metadata(&path).await.is_ok();
                // 先写到临时的名字上，收完了再换过去
                let part = d.join(format!("{name}{PART_SUFFIX}"));
                let f = tokio::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&part).await?;
                st.partial = Some((part, name.clone()));
                file = Some(f);
                cur_name = name.clone();
                cur_total = total;
                cur_done = 0;
                started = Instant::now();
                wire.note(Note::Line(format!(
                    "接收 {name}（{}）→ {}{}{}",
                    human(total),
                    path.display(),
                    if existed { "，覆盖已有的同名文件" } else { "" },
                    if st.files == 0 { STOP_HINT } else { "" }
                )));
                cur_path = path;
                rx.accept_file_at(0).map_err(zerr)?;
            }
            Action::Event(Event::FileCompleted) => {
                if let Some(mut f) = file.take() {
                    f.flush().await?;
                }
                // 收完了，换成正式的名字（文件已经关了：Windows 上开着的文件改不了名）
                if let Some((part, _)) = &st.partial {
                    tokio::fs::rename(part, &cur_path).await?;
                }
                st.partial = None;
                wire.note(Note::Progress(progress_line(
                    &cur_name,
                    cur_total.max(cur_done),
                    cur_total.max(cur_done),
                    started,
                )));
                wire.note(Note::Line(String::new()));
                st.files += 1;
                st.bytes += cur_done;
            }
            Action::Event(Event::SessionCompleted) => {
                drain_outgoing(wire, |p| rx.poll_wire(p)).await?;
                return Ok(Outcome {
                    ok: true,
                    files: st.files,
                    bytes: st.bytes,
                    message: format!("接收完成：{} 个文件，{}", st.files, human(st.bytes)),
                    leftover: Vec::new(),
                });
            }
            Action::Event(Event::Aborted) => {
                drain_outgoing(wire, |p| rx.poll_wire(p)).await?;
                return Ok(Outcome {
                    ok: false,
                    files: st.files,
                    bytes: st.bytes,
                    message: "传输被对方中止".into(),
                    leftover: after_cancel(&inbox),
                });
            }
            Action::Event(_) => {}
            Action::Idle => {
                if inbox.is_empty() {
                    match incoming(wire, &mut st.peer).await? {
                        None => {
                            rx.timeout().map_err(zerr)?;
                            continue;
                        }
                        Some(d) => inbox = d,
                    }
                }
                let n = rx.submit_wire(&inbox).map_err(garbled)?;
                inbox.drain(..n);
                if n == 0 && !inbox.is_empty() {
                    // 半个帧：等更多字节再解析，避免空转
                    match incoming(wire, &mut st.peer).await? {
                        None => rx.timeout().map_err(zerr)?,
                        Some(d) => inbox.extend_from_slice(&d),
                    }
                }
            }
            other => return Err(AppError::Internal(format!("ZMODEM 接收状态异常：{other:?}"))),
        }
    }
}

/// 发送端的状态机。库默认每发 10 个数据包（10KB）就停下来等对方确认一次——每 10KB 一个来回，
/// 网络延迟 30 毫秒时一秒只有三百多 KB。我们是在 SSH 上发的（不丢字节、自带流控），用不着这么勤：
/// 改成每 [`SEND_WINDOW`] 个数据包等一次。不改成完全不等：万一对方的 rz 中途没了又没有说一声，
/// 我们发过去的文件内容会被 shell 当成输入——等确认的那一下能发现对方不在了，及时停下来。
/// （能这么改的前提是发的时候一直在收对方的输出，见 `ShellWire::send`：不然整条连接会卡死）
fn sender() -> AppResult<Sender> {
    let mut tx = Sender::new().map_err(zerr)?;
    tx.set_streaming_window(send_window());
    Ok(tx)
}

fn send_window() -> usize {
    #[cfg(test)]
    {
        let forced = TEST_SEND_WINDOW.load(std::sync::atomic::Ordering::SeqCst);
        if forced > 0 {
            return forced;
        }
    }
    SEND_WINDOW
}

/// 测试用：换一个发送窗口（0 = 用正式的）。集成测试拿很大的窗口去验证「一边发一边收」——
/// 不这么做的话，窗口一大整条连接就卡死
#[cfg(test)]
pub(super) static TEST_SEND_WINDOW: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 一次发送做到哪了
#[derive(Default)]
struct Sent {
    files: usize,
    bytes: u64,
    peer: Peer,
    /// 正在发的那个文件的名字（发完清空）
    current: Option<String>,
}

/// 发送：把用户选择的本地文件交给远端 rz
pub async fn send<W: Wire>(wire: &mut W, initial: &[u8], asker: &dyn Asker, session_id: &str) -> Outcome {
    let mut st = Sent::default();
    let (mut message, leftover) = match send_inner(wire, initial, asker, session_id, &mut st).await {
        Ok(o) if o.ok => return o,
        Ok(o) => (o.message, o.leftover),
        Err(e) => (e.to_string(), stop(wire, &e, &mut st.peer).await),
    };
    if st.files > 0 {
        message.push_str(&format!("。前面 {} 个文件已经传完", st.files));
    }
    // 收了一半的文件，老版本的 rz（各发行版自带的 0.12.x）留在那里不删，新版本才会自己删掉：
    // 说一声，免得半个文件被当成完整的用
    if let Some(name) = st.current {
        message.push_str(&format!(
            "{}服务器上可能留着没传完的「{name}」，看一眼，有的话删掉或者重新传",
            if st.files > 0 { "；" } else { "。" }
        ));
    }
    Outcome { ok: false, files: st.files, bytes: st.bytes, message, leftover }
}

async fn send_inner<W: Wire>(
    wire: &mut W,
    initial: &[u8],
    asker: &dyn Asker,
    session_id: &str,
    st: &mut Sent,
) -> AppResult<Outcome> {
    let paths: Vec<PathBuf> = match ask(wire, asker, session_id, Prompt::ZmodemSend).await? {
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

    let mut tx = sender()?;
    st.peer.sending = true;
    let mut inbox: Vec<u8> = initial.to_vec();
    let mut file: Option<tokio::fs::File> = None;
    let mut cur_name = String::new();
    let mut cur_total = 0u64;
    let mut started = Instant::now();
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
        wire.note(Note::Line(format!("发送 {cur_name}（{}）{STOP_HINT}", human(len))));
    }

    loop {
        // 用户按了 Ctrl+C / 关了标签：不传了。发文件时状态机很少停下来等对方，所以每一轮都看一眼
        if wire.stopped().await.is_some() {
            return Err(AppError::Cancelled);
        }
        let action = tx.poll();
        // 状态机有事可做 = 对方的确认到了、它往前走了
        if !matches!(action, Action::Idle) {
            st.peer.progressed();
        }
        match action {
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
                // 这个文件的数据开始往外发了：从现在起中途停下，服务器上会留着半个
                if st.current.is_none() {
                    st.current = Some(cur_name.clone());
                }
                if last_progress.elapsed() >= Duration::from_millis(200) {
                    last_progress = Instant::now();
                    wire.note(Note::Progress(progress_line(&cur_name, off + n as u64, cur_total, started)));
                }
            }
            Action::Event(Event::FileCompleted) => {
                wire.note(Note::Progress(progress_line(&cur_name, cur_total, cur_total, started)));
                wire.note(Note::Line(String::new()));
                st.files += 1;
                st.bytes += cur_total;
                st.current = None;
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
                    files: st.files,
                    bytes: st.bytes,
                    message: format!("发送完成：{} 个文件，{}", st.files, human(st.bytes)),
                    leftover: Vec::new(),
                });
            }
            Action::Event(Event::Aborted) => {
                drain_outgoing(wire, |p| tx.poll_wire(p)).await?;
                return Ok(Outcome {
                    ok: false,
                    files: st.files,
                    bytes: st.bytes,
                    message: "传输被对方中止".into(),
                    leftover: after_cancel(&inbox),
                });
            }
            Action::Event(_) => {}
            Action::Idle => {
                if inbox.is_empty() {
                    match incoming(wire, &mut st.peer).await? {
                        None => {
                            tx.timeout().map_err(zerr)?;
                            continue;
                        }
                        Some(d) => inbox = d,
                    }
                }
                let n = tx.submit_wire(&inbox).map_err(garbled)?;
                inbox.drain(..n);
                if n == 0 && !inbox.is_empty() {
                    match incoming(wire, &mut st.peer).await? {
                        None => tx.timeout().map_err(zerr)?,
                        Some(d) => inbox.extend_from_slice(&d),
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

/// 对方发来的东西状态机不认。多半是对方的 sz / rz 已经不在了（被结束、被挂起），shell 的输出混进来了
fn garbled(e: zmodem2::Error) -> AppError {
    // 库的错误名不给用户看（常见的是 OutOfMemory：它的缓冲被杂七杂八的字节塞满了，不是内存不够）
    tracing::debug!("ZMODEM：对方发来的数据状态机不认：{e:?}");
    AppError::Ssh(GARBLED.into())
}

/// 收发途中对方发来的东西状态机不认
pub const GARBLED: &str = "传输中断：对方发来的不是传输数据（它的 sz / rz 可能已经退出了）";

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
    fn what_arrives_after_we_abort_is_split_into_transfer_data_and_shell_output() {
        let split = |t: &[u8]| {
            let (at, clean) = text_start(t);
            (String::from_utf8_lossy(&t[at..]).into_owned(), clean)
        };
        // 只有 shell 的输出（对方什么传输数据都没再发）
        assert_eq!(split(b"SZ_EXIT=128\r\n$ "), ("SZ_EXIT=128\r\n$ ".into(), true));
        assert_eq!(split(b""), (String::new(), true));
        // 照真的 lrzsz 0.13 抓下来的样子：路上的最后一帧（ZDATA 帧头，位置里有一个转义的字节；
        // 一个数据包，k 结尾、4 字节校验、XON），没有中止应答，后面直接是 shell 的输出
        let mut real = b"*\x18C\x0a\x00\x70\x18Q\x00\x1c\xe2\xf7\xa7".to_vec();
        real.extend_from_slice(&[0u8; 1024]);
        real.extend_from_slice(b"\x18k=\xef[\xd4\x11SZ_EXIT=128\r\n% ");
        assert_eq!(split(&real), ("SZ_EXIT=128\r\n% ".into(), true));
        // 一路发下来的数据（从一个包的中间开始，i 结尾：后面还有），然后是对方的中止应答（一串 CAN 加退格）
        let mut stream = vec![7u8; 300];
        stream.extend_from_slice(b"\x18icrc4aaaa\x18Xaa\x18i\x18Prc4");
        stream.extend_from_slice(&[0x18; 10]);
        stream.extend_from_slice(&[0x08; 10]);
        stream.extend_from_slice(b"prompt> ");
        assert_eq!(split(&stream), ("prompt> ".into(), true));
        // 停在数据中间（后面还有包没到）：不能算停稳了
        assert!(!split(&stream[..312]).1);
        assert!(!split(b"*\x18C\x0a\x00\x00\x00\x00crc4").1, "只到了帧头，数据还没来");
        assert!(!split(b"aaaa\x18icrc4bbbb\x18icrc4").1);
        // 一帧结束（h）之后跟着一个 ZEOF 帧头；校验里有转义的字节
        assert_eq!(split(b"dd\x18h\x18P\x01\x02\x03*\x18C\x0b\x00\x00\x10\x00abcd$ ls\r\n"), ("$ ls\r\n".into(), true));
        // 16 位校验：k 后面的 XON 认出校验是 2 个字节；没有 XON 的看帧头（A）
        assert_eq!(split(b"data\x18kc2\x11ok\r\n").0, "ok\r\n");
        assert_eq!(split(b"*\x18A\x0a\x00\x00\x00\x00c2data\x18hc2ok\r\n").0, "ok\r\n");
        // 十六进制的帧头（rz 最后说的一句）
        assert_eq!(split(b"**\x18B0900000000a87c\r\x8a\x11done\r\n"), ("done\r\n".into(), true));
        // 认不出来的半截：到最后一个 ZDLE 为止都不要，也不算停稳
        assert_eq!(split(b"\x01\x02\x18Q\x03tail"), ("\x03tail".into(), false));
        // 后面又是一次 sz 的开头：留着，会话照常接手下一次传输
        let again = b"**\x18B00000000000000\r\x8a\x11";
        let mut twice = b"junk\x18hcrc4$ sz b\r\n".to_vec();
        twice.extend_from_slice(again);
        assert_eq!(&twice[text_start(&twice).0..], [b"$ sz b\r\n".as_slice(), again].concat());
        let mut direct = b"junk\x18kcrc4\x11".to_vec();
        direct.extend_from_slice(again);
        assert_eq!(&direct[text_start(&direct).0..], again);
        // 对方中止的那一包里剩下的 CAN 和退格
        assert_eq!(after_cancel(b"\x18\x18\x18\x08\x08\x08$ "), b"$ ");
        // 对方自己中止（rz / sz 被结束）时收到的那一段：前面可能还有没发完的数据，然后是它的中止序列、它说的话、提示符
        let mut died = b"dd\x18icrc4".to_vec();
        died.extend_from_slice(&[0x18; 10]);
        died.extend_from_slice(&[0x08; 10]);
        died.extend_from_slice(b"rz: caught signal 15; exiting\r\n$ ");
        assert_eq!(split(&died), ("rz: caught signal 15; exiting\r\n$ ".into(), true));
    }

    #[test]
    fn the_receiver_tells_the_sender_to_stream_without_waiting_for_acks() {
        let mut rx = receiver().unwrap();
        let Action::WriteWire(first) = rx.poll() else { panic!("一开始应该先发 ZRINIT") };
        // 十六进制的 ZRINIT：类型 01，缓冲长度 0000（= 不用等确认），标志 23（全双工 + 边收边写盘 + CRC-32）——
        // 和 lrzsz 的 rz 自己报的一模一样。缓冲长度不是 0 的话 sz 每发这么多就停下来等一次确认
        assert!(first.starts_with(b"**\x18B0100000023"), "{:?}", String::from_utf8_lossy(first));
    }

    #[test]
    fn the_sender_does_not_stop_for_an_ack_every_few_kilobytes() {
        // rz 报的能力（缓冲长度 0 + 边收边写盘）和它对「从哪开始发」的回答，都是 lrzsz 的原话
        const ZRINIT: &[u8] = b"**\x18B0100000023be50\r\x8a\x11";
        const ZRPOS: &[u8] = b"**\x18B0900000000a87c\r\x8a\x11";
        let size = 50 * 1024u32;
        let mut tx = sender().unwrap();
        tx.start_file(FileInfo::new(b"big.bin", Some(Position::new(size)))).unwrap();
        tx.finish().unwrap();
        let (mut fed, mut read, mut waits_mid_file) = (0, 0u32, 0);
        let mut inbox: Vec<u8> = Vec::new();
        for _ in 0..100_000 {
            match tx.poll() {
                Action::WriteWire(b) => {
                    let n = b.len();
                    tx.wire_written(n);
                }
                Action::ReadFile { max_len, .. } => {
                    let n = max_len.min((size - read) as usize);
                    tx.submit_file(&vec![0u8; n]).unwrap();
                    read += n as u32;
                }
                // 停下来等对方：握手的两次（ZRINIT、ZRPOS）之后，文件发完之前不应该再有
                Action::Idle => {
                    if inbox.is_empty() {
                        match fed {
                            0 => inbox = ZRINIT.to_vec(),
                            1 => inbox = ZRPOS.to_vec(),
                            _ => {
                                waits_mid_file += u32::from(read < size);
                                break;
                            }
                        }
                        fed += 1;
                    }
                    let n = tx.submit_wire(&inbox).unwrap();
                    inbox.drain(..n);
                    // 帧头后面的回车换行
                    if n == 0 {
                        inbox.clear();
                    }
                }
                Action::Event(_) => {}
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(read, size, "整个文件应该都交出去了");
        assert_eq!(waits_mid_file, 0, "发到一半不应该停下来等确认（库默认每 10KB 等一次）");
    }

    #[test]
    fn the_peers_cancel_sequence_is_spotted_even_when_split_across_chunks() {
        let mut w = CancelWatch::default();
        // 终端的流控字符、对方的应答（里面有单个的 ZDLE）：不是中止
        assert!(!w.saw_cancel(b"\x11\x13\x11\x13"));
        assert!(!w.saw_cancel(b"**\x18B0900000000a87c\r\x8a\x11"));
        assert!(!w.saw_cancel(b"\x18\x18\x18\x18x\x18\x18\x18\x18"), "中间断开的不算");
        // 一串 CAN 拆在两段里
        let mut w = CancelWatch::default();
        assert!(!w.saw_cancel(b"rz: \x18\x18\x18"));
        assert!(w.saw_cancel(b"\x18\x18\x18\x18\x08\x08"));
        // lrzsz 的原样：10 个 CAN 加 10 个退格
        assert!(CancelWatch::default().saw_cancel(&[[0x18u8; 10], [0x08u8; 10]].concat()));
    }

    #[test]
    fn flow_control_bytes_and_protocol_headers_are_not_the_peer_chattering() {
        assert!([0x11u8, 0x13, 0x91, 0x93].iter().all(|&b| is_flow_control(b)));
        assert!(!b"*\x18B0\r\n$ \x07\x00\x10\x12".iter().any(|&b| is_flow_control(b)));
        // 终端的流控字符、rz 的开场白和确认（lrzsz 的原话，后面带着回车换行和 XON）
        assert!(!has_chatter(b"\x13\x11\x13\x11\x93\x91"));
        assert!(!has_chatter(b"**\x18B0100000027fed4\r\x8a\x11"));
        assert!(!has_chatter(b"\x13\x11**\x18B03000004002216\r\x8a\x11\x13**\x18B0900000000a87c\r\x8a\x11"));
        assert!(!has_chatter(b""));
        // 文字、提示符、响铃：不是协议的东西
        assert!(has_chatter(b"RZ_EXIT=143\r\n$ "));
        assert!(has_chatter(b"\x07"));
        assert!(has_chatter(b"**\x18B03000004002216\r\x8a\x11\rBytes received: 1234"));
    }

    // ---- 不走网络的假 rz：用同一个库的接收端状态机当对方，直接和我们的发送流程对接 ----

    use std::collections::VecDeque;

    use zeroize::Zeroizing;

    use crate::ssh::prompt::testing::ScriptedAsker;

    struct FakeRz {
        rx: Receiver,
        /// 它说了、我们还没读的（多久之后才到, 内容）
        to_us: VecDeque<(Duration, Vec<u8>)>,
        /// 它收下来的文件内容
        got: Vec<u8>,
        /// 收到这么多之后它就没了
        dies_at: Option<usize>,
        /// 它没了之后来的东西（shell 的输出，或者它临走前的中止序列）
        last_words: Vec<u8>,
        dead: bool,
        /// 它没了之后我们又发过去的
        sent_after_death: Vec<u8>,
        /// 每次确认之前先打一段进度文字（`rz -vv`），确认本身晚这么久才到
        chatter: Option<(&'static [u8], Duration)>,
        notes: Vec<String>,
    }

    impl FakeRz {
        /// 返回假 rz 和它的开场白（ZRINIT：会话就是从检测到它开始的）
        fn new() -> (Self, Vec<u8>) {
            let mut rz = Self {
                rx: Receiver::with_flow_control(0, true).unwrap(),
                to_us: VecDeque::new(),
                got: Vec::new(),
                dies_at: None,
                last_words: Vec::new(),
                dead: false,
                sent_after_death: Vec::new(),
                chatter: None,
                notes: Vec::new(),
            };
            rz.pump();
            let hello = rz.to_us.pop_front().expect("接收端一开始应该先发 ZRINIT").1;
            (rz, hello)
        }

        /// 把状态机手头的事做完
        fn pump(&mut self) {
            loop {
                match self.rx.poll() {
                    Action::WriteWire(b) => {
                        let b = b.to_vec();
                        self.rx.wire_written(b.len());
                        let delay = match self.chatter {
                            Some((text, delay)) => {
                                self.to_us.push_back((Duration::ZERO, text.to_vec()));
                                delay
                            }
                            None => Duration::ZERO,
                        };
                        self.to_us.push_back((delay, b));
                    }
                    Action::WriteFile(d) => {
                        let n = d.len();
                        self.got.extend_from_slice(d);
                        self.rx.file_written(n).unwrap();
                    }
                    Action::Event(_) => {}
                    Action::Idle => break,
                    other => panic!("{other:?}"),
                }
            }
        }
    }

    impl Wire for FakeRz {
        async fn send(&mut self, bytes: &[u8]) -> AppResult<()> {
            if self.dead {
                self.sent_after_death.extend_from_slice(bytes);
                return Ok(());
            }
            let mut rest = bytes;
            while !rest.is_empty() {
                let n = self.rx.submit_wire(rest).expect("我们发过去的应该是合法的协议数据");
                rest = &rest[n..];
                self.pump();
                if self.dies_at.is_some_and(|at| self.got.len() >= at) {
                    // 没了：还没读走的确认作废，之后来的是 shell 的输出
                    self.dead = true;
                    self.to_us.clear();
                    self.to_us.push_back((Duration::ZERO, self.last_words.clone()));
                    self.sent_after_death.extend_from_slice(rest);
                    break;
                }
                assert!(n > 0 || rest.is_empty(), "接收端的状态机不往前走了");
            }
            Ok(())
        }

        async fn recv(&mut self, timeout: Duration) -> Option<Vec<u8>> {
            match self.to_us.front_mut() {
                Some((delay, _)) if *delay <= timeout => {
                    tokio::time::sleep(*delay).await;
                    self.to_us.pop_front().map(|m| m.1)
                }
                waiting => {
                    if let Some((delay, _)) = waiting {
                        *delay -= timeout;
                    }
                    tokio::time::sleep(timeout).await;
                    Some(Vec::new())
                }
            }
        }

        fn note(&mut self, n: Note) {
            let (Note::Line(s) | Note::Progress(s)) = n;
            self.notes.push(s);
        }

        async fn stopped(&mut self) -> Option<Stop> {
            None
        }
    }

    /// 一个要上传的文件（内容各处不同，里面有需要转义的字节）
    fn upload_file(len: usize) -> (tempfile::TempDir, PathBuf, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("up.bin");
        let data: Vec<u8> = (0..len as u32).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8).collect();
        std::fs::write(&path, &data).unwrap();
        (dir, path, data)
    }

    async fn upload(rz: &mut FakeRz, hello: &[u8], path: &Path) -> Outcome {
        let asker = ScriptedAsker::new(vec![Answer::Texts { values: vec![Zeroizing::new(path.to_string_lossy().into_owned())] }]);
        send(rz, hello, &asker, "test").await
    }

    fn has_cancel(bytes: &[u8]) -> bool {
        CancelWatch::default().saw_cancel(bytes)
    }

    #[tokio::test(start_paused = true)]
    async fn an_upload_through_the_engine_arrives_whole() {
        let (_dir, path, data) = upload_file(300 * 1024 + 7);
        let (mut rz, hello) = FakeRz::new();
        let out = upload(&mut rz, &hello, &path).await;
        assert!(out.ok, "{}", out.message);
        assert_eq!((out.files, out.bytes), (1, data.len() as u64));
        assert!(rz.got == data, "对方收到的内容应该和文件一样");
        assert!(rz.notes[0].contains("按 Ctrl+C 取消"), "{:?}", rz.notes);
    }

    #[tokio::test(start_paused = true)]
    async fn when_rz_vanishes_without_a_word_the_upload_stops_soon_and_little_more_is_sent() {
        let (_dir, path, _) = upload_file(600 * 1024);
        let (mut rz, hello) = FakeRz::new();
        // 收到 100KB 的时候它被结束了，一个字都没说；之后来的是 shell 的输出
        rz.dies_at = Some(100 * 1024);
        rz.last_words = b"RZ_EXIT=143\r\n$ ".to_vec();
        let t0 = tokio::time::Instant::now();
        let out = upload(&mut rz, &hello, &path).await;
        assert!(!out.ok);
        assert_eq!(out.message, format!("{PEER_GONE}。服务器上可能留着没传完的「up.bin」，看一眼，有的话删掉或者重新传"));
        // 原来：把 shell 的输出当杂音跳过，等满一分钟才说「对方长时间无响应」
        assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
        // 它没了之后我们还发过去的：最多一个窗口（这些字节落在了 shell 手里，所以窗口不能放得很大）。
        // 也没有再给它发中止序列（它已经不在了，发过去只会落到命令行上）
        assert!(rz.sent_after_death.len() <= 70 * 1024, "{}", rz.sent_after_death.len());
        assert!(!has_cancel(&rz.sent_after_death));
        // shell 说的话没有被吞掉：交回去照常显示
        assert_eq!(out.leftover, b"RZ_EXIT=143\r\n$ ");
        assert!(rz.notes.iter().any(|n| n == "正在停止传输…"), "{:?}", rz.notes);
    }

    #[tokio::test(start_paused = true)]
    async fn when_rz_cancels_the_upload_stops_at_once() {
        let (_dir, path, _) = upload_file(600 * 1024);
        let (mut rz, hello) = FakeRz::new();
        // 它自己中止了（磁盘满了、被结束时来得及说的版本）：一串 CAN 加退格，然后是它的话和提示符
        rz.dies_at = Some(100 * 1024);
        rz.last_words = [&[0x18u8; 10][..], &[0x08u8; 10][..], b"rz: caught signal 15; exiting\r\n$ "].concat();
        let t0 = tokio::time::Instant::now();
        let out = upload(&mut rz, &hello, &path).await;
        assert!(!out.ok);
        assert_eq!(out.message, format!("{PEER_CANCELLED}。服务器上可能留着没传完的「up.bin」，看一眼，有的话删掉或者重新传"));
        // 认出来就停，不用等
        assert!(t0.elapsed() < Duration::from_secs(4), "{:?}", t0.elapsed());
        assert!(!has_cancel(&rz.sent_after_death), "对方已经中止了，不用再给它发中止序列");
        assert_eq!(out.leftover, b"rz: caught signal 15; exiting\r\n$ ");
    }

    #[tokio::test(start_paused = true)]
    async fn a_talkative_but_healthy_rz_is_not_taken_for_a_dead_one() {
        let (_dir, path, data) = upload_file(300 * 1024);
        let (mut rz, hello) = FakeRz::new();
        // `rz -vv`：每次确认之前先打一段进度文字，确认本身过 4 秒才到（慢的磁盘）。
        // 文字不是传输数据，但确认一直在来——不能当成「对方没了」
        rz.chatter = Some((b"\rBytes received:  123456/ 307200   BPS:51234 ETA 00:03  ", Duration::from_secs(4)));
        let out = upload(&mut rz, &hello, &path).await;
        assert!(out.ok, "{}", out.message);
        assert!(rz.got == data);
    }

    #[tokio::test(start_paused = true)]
    async fn flow_control_bytes_while_rz_is_busy_do_not_count_as_it_being_gone() {
        let (_dir, path, data) = upload_file(200 * 1024);
        let (mut rz, hello) = FakeRz::new();
        // rz 在忙（往慢的磁盘上写），12 秒才确认一次；这期间终端照常往回发流控字符。
        // 流控字符不算「它说了不是确认的话」：照原来那样耐心等（一分钟没动静才放弃）
        rz.chatter = Some((b"\x13\x11\x13\x11\x93\x91", Duration::from_secs(12)));
        let out = upload(&mut rz, &hello, &path).await;
        assert!(out.ok, "{}", out.message);
        assert!(rz.got == data);
    }

    #[test]
    fn sanitizes_names() {
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name("C:\\Users\\x\\报表.xlsx"), "报表.xlsx");
        assert_eq!(sanitize_name(".."), "unnamed");
        assert_eq!(sanitize_name("a\x00b"), "ab");
    }
}
