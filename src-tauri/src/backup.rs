//! 配置备份：把全部分组、连接、已保存的凭据，以及部署（含它们保存的密码）、查询收藏、命令片段
//! 导出成一个加密文件（`.qimen-backup`），换电脑后导入。
//!
//! 格式 v3（2026-12-21）起带烧录工作区的设置和记录，还可以只导出一个分组 / 一个项目（`export_scoped`，同一份格式：
//! 里面的东西是全部配置的一个子集；部署的项目跟着部署一起带，恢复时先建项目）。
//! 格式 v3（2026-12-21）起带烧录工作区的设置和记录（`flash`，内容由前端定，后端原样存取）。
//! 格式 v2（2026-12-06）起带部署、查询收藏和命令片段。v1 的备份照常能恢复（里面没有这些）；v2 的备份交给只认 v1 的旧版本时，
//! 旧版本会提示「请先升级」，不会悄悄把部署丢掉。
//!
//! 文件格式：JSON 信封
//! ```json
//! { "format": "qimen-backup", "version": 1, "kdf": {"algo":"argon2id","salt":"…","mCost":…,"tCost":…,"pCost":…},
//!   "nonce": "…", "ciphertext": "…" }
//! ```
//! 密文内容是 [`Payload`] 的 JSON，用 Argon2id 从用户口令导出的 256 位密钥做 AES-256-GCM 加密，
//! 信封里的明文字段作为 AAD 一并校验。口令错误时解密失败，不会得到乱码数据。

use std::collections::{BTreeMap, HashMap, HashSet};

use aes_gcm::aead::{Aead, Generate, KeyInit, Payload as AeadPayload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{AppError, AppResult};
use crate::model::{Connection, ConnectionInput, Group, SecretField};
use crate::secret::Vault;
use crate::store::deploy::{DeployNode, DeployProject};
use crate::store::{DeploymentInput, Store};

const FORMAT: &str = "qimen-backup";
const VERSION: u32 = 3;
const MIN_PASSWORD: usize = 6;
// Argon2id 参数：19MB / 2 轮，与 OWASP 当前建议一致；普通电脑约 50–100ms
const M_COST: u32 = 19 * 1024;
const T_COST: u32 = 2;
const P_COST: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Kdf {
    algo: String,
    salt: String,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    format: String,
    version: u32,
    created_at: i64,
    kdf: Kdf,
    nonce: String,
    ciphertext: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Payload {
    groups: Vec<Group>,
    connections: Vec<Connection>,
    /// 连接 ID → 字段 → 明文（只存在于加密后的密文里）
    secrets: HashMap<String, HashMap<String, String>>,
    /// v2 起：部署。v1 的备份里没有这一项
    #[serde(default)]
    deployments: Vec<SavedDeployment>,
    /// v2 起：查询收藏（属于某个连接，按「连接 + 名字」认）
    #[serde(default)]
    favorites: Vec<SavedFavorite>,
    /// v2 起：命令片段（全局的，按名字认）
    #[serde(default)]
    snippets: Vec<SavedSnippet>,
    /// v3 起：烧录工作区的设置和记录（前端的 localStorage，原样存）。没有 = 备份时没带
    #[serde(default, skip_serializing_if = "Option::is_none")]
    flash: Option<serde_json::Value>,
    /// 部署的项目（分组 / 项目的导出里带；全量备份不写——部署恢复时按名字自动建）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deploy_projects: Vec<SavedProject>,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SavedProject {
    id: String,
    name: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    sort: i64,
}

/// 导出多少：全部，或者一个分组（可以带子分组）、一个部署项目（连同子项目）
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Scope {
    #[default]
    All,
    Group {
        id: String,
        #[serde(default)]
        recursive: bool,
    },
    Project {
        id: String,
    },
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SavedFavorite {
    conn_id: String,
    name: String,
    sql: String,
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SavedSnippet {
    name: String,
    content: String,
}

/// 备份里的一个部署。节点清单引用的是连接 ID——连接也在同一份备份里、恢复时保留原 ID，所以对得上
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SavedDeployment {
    id: String,
    name: String,
    /// 项目（没有这一项的旧备份归到「默认」）
    #[serde(default = "crate::store::deploy::default_project")]
    project: String,
    pack_id: String,
    #[serde(default)]
    params: BTreeMap<String, String>,
    #[serde(default)]
    nodes: Vec<DeployNode>,
    #[serde(default)]
    prod: bool,
    /// 部署方式（没有这一项的备份都是多机集群）
    #[serde(default = "crate::store::deploy::default_layout")]
    layout: String,
    #[serde(default)]
    created_at: i64,
    #[serde(default)]
    updated_at: i64,
    /// 密码类参数的明文（只存在于加密后的密文里）
    #[serde(default)]
    secrets: BTreeMap<String, String>,
}

impl Payload {
    fn secret_count(&self) -> usize {
        self.secrets.values().map(|m| m.len()).sum::<usize>() + self.deployments.iter().map(|d| d.secrets.len()).sum::<usize>()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSummary {
    pub groups: usize,
    pub connections: usize,
    pub deployments: usize,
    pub favorites: usize,
    pub snippets: usize,
    /// 连接的凭据 + 部署保存的密码，合计
    pub secrets: usize,
    /// 带没带烧录的设置
    pub flash: bool,
    pub created_at: i64,
}

impl BackupSummary {
    fn of(p: &Payload, created_at: i64) -> Self {
        BackupSummary { groups: p.groups.len(), connections: p.connections.len(), deployments: p.deployments.len(), favorites: p.favorites.len(), snippets: p.snippets.len(), secrets: p.secret_count(), flash: p.flash.is_some(), created_at }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Conflict {
    /// 同 ID 的连接 / 分组跳过，保留本机的
    Skip,
    /// 同 ID 的用备份覆盖
    Overwrite,
}

/// 备份文件用什么加密：口令（换电脑也能恢复）、本机钥匙串里的主密钥（不用记口令，只能在这台电脑上恢复），
/// 或者不加密（2026-12-23 用户要求：不记口令、换电脑也能恢复；代价是文件里的密码谁拿到都能看）
#[derive(Clone, Copy)]
pub enum Lock<'a> {
    Password(&'a str),
    Keychain,
    Plain,
}

impl<'a> Lock<'a> {
    /// 界面上的选择：`password` / `keychain` / `plain`；没给时按口令有没有填
    pub fn pick(mode: Option<&str>, password: &'a str) -> AppResult<Self> {
        match mode {
            Some("plain") => Ok(Lock::Plain),
            Some("keychain") => Ok(Lock::Keychain),
            Some("password") => Ok(Lock::Password(password)),
            None if password.is_empty() => Ok(Lock::Keychain),
            None => Ok(Lock::Password(password)),
            Some(m) => Err(AppError::Invalid(format!("不认识的加密方式：{m}"))),
        }
    }
}

const KEYCHAIN_ALGO: &str = "keychain";
/// 不加密：`ciphertext` 里放的是内容的 base64，没有 nonce
const PLAIN_ALGO: &str = "none";

/// 这份备份是不是「没设口令、用本机钥匙串加密」的（恢复时不用问口令，但要读钥匙串）
pub fn uses_keychain(text: &str) -> bool {
    parse_envelope(text).is_ok_and(|e| e.kdf.algo == KEYCHAIN_ALGO)
}

fn file_key(kdf: &Kdf, password: &str, vault: Option<&Vault>) -> AppResult<Zeroizing<[u8; 32]>> {
    if kdf.algo == KEYCHAIN_ALGO {
        let salt = B64.decode(&kdf.salt).map_err(|_| AppError::Invalid("备份文件已损坏（salt）".into()))?;
        let v = vault.ok_or_else(|| AppError::Internal("没有主密钥".into()))?;
        return Ok(v.backup_key(&salt));
    }
    if password.is_empty() {
        return Err(AppError::Invalid("这份备份设了口令，请输入口令".into()));
    }
    derive_key(password, kdf)
}

fn derive_key(password: &str, kdf: &Kdf) -> AppResult<Zeroizing<[u8; 32]>> {
    if kdf.algo != "argon2id" {
        return Err(AppError::Invalid(format!("不支持的密钥派生算法：{}", kdf.algo)));
    }
    let salt = B64.decode(&kdf.salt).map_err(|_| AppError::Invalid("备份文件已损坏（salt）".into()))?;
    let params = argon2::Params::new(kdf.m_cost, kdf.t_cost, kdf.p_cost, Some(32))
        .map_err(|e| AppError::Invalid(format!("备份文件的派生参数无效：{e}")))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    a.hash_password_into(password.as_bytes(), &salt, key.as_mut())
        .map_err(|e| AppError::Internal(format!("派生密钥失败：{e}")))?;
    Ok(key)
}

fn aad(env: &Envelope) -> Vec<u8> {
    format!("{}|{}|{}|{}", env.format, env.version, env.created_at, env.kdf.salt).into_bytes()
}

/// 导出全部配置为加密 JSON 文本。`flash` 是前端交来的烧录设置（原样放进去）
#[cfg(test)]
pub fn export(store: &Store, vault: &Vault, password: &str, flash: Option<serde_json::Value>) -> AppResult<(String, BackupSummary)> {
    export_scoped(store, vault, Lock::pick(None, password)?, flash, Scope::All)
}

/// 选中的连接，再加上它们经过的跳板机（一层层往上找），以及这些连接所在分组的上级分组（恢复时落回原来的位置）。
/// `groups_in` 是本来就选中的分组（空的也要带）
fn with_needed(all_groups: &[Group], all_conns: &[Connection], mut picked: HashSet<String>, groups_in: &HashSet<String>) -> (Vec<Group>, Vec<Connection>) {
    loop {
        let before = picked.len();
        for c in all_conns {
            if picked.contains(&c.id)
                && let Some(t) = &c.tunnel_id
            {
                picked.insert(t.clone());
            }
        }
        if picked.len() == before {
            break;
        }
    }
    let connections: Vec<Connection> = all_conns.iter().filter(|c| picked.contains(&c.id)).cloned().collect();
    let mut gids: HashSet<String> = groups_in.clone();
    for c in &connections {
        let mut g = c.group_id.clone();
        let mut hops = 0;
        while let Some(id) = g {
            if !gids.insert(id.clone()) || hops > 64 {
                break;
            }
            hops += 1;
            g = all_groups.iter().find(|x| x.id == id).and_then(|x| x.parent_id.clone());
        }
    }
    // 选中分组的上级也带上（名字 / 位置），子分组已经在 groups_in 里
    for id in groups_in.clone() {
        let mut g = all_groups.iter().find(|x| x.id == id).and_then(|x| x.parent_id.clone());
        while let Some(pid) = g {
            if !gids.insert(pid.clone()) {
                break;
            }
            g = all_groups.iter().find(|x| x.id == pid).and_then(|x| x.parent_id.clone());
        }
    }
    (all_groups.iter().filter(|g| gids.contains(&g.id)).cloned().collect(), connections)
}

/// 这些部署所在的项目，连同上级项目
fn projects_of(all: &[DeployProject], deployments: &[crate::store::deploy::Deployment]) -> Vec<DeployProject> {
    let mut ids: HashSet<String> = HashSet::new();
    for d in deployments {
        let mut cur = all.iter().find(|p| p.name == d.project);
        while let Some(p) = cur {
            if !ids.insert(p.id.clone()) {
                break;
            }
            cur = p.parent_id.as_ref().and_then(|pid| all.iter().find(|x| &x.id == pid));
        }
    }
    all.iter().filter(|p| ids.contains(&p.id)).cloned().collect()
}

fn project_subtree(projects: &[DeployProject], root: &str) -> AppResult<Vec<DeployProject>> {
    if !projects.iter().any(|p| p.id == root) {
        return Err(AppError::NotFound("项目（可能已被删除）".into()));
    }
    let mut out: Vec<DeployProject> = projects.iter().filter(|p| p.id == root).cloned().collect();
    let mut frontier = vec![root.to_string()];
    while let Some(pid) = frontier.pop() {
        for p in projects.iter().filter(|p| p.parent_id.as_deref() == Some(pid.as_str())) {
            if !out.iter().any(|x| x.id == p.id) {
                out.push(p.clone());
                frontier.push(p.id.clone());
            }
        }
    }
    Ok(out)
}

/// 导出全部，或者只导出一部分（分组 / 项目）。分组的：里面（连同子分组）的连接、它们的密码和查询收藏，
/// 以及用到了这些连接的部署（连同密码和所在的项目）；项目的：项目树和里面的部署。命令片段、烧录设置只有全量备份才带。
pub fn export_scoped(store: &Store, vault: &Vault, lock: Lock, flash: Option<serde_json::Value>, scope: Scope) -> AppResult<(String, BackupSummary)> {
    export_inner(store, vault, lock, flash, scope).map(|(t, s, _)| (t, s))
}

/// 和 `export_scoped` 一样，另外给一个「内容指纹」：同样的内容（和同一个口令）算出来一样，
/// 自动备份拿它判断「和上一份比有没有变」。指纹混进了口令，不知道口令的人拿它猜不出内容
pub fn export_with_digest(store: &Store, vault: &Vault, lock: Lock, flash: Option<serde_json::Value>) -> AppResult<(String, BackupSummary, String)> {
    export_inner(store, vault, lock, flash, Scope::All)
}

fn export_inner(store: &Store, vault: &Vault, lock: Lock, flash: Option<serde_json::Value>, scope: Scope) -> AppResult<(String, BackupSummary, String)> {
    if let Lock::Password(password) = lock
        && password.chars().count() < MIN_PASSWORD
    {
        return Err(AppError::Invalid(format!("备份口令至少 {MIN_PASSWORD} 个字符")));
    }
    let tree = store.list_tree()?;
    let all_projects = store.list_deploy_projects()?;
    let all_deployments = store.list_deployments()?;
    let all_conns = tree.connections;
    let (groups, connections, projects, deployments, with_snippets, flash) = match &scope {
        Scope::All => (tree.groups, all_conns, Vec::new(), all_deployments, true, flash.filter(|v| !v.is_null())),
        Scope::Group { id, recursive } => {
            if !tree.groups.iter().any(|g| &g.id == id) {
                return Err(AppError::NotFound("分组（可能已被删除）".into()));
            }
            let mut ids: HashSet<String> = HashSet::from([id.clone()]);
            if *recursive {
                loop {
                    let before = ids.len();
                    for g in &tree.groups {
                        if let Some(p) = &g.parent_id
                            && ids.contains(p)
                        {
                            ids.insert(g.id.clone());
                        }
                    }
                    if ids.len() == before {
                        break;
                    }
                }
            }
            let picked: HashSet<String> = all_conns.iter().filter(|c| c.group_id.as_ref().is_some_and(|g| ids.contains(g))).map(|c| c.id.clone()).collect();
            let deployments: Vec<_> = all_deployments.into_iter().filter(|d| d.nodes.iter().any(|n| picked.contains(&n.conn_id))).collect();
            let projects = projects_of(&all_projects, &deployments);
            let (groups, connections) = with_needed(&tree.groups, &all_conns, picked, &ids);
            (groups, connections, projects, deployments, false, None)
        }
        Scope::Project { id } => {
            let sub = project_subtree(&all_projects, id)?;
            let names: HashSet<&str> = sub.iter().map(|p| p.name.as_str()).collect();
            let deployments: Vec<_> = all_deployments.into_iter().filter(|d| names.contains(d.project.as_str())).collect();
            // 部署要连的服务器（连接）也带上，换台电脑导进去才用得了；绑定在这个项目上的部署服务器一起带上
            let mut nodes: HashSet<String> = deployments.iter().flat_map(|d| d.nodes.iter().map(|n| n.conn_id.clone())).collect();
            for c in &all_conns {
                if c.deploy_project.as_deref().is_some_and(|p| names.contains(p)) {
                    nodes.insert(c.id.clone());
                }
            }
            let (groups, connections) = with_needed(&tree.groups, &all_conns, nodes, &HashSet::new());
            (groups, connections, sub, deployments, false, None)
        }
    };
    let mut secrets: HashMap<String, HashMap<String, String>> = HashMap::new();
    for c in &connections {
        for f in &c.saved_secrets {
            if let Some(v) = store.get_secret(vault, &c.id, *f)? {
                secrets.entry(c.id.clone()).or_default().insert(f.as_str().to_string(), v.to_string());
            }
        }
    }
    let mut saved_deployments = Vec::new();
    for d in deployments {
        let mut saved = BTreeMap::new();
        for k in &d.secret_keys {
            if let Some(v) = store.get_deploy_secret(vault, &d.id, k)? {
                saved.insert(k.clone(), v.to_string());
            }
        }
        saved_deployments.push(SavedDeployment { id: d.id, name: d.name, project: d.project, pack_id: d.pack_id, params: d.params, nodes: d.nodes, prod: d.prod, layout: d.layout, created_at: d.created_at, updated_at: d.updated_at, secrets: saved });
    }
    let mut favorites = Vec::new();
    for c in &connections {
        for f in store.list_query_favorites(&c.id)? {
            favorites.push(SavedFavorite { conn_id: c.id.clone(), name: f.name, sql: f.sql });
        }
    }
    let snippets = if with_snippets { store.list_snippets()?.into_iter().map(|s| SavedSnippet { name: s.name, content: s.content }).collect() } else { Vec::new() };
    let deploy_projects: Vec<SavedProject> = projects.into_iter().map(|p| SavedProject { id: p.id, name: p.name, parent_id: p.parent_id, sort: p.sort }).collect();
    let payload = Payload { groups, connections, secrets, deployments: saved_deployments, favorites, snippets, flash, deploy_projects };
    let summary = BackupSummary::of(&payload, now_ms());
    // 指纹按键排好序的写法算（HashMap 直接序列化的顺序每次不一样）
    let digest = {
        use sha2::Digest;
        let canon = Zeroizing::new(serde_json::to_vec(&serde_json::to_value(&payload).map_err(|e| AppError::Internal(format!("序列化备份失败：{e}")))?).map_err(|e| AppError::Internal(format!("序列化备份失败：{e}")))?);
        let mut h = sha2::Sha256::new();
        match lock {
            Lock::Password(p) => h.update(p.as_bytes()),
            Lock::Keychain => h.update(b"\x01keychain"),
            Lock::Plain => h.update(b"\x02plain"),
        }
        h.update([0u8]);
        h.update(&*canon);
        hex::encode(h.finalize())
    };
    let payload = Zeroizing::new(serde_json::to_vec(&payload).map_err(|e| AppError::Internal(format!("序列化备份失败：{e}")))?);

    let salt = random_salt();
    let kdf = match lock {
        Lock::Password(_) => Kdf { algo: "argon2id".into(), salt: B64.encode(salt), m_cost: M_COST, t_cost: T_COST, p_cost: P_COST },
        Lock::Keychain => Kdf { algo: KEYCHAIN_ALGO.into(), salt: B64.encode(salt), m_cost: 0, t_cost: 0, p_cost: 0 },
        Lock::Plain => Kdf { algo: PLAIN_ALGO.into(), salt: String::new(), m_cost: 0, t_cost: 0, p_cost: 0 },
    };
    let mut env = Envelope {
        format: FORMAT.into(),
        version: VERSION,
        created_at: summary.created_at,
        kdf,
        nonce: String::new(),
        ciphertext: String::new(),
    };
    let key = match lock {
        Lock::Password(p) => derive_key(p, &env.kdf)?,
        Lock::Keychain => file_key(&env.kdf, "", Some(vault))?,
        Lock::Plain => {
            env.ciphertext = B64.encode(&*payload);
            let text = serde_json::to_string_pretty(&env).map_err(|e| AppError::Internal(format!("序列化备份失败：{e}")))?;
            return Ok((text, summary, digest));
        }
    };
    let cipher = Aes256Gcm::new_from_slice(key.as_ref()).map_err(|e| AppError::Internal(e.to_string()))?;
    let nonce = Nonce::generate();
    let ct = cipher
        .encrypt(&nonce, AeadPayload { msg: &payload, aad: &aad(&env) })
        .map_err(|_| AppError::Internal("加密失败".into()))?;
    env.nonce = B64.encode(nonce);
    env.ciphertext = B64.encode(ct);
    let text = serde_json::to_string_pretty(&env).map_err(|e| AppError::Internal(format!("序列化备份失败：{e}")))?;
    Ok((text, summary, digest))
}

fn parse_envelope(text: &str) -> AppResult<Envelope> {
    let env: Envelope = serde_json::from_str(text).map_err(|_| AppError::Invalid("这不是 Qimen 备份文件".into()))?;
    if env.format != FORMAT {
        return Err(AppError::Invalid("这不是 Qimen 备份文件".into()));
    }
    if env.version > VERSION {
        return Err(AppError::Invalid(format!("备份由更新版本的 Qimen 创建（格式 v{}），请先升级", env.version)));
    }
    Ok(env)
}

#[cfg(test)]
fn decrypt(text: &str, password: &str) -> AppResult<(Envelope, Payload)> {
    decrypt_with(text, password, None)
}

fn decrypt_with(text: &str, password: &str, vault: Option<&Vault>) -> AppResult<(Envelope, Payload)> {
    let env = parse_envelope(text)?;
    if env.kdf.algo == PLAIN_ALGO {
        // 没加密：不用口令、不碰钥匙串，哪台电脑都能读（填了口令也不管）
        let plain = Zeroizing::new(B64.decode(&env.ciphertext).map_err(|_| AppError::Invalid("备份文件已损坏（内容）".into()))?);
        let payload: Payload = serde_json::from_slice(&plain).map_err(|_| AppError::Invalid("备份文件已损坏，内容无法解析".into()))?;
        return Ok((env, payload));
    }
    let key = file_key(&env.kdf, password, vault)?;
    let cipher = Aes256Gcm::new_from_slice(key.as_ref()).map_err(|e| AppError::Internal(e.to_string()))?;
    let nonce_bytes = B64.decode(&env.nonce).map_err(|_| AppError::Invalid("备份文件已损坏（nonce）".into()))?;
    let nonce =
        Nonce::try_from(nonce_bytes.as_slice()).map_err(|_| AppError::Invalid("备份文件已损坏（nonce）".into()))?;
    let ct = B64.decode(&env.ciphertext).map_err(|_| AppError::Invalid("备份文件已损坏（ciphertext）".into()))?;
    let plain = Zeroizing::new(
        cipher
            .decrypt(&nonce, AeadPayload { msg: &ct, aad: &aad(&env) })
            .map_err(|_| {
                if env.kdf.algo == KEYCHAIN_ALGO {
                    AppError::AuthFailed("这份备份没有设口令，是用做备份那台电脑钥匙串里的 Qimen 主密钥加密的，只能在那台电脑上恢复（主密钥被删掉或换了电脑就打不开）；也可能文件被改动过".into())
                } else {
                    AppError::AuthFailed("口令错误，或备份文件已被改动".into())
                }
            })?,
    );
    let payload: Payload = serde_json::from_slice(&plain).map_err(|_| AppError::Invalid("备份内容无法解析".into()))?;
    Ok((env, payload))
}

/// 只校验口令并返回摘要（导入前预览）
#[cfg(test)]
pub fn inspect(text: &str, password: &str) -> AppResult<BackupSummary> {
    inspect_with(text, password, None)
}

/// `vault`：只有没设口令的备份（`uses_keychain`）才需要
pub fn inspect_with(text: &str, password: &str, vault: Option<&Vault>) -> AppResult<BackupSummary> {
    let (env, p) = decrypt_with(text, password, vault)?;
    Ok(BackupSummary::of(&p, env.created_at))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreResult {
    pub groups_created: usize,
    pub connections_created: usize,
    pub connections_updated: usize,
    pub deployments_created: usize,
    pub deployments_updated: usize,
    /// 恢复时因为和本机已有的部署重名而改了名的：新名字
    pub deployments_renamed: Vec<String>,
    /// 新增或覆盖的查询收藏 / 命令片段
    pub favorites_restored: usize,
    pub snippets_restored: usize,
    pub skipped: usize,
    pub secrets_restored: usize,
    /// 新建的部署项目（分组 / 项目导出里带的）
    pub deploy_projects_created: usize,
    /// 备份里的烧录设置，交回前端自己放（它们在 localStorage 里，后端碰不到）
    pub flash: Option<serde_json::Value>,
}

/// 导入备份。分组 / 连接 / 部署按原 ID 合并：不存在的新建（保留原 ID，跳板关系和部署的节点清单因此不变），
/// 存在的按 `conflict` 处理。`running` 回答「这个部署是不是正在执行命令」：要覆盖一个正在执行的部署时，
/// 整个恢复在动任何东西之前就拒绝。
pub fn restore(
    store: &Store,
    vault: &Vault,
    text: &str,
    password: &str,
    conflict: Conflict,
    running: &dyn Fn(&str) -> bool,
) -> AppResult<RestoreResult> {
    let (_, payload) = decrypt_with(text, password, Some(vault))?;
    let have_deploy: HashSet<String> = store.list_deployments()?.into_iter().map(|d| d.id).collect();
    if conflict == Conflict::Overwrite {
        let busy: Vec<&str> = payload.deployments.iter().filter(|d| have_deploy.contains(&d.id) && running(&d.id)).map(|d| d.name.as_str()).collect();
        if !busy.is_empty() {
            return Err(AppError::Invalid(format!("部署「{}」正在执行命令，覆盖会改掉它的参数。等它结束（或先取消）再恢复；什么都还没有改动", busy.join("」「"))));
        }
    }
    let existing = store.list_tree()?;
    let have_group: std::collections::HashSet<_> = existing.groups.iter().map(|g| g.id.clone()).collect();
    let have_conn: std::collections::HashSet<_> = existing.connections.iter().map(|c| c.id.clone()).collect();
    let mut r = RestoreResult {
        groups_created: 0,
        connections_created: 0,
        connections_updated: 0,
        deployments_created: 0,
        deployments_updated: 0,
        deployments_renamed: Vec::new(),
        favorites_restored: 0,
        snippets_restored: 0,
        skipped: 0,
        secrets_restored: 0,
        deploy_projects_created: 0,
        flash: payload.flash.clone(),
    };

    // 分组：父在前（按深度排序），保证外键成立
    let mut groups = payload.groups.clone();
    let depth = |g: &Group, all: &[Group]| {
        let mut d = 0;
        let mut p = g.parent_id.clone();
        while let Some(pid) = p {
            d += 1;
            p = all.iter().find(|x| x.id == pid).and_then(|x| x.parent_id.clone());
            if d > 64 {
                break;
            }
        }
        d
    };
    groups.sort_by_key(|g| depth(g, &payload.groups));
    // 上级分组本机没有、备份里也没有（只导出了一个子分组）：放到最外层
    let mut present: HashSet<String> = have_group.iter().cloned().collect();
    for g in &groups {
        let parent = g.parent_id.clone().filter(|p| present.contains(p));
        if have_group.contains(&g.id) {
            if conflict == Conflict::Overwrite {
                store.rename_group(&g.id, &g.name)?;
                if g.parent_id.is_none() || parent.is_some() {
                    let _ = store.move_group(&g.id, parent.as_deref());
                }
            } else {
                r.skipped += 1;
            }
            continue;
        }
        store.insert_group_with_id(&Group { parent_id: parent, ..g.clone() })?;
        present.insert(g.id.clone());
        r.groups_created += 1;
    }

    // 连接：先建全部（不带 tunnel），再回填 tunnel，避免引用顺序问题
    let mut to_link = Vec::new();
    for c in &payload.connections {
        let input = ConnectionInput {
            group_id: c.group_id.clone(),
            kind: c.kind,
            name: c.name.clone(),
            host: c.host.clone(),
            port: c.port,
            username: c.username.clone(),
            env: c.env,
            driver_mode: c.driver_mode,
            tunnel_id: None,
            options: c.options.clone(),
            deploy_project: c.deploy_project.clone(),
        };
        if have_conn.contains(&c.id) {
            if conflict == Conflict::Overwrite {
                store.update_connection(&c.id, &input)?;
                r.connections_updated += 1;
            } else {
                r.skipped += 1;
                continue;
            }
        } else {
            store.insert_connection_with_id(&c.id, &input, c.sort, c.created_at)?;
            r.connections_created += 1;
        }
        if c.tunnel_id.is_some() {
            to_link.push((c.id.clone(), input, c.tunnel_id.clone()));
        }
        if let Some(fields) = payload.secrets.get(&c.id) {
            for (f, v) in fields {
                if let Ok(field) = f.parse::<SecretField>() {
                    store.set_secret(vault, &c.id, field, v)?;
                    r.secrets_restored += 1;
                }
            }
        }
    }
    for (id, mut input, tunnel) in to_link {
        input.tunnel_id = tunnel;
        // 跳板不存在（备份里没带、本机也没有）时保持直连
        if store.update_connection(&id, &input).is_err() {
            input.tunnel_id = None;
            let _ = store.update_connection(&id, &input);
        }
    }

    // 部署的项目（带有项目条目的备份里）：父在上、子在下，先找还有没有同名的
    if !payload.deploy_projects.is_empty() {
        // 备份里的项目 ID → 本机上对应的项目 ID（新建的会是另一个 ID）
        let mut known: HashMap<String, String> = store.list_deploy_projects()?.into_iter().map(|p| (p.id.clone(), p.id)).collect();
        let listed: HashSet<String> = payload.deploy_projects.iter().map(|p| p.id.clone()).collect();
        // 上级项目不在文件里（只导出了一个子项目）：放到最外层
        let mut todo: Vec<SavedProject> = payload.deploy_projects.iter().cloned().map(|mut p| {
            if p.parent_id.as_ref().is_some_and(|x| !listed.contains(x)) {
                p.parent_id = None;
            }
            p
        }).collect();
        for _ in 0..=todo.len() {
            let mut progressed = false;
            let mut rest = Vec::new();
            for p in todo {
                if known.contains_key(&p.id) {
                    progressed = true;
                    continue;
                }
                if let Some(parent) = &p.parent_id
                    && !known.contains_key(parent)
                {
                    rest.push(p);
                    continue;
                }
                let parent_id = p.parent_id.as_ref().and_then(|pid| known.get(pid)).cloned();
                let existing = store.list_deploy_projects()?.into_iter().find(|x| x.name == p.name.trim());
                if let Some(x) = existing {
                    known.insert(p.id.clone(), x.id);
                } else {
                    let created = store.create_deploy_project(&p.name, parent_id.as_deref())?;
                    known.insert(p.id.clone(), created.id);
                    r.deploy_projects_created += 1;
                }
                progressed = true;
            }
            todo = rest;
            if !progressed {
                break;
            }
        }
    }

    // 部署：放在连接之后（节点清单引用连接 ID）。覆盖时密码也整个换成备份里的
    for d in &payload.deployments {
        let exists = have_deploy.contains(&d.id);
        if exists && conflict == Conflict::Skip {
            r.skipped += 1;
            continue;
        }
        let input = DeploymentInput { name: d.name.clone(), project: d.project.clone(), pack_id: d.pack_id.clone(), params: d.params.clone(), nodes: d.nodes.clone(), prod: d.prod, layout: d.layout.clone() };
        let name = store.restore_deployment(&d.id, &input, d.created_at, d.updated_at)?;
        if name != d.name.trim() {
            r.deployments_renamed.push(name);
        }
        if exists {
            store.clear_deploy_secrets(&d.id)?;
            r.deployments_updated += 1;
        } else {
            r.deployments_created += 1;
        }
        for (k, v) in &d.secrets {
            store.set_deploy_secret(vault, &d.id, k, v)?;
            r.secrets_restored += 1;
        }
    }

    // 查询收藏：按「连接 + 名字」认；命令片段：按名字认。本机已有同名的：内容一样就不算事，
    // 不一样时「跳过」保留本机的、「覆盖」换成备份里的。本机多出来的一律不动
    for f in &payload.favorites {
        // 所属的连接不在（备份文件被裁剪过之类）：没地方放，跳过
        if store.get_connection(&f.conn_id).is_err() {
            r.skipped += 1;
            continue;
        }
        match store.list_query_favorites(&f.conn_id)?.into_iter().find(|x| x.name == f.name.trim()) {
            Some(mine) if mine.sql == f.sql => {}
            Some(_) if conflict == Conflict::Skip => r.skipped += 1,
            _ => {
                store.save_query_favorite(&f.conn_id, &f.name, &f.sql, true)?;
                r.favorites_restored += 1;
            }
        }
    }
    let mine = store.list_snippets()?;
    for s in &payload.snippets {
        match mine.iter().find(|x| x.name == s.name.trim()) {
            Some(m) if m.content == s.content => {}
            Some(_) if conflict == Conflict::Skip => r.skipped += 1,
            found => {
                store.save_snippet(found.map(|m| m.id), &s.name, &s.content)?;
                r.snippets_restored += 1;
            }
        }
    }
    Ok(r)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// 16 字节随机 salt（取自与 nonce 相同的系统随机源）
fn random_salt() -> [u8; 16] {
    let k = Key::<Aes256Gcm>::generate();
    let mut b = [0u8; 16];
    b.copy_from_slice(&k[..16]);
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ConnectionKind, DriverMode, Env};
    use crate::secret::testing::MemorySource;

    fn conn(name: &str, group: Option<&str>, tunnel: Option<&str>) -> ConnectionInput {
        ConnectionInput {
            group_id: group.map(String::from),
            kind: ConnectionKind::Ssh,
            name: name.into(),
            host: "h".into(),
            port: Some(22),
            username: "u".into(),
            env: Env::Prod,
            driver_mode: DriverMode::Native,
            tunnel_id: tunnel.map(String::from),
            options: serde_json::json!({ "auth": "password", "forwards": [{ "bindHost": "127.0.0.1", "bindPort": 1, "remoteHost": "r", "remotePort": 2 }] }),
            deploy_project: None,
        }
    }

    #[test]
    fn backups_without_a_password_open_only_with_the_same_master_key() {
        let src = Store::open_in_memory().unwrap();
        let ks = MemorySource::default();
        let vault = Vault::unlock(&ks).unwrap();
        let c = src.create_connection(&conn("a", None, None)).unwrap();
        src.set_secret(&vault, &c.id, SecretField::Password, "pw-a").unwrap();
        let (text, _, _) = export_with_digest(&src, &vault, Lock::Keychain, None).unwrap();
        assert!(uses_keychain(&text));
        assert!(!text.contains("pw-a"));
        // 同一把主密钥：不用口令就能打开、恢复出密码
        let same = Vault::unlock(&ks).unwrap();
        assert_eq!(inspect_with(&text, "", Some(&same)).unwrap().connections, 1);
        let dst = Store::open_in_memory().unwrap();
        restore(&dst, &same, &text, "", Conflict::Skip, &|_| false).unwrap();
        assert_eq!(dst.get_secret(&same, &c.id, SecretField::Password).unwrap().unwrap().as_str(), "pw-a");
        // 另一台电脑（另一把主密钥）：打不开，说清楚为什么
        let other = Vault::unlock(&MemorySource::default()).unwrap();
        let e = inspect_with(&text, "", Some(&other)).unwrap_err().to_string();
        assert!(e.contains("那台电脑"), "{e}");
        // 设了口令的备份：口令留空要说「请输入口令」
        let (pw_text, _) = export_scoped(&src, &vault, Lock::Password("secret-1"), None, Scope::All).unwrap();
        assert!(!uses_keychain(&pw_text));
        assert!(inspect_with(&pw_text, "", Some(&same)).unwrap_err().to_string().contains("请输入口令"));
    }

    #[test]
    fn plain_backups_open_anywhere_without_a_password() {
        let src = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        let c = src.create_connection(&conn("a", None, None)).unwrap();
        src.set_secret(&vault, &c.id, SecretField::Password, "pw-a").unwrap();
        let (text, _, digest) = export_with_digest(&src, &vault, Lock::Plain, None).unwrap();
        assert!(!uses_keychain(&text));
        assert!(text.contains("\"algo\": \"none\""), "{text}");
        // 指纹和别的两种不一样（换加密方式要写一份新的）
        let (_, _, d2) = export_with_digest(&src, &vault, Lock::Keychain, None).unwrap();
        assert_ne!(digest, d2);
        // 不用钥匙串、不用口令就能打开；填了口令也不管
        assert_eq!(inspect(&text, "").unwrap().connections, 1);
        assert_eq!(inspect(&text, "whatever-1").unwrap().connections, 1);
        // 另一台电脑（另一把主密钥）也能恢复出密码
        let other = Vault::unlock(&MemorySource::default()).unwrap();
        let dst = Store::open_in_memory().unwrap();
        restore(&dst, &other, &text, "", Conflict::Skip, &|_| false).unwrap();
        assert_eq!(dst.get_secret(&other, &c.id, SecretField::Password).unwrap().unwrap().as_str(), "pw-a");
        // 选择的写法
        assert!(matches!(Lock::pick(Some("plain"), "x").unwrap(), Lock::Plain));
        assert!(matches!(Lock::pick(None, "").unwrap(), Lock::Keychain));
        assert!(matches!(Lock::pick(None, "abcdef").unwrap(), Lock::Password(_)));
        assert!(Lock::pick(Some("rot13"), "").is_err());
        // 选了「用口令」却没填：报口令太短，不悄悄变成别的
        assert!(export_scoped(&src, &vault, Lock::pick(Some("password"), "").unwrap(), None, Scope::All).is_err());
    }

    #[test]
    fn export_import_roundtrip_with_secrets_and_tunnels() {
        let src = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        let g = src.create_group("生产", None).unwrap();
        let sub = src.create_group("数据库", Some(&g.id)).unwrap();
        let jump = src.create_connection(&conn("jump", Some(&g.id), None)).unwrap();
        let db = src.create_connection(&conn("db", Some(&sub.id), Some(&jump.id))).unwrap();
        src.set_secret(&vault, &jump.id, SecretField::Password, "jump-pw").unwrap();
        src.set_secret(&vault, &db.id, SecretField::PrivateKey, "-----KEY-----").unwrap();

        let (text, summary) = export(&src, &vault, "backup-pass-1", None).unwrap();
        assert_eq!((summary.groups, summary.connections, summary.secrets), (2, 2, 2));
        assert!(!text.contains("jump-pw") && !text.contains("KEY-----"), "明文不得出现在备份文件里");
        assert!(text.contains("\"format\": \"qimen-backup\""));

        // 错误口令
        assert!(matches!(inspect(&text, "wrong").unwrap_err(), AppError::AuthFailed(_)));
        assert!(matches!(inspect("{\"hello\":1}", "x").unwrap_err(), AppError::Invalid(_)));
        // 篡改密文
        let tampered = text.replacen("\"version\": 3", "\"version\": 1", 1);
        assert_ne!(tampered, text);
        assert!(inspect(&tampered, "backup-pass-1").is_err());

        // 导入到空库（另一台电脑，不同主密钥）
        let dst = Store::open_in_memory().unwrap();
        let vault2 = Vault::unlock(&MemorySource::default()).unwrap();
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!((r.groups_created, r.connections_created, r.secrets_restored, r.skipped), (2, 2, 2, 0));
        let tree = dst.list_tree().unwrap();
        let db2 = tree.connections.iter().find(|c| c.name == "db").unwrap();
        let jump2 = tree.connections.iter().find(|c| c.name == "jump").unwrap();
        assert_eq!(db2.id, db.id, "保留原 ID");
        assert_eq!(db2.tunnel_id.as_deref(), Some(jump2.id.as_str()));
        assert_eq!(db2.options["forwards"][0]["remotePort"], 2);
        assert_eq!(
            dst.get_secret(&vault2, &jump2.id, SecretField::Password).unwrap().as_deref().map(|s| s.as_str()),
            Some("jump-pw")
        );
        let sub2 = tree.groups.iter().find(|g| g.name == "数据库").unwrap();
        assert_eq!(sub2.parent_id.as_deref(), Some(g.id.as_str()));

        // 再导一次：Skip 全部跳过；Overwrite 以备份为准
        dst.rename_group(&g.id, "改名了").unwrap();
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!((r.connections_created, r.skipped), (0, 4));
        assert_eq!(dst.list_tree().unwrap().groups.iter().find(|x| x.id == g.id).unwrap().name, "改名了");
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Overwrite, &|_| false).unwrap();
        assert_eq!(r.connections_updated, 2);
        assert_eq!(dst.list_tree().unwrap().groups.iter().find(|x| x.id == g.id).unwrap().name, "生产");
    }

    fn deployment(name: &str, conn: &str) -> DeploymentInput {
        DeploymentInput {
            name: name.into(),
            project: "默认".into(),
            pack_id: "clickhouse".into(),
            params: [("BASE_DIR".to_string(), "/opt/ch".to_string()), ("IMAGE_TAR".to_string(), "/Users/me/images.tar".to_string())].into(),
            nodes: vec![DeployNode { conn_id: conn.into(), address: Some("10.0.0.11".into()), public_address: None, roles: vec!["ch".into(), "keeper".into()], fields: [("shard".to_string(), "1".to_string())].into() }],
            prod: true,
            layout: "single".into(),
        }
    }

    fn secret(store: &Store, vault: &Vault, id: &str, key: &str) -> Option<String> {
        store.get_deploy_secret(vault, id, key).unwrap().map(|v| v.to_string())
    }

    #[test]
    fn deployments_travel_with_their_passwords_and_nodes() {
        let src = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        let node = src.create_connection(&conn("node-1", None, None)).unwrap();
        let d = src.save_deployment(None, &deployment("订单集群", &node.id)).unwrap();
        src.set_deploy_secret(&vault, &d.id, "DEFAULT_PASSWORD", "Sup3r-Secret!").unwrap();
        src.set_deploy_secret(&vault, &d.id, "APP_PASSWORD", "app-pass-9").unwrap();
        let d = src.get_deployment(&d.id).unwrap();

        let (text, summary) = export(&src, &vault, "backup-pass-1", None).unwrap();
        assert_eq!((summary.connections, summary.deployments, summary.secrets), (1, 1, 2));
        assert!(text.contains("\"version\": 3"));
        for plain in ["Sup3r-Secret!", "app-pass-9", "订单集群", "images.tar"] {
            assert!(!text.contains(plain), "备份文件里不该有明文：{plain}");
        }
        let seen = inspect(&text, "backup-pass-1").unwrap();
        assert_eq!((seen.deployments, seen.secrets), (1, 2));

        // 换一台电脑（空库、另一把主密钥）：部署、节点清单、密码都回来了，ID 和创建时间不变
        let dst = Store::open_in_memory().unwrap();
        let vault2 = Vault::unlock(&MemorySource::default()).unwrap();
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!((r.connections_created, r.deployments_created, r.deployments_updated, r.secrets_restored, r.skipped), (1, 1, 0, 2, 0));
        assert!(r.deployments_renamed.is_empty());
        let got = dst.get_deployment(&d.id).unwrap();
        assert_eq!((got.name.as_str(), got.pack_id.as_str(), got.prod, got.created_at, got.layout.as_str()), ("订单集群", "clickhouse", true, d.created_at, "single"));
        assert_eq!(got.nodes, d.nodes);
        assert_eq!(got.params, d.params);
        assert_eq!(got.secret_keys, ["APP_PASSWORD", "DEFAULT_PASSWORD"]);
        assert_eq!(secret(&dst, &vault2, &d.id, "DEFAULT_PASSWORD").as_deref(), Some("Sup3r-Secret!"));
        // 节点引用的连接也在，而且是同一个 ID
        assert!(dst.get_connection(&got.nodes[0].conn_id).is_ok());

        // 本机改过之后再恢复：「跳过」保留本机的（连密码一起）；「覆盖」整个换回备份里的——本机多出来的密码也清掉
        let mut local = deployment("订单集群-本机改名", &node.id);
        local.params.insert("VIP".into(), "10.0.0.100".into());
        dst.save_deployment(Some(&d.id), &local).unwrap();
        dst.set_deploy_secret(&vault2, &d.id, "APP_PASSWORD", "changed-here").unwrap();
        dst.set_deploy_secret(&vault2, &d.id, "EXTRA_PASSWORD", "only-here").unwrap();
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!((r.deployments_created, r.deployments_updated, r.skipped), (0, 0, 2));
        assert_eq!(dst.get_deployment(&d.id).unwrap().name, "订单集群-本机改名");
        assert_eq!(secret(&dst, &vault2, &d.id, "APP_PASSWORD").as_deref(), Some("changed-here"));
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Overwrite, &|_| false).unwrap();
        assert_eq!((r.deployments_created, r.deployments_updated), (0, 1));
        let got = dst.get_deployment(&d.id).unwrap();
        assert_eq!(got.name, "订单集群");
        assert!(!got.params.contains_key("VIP"));
        assert_eq!(got.secret_keys, ["APP_PASSWORD", "DEFAULT_PASSWORD"]);
        assert_eq!(secret(&dst, &vault2, &d.id, "APP_PASSWORD").as_deref(), Some("app-pass-9"));

        // 要覆盖的部署正在执行命令：整个恢复拒绝，而且什么都没动（连接、分组也没动）
        dst.save_deployment(Some(&d.id), &local).unwrap();
        let mut renamed = conn("本机改过的名字", None, None);
        renamed.env = Env::Local;
        dst.update_connection(&node.id, &renamed).unwrap();
        let id = d.id.clone();
        let e = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Overwrite, &move |x| x == id).unwrap_err().to_string();
        assert!(e.contains("部署「订单集群」正在执行命令") && e.contains("什么都还没有改动"), "{e}");
        assert_eq!(dst.get_deployment(&d.id).unwrap().name, "订单集群-本机改名");
        assert_eq!(dst.get_connection(&node.id).unwrap().name, "本机改过的名字");
        // 「跳过」不会动已有的部署，所以正在执行也不拦
        let id = d.id.clone();
        restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip, &move |x| x == id).unwrap();
    }

    #[test]
    fn query_favorites_and_snippets_travel_too() {
        let src = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        let a = src.create_connection(&conn("db-a", None, None)).unwrap();
        let b = src.create_connection(&conn("db-b", None, None)).unwrap();
        src.save_query_favorite(&a.id, "日报", "SELECT 'secret-report'\n-- 注释", false).unwrap();
        src.save_query_favorite(&a.id, "慢查询", "SHOW PROCESSLIST", false).unwrap();
        src.save_query_favorite(&b.id, "日报", "SELECT 2", false).unwrap();
        src.save_snippet(None, "看负载", "uptime").unwrap();
        src.save_snippet(None, "看日志", "tail -f /var/log/secret-app.log\ngrep ERROR").unwrap();

        let (text, summary) = export(&src, &vault, "backup-pass-1", None).unwrap();
        assert_eq!((summary.favorites, summary.snippets), (3, 2));
        assert!(!text.contains("secret-report") && !text.contains("secret-app"), "收藏的 SQL 和片段内容也在密文里");
        let seen = inspect(&text, "backup-pass-1").unwrap();
        assert_eq!((seen.favorites, seen.snippets), (3, 2));

        // 空库：都回来了，收藏还挂在原来那个连接下
        let dst = Store::open_in_memory().unwrap();
        let r = restore(&dst, &vault, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!((r.favorites_restored, r.snippets_restored, r.skipped), (3, 2, 0));
        let fav = |s: &Store, id: &str| s.list_query_favorites(id).unwrap().into_iter().map(|f| (f.name, f.sql)).collect::<Vec<_>>();
        let snip = |s: &Store| s.list_snippets().unwrap().into_iter().map(|x| (x.name, x.content)).collect::<Vec<_>>();
        assert_eq!(fav(&dst, &a.id), [("慢查询".to_string(), "SHOW PROCESSLIST".to_string()), ("日报".to_string(), "SELECT 'secret-report'\n-- 注释".to_string())]);
        assert_eq!(fav(&dst, &b.id), [("日报".to_string(), "SELECT 2".to_string())]);
        assert_eq!(snip(&dst).len(), 2);

        // 再恢复一次：内容一样的不重复、也不算「跳过」（两个连接本身算跳过）
        let r = restore(&dst, &vault, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!((r.favorites_restored, r.snippets_restored, r.skipped), (0, 0, 2));
        assert_eq!((fav(&dst, &a.id).len(), snip(&dst).len()), (2, 2));

        // 本机改过同名的、还多建了自己的：「跳过」保留本机的；「覆盖」换回备份里的；本机多出来的两种都不动
        dst.save_query_favorite(&a.id, "日报", "SELECT 'mine'", true).unwrap();
        dst.save_query_favorite(&a.id, "只在本机", "SELECT 3", false).unwrap();
        let id = dst.list_snippets().unwrap().into_iter().find(|x| x.name == "看负载").unwrap().id;
        dst.save_snippet(Some(id), "看负载", "uptime; w").unwrap();
        dst.save_snippet(None, "只在本机", "df -h").unwrap();
        let r = restore(&dst, &vault, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!((r.favorites_restored, r.snippets_restored, r.skipped), (0, 0, 4));
        assert!(fav(&dst, &a.id).contains(&("日报".to_string(), "SELECT 'mine'".to_string())));
        let r = restore(&dst, &vault, &text, "backup-pass-1", Conflict::Overwrite, &|_| false).unwrap();
        assert_eq!((r.favorites_restored, r.snippets_restored), (1, 1));
        assert!(fav(&dst, &a.id).contains(&("日报".to_string(), "SELECT 'secret-report'\n-- 注释".to_string())));
        assert!(fav(&dst, &a.id).contains(&("只在本机".to_string(), "SELECT 3".to_string())));
        assert_eq!(fav(&dst, &a.id).len(), 3);
        assert!(snip(&dst).contains(&("看负载".to_string(), "uptime".to_string())));
        assert!(snip(&dst).contains(&("只在本机".to_string(), "df -h".to_string())));
        // 覆盖片段时没有另建一条同名的
        assert_eq!(snip(&dst).len(), 3);
    }

    #[test]
    fn a_restored_deployment_never_steals_a_name_in_use() {
        let src = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        let node = src.create_connection(&conn("node-1", None, None)).unwrap();
        let d = src.save_deployment(None, &deployment("订单集群", &node.id)).unwrap();
        src.set_deploy_secret(&vault, &d.id, "DEFAULT_PASSWORD", "from-backup").unwrap();
        let (text, _) = export(&src, &vault, "backup-pass-1", None).unwrap();

        // 另一台电脑上已经有一个同名、但不是同一个（ID 不同）的部署，还有一个占着「（来自备份）」这个名字的
        let dst = Store::open_in_memory().unwrap();
        let vault2 = Vault::unlock(&MemorySource::default()).unwrap();
        let other_node = dst.create_connection(&conn("别的机器", None, None)).unwrap();
        let mine = dst.save_deployment(None, &deployment("订单集群", &other_node.id)).unwrap();
        dst.set_deploy_secret(&vault2, &mine.id, "DEFAULT_PASSWORD", "mine").unwrap();
        dst.save_deployment(None, &deployment("订单集群（来自备份）", &other_node.id)).unwrap();

        for conflict in [Conflict::Skip, Conflict::Overwrite] {
            let r = restore(&dst, &vault2, &text, "backup-pass-1", conflict, &|_| false).unwrap();
            assert_eq!(r.deployments_renamed, ["订单集群（来自备份 2）"], "{conflict:?}");
            // 本机原来那个一点没变
            let still = dst.get_deployment(&mine.id).unwrap();
            assert_eq!((still.name.as_str(), still.nodes[0].conn_id.as_str()), ("订单集群", other_node.id.as_str()));
            assert_eq!(secret(&dst, &vault2, &mine.id, "DEFAULT_PASSWORD").as_deref(), Some("mine"));
            assert_eq!(dst.get_deployment(&d.id).unwrap().name, "订单集群（来自备份 2）");
            assert_eq!(secret(&dst, &vault2, &d.id, "DEFAULT_PASSWORD").as_deref(), Some("from-backup"));
            assert_eq!(dst.list_deployments().unwrap().len(), 3);
            // 第二轮（覆盖）：同一个 ID 已经在了，名字保持不变，不会越改越长
            dst.delete_deployment(&d.id).unwrap();
        }
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!(r.deployments_created, 1);
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Overwrite, &|_| false).unwrap();
        assert_eq!((r.deployments_updated, r.deployments_renamed.as_slice()), (1, ["订单集群（来自备份 2）".to_string()].as_slice()));
    }

    #[test]
    fn old_backups_without_deployments_still_restore_and_newer_ones_are_refused() {
        let src = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        src.create_connection(&conn("node-1", None, None)).unwrap();
        let (text, _) = export(&src, &vault, "backup-pass-1", None).unwrap();

        // 手工做一份 v1 的备份：内容里没有 deployments，信封写 version 1（AAD 跟着版本号走，所以要重新加密）
        let (mut env, payload) = decrypt(&text, "backup-pass-1").unwrap();
        let mut plain: serde_json::Value = serde_json::to_value(&payload).unwrap();
        for k in ["deployments", "favorites", "snippets"] {
            plain.as_object_mut().unwrap().remove(k);
        }
        env.version = 1;
        let key = derive_key("backup-pass-1", &env.kdf).unwrap();
        let cipher = Aes256Gcm::new_from_slice(key.as_ref()).unwrap();
        let nonce = Nonce::generate();
        let ct = cipher.encrypt(&nonce, AeadPayload { msg: &serde_json::to_vec(&plain).unwrap(), aad: &aad(&env) }).unwrap();
        env.nonce = B64.encode(nonce);
        env.ciphertext = B64.encode(ct);
        let v1 = serde_json::to_string(&env).unwrap();

        let seen = inspect(&v1, "backup-pass-1").unwrap();
        assert_eq!((seen.connections, seen.deployments, seen.favorites, seen.snippets), (1, 0, 0, 0));
        let dst = Store::open_in_memory().unwrap();
        let r = restore(&dst, &vault, &v1, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!((r.connections_created, r.deployments_created), (1, 0));

        // 比本程序更新的格式：明确说要升级，不去硬解
        env.version = VERSION + 1;
        let e = inspect(&serde_json::to_string(&env).unwrap(), "backup-pass-1").unwrap_err().to_string();
        assert!(e.contains("请先升级"), "{e}");
    }

    #[test]
    fn flash_settings_travel_as_is() {
        let src = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        let flash = serde_json::json!({ "qimen.flash.mcu": "{\"chipId\":\"hc32f460\"}", "qimen.flash.records": "[]" });
        let (text, summary) = export(&src, &vault, "backup-pass-1", Some(flash.clone())).unwrap();
        assert!(summary.flash);
        assert!(inspect(&text, "backup-pass-1").unwrap().flash);
        let dst = Store::open_in_memory().unwrap();
        let r = restore(&dst, &vault, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!(r.flash, Some(flash));
        // 没带的：摘要里说没有，恢复时也不交回去（前端就不去动本机的烧录设置）
        let (text, summary) = export(&src, &vault, "backup-pass-1", None).unwrap();
        assert!(!summary.flash && !text.is_empty());
        assert_eq!(restore(&dst, &vault, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap().flash, None);
    }

    #[test]
    fn a_group_or_a_project_can_be_exported_on_its_own() {
        let src = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        let top = src.create_group("客户A", None).unwrap();
        let prod = src.create_group("生产", Some(&top.id)).unwrap();
        let db = src.create_group("数据库", Some(&prod.id)).unwrap();
        let other = src.create_group("别的", None).unwrap();
        let jump = src.create_connection(&conn("jump", Some(&other.id), None)).unwrap();
        let web = src.create_connection(&conn("web", Some(&prod.id), Some(&jump.id))).unwrap();
        src.create_connection(&conn("mysql", Some(&db.id), None)).unwrap();
        let stray = src.create_connection(&conn("stray", Some(&other.id), None)).unwrap();
        src.set_secret(&vault, &web.id, SecretField::Password, "web-pw").unwrap();
        src.set_secret(&vault, &stray.id, SecretField::Password, "stray-pw").unwrap();
        src.save_snippet(None, "s", "ls").unwrap();
        let parent = src.create_deploy_project("客户A项目", None).unwrap();
        let child = src.create_deploy_project("一期", Some(&parent.id)).unwrap();
        src.create_deploy_project("不相干", None).unwrap();
        let mut d = deployment("订单集群", &web.id);
        d.project = child.name.clone();
        let d = src.save_deployment(None, &d).unwrap();
        src.set_deploy_secret(&vault, &d.id, "DEFAULT_PASSWORD", "d-pw").unwrap();
        let mut lone = deployment("别处的", &stray.id);
        lone.project = "不相干".into();
        src.save_deployment(None, &lone).unwrap();

        let names = |text: &str| {
            let (_, p) = decrypt(text, "backup-pass-1").unwrap();
            let mut c: Vec<String> = p.connections.iter().map(|c| c.name.clone()).collect();
            c.sort();
            let mut g: Vec<String> = p.groups.iter().map(|g| g.name.clone()).collect();
            g.sort();
            let dep: Vec<String> = p.deployments.iter().map(|d| d.name.clone()).collect();
            let mut pr: Vec<String> = p.deploy_projects.iter().map(|p| p.name.clone()).collect();
            pr.sort();
            (c, g, dep, pr, p.snippets.len())
        };

        // 分组「生产」只到它自己：web + 它的跳板 jump；带上级「客户A」和跳板所在的「别的」；用到 web 的部署和它的项目链
        let (text, sum) = export_scoped(&src, &vault, Lock::Password("backup-pass-1"), None, Scope::Group { id: prod.id.clone(), recursive: false }).unwrap();
        assert_eq!(names(&text), (vec!["jump".into(), "web".into()], vec!["别的".into(), "客户A".into(), "生产".into()], vec!["订单集群".into()], vec!["一期".into(), "客户A项目".into()], 0));
        assert_eq!((sum.secrets, sum.flash), (2, false));
        // 带子分组：mysql 也在，「数据库」分组也在
        let (text, _) = export_scoped(&src, &vault, Lock::Password("backup-pass-1"), None, Scope::Group { id: prod.id.clone(), recursive: true }).unwrap();
        assert!(names(&text).0.contains(&"mysql".to_string()) && names(&text).1.contains(&"数据库".to_string()));
        assert!(!text.contains("stray-pw"));

        // 导进一台空的电脑：分组、跳板、部署、项目层级、密码都在
        let dst = Store::open_in_memory().unwrap();
        let vault2 = Vault::unlock(&MemorySource::default()).unwrap();
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!((r.connections_created, r.deployments_created, r.deploy_projects_created), (3, 1, 2));
        let tree = dst.list_tree().unwrap();
        assert_eq!(tree.connections.iter().find(|c| c.name == "web").unwrap().tunnel_id.as_deref(), Some(jump.id.as_str()));
        assert_eq!(tree.connections.iter().find(|c| c.name == "mysql").unwrap().group_id.as_deref(), Some(db.id.as_str()));
        let ps = dst.list_deploy_projects().unwrap();
        let p1 = ps.iter().find(|p| p.name == "一期").unwrap();
        assert_eq!(p1.parent_id.as_deref(), ps.iter().find(|p| p.name == "客户A项目").map(|p| p.id.as_str()));
        assert_eq!(dst.get_deployment(&d.id).unwrap().project, "一期");
        assert_eq!(secret(&dst, &vault2, &d.id, "DEFAULT_PASSWORD").as_deref(), Some("d-pw"));

        // 项目「客户A项目」：连同子项目「一期」和里面的部署，部署要的服务器连接（含跳板）也带上；不相干的不带
        let (text, sum) = export_scoped(&src, &vault, Lock::Password("backup-pass-1"), None, Scope::Project { id: parent.id.clone() }).unwrap();
        let (c, _, dep, pr, sn) = names(&text);
        assert_eq!((c, dep, pr, sn), (vec!["jump".into(), "web".into()], vec!["订单集群".into()], vec!["一期".into(), "客户A项目".into()], 0));
        assert_eq!(sum.deployments, 1);
        // 只导出子项目：恢复到另一台时放到最外层
        let (text, _) = export_scoped(&src, &vault, Lock::Password("backup-pass-1"), None, Scope::Project { id: child.id.clone() }).unwrap();
        let dst = Store::open_in_memory().unwrap();
        restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip, &|_| false).unwrap();
        assert_eq!(dst.list_deploy_projects().unwrap().iter().find(|p| p.name == "一期").unwrap().parent_id, None);
        // 只导出子分组「数据库」：上级也带着（恢复回原来的层级）
        let (text, _) = export_scoped(&src, &vault, Lock::Password("backup-pass-1"), None, Scope::Group { id: db.id.clone(), recursive: true }).unwrap();
        assert_eq!(names(&text).1, vec!["客户A".to_string(), "数据库".into(), "生产".into()]);
        // 不存在的分组 / 项目
        assert!(matches!(export_scoped(&src, &vault, Lock::Password("backup-pass-1"), None, Scope::Group { id: "nope".into(), recursive: true }).unwrap_err(), AppError::NotFound(_)));
        assert!(matches!(export_scoped(&src, &vault, Lock::Password("backup-pass-1"), None, Scope::Project { id: "nope".into() }).unwrap_err(), AppError::NotFound(_)));
    }

    #[test]
    fn rejects_short_password() {
        let s = Store::open_in_memory().unwrap();
        let v = Vault::unlock(&MemorySource::default()).unwrap();
        assert!(matches!(export(&s, &v, "12345", None).unwrap_err(), AppError::Invalid(_)));
    }
}
