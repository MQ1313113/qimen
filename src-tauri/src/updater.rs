//! 版本号与自动更新（Tauri updater 插件的薄封装）。
//!
//! 更新源是 GitHub Releases 里的 `latest.json`（地址和公钥在 `tauri.conf.json` 的 `plugins.updater`）。
//! 更新包用 minisign 签名，公钥编进程序、私钥只在打包的电脑上（`TAURI_SIGNING_PRIVATE_KEY`），
//! 校验不过的包一律不安装。
//!
//! 国内直连 github.com 经常连接超时，所以检查更新和下载更新包时，直连和几个 GitHub 加速镜像
//! 同时发请求，谁先正常回应就用谁（`MIRRORS`）；下载到一半断了 / 卡住了就换下一个源，
//! 已经下到的部分用 Range 接着下。清单是镜像给的也没关系：装之前仍然按程序里的公钥验签，
//! 而且 `restore_update` 会要求签名里的版本号和清单上写的一致（防止拿旧版本的签名冒充新版本）。
//!
//! 做成自己的命令（而不是前端直接用插件的 JS API）：
//! - 错误统一翻成中文（`AppError::Update`），网络不通、没发布过 Release、签名不对各有一句；
//! - 下载进度走 `Channel<UpdateEvent>`，和烧录 / 压测一个写法；
//! - 界面测试的 mock 只要照着这几个命令名写。

use std::sync::Mutex;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{HeaderValue, ACCEPT, CONTENT_RANGE, RANGE};
use reqwest::StatusCode;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::task::JoinSet;

use crate::error::{AppError, AppResult};

/// GitHub 加速镜像（前缀式：原来的 GitHub 地址原样接在后面）。
/// 国内直连 github.com 常常连不上（连接超时），所以直连和镜像同时试。
const MIRRORS: &[&str] = &["https://ghproxy.net/", "https://gh-proxy.com/", "https://gh-proxy.org/"];

/// 检查更新：每个地址最多等这么久（直连没动静就不用等它了，用镜像的结果）
const CHECK_TIMEOUT: Duration = Duration::from_secs(12);
/// 下载更新包：连接超时、等响应头超时、多久没收到数据算卡住（卡住就换下一个源）
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const HEAD_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// 检查到的更新（送给界面；真正的 `Update` 留在后端，下载时用）
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub notes: Option<String>,
    /// 发布时间（Unix 秒）
    pub date: Option<i64>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum UpdateEvent {
    #[serde(rename_all = "camelCase")]
    Progress { downloaded: u64, total: Option<u64> },
    /// 下载完了，开始安装（校验签名、替换程序）
    Installing,
}

pub struct UpdaterState {
    pending: Mutex<Option<Update>>,
}

impl UpdaterState {
    pub fn new() -> Self {
        Self { pending: Mutex::new(None) }
    }
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self::new()
    }
}

/// `tauri.conf.json` 里的更新源还是占位地址（还没填 GitHub 仓库）
fn endpoint_is_placeholder(app: &AppHandle) -> bool {
    placeholder(app.config().plugins.0.get("updater"))
}

fn placeholder(updater: Option<&serde_json::Value>) -> bool {
    let Some(updater) = updater else {
        return true;
    };
    let Some(list) = updater.get("endpoints").and_then(|v| v.as_array()) else {
        return true;
    };
    list.is_empty()
        || list
            .iter()
            .all(|u| u.as_str().is_some_and(|s| s.contains("OWNER/REPO")))
}

/// `tauri.conf.json` 里配置的更新源（`plugins.updater.endpoints`）
fn configured_endpoints(app: &AppHandle) -> Vec<String> {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("endpoints"))
        .and_then(|v| v.as_array())
        .map(|list| list.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

/// 一个地址的候选列表：直连在前，GitHub 的地址后面再跟各个加速镜像。
/// 不是 GitHub 的地址（自己配的别的更新源）原样用，不加镜像。
fn candidates(url: &str) -> Vec<String> {
    let mut out = vec![url.to_string()];
    if url.starts_with("https://github.com/") {
        for m in MIRRORS {
            out.push(format!("{m}{url}"));
        }
    }
    out
}

/// 检查更新时所有要试的地址：配置的每个更新源各展开成「直连 + 镜像」，去掉重复的
fn manifest_candidates(endpoints: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for ep in endpoints {
        for c in candidates(ep) {
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    out
}

/// 网络请求失败的两类：超时 / 别的原因（原因只用来排错，给用户看的文字在 `net_message` 里）
#[derive(Debug, Clone, PartialEq)]
enum NetError {
    Timeout,
    Failed(String),
}

fn net_err(e: reqwest::Error) -> NetError {
    if e.is_timeout() {
        NetError::Timeout
    } else {
        NetError::Failed(e.to_string())
    }
}

/// 记下最后遇到的错；只要有一个是超时就算超时（国内直连 GitHub 就是卡在超时上）
fn keep_worse(cur: Option<NetError>, next: NetError) -> NetError {
    match (&cur, &next) {
        (Some(NetError::Timeout), _) => NetError::Timeout,
        _ => next,
    }
}

fn update_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .user_agent(concat!("Qimen/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// 取一个更新源的版本清单（`latest.json`）。`Ok(None)` = 服务器回 204（没有更新）。
/// 返回的不是带 `version` 的 JSON（比如镜像给了一个网页）也算失败，换下一个源。
async fn fetch_manifest(client: &reqwest::Client, url: &str) -> Result<Option<serde_json::Value>, NetError> {
    let resp = client
        .get(url)
        .header(ACCEPT, HeaderValue::from_static("application/json"))
        .send()
        .await
        .map_err(net_err)?;
    let status = resp.status();
    if status == StatusCode::NO_CONTENT {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(NetError::Failed(format!("HTTP {status}")));
    }
    let value: serde_json::Value = resp.json().await.map_err(net_err)?;
    if value.get("version").and_then(|v| v.as_str()).is_none() {
        return Err(NetError::Failed("返回的不是版本清单".into()));
    }
    Ok(Some(value))
}

/// 所有候选地址同时取清单，谁先拿到有效的就用谁（其余的请求直接取消）
async fn race_manifest(
    client: &reqwest::Client,
    urls: &[String],
    timeout: Duration,
) -> Result<Option<serde_json::Value>, NetError> {
    let mut set = JoinSet::new();
    for url in urls {
        let client = client.clone();
        let url = url.clone();
        set.spawn(async move {
            match tokio::time::timeout(timeout, fetch_manifest(&client, &url)).await {
                Ok(r) => r,
                Err(_) => Err(NetError::Timeout),
            }
        });
    }
    let mut last: Option<NetError> = None;
    while let Some(joined) = set.join_next().await {
        let res = joined.unwrap_or_else(|_| Err(NetError::Failed("请求被中止".into())));
        match res {
            Ok(found) => {
                set.abort_all();
                return Ok(found);
            }
            Err(e) => last = Some(keep_worse(last, e)),
        }
    }
    Err(last.unwrap_or_else(|| NetError::Failed("没有可用的更新源".into())))
}

fn check_message(e: NetError) -> AppError {
    match e {
        NetError::Timeout => AppError::Update("连接更新服务器超时，请检查网络后重试".into()),
        NetError::Failed(_) => AppError::Update("连不上更新服务器，请检查网络后重试".into()),
    }
}

fn download_message(e: NetError) -> AppError {
    match e {
        NetError::Timeout => AppError::Update("下载更新超时，请检查网络后重试".into()),
        NetError::Failed(m) => AppError::Update(format!("下载更新失败，请检查网络后重试（{m}）")),
    }
}

/// 解析 `Content-Range: bytes 100-199/200` → (起点, 终点, 总大小；`*` 时没有总大小)
fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (a, b) = range.split_once('-')?;
    let start: u64 = a.trim().parse().ok()?;
    let end: u64 = b.trim().parse().ok()?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    if end < start {
        return None;
    }
    Some((start, end, total))
}

/// 把更新包下载到内存里。
///
/// 候选地址同时发请求，谁先正常回应就从谁那里下；下到一半断了（或者卡住超过 `READ_TIMEOUT`）
/// 就换下一个还没失败的源，已经下到的部分带 `Range` 接着下。对方不认 Range（直接回 200 整个文件）
/// 就从 0 重新下。下完核对长度（知道总大小时）。
async fn download_from_sources(
    urls: &[String],
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<u8>, NetError> {
    let client = update_client().map_err(|e| NetError::Failed(e.to_string()))?;
    let mut alive: Vec<String> = urls.to_vec();
    let mut data: Vec<u8> = Vec::new();
    let mut total: Option<u64> = None;
    let mut last: Option<NetError> = None;

    while !alive.is_empty() {
        let offset = data.len() as u64;
        let mut set = JoinSet::new();
        for (i, url) in alive.iter().enumerate() {
            let client = client.clone();
            let url = url.clone();
            set.spawn(async move {
                let mut req = client.get(&url);
                if offset > 0 {
                    req = req.header(RANGE, format!("bytes={offset}-"));
                }
                let sent = tokio::time::timeout(HEAD_TIMEOUT, req.send()).await;
                let resp = match sent {
                    Ok(Ok(r)) => r,
                    Ok(Err(e)) => return (i, url, Err(net_err(e))),
                    Err(_) => return (i, url, Err(NetError::Timeout)),
                };
                let status = resp.status();
                if status == StatusCode::OK || status == StatusCode::PARTIAL_CONTENT {
                    (i, url, Ok(resp))
                } else {
                    (i, url, Err(NetError::Failed(format!("HTTP {status}"))))
                }
            });
        }

        let mut chosen: Option<(String, reqwest::Response)> = None;
        let mut dead: Vec<usize> = Vec::new();
        while let Some(joined) = set.join_next().await {
            let Ok((i, url, res)) = joined else { continue };
            match res {
                Ok(resp) => {
                    chosen = Some((url, resp));
                    break;
                }
                Err(e) => {
                    last = Some(keep_worse(last, e));
                    dead.push(i);
                }
            }
        }
        set.abort_all();
        drop(set);
        let none_dead = dead.is_empty();
        for i in dead.into_iter().rev() {
            alive.remove(i);
        }
        if chosen.is_none() && none_dead {
            // 任务被意外中止（比如 panic），没有结果可等：别在这里空转
            last = Some(NetError::Failed("请求被中止".into()));
            break;
        }

        let Some((url, resp)) = chosen else { continue };
        let status = resp.status();

        // 要了 Range 却回了 200：对方不支持续传，从头来
        if offset > 0 && status == StatusCode::OK {
            data.clear();
            total = None;
            on_progress(0, None);
        }

        if status == StatusCode::PARTIAL_CONTENT {
            // 续传：核对服务器给的起点就是我们想要的
            let start = data.len() as u64;
            let cr = resp.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(parse_content_range);
            match cr {
                Some((s, _e, t)) if s == start => {
                    if let Some(t) = t {
                        total = Some(t);
                    }
                }
                other => {
                    alive.retain(|u| u != &url);
                    last = Some(NetError::Failed(format!("续传位置对不上（想要 {start}，服务器给的是 {other:?}）")));
                    continue;
                }
            }
        }
        if let Some(len) = resp.content_length() {
            total = Some(data.len() as u64 + len);
        }

        let mut stream = resp.bytes_stream();
        let mut broke = false;
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(bytes) => {
                    data.extend_from_slice(&bytes);
                    on_progress(data.len() as u64, total);
                }
                Err(e) => {
                    last = Some(keep_worse(last, net_err(e)));
                    broke = true;
                    break;
                }
            }
        }
        if !broke {
            if let Some(t) = total
                && data.len() as u64 != t
            {
                // 连接正常结束但没收全：这个源不行，换下一个接着下
                last = Some(NetError::Failed(format!("下载不完整（{} / {t} 字节）", data.len())));
                alive.retain(|u| u != &url);
                continue;
            }
            return Ok(data);
        }
        // 中途断了：去掉这个源，下一轮从已经下到的位置接着下
        alive.retain(|u| u != &url);
    }
    Err(last.unwrap_or_else(|| NetError::Failed("没有可用的下载地址".into())))
}

fn map_err(e: tauri_plugin_updater::Error) -> AppError {
    use tauri_plugin_updater::Error as E;
    let msg = match &e {
        E::EmptyEndpoints => "还没有配置更新源。".to_string(),
        E::Reqwest(r) if r.is_timeout() => "连接更新服务器超时，请检查网络后重试".to_string(),
        E::Reqwest(_) => "连不上更新服务器，请检查网络后重试".to_string(),
        E::ReleaseNotFound => "更新服务器上没有找到版本信息（可能还没有发布过 Release）".to_string(),
        E::TargetNotFound(t) => format!("这次发布的更新包里没有当前系统 / 架构的版本（{t}）"),
        E::TargetsNotFound(t) => format!("这次发布的更新包里没有当前系统 / 架构的版本（{}）", t.join("、")),
        E::Minisign(_) => "更新包的签名校验没有通过，已取消安装".to_string(),
        E::Network(m) => format!("下载更新失败：{m}"),
        // 只读文件系统（macOS 的 App Translocation 就是这么报的）：程序替换不了自己
        E::Io(io) if io.raw_os_error() == Some(30) => {
            if translocated() {
                translocated_msg()
            } else {
                "更新失败：程序所在的磁盘是只读的，没法替换程序".to_string()
            }
        }
        other => format!("更新失败：{other}"),
    };
    AppError::Update(msg)
}

/// macOS 的 App Translocation：带着下载隔离属性、又没有签名公证的程序，系统会把它放到一个
/// 只读的随机目录（`…/AppTranslocation/<UUID>/d/…`）里运行——程序替换不了自己，自动更新装不上。
fn is_translocated(path: &std::path::Path) -> bool {
    cfg!(target_os = "macos") && path.to_string_lossy().contains("/AppTranslocation/")
}

fn translocated() -> bool {
    std::env::current_exe().is_ok_and(|p| is_translocated(&p))
}

fn translocated_msg() -> String {
    "更新没法安装：Qimen 现在是从只读的临时位置运行的（多半是直接从 .dmg 安装盘里打开的，或者没把程序拖进「应用程序」）。\n\
     请退出 Qimen，在访达里推出 Qimen 的安装盘，把 Qimen.app 拖进「应用程序」后再从那里打开；\n\
     如果已经是从「应用程序」打开的，在终端执行：xattr -dr com.apple.quarantine /Applications/Qimen.app 再重新打开。"
        .to_string()
}

/// 当前程序的版本号（来自 tauri.conf.json / Cargo.toml）
#[tauri::command]
pub async fn app_version(app: AppHandle) -> AppResult<String> {
    Ok(app.package_info().version.to_string())
}

/// 检查有没有新版本。没有就返回 null。
///
/// 更新源（`tauri.conf.json` 里的 GitHub 地址）和它的加速镜像同时请求，谁先给有效的清单用谁。
#[tauri::command]
pub async fn update_check(app: AppHandle, state: State<'_, UpdaterState>) -> AppResult<Option<UpdateInfo>> {
    if endpoint_is_placeholder(&app) {
        return Err(AppError::Update(
            "还没有配置更新源（GitHub 仓库地址），见项目里的 docs/release.md".into(),
        ));
    }
    let urls = manifest_candidates(&configured_endpoints(&app));
    let client = update_client().map_err(|e| AppError::Update(format!("更新失败：{e}")))?;
    let manifest = race_manifest(&client, &urls, CHECK_TIMEOUT).await.map_err(check_message)?;
    let Some(manifest) = manifest else {
        // 服务器回 204：没有更新
        let mut pending = state.pending.lock().map_err(|_| AppError::Internal("更新状态锁已损坏".into()))?;
        *pending = None;
        return Ok(None);
    };
    let updater = app.updater_builder().build().map_err(map_err)?;
    let found = updater.restore_update(manifest).map_err(map_err)?;
    let mut pending = state.pending.lock().map_err(|_| AppError::Internal("更新状态锁已损坏".into()))?;
    match found {
        Some(u) => {
            let info = UpdateInfo {
                version: u.version.clone(),
                notes: u.body.clone(),
                date: u.date.map(|d| d.unix_timestamp()),
            };
            *pending = Some(u);
            Ok(Some(info))
        }
        None => {
            *pending = None;
            Ok(None)
        }
    }
}

/// 下载并安装刚才检查到的更新。下载时校验签名，不通过就报错、不安装。
/// 装完之后要重启程序才生效（`app_restart`）。
///
/// 下载地址同样走「直连 + 加速镜像」，断了 / 卡住就换下一个源接着下。
#[tauri::command]
pub async fn update_install(
    state: State<'_, UpdaterState>,
    events: Channel<UpdateEvent>,
) -> AppResult<()> {
    // 开发版（tauri dev）的程序不在 .app / 安装目录里，换不了，别去动它
    if cfg!(debug_assertions) {
        return Err(AppError::Update("开发版不能自动安装更新，请用打包好的正式版".into()));
    }
    // 只读的临时位置里跑着（App Translocation）：下载完也装不上，先说清楚怎么办
    if translocated() {
        return Err(AppError::Update(translocated_msg()));
    }
    let update = {
        let pending = state.pending.lock().map_err(|_| AppError::Internal("更新状态锁已损坏".into()))?;
        pending
            .clone()
            .ok_or_else(|| AppError::Update("还没有检查到新版本，请先点「检查更新」".into()))?
    };
    let urls = candidates(update.download_url.as_str());
    let chunk_channel = events.clone();
    let bytes = download_from_sources(&urls, move |downloaded, total| {
        let _ = chunk_channel.send(UpdateEvent::Progress { downloaded, total });
    })
    .await
    .map_err(download_message)?;
    let _ = events.send(UpdateEvent::Installing);
    // 验签（minisign，公钥在程序里）不过不会装；和插件 `download_and_install` 的后半截一样
    update.install(&bytes).map_err(map_err)?;
    let mut pending = state.pending.lock().map_err(|_| AppError::Internal("更新状态锁已损坏".into()))?;
    *pending = None;
    Ok(())
}

/// 重启程序（装完更新后由用户点「立即重启」）
#[tauri::command]
pub async fn app_restart(app: AppHandle) -> AppResult<()> {
    app.restart();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn placeholder_endpoints_mean_not_configured() {
        assert!(placeholder(None));
        assert!(placeholder(Some(&json!({}))));
        assert!(placeholder(Some(&json!({ "endpoints": [] }))));
        assert!(placeholder(Some(&json!({
            "endpoints": ["https://github.com/OWNER/REPO/releases/latest/download/latest.json"]
        }))));
        assert!(!placeholder(Some(&json!({
            "endpoints": ["https://github.com/acme/qimen/releases/latest/download/latest.json"]
        }))));
    }

    #[test]
    fn github_urls_get_mirror_candidates_and_others_do_not() {
        let gh = "https://github.com/MQ1313113/qimen/releases/latest/download/latest.json";
        let list = candidates(gh);
        assert_eq!(list[0], gh, "直连排第一个");
        assert_eq!(list.len(), 1 + MIRRORS.len());
        for (m, got) in MIRRORS.iter().zip(&list[1..]) {
            assert_eq!(got, &format!("{m}{gh}"), "镜像 = 镜像前缀 + 原地址");
        }
        // 自己配的别的更新源原样用，不加镜像
        assert_eq!(candidates("https://updates.example.com/latest.json"), vec!["https://updates.example.com/latest.json"]);
        // 已经是镜像地址的不再套一层
        let mirrored = format!("{}https://github.com/acme/qimen/releases/latest/download/latest.json", MIRRORS[0]);
        assert_eq!(candidates(&mirrored), vec![mirrored]);
    }

    #[test]
    fn manifest_candidates_cover_every_endpoint_without_duplicates() {
        let gh = "https://github.com/MQ1313113/qimen/releases/latest/download/latest.json".to_string();
        let list = manifest_candidates(std::slice::from_ref(&gh));
        assert_eq!(list, candidates(&gh));
        // 两个更新源：直连一个、镜像一个，合起来没有重复
        let m = format!("{}https://github.com/other/repo/releases/latest/download/latest.json", MIRRORS[0]);
        let both = manifest_candidates(&[gh.clone(), m.clone()]);
        assert_eq!(both.len(), 1 + MIRRORS.len() + 1);
        assert_eq!(both.last().unwrap(), &m);
    }

    #[test]
    fn content_range_is_parsed() {
        assert_eq!(parse_content_range("bytes 100-199/200"), Some((100, 199, Some(200))));
        assert_eq!(parse_content_range("bytes 0-0/1"), Some((0, 0, Some(1))));
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, 9, None)));
        assert_eq!(parse_content_range("bytes 9-5/10"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range("bytes x-y/z"), None);
        assert_eq!(parse_content_range(""), None);
    }

    #[test]
    fn the_shipped_config_has_a_public_key() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let key = conf["plugins"]["updater"]["pubkey"].as_str().unwrap();
        assert!(key.len() > 40, "tauri.conf.json 里要有更新包签名的公钥");
        assert_eq!(conf["bundle"]["createUpdaterArtifacts"], json!(true));
    }

    #[test]
    fn spots_app_translocation() {
        let translated = std::path::Path::new(
            "/private/var/folders/b7/k528p2b978bdyjky3cb27hlc0000gn/T/AppTranslocation/901009C1-47BD-49C3-AEF7-06DD21EA9867/d/Qimen.app/Contents/MacOS/qimen",
        );
        // 只有 macOS 会被移到这个位置
        assert_eq!(is_translocated(translated), cfg!(target_os = "macos"));
        assert!(!is_translocated(std::path::Path::new("/Applications/Qimen.app/Contents/MacOS/qimen")));
        assert!(translocated_msg().contains("xattr -dr com.apple.quarantine"));
    }

    #[test]
    fn a_read_only_disk_says_so_in_chinese() {
        // EROFS = 30：App Translocation 装不上时 macOS 报的就是它
        let e = tauri_plugin_updater::Error::Io(std::io::Error::from_raw_os_error(30));
        let AppError::Update(msg) = map_err(e) else { panic!("应该是 AppError::Update") };
        assert!(msg.contains("只读"), "只读磁盘要说明白：{msg}");
        assert!(!msg.contains("os error 30"), "不要把英文的系统错误直接甩给用户：{msg}");
    }

    #[test]
    fn version_is_the_same_everywhere() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let pkg: serde_json::Value = serde_json::from_str(include_str!("../../package.json")).unwrap();
        assert_eq!(conf["version"].as_str(), Some(env!("CARGO_PKG_VERSION")), "tauri.conf.json 和 Cargo.toml 的版本号要一致（用 npm run version 改）");
        assert_eq!(pkg["version"].as_str(), Some(env!("CARGO_PKG_VERSION")), "package.json 和 Cargo.toml 的版本号要一致（用 npm run version 改）");
    }

    // ---- 下面是用本机假服务器测「镜像回退 / 断点续传」 ----

    /// 假 HTTP 服务器的回应：等 `delay_ms` 再发 `bytes`，然后关掉连接
    struct Reply {
        delay_ms: u64,
        bytes: Vec<u8>,
    }

    fn reply(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Reply {
        let mut out = format!("HTTP/1.1 {status}\r\n").into_bytes();
        for (k, v) in headers {
            out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
        }
        out.extend_from_slice(b"Connection: close\r\n\r\n");
        out.extend_from_slice(body);
        Reply { delay_ms: 0, bytes: out }
    }

    /// 起一个假 HTTP 服务器：每个连接读一次请求，按 `handler` 回应后关闭。返回它的地址。
    /// `handler` 拿到请求头（原样），返回 `Reply`。
    async fn serve(handler: impl Fn(&str) -> Reply + Send + Sync + 'static) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let handler = handler.clone();
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let r = handler(&req);
                    if r.delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(r.delay_ms)).await;
                    }
                    let _ = sock.write_all(&r.bytes).await;
                    let _ = sock.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    /// 请求头里的 Range 起点（`Range: bytes=40-` → Some(40)）
    fn range_start(req: &str) -> Option<u64> {
        for line in req.lines() {
            let lower = line.to_ascii_lowercase();
            if let Some(v) = lower.strip_prefix("range: bytes=") {
                return v.split('-').next().and_then(|s| s.trim().parse().ok());
            }
        }
        None
    }

    #[tokio::test]
    async fn manifest_race_uses_the_first_source_that_answers() {
        let bad = serve(|_| reply("500 Internal Server Error", &[], b"")).await;
        let good = serve(|_| reply("200 OK", &[("Content-Type", "application/json")], br#"{"version":"9.9.9","platforms":{}}"#)).await;
        let client = update_client().unwrap();
        let got = race_manifest(&client, &[format!("{bad}/latest.json"), format!("{good}/latest.json")], Duration::from_secs(2)).await.unwrap();
        assert_eq!(got.unwrap()["version"], "9.9.9");
    }

    #[tokio::test]
    async fn manifest_race_skips_a_page_that_is_not_a_manifest() {
        // 镜像返回了一个网页（200 但不是 JSON 清单）：不算数，换下一个源
        let page = serve(|_| reply("200 OK", &[("Content-Type", "text/html")], b"<html>blocked</html>")).await;
        let good = serve(|_| reply("200 OK", &[], br#"{"version":"1.2.3","platforms":{}}"#)).await;
        let client = update_client().unwrap();
        let got = race_manifest(&client, &[format!("{page}/latest.json"), format!("{good}/latest.json")], Duration::from_secs(2)).await.unwrap();
        assert_eq!(got.unwrap()["version"], "1.2.3");
    }

    #[tokio::test]
    async fn manifest_race_does_not_wait_for_a_silent_source() {
        // 一个源一直不回（模拟直连 GitHub 超时），另一个正常：不用等满超时就用正常那个
        let silent = serve(|_| Reply { delay_ms: 3000, bytes: Vec::new() }).await;
        let good = serve(|_| reply("200 OK", &[], br#"{"version":"2.0.0","platforms":{}}"#)).await;
        let client = update_client().unwrap();
        let started = std::time::Instant::now();
        let got = race_manifest(&client, &[format!("{silent}/latest.json"), format!("{good}/latest.json")], Duration::from_millis(600)).await.unwrap();
        assert_eq!(got.unwrap()["version"], "2.0.0");
        assert!(started.elapsed() < Duration::from_millis(1500), "不该等那个没回应的源");
    }

    #[tokio::test]
    async fn manifest_race_reports_timeout_when_every_source_is_silent() {
        let silent = serve(|_| Reply { delay_ms: 3000, bytes: Vec::new() }).await;
        let client = update_client().unwrap();
        let err = race_manifest(&client, &[format!("{silent}/latest.json")], Duration::from_millis(200)).await.unwrap_err();
        assert_eq!(err, NetError::Timeout);
        let AppError::Update(msg) = check_message(err) else { panic!() };
        assert!(msg.contains("超时"));
    }

    #[tokio::test]
    async fn manifest_204_means_no_update() {
        let empty = serve(|_| reply("204 No Content", &[], b"")).await;
        let client = update_client().unwrap();
        let got = race_manifest(&client, &[format!("{empty}/latest.json")], Duration::from_secs(2)).await.unwrap();
        assert!(got.is_none());
    }

    #[tokio::test]
    async fn download_resumes_from_another_source_after_a_break() {
        let full: Vec<u8> = (0..100u8).collect();
        // 第一个源：给 40 字节就断
        let broken = {
            let head = &full[..40];
            let mut r = reply("200 OK", &[("Content-Length", "100")], head);
            r.delay_ms = 0;
            r
        };
        let broken_body = broken.bytes.clone();
        let broken_srv = serve(move |_| Reply { delay_ms: 0, bytes: broken_body.clone() }).await;
        // 第二个源：要 Range 就给剩下的 60 字节（206）；没要 Range 就慢一点给整个文件
        let b_srv = {
            let full = full.clone();
            serve(move |req| match range_start(req) {
                Some(start) => {
                    let body = &full[start as usize..];
                    let total = full.len();
                    let mut r = reply(
                        "206 Partial Content",
                        &[("Content-Length", &body.len().to_string()), ("Content-Range", &format!("bytes {start}-{}/{}", total - 1, total))],
                        body,
                    );
                    r.delay_ms = 0;
                    r
                }
                None => {
                    let mut r = reply("200 OK", &[("Content-Length", &full.len().to_string())], &full);
                    r.delay_ms = 150;
                    r
                }
            })
            .await
        };
        type Seen = Arc<Mutex<Vec<(u64, Option<u64>)>>>;
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let got = download_from_sources(&[format!("{broken_srv}/a.tar.gz"), format!("{b_srv}/a.tar.gz")], move |d, t| {
            seen2.lock().unwrap().push((d, t));
        })
        .await
        .unwrap();
        assert_eq!(got, full, "断点续传后应该是完整的文件");
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|(d, _)| *d == 40), "第一个源下到 40 字节：{seen:?}");
        assert_eq!(seen.last().unwrap(), &(100, Some(100)), "进度接着走到 100");
    }

    #[tokio::test]
    async fn download_restarts_when_the_next_source_ignores_range() {
        let full: Vec<u8> = (0..100u8).collect();
        let broken_body = reply("200 OK", &[("Content-Length", "100")], &full[..40]).bytes;
        let broken_srv = serve(move |_| Reply { delay_ms: 0, bytes: broken_body.clone() }).await;
        // 第二个源不认 Range：不管要不要 Range 都回 200 整个文件
        let b_srv = {
            let full = full.clone();
            serve(move |_| {
                let mut r = reply("200 OK", &[("Content-Length", &full.len().to_string())], &full);
                r.delay_ms = 120;
                r
            })
            .await
        };
        let got = download_from_sources(&[format!("{broken_srv}/a.tar.gz"), format!("{b_srv}/a.tar.gz")], |_, _| {}).await.unwrap();
        assert_eq!(got, full);
    }

    #[tokio::test]
    async fn download_tries_the_next_source_when_one_returns_an_error() {
        let full: Vec<u8> = b"hello update package".to_vec();
        let bad = serve(|_| reply("404 Not Found", &[], b"")).await;
        let b_srv = {
            let full = full.clone();
            serve(move |_| reply("200 OK", &[("Content-Length", &full.len().to_string())], &full)).await
        };
        let got = download_from_sources(&[format!("{bad}/a.tar.gz"), format!("{b_srv}/a.tar.gz")], |_, _| {}).await.unwrap();
        assert_eq!(got, full);
    }

    #[tokio::test]
    async fn download_reports_failure_when_every_source_breaks() {
        let broken_body = reply("200 OK", &[("Content-Length", "100")], &[1u8; 10]).bytes;
        let a = serve(move |_| Reply { delay_ms: 0, bytes: broken_body.clone() }).await;
        let b = serve(|_| reply("500 Internal Server Error", &[], b"")).await;
        let err = download_from_sources(&[format!("{a}/a.tar.gz"), format!("{b}/a.tar.gz")], |_, _| {}).await.unwrap_err();
        let AppError::Update(msg) = download_message(err) else { panic!() };
        assert!(msg.contains("下载更新失败"), "{msg}");
    }

    #[tokio::test]
    async fn download_never_ends_with_a_partial_file() {
        // 两个源都只给了一半：宁可不给，不能返回半个文件（验签也会失败，但这里就拦住）
        let calls = Arc::new(AtomicUsize::new(0));
        let calls2 = calls.clone();
        let half = serve(move |_| {
            calls2.fetch_add(1, Ordering::SeqCst);
            reply("200 OK", &[("Content-Length", "100")], &[7u8; 50])
        })
        .await;
        let res = download_from_sources(&[format!("{half}/a.tar.gz")], |_, _| {}).await;
        assert!(res.is_err(), "只有一半不能算成功");
    }

    /// 真网络上的冒烟测试（默认不跑，要连外网）：
    /// `cargo test --lib updater -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn real_mirrors_serve_the_manifest_and_the_package() {
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let endpoints: Vec<String> = conf["plugins"]["updater"]["endpoints"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let client = update_client().unwrap();
        let started = std::time::Instant::now();
        let manifest = race_manifest(&client, &manifest_candidates(&endpoints), CHECK_TIMEOUT)
            .await
            .expect("直连或镜像应该能拿到清单")
            .expect("应该有清单");
        eprintln!("清单 {} 用时 {:?}", manifest["version"], started.elapsed());
        let url = manifest["platforms"]["darwin-aarch64"]["url"].as_str().expect("清单里要有 macOS 包地址").to_string();
        let started = std::time::Instant::now();
        let bytes = download_from_sources(&candidates(&url), |_, _| {}).await.expect("直连或镜像应该能下到更新包");
        assert!(bytes.len() > 1_000_000, "更新包不该这么小：{}", bytes.len());
        eprintln!("更新包 {} 字节，用时 {:?}", bytes.len(), started.elapsed());
    }
}
