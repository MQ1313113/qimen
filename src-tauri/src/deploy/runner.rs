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
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use super::pack::{Action, Mode, Pack, Probe, Step, file_name_of, server_file, substitute};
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
    /// Qimen 实际连的那台服务器（SSH 的地址、账号）：确认框里给人核对用
    pub ssh_host: String,
    pub user: String,
    pub ssh_port: u16,
    /// 登录账号不是 root：命令要经 sudo 执行（免密还是要密码，见 `Run::sudos`）
    pub sudo: bool,
    pub roles: Vec<String>,
    pub fields: BTreeMap<String, String>,
    /// 只对这个节点生效的参数值（同一台服务器上放多个节点时，各节点的部署目录、数据目录要错开）
    pub params: Vec<(String, String)>,
}

/// 节点 ID 里连接的那一段。同一台服务器上放多个节点时，节点 ID 是「连接 ID#序号」
pub fn conn_of(node_id: &str) -> &str {
    node_id.split('#').next().unwrap_or(node_id)
}

/// 节点在它那台服务器上的序号（「连接 ID#序号」里的序号）；一台服务器只放一个节点时没有
pub fn instance_of(node_id: &str) -> Option<&str> {
    node_id.split_once('#').map(|(_, k)| k)
}

/// 拿到某个节点的 SSH 连接（实现方负责复用，同一个节点不要每次都重连）
pub type Connector = Arc<dyn Fn(Node) -> BoxFuture<'static, AppResult<Arc<Link>>> + Send + Sync>;

/// 探测结果
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "reason", rename_all = "lowercase")]
pub enum Health {
    Healthy,
    /// 查到了，不健康；附原因
    Unhealthy(String),
    /// 没查出来（连不上、超时、脚本自己出错）；附原因
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeState {
    Running,
    Ok,
    Failed,
    /// 前面的节点失败了，这台没有动
    Skipped,
}

/// 运行过程中送给界面的事件（也原样记进执行记录，所以要能读回来）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// 每台服务器（连接 ID）的 sudo 怎么过：连上之后问出来的。表里没有的按免密 sudo
    pub sudos: Arc<std::collections::HashMap<String, transport::Sudo>>,
    pub cancel: CancellationToken,
    pub emit: Emit,
    /// `collect` 步骤记下来的东西：名字 → 节点 ID → 那一行输出。只在这一次执行里有效
    pub collected: Collected,
}

pub type Collected = Arc<std::sync::Mutex<BTreeMap<String, BTreeMap<String, String>>>>;

/// 滚动顺序：身份不在 `last` 里的先动（保持原顺序）；在 `last` 里的按它在列表里的位置，越靠后越晚；
/// 问不出身份的排在最最后
fn roll_order<'a>(targets: &[&'a Node], identities: &[Option<String>], last: &[String]) -> Vec<&'a Node> {
    let mut keyed: Vec<(usize, usize, &'a Node)> = targets
        .iter()
        .enumerate()
        .map(|(i, n)| {
            let rank = match identities.get(i).and_then(|x| x.as_deref()) {
                Some(id) => last.iter().position(|l| l == id).map_or(0, |p| p + 1),
                None => usize::MAX,
            };
            (rank, i, *n)
        })
        .collect();
    keyed.sort_by_key(|(rank, i, _)| (*rank, *i));
    keyed.into_iter().map(|(_, _, n)| n).collect()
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
    /// 这个节点上的命令怎么过 sudo
    fn sudo_of(&self, node: &Node) -> transport::Sudo {
        if !node.sudo {
            return transport::Sudo::No;
        }
        self.sudos.get(conn_of(&node.id)).cloned().unwrap_or(transport::Sudo::NoPassword)
    }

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

    /// 这个节点看到的参数：整个部署的参数，再盖上只对它生效的那几项
    fn params_for(&self, node: &Node) -> Vec<(String, String)> {
        let mut out = self.params.clone();
        for (k, v) in &node.params {
            match out.iter_mut().find(|(key, _)| key == k) {
                Some(slot) => slot.1 = v.clone(),
                None => out.push((k.clone(), v.clone())),
            }
        }
        out
    }

    /// 有没有哪台服务器上放了不止一个节点
    fn colocated(&self) -> bool {
        self.nodes.iter().any(|n| instance_of(&n.id).is_some())
    }

    /// 交给节点脚本的环境变量：包的参数原样 + 引擎提供的 QIMEN_*。
    /// 「文件」类型的参数给的是文件名（本机的目录对节点没有意义，也不该泄露出去）
    fn env_for(&self, node: &Node) -> Vec<(String, String)> {
        let files = self.pack.file_keys();
        let mut env: Vec<(String, String)> = self.params_for(node).into_iter().map(|(k, v)| if files.contains(k.as_str()) { (k, file_name_of(&v).unwrap_or_default()) } else { (k, v) }).collect();
        // 节点所在的服务器的地址：一般就是节点自己的地址；单机集群时由预设给出（见 `preset_nodes`）
        // QIMEN_SERVER_HOST = 这台服务器对外的地址（外网，给外面的客户端通告用）；节点自己的 QIMEN_NODE_HOST 是内网地址
        if !env.iter().any(|(k, _)| k == "QIMEN_SERVER_HOST") {
            let public = env.iter().find(|(k, _)| k == "QIMEN_PUBLIC_HOST").map(|(_, v)| v.clone()).filter(|v| !v.is_empty()).unwrap_or_else(|| node.host.clone());
            env.push(("QIMEN_SERVER_HOST".to_string(), public));
        }
        // 同一台服务器上的第几个节点：容器名之类要靠它错开（QIMEN_SUFFIX 形如 -2；只有一个节点时两个都是空的）
        let instance = instance_of(&node.id).unwrap_or_default();
        env.push(("QIMEN_INSTANCE".to_string(), instance.to_string()));
        env.push(("QIMEN_SUFFIX".to_string(), if instance.is_empty() { String::new() } else { format!("-{instance}") }));
        let index = self.nodes.iter().position(|n| n.id == node.id).unwrap_or(0);
        env.extend([
            ("QIMEN_PACK_ID".to_string(), self.pack.meta.id.clone()),
            ("QIMEN_NODE_HOST".to_string(), node.host.clone()),
            ("QIMEN_NODE_INDEX".to_string(), index.to_string()),
            // Qimen 是从哪个端口连进这台服务器的（「关掉旧 SSH 端口」之前要靠它确认新端口已经在用）
            ("QIMEN_NODE_SSH_PORT".to_string(), node.ssh_port.to_string()),
            ("QIMEN_NODE_ROLES".to_string(), node.roles.join(",")),
            ("QIMEN_NODES".to_string(), self.nodes_table()),
            ("QIMEN_FORCE".to_string(), if self.force { "1" } else { "0" }.to_string()),
            ("QIMEN_NOW".to_string(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0).to_string()),
        ]);
        for (k, v) in &node.fields {
            env.push((format!("QIMEN_FIELD_{}", k.to_uppercase().replace('-', "_")), v.trim().to_string()));
        }
        // 前面的步骤采集到的东西：每台一行「地址 值」，按节点清单的顺序
        if let Ok(collected) = self.collected.lock() {
            for (name, by_node) in collected.iter() {
                let table: Vec<String> = self.nodes.iter().filter_map(|n| by_node.get(&n.id).map(|v| format!("{} {v}", n.host))).collect();
                env.push((format!("QIMEN_COLLECT_{name}"), table.join("\n")));
            }
        }
        env
    }

    fn targets(&self, step: &Step) -> Vec<&Node> {
        let mut v: Vec<&Node> = self.nodes.iter().filter(|n| step.on.is_empty() || n.roles.iter().any(|r| step.on.contains(r))).collect();
        if step.single {
            v.truncate(1);
        }
        v
    }

    /// 问一台节点「现在是什么身份」：探测脚本的第一行输出。问不出来时返回 None
    async fn identify(&self, probe: &Probe, node: &Node) -> Option<String> {
        let script = self.read_script(&probe.script).ok()?;
        let link = match (self.connector)(node.clone()).await {
            Ok(l) => l,
            Err(_) => return None,
        };
        let env = self.env_for(node);
        let mut first: Option<String> = None;
        let mut on_line = |stream: Stream, text: &str| {
            if stream == Stream::Out && first.is_none() && !text.trim().is_empty() {
                first = Some(text.trim().to_string());
            }
        };
        let req = Script { body: &script, args: &[], env: &env, sudo: self.sudo_of(node), timeout: Duration::from_secs(probe.timeout) };
        match transport::run_script(&link, &req, &self.cancel, &mut on_line).await {
            Ok(e) if e.code == Some(0) => first,
            _ => None,
        }
    }

    /// 滚动顺序：普通身份在前按原顺序；`last` 里列出的身份和问不出身份的排最后（问不出来的可能正是 leader，
    /// 不该第一个动）。同组内保持清单顺序
    async fn rolling_order<'a>(&self, step: &Step, targets: &[&'a Node]) -> AppResult<Vec<&'a Node>> {
        let Some(probe) = step.order.as_deref().and_then(|p| self.pack.probe(p)) else {
            return Ok(targets.to_vec());
        };
        let ids = join_all(targets.iter().map(|n| self.identify(probe, n))).await;
        self.check_cancel()?;
        Ok(roll_order(targets, &ids, &step.order_last))
    }

    /// 这一步要不要做：`when` 指定的参数为空（或 false）时跳过；写了 `layouts` 的只在那几种部署方式下做
    fn applies(&self, step: &Step) -> bool {
        let set = |k: &str| self.params.iter().find(|(key, _)| key == k).is_some_and(|(_, v)| !v.is_empty() && v != "false");
        let layout = self.params.iter().find(|(k, _)| k == "QIMEN_LAYOUT").map_or(super::pack::LAYOUT_CLUSTER, |(_, v)| v.as_str());
        (step.layouts.is_empty() || step.layouts.iter().any(|l| l == layout)) && step.when.as_deref().is_none_or(set) && !step.unless.as_deref().is_some_and(set)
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
        // collect：记下标准输出的最后一行（非空的）
        let last_line = Arc::new(std::sync::Mutex::new(None::<String>));
        let keep = step.collect.is_some().then(|| last_line.clone());
        let mut on_line = move |stream: Stream, text: &str| {
            if let Some(keep) = &keep
                && stream == Stream::Out
                && !text.trim().is_empty()
                && let Ok(mut slot) = keep.lock()
            {
                *slot = Some(text.trim().to_string());
            }
            emit(Event::Line { step: step_id.clone(), node: node_id.clone(), stream, text: redact(text, &secrets) })
        };
        let req = Script { body: script, args, env: &env, sudo: self.sudo_of(node), timeout };
        let exit = transport::run_script(&link, &req, &self.cancel, &mut on_line).await?;
        let code = exit.code.ok_or_else(|| AppError::Ssh(format!("脚本被信号结束（{}）", exit.signal.unwrap_or_default())))?;
        if code == 0
            && let Some(name) = &step.collect
        {
            let value = last_line.lock().ok().and_then(|mut v| v.take()).ok_or_else(|| AppError::Ssh(format!("「{}」在 {} 上没有输出任何内容，后面的步骤拿不到它该提供的信息", step.label, node.name)))?;
            if let Ok(mut collected) = self.collected.lock() {
                collected.entry(name.clone()).or_default().insert(node.id.clone(), value);
            }
        }
        Ok(code)
    }

    /// 在一台节点上执行一个 run 步骤，把标准输出按行收回来（不经过事件、不进执行记录）。
    /// 给「选项到服务器上去问」用：只该拿来跑只读的脚本
    pub async fn capture(&self, step: &Step, node: &Node) -> AppResult<Vec<String>> {
        let rel = step.script.as_deref().unwrap_or_default();
        let script = self.read_script(rel)?;
        let args = step.args.iter().map(|a| substitute(a, &self.params_for(node))).collect::<AppResult<Vec<_>>>()?;
        let link = (self.connector)(node.clone()).await?;
        let env = self.env_for(node);
        let secrets = self.secrets();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut on_line = |stream: Stream, text: &str| match stream {
            // 这些会送到界面上：密码照样要打码
            Stream::Out => out.push(redact(text, &secrets)),
            Stream::Err => err.push(redact(text.trim(), &secrets)),
        };
        let req = Script { body: &script, args: &args, env: &env, sudo: self.sudo_of(node), timeout: Duration::from_secs(step.timeout) };
        let exit = transport::run_script(&link, &req, &self.cancel, &mut on_line).await?;
        if !exit.ok() {
            err.retain(|l| !l.is_empty());
            let why = if err.is_empty() { format!("退出码 {}", exit.code.map_or("?".to_string(), |c| c.to_string())) } else { err.join("；") };
            return Err(AppError::Ssh(format!("在 {} 上没查出来：{why}", node.name)));
        }
        Ok(out)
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
        let req = Script { body: &script, args: &[], env: &env, sudo: self.sudo_of(node), timeout: Duration::from_secs(probe.timeout) };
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

    /// 上传步骤要传的那个文件这次没选：返回那一项的名字。
    /// 说清是哪一项：一条命令里常有好几个可选的文件（证书、私钥、离线包…），只说「没有选择文件」看不出指的是谁
    fn upload_unset(&self, step: &Step) -> Option<String> {
        if !matches!(step.action, Action::Upload) {
            return None;
        }
        let key = step.file.as_deref().unwrap_or_default();
        let local = self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or_default();
        local.is_empty().then(|| self.pack.params.iter().chain(self.pack.commands.iter().flat_map(|c| &c.params)).find(|p| p.key == key).map_or(key, |p| p.label.as_str()).to_string())
    }

    /// 一台节点上的动作（不含状态上报）
    async fn act(&self, step: &Step, node: &Node) -> AppResult<()> {
        match step.action {
            Action::Run => {
                let rel = step.script.as_deref().unwrap_or_default();
                let script = self.read_script(rel)?;
                let args = step.args.iter().map(|a| substitute(a, &self.params_for(node))).collect::<AppResult<Vec<_>>>()?;
                match self.exec(step, node, &script, &args, Duration::from_secs(step.timeout)).await? {
                    0 => Ok(()),
                    code => Err(AppError::Ssh(format!("脚本 {rel} 失败（退出码 {code}）"))),
                }
            }
            Action::Push => {
                let files = transport::read_tree(&self.pack.dir.join(step.src.as_deref().unwrap_or_default()))?;
                let dest = substitute(step.dest.as_deref().unwrap_or_default(), &self.params_for(node))?;
                let link = (self.connector)(node.clone()).await?;
                transport::push_files(&link, &files, &dest, &self.sudo_of(node), Duration::from_secs(step.timeout), &self.cancel).await
            }
            Action::Upload => {
                let key = step.file.as_deref().unwrap_or_default();
                let local = self.params.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).unwrap_or_default();
                let say = |text: String| (self.emit)(Event::Line { step: step.id.clone(), node: node.id.clone(), stream: Stream::Out, text });
                if let Some(label) = self.upload_unset(step) {
                    // 走不到这里（没选文件时整步在 `run_steps` 里就跳过了）；留着兜底
                    say(format!("没有选「{label}」，这一步跳过"));
                    return Ok(());
                }
                let name = file_name_of(local).ok_or_else(|| AppError::Invalid(format!("文件名不合法：{local}")))?;
                let dest = substitute(step.dest.as_deref().unwrap_or_default(), &self.params_for(node))?;
                let link = (self.connector)(node.clone()).await?;
                // 选的是节点上已有的文件（「服务器准备」签好的 IP 证书）：在节点上复制过去，不从这台电脑传
                if let Some(src) = server_file(local) {
                    transport::copy_on_node(&link, src, &dest, &name, &self.sudo_of(node), Duration::from_secs(step.timeout), &self.cancel).await?;
                    say(format!("已把这台服务器上的 {src} 复制到 {dest}/{name}"));
                    return Ok(());
                }
                // 进度：每 10% 说一声
                let (emit, step_id, node_id, shown) = (self.emit.clone(), step.id.clone(), node.id.clone(), name.clone());
                let mut last = 0u64;
                let on_pct = Box::new(move |pct: u64| {
                    if pct / 10 > last / 10 && pct < 100 {
                        emit(Event::Line { step: step_id.clone(), node: node_id.clone(), stream: Stream::Out, text: format!("{shown} 已传 {}%", pct / 10 * 10) });
                    }
                    last = pct;
                });
                match transport::upload_file(&link, std::path::Path::new(local), &dest, &name, &self.sudo_of(node), Duration::from_secs(step.timeout), &self.cancel, on_pct).await? {
                    transport::Uploaded::Sent => say(format!("{name} 已传到 {dest}，校验一致")),
                    transport::Uploaded::AlreadyThere => say(format!("{dest} 下已有内容相同的 {name}，不用再传")),
                }
                Ok(())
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
        // 同一台服务器上放了多个节点：本来可以同时做的步骤也一个一个来（同时装 Docker、同时改内核参数会打架）
        let mode = if step.mode == Mode::Parallel && self.colocated() { Mode::Serial } else { step.mode };
        match mode {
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
                let ordered = if mode == Mode::Rolling { self.rolling_order(step, &targets).await? } else { targets.clone() };
                let targets = ordered;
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
        self.run_steps(&command.steps).await
    }

    /// 按顺序执行这几个步骤，一步失败就停
    pub async fn run_steps(&self, steps: &[String]) -> AppResult<()> {
        for sid in steps {
            self.check_cancel()?;
            let step = self.pack.step(sid).ok_or_else(|| AppError::Internal(format!("步骤 {sid} 不存在")))?;
            if !self.applies(step) {
                // when / unless 不满足：整步跳过，但要让界面看到它（只报一次结束，并说明原因）
                (self.emit)(Event::StepStart { step: step.id.clone(), label: step.label.clone(), nodes: vec![] });
                (self.emit)(Event::StepEnd { step: step.id.clone(), ok: true, message: Some("这次的参数用不到这一步，已跳过".to_string()) });
                continue;
            }
            if let Some(label) = self.upload_unset(step) {
                // 可选的文件这次没选：和上面一样整步跳过（不带节点），界面上才不会给一个什么都没传的步骤打上「每台都完成」
                (self.emit)(Event::StepStart { step: step.id.clone(), label: step.label.clone(), nodes: vec![] });
                (self.emit)(Event::StepEnd { step: step.id.clone(), ok: true, message: Some(format!("没有选「{label}」，这一步跳过")) });
                continue;
            }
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
    fn when_skips_steps_with_empty_or_false_params() {
        let pack = Arc::new(Pack { meta: super::super::pack::Meta { id: "t".into(), name: "t".into(), version: "0".into(), description: String::new(), verified: vec![], order: None }, params: vec![], roles: vec![], probes: vec![], steps: vec![], commands: vec![], layouts: vec![], plans: vec![], claims: vec![], endpoints: vec![], dir: Default::default() });
        let run = |pairs: &[(&str, &str)]| Run {
            pack: pack.clone(),
            nodes: vec![],
            params: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            force: false,
            connector: Arc::new(|_node: Node| -> BoxFuture<'static, AppResult<Arc<Link>>> { Box::pin(async { unreachable!() }) }),
            sudos: Default::default(),
            cancel: CancellationToken::new(),
            emit: Arc::new(|_| {}),
            collected: Default::default(),
        };
        let mut step = Step {
            id: "s".into(), label: "l".into(), on: vec![], mode: Mode::Parallel, action: Action::Run, script: Some("x".into()),
            args: vec![], src: None, dest: None, file: None, probe: None, timeout: 1, precheck: None, gate: None, gate_timeout: 1, settle: 0, interval: 1,
            single: false, when: Some("VIP".into()), unless: None, collect: None, order: None, order_last: vec![], layouts: vec![],
        };
        assert!(!run(&[("VIP", "")]).applies(&step));
        assert!(!run(&[]).applies(&step));
        assert!(run(&[("VIP", "10.0.0.9")]).applies(&step));
        step.when = Some("ENABLED".into());
        assert!(!run(&[("ENABLED", "false")]).applies(&step));
        assert!(run(&[("ENABLED", "true")]).applies(&step));
        step.when = None;
        assert!(run(&[]).applies(&step));
        // layouts：只在列出的部署方式下做；没有 QIMEN_LAYOUT 时按多机集群算
        step.layouts = vec!["local".into()];
        assert!(!run(&[]).applies(&step));
        assert!(!run(&[("QIMEN_LAYOUT", "cluster")]).applies(&step));
        assert!(run(&[("QIMEN_LAYOUT", "local")]).applies(&step));
        step.layouts = vec!["single".into(), "cluster".into()];
        assert!(run(&[]).applies(&step) && !run(&[("QIMEN_LAYOUT", "local")]).applies(&step));
        step.layouts.clear();
        // unless 正好相反
        step.unless = Some("VIP".into());
        assert!(run(&[("VIP", "")]).applies(&step));
        assert!(run(&[]).applies(&step));
        assert!(!run(&[("VIP", "10.0.0.9")]).applies(&step));
    }

    #[test]
    fn rolling_order_puts_leaders_and_unknowns_last() {
        let node = |h: &str| Node { id: h.into(), name: h.into(), host: h.into(), ssh_host: h.into(), user: "root".into(), ssh_port: 22, sudo: false, roles: vec![], fields: BTreeMap::new(), params: vec![] };
        let all: Vec<Node> = ["a", "b", "c", "d", "e"].into_iter().map(node).collect();
        let targets: Vec<&Node> = all.iter().collect();
        let ids = [Some("follower".to_string()), Some("leader".to_string()), None, Some("follower".to_string()), Some("standalone".to_string())];
        let order: Vec<&str> = roll_order(&targets, &ids, &["leader".to_string()]).iter().map(|n| n.id.as_str()).collect();
        // a、d 先（follower，保持原顺序），然后 e、b（leader）、c（问不出来）——后两组也按原顺序
        assert_eq!(order, ["a", "d", "e", "b", "c"]);
        // 没有 order_last 时问不出身份的仍然排最后
        let order: Vec<&str> = roll_order(&targets, &ids, &[]).iter().map(|n| n.id.as_str()).collect();
        assert_eq!(order, ["a", "b", "d", "e", "c"]);
        // 三段：replicant 先，core 其次，seed 最后（列表里越靠后越晚）
        let ids3 = [Some("seed".to_string()), Some("replicant".to_string()), Some("core".to_string()), None, Some("core".to_string())];
        let order: Vec<&str> = roll_order(&targets, &ids3, &["core".to_string(), "seed".to_string()]).iter().map(|n| n.id.as_str()).collect();
        assert_eq!(order, ["b", "c", "e", "a", "d"]);
        // 全都问不出来：保持原顺序，不慌不乱
        let order: Vec<&str> = roll_order(&targets, &[None, None, None, None, None], &["leader".into()]).iter().map(|n| n.id.as_str()).collect();
        assert_eq!(order, ["a", "b", "c", "d", "e"]);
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
