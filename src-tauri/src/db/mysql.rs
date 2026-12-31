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

use super::{BacktickDialect, Column, ColumnInfo, DbSpec, Dialect, IndexInfo, NoBackslashDialect, ResultSet, SchemaInfo, TableInfo, bytes_cell};
use crate::error::{AppError, AppResult, io_to_app};

const NUMERIC_TYPES: &[&str] = &["tinyint", "smallint", "mediumint", "int", "bigint", "float", "double", "decimal", "numeric", "real", "bit", "year"];

static DIALECT: BacktickDialect = BacktickDialect { numeric_prefixes: NUMERIC_TYPES };
/// 会话开着 NO_BACKSLASH_ESCAPES 时用的（见 [`NoBackslashDialect`]）
static DIALECT_NBE: NoBackslashDialect = NoBackslashDialect { numeric_prefixes: NUMERIC_TYPES };

/// 没选库的查询页里，连接却在某个库里时的拒绝
fn unselected_refusal(db: &str) -> AppError {
    AppError::Sql(format!(
        "这个查询页没有选库，而这条连接现在在库「{db}」里（别的页面用过它）。这条语句没有执行——不带库名的表会落在「{db}」里，那不一定是你要的。在上面选好库再执行；就是要在「{db}」里执行的话，选它"
    ))
}

/// sql_mode 里有没有 NO_BACKSLASH_ESCAPES
fn has_nbe(mode: Option<&str>) -> bool {
    mode.is_some_and(|m| m.split(',').any(|x| x.trim().eq_ignore_ascii_case("NO_BACKSLASH_ESCAPES")))
}

/// 语句在哪个库里执行
#[derive(Clone, Copy)]
enum In<'a> {
    /// 连接现在在哪就在哪
    Wherever,
    /// 先切到这个库
    Db(&'a str),
    /// 连接不在任何库里才执行
    NoDb,
}

const SYSTEM_SCHEMAS: &[&str] = &["information_schema", "performance_schema", "mysql", "sys"];

pub struct MysqlDriver {
    opts: Opts,
    conn: AsyncMutex<Conn>,
    thread_id: u32,
    /// 服务端版本（用来判断 MariaDB 和老版本语法）
    version_comment: String,
    /// `SELECT VERSION()` 的原文：连上时顺便问一次，保活 / 看服务器信息时不用再问一遍
    version: String,
    /// 这条连接上是不是有一个还没结束的事务（BEGIN / START TRANSACTION 之后还没 COMMIT / ROLLBACK）。
    /// 照经过 [`Self::execute`] 的语句记的（MySQL 没有不留痕迹的问法），拿不准时记成「有」
    in_tx: std::sync::atomic::AtomicBool,
    /// 关掉了自动提交（`SET autocommit = 0`）：每条语句都在事务里，一直算「有」
    autocommit_off: std::sync::atomic::AtomicBool,
    /// 会话现在是不是开着 NO_BACKSLASH_ESCAPES（引号里的反斜杠不是转义）。连上时问一次，
    /// 之后照服务器每条语句应答里带的状态记（SERVER_STATUS_NO_BACKSLASH_ESCAPES），所以用户中途改 sql_mode 也跟得上
    no_backslash: std::sync::atomic::AtomicBool,
}

/// 和事务有关的语句
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxWord {
    Begin,
    End,
    AutocommitOff,
    AutocommitOn,
    Other,
}

static EXEC_COMMENT_OPEN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| regex::Regex::new(r"/\*M?!\d*").expect("regex"));
static AUTOCOMMIT: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)\bautocommit\s*:?=\s*(0|off|false|1|on|true)\b").expect("regex"));

fn tx_word(sql: &str) -> TxWord {
    // 会被执行的注释（/*!40101 SET autocommit=0 */）里面的也是语句：把记号去掉再看
    let text = if sql.contains("/*!") || sql.contains("/*M!") { EXEC_COMMENT_OPEN.replace_all(sql, " ").replace("*/", " ") } else { sql.to_string() };
    let words = super::leading_words(&text, 5);
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w.as_slice() {
        // BEGIN 后面还有别的词的是复合语句（BEGIN NOT ATOMIC …），不是开事务
        ["BEGIN"] | ["BEGIN", "WORK"] | ["START", "TRANSACTION", ..] | ["XA", "START" | "BEGIN", ..] => TxWord::Begin,
        // ROLLBACK TO [SAVEPOINT] x 只是退回保存点
        ["ROLLBACK", "TO", ..] | ["ROLLBACK", "WORK", "TO", ..] => TxWord::Other,
        ["COMMIT" | "ROLLBACK", rest @ ..] => {
            // … AND CHAIN：这个结束了马上又开一个（AND NO CHAIN 不是）
            if rest.windows(2).any(|p| p == ["AND", "CHAIN"]) { TxWord::Other } else { TxWord::End }
        }
        ["XA", "COMMIT" | "ROLLBACK", ..] => TxWord::End,
        ["SET", ..] => match AUTOCOMMIT.captures(&text).map(|c| c[1].to_ascii_lowercase()) {
            Some(v) if matches!(v.as_str(), "0" | "off" | "false") => TxWord::AutocommitOff,
            Some(_) => TxWord::AutocommitOn,
            None => TxWord::Other,
        },
        _ => TxWord::Other,
    }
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
                // 服务器先发一个错误包、再断开连接的几种情况：闲太久（4031，8.0.24 起）、服务器正在关机（1053）、
                // 连接被管理员杀掉（1152 / 1184 / 3169，MariaDB 是 1927）。都归到「连接断了」，界面上据此给「重新连接」
                4031 | 1053 | 1152 | 1184 | 1927 | 3169 => AppError::Ssh(format!("与 MySQL 服务器的连接已断开（{msg}）")),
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

/// 带着 TLS 去连时，这个错误是不是「加密这一步没走通」（而不是地址不通、密码不对这类和加密无关的事）。
///
/// 不能只看报错里有没有 TLS 字样：握手是在一条普通的网络连接上做的，服务器（或中间的代理）回的不是 TLS 数据、
/// 或者一收到加密请求就把连接掐掉时，驱动报出来的是一条普通的读写错误
/// （`received corrupt message of type UnknownProtocolVersion` 就是这么来的），里面没有那些字样。
fn tls_stage_failure(e: &mysql_async::Error) -> bool {
    use mysql_async::Error as E;
    use std::io::ErrorKind as K;
    match e {
        // 服务器明说了不支持
        E::Driver(mysql_async::DriverError::NoClientSslFlagFromServer) => true,
        E::Io(mysql_async::IoError::Io(io)) => matches!(
            io.kind(),
            // InvalidData：回来的不是 TLS 数据；其余几种：握手到一半连接被对方断开
            K::InvalidData | K::UnexpectedEof | K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe
        ),
        // 驱动自己归到 TLS 名下的（证书不对、协议版本谈不拢……）
        E::Io(_) => true,
        _ => false,
    }
}

/// 加密没走通、又不能退回明文（「必须使用」「校验证书」）时给用户看的说明
fn tls_stage_message(e: &mysql_async::Error, mode: &str) -> AppError {
    use mysql_async::Error as E;
    let advice = "如果这台服务器（或中间的代理）确实不支持加密，把连接设置里的 TLS 改成「优先使用」或「不使用」";
    let what = match e {
        E::Driver(mysql_async::DriverError::NoClientSslFlagFromServer) => "服务器不支持加密连接（它没有打开 TLS）".to_string(),
        E::Io(mysql_async::IoError::Io(io)) if io.kind() == std::io::ErrorKind::InvalidData => {
            format!("加密握手失败：服务器回的不是 TLS 数据（常见于中间有数据库代理、或服务器的加密功能不完整）。原始信息：{io}")
        }
        E::Io(mysql_async::IoError::Io(_)) => "加密握手失败：握手到一半连接被对方断开".to_string(),
        other => format!("TLS 握手失败：{other}"),
    };
    let hint = if mode == "verify" { "。如果是证书校验不过，改成「必须使用」可以只加密、不校验证书；" } else { "。" };
    AppError::Ssh(format!("{what}{hint}{advice}"))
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
            match Conn::new(opts.clone()).await {
                Ok(mut conn) => {
                    let thread_id = conn.id();
                    // 连上之后要问的几样合成一次往返（远程服务器上每多一条语句就多等一个来回）。
                    // 问不出来（不认 @@sql_mode 之类的兼容服务器）就退回只问 @@version_comment，不耽误连接
                    let row: Option<(Option<String>, Option<String>, Option<String>)> =
                        conn.query_first("SELECT @@version_comment, VERSION(), @@sql_mode").await.unwrap_or(None);
                    let (comment, version, mode) = match row {
                        Some((c, v, m)) => (c, v, m),
                        None => {
                            let vc: Option<Option<String>> = conn.query_first("SELECT @@version_comment").await.map_err(map_err)?;
                            (vc.flatten(), None, None)
                        }
                    };
                    return Ok(Self {
                        opts,
                        conn: AsyncMutex::new(conn),
                        thread_id,
                        version_comment: comment.unwrap_or_default(),
                        version: version.unwrap_or_default(),
                        in_tx: Default::default(),
                        autocommit_off: Default::default(),
                        no_backslash: has_nbe(mode.as_deref()).into(),
                    });
                }
                Err(raw) => {
                    // 「优先使用」：加密这一步没走通就退回不加密再连一次；和加密无关的错误（地址不通、密码不对）直接报。
                    // 退回之后要是还连不上，报的是不加密那一次的原因——那才是真正的原因
                    let stage = ssl.is_some() && tls_stage_failure(&raw);
                    let more = i + 1 < attempts.len();
                    let e = if stage && !more { tls_stage_message(&raw, spec.tls.as_str()) } else { map_err(raw) };
                    if more && (stage || is_tls_failure(&e)) {
                        tracing::info!("MySQL 加密连接没走通，退回不加密再连：{e}");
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
        if self.no_backslash() { &DIALECT_NBE } else { &DIALECT }
    }

    /// 会话现在是不是开着 NO_BACKSLASH_ESCAPES
    pub fn no_backslash(&self) -> bool {
        self.no_backslash.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 服务器在每条语句的应答里都带着「反斜杠现在是不是转义」：照它记
    fn note_mode(&self, c: &Conn) {
        if let Some(ok) = c.last_ok_packet() {
            let nbe = ok.status_flags().contains(mysql_async::consts::StatusFlags::SERVER_STATUS_NO_BACKSLASH_ESCAPES);
            self.no_backslash.store(nbe, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// （连接现在在哪个库里, 会话是不是开着 NO_BACKSLASH_ESCAPES）
    pub async fn session_state(&self) -> AppResult<(Option<String>, bool)> {
        let mut c = self.conn.lock().await;
        let row: Option<(Option<String>, Option<String>)> = c.query_first("SELECT DATABASE(), @@sql_mode").await.map_err(map_err)?;
        let (db, mode) = row.unwrap_or((None, None));
        let nbe = has_nbe(mode.as_deref());
        self.no_backslash.store(nbe, std::sync::atomic::Ordering::Relaxed);
        Ok((db, nbe))
    }

    pub async fn ping(&self) -> AppResult<(String, String, Option<String>)> {
        let mut c = self.conn.lock().await;
        let (v, m, _) = c.server_version();
        // DATABASE() 没选库时是 NULL：外层 Option 是「有没有行」，内层才是值。
        // 版本号连上时已经问过（`SELECT VERSION()`），这里只问当前库：一次往返（保活也是它）
        let db: Option<Option<String>> = c.query_first("SELECT DATABASE()").await.map_err(map_err)?;
        let db = db.flatten();
        let product = if self.version_comment.to_ascii_lowercase().contains("mariadb") || self.version.to_ascii_lowercase().contains("mariadb") {
            "MariaDB"
        } else {
            "MySQL"
        };
        let version = if self.version.is_empty() { format!("{v}.{m}") } else { self.version.clone() };
        Ok((product.to_string(), version, db))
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

    /// 这条连接上是不是有一个还没结束的事务（照执行过的语句记的，拿不准时说「有」）
    pub fn in_tx(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.in_tx.load(Relaxed) || self.autocommit_off.load(Relaxed)
    }

    pub async fn execute(&self, sql: &str, schema: Option<&str>, limit: usize) -> AppResult<ResultSet> {
        self.run(sql, schema.map_or(In::Wherever, In::Db), limit).await
    }

    /// 在「没有选库」的查询页里执行：连接这时候不在任何库里才执行，不然拒绝并说清它在哪。
    /// 「看一眼在哪」和执行是拿着同一把连接锁做的，中间不会被别的页面切走
    pub async fn execute_unselected(&self, sql: &str, limit: usize) -> AppResult<ResultSet> {
        self.run(sql, In::NoDb, limit).await
    }

    async fn run(&self, sql: &str, db: In<'_>, limit: usize) -> AppResult<ResultSet> {
        use std::sync::atomic::Ordering::Relaxed;
        let word = tx_word(sql);
        // 要开事务的先记上（这次执行被中途丢下的话，宁可记成「有」）
        if word == TxWord::Begin {
            self.in_tx.store(true, Relaxed);
        }
        let r = self.execute_one(sql, db, limit).await;
        // 做成了才算数：没做成的 COMMIT / SET autocommit 什么都没改
        if r.is_ok() {
            match word {
                TxWord::End => self.in_tx.store(false, Relaxed),
                TxWord::AutocommitOff => self.autocommit_off.store(true, Relaxed),
                TxWord::AutocommitOn => {
                    // 打开自动提交的那一刻，开着的事务也被提交了
                    self.autocommit_off.store(false, Relaxed);
                    self.in_tx.store(false, Relaxed);
                }
                TxWord::Begin | TxWord::Other => {}
            }
        }
        r
    }

    async fn execute_one(&self, sql: &str, db: In<'_>, limit: usize) -> AppResult<ResultSet> {
        let mut c = self.conn.lock().await;
        if !matches!(db, In::Wherever) {
            let cur: Option<Option<String>> = c.query_first("SELECT DATABASE()").await.map_err(map_err)?;
            let cur = cur.flatten();
            match db {
                // 会话库与前端认为的当前库不一致时同步一下（USE 过别的库）
                In::Db(s) if cur.as_deref() != Some(s) => c.query_drop(format!("USE {}", DIALECT.quote_ident(s))).await.map_err(map_err)?,
                In::NoDb if cur.is_some() => return Err(unselected_refusal(cur.as_deref().unwrap_or_default())),
                _ => {}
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
        self.note_mode(&c);
        Ok(ResultSet {
            lost: false,
            statement: sql.to_string(),
            columns,
            rows,
            truncated,
            affected,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error: None,
        })
    }

    /// 一条查询的全部结果，每个值按文本（NULL 是 None）。SHOW CREATE … 这类小结果用
    pub async fn rows_text(&self, sql: &str) -> AppResult<Vec<Vec<Option<String>>>> {
        let mut c = self.conn.lock().await;
        let rows: Vec<Row> = c.query(sql).await.map_err(map_err)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                r.unwrap()
                    .iter()
                    .map(|v| match v {
                        Value::NULL => None,
                        Value::Bytes(b) => Some(String::from_utf8_lossy(b).into_owned()),
                        Value::Int(i) => Some(i.to_string()),
                        Value::UInt(u) => Some(u.to_string()),
                        Value::Float(x) => Some(x.to_string()),
                        Value::Double(x) => Some(x.to_string()),
                        other => Some(value_text(other)),
                    })
                    .collect()
            })
            .collect())
    }

    /// 把一条查询的全部行读出来，一批一批交给 `on_rows`（不整个放进内存；转储大表用）。
    /// `on_rows` 返回错误（比如取消）时：请服务器中断这条查询，把已经在路上的读掉，再返回那个错误
    pub async fn stream(&self, sql: &str, schema: Option<&str>, batch: usize, on_rows: super::RowSink<'_>) -> AppResult<u64> {
        let mut c = self.conn.lock().await;
        if let Some(s) = schema {
            let cur: Option<Option<String>> = c.query_first("SELECT DATABASE()").await.map_err(map_err)?;
            if cur.flatten().as_deref() != Some(s) {
                c.query_drop(format!("USE {}", DIALECT.quote_ident(s))).await.map_err(map_err)?;
            }
        }
        let mut result = c.query_iter(sql).await.map_err(map_err)?;
        let meta: Vec<MyColumn> = result.columns_ref().to_vec();
        let columns: Vec<Column> = meta.iter().map(column_meta).collect();
        let mut buf: Vec<Vec<J>> = Vec::with_capacity(batch);
        let mut total = 0u64;
        let mut stop: Option<AppError> = None;
        loop {
            match result.next().await {
                Ok(Some(row)) => {
                    buf.push(row_json(row, &meta));
                    total += 1;
                    if buf.len() >= batch
                        && let Err(e) = on_rows(&columns, std::mem::take(&mut buf))
                    {
                        stop = Some(e);
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => return Err(map_err(e)),
            }
        }
        if let Some(e) = stop {
            // 文本协议不能半路丢下：先让服务器停，再把剩下的读掉
            let _ = self.cancel().await;
            while let Ok(Some(_)) = result.next().await {}
            return Err(e);
        }
        while !result.is_empty() {
            while result.next().await.map_err(map_err)?.is_some() {}
        }
        drop(result);
        self.note_mode(&c);
        if !buf.is_empty() {
            on_rows(&columns, buf)?;
        }
        Ok(total)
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
                // 界面存不准的大整数（BIGINT 里的雪花 ID…）给字符串，见 int_json
                super::int_json(&String::from_utf8_lossy(b))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_which_statements_open_and_close_a_transaction() {
        use TxWord::{AutocommitOff, AutocommitOn, Begin, End, Other};
        for (sql, want) in [
            ("BEGIN", Begin),
            ("begin work", Begin),
            ("START TRANSACTION WITH CONSISTENT SNAPSHOT", Begin),
            ("START TRANSACTION /*!40100 WITH CONSISTENT SNAPSHOT */", Begin),
            ("# 先开事务\n-- 再说\n/* x */ start transaction read only", Begin),
            ("XA START 'x'", Begin),
            ("COMMIT", End),
            ("commit work", End),
            ("ROLLBACK", End),
            ("ROLLBACK AND NO CHAIN", End),
            ("XA COMMIT 'x'", End),
            // 做完之后还在事务里
            ("ROLLBACK TO SAVEPOINT a", Other),
            ("ROLLBACK WORK TO a", Other),
            ("COMMIT AND CHAIN", Other),
            ("XA END 'x'", Other),
            // 自动提交
            ("SET autocommit = 0", AutocommitOff),
            ("set AUTOCOMMIT=OFF", AutocommitOff),
            ("SET @@session.autocommit := 0", AutocommitOff),
            ("SET SESSION autocommit = false, sql_mode = ''", AutocommitOff),
            ("/*!40101 SET autocommit=0 */", AutocommitOff),
            ("SET autocommit = 1", AutocommitOn),
            ("SET @@autocommit = ON", AutocommitOn),
            // 不是
            ("SET sql_mode = ''", Other),
            ("SELECT 'BEGIN'", Other),
            ("SELECT @@autocommit", Other),
            ("BEGIN NOT ATOMIC SELECT 1; END", Other),
            ("INSERT INTO t VALUES ('SET autocommit = 0')", Other),
            ("", Other),
        ] {
            assert_eq!(tx_word(sql), want, "{sql}");
        }
    }
    use crate::model::ConnectionKind;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// 服务器收到加密请求之后怎么办
    #[derive(Clone, Copy)]
    enum OnSsl {
        /// 回一段不是 TLS 的东西（用户遇到的 `UnknownProtocolVersion` 就是这样来的）
        Garbage,
        /// 直接把连接断掉
        Hangup,
    }

    fn packet(seq: u8, payload: &[u8]) -> Vec<u8> {
        let n = payload.len();
        let mut out = vec![n as u8, (n >> 8) as u8, (n >> 16) as u8, seq];
        out.extend_from_slice(payload);
        out
    }

    /// 一台只会打招呼的假 MySQL：声称支持（或不支持）加密；真要加密时按 `on_ssl` 搞砸；
    /// 不加密来登录的一律回「密码不对」。返回端口和两个计数：加密请求来了几次、不加密的登录来了几次。
    async fn fake_server(advertise_ssl: bool, on_ssl: OnSsl) -> (u16, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (ssl_seen, plain_seen) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (s, p) = (ssl_seen.clone(), plain_seen.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let (s, p) = (s.clone(), p.clone());
                tokio::spawn(async move {
                    // 握手包（协议 10）
                    let mut caps: u32 = 0x0001 | 0x0008 | 0x0200 | 0x8000 | 0x0008_0000;
                    if advertise_ssl {
                        caps |= 0x0800;
                    }
                    let mut hs = vec![10u8];
                    hs.extend_from_slice(b"8.0.36\0");
                    hs.extend_from_slice(&7u32.to_le_bytes());
                    hs.extend_from_slice(b"abcdefgh\0");
                    hs.extend_from_slice(&(caps as u16).to_le_bytes());
                    hs.push(45);
                    hs.extend_from_slice(&2u16.to_le_bytes());
                    hs.extend_from_slice(&((caps >> 16) as u16).to_le_bytes());
                    hs.push(21);
                    hs.extend_from_slice(&[0u8; 10]);
                    hs.extend_from_slice(b"ijklmnopqrst\0");
                    hs.extend_from_slice(b"mysql_native_password\0");
                    if sock.write_all(&packet(0, &hs)).await.is_err() {
                        return;
                    }
                    let mut head = [0u8; 4];
                    if sock.read_exact(&mut head).await.is_err() {
                        return;
                    }
                    let len = head[0] as usize | (head[1] as usize) << 8 | (head[2] as usize) << 16;
                    let mut body = vec![0u8; len];
                    if sock.read_exact(&mut body).await.is_err() {
                        return;
                    }
                    if len == 32 {
                        // 加密请求（固定 32 字节）
                        s.fetch_add(1, Ordering::SeqCst);
                        match on_ssl {
                            // 长得像 TLS 记录、版本号却不对
                            OnSsl::Garbage => {
                                let _ = sock.write_all(&[0x16, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00]).await;
                                let _ = sock.flush().await;
                                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                            }
                            OnSsl::Hangup => {}
                        }
                        return;
                    }
                    // 不加密的登录：回 1045
                    p.fetch_add(1, Ordering::SeqCst);
                    let mut err = vec![0xffu8];
                    err.extend_from_slice(&1045u16.to_le_bytes());
                    err.extend_from_slice(b"#28000Access denied for user");
                    let _ = sock.write_all(&packet(2, &err)).await;
                    let _ = sock.flush().await;
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                });
            }
        });
        (port, ssl_seen, plain_seen)
    }

    fn spec(port: u16, tls: &str) -> DbSpec {
        DbSpec {
            kind: ConnectionKind::Mysql,
            host: "127.0.0.1".into(),
            port,
            username: "root".into(),
            password: Some(zeroize::Zeroizing::new("x".to_string())),
            database: None,
            tls: tls.into(),
        }
    }

    async fn try_connect(port: u16, tls: &str) -> AppError {
        match tokio::time::timeout(std::time::Duration::from_secs(20), MysqlDriver::connect(&spec(port, tls), "127.0.0.1", port)).await {
            Ok(Ok(_)) => panic!("假服务器不该连得上"),
            Ok(Err(e)) => e,
            Err(_) => panic!("连接一直没有返回"),
        }
    }

    #[tokio::test]
    async fn prefer_falls_back_when_the_server_answers_tls_with_garbage() {
        let (port, ssl, plain) = fake_server(true, OnSsl::Garbage).await;
        let e = try_connect(port, "prefer").await;
        // 退回不加密之后，假服务器回的是「密码不对」：看到它就说明真的退回去重连了
        assert!(matches!(e, AppError::AuthFailed(_)), "应该退回不加密再连，实际报的是：{e}");
        assert_eq!((ssl.load(Ordering::SeqCst), plain.load(Ordering::SeqCst)), (1, 1));
    }

    #[tokio::test]
    async fn prefer_falls_back_when_the_server_hangs_up_on_tls() {
        let (port, ssl, plain) = fake_server(true, OnSsl::Hangup).await;
        let e = try_connect(port, "prefer").await;
        assert!(matches!(e, AppError::AuthFailed(_)), "应该退回不加密再连，实际报的是：{e}");
        assert_eq!((ssl.load(Ordering::SeqCst), plain.load(Ordering::SeqCst)), (1, 1));
    }

    #[tokio::test]
    async fn prefer_falls_back_when_the_server_has_no_tls() {
        let (port, ssl, plain) = fake_server(false, OnSsl::Hangup).await;
        let e = try_connect(port, "prefer").await;
        assert!(matches!(e, AppError::AuthFailed(_)), "应该退回不加密再连，实际报的是：{e}");
        assert_eq!((ssl.load(Ordering::SeqCst), plain.load(Ordering::SeqCst)), (0, 1));
    }

    #[tokio::test]
    async fn require_and_verify_never_fall_back_and_say_why() {
        for mode in ["require", "verify"] {
            let (port, ssl, plain) = fake_server(true, OnSsl::Garbage).await;
            let msg = try_connect(port, mode).await.to_string();
            assert!(msg.contains("服务器回的不是 TLS 数据"), "{mode}：{msg}");
            assert!(msg.contains("优先使用"), "{mode}：要告诉用户怎么办：{msg}");
            assert!(!msg.starts_with("网络错误"), "{mode}：{msg}");
            assert_eq!((ssl.load(Ordering::SeqCst), plain.load(Ordering::SeqCst)), (1, 0), "{mode}：不许退回不加密");
        }
        let (port, _, plain) = fake_server(false, OnSsl::Hangup).await;
        let msg = try_connect(port, "require").await.to_string();
        assert!(msg.contains("服务器不支持加密连接"), "{msg}");
        assert_eq!(plain.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn disable_never_asks_for_tls() {
        let (port, ssl, plain) = fake_server(true, OnSsl::Garbage).await;
        let e = try_connect(port, "disable").await;
        assert!(matches!(e, AppError::AuthFailed(_)), "{e}");
        assert_eq!((ssl.load(Ordering::SeqCst), plain.load(Ordering::SeqCst)), (0, 1));
    }

    #[tokio::test]
    async fn errors_unrelated_to_tls_are_not_retried() {
        // 端口上没人听：和加密无关，不该当成「加密没走通」
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let msg = try_connect(port, "prefer").await.to_string();
        assert!(msg.contains("连接被拒绝"), "{msg}");
    }
}
