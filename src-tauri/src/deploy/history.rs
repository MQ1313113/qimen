//! 执行记录：每次执行一条部署命令，把过程（步骤、各节点的状态、脚本输出）记到本机的一个文件里，
//! 重启 Qimen 之后还能回头看。
//!
//! - 位置：`<数据目录>/deploy-runs/<部署 ID>/<开始时间>-<执行 ID>.jsonl`，目录 700、文件 600。
//! - 格式：每行一个 JSON。第一行是 [`Meta`]（哪个部署、哪条命令、哪些节点）；中间是引擎送给界面的事件原样；
//!   最后一行是 [`End`]（结果）。没有最后一行 = 执行到一半 Qimen 退出了，结果未知。
//! - 写进来的事件已经打过码（见 [`sanitize`]），**文件里没有密码**。
//! - **记录写不成不影响执行**：磁盘满、目录没权限时只记一条警告，命令照常跑。
//! - 每个部署只留最近 [`KEEP_RUNS`] 次；单个文件超过 [`MAX_BYTES`] 后不再记脚本输出（步骤和状态照记）。
//! - 删除部署时它的记录一起删。记录不进 `.qimen-backup`。

use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::runner::{Event, Health, redact};
use crate::error::{AppError, AppResult};

/// 每个部署保留最近多少次执行
pub const KEEP_RUNS: usize = 50;
/// 单个记录文件的大小上限：超过后不再记脚本输出
pub const MAX_BYTES: u64 = 20 * 1024 * 1024;
/// 读回来给界面看时最多带多少行输出（更早的丢掉并计数；完整的在文件里）
pub const MAX_LINES: usize = 5000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaNode {
    pub id: String,
    pub name: String,
    pub host: String,
}

/// 记录文件的第一行
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    pub run_id: String,
    pub deploy_id: String,
    /// 当时的部署名（之后可能改名）
    pub deployment: String,
    pub pack: String,
    pub pack_version: String,
    pub command: String,
    /// 命令在界面上的名字
    pub label: String,
    pub force: bool,
    pub nodes: Vec<MetaNode>,
    pub started_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Ok,
    Failed,
    Cancelled,
    /// 没有结束行：执行到一半 Qimen 退出了（或者正在执行）
    Interrupted,
}

/// 记录文件的最后一行
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct End {
    status: Status,
    error: Option<String>,
    ended_at: i64,
}

/// 文件里的一行。`kind` 区分；事件自己还有一个 `type` 字段，互不干扰
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum Row {
    Start(Meta),
    Event(Event),
    End(End),
    /// 文件到上限了，后面的脚本输出没有记
    Capped,
}

/// 执行 ID、部署 ID 会用来拼文件名：只收字母、数字和连字符
pub fn safe_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// 把事件里所有给人看的文字都过一遍打码。脚本输出在引擎里已经打过了；
/// 这里再把步骤 / 节点的报错、探测的原因也过一遍（脚本的报错原文可能被带进去）
pub fn sanitize(e: Event, secrets: &[String]) -> Event {
    let r = |s: String| redact(&s, secrets);
    match e {
        Event::Line { step, node, stream, text } => Event::Line { step, node, stream, text: r(text) },
        Event::Node { step, node, state, message } => Event::Node { step, node, state, message: message.map(r) },
        Event::StepEnd { step, ok, message } => Event::StepEnd { step, ok, message: message.map(r) },
        Event::Probe { step, node, probe, health } => Event::Probe {
            step,
            node,
            probe,
            health: match health {
                Health::Healthy => Health::Healthy,
                Health::Unhealthy(w) => Health::Unhealthy(r(w)),
                Health::Unknown(w) => Health::Unknown(r(w)),
            },
        },
        e @ Event::StepStart { .. } => e,
    }
}

#[cfg(unix)]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}
#[cfg(not(unix))]
fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

struct Sink {
    file: std::fs::File,
    bytes: u64,
    capped: bool,
    /// 写失败过一次就不再写（不反复报错）
    broken: bool,
}

/// 一次执行的记录器。创建不了文件时是个空壳：所有方法什么都不做
pub struct Recorder {
    sink: Mutex<Option<Sink>>,
}

impl Recorder {
    /// 不记录（没有配置记录目录，或 ID 不能当文件名）
    pub fn disabled() -> Self {
        Recorder { sink: Mutex::new(None) }
    }

    /// 开始记录一次执行。任何失败都只记一条警告，返回空壳
    pub fn start(root: Option<&Path>, meta: &Meta) -> Self {
        let Some(root) = root else { return Self::disabled() };
        if !safe_id(&meta.deploy_id) || !safe_id(&meta.run_id) {
            tracing::warn!("部署或执行的 ID 不能当文件名，这次执行不记录");
            return Self::disabled();
        }
        let dir = root.join(&meta.deploy_id);
        let open = || -> std::io::Result<Sink> {
            private_dir(root)?;
            private_dir(&dir)?;
            prune(&dir, KEEP_RUNS.saturating_sub(1));
            // 开始时间补零到 15 位：按文件名排序就是按时间排序
            let file = private_file(&dir.join(format!("{:015}-{}.jsonl", meta.started_at.max(0), meta.run_id)))?;
            Ok(Sink { file, bytes: 0, capped: false, broken: false })
        };
        match open() {
            Ok(sink) => {
                let rec = Recorder { sink: Mutex::new(Some(sink)) };
                rec.write(&Row::Start(meta.clone()), false);
                rec
            }
            Err(e) => {
                tracing::warn!(error = %e, dir = %dir.display(), "建不了执行记录文件，这次执行不记录（不影响执行）");
                Self::disabled()
            }
        }
    }

    fn write(&self, row: &Row, is_output: bool) {
        let Ok(mut guard) = self.sink.lock() else { return };
        let Some(sink) = guard.as_mut() else { return };
        if sink.broken || (is_output && sink.capped) {
            return;
        }
        let Ok(mut line) = serde_json::to_vec(row) else { return };
        line.push(b'\n');
        let mut out = Vec::new();
        if is_output && sink.bytes + line.len() as u64 > MAX_BYTES {
            // 到上限了：记一行标记，之后的脚本输出不再记（步骤、状态、结果照记）
            sink.capped = true;
            if let Ok(mut mark) = serde_json::to_vec(&Row::Capped) {
                mark.push(b'\n');
                out = mark;
            }
        } else {
            out = line;
        }
        // 一行一次写入：Qimen 中途退出时文件里不会有半行
        match sink.file.write_all(&out) {
            Ok(()) => sink.bytes += out.len() as u64,
            Err(e) => {
                sink.broken = true;
                tracing::warn!(error = %e, "写执行记录失败，后面的不再记录（不影响执行）");
            }
        }
    }

    /// 记一个事件（调用方已经打过码）
    pub fn event(&self, e: &Event) {
        self.write(&Row::Event(e.clone()), matches!(e, Event::Line { .. }));
    }

    /// 记下结果
    pub fn finish(&self, status: Status, error: Option<String>) {
        self.write(&Row::End(End { status, error, ended_at: now_ms() }), false);
        if let Ok(mut g) = self.sink.lock()
            && let Some(s) = g.take()
        {
            let _ = s.file.sync_all();
        }
    }
}

/// 这个部署的记录文件，从新到旧
fn files(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl") && p.is_file()).collect();
    v.sort();
    v.reverse();
    v
}

/// 只留最新的 `keep` 个
fn prune(dir: &Path, keep: usize) {
    for old in files(dir).into_iter().skip(keep) {
        let _ = std::fs::remove_file(old);
    }
}

/// 一次执行的概况（列表里的一行）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSummary {
    pub run_id: String,
    pub command: String,
    pub label: String,
    pub deployment: String,
    pub status: Status,
    pub error: Option<String>,
    pub started_at: i64,
    /// 没有结束行时为空
    pub ended_at: Option<i64>,
    pub nodes: Vec<MetaNode>,
    /// 记录文件在本机的位置（界面上「在文件夹中显示」用）
    pub path: String,
}

fn summary_of(path: &Path, meta: Meta, end: Option<End>) -> RunSummary {
    RunSummary {
        run_id: meta.run_id,
        command: meta.command,
        label: meta.label,
        deployment: meta.deployment,
        status: end.as_ref().map_or(Status::Interrupted, |e| e.status),
        error: end.as_ref().and_then(|e| e.error.clone()),
        started_at: meta.started_at,
        ended_at: end.map(|e| e.ended_at),
        nodes: meta.nodes,
        path: path.to_string_lossy().into_owned(),
    }
}

/// 只读开头一行和结尾一小段，得出概况（不把整个文件读进来）。文件坏了返回 None
fn read_summary(path: &Path) -> Option<RunSummary> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut first = String::new();
    std::io::BufReader::new(&f).read_line(&mut first).ok()?;
    let Row::Start(meta) = serde_json::from_str::<Row>(first.trim_end()).ok()? else { return None };
    let len = f.metadata().ok()?.len();
    let tail_from = len.saturating_sub(64 * 1024);
    f.seek(SeekFrom::Start(tail_from)).ok()?;
    let mut tail = Vec::new();
    f.read_to_end(&mut tail).ok()?;
    let end = String::from_utf8_lossy(&tail).lines().rev().find(|l| !l.trim().is_empty()).and_then(|l| match serde_json::from_str::<Row>(l) {
        Ok(Row::End(e)) => Some(e),
        _ => None,
    });
    Some(summary_of(path, meta, end))
}

/// 这个部署的执行记录，从新到旧。`running` 是正在执行的那一次的 ID：它还没有结束行，但不是「中断」，不列出来
pub fn list(root: &Path, deploy_id: &str, running: Option<&str>) -> AppResult<Vec<RunSummary>> {
    if !safe_id(deploy_id) {
        return Err(AppError::Invalid("部署 ID 不合法".into()));
    }
    Ok(files(&root.join(deploy_id)).iter().filter_map(|p| read_summary(p)).filter(|s| Some(s.run_id.as_str()) != running).collect())
}

/// 一次执行的完整记录：概况 + 事件（脚本输出只带最后 [`MAX_LINES`] 行）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunLog {
    pub summary: RunSummary,
    pub events: Vec<Event>,
    /// 因为太多而没带上的、最早的输出行数
    pub dropped: usize,
    /// 记录文件到了大小上限，后面的脚本输出当时就没有记
    pub capped: bool,
}

pub fn read(root: &Path, deploy_id: &str, run_id: &str) -> AppResult<RunLog> {
    if !safe_id(deploy_id) || !safe_id(run_id) {
        return Err(AppError::Invalid("执行记录的 ID 不合法".into()));
    }
    let suffix = format!("-{run_id}.jsonl");
    let path = files(&root.join(deploy_id))
        .into_iter()
        .find(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(&suffix)))
        .ok_or_else(|| AppError::NotFound("这次执行的记录（可能已经被更新的记录挤掉了）".into()))?;
    let f = std::fs::File::open(&path).map_err(|e| AppError::Invalid(format!("读不了执行记录：{e}")))?;
    let (mut meta, mut end, mut capped) = (None, None, false);
    let mut events: Vec<Event> = Vec::new();
    let mut lines_kept = std::collections::VecDeque::new();
    let mut dropped = 0usize;
    for line in std::io::BufReader::new(f).lines() {
        let Ok(line) = line else { break };
        // 坏掉的一行（Qimen 被强杀时可能留下半行）：跳过，不让整份记录读不出来
        match serde_json::from_str::<Row>(&line) {
            Ok(Row::Start(m)) => meta = Some(m),
            Ok(Row::End(e)) => end = Some(e),
            Ok(Row::Capped) => capped = true,
            Ok(Row::Event(e)) => {
                if matches!(e, Event::Line { .. }) {
                    lines_kept.push_back(events.len());
                    if lines_kept.len() > MAX_LINES {
                        lines_kept.pop_front();
                        dropped += 1;
                    }
                }
                events.push(e);
            }
            Err(_) => {}
        }
    }
    let meta = meta.ok_or_else(|| AppError::Invalid("执行记录文件已损坏（没有开头）".into()))?;
    if dropped > 0 {
        let first_kept = lines_kept.front().copied().unwrap_or(0);
        let mut i = 0;
        events.retain(|e| {
            let keep = !matches!(e, Event::Line { .. }) || i >= first_kept;
            i += 1;
            keep
        });
    }
    Ok(RunLog { summary: summary_of(&path, meta, end), events, dropped, capped })
}

/// 删掉一个部署的全部执行记录（删除部署时调用）
pub fn remove_all(root: &Path, deploy_id: &str) {
    if safe_id(deploy_id) {
        let _ = std::fs::remove_dir_all(root.join(deploy_id));
    }
}

#[cfg(test)]
mod tests {
    use super::super::runner::NodeState;
    use super::super::transport::Stream;
    use super::*;

    fn meta(run: &str, at: i64) -> Meta {
        Meta {
            run_id: run.into(),
            deploy_id: "dep-1".into(),
            deployment: "订单集群".into(),
            pack: "clickhouse".into(),
            pack_version: "0.1.0".into(),
            command: "install".into(),
            label: "安装".into(),
            force: false,
            nodes: vec![MetaNode { id: "c1".into(), name: "node-1".into(), host: "10.0.0.11".into() }],
            started_at: at,
        }
    }
    fn line(text: &str) -> Event {
        Event::Line { step: "pull".into(), node: "c1".into(), stream: Stream::Out, text: text.into() }
    }

    #[test]
    fn a_run_is_recorded_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("deploy-runs");
        let rec = Recorder::start(Some(&root), &meta("run-a", 1_000));
        let events = vec![
            Event::StepStart { step: "pull".into(), label: "拉取镜像".into(), nodes: vec!["c1".into()] },
            Event::Node { step: "pull".into(), node: "c1".into(), state: NodeState::Running, message: None },
            line("拉取中 …"),
            Event::Probe { step: "pull".into(), node: "c1".into(), probe: "up".into(), health: Health::Unhealthy("还没起来".into()) },
            Event::Node { step: "pull".into(), node: "c1".into(), state: NodeState::Failed, message: Some("脚本失败（退出码 1）".into()) },
            Event::StepEnd { step: "pull".into(), ok: false, message: Some("「拉取镜像」失败".into()) },
        ];
        for e in &events {
            rec.event(e);
        }
        // 还没结束：列表里算「中断」；告诉它这一次正在执行，就不列出来
        assert_eq!(list(&root, "dep-1", None).unwrap()[0].status, Status::Interrupted);
        assert!(list(&root, "dep-1", Some("run-a")).unwrap().is_empty());
        rec.finish(Status::Failed, Some("「拉取镜像」失败".into()));
        // 结束之后再写不会出错，也不会多出内容
        rec.event(&line("迟到的"));

        let all = list(&root, "dep-1", None).unwrap();
        assert_eq!(all.len(), 1);
        let s = &all[0];
        assert_eq!((s.run_id.as_str(), s.command.as_str(), s.label.as_str(), s.deployment.as_str(), s.status, s.started_at), ("run-a", "install", "安装", "订单集群", Status::Failed, 1_000));
        assert_eq!(s.error.as_deref(), Some("「拉取镜像」失败"));
        assert!(s.ended_at.is_some() && s.nodes[0].name == "node-1");
        let log = read(&root, "dep-1", "run-a").unwrap();
        assert_eq!(log.events, events);
        assert_eq!((log.dropped, log.capped), (0, false));

        // 文件只有自己能读
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(Path::new(&s.path)), 0o600);
            assert_eq!(mode(&root.join("dep-1")), 0o700);
            assert_eq!(mode(&root), 0o700);
        }
        // 找不到的、ID 不合法的
        assert!(matches!(read(&root, "dep-1", "nope").unwrap_err(), AppError::NotFound(_)));
        assert!(read(&root, "../x", "run-a").is_err());
        assert!(read(&root, "dep-1", "a/b").is_err());
        assert!(list(&root, "..", None).is_err());
        assert!(list(&root, "no-such-deployment", None).unwrap().is_empty());
    }

    #[test]
    fn only_the_latest_runs_are_kept_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        for i in 0..(KEEP_RUNS as i64 + 5) {
            // 开始时间故意跨过位数变化（9 → 10 → …）：排序不能按字符串把 10 排在 9 前面
            let rec = Recorder::start(Some(&root), &meta(&format!("run-{i}"), i * 7));
            rec.finish(Status::Ok, None);
        }
        let all = list(&root, "dep-1", None).unwrap();
        assert_eq!(all.len(), KEEP_RUNS);
        assert_eq!(all[0].run_id, format!("run-{}", KEEP_RUNS + 4));
        assert_eq!(all.last().unwrap().run_id, "run-5");
        assert!(all.windows(2).all(|w| w[0].started_at > w[1].started_at));
        // 别的部署的记录不受影响；删除只删这个部署的
        let mut other = meta("run-x", 1);
        other.deploy_id = "dep-2".into();
        Recorder::start(Some(&root), &other).finish(Status::Ok, None);
        remove_all(&root, "dep-1");
        assert!(list(&root, "dep-1", None).unwrap().is_empty());
        assert_eq!(list(&root, "dep-2", None).unwrap().len(), 1);
        remove_all(&root, "../dep-2");
        assert_eq!(list(&root, "dep-2", None).unwrap().len(), 1);
    }

    #[test]
    fn long_output_is_trimmed_on_read_and_capped_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        // 读回来只带最后 MAX_LINES 行输出，步骤事件一个不少
        let rec = Recorder::start(Some(&root), &meta("run-long", 1));
        rec.event(&Event::StepStart { step: "pull".into(), label: "拉取".into(), nodes: vec![] });
        for i in 0..(MAX_LINES + 120) {
            rec.event(&line(&format!("line {i}")));
        }
        rec.event(&Event::StepEnd { step: "pull".into(), ok: true, message: None });
        rec.finish(Status::Ok, None);
        let log = read(&root, "dep-1", "run-long").unwrap();
        assert_eq!(log.dropped, 120);
        assert_eq!(log.events.len(), MAX_LINES + 2);
        assert!(matches!(&log.events[0], Event::StepStart { .. }));
        assert_eq!(log.events[1], line("line 120"));
        assert!(matches!(log.events.last().unwrap(), Event::StepEnd { .. }));

        // 文件到上限后不再记输出，但步骤和结果照记；文件不会无限长大
        let rec = Recorder::start(Some(&root), &meta("run-big", 2));
        let big = "x".repeat(1024 * 1024);
        for _ in 0..25 {
            rec.event(&line(&big));
        }
        rec.event(&Event::StepEnd { step: "pull".into(), ok: false, message: Some("后来失败了".into()) });
        rec.finish(Status::Failed, Some("后来失败了".into()));
        let s = list(&root, "dep-1", None).unwrap().into_iter().find(|s| s.run_id == "run-big").unwrap();
        assert_eq!(s.status, Status::Failed);
        assert!(std::fs::metadata(&s.path).unwrap().len() <= MAX_BYTES + 4096);
        let log = read(&root, "dep-1", "run-big").unwrap();
        assert!(log.capped);
        assert!(log.events.iter().filter(|e| matches!(e, Event::Line { .. })).count() < 25);
        assert!(matches!(log.events.last().unwrap(), Event::StepEnd { ok: false, .. }));
    }

    #[test]
    fn a_half_written_or_broken_file_does_not_break_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let rec = Recorder::start(Some(&root), &meta("run-a", 5));
        rec.event(&line("ok"));
        rec.finish(Status::Ok, None);
        let good = list(&root, "dep-1", None).unwrap()[0].path.clone();
        // 一份被强杀时留下半行的记录、一个完全不是记录的文件
        let text = std::fs::read_to_string(&good).unwrap();
        let first = text.lines().next().unwrap().replace("run-a", "run-b");
        std::fs::write(root.join("dep-1").join("000000000000009-run-b.jsonl"), format!("{first}\n{{\"kind\":\"event\",\"type\":\"line\",\"st")).unwrap();
        std::fs::write(root.join("dep-1").join("000000000000001-junk.jsonl"), "not json\n").unwrap();
        let all = list(&root, "dep-1", None).unwrap();
        assert_eq!(all.iter().map(|s| (s.run_id.as_str(), s.status)).collect::<Vec<_>>(), [("run-b", Status::Interrupted), ("run-a", Status::Ok)]);
        let log = read(&root, "dep-1", "run-b").unwrap();
        assert!(log.events.is_empty() && log.summary.ended_at.is_none());
        assert!(read(&root, "dep-1", "junk").is_err());
    }

    #[test]
    fn recording_never_gets_in_the_way() {
        // 没配目录、ID 不能当文件名、目录建不出来（上一级是个文件）：都只是不记录
        Recorder::start(None, &meta("run-a", 1)).event(&line("x"));
        let dir = tempfile::tempdir().unwrap();
        let rec = Recorder::start(Some(dir.path()), &meta("../evil", 1));
        rec.event(&line("x"));
        rec.finish(Status::Ok, None);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "x").unwrap();
        let rec = Recorder::start(Some(&blocker.join("runs")), &meta("run-a", 1));
        rec.event(&line("x"));
        rec.finish(Status::Failed, None);
    }

    #[test]
    fn every_human_readable_field_is_masked() {
        let secrets = vec!["Sup3r-Secret!".to_string()];
        let masked = |e: Event| serde_json::to_string(&sanitize(e, &secrets)).unwrap();
        for e in [
            line("pw=Sup3r-Secret!"),
            Event::Node { step: "s".into(), node: "n".into(), state: NodeState::Failed, message: Some("登录失败：Sup3r-Secret! 不对".into()) },
            Event::StepEnd { step: "s".into(), ok: false, message: Some("…Sup3r-Secret!…".into()) },
            Event::Probe { step: "s".into(), node: "n".into(), probe: "p".into(), health: Health::Unhealthy("Sup3r-Secret!".into()) },
            Event::Probe { step: "s".into(), node: "n".into(), probe: "p".into(), health: Health::Unknown("x Sup3r-Secret!".into()) },
        ] {
            let out = masked(e);
            assert!(!out.contains("Sup3r-Secret!") && out.contains("******"), "{out}");
        }
    }
}
