//! 部署引擎的传输层：经已建立的 SSH 连接在节点上执行脚本、推送文件。
//!
//! 对应原来 bash 版的 `rsh / rscript / rpush_dir`，几条规矩：
//! - **脚本和变量都经标准输入送进 `bash -s`**，命令行里只有 `bash -s -- <参数>`：密码不会出现在节点的进程列表里。
//! - 整段脚本包在 `{ … }` 里：bash 会先把它读完再执行，脚本里读标准输入的命令（`docker exec -i`、`cat`）
//!   拿到的是文件结尾，不会把后半段脚本吃掉。
//! - 取消 / 超时会**真的结束节点上的进程**（连同子进程），不是只断开通道：不带终端的 exec 断开后，
//!   远程进程往往还在跑。
//! - 非 root 账号走 sudo（见 [`Sudo`]）：免密的用 `sudo -n`；要密码的用 `sudo -k -S`，
//!   **密码是标准输入的第一行**（sudo 读走这一行，剩下的才是给 bash 的脚本），不进命令行、不落盘。

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use russh::ChannelMsg;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::error::{AppError, AppResult};
use crate::ssh::client::Link;

/// 单行输出的长度上限：超过的部分丢掉（防止没有换行的输出把内存撑爆）
const MAX_LINE: usize = 64 * 1024;
/// 脚本已经退出、但输出通道还没关（比如它留了个后台进程占着标准输出）时，最多再等这么久
const DRAIN_AFTER_EXIT: Duration = Duration::from_secs(2);
/// 脚本开头报告自己进程号的那一行的前缀（不会给调用方看到）
const PID_MARK: &str = "\u{1}QIMEN-PID ";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stream {
    Out,
    Err,
}

/// 节点上的命令要不要经 sudo、怎么过 sudo
#[derive(Clone, Default)]
pub enum Sudo {
    /// 登录的就是 root，不用 sudo
    #[default]
    No,
    /// 免密 sudo：`sudo -n`
    NoPassword,
    /// sudo 要密码：`sudo -k -S -p ''`，密码作为标准输入的第一行送过去。
    ///
    /// `-k` 不能省：它让 sudo **每次都问密码**。不带的话，sudo 一旦用上了之前留下的免密时间窗，
    /// 就不会去读那一行，密码会被后面的 bash 当成脚本的第一行执行（然后出现在报错里）。
    Password(Arc<Zeroizing<String>>),
}

impl std::fmt::Debug for Sudo {
    // 不打印密码
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Sudo::No => "No",
            Sudo::NoPassword => "NoPassword",
            Sudo::Password(_) => "Password(..)",
        })
    }
}

impl Sudo {
    /// 拼在命令最前面的那一段（带末尾空格）
    pub fn prefix(&self) -> &'static str {
        match self {
            Sudo::No => "",
            Sudo::NoPassword => "sudo -n ",
            Sudo::Password(_) => "sudo -k -S -p '' ",
        }
    }

    /// 要放在标准输入最前面的内容：密码那一行（别的情况是空的）
    fn stdin_head(&self) -> Zeroizing<Vec<u8>> {
        match self {
            Sudo::Password(pw) => {
                let mut v = Zeroizing::new(Vec::with_capacity(pw.len() + 1));
                v.extend_from_slice(pw.as_bytes());
                v.push(b'\n');
                v
            }
            _ => Zeroizing::new(Vec::new()),
        }
    }
}

/// 一次脚本执行的请求
pub struct Script<'a> {
    pub body: &'a str,
    /// 位置参数（`$1 $2 …`）。会出现在节点的进程列表里，**不要放密码**
    pub args: &'a [String],
    /// 环境变量：和脚本一起经标准输入送过去，不进命令行
    pub env: &'a [(String, String)],
    pub sudo: Sudo,
    pub timeout: Duration,
}

/// 脚本怎么结束的
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exit {
    /// 退出码；被信号结束或连接中断时没有
    pub code: Option<u32>,
    pub signal: Option<String>,
}

impl Exit {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

/// 单引号包起来，可以安全地拼进 shell 命令
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn is_env_name(s: &str) -> bool {
    let mut it = s.chars();
    matches!(it.next(), Some(c) if c.is_ascii_alphabetic() || c == '_') && it.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 送进 `bash -s` 标准输入的全部内容：报告进程号 → 导出变量 → 脚本本体
fn stdin_payload(s: &Script<'_>) -> AppResult<Vec<u8>> {
    let mut out = String::with_capacity(s.body.len() + 256);
    out.push_str("printf '\\001QIMEN-PID %s\\n' \"$$\"\n");
    for (k, v) in s.env {
        if !is_env_name(k) {
            return Err(AppError::Invalid(format!("变量名不合法：{k}")));
        }
        if v.contains('\0') {
            return Err(AppError::Invalid(format!("变量 {k} 的值里有空字符")));
        }
        out.push_str(&format!("export {k}={}\n", sh_quote(v)));
    }
    // 先读完再执行；开头的 `:` 保证脚本为空时花括号里也有一条命令
    out.push_str("{\n:\n");
    out.push_str(&s.body.replace("\r\n", "\n"));
    out.push_str("\n}\n");
    Ok(out.into_bytes())
}

fn command_line(sudo: &Sudo, args: &[String]) -> String {
    let mut cmd = format!("{}bash -s --", sudo.prefix());
    for a in args {
        cmd.push(' ');
        cmd.push_str(&sh_quote(a));
    }
    cmd
}

/// 把一块块到达的字节切成行
#[derive(Default)]
struct LineBuf {
    buf: Vec<u8>,
    /// 当前这一行已经超长，后面的内容丢到换行为止
    overflow: bool,
}

impl LineBuf {
    fn push(&mut self, data: &[u8], mut emit: impl FnMut(&str)) {
        for &b in data {
            if b == b'\n' {
                self.flush(&mut emit);
            } else if self.buf.len() < MAX_LINE {
                self.buf.push(b);
            } else {
                self.overflow = true;
            }
        }
    }

    fn flush(&mut self, emit: &mut impl FnMut(&str)) {
        if self.buf.is_empty() && !self.overflow {
            // 空行也要原样给出去（日志里的空行是有意义的），但流结束时的「什么都没有」不算一行
            emit("");
            return;
        }
        if self.buf.last() == Some(&b'\r') {
            self.buf.pop();
        }
        let mut line = String::from_utf8_lossy(&self.buf).into_owned();
        if self.overflow {
            line.push_str(" …（这一行太长，后面的已省略）");
        }
        emit(&line);
        self.buf.clear();
        self.overflow = false;
    }

    fn finish(&mut self, mut emit: impl FnMut(&str)) {
        if !self.buf.is_empty() || self.overflow {
            self.flush(&mut emit);
        }
    }
}

/// 结束节点上的进程和它的所有子进程（先子后父）。另开一个通道执行，尽力而为
async fn kill_remote(link: &Link, pid: u32, sudo: &Sudo) {
    let script = format!("kt() {{ for c in $(pgrep -P \"$1\" 2>/dev/null); do kt \"$c\"; done; kill -TERM \"$1\" 2>/dev/null; }}; kt {pid}");
    let cmd = format!("{}sh -c {}", sudo.prefix(), sh_quote(&script));
    let head = sudo.stdin_head();
    let run = async {
        let mut ch = link.target().channel_open_session().await?;
        ch.exec(true, cmd).await?;
        // sudo 要密码时，密码照样从标准输入给
        if !head.is_empty() {
            let _ = ch.data(&head[..]).await;
        }
        let _ = ch.eof().await;
        while let Some(m) = ch.wait().await {
            if matches!(m, ChannelMsg::Close) {
                break;
            }
        }
        Ok::<_, russh::Error>(())
    };
    if !matches!(tokio::time::timeout(Duration::from_secs(10), run).await, Ok(Ok(()))) {
        tracing::warn!(pid, "没能结束节点上的进程（连接已断或超时）");
    }
}

/// 发命令 + 标准输入，读完输出，返回退出状态。`on_data` 收到的是原始字节。
/// `cmd` 要自己带上 `sudo.prefix()`；sudo 要密码时，这里负责把密码那一行放到标准输入最前面
async fn exec(
    link: &Link,
    cmd: String,
    stdin: Box<dyn tokio::io::AsyncRead + Send + Unpin>,
    sudo: &Sudo,
    timeout: Duration,
    cancel: &CancellationToken,
    on_line: &mut (dyn FnMut(Stream, &str) + Send),
) -> AppResult<Exit> {
    let head = sudo.stdin_head();
    let mut stdin: Box<dyn tokio::io::AsyncRead + Send + Unpin> =
        if head.is_empty() { stdin } else { Box::new(tokio::io::AsyncReadExt::chain(std::io::Cursor::new(head), stdin)) };
    let ch = link.target().channel_open_session().await?;
    ch.exec(true, cmd).await?;
    let (mut rd, wr) = ch.split();
    // 写标准输入放到单独的任务里：对端一上来就失败（比如 sudo 要密码）时不读输入，
    // 在这里等着写完会和下面「读输出」互相卡死
    let writer = tokio::spawn(async move {
        if wr.data(&mut stdin).await.is_ok() {
            let _ = wr.eof().await;
        }
    });

    let (mut out, mut err) = (LineBuf::default(), LineBuf::default());
    let mut pid: Option<u32> = None;
    let mut exit = Exit { code: None, signal: None };
    let mut sudo_needs_password = false;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut drain_until: Option<tokio::time::Instant> = None;

    let stopped: Option<AppError> = loop {
        let wake = drain_until.map_or(deadline, |d| d.min(deadline));
        tokio::select! {
            _ = cancel.cancelled() => break Some(AppError::Cancelled),
            _ = tokio::time::sleep_until(wake) => {
                if drain_until.is_some() {
                    break None;
                }
                break Some(AppError::Timeout(format!("脚本运行超过 {} 秒，已中止", timeout.as_secs())));
            }
            msg = rd.wait() => match msg {
                Some(ChannelMsg::Data { data }) => out.push(&data, |l| match l.strip_prefix(PID_MARK) {
                    Some(p) if pid.is_none() => pid = p.trim().parse().ok(),
                    _ => on_line(Stream::Out, l),
                }),
                Some(ChannelMsg::ExtendedData { data, ext: 1 }) => err.push(&data, |l| {
                    // 正常情况下走不到这里：连上之后已经先问过 sudo 要不要密码（`sudo_probe`）。留着兜底
                    if matches!(sudo, Sudo::NoPassword) && l.starts_with("sudo") && (l.contains("password is required") || l.contains("a terminal is required") || l.contains("需要密码")) {
                        sudo_needs_password = true;
                    }
                    on_line(Stream::Err, l)
                }),
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    exit.code = Some(exit_status);
                    drain_until = Some(tokio::time::Instant::now() + DRAIN_AFTER_EXIT);
                }
                Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                    exit.signal = Some(format!("{signal_name:?}"));
                    drain_until = Some(tokio::time::Instant::now() + DRAIN_AFTER_EXIT);
                }
                Some(ChannelMsg::Close) | None => break None,
                _ => {}
            }
        }
    };
    writer.abort();
    out.finish(|l| {
        if !l.starts_with(PID_MARK) {
            on_line(Stream::Out, l)
        }
    });
    err.finish(|l| on_line(Stream::Err, l));

    if let Some(e) = stopped {
        if let Some(pid) = pid {
            kill_remote(link, pid, sudo).await;
        }
        return Err(e);
    }
    if sudo_needs_password {
        return Err(AppError::Ssh("这个账号执行 sudo 需要输入密码，而这一步是按免密 sudo 执行的（服务器上的 sudo 设置可能刚变过）。请重新执行一次".into()));
    }
    if exit.code.is_none() && exit.signal.is_none() {
        return Err(AppError::Ssh("连接中断，不知道脚本有没有执行完".into()));
    }
    Ok(exit)
}

/// 在节点上执行一段脚本，输出按行交给 `on_line`
pub async fn run_script(link: &Link, s: &Script<'_>, cancel: &CancellationToken, on_line: &mut (dyn FnMut(Stream, &str) + Send)) -> AppResult<Exit> {
    exec(link, command_line(&s.sudo, s.args), Box::new(std::io::Cursor::new(stdin_payload(s)?)), &s.sudo, s.timeout, cancel, on_line).await
}

// ---------------- sudo：要不要密码、密码对不对 ----------------

/// 这个账号的 sudo 是什么情况
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SudoProbe {
    /// 免密
    NoPassword,
    /// 要输密码
    NeedsPassword,
    /// 用不了（没装 sudo、必须有终端……），附给用户看的说明
    Unavailable(String),
}

/// 一个密码试下来的结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SudoCheck {
    Ok,
    WrongPassword,
    /// 密码之外的原因（这个账号没有 sudo 权限……），附说明
    Refused(String),
}

const NO_TTY: &str = "这台服务器的 sudo 要求必须在终端里执行（sudoers 里设了 requiretty），部署做不了。请去掉这个设置，或改用 root 账号连接";

/// 按 `env LC_ALL=C sudo -n true` 的结果判断。输出强制成英文再认（服务器是中文环境时原文是「sudo: 需要密码」）
fn classify_probe(exit: &Exit, stderr: &str) -> SudoProbe {
    if exit.ok() {
        return SudoProbe::NoPassword;
    }
    let e = stderr.to_lowercase();
    if e.contains("must have a tty") {
        SudoProbe::Unavailable(NO_TTY.into())
    } else if e.contains("password is required") || e.contains("terminal is required") || e.contains("no tty present") || e.contains("需要密码") {
        SudoProbe::NeedsPassword
    } else if exit.code == Some(127) || e.contains("not found") || e.contains("no such file") {
        SudoProbe::Unavailable("这台服务器上没有 sudo 这个命令，而登录的又不是 root，部署需要的 root 权限拿不到。请装上 sudo 并给这个账号授权，或改用 root 账号连接".into())
    } else {
        let detail = stderr.trim();
        SudoProbe::Unavailable(format!("这个账号的 sudo 用不了{}", if detail.is_empty() { "（没有给出原因）".to_string() } else { format!("：{detail}") }))
    }
}

/// 按 `env LC_ALL=C sudo -k -S -p '' true`（密码走标准输入）的结果判断
fn classify_check(exit: &Exit, stderr: &str) -> SudoCheck {
    if exit.ok() {
        return SudoCheck::Ok;
    }
    let e = stderr.to_lowercase();
    if e.contains("not in the sudoers") || e.contains("not allowed to") || e.contains("may not run sudo") {
        SudoCheck::Refused("这个账号没有 sudo 权限（不在服务器的 sudoers 里），部署需要的 root 权限拿不到。请让管理员给它授权，或改用 root 账号连接".into())
    } else if e.contains("must have a tty") {
        SudoCheck::Refused(NO_TTY.into())
    } else if e.contains("incorrect password") || e.contains("try again") || e.contains("no password was provided") || e.contains("authentication failure") {
        SudoCheck::WrongPassword
    } else {
        let detail = stderr.trim();
        SudoCheck::Refused(format!("sudo 没有通过{}", if detail.is_empty() { "（没有给出原因）".to_string() } else { format!("：{detail}") }))
    }
}

/// 问一下这个账号的 sudo 要不要密码。只执行 `true`，不改任何东西
pub async fn sudo_probe(link: &Link, cancel: &CancellationToken) -> AppResult<SudoProbe> {
    let mut err = String::new();
    // 用 env 设语言而不是「变量=值 命令」的写法：登录 shell 是 csh / fish 时后一种不认
    let exit = exec(link, "env LC_ALL=C sudo -n true".into(), Box::new(tokio::io::empty()), &Sudo::No, Duration::from_secs(30), cancel, &mut |s, l| {
        if s == Stream::Err {
            err.push_str(l);
            err.push('\n');
        }
    })
    .await?;
    Ok(classify_probe(&exit, &err))
}

/// 试一个 sudo 密码对不对。只执行 `true`。密码不对时 sudo 会再要一次、读到输入结束就放弃，所以只算一次失败
pub async fn sudo_check(link: &Link, password: &Arc<Zeroizing<String>>, cancel: &CancellationToken) -> AppResult<SudoCheck> {
    if password.is_empty() || password.contains('\n') || password.contains('\r') {
        return Ok(SudoCheck::WrongPassword);
    }
    let mut err = String::new();
    let sudo = Sudo::Password(password.clone());
    let exit = exec(link, format!("env LC_ALL=C {}true", sudo.prefix()), Box::new(tokio::io::empty()), &sudo, Duration::from_secs(30), cancel, &mut |s, l| {
        if s == Stream::Err {
            err.push_str(l);
            err.push('\n');
        }
    })
    .await?;
    Ok(classify_check(&exit, &err))
}

// ---------------- 推送文件 ----------------

/// 要推到节点上的一个文件
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// 相对路径，用 `/` 分隔
    pub path: String,
    pub data: Vec<u8>,
    pub mode: u32,
}

fn safe_rel_path(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('/') && !p.contains('\0') && p.split('/').all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// 读出本地目录下的全部普通文件（递归；不跟随符号链接；跳过 macOS 的 `.DS_Store` 和 `._*`）
pub fn read_tree(dir: &Path) -> AppResult<Vec<FileEntry>> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<FileEntry>) -> AppResult<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name();
            let name = name.to_str().ok_or_else(|| AppError::Invalid(format!("文件名不是 UTF-8：{}", e.path().display())))?;
            if name == ".DS_Store" || name.starts_with("._") {
                continue;
            }
            let ft = e.file_type()?;
            if ft.is_dir() {
                walk(base, &e.path(), out)?;
            } else if ft.is_file() {
                let rel = e.path().strip_prefix(base).expect("在 base 之下").components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    e.metadata()?.permissions().mode() & 0o777
                };
                // Windows 没有可执行位：脚本一律按可执行推上去
                #[cfg(not(unix))]
                let mode = if rel.ends_with(".sh") { 0o755 } else { 0o644 };
                out.push(FileEntry { path: rel, data: std::fs::read(e.path())?, mode });
            }
        }
        Ok(())
    }
    if !dir.is_dir() {
        return Err(AppError::NotFound(format!("目录不存在：{}", dir.display())));
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out)?;
    Ok(out)
}

/// 打成 tar（ustar 格式，自己拼：只有普通文件，父目录由解包的一方自动建）
pub fn tar_bytes(files: &[FileEntry]) -> AppResult<Vec<u8>> {
    fn octal(field: &mut [u8], v: u64) {
        let s = format!("{:0width$o}", v, width = field.len() - 1);
        field[..s.len()].copy_from_slice(s.as_bytes());
    }
    let mut out = Vec::with_capacity(files.iter().map(|f| f.data.len() + 1024).sum::<usize>() + 1024);
    for f in files {
        if !safe_rel_path(&f.path) {
            return Err(AppError::Invalid(format!("文件路径不合法：{}", f.path)));
        }
        // 名字最长 100 字节；更长的在某个 `/` 处拆成「前缀（≤155）+ 名字（≤100）」
        let bytes = f.path.as_bytes();
        let (prefix, name) = if bytes.len() <= 100 {
            (&bytes[..0], bytes)
        } else {
            let cut = (0..bytes.len())
                .rfind(|&i| bytes[i] == b'/' && i <= 155 && bytes.len() - i - 1 <= 100)
                .ok_or_else(|| AppError::Invalid(format!("文件路径太长，打不进 tar：{}", f.path)))?;
            (&bytes[..cut], &bytes[cut + 1..])
        };
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name);
        octal(&mut h[100..108], u64::from(f.mode & 0o7777));
        octal(&mut h[108..116], 0);
        octal(&mut h[116..124], 0);
        octal(&mut h[124..136], f.data.len() as u64);
        // 修改时间固定为 0：同样的内容打出来的包逐字节相同（便于比对）；解包后的时间无关紧要
        octal(&mut h[136..148], 0);
        h[156] = b'0';
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[345..345 + prefix.len()].copy_from_slice(prefix);
        // 校验和：把校验和字段当成 8 个空格来算
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        let s = format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(s.as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(&f.data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.extend_from_slice(&[0u8; 1024]);
    Ok(out)
}

/// 把一组文件推到节点的 `dest` 目录下（已有的同名文件被覆盖，别的文件不动）
pub async fn push_files(link: &Link, files: &[FileEntry], dest: &str, sudo: &Sudo, timeout: Duration, cancel: &CancellationToken) -> AppResult<()> {
    if !dest.starts_with('/') || dest.contains('\0') || dest.contains('\n') {
        return Err(AppError::Invalid(format!("目标目录必须是绝对路径：{dest}")));
    }
    let tar = tar_bytes(files)?;
    // 目录名作为参数传给 sh（$1），不拼进脚本文本
    let inner = "mkdir -p \"$1\" && tar -C \"$1\" -xf - --no-same-owner";
    let cmd = format!("{}sh -c {} sh {}", sudo.prefix(), sh_quote(inner), sh_quote(dest));
    let mut errors = Vec::new();
    let exit = exec(link, cmd, Box::new(std::io::Cursor::new(tar)), sudo, timeout, cancel, &mut |s, l| {
        if s == Stream::Err && !l.trim().is_empty() && errors.len() < 20 {
            errors.push(l.to_string());
        }
    })
    .await?;
    if exit.ok() {
        Ok(())
    } else {
        Err(AppError::Ssh(format!("推送文件到 {dest} 失败：{}", if errors.is_empty() { format!("退出码 {:?}", exit.code) } else { errors.join("；") })))
    }
}

// ---------------- 上传单个大文件 ----------------

/// 本机文件的大小和 SHA-256（边读边算，不把整个文件读进内存）
pub fn local_digest(path: &Path) -> AppResult<(u64, String)> {
    use sha2::Digest;
    use std::io::Read;
    let mut f = std::fs::File::open(path).map_err(|e| AppError::Invalid(format!("读不了本机文件 {}：{e}", path.display())))?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(|e| AppError::Invalid(format!("读本机文件 {} 出错：{e}", path.display())))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, h.finalize().iter().map(|b| format!("{b:02x}")).collect()))
}

/// 节点上算 SHA-256 的写法（Linux 是 sha256sum；没有时退到 shasum）
const SHA_FN: &str = "h() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi | cut -d' ' -f1; }";

/// 读了多少字节就报一次（每多 1% 至多报一次）
struct Counting<R> {
    inner: R,
    done: u64,
    total: u64,
    last_pct: u64,
    on_pct: Box<dyn FnMut(u64) + Send>,
}

impl<R: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Counting<R> {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        let n = (buf.filled().len() - before) as u64;
        if n > 0 {
            self.done += n;
            let pct = (self.done * 100).checked_div(self.total).unwrap_or(100);
            if pct > self.last_pct {
                self.last_pct = pct;
                (self.on_pct)(pct);
            }
        }
        r
    }
}

/// 上传的结果
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Uploaded {
    /// 传上去了
    Sent,
    /// 节点上已经有内容相同的文件，没有重复传
    AlreadyThere,
}

/// 把本机的一个文件传到节点的 `dest_dir/name`（权限 600）。
/// - 节点上已有同名文件且 SHA-256 相同：不传。
/// - 先写到同目录的 `.<名字>.qimen-part`，传完在节点上核对 SHA-256，对了才改名换上去；
///   传到一半断了、被取消、校验不对，都不会留下一个「看起来可用」的文件。
/// - 边读边传，不把整个文件读进内存。`on_pct` 收到的是已读出的百分比。
#[allow(clippy::too_many_arguments)]
pub async fn upload_file(link: &Link, local: &Path, dest_dir: &str, name: &str, sudo: &Sudo, timeout: Duration, cancel: &CancellationToken, on_pct: Box<dyn FnMut(u64) + Send>) -> AppResult<Uploaded> {
    if !dest_dir.starts_with('/') || dest_dir.contains('\0') || dest_dir.contains('\n') {
        return Err(AppError::Invalid(format!("目标目录必须是绝对路径：{dest_dir}")));
    }
    if !safe_rel_path(name) || name.contains('/') {
        return Err(AppError::Invalid(format!("文件名不合法：{name}")));
    }
    let path = local.to_path_buf();
    let (size, sha) = tokio::task::spawn_blocking(move || local_digest(&path)).await.map_err(|e| AppError::Internal(e.to_string()))??;
    let prefix = sudo.prefix();

    // 1) 节点上是不是已经有了
    let probe = format!("{SHA_FN}; if [ -f \"$1/$2\" ]; then h <\"$1/$2\"; fi");
    let cmd = format!("{prefix}sh -c {} sh {} {}", sh_quote(&probe), sh_quote(dest_dir), sh_quote(name));
    let mut have = String::new();
    let exit = exec(link, cmd, Box::new(tokio::io::empty()), sudo, Duration::from_secs(600).min(timeout), cancel, &mut |s, l| {
        if s == Stream::Out && have.is_empty() {
            have = l.trim().to_string();
        }
    })
    .await?;
    if exit.ok() && have == sha {
        return Ok(Uploaded::AlreadyThere);
    }

    // 2) 传
    let file = tokio::fs::File::open(local).await.map_err(|e| AppError::Invalid(format!("读不了本机文件 {}：{e}", local.display())))?;
    let reader = Counting { inner: file, done: 0, total: size, last_pct: 0, on_pct };
    send_verified(link, Box::new(reader), &sha, dest_dir, name, sudo, timeout, cancel).await?;
    Ok(Uploaded::Sent)
}

/// 节点上已经有的文件 `src` 复制成 `dest_dir/name`（先复制成临时文件再改名，权限 600）。
/// 给「选了节点上已有的文件」用：「服务器准备」签好的 IP 证书在 /etc/qimen/ip-cert 下，部署时直接拿
pub async fn copy_on_node(link: &Link, src: &str, dest_dir: &str, name: &str, sudo: &Sudo, timeout: Duration, cancel: &CancellationToken) -> AppResult<()> {
    if !dest_dir.starts_with('/') || dest_dir.contains('\0') || dest_dir.contains('\n') {
        return Err(AppError::Invalid(format!("目标目录必须是绝对路径：{dest_dir}")));
    }
    if !src.starts_with('/') || src.contains('\0') || src.contains('\n') {
        return Err(AppError::Invalid(format!("服务器上的文件必须是绝对路径：{src}")));
    }
    if !safe_rel_path(name) || name.contains('/') {
        return Err(AppError::Invalid(format!("文件名不合法：{name}")));
    }
    let inner = "if [ ! -f \"$1\" ]; then echo \"这台服务器上没有 $1（是不是还没有在「服务器准备」里签证书？）\" >&2; exit 3; fi; \
                 umask 077; mkdir -p \"$2\" || exit 1; t=\"$2/.$3.qimen-part\"; trap 'rm -f \"$t\"' EXIT; \
                 cp -f \"$1\" \"$t\" || exit 1; chmod 600 \"$t\"; mv -f \"$t\" \"$2/$3\"";
    let cmd = format!("{}sh -c {} sh {} {} {}", sudo.prefix(), sh_quote(inner), sh_quote(src), sh_quote(dest_dir), sh_quote(name));
    let mut errors = Vec::new();
    let exit = exec(link, cmd, Box::new(tokio::io::empty()), sudo, timeout, cancel, &mut |s, l| {
        if s == Stream::Err && !l.trim().is_empty() && errors.len() < 20 {
            errors.push(l.trim().to_string());
        }
    })
    .await?;
    if exit.ok() {
        Ok(())
    } else if errors.is_empty() {
        Err(AppError::Ssh(format!("在服务器上复制 {src} 失败")))
    } else {
        Err(AppError::Ssh(errors.join("；")))
    }
}

/// 把一段数据写到节点的 `dest_dir/name`：先写临时文件，在节点上算出的 SHA-256 和 `sha` 一致才改名换上去
#[allow(clippy::too_many_arguments)]
pub(crate) async fn send_verified(link: &Link, data: Box<dyn tokio::io::AsyncRead + Send + Unpin>, sha: &str, dest_dir: &str, name: &str, sudo: &Sudo, timeout: Duration, cancel: &CancellationToken) -> AppResult<()> {
    let prefix = sudo.prefix();
    let inner = format!(
        "printf '\\001QIMEN-PID %s\\n' \"$$\"; {SHA_FN}; umask 077; mkdir -p \"$1\" || exit 1; t=\"$1/.$2.qimen-part\"; \
         trap 'rm -f \"$t\"' EXIT; trap 'rm -f \"$t\"; exit 1' TERM HUP INT; cat >\"$t\" || exit 1; \
         got=$(h <\"$t\"); if [ \"$got\" != \"$3\" ]; then echo \"传到节点上的文件校验不对（可能没传完）\" >&2; exit 1; fi; mv -f \"$t\" \"$1/$2\""
    );
    let cmd = format!("{prefix}sh -c {} sh {} {} {}", sh_quote(&inner), sh_quote(dest_dir), sh_quote(name), sh_quote(sha));
    let mut errors = Vec::new();
    let exit = exec(link, cmd, data, sudo, timeout, cancel, &mut |s, l| {
        if s == Stream::Err && !l.trim().is_empty() && errors.len() < 20 {
            errors.push(l.to_string());
        }
    })
    .await?;
    if exit.ok() {
        Ok(())
    } else {
        Err(AppError::Ssh(format!("上传 {name} 到 {dest_dir} 失败：{}", if errors.is_empty() { format!("退出码 {:?}", exit.code) } else { errors.join("；") })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_digest_matches_the_system_tool() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("x.bin");
        let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 253) as u8).collect();
        std::fs::write(&f, &data).unwrap();
        let (size, sha) = local_digest(&f).unwrap();
        assert_eq!(size, 3_000_000);
        let out = std::process::Command::new("shasum").args(["-a", "256"]).arg(&f).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap(), sha);
        // 空文件
        std::fs::write(&f, b"").unwrap();
        assert_eq!(local_digest(&f).unwrap(), (0, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string()));
        assert!(local_digest(&dir.path().join("nope")).is_err());
    }

    #[test]
    fn quoting_survives_every_special_character() {
        assert_eq!(sh_quote("abc"), "'abc'");
        assert_eq!(sh_quote("it's"), "'it'\\''s'");
        assert_eq!(sh_quote(""), "''");
        // 真的交给 sh 跑一遍：原样回来才算数
        for s in ["a b", "$(id)", "`id`", "a'b\"c", "x;rm -rf /", "行\n二", "\\", "!*?[]{}~#&|<>"] {
            let out = std::process::Command::new("sh").arg("-c").arg(format!("printf %s {}", sh_quote(s))).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), s);
        }
    }

    #[test]
    fn payload_keeps_secrets_out_of_the_command_line() {
        let args = vec!["up".to_string(), "it's".to_string()];
        let env = vec![("DB_PASSWORD".to_string(), "p@ss'w0rd $x".to_string())];
        let s = Script { body: "echo hi\r\necho bye", args: &args, env: &env, sudo: Sudo::NoPassword, timeout: Duration::from_secs(1) };
        let cmd = command_line(&s.sudo, s.args);
        assert_eq!(cmd, "sudo -n bash -s -- 'up' 'it'\\''s'");
        // sudo 要密码：命令行上没有密码，-k 让它每次都问，-p '' 不往输出里写提示
        let pw = Sudo::Password(Arc::new(Zeroizing::new("s3cret pw".to_string())));
        assert_eq!(command_line(&pw, s.args), "sudo -k -S -p '' bash -s -- 'up' 'it'\\''s'");
        assert_eq!(&pw.stdin_head()[..], b"s3cret pw\n");
        assert!(Sudo::NoPassword.stdin_head().is_empty() && Sudo::No.stdin_head().is_empty());
        assert_eq!(command_line(&Sudo::No, &[]), "bash -s --");
        assert_eq!(format!("{pw:?}"), "Password(..)");
        assert!(!cmd.contains("p@ss"));
        let payload = String::from_utf8(stdin_payload(&s).unwrap()).unwrap();
        assert!(payload.contains("export DB_PASSWORD='p@ss'\\''w0rd $x'\n"));
        // 脚本整体包在花括号里，Windows 换行已转掉
        assert!(payload.ends_with("{\n:\necho hi\necho bye\n}\n"), "{payload}");
        // 变量名不合法（可能被用来注入）直接拒绝
        let bad = vec![("A B".to_string(), "x".to_string())];
        assert!(stdin_payload(&Script { env: &bad, ..s }).is_err());
    }

    #[test]
    fn line_buffer_handles_chunks_blank_lines_crlf_and_overlong_lines() {
        let mut got = Vec::new();
        let mut b = LineBuf::default();
        b.push(b"hel", |l| got.push(l.to_string()));
        b.push(b"lo\r\n\nwor", |l| got.push(l.to_string()));
        b.push(b"ld", |l| got.push(l.to_string()));
        assert_eq!(got, ["hello", ""]);
        b.finish(|l| got.push(l.to_string()));
        assert_eq!(got, ["hello", "", "world"]);
        // 流结束时没有残留就不多出一行
        b.finish(|l| got.push(l.to_string()));
        assert_eq!(got.len(), 3);

        let mut got = Vec::new();
        let long = vec![b'x'; MAX_LINE + 500];
        b.push(&long, |l| got.push(l.to_string()));
        b.push(b"\nnext\n", |l| got.push(l.to_string()));
        assert_eq!(got.len(), 2);
        assert!(got[0].len() < MAX_LINE + 100 && got[0].ends_with("已省略）"));
        assert_eq!(got[1], "next");
    }

    #[test]
    fn tar_is_readable_by_the_system_tar() {
        let long_dir = "d".repeat(60);
        let long_path = format!("{long_dir}/{long_dir}/文件-{}.conf", "n".repeat(40));
        assert!(long_path.len() > 100);
        let files = vec![
            FileEntry { path: "run.sh".into(), data: b"#!/bin/sh\necho hi\n".to_vec(), mode: 0o755 },
            FileEntry { path: "conf/a/空.txt".into(), data: Vec::new(), mode: 0o600 },
            FileEntry { path: "conf/big.bin".into(), data: (0..2000u32).map(|i| (i % 251) as u8).collect(), mode: 0o644 },
            FileEntry { path: long_path.clone(), data: b"x=1\n".to_vec(), mode: 0o644 },
        ];
        let tar = tar_bytes(&files).unwrap();
        assert_eq!(tar.len() % 512, 0);
        // 同样的输入打出来逐字节相同
        assert_eq!(tar, tar_bytes(&files).unwrap());

        let dir = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("tar").args(["-xf", "-", "-C"]).arg(dir.path()).stdin(std::process::Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), &tar).unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
        // 解出来再读回去，内容和权限都一样
        let mut back = read_tree(dir.path()).unwrap();
        back.sort_by(|a, b| a.path.cmp(&b.path));
        let mut want = files.clone();
        want.sort_by(|a, b| a.path.cmp(&b.path));
        assert_eq!(back, want);

        // 不安全的路径一律拒绝
        for p in ["/etc/passwd", "../x", "a/../b", "a//b", ""] {
            assert!(tar_bytes(&[FileEntry { path: p.into(), data: vec![], mode: 0o644 }]).is_err(), "{p}");
        }
        // 长到拆不开的路径报错，而不是悄悄截断
        assert!(tar_bytes(&[FileEntry { path: "x".repeat(120), data: vec![], mode: 0o644 }]).is_err());
    }

    #[test]
    fn read_tree_skips_mac_junk() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join(".DS_Store"), b"junk").unwrap();
        std::fs::write(dir.path().join("sub/._x"), b"junk").unwrap();
        std::fs::write(dir.path().join("sub/x"), b"ok").unwrap();
        let got: Vec<String> = read_tree(dir.path()).unwrap().into_iter().map(|f| f.path).collect();
        assert_eq!(got, ["sub/x"]);
        assert!(read_tree(&dir.path().join("nope")).is_err());
    }

    #[test]
    fn sudo_answers_are_classified_from_what_it_prints() {
        let exit = |code: u32| Exit { code: Some(code), signal: None };
        // 要不要密码
        assert_eq!(classify_probe(&exit(0), ""), SudoProbe::NoPassword);
        assert_eq!(classify_probe(&exit(1), "sudo: a password is required\n"), SudoProbe::NeedsPassword);
        assert_eq!(classify_probe(&exit(1), "sudo: a terminal is required to read the password; either use the -S option to read from standard input or configure an askpass helper\n"), SudoProbe::NeedsPassword);
        // 服务器是中文环境、env 又没起作用时的原文（用户遇到的就是这一句）
        assert_eq!(classify_probe(&exit(1), "sudo: 需要密码\n"), SudoProbe::NeedsPassword);
        assert!(matches!(classify_probe(&exit(1), "sudo: sorry, you must have a tty to run sudo\n"), SudoProbe::Unavailable(m) if m.contains("requiretty")));
        assert!(matches!(classify_probe(&exit(127), "bash: sudo: command not found\n"), SudoProbe::Unavailable(m) if m.contains("没有 sudo 这个命令")));
        assert!(matches!(classify_probe(&exit(127), "env: sudo: No such file or directory\n"), SudoProbe::Unavailable(m) if m.contains("没有 sudo 这个命令")));
        // 认不出来的：原话带给用户，不瞎猜
        assert!(matches!(classify_probe(&exit(1), "sudo: unable to resolve host box\n"), SudoProbe::Unavailable(m) if m.contains("unable to resolve host box")));
        assert!(matches!(classify_probe(&exit(1), ""), SudoProbe::Unavailable(m) if m.contains("没有给出原因")));

        // 密码对不对
        assert_eq!(classify_check(&exit(0), ""), SudoCheck::Ok);
        // 对的密码之前先输错过一次：以最后成功为准
        assert_eq!(classify_check(&exit(0), "Sorry, try again.\n"), SudoCheck::Ok);
        assert_eq!(classify_check(&exit(1), "Sorry, try again.\nsudo: no password was provided\nsudo: 1 incorrect password attempt\n"), SudoCheck::WrongPassword);
        assert_eq!(classify_check(&exit(1), "sudo: 3 incorrect password attempts\n"), SudoCheck::WrongPassword);
        // 密码对、但这个账号没有 sudo 权限：不能当成「密码不对」让用户反复输
        assert!(matches!(classify_check(&exit(1), "deploy is not in the sudoers file.  This incident will be reported.\n"), SudoCheck::Refused(m) if m.contains("没有 sudo 权限")));
        assert!(matches!(classify_check(&exit(1), "Sorry, user deploy is not allowed to execute '/usr/bin/true' as root on box.\n"), SudoCheck::Refused(m) if m.contains("没有 sudo 权限")));
        assert!(matches!(classify_check(&exit(1), "sudo: sorry, you must have a tty to run sudo\n"), SudoCheck::Refused(m) if m.contains("requiretty")));
        assert!(matches!(classify_check(&exit(1), "sudo: PAM account management error\n"), SudoCheck::Refused(m) if m.contains("PAM account management error")));
    }
}
