//! SQLite 驱动（`rusqlite` bundled，同步 API，所有调用走 `spawn_blocking`）。
//!
//! 一个连接一个文件；文件路径从 `options.filePath` 取；没有「库」或「schema」概念，表直接在 main 下。
//! 取消：`InterruptHandle::interrupt()`（线程安全）。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use rusqlite::{Connection, OpenFlags, Statement};
use serde_json::Value as J;
use tokio::task;

use super::{Column, ColumnInfo, Dialect, IndexInfo, ResultSet, SchemaInfo, TableInfo};
use crate::error::{AppError, AppResult};

/// 双引号方言（同 PostgreSQL）
pub struct SqliteDialect;

impl Dialect for SqliteDialect {
    fn quote_ident(&self, s: &str) -> String {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
    fn quote_str(&self, s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }
    fn is_numeric_type(&self, type_name: &str) -> bool {
        let t = type_name.trim().to_ascii_lowercase();
        matches!(
            t.as_str(),
            "integer" | "int" | "tinyint" | "smallint" | "mediumint" | "bigint" | "real" | "double" | "float" | "numeric" | "decimal"
        ) || t.starts_with("numeric(")
            || t.starts_with("decimal(")
    }
}

static DIALECT: SqliteDialect = SqliteDialect;

/// 按分号拆语句，但不拆引号（'…' "…" `…` […]）和注释（-- … / /* … */）里的分号。
/// SQLite 的字符串没有反斜杠转义，引号写两遍表示引号本身——两个相邻的引号段正好等价，不用特殊处理。
fn split_sql(sql: &str) -> Vec<&str> {
    let b = sql.as_bytes();
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        match b[i] {
            q @ (b'\'' | b'"' | b'`') => {
                i += 1;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
            }
            b'[' => {
                while i < b.len() && b[i] != b']' {
                    i += 1;
                }
            }
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i += 1;
            }
            b';' => {
                out.push(&sql[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < b.len() {
        out.push(&sql[start..]);
    }
    out.into_iter().map(str::trim).filter(|s| !s.is_empty()).collect()
}

fn map_err(e: rusqlite::Error) -> AppError {
    use rusqlite::Error;
    match e {
        Error::SqliteFailure(ref fe, _) if fe.code == rusqlite::ErrorCode::OperationInterrupted => AppError::Cancelled,
        Error::ExecuteReturnedResults => AppError::Sql("该语句返回了结果集，请用 SELECT 执行".into()),
        Error::QueryReturnedNoRows => AppError::NotFound("未找到匹配的行".into()),
        _ => {
            let msg = e.to_string();
            if msg.contains("file is not a database") || msg.contains("file is encrypted") {
                return AppError::Sql(format!("无法打开文件：{msg}"));
            }
            if msg.contains("unable to open database file") {
                return AppError::Sql(format!("无法打开数据库文件（文件不存在或权限不足）：{msg}"));
            }
            AppError::Sql(msg)
        }
    }
}

/// SQLite 驱动：Connection + InterruptHandle 都要 Send，所以装箱后放 Arc 里让 spawn_blocking 闭包能移入
pub struct SqliteDriver {
    /// 文件路径（显示用）
    #[allow(dead_code)]
    path: PathBuf,
    /// Connection 不是 Sync（内有 RefCell），所以包一层 Mutex 才能在 spawn_blocking 间共享
    conn: Arc<std::sync::Mutex<Connection>>,
    interrupt: Arc<rusqlite::InterruptHandle>,
    #[allow(dead_code)]
    read_only: bool,
}

impl SqliteDriver {
    /// `file_path` 来自 `options.filePath`；`read_only` 来自连接设置的「只读模式」开关
    pub async fn connect(file_path: &str, read_only: bool) -> AppResult<Self> {
        let path = PathBuf::from(file_path);
        let p2 = path.clone();
        let conn = task::spawn_blocking(move || {
            let flags = if read_only {
                OpenFlags::SQLITE_OPEN_READ_ONLY
            } else {
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
            };
            Connection::open_with_flags(&p2, flags)
        })
        .await
        .map_err(|e| AppError::Internal(format!("spawn_blocking 失败：{e}")))?
        .map_err(map_err)?;
        let interrupt = conn.get_interrupt_handle();
        Ok(Self { path, conn: Arc::new(std::sync::Mutex::new(conn)), interrupt: Arc::new(interrupt), read_only })
    }

    pub fn dialect(&self) -> &dyn Dialect {
        &DIALECT
    }

    pub async fn ping(&self) -> AppResult<(String, String, Option<String>)> {
        let c = self.conn.clone();
        let ver = task::spawn_blocking(move || {
            let conn = c.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            conn.query_row("SELECT sqlite_version()", [], |r| r.get::<_, String>(0))
        })
            .await
            .map_err(|e| AppError::Internal(format!("spawn_blocking 失败：{e}")))?
            .map_err(map_err)?;
        // SQLite 只有 main（和 temp），没有库/schema 切换概念
        Ok(("SQLite".to_string(), ver, Some("main".to_string())))
    }

    pub async fn schemas(&self) -> AppResult<Vec<SchemaInfo>> {
        // SQLite 只有 main 和 temp
        Ok(vec![SchemaInfo { is_system: false, name: "main".to_string() }])
    }

    pub async fn tables(&self, _schema: &str) -> AppResult<Vec<TableInfo>> {
        let c = self.conn.clone();
        task::spawn_blocking(move || {
            let conn = c.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            let mut st = conn.prepare("SELECT name, type FROM sqlite_master WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
            let mut rows = st.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let name: String = r.get(0)?;
                let kind: String = r.get(1)?;
                // SQLite 没有现成的行数和大小（需要 COUNT 和 page 计算），元数据查询不跑 COUNT
                out.push(TableInfo { name, kind, rows: None, size_bytes: None, engine: None, comment: None });
            }
            Ok::<_, rusqlite::Error>(out)
        })
        .await
        .map_err(|e| AppError::Internal(format!("spawn_blocking 失败：{e}")))?
        .map_err(map_err)
    }

    pub async fn columns(&self, _schema: &str, table: &str) -> AppResult<Vec<ColumnInfo>> {
        let c = self.conn.clone();
        let t = table.to_string();
        task::spawn_blocking(move || {
            let conn = c.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            let mut st = conn.prepare(&format!("PRAGMA table_info({})", DIALECT.quote_ident(&t)))?;
            let mut rows = st.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let name: String = r.get(1)?;
                let type_name: String = r.get(2)?;
                let not_null: i32 = r.get(3)?;
                let default_value: Option<String> = r.get(4)?;
                let pk: i32 = r.get(5)?;
                out.push(ColumnInfo {
                    name,
                    type_name: if type_name.is_empty() { "BLOB".into() } else { type_name },
                    nullable: not_null == 0,
                    default: default_value,
                    key: if pk > 0 { Some("PRI".into()) } else { None },
                    extra: None,
                    comment: None,
                });
            }
            Ok::<_, rusqlite::Error>(out)
        })
        .await
        .map_err(|e| AppError::Internal(format!("spawn_blocking 失败：{e}")))?
        .map_err(map_err)
    }

    pub async fn indexes(&self, _schema: &str, table: &str) -> AppResult<Vec<IndexInfo>> {
        let c = self.conn.clone();
        let t = table.to_string();
        task::spawn_blocking(move || {
            let conn = c.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            let mut st = conn.prepare(&format!("PRAGMA index_list({})", DIALECT.quote_ident(&t)))?;
            let mut rows = st.query([])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let name: String = r.get(1)?;
                let unique: i32 = r.get(2)?;
                let origin: String = r.get(3)?;
                let mut cols = Vec::new();
                let mut st2 = conn.prepare(&format!("PRAGMA index_info({})", DIALECT.quote_ident(&name)))?;
                let mut r2 = st2.query([])?;
                while let Some(cr) = r2.next()? {
                    if let Ok(cname) = cr.get::<_, String>(2) {
                        cols.push(cname);
                    }
                }
                out.push(IndexInfo {
                    name,
                    unique: unique != 0,
                    kind: if origin == "pk" { "primary".into() } else { "index".into() },
                    columns: cols,
                });
            }
            // INTEGER PRIMARY KEY 是 rowid 别名，SQLite 不为它建索引，index_list 里没有。
            // 从 table_info 的 pk 列合成一条主键索引，跟 Navicat / TablePlus 的展示一致。
            if !out.iter().any(|i| i.kind == "primary") {
                let mut st = conn.prepare(&format!("PRAGMA table_info({})", DIALECT.quote_ident(&t)))?;
                let mut rows = st.query([])?;
                let mut pk_cols: Vec<(i32, String)> = Vec::new();
                while let Some(r) = rows.next()? {
                    let name: String = r.get(1)?;
                    let pk: i32 = r.get(5)?;
                    if pk > 0 {
                        pk_cols.push((pk, name));
                    }
                }
                if !pk_cols.is_empty() {
                    pk_cols.sort_by_key(|(k, _)| *k);
                    out.insert(0, IndexInfo {
                        name: "PRIMARY".into(),
                        unique: true,
                        kind: "primary".into(),
                        columns: pk_cols.into_iter().map(|(_, n)| n).collect(),
                    });
                }
            }
            Ok::<_, rusqlite::Error>(out)
        })
        .await
        .map_err(|e| AppError::Internal(format!("spawn_blocking 失败：{e}")))?
        .map_err(map_err)
    }

    pub async fn ddl(&self, _schema: &str, table: &str) -> AppResult<String> {
        let c = self.conn.clone();
        let t = table.to_string();
        task::spawn_blocking(move || {
            let conn = c.lock().map_err(|_| rusqlite::Error::InvalidQuery)?;
            let sql: String = conn.query_row(
                "SELECT sql FROM sqlite_master WHERE name = ? AND type IN ('table', 'view')",
                [&t],
                |r| r.get(0),
            )?;
            Ok::<_, rusqlite::Error>(sql)
        })
        .await
        .map_err(|e| AppError::Internal(format!("spawn_blocking 失败：{e}")))?
        .map_err(map_err)
    }

    pub async fn execute(&self, sql: &str, _schema: Option<&str>, limit: usize) -> AppResult<ResultSet> {
        let c = self.conn.clone();
        let s = sql.to_string();
        task::spawn_blocking(move || {
            let conn = c.lock().map_err(|_| AppError::Internal("SQLite 连接锁已损坏".into()))?;
            Self::execute_sync(&conn, &s, limit)
        })
            .await
            .map_err(|e| AppError::Internal(format!("spawn_blocking 失败：{e}")))?
    }

    /// 执行一段脚本（可以是多条语句，触发器这种正文里带分号的也行），返回改动的行数
    pub async fn execute_batch(&self, sql: &str) -> AppResult<u64> {
        let c = self.conn.clone();
        let s = sql.to_string();
        task::spawn_blocking(move || {
            let conn = c.lock().map_err(|_| AppError::Internal("SQLite 连接锁已损坏".into()))?;
            let before = conn.total_changes();
            conn.execute_batch(&s).map_err(map_err)?;
            Ok(conn.total_changes().saturating_sub(before))
        })
        .await
        .map_err(|e| AppError::Internal(format!("spawn_blocking 失败：{e}")))?
    }

    /// 这条连接上是不是有开着没提交的事务
    pub async fn in_transaction(&self) -> Option<bool> {
        let c = self.conn.clone();
        task::spawn_blocking(move || c.lock().ok().map(|conn| !conn.is_autocommit())).await.ok().flatten()
    }

    /// 一条查询的全部结果，每个值按文本（NULL 是 None，二进制按十六进制）。读 sqlite_master、PRAGMA 这类小结果用
    pub async fn rows_text(&self, sql: &str) -> AppResult<Vec<Vec<Option<String>>>> {
        let c = self.conn.clone();
        let s = sql.to_string();
        task::spawn_blocking(move || {
            let conn = c.lock().map_err(|_| AppError::Internal("SQLite 连接锁已损坏".into()))?;
            let mut st = conn.prepare(&s).map_err(map_err)?;
            let n = st.column_count();
            let mut rows = st.query([]).map_err(map_err)?;
            let mut out = Vec::new();
            while let Some(r) = rows.next().map_err(map_err)? {
                let mut row = Vec::with_capacity(n);
                for i in 0..n {
                    row.push(match r.get_ref(i).map_err(map_err)? {
                        rusqlite::types::ValueRef::Null => None,
                        rusqlite::types::ValueRef::Integer(v) => Some(v.to_string()),
                        rusqlite::types::ValueRef::Real(v) => Some(v.to_string()),
                        rusqlite::types::ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
                        rusqlite::types::ValueRef::Blob(b) => Some(hex::encode(b)),
                    });
                }
                out.push(row);
            }
            Ok(out)
        })
        .await
        .map_err(|e| AppError::Internal(format!("spawn_blocking 失败：{e}")))?
    }

    /// 把一条查询的每一行写成 `(值, 值, …)` 这样的 SQL 元组，一批一批从通道送出去（转储用，不整个放进内存）。
    /// 接收的一方不要了（取消 / 写文件出错）就停下。返回一共读了多少行
    pub fn stream_tuples(&self, sql: String, batch: usize, tx: tokio::sync::mpsc::Sender<Vec<String>>) -> task::JoinHandle<AppResult<u64>> {
        let c = self.conn.clone();
        task::spawn_blocking(move || {
            let conn = c.lock().map_err(|_| AppError::Internal("SQLite 连接锁已损坏".into()))?;
            let mut st = conn.prepare(&sql).map_err(map_err)?;
            let n = st.column_count();
            let mut rows = st.query([]).map_err(map_err)?;
            let mut buf: Vec<String> = Vec::with_capacity(batch);
            let mut total = 0u64;
            while let Some(r) = rows.next().map_err(map_err)? {
                let mut t = String::from("(");
                for i in 0..n {
                    if i > 0 {
                        t.push_str(", ");
                    }
                    t.push_str(&sql_literal(r.get_ref(i).map_err(map_err)?));
                }
                t.push(')');
                buf.push(t);
                total += 1;
                if buf.len() >= batch && tx.blocking_send(std::mem::take(&mut buf)).is_err() {
                    return Err(AppError::Cancelled);
                }
            }
            if !buf.is_empty() && tx.blocking_send(buf).is_err() {
                return Err(AppError::Cancelled);
            }
            Ok(total)
        })
    }

    fn execute_sync(conn: &Connection, sql: &str, limit: usize) -> AppResult<ResultSet> {
        let started = Instant::now();
        // 多语句按分号拆，逐条执行；遇错即停（后续不跑）
        let stmts = split_sql(sql);
        if stmts.is_empty() {
            return Ok(ResultSet {
                lost: false,
                statement: sql.to_string(),
                columns: Vec::new(),
                rows: Vec::new(),
                truncated: false,
                affected: None,
                elapsed_ms: 0,
                error: None,
            });
        }
        // 只有一条时直接执行；多条时前面的用 execute，最后一条用 prepare + query（有结果集也能接住）
        if stmts.len() == 1 {
            return Self::exec_one(conn, stmts[0], limit, started);
        }
        for s in &stmts[..stmts.len() - 1] {
            if let Err(e) = conn.execute(s, []) {
                return Err(map_err(e));
            }
        }
        Self::exec_one(conn, stmts[stmts.len() - 1], limit, started)
    }

    fn exec_one(conn: &Connection, sql: &str, limit: usize, started: Instant) -> AppResult<ResultSet> {
        let mut st = conn.prepare(sql).map_err(map_err)?;
        let col_count = st.column_count();
        if col_count == 0 {
            let affected = st.execute([]).map_err(map_err)?;
            return Ok(ResultSet {
                lost: false,
                statement: sql.to_string(),
                columns: Vec::new(),
                rows: Vec::new(),
                truncated: false,
                affected: Some(affected as u64),
                elapsed_ms: started.elapsed().as_millis() as u64,
                error: None,
            });
        }
        let columns = Self::build_columns(&st);
        let mut rows_data: Vec<Vec<J>> = Vec::new();
        let mut truncated = false;
        {
            let mut rows = st.raw_query();
            while let Some(r) = rows.next().map_err(map_err)? {
                if rows_data.len() >= limit {
                    truncated = true;
                    break;
                }
                let mut vals = Vec::with_capacity(col_count);
                for i in 0..col_count {
                    vals.push(cell_json(r.get_ref(i).map_err(map_err)?));
                }
                rows_data.push(vals);
            }
        }
        Ok(ResultSet {
            lost: false,
            statement: sql.to_string(),
            columns,
            rows: rows_data,
            truncated,
            affected: None,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error: None,
        })
    }

    fn build_columns(st: &Statement) -> Vec<Column> {
        st.columns()
            .map(|c| {
                let name = c.name().to_string();
                let type_name = c.decl_type().unwrap_or("").to_string();
                let tn = if type_name.is_empty() { "BLOB".to_string() } else { type_name };
                Column { numeric: DIALECT.is_numeric_type(&tn), name, type_name: tn }
            })
            .collect()
    }

    pub async fn cancel(&self) -> AppResult<bool> {
        self.interrupt.interrupt();
        Ok(true)
    }

    pub async fn close(self) {
        // Connection 丢弃即关闭
    }
}

/// 一个值写成 SQL 字面量（转储用）。原样存回去要和原来一模一样：
/// 实数用能读回同一个值的最短写法，文本里有 NUL 或者不是合法 UTF-8 时按字节写
pub fn sql_literal(v: rusqlite::types::ValueRef) -> String {
    use rusqlite::types::ValueRef as V;
    match v {
        V::Null => "NULL".into(),
        V::Integer(i) => i.to_string(),
        // SQLite 里存不了 NaN（会变成 NULL）；无穷大没有字面量，用一个必然溢出的数
        V::Real(f) if f.is_nan() => "NULL".into(),
        V::Real(f) if f.is_infinite() => (if f > 0.0 { "9e999" } else { "-9e999" }).into(),
        V::Real(f) => format!("{f:?}"),
        V::Text(t) => match std::str::from_utf8(t) {
            Ok(s) if !s.contains('\0') => format!("'{}'", s.replace('\'', "''")),
            _ => format!("CAST(X'{}' AS TEXT)", hex::encode(t)),
        },
        V::Blob(b) => format!("X'{}'", hex::encode(b)),
    }
}

fn cell_json(v: rusqlite::types::ValueRef) -> J {
    use rusqlite::types::ValueRef;
    match v {
        ValueRef::Null => J::Null,
        ValueRef::Integer(i) => J::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f).map_or(J::String(f.to_string()), J::Number),
        ValueRef::Text(b) => String::from_utf8_lossy(b).into_owned().into(),
        ValueRef::Blob(b) => serde_json::json!({ "$hex": hex::encode(b) }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_sql_respects_quotes_and_comments() {
        assert_eq!(
            split_sql("INSERT INTO t VALUES ('a;b', 'it''s; ok'); SELECT \"x;y\", [c;d], `e;f`;"),
            ["INSERT INTO t VALUES ('a;b', 'it''s; ok')", "SELECT \"x;y\", [c;d], `e;f`"]
        );
        // 反斜杠不是转义：'C:\' 到第二个引号就结束了
        assert_eq!(split_sql(r"SELECT 'C:\'; SELECT 2"), [r"SELECT 'C:\'", "SELECT 2"]);
        assert_eq!(split_sql("SELECT 1 -- a;b\n; /* c;d */ SELECT 2"), ["SELECT 1 -- a;b", "/* c;d */ SELECT 2"]);
        assert_eq!(split_sql("SELECT '没闭合; 的引号"), ["SELECT '没闭合; 的引号"]);
        assert!(split_sql(" ;; \n").is_empty());
        assert_eq!(split_sql("UPDATE t SET a = '中文；;' WHERE id = 1"), ["UPDATE t SET a = '中文；;' WHERE id = 1"]);
    }

    #[test]
    fn dialect_quotes() {
        assert_eq!(DIALECT.quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(DIALECT.quote_str("it's"), "'it''s'");
        assert!(DIALECT.is_numeric_type("INTEGER"));
        assert!(DIALECT.is_numeric_type("real"));
        assert!(!DIALECT.is_numeric_type("TEXT"));
    }

    #[test]
    fn cells_by_type() {
        use rusqlite::types::ValueRef;
        assert_eq!(cell_json(ValueRef::Null), J::Null);
        assert_eq!(cell_json(ValueRef::Integer(42)), serde_json::json!(42));
        assert_eq!(cell_json(ValueRef::Real(1.5)), serde_json::json!(1.5));
        assert_eq!(cell_json(ValueRef::Text(b"hello")), J::String("hello".into()));
        assert_eq!(cell_json(ValueRef::Blob(&[0xDE, 0xAD])), serde_json::json!({ "$hex": "dead" }));
    }
}
