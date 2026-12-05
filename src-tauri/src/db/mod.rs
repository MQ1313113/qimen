//! 数据库客户端（M3）：统一的驱动抽象、会话管理、元数据、查询与分页。
//!
//! - 每个连接一个 [`Session`]（驱动 + 可选 SSH 隧道租约 + 生产保护 / 只读标记）。
//! - 业务逻辑是 `impl DbManager` 的方法，`#[tauri::command]` 只是薄封装（集成测试直接调方法）。
//! - 所有值转成 JSON 给前端：null / 字符串 / 数字 / 布尔；二进制转 `{"$hex": "..."}`。
//! - 危险语句（DROP / TRUNCATE / 无 WHERE 的 UPDATE、DELETE …）在生产连接上要前端确认后带 `confirmed=true` 重发。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value as J;
use tauri::State;

use crate::commands::AppState;
use crate::error::{AppError, AppResult};
use crate::model::{ConnectionKind, Env, SecretField};
use crate::ssh::SshManager;
use crate::ssh::client::{ConnectCtx, connect_chain};
use crate::store::QueryHistoryItem;
use crate::tunnel::{TunnelLease, TunnelManager};

pub mod clickhouse;
pub mod design;
pub mod edit;
pub mod guard;
pub mod mysql;
pub mod pg;
pub mod sqlite;
pub mod transfer;
pub mod mssql;

#[cfg(all(test, unix))]
mod itest;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
pub const META_TIMEOUT: Duration = Duration::from_secs(30);
/// 用户 SQL 的硬上限：分析型查询可能很长，但不能让一条挂死的语句永远占着会话
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(600);
/// 查询默认最多取多少行
pub const DEFAULT_LIMIT: usize = 500;
pub const MAX_LIMIT: usize = 10_000;

// ---------------- 给前端的类型 ----------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerInfo {
    /// MySQL / MariaDB / ClickHouse …
    pub product: String,
    pub version: String,
    pub current_schema: Option<String>,
    pub via_tunnel: bool,
    pub protected: bool,
    pub read_only: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SchemaInfo {
    pub name: String,
    pub is_system: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TableInfo {
    pub name: String,
    /// table / view
    pub kind: String,
    pub rows: Option<u64>,
    pub size_bytes: Option<u64>,
    pub engine: Option<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ColumnInfo {
    pub name: String,
    pub type_name: String,
    pub nullable: bool,
    pub default: Option<String>,
    /// PRI / UNI / MUL（MySQL）或 PK（ClickHouse）
    pub key: Option<String>,
    pub extra: Option<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IndexInfo {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Column {
    pub name: String,
    pub type_name: String,
    /// 数字类型（前端右对齐；筛选时值不加引号）
    pub numeric: bool,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ResultSet {
    pub statement: String,
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<J>>,
    /// 只取了前 limit 行
    pub truncated: bool,
    /// 非查询语句影响的行数
    pub affected: Option<u64>,
    pub elapsed_ms: u64,
    /// 出错时的说明（前面的语句结果仍然返回）
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TablePage {
    pub set: ResultSet,
    /// 总行数（with_count=false 或统计失败时为 null）
    pub total: Option<u64>,
    /// 实际执行的 SQL（界面上可查看 / 复制）
    pub sql: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sort {
    pub column: String,
    pub desc: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filter {
    pub column: String,
    /// = != > < >= <= like notLike isNull isNotNull in
    pub op: String,
    pub value: Option<String>,
}

// ---------------- 方言 ----------------

/// 方言差异：标识符引号、字面量转义、分页语法、类型判断
pub trait Dialect: Send + Sync {
    fn quote_ident(&self, s: &str) -> String;
    fn quote_str(&self, s: &str) -> String;
    fn qualified(&self, schema: &str, table: &str) -> String {
        format!("{}.{}", self.quote_ident(schema), self.quote_ident(table))
    }
    fn page_sql(&self, base: &str, order: Option<&Sort>, limit: usize, offset: usize) -> String {
        let mut sql = base.to_string();
        if let Some(o) = order {
            sql.push_str(&format!(" ORDER BY {} {}", self.quote_ident(&o.column), if o.desc { "DESC" } else { "ASC" }));
        }
        sql.push_str(&format!(" LIMIT {limit} OFFSET {offset}"));
        sql
    }
    fn is_numeric_type(&self, type_name: &str) -> bool;
    /// 二进制字面量（`hex` 已确认只含十六进制字符）
    fn hex_literal(&self, hex: &str) -> String {
        format!("X'{hex}'")
    }

    /// 筛选条件 → WHERE 子句（不含 WHERE 关键字）；`numeric` 用来决定值要不要加引号
    fn where_clause(&self, filters: &[Filter], numeric: &dyn Fn(&str) -> bool) -> AppResult<String> {
        let mut parts = Vec::new();
        for f in filters {
            if f.column.trim().is_empty() {
                continue;
            }
            let col = self.quote_ident(&f.column);
            let lit = |v: &str| -> String {
                if numeric(&f.column) && v.trim().parse::<f64>().is_ok() {
                    v.trim().to_string()
                } else {
                    self.quote_str(v)
                }
            };
            let v = f.value.clone().unwrap_or_default();
            let part = match f.op.as_str() {
                "=" | "!=" | "<>" | ">" | "<" | ">=" | "<=" => format!("{col} {} {}", if f.op == "!=" { "<>" } else { f.op.as_str() }, lit(&v)),
                "like" => format!("{col} LIKE {}", self.quote_str(&v)),
                "notLike" => format!("{col} NOT LIKE {}", self.quote_str(&v)),
                "isNull" => format!("{col} IS NULL"),
                "isNotNull" => format!("{col} IS NOT NULL"),
                "in" => {
                    let items: Vec<String> = v.split(',').map(|x| lit(x.trim())).filter(|x| !x.is_empty()).collect();
                    if items.is_empty() {
                        return Err(AppError::Invalid("IN 条件至少要一个值".into()));
                    }
                    format!("{col} IN ({})", items.join(", "))
                }
                other => return Err(AppError::Invalid(format!("不支持的筛选运算符 {other}"))),
            };
            parts.push(part);
        }
        Ok(parts.join(" AND "))
    }
}

/// 反引号方言（MySQL / ClickHouse 都接受）
pub struct BacktickDialect {
    pub numeric_prefixes: &'static [&'static str],
}

impl Dialect for BacktickDialect {
    fn quote_ident(&self, s: &str) -> String {
        format!("`{}`", s.replace('`', "``"))
    }
    fn quote_str(&self, s: &str) -> String {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
    fn is_numeric_type(&self, type_name: &str) -> bool {
        let t = type_name.trim().trim_start_matches("Nullable(").to_ascii_lowercase();
        self.numeric_prefixes.iter().any(|p| t.starts_with(p))
    }
}

// ---------------- 驱动 ----------------

/// 已连接的驱动（闭集枚举：新增数据库时加一个变体并实现同名方法）
pub enum Driver {
    // 四个驱动都是大结构体：各自装箱，避免枚举本身过大（clippy large_enum_variant）
    Mysql(Box<mysql::MysqlDriver>),
    ClickHouse(Box<clickhouse::ChDriver>),
    /// PostgreSQL 与人大金仓（PG 协议）
    Pg(Box<pg::PgDriver>),
    Sqlite(Box<sqlite::SqliteDriver>),
    /// SQL Server / Azure SQL（TDS 协议）
    Mssql(Box<mssql::MssqlDriver>),
}

macro_rules! dispatch {
    ($self:ident, $d:ident => $e:expr) => {
        match $self {
            Driver::Mysql($d) => $e,
            Driver::ClickHouse($d) => $e,
            Driver::Pg($d) => $e,
            Driver::Sqlite($d) => $e,
            Driver::Mssql($d) => $e,
        }
    };
}

impl Driver {
    pub fn dialect(&self) -> &dyn Dialect {
        dispatch!(self, d => d.dialect())
    }
    pub async fn ping(&self) -> AppResult<(String, String, Option<String>)> {
        dispatch!(self, d => d.ping().await)
    }
    pub async fn schemas(&self) -> AppResult<Vec<SchemaInfo>> {
        dispatch!(self, d => d.schemas().await)
    }
    pub async fn tables(&self, schema: &str) -> AppResult<Vec<TableInfo>> {
        dispatch!(self, d => d.tables(schema).await)
    }
    pub async fn columns(&self, schema: &str, table: &str) -> AppResult<Vec<ColumnInfo>> {
        dispatch!(self, d => d.columns(schema, table).await)
    }
    pub async fn indexes(&self, schema: &str, table: &str) -> AppResult<Vec<IndexInfo>> {
        dispatch!(self, d => d.indexes(schema, table).await)
    }
    pub async fn ddl(&self, schema: &str, table: &str) -> AppResult<String> {
        dispatch!(self, d => d.ddl(schema, table).await)
    }
    /// 执行一条语句；`schema` 为当前库（可空）
    pub async fn execute(&self, sql: &str, schema: Option<&str>, limit: usize) -> AppResult<ResultSet> {
        dispatch!(self, d => d.execute(sql, schema, limit).await)
    }
    /// 取消正在执行的语句
    pub async fn cancel(&self) -> AppResult<bool> {
        dispatch!(self, d => d.cancel().await)
    }
    pub async fn close(self) {
        dispatch!(self, d => d.close().await)
    }
}

/// 一个 Tauri 连接 = 一个会话
pub struct Session {
    pub driver: Driver,
    _tunnel: Option<TunnelLease>,
    pub protected: bool,
    pub read_only: bool,
    /// 当前默认库（USE 切换）
    pub schema: Mutex<Option<String>>,
    /// 普通查询拿读锁（互不阻塞）；行内编辑提交拿写锁，保证事务期间没有别的语句混进同一条连接
    pub gate: tokio::sync::RwLock<()>,
}

impl Session {
    pub fn new(driver: Driver, tunnel: Option<TunnelLease>, protected: bool, read_only: bool, schema: Option<String>) -> Self {
        Self { driver, _tunnel: tunnel, protected, read_only, schema: Mutex::new(schema), gate: tokio::sync::RwLock::new(()) }
    }
    fn current_schema(&self) -> Option<String> {
        self.schema.lock().ok().and_then(|s| s.clone())
    }
}

#[derive(Default)]
pub struct DbManager {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    pub tunnels: Arc<TunnelManager>,
    /// 正在跑的导出 / 导入任务的取消标志
    jobs: Mutex<HashMap<String, Arc<std::sync::atomic::AtomicBool>>>,
}

/// 连接参数（命令层从配置库解出；集成测试直接构造）
#[derive(Clone)]
pub struct DbSpec {
    pub kind: ConnectionKind,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<zeroize::Zeroizing<String>>,
    pub database: Option<String>,
    /// disable / prefer / require / verify
    pub tls: String,
}

pub async fn open_driver(spec: &DbSpec, host: &str, port: u16) -> AppResult<Driver> {
    let fut = async {
        match spec.kind {
            ConnectionKind::Mysql => Ok(Driver::Mysql(Box::new(mysql::MysqlDriver::connect(spec, host, port).await?))),
            ConnectionKind::ClickHouse => Ok(Driver::ClickHouse(Box::new(clickhouse::ChDriver::connect(spec, host, port).await?))),
            ConnectionKind::Postgres | ConnectionKind::Kingbase => Ok(Driver::Pg(Box::new(pg::PgDriver::connect(spec, host, port).await?))),
            ConnectionKind::Sqlite => {
                // filePath 在 DbSpec.database 里传过来；read_only 在 Session 创建时处理，这里先 false
                let path = spec.database.as_deref().filter(|p| !p.trim().is_empty()).ok_or_else(|| AppError::Invalid("SQLite 数据库文件路径不能为空".into()))?;
                Ok(Driver::Sqlite(Box::new(sqlite::SqliteDriver::connect(path, false).await?)))
            }
            ConnectionKind::SqlServer => Ok(Driver::Mssql(Box::new(mssql::MssqlDriver::connect(spec, host, port).await?))),
            other => Err(AppError::Invalid(format!("{} 的内置驱动将在后续版本提供", other.as_str()))),
        }
    };
    tokio::time::timeout(CONNECT_TIMEOUT, fut)
        .await
        .map_err(|_| {
            if spec.kind == ConnectionKind::Sqlite {
                AppError::Timeout("打开 SQLite 文件超时".into())
            } else {
                AppError::Timeout(format!("连接 {}:{} 超时", spec.host, spec.port))
            }
        })?
}

async fn meta<T>(fut: impl std::future::Future<Output = AppResult<T>>) -> AppResult<T> {
    tokio::time::timeout(META_TIMEOUT, fut).await.map_err(|_| AppError::Timeout("读取元数据超时".into()))?
}

impl DbManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn put(&self, conn_id: &str, s: Arc<Session>) -> AppResult<()> {
        let old = self
            .sessions
            .lock()
            .map_err(|_| AppError::Internal("数据库会话锁已损坏".into()))?
            .insert(conn_id.to_string(), s);
        if let Some(o) = old
            && let Ok(o) = Arc::try_unwrap(o)
        {
            tokio::spawn(async move { o.driver.close().await });
        }
        Ok(())
    }

    pub fn get(&self, conn_id: &str) -> AppResult<Arc<Session>> {
        self.sessions
            .lock()
            .map_err(|_| AppError::Internal("数据库会话锁已损坏".into()))?
            .get(conn_id)
            .cloned()
            .ok_or_else(|| AppError::NotFound("数据库连接尚未建立，请重新连接".into()))
    }

    pub async fn close(&self, conn_id: String) -> AppResult<()> {
        let s = self.sessions.lock().map_err(|_| AppError::Internal("数据库会话锁已损坏".into()))?.remove(&conn_id);
        if let Some(s) = s
            && let Ok(s) = Arc::try_unwrap(s)
        {
            s.driver.close().await;
        }
        Ok(())
    }

    pub async fn server_info(&self, conn_id: &str) -> AppResult<ServerInfo> {
        let s = self.get(conn_id)?;
        let (product, version, schema) = meta(s.driver.ping()).await?;
        if let Some(sc) = &schema
            && let Ok(mut cur) = s.schema.lock()
            && cur.is_none()
        {
            *cur = Some(sc.clone());
        }
        Ok(ServerInfo {
            product,
            version,
            current_schema: s.current_schema().or(schema),
            via_tunnel: s._tunnel.is_some(),
            protected: s.protected,
            read_only: s.read_only,
        })
    }

    pub async fn schemas(&self, conn_id: String) -> AppResult<Vec<SchemaInfo>> {
        let s = self.get(&conn_id)?;
        meta(s.driver.schemas()).await
    }

    pub async fn tables(&self, conn_id: String, schema: String) -> AppResult<Vec<TableInfo>> {
        let s = self.get(&conn_id)?;
        meta(s.driver.tables(&schema)).await
    }

    pub async fn columns(&self, conn_id: String, schema: String, table: String) -> AppResult<Vec<ColumnInfo>> {
        let s = self.get(&conn_id)?;
        meta(s.driver.columns(&schema, &table)).await
    }

    pub async fn indexes(&self, conn_id: String, schema: String, table: String) -> AppResult<Vec<IndexInfo>> {
        let s = self.get(&conn_id)?;
        meta(s.driver.indexes(&schema, &table)).await
    }

    pub async fn ddl(&self, conn_id: String, schema: String, table: String) -> AppResult<String> {
        let s = self.get(&conn_id)?;
        meta(s.driver.ddl(&schema, &table)).await
    }

    /// 执行一段 SQL（可含多条语句）。只读连接拒绝写操作；生产连接的危险语句需 `confirmed`。
    /// 遇到错误就停止，前面的结果照常返回，最后一个结果集带 `error`。
    pub async fn query(&self, conn_id: String, sql: String, limit: Option<usize>, confirmed: bool) -> AppResult<Vec<ResultSet>> {
        let s = self.get(&conn_id)?;
        let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let statements = guard::split_statements(&sql);
        if statements.is_empty() {
            return Err(AppError::Invalid("没有可执行的语句".into()));
        }
        // 先整体检查，避免执行到一半才被拦
        for st in &statements {
            match guard::classify(st) {
                guard::Class::ReadOnly => {}
                guard::Class::Write if s.read_only => {
                    return Err(AppError::Invalid("该连接是只读模式，不能执行写操作（可在连接设置里关闭只读）".into()));
                }
                guard::Class::Write => {}
                guard::Class::Dangerous(_) if s.read_only => {
                    return Err(AppError::Invalid("该连接是只读模式，不能执行写操作".into()));
                }
                guard::Class::Dangerous(reason) if s.protected && !confirmed => {
                    return Err(AppError::NeedsConfirm(format!("生产环境：{reason}")));
                }
                guard::Class::Dangerous(_) => {}
            }
        }
        let _gate = s.gate.read().await;
        let mut out = Vec::new();
        for st in statements {
            let schema = s.current_schema();
            let exec = tokio::time::timeout(QUERY_TIMEOUT, s.driver.execute(&st, schema.as_deref(), limit))
                .await
                .unwrap_or_else(|_| Err(AppError::Timeout(format!("语句执行超过 {} 秒，已放弃等待（可用「停止」取消服务端查询）", QUERY_TIMEOUT.as_secs()))));
            match exec {
                Ok(set) => {
                    // USE xxx 成功后记住当前库
                    if let Some(rest) = st.trim().strip_prefix("USE ").or_else(|| st.trim().strip_prefix("use "))
                        && let Ok(mut cur) = s.schema.lock()
                    {
                        *cur = Some(rest.trim().trim_matches('`').trim_matches('"').trim_end_matches(';').to_string());
                    }
                    out.push(set);
                }
                Err(e) => {
                    out.push(ResultSet { statement: st, error: Some(e.to_string()), ..Default::default() });
                    break;
                }
            }
        }
        Ok(out)
    }

    /// 表数据分页：服务端 LIMIT / OFFSET，排序与筛选拼进 SQL
    #[allow(clippy::too_many_arguments)]
    pub async fn table_rows(
        &self,
        conn_id: String,
        schema: String,
        table: String,
        sort: Option<Sort>,
        filters: Vec<Filter>,
        limit: usize,
        offset: usize,
        with_count: bool,
    ) -> AppResult<TablePage> {
        let s = self.get(&conn_id)?;
        let limit = limit.clamp(1, MAX_LIMIT);
        let d = s.driver.dialect();
        // 列类型用于决定筛选值是否加引号
        let cols = meta(s.driver.columns(&schema, &table)).await.unwrap_or_default();
        let numeric = |name: &str| cols.iter().any(|c| c.name == name && d.is_numeric_type(&c.type_name));
        let mut base = format!("SELECT * FROM {}", d.qualified(&schema, &table));
        let where_sql = d.where_clause(&filters, &numeric)?;
        if !where_sql.is_empty() {
            base.push_str(" WHERE ");
            base.push_str(&where_sql);
        }
        let sql = d.page_sql(&base, sort.as_ref(), limit + 1, offset);
        let _gate = s.gate.read().await;
        let mut set = s.driver.execute(&sql, Some(&schema), limit + 1).await?;
        if set.rows.len() > limit {
            set.rows.truncate(limit);
            set.truncated = true;
        }
        let total = if with_count {
            let mut count_sql = format!("SELECT COUNT(*) FROM {}", d.qualified(&schema, &table));
            if !where_sql.is_empty() {
                count_sql.push_str(" WHERE ");
                count_sql.push_str(&where_sql);
            }
            match s.driver.execute(&count_sql, Some(&schema), 1).await {
                Ok(r) => r.rows.first().and_then(|row| row.first()).and_then(cell_u64),
                Err(_) => None,
            }
        } else {
            None
        };
        Ok(TablePage { set, total, sql })
    }

    pub async fn cancel(&self, conn_id: String) -> AppResult<bool> {
        let s = self.get(&conn_id)?;
        s.driver.cancel().await
    }
}

fn cell_u64(v: &J) -> Option<u64> {
    match v {
        J::Number(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)),
        J::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// 二进制 → `{"$hex": "..."}`；合法 UTF-8 → 字符串
pub fn bytes_cell(b: &[u8], force_hex: bool) -> J {
    if !force_hex && let Ok(s) = std::str::from_utf8(b) {
        return J::String(s.to_string());
    }
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    serde_json::json!({ "$hex": hex })
}

// ---------------- Tauri 命令 ----------------

fn opt_str(c: &crate::model::Connection, key: &str) -> String {
    c.options.get(key).and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

#[tauri::command]
pub async fn db_connect(
    state: State<'_, AppState>,
    ssh: State<'_, SshManager>,
    mgr: State<'_, DbManager>,
    conn_id: String,
) -> AppResult<ServerInfo> {
    let c = state.store()?.get_connection(&conn_id)?;
    let password = if c.saved_secrets.contains(&SecretField::Password) {
        let vault = state.vault()?;
        state.store()?.get_secret(&vault, &c.id, SecretField::Password)?
    } else {
        None
    };
    let spec = spec_from_connection(&c, password)?;
    let database = spec.database.clone();
    let tunnel = match c.tunnel_id.as_deref() {
        Some(tid) => {
            let hops = crate::ssh::manager::resolve_chain(&state, tid)?;
            let ctx = ConnectCtx {
                session_id: format!("db-tunnel-{conn_id}"),
                forwarded: None,
                known_hosts: ssh.known_hosts.clone(),
                asker: ssh.asker.clone(),
                save_secret: None,
                progress: Arc::new(|_: String| {}),
            };
            Some(mgr.tunnels.forward(tid, &spec.host, spec.port, || connect_chain(&hops, &ctx)).await?)
        }
        None => None,
    };
    let (host, port) = match &tunnel {
        Some(t) => ("127.0.0.1".to_string(), t.local_port),
        None => (spec.host.clone(), spec.port),
    };
    let driver = open_driver(&spec, &host, port).await?;
    let protected = c.env == Env::Prod;
    let read_only = c.options.get("readOnly").and_then(|v| v.as_bool()).unwrap_or(false);
    // PostgreSQL / Kingbase 一个连接绑定一个库，「当前 schema」由 ping 返回（通常 public），不能用库名
    let initial_schema = if matches!(c.kind, ConnectionKind::Postgres | ConnectionKind::Kingbase | ConnectionKind::Sqlite | ConnectionKind::SqlServer) { None } else { database };
    mgr.put(&conn_id, Arc::new(Session::new(driver, tunnel, protected, read_only, initial_schema)))?;
    let info = mgr.server_info(&conn_id).await?;
    tracing::info!(conn = %conn_id, product = %info.product, version = %info.version, via_tunnel = info.via_tunnel, "数据库连接就绪");
    Ok(info)
}

/// 连接设置 → 连接参数（`db_connect` 和「测试连接」共用，保证两边判断一致）
pub fn spec_from_connection(c: &crate::model::Connection, password: Option<zeroize::Zeroizing<String>>) -> AppResult<DbSpec> {
    if !matches!(c.kind, ConnectionKind::Mysql | ConnectionKind::ClickHouse | ConnectionKind::Postgres | ConnectionKind::Kingbase | ConnectionKind::Sqlite | ConnectionKind::SqlServer) {
        return Err(AppError::Invalid(format!("{} 的内置驱动将在后续版本提供", c.kind.as_str())));
    }
    if c.host.trim().is_empty() && c.kind != ConnectionKind::Sqlite {
        return Err(AppError::Invalid("主机地址不能为空".into()));
    }
    let default_port = match c.kind {
        ConnectionKind::Mysql => 3306,
        ConnectionKind::ClickHouse => 8123,
        ConnectionKind::Postgres => 5432,
        ConnectionKind::Kingbase => 54321,
        ConnectionKind::SqlServer => 1433,
        _ => 0,
    };
    let database = if c.kind == ConnectionKind::Sqlite {
        // SQLite: 文件路径可能在 options.database 或 options.filePath，优先 filePath
        Some(opt_str(c, "filePath")).filter(|s| !s.trim().is_empty()).or_else(|| Some(opt_str(c, "database")).filter(|s| !s.trim().is_empty()))
    } else {
        Some(opt_str(c, "database")).filter(|s| !s.trim().is_empty())
    };
    Ok(DbSpec {
        kind: c.kind,
        host: c.host.trim().to_string(),
        port: c.port.unwrap_or(default_port),
        username: c.username.clone(),
        password,
        database,
        tls: {
            let t = opt_str(c, "tls");
            if t.is_empty() { "prefer".into() } else { t }
        },
    })
}

#[tauri::command]
pub async fn db_close(mgr: State<'_, DbManager>, conn_id: String) -> AppResult<()> {
    mgr.close(conn_id).await
}

#[tauri::command]
pub async fn db_schemas(mgr: State<'_, DbManager>, conn_id: String) -> AppResult<Vec<SchemaInfo>> {
    mgr.schemas(conn_id).await
}

#[tauri::command]
pub async fn db_tables(mgr: State<'_, DbManager>, conn_id: String, schema: String) -> AppResult<Vec<TableInfo>> {
    mgr.tables(conn_id, schema).await
}

#[tauri::command]
pub async fn db_columns(mgr: State<'_, DbManager>, conn_id: String, schema: String, table: String) -> AppResult<Vec<ColumnInfo>> {
    mgr.columns(conn_id, schema, table).await
}

#[tauri::command]
pub async fn db_indexes(mgr: State<'_, DbManager>, conn_id: String, schema: String, table: String) -> AppResult<Vec<IndexInfo>> {
    mgr.indexes(conn_id, schema, table).await
}

#[tauri::command]
pub async fn db_ddl(mgr: State<'_, DbManager>, conn_id: String, schema: String, table: String) -> AppResult<String> {
    mgr.ddl(conn_id, schema, table).await
}

#[tauri::command]
pub async fn db_query(
    state: State<'_, AppState>,
    mgr: State<'_, DbManager>,
    conn_id: String,
    sql: String,
    limit: Option<usize>,
    confirmed: Option<bool>,
) -> AppResult<Vec<ResultSet>> {
    let sets = mgr.query(conn_id.clone(), sql.clone(), limit, confirmed.unwrap_or(false)).await?;
    // 记录历史（失败不影响结果）
    let ok = sets.iter().all(|s| s.error.is_none());
    let elapsed: u64 = sets.iter().map(|s| s.elapsed_ms).sum();
    let rows: i64 = sets.iter().map(|s| s.affected.unwrap_or(s.rows.len() as u64) as i64).sum();
    if let Ok(store) = state.store() {
        let _ = store.add_query_history(&conn_id, sql.trim(), ok, elapsed as i64, Some(rows));
    }
    Ok(sets)
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn db_table_rows(
    mgr: State<'_, DbManager>,
    conn_id: String,
    schema: String,
    table: String,
    sort: Option<Sort>,
    filters: Option<Vec<Filter>>,
    limit: Option<usize>,
    offset: Option<usize>,
    with_count: Option<bool>,
) -> AppResult<TablePage> {
    mgr.table_rows(
        conn_id,
        schema,
        table,
        sort,
        filters.unwrap_or_default(),
        limit.unwrap_or(DEFAULT_LIMIT),
        offset.unwrap_or(0),
        with_count.unwrap_or(true),
    )
    .await
}

#[tauri::command]
pub async fn db_edit_info(mgr: State<'_, DbManager>, conn_id: String, schema: String, table: String) -> AppResult<edit::EditInfo> {
    mgr.edit_info(conn_id, schema, table).await
}

#[tauri::command]
pub async fn db_edit_preview(mgr: State<'_, DbManager>, conn_id: String, schema: String, table: String, edits: Vec<edit::RowEdit>) -> AppResult<Vec<String>> {
    mgr.edit_preview(conn_id, schema, table, edits).await
}

#[tauri::command]
pub async fn db_edit_apply(
    state: State<'_, AppState>,
    mgr: State<'_, DbManager>,
    conn_id: String,
    schema: String,
    table: String,
    edits: Vec<edit::RowEdit>,
    confirmed: Option<bool>,
) -> AppResult<edit::EditOutcome> {
    let started = std::time::Instant::now();
    let out = mgr.edit_apply(conn_id.clone(), schema, table, edits, confirmed.unwrap_or(false)).await?;
    // 网格里提交的修改也进查询历史，事后能查到改了什么
    if let Ok(store) = state.store() {
        let _ = store.add_query_history(&conn_id, &format!("{};", out.statements.join(";\n")), true, started.elapsed().as_millis() as i64, Some(out.affected as i64));
    }
    Ok(out)
}

fn record_ddl(state: &AppState, conn_id: &str, statements: &[String], started: std::time::Instant) {
    // 结构修改也进查询历史，事后能查到改了什么
    if let Ok(store) = state.store() {
        let _ = store.add_query_history(conn_id, &format!("{};", statements.join(";\n")), true, started.elapsed().as_millis() as i64, None);
    }
}

#[tauri::command]
pub async fn db_design_preview(mgr: State<'_, DbManager>, conn_id: String, schema: String, table: String, ops: Vec<design::DesignOp>) -> AppResult<Vec<String>> {
    mgr.design_preview(conn_id, schema, table, ops).await
}

#[tauri::command]
pub async fn db_design_apply(
    state: State<'_, AppState>,
    mgr: State<'_, DbManager>,
    conn_id: String,
    schema: String,
    table: String,
    ops: Vec<design::DesignOp>,
    confirmed: Option<bool>,
) -> AppResult<Vec<String>> {
    let started = std::time::Instant::now();
    let out = mgr.design_apply(conn_id.clone(), schema, table, ops, confirmed.unwrap_or(false)).await?;
    record_ddl(&state, &conn_id, &out, started);
    Ok(out)
}

#[tauri::command]
pub async fn db_create_table_preview(mgr: State<'_, DbManager>, conn_id: String, schema: String, def: design::TableDef) -> AppResult<Vec<String>> {
    mgr.create_table_preview(conn_id, schema, def).await
}

#[tauri::command]
pub async fn db_create_table_apply(
    state: State<'_, AppState>,
    mgr: State<'_, DbManager>,
    conn_id: String,
    schema: String,
    def: design::TableDef,
    confirmed: Option<bool>,
) -> AppResult<Vec<String>> {
    let started = std::time::Instant::now();
    let out = mgr.create_table_apply(conn_id.clone(), schema, def, confirmed.unwrap_or(false)).await?;
    record_ddl(&state, &conn_id, &out, started);
    Ok(out)
}

/// 导出 / 导入的进度事件（`db://transfer`）
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransferProgress<'a> {
    job_id: &'a str,
    rows: u64,
}

fn progress_emitter(app: tauri::AppHandle, job_id: String) -> impl Fn(u64) + Send + Sync {
    use tauri::Emitter;
    move |rows| {
        let _ = app.emit("db://transfer", TransferProgress { job_id: &job_id, rows });
    }
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn db_export_table(
    app: tauri::AppHandle,
    mgr: State<'_, DbManager>,
    job_id: String,
    conn_id: String,
    schema: String,
    table: String,
    sort: Option<Sort>,
    filters: Option<Vec<Filter>>,
    path: String,
    options: transfer::ExportOptions,
) -> AppResult<transfer::ExportSummary> {
    let cancel = mgr.job_begin(&job_id);
    let progress = progress_emitter(app, job_id.clone());
    let r = mgr.export_table(conn_id, schema, table, sort, filters.unwrap_or_default(), path, options, &cancel, &progress).await;
    mgr.job_end(&job_id);
    r
}

#[tauri::command]
pub async fn db_export_rows(
    mgr: State<'_, DbManager>,
    conn_id: String,
    name: String,
    columns: Vec<Column>,
    rows: Vec<Vec<J>>,
    path: String,
    options: transfer::ExportOptions,
) -> AppResult<transfer::ExportSummary> {
    mgr.export_rows(conn_id, name, columns, rows, path, options).await
}

#[tauri::command]
pub async fn db_import_preview(path: String, options: Option<transfer::CsvOptions>) -> AppResult<transfer::CsvPreview> {
    let o = options.unwrap_or_else(|| transfer::CsvOptions { header: true, ..Default::default() });
    tokio::task::spawn_blocking(move || transfer::csv_preview(&path, &o)).await.map_err(|e| AppError::Internal(format!("读取文件失败：{e}")))?
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn db_import_csv(
    app: tauri::AppHandle,
    mgr: State<'_, DbManager>,
    job_id: String,
    conn_id: String,
    schema: String,
    table: String,
    path: String,
    options: transfer::ImportOptions,
    confirmed: Option<bool>,
) -> AppResult<transfer::ImportSummary> {
    let cancel = mgr.job_begin(&job_id);
    let progress = progress_emitter(app, job_id.clone());
    let r = mgr.import_csv(conn_id, schema, table, path, options, confirmed.unwrap_or(false), &cancel, &progress).await;
    mgr.job_end(&job_id);
    r
}

/// 取消正在跑的导出 / 导入；任务已经结束时返回 false
#[tauri::command]
pub async fn db_transfer_cancel(mgr: State<'_, DbManager>, job_id: String) -> AppResult<bool> {
    Ok(mgr.job_cancel(&job_id))
}

#[tauri::command]
pub async fn db_cancel(mgr: State<'_, DbManager>, conn_id: String) -> AppResult<bool> {
    mgr.cancel(conn_id).await
}

#[tauri::command]
pub async fn db_history(state: State<'_, AppState>, conn_id: String, limit: Option<i64>) -> AppResult<Vec<QueryHistoryItem>> {
    state.store()?.list_query_history(&conn_id, limit.unwrap_or(100))
}

#[tauri::command]
pub async fn db_favorites(state: State<'_, AppState>, conn_id: String) -> AppResult<Vec<crate::store::QueryFavorite>> {
    state.store()?.list_query_favorites(&conn_id)
}

#[tauri::command]
pub async fn db_favorite_save(state: State<'_, AppState>, conn_id: String, name: String, sql: String, overwrite: Option<bool>) -> AppResult<crate::store::QueryFavorite> {
    state.store()?.save_query_favorite(&conn_id, &name, &sql, overwrite.unwrap_or(false))
}

#[tauri::command]
pub async fn db_favorite_delete(state: State<'_, AppState>, conn_id: String, id: i64) -> AppResult<()> {
    state.store()?.delete_query_favorite(&conn_id, id)
}

#[tauri::command]
pub async fn db_history_clear(state: State<'_, AppState>, conn_id: String) -> AppResult<()> {
    state.store()?.clear_query_history(&conn_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backtick_dialect_quotes_and_pages() {
        let d = BacktickDialect { numeric_prefixes: &["int", "bigint", "decimal"] };
        assert_eq!(d.quote_ident("a`b"), "`a``b`");
        assert_eq!(d.quote_str("it's \\ ok"), "'it\\'s \\\\ ok'");
        assert_eq!(d.qualified("s", "t"), "`s`.`t`");
        assert_eq!(
            d.page_sql("SELECT * FROM `s`.`t`", Some(&Sort { column: "id".into(), desc: true }), 500, 1000),
            "SELECT * FROM `s`.`t` ORDER BY `id` DESC LIMIT 500 OFFSET 1000"
        );
        assert!(d.is_numeric_type("int unsigned"));
        assert!(d.is_numeric_type("Nullable(Int64)".replace("Int", "int").as_str()));
        assert!(!d.is_numeric_type("varchar(20)"));
    }

    #[test]
    fn where_clause_quotes_by_type() {
        let d = BacktickDialect { numeric_prefixes: &["int"] };
        let numeric = |c: &str| c == "id";
        let w = d
            .where_clause(
                &[
                    Filter { column: "id".into(), op: ">=".into(), value: Some("10".into()) },
                    Filter { column: "name".into(), op: "like".into(), value: Some("%o'k%".into()) },
                    Filter { column: "age".into(), op: "=".into(), value: Some("3".into()) },
                    Filter { column: "x".into(), op: "isNull".into(), value: None },
                    Filter { column: "id".into(), op: "in".into(), value: Some("1, 2,abc".into()) },
                ],
                &numeric,
            )
            .unwrap();
        assert_eq!(w, "`id` >= 10 AND `name` LIKE '%o\\'k%' AND `age` = '3' AND `x` IS NULL AND `id` IN (1, 2, 'abc')");
        assert!(d.where_clause(&[Filter { column: "a".into(), op: "regexp".into(), value: None }], &numeric).is_err());
        assert_eq!(d.where_clause(&[], &numeric).unwrap(), "");
    }

    #[test]
    fn bytes_cell_hex_or_text() {
        assert_eq!(bytes_cell(b"hi", false), J::String("hi".into()));
        assert_eq!(bytes_cell(&[0xff, 0x00], false), serde_json::json!({ "$hex": "ff00" }));
        assert_eq!(bytes_cell(b"hi", true), serde_json::json!({ "$hex": "6869" }));
    }
}
