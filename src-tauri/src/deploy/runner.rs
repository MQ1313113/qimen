//! 步骤运行器：按部署包的清单，在一组节点上跑一条命令。
//!
//! 包里的脚本只管「在一台节点上做一件事」并如实返回退出码；并发、串行、滚动、等待、失败即停都在这里。
//! 几条不能破的规则（都是原来 bash 脚本踩过的坑）：
//! - **探测是三态**：健康 / 不健康（带原因）/ 查不出来。查不出来一律按不通过处理，绝不当成健康。
//! - **先整体检查，再动手**：带 `precheck` 的步骤先在所有目标节点上做完只读检查，有一台没通过就一台都不动。
//! - `force` 只能跳过滚动开始前的整体检查，**跳不过每台之后的 `gate`**。
//! - 一步失败，后面的步骤都不做。
//! - 密码类参数的值不会出现在送给界面的输出里。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::{BoxFuture, join_all};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::pack::{Action, Mode, Pack, Probe, Step, substitute};
use super::transport::{self, Script, Stream};
use crate::error::{AppError, AppResult};
use crate::ssh::client::Link;

/// 一个可以连上去的节点
#[derive(Debug, Clone)]
pub struct Node {
    /// 在这次部署里的唯一标识（连接 ID）
    pub id: String,
    /// 给人看的名字
    pub name: String,
    /// 节点之间互相访问用的地址
    pub host: String,
    pub ssh_port: u16,
    /// 登录账号不是 root：命令经 `sudo -n` 执行
    pub sudo: bool,
    pub roles: Vec<String>,
    pub fields: BTreeMap<String, String>,
}

/// 拿到某个节点的 SSH 连接（实现方负责复用，同一个节点不要每次都重连）
pub type Connector = Arc<dyn Fn(Node) -> BoxFuture<'static, AppResult<Arc<Link>>> + Send + Sync>;

/// 探测结果
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", content = "reason", rename_all = "lowercase")]
pub enum Health {
    Healthy,
    /// 查到了，不健康；附原因
    Unhealthy(String),
    /// 没查出来（连不上、超时、脚本自己出错）；附原因
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeState {
    Running,
    Ok,
    Failed,
    /// 前面的节点失败了，这台没有动
    Skipped,
}

/// 运行过程中送给界面的事件
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Event {
    #[serde(rename_all = "camelCase")]
    StepStart { step: String, label: String, nodes: Vec<String> },
    #[serde(rename_all = "camelCase")]
    Node { step: String, node: String, state: NodeState, message: Option<String> },
    #[serde(rename_all = "camelCase")]
    Line { step: String, node: String, stream: Stream, text: String },
    #[serde(rename_all = "camelCase")]
    Probe { step: String, node: String, probe: String, health: Health },
    #[serde(rename_all = "camelCase")]
    StepEnd { step: String, ok: bool, message: Option<String> },
}

pub type Emit = Arc<dyn Fn(Event) + Send + Sync>;

pub struct Run {
    pub pack: Arc<Pack>,
    pub nodes: Vec<Node>,
    /// 已经校验过的参数表（见 `Pack::resolve_params`）
    pub params: Vec<(String, String)>,
    /// 跳过滚动步骤开始前的整体检查
    pub force: bool,
    pub connector: Connector,
    pub cancel: CancellationToken,
    pub emit: Emit,
}

/// 把输出里出现的密码换成星号。太短的值（不到 4 个字符）不换：会把正常输出换得面目全非
pub fn redact(line: &str, secrets: &[String]) -> String {
    let mut out = line.to_string();
    for s in secrets.iter().filter(|s| s.len() >= 4) {
        if out.contains(s.as_str()) {
            out = out.replace(s.as_str(), "******");
        }
    }
    out
}

impl Run {
    fn secrets(&self) -> Vec<String> {
        let keys = self.pack.secret_keys();
        let mut v: Vec<String> = self.params.iter().filter(|(k, v)| keys.contains(k.as_str()) && !v.is_empty()).map(|(_, v)| v.clone()).collect();
        // 长的先换：一个密码是另一个的前缀时不会只换掉半截
        v.sort_by_key(|s| std::cmp::Reverse(s.len()));
        v
    }

    /// 节点表：每台一行「地址 SSH端口 角色（逗号分隔） 字段…」，没有的字段写 `-`。和原来 cluster.conf 里的 NODES 同一个格式
    fn nodes_table(&self) -> String {
        let cols = self.pack.field_columns();
        self.nodes
            .iter()
            .map(|n| {
                let mut row = vec![n.host.clone(), n.ssh_port.to_string(), n.roles.join(",")];
                row.extend(cols.iter().map(|c| n.fields.get(*c).map(|v| v.trim()).filter(|v| !v.is_empty()).unwrap_or("-").to_string()));
                row.join(" ")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 交给节点脚本的环境变量：包的参数原样 + 引擎提供的 QIMEN_*
    fn env_for(&self, node: &Node) -> Vec<(String, String)> {
        let mut env = self.params.clone();
        let index = self.nodes.iter().position(|n| n.id == node.id).unwrap_or(0);
        env.extend([
            ("QIMEN_PACK_ID".to_string(), self.pack.meta.id.clone()),
            ("QIMEN_NODE_HOST".to_string(), node.host.clone()),
            ("QIMEN_NODE_INDEX".to_string(), index.to_string()),
            ("QIMEN_NODE_ROLES".to_string(), node.roles.join(",")),
            ("QIMEN_NODES".to_string(), self.nodes_table()),
            ("QIMEN_FORCE".to_string(), if self.force { "1" } else { "0" }.to_string()),
        ]);
        for (k, v) in &node.fields {
            env.push((format!("QIMEN_FIELD_{}", k.to_uppercase().replace('-', "_")), v.trim().to_string()));
        }
        env
    }

    fn targets(&self, step: &Step) -> Vec<&Node> {
        self.nodes.iter().filter(|n| step.on.is_empty() || n.roles.iter().any(|r| step.on.contains(r))).collect()
    }

    fn check_cancel(&self) -> AppResult<()> {
        if self.cancel.is_cancelled() { Err(AppError::Cancelled) } else { Ok(()) }
    }

    fn read_script(&self, rel: &str) -> AppResult<String> {
        std::fs::read_to_string(self.pack.dir.join(rel)).map_err(|e| AppError::Invalid(format!("读不了包里的脚本 {rel}：{e}")))
    }

    /// 在一台节点上执行脚本，输出逐行送给界面（密码已打码）。返回退出码
    async fn exec(&self, step: &Step, node: &Node, script: &str, args: &[String], timeout: Duration) -> AppResult<u32> {
        let link = (self.connector)(node.clone()).await?;
        let env = self.env_for(node);
        let secrets = self.secrets();
        let (emit, step_id, node_id) = (self.emit.clone(), step.id.clone(), node.id.clone());
        let mut on_line = move |stream: Stream, text: &str| emit(Event::Line { step: step_id.clone(), node: node_id.clone(), stream, text: redact(text, &secrets) });
        let req = Script { body: script, args, env: &env, sudo: node.sudo, timeout };
        let exit = transport::run_script(&link, &req, &self.cancel, &mut on_line).await?;
        exit.code.ok_or_else(|| AppError::Ssh(format!("脚本被信号结束（{}）", exit.signal.unwrap_or_default())))
    }

    /// 探测一次。任何「没能得到明确答案」的情况都是 Unknown
    async fn probe_once(&self, probe: &Probe, node: &Node) -> AppResult<Health> {
        let script = self.read_script(&probe.script)?;
        let link = match (self.connector)(node.clone()).await {
            Ok(l) => l,
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(e) => return Ok(Health::Unknown(format!("连不上节点：{e}"))),
        };
        let env = self.env_for(node);
        let secrets = self.secrets();
        let (mut out, mut err) = (Vec::<String>::new(), Vec::<String>::new());
        let mut on_line = |stream: Stream, text: &str| {
            let buf = if stream == Stream::Out { &mut out } else { &mut err };
            if !text.trim().is_empty() && buf.len() < 20 {
                buf.push(redact(text.trim(), &secrets));
            }
        };
        let req = Script { body: &script, args: &[], env: &env, sudo: node.sudo, timeout: Duration::from_secs(probe.timeout) };
        let exit = transport::run_script(&link, &req, &self.cancel, &mut on_line).await;
        let said = |lines: &[String]| lines.join("；");
        Ok(match exit {
            Err(AppError::Cancelled) => return Err(AppError::Cancelled),
            Err(AppError::Timeout(_)) => Health::Unknown(format!("探测超过 {} 秒没有返回", probe.timeout)),
            Err(e) => Health::Unknown(e.to_string()),
            Ok(e) if e.code == Some(0) => Health::Healthy,
            Ok(e) if e.code == Some(1) => Health::Unhealthy(if out.is_empty() { "探测脚本没有说明原因".into() } else { said(&out) }),
            Ok(e) => {
                let detail = if !err.is_empty() { said(&err) } else { said(&out) };
                Health::Unknown(format!("探测脚本自己出错了（退出码 {}）{}", e.code.map_or("无".to_string(), |c| c.to_string()), if detail.is_empty() { String::new() } else { format!("：{detail}") }))
            }
        })
    }

    async fn probe_and_report(&self, step: &Step, probe: &Probe, node: &Node) -> AppResult<Health> {
        let health = self.probe_once(probe, node).await?;
        (self.emit)(Event::Probe { step: step.id.clone(), node: node.id.clone(), probe: probe.id.clone(), health: health.clone() });
        Ok(health)
    }

    /// 反复探测直到健康；到时间还没好就报错，并说清楚是「不健康」还是「查不出来」
    async fn wait_healthy(&self, step: &Step, probe: &Probe, node: &Node, timeout: Duration) -> AppResult<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut last: Option<Health> = None;
        loop {
            self.check_cancel()?;
            let health = self.probe_once(probe, node).await?;
            // 状态没变就不重复上报
            if last.as_ref() != Some(&health) {
                (self.emit)(Event::Probe { step: step.id.clone(), node: node.id.clone(), probe: probe.id.clone(), health: health.clone() });
            }
            if health == Health::Healthy {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(AppError::Timeout(match health {
                    Health::Unhealthy(why) => format!("{} 等了 {} 秒，「{}」仍然不健康：{why}", node.name, timeout.as_secs(), probe.label),
                    Health::Unknown(why) => format!("{} 等了 {} 秒，「{}」一直查不出来：{why}", node.name, timeout.as_secs(), probe.label),
                    Health::Healthy => unreachable!(),
                }));
            }
            last = Some(health);
            tokio::select! {
                _ = self.cancel.cancelled() => return Err(AppError::Cancelled),
                _ = tokio::time::sleep(Duration::from_secs(step.interval.max(1)).min(deadline.saturating_duration_since(tokio::time::Instant::now()) + Duration::from_millis(1))) => {}
            }
        }
    }

    /// 动手前的整体检查：所有目标节点同时探测一次，全部健康才算过
    async fn precheck(&self, step: &Step, probe: &Probe, targets: &[&Node]) -> AppResult<()> {
        let results = join_all(targets.iter().map(|n| self.probe_and_report(step, probe, n))).await;
        let mut bad = Vec::new();
        for (n, r) in targets.iter().zip(results) {
            match r? {
                Health::Healthy => {}
                Health::Unhealthy(why) => bad.push(format!("{}（不健康：{why}）", n.name)),
                Health::Unknown(why) => bad.push(format!("{}（查不出来：{why}）", n.name)),
            }
        }
        if bad.is_empty() {
            return Ok(());
        }
        let skip = if step.mode == Mode::Rolling { "；确认风险后可以勾选「跳过开始前的检查」再执行" } else { "" };
        Err(AppError::Invalid(format!("「{}」开始前的检查（{}）没有全部通过，一台都没有动：{}{skip}", step.label, probe.label, bad.join("、"))))
    }

    /// 一台节点上的动作（不含状态上报）
    async fn act(&self, step: &Step, node: &Node) -> AppResult<()> {
        match step.action {
            Action::Run => {
                let rel = step.script.as_deref().unwrap_or_default();
                let script = self.read_script(rel)?;
                let args = step.args.iter().map(|a| substitute(a, &self.params)).collect::<AppResult<Vec<_>>>()?;
                match self.exec(step, node, &script, &args, Duration::from_secs(step.timeout)).await? {
                    0 => Ok(()),
                    code => Err(AppError::Ssh(format!("脚本 {rel} 失败（退出码 {code}）"))),
                }
            }
            Action::Push => {
                let files = transport::read_tree(&self.pack.dir.join(step.src.as_deref().unwrap_or_default()))?;
                let dest = substitute(step.dest.as_deref().unwrap_or_default(), &self.params)?;
                let link = (self.connector)(node.clone()).await?;
                transport::push_files(&link, &files, &dest, node.sudo, Duration::from_secs(step.timeout), &self.cancel).await
            }
            Action::Wait => {
                let probe = self.pack.probe(step.probe.as_deref().unwrap_or_default()).ok_or_else(|| AppError::Internal("探测不存在".into()))?;
                self.wait_healthy(step, probe, node, Duration::from_secs(step.timeout)).await
            }
        }
    }

    /// 一台节点：上报开始 → 动作（滚动时还有 gate 和 settle）→ 上报结果
    async fn on_node(&self, step: &Step, node: &Node) -> AppResult<()> {
        let report = |state, message: Option<String>| (self.emit)(Event::Node { step: step.id.clone(), node: node.id.clone(), state, message });
        report(NodeState::Running, None);
        let result = async {
            self.act(step, node).await?;
            if step.mode == Mode::Rolling {
                if let Some(gate) = step.gate.as_deref().and_then(|g| self.pack.probe(g)) {
                    self.wait_healthy(step, gate, node, Duration::from_secs(step.gate_timeout)).await?;
                }
                if step.settle > 0 {
                    tokio::select! {
                        _ = self.cancel.cancelled() => return Err(AppError::Cancelled),
                        _ = tokio::time::sleep(Duration::from_secs(step.settle)) => {}
                    }
                }
            }
            Ok(())
        }
        .await;
        match &result {
            Ok(()) => report(NodeState::Ok, None),
            Err(e) => report(NodeState::Failed, Some(e.to_string())),
        }
        result
    }

    async fn run_step(&self, step: &Step) -> AppResult<()> {
        let targets = self.targets(step);
        (self.emit)(Event::StepStart { step: step.id.clone(), label: step.label.clone(), nodes: targets.iter().map(|n| n.id.clone()).collect() });
        if targets.is_empty() {
            // 这次部署里没有这种角色的节点（比如没配 proxy）：这一步自然跳过
            return Ok(());
        }
        if let Some(probe) = step.precheck.as_deref().and_then(|p| self.pack.probe(p)) {
            if self.force && step.mode == Mode::Rolling {
                tracing::warn!(step = %step.id, "已要求跳过滚动开始前的整体检查");
            } else {
                self.precheck(step, probe, &targets).await?;
            }
        }
        match step.mode {
            Mode::Parallel => {
                let results = join_all(targets.iter().map(|n| self.on_node(step, n))).await;
                let mut failed = Vec::new();
                for (n, r) in targets.iter().zip(results) {
                    match r {
                        Ok(()) => {}
                        Err(AppError::Cancelled) => return Err(AppError::Cancelled),
                        Err(e) => failed.push(format!("{}：{e}", n.name)),
                    }
                }
                if failed.is_empty() { Ok(()) } else { Err(AppError::Ssh(format!("「{}」在 {} 台节点上失败——{}", step.label, failed.len(), failed.join("；")))) }
            }
            Mode::Serial | Mode::Rolling => {
                for (i, n) in targets.iter().enumerate() {
                    self.check_cancel()?;
                    if let Err(e) = self.on_node(step, n).await {
                        // 后面的节点没有动，明确告诉界面
                        for rest in &targets[i + 1..] {
                            (self.emit)(Event::Node { step: step.id.clone(), node: rest.id.clone(), state: NodeState::Skipped, message: None });
                        }
                        return Err(match e {
                            AppError::Cancelled => AppError::Cancelled,
                            e => AppError::Ssh(format!("「{}」在 {} 上失败，后面的 {} 台没有动——{e}", step.label, n.name, targets.len() - i - 1)),
                        });
                    }
                }
                Ok(())
            }
        }
    }

    /// 跑一条命令：按顺序执行它的步骤，一步失败就停
    pub async fn run_command(&self, command_id: &str) -> AppResult<()> {
        let command = self.pack.command(command_id).ok_or_else(|| AppError::NotFound(format!("这个包没有命令 {command_id}")))?;
        for sid in &command.steps {
            self.check_cancel()?;
            let step = self.pack.step(sid).ok_or_else(|| AppError::Internal(format!("步骤 {sid} 不存在")))?;
            let result = self.run_step(step).await;
            (self.emit)(Event::StepEnd { step: step.id.clone(), ok: result.is_ok(), message: result.as_ref().err().map(|e| e.to_string()) });
            result?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_masked_longest_first() {
        let secrets = vec!["hunter2-long".to_string(), "hunter2".to_string(), "abc".to_string()];
        assert_eq!(redact("pw=hunter2-long ok", &secrets), "pw=****** ok");
        assert_eq!(redact("a hunter2 b hunter2", &secrets), "a ****** b ******");
        // 太短的不换
        assert_eq!(redact("abc abcdef", &secrets), "abc abcdef");
        assert_eq!(redact("nothing here", &secrets), "nothing here");
    }

    #[test]
    fn events_serialize_the_way_the_frontend_expects() {
        let e = Event::Probe { step: "s".into(), node: "n".into(), probe: "p".into(), health: Health::Unknown("连不上".into()) };
        assert_eq!(serde_json::to_value(&e).unwrap(), serde_json::json!({"type": "probe", "step": "s", "node": "n", "probe": "p", "health": {"state": "unknown", "reason": "连不上"}}));
        let e = Event::Probe { step: "s".into(), node: "n".into(), probe: "p".into(), health: Health::Healthy };
        assert_eq!(serde_json::to_value(&e).unwrap()["health"], serde_json::json!({"state": "healthy"}));
        let e = Event::Line { step: "s".into(), node: "n".into(), stream: Stream::Err, text: "x".into() };
        assert_eq!(serde_json::to_value(&e).unwrap(), serde_json::json!({"type": "line", "step": "s", "node": "n", "stream": "err", "text": "x"}));
        let e = Event::Node { step: "s".into(), node: "n".into(), state: NodeState::Skipped, message: None };
        assert_eq!(serde_json::to_value(&e).unwrap(), serde_json::json!({"type": "node", "step": "s", "node": "n", "state": "skipped", "message": null}));
    }
}
