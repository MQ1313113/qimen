//! 版本号与自动更新（Tauri updater 插件的薄封装）。
//!
//! 更新源是 GitHub Releases 里的 `latest.json`（地址和公钥在 `tauri.conf.json` 的 `plugins.updater`）。
//! 更新包用 minisign 签名，公钥编进程序、私钥只在打包的电脑上（`TAURI_SIGNING_PRIVATE_KEY`），
//! 校验不过的包一律不安装。
//!
//! 做成自己的命令（而不是前端直接用插件的 JS API）：
//! - 错误统一翻成中文（`AppError::Update`），网络不通、没发布过 Release、签名不对各有一句；
//! - 下载进度走 `Channel<UpdateEvent>`，和烧录 / 压测一个写法；
//! - 界面测试的 mock 只要照着这几个命令名写。

use std::sync::Mutex;

use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, State};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::error::{AppError, AppResult};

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
#[tauri::command]
pub async fn update_check(app: AppHandle, state: State<'_, UpdaterState>) -> AppResult<Option<UpdateInfo>> {
    if endpoint_is_placeholder(&app) {
        return Err(AppError::Update(
            "还没有配置更新源（GitHub 仓库地址），见项目里的 docs/release.md".into(),
        ));
    }
    let updater = app.updater().map_err(map_err)?;
    let found = updater.check().await.map_err(map_err)?;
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
    let mut downloaded: u64 = 0;
    let chunk_channel = events.clone();
    let install_channel = events;
    let result = update
        .download_and_install(
            move |chunk_len, total| {
                downloaded += chunk_len as u64;
                let _ = chunk_channel.send(UpdateEvent::Progress { downloaded, total });
            },
            move || {
                let _ = install_channel.send(UpdateEvent::Installing);
            },
        )
        .await;
    match result {
        Ok(()) => {
            let mut pending = state.pending.lock().map_err(|_| AppError::Internal("更新状态锁已损坏".into()))?;
            *pending = None;
            Ok(())
        }
        Err(e) => Err(map_err(e)),
    }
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
}
