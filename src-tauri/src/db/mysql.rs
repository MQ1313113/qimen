//! MySQL / MariaDB 驱动（`mysql_async`，纯 Rust，rustls）。
//!
//! 用户 SQL 走文本协议（`query_iter`）：所有值以字节返回，按列类型转成 JSON；
//! 元数据走预处理协议（`exec_iter`）带参数，避免拼接。
//! 取消：另开一条短连接 `KILL QUERY <thread_id>`。

use std::time::Instant;

use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::*;
use mysql_async::{Column as MyColumn, Conn, Opts, OptsBuilder, Row, SslOpts, Value};
use serde_json::Value as J;
use tokio::sync::Mutex as AsyncMutex;

use super::{BacktickDialect, Column, ColumnInfo, DbSpec, Dialect, IndexInfo, ResultSet, SchemaInfo, TableInfo, bytes_cell};
use crate::error::{AppError, AppResult, io_to_app};

static DIALECT: BacktickDialect = BacktickDialect {
    numeric_prefixes: &["tinyint", "smallint", "mediumint", "int", "bigint", "float", "double", "decimal", "numeric", "real", "bit", "year"],
};

const SYSTEM_SCHEMAS: &[&str] = &["information_schema", "performance_schema", "mysql", "sys"];

pub struct MysqlDriver {
    opts: Opts,
    conn: AsyncMutex<Conn>,
    thread_id: u32,
    /// 服务端版本（用来判断 MariaDB 和老版本语法）
    version_comment: String,
}

pub fn map_err(e: mysql_async::Error) -> AppError {
    use mysql_async::Error as E;
    match e {
        E::Server(s) => {
            let msg = format!("[{}] {}", s.code, s.message);
            match s.code {
                1045 => AppError::AuthFailed("用户名或密码错误（Access denied）".into()),
                1044 => AppError::AuthFailed(format!("没有访问该数据库的权限：{}", s.message)),
                1049 => AppError::Sql(format!("数据库不存在：{}", s.message)),
                1130 => AppError::AuthFailed("服务器不允许从本机地址连接（MySQL 账号按来源主机授权，请检查 user@host）".into()),
                1317 => AppError::Cancelled,
                2013 | 2006 => AppError::Ssh("与 MySQL 服务器的连接已断开".into()),
                _ => AppError::Sql(msg),
            }
        }
        E::Io(mysql_async::IoError::Io(io)) => io_to_app(&io),
        E::Io(other) => AppError::Ssh(format!("TLS 握手失败：{other}")),
        E::Driver(mysql_async::DriverError::ConnectionClosed) => AppError::Ssh("与 MySQL 服务器的连接已断开".into()),
        E::Driver(d) => AppError::Sql(format!("驱动错误：{d}")),
        E::Url(u) => AppError::Invalid(format!("连接参数无效：{u}")),
        E::Other(o) => AppError::Sql(o.to_string()),
    }
}

fn build_opts(spec: &DbSpec, host: &str, port: u16, ssl: Option<SslOpts>) -> Opts {
    let mut b = OptsBuilder::default()
        .ip_or_hostname(host)
        .tcp_port(port)
        .user(Some(spec.username.clone()).filter(|u| !u.is_empty()).or_else(|| Some("root".to_string())))
        .pass(spec.password.as_ref().map(|p| p.to_string()))
        .db_name(spec.database.clone())
        .prefer_socket(false)
        .tcp_keepalive(Some(std::time::Duration::from_secs(30)))
        // 老服务器（5.x）可能禁用 secure_auth；这里不强制
        .secure_auth(false)
        .client_found_rows(true);
    if let Some(s) = ssl {
        b = b.ssl_opts(Some(s));
    }
    b.into()
}

fn is_tls_failure(e: &AppError) -> bool {
    let m = e.to_string();
    m.contains("TLS") || m.contains("tls") || m.contains("SSL") || m.contains("ssl") || m.contains("2026")
}

impl MysqlDriver {
    pub async fn connect(spec: &DbSpec, host: &str, port: u16) -> AppResult<Self> {
        // 解析 TLS 策略：
        // disable：不用；require：必须、不校验证书；verify：必须、校验证书；prefer：先试 TLS，服务器不支持再回退明文
        let attempts: Vec<Option<SslOpts>> = match spec.tls.as_str() {
            "disable" => vec![None],
            "require" => vec![Some(SslOpts::default().with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true))],
            "verify" => vec![Some(SslOpts::default())],
            _ => vec![Some(SslOpts::default().with_danger_accept_invalid_certs(true).with_danger_skip_domain_validation(true)), None],
        };
        let mut last: Option<AppError> = None;
        for (i, ssl) in attempts.iter().enumerate() {
            let opts = build_opts(spec, host, port, ssl.clone());
            match Conn::new(opts.clone()).await.map_err(map_err) {
                Ok(mut conn) => {
                    let thread_id = conn.id();
                    let vc: Option<Option<String>> = conn.query_first("SELECT @@version_comment").await.map_err(map_err)?;
                    return Ok(Self { opts, conn: AsyncMutex::new(conn), thread_id, version_comment: vc.flatten().unwrap_or_default() });
                }
                Err(e) => {
                    // prefer 模式下 TLS 失败回退明文；其他错误（认证、网络）直接报
                    let more = i + 1 < attempts.len();
                    if more && is_tls_failure(&e) {
                        tracing::info!("MySQL TLS 不可用，回退明文连接：{e}");
                        last = Some(e);
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(last.unwrap_or_else(|| AppError::Ssh("无法连接 MySQL".into())))
    }

    pub fn dialect(&self) -> &dyn Dialect {
        &DIALECT
    }

    pub async fn ping(&self) -> AppResult<(String, String, Option<String>)> {
        let mut c = self.conn.lock().await;
        let (v, m, _) = c.server_version();
        let version: Option<String> = c.query_first("SELECT VERSION()").await.map_err(map_err)?;
        // DATABASE() 没选库时是 NULL：外层 Option 是「有没有行」，内层才是值
        let db: Option<Option<String>> = c.query_first("SELECT DATABASE()").await.map_err(map_err)?;
        let db = db.flatten();
        let product = if self.version_comment.to_ascii_lowercase().contains("mariadb") || version.as_deref().is_some_and(|s| s.to_ascii_lowercase().contains("mariadb")) {
            "MariaDB"
        } else {
            "MySQL"
        };
        Ok((product.to_string(), version.unwrap_or_else(|| format!("{v}.{m}")), db))
    }

    pub async fn schemas(&self) -> AppResult<Vec<SchemaInfo>> {
        let mut c = self.conn.lock().await;
        let names: Vec<String> = c.query("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA ORDER BY SCHEMA_NAME").await.map_err(map_err)?;
        Ok(names.into_iter().map(|name| SchemaInfo { is_system: SYSTEM_SCHEMAS.contains(&name.as_str()), name }).collect())
    }

    pub async fn tables(&self, schema: &str) -> AppResult<Vec<TableInfo>> {
        let mut c = self.conn.lock().await;
        let rows: Vec<Row> = c
            .exec(
                "SELECT TABLE_NAME, TABLE_TYPE, TABLE_ROWS, DATA_LENGTH + INDEX_LENGTH, ENGINE, TABLE_COMMENT \
                 FROM information_schema.TABLES WHERE TABLE_SCHEMA = ? ORDER BY TABLE_NAME",
                (schema,),
            )
            .await
            .map_err(map_err)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let kind: String = r.get::<String, _>(1).unwrap_or_default();
                TableInfo {
                    name: r.get(0).unwrap_or_default(),
                    kind: if kind.to_ascii_uppercase().contains("VIEW") { "view".into() } else { "table".into() },
                    rows: r.get::<Option<u64>, _>(2).flatten(),
                    size_bytes: r.get::<Option<u64>, _>(3).flatten(),
                    engine: r.get::<Option<String>, _>(4).flatten(),
                    comment: r.get::<Option<String>, _>(5).flatten().filter(|s| !s.is_empty()),
                }
            })
            .collect())
    }

    pub async fn columns(&self, schema: &str, table: &str) -> AppResult<Vec<ColumnInfo>> {
        let mut c = self.conn.lock().await;
        let rows: Vec<Row> = c
            .exec(
                "SELECT COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, COLUMN_KEY, EXTRA, COLUMN_COMMENT \
                 FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION",
                (schema, table),
            )
            .await
            .map_err(map_err)?;
        Ok(rows
            .into_iter()
            .map(|r| ColumnInfo {
                name: r.get(0).unwrap_or_default(),
                type_name: r.get::<Vec<u8>, _>(1).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default(),
                nullable: r.get::<String, _>(2).is_some_and(|s| s.eq_ignore_ascii_case("YES")),
                default: r.get::<Option<Vec<u8>>, _>(3).flatten().map(|b| String::from_utf8_lossy(&b).into_owned()),
                key: r.get::<Option<String>, _>(4).flatten().filter(|s| !s.is_empty()),
                extra: r.get::<Option<String>, _>(5).flatten().filter(|s| !s.is_empty()),
                comment: r.get::<Option<Vec<u8>>, _>(6).flatten().map(|b| String::from_utf8_lossy(&b).into_owned()).filter(|s| !s.is_empty()),
            })
            .collect())
    }

    pub async fn indexes(&self, schema: &str, table: &str) -> AppResult<Vec<IndexInfo>> {
        let mut c = self.conn.lock().await;
        let rows: Vec<Row> = c
            .exec(
                "SELECT INDEX_NAME, COLUMN_NAME, NON_UNIQUE, INDEX_TYPE FROM information_schema.STATISTICS \
                 WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY INDEX_NAME, SEQ_IN_INDEX",
                (schema, table),
            )
            .await
            .map_err(map_err)?;
        let mut out: Vec<IndexInfo> = Vec::new();
        for r in rows {
            let name: String = r.get(0).unwrap_or_default();
            let col: String = r.get(1).unwrap_or_default();
            let non_unique: i64 = r.get(2).unwrap_or(1);
            let kind: String = r.get(3).unwrap_or_default();
            match out.iter_mut().find(|i| i.name == name) {
                Some(i) => i.columns.push(col),
                None => out.push(IndexInfo { name, columns: vec![col], unique: non_unique == 0, kind }),
            }
        }
        Ok(out)
    }

    pub async fn ddl(&self, schema: &str, table: &str) -> AppResult<String> {
        let mut c = self.conn.lock().await;
        let sql = format!("SHOW CREATE TABLE {}", DIALECT.qualified(schema, table));
        let row: Option<Row> = c.query_first(sql).await.map_err(map_err)?;
        let row = row.ok_or_else(|| AppError::NotFound(format!("表 {schema}.{table} 不存在")))?;
        // 第二列是 Create Table / Create View
        Ok(row.as_ref(1).map(value_text).unwrap_or_default())
    }

    pub async fn execute(&self, sql: &str, schema: Option<&str>, limit: usize) -> AppResult<ResultSet> {
        let mut c = self.conn.lock().await;
        // 会话库与前端认为的当前库不一致时同步一下（USE 过别的库）
        if let Some(s) = schema {
            let cur: Option<Option<String>> = c.query_first("SELECT DATABASE()").await.map_err(map_err)?;
            if cur.flatten().as_deref() != Some(s) {
                c.query_drop(format!("USE {}", DIALECT.quote_ident(s))).await.map_err(map_err)?;
            }
        }
        let started = Instant::now();
        let mut result = c.query_iter(sql).await.map_err(map_err)?;
        // 只取第一个结果集的行；后续结果集（存储过程）丢弃，但统计 affected
        let columns_meta: Vec<MyColumn> = result.columns_ref().to_vec();
        let columns: Vec<Column> = columns_meta.iter().map(column_meta).collect();
        let mut rows: Vec<Vec<J>> = Vec::new();
        let mut truncated = false;
        if !columns.is_empty() {
            while let Some(row) = result.next().await.map_err(map_err)? {
                if rows.len() >= limit {
                    truncated = true;
                    // 把剩下的读完（文本协议不能中途断开，否则连接状态错乱）
                    while result.next().await.map_err(map_err)?.is_some() {}
                    break;
                }
                rows.push(row_json(row, &columns_meta));
            }
        }
        let affected = if columns.is_empty() { Some(result.affected_rows()) } else { None };
        // 多结果集：把剩余的都消费掉
        while !result.is_empty() {
            while result.next().await.map_err(map_err)?.is_some() {}
        }
        drop(result);
        Ok(ResultSet {
            statement: sql.to_string(),
            columns,
            rows,
            truncated,
            affected,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error: None,
        })
    }

    pub async fn cancel(&self) -> AppResult<bool> {
        // 另开一条连接发 KILL QUERY；主连接正被查询占着
        let mut k = Conn::new(self.opts.clone()).await.map_err(map_err)?;
        let r = k.query_drop(format!("KILL QUERY {}", self.thread_id)).await;
        let _ = k.disconnect().await;
        match r {
            Ok(()) => Ok(true),
            Err(e) => Err(map_err(e)),
        }
    }

    pub async fn close(self) {
        let conn = self.conn.into_inner();
        let _ = conn.disconnect().await;
    }
}

fn is_binary_charset(c: &MyColumn) -> bool {
    c.character_set() == 63
}

fn type_name(c: &MyColumn) -> String {
    use ColumnType::*;
    let flags = c.flags();
    let unsigned = flags.contains(ColumnFlags::UNSIGNED_FLAG);
    // ENUM / SET 在协议里是 STRING 类型 + 标志位
    if flags.contains(ColumnFlags::ENUM_FLAG) {
        return "enum".into();
    }
    if flags.contains(ColumnFlags::SET_FLAG) {
        return "set".into();
    }
    let base = match c.column_type() {
        MYSQL_TYPE_TINY => "tinyint",
        MYSQL_TYPE_SHORT => "smallint",
        MYSQL_TYPE_INT24 => "mediumint",
        MYSQL_TYPE_LONG => "int",
        MYSQL_TYPE_LONGLONG => "bigint",
        MYSQL_TYPE_FLOAT => "float",
        MYSQL_TYPE_DOUBLE => "double",
        MYSQL_TYPE_DECIMAL | MYSQL_TYPE_NEWDECIMAL => "decimal",
        MYSQL_TYPE_YEAR => "year",
        MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE => "date",
        MYSQL_TYPE_TIME | MYSQL_TYPE_TIME2 => "time",
        MYSQL_TYPE_DATETIME | MYSQL_TYPE_DATETIME2 => "datetime",
        MYSQL_TYPE_TIMESTAMP | MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        MYSQL_TYPE_BIT => "bit",
        MYSQL_TYPE_JSON => "json",
        MYSQL_TYPE_ENUM => "enum",
        MYSQL_TYPE_SET => "set",
        MYSQL_TYPE_GEOMETRY => "geometry",
        MYSQL_TYPE_VECTOR => "vector",
        MYSQL_TYPE_NULL => "null",
        MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB => {
            if is_binary_charset(c) { "blob" } else { "text" }
        }
        MYSQL_TYPE_VARCHAR | MYSQL_TYPE_VAR_STRING => {
            if is_binary_charset(c) { "varbinary" } else { "varchar" }
        }
        MYSQL_TYPE_STRING => {
            if is_binary_charset(c) { "binary" } else { "char" }
        }
        _ => "unknown",
    };
    if unsigned && matches!(base, "tinyint" | "smallint" | "mediumint" | "int" | "bigint") {
        format!("{base} unsigned")
    } else {
        base.to_string()
    }
}

fn column_meta(c: &MyColumn) -> Column {
    let t = type_name(c);
    Column { numeric: DIALECT.is_numeric_type(&t), name: c.name_str().into_owned(), type_name: t }
}

/// 把一个值按列类型转成 JSON（文本协议下数字也是字节串）
fn value_json(v: &Value, c: &MyColumn) -> J {
    use ColumnType::*;
    match v {
        Value::NULL => J::Null,
        Value::Int(i) => J::from(*i),
        Value::UInt(u) => J::from(*u),
        Value::Float(f) => serde_json::Number::from_f64(f64::from(*f)).map_or(J::Null, J::Number),
        Value::Double(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Number),
        Value::Date(y, mo, d, h, mi, s, us) => {
            if matches!(c.column_type(), MYSQL_TYPE_DATE | MYSQL_TYPE_NEWDATE) {
                J::String(format!("{y:04}-{mo:02}-{d:02}"))
            } else if *us > 0 {
                J::String(format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}.{us:06}"))
            } else {
                J::String(format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}:{s:02}"))
            }
        }
        Value::Time(neg, d, h, mi, s, us) => {
            let hours = u32::from(*h) + d * 24;
            let base = format!("{}{hours:02}:{mi:02}:{s:02}", if *neg { "-" } else { "" });
            J::String(if *us > 0 { format!("{base}.{us:06}") } else { base })
        }
        Value::Bytes(b) => match c.column_type() {
            MYSQL_TYPE_TINY | MYSQL_TYPE_SHORT | MYSQL_TYPE_INT24 | MYSQL_TYPE_LONG | MYSQL_TYPE_LONGLONG | MYSQL_TYPE_YEAR => {
                let s = String::from_utf8_lossy(b);
                s.parse::<i64>().map(J::from).or_else(|_| s.parse::<u64>().map(J::from)).unwrap_or_else(|_| J::String(s.into_owned()))
            }
            MYSQL_TYPE_FLOAT | MYSQL_TYPE_DOUBLE => {
                let s = String::from_utf8_lossy(b);
                s.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map_or_else(|| J::String(s.into_owned()), J::Number)
            }
            // DECIMAL 保持字符串，避免浮点精度丢失
            MYSQL_TYPE_BIT | MYSQL_TYPE_GEOMETRY | MYSQL_TYPE_VECTOR => bytes_cell(b, true),
            MYSQL_TYPE_TINY_BLOB | MYSQL_TYPE_MEDIUM_BLOB | MYSQL_TYPE_LONG_BLOB | MYSQL_TYPE_BLOB | MYSQL_TYPE_VAR_STRING | MYSQL_TYPE_STRING
                if is_binary_charset(c) =>
            {
                bytes_cell(b, false)
            }
            _ => J::String(String::from_utf8_lossy(b).into_owned()),
        },
    }
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        Value::NULL => String::new(),
        other => format!("{other:?}"),
    }
}

fn row_json(row: Row, cols: &[MyColumn]) -> Vec<J> {
    row.unwrap().iter().zip(cols.iter()).map(|(v, c)| value_json(v, c)).collect()
}
