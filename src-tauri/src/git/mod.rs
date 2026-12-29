//! Git 管理工具：管理本机的 Git 仓库（工具 → Git）。
//!
//! 做法：**调用系统里装着的 git 命令行**（不引入 libgit2 之类的库）——行为和用户在终端里敲的完全一致，
//! 钥匙串 / 凭据管理器、SSH 密钥、hooks、`.gitconfig` 里的设置全都照常生效，老仓库、新特性都不挑。
//! 解析只用「给机器读」的输出：`status --porcelain=v2 -z`、`log` 的自定义格式（字段用 \x1f 分隔、记录用 \x1e 分隔）、
//! `for-each-ref --format`，不解析给人看的文字。
//!
//! 几条规矩：
//! - 仓库列表（用户加进来的文件夹）存在数据目录的 `git-repos.json`，**只存路径和显示名**，不存任何凭据。
//! - 一律 `GIT_TERMINAL_PROMPT=0`、`GCM_INTERACTIVE=never`、`GIT_ASKPASS` 置空：要密码时 git 直接失败，
//!   不会卡住等一个永远不会出现的终端输入（报错里说清楚去配凭据 / SSH 密钥）。SSH 用 `BatchMode=yes`，同理。
//! - 会改动东西的操作（丢弃修改、删分支、强制推送、reset --hard…）都由界面先确认；后端不替用户「顺手」做别的。
//! - 路径参数一律放在 `--` 后面，文件名以 `-` 开头也不会被当成选项。
//! - 拉取 / 推送 / 抓取可以取消（结束 git 进程），超时 10 分钟；其余命令 60 秒。

pub mod cmd;
pub mod parse;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::State;

use crate::error::{AppError, AppResult};
pub use cmd::Git;
use parse::{BranchInfo, Commit, CommitDetail, Stash, Status};

// ---------------------------------------------------------------- 仓库列表

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepoEntry {
    pub id: String,
    pub path: String,
    pub name: String,
    /// 置顶（列表里排在最前面）
    #[serde(default)]
    pub pinned: bool,
    /// 上次打开的时间（毫秒）：列表按它排
    #[serde(default)]
    pub opened_at: i64,
}

pub struct GitManager {
    file: PathBuf,
    repos: Mutex<Vec<RepoEntry>>,
    /// 正在跑的远程操作（拉取 / 推送 / 抓取 / 克隆）：任务 ID → 进程号，「取消」用
    running: Arc<Mutex<HashMap<String, u32>>>,
}

impl GitManager {
    pub fn new(file: PathBuf) -> Self {
        let repos = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Vec<RepoEntry>>(&b).ok()).unwrap_or_default();
        Self { file, repos: Mutex::new(repos), running: Arc::new(Mutex::new(HashMap::new())) }
    }

    fn save(&self, list: &[RepoEntry]) -> AppResult<()> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.file.with_extension("json.part");
        std::fs::write(&tmp, serde_json::to_vec_pretty(list).map_err(|e| AppError::Internal(e.to_string()))?)?;
        std::fs::rename(&tmp, &self.file)?;
        Ok(())
    }

    fn lock(&self) -> AppResult<std::sync::MutexGuard<'_, Vec<RepoEntry>>> {
        self.repos.lock().map_err(|_| AppError::Internal("仓库列表的状态坏了".into()))
    }

    pub fn list(&self) -> AppResult<Vec<RepoEntry>> {
        let mut v = self.lock()?.clone();
        sort_repos(&mut v);
        Ok(v)
    }

    /// 加一个本地文件夹：必须是 Git 仓库（或在仓库里面——那就加它的根目录）。已经加过的直接返回那一条
    pub async fn add(&self, path: &str) -> AppResult<RepoEntry> {
        let p = PathBuf::from(path.trim());
        if !p.is_absolute() {
            return Err(AppError::Invalid("要选一个文件夹（完整路径）".into()));
        }
        if !p.is_dir() {
            return Err(AppError::Invalid(format!("文件夹不存在：{}", p.display())));
        }
        let root = Git::at(&p).toplevel().await?;
        let root_s = root.to_string_lossy().to_string();
        let mut list = self.lock()?;
        if let Some(e) = list.iter_mut().find(|e| same_path(&e.path, &root_s)) {
            e.opened_at = now_ms();
            let e = e.clone();
            self.save(&list)?;
            return Ok(e);
        }
        let name = root.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| root_s.clone());
        let e = RepoEntry { id: uuid::Uuid::new_v4().to_string(), path: root_s, name, pinned: false, opened_at: now_ms() };
        list.push(e.clone());
        self.save(&list)?;
        Ok(e)
    }

    pub fn update(&self, id: &str, name: Option<String>, pinned: Option<bool>, touch: bool) -> AppResult<RepoEntry> {
        let mut list = self.lock()?;
        let e = list.iter_mut().find(|e| e.id == id).ok_or_else(|| AppError::NotFound("这个仓库已经不在列表里了".into()))?;
        if let Some(n) = name {
            let n = n.trim();
            if n.is_empty() {
                return Err(AppError::Invalid("名字不能为空".into()));
            }
            e.name = n.to_string();
        }
        if let Some(p) = pinned {
            e.pinned = p;
        }
        if touch {
            e.opened_at = now_ms();
        }
        let e = e.clone();
        self.save(&list)?;
        Ok(e)
    }

    /// 从列表里去掉（**不删磁盘上的文件**）
    pub fn remove(&self, id: &str) -> AppResult<()> {
        let mut list = self.lock()?;
        let before = list.len();
        list.retain(|e| e.id != id);
        if list.len() == before {
            return Err(AppError::NotFound("这个仓库已经不在列表里了".into()));
        }
        self.save(&list)
    }

    pub fn path_of(&self, id: &str) -> AppResult<PathBuf> {
        let list = self.lock()?;
        let e = list.iter().find(|e| e.id == id).ok_or_else(|| AppError::NotFound("这个仓库已经不在列表里了".into()))?;
        let p = PathBuf::from(&e.path);
        if !p.is_dir() {
            return Err(AppError::NotFound(format!("文件夹不见了：{}（被移走或删掉了？可以从列表里去掉再重新添加）", e.path)));
        }
        Ok(p)
    }

    fn git(&self, id: &str) -> AppResult<Git> {
        Ok(Git::at(&self.path_of(id)?))
    }

    fn track(&self, job: &str, pid: Option<u32>) {
        if let Ok(mut g) = self.running.lock() {
            match pid {
                Some(p) => {
                    g.insert(job.to_string(), p);
                }
                None => {
                    g.remove(job);
                }
            }
        }
    }
}

fn sort_repos(v: &mut [RepoEntry]) {
    v.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.opened_at.cmp(&a.opened_at)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
}

fn same_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim_end_matches(['/', '\\']).to_string();
    if cfg!(any(target_os = "macos", windows)) { norm(a).to_lowercase() == norm(b).to_lowercase() } else { norm(a) == norm(b) }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

// ---------------------------------------------------------------- 一个仓库的概况

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoSummary {
    pub id: String,
    /// 当前分支；分离 HEAD 时是 null
    pub branch: Option<String>,
    pub detached: bool,
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// 有没有没提交的改动（含没跟踪的文件）
    pub changes: u32,
    pub conflicts: u32,
    /// 进行中的操作：merge / rebase / cherry-pick / revert / bisect；没有是 null
    pub operation: Option<String>,
    /// 读不出来的原因（文件夹没了、不是仓库了）；读得出来是 null
    pub error: Option<String>,
}

pub async fn summary(mgr: &GitManager, id: &str) -> RepoSummary {
    let blank = |e: String| RepoSummary { id: id.to_string(), branch: None, detached: false, head: None, upstream: None, ahead: 0, behind: 0, changes: 0, conflicts: 0, operation: None, error: Some(e) };
    let g = match mgr.git(id) {
        Ok(g) => g,
        Err(e) => return blank(e.to_string()),
    };
    match g.status().await {
        Ok(s) => RepoSummary {
            id: id.to_string(),
            branch: s.branch.clone(),
            detached: s.detached,
            head: s.head.clone(),
            upstream: s.upstream.clone(),
            ahead: s.ahead,
            behind: s.behind,
            changes: s.files.len() as u32,
            conflicts: s.files.iter().filter(|f| f.conflict).count() as u32,
            operation: s.operation.clone(),
            error: None,
        },
        Err(e) => blank(e.to_string()),
    }
}

// ---------------------------------------------------------------- 命令

#[tauri::command]
pub async fn git_version() -> AppResult<String> {
    cmd::version().await
}

#[tauri::command]
pub fn git_repos(mgr: State<'_, GitManager>) -> AppResult<Vec<RepoEntry>> {
    mgr.list()
}

#[tauri::command]
pub async fn git_repo_add(mgr: State<'_, GitManager>, path: String) -> AppResult<RepoEntry> {
    mgr.add(&path).await
}

#[tauri::command]
pub fn git_repo_update(mgr: State<'_, GitManager>, id: String, name: Option<String>, pinned: Option<bool>, touch: Option<bool>) -> AppResult<RepoEntry> {
    mgr.update(&id, name, pinned, touch.unwrap_or(false))
}

#[tauri::command]
pub fn git_repo_remove(mgr: State<'_, GitManager>, id: String) -> AppResult<()> {
    mgr.remove(&id)
}

/// 在一个文件夹下面找 Git 仓库（最多往下 4 层，最多 200 个；跳过 node_modules 这类大目录）
#[tauri::command]
pub async fn git_scan(path: String) -> AppResult<Vec<String>> {
    let root = PathBuf::from(path.trim());
    if !root.is_dir() {
        return Err(AppError::Invalid(format!("文件夹不存在：{}", root.display())));
    }
    tokio::task::spawn_blocking(move || scan_repos(&root, 4, 200)).await.map_err(|e| AppError::Internal(e.to_string()))
}

pub fn scan_repos(root: &Path, depth: usize, limit: usize) -> Vec<String> {
    const SKIP: &[&str] = &["node_modules", "target", ".build", "build", "dist", "vendor", "Pods", ".venv", "venv", "__pycache__", "Library", ".Trash"];
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, d)) = stack.pop() {
        if out.len() >= limit {
            break;
        }
        if dir.join(".git").exists() {
            out.push(dir.to_string_lossy().to_string());
            continue; // 仓库里面的子仓库（子模块）不单独列
        }
        if d >= depth {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .filter(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                !n.starts_with('.') && !SKIP.contains(&n.as_str())
            })
            .map(|e| e.path())
            .collect();
        subs.sort();
        subs.reverse();
        stack.extend(subs.into_iter().map(|p| (p, d + 1)));
    }
    out.sort();
    out
}

#[tauri::command]
pub async fn git_summaries(mgr: State<'_, GitManager>) -> AppResult<Vec<RepoSummary>> {
    let ids: Vec<String> = mgr.list()?.into_iter().map(|e| e.id).collect();
    let mgr = mgr.inner();
    let mut out = Vec::with_capacity(ids.len());
    // 一个个读（几十个仓库也就一两秒）；同时起太多 git 进程反而慢
    for id in ids {
        out.push(summary(mgr, &id).await);
    }
    Ok(out)
}

#[tauri::command]
pub async fn git_status(mgr: State<'_, GitManager>, id: String) -> AppResult<Status> {
    mgr.git(&id)?.status().await
}

#[tauri::command]
pub async fn git_diff(mgr: State<'_, GitManager>, id: String, path: String, staged: bool, untracked: bool) -> AppResult<parse::Diff> {
    mgr.git(&id)?.diff_file(&path, staged, untracked).await
}

#[tauri::command]
pub async fn git_stage(mgr: State<'_, GitManager>, id: String, paths: Vec<String>) -> AppResult<()> {
    mgr.git(&id)?.stage(&paths).await
}

#[tauri::command]
pub async fn git_unstage(mgr: State<'_, GitManager>, id: String, paths: Vec<String>) -> AppResult<()> {
    mgr.git(&id)?.unstage(&paths).await
}

/// 丢弃工作区里的修改（没跟踪的文件就是删掉）——界面已经确认过
#[tauri::command]
pub async fn git_discard(mgr: State<'_, GitManager>, id: String, paths: Vec<String>) -> AppResult<()> {
    mgr.git(&id)?.discard(&paths).await
}

/// 把 diff 里挑出来的几段（hunk）拼成一段补丁——前端只送第几段，补丁由后端照真正的 diff 拼，不会对不上
#[tauri::command]
pub async fn git_make_patch(mgr: State<'_, GitManager>, id: String, path: String, staged: bool, untracked: bool, hunks: Vec<usize>) -> AppResult<String> {
    let g = mgr.git(&id)?;
    let d = g.diff_file(&path, staged, untracked).await?;
    if untracked {
        return Err(AppError::Invalid("还没跟踪的文件只能整个文件一起处理".into()));
    }
    parse::build_patch(&d, &hunks).ok_or_else(|| AppError::Invalid("这几段改动拼不成补丁（文件可能刚被改过，刷新一下再试）".into()))
}

/// 暂存 / 取消暂存 / 丢弃一段改动（hunk）：界面送的是 `git_make_patch` 拼出来的补丁
#[tauri::command]
pub async fn git_apply_patch(mgr: State<'_, GitManager>, id: String, patch: String, mode: String) -> AppResult<()> {
    mgr.git(&id)?.apply_patch(&patch, &mode).await
}

#[tauri::command]
pub async fn git_commit(mgr: State<'_, GitManager>, id: String, message: String, amend: bool, all: bool) -> AppResult<String> {
    mgr.git(&id)?.commit(&message, amend, all).await
}

#[tauri::command]
pub async fn git_last_message(mgr: State<'_, GitManager>, id: String) -> AppResult<String> {
    mgr.git(&id)?.last_message().await
}

#[tauri::command]
pub async fn git_log(mgr: State<'_, GitManager>, id: String, rev: Option<String>, skip: u32, limit: u32, search: Option<String>, path: Option<String>) -> AppResult<Vec<Commit>> {
    mgr.git(&id)?.log(rev.as_deref(), skip, limit.clamp(1, 1000), search.as_deref(), path.as_deref()).await
}

#[tauri::command]
pub async fn git_show(mgr: State<'_, GitManager>, id: String, hash: String) -> AppResult<CommitDetail> {
    mgr.git(&id)?.show(&hash).await
}

#[tauri::command]
pub async fn git_commit_diff(mgr: State<'_, GitManager>, id: String, hash: String, path: String) -> AppResult<parse::Diff> {
    mgr.git(&id)?.commit_file_diff(&hash, &path).await
}

#[tauri::command]
pub async fn git_branches(mgr: State<'_, GitManager>, id: String) -> AppResult<BranchInfo> {
    mgr.git(&id)?.branches().await
}

#[tauri::command]
pub async fn git_checkout(mgr: State<'_, GitManager>, id: String, target: String, create: Option<String>) -> AppResult<()> {
    mgr.git(&id)?.checkout(&target, create.as_deref()).await
}

#[tauri::command]
pub async fn git_branch_create(mgr: State<'_, GitManager>, id: String, name: String, from: Option<String>, checkout: bool) -> AppResult<()> {
    mgr.git(&id)?.branch_create(&name, from.as_deref(), checkout).await
}

#[tauri::command]
pub async fn git_branch_rename(mgr: State<'_, GitManager>, id: String, from: String, to: String) -> AppResult<()> {
    mgr.git(&id)?.branch_rename(&from, &to).await
}

#[tauri::command]
pub async fn git_branch_delete(mgr: State<'_, GitManager>, id: String, name: String, force: bool) -> AppResult<()> {
    mgr.git(&id)?.branch_delete(&name, force).await
}

#[tauri::command]
pub async fn git_merge(mgr: State<'_, GitManager>, id: String, branch: String) -> AppResult<String> {
    mgr.git(&id)?.merge(&branch).await
}

/// 中止 / 继续进行中的操作（merge / rebase / cherry-pick / revert）
#[tauri::command]
pub async fn git_operation(mgr: State<'_, GitManager>, id: String, action: String) -> AppResult<()> {
    mgr.git(&id)?.operation(&action).await
}

#[tauri::command]
pub async fn git_tag_create(mgr: State<'_, GitManager>, id: String, name: String, target: Option<String>, message: Option<String>) -> AppResult<()> {
    mgr.git(&id)?.tag_create(&name, target.as_deref(), message.as_deref()).await
}

#[tauri::command]
pub async fn git_tag_delete(mgr: State<'_, GitManager>, id: String, name: String) -> AppResult<()> {
    mgr.git(&id)?.tag_delete(&name).await
}

#[tauri::command]
pub async fn git_stashes(mgr: State<'_, GitManager>, id: String) -> AppResult<Vec<Stash>> {
    mgr.git(&id)?.stashes().await
}

#[tauri::command]
pub async fn git_stash_save(mgr: State<'_, GitManager>, id: String, message: Option<String>, untracked: bool) -> AppResult<()> {
    mgr.git(&id)?.stash_save(message.as_deref(), untracked).await
}

/// apply / pop / drop
#[tauri::command]
pub async fn git_stash_action(mgr: State<'_, GitManager>, id: String, index: u32, action: String) -> AppResult<()> {
    mgr.git(&id)?.stash_action(index, &action).await
}

#[tauri::command]
pub async fn git_reset(mgr: State<'_, GitManager>, id: String, target: String, mode: String) -> AppResult<()> {
    mgr.git(&id)?.reset(&target, &mode).await
}

#[tauri::command]
pub async fn git_revert(mgr: State<'_, GitManager>, id: String, hash: String) -> AppResult<String> {
    mgr.git(&id)?.revert(&hash).await
}

#[tauri::command]
pub async fn git_cherry_pick(mgr: State<'_, GitManager>, id: String, hash: String) -> AppResult<String> {
    mgr.git(&id)?.cherry_pick(&hash).await
}

#[tauri::command]
pub async fn git_remotes(mgr: State<'_, GitManager>, id: String) -> AppResult<Vec<parse::Remote>> {
    mgr.git(&id)?.remotes().await
}

#[tauri::command]
pub async fn git_remote_set(mgr: State<'_, GitManager>, id: String, name: String, url: String, add: bool) -> AppResult<()> {
    mgr.git(&id)?.remote_set(&name, &url, add).await
}

#[tauri::command]
pub async fn git_remote_remove(mgr: State<'_, GitManager>, id: String, name: String) -> AppResult<()> {
    mgr.git(&id)?.remote_remove(&name).await
}

/// 拉取 / 推送 / 抓取：跑完才返回（git 的原话），`job` 用来取消
#[tauri::command]
pub async fn git_sync(mgr: State<'_, GitManager>, id: String, job: String, action: String, opts: cmd::SyncOpts) -> AppResult<String> {
    let g = mgr.git(&id)?;
    let running = mgr.running.clone();
    let j = job.clone();
    let r = g
        .sync(&action, &opts, move |pid| {
            if let Ok(mut m) = running.lock() {
                m.insert(j, pid);
            }
        })
        .await;
    mgr.track(&job, None);
    r
}

#[tauri::command]
pub async fn git_clone(mgr: State<'_, GitManager>, job: String, url: String, dir: String) -> AppResult<RepoEntry> {
    let target = PathBuf::from(dir.trim());
    {
        let running = mgr.running.clone();
        let j = job.clone();
        let r = cmd::clone(&url, &target, move |pid| {
            if let Ok(mut m) = running.lock() {
                m.insert(j, pid);
            }
        })
        .await;
        mgr.track(&job, None);
        r?;
    }
    mgr.add(&target.to_string_lossy()).await
}

#[tauri::command]
pub async fn git_init(mgr: State<'_, GitManager>, dir: String) -> AppResult<RepoEntry> {
    let target = PathBuf::from(dir.trim());
    cmd::init(&target).await?;
    mgr.add(&target.to_string_lossy()).await
}

#[tauri::command]
pub fn git_cancel(mgr: State<'_, GitManager>, job: String) -> AppResult<()> {
    let pid = mgr.running.lock().ok().and_then(|g| g.get(&job).copied());
    match pid {
        Some(p) => {
            cmd::kill(p);
            Ok(())
        }
        None => Ok(()), // 已经结束了
    }
}

/// 用户名、邮箱（这个仓库生效的那一份）——提交前看一眼是谁
#[tauri::command]
pub async fn git_identity(mgr: State<'_, GitManager>, id: String) -> AppResult<parse::Identity> {
    mgr.git(&id)?.identity().await
}

#[tauri::command]
pub async fn git_identity_set(mgr: State<'_, GitManager>, id: String, name: String, email: String, global: bool) -> AppResult<()> {
    mgr.git(&id)?.identity_set(&name, &email, global).await
}

#[tauri::command]
pub async fn git_ignore_add(mgr: State<'_, GitManager>, id: String, pattern: String) -> AppResult<()> {
    mgr.git(&id)?.ignore_add(&pattern).await
}

#[cfg(test)]
mod tests;
