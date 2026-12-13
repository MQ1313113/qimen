//! SFTP：复用终端所在的 SSH 连接打开 sftp 子系统，提供目录浏览、文件操作、上传下载队列。
//!
//! - 文件名按会话编码转换（GBK 服务器上的中文文件名不乱码）。
//! - 传输按 256KB 分块，多个请求同时在途；可取消；下载 / 上传都支持从已传完的位置续传。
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
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);
/// 单个 SFTP 请求的超时（慢链路上传大块数据也够用）
const REQUEST_TIMEOUT_SECS: u64 = 60;

// ---------------- 错误转换 ----------------

pub fn sftp_err(e: russh_sftp::client::error::Error) -> AppError {
    use russh_sftp::client::error::Error as E;
    match e {
        E::Status(s) => {
            let msg = match s.status_code {
                StatusCode::NoSuchFile => "文件或目录不存在".to_string(),
                StatusCode::PermissionDenied => "没有权限".to_string(),
                StatusCode::OpUnsupported => "服务器的 SFTP 不支持该操作".to_string(),
                StatusCode::NoConnection | StatusCode::ConnectionLost => "SFTP 连接已断开".to_string(),
                // 服务器的说明通常比状态码更具体（如 "Directory not empty"）
                _ if !s.error_message.is_empty() => s.error_message.clone(),
                other => format!("SFTP 操作失败（{other}）"),
            };
            AppError::Ssh(msg)
        }
        E::Timeout => AppError::Timeout("SFTP 请求超时".into()),
        E::IO(m) => AppError::Ssh(format!("SFTP 传输错误：{m}")),
        other => AppError::Ssh(format!("SFTP 错误：{other}")),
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
    h.session.create_dir(h.names.encode(path)).await.map_err(sftp_err)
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
        _ => h.session.rename(from, to).await.map_err(sftp_err),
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
    h.session.set_metadata(h.names.encode(path), attrs).await.map_err(sftp_err)
}

/// 删除文件或目录（目录递归删除）
pub async fn remove(h: &SftpHandle, path: &str) -> AppResult<()> {
    let raw = h.names.encode(path);
    let meta = h.session.symlink_metadata(raw.clone()).await.map_err(sftp_err)?;
    if meta.is_dir() {
        remove_dir_all(&h.session, raw).await
    } else {
        h.session.remove_file(raw).await.map_err(sftp_err)
    }
}

/// 递归删除：用显式栈避免 async 递归；后序删除目录本身
async fn remove_dir_all(s: &SftpSession, root: SftpString) -> AppResult<()> {
    let mut stack = vec![(root, false)];
    while let Some((dir, children_done)) = stack.pop() {
        if children_done {
            s.remove_dir(dir).await.map_err(sftp_err)?;
            continue;
        }
        stack.push((dir.clone(), true));
        for e in s.read_dir(dir.clone()).await.map_err(sftp_err)? {
            let p = join(&dir, &e.file_name());
            // 符号链接只删链接本身，不进入目标
            if e.file_type() == FileType::Dir {
                stack.push((p, false));
            } else {
                s.remove_file(p).await.map_err(sftp_err)?;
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
    },
    Error {
        message: String,
        transferred: u64,
    },
    Cancelled {
        transferred: u64,
    },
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
}

/// 一项文件任务（目录传输会展开成多项）
struct Item {
    remote: SftpString,
    local: PathBuf,
    size: u64,
    display: String,
}

async fn remote_size(s: &SftpSession, p: SftpString) -> Option<u64> {
    s.metadata(p).await.ok().and_then(|m| m.size)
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

async fn download_item(h: &SftpHandle, it: &Item, on_exists: OnExists, prog: &mut Progress) -> AppResult<bool> {
    let existing = tokio::fs::metadata(&it.local).await.ok().map(|m| m.len());
    let Some(offset) = resolve_exists(on_exists, existing, it.size) else { return Ok(false) };
    let local = if on_exists == OnExists::Rename && existing.is_some() {
        (1..10_000).map(|n| renamed_path(&it.local, n)).find(|p| !p.exists()).unwrap_or_else(|| it.local.clone())
    } else {
        it.local.clone()
    };
    if let Some(dir) = local.parent() {
        tokio::fs::create_dir_all(dir).await?;
    }
    let mut remote = h.session.open(it.remote.clone()).await.map_err(sftp_err)?;
    let mut file = tokio::fs::OpenOptions::new().write(true).create(true).truncate(offset == 0).open(&local).await?;
    if offset > 0 {
        remote.seek(std::io::SeekFrom::Start(offset)).await?;
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        prog.add(offset, &it.display);
    }
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = remote.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n]).await?;
        prog.add(n as u64, &it.display);
    }
    file.flush().await?;
    Ok(true)
}

async fn upload_item(h: &SftpHandle, it: &Item, on_exists: OnExists, prog: &mut Progress) -> AppResult<bool> {
    let existing = remote_size(&h.session, it.remote.clone()).await;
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
    let mut file = tokio::fs::File::open(&it.local).await?;
    let flags = if offset > 0 {
        OpenFlags::WRITE | OpenFlags::APPEND
    } else {
        OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE
    };
    let mut remote = h.session.open_with_flags(remote_path, flags).await.map_err(sftp_err)?;
    if offset > 0 {
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        remote.seek(std::io::SeekFrom::Start(offset)).await?;
        prog.add(offset, &it.display);
    }
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        remote.write_all(&buf[..n]).await?;
        prog.add(n as u64, &it.display);
    }
    remote.shutdown().await?;
    Ok(true)
}

/// 展开远端目录为文件列表（显式栈，保持相对结构）
async fn expand_remote(h: &SftpHandle, remote: SftpString, local: PathBuf) -> AppResult<Vec<Item>> {
    let mut items = Vec::new();
    let mut stack = vec![(remote, local)];
    while let Some((rdir, ldir)) = stack.pop() {
        tokio::fs::create_dir_all(&ldir).await?;
        for e in h.session.read_dir(rdir.clone()).await.map_err(sftp_err)? {
            let name = e.file_name();
            let shown = h.names.decode(name.as_bytes());
            // 这个名字要拼进本机的路径：不是一个文件名的话（带路径分隔符、是 ..）会写到用户选的文件夹外面去。
            // 整个文件夹都不下载，说清是哪个名字——悄悄跳过的话用户不知道少了东西
            if !remote_name_ok(name.as_bytes()) || !local_name_ok(&shown) {
                return Err(AppError::Invalid(format!(
                    "服务器上「{}」里有一项的名字是「{shown}」，它不能当成本机的文件名（里面有路径分隔符，或者是 ..）。为了不把文件写到你选的文件夹外面去，这个文件夹没有下载",
                    h.names.decode(rdir.as_bytes())
                )));
            }
            let rp = join(&rdir, &name);
            let lp = ldir.join(&shown);
            match e.file_type() {
                FileType::Dir => stack.push((rp, lp)),
                FileType::File => items.push(Item {
                    display: h.names.decode(rp.as_bytes()),
                    remote: rp,
                    local: lp,
                    size: e.metadata().size.unwrap_or(0),
                }),
                // 符号链接：按目标类型处理（目录则进入，文件则下载内容）
                FileType::Symlink => match h.session.metadata(rp.clone()).await {
                    Ok(m) if m.is_dir() => stack.push((rp, lp)),
                    Ok(m) => items.push(Item {
                        display: h.names.decode(rp.as_bytes()),
                        remote: rp,
                        local: lp,
                        size: m.size.unwrap_or(0),
                    }),
                    Err(_) => {} // 悬空链接，跳过
                },
                FileType::Other => {}
            }
        }
    }
    Ok(items)
}

async fn expand_local(h: &SftpHandle, local: PathBuf, remote: SftpString) -> AppResult<Vec<Item>> {
    let mut items = Vec::new();
    let mut stack = vec![(local, remote)];
    while let Some((ldir, rdir)) = stack.pop() {
        // 已存在则忽略错误（mkdir 对已存在目录会报失败）
        let _ = h.session.create_dir(rdir.clone()).await;
        let mut rd = tokio::fs::read_dir(&ldir).await?;
        while let Some(e) = rd.next_entry().await? {
            let lp = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            let rp = join(&rdir, &h.names.encode(&name));
            let meta = tokio::fs::metadata(&lp).await?; // 跟随符号链接
            if meta.is_dir() {
                stack.push((lp, rp));
            } else if meta.is_file() {
                items.push(Item {
                    display: lp.to_string_lossy().into_owned(),
                    remote: rp,
                    local: lp,
                    size: meta.len(),
                });
            }
        }
    }
    Ok(items)
}

/// 执行一次传输（单文件或整个目录），进度经 `ch` 推送。被中止时由调用方发送 Cancelled。
pub async fn run_transfer(h: Arc<SftpHandle>, req: TransferRequest, ch: IpcChannel<TransferEvent>) {
    // last 回拨一个间隔：第一块数据到达就立刻推一次进度，界面不会空等
    let first = Instant::now().checked_sub(PROGRESS_INTERVAL).unwrap_or_else(Instant::now);
    let mut prog =
        Progress { ch: ch.clone(), total_bytes: 0, transferred: 0, files_done: 0, files_skipped: 0, last: first };
    let result: AppResult<()> = async {
        let remote = h.names.encode(&req.remote);
        let items = match req.direction {
            Direction::Download => {
                let meta = h.session.metadata(remote.clone()).await.map_err(sftp_err)?;
                if meta.is_dir() {
                    expand_remote(&h, remote, req.local.clone()).await?
                } else {
                    vec![Item {
                        display: req.remote.clone(),
                        remote,
                        local: req.local.clone(),
                        size: meta.size.unwrap_or(0),
                    }]
                }
            }
            Direction::Upload => {
                let meta = tokio::fs::metadata(&req.local).await?;
                if meta.is_dir() {
                    expand_local(&h, req.local.clone(), remote).await?
                } else {
                    vec![Item {
                        display: req.local.to_string_lossy().into_owned(),
                        remote,
                        local: req.local.clone(),
                        size: meta.len(),
                    }]
                }
            }
        };
        prog.total_bytes = items.iter().map(|i| i.size).sum();
        let _ = ch.send(TransferEvent::Start { total_bytes: prog.total_bytes, total_files: items.len() as u64 });
        for it in &items {
            let done = match req.direction {
                Direction::Download => download_item(&h, it, req.on_exists, &mut prog).await,
                Direction::Upload => upload_item(&h, it, req.on_exists, &mut prog).await,
            }
            .map_err(|e| AppError::Ssh(format!("{}：{e}", it.display)))?;
            if done {
                prog.files_done += 1;
            } else {
                prog.files_skipped += 1;
                // 跳过的文件按已完成计入进度，总进度条才会走到头
                prog.transferred += it.size;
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
