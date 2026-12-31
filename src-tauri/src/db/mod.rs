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
pub mod dump;
pub mod edit;
pub mod guard;
pub mod manage;
pub mod mysql;
pub mod pg;
pub mod sqlfile;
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
    /// MySQL 的会话开着 NO_BACKSLASH_ESCAPES：界面拆语句（光标所在的那一条）时要照这个规矩
    pub no_backslash_escapes: bool,
}

/// 会话此刻的状态（查询页执行前 / 改了 sql_mode 之后来问）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionState {
    /// MySQL：连接现在在哪个库里（没有就是 null）。别的库不报
    pub database: Option<String>,
    pub no_backslash_escapes: bool,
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
    /// 出错的原因是和服务器的连接断了：界面上据此提示「重新连接」
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lost: bool,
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

/// 长任务（转储、运行 SQL 文件）的进度。事件 `db://transfer` 里和 `jobId` 放在一起
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobProgress {
    /// 转储：已经写出的行数；运行 SQL 文件：已经执行成功的语句数
    pub rows: u64,
    /// 转储：做完了几张表；运行 SQL 文件：读到了文件的第几个字节
    pub done: u64,
    /// 转储：一共几张表；运行 SQL 文件：文件大小
    pub total: u64,
    /// 转储：正在处理的表
    pub label: Option<String>,
}

/// 流式读取时接一批行的回调：列的信息 + 这一批的行。返回错误（比如取消）就不再读了
pub type RowSink<'a> = &'a mut (dyn FnMut(&[Column], Vec<Vec<J>>) -> AppResult<()> + Send);

// ---------------- 方言 ----------------

/// 方言差异：标识符引号、字面量转义、分页语法、类型判断
pub trait Dialect: Send + Sync {
    fn quote_ident(&self, s: &str) -> String;
    fn quote_str(&self, s: &str) -> String;
    /// 同 [`Self::quote_str`]，直接追加到 `out`（导入拼大 SQL、导出写 SQL 时用，省掉每个值一次 String 分配）。
    /// 各驱动都覆写成了直接往里拼
    fn quote_str_into(&self, s: &str, out: &mut String) {
        out.push_str(&self.quote_str(s));
    }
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
    /// `base` 后面接上排序（不分页：整表导出一条 SELECT 从头读到尾时用）
    fn order_sql(&self, base: &str, order: Option<&Sort>) -> String {
        match order {
            Some(o) => format!("{base} ORDER BY {} {}", self.quote_ident(&o.column), if o.desc { "DESC" } else { "ASC" }),
            None => base.to_string(),
        }
    }
    fn is_numeric_type(&self, type_name: &str) -> bool;
    /// 引号里的反斜杠是不是「不是转义」（只有 MySQL 的会话开着 NO_BACKSLASH_ESCAPES 时是）
    fn no_backslash(&self) -> bool {
        false
    }
    /// 写进文件里的 SQL 要换一种写法时，换成哪种（见 [`NoBackslashDialect`]）。一般不用换
    fn for_files(&self) -> Option<BacktickDialect> {
        None
    }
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

/// 把字符串写成 SQL 字面量、直接追加到 `out`：`prefix` 是开头引号前的字符（SQL Server 的 `N`）；
/// `backslash` = MySQL 默认的写法（`\` 和 `'` 前面加反斜杠），否则只把 `'` 写成 `''`
pub(crate) fn push_str_literal(out: &mut String, s: &str, prefix: &str, backslash: bool) {
    out.reserve(s.len() + prefix.len() + 4);
    out.push_str(prefix);
    out.push('\'');
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'\'' {
            out.push_str(&s[start..i]);
            if backslash {
                out.push('\\');
                out.push('\'');
            } else {
                out.push_str("''");
            }
            start = i + 1;
        } else if backslash && c == b'\\' {
            out.push_str(&s[start..i]);
            out.push_str("\\\\");
            start = i + 1;
        }
    }
    out.push_str(&s[start..]);
    out.push('\'');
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
    fn quote_str_into(&self, s: &str, out: &mut String) {
        push_str_literal(out, s, "", true);
    }
    fn is_numeric_type(&self, type_name: &str) -> bool {
        let t = type_name.trim().trim_start_matches("Nullable(").to_ascii_lowercase();
        self.numeric_prefixes.iter().any(|p| t.starts_with(p))
    }
}

/// MySQL 的会话开着 `NO_BACKSLASH_ESCAPES` 时的写法：字符串里反斜杠就是反斜杠，引号写两遍。
///
/// 这种会话里还照 [`BacktickDialect`] 那样写（`\'`、`\\`）的话：`C:\temp` 存进去成了 `C:\\temp`；
/// 更要紧的是 `\'` 不再是「引号」而是「一个反斜杠 + 字符串到此结束」——单元格里、CSV 里的一个值
/// （`\'; DROP TABLE t; -- `）就能从引号里跑出来，后面的当成语句执行
pub struct NoBackslashDialect {
    pub numeric_prefixes: &'static [&'static str],
}

impl Dialect for NoBackslashDialect {
    fn quote_ident(&self, s: &str) -> String {
        format!("`{}`", s.replace('`', "``"))
    }
    fn quote_str(&self, s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }
    fn quote_str_into(&self, s: &str, out: &mut String) {
        push_str_literal(out, s, "", false);
    }
    fn is_numeric_type(&self, type_name: &str) -> bool {
        BacktickDialect { numeric_prefixes: self.numeric_prefixes }.is_numeric_type(type_name)
    }
    fn no_backslash(&self) -> bool {
        true
    }
    /// 导出的 SQL 文件不照这个会话的规矩写，照 MySQL 默认的写（反斜杠是转义）：服务器给的建表语句不管会话是什么模式
    /// 都是那么写的（在真的 MySQL 上看过），文件里的数据要和它一致；文件开头另有一句把导入的会话调成这种读法
    fn for_files(&self) -> Option<BacktickDialect> {
        Some(BacktickDialect { numeric_prefixes: self.numeric_prefixes })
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
    /// 在「没有选库」的查询页里执行。MySQL：连接这时候不在任何库里才执行（见 `MysqlDriver::execute_unselected`）；
    /// 别的库没有这回事，照常执行
    pub async fn execute_unselected(&self, sql: &str, limit: usize) -> AppResult<ResultSet> {
        match self {
            Driver::Mysql(d) => d.execute_unselected(sql, limit).await,
            _ => self.execute(sql, None, limit).await,
        }
    }
    /// 能不能把一条查询的结果从头到尾流式读出来（[`Self::stream_rows`]）。SQLite 没有
    pub fn can_stream(&self) -> bool {
        !matches!(self, Driver::Sqlite(_))
    }
    /// 把一条查询的全部行读出来，一批一批交给 `on_rows`（不整个放进内存、不分页）。`on_rows` 返回错误就停下
    pub async fn stream_rows(&self, sql: &str, schema: Option<&str>, batch: usize, on_rows: RowSink<'_>) -> AppResult<u64> {
        match self {
            Driver::Mysql(d) => d.stream(sql, schema, batch, on_rows).await,
            Driver::ClickHouse(d) => d.stream(sql, schema, batch, on_rows).await,
            Driver::Pg(d) => d.stream(sql, schema, batch, on_rows).await,
            Driver::Mssql(d) => d.stream(sql, batch, on_rows).await,
            Driver::Sqlite(_) => Err(AppError::Internal("SQLite 没有流式读".into())),
        }
    }
    /// MySQL 的会话现在是不是开着 NO_BACKSLASH_ESCAPES（引号里的反斜杠不是转义）。别的库一律 false
    pub fn no_backslash(&self) -> bool {
        matches!(self, Driver::Mysql(d) if d.no_backslash())
    }
    /// （这条连接现在在哪个库里, 会话是不是开着 NO_BACKSLASH_ESCAPES）。只有 MySQL 有的问
    pub async fn session_state(&self) -> AppResult<(Option<String>, bool)> {
        match self {
            Driver::Mysql(d) => d.session_state().await,
            _ => Ok((None, false)),
        }
    }
    /// 取消正在执行的语句
    pub async fn cancel(&self) -> AppResult<bool> {
        dispatch!(self, d => d.cancel().await)
    }
    /// 执行文件里的一条语句（不取结果），返回影响的行数。
    /// SQLite 不走 `execute`：那边会再按分号拆一遍，而触发器的正文里本来就有分号
    pub async fn execute_script(&self, sql: &str, schema: Option<&str>) -> AppResult<u64> {
        match self {
            Driver::Sqlite(d) => d.execute_batch(sql).await,
            _ => Ok(self.execute(sql, schema, 1).await?.affected.unwrap_or(0)),
        }
    }
    /// 这条连接上是不是还有没提交的事务。`None` = 问不出来（ClickHouse 没有事务）。
    /// **只给「运行 SQL 文件」收尾时用**：MySQL 和 PostgreSQL 的问法会留下一点痕迹（见各分支），
    /// 问完之后这条连接要么回滚、要么直接关掉，不能接着当普通会话用
    pub async fn in_transaction(&self) -> Option<bool> {
        match self {
            // 事务进行中不允许改「下一个事务」的隔离级别（错误 1568）；不在事务里时这句只对下一个事务有效
            Driver::Mysql(d) => match d.execute("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ", None, 1).await {
                Ok(_) => Some(false),
                Err(AppError::Sql(m)) if m.starts_with("[1568]") => Some(true),
                Err(_) => None,
            },
            // SAVEPOINT 只能在事务块里用：不在事务里报 25P01；事务因为前面出错已经作废时报 25P02
            Driver::Pg(d) => match d.execute("SAVEPOINT qimen_probe", None, 1).await {
                Ok(_) => Some(true),
                Err(AppError::Sql(m)) if m.starts_with("[25P02]") => Some(true),
                Err(AppError::Sql(m)) if m.starts_with("[25P01]") => Some(false),
                Err(_) => None,
            },
            Driver::Mssql(d) => {
                let r = d.execute("SELECT @@TRANCOUNT", None, 1).await.ok()?;
                let v = r.rows.first()?.first()?;
                Some(v.as_i64().or_else(|| v.as_str().and_then(|t| t.trim().parse().ok())).unwrap_or(0) > 0)
            }
            Driver::Sqlite(d) => d.in_transaction().await,
            Driver::ClickHouse(_) => None,
        }
    }
    /// 这条连接上是不是有一个还没结束的事务（用户在查询页里 BEGIN 了，还没 COMMIT / ROLLBACK）。
    /// 和 [`Self::in_transaction`] 不一样：不动连接上的任何东西，随时可以问。
    /// MySQL / PostgreSQL 是照执行过的语句记的，拿不准时说「有」；`None` = 没有事务这回事，或者问不出来
    pub async fn open_tx(&self) -> Option<bool> {
        match self {
            Driver::Mysql(d) => Some(d.in_tx()),
            Driver::Pg(d) => Some(d.in_tx()),
            // 这两家的问法本来就不留痕迹
            Driver::Mssql(_) | Driver::Sqlite(_) => self.in_transaction().await,
            Driver::ClickHouse(_) => None,
        }
    }
    /// 会话里可能被改过的状态作废（PostgreSQL 的 search_path）：下次执行时重新设置
    pub fn forget_session_state(&self) {
        if let Driver::Pg(d) = self {
            d.forget_schema();
        }
    }
    pub async fn close(self) {
        dispatch!(self, d => d.close().await)
    }
}

/// 这个会话是怎么连上的：要再开一条同样的连接时用（密码只在内存里，随会话一起丢弃）
struct Origin {
    spec: DbSpec,
    host: String,
    port: u16,
}

/// 一个 Tauri 连接 = 一个会话
pub struct Session {
    pub driver: Driver,
    origin: Option<Origin>,
    _tunnel: Option<TunnelLease>,
    pub protected: bool,
    pub read_only: bool,
    /// 当前默认库（USE 切换）
    pub schema: Mutex<Option<String>>,
    /// 普通查询拿读锁（互不阻塞）；行内编辑提交拿写锁，保证事务期间没有别的语句混进同一条连接
    pub gate: tokio::sync::RwLock<()>,
}

impl Session {
    /// 界面上的写操作（行内编辑、导入、改表结构、删表、建删库、转储）动手之前调：
    /// 用户在查询页里开的事务还没结束时不做。
    ///
    /// 这些操作和查询页用的是同一条连接，自己还要开事务 / 执行 DDL：
    /// MySQL 里一句 `START TRANSACTION`（或者任何一句 DDL）会把用户那个事务**顺手提交掉**——
    /// 用户本想核对完再决定提交还是回滚；PostgreSQL 里我们的 `COMMIT` / `ROLLBACK` 会替用户提交 / 撤销；
    /// SQL Server 里成了嵌套事务，界面说「已提交」其实还挂在用户的外层事务里
    pub(crate) async fn refuse_inside_user_tx(&self, what: &str) -> AppResult<()> {
        if self.driver.open_tx().await == Some(true) {
            return Err(AppError::Invalid(format!(
                "这个连接上有一个还没结束的事务（在查询页里执行过 BEGIN / START TRANSACTION，或者关掉了自动提交，还没有 COMMIT / ROLLBACK）。{what}用的是同一条连接，会把那个事务提前提交或者一起撤销。先到查询页里把它提交或回滚，再来做这件事（现在什么都没有执行）"
            )));
        }
        Ok(())
    }

    pub fn new(driver: Driver, tunnel: Option<TunnelLease>, protected: bool, read_only: bool, schema: Option<String>) -> Self {
        Self { driver, origin: None, _tunnel: tunnel, protected, read_only, schema: Mutex::new(schema), gate: tokio::sync::RwLock::new(()) }
    }
    /// 记下这个会话是怎么连上的（`host` / `port` 是实际连的地址：经隧道时是本机的转发端口）
    pub fn with_origin(mut self, spec: DbSpec, host: String, port: u16) -> Self {
        self.origin = Some(Origin { spec, host, port });
        self
    }
    /// 再开一条和这个会话一样的连接（同一个账号、同一条隧道），用完由调用的人关掉。
    /// 给「运行 SQL 文件」用：文件里改的会话设置（时区、外键检查、锁着的表、没提交的事务）
    /// 跟着那条连接一起结束，不会留在用户正在用的这个会话里
    pub async fn fork(&self) -> AppResult<Driver> {
        let o = self.origin.as_ref().ok_or_else(|| AppError::Internal("这个会话没有记下连接参数，不能另开连接".into()))?;
        open_driver(&o.spec, &o.host, o.port).await
    }
    fn current_schema(&self) -> Option<String> {
        self.schema.lock().ok().and_then(|s| s.clone())
    }
}

/// 查询页里一条语句没做成时给用户看的话
fn statement_error(e: &AppError, flavor: edit::Flavor) -> String {
    match (e, flavor) {
        (AppError::Cancelled, edit::Flavor::Mssql) => MSSQL_STOPPED.to_string(),
        _ => e.to_string(),
    }
}

/// MySQL：一批语句执行到一半，会话的 NO_BACKSLASH_ESCAPES 变了，后面的没有执行时给用户看的话
pub const MODE_CHANGED: &str = "上一条语句执行之后，这个会话的 NO_BACKSLASH_ESCAPES（反斜杠是不是转义符）变了。这一批后面的语句是照原来的读法拆开、检查的，所以没有执行：把后面的再执行一次就行（会照现在的读法来）";

/// SQL Server 上一条语句被停下（或者连接断了）之后给用户看的话
pub const MSSQL_STOPPED: &str = "已停止。SQL Server 的「停止」结束的是整个会话（连接断开也是这个结果）：还没提交的事务已经回滚，临时表和会话里的设置（SET …）都没了；下一条语句会在新的会话里执行";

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
    open_driver_as(spec, host, port, false).await
}

/// `read_only`：这个连接勾了「只读」。只对 SQLite 有区别——文件按只读打开，写操作在 SQLite 那一层就做不了
/// （别的库的只读只靠拆语句把关那一层）；文件不存在时也不会顺手建一个空的出来
pub async fn open_driver_as(spec: &DbSpec, host: &str, port: u16, read_only: bool) -> AppResult<Driver> {
    let fut = async {
        match spec.kind {
            ConnectionKind::Mysql => Ok(Driver::Mysql(Box::new(mysql::MysqlDriver::connect(spec, host, port).await?))),
            ConnectionKind::ClickHouse => Ok(Driver::ClickHouse(Box::new(clickhouse::ChDriver::connect(spec, host, port).await?))),
            ConnectionKind::Postgres | ConnectionKind::Kingbase => Ok(Driver::Pg(Box::new(pg::PgDriver::connect(spec, host, port).await?))),
            ConnectionKind::Sqlite => {
                // filePath 在 DbSpec.database 里传过来
                let path = spec.database.as_deref().filter(|p| !p.trim().is_empty()).ok_or_else(|| AppError::Invalid("SQLite 数据库文件路径不能为空".into()))?;
                Ok(Driver::Sqlite(Box::new(sqlite::SqliteDriver::connect(path, read_only).await?)))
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
            no_backslash_escapes: s.driver.no_backslash(),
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
    /// 保活 / 探测：发一个最轻的请求。闲着的连接会被防火墙、SSH 隧道、服务器的空闲超时掐掉；
    /// 报出传输层的错误（`AppError::Ssh`）= 连接已经断了
    pub async fn ping(&self, conn_id: &str) -> AppResult<()> {
        let s = self.get(conn_id)?;
        // 正在提交行内编辑 / 转储（独占着连接）时不插进去：那本身就是活动
        let Ok(_gate) = s.gate.try_read() else {
            return Ok(());
        };
        meta(s.driver.ping()).await.map(|_| ())
    }

    pub async fn session_state(&self, conn_id: &str) -> AppResult<SessionState> {
        let s = self.get(conn_id)?;
        let _gate = s.gate.read().await;
        let (database, no_backslash_escapes) = meta(s.driver.session_state()).await?;
        Ok(SessionState { database, no_backslash_escapes })
    }

    /// 执行用户的 SQL，在会话记着的当前库里（`USE` 过会记住）。集成测试里用这个简短的写法
    #[cfg(test)]
    pub async fn query(&self, conn_id: String, sql: String, limit: Option<usize>, confirmed: bool) -> AppResult<Vec<ResultSet>> {
        self.query_in(conn_id, sql, None, limit, confirmed).await
    }

    /// 执行用户的 SQL。`schema` 是界面上这个查询页选的库 / 模式：给了就在它里面执行，
    /// 这一批里的 `USE` 只管这一批后面的语句（各查询页各记各的，不会互相串）；
    /// 没给就用会话记着的当前库。
    ///
    /// 原来界面上「在此库新建查询」只是把库名显示在查询页上，执行时用的却是会话的当前库：
    /// 连接没设默认库时报 `No database selected`，设了的话语句会悄悄跑到另一个库里去
    pub async fn query_in(&self, conn_id: String, sql: String, schema: Option<String>, limit: Option<usize>, confirmed: bool) -> AppResult<Vec<ResultSet>> {
        let s = self.get(&conn_id)?;
        let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        // 按这个库自己的规矩拆（引号、注释、美元引号、DELIMITER、GO 各库不一样），每条语句顺带分好类
        let flavor = edit::Flavor::of(&s.driver);
        // MySQL 的会话开着 NO_BACKSLASH_ESCAPES 时，引号里的反斜杠不是转义：照服务器的读法拆。
        // 不然 `SELECT 'C:\' AS p; DROP TABLE t` 在我们眼里是一条只读的 SELECT，服务器执行的却是两条
        let nbe = s.driver.no_backslash();
        let statements = guard::parse_with(&sql, flavor, nbe)?;
        if statements.is_empty() {
            return Err(AppError::Invalid("没有可执行的语句".into()));
        }
        // 这一批是照「现在」的规矩拆好、把好关才开始执行的：中间有一条改了 sql_mode，后面几条服务器就可能换一种读法。
        // 牵涉到反斜杠那一项时（会话现在开着它，或者这一批里提到了它），改 sql_mode 的语句要单独执行
        if flavor == edit::Flavor::Mysql
            && statements.len() > 1
            && (nbe || sql.to_ascii_uppercase().contains("NO_BACKSLASH_ESCAPES"))
            && statements[..statements.len() - 1].iter().any(|st| guard::sets_sql_mode(&st.text))
        {
            return Err(AppError::Invalid(
                "这一批里有改 sql_mode 的语句，而且牵涉到 NO_BACKSLASH_ESCAPES（反斜杠是不是转义符）：它一执行，后面的语句服务器就换了一种读法。请把它单独执行，再执行后面的（这一批都没有执行）".into(),
            ));
        }
        // 先整体检查，避免执行到一半才被拦
        for st in &statements {
            match st.class.clone() {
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
        let explicit = schema.as_deref().is_some_and(|x| !x.trim().is_empty());
        // MySQL 的查询页没有选库（界面送来的是空字符串；不送 = 老的调用方式，用会话记着的库）。
        // MySQL 没有「不在任何库里」的切法：这条连接上别的页面用过哪个库，它就还在哪个库里——
        // 原来没选库的查询页里，不带库名的语句就悄悄落在那个库里（`DELETE FROM orders` 删的是谁的 orders？）
        let unselected = flavor == edit::Flavor::Mysql && schema.as_deref().is_some_and(|x| x.trim().is_empty());
        let mut current = if explicit {
            schema
        } else if unselected {
            None
        } else {
            s.current_schema()
        };
        let _gate = s.gate.read().await;
        let mut out = Vec::new();
        let mut rest = statements.into_iter().map(|st| st.text).peekable();
        while let Some(st) = rest.next() {
            let switches = sqlfile::use_target(flavor, st.trim());
            let exec = async {
                // 没选库、这一批里前面也没有 USE 过：连接不在任何库里才执行。USE 自己不用管在哪
                if unselected && current.is_none() && switches.is_none() {
                    s.driver.execute_unselected(&st, limit).await
                } else {
                    s.driver.execute(&st, current.as_deref(), limit).await
                }
            };
            let exec = tokio::time::timeout(QUERY_TIMEOUT, exec)
                .await
                .unwrap_or_else(|_| Err(AppError::Timeout(format!("语句执行超过 {} 秒，已放弃等待（可用「停止」取消服务端查询）", QUERY_TIMEOUT.as_secs()))));
            match exec {
                Ok(set) => {
                    // USE xxx 成功：这一批后面的语句跟着换库；没有指定库的（老的调用方式）还要让会话记住
                    if let Some(db) = switches {
                        if !explicit && !unselected && let Ok(mut cur) = s.schema.lock() {
                            *cur = Some(db.clone());
                        }
                        current = Some(db);
                    }
                    out.push(set);
                    // 这一批是照开始时的读法拆好、把好关的。执行到这里，服务器说会话的读法变了
                    // （上面那道检查认不出来的改法：值放在变量里、预处理语句……）：后面的是照旧读法拆的，不能再发
                    if s.driver.no_backslash() != nbe
                        && let Some(next) = rest.peek()
                    {
                        out.push(ResultSet { statement: next.clone(), error: Some(MODE_CHANGED.into()), ..Default::default() });
                        break;
                    }
                }
                Err(e) => {
                    // 传输层的错误（连接断了 / 被重置）做个记号
                    let lost = matches!(e, AppError::Ssh(_));
                    // SQL Server 的「停止」是另开一条连接把这个会话整个结束掉（见 mssql.rs）：只说一句「已取消」的话，
                    // 用户不知道前面 BEGIN TRAN 里改的已经回滚了，接着发 COMMIT 会报错、之后的语句各自直接生效
                    out.push(ResultSet { statement: st, error: Some(statement_error(&e, flavor)), lost, ..Default::default() });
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

/// 一条语句开头的几个词（转成大写）。前面的、词与词之间的空白和注释（`-- …`、`# …`、`/* … */`）跳过；遇到别的符号就到此为止
pub(crate) fn leading_words(sql: &str, n: usize) -> Vec<String> {
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() && out.len() < n {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if (c == b'-' && b.get(i + 1) == Some(&b'-')) || c == b'#' {
            i = sql[i..].find('\n').map_or(b.len(), |p| i + p + 1);
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            // 块注释可以嵌套
            let mut depth = 0usize;
            while i < b.len() {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let from = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(sql[from..i].to_ascii_uppercase());
        } else {
            break;
        }
    }
    out
}

/// 界面那边（JS）的数字是双精度浮点：绝对值超过这个数的整数存不准
const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

/// 整数 → JSON。界面存不准的大整数给字符串，别的照旧是数字。
///
/// 雪花 ID 这种 19 位的数当成数字送过去，到界面上就被取整成另一个数
/// （1765432109876543211 → 1765432109876543200）：显示、复制、导出的都是错的；改这一行时拿去定位的也是那个错的数——
/// 报「这一行已经不存在」，万一表里正好有那个数，改到的是另一行
pub(crate) fn i64_json(v: i64) -> J {
    if v.unsigned_abs() <= MAX_SAFE_INT { J::from(v) } else { J::String(v.to_string()) }
}

/// 同 [`i64_json`]，给的是整数的文本写法（超出 64 位有符号范围的、不是整数的也原样给字符串）
pub(crate) fn int_json(text: &str) -> J {
    match text.parse::<i64>() {
        Ok(v) if v.unsigned_abs() <= MAX_SAFE_INT => J::from(v),
        _ => J::String(text.to_string()),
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
    let read_only = c.options.get("readOnly").and_then(|v| v.as_bool()).unwrap_or(false);
    let driver = open_driver_as(&spec, &host, port, read_only).await?;
    let protected = c.env == Env::Prod;
    // PostgreSQL / Kingbase 一个连接绑定一个库，「当前 schema」由 ping 返回（通常 public），不能用库名
    let initial_schema = if matches!(c.kind, ConnectionKind::Postgres | ConnectionKind::Kingbase | ConnectionKind::Sqlite | ConnectionKind::SqlServer) { None } else { database };
    mgr.put(&conn_id, Arc::new(Session::new(driver, tunnel, protected, read_only, initial_schema).with_origin(spec, host, port)))?;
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

/// 保活：见 `DbManager::ping`
/// 会话此刻在哪个库里、反斜杠是不是转义（只有 MySQL 有的问）
#[tauri::command]
pub async fn db_session_state(mgr: State<'_, DbManager>, conn_id: String) -> AppResult<SessionState> {
    mgr.session_state(&conn_id).await
}

#[tauri::command]
pub async fn db_ping(mgr: State<'_, DbManager>, conn_id: String) -> AppResult<()> {
    mgr.ping(&conn_id).await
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
    schema: Option<String>,
    limit: Option<usize>,
    confirmed: Option<bool>,
) -> AppResult<Vec<ResultSet>> {
    let sets = mgr.query_in(conn_id.clone(), sql.clone(), schema, limit, confirmed.unwrap_or(false)).await?;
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
    /// 这个任务读完之前，这条连接上别的语句都要等它（整表导出一条 SELECT 从头读到尾时）
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    holds: bool,
}

fn progress_emitter(app: tauri::AppHandle, job_id: String) -> impl Fn(u64) + Send + Sync {
    use tauri::Emitter;
    move |rows| {
        let _ = app.emit("db://transfer", TransferProgress { job_id: &job_id, rows, holds: false });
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
    use tauri::Emitter;
    // 这次导出是不是一条 SELECT 从头读到尾的：读完之前这条连接上别的语句都要等它，要告诉界面。
    // 开始读的时候说一次，之后每次报进度都带着（界面的监听可能晚一拍才挂上，只说一次会错过）
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let progress = {
        let (app, job_id, held) = (app.clone(), job_id.clone(), held.clone());
        move |rows: u64| {
            let _ = app.emit("db://transfer", TransferProgress { job_id: &job_id, rows, holds: held.load(std::sync::atomic::Ordering::Relaxed) });
        }
    };
    let holds = {
        let job_id = job_id.clone();
        move || {
            held.store(true, std::sync::atomic::Ordering::Relaxed);
            let _ = app.emit("db://transfer", TransferProgress { job_id: &job_id, rows: 0, holds: true });
        }
    };
    let r = mgr.export_table_with(conn_id, schema, table, sort, filters.unwrap_or_default(), path, options, &cancel, &progress, &holds).await;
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

/// 转储 / 运行 SQL 文件的进度事件（也走 `db://transfer`，比上面那种多几个字段）
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobEvent<'a> {
    job_id: &'a str,
    #[serde(flatten)]
    progress: JobProgress,
}

fn job_emitter(app: tauri::AppHandle, job_id: String) -> impl Fn(JobProgress) + Send + Sync {
    use tauri::Emitter;
    move |progress| {
        let _ = app.emit("db://transfer", JobEvent { job_id: &job_id, progress });
    }
}

/// 转储 SQL 文件：整个库，或者 `options.tables` 点名的几张表
#[tauri::command]
pub async fn db_dump(app: tauri::AppHandle, mgr: State<'_, DbManager>, job_id: String, conn_id: String, schema: String, path: String, options: Option<dump::DumpOptions>) -> AppResult<dump::DumpSummary> {
    let cancel = mgr.job_begin(&job_id);
    let progress = job_emitter(app, job_id.clone());
    let r = mgr.dump(conn_id, schema, path, options.unwrap_or_default(), &cancel, &progress).await;
    mgr.job_end(&job_id);
    r
}

/// 运行 SQL 文件
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn db_run_sql_file(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    mgr: State<'_, DbManager>,
    job_id: String,
    conn_id: String,
    path: String,
    options: Option<sqlfile::RunFileOptions>,
    confirmed: Option<bool>,
) -> AppResult<sqlfile::RunFileSummary> {
    let cancel = mgr.job_begin(&job_id);
    let progress = job_emitter(app, job_id.clone());
    let r = mgr.run_sql_file(conn_id.clone(), path, options.unwrap_or_default(), confirmed.unwrap_or(false), &cancel, &progress).await;
    mgr.job_end(&job_id);
    // 查询历史里留一笔：什么时候在这个连接上跑过哪个文件、结果怎样
    if let (Ok(sum), Ok(store)) = (&r, state.store()) {
        let line = format!("-- 运行 SQL 文件 {}：成功 {} 条，失败 {} 条{}", sum.path, sum.statements, sum.failed, if sum.cancelled { "（中途取消）" } else if sum.stopped { "（出错后停下）" } else { "" });
        let _ = store.add_query_history(&conn_id, &line, sum.failed == 0 && !sum.cancelled, sum.elapsed_ms as i64, Some(sum.affected as i64));
    }
    r
}

#[tauri::command]
pub async fn db_database_options(mgr: State<'_, DbManager>, conn_id: String) -> AppResult<manage::DatabaseOptions> {
    mgr.database_options(conn_id).await
}

#[tauri::command]
pub async fn db_database_create_preview(mgr: State<'_, DbManager>, conn_id: String, def: manage::DatabaseDef) -> AppResult<Vec<String>> {
    mgr.database_create_preview(conn_id, def).await
}

#[tauri::command]
pub async fn db_database_create(state: State<'_, AppState>, mgr: State<'_, DbManager>, conn_id: String, def: manage::DatabaseDef) -> AppResult<Vec<String>> {
    let started = std::time::Instant::now();
    let out = mgr.database_create(conn_id.clone(), def).await?;
    record_ddl(&state, &conn_id, &out, started);
    Ok(out)
}

#[tauri::command]
pub async fn db_database_drop_preview(mgr: State<'_, DbManager>, conn_id: String, name: String) -> AppResult<Vec<String>> {
    mgr.database_drop_preview(conn_id, name).await
}

#[tauri::command]
pub async fn db_database_drop(state: State<'_, AppState>, mgr: State<'_, DbManager>, conn_id: String, name: String, typed: String) -> AppResult<Vec<String>> {
    let started = std::time::Instant::now();
    let out = mgr.database_drop(conn_id.clone(), name, typed).await?;
    record_ddl(&state, &conn_id, &out, started);
    Ok(out)
}

#[tauri::command]
pub async fn db_table_op_preview(mgr: State<'_, DbManager>, conn_id: String, schema: String, table: String, op: manage::TableOp) -> AppResult<Vec<String>> {
    mgr.table_op_preview(conn_id, schema, table, op).await
}

#[tauri::command]
pub async fn db_table_op(state: State<'_, AppState>, mgr: State<'_, DbManager>, conn_id: String, schema: String, table: String, op: manage::TableOp, confirmed: Option<bool>) -> AppResult<Vec<String>> {
    let started = std::time::Instant::now();
    let out = mgr.table_op(conn_id.clone(), schema, table, op, confirmed.unwrap_or(false)).await?;
    record_ddl(&state, &conn_id, &out, started);
    Ok(out)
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
    fn mysql_literals_under_no_backslash_escapes_double_the_quote_and_leave_backslashes_alone() {
        let d = NoBackslashDialect { numeric_prefixes: &["int"] };
        // 这种会话里反斜杠就是反斜杠；引号写两遍。照老写法（\\、\'）的话值会被改掉，带引号的还能从字符串里跑出来
        assert_eq!(d.quote_str(r"C:\temp\'; DROP TABLE t; -- \"), r"'C:\temp\''; DROP TABLE t; -- \'");
        assert_eq!(d.quote_str("it's"), "'it''s'");
        assert_eq!(d.quote_ident("a`b"), "`a``b`");
        assert!(d.is_numeric_type("INT(11)") && !d.is_numeric_type("varchar(8)"));
        // 默认的会话还是原来的写法
        let plain = BacktickDialect { numeric_prefixes: &["int"] };
        assert_eq!(plain.quote_str(r"a\b'c"), r"'a\\b\'c'");
    }

    #[test]
    fn a_stopped_statement_on_sql_server_says_what_stopping_did() {
        // SQL Server 的「停止」结束的是整个会话：只说「已取消」的话，用户不知道事务已经回滚了
        let said = statement_error(&AppError::Cancelled, edit::Flavor::Mssql);
        assert!(said.contains("结束的是整个会话") && said.contains("事务已经回滚"), "{said}");
        // 别的库、别的错：照原样
        assert_eq!(statement_error(&AppError::Cancelled, edit::Flavor::Mysql), "已取消");
        assert_eq!(statement_error(&AppError::Sql("boom".into()), edit::Flavor::Mssql), "boom");
    }

    #[test]
    fn a_whole_table_read_keeps_the_order_but_has_no_paging() {
        let d = BacktickDialect { numeric_prefixes: &[] };
        assert_eq!(d.order_sql("SELECT * FROM `t`", None), "SELECT * FROM `t`");
        assert_eq!(d.order_sql("SELECT * FROM `t` WHERE (`a` = 1)", Some(&Sort { column: "na`me".into(), desc: true })), "SELECT * FROM `t` WHERE (`a` = 1) ORDER BY `na``me` DESC");
    }

    #[test]
    fn integers_the_ui_cannot_hold_exactly_go_as_text() {
        use serde_json::json;
        // 界面（JS）存得准的照旧是数字
        for v in [0i64, 42, -7, 9_007_199_254_740_991, -9_007_199_254_740_991] {
            assert_eq!(i64_json(v), json!(v));
            assert_eq!(int_json(&v.to_string()), json!(v));
        }
        // 存不准的给字符串，每一位都在（雪花 ID、无符号 64 位的最大值）
        assert_eq!(i64_json(1_765_432_109_876_543_211), json!("1765432109876543211"));
        assert_eq!(i64_json(9_007_199_254_740_992), json!("9007199254740992"));
        assert_eq!(i64_json(-9_007_199_254_740_992), json!("-9007199254740992"));
        assert_eq!(i64_json(i64::MIN), json!("-9223372036854775808"));
        assert_eq!(int_json("1765432109876543211"), json!("1765432109876543211"));
        assert_eq!(int_json("18446744073709551615"), json!("18446744073709551615"));
        // 不是整数的原样给
        assert_eq!(int_json("abc"), json!("abc"));
    }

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
