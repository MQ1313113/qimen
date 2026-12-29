//! 部署编排（M3.5）：「部署包 + 通用引擎」。设计见 `docs/design.md` §5.5。
//!
//! - `pack`：部署包清单（`pack.toml`）的解析与校验、节点清单和参数的检查
//! - `transport`：经 SSH 在节点上执行脚本、推送文件
//! - `runner`：按清单在一组节点上跑一条命令（串行 / 并行 / 滚动，三态探测）
//! - 本文件：部署包从哪里来、部署怎么保存、一条命令从「点下去」到「跑完」的全过程，以及前端命令
//!
//! 业务逻辑都是普通函数（集成测试直接调），`#[tauri::command]` 只是薄封装。

pub mod claims;
pub mod history;
pub mod netinfo;
pub mod pack;
pub mod runner;
pub mod transport;

#[cfg(test)]
mod itest;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use self::pack::{Layout, NodeSpec, Pack, Param, ParamKind, Step, substitute};
use self::runner::{Connector, Emit, Event, Node, NodeState, Run, conn_of};
use self::transport::{Sudo, SudoCheck, SudoProbe};
use crate::commands::AppState;
use crate::error::{AppError, AppResult};
use crate::model::{ConnectionKind, Env};
use crate::ssh::SshManager;
use crate::ssh::client::{AuthSpec, ConnectCtx, HopSpec, Link, connect_chain};
use crate::ssh::known_hosts::KnownHosts;
use crate::ssh::manager::{check_chain, resolve_chain};
use crate::ssh::prompt::{Answer, Asker, Prompt};
use crate::store::{Deployment, DeploymentInput};

include!(concat!(env!("OUT_DIR"), "/builtin_packs.rs"));

/// 「连接节点」这一步的 ID（引擎自己加的，不在包的清单里）
pub const CONNECT_STEP: &str = "connect";

/// 把内置部署包释放到 `dest`（应用数据目录下的 `packs-builtin/`）。
/// 每次启动都整个重写：这个目录归程序管，用户要改包应该另存到 `packs/` 下
pub fn install_builtin(dest: &Path) -> AppResult<()> {
    if dest.exists() {
        std::fs::remove_dir_all(dest)?;
    }
    for (rel, data) in BUILTIN_PACKS {
        let path = rel.split('/').fold(dest.to_path_buf(), |p, seg| p.join(seg));
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, data)?;
    }
    Ok(())
}

/// 部署包列表里的一项。清单有问题的包也列出来（带着原因），不然用户不知道它为什么没出现
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackEntry {
    pub id: String,
    pub builtin: bool,
    pub pack: Option<Pack>,
    pub error: Option<String>,
}

struct ActiveRun {
    run_id: String,
    cancel: CancellationToken,
}

pub struct DeployManager {
    builtin_dir: PathBuf,
    user_dir: PathBuf,
    /// 正在执行命令的部署（部署 ID → 这次执行）。同一个部署同时只跑一条命令
    runs: Arc<Mutex<HashMap<String, ActiveRun>>>,
    /// 执行记录放在哪（`<数据目录>/deploy-runs`）；没配就不记录
    history_dir: Option<PathBuf>,
    /// 用户勾了「这次运行期间记住」的 sudo 密码（连接 ID → 密码）。**只在内存里**，不落盘、不进备份，Qimen 退出就没了
    sudo_cache: Arc<Mutex<HashMap<String, Arc<zeroize::Zeroizing<String>>>>>,
}

/// 占着「这个部署正在执行」的位置；丢弃时让出
struct RunGuard {
    runs: Arc<Mutex<HashMap<String, ActiveRun>>>,
    deploy_id: String,
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        if let Ok(mut r) = self.runs.lock() {
            r.remove(&self.deploy_id);
        }
    }
}

impl DeployManager {
    pub fn new(builtin_dir: PathBuf, user_dir: PathBuf) -> Self {
        Self { builtin_dir, user_dir, runs: Default::default(), history_dir: None, sudo_cache: Default::default() }
    }

    fn sudo_cached(&self, conn_id: &str) -> Option<Arc<zeroize::Zeroizing<String>>> {
        self.sudo_cache.lock().ok()?.get(conn_id).cloned()
    }

    fn sudo_remember(&self, conn_id: &str, password: Arc<zeroize::Zeroizing<String>>) {
        if let Ok(mut c) = self.sudo_cache.lock() {
            c.insert(conn_id.to_string(), password);
        }
    }

    fn sudo_forget(&self, conn_id: &str) {
        if let Ok(mut c) = self.sudo_cache.lock() {
            c.remove(conn_id);
        }
    }

    /// 把每次执行的过程记到这个目录下（见 `history`）
    pub fn with_history(mut self, dir: PathBuf) -> Self {
        self.history_dir = Some(dir);
        self
    }

    pub fn history_dir(&self) -> Option<&Path> {
        self.history_dir.as_deref()
    }

    /// 这个部署正在执行的那一次的 ID
    fn running_run(&self, deploy_id: &str) -> Option<String> {
        self.runs.lock().ok()?.get(deploy_id).map(|r| r.run_id.clone())
    }

    fn scan(dir: &Path, builtin: bool, out: &mut Vec<PackEntry>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir() && p.join("pack.toml").is_file()).collect();
        dirs.sort();
        // 按清单里写的 [pack] order 排（小的在前），没写 order 的排在后面、按目录名
        let mut loaded: Vec<(i64, String, PackEntry)> = Vec::new();
        for d in dirs {
            let folder = d.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (order, entry) = match Pack::load(&d) {
                Ok(p) if out.iter().any(|e| e.id == p.meta.id) => {
                    let order = p.meta.order.unwrap_or(i64::MAX);
                    (order, PackEntry { id: format!("{}（{folder}）", p.meta.id), builtin, pack: None, error: Some(format!("包的 id「{}」和已有的包重复，没有加载", p.meta.id)) })
                }
                Ok(p) => {
                    let order = p.meta.order.unwrap_or(i64::MAX);
                    (order, PackEntry { id: p.meta.id.clone(), builtin, pack: Some(p), error: None })
                }
                Err(e) => (i64::MAX, PackEntry { id: folder.clone(), builtin, pack: None, error: Some(e.to_string()) }),
            };
            loaded.push((order, folder, entry));
        }
        loaded.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        out.extend(loaded.into_iter().map(|(_, _, e)| e));
    }

    /// 全部部署包：内置的在前，用户自己放进 `packs/` 的在后
    pub fn packs(&self) -> Vec<PackEntry> {
        let mut out = Vec::new();
        Self::scan(&self.builtin_dir, true, &mut out);
        Self::scan(&self.user_dir, false, &mut out);
        out
    }

    pub fn pack(&self, id: &str) -> AppResult<Arc<Pack>> {
        self.packs()
            .into_iter()
            .find(|e| e.id == id)
            .and_then(|e| e.pack)
            .map(Arc::new)
            .ok_or_else(|| AppError::NotFound(format!("部署包「{id}」（没有安装，或者它的清单有问题）")))
    }

    pub(crate) fn is_running(&self, deploy_id: &str) -> bool {
        self.runs.lock().map(|r| r.contains_key(deploy_id)).unwrap_or(false)
    }

    fn begin(&self, deploy_id: &str, run_id: &str, cancel: CancellationToken) -> AppResult<RunGuard> {
        let mut runs = self.runs.lock().map_err(|_| AppError::Internal("部署任务表锁已损坏".into()))?;
        if runs.contains_key(deploy_id) {
            return Err(AppError::NotStarted("这个部署正在执行另一条命令，等它结束（或先取消）再试".into()));
        }
        runs.insert(deploy_id.to_string(), ActiveRun { run_id: run_id.to_string(), cancel });
        Ok(RunGuard { runs: self.runs.clone(), deploy_id: deploy_id.to_string() })
    }

    /// 取消一次执行；找不到（已经结束）时返回 false
    pub fn cancel(&self, run_id: &str) -> bool {
        let Ok(runs) = self.runs.lock() else { return false };
        match runs.values().find(|r| r.run_id == run_id) {
            Some(r) => {
                r.cancel.cancel();
                true
            }
            None => false,
        }
    }
}

// ---------------- 自动生成的密码 ----------------

/// 按清单里 `generate` 的写法生成一个值：`password:24` / `alnum:8` / `hex:32` / `b64url:16`（16 个随机字节）
pub fn generate_secret(spec: &str) -> AppResult<String> {
    let (kind, len) = spec.split_once(':').ok_or_else(|| AppError::Internal(format!("generate 写法不对：{spec}")))?;
    let len: usize = len.parse().map_err(|_| AppError::Internal(format!("generate 写法不对：{spec}")))?;
    if kind == "b64url" {
        use base64::Engine;
        let mut bytes = vec![0u8; len];
        getrandom::fill(&mut bytes).map_err(|e| AppError::Internal(format!("取不到随机数：{e}")))?;
        return Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes));
    }
    let charset: &[u8] = match kind {
        "hex" => b"0123456789abcdef",
        // 只用字母和数字：各产品的配置文件（XML、YAML、shell、连接串）里都不用转义。
        // 去掉了容易看混的 0 O o 1 l I（密码有时要照着屏幕手敲）
        "password" | "alnum" => b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnpqrstuvwxyz23456789",
        _ => return Err(AppError::Internal(format!("generate 写法不对：{spec}"))),
    };
    // 拒绝采样：直接取模会让前面几个字符出现得更多
    let limit = 256 - (256 % charset.len());
    loop {
        let mut out = String::with_capacity(len);
        let mut buf = [0u8; 64];
        while out.len() < len {
            getrandom::fill(&mut buf).map_err(|e| AppError::Internal(format!("取不到随机数：{e}")))?;
            for &b in &buf {
                if (b as usize) < limit && out.len() < len {
                    out.push(charset[b as usize % charset.len()] as char);
                }
            }
        }
        // password：大写、小写、数字都要有（不少产品有复杂度要求）
        if kind != "password" || (out.bytes().any(|b| b.is_ascii_uppercase()) && out.bytes().any(|b| b.is_ascii_lowercase()) && out.bytes().any(|b| b.is_ascii_digit())) {
            return Ok(out);
        }
    }
}

// ---------------- 保存 ----------------

fn global_param<'a>(pack: &'a Pack, key: &str) -> Option<&'a Param> {
    pack.params.iter().find(|p| p.key == key)
}

/// 新建 / 更新一个部署。`secrets` 是这次填的密码类参数（没填的保持原样）；
/// 标了自动生成、又从没存过的，在这里生成一次，之后保持不变
pub fn save(state: &AppState, mgr: &DeployManager, id: Option<&str>, mut input: DeploymentInput, secrets: &BTreeMap<String, String>) -> AppResult<Deployment> {
    if id.is_some_and(|id| mgr.is_running(id)) {
        return Err(AppError::Invalid("这个部署正在执行命令，等它结束再修改".into()));
    }
    let pack = mgr.pack(&input.pack_id)?;
    // 名字不用手动起：空着就按部署类型（包的名称）来，重名时 store 会自动加编号
    if input.name.trim().is_empty() {
        input.name = pack.meta.name.clone();
    }
    if input.project.trim().is_empty() {
        input.project = crate::store::deploy::default_project();
    }
    let mut errs = Vec::new();
    // 部署方式：包得认；单节点 / 单机集群只挑一台服务器，角色和字段照包里的预设来（用户填的不算）
    if !pack.has_layout(&input.layout) {
        errs.push(format!("部署包「{}」不支持部署方式 {}", pack.meta.name, input.layout));
    }
    if let Some(layout) = pack.layout(&input.layout).filter(|l| !l.nodes.is_empty()) {
        if input.nodes.len() > 1 {
            errs.push(format!("「{}」只用一台服务器，现在选了 {} 台", layout.label, input.nodes.len()));
        }
        // 存下来的只是「哪台服务器」；上面装什么由预设决定（执行时展开）。这里记下角色只为了列表里看着明白
        if let Some(node) = input.nodes.first_mut() {
            let mut roles: Vec<String> = Vec::new();
            for r in layout.nodes.iter().flat_map(|n| &n.roles) {
                if !roles.contains(r) {
                    roles.push(r.clone());
                }
            }
            node.roles = roles;
            node.fields = if layout.nodes.len() == 1 { layout.nodes[0].fields.clone() } else { BTreeMap::new() };
        }
        // 这种方式下固定的参数不存（执行时以包里的为准）：以后包里改了固定值，老部署跟着走
        input.params.retain(|k, _| !layout.params.contains_key(k));
    }
    // 包改过之后老部署里会留着已经删掉 / 挪到命令上的参数名：这里丢掉，不报错（不然这个部署再也存不了）
    pack.prune_params(&mut input.params);
    for (k, v) in &input.params {
        match pack.any_param(k) {
            Some(p) if p.kind == ParamKind::Password => errs.push(format!("「{}」是密码，不能当普通参数保存", p.label)),
            Some(p) if !v.is_empty() => errs.extend(pack::check_value(p, v).err().map(|e| format!("「{}」{e}", p.label))),
            Some(_) => {}
            None => {}
        }
    }
    for (k, v) in secrets {
        match global_param(&pack, k) {
            Some(p) if p.kind == ParamKind::Password => {
                if !v.is_empty() {
                    errs.extend(pack::check_value(p, v).err().map(|e| format!("「{}」{e}", p.label)));
                }
            }
            _ => errs.push(format!("{k} 不是这个包的密码类参数")),
        }
    }
    let mut seen = HashSet::new();
    for n in &input.nodes {
        if !seen.insert(n.conn_id.as_str()) {
            errs.push("同一台服务器选了两次；一台服务器担任多个角色时，在同一行里勾多个角色".into());
        }
        match state.store()?.get_connection(&n.conn_id) {
            Ok(c) if c.kind != ConnectionKind::Ssh => errs.push(format!("「{}」不是 SSH 连接，不能当节点", c.name)),
            Ok(c) if c.deploy_project.as_deref().is_some_and(|p| p != input.project) => errs.push(format!(
                "「{}」是项目「{}」的服务器，不能用到项目「{}」的部署里",
                c.name,
                c.deploy_project.as_deref().unwrap_or(""),
                input.project
            )),
            Ok(_) => {}
            Err(_) => errs.push("节点清单里有一条连接已经被删除，请把它移出去".into()),
        }
        for r in &n.roles {
            if pack.role(r).is_none() {
                errs.push(format!("这个包没有角色 {r}"));
            }
        }
    }
    if !errs.is_empty() {
        errs.dedup();
        return Err(AppError::Invalid(errs.join("；")));
    }

    // 非密码类的自动生成参数（如集群 ID）：第一次保存时生成，之后沿用
    let old = match id {
        Some(id) => Some(state.store()?.get_deployment(id)?),
        None => None,
    };
    for p in pack.params.iter().filter(|p| p.kind != ParamKind::Password) {
        if let Some(spec) = &p.generate
            && input.params.get(&p.key).is_none_or(|v| v.is_empty())
        {
            let v = match old.as_ref().and_then(|o| o.params.get(&p.key)).filter(|v| !v.is_empty()) {
                Some(v) => v.clone(),
                None => generate_secret(spec)?,
            };
            input.params.insert(p.key.clone(), v);
        }
    }

    let saved = state.store()?.save_deployment(id, &input)?;
    // 这次要写进去的密码：用户填的 + 该自动生成而还没有的。一个都没有就不去碰系统凭据库
    // （没有密码类参数的包——比如「服务器准备」——保存时不该弹钥匙串）
    let mut to_set: Vec<(String, String)> = secrets.iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| (k.clone(), v.clone())).collect();
    for p in pack.params.iter().filter(|p| p.kind == ParamKind::Password) {
        if let Some(spec) = &p.generate
            && !saved.secret_keys.contains(&p.key)
            && secrets.get(&p.key).is_none_or(|v| v.is_empty())
        {
            to_set.push((p.key.clone(), generate_secret(spec)?));
        }
    }
    if !to_set.is_empty() {
        let vault = state.vault()?;
        let store = state.store()?;
        for (k, v) in &to_set {
            store.set_deploy_secret(&vault, &saved.id, k, v)?;
        }
    }
    state.store()?.get_deployment(&saved.id)
}

// ---------------- 准备执行 ----------------

/// 一次执行需要的全部东西（都已经校验过）
pub struct Prepared {
    pub deployment: Deployment,
    pub pack: Arc<Pack>,
    pub nodes: Vec<Node>,
    pub params: Vec<(String, String)>,
    /// 每个节点的跳板链（连接 ID → 第一跳在前、节点自己在最后）
    pub hops: HashMap<String, Vec<HopSpec>>,
    /// 这条命令做成之后要存进部署的密码（「修改账号密码」这类命令，见 `pack::Saves`）
    pub save: Option<SavePlan>,
    /// 节点里有标着「生产环境」的服务器（连接设置里勾的）：哪怕部署本身没标生产，也按生产环境对待
    pub prod_servers: Vec<String>,
}

/// 命令做成之后要存的密码：存到部署的哪个密码参数、值是什么、哪一步做完就存
pub struct SavePlan {
    /// 部署的密码类参数
    pub target: String,
    pub value: Zeroizing<String>,
    /// 这一步做成就存；None = 全部步骤做成才存
    pub after: Option<String>,
}

/// 把密码存进部署（`run` 给的是写配置库的；集成测试可以给别的）
pub type Saver<'a> = &'a (dyn Fn(&str, &str) -> AppResult<()> + Send + Sync);

/// 引擎自己加的一步：把新密码存进部署
pub const SAVE_STEP: &str = "save-secret";

/// 读出部署、解密密码、把节点清单对到连接上，并做全部校验。`command` 为 None 时只查部署本身。
/// 有问题时把所有问题一次列出来
/// 交给节点脚本的环境变量：Qimen 用什么方式登录这台服务器
const NODE_AUTH: &str = "QIMEN_NODE_AUTH";
/// 这台服务器对外的地址（外网）：没填时就是连接的主机地址。见 `DeployNode::public_address`
const PUBLIC_HOST: &str = "QIMEN_PUBLIC_HOST";

pub fn prepare(state: &AppState, mgr: &DeployManager, deploy_id: &str, command: Option<&str>, command_params: &BTreeMap<String, String>) -> AppResult<Prepared> {
    prepare_how(state, mgr, deploy_id, command, command_params, true)
}

/// 这个部署现在能不能执行命令（问题一次列全）。**不读任何保存的密码**：打开部署页面就会调它，
/// 不能因此弹出系统钥匙串的授权框。保存的密码当作「有值」，它们的格式在保存时已经查过
pub fn check(state: &AppState, mgr: &DeployManager, deploy_id: &str) -> AppResult<()> {
    prepare_how(state, mgr, deploy_id, None, &BTreeMap::new(), false).map(|_| ())
}

/// `secrets = false`：只做检查，不解密部署的密码、不读连接保存的密码（返回的东西不能拿去执行）
fn prepare_how(state: &AppState, mgr: &DeployManager, deploy_id: &str, command: Option<&str>, command_params: &BTreeMap<String, String>, secrets: bool) -> AppResult<Prepared> {
    let deployment = state.store()?.get_deployment(deploy_id)?;
    let pack = mgr.pack(&deployment.pack_id)?;
    let cmd = match command {
        Some(c) => Some(pack.command(c).ok_or_else(|| AppError::NotFound(format!("这个包没有命令 {c}")))?),
        None => None,
    };
    if let Some(c) = cmd.filter(|c| !c.layouts.is_empty() && !c.layouts.contains(&deployment.layout)) {
        return Err(AppError::Invalid(format!("这种部署方式下没有「{}」这条命令", c.label)));
    }
    let mut errs = Vec::new();

    // 参数：保存的 + 解密的密码 + 这条命令自己的
    let mut input = deployment.params.clone();
    // 没有保存过密码的部署不用碰系统凭据库
    if secrets && !deployment.secret_keys.is_empty() {
        let vault = state.vault()?;
        let store = state.store()?;
        for k in &deployment.secret_keys {
            if let Some(v) = store.get_deploy_secret(&vault, deploy_id, k)? {
                input.insert(k.clone(), v.to_string());
            }
        }
    }
    // 包升级后新加的「留空自动生成」的密码（如 EMQX 后来才有的 MQTT 连接密码）：老部署里还没有。
    // 真要执行时现生成一个并存进部署（和新建部署时一样，只生成这一次）；只做检查时当作有值，不碰凭据库
    let missing: Vec<&Param> = pack
        .params
        .iter()
        .filter(|p| p.kind == ParamKind::Password && p.generate.is_some() && !deployment.secret_keys.contains(&p.key))
        .filter(|p| p.layouts.is_empty() || p.layouts.contains(&deployment.layout))
        .collect();
    if secrets && !missing.is_empty() {
        let vault = state.vault()?;
        let store = state.store()?;
        for p in &missing {
            let v = generate_secret(p.generate.as_deref().unwrap_or("password:24"))?;
            store.set_deploy_secret(&vault, deploy_id, &p.key, &v)?;
            input.insert(p.key.clone(), v);
        }
    }
    // 只做检查时：保存的密码不拿出来，当作有值
    let held: HashSet<String> = if secrets { HashSet::new() } else { deployment.secret_keys.iter().cloned().chain(missing.iter().map(|p| p.key.clone())).collect() };
    // 包升级后去掉的参数不算错，直接忽略
    input.retain(|k, _| global_param(&pack, k).is_some());
    for (k, v) in command_params {
        match cmd.and_then(|c| c.params.iter().find(|p| &p.key == k)) {
            Some(_) => {
                input.insert(k.clone(), v.clone());
            }
            None => errs.push(format!("这条命令没有参数 {k}")),
        }
    }
    // 这种部署方式下固定的参数：以包里写的为准
    let layout = pack.layout(&deployment.layout);
    if !pack.has_layout(&deployment.layout) {
        errs.push(format!("部署包「{}」现在不支持这个部署当初选的部署方式（{}）", pack.meta.name, deployment.layout));
    }
    if let Some(l) = layout {
        for (k, v) in &l.params {
            input.insert(k.clone(), v.clone());
        }
    }
    let mut params = match pack.resolve_params_without(command, &input, &held) {
        Ok(p) => p,
        Err(e) => {
            errs.extend(e);
            Vec::new()
        }
    };
    // 这条命令要的设置一项都没填：不执行（跑一遍什么都不做、还显示成功，用户会以为做了）
    if let Some(c) = cmd
        && let Some(msg) = pack.unmet_needs(&c.id, &params)
    {
        errs.push(msg);
    }
    // 这条命令只在某些参数取特定值时才能做（如「发布网站文件」只给静态网站）：不是就在连服务器之前拒绝，
    // 不能先传几百 MB 文件再说用不上
    if let Some(c) = cmd
        && !params.is_empty()
        && let Some(msg) = pack.unmet_requires(&c.id, &params)
    {
        errs.push(msg);
    }
    // 做成之后要存下来的密码（修改账号密码）：留空就按目标密码的规则现生成一个；格式按目标密码的要求查
    let mut save = None;
    if let Some(c) = cmd
        && let Some(sv) = &c.saves
        && let Some(target) = c.save_target(command_params)
        && let Some(tp) = global_param(&pack, target)
        && let Some(slot) = params.iter_mut().find(|(k, _)| k == &sv.param)
    {
        if slot.1.is_empty() {
            slot.1 = generate_secret(tp.generate.as_deref().unwrap_or("password:24"))?;
        }
        match pack::check_value(tp, &slot.1) {
            Ok(()) => save = Some(SavePlan { target: target.to_string(), value: Zeroizing::new(slot.1.clone()), after: sv.after.clone() }),
            Err(e) => errs.push(format!("新密码{e}（要符合「{}」的要求）", tp.label)),
        }
    }
    // 告诉节点脚本这是哪种部署方式（single / local / cluster）
    params.push(("QIMEN_LAYOUT".to_string(), deployment.layout.clone()));

    // 这条命令要上传的文件：本机上得有，而且是个普通文件（没选的不查，那一步会跳过）
    if let Some(c) = cmd {
        for key in c.steps.iter().filter_map(|sid| pack.step(sid)).filter_map(|s| s.file.as_deref()) {
            let Some((_, path)) = params.iter().find(|(k, v)| k == key && !v.is_empty()) else { continue };
            // 节点上已有的文件：在不在要到节点上才知道（复制那一步会说）
            if pack::server_file(path).is_some() {
                continue;
            }
            let label = pack.params.iter().chain(&c.params).find(|p| p.key == key).map_or(key, |p| p.label.as_str());
            match std::fs::metadata(path) {
                Ok(m) if m.is_file() => {}
                Ok(_) => errs.push(format!("「{label}」选的不是一个文件：{path}")),
                Err(_) => errs.push(format!("「{label}」选的文件在这台电脑上找不到了：{path}")),
            }
        }
    }

    // 节点
    let mut nodes = Vec::new();
    let mut hops = HashMap::new();
    let mut prod_servers = Vec::new();
    for n in &deployment.nodes {
        let conn = match state.store()?.get_connection(&n.conn_id) {
            Ok(c) => c,
            Err(_) => {
                errs.push("节点清单里有一条连接已经被删除，请编辑部署把它移出去".into());
                continue;
            }
        };
        if conn.kind != ConnectionKind::Ssh {
            errs.push(format!("「{}」不是 SSH 连接，不能当节点", conn.name));
            continue;
        }
        // 部署服务器绑定在项目上：别的项目的服务器不能拿来用（部署挪了项目、服务器没跟着挪的）
        if let Some(p) = conn.deploy_project.as_deref().filter(|p| *p != deployment.project) {
            errs.push(format!("「{}」是项目「{p}」的服务器，这套部署在项目「{}」里，不能用它", conn.name, deployment.project));
            continue;
        }
        if conn.env == Env::Prod {
            prod_servers.push(conn.name.clone());
        }
        let host = n.address.as_deref().map(str::trim).filter(|a| !a.is_empty()).unwrap_or(conn.host.trim()).to_string();
        if host.is_empty() || host.chars().any(|c| c.is_whitespace()) {
            errs.push(format!("「{}」的地址不能为空，也不能含空白", conn.name));
            continue;
        }
        let public = n.public_address.as_deref().map(str::trim).filter(|a| !a.is_empty()).unwrap_or(conn.host.trim()).to_string();
        if public.chars().any(|c| c.is_whitespace()) {
            errs.push(format!("「{}」的外网地址不能含空白", conn.name));
            continue;
        }
        let chain = if secrets { resolve_chain(state, &n.conn_id) } else { check_chain(state, &n.conn_id).map(|()| Vec::new()) };
        match chain {
            Ok(chain) => {
                hops.insert(n.conn_id.clone(), chain);
            }
            Err(e) => {
                errs.push(format!("「{}」：{e}", conn.name));
                continue;
            }
        }
        nodes.push(Node {
            id: n.conn_id.clone(),
            name: conn.name.clone(),
            host,
            ssh_host: conn.host.trim().to_string(),
            user: conn.username.clone(),
            ssh_port: conn.port.unwrap_or(22),
            sudo: !(conn.username.is_empty() || conn.username == "root"),
            roles: n.roles.clone(),
            fields: n.fields.clone(),
            // Qimen 用什么方式登录这台服务器（password / key / agent / interactive）：
            // 「禁止密码登录」之前节点脚本要靠它确认 Qimen 不是靠密码进来的
            params: vec![
                (NODE_AUTH.to_string(), conn.options.get("auth").and_then(|v| v.as_str()).filter(|a| !a.is_empty()).unwrap_or("password").to_string()),
                // 对外的地址（外网）：服务之间互相访问一律用上面的 host（内网），只有要给外面的客户端通告地址时才用它
                (PUBLIC_HOST.to_string(), public),
            ],
        });
    }
    // 单节点 / 单机集群：用户挑的那一台服务器，按包里的预设展开成一个或几个节点
    if let Some(l) = layout.filter(|l| !l.nodes.is_empty()) {
        if nodes.len() > 1 {
            errs.push(format!("「{}」只用一台服务器，现在选了 {} 台", l.label, nodes.len()));
        }
        // 参数没解析出来时（上面已经报过错）展开不了：先按一个都没有处理，不再多报一条看不懂的
        nodes = match nodes.first() {
            Some(base) if !params.is_empty() => match preset_nodes(l, base, &params) {
                Ok(v) => v,
                Err(e) => {
                    errs.push(e.to_string());
                    Vec::new()
                }
            },
            Some(base) => vec![base.clone()],
            None => Vec::new(),
        };
    }
    let specs: Vec<NodeSpec> = nodes.iter().map(|n| NodeSpec { host: n.host.clone(), roles: n.roles.clone(), fields: n.fields.clone() }).collect();
    errs.extend(pack.check_nodes(&specs));

    if errs.is_empty() {
        Ok(Prepared { deployment, pack, nodes, params, hops, save, prod_servers })
    } else {
        Err(AppError::Invalid(errs.join("\n")))
    }
}

/// 按部署方式的预设，把用户挑的那一台服务器（`base`）展开成节点。
/// 预设了多个节点时，它们都在这一台服务器上：节点 ID 是「连接 ID#序号」，地址和各自的参数取自预设
pub fn preset_nodes(layout: &Layout, base: &Node, params: &[(String, String)]) -> AppResult<Vec<Node>> {
    let many = layout.nodes.len() > 1;
    layout
        .nodes
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let k = i + 1;
            let host = match &p.address {
                Some(a) => substitute(a, params)?.trim().to_string(),
                None => base.host.clone(),
            };
            if host.is_empty() || host.chars().any(|c| c.is_whitespace()) {
                return Err(AppError::Invalid(format!("「{}」第 {k} 个节点的地址不能为空，也不能含空白", layout.label)));
            }
            let mut overrides = p.params.iter().map(|(key, v)| Ok((key.clone(), substitute(v, params)?))).collect::<AppResult<Vec<_>>>()?;
            // 节点所在的服务器对外的地址：单机集群里节点自己的地址是内部的，要对外通告时（Kafka 给外面的客户端用的监听）得用这个。
            // 外面的客户端连的是服务器的外网地址（没填就是连接的主机地址）
            let public = base.params.iter().find(|(key, _)| key == PUBLIC_HOST).map(|(_, v)| v.clone()).unwrap_or_else(|| base.host.clone());
            overrides.push(("QIMEN_SERVER_HOST".to_string(), public));
            overrides.extend(base.params.iter().filter(|(key, _)| key == NODE_AUTH || key == PUBLIC_HOST).cloned());
            Ok(Node {
                id: if many { format!("{}#{k}", base.id) } else { base.id.clone() },
                name: if many { format!("{} #{k}", base.name) } else { base.name.clone() },
                host,
                ssh_host: base.ssh_host.clone(),
                user: base.user.clone(),
                ssh_port: base.ssh_port,
                sudo: base.sudo,
                roles: p.roles.clone(),
                fields: p.fields.clone(),
                params: overrides,
            })
        })
        .collect()
}

// ---------------- 和别的部署撞不撞 ----------------

/// 一套部署在各台服务器上占着什么。不解密密码、不连服务器；没填全的草稿能算多少算多少，算不了就是空的
fn holdings_of(state: &AppState, mgr: &DeployManager, d: &Deployment) -> Vec<claims::Held> {
    let Ok(pack) = mgr.pack(&d.pack_id) else { return Vec::new() };
    if pack.claims.is_empty() {
        return Vec::new();
    }
    let layout = pack.layout(&d.layout);
    // 参数：这种部署方式固定的 > 保存的 > 清单里的默认值
    let mut params: Vec<(String, String)> = pack
        .params
        .iter()
        .filter(|p| !matches!(p.kind, ParamKind::Password | ParamKind::File))
        .map(|p| {
            let v = layout.and_then(|l| l.params.get(&p.key)).or_else(|| d.params.get(&p.key).filter(|v| !v.is_empty())).or(p.default.as_ref()).cloned().unwrap_or_default();
            (p.key.clone(), v)
        })
        .collect();
    params.push(("QIMEN_LAYOUT".to_string(), d.layout.clone()));
    let Ok(store) = state.store() else { return Vec::new() };
    let mut nodes: Vec<Node> = d
        .nodes
        .iter()
        .filter_map(|n| {
            let conn = store.get_connection(&n.conn_id).ok()?;
            let host = n.address.as_deref().map(str::trim).filter(|a| !a.is_empty()).unwrap_or(conn.host.trim()).to_string();
            Some(Node { id: n.conn_id.clone(), name: conn.name, host, ssh_host: conn.host.clone(), user: conn.username.clone(), ssh_port: conn.port.unwrap_or(22), sudo: false, roles: n.roles.clone(), fields: n.fields.clone(), params: Vec::new() })
        })
        .collect();
    drop(store);
    if let Some(l) = layout.filter(|l| !l.nodes.is_empty()) {
        nodes = match nodes.first() {
            Some(base) => preset_nodes(l, base, &params).unwrap_or_default(),
            None => Vec::new(),
        };
    }
    claims::holdings(&pack, &d.layout, &nodes, &params)
}

/// 这套部署和同一台服务器上别的部署（以及它自己放在同一台服务器上的几个节点之间）撞在哪。空 = 不撞。
/// 只看 Qimen 里保存的部署；服务器上别的程序占着什么，由各包「检查每台节点」那一步去查
pub fn conflicts(state: &AppState, mgr: &DeployManager, deploy_id: &str) -> AppResult<Vec<String>> {
    let all = state.store()?.list_deployments()?;
    let Some(me) = all.iter().find(|d| d.id == deploy_id) else { return Err(AppError::NotFound("部署（可能已被删除）".into())) };
    let mine = holdings_of(state, mgr, me);
    if mine.is_empty() {
        return Ok(Vec::new());
    }
    let others: BTreeMap<String, Vec<claims::Held>> = all.iter().filter(|d| d.id != deploy_id).map(|d| (d.name.clone(), holdings_of(state, mgr, d))).filter(|(_, h)| !h.is_empty()).collect();
    Ok(claims::conflicts(&mine, &others))
}

// ---------------- 执行 ----------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunRequest {
    pub deploy_id: String,
    /// 由前端生成：它要先开始监听事件，再发起执行
    pub run_id: String,
    pub command: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// 跳过滚动步骤开始前的整体检查
    #[serde(default)]
    pub force: bool,
    /// 危险命令：用户已经在确认框里点了继续
    #[serde(default)]
    pub confirmed: bool,
}

/// 执行一条命令，直到跑完 / 失败 / 被取消。过程经 `emit` 送出
pub async fn run(state: &AppState, mgr: &DeployManager, known_hosts: Arc<KnownHosts>, asker: Arc<dyn Asker>, req: RunRequest, emit: Emit) -> AppResult<()> {
    // 到真正开始（连接节点）之前出的错——参数不对、包不在了、文件找不到——都算「没有执行」（`NotStarted`）：
    // 界面把原因显示在命令的对话框里，填的东西留着；不顶掉上一次执行的输出，也不记成一次失败
    let prepared = prepare(state, mgr, &req.deploy_id, Some(&req.command), &req.params).map_err(not_started)?;
    let command = prepared.pack.command(&req.command).expect("prepare 已经确认过命令存在");
    // 部署标着生产，或者用到的服务器在连接设置里标着生产，都算
    let prod = prepared.deployment.prod || !prepared.prod_servers.is_empty();
    if !req.confirmed {
        // 要用户先确认的几种情况：危险命令；安装类的命令和同一台服务器上别的部署撞了；生产环境上的安装类命令
        let mut ask: Vec<String> = Vec::new();
        if command.check_conflicts {
            let clash = conflicts(state, mgr, &req.deploy_id).map_err(not_started)?;
            if !clash.is_empty() {
                ask.push(format!("和 Qimen 里别的部署撞了，装上去多半会互相打架：\n{}\n\n建议先取消，编辑部署把端口 / 目录错开。确认不要紧（比如那套部署已经不用了）再继续。", clash.iter().map(|c| format!("· {c}")).collect::<Vec<_>>().join("\n")));
            }
        }
        if command.danger {
            ask.push(command.confirm.clone().unwrap_or_else(|| format!("确认执行「{}」？", command.label)));
        } else if command.check_conflicts && prod && ask.is_empty() {
            // 生产环境上的「安装」这类命令一点就跑几十步：手滑点到也先问一句（不是生产环境的照旧直接做）
            ask.push(if prepared.deployment.prod {
                format!("这套部署标着「生产环境」。确认执行「{}」？", command.label)
            } else {
                format!("{} 在连接设置里标着「生产环境」。确认执行「{}」？", prepared.prod_servers.join("、"), command.label)
            });
        }
        if !ask.is_empty() {
            let prefix = if prod { "【生产环境】" } else { "" };
            return Err(AppError::NeedsConfirm(format!("{prefix}{}（{}）\n\n{}", prepared.deployment.name, servers_text(&prepared.nodes), ask.join("\n\n"))));
        }
    }
    let deploy_id = req.deploy_id.clone();
    let saver = move |key: &str, value: &str| -> AppResult<()> {
        let vault = state.vault()?;
        state.store()?.set_deploy_secret(&vault, &deploy_id, key, value)
    };
    execute_saving(mgr, known_hosts, asker, prepared, &req, emit, Some(&saver)).await
}

/// 还没开始就被拒绝的错误统一成 `NotStarted`（要用户确认、已取消的原样留着）
fn not_started(e: AppError) -> AppError {
    match e {
        AppError::NeedsConfirm(_) | AppError::NotStarted(_) | AppError::Cancelled => e,
        other => AppError::NotStarted(other.to_string()),
    }
}

/// 确认框里写明要动的是哪几台服务器（只写「3 台」的话，点「继续」之前没法核对是不是想动的那几台）。
/// 同一台服务器上的几个节点（单机集群）只算一台；多了只列前 4 台
fn servers_text(nodes: &[Node]) -> String {
    let mut seen: Vec<&str> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for n in nodes {
        let conn = runner::conn_of(&n.id);
        if seen.contains(&conn) {
            continue;
        }
        seen.push(conn);
        // 「连接名 #序号」只留连接名；后面带上实际连的账号和地址——名字起得像，地址才是核对的依据
        let name = if runner::instance_of(&n.id).is_some() { n.name.rsplit_once(" #").map_or(n.name.as_str(), |(a, _)| a) } else { n.name.as_str() };
        let user = if n.user.is_empty() { String::new() } else { format!("{}@", n.user) };
        let port = if n.ssh_port == 22 { String::new() } else { format!(":{}", n.ssh_port) };
        if n.ssh_host.is_empty() { names.push(name.to_string()); } else { names.push(format!("{name}（{user}{}{port}）", n.ssh_host)); }
    }
    let shown = names.iter().take(4).cloned().collect::<Vec<_>>().join("、");
    format!("{} 台服务器：{shown}{}", names.len(), if names.len() > 4 { " 等" } else { "" })
}

/// sudo 密码最多试几次（记住的、保存的登录密码、用户现输的都算）：再多，服务器可能把这个账号锁住
const SUDO_TRIES: usize = 3;

/// 登录的账号不是 root：问清它的 sudo 怎么过。
///
/// 免密的直接用。要密码的按顺序试：这次运行期间记住的 → 连接里保存的登录密码（sudo 密码通常就是它）→ 问用户。
/// 每个密码先用一条只执行 `true` 的命令验过才用——带着错的密码去跑脚本，sudo 会把脚本的头几行当成重输的密码吃掉。
/// 密码只在内存里，经标准输入交给 sudo
async fn resolve_sudo(mgr: &DeployManager, link: &Link, hop: &HopSpec, conn_id: &str, asker: &Arc<dyn Asker>, session: &str, cancel: &CancellationToken) -> AppResult<Sudo> {
    match transport::sudo_probe(link, cancel).await? {
        SudoProbe::NoPassword => return Ok(Sudo::NoPassword),
        SudoProbe::Unavailable(why) => return Err(AppError::Ssh(why)),
        SudoProbe::NeedsPassword => {}
    }
    // 现成的候选，后面的先试（pop）
    let mut ready: Vec<Arc<zeroize::Zeroizing<String>>> = Vec::new();
    let saved = match &hop.auth {
        AuthSpec::Password { saved } => saved.clone(),
        AuthSpec::Interactive { saved_password } => saved_password.clone(),
        _ => None,
    };
    if let Some(p) = saved.filter(|p| !p.is_empty()) {
        ready.push(Arc::new(p));
    }
    if let Some(p) = mgr.sudo_cached(conn_id) {
        ready.retain(|r| r.as_str() != p.as_str());
        ready.push(p);
    }
    let (mut tries, mut retry) = (0usize, false);
    loop {
        let (password, remember, typed) = match ready.pop() {
            Some(p) => (p, false, false),
            None => match asker.ask(session, Prompt::Sudo { host: hop.host.clone(), username: hop.username.clone(), retry }).await? {
                Answer::Text { value, remember } => (Arc::new(value), remember, true),
                _ => return Err(AppError::Cancelled),
            },
        };
        tries += 1;
        match transport::sudo_check(link, &password, cancel).await? {
            SudoCheck::Ok => {
                if remember {
                    mgr.sudo_remember(conn_id, password.clone());
                }
                return Ok(Sudo::Password(password));
            }
            SudoCheck::WrongPassword => {
                mgr.sudo_forget(conn_id);
                if tries >= SUDO_TRIES {
                    return Err(AppError::AuthFailed(format!("sudo 密码试了 {SUDO_TRIES} 次都不对，先停下（再试下去服务器可能把这个账号锁住）")));
                }
                retry = typed;
            }
            SudoCheck::Refused(why) => return Err(AppError::Ssh(why)),
        }
    }
}

/// 一个可选的值
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ParamOption {
    pub value: String,
    pub label: String,
    /// 哪几台服务器上没有这个值（几台一起做时；选了它，那几台上会失败，所以界面上不让选）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

/// 几台服务器各自问到的选项合成一份：都有的排前面；只有部分服务器有的排后面并记下缺它的是谁。
/// 说明用第一台有这个值的服务器给的
pub fn merge_options(per_node: Vec<(String, Vec<ParamOption>)>) -> Vec<ParamOption> {
    let mut out: Vec<ParamOption> = Vec::new();
    for (_, options) in &per_node {
        for o in options {
            if !out.iter().any(|x| x.value == o.value) {
                let missing = per_node.iter().filter(|(_, os)| !os.iter().any(|x| x.value == o.value)).map(|(name, _)| name.clone()).collect();
                out.push(ParamOption { missing, ..o.clone() });
            }
        }
    }
    out.sort_by_key(|o| !o.missing.is_empty());
    out.truncate(200);
    out
}

/// 把「值<TAB>说明」的输出整理成选项。没有 TAB 的行整行当值；空行不要；最多 200 项
pub fn parse_options(lines: &[String]) -> Vec<ParamOption> {
    let mut out: Vec<ParamOption> = Vec::new();
    for line in lines {
        let line = line.trim_end_matches('\r');
        let (value, label) = match line.split_once('\t') {
            Some((v, l)) => (v.trim(), l.trim()),
            None => (line.trim(), line.trim()),
        };
        if value.is_empty() || out.iter().any(|o| o.value == value) {
            continue;
        }
        out.push(ParamOption { value: value.to_string(), label: if label.is_empty() { value.to_string() } else { label.to_string() }, missing: Vec::new() });
        if out.len() >= 200 {
            break;
        }
    }
    out
}

/// 某条命令的某个参数有哪些值可选：到每一台目标服务器上执行清单里指定的那个（只读的）步骤去问。
/// 不算一次「执行」：不进执行记录、不占着部署。几台服务器时逐台问、合成一份（见 `merge_options`）：
/// 命令是在每一台上各做一遍的，只有每一台都有的值才选得
pub async fn param_options_on(mgr: &DeployManager, known_hosts: Arc<KnownHosts>, asker: Arc<dyn Asker>, prepared: Prepared, command: &str, key: &str, session: &str) -> AppResult<Vec<ParamOption>> {
    let pack = prepared.pack.clone();
    let cmd = pack.command(command).ok_or_else(|| AppError::NotFound(format!("命令「{command}」")))?;
    let param = cmd.params.iter().find(|p| p.key == key).ok_or_else(|| AppError::NotFound(format!("参数「{key}」")))?;
    let step = param.options_from.as_deref().and_then(|sid| pack.step(sid)).ok_or_else(|| AppError::Invalid(format!("「{}」的选项不是从服务器上取的", param.label)))?;
    // 同一台服务器上预设了几个节点的，问一次就够
    let mut targets: Vec<Node> = Vec::new();
    for n in prepared.nodes.iter().filter(|n| step.on.is_empty() || n.roles.iter().any(|r| step.on.contains(r))) {
        if !targets.iter().any(|t| conn_of(&t.id) == conn_of(&n.id)) {
            targets.push(n.clone());
        }
    }
    if targets.is_empty() {
        return Err(AppError::Invalid("这个部署里还没有服务器".into()));
    }
    let mut per_node = Vec::new();
    for node in targets {
        let lines = capture_on(mgr, known_hosts.clone(), asker.clone(), &prepared, step, &node, session).await?;
        per_node.push((node.name.clone(), parse_options(&lines)));
    }
    Ok(merge_options(per_node))
}

/// 连上一台服务器、执行一个只读步骤、把标准输出收回来、断开
async fn capture_on(mgr: &DeployManager, known_hosts: Arc<KnownHosts>, asker: Arc<dyn Asker>, prepared: &Prepared, step: &Step, node: &Node, session: &str) -> AppResult<Vec<String>> {
    let pack = prepared.pack.clone();
    let node = node.clone();
    let cancel = CancellationToken::new();
    let conn_id = conn_of(&node.id).to_string();
    let hops = prepared.hops.get(&conn_id).ok_or_else(|| AppError::Internal("节点没有连接信息".into()))?;
    let ctx = ConnectCtx { session_id: session.to_string(), forwarded: None, known_hosts, asker: asker.clone(), save_secret: None, progress: Arc::new(|_: String| {}) };
    let link = Arc::new(connect_chain(hops, &ctx).await.map_err(|e| match e {
        AppError::Cancelled => AppError::Cancelled,
        e => AppError::Ssh(format!("连不上 {}：{e}", node.name)),
    })?);
    let outcome = async {
        let mut sudos = HashMap::new();
        if node.sudo {
            let hop = hops.last().ok_or_else(|| AppError::Internal("节点没有连接信息".into()))?;
            let sudo = resolve_sudo(mgr, &link, hop, &conn_id, &asker, session, &cancel).await.map_err(|e| match e {
                AppError::Cancelled => AppError::Cancelled,
                e => AppError::Ssh(format!("{} 上拿不到 root 权限：{e}", node.name)),
            })?;
            sudos.insert(conn_id.clone(), sudo);
        }
        let l = link.clone();
        let connector: Connector = Arc::new(move |_: Node| {
            let l = l.clone();
            async move { Ok(l) }.boxed()
        });
        let run = Run { pack: pack.clone(), nodes: prepared.nodes.clone(), params: prepared.params.clone(), force: false, connector, sudos: Arc::new(sudos), cancel: cancel.clone(), emit: Arc::new(|_| {}), collected: Default::default() };
        run.capture(step, &node).await
    }
    .await;
    link.disconnect().await;
    outcome
}

/// 连接节点并执行（参数、节点都已经校验过，危险命令也已经确认过）
#[cfg(test)]
pub async fn execute(mgr: &DeployManager, known_hosts: Arc<KnownHosts>, asker: Arc<dyn Asker>, prepared: Prepared, req: &RunRequest, emit: Emit) -> AppResult<()> {
    execute_saving(mgr, known_hosts, asker, prepared, req, emit, None).await
}

/// 同 `execute`；命令带着「做成之后要存的密码」时，到点调 `saver` 把它存进部署。
///
/// 先后顺序是这件事的要害：**服务里改成了才存**（没改成就存，Qimen 里的密码和服务对不上，之后每条命令都登录不了）；
/// 清单写了 `after` 的，那一步做成当场就存，后面的步骤（重新生成配置、重启）拿到的已经是新密码——
/// 这些步骤再失败，密码也已经是新的了，报错里要说清楚
pub async fn execute_saving(mgr: &DeployManager, known_hosts: Arc<KnownHosts>, asker: Arc<dyn Asker>, prepared: Prepared, req: &RunRequest, emit: Emit, saver: Option<Saver<'_>>) -> AppResult<()> {
    let cancel = CancellationToken::new();
    let _guard = mgr.begin(&req.deploy_id, &req.run_id, cancel.clone()).map_err(not_started)?;

    // 执行记录：送给界面的每个事件同时记到本机文件里。先统一打码，文件和界面拿到的是同一份
    // 这张表执行中还会加东西：连上节点后问到的 sudo 密码也要打码
    let secrets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new({
        let keys = prepared.pack.secret_keys();
        let mut v: Vec<String> = prepared.params.iter().filter(|(k, v)| keys.contains(k.as_str()) && !v.is_empty()).map(|(_, v)| v.clone()).collect();
        v.sort_by_key(|s| std::cmp::Reverse(s.len()));
        v
    }));
    let recorder = Arc::new(history::Recorder::start(
        mgr.history_dir(),
        &history::Meta {
            run_id: req.run_id.clone(),
            deploy_id: req.deploy_id.clone(),
            deployment: prepared.deployment.name.clone(),
            pack: prepared.pack.meta.id.clone(),
            pack_version: prepared.pack.meta.version.clone(),
            command: req.command.clone(),
            label: prepared.pack.command(&req.command).map(|c| c.label.clone()).unwrap_or_else(|| req.command.clone()),
            force: req.force,
            nodes: prepared.nodes.iter().map(|n| history::MetaNode { id: n.id.clone(), name: n.name.clone(), host: n.host.clone() }).collect(),
            started_at: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0),
        },
    ));
    let emit: Emit = {
        let (inner, rec, secrets) = (emit, recorder.clone(), secrets.clone());
        Arc::new(move |e| {
            let e = history::sanitize(e, &secrets.lock().map(|s| s.clone()).unwrap_or_default());
            rec.event(&e);
            inner(e)
        })
    };
    tracing::info!(deployment = %prepared.deployment.name, pack = %prepared.pack.meta.id, command = %req.command, nodes = prepared.nodes.len(), force = req.force, "开始执行部署命令");

    // 先把所有节点连上，一台一台来：指纹确认、密码这类提问不会同时弹出一堆；
    // 有一台连不上就什么都不做（不会出现「前几台改了、后几台没改」）
    let mut links: HashMap<String, Arc<Link>> = HashMap::new();
    let outcome = async {
        // 每台服务器的 sudo 怎么过（登录账号是 root 的不在表里）
        let mut sudos: HashMap<String, Sudo> = HashMap::new();
        emit(Event::StepStart { step: CONNECT_STEP.into(), label: "连接节点".into(), nodes: prepared.nodes.iter().map(|n| n.id.clone()).collect() });
        for (i, node) in prepared.nodes.iter().enumerate() {
            let report = |state, message| emit(Event::Node { step: CONNECT_STEP.into(), node: node.id.clone(), state, message });
            report(NodeState::Running, None);
            let ctx = ConnectCtx {
                session_id: format!("deploy-{}", req.run_id),
                forwarded: None,
                known_hosts: known_hosts.clone(),
                asker: asker.clone(),
                save_secret: None,
                progress: Arc::new(|_: String| {}),
            };
            // 同一台服务器上的几个节点共用一条连接
            let shared = prepared.nodes[..i].iter().find(|n| conn_of(&n.id) == conn_of(&node.id)).and_then(|n| links.get(&n.id).cloned());
            let connected = match shared {
                Some(link) => Ok(link),
                None => tokio::select! {
                    _ = cancel.cancelled() => Err(AppError::Cancelled),
                    r = connect_chain(&prepared.hops[conn_of(&node.id)], &ctx) => r.map(Arc::new),
                },
            };
            // 这一台没过：后面的都不做了。`what` 是报错的开头（连不上 / 连上了但 sudo 过不去）
            let give_up = |e: AppError, what: String| {
                report(NodeState::Failed, Some(e.to_string()));
                for rest in &prepared.nodes[i + 1..] {
                    emit(Event::Node { step: CONNECT_STEP.into(), node: rest.id.clone(), state: NodeState::Skipped, message: None });
                }
                let err = match e {
                    AppError::Cancelled => AppError::Cancelled,
                    e => AppError::Ssh(format!("{what}：{e}。还没有在任何节点上执行操作")),
                };
                emit(Event::StepEnd { step: CONNECT_STEP.into(), ok: false, message: Some(err.to_string()) });
                err
            };
            let link = match connected {
                Ok(link) => link,
                Err(e) => return Err(give_up(e, format!("连不上 {}", node.name))),
            };
            // 先登记：后面不管成不成，结束时都要断开它
            links.insert(node.id.clone(), link.clone());
            // 登录的不是 root：现在就问清 sudo 要不要密码、密码对不对，别等脚本跑到一半才发现
            let conn_id = conn_of(&node.id);
            if node.sudo && !sudos.contains_key(conn_id) {
                let Some(hop) = prepared.hops[conn_id].last() else { return Err(give_up(AppError::Internal("节点没有连接信息".into()), node.name.clone())) };
                match resolve_sudo(mgr, &link, hop, conn_id, &asker, &format!("deploy-{}", req.run_id), &cancel).await {
                    Ok(sudo) => {
                        if let (Sudo::Password(p), Ok(mut all)) = (&sudo, secrets.lock()) {
                            all.push(p.as_str().to_string());
                            all.sort_by_key(|s| std::cmp::Reverse(s.len()));
                        }
                        sudos.insert(conn_id.to_string(), sudo);
                    }
                    Err(e) => return Err(give_up(e, format!("{} 上拿不到 root 权限", node.name))),
                }
            }
            report(NodeState::Ok, None);
        }
        emit(Event::StepEnd { step: CONNECT_STEP.into(), ok: true, message: None });

        let table = Arc::new(links.clone());
        let connector: Connector = Arc::new(move |node: Node| {
            let table = table.clone();
            async move { table.get(&node.id).cloned().ok_or_else(|| AppError::Internal(format!("节点 {} 没有连接", node.name))) }.boxed()
        });
        let run = Run { pack: prepared.pack.clone(), nodes: prepared.nodes.clone(), params: prepared.params.clone(), force: req.force, connector, sudos: Arc::new(sudos), cancel: cancel.clone(), emit: emit.clone(), collected: Default::default() };
        let Some(plan) = &prepared.save else { return run.run_command(&req.command).await };
        let label = prepared.pack.params.iter().find(|p| p.key == plan.target).map_or(plan.target.as_str(), |p| p.label.as_str()).to_string();
        let persist = || -> AppResult<()> {
            emit(Event::StepStart { step: SAVE_STEP.into(), label: format!("把新密码保存到这个部署（{label}）"), nodes: vec![] });
            let r = saver.map_or(Ok(()), |save| save(&plan.target, &plan.value)).map_err(|e| {
                AppError::Internal(format!("服务里的密码已经改成新的了，但没能保存到 Qimen：{e}。Qimen 里存的还是旧密码——修好原因后重新执行这条命令之前，需要先到服务器上把密码改回去，或者编辑部署把「{label}」改成现在的"))
            });
            emit(Event::StepEnd { step: SAVE_STEP.into(), ok: r.is_ok(), message: r.as_ref().err().map(|e| e.to_string()) });
            r
        };
        let steps = prepared.pack.command(&req.command).map(|c| c.steps.clone()).unwrap_or_default();
        match plan.after.as_ref().and_then(|a| steps.iter().position(|s| s == a)) {
            None => {
                run.run_steps(&steps).await?;
                persist()
            }
            Some(i) => {
                run.run_steps(&steps[..=i]).await?;
                persist()?;
                // 后面的步骤：部署的那个密码已经是新的
                let mut params = run.params.clone();
                match params.iter_mut().find(|(k, _)| k == &plan.target) {
                    Some(slot) => slot.1 = plan.value.to_string(),
                    None => params.push((plan.target.clone(), plan.value.to_string())),
                }
                let later = Run { params, ..run };
                later.run_steps(&steps[i + 1..]).await.map_err(|e| match e {
                    AppError::Cancelled => AppError::Cancelled,
                    e => AppError::Invalid(format!("{e}\n\n注意：密码已经改成新的、也已经保存到这个部署（「{label}」）。没做完的是后面的步骤（把配置文件里的也换成新的 / 重启）：修好原因后点「更新配置」这类命令补上，不用再改一次密码")),
                })
            }
        }
    }
    .await;

    // 共用的连接只断一次
    let mut unique: Vec<Arc<Link>> = Vec::new();
    for link in links.values() {
        if !unique.iter().any(|l| Arc::ptr_eq(l, link)) {
            unique.push(link.clone());
        }
    }
    for link in unique {
        link.disconnect().await;
    }
    let secrets: Vec<String> = secrets.lock().map(|s| s.clone()).unwrap_or_default();
    match &outcome {
        Ok(()) => tracing::info!(deployment = %prepared.deployment.name, command = %req.command, "部署命令执行完成"),
        Err(e) => tracing::warn!(deployment = %prepared.deployment.name, command = %req.command, error = %runner::redact(&e.to_string(), &secrets), "部署命令没有完成"),
    }
    match &outcome {
        Ok(()) => recorder.finish(history::Status::Ok, None),
        Err(AppError::Cancelled) => recorder.finish(history::Status::Cancelled, None),
        Err(e) => recorder.finish(history::Status::Failed, Some(runner::redact(&e.to_string(), &secrets))),
    }
    outcome
}

// ---------------- 前端命令 ----------------

#[tauri::command]
pub async fn deploy_packs(mgr: State<'_, DeployManager>) -> AppResult<Vec<PackEntry>> {
    Ok(mgr.packs())
}

#[tauri::command]
pub async fn deploy_list(state: State<'_, AppState>) -> AppResult<Vec<Deployment>> {
    state.store()?.list_deployments()
}

// 部署的项目：左侧列表按它分组。和连接的分组一样能新建、改名、删除、排序
#[tauri::command]
pub async fn deploy_projects(state: State<'_, AppState>) -> AppResult<Vec<crate::store::DeployProject>> {
    state.store()?.list_deploy_projects()
}

#[tauri::command]
pub async fn deploy_project_create(state: State<'_, AppState>, name: String, parent_id: Option<String>) -> AppResult<crate::store::DeployProject> {
    state.store()?.create_deploy_project(&name, parent_id.as_deref())
}

#[tauri::command]
pub async fn deploy_project_rename(state: State<'_, AppState>, id: String, name: String) -> AppResult<()> {
    state.store()?.rename_deploy_project(&id, &name)
}

#[tauri::command]
pub async fn deploy_project_delete(state: State<'_, AppState>, id: String) -> AppResult<()> {
    state.store()?.delete_deploy_project(&id)
}

#[tauri::command]
pub async fn deploy_project_move(state: State<'_, AppState>, id: String, up: bool) -> AppResult<()> {
    state.store()?.move_deploy_project(&id, up)
}

/// 左侧列表用拖拽换项目位置：把项目挪到同一级里 `before` 那个项目的前面（不给 = 挪到最后）
#[tauri::command]
pub async fn deploy_project_move_to(state: State<'_, AppState>, id: String, before: Option<String>) -> AppResult<()> {
    state.store()?.move_deploy_project_to(&id, before.as_deref())
}

/// 左侧列表用拖拽换部署位置：把这个部署挪到 `project` 项目里 `before` 那个部署的前面（不给 = 放到那个项目的最后）。
/// 项目不一样 = 移到那个项目里
#[tauri::command]
pub async fn deploy_move(state: State<'_, AppState>, mgr: State<'_, DeployManager>, id: String, project: String, before: Option<String>) -> AppResult<()> {
    move_deployment(&state, &mgr, &id, &project, before.as_deref())
}

/// 拖拽换位置。换项目时和保存（右键「移到项目」）同样的规矩：执行中不许挪；用到的服务器绑定在别的项目上时拦下
pub fn move_deployment(state: &AppState, mgr: &DeployManager, id: &str, project: &str, before: Option<&str>) -> AppResult<()> {
    let store = state.store()?;
    let d = store.get_deployment(id)?;
    let target = project.trim();
    let target = if target.is_empty() { "默认" } else { target };
    if d.project != target {
        if mgr.is_running(id) {
            return Err(AppError::Invalid("这个部署正在执行命令，等它结束再挪".into()));
        }
        let mut errs = Vec::new();
        for n in &d.nodes {
            if let Ok(c) = store.get_connection(&n.conn_id) {
                match c.deploy_project.as_deref() {
                    Some(p) if p != target => errs.push(format!("「{}」是项目「{p}」的服务器，不能用到项目「{target}」的部署里", c.name)),
                    // 没绑定项目的普通 SSH 连接只能留在原来的项目里（和保存时一样：老部署的兼容只在原项目有效）
                    None => errs.push(format!("「{}」不在项目「{target}」的部署服务器里", c.name)),
                    _ => {}
                }
            }
        }
        if !errs.is_empty() {
            return Err(AppError::Invalid(format!("{}。先在编辑部署里换成项目「{target}」的服务器", errs.join("；"))));
        }
    }
    store.move_deployment(id, target, before)
}

#[tauri::command]
pub async fn deploy_save(
    state: State<'_, AppState>,
    mgr: State<'_, DeployManager>,
    id: Option<String>,
    input: DeploymentInput,
    secrets: Option<BTreeMap<String, String>>,
) -> AppResult<Deployment> {
    save(&state, &mgr, id.as_deref(), input, &secrets.unwrap_or_default())
}

/// 只删 Qimen 里的记录和保存的密码，不动节点上的任何东西
#[tauri::command]
pub async fn deploy_delete(state: State<'_, AppState>, mgr: State<'_, DeployManager>, id: String) -> AppResult<()> {
    if mgr.is_running(&id) {
        return Err(AppError::Invalid("这个部署正在执行命令，等它结束再删除".into()));
    }
    state.store()?.delete_deployment(&id)?;
    // 执行记录跟着部署走
    if let Some(dir) = mgr.history_dir() {
        history::remove_all(dir, &id);
    }
    Ok(())
}

/// 这个部署以前的执行记录，从新到旧（正在执行的那一次不算）
#[tauri::command]
pub async fn deploy_runs(mgr: State<'_, DeployManager>, id: String) -> AppResult<Vec<history::RunSummary>> {
    match mgr.history_dir() {
        Some(dir) => history::list(dir, &id, mgr.running_run(&id).as_deref()),
        None => Ok(Vec::new()),
    }
}

/// 一次执行的完整记录（步骤、各节点的状态、脚本输出的最后几千行）
#[tauri::command]
pub async fn deploy_run_log(mgr: State<'_, DeployManager>, id: String, run_id: String) -> AppResult<history::RunLog> {
    let dir = mgr.history_dir().ok_or_else(|| AppError::NotFound("执行记录".into()))?;
    history::read(dir, &id, &run_id)
}

/// 这个部署现在能不能执行命令；返回全部问题（空 = 可以）
#[tauri::command]
pub async fn deploy_check(state: State<'_, AppState>, mgr: State<'_, DeployManager>, id: String) -> AppResult<Vec<String>> {
    Ok(match check(&state, &mgr, &id) {
        Ok(()) => Vec::new(),
        Err(AppError::Invalid(m)) => m.lines().map(str::to_string).collect(),
        Err(e) => vec![e.to_string()],
    })
}

/// 这套部署和同一台服务器上别的部署撞在哪（端口、目录、内部网段、独占的东西）；空 = 不撞
#[tauri::command]
pub async fn deploy_conflicts(state: State<'_, AppState>, mgr: State<'_, DeployManager>, id: String) -> AppResult<Vec<String>> {
    conflicts(&state, &mgr, &id)
}

/// 把一个密码类参数的值放进系统剪贴板（明文不经过前端），30 秒后如果剪贴板里还是它就清空
#[tauri::command]
pub async fn deploy_secret_copy(app: AppHandle, state: State<'_, AppState>, id: String, key: String) -> AppResult<()> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    let value = {
        let vault = state.vault()?;
        state.store()?.get_deploy_secret(&vault, &id, &key)?.ok_or_else(|| AppError::NotFound("这个密码还没有保存".into()))?
    };
    app.clipboard().write_text(value.to_string()).map_err(|e| AppError::Internal(format!("写不进剪贴板：{e}")))?;
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        if app.clipboard().read_text().is_ok_and(|now| now == *value) {
            let _ = app.clipboard().write_text(String::new());
        }
    });
    Ok(())
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunEvent {
    run_id: String,
    event: Event,
}

/// 执行一条命令；跑完才返回。过程经事件 `deploy://run` 送出（`{runId, event}`）
#[tauri::command]
pub async fn deploy_run(app: AppHandle, state: State<'_, AppState>, mgr: State<'_, DeployManager>, ssh: State<'_, SshManager>, request: RunRequest) -> AppResult<()> {
    let run_id = request.run_id.clone();
    let emit: Emit = Arc::new(move |event| {
        let _ = app.emit("deploy://run", RunEvent { run_id: run_id.clone(), event });
    });
    run(&state, &mgr, ssh.known_hosts.clone(), ssh.asker.clone(), request, emit).await
}

#[tauri::command]
pub async fn deploy_param_options(state: State<'_, AppState>, mgr: State<'_, DeployManager>, ssh: State<'_, SshManager>, id: String, command: String, key: String, session_id: String) -> AppResult<Vec<ParamOption>> {
    let prepared = prepare(&state, &mgr, &id, None, &BTreeMap::new())?;
    param_options_on(&mgr, ssh.known_hosts.clone(), ssh.asker.clone(), prepared, &command, &key, &session_id).await
}

/// 读一台服务器的网卡（选服务器时给「内网地址」填默认值）。不是部署的一部分：不需要先保存部署、不用 sudo、不进执行记录
pub async fn node_network(state: &AppState, known_hosts: Arc<KnownHosts>, asker: Arc<dyn Asker>, conn_id: &str, session: &str) -> AppResult<netinfo::NodeNetwork> {
    let conn = state.store()?.get_connection(conn_id)?;
    if conn.kind != ConnectionKind::Ssh {
        return Err(AppError::Invalid(format!("「{}」不是 SSH 连接", conn.name)));
    }
    let hops = resolve_chain(state, conn_id)?;
    let ctx = ConnectCtx { session_id: session.to_string(), forwarded: None, known_hosts, asker, save_secret: None, progress: Arc::new(|_: String| {}) };
    let link = connect_chain(&hops, &ctx).await.map_err(|e| match e {
        AppError::Cancelled => AppError::Cancelled,
        e => AppError::Ssh(format!("连不上 {}：{e}", conn.name)),
    })?;
    let got = link.capture(netinfo::PROBE, std::time::Duration::from_secs(15), 64 * 1024).await;
    link.disconnect().await;
    let got = got?;
    if got.refused {
        return Err(AppError::Ssh(format!("{} 不让执行命令，读不了网卡", conn.name)));
    }
    Ok(netinfo::parse(&String::from_utf8_lossy(&got.out)))
}

#[tauri::command]
pub async fn deploy_node_network(state: State<'_, AppState>, ssh: State<'_, SshManager>, conn_id: String, session_id: String) -> AppResult<netinfo::NodeNetwork> {
    node_network(&state, ssh.known_hosts.clone(), ssh.asker.clone(), &conn_id, &session_id).await
}

#[tauri::command]
pub async fn deploy_cancel(mgr: State<'_, DeployManager>, run_id: String) -> AppResult<bool> {
    Ok(mgr.cancel(&run_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_from_several_servers_are_merged_and_marked() {
        let o = |v: &str, l: &str| ParamOption { value: v.into(), label: l.into(), missing: Vec::new() };
        // 一台：原样
        assert_eq!(merge_options(vec![("a".into(), vec![o("/dev/sdb", "sdb 100G")])]), vec![o("/dev/sdb", "sdb 100G")]);
        // 几台：都有的排前面（说明用第一台的）；只有部分服务器有的排后面，记下缺它的是谁
        let got = merge_options(vec![
            ("a".into(), vec![o("/dev/sdx", "只有 a 有"), o("/dev/sdb", "sdb 100G")]),
            ("b".into(), vec![o("/dev/sdb", "sdb 200G"), o("/dev/sdc", "只有 b、c 有")]),
            ("c".into(), vec![o("/dev/sdc", "x"), o("/dev/sdb", "y")]),
        ]);
        let brief: Vec<(&str, &str, Vec<&str>)> = got.iter().map(|x| (x.value.as_str(), x.label.as_str(), x.missing.iter().map(String::as_str).collect())).collect();
        assert_eq!(brief, vec![("/dev/sdb", "sdb 100G", vec![]), ("/dev/sdx", "只有 a 有", vec!["b", "c"]), ("/dev/sdc", "只有 b、c 有", vec!["a"])]);
        // 都有的那种不带 missing 这一项（一台服务器时送给界面的和原来一模一样）
        assert_eq!(serde_json::to_value(&got[0]).unwrap(), serde_json::json!({ "value": "/dev/sdb", "label": "sdb 100G" }));
        assert!(merge_options(vec![("a".into(), vec![]), ("b".into(), vec![])]).is_empty());
    }

    #[test]
    fn option_lines_become_choices() {
        let lines: Vec<String> = ["/dev/sdb1\t/dev/sdb1　100G　ext4", "", "  ", "/data", "/dev/sdb1\t重复的不要", "/dev/sdc\t", "\t没有值的不要", "a\tb\tc\r"].iter().map(|s| s.to_string()).collect();
        let got: Vec<(String, String)> = parse_options(&lines).into_iter().map(|o| (o.value, o.label)).collect();
        let want = [("/dev/sdb1", "/dev/sdb1　100G　ext4"), ("/data", "/data"), ("/dev/sdc", "/dev/sdc"), ("a", "b\tc")];
        assert_eq!(got, want.iter().map(|(v, l)| (v.to_string(), l.to_string())).collect::<Vec<_>>());
        let many: Vec<String> = (0..500).map(|i| format!("v{i}")).collect();
        assert_eq!(parse_options(&many).len(), 200);
    }

    #[test]
    fn generated_secrets_follow_the_spec() {
        for _ in 0..50 {
            let p = generate_secret("password:24").unwrap();
            assert_eq!(p.len(), 24);
            assert!(p.bytes().all(|b| b.is_ascii_alphanumeric()), "{p}");
            assert!(p.bytes().any(|b| b.is_ascii_uppercase()) && p.bytes().any(|b| b.is_ascii_lowercase()) && p.bytes().any(|b| b.is_ascii_digit()), "{p}");
            // 容易看混的字符不出现
            assert!(!p.contains(['0', 'O', 'o', '1', 'l', 'I']), "{p}");
        }
        let h = generate_secret("hex:32").unwrap();
        assert!(h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{h}");
        assert_eq!(generate_secret("alnum:8").unwrap().len(), 8);
        // KRaft 集群 ID：16 字节 → 22 个 base64url 字符，没有填充
        let id = generate_secret("b64url:16").unwrap();
        assert!(id.len() == 22 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'), "{id}");
        assert_ne!(id, generate_secret("b64url:16").unwrap());
        // 每次都不一样
        assert_ne!(generate_secret("password:24").unwrap(), generate_secret("password:24").unwrap());
        for bad in ["uuid", "password", "password:x", "uuid:8"] {
            assert!(generate_secret(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn builtin_packs_are_embedded_and_installable() {
        assert!(BUILTIN_PACKS.iter().any(|(p, _)| *p == "clickhouse/pack.toml"));
        // macOS 的垃圾文件不会被编进去
        assert!(!BUILTIN_PACKS.iter().any(|(p, _)| p.contains(".DS_Store")));
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("packs-builtin");
        // 目录里原有的东西会被清掉（这个目录归程序管）
        std::fs::create_dir_all(dest.join("stale")).unwrap();
        std::fs::write(dest.join("stale/pack.toml"), "x").unwrap();
        install_builtin(&dest).unwrap();
        assert!(!dest.join("stale").exists());
        assert_eq!(std::fs::read(dest.join("clickhouse/remote/render.sh")).unwrap(), std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("packs/clickhouse/remote/render.sh")).unwrap());

        // 用户目录里：一个坏包、一个和内置包重名的包，都要列出来并说明原因
        let user = dir.path().join("packs");
        std::fs::create_dir_all(user.join("broken")).unwrap();
        std::fs::write(user.join("broken/pack.toml"), "[pack]\nid = \"broken\"\n").unwrap();
        std::fs::create_dir_all(user.join("my-ch")).unwrap();
        for (rel, data) in BUILTIN_PACKS.iter().filter(|(p, _)| p.starts_with("clickhouse/")) {
            let p = user.join("my-ch").join(rel.trim_start_matches("clickhouse/"));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, data).unwrap();
        }
        let mgr = DeployManager::new(dest, user);
        let packs = mgr.packs();
        let ch = packs.iter().find(|e| e.id == "clickhouse").unwrap();
        assert!(ch.builtin && ch.pack.is_some() && ch.error.is_none());
        let broken = packs.iter().find(|e| e.id == "broken").unwrap();
        assert!(!broken.builtin && broken.pack.is_none() && broken.error.as_deref().is_some_and(|e| e.contains("pack.toml")), "{broken:?}");
        let dup = packs.iter().find(|e| e.id.contains("my-ch")).unwrap();
        assert!(dup.error.as_deref().is_some_and(|e| e.contains("重复")), "{dup:?}");
        assert!(mgr.pack("clickhouse").is_ok());
        assert!(mgr.pack("broken").is_err());
        assert!(mgr.pack("nope").is_err());

        // 序列化给前端：字段名是正常的复数形式，不是清单里的写法
        let v = serde_json::to_value(ch).unwrap();
        assert!(v["pack"]["meta"]["id"] == "clickhouse" && v["pack"]["params"].is_array() && v["pack"]["commands"][0]["steps"].is_array(), "{v}");
        assert!(v["pack"]["roles"][0]["fields"].is_array());
    }

    #[test]
    fn builtin_packs_are_listed_in_install_order_with_commands_in_lifecycle_order() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("packs-builtin");
        install_builtin(&dest).unwrap();
        let mgr = DeployManager::new(dest, dir.path().join("packs"));
        let packs = mgr.packs();
        // 新建部署时的下拉框：服务器准备在最前面，然后按「数据库 → 缓存 → 对象存储 → 消息队列 → 网关」
        let ids: Vec<&str> = packs.iter().filter(|e| e.builtin).map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["server", "mysql", "clickhouse", "redis", "minio", "kafka", "rocketmq", "rabbitmq", "emqx", "nginx"], "{ids:?}");
        // 每个服务包：安装是第一个，卸载在最后（接着停止）；「服务器准备」的分组按先看环境 → 系统基础 → … → 其它
        for e in packs.iter().filter(|e| e.builtin && e.id != "server") {
            let p = e.pack.as_ref().unwrap();
            let first = p.commands.first().map(|c| c.id.as_str());
            assert_eq!(first, Some("install"), "{}", e.id);
            let tail: Vec<&str> = p.commands.iter().rev().take(2).map(|c| c.id.as_str()).collect();
            assert!(tail.contains(&"uninstall") || tail.contains(&"destroy"), "{} 的最后两条命令里应该有卸载：{tail:?}", e.id);
        }
        let server = packs.iter().find(|e| e.id == "server").unwrap().pack.as_ref().unwrap();
        let mut groups: Vec<&str> = Vec::new();
        for c in &server.commands {
            if let Some(g) = c.group.as_deref()
                && !groups.contains(&g)
            {
                groups.push(g);
            }
        }
        assert_eq!(groups, ["先看一眼", "系统基础", "数据盘", "软件", "开发环境", "离线安装", "网络和防火墙", "SSH 和账号", "其它"]);
        // 每一组里的命令在清单里是挨着的、按清单顺序显示（不夹着别组的）
        let mut seen = std::collections::HashSet::new();
        let mut last: Option<&str> = None;
        for c in &server.commands {
            let g = c.group.as_deref().unwrap_or("");
            if last != Some(g) {
                assert!(seen.insert(g), "分组「{g}」里的命令在清单里是散开的（界面会按第一次出现的位置排）");
                last = Some(g);
            }
        }
    }
}
