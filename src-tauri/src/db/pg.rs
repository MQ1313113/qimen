//! PostgreSQL / 人大金仓 Kingbase 驱动（`tokio-postgres`，纯 Rust，rustls）。
//!
//! 用户 SQL 走简单查询协议（文本格式，所有值是字符串），再 `prepare` 一次拿列类型，按类型转 JSON；
//! 元数据走扩展协议带参数。一个 Qimen 连接绑定一个数据库，「库列表」展示的是该库下的 schema。
//! 取消：`CancelToken::cancel_query`（另开一条连接发取消请求）。

use std::sync::Arc;
use std::time::Instant;

use futures_util::StreamExt;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde_json::Value as J;
use tokio_postgres::config::SslMode;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{Kind, Type};
use tokio_postgres::{CancelToken, Client, Config, NoTls, SimpleQueryMessage};
use tokio_postgres_rustls::MakeRustlsConnect;

use super::{Column, ColumnInfo, DbSpec, Dialect, IndexInfo, ResultSet, SchemaInfo, TableInfo};
use crate::error::{AppError, AppResult, io_to_app};

const SYSTEM_SCHEMAS: &[&str] = &["pg_catalog", "information_schema", "pg_toast", "sys", "sysaudit", "sys_catalog"];

/// 双引号方言：PostgreSQL / Kingbase
pub struct PgDialect;

impl Dialect for PgDialect {
    fn quote_ident(&self, s: &str) -> String {
        format!("\"{}\"", s.replace('"', "\"\""))
    }
    fn quote_str(&self, s: &str) -> String {
        // standard_conforming_strings 默认开启：只需把单引号写两遍
        format!("'{}'", s.replace('\'', "''"))
    }
    fn quote_str_into(&self, s: &str, out: &mut String) {
        crate::db::push_str_literal(out, s, "", false);
    }
    fn is_numeric_type(&self, type_name: &str) -> bool {
        let t = type_name.trim().to_ascii_lowercase();
        let t = t.trim_end_matches("[]");
        matches!(
            t,
            "int2" | "int4" | "int8" | "smallint" | "integer" | "int" | "bigint" | "numeric" | "decimal" | "real" | "float4" | "float8"
                | "double precision" | "money" | "oid" | "smallserial" | "serial" | "bigserial"
        ) || t.starts_with("numeric(")
            || t.starts_with("decimal(")
    }
    fn hex_literal(&self, hex: &str) -> String {
        format!("'\\x{hex}'::bytea")
    }
}

static DIALECT: PgDialect = PgDialect;

/// 不校验证书的验证器（tls=prefer / require）：与 libpq 的 sslmode=require 语义一致，只加密不认证
#[derive(Debug)]
struct NoVerify(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, _m: &[u8], _c: &CertificateDer<'_>, _d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(&self, _m: &[u8], _c: &CertificateDer<'_>, _d: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn tls_config(verify: bool) -> AppResult<ClientConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| AppError::Internal(format!("TLS 初始化失败：{e}")))?;
    let cfg = if verify {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        builder.with_root_certificates(roots).with_no_client_auth()
    } else {
        builder.dangerous().with_custom_certificate_verifier(Arc::new(NoVerify(provider))).with_no_client_auth()
    };
    Ok(cfg)
}

pub fn map_err(e: tokio_postgres::Error) -> AppError {
    if let Some(db) = e.as_db_error() {
        let code = db.code();
        let msg = db.message().to_string();
        // FATAL / PANIC：服务器说完这一句就把这条连接断了（服务器关机、被管理员终止、空闲超时…）。
        // 老版本没有不随语言变的那个字段时退回看文字；08 开头的是「连接异常」那一类
        let fatal = match db.parsed_severity() {
            Some(sev) => matches!(sev, tokio_postgres::error::Severity::Fatal | tokio_postgres::error::Severity::Panic),
            None => matches!(db.severity(), "FATAL" | "PANIC"),
        };
        return match *code {
            SqlState::INVALID_PASSWORD | SqlState::INVALID_AUTHORIZATION_SPECIFICATION => AppError::AuthFailed(format!("用户名或密码错误：{msg}")),
            SqlState::INVALID_CATALOG_NAME => AppError::Sql(format!("数据库不存在：{msg}")),
            SqlState::QUERY_CANCELED => AppError::Cancelled,
            SqlState::INSUFFICIENT_PRIVILEGE => AppError::Sql(format!("权限不足：{msg}")),
            // 归到「连接断了」这一类：界面上据此给「重新连接」
            _ if fatal || code.code().starts_with("08") => AppError::Ssh(format!("服务器断开了这条连接：[{}] {msg}", code.code())),
            _ => {
                let mut text = format!("[{}] {msg}", code.code());
                if let Some(d) = db.detail() {
                    text.push_str(&format!("\n{d}"));
                }
                if let Some(h) = db.hint() {
                    text.push_str(&format!("\n提示：{h}"));
                }
                if let Some(tokio_postgres::error::ErrorPosition::Original(p)) = db.position() {
                    text.push_str(&format!("\n（位置：第 {p} 个字符）"));
                }
                AppError::Sql(text)
            }
        };
    }
    if e.is_closed() {
        return AppError::Ssh("与 PostgreSQL 服务器的连接已断开".into());
    }
    // 底层 IO / TLS 错误
    use std::error::Error as _;
    if let Some(src) = e.source() {
        if let Some(io) = src.downcast_ref::<std::io::Error>() {
            return io_to_app(io);
        }
        let s = src.to_string();
        if s.contains("tls") || s.contains("TLS") || s.contains("certificate") {
            return AppError::Ssh(format!("TLS 握手失败：{s}"));
        }
        return AppError::Ssh(format!("连接 PostgreSQL 失败：{s}"));
    }
    let text = e.to_string();
    if text.contains("server does not support TLS") {
        return AppError::Ssh("服务器未开启 TLS，而连接设置要求必须使用 TLS".into());
    }
    AppError::Sql(text)
}

enum Tls {
    None,
    Rustls(Arc<ClientConfig>),
}

pub struct PgDriver {
    client: Client,
    cancel: CancelToken,
    tls: Tls,
    /// 连接任务结束（断线）时置位
    closed: Arc<std::sync::atomic::AtomicBool>,
    product: String,
    version: String,
    /// 本连接上一次设置的 search_path 首位 schema；只有变化时才发 SET，避免每条语句前多一次往返
    current_schema: std::sync::Mutex<Option<String>>,
    /// 这条连接是不是在事务块里（BEGIN 了，还没 COMMIT / ROLLBACK）。照经过 [`Self::execute`] 的语句记的
    /// （协议里本来有这个状态，驱动库没有给出来）；拿不准的时候记成「在」——见 [`tx_after`]
    in_tx: std::sync::atomic::AtomicBool,
}

/// 和事务块有关的语句
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxWord {
    /// BEGIN / START TRANSACTION：进事务块
    Begin,
    /// COMMIT / END / ROLLBACK / ABORT / PREPARE TRANSACTION：出事务块
    End,
    Other,
}

/// 这条语句会不会让连接进 / 出事务块
fn tx_word(sql: &str) -> TxWord {
    let words = super::leading_words(sql, 5);
    let w: Vec<&str> = words.iter().map(String::as_str).collect();
    match w.as_slice() {
        ["BEGIN", ..] | ["START", "TRANSACTION", ..] => TxWord::Begin,
        ["PREPARE", "TRANSACTION", ..] => TxWord::End,
        // 处理的是别的（两阶段提交留下的）事务，不是这条连接上的事务块
        ["COMMIT" | "ROLLBACK", "PREPARED", ..] => TxWord::Other,
        // ROLLBACK TO [SAVEPOINT] x 只是退回保存点，事务块还在
        ["ROLLBACK" | "ABORT", "TO", ..] | ["ROLLBACK" | "ABORT", "WORK" | "TRANSACTION", "TO", ..] => TxWord::Other,
        [first, rest @ ..] if matches!(*first, "COMMIT" | "END" | "ROLLBACK" | "ABORT") => {
            // … AND CHAIN：这个结束了马上又开一个，等于还在事务块里（AND NO CHAIN 不是）
            if rest.windows(2).any(|p| p == ["AND", "CHAIN"]) { TxWord::Other } else { TxWord::End }
        }
        _ => TxWord::Other,
    }
}

/// 一段 SQL 里的每条语句各是哪一种（平常一次只来一条）
fn tx_words(sql: &str) -> Vec<TxWord> {
    // 很长的语句（成批的 INSERT）只看开头：和事务有关的语句都很短，不值得为它把几 MB 的语句再拆一遍
    if sql.len() > 16 * 1024 {
        return vec![tx_word(sql)];
    }
    match super::guard::parse(sql, super::edit::Flavor::Pg) {
        Ok(v) => v.iter().map(|s| tx_word(&s.text)).collect(),
        // 拆不出来的：往「在事务块里」那边算
        Err(_) => vec![TxWord::Begin],
    }
}

/// 执行完之后，连接还在不在事务块里。`failed` = 出错时服务器给的错误码（没有错误码的给空串）。
///
/// 拿不准的时候说「在」：说错成「在」，只是结果被截断时多读一会儿、几个功能让用户先提交；
/// 说错成「不在」，就会回到原来的毛病——在用户的事务里取消语句、替用户提交
fn tx_after(before: bool, words: &[TxWord], failed: Option<&str>) -> bool {
    match failed {
        None => words.iter().fold(before, |tx, w| match w {
            TxWord::Begin => true,
            TxWord::End => false,
            TxWord::Other => tx,
        }),
        // COMMIT / ROLLBACK 自己出了错（提交时才发现的约束冲突、串行化失败…）：事务块到此也结束了。
        // 语法写错的（42 开头）不算——那一句根本没被当成 COMMIT
        Some(state) if words == [TxWord::End] && !state.starts_with("42") => false,
        Some(_) => before || words.contains(&TxWord::Begin),
    }
}

/// 是不是纯查询（只读的语句）
fn pure_read(sql: &str) -> bool {
    super::guard::parse(sql, super::edit::Flavor::Pg).is_ok_and(|v| !v.is_empty() && v.iter().all(|s| s.class == super::guard::Class::ReadOnly))
}

impl PgDriver {
    pub async fn connect(spec: &DbSpec, host: &str, port: u16) -> AppResult<Self> {
        let mut cfg = Config::new();
        cfg.host(host).port(port).connect_timeout(std::time::Duration::from_secs(15)).keepalives(true).application_name("Qimen");
        let user = if spec.username.trim().is_empty() { "postgres" } else { spec.username.trim() };
        cfg.user(user);
        if let Some(p) = spec.password.as_deref() {
            cfg.password(p);
        }
        cfg.dbname(spec.database.as_deref().filter(|d| !d.trim().is_empty()).unwrap_or("postgres"));
        let (mode, tls) = match spec.tls.as_str() {
            "disable" => (SslMode::Disable, Tls::None),
            "require" => (SslMode::Require, Tls::Rustls(Arc::new(tls_config(false)?))),
            "verify" => (SslMode::Require, Tls::Rustls(Arc::new(tls_config(true)?))),
            _ => (SslMode::Prefer, Tls::Rustls(Arc::new(tls_config(false)?))),
        };
        cfg.ssl_mode(mode);

        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let client = match &tls {
            Tls::None => {
                let (c, conn) = cfg.connect(NoTls).await.map_err(map_err)?;
                spawn_conn(conn, closed.clone());
                c
            }
            Tls::Rustls(cc) => {
                let (c, conn) = cfg.connect(MakeRustlsConnect::new((**cc).clone())).await.map_err(map_err)?;
                spawn_conn(conn, closed.clone());
                c
            }
        };
        let cancel = client.cancel_token();
        // 把「字符串里的反斜杠不是转义」固定下来。默认本来就是这样，但个别老系统在库 / 角色上把它关了——
        // 我们生成的 SQL（行内编辑、导入、筛选）和查询页的把关都是按这个规矩来的：服务器按另一套读的话，
        // 带反斜杠的值会被写坏，`SELECT 'a\' ' ; DROP … ; SELECT ''` 这种写法还能让一条危险的语句躲在我们以为的「字符串」里。
        // pg_dump 导出的文件开头也是这一句。不认这个参数的兼容库设不上也不影响连接
        // 连上要问的三样合成一条 simple query（一次往返；远程服务器上每多一条就多等一个来回）。
        // 哪一样不认（兼容库不认这个参数 / 不认 SHOW）就退回分步做，不耽误连接
        let rows = match client.simple_query("SET standard_conforming_strings = on; SELECT version(); SHOW server_version").await {
            Ok(msgs) => msgs
                .into_iter()
                .filter_map(|m| match m {
                    SimpleQueryMessage::Row(r) => Some(r.get(0).unwrap_or_default().to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        };
        let (ver_full, server_version) = if rows.len() >= 2 {
            (rows[0].clone(), rows[1].clone())
        } else {
            let _ = client.batch_execute("SET standard_conforming_strings = on").await;
            // 产品与版本：Kingbase 的 version() 含 "KingbaseES"
            let v = scalar_text(&client, "SELECT version()").await.unwrap_or_default();
            let sv = scalar_text(&client, "SHOW server_version").await.unwrap_or_default();
            (v, sv)
        };
        let (product, version) = if ver_full.contains("Kingbase") || ver_full.contains("KingbaseES") {
            let v = ver_full.split_whitespace().nth(1).unwrap_or("").to_string();
            ("Kingbase".to_string(), if v.is_empty() { server_version } else { v })
        } else {
            ("PostgreSQL".to_string(), server_version.split_whitespace().next().unwrap_or("").to_string())
        };
        Ok(Self { client, cancel, tls, closed, product, version, current_schema: std::sync::Mutex::new(None), in_tx: std::sync::atomic::AtomicBool::new(false) })
    }

    pub fn dialect(&self) -> &dyn Dialect {
        &DIALECT
    }

    fn ensure_open(&self) -> AppResult<()> {
        if self.closed.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(AppError::Ssh("与 PostgreSQL 服务器的连接已断开，请重新连接".into()));
        }
        Ok(())
    }

    pub async fn ping(&self) -> AppResult<(String, String, Option<String>)> {
        self.ensure_open()?;
        // 服务器报的错（极少见）只当成「不知道当前模式」；连接层的错要报出去——保活靠它认出连接已经断了
        // （原来一律吞掉，连接断了这里也照样返回成功）
        let schema = match scalar_text(&self.client, "SELECT current_schema()").await {
            Ok(s) => Some(s).filter(|s| !s.is_empty()),
            Err(e @ AppError::Ssh(_)) => {
                self.closed.store(true, std::sync::atomic::Ordering::Relaxed);
                return Err(e);
            }
            Err(_) => None,
        };
        Ok((self.product.clone(), self.version.clone(), schema.or(Some("public".into()))))
    }

    pub async fn schemas(&self) -> AppResult<Vec<SchemaInfo>> {
        self.ensure_open()?;
        let rows = self
            .client
            .query(
                "SELECT nspname FROM pg_namespace WHERE nspname NOT LIKE 'pg_temp_%' AND nspname NOT LIKE 'pg_toast_temp_%' ORDER BY (nspname IN ('public')) DESC, nspname",
                &[],
            )
            .await
            .map_err(map_err)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let name: String = r.get(0);
                SchemaInfo { is_system: SYSTEM_SCHEMAS.contains(&name.as_str()) || name.starts_with("pg_"), name }
            })
            .collect())
    }

    pub async fn tables(&self, schema: &str) -> AppResult<Vec<TableInfo>> {
        self.ensure_open()?;
        let rows = self
            .client
            .query(
                "SELECT c.relname, c.relkind::text, \
                        CASE WHEN c.reltuples < 0 THEN NULL ELSE c.reltuples::bigint END, \
                        CASE WHEN c.relkind IN ('r','m','p') THEN pg_total_relation_size(c.oid) ELSE NULL END, \
                        obj_description(c.oid, 'pg_class') \
                 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relkind IN ('r','v','m','p','f') ORDER BY c.relname",
                &[&schema],
            )
            .await
            .map_err(map_err)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let kind: String = r.get(1);
                let rows_est: Option<i64> = r.get(2);
                let size: Option<i64> = r.get(3);
                TableInfo {
                    name: r.get(0),
                    kind: if kind == "v" || kind == "m" { "view".into() } else { "table".into() },
                    rows: rows_est.and_then(|x| u64::try_from(x).ok()),
                    size_bytes: size.and_then(|x| u64::try_from(x).ok()),
                    engine: Some(match kind.as_str() {
                        "r" => "table",
                        "p" => "partitioned",
                        "m" => "materialized view",
                        "f" => "foreign",
                        _ => "view",
                    }
                    .into()),
                    comment: r.get::<_, Option<String>>(4).filter(|s| !s.is_empty()),
                }
            })
            .collect())
    }

    pub async fn columns(&self, schema: &str, table: &str) -> AppResult<Vec<ColumnInfo>> {
        self.ensure_open()?;
        let rows = self
            .client
            .query(
                "SELECT a.attname, format_type(a.atttypid, a.atttypmod), NOT a.attnotnull, \
                        pg_get_expr(d.adbin, d.adrelid), \
                        (SELECT string_agg(CASE con.contype WHEN 'p' THEN 'PRI' WHEN 'u' THEN 'UNI' WHEN 'f' THEN 'FK' END, ',') \
                           FROM pg_constraint con WHERE con.conrelid = c.oid AND a.attnum = ANY(con.conkey) AND con.contype IN ('p','u','f')), \
                        CASE WHEN a.attidentity <> '' THEN 'identity' WHEN a.attgenerated <> '' THEN 'generated' \
                             WHEN pg_get_expr(d.adbin, d.adrelid) LIKE 'nextval(%' THEN 'serial' END, \
                        col_description(c.oid, a.attnum) \
                 FROM pg_attribute a \
                 JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
                 WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
                &[&schema, &table],
            )
            .await
            .map_err(map_err)?;
        Ok(rows
            .into_iter()
            .map(|r| ColumnInfo {
                name: r.get(0),
                type_name: r.get(1),
                nullable: r.get(2),
                default: r.get(3),
                key: r.get::<_, Option<String>>(4).filter(|s| !s.is_empty()),
                extra: r.get(5),
                comment: r.get::<_, Option<String>>(6).filter(|s| !s.is_empty()),
            })
            .collect())
    }

    pub async fn indexes(&self, schema: &str, table: &str) -> AppResult<Vec<IndexInfo>> {
        self.ensure_open()?;
        // 列名直接取列自己的名字。原来一律用 pg_get_indexdef：它给的是「写进 SQL 里的写法」，
        // 名字里有大写字母、是保留字、是中文的会带上双引号（"Id"）——和列清单里的名字对不上，
        // 这种表（EF Core、TypeORM 建的就是）被当成「没有主键」，表格里不能改也不能删。表达式索引的那一项仍然用它
        let rows = self
            .client
            .query(
                "SELECT i.relname, ix.indisunique, ix.indisprimary, am.amname, \
                        ARRAY(SELECT COALESCE(a.attname::text, pg_get_indexdef(ix.indexrelid, k + 1, true)) \
                              FROM generate_subscripts(ix.indkey, 1) AS k \
                              LEFT JOIN pg_attribute a ON a.attrelid = ix.indrelid AND a.attnum = ix.indkey[k] AND ix.indkey[k] <> 0 \
                              ORDER BY k) \
                 FROM pg_index ix \
                 JOIN pg_class t ON t.oid = ix.indrelid JOIN pg_namespace n ON n.oid = t.relnamespace \
                 JOIN pg_class i ON i.oid = ix.indexrelid LEFT JOIN pg_am am ON am.oid = i.relam \
                 WHERE n.nspname = $1 AND t.relname = $2 ORDER BY ix.indisprimary DESC, i.relname",
                &[&schema, &table],
            )
            .await
            .map_err(map_err)?;
        Ok(rows
            .into_iter()
            .map(|r| {
                let primary: bool = r.get(2);
                let am: Option<String> = r.get(3);
                IndexInfo {
                    name: r.get(0),
                    unique: r.get(1),
                    kind: if primary { "primary".into() } else { am.unwrap_or_else(|| "btree".into()) },
                    columns: r.get::<_, Vec<String>>(4),
                }
            })
            .collect())
    }

    /// PostgreSQL 没有 SHOW CREATE TABLE：用系统目录拼出等价的建表语句（列、约束、索引、注释）
    pub async fn ddl(&self, schema: &str, table: &str) -> AppResult<String> {
        self.ensure_open()?;
        let q = DIALECT.qualified(schema, table);
        let kind: Option<String> = self
            .client
            .query_opt(
                "SELECT c.relkind::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relname = $2",
                &[&schema, &table],
            )
            .await
            .map_err(map_err)?
            .map(|r| r.get(0));
        let Some(kind) = kind else { return Err(AppError::NotFound(format!("表 {schema}.{table} 不存在"))) };
        if kind == "v" || kind == "m" {
            let def: String = self
                .client
                .query_one("SELECT pg_get_viewdef(($1 || '.' || $2)::regclass, true)", &[&DIALECT.quote_ident(schema), &DIALECT.quote_ident(table)])
                .await
                .map_err(map_err)?
                .get(0);
            let head = if kind == "m" { "CREATE MATERIALIZED VIEW" } else { "CREATE VIEW" };
            return Ok(format!("{head} {q} AS\n{def}"));
        }
        let cols = self.columns(schema, table).await?;
        let mut lines: Vec<String> = cols
            .iter()
            .map(|c| {
                let mut l = format!("  {} {}", DIALECT.quote_ident(&c.name), c.type_name);
                if !c.nullable {
                    l.push_str(" NOT NULL");
                }
                if let Some(d) = &c.default {
                    l.push_str(&format!(" DEFAULT {d}"));
                }
                l
            })
            .collect();
        let cons = self
            .client
            .query(
                "SELECT conname, pg_get_constraintdef(con.oid, true) FROM pg_constraint con \
                 JOIN pg_class c ON c.oid = con.conrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2 ORDER BY con.contype, conname",
                &[&schema, &table],
            )
            .await
            .map_err(map_err)?;
        for r in &cons {
            let name: String = r.get(0);
            let def: String = r.get(1);
            lines.push(format!("  CONSTRAINT {} {def}", DIALECT.quote_ident(&name)));
        }
        let mut out = format!("CREATE TABLE {q} (\n{}\n);", lines.join(",\n"));
        let idx = self
            .client
            .query(
                "SELECT indexdef FROM pg_indexes WHERE schemaname = $1 AND tablename = $2 \
                 AND indexname NOT IN (SELECT conname FROM pg_constraint con JOIN pg_class c ON c.oid = con.conrelid WHERE c.relname = $2) ORDER BY indexname",
                &[&schema, &table],
            )
            .await
            .map_err(map_err)?;
        for r in &idx {
            let def: String = r.get(0);
            out.push_str(&format!("\n{def};"));
        }
        let comments = self
            .client
            .query(
                "SELECT a.attname, col_description(c.oid, a.attnum) FROM pg_attribute a JOIN pg_class c ON c.oid = a.attrelid JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = $1 AND c.relname = $2 AND a.attnum > 0 AND NOT a.attisdropped AND col_description(c.oid, a.attnum) IS NOT NULL ORDER BY a.attnum",
                &[&schema, &table],
            )
            .await
            .map_err(map_err)?;
        if let Some(tc) = self
            .client
            .query_opt("SELECT obj_description(($1 || '.' || $2)::regclass, 'pg_class')", &[&DIALECT.quote_ident(schema), &DIALECT.quote_ident(table)])
            .await
            .ok()
            .flatten()
            .and_then(|r| r.get::<_, Option<String>>(0))
            .filter(|s| !s.is_empty())
        {
            out.push_str(&format!("\nCOMMENT ON TABLE {q} IS {};", DIALECT.quote_str(&tc)));
        }
        for r in &comments {
            let col: String = r.get(0);
            let text: String = r.get(1);
            out.push_str(&format!("\nCOMMENT ON COLUMN {q}.{} IS {};", DIALECT.quote_ident(&col), DIALECT.quote_str(&text)));
        }
        Ok(out)
    }

    /// 前端认为的当前 schema 变了才调整 search_path（PostgreSQL 没有 USE）
    async fn apply_schema(&self, schema: Option<&str>) -> AppResult<()> {
        if let Some(s) = schema {
            let need = self.current_schema.lock().map(|c| c.as_deref() != Some(s)).unwrap_or(true);
            if need {
                self.client
                    .simple_query(&format!("SET search_path TO {}, public", DIALECT.quote_ident(s)))
                    .await
                    .map_err(map_err)?;
                if let Ok(mut c) = self.current_schema.lock() {
                    *c = Some(s.to_string());
                }
            }
        }
        Ok(())
    }

    /// 这条连接是不是在事务块里（用户在查询页里 BEGIN 了还没提交 / 回滚）。照执行过的语句记的，拿不准时说「在」
    pub fn in_tx(&self) -> bool {
        self.in_tx.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// 忘掉「上一次设的 search_path」：会话里的 search_path 被别处改过之后调（运行 SQL 文件、转储），下次执行会重新设
    pub fn forget_schema(&self) {
        if let Ok(mut c) = self.current_schema.lock() {
            *c = None;
        }
    }

    /// 一条查询的全部结果，每个值按文本（NULL 是 None）。读系统目录这类小结果用
    pub async fn rows_text(&self, sql: &str) -> AppResult<Vec<Vec<Option<String>>>> {
        self.ensure_open()?;
        let msgs = self.client.simple_query(sql).await.map_err(map_err)?;
        Ok(msgs
            .into_iter()
            .filter_map(|m| match m {
                SimpleQueryMessage::Row(r) => Some((0..r.len()).map(|i| r.get(i).map(str::to_string)).collect()),
                _ => None,
            })
            .collect())
    }

    /// 把一条查询的全部行读出来，一批一批交给 `on_rows`（值都是文本；不整个放进内存，转储大表用）。
    /// `on_rows` 返回错误（比如取消）时：请服务器中断这条查询，把剩下的读掉，再返回那个错误——
    /// 简单查询协议不能半路丢下（见 `execute` 里的说明）
    pub async fn stream_text(&self, sql: &str, batch: usize, on_rows: &mut (dyn FnMut(Vec<Vec<Option<String>>>) -> AppResult<()> + Send)) -> AppResult<u64> {
        self.ensure_open()?;
        let mut stream = std::pin::pin!(self.client.simple_query_raw(sql).await.map_err(map_err)?);
        let mut buf: Vec<Vec<Option<String>>> = Vec::with_capacity(batch);
        let mut total = 0u64;
        let mut stop: Option<AppError> = None;
        let mut failure: Option<tokio_postgres::Error> = None;
        let mut deadline: Option<Instant> = None;
        while let Some(msg) = stream.next().await {
            if let Some(d) = deadline
                && Instant::now() > d
            {
                self.closed.store(true, std::sync::atomic::Ordering::Relaxed);
                return Err(AppError::Timeout("中断查询之后，连接在 30 秒内没有读完剩余数据；为避免状态错乱，该连接已作废，请重新连接".into()));
            }
            match msg {
                Ok(SimpleQueryMessage::Row(row)) if stop.is_none() && failure.is_none() => {
                    buf.push((0..row.len()).map(|i| row.get(i).map(str::to_string)).collect());
                    total += 1;
                    if buf.len() >= batch
                        && let Err(e) = on_rows(std::mem::take(&mut buf))
                    {
                        stop = Some(e);
                        deadline = Some(Instant::now() + std::time::Duration::from_secs(30));
                        let _ = self.send_cancel().await;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    // 不是服务器报的错（连接断了、被重置、协议乱了）：后面不会再有消息，见 execute 里的说明
                    let transport = e.as_db_error().is_none();
                    if stop.is_none() && failure.is_none() {
                        failure = Some(e);
                        deadline = Some(Instant::now() + std::time::Duration::from_secs(30));
                    }
                    if transport {
                        self.closed.store(true, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                }
            }
        }
        if let Some(e) = stop {
            return Err(e);
        }
        if let Some(e) = failure {
            return Err(map_err(e));
        }
        if !buf.is_empty() {
            on_rows(buf)?;
        }
        Ok(total)
    }

    /// 同 [`Self::stream_text`]，每个值按列的类型转好（和 `execute` 给的一样）。整表导出用
    pub async fn stream(&self, sql: &str, schema: Option<&str>, batch: usize, on_rows: super::RowSink<'_>) -> AppResult<u64> {
        self.ensure_open()?;
        self.apply_schema(schema).await?;
        // 列的名字和类型：prepare 一次（不执行）
        let st = self.client.prepare(sql).await.map_err(map_err)?;
        let types: Vec<Type> = st.columns().iter().map(|c| c.type_().clone()).collect();
        let columns: Vec<Column> = st
            .columns()
            .iter()
            .map(|c| {
                let tn = type_name(c.type_());
                Column { numeric: DIALECT.is_numeric_type(&tn), name: c.name().to_string(), type_name: tn }
            })
            .collect();
        self.stream_text(sql, batch, &mut |rows| {
            on_rows(&columns, rows.into_iter().map(|r| r.into_iter().zip(types.iter()).map(|(v, t)| cell_json(v, Some(t))).collect()).collect())
        })
        .await
    }

    /// `COPY … FROM stdin`：语句发过去之后，把 `next` 给的数据一块一块送进去，直到它返回 None。返回写进去的行数。
    /// 中途出错（数据不合格式）时这次 COPY 整个不算数
    pub async fn copy_in(&self, sql: &str, schema: Option<&str>, next: &mut (dyn FnMut() -> AppResult<Option<String>> + Send)) -> AppResult<u64> {
        use futures_util::SinkExt;
        self.ensure_open()?;
        self.apply_schema(schema).await?;
        let sink = self.client.copy_in::<_, bytes::Bytes>(sql).await.map_err(map_err)?;
        let mut sink = std::pin::pin!(sink);
        while let Some(chunk) = next()? {
            sink.send(bytes::Bytes::from(chunk)).await.map_err(map_err)?;
        }
        sink.as_mut().finish().await.map_err(map_err)
    }

    pub async fn execute(&self, sql: &str, schema: Option<&str>, limit: usize) -> AppResult<ResultSet> {
        // 集成测试用阶段标记（只在此 crate 的测试构建里打印）
        macro_rules! mark {
            ($stage:expr) => {
                #[cfg(test)]
                eprintln!("PG-EXEC {:<12} {}", $stage, sql.chars().take(48).collect::<String>());
            };
        }
        mark!("start");
        self.ensure_open()?;
        use std::sync::atomic::Ordering::Relaxed;
        let words = tx_words(sql);
        let was_in_tx = self.in_tx.load(Relaxed);
        // 结束事务的语句不用先切模式：事务已经因为出错作废的时候，那句 SET 自己就会报错，ROLLBACK 反而发不出去
        if words != [TxWord::End] {
            self.apply_schema(schema).await?;
        }
        // 要进事务块的先记上（这次执行被中途丢下的话，宁可记成「在」）
        if words.contains(&TxWord::Begin) {
            self.in_tx.store(true, Relaxed);
        }
        mark!("search_path ok");
        let started = Instant::now();
        // SimpleQueryStream 不是 Unpin，要先固定住才能逐条 next()
        let mut stream = std::pin::pin!(self.client.simple_query_raw(sql).await.map_err(map_err)?);
        mark!("stream open");
        let mut names: Vec<String> = Vec::new();
        let mut rows_text: Vec<Vec<Option<String>>> = Vec::new();
        let mut affected: Option<u64> = None;
        let mut truncated = false;
        // 截断或出错后不能直接把 stream 丢掉：简单查询协议里服务端仍会把这批消息发完，
        // 连接停在半截，之后任何请求（prepare 等）都会永远等下去（集成测试真实踩到）。
        // 所以进入 draining：只读不存，直到消息流自然结束。
        //
        // 截断时要不要请服务端「取消」这条语句、让它尽快停下：**只有不在事务块里的纯查询才可以**。
        // 取消 = 这条语句整个不算数：
        // - 在事务块里，整个事务跟着作废，之后的 COMMIT 服务器回的是 ROLLBACK（不算出错）——
        //   界面上一路都是成功，用户前面改的数据其实没了；
        // - `DELETE … RETURNING` 这类会改数据的，改动被整条回滚，界面上却是「前 500 行，成功」。
        // 这两种情况不取消，把剩下的行读完丢掉（慢一些，但做了的事是算数的）
        let mut draining = false;
        // 是我们自己请服务端取消的：之后收到的报错（57014）是意料之中的，不算这条语句失败
        let mut cancelled = false;
        let mut failure: Option<tokio_postgres::Error> = None;
        let mut hard_stop: Option<AppError> = None;
        let mut drain_deadline: Option<Instant> = None;
        while let Some(msg) = stream.next().await {
            if let Some(d) = drain_deadline
                && Instant::now() > d
            {
                hard_stop = Some(AppError::Timeout("结果被截断后，连接在 30 秒内没有读完剩余数据；为避免状态错乱，该连接已作废，请重新连接".into()));
                self.closed.store(true, std::sync::atomic::Ordering::Relaxed);
                break;
            }
            match msg {
                Ok(SimpleQueryMessage::RowDescription(cols)) if !draining => {
                    names = cols.iter().map(|c| c.name().to_string()).collect();
                }
                Ok(SimpleQueryMessage::Row(row)) => {
                    if draining {
                        continue;
                    }
                    if rows_text.len() >= limit {
                        truncated = true;
                        draining = true;
                        if !was_in_tx && pure_read(sql) {
                            cancelled = true;
                            drain_deadline = Some(Instant::now() + std::time::Duration::from_secs(30));
                            mark!("truncated, cancel+drain");
                            let _ = self.send_cancel().await;
                        } else {
                            mark!("truncated, drain");
                        }
                        continue;
                    }
                    let mut vals = Vec::with_capacity(row.len());
                    for i in 0..row.len() {
                        vals.push(row.get(i).map(str::to_string));
                    }
                    if names.is_empty() {
                        names = row.columns().iter().map(|c| c.name().to_string()).collect();
                    }
                    rows_text.push(vals);
                }
                Ok(SimpleQueryMessage::CommandComplete(n)) if names.is_empty() && !draining => affected = Some(n),
                Ok(_) => {}
                Err(e) => {
                    // 服务器报的错（语法、约束、取消导致的 57014…）之后它还会把这一批消息发完，要接着读完。
                    // 不是服务器报的（连接断了、被重置、协议乱了）就不会再有消息了：这时再读，
                    // 消息流只会一遍遍立刻交回同一个「连接已关闭」——原来就这样空转满 30 秒，
                    // 最后报的还是一句不相干的「结果被截断…」。直接把连接标成作废、跳出去
                    let transport = e.as_db_error().is_none();
                    // 只是「读完丢掉」的途中出的错也要报（用户点了停止、服务器自己报错）：这条语句没做成，不能当成成功
                    if failure.is_none() && !cancelled {
                        failure = Some(e);
                        draining = true;
                        drain_deadline = Some(Instant::now() + std::time::Duration::from_secs(30));
                    }
                    if transport {
                        self.closed.store(true, std::sync::atomic::Ordering::Relaxed);
                        break;
                    }
                }
            }
        }
        mark!("loop end");
        if let Some(e) = hard_stop {
            return Err(e);
        }
        // 记下现在还在不在事务块里
        let state = failure.as_ref().map(|e| e.code().map(|c| c.code().to_string()).unwrap_or_default());
        let in_tx = tx_after(was_in_tx, &words, state.as_deref());
        self.in_tx.store(in_tx, Relaxed);
        if was_in_tx && !in_tx {
            // 事务结束了：在事务里设过的 search_path 可能跟着回滚掉了，下次重新设
            self.forget_schema();
        }
        if let Some(e) = failure {
            return Err(map_err(e));
        }
        // 列类型：prepare 一次（不执行）；失败就不带类型
        mark!("prepare");
        let types: Vec<Option<Type>> = if names.is_empty() {
            Vec::new()
        } else {
            match self.client.prepare(sql).await {
                Ok(st) if st.columns().len() == names.len() => st.columns().iter().map(|c| Some(c.type_().clone())).collect(),
                _ => vec![None; names.len()],
            }
        };
        let columns: Vec<Column> = names
            .iter()
            .zip(types.iter())
            .map(|(n, t)| {
                let tn = t.as_ref().map(type_name).unwrap_or_else(|| "text".into());
                Column { numeric: DIALECT.is_numeric_type(&tn), name: n.clone(), type_name: tn }
            })
            .collect();
        let rows: Vec<Vec<J>> = rows_text
            .into_iter()
            .map(|r| r.into_iter().zip(types.iter()).map(|(v, t)| cell_json(v, t.as_ref())).collect())
            .collect();
        mark!("done");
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

    /// 发一个服务端取消请求（尽力而为，最多等 5 秒）：用于「停止」按钮，以及结果截断后让服务端尽快停下
    async fn send_cancel(&self) -> AppResult<bool> {
        let fut = async {
            match &self.tls {
                Tls::None => self.cancel.cancel_query(NoTls).await,
                Tls::Rustls(cc) => self.cancel.cancel_query(MakeRustlsConnect::new((**cc).clone())).await,
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), fut)
            .await
            .map_err(|_| AppError::Timeout("发送取消请求超时".into()))?
            .map(|_| true)
            .map_err(map_err)
    }

    pub async fn cancel(&self) -> AppResult<bool> {
        self.send_cancel().await
    }

    pub async fn close(self) {
        // Client 丢弃后连接任务自然结束
    }
}

fn spawn_conn<S, T>(conn: tokio_postgres::Connection<S, T>, closed: Arc<std::sync::atomic::AtomicBool>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        if let Err(e) = conn.await {
            tracing::info!("PostgreSQL 连接结束：{e}");
        }
        closed.store(true, std::sync::atomic::Ordering::Relaxed);
    });
}

async fn scalar_text(client: &Client, sql: &str) -> AppResult<String> {
    let msgs = client.simple_query(sql).await.map_err(map_err)?;
    for m in msgs {
        if let SimpleQueryMessage::Row(r) = m {
            return Ok(r.get(0).unwrap_or_default().to_string());
        }
    }
    Ok(String::new())
}

fn type_name(t: &Type) -> String {
    match t.kind() {
        Kind::Array(inner) => format!("{}[]", type_name(inner)),
        _ => t.name().to_string(),
    }
}

/// 文本值 → JSON：数字类型转数字（numeric / money 保持字符串避免精度丢失），bool 转布尔，bytea 转十六进制
fn cell_json(v: Option<String>, t: Option<&Type>) -> J {
    let Some(s) = v else { return J::Null };
    let Some(t) = t else { return J::String(s) };
    if *t == Type::BOOL {
        return match s.as_str() {
            "t" | "true" => J::Bool(true),
            "f" | "false" => J::Bool(false),
            _ => J::String(s),
        };
    }
    if matches!(*t, Type::INT2 | Type::INT4 | Type::INT8 | Type::OID) {
        // 界面存不准的大整数（bigint 里的雪花 ID…）给字符串，见 int_json
        return super::int_json(&s);
    }
    if matches!(*t, Type::FLOAT4 | Type::FLOAT8) {
        return s.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map_or(J::String(s), J::Number);
    }
    if *t == Type::BYTEA {
        if let Some(hex) = s.strip_prefix("\\x") {
            return serde_json::json!({ "$hex": hex });
        }
        return J::String(s);
    }
    J::String(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_which_statements_enter_and_leave_a_transaction_block() {
        use TxWord::{Begin, End, Other};
        for (sql, want) in [
            ("BEGIN", Begin),
            ("begin isolation level serializable", Begin),
            ("  -- 先开事务\n/* 再 /* 说 */ */ Start Transaction read only", Begin),
            ("COMMIT", End),
            ("commit work", End),
            ("END", End),
            ("ROLLBACK", End),
            ("ABORT", End),
            ("ROLLBACK TRANSACTION AND NO CHAIN", End),
            ("PREPARE TRANSACTION 'x'", End),
            // 这几种做完之后还在事务块里
            ("ROLLBACK TO SAVEPOINT a", Other),
            ("rollback to a", Other),
            ("ROLLBACK WORK TO SAVEPOINT a", Other),
            ("COMMIT AND CHAIN", Other),
            ("ROLLBACK WORK AND CHAIN", Other),
            // 处理的是别的事务
            ("COMMIT PREPARED 'x'", Other),
            ("ROLLBACK PREPARED 'x'", Other),
            // 不是事务语句
            ("SELECT 'BEGIN'", Other),
            ("SAVEPOINT a", Other),
            ("PREPARE q AS SELECT 1", Other),
            ("START_REPLICATION", Other),
            ("(SELECT 1)", Other),
            ("", Other),
        ] {
            assert_eq!(tx_word(sql), want, "{sql}");
        }
        // 一段里有几条的（平常一次只来一条）：每条各算各的；函数正文里的 BEGIN / END 不是事务语句
        assert_eq!(tx_words("BEGIN; UPDATE t SET a = 1; COMMIT"), [Begin, Other, End]);
        assert_eq!(tx_words("DO $$ BEGIN PERFORM 1; END $$"), [Other]);
        assert_eq!(tx_words("CREATE FUNCTION f() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; END"), [Other]);
        // 很长的语句只看开头
        assert_eq!(tx_words(&format!("INSERT INTO t VALUES ('{}'); COMMIT", "x".repeat(20_000))), [Other]);

        // 执行完之后在不在事务块里
        assert!(tx_after(false, &[Begin], None));
        assert!(!tx_after(true, &[End], None));
        assert!(tx_after(true, &[Other], None) && !tx_after(false, &[Other], None));
        assert!(!tx_after(false, &[Begin, Other, End], None));
        assert!(tx_after(false, &[Begin, Other, End, Begin], None));
        // 出了错：拿不准的都算「在」
        assert!(tx_after(false, &[Begin], Some("42601")), "BEGIN 写错了也先算在");
        assert!(tx_after(true, &[Other], Some("23505")), "事务里的语句出错，事务块还在（要 ROLLBACK 才出去）");
        assert!(!tx_after(false, &[Other], Some("23505")));
        assert!(tx_after(false, &[Begin, Other, End], Some("22012")), "不知道错在哪一条");
        // COMMIT 自己出的错（提交时才发现的冲突）：事务块也结束了；COMMIT 写错了的不算
        assert!(!tx_after(true, &[End], Some("40001")));
        assert!(!tx_after(true, &[End], Some("23503")));
        assert!(tx_after(true, &[End], Some("42601")));

        // 结果截断时能不能请服务器停下：只有纯查询
        for sql in ["SELECT * FROM t", "TABLE t", "WITH c AS (SELECT 1) SELECT * FROM c", "VALUES (1), (2)", "EXPLAIN SELECT 1"] {
            assert!(pure_read(sql), "{sql}");
        }
        for sql in [
            "DELETE FROM t RETURNING *",
            "UPDATE t SET a = 1 RETURNING *",
            "INSERT INTO t SELECT * FROM u RETURNING *",
            "WITH d AS (DELETE FROM t RETURNING *) SELECT * FROM d",
            "SELECT * INTO t2 FROM t",
            "BEGIN",
            "FETCH 1000 FROM c",
            "CALL p()",
            "",
        ] {
            assert!(!pure_read(sql), "{sql}");
        }
    }

    #[test]
    fn dialect_quotes() {
        assert_eq!(DIALECT.quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(DIALECT.quote_str("it's"), "'it''s'");
        assert_eq!(DIALECT.qualified("public", "t"), "\"public\".\"t\"");
        assert!(DIALECT.is_numeric_type("integer"));
        assert!(DIALECT.is_numeric_type("numeric(10,2)"));
        assert!(DIALECT.is_numeric_type("double precision"));
        assert!(DIALECT.is_numeric_type("int8[]"));
        assert!(!DIALECT.is_numeric_type("character varying(64)"));
        assert!(!DIALECT.is_numeric_type("timestamp without time zone"));
    }

    #[test]
    fn cells_by_type() {
        assert_eq!(cell_json(None, Some(&Type::INT4)), J::Null);
        assert_eq!(cell_json(Some("42".into()), Some(&Type::INT8)), serde_json::json!(42));
        assert_eq!(cell_json(Some("t".into()), Some(&Type::BOOL)), J::Bool(true));
        assert_eq!(cell_json(Some("1.5".into()), Some(&Type::FLOAT8)), serde_json::json!(1.5));
        assert_eq!(cell_json(Some("NaN".into()), Some(&Type::FLOAT8)), J::String("NaN".into()));
        assert_eq!(cell_json(Some("12345678901234567890.12".into()), Some(&Type::NUMERIC)), J::String("12345678901234567890.12".into()));
        assert_eq!(cell_json(Some("\\xdeadbeef".into()), Some(&Type::BYTEA)), serde_json::json!({ "$hex": "deadbeef" }));
        assert_eq!(cell_json(Some("x".into()), None), J::String("x".into()));
        assert_eq!(type_name(&Type::TEXT_ARRAY), "text[]");
    }
}
