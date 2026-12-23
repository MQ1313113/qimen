//! SFTP：复用终端所在的 SSH 连接打开 sftp 子系统，提供目录浏览、文件操作、上传下载队列。
//!
//! - 文件名按会话编码转换（GBK 服务器上的中文文件名不乱码）。
//! - 传输按 256KB 分块，多个请求同时在途；可取消；下载 / 上传都支持从已传完的位置续传。
//! - 传文件夹时一个文件传不了不耽误别的（传完一起报）；链接绕圈、失效的链接不跟进去。
//! - 覆盖已有的文件时，新内容先写到旁边的 `<名字>.qimen-part`，传完才换上去（上传只对一次写不完的文件这么做）。
//! - 「同步终端目录」不往 shell 注入命令：在服务器上用一条只读命令，
//!   从 `/proc/*/environ` 里找带本会话标记（`LC_QIMEN_SID`）的 shell，读取它的 `/proc/<pid>/cwd`。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use encoding_rs::Encoding;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, SftpString, StatusCode};
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel as IpcChannel;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use super::client::Link;
use crate::error::{AppError, AppResult};

const CHUNK: usize = 256 * 1024;
/// 覆盖已有文件时，新内容先写到的临时文件：「<名字>.qimen-part」
const PART_SUFFIX: &str = ".qimen-part";
/// 传文件夹时没传成的文件，最多把这么多个的名字和原因带给界面（个数照实报）
const FAILED_SHOWN: usize = 100;
/// 文件夹最多往下走这么多层（兜底：正常的目录到不了）
const MAX_DEPTH: usize = 200;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// 单个 SFTP 请求的超时（慢链路上传大块数据也够用）
const REQUEST_TIMEOUT_SECS: u64 = 60;

// ---------------- 错误转换 ----------------

pub fn sftp_err(e: russh_sftp::client::error::Error) -> AppError {
    use russh_sftp::client::error::Error as E;
    match e {
        E::Status(s) => AppError::Ssh(status_text(&s)),
        E::Timeout => AppError::Timeout("SFTP 请求超时".into()),
        E::IO(m) => AppError::Ssh(format!("SFTP 传输错误：{m}")),
        other => AppError::Ssh(format!("SFTP 错误：{other}")),
    }
}

/// 服务器只回了一句 "Failure"、没有说原因。OpenSSH 的 sftp-server 对磁盘满了、名字已经被占了、
/// 文件系统只读、要跨磁盘移动……一律是这一句——原样给用户看，等于什么都没说
fn bare_failure(s: &russh_sftp::protocol::Status) -> bool {
    s.status_code == StatusCode::Failure && (s.error_message.is_empty() || s.error_message.eq_ignore_ascii_case("failure"))
}

fn status_text(s: &russh_sftp::protocol::Status) -> String {
    match s.status_code {
        StatusCode::NoSuchFile => "文件或目录不存在".to_string(),
        StatusCode::PermissionDenied => "没有权限".to_string(),
        StatusCode::OpUnsupported => "服务器的 SFTP 不支持该操作".to_string(),
        StatusCode::NoConnection | StatusCode::ConnectionLost => "SFTP 连接已断开".to_string(),
        _ if bare_failure(s) => "操作失败，服务器没有说原因（它只回了一句 Failure）".to_string(),
        // 服务器的说明通常比状态码更具体（如 "Directory not empty"）
        _ if !s.error_message.is_empty() => s.error_message.clone(),
        other => format!("SFTP 操作失败（{other}）"),
    }
}

/// 同 [`sftp_err`]；服务器只回了一句 Failure 时，换成「在做什么 + 这种时候常见的原因」
fn sftp_err_for(what: &'static str, usual: &'static str) -> impl Fn(russh_sftp::client::error::Error) -> AppError {
    move |e| match &e {
        russh_sftp::client::error::Error::Status(s) if bare_failure(s) => {
            AppError::Ssh(format!("{what}，服务器没有说原因（常见的是：{usual}）"))
        }
        _ => sftp_err(e),
    }
}

// ---------------- 文件名编码 ----------------

#[derive(Clone, Copy)]
pub struct Names {
    enc: &'static Encoding,
}

impl Names {
    pub fn new(label: &str) -> Self {
        Self { enc: Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::UTF_8) }
    }

    pub fn decode(&self, bytes: &[u8]) -> String {
        if self.enc == encoding_rs::UTF_8 {
            String::from_utf8_lossy(bytes).into_owned()
        } else {
            self.enc.decode_without_bom_handling(bytes).0.into_owned()
        }
    }

    pub fn encode(&self, s: &str) -> SftpString {
        if self.enc == encoding_rs::UTF_8 {
            SftpString::from(s.as_bytes().to_vec())
        } else {
            SftpString::from(self.enc.encode(s).0.into_owned())
        }
    }
}

// ---------------- 会话 ----------------

pub struct SftpHandle {
    pub session: Arc<SftpSession>,
    pub names: Names,
}

/// 打开 sftp 子系统
pub async fn open(link: &Link, encoding: &str) -> AppResult<SftpHandle> {
    let ch = link.target().channel_open_session().await?;
    ch.request_subsystem(true, "sftp").await.map_err(|e| match e {
        russh::Error::RequestDenied => AppError::Ssh("服务器未启用 SFTP 子系统".into()),
        other => other.into(),
    })?;
    let cfg = russh_sftp::client::Config {
        max_packet_len: CHUNK as u32,
        max_concurrent_reads: 8,
        max_concurrent_writes: 8,
        max_write_packet_len: CHUNK as u32,
        request_timeout_secs: REQUEST_TIMEOUT_SECS,
    };
    let session = tokio::time::timeout(Duration::from_secs(20), SftpSession::new_with_config(ch.into_stream(), cfg))
        .await
        .map_err(|_| AppError::Timeout("SFTP 初始化超时（服务器可能未安装 sftp-server）".into()))?
        .map_err(sftp_err)?;
    Ok(SftpHandle { session: Arc::new(session), names: Names::new(encoding) })
}

// ---------------- 目录与文件操作 ----------------

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    pub path: String,
    /// dir / file / symlink / other
    pub kind: &'static str,
    pub size: u64,
    /// Unix 时间戳（秒）
    pub mtime: Option<u32>,
    /// 权限位（低 12 位）
    pub mode: u32,
    pub owner: Option<String>,
    pub group: Option<String>,
    /// 符号链接的目标；link_is_dir 表示目标是否为目录（用于双击进入）
    pub link_target: Option<String>,
    pub link_is_dir: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub path: String,
    pub entries: Vec<Entry>,
}

fn kind_of(t: FileType) -> &'static str {
    match t {
        FileType::Dir => "dir",
        FileType::File => "file",
        FileType::Symlink => "symlink",
        FileType::Other => "other",
    }
}

/// 服务器给的一个名字是不是「一个文件名」。
///
/// 目录列表里的名字是服务器说了算的。正常的服务器不会给出带 `/` 的名字，但被人动过手脚的服务器可以：
/// 这个名字后面会拼进本机的路径（下载到文件夹、下载整个文件夹），`x/../../.ssh/authorized_keys`
/// 就写到用户选的文件夹外面去了——scp 当年的 CVE-2019-6111 是同一类问题。
/// 看的是原始字节：GBK 的第二个字节可以是 `\`，不会是 `/`
fn remote_name_ok(raw: &[u8]) -> bool {
    !raw.is_empty() && raw != b"." && raw != b".." && !raw.contains(&b'/') && !raw.contains(&0)
}

/// 这个名字在本机上是不是正好一段路径（Windows 上 `a\b`、`..\x`、`D:x` 都不是）
fn local_name_ok(name: &str) -> bool {
    use std::path::Component;
    let mut parts = Path::new(name).components();
    !name.contains('\0') && matches!((parts.next(), parts.next()), (Some(Component::Normal(one)), None) if one == std::ffi::OsStr::new(name))
}

fn join(dir: &SftpString, name: &SftpString) -> SftpString {
    if dir.as_bytes().ends_with(b"/") {
        let mut p = dir.clone();
        p.push_str(name);
        p
    } else {
        dir.join(name)
    }
}

pub async fn home(h: &SftpHandle) -> AppResult<String> {
    let p = h.session.canonicalize(".").await.map_err(sftp_err)?;
    Ok(h.names.decode(p.as_bytes()))
}

pub async fn list(h: &SftpHandle, path: &str) -> AppResult<Listing> {
    let raw = h.names.encode(path);
    let canonical = h.session.canonicalize(raw).await.map_err(sftp_err)?;
    let dir = h.session.read_dir(canonical.clone()).await.map_err(sftp_err)?;
    let mut entries = Vec::new();
    for e in dir {
        let name = e.file_name();
        if !remote_name_ok(name.as_bytes()) {
            // 不是一个文件名（见 remote_name_ok）：不列出来——界面会拿它去拼本机路径
            tracing::warn!(name = %h.names.decode(name.as_bytes()), "SFTP：服务器给的名字不是一个文件名，没有列出");
            continue;
        }
        let full = join(&canonical, &name);
        let meta = e.metadata();
        let kind = kind_of(e.file_type());
        let (link_target, link_is_dir) = if kind == "symlink" {
            let target = h.session.read_link(full.clone()).await.ok().map(|t| h.names.decode(t.as_bytes()));
            let is_dir = h.session.metadata(full.clone()).await.map(|m| m.is_dir()).unwrap_or(false);
            (target, is_dir)
        } else {
            (None, false)
        };
        entries.push(Entry {
            name: h.names.decode(name.as_bytes()),
            path: h.names.decode(full.as_bytes()),
            kind,
            size: meta.size.unwrap_or(0),
            mtime: meta.mtime,
            mode: meta.permissions.unwrap_or(0) & 0o7777,
            owner: meta.user.clone().or_else(|| meta.uid.map(|u| u.to_string())),
            group: meta.group.clone().or_else(|| meta.gid.map(|g| g.to_string())),
            link_target,
            link_is_dir,
        });
    }
    Ok(Listing { path: h.names.decode(canonical.as_bytes()), entries })
}

pub async fn mkdir(h: &SftpHandle, path: &str) -> AppResult<()> {
    let raw = h.names.encode(path);
    let Err(e) = h.session.create_dir(raw.clone()).await else { return Ok(()) };
    // 「已经有同名的了」服务器也只回一句 Failure：自己去看一眼
    if h.session.symlink_metadata(raw).await.is_ok() {
        let name = path.rsplit('/').next().unwrap_or(path);
        return Err(AppError::Ssh(format!("这里已经有一个叫「{name}」的了，没有新建")));
    }
    Err(sftp_err_for("建不了这个文件夹", "上级不是文件夹、磁盘满了、文件系统是只读的")(e))
}

pub async fn rename(h: &SftpHandle, from: &str, to: &str) -> AppResult<()> {
    let (from_name, to_name) = (from, to);
    let (from, to) = (h.names.encode(from), h.names.encode(to));
    // 新名字已经有东西占着：不改。下面的 posix-rename 会把目标原子地顶掉——把 a.conf 改名成已有的 b.conf，
    // b.conf 就悄悄没了，界面上没有任何提示
    if from_name != to_name && h.session.symlink_metadata(to.clone()).await.is_ok() && !only_case_differs(h, from_name, to_name).await {
        let name = to_name.rsplit('/').next().unwrap_or(to_name);
        return Err(AppError::Ssh(format!("这里已经有一个叫「{name}」的了，没有改名。要用这个名字，先把原来那个删掉或者改成别的名字")));
    }
    // posix-rename 可原子覆盖目标；服务器不支持时退回普通 rename
    match h.session.posix_rename(from.clone(), to.clone()).await {
        Ok(true) => Ok(()),
        _ => h.session.rename(from, to).await.map_err(sftp_err_for(
            "改不了名 / 挪不过去",
            "要挪到另一块磁盘上（服务器做不到，只能下载下来再传上去）、文件系统是只读的",
        )),
    }
}

/// 新名字查得到，其实就是这个文件自己：不分大小写的文件系统（macOS、Windows 上的服务器）上给文件改大小写。
/// 判断：两个名字在同一个目录里、只差大小写，而且目录里并没有一项正好叫新名字——
/// 有的话那是另一个文件（区分大小写的服务器上 a.txt 和 A.txt 可以同时存在），改过去会把它顶掉。
async fn only_case_differs(h: &SftpHandle, from: &str, to: &str) -> bool {
    let (Some((dir, a)), Some((dir_to, b))) = (from.rsplit_once('/'), to.rsplit_once('/')) else {
        return false;
    };
    if dir != dir_to || a.to_lowercase() != b.to_lowercase() {
        return false;
    }
    match h.session.read_dir(h.names.encode(if dir.is_empty() { "/" } else { dir })).await {
        Ok(entries) => !entries.into_iter().any(|e| h.names.decode(e.file_name().as_bytes()) == b),
        // 目录列不出来就没法确认：按「已经存在」处理，不冒顶掉别的文件的险
        Err(_) => false,
    }
}

pub async fn chmod(h: &SftpHandle, path: &str, mode: u32) -> AppResult<()> {
    let attrs = FileAttributes { permissions: Some(mode & 0o7777), ..FileAttributes::empty() };
    h.session
        .set_metadata(h.names.encode(path), attrs)
        .await
        .map_err(sftp_err_for("改不了权限", "这个文件系统不支持权限（比如挂上来的 Windows 共享、FAT 格式的盘）"))
}

const NO_UNLINK: &str = "文件被设成了不可删除、文件系统是只读的";
const NO_RMDIR: &str = "里面又多出了新的东西、它是一个挂载点、文件系统是只读的";

/// 删除文件或目录（目录递归删除）
pub async fn remove(h: &SftpHandle, path: &str) -> AppResult<()> {
    let raw = h.names.encode(path);
    let meta = h.session.symlink_metadata(raw.clone()).await.map_err(sftp_err)?;
    if meta.is_dir() {
        remove_dir_all(h, raw).await
    } else {
        h.session.remove_file(raw).await.map_err(sftp_err_for("删不掉", NO_UNLINK))
    }
}

/// 递归删除：用显式栈避免 async 递归；后序删除目录本身。
/// 删到一半删不动了：说清是里面的哪一项（原来只有一句「没有权限」，几千个文件里不知道是谁）
async fn remove_dir_all(h: &SftpHandle, root: SftpString) -> AppResult<()> {
    let s = &h.session;
    let at = |p: &SftpString, e: AppError| match e {
        AppError::Ssh(m) if p != &root => AppError::Ssh(format!("{}：{m}", h.names.decode(p.as_bytes()))),
        other => other,
    };
    let mut stack = vec![(root.clone(), false)];
    while let Some((dir, children_done)) = stack.pop() {
        if children_done {
            s.remove_dir(dir.clone()).await.map_err(|e| at(&dir, sftp_err_for("删不掉这个文件夹", NO_RMDIR)(e)))?;
            continue;
        }
        stack.push((dir.clone(), true));
        for e in s.read_dir(dir.clone()).await.map_err(|e| at(&dir, sftp_err(e)))? {
            let p = join(&dir, &e.file_name());
            // 符号链接只删链接本身，不进入目标
            if e.file_type() == FileType::Dir {
                stack.push((p, false));
            } else {
                s.remove_file(p.clone()).await.map_err(|e| at(&p, sftp_err_for("删不掉", NO_UNLINK)(e)))?;
            }
        }
    }
    Ok(())
}

// ---------------- 传输 ----------------

#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Upload,
    Download,
}

/// 目标已存在时的处理
#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum OnExists {
    Overwrite,
    Skip,
    /// 自动改名：name (1).ext
    Rename,
    /// 从已有长度继续（目标比源短时）；目标更长或相等则跳过
    Resume,
}

/// 传文件夹时没传成的一项
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FailedItem {
    /// 相对传的那个文件夹的路径
    pub name: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum TransferEvent {
    /// 已统计出总量（目录传输时先遍历）
    Start {
        total_bytes: u64,
        total_files: u64,
    },
    Progress {
        transferred: u64,
        total_bytes: u64,
        current: String,
        files_done: u64,
    },
    Done {
        transferred: u64,
        files_done: u64,
        files_skipped: u64,
        /// 传文件夹时没传成的有几个（别的照传了）；`failed` 里是其中前若干个和各自的原因
        #[serde(default)]
        files_failed: u64,
        #[serde(default)]
        failed: Vec<FailedItem>,
        /// 没有照原样传的地方（没跟进去的链接、跳过的特殊文件）
        #[serde(default)]
        notes: Vec<String>,
    },
    Error {
        message: String,
        transferred: u64,
    },
    Cancelled {
        transferred: u64,
    },
}

async fn remote_size(s: &SftpSession, p: SftpString) -> Option<u64> {
    s.metadata(p).await.ok().and_then(|m| m.size)
}

pub struct TransferRequest {
    pub direction: Direction,
    pub local: PathBuf,
    pub remote: String,
    pub on_exists: OnExists,
}

struct Progress {
    ch: IpcChannel<TransferEvent>,
    total_bytes: u64,
    transferred: u64,
    files_done: u64,
    files_skipped: u64,
    files_failed: u64,
    failed: Vec<FailedItem>,
    last: Instant,
}

impl Progress {
    fn add(&mut self, n: u64, current: &str) {
        self.transferred += n;
        if self.last.elapsed() >= PROGRESS_INTERVAL {
            self.last = Instant::now();
            let _ = self.ch.send(TransferEvent::Progress {
                transferred: self.transferred,
                total_bytes: self.total_bytes,
                current: current.to_string(),
                files_done: self.files_done,
            });
        }
    }

    /// 文件夹里的一项没传成：记下来，别的照传
    fn fail(&mut self, name: String, message: String) {
        self.files_failed += 1;
        if self.failed.len() < FAILED_SHOWN {
            self.failed.push(FailedItem { name, message });
        }
    }
}

/// 一项文件任务（目录传输会展开成多项）
struct Item {
    remote: SftpString,
    local: PathBuf,
    size: u64,
    display: String,
}

/// 传一个文件 / 读一个文件夹出的错
struct Trouble {
    /// 整个传输都没法往下做了（连接断了、本机磁盘满了）。false = 只是这一项不行，别的照传
    fatal: bool,
    message: String,
}

type ItemResult<T> = Result<T, Trouble>;

impl Trouble {
    fn one(message: String) -> Self {
        Self { fatal: false, message }
    }
    fn all(message: String) -> Self {
        Self { fatal: true, message }
    }
}

/// 服务器对一个请求的回答里的错（打开文件、查属性、建文件夹…）
fn remote_trouble(e: &russh_sftp::client::error::Error, what: &str, usual: &str) -> Trouble {
    use russh_sftp::client::error::Error as E;
    match e {
        E::Status(s) if matches!(s.status_code, StatusCode::NoConnection | StatusCode::ConnectionLost) => {
            Trouble::all("SFTP 连接已断开".into())
        }
        E::Status(s) if bare_failure(s) => Trouble::one(format!("{what}，服务器没有说原因（常见的是：{usual}）")),
        E::Status(s) => Trouble::one(format!("{what}：{}", status_text(s))),
        // 超时、通道出错：连接多半已经不行了，后面的一个个去试只会一个个等到超时
        E::Timeout => Trouble::all("SFTP 请求超时，连接可能已经断了".into()),
        E::IO(m) => Trouble::all(format!("SFTP 传输错误：{m}")),
        other => Trouble::all(format!("SFTP 错误：{other}")),
    }
}

/// 读写服务器上的文件出的错。russh-sftp 把服务器回的状态变成了只有一句话的 io::Error（状态码没了）；
/// 传输层的错（超时、连接断了）里面包着它自己的错误类型——靠这个分开
fn remote_io(e: &std::io::Error, what: &str, usual: &str) -> Trouble {
    if let Some(inner) = e.get_ref().and_then(|r| r.downcast_ref::<russh_sftp::client::error::Error>()) {
        return remote_trouble(inner, what, usual);
    }
    if e.kind() == std::io::ErrorKind::TimedOut {
        return Trouble::all("SFTP 请求超时，连接可能已经断了".into());
    }
    // 服务器回的那句话（OpenSSH 的 sftp-server 就这么几句）
    match e.to_string().as_str() {
        "Failure" | "" => Trouble::one(format!("{what}，服务器没有说原因（常见的是：{usual}）")),
        "Permission denied" => Trouble::one(format!("{what}：没有权限")),
        "No such file" => Trouble::one(format!("{what}：文件或目录不存在")),
        "Connection lost" | "No connection" => Trouble::all("SFTP 连接已断开".into()),
        said => Trouble::one(format!("{what}：{said}")),
    }
}

/// 本机读写文件出的错
fn local_trouble(e: &std::io::Error, what: &str, path: &Path) -> Trouble {
    use std::io::ErrorKind as K;
    let why = match e.kind() {
        K::StorageFull => "磁盘满了".to_string(),
        K::QuotaExceeded => "超出了磁盘配额".into(),
        K::PermissionDenied => "没有权限".into(),
        K::NotFound => "不存在".into(),
        K::IsADirectory => "这个名字已经是一个文件夹了".into(),
        K::NotADirectory => "上级不是文件夹".into(),
        K::InvalidFilename => "这个名字在这台电脑上不能用".into(),
        _ => e.to_string(),
    };
    Trouble {
        // 磁盘满了：后面的也都写不进去
        fatal: matches!(e.kind(), K::StorageFull | K::QuotaExceeded | K::WriteZero),
        message: format!("{what} {}：{why}", path.display()),
    }
}

/// 目标已存在时按策略决定：None 跳过；Some(offset) 覆盖/续传；Rename 由调用方另行处理
fn resolve_exists(on_exists: OnExists, existing_len: Option<u64>, src_len: u64) -> Option<u64> {
    let Some(len) = existing_len else { return Some(0) };
    match on_exists {
        OnExists::Overwrite | OnExists::Rename => Some(0),
        OnExists::Skip => None,
        OnExists::Resume => (len < src_len).then_some(len),
    }
}

fn renamed_path(p: &Path, n: u32) -> PathBuf {
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    p.with_file_name(format!("{stem} ({n}){ext}"))
}

fn renamed_sftp(p: &SftpString, n: u32) -> SftpString {
    let bytes = p.as_bytes();
    let slash = bytes.iter().rposition(|&b| b == b'/').map(|i| i + 1).unwrap_or(0);
    let (dir, name) = bytes.split_at(slash);
    let dot = name.iter().rposition(|&b| b == b'.').filter(|&i| i > 0);
    let (stem, ext) = match dot {
        Some(i) => (&name[..i], &name[i..]),
        None => (name, &b""[..]),
    };
    let mut out = dir.to_vec();
    out.extend_from_slice(stem);
    out.extend_from_slice(format!(" ({n})").as_bytes());
    out.extend_from_slice(ext);
    SftpString::from(out)
}

// 覆盖已有的文件：新内容先写到旁边的「<名字>.qimen-part」上，传完了再换到正式的名字上。
// 直接往原文件上写的话，一打开原来的内容就清空了——传到一半断了 / 出错了 / 被取消了，
// 原来那份没了，留下的是半个文件（正在被别的程序读着的配置、jar 包，读到的也是半个）。
//
// 上传时只对「一次写不完」的文件这么做（大于一个分块，见 upload_item）。换上去的是另一个文件：
// 原来那个文件上的硬链接、ACL、SELinux 标记不会跟过来；把单个文件挂进容器的（docker -v /etc/app.conf:/…），
// 容器里看到的还是旧的那个，要重启容器才换——小的配置文件正是最常这么挂、又最常「传上去让服务重新读一下」的，
// 而它们一次就写完了，本来也没有「传到一半」这回事。所以小文件照原来那样直接写（WinSCP 也是按大小分的）。

/// 本机的临时文件。没换成正式的名字就不留下（包括传输被取消、任务被中止的时候）
struct LocalPart {
    path: PathBuf,
    done: bool,
}

impl Drop for LocalPart {
    fn drop(&mut self) {
        if !self.done {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// 服务器上的临时文件
struct RemotePart {
    session: Arc<SftpSession>,
    path: SftpString,
    done: bool,
}

impl RemotePart {
    async fn remove(&mut self) {
        self.done = true;
        let _ = tokio::time::timeout(Duration::from_secs(10), self.session.remove_file(self.path.clone())).await;
    }
}

impl Drop for RemotePart {
    fn drop(&mut self) {
        // 传输被取消（任务被中止）时走到这里：没法在这儿等，另起一个任务去删
        if !self.done
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let (s, p) = (self.session.clone(), self.path.clone());
            rt.spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(10), s.remove_file(p)).await;
            });
        }
    }
}

fn part_path(p: &Path) -> PathBuf {
    let mut name = p.file_name().unwrap_or_default().to_os_string();
    name.push(PART_SUFFIX);
    p.with_file_name(name)
}

fn part_sftp(p: &SftpString) -> SftpString {
    let mut out = p.as_bytes().to_vec();
    out.extend_from_slice(PART_SUFFIX.as_bytes());
    SftpString::from(out)
}

async fn download_item(h: &SftpHandle, it: &Item, on_exists: OnExists, prog: &mut Progress) -> ItemResult<bool> {
    let existing = tokio::fs::metadata(&it.local).await.ok().map(|m| m.len());
    let Some(offset) = resolve_exists(on_exists, existing, it.size) else { return Ok(false) };
    let local = if on_exists == OnExists::Rename && existing.is_some() {
        (1..10_000).map(|n| renamed_path(&it.local, n)).find(|p| !p.exists()).unwrap_or_else(|| it.local.clone())
    } else {
        it.local.clone()
    };
    if let Some(dir) = local.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| local_trouble(&e, "本机建不了文件夹", dir))?;
    }
    let mut remote = h
        .session
        .open(it.remote.clone())
        .await
        .map_err(|e| remote_trouble(&e, "打不开服务器上的这个文件", "它是读不了的特殊文件"))?;

    // 覆盖本机已有的普通文件：走临时文件。是链接的照原来那样直接写（换上去会把链接本身换成普通文件）
    let old = match (on_exists, offset, existing) {
        (OnExists::Overwrite, 0, Some(_)) => tokio::fs::symlink_metadata(&local).await.ok().filter(|m| m.file_type().is_file()),
        _ => None,
    };
    let mut part = old.as_ref().map(|_| LocalPart { path: part_path(&local), done: false });
    let opened = match &part {
        Some(p) => tokio::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&p.path).await.ok(),
        None => None,
    };
    let mut file = match opened {
        Some(f) => f,
        None => {
            // 临时文件建不出来（文件夹不让写、名字太长）：照原来那样直接写
            if let Some(p) = part.as_mut() {
                p.done = true;
            }
            part = None;
            tokio::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(offset == 0)
                .open(&local)
                .await
                .map_err(|e| local_trouble(&e, "本机写不了", &local))?
        }
    };
    if offset > 0 {
        remote.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| remote_io(&e, "读服务器上的文件时出错", "文件在传输中被改动了"))?;
        file.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| local_trouble(&e, "本机写不了", &local))?;
        prog.add(offset, &it.display);
    }
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = remote
            .read(&mut buf)
            .await
            .map_err(|e| remote_io(&e, "读服务器上的文件时出错", "文件在传输中被改动了，或者它所在的磁盘出了问题"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).await.map_err(|e| local_trouble(&e, "本机写不了", &local))?;
        prog.add(n as u64, &it.display);
    }
    file.flush().await.map_err(|e| local_trouble(&e, "本机写不了", &local))?;
    if let Some(mut p) = part {
        // 关掉了才能改名（Windows 上开着的文件改不了名）；权限照原来那个文件的
        drop(file);
        if let Some(m) = &old {
            let _ = tokio::fs::set_permissions(&p.path, m.permissions()).await;
        }
        tokio::fs::rename(&p.path, &local).await.map_err(|e| {
            let mut t = local_trouble(&e, "新的内容下载完了，但换不到", &local);
            t.message.push_str("。原来的文件没有动");
            t
        })?;
        p.done = true;
    }
    Ok(true)
}

async fn upload_item(h: &SftpHandle, it: &Item, on_exists: OnExists, prog: &mut Progress) -> ItemResult<bool> {
    // 查得到 = 已存在（跟着链接走：链接指向的文件）
    let old = h.session.metadata(it.remote.clone()).await.ok();
    let existing = old.as_ref().and_then(|m| m.size);
    let Some(offset) = resolve_exists(on_exists, existing, it.size) else { return Ok(false) };
    let mut remote_path = it.remote.clone();
    if on_exists == OnExists::Rename && existing.is_some() {
        for n in 1..10_000 {
            let cand = renamed_sftp(&it.remote, n);
            if remote_size(&h.session, cand.clone()).await.is_none() {
                remote_path = cand;
                break;
            }
        }
    }
    let mut file = tokio::fs::File::open(&it.local).await.map_err(|e| local_trouble(&e, "读不了本机的", &it.local))?;

    // 覆盖服务器上已有的普通文件、而且一次写不完的：走临时文件（见上面的说明）
    let mut part: Option<RemotePart> = None;
    let mut remote = None;
    if let (OnExists::Overwrite, 0, Some(old)) = (on_exists, offset, &old)
        && it.size > CHUNK as u64
    {
        (part, remote) = open_remote_part(h, &remote_path, old).await;
    }
    let mut remote = match remote {
        Some(f) => f,
        None => {
            let flags = if offset > 0 {
                OpenFlags::WRITE | OpenFlags::APPEND
            } else {
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE
            };
            h.session.open_with_flags(remote_path.clone(), flags).await.map_err(|e| {
                remote_trouble(&e, "服务器上写不了这个文件", "这个名字已经是一个文件夹了、文件系统是只读的、磁盘满了")
            })?
        }
    };
    let sent: ItemResult<()> = async {
        const FULL: &str = "磁盘满了，或者超出了配额";
        if offset > 0 {
            file.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| local_trouble(&e, "读不了本机的", &it.local))?;
            remote.seek(std::io::SeekFrom::Start(offset)).await.map_err(|e| remote_io(&e, "服务器不收了", FULL))?;
            prog.add(offset, &it.display);
        }
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = file.read(&mut buf).await.map_err(|e| local_trouble(&e, "读不了本机的", &it.local))?;
            if n == 0 {
                break;
            }
            remote.write_all(&buf[..n]).await.map_err(|e| remote_io(&e, "传到一半服务器不收了", FULL))?;
            prog.add(n as u64, &it.display);
        }
        // 关闭时才等到最后几块的确认：磁盘满了常常是在这里才报出来
        remote.shutdown().await.map_err(|e| remote_io(&e, "传到最后服务器不收了", FULL))
    }
    .await;
    let Some(mut p) = part else {
        return sent.map(|()| true).map_err(|t| direct_write_trouble(t, on_exists, offset, existing.is_some()));
    };
    if let Err(t) = sent {
        // 没传成：临时文件删掉，原来的文件一个字节都没动过
        drop(remote);
        p.remove().await;
        return Err(Trouble { fatal: t.fatal, message: format!("{}。服务器上原来的文件没有动", t.message) });
    }
    // 换到正式的名字上。posix-rename 是原子的：别的程序看到的要么是原来的整个文件，要么是新的整个文件
    match h.session.posix_rename(p.path.clone(), remote_path.clone()).await {
        Ok(true) => {}
        // 服务器没有 posix-rename：普通的改名不肯顶掉已有的文件，只能先删再改
        Ok(false) => {
            let _ = h.session.remove_file(remote_path.clone()).await;
            if let Err(e) = h.session.rename(p.path.clone(), remote_path.clone()).await {
                // 新内容是完整的，留着
                p.done = true;
                let t = remote_trouble(&e, "新的内容已经传完，但换不到正式的名字上", "服务器不允许改名");
                return Err(Trouble {
                    fatal: t.fatal,
                    message: format!("{}。新的内容在「{}」里，把它改成正式的名字即可", t.message, h.names.decode(p.path.as_bytes())),
                });
            }
        }
        Err(e) => {
            p.remove().await;
            let t = remote_trouble(&e, "新的内容已经传完，但换不到正式的名字上", "服务器不允许改名");
            return Err(Trouble { fatal: t.fatal, message: format!("{}。服务器上原来的文件没有动", t.message) });
        }
    }
    p.done = true;
    Ok(true)
}

/// 直接往服务器上的文件里写、没写成。覆盖已有文件的（小文件、或者走不了临时文件的）：
/// 原来的内容一打开就清掉了，要让人知道留下的是不完整的
fn direct_write_trouble(t: Trouble, on_exists: OnExists, offset: u64, existed: bool) -> Trouble {
    if on_exists == OnExists::Overwrite && offset == 0 && existed {
        Trouble { fatal: t.fatal, message: format!("{}。服务器上的这个文件已经被改动、内容不完整，要重新传一次", t.message) }
    } else {
        t
    }
}

/// 给「覆盖已有文件」开一个临时文件。开不成（或者不该走这条路）就返回 (None, None)，调用方照原来那样直接写。
///
/// 不走临时文件的几种情况：
/// - 目标是链接：换上去会把链接本身换成普通文件；
/// - 文件夹里建不了新文件（只对这一个文件有写权限）；
/// - 文件的属主 / 属组不是我们、又改不过去：换上去之后属主就变成了登录的这个账号，
///   原来用这个文件的程序可能就读不了了（比如属于 www-data 的文件）。
async fn open_remote_part(
    h: &SftpHandle,
    target: &SftpString,
    old: &FileAttributes,
) -> (Option<RemotePart>, Option<russh_sftp::client::fs::File>) {
    let plain = h.session.symlink_metadata(target.clone()).await.is_ok_and(|m| m.file_type() == FileType::File);
    if !plain {
        return (None, None);
    }
    let path = part_sftp(target);
    let flags = OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE;
    let Ok(file) = h.session.open_with_flags(path.clone(), flags).await else { return (None, None) };
    let mut part = RemotePart { session: h.session.clone(), path: path.clone(), done: false };
    let mine = h.session.metadata(path.clone()).await.ok();
    let same_owner = mine.as_ref().is_some_and(|m| m.uid == old.uid && m.gid == old.gid);
    if !same_owner {
        let moved = match (old.uid, old.gid) {
            (Some(uid), Some(gid)) => {
                let attrs = FileAttributes { uid: Some(uid), gid: Some(gid), ..FileAttributes::empty() };
                h.session.set_metadata(path.clone(), attrs).await.is_ok()
            }
            _ => false,
        };
        if !moved {
            drop(file);
            part.remove().await;
            return (None, None);
        }
    }
    // 权限照原来那个文件的（改不了也不要紧：比默认的权限多不出什么）
    if let Some(mode) = old.permissions {
        let attrs = FileAttributes { permissions: Some(mode & 0o7777), ..FileAttributes::empty() };
        let _ = h.session.set_metadata(path, attrs).await;
    }
    (Some(part), Some(file))
}

/// 传文件夹时没有照原样传的东西（传完之后告诉用户）
#[derive(Default)]
struct Skipped {
    /// 指回这一路上经过的文件夹的链接（绕圈）
    loops: Vec<String>,
    /// 指向的东西不存在的链接
    dangling: Vec<String>,
    /// 设备、管道、套接字
    special: Vec<String>,
}

impl Skipped {
    fn notes(&self) -> Vec<String> {
        let list = |v: &[String]| {
            let shown: Vec<&str> = v.iter().take(3).map(String::as_str).collect();
            format!("{}{}", shown.join("、"), if v.len() > 3 { " 等" } else { "" })
        };
        let mut out = Vec::new();
        if !self.loops.is_empty() {
            out.push(format!("{} 个链接指回了上级的文件夹（跟进去会绕圈），没有跟进去：{}", self.loops.len(), list(&self.loops)));
        }
        if !self.dangling.is_empty() {
            out.push(format!("{} 个链接指向的东西不存在，跳过了：{}", self.dangling.len(), list(&self.dangling)));
        }
        if !self.special.is_empty() {
            out.push(format!("{} 个不是普通文件的（设备、管道、套接字），跳过了：{}", self.special.len(), list(&self.special)));
        }
        out
    }
}

/// 往下走的这一路上经过的文件夹（链接都解开之后的真实路径）。
/// 链接指向的文件夹已经在这一路上了 = 绕回来了：跟进去的话永远走不完
/// （服务器要到链接套了四十层才报错，在那之前每一层都把整棵树再列一遍）
struct Trail<P> {
    real: P,
    up: Option<Arc<Trail<P>>>,
}

impl<P: PartialEq> Trail<P> {
    fn root(real: P) -> Arc<Self> {
        Arc::new(Self { real, up: None })
    }

    /// 可以往下走就返回新的一段；绕回来了、或者深得不像话了（兜底）返回 None
    fn down(self: &Arc<Self>, real: P) -> Option<Arc<Self>> {
        let (mut at, mut depth) = (Some(self), 0);
        while let Some(t) = at {
            if t.real == real || depth >= MAX_DEPTH {
                return None;
            }
            (at, depth) = (t.up.as_ref(), depth + 1);
        }
        Some(Arc::new(Self { real, up: Some(self.clone()) }))
    }
}

/// 文件夹里一项的名字，相对传的那个文件夹来说（给用户看的）
fn shown_in(root: &str, full: &str) -> String {
    let rel = full.strip_prefix(root).filter(|_| !root.is_empty()).map(|r| r.trim_start_matches(['/', '\\']));
    rel.filter(|r| !r.is_empty()).unwrap_or(full).to_string()
}

/// 展开远端目录为文件列表（显式栈，保持相对结构）
async fn expand_remote(
    h: &SftpHandle,
    remote: SftpString,
    local: PathBuf,
    prog: &mut Progress,
    skipped: &mut Skipped,
) -> AppResult<Vec<Item>> {
    let mut items = Vec::new();
    let root = h.names.decode(remote.as_bytes());
    // 真实路径问不出来就用给的那个（只影响认绕圈）
    let real = h.session.canonicalize(remote.clone()).await.map(|p| p.as_bytes().to_vec()).unwrap_or_else(|_| remote.as_bytes().to_vec());
    let mut stack = vec![(remote, local, Trail::root(real), true)];
    while let Some((rdir, ldir, trail, top)) = stack.pop() {
        let dir_shown = h.names.decode(rdir.as_bytes());
        let entries = match h.session.read_dir(rdir.clone()).await {
            Ok(e) => e,
            Err(e) if top => return Err(sftp_err(e)),
            // 里面的一个文件夹读不了（没权限）：记下来，别的照下载。原来到这里整个下载就停了
            Err(e) => {
                let t = remote_trouble(&e, "读不了这个文件夹", "它所在的磁盘出了问题");
                if t.fatal {
                    return Err(AppError::Ssh(t.message));
                }
                prog.fail(shown_in(&root, &dir_shown), t.message);
                continue;
            }
        };
        if let Err(e) = tokio::fs::create_dir_all(&ldir).await {
            let t = local_trouble(&e, "本机建不了文件夹", &ldir);
            if t.fatal || top {
                return Err(AppError::Ssh(t.message));
            }
            prog.fail(shown_in(&root, &dir_shown), t.message);
            continue;
        }
        for e in entries {
            let name = e.file_name();
            let shown = h.names.decode(name.as_bytes());
            // 这个名字要拼进本机的路径：不是一个文件名的话（带路径分隔符、是 ..）会写到用户选的文件夹外面去。
            // 整个文件夹都不下载，说清是哪个名字——悄悄跳过的话用户不知道少了东西
            if !remote_name_ok(name.as_bytes()) || !local_name_ok(&shown) {
                return Err(AppError::Invalid(format!(
                    "服务器上「{dir_shown}」里有一项的名字是「{shown}」，它不能当成本机的文件名（里面有路径分隔符，或者是 ..）。为了不把文件写到你选的文件夹外面去，这个文件夹没有下载"
                )));
            }
            let rp = join(&rdir, &name);
            let lp = ldir.join(&shown);
            let rel = shown_in(&root, &h.names.decode(rp.as_bytes()));
            let file = |size: u64, rp: SftpString, lp: PathBuf| Item { display: h.names.decode(rp.as_bytes()), remote: rp, local: lp, size };
            match e.file_type() {
                FileType::Dir => {
                    let mut real = trail.real.clone();
                    if !real.ends_with(b"/") {
                        real.push(b'/');
                    }
                    real.extend_from_slice(name.as_bytes());
                    match trail.down(real) {
                        Some(t) => stack.push((rp, lp, t, false)),
                        None => skipped.loops.push(rel),
                    }
                }
                FileType::File => items.push(file(e.metadata().size.unwrap_or(0), rp, lp)),
                // 符号链接：按目标类型处理（目录则进入，文件则下载内容）
                FileType::Symlink => match h.session.metadata(rp.clone()).await {
                    Ok(m) if m.is_dir() => match h.session.canonicalize(rp.clone()).await {
                        Ok(real) => match trail.down(real.as_bytes().to_vec()) {
                            Some(t) => stack.push((rp, lp, t, false)),
                            None => skipped.loops.push(rel),
                        },
                        Err(_) => skipped.dangling.push(rel),
                    },
                    Ok(m) => items.push(file(m.size.unwrap_or(0), rp, lp)),
                    Err(_) => skipped.dangling.push(rel),
                },
                FileType::Other => skipped.special.push(rel),
            }
        }
    }
    Ok(items)
}

async fn expand_local(
    h: &SftpHandle,
    local: PathBuf,
    remote: SftpString,
    prog: &mut Progress,
    skipped: &mut Skipped,
) -> AppResult<Vec<Item>> {
    let mut items = Vec::new();
    let root = local.to_string_lossy().into_owned();
    let real = tokio::fs::canonicalize(&local).await.unwrap_or_else(|_| local.clone());
    let mut stack = vec![(local, remote, Trail::root(real), true)];
    while let Some((ldir, rdir, trail, top)) = stack.pop() {
        let dir_shown = shown_in(&root, &ldir.to_string_lossy());
        let mut rd = match tokio::fs::read_dir(&ldir).await {
            Ok(rd) => rd,
            Err(e) => {
                let t = local_trouble(&e, "读不了本机的文件夹", &ldir);
                if top {
                    return Err(AppError::Ssh(t.message));
                }
                prog.fail(dir_shown, t.message);
                continue;
            }
        };
        // 服务器上对应的文件夹：已经有了不算错（mkdir 对已有的文件夹报失败）；
        // 建不了、又确实没有的，这个文件夹里的东西都传不了——说一次，不要让里面每个文件各报一遍
        if let Err(e) = h.session.create_dir(rdir.clone()).await {
            let t = match h.session.metadata(rdir.clone()).await {
                Ok(m) if m.is_dir() => None,
                Ok(_) => Some(Trouble::one("服务器上已经有一个同名的文件，建不了这个文件夹".into())),
                Err(_) => Some(remote_trouble(&e, "服务器上建不了这个文件夹", "上级文件夹不让写、磁盘满了")),
            };
            if let Some(t) = t {
                if t.fatal || top {
                    return Err(AppError::Ssh(format!("{}：{}", h.names.decode(rdir.as_bytes()), t.message)));
                }
                prog.fail(dir_shown, t.message);
                continue;
            }
        }
        loop {
            let e = match rd.next_entry().await {
                Ok(Some(e)) => e,
                Ok(None) => break,
                Err(e) => {
                    prog.fail(dir_shown.clone(), local_trouble(&e, "读不了本机的文件夹", &ldir).message);
                    break;
                }
            };
            let lp = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let rp = join(&rdir, &h.names.encode(&name));
            let rel = shown_in(&root, &lp.to_string_lossy());
            let link = e.file_type().await.is_ok_and(|t| t.is_symlink());
            // 跟随符号链接
            let meta = match tokio::fs::metadata(&lp).await {
                Ok(m) => m,
                // 链接指向的东西不存在（或者链接自己绕圈）：跳过。原来到这里整个上传就失败了
                Err(_) if link => {
                    skipped.dangling.push(rel);
                    continue;
                }
                Err(e) => {
                    prog.fail(rel, local_trouble(&e, "读不了本机的", &lp).message);
                    continue;
                }
            };
            if meta.is_dir() {
                let real = if link { tokio::fs::canonicalize(&lp).await.ok() } else { Some(trail.real.join(e.file_name())) };
                match real.and_then(|r| trail.down(r)) {
                    Some(t) => stack.push((lp, rp, t, false)),
                    None => skipped.loops.push(rel),
                }
            } else if meta.is_file() {
                items.push(Item { display: lp.to_string_lossy().into_owned(), remote: rp, local: lp, size: meta.len() });
            } else {
                skipped.special.push(rel);
            }
        }
    }
    Ok(items)
}

/// 执行一次传输（单文件或整个目录），进度经 `ch` 推送。被中止时由调用方发送 Cancelled。
pub async fn run_transfer(h: Arc<SftpHandle>, req: TransferRequest, ch: IpcChannel<TransferEvent>) {
    // last 回拨一个间隔：第一块数据到达就立刻推一次进度，界面不会空等
    let first = Instant::now().checked_sub(PROGRESS_INTERVAL).unwrap_or_else(Instant::now);
    let mut prog = Progress {
        ch: ch.clone(),
        total_bytes: 0,
        transferred: 0,
        files_done: 0,
        files_skipped: 0,
        files_failed: 0,
        failed: Vec::new(),
        last: first,
    };
    let mut skipped = Skipped::default();
    let result: AppResult<()> = async {
        let remote = h.names.encode(&req.remote);
        // 传的是一个文件夹：里面的一项传不了不耽误别的；只传一个文件的，它传不了就是整个没传成
        let (items, folder, root) = match req.direction {
            Direction::Download => {
                let meta = h.session.metadata(remote.clone()).await.map_err(sftp_err)?;
                if meta.is_dir() {
                    (expand_remote(&h, remote, req.local.clone(), &mut prog, &mut skipped).await?, true, req.remote.clone())
                } else {
                    let one = Item { display: req.remote.clone(), remote, local: req.local.clone(), size: meta.size.unwrap_or(0) };
                    (vec![one], false, String::new())
                }
            }
            Direction::Upload => {
                let meta = tokio::fs::metadata(&req.local).await?;
                let shown = req.local.to_string_lossy().into_owned();
                if meta.is_dir() {
                    (expand_local(&h, req.local.clone(), remote, &mut prog, &mut skipped).await?, true, shown)
                } else {
                    (vec![Item { display: shown, remote, local: req.local.clone(), size: meta.len() }], false, String::new())
                }
            }
        };
        prog.total_bytes = items.iter().map(|i| i.size).sum();
        let _ = ch.send(TransferEvent::Start { total_bytes: prog.total_bytes, total_files: items.len() as u64 });
        for it in &items {
            let before = prog.transferred;
            let done = match req.direction {
                Direction::Download => download_item(&h, it, req.on_exists, &mut prog).await,
                Direction::Upload => upload_item(&h, it, req.on_exists, &mut prog).await,
            };
            match done {
                Ok(true) => prog.files_done += 1,
                Ok(false) => {
                    prog.files_skipped += 1;
                    // 跳过的文件按已完成计入进度，总进度条才会走到头
                    prog.transferred += it.size;
                }
                Err(t) if t.fatal || !folder => {
                    let so_far = if prog.files_done > 0 { format!("（前面已经传完 {} 个文件）", prog.files_done) } else { String::new() };
                    return Err(AppError::Ssh(format!("{}：{}{so_far}", it.display, t.message)));
                }
                // 文件夹里的一个没传成：记下来，接着传别的。原来到这里整个就停了——
                // 两千个文件里第三个没权限读，后面一千九百多个一个都不传
                Err(t) => {
                    prog.transferred = before + it.size;
                    prog.fail(shown_in(&root, &it.display), t.message);
                }
            }
        }
        Ok(())
    }
    .await;
    let _ = match result {
        Ok(()) => ch.send(TransferEvent::Done {
            transferred: prog.transferred,
            files_done: prog.files_done,
            files_skipped: prog.files_skipped,
            files_failed: prog.files_failed,
            failed: prog.failed,
            notes: skipped.notes(),
        }),
        Err(e) => ch.send(TransferEvent::Error { message: e.to_string(), transferred: prog.transferred }),
    };
}

// ---------------- 同步终端目录 ----------------

/// 在服务器上找到带会话标记的 shell 的当前目录。只支持有 /proc 的 Linux；找不到返回 None。
pub async fn detect_cwd(link: &Link, names: Names, session_tag: &str) -> AppResult<Option<String>> {
    if !session_tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-' | '.')) {
        return Err(AppError::Invalid("会话标记含非法字符".into()));
    }
    // 输出：pid ppid cwd（每个匹配进程一行）
    let script = format!(
        "for p in /proc/[0-9]*; do if tr '\\0' '\\n' < \"$p/environ\" 2>/dev/null | grep -qx 'LC_QIMEN_SID={session_tag}'; \
         then printf '%s %s %s\\n' \"${{p#/proc/}}\" \"$(cut -d' ' -f4 \"$p/stat\" 2>/dev/null)\" \"$(readlink \"$p/cwd\" 2>/dev/null)\"; fi; done 2>/dev/null"
    );
    // 到时限、被拒绝的时候通道也会关掉（原来到时限就直接返回，通道一直开着）
    let got = link.capture(&script, Duration::from_secs(10), 4 * 1024 * 1024).await?;
    if got.timed_out {
        return Err(AppError::Timeout("查询目录超时".into()));
    }
    if got.refused {
        return Err(AppError::Ssh("这台服务器不能执行命令（受限的 shell？），查不到终端所在的目录".into()));
    }
    Ok(pick_cwd(&names.decode(&got.out)))
}

/// 从「pid ppid cwd」行里选出最内层的 shell（不是其他匹配进程的父进程），多个时取 pid 最大的
fn pick_cwd(output: &str) -> Option<String> {
    let rows: Vec<(u32, u32, &str)> = output
        .lines()
        .filter_map(|l| {
            let mut it = l.splitn(3, ' ');
            let pid = it.next()?.parse().ok()?;
            let ppid = it.next()?.parse().ok()?;
            let cwd = it.next()?.trim();
            (!cwd.is_empty()).then_some((pid, ppid, cwd))
        })
        .collect();
    let parents: std::collections::HashSet<u32> = rows.iter().map(|r| r.1).collect();
    rows.iter()
        .filter(|r| !parents.contains(&r.0))
        .max_by_key(|r| r.0)
        .or_else(|| rows.iter().max_by_key(|r| r.0))
        .map(|r| r.2.to_string())
}

// ---------------- 传输任务表 ----------------

#[derive(Default)]
pub struct Transfers {
    tasks: Mutex<HashMap<String, tokio::task::AbortHandle>>,
}

impl Transfers {
    pub fn insert(&self, id: String, h: tokio::task::AbortHandle) {
        if let Ok(mut t) = self.tasks.lock() {
            t.insert(id, h);
        }
    }
    pub fn remove(&self, id: &str) {
        if let Ok(mut t) = self.tasks.lock() {
            t.remove(id);
        }
    }
    pub fn cancel(&self, id: &str) -> bool {
        self.tasks.lock().ok().and_then(|mut t| t.remove(id)).map(|h| h.abort()).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(code: StatusCode, said: &str) -> russh_sftp::client::error::Error {
        russh_sftp::client::error::Error::Status(russh_sftp::protocol::Status {
            id: 1,
            status_code: code,
            error_message: said.into(),
            language_tag: "en".into(),
        })
    }

    #[test]
    fn a_bare_failure_from_the_server_is_explained() {
        // OpenSSH 对磁盘满了、名字被占了、要跨磁盘移动……一律只回这一句。原来原样给用户看
        let e = sftp_err(status(StatusCode::Failure, "Failure")).to_string();
        assert_eq!(e, "操作失败，服务器没有说原因（它只回了一句 Failure）");
        // 知道在做什么的地方，说出常见的原因
        let e = sftp_err_for("改不了权限", "这个文件系统不支持权限")(status(StatusCode::Failure, "")).to_string();
        assert_eq!(e, "改不了权限，服务器没有说原因（常见的是：这个文件系统不支持权限）");
        // 服务器说了原因的，照它说的（别的服务器会说得具体些）
        assert_eq!(sftp_err(status(StatusCode::Failure, "Directory not empty")).to_string(), "Directory not empty");
        let e = sftp_err_for("删不掉", "x")(status(StatusCode::Failure, "Directory not empty")).to_string();
        assert_eq!(e, "Directory not empty");
        // 别的状态不受影响
        assert_eq!(sftp_err_for("删不掉", "x")(status(StatusCode::PermissionDenied, "Permission denied")).to_string(), "没有权限");
        assert_eq!(sftp_err(status(StatusCode::NoSuchFile, "No such file")).to_string(), "文件或目录不存在");
    }

    #[test]
    fn transfer_errors_are_sorted_into_this_file_only_and_cannot_go_on() {
        use russh_sftp::client::error::Error as E;
        let t = |e: &E| remote_trouble(e, "打不开", "是特殊文件");
        // 只是这一个不行：别的照传
        let one = t(&status(StatusCode::PermissionDenied, "Permission denied"));
        assert_eq!((one.fatal, one.message.as_str()), (false, "打不开：没有权限"));
        let one = t(&status(StatusCode::Failure, "Failure"));
        assert_eq!((one.fatal, one.message.as_str()), (false, "打不开，服务器没有说原因（常见的是：是特殊文件）"));
        // 连接没了、请求超时：后面的一个个去试只会一个个失败，整个停下
        assert!(t(&status(StatusCode::ConnectionLost, "Connection lost")).fatal);
        assert!(t(&E::Timeout).fatal && t(&E::IO("broken pipe".into())).fatal);

        // 读写文件时的错：服务器回的状态只剩一句话；传输层的错里面包着库自己的错误类型
        let io = |e: std::io::Error| remote_io(&e, "传到一半服务器不收了", "磁盘满了");
        let full = io(std::io::Error::other("Failure"));
        assert_eq!((full.fatal, full.message.as_str()), (false, "传到一半服务器不收了，服务器没有说原因（常见的是：磁盘满了）"));
        let denied = io(std::io::Error::other("Permission denied"));
        assert_eq!((denied.fatal, denied.message.as_str()), (false, "传到一半服务器不收了：没有权限"));
        assert!(io(std::io::Error::other("Connection lost")).fatal);
        assert!(io(std::io::Error::from(E::Timeout)).fatal);
        assert!(io(std::io::Error::from(E::UnexpectedBehavior("channel closed".into()))).fatal);
        let odd = io(std::io::Error::other("Quota exceeded"));
        assert_eq!((odd.fatal, odd.message.as_str()), (false, "传到一半服务器不收了：Quota exceeded"));

        // 本机：磁盘满了后面的也写不进去；别的只是这一个
        let p = Path::new("/data/x.bin");
        let full = local_trouble(&std::io::Error::from(std::io::ErrorKind::StorageFull), "本机写不了", p);
        assert_eq!((full.fatal, full.message.as_str()), (true, "本机写不了 /data/x.bin：磁盘满了"));
        let denied = local_trouble(&std::io::Error::from(std::io::ErrorKind::PermissionDenied), "读不了本机的", p);
        assert_eq!((denied.fatal, denied.message.as_str()), (false, "读不了本机的 /data/x.bin：没有权限"));
    }

    #[test]
    fn a_failed_direct_overwrite_says_the_file_on_the_server_is_now_incomplete() {
        let t = || Trouble::one("传到一半服务器不收了：没有权限".into());
        // 覆盖已有的文件、直接往上写的：原来的内容已经没了
        let said = direct_write_trouble(t(), OnExists::Overwrite, 0, true);
        assert_eq!(said.message, "传到一半服务器不收了：没有权限。服务器上的这个文件已经被改动、内容不完整，要重新传一次");
        assert!(!said.fatal);
        assert!(direct_write_trouble(Trouble::all("SFTP 连接已断开".into()), OnExists::Overwrite, 0, true).fatal);
        // 新文件、续传（从中间接着写）、自动改名（写的是另一个名字）：没有「原来的内容」这回事
        assert_eq!(direct_write_trouble(t(), OnExists::Overwrite, 0, false).message, "传到一半服务器不收了：没有权限");
        assert_eq!(direct_write_trouble(t(), OnExists::Resume, 4096, true).message, "传到一半服务器不收了：没有权限");
        assert_eq!(direct_write_trouble(t(), OnExists::Rename, 0, true).message, "传到一半服务器不收了：没有权限");
    }

    #[test]
    fn a_folder_already_on_the_way_down_is_not_entered_again() {
        let root = Trail::root("/srv/app".to_string());
        let logs = root.down("/srv/app/logs".into()).expect("没走过的可以进");
        // 链接指回这一路上经过的任何一层：绕圈
        assert!(logs.down("/srv/app".into()).is_none());
        assert!(logs.down("/srv/app/logs".into()).is_none());
        // 指到别处的照常进（哪怕别处也有同名的文件夹）
        let other = logs.down("/srv/other".into()).expect("别处的可以进");
        assert!(other.down("/srv/app/logs".into()).is_none(), "从别处绕回来也认得出");
        assert!(root.down("/srv/app/logs".into()).is_some(), "不在这一路上的不算");
        // 深得不像话：兜底
        let mut deep = Trail::root(0usize);
        for i in 1..=MAX_DEPTH {
            deep = deep.down(i).expect("还没到头");
        }
        assert!(deep.down(MAX_DEPTH + 1).is_none());

        // 给用户看的名字：相对传的那个文件夹
        assert_eq!(shown_in("/srv/app", "/srv/app/logs/a.log"), "logs/a.log");
        assert_eq!(shown_in("C:\\data", "C:\\data\\x\\y.txt"), "x\\y.txt");
        assert_eq!(shown_in("/srv/app", "/srv/app"), "/srv/app");
        assert_eq!(shown_in("", "/etc/hosts"), "/etc/hosts");

        // 没照原样传的：各一句，名字最多列三个
        let s = Skipped { loops: vec!["a".into()], dangling: (1..=5).map(|i| format!("d{i}")).collect(), special: vec![] };
        assert_eq!(s.notes(), ["1 个链接指回了上级的文件夹（跟进去会绕圈），没有跟进去：a", "5 个链接指向的东西不存在，跳过了：d1、d2、d3 等"]);
        assert!(Skipped::default().notes().is_empty());
    }

    #[test]
    fn names_from_the_server_must_be_single_file_names() {
        // 正常的名字：中文、空格、点开头、带反斜杠 / 冒号的（Linux 上是合法的文件名）
        for ok in ["a.txt", "报表 2026.xlsx", ".bashrc", "..hidden", "a..b", "x:y", "2026-12-13T10:00:00.log"] {
            assert!(remote_name_ok(ok.as_bytes()), "{ok}");
            assert!(local_name_ok(ok), "{ok}");
        }
        // GBK 的「功」第二个字节是反斜杠：不是路径分隔符
        assert!(remote_name_ok(&[0xb9, 0x5c, b'.', b't', b'x', b't']));
        // 不是一个文件名：会被拼成别处的路径
        for bad in ["", ".", "..", "../x", "x/../../.ssh/authorized_keys", "/etc/passwd", "a/b", "a\0b", "dir/"] {
            assert!(!remote_name_ok(bad.as_bytes()), "{bad:?}");
        }
        for bad in ["", ".", "..", "../x", "/etc/passwd", "a/b", "a\0b", "dir/"] {
            assert!(!local_name_ok(bad), "{bad:?}");
        }
        // Windows 上反斜杠是分隔符、X: 是盘符
        #[cfg(windows)]
        for bad in ["a\\b", "..\\..\\x", "D:evil"] {
            assert!(!local_name_ok(bad), "{bad:?}");
        }
        #[cfg(not(windows))]
        assert!(local_name_ok("a\\b"));
    }

    #[test]
    fn names_roundtrip_gbk() {
        let n = Names::new("GBK");
        let enc = n.encode("报表.xlsx");
        assert_eq!(enc.as_bytes(), &[0xb1, 0xa8, 0xb1, 0xed, b'.', b'x', b'l', b's', b'x']);
        assert_eq!(n.decode(enc.as_bytes()), "报表.xlsx");
        let u = Names::new("UTF-8");
        assert_eq!(u.decode("日志".as_bytes()), "日志");
    }

    #[test]
    fn rename_candidates() {
        assert_eq!(renamed_path(Path::new("/tmp/a.tar.gz"), 1), PathBuf::from("/tmp/a.tar (1).gz"));
        assert_eq!(renamed_path(Path::new("/tmp/README"), 2), PathBuf::from("/tmp/README (2)"));
        assert_eq!(renamed_sftp(&SftpString::from("/srv/.bashrc"), 1).as_bytes(), b"/srv/.bashrc (1)");
        assert_eq!(renamed_sftp(&SftpString::from("/srv/a.log"), 3).as_bytes(), b"/srv/a (3).log");
        assert_eq!(renamed_sftp(&SftpString::from("noext"), 1).as_bytes(), b"noext (1)");
    }

    #[test]
    fn exists_policy() {
        let t = |p: OnExists, existing: Option<u64>| resolve_exists(p, existing, 100);
        assert_eq!(t(OnExists::Overwrite, Some(50)), Some(0));
        assert_eq!(t(OnExists::Skip, Some(50)), None);
        assert_eq!(t(OnExists::Skip, None), Some(0));
        assert_eq!(t(OnExists::Resume, Some(50)), Some(50));
        assert_eq!(t(OnExists::Resume, Some(100)), None);
        assert_eq!(t(OnExists::Resume, Some(150)), None);
        assert_eq!(t(OnExists::Rename, Some(50)), Some(0));
    }

    #[test]
    fn picks_innermost_shell() {
        // 登录 shell 1000 → 子 shell 1010 → 正在运行的 vim 1020；都带标记
        let out = "1000 999 /home/u\n1010 1000 /home/u/proj\n1020 1010 /home/u/proj\n";
        assert_eq!(pick_cwd(out).as_deref(), Some("/home/u/proj"));
        assert_eq!(pick_cwd(""), None);
        assert_eq!(pick_cwd("12 1 \n"), None);
        // 两个并列的子进程：取 pid 大的
        assert_eq!(pick_cwd("1 0 /a\n5 1 /b\n7 1 /c\n").as_deref(), Some("/c"));
    }
}
