//! 数据库 / Redis 客户端的连接导入：Navicat（`.ncx`）、DBeaver（`data-sources.json` / `.dbp` 项目导出）、DataGrip（`dataSources.xml`）。
//!
//! 只导入地址、端口、用户名、库名、分组、环境标记和内嵌的 SSH 隧道设置。
//! **不读取任何密码**（Navicat 的密码字段、DBeaver 的 credentials 一律忽略）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{ImportItem, Preview, SshTunnelSpec, decode_text};
use crate::error::{AppError, AppResult};
use crate::model::ConnectionKind;

const PASSWORD_NOTE: &str = "密码未导入，首次连接时输入并勾选记住";

pub fn default_port(kind: ConnectionKind) -> u16 {
    match kind {
        ConnectionKind::Ssh => 22,
        ConnectionKind::Redis => 6379,
        ConnectionKind::Mysql => 3306,
        ConnectionKind::Postgres => 5432,
        ConnectionKind::Sqlite => 0,
        ConnectionKind::SqlServer => 1433,
        ConnectionKind::Kingbase => 54321,
        ConnectionKind::ClickHouse => 8123,
        ConnectionKind::MongoDb => 27017,
        ConnectionKind::Oracle => 1521,
        ConnectionKind::Dameng => 5236,
        ConnectionKind::CustomJdbc => 0,
    }
}

// ---------------- JDBC URL ----------------

#[derive(Debug, Default, Clone, PartialEq)]
pub struct JdbcParts {
    /// 小写的协议名：mysql / postgresql / sqlserver / oracle / sqlite / clickhouse / redis / mongodb / kingbase8 / dm …
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    /// 库名；SQLite 为文件路径；Oracle 为服务名或 SID
    pub database: String,
    pub user: Option<String>,
    /// Oracle：database 是 SID 而不是服务名
    pub oracle_sid: bool,
    /// 无法完整解析时的说明
    pub note: Option<String>,
}

/// `host`、`host:port`、`[v6]`、`[v6]:port`
fn split_host_port(s: &str) -> (String, Option<u16>) {
    let s = s.trim();
    if let Some(rest) = s.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').unwrap_or((rest, ""));
        let port = tail.strip_prefix(':').and_then(|p| p.parse().ok());
        return (host.to_string(), port);
    }
    match s.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => match p.parse::<u16>() {
            Ok(port) => (h.to_string(), Some(port)),
            Err(_) => (s.to_string(), None),
        },
        _ => (s.to_string(), None),
    }
}

pub fn parse_jdbc_url(raw: &str) -> Option<JdbcParts> {
    let url = raw.trim();
    let rest = url.strip_prefix("jdbc:").unwrap_or(url);
    let (scheme, after) = rest.split_once(':')?;
    let scheme = scheme.to_ascii_lowercase();
    let mut p = JdbcParts { scheme: scheme.clone(), ..Default::default() };
    match scheme.as_str() {
        "sqlite" => {
            // jdbc:sqlite:/path/to.db  |  jdbc:sqlite:C:\path\to.db  |  jdbc:sqlite::memory:
            p.database = after.split(['?', ';']).next().unwrap_or("").to_string();
            Some(p)
        }
        "oracle" => {
            // oracle:thin:@//host:port/service | oracle:thin:@host:port:sid | oracle:thin:@host:port/service | oracle:thin:user/pw@…
            let at = after.find('@')?;
            let before = &after[..at];
            if let Some((_, cred)) = before.split_once(':')
                && let Some((u, _)) = cred.split_once('/')
                && !u.is_empty()
            {
                p.user = Some(u.to_string());
            }
            let target = &after[at + 1..];
            if target.starts_with('(') {
                p.note = Some("Oracle TNS 描述符无法自动解析，请手动填写主机和服务名".into());
                return Some(p);
            }
            let target = target.strip_prefix("//").unwrap_or(target);
            let (hp, db, by_sid) = match target.split_once('/') {
                Some((hp, svc)) => (hp, svc, false),
                None => {
                    // host:port:sid 或 host:sid
                    match target.rsplit_once(':') {
                        Some((hp, sid)) if !sid.is_empty() && !sid.chars().all(|c| c.is_ascii_digit()) => (hp, sid, true),
                        _ => (target, "", false),
                    }
                }
            };
            let (host, port) = split_host_port(hp);
            p.host = host;
            p.port = port;
            p.database = db.split('?').next().unwrap_or("").to_string();
            p.oracle_sid = by_sid;
            Some(p)
        }
        "sqlserver" => {
            // sqlserver://host[\instance][:port][;databaseName=db;user=u;…]
            let after = after.strip_prefix("//")?;
            let (authority, props) = after.split_once(';').unwrap_or((after, ""));
            let (hp, instance) = match authority.split_once('\\') {
                Some((h, inst)) => {
                    // 实例名后面可能还跟 :port
                    let (inst, port) = split_host_port(inst);
                    (format!("{h}{}", port.map(|p| format!(":{p}")).unwrap_or_default()), Some(inst))
                }
                None => (authority.to_string(), None),
            };
            let (host, port) = split_host_port(&hp);
            p.host = host;
            p.port = port;
            for kv in props.split(';') {
                if let Some((k, v)) = kv.split_once('=') {
                    let k = k.trim().to_ascii_lowercase();
                    if k == "databasename" || k == "database" {
                        p.database = v.trim().to_string();
                    } else if k == "user" || k == "username" {
                        p.user = Some(v.trim().to_string());
                    }
                }
            }
            if let Some(inst) = instance.filter(|s| !s.is_empty()) {
                p.note = Some(format!("原连接使用命名实例「{inst}」，请确认端口（实例默认用动态端口）"));
            }
            Some(p)
        }
        _ => {
            // 通用：scheme[:sub]://[user[:pw]@]host[:port][,host2…][/db][?params]
            let i = after.find("//")?;
            let after = &after[i + 2..];
            let (authority, path) = match after.split_once('/') {
                Some((a, b)) => (a, Some(b)),
                None => (after, None),
            };
            let authority = match authority.rsplit_once('@') {
                Some((cred, hp)) => {
                    let u = cred.split(':').next().unwrap_or("");
                    if !u.is_empty() {
                        p.user = Some(percent_decode(u));
                    }
                    hp
                }
                None => authority,
            };
            let first = authority.split(',').next().unwrap_or("");
            let (host, port) = split_host_port(first);
            p.host = host;
            p.port = port;
            p.database = path.map(|s| s.split(['?', ';']).next().unwrap_or("")).unwrap_or("").to_string();
            if authority.contains(',') {
                p.note = Some("原连接配置了多个主机，只导入了第一个".into());
            }
            Some(p)
        }
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (hex(b.get(i + 1).copied()), hex(b.get(i + 2).copied()))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: Option<u8>) -> Option<u8> {
    match c? {
        c @ b'0'..=b'9' => Some(c - b'0'),
        c @ b'a'..=b'f' => Some(c - b'a' + 10),
        c @ b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

pub fn kind_from_scheme(scheme: &str) -> Option<ConnectionKind> {
    Some(match scheme {
        "mysql" | "mariadb" => ConnectionKind::Mysql,
        "postgresql" | "postgres" => ConnectionKind::Postgres,
        "sqlserver" => ConnectionKind::SqlServer,
        "oracle" => ConnectionKind::Oracle,
        "sqlite" => ConnectionKind::Sqlite,
        "clickhouse" => ConnectionKind::ClickHouse,
        "redis" => ConnectionKind::Redis,
        "mongodb" | "mongodb+srv" => ConnectionKind::MongoDb,
        "kingbase8" | "kingbase" => ConnectionKind::Kingbase,
        "dm" => ConnectionKind::Dameng,
        _ => return None,
    })
}

/// 把解析出的主机 / 端口 / 库名填进条目（按类型放到正确的 options 键）
fn fill_target(item: &mut ImportItem, kind: ConnectionKind, host: &str, port: Option<u16>, database: &str) {
    item.kind = kind.as_str().to_string();
    match kind {
        ConnectionKind::Sqlite => {
            item.host = String::new();
            item.port = 0;
            if !database.is_empty() {
                item.options.insert("filePath".into(), Value::String(database.to_string()));
            }
        }
        ConnectionKind::CustomJdbc => {
            item.host = host.to_string();
            item.port = port.unwrap_or(0);
        }
        _ => {
            item.host = host.to_string();
            item.port = port.unwrap_or_else(|| default_port(kind));
            if !database.is_empty() {
                let key = if kind == ConnectionKind::Redis { "db" } else { "database" };
                let v = if kind == ConnectionKind::Redis {
                    database.parse::<u64>().map(Value::from).unwrap_or(Value::String(database.to_string()))
                } else {
                    Value::String(database.to_string())
                };
                item.options.insert(key.into(), v);
            }
        }
    }
}

fn truthy(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on")
}

// ---------------- Navicat .ncx ----------------

fn attr<'a>(n: &roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    n.attributes().find(|a| a.name().eq_ignore_ascii_case(name)).map(|a| a.value())
}

fn attr_nonempty<'a>(n: &roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    attr(n, name).map(str::trim).filter(|v| !v.is_empty())
}

pub fn scan_navicat(path: &Path) -> AppResult<Preview> {
    let bytes = std::fs::read(path).map_err(|e| AppError::Invalid(format!("无法读取 {}：{e}", path.display())))?;
    let p = parse_ncx(&decode_text(&bytes))?;
    if p.items.is_empty() && p.skipped.is_empty() {
        return Err(AppError::Invalid("文件里没有找到连接（应为 Navicat「导出连接」生成的 .ncx 文件）".into()));
    }
    Ok(p)
}

/// `<Connections Ver="…"><Connection ConnType="MYSQL" ConnectionName="…" Host="…" Port="…" UserName="…" Database="…" SSH="true" SSH_Host=… /></Connections>`
/// 分组容器元素（任何包含 Connection 的非 Connection 元素）按其 Name 属性建成分组。
pub fn parse_ncx(text: &str) -> AppResult<Preview> {
    let doc = roxmltree::Document::parse(text.trim_start())
        .map_err(|e| AppError::Invalid(format!("不是有效的 .ncx 文件：{e}")))?;
    let mut p = Preview::default();
    let mut folder = Vec::new();
    walk_ncx(doc.root_element(), &mut folder, &mut p);
    Ok(p)
}

fn walk_ncx(node: roxmltree::Node, folder: &mut Vec<String>, p: &mut Preview) {
    for child in node.children().filter(|c| c.is_element()) {
        if child.tag_name().name().eq_ignore_ascii_case("Connection") {
            match ncx_connection(&child, folder) {
                Ok(item) => p.items.push(item),
                Err(reason) => p.skipped.push(reason),
            }
            continue;
        }
        // 分组：Navicat 的导出里分组是包含子 Connection 的容器元素
        let has_conn = child.descendants().any(|d| d.is_element() && d.tag_name().name().eq_ignore_ascii_case("Connection"));
        if !has_conn {
            continue;
        }
        let name = attr_nonempty(&child, "Name")
            .or_else(|| attr_nonempty(&child, "GroupName"))
            .or_else(|| attr_nonempty(&child, "ConnGroupName"))
            .or_else(|| attr_nonempty(&child, "ConnectionName"));
        match name {
            Some(n) => {
                folder.push(n.to_string());
                walk_ncx(child, folder, p);
                folder.pop();
            }
            None => walk_ncx(child, folder, p),
        }
    }
}

fn ncx_connection(n: &roxmltree::Node, folder: &[String]) -> Result<ImportItem, String> {
    let name = attr_nonempty(n, "ConnectionName").unwrap_or("（未命名）").to_string();
    let conn_type = attr_nonempty(n, "ConnType").unwrap_or("").to_ascii_uppercase();
    let kind = match conn_type.as_str() {
        "MYSQL" | "MARIADB" => ConnectionKind::Mysql,
        "PG" | "POSTGRESQL" | "POSTGRES" => ConnectionKind::Postgres,
        "ORACLE" => ConnectionKind::Oracle,
        "SQLSERVER" | "MSSQL" => ConnectionKind::SqlServer,
        "SQLITE" => ConnectionKind::Sqlite,
        "MONGODB" => ConnectionKind::MongoDb,
        "REDIS" => ConnectionKind::Redis,
        other => return Err(format!("{name}：{} 类型暂不支持", if other.is_empty() { "未知" } else { other })),
    };
    let mut item = ImportItem {
        name: name.clone(),
        username: attr_nonempty(n, "UserName").unwrap_or("").to_string(),
        auth: "password".into(),
        folder: folder.to_vec(),
        note: Some(PASSWORD_NOTE.into()),
        ..Default::default()
    };
    let mut notes: Vec<String> = Vec::new();

    if kind == ConnectionKind::Sqlite {
        let file = attr_nonempty(n, "DatabaseFileName").or_else(|| attr_nonempty(n, "Database")).unwrap_or("");
        fill_target(&mut item, kind, "", None, file);
    } else {
        let mut host = attr_nonempty(n, "Host").unwrap_or("").to_string();
        let mut port: Option<u16> = attr_nonempty(n, "Port").and_then(|v| v.parse().ok());
        // SQL Server 常写成 host,port 或 host\instance
        if kind == ConnectionKind::SqlServer {
            if let Some((h, p)) = host.split_once(',') {
                if port.is_none() {
                    port = p.trim().parse().ok();
                }
                host = h.trim().to_string();
            }
            if let Some((h, inst)) = host.split_once('\\') {
                notes.push(format!("原连接使用命名实例「{inst}」，请确认端口"));
                host = h.to_string();
            }
        }
        if host.is_empty() {
            return Err(format!("{name}：没有主机地址"));
        }
        let database = match kind {
            ConnectionKind::Oracle => attr_nonempty(n, "Database").or_else(|| attr_nonempty(n, "ServiceName")).unwrap_or(""),
            ConnectionKind::Redis => attr_nonempty(n, "Database").or_else(|| attr_nonempty(n, "RedisDatabase")).unwrap_or(""),
            _ => attr_nonempty(n, "Database").or_else(|| attr_nonempty(n, "InitialDatabase")).unwrap_or(""),
        };
        fill_target(&mut item, kind, &host, port, database);
        if kind == ConnectionKind::Oracle {
            let by_sid = attr_nonempty(n, "ServiceNameType")
                .or_else(|| attr_nonempty(n, "OracleType"))
                .is_some_and(|v| v.eq_ignore_ascii_case("SID"));
            item.options.insert("oracleConnectBy".into(), Value::String(if by_sid { "sid" } else { "service" }.into()));
        }
        if kind == ConnectionKind::MongoDb
            && let Some(a) = attr_nonempty(n, "MongoDBAuthDatabase").or_else(|| attr_nonempty(n, "AuthDatabase"))
        {
            item.options.insert("authSource".into(), Value::String(a.to_string()));
        }
    }

    // SSL
    if attr(n, "SSL").or_else(|| attr(n, "UseSSL")).is_some_and(truthy) {
        let v = match kind {
            ConnectionKind::Redis | ConnectionKind::MongoDb => Value::Bool(true),
            _ => Value::String("require".into()),
        };
        item.options.insert("tls".into(), v);
    }
    // SSH 隧道
    if attr(n, "SSH").is_some_and(truthy) {
        match attr_nonempty(n, "SSH_Host") {
            Some(h) => {
                let key_path = attr_nonempty(n, "SSH_PrivateKey").map(|k| k.replace('\\', "/"));
                let method_is_key = attr_nonempty(n, "SSH_AuthenMethod")
                    .or_else(|| attr_nonempty(n, "SSH_AuthMethod"))
                    .is_some_and(|m| m.to_ascii_lowercase().contains("key") || m == "1");
                let use_key = key_path.is_some() || method_is_key;
                item.ssh = Some(SshTunnelSpec {
                    host: h.to_string(),
                    port: attr_nonempty(n, "SSH_Port").and_then(|v| v.parse().ok()).unwrap_or(22),
                    username: attr_nonempty(n, "SSH_UserName").unwrap_or("").to_string(),
                    auth: if use_key { "key" } else { "password" }.into(),
                    key_path,
                });
            }
            None => notes.push("原连接开启了 SSH 隧道但没有跳板地址，已改为直连".into()),
        }
    }
    if attr(n, "HTTP").is_some_and(truthy) {
        notes.push("原连接使用 HTTP 隧道，Qimen 不支持，已改为直连".into());
    }
    if !notes.is_empty() {
        item.note = Some(format!("{PASSWORD_NOTE}；{}", notes.join("；")));
    }
    Ok(item)
}

// ---------------- DBeaver data-sources.json ----------------

pub fn default_dbeaver_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = PathBuf::from(std::env::var_os("APPDATA")?).join("DBeaverData");
    #[cfg(target_os = "macos")]
    let base = std::env::home_dir()?.join("Library").join("DBeaverData");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let base = std::env::home_dir()?.join(".local").join("share").join("DBeaverData");
    Some(base.join("workspace6").join("General").join(".dbeaver").join("data-sources.json"))
}

pub fn scan_dbeaver(path: Option<&Path>) -> AppResult<Preview> {
    let p = match path {
        Some(p) => p.to_path_buf(),
        None => default_dbeaver_path().ok_or_else(|| AppError::Invalid("找不到用户目录".into()))?,
    };
    let is_zip = p
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("dbp") || e.eq_ignore_ascii_case("zip"))
        || is_zip_file(&p);
    if is_zip {
        return scan_dbp(&p);
    }
    let text = std::fs::read_to_string(&p)
        .map_err(|e| AppError::Invalid(format!("无法读取 {}：{e}（DBeaver 未安装，或请手动选择 data-sources.json / .dbp）", p.display())))?;
    parse_dbeaver(&text)
}

fn is_zip_file(p: &Path) -> bool {
    std::fs::File::open(p)
        .ok()
        .and_then(|mut f| {
            let mut head = [0u8; 4];
            std::io::Read::read_exact(&mut f, &mut head).ok().map(|_| head == *b"PK\x03\x04")
        })
        .unwrap_or(false)
}

/// DBeaver「导出项目」生成的 `.dbp`：zip 包，连接在 `projects/<项目名>/.dbeaver/data-sources.json`。
/// 一个文件里可能有多个项目，全部合并导入；包里的 credentials-config.json 一律不读。
pub fn scan_dbp(path: &Path) -> AppResult<Preview> {
    let file = std::fs::File::open(path)
        .map_err(|e| AppError::Invalid(format!("无法打开 {}：{e}", path.display())))?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|_| AppError::Invalid("这不是有效的 .dbp 文件（应为 DBeaver「导出项目」生成的文件）".into()))?;
    let mut projects: Vec<(String, String)> = Vec::new(); // (项目名, 内容)
    for i in 0..zip.len() {
        let mut entry = match zip.by_index(i) {
            Ok(e) => e,
            Err(_) => continue,
        };
        let Ok(name) = entry.name().map(|n| n.to_string()) else {
            continue;
        };
        // 只认每个项目的 data-sources.json；.bak 是备份副本，跳过
        let marker = "/.dbeaver/data-sources.json";
        if !name.ends_with(marker) {
            continue;
        }
        let project = name
            .trim_end_matches(marker)
            .rsplit('/')
            .next()
            .unwrap_or("General")
            .to_string();
        let mut text = String::new();
        if std::io::Read::read_to_string(&mut entry, &mut text).is_ok() {
            projects.push((project, text));
        }
    }
    if projects.is_empty() {
        return Err(AppError::Invalid(
            "这个 .dbp 里没有连接配置（只导出了脚本 / 设置时不会包含 data-sources.json）".into(),
        ));
    }
    let multi = projects.len() > 1;
    let mut out = Preview::default();
    for (project, text) in projects {
        let mut p = match parse_dbeaver(&text) {
            Ok(p) => p,
            Err(_) => continue,
        };
        if multi {
            // 多个项目时，把项目名放到分组最前面，避免不同项目的同名分组混在一起
            for it in &mut p.items {
                it.folder.insert(0, project.clone());
            }
        }
        out.items.append(&mut p.items);
        out.skipped.append(&mut p.skipped);
    }
    if out.items.is_empty() && out.skipped.is_empty() {
        return Err(AppError::Invalid("这个 .dbp 里的连接都无法识别".into()));
    }
    Ok(out)
}

fn jstr<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn jbool(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => truthy(s),
        _ => false,
    }
}

fn kind_from_dbeaver(provider: &str, driver: &str) -> Option<ConnectionKind> {
    Some(match provider {
        "mysql" | "mariadb" => ConnectionKind::Mysql,
        "postgresql" => ConnectionKind::Postgres,
        "oracle" => ConnectionKind::Oracle,
        "sqlserver" | "mssql" => ConnectionKind::SqlServer,
        "sqlite" => ConnectionKind::Sqlite,
        "mongodb" => ConnectionKind::MongoDb,
        "redis" => ConnectionKind::Redis,
        "clickhouse" => ConnectionKind::ClickHouse,
        "dameng" => ConnectionKind::Dameng,
        p if p.starts_with("kingbase") => ConnectionKind::Kingbase,
        "generic" => ConnectionKind::CustomJdbc,
        _ => match driver {
            d if d.contains("maria") || d.starts_with("mysql") => ConnectionKind::Mysql,
            d if d.contains("postgres") => ConnectionKind::Postgres,
            _ => return None,
        },
    })
}

pub fn parse_dbeaver(text: &str) -> AppResult<Preview> {
    let root: Value = serde_json::from_str(text).map_err(|_| AppError::Invalid("不是有效的 data-sources.json".into()))?;
    let conns = root
        .get("connections")
        .and_then(Value::as_object)
        .ok_or_else(|| AppError::Invalid("文件里没有 connections 节点（应为 DBeaver 的 data-sources.json）".into()))?;
    let mut p = Preview::default();
    for (id, c) in conns {
        let name = jstr(c, "name").unwrap_or(id).to_string();
        let provider = jstr(c, "provider").unwrap_or("").to_ascii_lowercase();
        let driver = jstr(c, "driver").unwrap_or("").to_ascii_lowercase();
        let cfg = c.get("configuration").cloned().unwrap_or(Value::Null);
        let url = jstr(&cfg, "url");
        let jdbc = url.and_then(parse_jdbc_url);
        let kind = kind_from_dbeaver(&provider, &driver).or_else(|| jdbc.as_ref().and_then(|j| kind_from_scheme(&j.scheme)));
        let Some(kind) = kind else {
            p.skipped.push(format!("{name}：{} 暂不支持", if provider.is_empty() { "未知类型" } else { provider.as_str() }));
            continue;
        };
        // configurationType = URL 时以 url 为准（DBeaver 里 host 字段常是过期的 localhost）
        let by_url = jstr(&cfg, "configurationType").is_some_and(|t| t.eq_ignore_ascii_case("URL"));
        let jdbc_host = jdbc.as_ref().map(|j| j.host.clone()).filter(|h| !h.is_empty());
        let cfg_host = jstr(&cfg, "host").map(String::from);
        let jdbc_port = jdbc.as_ref().and_then(|j| j.port);
        let cfg_port = jstr(&cfg, "port").and_then(|v| v.parse().ok());
        let jdbc_db = jdbc.as_ref().map(|j| j.database.clone()).filter(|d| !d.is_empty());
        let cfg_db = jstr(&cfg, "database").map(String::from);
        let (host, port, database) = if by_url {
            (jdbc_host.clone().or(cfg_host).unwrap_or_default(), jdbc_port.or(cfg_port), jdbc_db.clone().or(cfg_db).unwrap_or_default())
        } else {
            (cfg_host.or(jdbc_host).unwrap_or_default(), cfg_port.or(jdbc_port), cfg_db.or(jdbc_db).unwrap_or_default())
        };
        let username = jstr(&cfg, "user").map(String::from).or_else(|| jdbc.as_ref().and_then(|j| j.user.clone())).unwrap_or_default();
        if host.is_empty() && !matches!(kind, ConnectionKind::Sqlite | ConnectionKind::CustomJdbc) {
            p.skipped.push(format!("{name}：没有主机地址"));
            continue;
        }

        let mut item = ImportItem {
            name: name.clone(),
            username,
            auth: "password".into(),
            folder: jstr(c, "folder").map(|f| f.split('/').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()).unwrap_or_default(),
            env: match jstr(&cfg, "type") {
                Some("prod") => Some("prod".into()),
                Some("test") => Some("test".into()),
                _ => None,
            },
            note: Some(PASSWORD_NOTE.into()),
            ..Default::default()
        };
        let mut notes: Vec<String> = Vec::new();
        fill_target(&mut item, kind, &host, port, &database);
        if kind == ConnectionKind::CustomJdbc {
            if let Some(u) = url {
                item.options.insert("jdbcUrl".into(), Value::String(u.to_string()));
            }
            notes.push("通用 JDBC 连接：请在连接设置里选择驱动 jar 并填写驱动类名".into());
        }
        if kind == ConnectionKind::Oracle {
            let by_sid = cfg
                .get("provider-properties")
                .and_then(|pp| pp.get("@dbeaver-sid-service@"))
                .and_then(Value::as_str)
                .is_some_and(|v| v.eq_ignore_ascii_case("SID"))
                || jdbc.as_ref().is_some_and(|j| j.oracle_sid);
            item.options.insert("oracleConnectBy".into(), Value::String(if by_sid { "sid" } else { "service" }.into()));
        }
        if let Some(n) = jdbc.as_ref().and_then(|j| j.note.clone()) {
            notes.push(n);
        }
        if jstr(&cfg, "auth-model").is_some_and(|m| m.contains("windows") || m.contains("ntlm")) {
            notes.push("原连接使用 Windows 身份验证，Qimen 暂不支持，请改用用户名密码".into());
        }

        if let Some(h) = cfg.get("handlers").and_then(Value::as_object) {
            if let Some(t) = h.get("ssh_tunnel").filter(|t| jbool(t, "enabled")) {
                let props = t.get("properties").cloned().unwrap_or(Value::Null);
                match jstr(&props, "host") {
                    Some(sh) => {
                        let auth_type = jstr(&props, "authType").unwrap_or("PASSWORD").to_ascii_uppercase();
                        let key_path = jstr(&props, "keyPath").map(|k| k.replace('\\', "/"));
                        item.ssh = Some(SshTunnelSpec {
                            host: sh.to_string(),
                            port: jstr(&props, "port").and_then(|v| v.parse().ok()).unwrap_or(22),
                            username: jstr(t, "user").unwrap_or("").to_string(),
                            auth: match auth_type.as_str() {
                                "PUBLIC_KEY" => "key",
                                "AGENT" => "agent",
                                _ => "password",
                            }
                            .into(),
                            key_path,
                        });
                    }
                    None => notes.push("原连接开启了 SSH 隧道但没有跳板地址，已改为直连".into()),
                }
            }
            if h.get("ssl").is_some_and(|s| jbool(s, "enabled")) {
                let v = match kind {
                    ConnectionKind::Redis | ConnectionKind::MongoDb => Value::Bool(true),
                    _ => Value::String("require".into()),
                };
                item.options.insert("tls".into(), v);
            }
            if h.iter().any(|(k, v)| k.contains("proxy") && jbool(v, "enabled")) {
                notes.push("原连接使用代理，Qimen 不支持，已改为直连".into());
            }
        }
        if !notes.is_empty() {
            item.note = Some(format!("{PASSWORD_NOTE}；{}", notes.join("；")));
        }
        p.items.push(item);
    }
    if p.items.is_empty() && p.skipped.is_empty() {
        return Err(AppError::Invalid("文件里没有连接".into()));
    }
    Ok(p)
}

// ---------------- DataGrip dataSources.xml ----------------

pub fn scan_datagrip(path: &Path) -> AppResult<Preview> {
    let xml = std::fs::read_to_string(path).map_err(|e| AppError::Invalid(format!("无法读取 {}：{e}", path.display())))?;
    // 同目录的 dataSources.local.xml 存用户名和 SSH 开关
    let local = path.with_file_name("dataSources.local.xml");
    let local_xml = std::fs::read_to_string(&local).ok();
    parse_datagrip(&xml, local_xml.as_deref())
}

fn kind_from_datagrip(driver_ref: &str) -> Option<ConnectionKind> {
    let d = driver_ref.to_ascii_lowercase();
    Some(if d.starts_with("postgres") {
        ConnectionKind::Postgres
    } else if d.starts_with("mysql") || d.starts_with("mariadb") {
        ConnectionKind::Mysql
    } else if d.starts_with("oracle") {
        ConnectionKind::Oracle
    } else if d.starts_with("sqlserver") || d.starts_with("mssql") {
        ConnectionKind::SqlServer
    } else if d.starts_with("sqlite") {
        ConnectionKind::Sqlite
    } else if d.starts_with("mongo") {
        ConnectionKind::MongoDb
    } else if d.starts_with("redis") {
        ConnectionKind::Redis
    } else if d.starts_with("clickhouse") {
        ConnectionKind::ClickHouse
    } else if d.starts_with("dameng") || d == "dm" {
        ConnectionKind::Dameng
    } else if d.starts_with("kingbase") {
        ConnectionKind::Kingbase
    } else {
        return None;
    })
}

fn child_text<'a>(n: &roxmltree::Node<'a, '_>, tag: &str) -> Option<&'a str> {
    n.children().find(|c| c.has_tag_name(tag)).and_then(|c| c.text()).map(str::trim).filter(|s| !s.is_empty())
}

pub fn parse_datagrip(xml: &str, local_xml: Option<&str>) -> AppResult<Preview> {
    let doc = roxmltree::Document::parse(xml.trim_start())
        .map_err(|e| AppError::Invalid(format!("不是有效的 dataSources.xml：{e}")))?;
    let mut users: HashMap<String, String> = HashMap::new();
    let mut ssh_enabled: HashSet<String> = HashSet::new();
    if let Some(l) = local_xml
        && let Ok(ld) = roxmltree::Document::parse(l.trim_start())
    {
        for ds in ld.descendants().filter(|n| n.has_tag_name("data-source")) {
            let Some(uuid) = ds.attribute("uuid") else { continue };
            if let Some(u) = child_text(&ds, "user-name") {
                users.insert(uuid.to_string(), u.to_string());
            }
            let ssh_on = ds
                .children()
                .find(|c| c.has_tag_name("ssh-properties"))
                .and_then(|s| child_text(&s, "enabled"))
                .is_some_and(truthy);
            if ssh_on {
                ssh_enabled.insert(uuid.to_string());
            }
        }
    }

    let mut p = Preview::default();
    for ds in doc.descendants().filter(|n| n.has_tag_name("data-source")) {
        let full = ds.attribute("name").unwrap_or("").trim();
        // DataGrip 用名称里的 / 表示分组
        let mut parts: Vec<&str> = full.split('/').map(str::trim).filter(|s| !s.is_empty()).collect();
        let name = parts.pop().unwrap_or("（未命名）").to_string();
        let folder: Vec<String> = parts.into_iter().map(String::from).collect();
        let uuid = ds.attribute("uuid").unwrap_or("");
        let driver_ref = child_text(&ds, "driver-ref").unwrap_or("");
        let url = child_text(&ds, "jdbc-url");
        let jdbc = url.and_then(parse_jdbc_url);
        let kind = kind_from_datagrip(driver_ref).or_else(|| jdbc.as_ref().and_then(|j| kind_from_scheme(&j.scheme)));
        let Some(kind) = kind else {
            p.skipped.push(format!("{name}：{} 暂不支持", if driver_ref.is_empty() { "未知驱动" } else { driver_ref }));
            continue;
        };
        let Some(j) = jdbc else {
            p.skipped.push(format!("{name}：没有可解析的 JDBC URL"));
            continue;
        };
        if j.host.is_empty() && kind != ConnectionKind::Sqlite {
            p.skipped.push(format!("{name}：JDBC URL 里没有主机地址"));
            continue;
        }
        let mut item = ImportItem {
            name: name.clone(),
            username: users.get(uuid).cloned().or(j.user.clone()).unwrap_or_default(),
            auth: "password".into(),
            folder,
            note: Some(PASSWORD_NOTE.into()),
            ..Default::default()
        };
        fill_target(&mut item, kind, &j.host, j.port, &j.database);
        if kind == ConnectionKind::Oracle {
            item.options.insert("oracleConnectBy".into(), Value::String(if j.oracle_sid { "sid" } else { "service" }.into()));
        }
        let mut notes: Vec<String> = Vec::new();
        if let Some(n) = j.note {
            notes.push(n);
        }
        if ssh_enabled.contains(uuid) {
            notes.push("原连接经 SSH 隧道（配置保存在 DataGrip 的 SSH 设置里，未随文件导出），请手动设置跳板".into());
        }
        if !notes.is_empty() {
            item.note = Some(format!("{PASSWORD_NOTE}；{}", notes.join("；")));
        }
        p.items.push(item);
    }
    if p.items.is_empty() && p.skipped.is_empty() {
        return Err(AppError::Invalid("文件里没有 data-source 条目（应为 .idea/dataSources.xml 或导出设置里的 settings/options/dataSources.xml）".into()));
    }
    Ok(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jdbc(url: &str) -> JdbcParts {
        parse_jdbc_url(url).unwrap_or_else(|| panic!("无法解析 {url}"))
    }

    #[test]
    fn jdbc_urls() {
        let m = jdbc("jdbc:mysql://db.local:3307/shop?useSSL=false&serverTimezone=UTC");
        assert_eq!((m.scheme.as_str(), m.host.as_str(), m.port, m.database.as_str()), ("mysql", "db.local", Some(3307), "shop"));
        let m = jdbc("jdbc:mysql:loadbalance://a:3306,b:3306/x");
        assert_eq!((m.host.as_str(), m.database.as_str()), ("a", "x"));
        assert!(m.note.is_some());
        let pg = jdbc("jdbc:postgresql://localhost/postgres");
        assert_eq!((pg.host.as_str(), pg.port, pg.database.as_str()), ("localhost", None, "postgres"));
        let v6 = jdbc("jdbc:postgresql://[::1]:5433/d");
        assert_eq!((v6.host.as_str(), v6.port), ("::1", Some(5433)));
        let ms = jdbc("jdbc:sqlserver://sql01\\SQLEXPRESS:1434;databaseName=Orders;encrypt=true");
        assert_eq!((ms.host.as_str(), ms.port, ms.database.as_str()), ("sql01", Some(1434), "Orders"));
        assert!(ms.note.as_deref().unwrap().contains("SQLEXPRESS"));
        let ms2 = jdbc("jdbc:sqlserver://10.0.0.5;database=x;user=sa");
        assert_eq!((ms2.host.as_str(), ms2.port, ms2.database.as_str(), ms2.user.as_deref()), ("10.0.0.5", None, "x", Some("sa")));
        let o1 = jdbc("jdbc:oracle:thin:@//ora:1521/ORCLPDB1");
        assert_eq!((o1.host.as_str(), o1.port, o1.database.as_str(), o1.oracle_sid), ("ora", Some(1521), "ORCLPDB1", false));
        let o2 = jdbc("jdbc:oracle:thin:@ora:1521:XE");
        assert_eq!((o2.host.as_str(), o2.port, o2.database.as_str(), o2.oracle_sid), ("ora", Some(1521), "XE", true));
        let o3 = jdbc("jdbc:oracle:thin:scott/tiger@ora:1521/svc");
        assert_eq!((o3.user.as_deref(), o3.database.as_str()), (Some("scott"), "svc"));
        assert!(jdbc("jdbc:oracle:thin:@(DESCRIPTION=(ADDRESS=(HOST=x)))").note.is_some());
        let sq = jdbc("jdbc:sqlite:/Users/me/app.db");
        assert_eq!((sq.scheme.as_str(), sq.database.as_str()), ("sqlite", "/Users/me/app.db"));
        let sqw = jdbc("jdbc:sqlite:C:\\data\\app.db");
        assert_eq!(sqw.database, "C:\\data\\app.db");
        let mg = jdbc("mongodb://admin%40corp:pw@m1:27017,m2:27017/app?authSource=admin");
        assert_eq!((mg.scheme.as_str(), mg.host.as_str(), mg.user.as_deref(), mg.database.as_str()), ("mongodb", "m1", Some("admin@corp"), "app"));
        let r = jdbc("jdbc:redis://cache:6380/2");
        assert_eq!((r.host.as_str(), r.port, r.database.as_str()), ("cache", Some(6380), "2"));
        let kb = jdbc("jdbc:kingbase8://kb:54321/test");
        assert_eq!(kind_from_scheme(&kb.scheme), Some(ConnectionKind::Kingbase));
        assert_eq!(kind_from_scheme(&jdbc("jdbc:dm://dm:5236").scheme), Some(ConnectionKind::Dameng));
        assert!(parse_jdbc_url("not a url").is_none());
    }

    #[test]
    fn navicat_ncx_with_groups_ssh_and_types() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Connections Ver="1.5">
  <Connection ConnType="MYSQL" ConnectionName="订单库" Host="10.0.0.5" Port="3306" UserName="app" Password="DEADBEEF" Database="orders" SSL="false"
              SSH="true" SSH_Host="203.0.113.10" SSH_Port="2222" SSH_UserName="deploy" SSH_Password="CAFE" SSH_AuthenMethod="publickey" SSH_PrivateKey="C:\keys\deploy.ppk"/>
  <ConnGroup Name="生产">
    <Connection ConnType="PG" ConnectionName="报表" Host="pg.prod" Port="5432" UserName="report" Database="bi" SSL="true"/>
    <ConnGroup Name="缓存">
      <Connection ConnType="REDIS" ConnectionName="会话缓存" Host="r.prod" Port="6380" UserName="" Database="3" SSL="1"/>
    </ConnGroup>
  </ConnGroup>
  <Connection ConnType="ORACLE" ConnectionName="ERP" Host="ora" Port="1521" UserName="erp" Database="XE" ServiceNameType="SID"/>
  <Connection ConnType="SQLSERVER" ConnectionName="CRM" Host="sql01,1434" UserName="sa" Database="crm"/>
  <Connection ConnType="SQLITE" ConnectionName="本地" DatabaseFileName="/Users/me/local.db" UserName=""/>
  <Connection ConnType="MONGODB" ConnectionName="日志" Host="mg" Port="27017" UserName="log" Database="logs" MongoDBAuthDatabase="admin"/>
  <Connection ConnType="SNOWFLAKE" ConnectionName="云仓" Host="x" Port="443" UserName="u"/>
  <Connection ConnType="MYSQL" ConnectionName="坏的" Host="" Port="3306" UserName="u" HTTP="true"/>
</Connections>"#;
        let p = parse_ncx(xml).unwrap();
        let by = |n: &str| p.items.iter().find(|i| i.name == n).unwrap_or_else(|| panic!("缺少 {n}")).clone();

        let o = by("订单库");
        assert_eq!((o.kind.as_str(), o.host.as_str(), o.port, o.username.as_str()), ("mysql", "10.0.0.5", 3306, "app"));
        assert_eq!(o.options["database"], "orders");
        assert!(o.folder.is_empty());
        let ssh = o.ssh.as_ref().unwrap();
        assert_eq!((ssh.host.as_str(), ssh.port, ssh.username.as_str(), ssh.auth.as_str()), ("203.0.113.10", 2222, "deploy", "key"));
        assert_eq!(ssh.key_path.as_deref(), Some("C:/keys/deploy.ppk"));
        // 任何字段都不能带出密码
        let dump = serde_json::to_string(&p.items).unwrap();
        assert!(!dump.contains("DEADBEEF") && !dump.contains("CAFE"));

        let r = by("报表");
        assert_eq!((r.kind.as_str(), r.folder.clone()), ("postgres", vec!["生产".to_string()]));
        assert_eq!(r.options["tls"], "require");
        let c = by("会话缓存");
        assert_eq!((c.kind.as_str(), c.port, c.folder.clone()), ("redis", 6380, vec!["生产".to_string(), "缓存".to_string()]));
        assert_eq!(c.options["db"], 3);
        assert_eq!(c.options["tls"], true);
        let e = by("ERP");
        assert_eq!((e.kind.as_str(), e.options["database"].as_str(), e.options["oracleConnectBy"].as_str()), ("oracle", Some("XE"), Some("sid")));
        let crm = by("CRM");
        assert_eq!((crm.host.as_str(), crm.port), ("sql01", 1434));
        let s = by("本地");
        assert_eq!((s.kind.as_str(), s.host.as_str(), s.port, s.options["filePath"].as_str()), ("sqlite", "", 0, Some("/Users/me/local.db")));
        let mg = by("日志");
        assert_eq!((mg.kind.as_str(), mg.options["authSource"].as_str()), ("mongo_db", Some("admin")));
        assert!(p.skipped.iter().any(|s| s.starts_with("云仓") && s.contains("SNOWFLAKE")));
        assert!(p.skipped.iter().any(|s| s.starts_with("坏的")));
        assert_eq!(p.items.len(), 7);
    }

    #[test]
    fn navicat_ncx_utf16_bom() {
        let body = "<?xml version=\"1.0\" encoding=\"UTF-16\"?><Connections Ver=\"1.5\"><Connection ConnType=\"MYSQL\" ConnectionName=\"中文库\" Host=\"h\" Port=\"3306\" UserName=\"u\"/></Connections>";
        let mut bytes = vec![0xFF, 0xFE];
        for u in body.encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        let p = parse_ncx(&decode_text(&bytes)).unwrap();
        assert_eq!(p.items[0].name, "中文库");
    }

    #[test]
    fn dbeaver_data_sources() {
        let json = r#"{
          "folders": { "生产": {}, "生产/数据库": { "parent": "生产" } },
          "connections": {
            "mysql8-1": { "provider": "mysql", "driver": "mysql8", "name": "订单库", "folder": "生产/数据库",
              "configuration": { "host": "10.0.0.5", "port": "3306", "database": "orders", "user": "app", "type": "prod",
                "handlers": { "ssh_tunnel": { "type": "TUNNEL", "enabled": true, "user": "deploy", "savePassword": true,
                  "properties": { "host": "203.0.113.10", "port": "22", "authType": "PUBLIC_KEY", "keyPath": "/Users/me/.ssh/id_ed25519" } },
                  "ssl": { "type": "CONFIG", "enabled": true } },
                "auth-model": "native", "credentials": { "user": "app", "password": "plain-pw" } } },
            "postgres-2": { "provider": "postgresql", "driver": "postgres-jdbc", "name": "报表", "folder": "生产",
              "configuration": { "url": "jdbc:postgresql://pg.prod:5432/bi", "type": "test", "auth-model": "native" } },
            "oracle-3": { "provider": "oracle", "driver": "oracle_thin", "name": "ERP",
              "configuration": { "host": "ora", "port": "1521", "database": "XE", "user": "erp", "provider-properties": { "@dbeaver-sid-service@": "SID" } } },
            "redis-4": { "provider": "redis", "driver": "redis_jdbc", "name": "cache", "configuration": { "host": "r", "port": "6379" } },
            "sqlite-5": { "provider": "sqlite", "driver": "sqlite_jedi", "name": "本地", "configuration": { "database": "/tmp/a.db" } },
            "generic-6": { "provider": "generic", "driver": "generic", "name": "H2", "configuration": { "url": "jdbc:h2:tcp://h2host:9092/db" } },
            "mssql-7": { "provider": "sqlserver", "driver": "microsoft", "name": "CRM", "configuration": { "host": "sql01", "port": "1433", "database": "crm", "auth-model": "sqlserver_windows" } },
            "odd-8": { "provider": "bigquery", "driver": "bq", "name": "BQ", "configuration": { "host": "x" } }
          }
        }"#;
        let p = parse_dbeaver(json).unwrap();
        let by = |n: &str| p.items.iter().find(|i| i.name == n).unwrap_or_else(|| panic!("缺少 {n}")).clone();
        let o = by("订单库");
        assert_eq!((o.kind.as_str(), o.host.as_str(), o.port, o.username.as_str(), o.env.as_deref()), ("mysql", "10.0.0.5", 3306, "app", Some("prod")));
        assert_eq!(o.folder, vec!["生产", "数据库"]);
        assert_eq!(o.options["tls"], "require");
        let ssh = o.ssh.as_ref().unwrap();
        assert_eq!((ssh.host.as_str(), ssh.username.as_str(), ssh.auth.as_str(), ssh.key_path.as_deref()), ("203.0.113.10", "deploy", "key", Some("/Users/me/.ssh/id_ed25519")));
        assert!(!serde_json::to_string(&p.items).unwrap().contains("plain-pw"));
        let r = by("报表");
        assert_eq!((r.kind.as_str(), r.host.as_str(), r.port, r.options["database"].as_str(), r.env.as_deref()), ("postgres", "pg.prod", 5432, Some("bi"), Some("test")));
        assert_eq!(by("ERP").options["oracleConnectBy"], "sid");
        assert_eq!(by("cache").kind, "redis");
        assert_eq!(by("本地").options["filePath"], "/tmp/a.db");
        let h2 = by("H2");
        assert_eq!((h2.kind.as_str(), h2.options["jdbcUrl"].as_str()), ("custom_jdbc", Some("jdbc:h2:tcp://h2host:9092/db")));
        assert!(by("CRM").note.as_deref().unwrap().contains("Windows 身份验证"));
        assert!(p.skipped.iter().any(|s| s.starts_with("BQ")));
    }

    fn write_zip(entries: &[(&str, &str)]) -> Vec<u8> {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, body) in entries {
            w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn tmp_file(name: &str, data: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("qimen-dbp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        std::fs::write(&p, data).unwrap();
        p
    }

    #[test]
    fn dbeaver_dbp_package_one_and_multi_project() {
        let ds = r#"{"folders":{"本地":{}},"connections":{
            "mysql8-1":{"provider":"mysql","driver":"mysql8","name":"订单库","folder":"本地",
              "configuration":{"host":"localhost","port":"3306","database":"orders","user":"app","configurationType":"MANUAL"}},
            "ch-2":{"provider":"clickhouse","driver":"com_clickhouse","name":"日本","folder":"本地",
              "configuration":{"host":"localhost","port":"8123","url":"jdbc:clickhouse://8.216.91.155:8123/default","configurationType":"URL"}}
        }}"#;
        let file = write_zip(&[
            ("projects/General/.dbeaver/data-sources.json", ds),
            ("projects/General/.dbeaver/credentials-config.json", "{\"x\":\"secret-pw\"}"),
            ("meta.xml", "<archive/>"),
        ]);
        let p = scan_dbp(&tmp_file("one.dbp", &file)).unwrap();
        assert_eq!(p.items.len(), 2);
        assert!(!serde_json::to_string(&p.items).unwrap().contains("secret-pw"));
        let by = |n: &str| p.items.iter().find(|i| i.name == n).unwrap().clone();
        // 单项目不加项目名前缀
        assert_eq!(by("订单库").folder, vec!["本地"]);
        // configurationType=URL：以 url 为准，不吃过期的 localhost
        let ch = by("日本");
        assert_eq!((ch.host.as_str(), ch.port, ch.options["database"].as_str()), ("8.216.91.155", 8123, Some("default")));

        let ds2 = r#"{"connections":{"pg-1":{"provider":"postgresql","driver":"postgres-jdbc","name":"报表","configuration":{"host":"pg","port":"5432","database":"bi"}}}}"#;
        let multi = write_zip(&[
            ("projects/General/.dbeaver/data-sources.json", ds),
            ("projects/业务/.dbeaver/data-sources.json", ds2),
        ]);
        let p = scan_dbp(&tmp_file("multi.dbp", &multi)).unwrap();
        assert_eq!(p.items.len(), 3);
        assert_eq!(p.items.iter().find(|i| i.name == "报表").unwrap().folder, vec!["业务"]);
        assert_eq!(p.items.iter().find(|i| i.name == "订单库").unwrap().folder, vec!["General", "本地"]);

        // 没有 data-sources.json 的包给出明确提示
        let empty = write_zip(&[("projects/G/Scripts/a.sql", "select 1")]);
        assert!(matches!(scan_dbp(&tmp_file("empty.dbp", &empty)), Err(AppError::Invalid(m)) if m.contains("没有连接配置")));
        // 不是 zip
        assert!(scan_dbp(&tmp_file("bad.dbp", b"not a zip")).is_err());
    }

    #[test]
    fn scan_dbeaver_accepts_dbp_by_extension_and_magic() {
        let ds = r#"{"connections":{"m-1":{"provider":"mysql","driver":"mysql8","name":"m","configuration":{"host":"h","port":"3306"}}}}"#;
        let file = write_zip(&[("projects/G/.dbeaver/data-sources.json", ds)]);
        let dbp = tmp_file("ext.dbp", &file);
        assert_eq!(scan_dbeaver(Some(&dbp)).unwrap().items.len(), 1);
        // 扩展名不是 .dbp，但文件头是 PK\x03\x04，也按包处理
        let zip_noext = tmp_file("pkg.bin", &file);
        assert_eq!(scan_dbeaver(Some(&zip_noext)).unwrap().items.len(), 1);
    }

    #[test]
    fn datagrip_data_sources_xml_with_local() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="DataSourceManagerImpl" format="xml" multifile-model="true">
    <data-source source="LOCAL" name="生产/订单库" uuid="u1">
      <driver-ref>mysql.8</driver-ref>
      <jdbc-driver>com.mysql.cj.jdbc.Driver</jdbc-driver>
      <jdbc-url>jdbc:mysql://10.0.0.5:3306/orders</jdbc-url>
    </data-source>
    <data-source source="LOCAL" name="报表" uuid="u2">
      <driver-ref>postgresql</driver-ref>
      <jdbc-url>jdbc:postgresql://pg.prod/bi</jdbc-url>
    </data-source>
    <data-source source="LOCAL" name="ERP" uuid="u3">
      <driver-ref>oracle</driver-ref>
      <jdbc-url>jdbc:oracle:thin:@ora:1521:XE</jdbc-url>
    </data-source>
    <data-source source="LOCAL" name="本地" uuid="u4">
      <driver-ref>sqlite.xerial</driver-ref>
      <jdbc-url>jdbc:sqlite:/Users/me/a.db</jdbc-url>
    </data-source>
    <data-source source="LOCAL" name="图库" uuid="u5">
      <driver-ref>neo4j</driver-ref>
      <jdbc-url>jdbc:neo4j://x</jdbc-url>
    </data-source>
  </component>
</project>"#;
        let local = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="dataSourceStorageLocal">
    <data-source name="生产/订单库" uuid="u1"><user-name>app</user-name>
      <ssh-properties><enabled>true</enabled><ssh-config-id>abc</ssh-config-id></ssh-properties></data-source>
    <data-source name="报表" uuid="u2"><user-name>report</user-name></data-source>
  </component>
</project>"#;
        let p = parse_datagrip(xml, Some(local)).unwrap();
        let by = |n: &str| p.items.iter().find(|i| i.name == n).unwrap_or_else(|| panic!("缺少 {n}")).clone();
        let o = by("订单库");
        assert_eq!((o.kind.as_str(), o.host.as_str(), o.port, o.username.as_str()), ("mysql", "10.0.0.5", 3306, "app"));
        assert_eq!(o.folder, vec!["生产"]);
        assert!(o.note.as_deref().unwrap().contains("SSH 隧道"));
        let r = by("报表");
        assert_eq!((r.port, r.username.as_str(), r.options["database"].as_str()), (5432, "report", Some("bi")));
        let e = by("ERP");
        assert_eq!((e.options["database"].as_str(), e.options["oracleConnectBy"].as_str()), (Some("XE"), Some("sid")));
        assert_eq!(by("本地").options["filePath"], "/Users/me/a.db");
        assert!(p.skipped.iter().any(|s| s.starts_with("图库") && s.contains("neo4j")));
        // 没有 local 文件也能导入，只是没有用户名
        let p2 = parse_datagrip(xml, None).unwrap();
        assert_eq!(by("订单库").username, "app");
        assert_eq!(p2.items.iter().find(|i| i.name == "订单库").unwrap().username, "");
    }
}
