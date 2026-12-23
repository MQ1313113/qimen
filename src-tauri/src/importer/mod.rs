//! 从其他工具导入 SSH 会话：`~/.ssh/config`、Xshell（`.xsh`）、MobaXterm（`.mxtsessions`）。
//!
//! 只导入主机、端口、用户名、认证方式、私钥路径、分组和跳板关系。
//! **不读取、不解密其他工具保存的密码**：这些工具的密码用各自的方式加密，导入后请在 Qimen 里重新输入一次。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult};
use crate::model::{ConnectionInput, ConnectionKind, DriverMode, Env};
use crate::store::Store;

mod db;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    SshConfig,
    Xshell,
    MobaXterm,
    /// Navicat「导出连接」生成的 .ncx
    Navicat,
    /// DBeaver 的 data-sources.json
    Dbeaver,
    /// DataGrip / IntelliJ 的 dataSources.xml
    DataGrip,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImportItem {
    pub name: String,
    /// 连接类型（`ConnectionKind` 的字符串形式，如 ssh / mysql / redis）
    #[serde(default = "default_kind")]
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    /// password / key / agent / interactive / unknown（SSH 连接的认证方式；数据库连接恒为 password）
    pub auth: String,
    pub key_path: Option<String>,
    /// 来源工具里的文件夹路径（用 / 分隔），导入时建成分组
    pub folder: Vec<String>,
    /// ProxyJump 等跳板的别名（同批次里按名称解析，仅 SSH）
    pub jump: Option<String>,
    pub note: Option<String>,
    /// 类型专有选项（database / filePath / db / tls / authSource / oracleConnectBy …），原样写入连接的 options
    #[serde(default)]
    pub options: serde_json::Map<String, serde_json::Value>,
    /// 环境标记：local / test / prod（DBeaver 的连接类型）
    #[serde(default)]
    pub env: Option<String>,
    /// 来源工具里内嵌的 SSH 隧道设置（Navicat / DBeaver）；导入时建成单独的 SSH 连接并关联
    #[serde(default)]
    pub ssh: Option<SshTunnelSpec>,
}

fn default_kind() -> String {
    "ssh".into()
}

impl Default for ImportItem {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: default_kind(),
            host: String::new(),
            port: 22,
            username: String::new(),
            auth: "password".into(),
            key_path: None,
            folder: Vec::new(),
            jump: None,
            note: None,
            options: Default::default(),
            env: None,
            ssh: None,
        }
    }
}

/// 数据库连接内嵌的 SSH 隧道
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SshTunnelSpec {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// password / key / agent
    pub auth: String,
    pub key_path: Option<String>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub items: Vec<ImportItem>,
    /// 被跳过的条目及原因
    pub skipped: Vec<String>,
}

// ---------------- 文本解码 ----------------

/// 识别 BOM：UTF-16 LE/BE、UTF-8；没有 BOM 时按 UTF-8 解，失败再按 GBK（中文 Windows 的 ANSI）
fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return encoding_rs::UTF_16LE.decode(&bytes[2..]).0.into_owned();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return encoding_rs::UTF_16BE.decode(&bytes[2..]).0.into_owned();
    }
    let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(body) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::GBK.decode(body).0.into_owned(),
    }
}

/// 极简 INI：返回 section → (key → value)，section 和 key 保留原大小写，查找时忽略大小写
type Ini = Vec<(String, Vec<(String, String)>)>;

fn parse_ini(text: &str) -> Ini {
    let mut out: Ini = Vec::new();
    let mut cur: Option<usize> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            out.push((line[1..line.len() - 1].trim().to_string(), Vec::new()));
            cur = Some(out.len() - 1);
            continue;
        }
        if let (Some(i), Some(eq)) = (cur, line.find('=')) {
            out[i].1.push((line[..eq].trim().to_string(), line[eq + 1..].trim().to_string()));
        }
    }
    out
}

fn ini_get<'a>(ini: &'a Ini, section: &str, key: &str) -> Option<&'a str> {
    ini.iter()
        .find(|(s, _)| s.eq_ignore_ascii_case(section))
        .and_then(|(_, kv)| kv.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)))
        .map(|(_, v)| v.as_str())
}

// ---------------- ~/.ssh/config ----------------

pub fn default_ssh_config_path() -> Option<PathBuf> {
    std::env::home_dir().map(|h| h.join(".ssh").join("config"))
}

/// 解析 OpenSSH 客户端配置。通配符 Host（含 * ?）和 `Match` 块跳过；`Host *` 里的全局默认值会应用到各条目。
pub fn parse_ssh_config(text: &str) -> Preview {
    struct Block {
        aliases: Vec<String>,
        kv: Vec<(String, String)>,
    }
    let mut blocks: Vec<Block> = Vec::new();
    let mut global: Vec<(String, String)> = Vec::new();
    let mut in_match = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let (key, val) = match line.split_once([' ', '\t', '=']) {
            Some((k, v)) => (k.trim(), v.trim().trim_start_matches('=').trim()),
            None => continue,
        };
        if key.eq_ignore_ascii_case("Host") {
            in_match = false;
            blocks.push(Block {
                aliases: val.split_whitespace().map(|s| s.trim_matches('"').to_string()).collect(),
                kv: Vec::new(),
            });
        } else if key.eq_ignore_ascii_case("Match") {
            in_match = true;
        } else if in_match {
            continue;
        } else if let Some(b) = blocks.last_mut() {
            b.kv.push((key.to_string(), val.trim_matches('"').to_string()));
        } else {
            global.push((key.to_string(), val.trim_matches('"').to_string()));
        }
    }
    // Host * 当作全局默认
    let mut defaults: Vec<(String, String)> = global;
    for b in &blocks {
        if b.aliases.iter().all(|a| a == "*") {
            defaults.extend(b.kv.iter().cloned());
        }
    }
    let get =
        |kv: &[(String, String)], k: &str| kv.iter().find(|(kk, _)| kk.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());

    let mut p = Preview::default();
    for b in &blocks {
        for alias in &b.aliases {
            if alias.contains(['*', '?', '!']) {
                if alias != "*" {
                    p.skipped.push(format!("{alias}：通配符主机，无法对应单台服务器"));
                }
                continue;
            }
            let pick = |k: &str| get(&b.kv, k).or_else(|| get(&defaults, k));
            let host = pick("HostName").unwrap_or_else(|| alias.clone());
            let port = pick("Port").and_then(|v| v.parse().ok()).unwrap_or(22);
            let username = pick("User").unwrap_or_default();
            let key_path = pick("IdentityFile");
            let jump = pick("ProxyJump")
                .map(|j| j.split(',').next().unwrap_or("").trim().to_string())
                .filter(|j| !j.is_empty());
            let note = pick("ProxyCommand").map(|_| "原配置使用 ProxyCommand，Qimen 不支持，已改为直连".to_string());
            p.items.push(ImportItem {
                name: alias.clone(),
                host,
                port,
                username,
                auth: if key_path.is_some() { "key".into() } else { "unknown".into() },
                key_path,
                folder: vec![],
                jump,
                note,
                ..Default::default()
            });
        }
    }
    p
}

// ---------------- Xshell ----------------

/// `path` 可以是单个 .xsh，或 Sessions 文件夹（递归，子文件夹成为分组）
pub fn scan_xshell(path: &Path) -> AppResult<Preview> {
    let mut p = Preview::default();
    if path.is_file() {
        parse_xsh_file(path, &[], &mut p);
        return Ok(p);
    }
    if !path.is_dir() {
        return Err(AppError::Invalid(format!("{} 不存在", path.display())));
    }
    let mut stack = vec![(path.to_path_buf(), Vec::<String>::new())];
    while let Some((dir, folder)) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)?.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let fp = e.path();
            if fp.is_dir() {
                let mut f = folder.clone();
                f.push(e.file_name().to_string_lossy().into_owned());
                stack.push((fp, f));
            } else if fp.extension().is_some_and(|x| x.eq_ignore_ascii_case("xsh")) {
                parse_xsh_file(&fp, &folder, &mut p);
            }
        }
    }
    if p.items.is_empty() && p.skipped.is_empty() {
        return Err(AppError::Invalid("该位置没有找到 .xsh 会话文件".into()));
    }
    Ok(p)
}

fn parse_xsh_file(path: &Path, folder: &[String], p: &mut Preview) {
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let Ok(bytes) = std::fs::read(path) else {
        p.skipped.push(format!("{name}：无法读取"));
        return;
    };
    match parse_xsh(&name, &decode_text(&bytes), folder) {
        Ok(item) => p.items.push(item),
        Err(reason) => p.skipped.push(format!("{name}：{reason}")),
    }
}

pub fn parse_xsh(name: &str, text: &str, folder: &[String]) -> Result<ImportItem, String> {
    let ini = parse_ini(text);
    let protocol = ini_get(&ini, "CONNECTION", "Protocol").unwrap_or("SSH");
    if !protocol.eq_ignore_ascii_case("SSH") {
        return Err(format!("协议是 {protocol}，不是 SSH"));
    }
    let host = ini_get(&ini, "CONNECTION", "Host").unwrap_or("").trim().to_string();
    if host.is_empty() {
        return Err("没有主机地址".into());
    }
    let port = ini_get(&ini, "CONNECTION", "Port").and_then(|v| v.parse().ok()).unwrap_or(22);
    let username = ini_get(&ini, "CONNECTION:AUTHENTICATION", "UserName").unwrap_or("").to_string();
    // Method：0 密码，1 公钥，2 键盘交互（不同版本略有差异，按常见值处理）
    let method = ini_get(&ini, "CONNECTION:AUTHENTICATION", "Method").unwrap_or("0");
    let user_key = ini_get(&ini, "CONNECTION:AUTHENTICATION", "UserKey").unwrap_or("").to_string();
    let (auth, note) = match method {
        "1" => (
            "key".to_string(),
            Some(if user_key.is_empty() {
                "原会话用公钥登录，请选择私钥文件".to_string()
            } else {
                format!("原会话用 Xshell 密钥库中的「{user_key}」登录，请在 Xshell 导出该私钥后在 Qimen 里选择")
            }),
        ),
        "2" => ("interactive".to_string(), None),
        _ => ("password".to_string(), Some("密码未导入，首次连接时输入并勾选记住".into())),
    };
    let desc = ini_get(&ini, "SessionInfo", "Description").filter(|d| !d.is_empty()).map(|d| d.to_string());
    Ok(ImportItem {
        name: name.to_string(),
        host,
        port,
        username,
        auth,
        key_path: None,
        folder: folder.to_vec(),
        jump: None,
        note: match (note, desc) {
            (Some(n), Some(d)) => Some(format!("{n}；备注：{d}")),
            (n, d) => n.or(d),
        },
        ..Default::default()
    })
}

// ---------------- MobaXterm ----------------

pub fn scan_mobaxterm(path: &Path) -> AppResult<Preview> {
    let bytes = std::fs::read(path).map_err(|e| AppError::Invalid(format!("无法读取 {}：{e}", path.display())))?;
    let p = parse_mxtsessions(&decode_text(&bytes));
    if p.items.is_empty() && p.skipped.is_empty() {
        return Err(AppError::Invalid("文件里没有找到会话（应为 MobaXterm 导出的 .mxtsessions）".into()));
    }
    Ok(p)
}

/// `[Bookmarks]` / `[Bookmarks_N]` 节：`SubRep=文件夹\\子文件夹`，条目 `名称=#109#0%主机%端口%用户%...`（109 = SSH）
pub fn parse_mxtsessions(text: &str) -> Preview {
    let mut p = Preview::default();
    for (section, kv) in parse_ini(text) {
        if !section.to_ascii_lowercase().starts_with("bookmarks") {
            continue;
        }
        let folder: Vec<String> = kv
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("SubRep"))
            .map(|(_, v)| v.split(['\\', '/']).filter(|s| !s.is_empty()).map(String::from).collect())
            .unwrap_or_default();
        for (name, value) in &kv {
            if name.eq_ignore_ascii_case("SubRep") || name.eq_ignore_ascii_case("ImgNum") {
                continue;
            }
            // 形如 #109#0%host%22%user%...#MobaFont%...
            let Some(rest) = value.strip_prefix('#') else { continue };
            let Some((kind, rest)) = rest.split_once('#') else { continue };
            if kind != "109" {
                let label = match kind {
                    "98" => "Telenet",
                    "91" => "RSH",
                    "128" => "RDP",
                    "140" => "FTP",
                    "150" => "SFTP",
                    "151" => "VNC",
                    _ => "非 SSH",
                };
                p.skipped.push(format!("{name}：{label} 会话"));
                continue;
            }
            let body = rest.split('#').next().unwrap_or("");
            let fields: Vec<&str> = body.split('%').collect();
            // fields[0] 是子类型标记（通常 0），之后依次 host、port、user
            let host = fields.get(1).copied().unwrap_or("").trim();
            if host.is_empty() {
                p.skipped.push(format!("{name}：没有主机地址"));
                continue;
            }
            let port = fields.get(2).and_then(|v| v.parse().ok()).unwrap_or(22);
            let username = fields.get(3).copied().unwrap_or("").to_string();
            // 私钥路径在后面的字段里，位置随版本变化：找形如路径且像密钥文件的值
            let key_path = fields.iter().skip(4).find(|f| looks_like_key_path(f)).map(|s| moba_path(s));
            let unresolved_user = username.starts_with('<') || username.is_empty();
            p.items.push(ImportItem {
                name: name.clone(),
                host: host.to_string(),
                port,
                username: if unresolved_user { String::new() } else { username },
                auth: if key_path.is_some() { "key".into() } else { "password".into() },
                key_path,
                folder: folder.clone(),
                jump: None,
                note: Some("密码未导入，首次连接时输入并勾选记住".into()),
                ..Default::default()
            });
        }
    }
    p
}

/// MobaXterm 存的路径 → 这里用的写法：反斜杠换成 `/`，开头的占位词换成用户目录下的位置。
///
/// MobaXterm 不把用户目录写死，写成 `_ProfileDir_\Downloads\x.pem`（用户目录）、`_MyDocuments_\…`（文档）、
/// `_DesktopDir_\…`（桌面）。原来原样导进来，连接时去读一个叫 `_ProfileDir_/Downloads/x.pem` 的文件，当然读不到。
/// 连接时读私钥也过一遍这个函数（[`crate::ssh`] 那边），所以以前导入的连接不用重新导
pub fn moba_path(raw: &str) -> String {
    let p = raw.trim().replace('\\', "/");
    for (mark, home) in [("_ProfileDir_", "~"), ("_MyDocuments_", "~/Documents"), ("_DesktopDir_", "~/Desktop")] {
        if let Some(rest) = p.strip_prefix(mark)
            && (rest.is_empty() || rest.starts_with('/'))
        {
            return format!("{home}{rest}");
        }
    }
    p
}

fn looks_like_key_path(f: &str) -> bool {
    let lower = f.to_ascii_lowercase();
    (lower.contains('\\') || lower.contains('/'))
        && (lower.ends_with(".ppk")
            || lower.ends_with(".pem")
            || lower.ends_with(".key")
            || lower.contains("id_rsa")
            || lower.contains("id_ed25519")
            || lower.contains("id_ecdsa"))
}

// ---------------- 扫描 / 写入 ----------------

pub fn scan(source: Source, path: Option<&Path>) -> AppResult<Preview> {
    match source {
        Source::SshConfig => {
            let p = match path {
                Some(p) => p.to_path_buf(),
                None => default_ssh_config_path().ok_or_else(|| AppError::Invalid("找不到用户目录".into()))?,
            };
            let text =
                std::fs::read_to_string(&p).map_err(|e| AppError::Invalid(format!("无法读取 {}：{e}", p.display())))?;
            Ok(parse_ssh_config(&text))
        }
        Source::Xshell => {
            scan_xshell(path.ok_or_else(|| AppError::Invalid("请选择 .xsh 文件或 Sessions 文件夹".into()))?)
        }
        Source::MobaXterm => scan_mobaxterm(path.ok_or_else(|| AppError::Invalid("请选择 .mxtsessions 文件".into()))?),
        Source::Navicat => db::scan_navicat(path.ok_or_else(|| AppError::Invalid("请选择 Navicat 导出的 .ncx 文件".into()))?),
        Source::Dbeaver => db::scan_dbeaver(path),
        Source::DataGrip => db::scan_datagrip(path.ok_or_else(|| AppError::Invalid("请选择 dataSources.xml".into()))?),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub created: usize,
    pub groups_created: usize,
    /// 为内嵌隧道自动创建的 SSH 连接数
    pub tunnels_created: usize,
    /// 跳板别名找不到对应条目的连接
    pub unresolved_jumps: Vec<String>,
}

/// 把条目写入配置库。`root_group` 为导入的根分组；来源里的文件夹在其下逐层建立（已存在同名分组则复用）。
pub fn apply(store: &Store, items: &[ImportItem], root_group: Option<&str>) -> AppResult<ImportResult> {
    let tree = store.list_tree()?;
    // (parent_id, name) → group_id，用于复用已存在的分组
    let mut groups: HashMap<(Option<String>, String), String> =
        tree.groups.iter().map(|g| ((g.parent_id.clone(), g.name.clone()), g.id.clone())).collect();
    let mut groups_created = 0;
    let mut ensure_folder = |folder: &[String]| -> AppResult<Option<String>> {
        let mut parent: Option<String> = root_group.map(String::from);
        for name in folder {
            let key = (parent.clone(), name.clone());
            let id = match groups.get(&key) {
                Some(id) => id.clone(),
                None => {
                    let g = store.create_group(name, parent.as_deref())?;
                    groups_created += 1;
                    groups.insert(key, g.id.clone());
                    g.id
                }
            };
            parent = Some(id);
        }
        Ok(parent)
    };

    // 先建所有连接，再回填跳板（跳板可能在后面）
    let mut created_ids: HashMap<String, String> = HashMap::new();
    let mut created = 0;
    let mut tunnels_created = 0;
    // 内嵌的 SSH 隧道：同一台跳板只建一条；本机已有同主机 / 端口 / 用户的 SSH 连接则直接复用
    let mut tunnel_ids: HashMap<(String, u16, String), String> = tree
        .connections
        .iter()
        .filter(|c| c.kind == ConnectionKind::Ssh)
        .map(|c| ((c.host.clone(), c.port.unwrap_or(22), c.username.clone()), c.id.clone()))
        .collect();
    for it in items {
        let group_id = ensure_folder(&it.folder)?;
        let kind: ConnectionKind =
            it.kind.parse().map_err(|_| AppError::Invalid(format!("{}：未知的连接类型 {}", it.name, it.kind)))?;
        let mut options = it.options.clone();
        if kind == ConnectionKind::Ssh {
            options.insert(
                "auth".into(),
                serde_json::Value::String(
                    match it.auth.as_str() {
                        "key" => "key",
                        "agent" => "agent",
                        "interactive" => "interactive",
                        _ => "password",
                    }
                    .into(),
                ),
            );
            if let Some(k) = &it.key_path {
                options.insert("privateKeyPath".into(), serde_json::Value::String(k.clone()));
            }
        }
        if let Some(n) = &it.note {
            options.insert("importNote".into(), serde_json::Value::String(n.clone()));
        }
        let tunnel_id = match &it.ssh {
            Some(t) => {
                let key = (t.host.clone(), t.port, t.username.clone());
                let id = match tunnel_ids.get(&key) {
                    Some(id) => id.clone(),
                    None => {
                        let mut o = serde_json::Map::new();
                        o.insert(
                            "auth".into(),
                            serde_json::Value::String(
                                match t.auth.as_str() {
                                    "key" => "key",
                                    "agent" => "agent",
                                    _ => "password",
                                }
                                .into(),
                            ),
                        );
                        if let Some(k) = &t.key_path {
                            o.insert("privateKeyPath".into(), serde_json::Value::String(k.clone()));
                        }
                        o.insert(
                            "importNote".into(),
                            serde_json::Value::String(format!("由「{}」的 SSH 隧道设置自动创建；密码未导入", it.name)),
                        );
                        let c = store.create_connection(&ConnectionInput {
                            group_id: group_id.clone(),
                            kind: ConnectionKind::Ssh,
                            name: format!("跳板 {}", t.host),
                            host: t.host.clone(),
                            port: Some(t.port),
                            username: t.username.clone(),
                            env: Env::Local,
                            driver_mode: DriverMode::Native,
                            tunnel_id: None,
                            options: serde_json::Value::Object(o),
                            deploy_project: None,
                        })?;
                        tunnels_created += 1;
                        tunnel_ids.insert(key, c.id.clone());
                        c.id
                    }
                };
                Some(id)
            }
            None => None,
        };
        let env = it.env.as_deref().and_then(|e| e.parse::<Env>().ok()).unwrap_or(Env::Local);
        let driver_mode = if matches!(kind, ConnectionKind::Oracle | ConnectionKind::Dameng | ConnectionKind::CustomJdbc) {
            DriverMode::Jdbc
        } else {
            DriverMode::Native
        };
        let input = ConnectionInput {
            group_id,
            kind,
            name: it.name.clone(),
            host: it.host.clone(),
            port: (it.port > 0).then_some(it.port),
            username: it.username.clone(),
            env,
            driver_mode,
            tunnel_id,
            options: serde_json::Value::Object(options),
            deploy_project: None,
        };
        let c = store.create_connection(&input)?;
        created_ids.insert(it.name.clone(), c.id.clone());
        created += 1;
    }
    let mut unresolved = Vec::new();
    for it in items.iter().filter(|i| i.jump.is_some()) {
        let alias = it.jump.as_deref().unwrap();
        let (Some(conn_id), Some(jump_id)) = (created_ids.get(&it.name), created_ids.get(alias)) else {
            unresolved.push(format!("{} → {alias}", it.name));
            continue;
        };
        let mut c = store.get_connection(conn_id)?;
        c.tunnel_id = Some(jump_id.clone());
        let input = ConnectionInput {
            group_id: c.group_id,
            kind: c.kind,
            name: c.name,
            host: c.host,
            port: c.port,
            username: c.username,
            env: c.env,
            driver_mode: c.driver_mode,
            tunnel_id: c.tunnel_id,
            options: c.options,
            deploy_project: None,
        };
        store.update_connection(conn_id, &input)?;
    }
    Ok(ImportResult { created, groups_created, tunnels_created, unresolved_jumps: unresolved })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_config_blocks_defaults_and_jump() {
        let text = r#"
# comment
Host *
    User deploy
    ServerAliveInterval 30

Host jump
    HostName 203.0.113.10
    Port 2222
    IdentityFile ~/.ssh/jump_key

Host web db
    HostName 10.0.0.%h
    ProxyJump jump
Host web
    HostName 10.0.0.8
    User root
Host *.internal
    User ops
Match host legacy
    User old
Host proxycmd
    ProxyCommand ssh -W %h:%p gw
"#;
        let p = parse_ssh_config(text);
        let names: Vec<&str> = p.items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["jump", "web", "db", "web", "proxycmd"]);
        let jump = &p.items[0];
        assert_eq!((jump.host.as_str(), jump.port, jump.username.as_str()), ("203.0.113.10", 2222, "deploy"));
        assert_eq!(jump.auth, "key");
        assert_eq!(jump.key_path.as_deref(), Some("~/.ssh/jump_key"));
        assert_eq!(p.items[2].jump.as_deref(), Some("jump"));
        assert_eq!(p.items[3].username, "root");
        assert!(p.items[4].note.as_deref().unwrap().contains("ProxyCommand"));
        assert!(p.skipped.iter().any(|s| s.starts_with("*.internal")));
    }

    #[test]
    fn xshell_utf16_and_gbk() {
        let body = "[CONNECTION]\r\nHost=192.168.1.20\r\nPort=22022\r\nProtocol=SSH\r\n[CONNECTION:AUTHENTICATION]\r\nUserName=admin\r\nMethod=0\r\nPassword=AAAA\r\n[SessionInfo]\r\nDescription=生产网关\r\n";
        // Xshell 6+：UTF-16 LE 带 BOM
        let mut utf16 = vec![0xFF, 0xFE];
        for u in body.encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        let item = parse_xsh("网关", &decode_text(&utf16), &["生产".into()]).unwrap();
        assert_eq!(
            (item.host.as_str(), item.port, item.username.as_str(), item.auth.as_str()),
            ("192.168.1.20", 22022, "admin", "password")
        );
        assert_eq!(item.folder, vec!["生产"]);
        assert!(item.note.as_deref().unwrap().contains("生产网关"));
        assert!(!item.note.as_deref().unwrap().contains("AAAA"), "不得带出密码字段");

        // 老版本：GBK
        let (gbk, _, _) = encoding_rs::GBK.encode(body);
        let item = parse_xsh("老会话", &decode_text(&gbk), &[]).unwrap();
        assert_eq!(item.host, "192.168.1.20");

        let telnet = "[CONNECTION]\nHost=1.2.3.4\nProtocol=TELNET\n";
        assert!(parse_xsh("t", telnet, &[]).unwrap_err().contains("TELNET"));
        let key = "[CONNECTION]\nHost=h\n[CONNECTION:AUTHENTICATION]\nUserName=u\nMethod=1\nUserKey=mykey\n";
        let item = parse_xsh("k", key, &[]).unwrap();
        assert_eq!(item.auth, "key");
        assert!(item.note.as_deref().unwrap().contains("mykey"));
    }

    #[test]
    fn mobaxterm_sessions() {
        let text = "[Bookmarks]\nSubRep=\nImgNum=42\nweb-01=#109#0%10.0.0.1%22%root%%-1%-1%%%22%%0%0%0%%%-1%0%0%0%%1080%%0%0%1#MobaFont%10%0%0%-1%15%236,236,236%30,30,30%180,180,192%0%-1%0%%xterm%-1%-1%_Std_Colors_0_%80%24%0%1%-1%<none>%%0%0%-1#0# #-1\n\
[Bookmarks_1]\nSubRep=生产\\数据库\nImgNum=41\ndb=#109#0%10.0.0.9%2200%dba%%-1%-1%%%22%%0%0%0%C:\\keys\\dba.ppk%%-1%0%0%0%%1080%%0%0%1#MobaFont\nrdp-box=#128#0%10.0.0.3%3389%user%\n";
        let p = parse_mxtsessions(text);
        assert_eq!(p.items.len(), 2);
        assert_eq!((p.items[0].host.as_str(), p.items[0].port, p.items[0].username.as_str()), ("10.0.0.1", 22, "root"));
        assert!(p.items[0].folder.is_empty());
        let db = &p.items[1];
        assert_eq!(db.folder, vec!["生产", "数据库"]);
        assert_eq!(db.auth, "key");
        assert_eq!(db.key_path.as_deref(), Some("C:/keys/dba.ppk"));
        assert!(p.skipped.iter().any(|s| s.contains("rdp-box") && s.contains("RDP")));
    }

    #[test]
    fn mobaxterm_path_placeholders_become_real_places() {
        // 用户目录下的私钥：MobaXterm 写的是占位词，不是真实的目录
        let text = "[Bookmarks]\nSubRep=\nImgNum=42\nfe=#109#0%8.8.4.4%22%root%%-1%-1%%%22%%0%0%0%_ProfileDir_\\Downloads\\前端开发.pem%%-1%0%0%0%%1080%%0%0%1#MobaFont\n";
        let p = parse_mxtsessions(text);
        assert_eq!(p.items[0].key_path.as_deref(), Some("~/Downloads/前端开发.pem"));
        assert_eq!(p.items[0].auth, "key");
        assert_eq!(moba_path("_MyDocuments_\\keys\\a.ppk"), "~/Documents/keys/a.ppk");
        assert_eq!(moba_path("_DesktopDir_/id_rsa"), "~/Desktop/id_rsa");
        assert_eq!(moba_path("_ProfileDir_"), "~");
        // 已经换过的、普通的路径不动；只是名字以占位词开头的不算
        assert_eq!(moba_path("~/Downloads/a.pem"), "~/Downloads/a.pem");
        assert_eq!(moba_path("/home/me/.ssh/id_ed25519"), "/home/me/.ssh/id_ed25519");
        assert_eq!(moba_path("_ProfileDir_backup/a.pem"), "_ProfileDir_backup/a.pem");
    }

    #[test]
    fn apply_creates_groups_and_resolves_jumps() {
        let store = Store::open_in_memory().unwrap();
        let root = store.create_group("导入", None).unwrap();
        let items = vec![
            ImportItem {
                name: "jump".into(),
                host: "j".into(),
                port: 22,
                username: "u".into(),
                auth: "key".into(),
                key_path: Some("~/.ssh/k".into()),
                folder: vec![],
                jump: None,
                note: None,
                ..Default::default()
            },
            ImportItem {
                name: "web".into(),
                host: "w".into(),
                port: 22,
                username: "".into(),
                auth: "unknown".into(),
                key_path: None,
                folder: vec!["生产".into(), "前端".into()],
                jump: Some("jump".into()),
                note: None,
                ..Default::default()
            },
            ImportItem {
                name: "api".into(),
                host: "a".into(),
                port: 22,
                username: "".into(),
                auth: "password".into(),
                key_path: None,
                folder: vec!["生产".into()],
                jump: Some("missing".into()),
                note: None,
                ..Default::default()
            },
        ];
        let r = apply(&store, &items, Some(&root.id)).unwrap();
        assert_eq!((r.created, r.groups_created), (3, 2));
        assert_eq!(r.unresolved_jumps, vec!["api → missing"]);
        let tree = store.list_tree().unwrap();
        let web = tree.connections.iter().find(|c| c.name == "web").unwrap();
        let jump = tree.connections.iter().find(|c| c.name == "jump").unwrap();
        assert_eq!(web.tunnel_id.as_deref(), Some(jump.id.as_str()));
        assert_eq!(jump.options["privateKeyPath"], "~/.ssh/k");
        let front = tree.groups.iter().find(|g| g.name == "前端").unwrap();
        let prod = tree.groups.iter().find(|g| g.name == "生产").unwrap();
        assert_eq!(front.parent_id.as_deref(), Some(prod.id.as_str()));
        assert_eq!(prod.parent_id.as_deref(), Some(root.id.as_str()));
        // 再导一次：分组复用，不重复创建
        let r2 = apply(&store, &items[1..2], Some(&root.id)).unwrap();
        assert_eq!(r2.groups_created, 0);
    }

    #[test]
    fn apply_db_items_create_and_reuse_tunnels() {
        let store = Store::open_in_memory().unwrap();
        let tunnel = SshTunnelSpec { host: "203.0.113.10".into(), port: 2222, username: "deploy".into(), auth: "key".into(), key_path: Some("~/.ssh/k".into()) };
        let mut mysql = ImportItem {
            name: "订单库".into(),
            kind: "mysql".into(),
            host: "10.0.0.5".into(),
            port: 3306,
            username: "app".into(),
            folder: vec!["生产".into()],
            env: Some("prod".into()),
            ssh: Some(tunnel.clone()),
            ..Default::default()
        };
        mysql.options.insert("database".into(), serde_json::Value::String("orders".into()));
        let mut redis = ImportItem { name: "cache".into(), kind: "redis".into(), host: "r".into(), port: 6379, ssh: Some(tunnel.clone()), ..Default::default() };
        redis.options.insert("db".into(), serde_json::Value::from(3));
        let mut sqlite = ImportItem { name: "本地".into(), kind: "sqlite".into(), host: String::new(), port: 0, ..Default::default() };
        sqlite.options.insert("filePath".into(), serde_json::Value::String("/tmp/a.db".into()));
        let oracle = ImportItem { name: "ERP".into(), kind: "oracle".into(), host: "ora".into(), port: 1521, username: "erp".into(), ..Default::default() };

        let r = apply(&store, &[mysql, redis, sqlite, oracle], None).unwrap();
        assert_eq!((r.created, r.tunnels_created, r.groups_created), (4, 1, 1), "两条共用一台跳板只建一条");
        let tree = store.list_tree().unwrap();
        let jump = tree.connections.iter().find(|c| c.kind == ConnectionKind::Ssh).expect("应自动创建跳板连接");
        assert_eq!((jump.host.as_str(), jump.port, jump.username.as_str()), ("203.0.113.10", Some(2222), "deploy"));
        assert_eq!(jump.options["auth"], "key");
        let m = tree.connections.iter().find(|c| c.name == "订单库").unwrap();
        assert_eq!((m.kind, m.env, m.tunnel_id.as_deref()), (ConnectionKind::Mysql, Env::Prod, Some(jump.id.as_str())));
        assert_eq!(m.options["database"], "orders");
        let c = tree.connections.iter().find(|c| c.name == "cache").unwrap();
        assert_eq!((c.kind, c.tunnel_id.as_deref()), (ConnectionKind::Redis, Some(jump.id.as_str())));
        let s = tree.connections.iter().find(|c| c.name == "本地").unwrap();
        assert_eq!((s.kind, s.port, s.options["filePath"].as_str()), (ConnectionKind::Sqlite, None, Some("/tmp/a.db")));
        let o = tree.connections.iter().find(|c| c.name == "ERP").unwrap();
        assert_eq!(o.driver_mode, DriverMode::Jdbc);

        // 再导入一个同跳板的库：复用已有的跳板连接，不再新建
        let pg = ImportItem { name: "报表".into(), kind: "postgres".into(), host: "pg".into(), port: 5432, ssh: Some(tunnel), ..Default::default() };
        let r2 = apply(&store, &[pg], None).unwrap();
        assert_eq!(r2.tunnels_created, 0);
        assert_eq!(store.list_tree().unwrap().connections.iter().filter(|c| c.kind == ConnectionKind::Ssh).count(), 1);
        // 未知类型报错
        let bad = ImportItem { name: "x".into(), kind: "foo".into(), host: "h".into(), ..Default::default() };
        assert!(matches!(apply(&store, &[bad], None), Err(AppError::Invalid(_))));
    }
}
