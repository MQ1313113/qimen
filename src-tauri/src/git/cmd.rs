//! 跑 git 命令。同步的都在 `tokio::task::spawn_blocking` 里跑，不堵住异步运行时。
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::parse::{self, BranchInfo, Commit, CommitDetail, Diff, Identity, Remote, Stash, Status};
use crate::error::{AppError, AppResult};

/// 普通命令最多等这么久
const SHORT: Duration = Duration::from_secs(60);
/// 拉取 / 推送 / 抓取 / 克隆：网络慢的时候久一点
const NET: Duration = Duration::from_secs(600);

/// 一个仓库目录
#[derive(Debug, Clone)]
pub struct Git {
    pub dir: PathBuf,
}

/// git 进程的输出
#[derive(Debug)]
pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    fn combined(&self) -> String {
        let a = self.stderr.trim();
        let b = self.stdout.trim();
        if a.is_empty() {
            b.to_string()
        } else if b.is_empty() || a.contains(b) {
            a.to_string()
        } else {
            format!("{a}\n{b}")
        }
    }
    pub fn expect_ok(self) -> AppResult<Output> {
        if self.ok {
            Ok(self)
        } else if self.stderr.trim().is_empty() && self.stdout.trim().is_empty() {
            Err(AppError::Git("git 被中断了（可能是超时、被取消，或者没有权限）".into()))
        } else {
            Err(AppError::Git(parse::friendly_error(&self.combined())))
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncOpts {
    /// 抓取 / 拉取 / 推送的远程名（空 = 默认）
    pub remote: Option<String>,
    /// 推送到哪个分支（空 = 当前分支）
    pub branch: Option<String>,
    /// 推送时设成上游（-u）
    pub set_upstream: bool,
    /// 推送：--force-with-lease（安全一点的强制推送）
    pub force: bool,
    /// 推送：--tags
    pub tags: bool,
    /// 抓取：--prune
    pub prune: bool,
    /// 拉取：false = 只允许快进（--ff-only）；true = 允许产生合并提交
    pub merge: bool,
    /// 拉取：先 rebase
    pub rebase: bool,
    /// 抓取：--all
    pub all: bool,
}

impl Git {
    pub fn at(dir: &Path) -> Self {
        Self { dir: dir.to_path_buf() }
    }

    fn run_blocking(&self, args: &[&str], stdin: Option<String>, timeout: Duration, on_pid: Option<Box<dyn FnOnce(u32) + Send>>) -> AppResult<Output> {
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.dir)
            .args(args)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // 要密码时直接失败，不卡住等终端输入
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .env("GIT_EDITOR", "true")
            .env("GIT_PAGER", "cat")
            .env("PAGER", "cat")
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .env("GIT_OPTIONAL_LOCKS", "0");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd.spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                AppError::Git("没有找到 git 命令。先在这台电脑上安装 Git（git-scm.com），再重启 Qimen".into())
            } else {
                AppError::Git(format!("跑 git 命令失败：{e}"))
            }
        })?;
        if let Some(f) = on_pid {
            f(child.id());
        }
        // 标准输入单独一个线程写：数据多的时候不会和读输出互相卡住
        let writer = stdin.map(|s| {
            let mut si = child.stdin.take().unwrap();
            std::thread::spawn(move || {
                let _ = si.write_all(s.as_bytes());
            })
        });
        let mut so = child.stdout.take().unwrap();
        let mut se = child.stderr.take().unwrap();
        let to = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = std::io::Read::read_to_end(&mut so, &mut v);
            v
        });
        let te = std::thread::spawn(move || {
            let mut v = Vec::new();
            let _ = std::io::Read::read_to_end(&mut se, &mut v);
            v
        });
        let deadline = Instant::now() + timeout;
        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        kill(child.id());
                        let _ = child.kill();
                        break child.wait()?;
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(e) => return Err(AppError::Git(format!("等 git 结束的时候出错：{e}"))),
            }
        };
        if let Some(w) = writer {
            let _ = w.join();
        }
        let out = to.join().unwrap_or_default();
        let err = te.join().unwrap_or_default();
        if timed_out {
            return Err(AppError::Timeout(if timeout >= NET { "git 操作超过 10 分钟没有结束，已经停下".into() } else { "git 命令超过 60 秒没有结束，已经停下".into() }));
        }
        Ok(Output { ok: status.success(), stdout: String::from_utf8_lossy(&out).to_string(), stderr: String::from_utf8_lossy(&err).to_string() })
    }

    async fn run(&self, args: &[&str]) -> AppResult<Output> {
        self.run_timeout(args, None, SHORT).await
    }

    /// 给测试用的原样执行
    #[cfg(test)]
    pub(crate) async fn raw(&self, args: &[&str]) -> AppResult<Output> {
        self.run(args).await
    }

    async fn run_timeout(&self, args: &[&str], stdin: Option<String>, timeout: Duration) -> AppResult<Output> {
        let g = self.clone();
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        tokio::task::spawn_blocking(move || {
            let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
            g.run_blocking(&a, stdin, timeout, None)
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))?
    }

    /// 跑一条要成功的命令，返回标准输出
    async fn git(&self, args: &[&str]) -> AppResult<String> {
        Ok(self.run(args).await?.expect_ok()?.stdout)
    }

    // ------------------------------------------------------------ 仓库

    /// 这个文件夹所在仓库的根目录
    pub async fn toplevel(&self) -> AppResult<PathBuf> {
        let out = self.run(&["rev-parse", "--show-toplevel"]).await?;
        if !out.ok {
            let msg = out.combined();
            if msg.to_lowercase().contains("not a git repository") {
                return Err(AppError::Invalid(format!("这个文件夹不是 Git 仓库（或者它在仓库外面）：{}", self.dir.display())));
            }
            if msg.to_lowercase().contains("must be run in a work tree") {
                return Err(AppError::Invalid("这是裸仓库（bare），没有工作区，这里管不了。".into()));
            }
            return Err(AppError::Git(parse::friendly_error(&msg)));
        }
        let p = out.stdout.trim();
        if p.is_empty() {
            return Err(AppError::Invalid("这个文件夹不是 Git 仓库".into()));
        }
        Ok(PathBuf::from(p))
    }

    async fn git_dir(&self) -> AppResult<PathBuf> {
        Ok(PathBuf::from(self.git(&["rev-parse", "--absolute-git-dir"]).await?.trim()))
    }

    async fn operation_of(&self) -> Option<String> {
        let gd = self.git_dir().await.ok()?;
        let has = |n: &str| gd.join(n).exists();
        if has("rebase-merge") || has("rebase-apply") {
            return Some("rebase".into());
        }
        if has("MERGE_HEAD") {
            return Some("merge".into());
        }
        if has("CHERRY_PICK_HEAD") {
            return Some("cherry-pick".into());
        }
        if has("REVERT_HEAD") {
            return Some("revert".into());
        }
        if has("BISECT_LOG") {
            return Some("bisect".into());
        }
        None
    }

    pub async fn status(&self) -> AppResult<Status> {
        let root = self.toplevel().await?;
        let op = self.operation_of().await;
        // --untracked-files=all：没跟踪的目录展开成一个个文件（界面上能单独暂存 / 看差异）
        let out = self.run(&["-c", "core.quotepath=false", "status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all"]).await?.expect_ok()?;
        Ok(parse::status_v2(&out.stdout, &root.to_string_lossy(), op))
    }

    /// 一个文件的差异：暂存区里的（staged）或工作区里的。没跟踪的文件直接读出来拼成「新文件」的差异。
    pub async fn diff_file(&self, path: &str, staged: bool, untracked: bool) -> AppResult<Diff> {
        if untracked {
            let root = self.toplevel().await?;
            return untracked_diff(&root, path);
        }
        let args: Vec<&str> = if staged {
            vec!["-c", "core.quotepath=false", "diff", "--cached", "--no-color", "--no-ext-diff", "-U3", "--", path]
        } else {
            vec!["-c", "core.quotepath=false", "diff", "--no-color", "--no-ext-diff", "-U3", "--", path]
        };
        let out = self.run(&args).await?.expect_ok()?;
        Ok(parse::diff_text(&out.stdout))
    }

    // ------------------------------------------------------------ 暂存、丢弃、提交

    pub async fn stage(&self, paths: &[String]) -> AppResult<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let mut args = vec!["add", "-A", "--"];
        let ps: Vec<&str> = paths.iter().map(|s| s.as_str()).collect();
        args.extend(ps);
        self.run(&args).await?.expect_ok()?;
        Ok(())
    }

    pub async fn unstage(&self, paths: &[String]) -> AppResult<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let has_head = self.run(&["rev-parse", "--verify", "-q", "HEAD"]).await?.ok;
        let ps: Vec<&str> = paths.iter().map(|s| s.as_str()).collect();
        let mut args: Vec<&str> = if has_head { vec!["reset", "-q", "HEAD", "--"] } else { vec!["rm", "--cached", "-r", "-q", "--"] };
        args.extend(ps);
        self.run(&args).await?.expect_ok()?;
        Ok(())
    }

    /// 丢弃工作区的改动：没跟踪的文件删掉，其余用暂存区里的内容覆盖（`git checkout --`）
    pub async fn discard(&self, paths: &[String]) -> AppResult<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let st = self.status().await?;
        let untracked: Vec<&String> = paths.iter().filter(|p| st.files.iter().any(|f| &f.path == *p && f.untracked)).collect();
        let tracked: Vec<&String> = paths.iter().filter(|p| !untracked.contains(p)).collect();
        let ps: Vec<&str> = untracked.iter().map(|s| s.as_str()).collect();
        if !ps.is_empty() {
            let mut a = vec!["clean", "-fdq", "--"];
            a.extend(ps);
            self.run(&a).await?.expect_ok()?;
        }
        if !tracked.is_empty() {
            let ps: Vec<&str> = tracked.iter().map(|s| s.as_str()).collect();
            let mut a = vec!["checkout", "--"];
            a.extend(ps);
            self.run(&a).await?.expect_ok()?;
        }
        Ok(())
    }

    /// 一段改动（hunk）的暂存 / 取消暂存 / 丢弃。`mode`: stage / unstage / discard
    pub async fn apply_patch(&self, patch: &str, mode: &str) -> AppResult<()> {
        let args: Vec<&str> = match mode {
            "stage" => vec!["apply", "--cached", "--whitespace=nowarn", "-"],
            "unstage" => vec!["apply", "--cached", "--reverse", "--whitespace=nowarn", "-"],
            "discard" => vec!["apply", "--reverse", "--whitespace=nowarn", "-"],
            _ => return Err(AppError::Invalid(format!("不认识的补丁操作：{mode}"))),
        };
        self.run_timeout(&args, Some(patch.to_string()), SHORT).await?.expect_ok()?;
        Ok(())
    }

    pub async fn commit(&self, message: &str, amend: bool, all: bool) -> AppResult<String> {
        let msg = message.trim();
        if msg.is_empty() && !amend {
            return Err(AppError::Invalid("提交说明不能是空的".into()));
        }
        let mut args: Vec<&str> = vec!["commit"];
        if amend {
            args.push("--amend");
        }
        if all {
            args.push("-a");
        }
        if msg.is_empty() {
            args.push("--no-edit");
        } else {
            args.extend(["-F", "-"]);
        }
        let out = self.run_timeout(&args, (!msg.is_empty()).then(|| message.to_string()), SHORT).await?;
        if !out.ok {
            let c = out.combined();
            let low = c.to_lowercase();
            if low.contains("nothing to commit") || low.contains("no changes added to commit") {
                return Err(AppError::Git("没有要提交的改动（先把改动暂存一下）".into()));
            }
            if low.contains("you have unmerged files") || low.contains("unmerged files") {
                return Err(AppError::Git("还有冲突没解决：把冲突文件改好（或标记成已解决）再提交".into()));
            }
            if low.contains("cannot do a partial commit during a merge") {
                return Err(AppError::Git("正在合并中，不能只提交一部分文件".into()));
            }
            return Err(AppError::Git(parse::friendly_error(&c)));
        }
        Ok(self.git(&["rev-parse", "HEAD"]).await?.trim().to_string())
    }

    pub async fn last_message(&self) -> AppResult<String> {
        let out = self.run(&["log", "-1", "--format=%B"]).await?;
        Ok(if out.ok { out.stdout.trim_end().to_string() } else { String::new() })
    }

    // ------------------------------------------------------------ 历史

    pub async fn log(&self, rev: Option<&str>, skip: u32, limit: u32, search: Option<&str>, path: Option<&str>) -> AppResult<Vec<Commit>> {
        let mut args: Vec<String> = vec!["log".into(), format!("--format={}", parse::LOG_FMT), format!("-n{limit}"), format!("--skip={skip}"), "--topo-order".into()];
        if let Some(s) = search.filter(|s| !s.trim().is_empty()) {
            args.push(format!("--grep={}", s.trim()));
            args.push("--fixed-strings".into());
            args.push("--regexp-ignore-case".into());
        }
        if let Some(r) = rev.filter(|r| !r.trim().is_empty()) {
            args.push(no_dash(r, "分支或提交号")?.to_string());
        }
        if let Some(p) = path.filter(|p| !p.is_empty()) {
            args.push("--".into());
            args.push(p.to_string());
        }
        let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
        let out = self.run(&a).await?;
        if !out.ok {
            let low = out.combined().to_lowercase();
            if low.contains("does not have any commits yet") || low.contains("unknown revision") || low.contains("bad revision") || low.contains("ambiguous argument") {
                return Ok(Vec::new());
            }
            return Err(AppError::Git(parse::friendly_error(&out.combined())));
        }
        Ok(parse::log_records(&out.stdout))
    }

    async fn commit_meta(&self, hash: &str) -> AppResult<Commit> {
        let hash = no_dash(hash, "提交号")?;
        let out = self.run(&["show", "-s", &format!("--format={}", parse::LOG_FMT), hash]).await?.expect_ok()?;
        parse::log_records(&out.stdout).into_iter().next().ok_or_else(|| AppError::Git(format!("找不到这次提交：{hash}")))
    }

    pub async fn show(&self, hash: &str) -> AppResult<CommitDetail> {
        let hash = no_dash(hash, "提交号")?;
        let commit = self.commit_meta(hash).await?;
        let parent = commit.parents.first().map(|s| s.as_str());
        let (ns_out, num_out) = match parent {
            Some(p) => {
                let ns = self.run(&["diff-tree", "-r", "-z", "--no-commit-id", "--name-status", "-M", p, hash]).await?.expect_ok()?;
                let num = self.run(&["diff-tree", "-r", "-z", "--no-commit-id", "--numstat", "-M", p, hash]).await?.expect_ok()?;
                (ns.stdout, num.stdout)
            }
            None => {
                let ns = self.run(&["diff-tree", "-r", "-z", "--no-commit-id", "--name-status", "-M", "--root", hash]).await?.expect_ok()?;
                let num = self.run(&["diff-tree", "-r", "-z", "--no-commit-id", "--numstat", "-M", "--root", hash]).await?.expect_ok()?;
                (ns.stdout, num.stdout)
            }
        };
        let files = parse::commit_files(&ns_out, &num_out);
        Ok(CommitDetail { commit, files })
    }

    pub async fn commit_file_diff(&self, hash: &str, path: &str) -> AppResult<Diff> {
        let hash = no_dash(hash, "提交号")?;
        let commit = self.commit_meta(hash).await?;
        let out = match commit.parents.first() {
            Some(p) => self.run(&["-c", "core.quotepath=false", "diff", "--no-color", "--no-ext-diff", "-U3", p, hash, "--", path]).await?.expect_ok()?,
            None => self.run(&["-c", "core.quotepath=false", "diff-tree", "-p", "--no-commit-id", "--root", "--no-color", "-U3", hash, "--", path]).await?.expect_ok()?,
        };
        Ok(parse::diff_text(&out.stdout))
    }

    // ------------------------------------------------------------ 分支、标签

    pub async fn branches(&self) -> AppResult<BranchInfo> {
        let fmt = format!("--format={}", parse::REF_FMT);
        let out = self.run(&["for-each-ref", &fmt, "refs/heads", "refs/remotes", "refs/tags"]).await?.expect_ok()?;
        Ok(parse::branches(&out.stdout))
    }

    /// 切换分支（或到某个提交上）。`create`: 新建一个分支并切过去（`target` 是起点，可空 = 当前 HEAD）
    pub async fn checkout(&self, target: &str, create: Option<&str>) -> AppResult<()> {
        let t = target.trim();
        if let Some(name) = create {
            let name = name.trim();
            if name.is_empty() {
                return Err(AppError::Invalid("新分支的名字不能是空的".into()));
            }
            let chk = self.run(&["check-ref-format", "--branch", name]).await?;
            if !chk.ok {
                return Err(AppError::Invalid(format!("分支名「{name}」不符合 git 的规则（不能有空格、..、~、^、: 这些，也不能以 - 或 / 结尾）")));
            }
            let mut args = vec!["checkout", "-b", name];
            if !t.is_empty() && t != "HEAD" {
                args.push(t);
            }
            self.run(&args).await?.expect_ok()?;
            return Ok(());
        }
        let t = no_dash(t, "要切换的分支名")?;
        // 远程分支（origin/xxx）本地还没有同名的：建一个跟踪它的本地分支切过去
        let local = self.run(&["rev-parse", "--verify", "-q", &format!("refs/heads/{t}")]).await?.ok;
        if !local && t.contains('/') {
            let remote = self.run(&["rev-parse", "--verify", "-q", &format!("refs/remotes/{t}")]).await?.ok;
            if remote {
                let short = t.split_once('/').map(|(_, b)| b).unwrap_or(t);
                let exists = self.run(&["rev-parse", "--verify", "-q", &format!("refs/heads/{short}")]).await?.ok;
                if exists {
                    return Err(AppError::Invalid(format!("本地已经有叫「{short}」的分支了，先切过去再合并 / 重置它")));
                }
                let out = self.run(&["checkout", "-b", short, "--track", t]).await?;
                if !out.ok {
                    // 没有配置成 remote 的远程跟踪分支（--track 不认）：建一个同名分支，再试着设上上游
                    self.run(&["checkout", "-b", short, t]).await?.expect_ok()?;
                    let _ = self.run(&["branch", "--set-upstream-to", t, short]).await;
                }
                return Ok(());
            }
        }
        self.run(&["checkout", t]).await?.expect_ok()?;
        Ok(())
    }

    pub async fn branch_create(&self, name: &str, from: Option<&str>, checkout: bool) -> AppResult<()> {
        let n = name.trim();
        if n.is_empty() {
            return Err(AppError::Invalid("分支名不能是空的".into()));
        }
        // 用 git 自己的规则检查分支名
        let chk = self.run(&["check-ref-format", "--branch", n]).await?;
        if !chk.ok {
            return Err(AppError::Invalid(format!("分支名「{n}」不符合 git 的规则（不能有空格、..、~、^、: 这些，也不能以 - 或 / 结尾）")));
        }
        let exists = self.run(&["rev-parse", "--verify", "-q", &format!("refs/heads/{n}")]).await?.ok;
        if exists {
            return Err(AppError::Invalid(format!("已经有叫「{n}」的分支了")));
        }
        let mut args = if checkout { vec!["checkout", "-b", n] } else { vec!["branch", n] };
        if let Some(f) = from.filter(|f| !f.trim().is_empty()) {
            args.push(f.trim());
        }
        self.run(&args).await?.expect_ok()?;
        Ok(())
    }

    pub async fn branch_rename(&self, from: &str, to: &str) -> AppResult<()> {
        let from = no_dash(from, "原来的分支名")?;
        let t = to.trim();
        if t.is_empty() {
            return Err(AppError::Invalid("新的分支名不能是空的".into()));
        }
        let chk = self.run(&["check-ref-format", "--branch", t]).await?;
        if !chk.ok {
            return Err(AppError::Invalid(format!("分支名「{t}」不符合 git 的规则")));
        }
        self.run(&["branch", "-m", from, t]).await?.expect_ok()?;
        Ok(())
    }

    pub async fn branch_delete(&self, name: &str, force: bool) -> AppResult<()> {
        let name = no_dash(name, "分支名")?;
        self.run(&["branch", if force { "-D" } else { "-d" }, name]).await?.expect_ok()?;
        Ok(())
    }

    pub async fn merge(&self, branch: &str) -> AppResult<String> {
        let branch = no_dash(branch, "要合并的分支名")?;
        let out = self.run(&["merge", "--no-edit", branch]).await?;
        if !out.ok {
            let c = out.combined();
            if c.contains("CONFLICT") || c.contains("Automatic merge failed") {
                return Err(AppError::Git(format!("合并有冲突：在「更改」里解决冲突文件（改好后点「标记为已解决」），再提交。\n\n{c}")));
            }
            return Err(AppError::Git(parse::friendly_error(&c)));
        }
        Ok(out.stdout.trim().to_string())
    }

    /// 中止 / 继续 / 跳过进行中的操作
    pub async fn operation(&self, action: &str) -> AppResult<()> {
        let op = self.operation_of().await.ok_or_else(|| AppError::Invalid("现在没有进行中的合并 / 变基 / 拣选".into()))?;
        let args: Vec<&str> = match (op.as_str(), action) {
            ("merge", "abort") => vec!["merge", "--abort"],
            ("merge", "continue") => vec!["commit", "--no-edit"],
            ("rebase", "abort") => vec!["rebase", "--abort"],
            ("rebase", "continue") => vec!["rebase", "--continue"],
            ("rebase", "skip") => vec!["rebase", "--skip"],
            ("cherry-pick", "abort") => vec!["cherry-pick", "--abort"],
            ("cherry-pick", "continue") => vec!["cherry-pick", "--continue"],
            ("cherry-pick", "skip") => vec!["cherry-pick", "--skip"],
            ("revert", "abort") => vec!["revert", "--abort"],
            ("revert", "continue") => vec!["revert", "--continue"],
            ("revert", "skip") => vec!["revert", "--skip"],
            ("bisect", "abort") => vec!["bisect", "reset"],
            _ => return Err(AppError::Invalid(format!("这一步现在做不了：{op} / {action}"))),
        };
        self.run(&args).await?.expect_ok()?;
        Ok(())
    }

    pub async fn tag_create(&self, name: &str, target: Option<&str>, message: Option<&str>) -> AppResult<()> {
        let n = name.trim();
        if n.is_empty() {
            return Err(AppError::Invalid("标签名不能是空的".into()));
        }
        let chk = self.run(&["check-ref-format", &format!("refs/tags/{n}")]).await?;
        if !chk.ok {
            return Err(AppError::Invalid(format!("标签名「{n}」不符合 git 的规则")));
        }
        let mut args: Vec<&str> = vec!["tag"];
        if let Some(m) = message.filter(|m| !m.trim().is_empty()) {
            args.extend(["-a", "-m", m]);
        }
        args.push(n);
        if let Some(t) = target.filter(|t| !t.trim().is_empty()) {
            args.push(no_dash(t, "提交号")?);
        }
        self.run(&args).await?.expect_ok()?;
        Ok(())
    }

    pub async fn tag_delete(&self, name: &str) -> AppResult<()> {
        let name = no_dash(name, "标签名")?;
        self.run(&["tag", "-d", name]).await?.expect_ok()?;
        Ok(())
    }

    // ------------------------------------------------------------ 暂存（stash）

    pub async fn stashes(&self) -> AppResult<Vec<Stash>> {
        let out = self.run(&["stash", "list", "--format=%gd%x1f%H%x1f%ct%x1f%gs"]).await?;
        if !out.ok {
            return Ok(Vec::new());
        }
        Ok(parse::stashes(&out.stdout))
    }

    pub async fn stash_save(&self, message: Option<&str>, untracked: bool) -> AppResult<()> {
        let mut args: Vec<&str> = vec!["stash", "push"];
        if untracked {
            args.push("-u");
        }
        if let Some(m) = message.filter(|m| !m.trim().is_empty()) {
            args.extend(["-m", m.trim()]);
        }
        let out = self.run(&args).await?.expect_ok()?;
        if out.stdout.contains("No local changes to save") {
            return Err(AppError::Git("没有可以藏起来的改动".into()));
        }
        Ok(())
    }

    pub async fn stash_action(&self, index: u32, action: &str) -> AppResult<()> {
        let f = format!("stash@{{{index}}}");
        match action {
            "apply" | "pop" | "drop" => {}
            _ => return Err(AppError::Invalid(format!("不认识的 stash 操作：{action}"))),
        }
        self.run(&["stash", action, &f]).await?.expect_ok()?;
        Ok(())
    }

    // ------------------------------------------------------------ 重置、还原、拣选

    pub async fn reset(&self, target: &str, mode: &str) -> AppResult<()> {
        let target = no_dash(target, "要重置到的提交")?;
        let flag = match mode {
            "soft" => "--soft",
            "mixed" => "--mixed",
            "hard" => "--hard",
            _ => return Err(AppError::Invalid(format!("不认识的 reset 方式：{mode}"))),
        };
        self.run(&["reset", flag, target]).await?.expect_ok()?;
        Ok(())
    }

    pub async fn revert(&self, hash: &str) -> AppResult<String> {
        let hash = no_dash(hash, "提交号")?;
        let out = self.run(&["revert", "--no-edit", hash]).await?;
        if !out.ok {
            let c = out.combined();
            if c.contains("could not revert") && (c.contains("conflict") || c.contains("CONFLICT")) {
                return Err(AppError::Git(format!("还原有冲突：把冲突文件改好后点「继续」，或者「中止」。\n\n{c}")));
            }
            return Err(AppError::Git(parse::friendly_error(&c)));
        }
        Ok(out.stdout.trim().to_string())
    }

    pub async fn cherry_pick(&self, hash: &str) -> AppResult<String> {
        let hash = no_dash(hash, "提交号")?;
        let out = self.run(&["cherry-pick", hash]).await?;
        if !out.ok {
            let c = out.combined();
            if c.contains("CONFLICT") || c.contains("could not apply") {
                return Err(AppError::Git(format!("拣选有冲突：把冲突文件改好后点「继续」，或者「中止」。\n\n{c}")));
            }
            return Err(AppError::Git(parse::friendly_error(&c)));
        }
        Ok(out.stdout.trim().to_string())
    }

    // ------------------------------------------------------------ 远程

    pub async fn remotes(&self) -> AppResult<Vec<Remote>> {
        let out = self.run(&["remote", "-v"]).await?.expect_ok()?;
        Ok(parse::remotes(&out.stdout))
    }

    pub async fn remote_set(&self, name: &str, url: &str, add: bool) -> AppResult<()> {
        if name.trim().is_empty() || url.trim().is_empty() {
            return Err(AppError::Invalid("远程名和地址都不能是空的".into()));
        }
        if add {
            self.run(&["remote", "add", name.trim(), url.trim()]).await?.expect_ok()?;
        } else {
            self.run(&["remote", "set-url", name.trim(), url.trim()]).await?.expect_ok()?;
        }
        Ok(())
    }

    pub async fn remote_remove(&self, name: &str) -> AppResult<()> {
        self.run(&["remote", "remove", name]).await?.expect_ok()?;
        Ok(())
    }

    /// 拉取 / 推送 / 抓取：跑完才返回，把 git 的原话带回去
    pub async fn sync(&self, action: &str, opts: &SyncOpts, on_pid: impl FnOnce(u32) + Send + 'static) -> AppResult<String> {
        let mut args: Vec<String> = vec![action.to_string()];
        match action {
            "fetch" => {
                if opts.prune {
                    args.push("--prune".into());
                }
                if opts.all {
                    args.push("--all".into());
                }
                if let Some(r) = opts.remote.as_deref().filter(|r| !r.trim().is_empty()) {
                    args.push(r.trim().to_string());
                }
            }
            "pull" => {
                if opts.rebase {
                    args.push("--rebase".into());
                } else if opts.merge {
                    args.push("--no-rebase".into());
                    args.push("--no-edit".into());
                } else {
                    args.push("--ff-only".into());
                }
                if let Some(r) = opts.remote.as_deref().filter(|r| !r.trim().is_empty()) {
                    args.push(r.trim().to_string());
                    if let Some(b) = opts.branch.as_deref().filter(|b| !b.trim().is_empty()) {
                        args.push(b.trim().to_string());
                    }
                }
            }
            "push" => {
                if opts.set_upstream {
                    args.push("-u".into());
                }
                if opts.force {
                    args.push("--force-with-lease".into());
                }
                if opts.tags {
                    args.push("--tags".into());
                }
                if let Some(r) = opts.remote.as_deref().filter(|r| !r.trim().is_empty()) {
                    args.push(r.trim().to_string());
                    if let Some(b) = opts.branch.as_deref().filter(|b| !b.trim().is_empty()) {
                        args.push(b.trim().to_string());
                    }
                }
            }
            _ => return Err(AppError::Invalid(format!("不认识的远程操作：{action}"))),
        }
        let g = self.clone();
        let a: Vec<String> = args.clone();
        let out = tokio::task::spawn_blocking(move || {
            let r: Vec<&str> = a.iter().map(|s| s.as_str()).collect();
            g.run_blocking(&r, None, NET, Some(Box::new(on_pid)))
        })
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
        if !out.ok {
            return Err(AppError::Git(parse::friendly_error(&out.combined())));
        }
        let text = format!("{}{}", out.stdout.trim(), if out.stderr.trim().is_empty() { String::new() } else { format!("\n{}", out.stderr.trim()) });
        Ok(text.trim().to_string())
    }

    // ------------------------------------------------------------ 身份、忽略

    pub async fn identity(&self) -> AppResult<Identity> {
        let out = self.run(&["config", "--get-regexp", "^user\\.(name|email)$"]).await?;
        Ok(parse::identity(&out.stdout))
    }

    pub async fn identity_set(&self, name: &str, email: &str, global: bool) -> AppResult<()> {
        if name.trim().is_empty() || email.trim().is_empty() {
            return Err(AppError::Invalid("名字和邮箱都要填".into()));
        }
        let scope = if global { "--global" } else { "--local" };
        self.run(&["config", scope, "user.name", name.trim()]).await?.expect_ok()?;
        self.run(&["config", scope, "user.email", email.trim()]).await?.expect_ok()?;
        Ok(())
    }

    pub async fn ignore_add(&self, pattern: &str) -> AppResult<()> {
        let p = pattern.trim();
        if p.is_empty() {
            return Err(AppError::Invalid("要忽略的写法不能是空的".into()));
        }
        if p.contains('\n') || p.contains('\r') {
            return Err(AppError::Invalid("一行一个写法，这里只能填一个（不能换行）".into()));
        }
        let root = self.toplevel().await?;
        let file = root.join(".gitignore");
        let cur = std::fs::read_to_string(&file).unwrap_or_default();
        if cur.lines().any(|l| l.trim() == p) {
            return Ok(());
        }
        let sep = if cur.is_empty() || cur.ends_with('\n') { "" } else { "\n" };
        std::fs::write(&file, format!("{cur}{sep}{p}\n"))?;
        Ok(())
    }
}

/// 分支名 / 提交号这类参数不能以 `-` 开头（会被 git 当成选项）
fn no_dash<'a>(s: &'a str, what: &str) -> AppResult<&'a str> {
    let t = s.trim();
    if t.is_empty() {
        return Err(AppError::Invalid(format!("{what}不能是空的")));
    }
    if t.starts_with('-') {
        return Err(AppError::Invalid(format!("{what}不对：{t}")));
    }
    Ok(t)
}

/// 没跟踪的文件：读出来拼成一份「新文件」的差异（二进制 / 太大就只标一下）
fn untracked_diff(root: &Path, rel: &str) -> AppResult<Diff> {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    const MAX_LINES: usize = 5000;
    let full = root.join(rel);
    let meta = std::fs::metadata(&full).map_err(|e| AppError::Git(format!("读不了这个文件：{e}")))?;
    if meta.is_dir() {
        return Err(AppError::Git("这是一个文件夹，里面的文件在列表里各自列着呢".into()));
    }
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777
    };
    #[cfg(not(unix))]
    let mode = 0o644;
    let mut d = Diff { header: format!("diff --git a/{rel} b/{rel}\nnew file mode {mode:o}\n--- /dev/null\n+++ b/{rel}\n"), hunks: Vec::new(), binary: false, empty: false, added: 0, deleted: 0, status: "A".into(), new_file: true };
    let bytes = std::fs::read(&full).map_err(|e| AppError::Git(format!("读不了这个文件：{e}")))?;
    let head = &bytes[..bytes.len().min(8000)];
    if head.contains(&0) {
        d.binary = true;
        d.header.push_str(&format!("Binary files /dev/null and b/{rel} differ\n"));
        return Ok(d);
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<parse::DiffLine> = Vec::new();
    let mut n = 0u32;
    let mut truncated = false;
    for l in text.lines() {
        if n as usize >= MAX_LINES {
            truncated = true;
            break;
        }
        n += 1;
        lines.push(parse::DiffLine { kind: "+".into(), text: l.trim_end_matches('\r').to_string(), old_no: None, new_no: Some(n) });
    }
    d.added = n;
    d.hunks.push(parse::Hunk { header: format!("@@ -0,0 +1,{n} @@"), old_start: 0, old_count: 0, new_start: 1, new_count: n, lines });
    if (bytes.len() as u64) >= MAX_BYTES || truncated {
        d.header.push_str("# Qimen：文件太大，只显示了前 5000 行\n");
    }
    Ok(d)
}

/// 结束一个进程（取消远程操作用）
pub fn kill(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as i32, libc::SIGTERM);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).creation_flags(0x0800_0000).output();
    }
    #[cfg(not(any(unix, windows)))]
    let _ = pid;
}

pub async fn version() -> AppResult<String> {
    let g = Git::at(Path::new("."));
    let out = g.run_timeout(&["--version"], None, SHORT).await?;
    if !out.ok {
        return Err(AppError::Git(parse::friendly_error(&out.combined())));
    }
    Ok(out.stdout.trim().to_string())
}

pub async fn init(dir: &Path) -> AppResult<()> {
    if !dir.is_dir() {
        return Err(AppError::Invalid(format!("文件夹不存在：{}", dir.display())));
    }
    let g = Git::at(dir);
    g.run(&["init"]).await?.expect_ok()?;
    Ok(())
}

pub async fn clone(url: &str, target: &Path, on_pid: impl FnOnce(u32) + Send + 'static) -> AppResult<()> {
    let u = url.trim();
    if u.is_empty() {
        return Err(AppError::Invalid("仓库地址不能是空的".into()));
    }
    if target.exists() && std::fs::read_dir(target).map(|mut d| d.next().is_some()).unwrap_or(false) {
        return Err(AppError::Invalid(format!("文件夹 {} 已经有东西了，克隆要放一个空的文件夹", target.display())));
    }
    if let Some(p) = target.parent() {
        std::fs::create_dir_all(p)?;
    }
    // 在上一级目录里跑 git clone <url> <文件夹名>
    let parent = target.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let name = target.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let g = Git::at(&parent);
    let u = u.to_string();
    let out = tokio::task::spawn_blocking(move || g.run_blocking(&["clone", "--progress", &u, &name], None, NET, Some(Box::new(on_pid))))
        .await
        .map_err(|e| AppError::Internal(e.to_string()))??;
    if !out.ok {
        return Err(AppError::Git(parse::friendly_error(&out.combined())));
    }
    Ok(())
}
