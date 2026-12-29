//! git 输出的解析（纯函数，有单元测试）。只认「给机器读」的格式：
//! `status --porcelain=v2 -z`、自定义 `--format` 的 log、`for-each-ref --format`、`diff -U3` 的补丁。
use serde::Serialize;

// ---------------------------------------------------------------- 状态

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    /// 相对仓库根目录的路径（/ 分隔）
    pub path: String,
    /// 重命名 / 复制前的路径
    pub orig: Option<String>,
    /// 暂存区里的状态：null = 没暂存，其余是 M / A / D / R / C / T / U
    pub staged: Option<String>,
    /// 工作区里的状态（null = 工作区和暂存区一样）
    pub worktree: Option<String>,
    /// 有冲突（两边都改了 / 都删了…）
    pub conflict: bool,
    /// 没被跟踪
    pub untracked: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// 没提交的改动（不含没跟踪的文件）
    pub files: Vec<FileChange>,
    /// 当前分支；分离 HEAD 时 null
    pub branch: Option<String>,
    pub detached: bool,
    /// 当前提交（空仓库是 null）
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// 仓库根目录
    pub root: String,
    /// 进行中的操作：merge / rebase / cherry-pick / revert / bisect
    pub operation: Option<String>,
}

/// 解析 `git status --porcelain=v2 --branch -z`。`untracked` 的那种（`? path`）也在里面。
pub fn status_v2(out: &str, root: &str, operation: Option<String>) -> Status {
    let mut s = Status { root: root.to_string(), operation, ..Default::default() };
    let mut it = out.split('\0');
    while let Some(rec) = it.next() {
        if rec.is_empty() {
            continue;
        }
        if let Some(rest) = rec.strip_prefix("# ") {
            if let Some(v) = rest.strip_prefix("branch.oid ") {
                s.head = (v != "(initial)").then(|| v.to_string());
            } else if let Some(v) = rest.strip_prefix("branch.head ") {
                if v == "(detached)" {
                    s.detached = true;
                } else {
                    s.branch = Some(v.to_string());
                }
            } else if let Some(v) = rest.strip_prefix("branch.upstream ") {
                s.upstream = Some(v.to_string());
            } else if let Some(v) = rest.strip_prefix("branch.ab ") {
                for part in v.split_whitespace() {
                    if let Some(n) = part.strip_prefix('+') {
                        s.ahead = n.parse().unwrap_or(0);
                    } else if let Some(n) = part.strip_prefix('-') {
                        s.behind = n.parse().unwrap_or(0);
                    }
                }
            }
            continue;
        }
        let fields: Vec<&str> = rec.split(' ').collect();
        let kind = fields.first().copied().unwrap_or("");
        match kind {
            "1" => {
                // 1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>
                if fields.len() < 9 {
                    continue;
                }
                let (x, y) = xy_bytes(fields[1]);
                let path = fields[8..].join(" ");
                s.files.push(FileChange { path, orig: None, staged: x, worktree: y, conflict: false, untracked: false });
            }
            "2" => {
                // 2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>\0<origPath>
                if fields.len() < 10 {
                    continue;
                }
                let (x, y) = xy_bytes(fields[1]);
                let path = fields[9..].join(" ");
                let orig = it.next().map(|x| x.to_string());
                s.files.push(FileChange { path, orig, staged: x, worktree: y, conflict: false, untracked: false });
            }
            "u" => {
                // u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>
                if fields.len() < 11 {
                    continue;
                }
                let path = fields[10..].join(" ");
                s.files.push(FileChange { path, orig: None, staged: Some("U".into()), worktree: Some("U".into()), conflict: true, untracked: false });
            }
            "?" => {
                let path = rec.strip_prefix("? ").unwrap_or("").to_string();
                s.files.push(FileChange { path, orig: None, staged: None, worktree: Some("?".into()), conflict: false, untracked: true });
            }
            _ => {}
        }
    }
    s.files.sort_by(|a, b| a.path.cmp(&b.path));
    s
}

fn xy_bytes(xy: &str) -> (Option<String>, Option<String>) {
    let b: Vec<char> = xy.chars().collect();
    let one = |c: Option<&char>| match c {
        Some('.') | None => None,
        Some(c) => Some(c.to_string()),
    };
    (one(b.first()), one(b.get(1)))
}

// ---------------------------------------------------------------- 提交

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Commit {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub author_email: String,
    /// Unix 秒
    pub author_time: i64,
    pub committer: String,
    pub committer_time: i64,
    pub parents: Vec<String>,
    /// 装饰（HEAD -> main, origin/main, tag: v1.0）
    pub refs: Vec<String>,
    pub subject: String,
    pub body: String,
}

pub const LOG_FMT: &str = "%H%x1f%h%x1f%an%x1f%ae%x1f%at%x1f%cn%x1f%ct%x1f%P%x1f%D%x1f%s%x1f%b%x1e";

/// 解析用 `LOG_FMT` 输出的一串提交
pub fn log_records(out: &str) -> Vec<Commit> {
    out.split('\x1e')
        .filter(|r| !r.trim().is_empty())
        .filter_map(|r| {
            let r = r.trim_start_matches('\n');
            let f: Vec<&str> = r.split('\x1f').collect();
            if f.len() < 11 {
                return None;
            }
            Some(Commit {
                hash: f[0].to_string(),
                short: f[1].to_string(),
                author: f[2].to_string(),
                author_email: f[3].to_string(),
                author_time: f[4].parse().unwrap_or(0),
                committer: f[5].to_string(),
                committer_time: f[6].parse().unwrap_or(0),
                parents: f[7].split_whitespace().map(|s| s.to_string()).collect(),
                refs: split_refs(f[8]),
                subject: f[9].to_string(),
                body: f[10].trim_end().to_string(),
            })
        })
        .collect()
}

fn split_refs(s: &str) -> Vec<String> {
    let s = s.trim();
    if s.is_empty() {
        return Vec::new();
    }
    // 分支名里不会有逗号加空格这种组合之外的情况；tag: / origin/ 前缀原样留着（界面自己认）
    s.split(", ").map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDetail {
    #[serde(flatten)]
    pub commit: Commit,
    pub files: Vec<CommitFile>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitFile {
    pub path: String,
    pub orig: Option<String>,
    /// A / M / D / R / C / T
    pub status: String,
    pub added: Option<u32>,
    pub deleted: Option<u32>,
}

/// 解析 `git diff-tree --no-commit-id -r -z --name-status` 加 `--numstat -z` 合起来的结果。
/// name_status 是名字+状态那一串（可能带重命名），numstat 是增删行数那一串。没能配上行数的 added/deleted 为 null。
pub fn commit_files(name_status: &str, numstat: &str) -> Vec<CommitFile> {
    let mut files: Vec<CommitFile> = Vec::new();
    let mut it = name_status.split('\0').filter(|x| !x.is_empty());
    while let Some(st) = it.next() {
        let s = st.chars().next().unwrap_or('M').to_string();
        if s == "R" || s == "C" {
            let a = it.next().unwrap_or("").to_string();
            let b = it.next().unwrap_or("").to_string();
            files.push(CommitFile { path: b, orig: Some(a), status: s, added: None, deleted: None });
        } else {
            let p = it.next().unwrap_or("").to_string();
            files.push(CommitFile { path: p, orig: None, status: s, added: None, deleted: None });
        }
    }
    // numstat -z： "<add>\t<del>\t<path>\0"；重命名是 "<add>\t<del>\t\0<old>\0<new>\0"
    let mut nums: Vec<(String, Option<u32>, Option<u32>)> = Vec::new();
    let mut it2 = numstat.split('\0');
    while let Some(rec) = it2.next() {
        if rec.is_empty() {
            continue;
        }
        let mut p = rec.splitn(3, '\t');
        let a = p.next().unwrap_or("-");
        let d = p.next().unwrap_or("-");
        let path = p.next().unwrap_or("").to_string();
        let n = |x: &str| if x == "-" { None } else { x.parse::<u32>().ok() };
        if path.is_empty() {
            let _old = it2.next();
            let new = it2.next().unwrap_or("").to_string();
            nums.push((new, n(a), n(d)));
        } else {
            nums.push((path, n(a), n(d)));
        }
    }
    for f in files.iter_mut() {
        if let Some((_, a, d)) = nums.iter().find(|(p, _, _)| p == &f.path) {
            f.added = *a;
            f.deleted = *d;
        }
    }
    files
}

// ---------------------------------------------------------------- 分支 / 标签 / 远程

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefLine {
    /// 完整名：refs/heads/main、refs/remotes/origin/main、refs/tags/v1.0
    pub full: String,
    pub short: String,
    pub hash: String,
    pub short_hash: String,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// 上游没了（[gone]）
    pub gone: bool,
    pub time: i64,
    pub subject: String,
    pub current: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    pub local: Vec<RefLine>,
    pub remote: Vec<RefLine>,
    pub tags: Vec<TagLine>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagLine {
    pub name: String,
    pub hash: String,
    pub time: i64,
    pub subject: String,
}

pub const REF_FMT: &str = "%(refname)%09%(objectname)%09%(objectname:short)%09%(upstream:short)%09%(upstream:track)%09%(committerdate:unix)%09%(subject)%09%(HEAD)%09%(*objectname)";

/// 解析 `git for-each-ref --format=REF_FMT refs/heads refs/remotes refs/tags`
pub fn branches(out: &str) -> BranchInfo {
    let mut info = BranchInfo::default();
    for line in out.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 8 {
            continue;
        }
        let (full, hash, short_hash, upstream, track, time, subject, head) = (f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7]);
        let (mut ahead, mut behind, mut gone) = (0u32, 0u32, false);
        if track.contains("gone") {
            gone = true;
        } else {
            for part in track.trim_matches(['[', ']']).split(',') {
                let mut w = part.split_whitespace();
                match (w.next(), w.next()) {
                    (Some("ahead"), Some(n)) => ahead = n.parse().unwrap_or(0),
                    (Some("behind"), Some(n)) => behind = n.parse().unwrap_or(0),
                    _ => {}
                }
            }
        }
        let time = time.parse().unwrap_or(0);
        let r = RefLine {
            full: full.to_string(),
            short: short_name(full, short_hash),
            hash: hash.to_string(),
            short_hash: short_hash.to_string(),
            upstream: (!upstream.is_empty()).then(|| upstream.to_string()),
            ahead,
            behind,
            gone,
            time,
            subject: subject.to_string(),
            current: head == "*",
        };
        if full.starts_with("refs/heads/") {
            info.local.push(r);
        } else if full.starts_with("refs/remotes/") {
            // origin/HEAD 这种符号引用不列
            if full.ends_with("/HEAD") {
                continue;
            }
            info.remote.push(r);
        } else if full.starts_with("refs/tags/") {
            // 附注标签：%(objectname) 是标签对象，*objectname 才是它指的提交
            let target = f.get(8).copied().filter(|x| !x.is_empty()).unwrap_or(hash);
            info.tags.push(TagLine { name: full.trim_start_matches("refs/tags/").to_string(), hash: target.to_string(), time, subject: subject.to_string() });
        }
    }
    // 本地分支：当前分支最前，其余按最近提交时间
    info.local.sort_by_key(|b| (std::cmp::Reverse(b.current), std::cmp::Reverse(b.time)));
    info.remote.sort_by_key(|a| std::cmp::Reverse(a.time));
    info.tags.sort_by_key(|a| std::cmp::Reverse(a.time));
    info
}

/// 完整名 → 给人看的短名：refs/heads/x → x；refs/remotes/origin/x → origin/x；refs/tags/v1 → v1
fn short_name(full: &str, short_hash: &str) -> String {
    if let Some(x) = full.strip_prefix("refs/heads/") {
        return x.to_string();
    }
    if let Some(x) = full.strip_prefix("refs/remotes/") {
        return x.to_string();
    }
    if let Some(x) = full.strip_prefix("refs/tags/") {
        return x.to_string();
    }
    if full.starts_with("refs/stash") {
        return full.to_string();
    }
    // 分离 HEAD 之类：给短哈希
    short_hash.to_string()
}

// ---------------------------------------------------------------- 差异（给界面看，也用来拼补丁）

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    /// " " 上下文 / "+" 新增 / "-" 删除
    pub kind: String,
    pub text: String,
    /// 旧文件里的行号（新增行没有）
    pub old_no: Option<u32>,
    /// 新文件里的行号（删除行没有）
    pub new_no: Option<u32>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Hunk {
    /// `@@ -a,b +c,d @@` 这一行（后面跟着的函数名上下文也带上，拼补丁时需要）
    pub header: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Diff {
    /// 文件头（diff --git / index / --- / +++ 这些行）：拼一段补丁时要原样带上
    pub header: String,
    pub hunks: Vec<Hunk>,
    pub binary: bool,
    /// 没有差异（空文件、纯模式变更等）
    pub empty: bool,
    pub added: u32,
    pub deleted: u32,
    /// 新文件 / 删除文件（文件头里的 new file mode / deleted file mode）
    pub status: String,
    /// 没跟踪 / 新增的文件，「暂存一段」是直接加整个文件
    pub new_file: bool,
}

/// 解析一段 `git diff -U3` 的补丁（单个文件）。
pub fn diff_text(patch: &str) -> Diff {
    let mut d = Diff { header: String::new(), hunks: Vec::new(), binary: false, empty: true, added: 0, deleted: 0, status: "M".into(), new_file: false };
    let mut lines = patch.lines();
    let mut header = String::new();
    let mut rest: Vec<&str> = Vec::new();
    let mut in_header = true;
    for l in lines.by_ref() {
        if in_header && l.starts_with("@@") {
            in_header = false;
            rest.push(l);
        } else if in_header {
            header.push_str(l);
            header.push('\n');
            if l.starts_with("new file mode") {
                d.status = "A".into();
                d.new_file = true;
            } else if l.starts_with("deleted file mode") {
                d.status = "D".into();
            } else if l.starts_with("rename from") || l.starts_with("similarity index") {
                if d.status == "M" {
                    d.status = "R".into();
                }
            } else if l.starts_with("Binary files") || l == "GIT binary patch" {
                d.binary = true;
            }
        } else {
            rest.push(l);
        }
    }
    d.header = header;
    let mut cur: Option<Hunk> = None;
    let (mut old_no, mut new_no) = (0u32, 0u32);
    for l in rest {
        if l.starts_with("@@") {
            if let Some(h) = cur.take() {
                d.hunks.push(h);
            }
            let (os, oc, ns, nc) = hunk_header(l);
            old_no = os;
            new_no = ns;
            cur = Some(Hunk { header: l.to_string(), old_start: os, old_count: oc, new_start: ns, new_count: nc, lines: Vec::new() });
            continue;
        }
        let Some(h) = cur.as_mut() else { continue };
        let (kind, text) = if let Some(t) = l.strip_prefix('+') {
            ("+", t)
        } else if let Some(t) = l.strip_prefix('-') {
            ("-", t)
        } else if let Some(t) = l.strip_prefix(' ') {
            (" ", t)
        } else if l.is_empty() {
            // 有些工具会把空上下文行写成空行；git 不会
            (" ", "")
        } else if l.starts_with("\\") {
            // "\ No newline at end of file"：挂在上一行上，不单独成行（拼补丁时前端从原文取）
            continue;
        } else {
            continue;
        };
        match kind {
            "+" => {
                h.lines.push(DiffLine { kind: kind.into(), text: text.to_string(), old_no: None, new_no: Some(new_no) });
                new_no += 1;
                d.added += 1;
            }
            "-" => {
                h.lines.push(DiffLine { kind: kind.into(), text: text.to_string(), old_no: Some(old_no), new_no: None });
                old_no += 1;
                d.deleted += 1;
            }
            _ => {
                h.lines.push(DiffLine { kind: kind.into(), text: text.to_string(), old_no: Some(old_no), new_no: Some(new_no) });
                old_no += 1;
                new_no += 1;
            }
        }
    }
    if let Some(h) = cur {
        d.hunks.push(h);
    }
    d.empty = d.hunks.is_empty() && !d.binary;
    d
}

fn hunk_header(l: &str) -> (u32, u32, u32, u32) {
    // @@ -a[,b] +c[,d] @@ ...
    let inner = l.trim_start_matches("@@ ").split(" @@").next().unwrap_or("");
    let mut parts = inner.split_whitespace();
    let a = parts.next().unwrap_or("-").trim_start_matches('-');
    let b = parts.next().unwrap_or("+").trim_start_matches('+');
    let split = |s: &str| -> (u32, u32) {
        let mut p = s.split(',');
        let start = p.next().and_then(|x| x.parse().ok()).unwrap_or(0);
        let count = p.next().and_then(|x| x.parse().ok()).unwrap_or(1);
        (start, count)
    };
    let (os, oc) = split(a);
    let (ns, nc) = split(b);
    (os, oc, ns, nc)
}

/// 把「整个文件的差异」里的某几个 hunk 拼成一段可以 `git apply` 的补丁。
/// `picked` 是 hunk 的下标；空文件（新文件）回 null——新文件整份暂存就行，不用分块。
pub fn build_patch(d: &Diff, picked: &[usize]) -> Option<String> {
    if d.header.is_empty() {
        return None;
    }
    let picked: Vec<&Hunk> = picked.iter().filter_map(|i| d.hunks.get(*i)).collect();
    if picked.is_empty() {
        return None;
    }
    let mut s = d.header.clone();
    if !s.ends_with('\n') {
        s.push('\n');
    }
    for h in picked {
        s.push_str(&h.header);
        s.push('\n');
        for l in &h.lines {
            s.push_str(&l.kind);
            s.push_str(&l.text);
            s.push('\n');
        }
    }
    Some(s)
}

// ---------------------------------------------------------------- 暂存（stash）

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stash {
    /// stash@{0} 里的 0
    pub index: u32,
    pub hash: String,
    pub message: String,
    pub time: i64,
    pub branch: Option<String>,
}

/// 解析 `git stash list --format=%gd%x1f%H%x1f%ct%x1f%gs`
pub fn stashes(out: &str) -> Vec<Stash> {
    out.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\x1f').collect();
            if f.len() < 4 {
                return None;
            }
            let index = f[0].trim_start_matches("stash@{").trim_end_matches('}').parse().ok()?;
            let gs = f[3];
            // "WIP on main: abc123 msg" / "On main: my message"
            let (branch, message) = if let Some(rest) = gs.strip_prefix("WIP on ") {
                match rest.split_once(": ") {
                    Some((b, m)) => (Some(b.to_string()), m.to_string()),
                    None => (None, gs.to_string()),
                }
            } else if let Some(rest) = gs.strip_prefix("On ") {
                match rest.split_once(": ") {
                    Some((b, m)) => (Some(b.to_string()), m.to_string()),
                    None => (None, gs.to_string()),
                }
            } else {
                (None, gs.to_string())
            };
            Some(Stash { index, hash: f[1].to_string(), message, time: f[2].parse().unwrap_or(0), branch })
        })
        .collect()
}

// ---------------------------------------------------------------- 远程 / 身份

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Remote {
    pub name: String,
    pub url: String,
    /// 推送用的地址（和抓取地址不一样时才有）
    pub push_url: Option<String>,
}

/// 解析 `git remote -v`（每行 `name\turl (fetch|push)`）
pub fn remotes(out: &str) -> Vec<Remote> {
    let mut list: Vec<Remote> = Vec::new();
    for l in out.lines() {
        let mut p = l.split('\t');
        let (Some(name), Some(rest)) = (p.next(), p.next()) else { continue };
        let Some((url, kind)) = rest.rsplit_once(' ') else { continue };
        if kind == "(fetch)" {
            match list.iter_mut().find(|r| r.name == name) {
                Some(r) => r.url = url.to_string(),
                None => list.push(Remote { name: name.to_string(), url: url.to_string(), push_url: None }),
            }
        } else if kind == "(push)"
            && let Some(r) = list.iter_mut().find(|r| r.name == name)
            && r.url != url
        {
            r.push_url = Some(url.to_string());
        }
    }
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub name: Option<String>,
    pub email: Option<String>,
}

/// 解析 `git config --get-regexp '^user\.(name|email)$'`
pub fn identity(out: &str) -> Identity {
    let mut i = Identity::default();
    for l in out.lines() {
        if let Some(v) = l.strip_prefix("user.name ") {
            i.name = Some(v.to_string());
        } else if let Some(v) = l.strip_prefix("user.email ") {
            i.email = Some(v.to_string());
        }
    }
    i
}

/// 从 git 的报错里挑出一句给人看懂的话（中文化常见情况）。认不出来就原样返回（去掉 `fatal: ` / `error: ` 前缀）。
pub fn friendly_error(stderr: &str) -> String {
    let text = stderr.trim();
    if text.is_empty() {
        return "git 没有给出原因".into();
    }
    let low = text.to_lowercase();
    let has = |s: &str| low.contains(s);
    if has("could not read username") || has("could not read password") || has("terminal prompts disabled") || has("authentication failed") || has("invalid username or password") {
        return format!("需要登录凭据，但 Qimen 里没有可以输入密码的地方。请先在终端里用 git 拉取 / 推送一次（或配置 SSH 密钥、凭据管理器 / token）。\n\n原话：{text}");
    }
    if has("permission denied (publickey") || has("host key verification failed") {
        return format!("SSH 认证没有通过（公钥不对，或者没有把服务器的指纹加进 known_hosts）。先在终端里用 git 连一次这台服务器。\n\n原话：{text}");
    }
    if has("couldn't find remote ref") || has("does not appear to be a git repository") || has("repository not found") {
        return format!("远程仓库地址不对，或者没有权限访问 / 分支不存在。\n\n原话：{text}");
    }
    if has("could not resolve host") || has("failed to connect") || has("connection timed out") || has("network is unreachable") || has("operation timed out") {
        return format!("连不上远程仓库（网络或地址问题）。\n\n原话：{text}");
    }
    if has("would be overwritten by") || has("local changes to the following files would be overwritten") {
        return format!("有没提交的改动会被覆盖，git 不肯动手。先提交或暂存（stash）再试。\n\n原话：{text}");
    }
    if has("non-fast-forward") || has("fetch first") || has("updates were rejected") || has("divergent branches") {
        return format!("远程有本地没有的提交，先拉取（或看看是谁先动了）。\n\n原话：{text}");
    }
    if has("not fully merged") {
        return format!("这个分支还没有合并（删了会丢掉里面的提交）。确实要删的话选强制删除。\n\n原话：{text}");
    }
    if has("please tell me who you are") || has("unable to auto-detect email") {
        return format!("还没设置提交用的名字和邮箱。在「仓库设置」里填一下。\n\n原话：{text}");
    }
    if has("waiting for lock") || has(".lock': file exists") || has(".lock\": file exists") || has("index.lock") {
        return format!("仓库被另一个 git 命令占着（或上次 git 崩了留下了 .lock 文件）。等它结束；确认没有 git 在跑的话，删掉 .git 里的 .lock 文件。\n\n原话：{text}");
    }
    if has("not a git repository") {
        return format!("这个文件夹不是 Git 仓库。\n\n原话：{text}");
    }
    if has("no upstream configured") || has("has no upstream branch") {
        return format!("这个分支没有设置对应的远程分支（upstream）。先推送一次并设成上游（推送时勾「设成上游」），或者拉取时指定远程分支。\n\n原话：{text}");
    }
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or(text).trim();
    first.trim_start_matches("fatal: ").trim_start_matches("error: ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_status_v2() {
        let out = "# branch.oid 1111111111111111111111111111111111111111\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 M. N... 100644 100644 100644 aaa bbb src/lib.rs\0\
1 .M N... 100644 100644 100644 aaa aaa kept.txt\0\
1 MM N... 100644 100644 100644 aaa bbb both.txt\0\
2 R. N... 100644 100644 100644 aaa aaa R100 new name.txt\0old name.txt\0\
u UU N... 100644 100644 100644 100644 aaa bbb ccc conflict.txt\0\
? untracked.txt\0";
        let s = status_v2(out, "/repo", None);
        assert_eq!(s.branch.as_deref(), Some("main"));
        assert!(!s.detached);
        assert_eq!(s.head.as_deref(), Some("1111111111111111111111111111111111111111"));
        assert_eq!(s.upstream.as_deref(), Some("origin/main"));
        assert_eq!((s.ahead, s.behind), (2, 1));
        assert_eq!(s.files.len(), 6);
        // 按路径排序后：both.txt、conflict.txt、kept.txt、new name.txt、src/lib.rs、untracked.txt
        let f = s.files.iter().find(|x| x.path == "src/lib.rs").unwrap();
        assert_eq!(f.staged.as_deref(), Some("M"));
        assert_eq!(f.worktree, None);
        let kept = s.files.iter().find(|x| x.path == "kept.txt").unwrap();
        assert_eq!(kept.staged, None);
        assert_eq!(kept.worktree.as_deref(), Some("M"));
        let both = s.files.iter().find(|x| x.path == "both.txt").unwrap();
        assert_eq!(both.staged.as_deref(), Some("M"));
        assert_eq!(both.worktree.as_deref(), Some("M"));
        let renamed = s.files.iter().find(|x| x.path == "new name.txt").unwrap();
        assert_eq!(renamed.orig.as_deref(), Some("old name.txt"));
        assert_eq!(renamed.staged.as_deref(), Some("R"));
        let c = s.files.iter().find(|x| x.path == "conflict.txt").unwrap();
        assert!(c.conflict);
        let u = s.files.iter().find(|x| x.path == "untracked.txt").unwrap();
        assert!(u.untracked);
        assert_eq!(u.worktree.as_deref(), Some("?"));
        assert_eq!(u.staged, None);
    }

    #[test]
    fn parses_empty_repo_and_detached() {
        let s = status_v2("# branch.oid (initial)\0# branch.head main\0", "/repo", None);
        assert_eq!(s.head, None);
        assert_eq!(s.branch.as_deref(), Some("main"));
        let d = status_v2("# branch.oid abc\0# branch.head (detached)\0", "/repo", Some("merge".into()));
        assert!(d.detached);
        assert_eq!(d.branch, None);
        assert_eq!(d.operation.as_deref(), Some("merge"));
    }

    #[test]
    fn parses_log_records() {
        let out = "abc\x1fabc1234\x1f张三\x1fz@example.com\x1f1700000000\x1f李四\x1f1700000100\x1fparent1 parent2\x1fHEAD -> main, origin/main, tag: v1.0\x1f提交标题\x1f正文第一行\n正文第二行\n\x1e\
def\x1fdef5678\x1fA\x1fa@example.com\x1f1699999999\x1fA\x1f1699999999\x1f\x1f\x1f第二个\x1f\n\x1e";
        let v = log_records(out);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].hash, "abc");
        assert_eq!(v[0].author, "张三");
        assert_eq!(v[0].parents, vec!["parent1", "parent2"]);
        assert_eq!(v[0].refs, vec!["HEAD -> main", "origin/main", "tag: v1.0"]);
        assert_eq!(v[0].subject, "提交标题");
        assert_eq!(v[0].body, "正文第一行\n正文第二行");
        assert!(v[1].parents.is_empty());
        assert!(v[1].refs.is_empty());
        assert_eq!(v[1].body, "");
    }

    #[test]
    fn parses_branches() {
        let out = "refs/heads/main\tabcdef1234567\tabcdef1\torigin/main\t[ahead 1, behind 2]\t1700000000\tfeat: x\t*\t\n\
refs/heads/dev\t1111111111111\t1111111\torigin/dev\t[gone]\t1700000100\told\t \t\n\
refs/remotes/origin/main\tabcdef1234567\tabcdef1\t\t\t1700000000\tfeat: x\t \t\n\
refs/remotes/origin/HEAD\tabcdef1234567\tabcdef1\t\t\t1700000000\tfeat: x\t \t\n\
refs/tags/v1.0\ttagobj1234567\ttagobj1\t\t\t1700000200\trelease 1.0\t \tcommit1234567\n";
        let b = branches(out);
        assert_eq!(b.local.len(), 2);
        assert_eq!(b.local[0].short, "main");
        assert!(b.local[0].current);
        assert_eq!((b.local[0].ahead, b.local[0].behind), (1, 2));
        assert_eq!(b.local[0].upstream.as_deref(), Some("origin/main"));
        let dev = &b.local[1];
        assert!(dev.gone);
        assert_eq!(dev.ahead, 0);
        assert_eq!(b.remote.len(), 1);
        assert_eq!(b.remote[0].short, "origin/main");
        assert_eq!(b.tags.len(), 1);
        assert_eq!(b.tags[0].name, "v1.0");
        assert_eq!(b.tags[0].hash, "commit1234567");
    }

    #[test]
    fn parses_diff_and_builds_patch() {
        let patch = "diff --git a/src/a.rs b/src/a.rs\nindex 111..222 100644\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,4 @@ fn main() {\n line1\n-old\n+new\n+extra\n line3\n@@ -10,2 +11,3 @@\n ten\n+eleven\n twelve\n";
        let d = diff_text(patch);
        assert_eq!(d.status, "M");
        assert!(!d.binary);
        assert_eq!(d.hunks.len(), 2);
        assert_eq!(d.added, 3);
        assert_eq!(d.deleted, 1);
        let h = &d.hunks[0];
        assert_eq!((h.old_start, h.old_count, h.new_start, h.new_count), (1, 3, 1, 4));
        assert!(h.header.contains("fn main()"));
        assert_eq!(h.lines[0].kind, " ");
        assert_eq!(h.lines[0].old_no, Some(1));
        assert_eq!(h.lines[0].new_no, Some(1));
        assert_eq!(h.lines[1].kind, "-");
        assert_eq!((h.lines[1].old_no, h.lines[1].new_no), (Some(2), None));
        assert_eq!(h.lines[2].new_no, Some(2));
        let p = build_patch(&d, &[1]).unwrap();
        assert!(p.starts_with("diff --git a/src/a.rs b/src/a.rs\n"));
        assert!(p.contains("@@ -10,2 +11,3 @@\n ten\n+eleven\n twelve\n"));
        assert!(!p.contains("line1"));
    }

    #[test]
    fn diff_new_file_and_binary() {
        let nf = "diff --git a/x.txt b/x.txt\nnew file mode 100644\nindex 0000000..1234567\n--- /dev/null\n+++ b/x.txt\n@@ -0,0 +1,2 @@\n+a\n+b\n";
        let d = diff_text(nf);
        assert_eq!(d.status, "A");
        assert!(d.new_file);
        assert_eq!(d.added, 2);
        assert_eq!(d.hunks[0].old_start, 0);
        let bin = "diff --git a/a.png b/a.png\nindex 1..2 100644\nBinary files a/a.png and b/a.png differ\n";
        let b = diff_text(bin);
        assert!(b.binary);
        assert!(b.hunks.is_empty());
        assert!(!b.empty);
        let empty = diff_text("");
        assert!(empty.empty);
    }

    #[test]
    fn parses_commit_files() {
        let ns = "M\0src/a.rs\0R100\0old name.txt\0new name.txt\0A\0b.txt\0";
        let num = "3\t1\tsrc/a.rs\x00\0\t0\0old name.txt\0new name.txt\x000\t12\tb.txt\0";
        let f = commit_files(ns, num);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].path, "src/a.rs");
        assert_eq!((f[0].added, f[0].deleted), (Some(3), Some(1)));
        assert_eq!(f[1].status, "R");
        assert_eq!(f[1].orig.as_deref(), Some("old name.txt"));
        assert_eq!(f[1].path, "new name.txt");
        assert_eq!(f[1].added, None);
        assert_eq!((f[2].added, f[2].deleted), (Some(0), Some(12)));
    }

    #[test]
    fn parses_stashes_remotes_identity() {
        let s = stashes("stash@{0}\x1fabc\x1f1700000000\x1fWIP on main: deadbee my wip\nstash@{1}\x1fdef\x1f1699999999\x1fOn feat: saved work\n");
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].index, 0);
        assert_eq!(s[0].branch.as_deref(), Some("main"));
        assert_eq!(s[0].message, "deadbee my wip");
        assert_eq!(s[1].branch.as_deref(), Some("feat"));
        assert_eq!(s[1].message, "saved work");
        let r = remotes("origin\thttps://example.com/a.git (fetch)\norigin\thttps://example.com/a.git (push)\nup\tgit@example.com:b.git (fetch)\nup\tgit@example.com:c.git (push)\n");
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].name, "origin");
        assert_eq!(r[0].push_url, None);
        assert_eq!(r[1].push_url.as_deref(), Some("git@example.com:c.git"));
        let i = identity("user.name 张三\nuser.email z@example.com\n");
        assert_eq!(i.name.as_deref(), Some("张三"));
        assert_eq!(i.email.as_deref(), Some("z@example.com"));
    }

    #[test]
    fn friendly_messages() {
        assert!(friendly_error("fatal: could not read Username for 'https://github.com': terminal prompts disabled").contains("需要登录凭据"));
        assert!(friendly_error("fatal: Authentication failed for 'https://x'\n").contains("需要登录凭据"));
        assert!(friendly_error("git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n").contains("SSH 认证"));
        assert!(friendly_error("fatal: unable to access 'https://x': Could not resolve host: github.com").contains("连不上远程仓库"));
        assert!(friendly_error("To https://x\n ! [rejected] main -> main (non-fast-forward)\n").contains("远程有本地没有的提交"));
        assert!(friendly_error("error: The branch 'dev' is not fully merged.\n").contains("还没有合并"));
        assert!(friendly_error("*** Please tell me who you are.\n").contains("名字和邮箱"));
        assert!(friendly_error("fatal: Unable to create '/x/.git/index.lock': File exists.\n").contains("占着"));
        assert_eq!(friendly_error("fatal: pathspec 'nope' did not match any files\n"), "pathspec 'nope' did not match any files");
    }
}
