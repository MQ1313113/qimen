//! 终端会话：PTY、shell、编码转换、输出合并与背压。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use encoding_rs::{Decoder, Encoder, Encoding};
use russh::ChannelMsg;
use serde::Serialize;
use tauri::ipc::{Channel as IpcChannel, InvokeResponseBody};
use tokio::sync::{Notify, mpsc};

use super::client::Link;
use super::prompt::Asker;
use super::zmodem::{self, Detected, Detector, Mode, Note, Stop};

/// 合并输出的时间窗口和大小上限：既不逐包发送（IPC 开销大），也不让用户感觉有延迟
const FLUSH_INTERVAL: Duration = Duration::from_millis(16);
const FLUSH_BYTES: usize = 64 * 1024;
/// 前端尚未处理完的字节数超过这个值就暂停读取（服务端随之因 SSH 窗口耗尽而暂停发送）
const HIGH_WATER: u64 = 2 * 1024 * 1024;

#[derive(Serialize, Clone)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum SessionEvent {
    /// 连接过程提示（显示在终端里）
    Progress {
        message: String,
    },
    Connected {
        route: String,
        banner: Option<String>,
    },
    /// 端口转发的启动结果
    Forwards {
        items: Vec<crate::tunnel::ForwardStatus>,
    },
    /// 会话结束
    Closed {
        reason: CloseReason,
        message: String,
        /// 连接 / 登录阶段没成时，错误是哪一类（和命令报错里的 code 是同一套）。
        /// 界面的自动重连靠它分清「网络不通，过会儿再试」和「认证不过 / 用户取消，别再试了」
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<&'static str>,
    },
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum CloseReason {
    /// shell 正常退出（exit）
    Exited,
    /// 网络断开、心跳超时、服务器断开
    Disconnected,
    /// 用户关闭标签
    Closed,
    /// 连接 / 认证阶段失败
    Failed,
}

pub enum Input {
    Data(Vec<u8>),
    Resize { cols: u32, rows: u32 },
    Close,
}

/// 终端字符编码。UTF-8 不做转换（直接透传，零开销）。
pub struct Codec {
    decoder: Option<Decoder>,
    encoder: Option<Encoder>,
}

impl Codec {
    pub fn new(label: &str) -> Self {
        let enc = Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::UTF_8);
        if enc == encoding_rs::UTF_8 {
            Self { decoder: None, encoder: None }
        } else {
            Self { decoder: Some(enc.new_decoder_without_bom_handling()), encoder: Some(enc.new_encoder()) }
        }
    }

    /// 服务器输出 → UTF-8。流式解码：被拆到两个数据包里的多字节字符会正确拼接。
    pub fn decode(&mut self, input: &[u8], out: &mut Vec<u8>) {
        let Some(dec) = &mut self.decoder else {
            out.extend_from_slice(input);
            return;
        };
        let mut s = String::with_capacity(dec.max_utf8_buffer_length(input.len()).unwrap_or(input.len() * 3));
        let _ = dec.decode_to_string(input, &mut s, false);
        out.extend_from_slice(s.as_bytes());
    }

    /// 用户输入（UTF-8）→ 服务器编码。无法表示的字符替换为 `?`。
    pub fn encode(&mut self, input: &[u8]) -> Vec<u8> {
        let Some(enc) = &mut self.encoder else { return input.to_vec() };
        let text = String::from_utf8_lossy(input);
        let mut out =
            Vec::with_capacity(enc.max_buffer_length_from_utf8_if_no_unmappables(text.len()).unwrap_or(text.len() * 2));
        let (_, _, _) = enc.encode_from_utf8_to_vec(&text, &mut out, false);
        out
    }
}

/// 背压计数：已发出但前端还没确认处理完的字节数
#[derive(Default)]
pub struct Flow {
    inflight: AtomicU64,
    resume: Notify,
}

impl Flow {
    pub fn ack(&self, bytes: u64) {
        let prev = self
            .inflight
            .try_update(Ordering::AcqRel, Ordering::Acquire, |v| Some(v.saturating_sub(bytes)))
            .unwrap_or(0);
        if prev >= HIGH_WATER && prev.saturating_sub(bytes) < HIGH_WATER {
            self.resume.notify_waiters();
        }
    }

    fn sent(&self, bytes: u64) {
        self.inflight.fetch_add(bytes, Ordering::AcqRel);
    }

    async fn wait_capacity(&self) {
        while self.inflight.load(Ordering::Acquire) >= HIGH_WATER {
            let notified = self.resume.notified();
            if self.inflight.load(Ordering::Acquire) < HIGH_WATER {
                break;
            }
            // 兜底：前端异常不再 ack 时，最多等 5 秒继续，避免会话永久卡死
            if tokio::time::timeout(Duration::from_secs(5), notified).await.is_err() {
                self.inflight.store(0, Ordering::Release);
            }
        }
    }
}

pub struct PtyOptions {
    pub cols: u32,
    pub rows: u32,
    pub encoding: String,
    /// 会话标记（= 会话 ID），供「同步终端目录」在服务器上找到对应的 shell，也用于弹框归属
    pub session_tag: String,
    /// rz/sz 接收文件的默认目录
    pub download_dir: std::path::PathBuf,
    /// 询问用户（rz/sz 的保存位置 / 文件选择）
    pub asker: Arc<dyn Asker>,
}

/// 把 shell 通道包装成 ZMODEM 引擎需要的收发接口
struct ShellWire<'a> {
    reader: &'a mut russh::ChannelReadHalf,
    writer: &'a russh::ChannelWriteHalf<russh::client::Msg>,
    output: &'a IpcChannel<InvokeResponseBody>,
    /// 会话的输入（键盘、改窗口大小、关标签）。传输期间主循环停在传输上，由这里接着读——
    /// 原来没人读：按 Ctrl+C 停不下来；关了标签，传输还在后台一直传到完；
    /// 传输中敲的键攒在队列里，传完之后一股脑当成命令发给 shell
    input: &'a mut mpsc::Receiver<Input>,
    /// 连接是否在传输中断开
    eof: bool,
    /// 用户要求停下
    stop: Option<Stop>,
    /// 输入通道已经关了（发送端都没了）：不能再去读它——每次都立刻返回，会空转
    input_gone: bool,
    /// 发的时候顺带收下来的对方的输出（见 `send`）：下一次 `recv` 先把它交出去
    stash: Vec<u8>,
    /// 我们是发文件的一方（对方是 rz）
    sending: bool,
    /// 发的途中看着对方有没有中止
    cancel: zmodem::CancelWatch,
}

/// 发的时候收下来的东西最多攒这么多（发文件时对方只回几个字节的应答；这是给收文件时兜底的）
const STASH_MAX: usize = 4 * 1024 * 1024;

impl ShellWire<'_> {
    /// 传输期间到的一条输入
    async fn take(&mut self, msg: Option<Input>) {
        match msg {
            // 键盘输入不发给服务器：对方正在收发文件，混进去的字节会被当成协议数据。只认「停下」：
            // Ctrl+C，以及 ZMODEM 自己约定的 Ctrl+X
            Some(Input::Data(d)) => {
                if self.stop.is_none() && d.iter().any(|b| matches!(b, 0x03 | 0x18)) {
                    self.stop = Some(Stop::Cancel);
                }
            }
            Some(Input::Resize { cols, rows }) => {
                let _ = self.writer.window_change(cols, rows, 0, 0).await;
            }
            Some(Input::Close) => self.stop = Some(Stop::Close),
            None => {
                self.stop = Some(Stop::Close);
                self.input_gone = true;
            }
        }
    }
}

impl zmodem::Wire for ShellWire<'_> {
    async fn send(&mut self, bytes: &[u8]) -> crate::error::AppResult<()> {
        use crate::error::AppError;
        let lost = || AppError::Ssh("发送失败，连接已断开".into());
        if self.eof {
            return Err(lost());
        }
        let writer = self.writer;
        let write = writer.data_bytes(bytes.to_vec());
        // 已经在收尾了（发中止序列）：对方不读的话最多等 3 秒，不能卡在这里
        if self.stop.is_some() {
            return match tokio::time::timeout(Duration::from_secs(3), write).await {
                Ok(r) => r.map_err(|_| lost()),
                Err(_) => Err(AppError::Timeout("对方没有在读".into())),
            };
        }
        tokio::pin!(write);
        loop {
            tokio::select! {
                biased;
                r = &mut write => return r.map_err(|_| lost()),
                // 对方不读了（窗口用完）时会一直等在这里：这期间也要能停下
                msg = self.input.recv(), if !self.input_gone => {
                    self.take(msg).await;
                    if self.stop.is_some() {
                        return Err(AppError::Cancelled);
                    }
                }
                // 一边发一边收。只发不收会把整条 SSH 连接卡死：对方的输出在这条通道的队列里（russh 只留 100 条）
                // 排满之后，russh 的收发循环就停在「等我们来取」上，我们这边发出去的也就没有人处理了——
                // 两头互相等，终端、文件面板、端口转发全都不动。
                // rz 收文件时终端是带流控的（IXOFF）：数据来得快，终端就不停地往回发 XOFF / XON，
                // 每个都是单独的一条——所以发大文件时这个队列是真的会满的
                msg = self.reader.wait(), if self.stash.len() < STASH_MAX => match msg {
                    Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                        self.stash.extend_from_slice(&data);
                        // 对方中途不收了（rz 被结束、磁盘满了…）：马上停。接着发的话，
                        // 发过去的文件内容都会落到 shell 手里、被当成输入
                        if self.sending && self.cancel.saw_cancel(&data) {
                            return Err(AppError::Ssh(zmodem::PEER_CANCELLED.into()));
                        }
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                        self.eof = true;
                        return Err(AppError::Ssh("传输中连接断开".into()));
                    }
                    Some(_) => {}
                },
            }
        }
    }

    async fn recv(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        // 发的时候已经收下来的
        if !self.stash.is_empty() {
            return Some(std::mem::take(&mut self.stash));
        }
        if self.eof {
            return None;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            tokio::select! {
                biased;
                msg = self.input.recv(), if !self.input_gone => {
                    let before = self.stop;
                    self.take(msg).await;
                    // 用户要停下（或者从「停这次传输」变成「关标签」）：马上回去，不接着等数据
                    if self.stop != before {
                        return Some(Vec::new());
                    }
                }
                r = tokio::time::timeout_at(deadline, self.reader.wait()) => match r {
                    Err(_) => return Some(Vec::new()),
                    Ok(Some(ChannelMsg::Data { data })) | Ok(Some(ChannelMsg::ExtendedData { data, .. })) => {
                        return Some(data.to_vec());
                    }
                    Ok(Some(ChannelMsg::Eof)) | Ok(Some(ChannelMsg::Close)) | Ok(None) => {
                        self.eof = true;
                        return None;
                    }
                    Ok(Some(_)) => {}
                },
            }
        }
    }

    async fn stopped(&mut self) -> Option<Stop> {
        while !self.input_gone {
            match self.input.try_recv() {
                Ok(m) => self.take(Some(m)).await,
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => self.take(None).await,
            }
        }
        self.stop
    }

    fn note(&mut self, n: Note) {
        let text = match n {
            Note::Line(l) => format!("\r\x1b[2K\x1b[36m{l}\x1b[0m\r\n"),
            Note::Progress(l) => format!("\r\x1b[2K\x1b[36m{l}\x1b[0m"),
        };
        let _ = self.output.send(InvokeResponseBody::Raw(text.into_bytes()));
    }
}

/// 运行一个交互式 shell，直到退出或断线。返回结束原因和说明。
pub async fn run_shell(
    link: Arc<Link>,
    opts: PtyOptions,
    output: IpcChannel<InvokeResponseBody>,
    events: Arc<dyn Fn(SessionEvent) + Send + Sync>,
    flow: Arc<Flow>,
    mut input: mpsc::Receiver<Input>,
) -> (CloseReason, String) {
    let channel = match link.target().channel_open_session().await {
        Ok(c) => c,
        Err(e) => return (CloseReason::Failed, crate::error::AppError::from(e).to_string()),
    };
    // 服务器不接受 LC_* 变量时只是无法同步目录，不影响登录
    let _ = channel.set_env(false, "LC_QIMEN_SID", opts.session_tag.as_str()).await;
    if let Err(e) = channel.request_pty(true, "xterm-256color", opts.cols, opts.rows, 0, 0, &[]).await {
        return (CloseReason::Failed, format!("申请终端失败：{}", crate::error::AppError::from(e)));
    }
    if let Err(e) = channel.request_shell(true).await {
        return (CloseReason::Failed, format!("启动 shell 失败：{}", crate::error::AppError::from(e)));
    }
    events(SessionEvent::Connected { route: link.route(), banner: link.banner.clone() });

    let (mut reader, writer) = channel.split();
    let mut detector = Detector::default();
    let mut codec_in = Codec::new(&opts.encoding);
    let mut codec_out = Codec::new(&opts.encoding);
    let mut pending: Vec<u8> = Vec::with_capacity(FLUSH_BYTES);
    let mut exit_status: Option<u32> = None;
    let mut flush_tick = tokio::time::interval(FLUSH_INTERVAL);
    flush_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let flush = |pending: &mut Vec<u8>| {
        if pending.is_empty() {
            return true;
        }
        let data = std::mem::replace(pending, Vec::with_capacity(FLUSH_BYTES));
        flow.sent(data.len() as u64);
        output.send(InvokeResponseBody::Raw(data)).is_ok()
    };

    let reason = 'session: loop {
        tokio::select! {
            biased;
            msg = input.recv() => match msg {
                Some(Input::Data(d)) => {
                    let bytes = codec_out.encode(&d);
                    if writer.data_bytes(bytes).await.is_err() {
                        break (CloseReason::Disconnected, "发送失败，连接已断开".to_string());
                    }
                }
                Some(Input::Resize { cols, rows }) => {
                    let _ = writer.window_change(cols, rows, 0, 0).await;
                }
                Some(Input::Close) | None => {
                    let _ = writer.close().await;
                    break (CloseReason::Closed, "已关闭".to_string());
                }
            },
            _ = flush_tick.tick(), if !pending.is_empty() => {
                if !flush(&mut pending) {
                    // 前端已关闭（窗口销毁）
                    break (CloseReason::Closed, "终端已关闭".to_string());
                }
            },
            _ = flow.wait_capacity(), if flow.inflight.load(Ordering::Acquire) >= HIGH_WATER => {},
            msg = reader.wait(), if flow.inflight.load(Ordering::Acquire) < HIGH_WATER => match msg {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    // 传输中止之后对方发来的、已经属于 shell 的那一截，回到这里照普通输出处理（里面可能又是一次 rz / sz 的开头）
                    let mut again: Option<Vec<u8>> = None;
                    loop {
                        match detector.feed(again.as_deref().unwrap_or(&data)) {
                            Ok(text) => {
                                codec_in.decode(&text, &mut pending);
                                break;
                            }
                            Err(Detected { mode, before, rest }) => {
                                // 进入 rz/sz 传输：先把标记前的输出和进度提示刷给终端
                                codec_in.decode(&before, &mut pending);
                                pending.extend_from_slice(b"\r\n");
                                flush(&mut pending);
                                let mut wire = ShellWire {
                                    reader: &mut reader,
                                    writer: &writer,
                                    output: &output,
                                    input: &mut input,
                                    eof: false,
                                    stop: None,
                                    input_gone: false,
                                    stash: Vec::new(),
                                    sending: mode == Mode::Send,
                                    cancel: zmodem::CancelWatch::default(),
                                };
                                let outcome = match mode {
                                    Mode::Receive => zmodem::receive(&mut wire, &rest, opts.asker.as_ref(), &opts.session_tag, &opts.download_dir).await,
                                    Mode::Send => zmodem::send(&mut wire, &rest, opts.asker.as_ref(), &opts.session_tag).await,
                                };
                                let (eof, stop) = (wire.eof, wire.stop);
                                let color = if outcome.ok { "\x1b[32m" } else { "\x1b[31m" };
                                pending.extend_from_slice(format!("\r\x1b[2K{color}{}\x1b[0m\r\n", outcome.message).as_bytes());
                                tracing::info!(session = %opts.session_tag, ?mode, ok = outcome.ok, files = outcome.files, bytes = outcome.bytes, "ZMODEM：{}", outcome.message);
                                if eof {
                                    flush(&mut pending);
                                    break 'session (CloseReason::Disconnected, "连接已断开".to_string());
                                }
                                // 传输中关了标签：传输已经停了，会话也跟着关
                                if stop == Some(Stop::Close) {
                                    flush(&mut pending);
                                    let _ = writer.close().await;
                                    break 'session (CloseReason::Closed, "已关闭".to_string());
                                }
                                detector = Detector::default();
                                if outcome.leftover.is_empty() {
                                    break;
                                }
                                again = Some(outcome.leftover);
                            }
                        }
                    }
                    if pending.len() >= FLUSH_BYTES && !flush(&mut pending) {
                        break (CloseReason::Closed, "终端已关闭".to_string());
                    }
                }
                Some(ChannelMsg::ExitStatus { exit_status: s }) => exit_status = Some(s),
                Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                    flush(&mut pending);
                    break (CloseReason::Exited, format!("shell 被信号 {signal_name:?} 终止"));
                }
                Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                    codec_in.decode(&detector.drain(), &mut pending);
                    flush(&mut pending);
                    break match exit_status {
                        Some(0) => (CloseReason::Exited, "会话已结束".to_string()),
                        Some(s) => (CloseReason::Exited, format!("会话已结束（退出码 {s}）")),
                        // 没收到退出码就断了：网络问题或服务器断开
                        None if link.is_closed() => (CloseReason::Disconnected, "连接已断开".to_string()),
                        None => (CloseReason::Exited, "会话已结束".to_string()),
                    };
                }
                Some(_) => {}
            },
        }
    };
    (reason.0, reason.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_passthrough() {
        let mut c = Codec::new("UTF-8");
        let mut out = vec![];
        c.decode("中文".as_bytes(), &mut out);
        assert_eq!(out, "中文".as_bytes());
        assert_eq!(c.encode("中文".as_bytes()), "中文".as_bytes());
    }

    #[test]
    fn gbk_split_across_packets() {
        let (gbk, _, _) = encoding_rs::GBK.encode("你好，世界 abc");
        let gbk = gbk.into_owned();
        // 在每个可能的位置拆成两个包，结果都必须正确
        for cut in 0..=gbk.len() {
            let mut c = Codec::new("GBK");
            let mut out = vec![];
            c.decode(&gbk[..cut], &mut out);
            c.decode(&gbk[cut..], &mut out);
            assert_eq!(String::from_utf8(out).unwrap(), "你好，世界 abc", "cut={cut}");
        }
    }

    #[test]
    fn gbk_and_big5_input_encoding() {
        let mut c = Codec::new("GBK");
        assert_eq!(c.encode("中".as_bytes()), vec![0xD6, 0xD0]);
        let mut b = Codec::new("Big5");
        assert_eq!(b.encode("中".as_bytes()), vec![0xA4, 0xA4]);
        // GB18030 能表示所有 Unicode
        let mut g = Codec::new("GB18030");
        let mut out = vec![];
        let bytes = g.encode("😀".as_bytes());
        g.decode(&bytes, &mut out);
        assert_eq!(String::from_utf8(out).unwrap(), "😀");
    }

    #[tokio::test]
    async fn flow_pauses_and_resumes() {
        let f = Arc::new(Flow::default());
        f.sent(HIGH_WATER + 10);
        let f2 = f.clone();
        let waiter = tokio::spawn(async move { f2.wait_capacity().await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished());
        f.ack(HIGH_WATER);
        tokio::time::timeout(Duration::from_secs(1), waiter).await.unwrap().unwrap();
    }
}
