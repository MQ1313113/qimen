//! SQL Server 驱动（`tiberius`，TDS 7.3 / 7.4 / 8.0，纯 Rust；TLS 走系统库 native-tls）。
//!
//! - 一个连接绑定一个库（和 PG 一样），「库」列表展示的是 schema（dbo 等）；`USE` 切库由服务端完成，
//!   前端记的 current schema 是 schema 名。
//! - tiberius 一个 `Client` 同时只能跑一个请求，`cancel_query` 又要独占借用：所以取消用另一条连接
//!   `KILL <spid>`（和 MySQL 的 KILL QUERY 一样），spid 在连接时记下。
//! - TDS 结果流不能半途丢弃（丢了连接就脏了），截断后把剩余行读完再返回。
//! - 老服务器兼容：`host\instance` 写法走 SQL Browser（UDP 1434）找端口；TLS=prefer 时服务端不支持
//!   加密就回落明文重连；2012 以下没有 OFFSET/FETCH，分页回退 ROW_NUMBER。

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::time::Instant;

use futures_util::StreamExt;
use serde_json::Value as J;
use tiberius::{AuthMethod, Client, ColumnData, ColumnType, Config, EncryptionLevel, QueryItem};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use super::{Column, ColumnInfo, DbSpec, Dialect, IndexInfo, ResultSet, SchemaInfo, Sort, TableInfo};
use crate::error::{AppError, AppResult, io_to_app};

type Conn = Client<Compat<TcpStream>>;

/// 方括号方言；分页用 OFFSET/FETCH（2012+），老版本由驱动按 `major < 11` 改写
pub struct MssqlDialect {
    /// 服务器主版本号；11 = 2012
    major: u32,
}

impl Dialect for MssqlDialect {
    fn quote_ident(&self, s: &str) -> String {
        format!("[{}]", s.replace(']', "]]"))
    }
    fn quote_str(&self, s: &str) -> String {
        // N 前缀：中文等非 ASCII 在 varchar 列上不会变问号
        format!("N'{}'", s.replace('\'', "''"))
    }
    fn quote_str_into(&self, s: &str, out: &mut String) {
        crate::db::push_str_literal(out, s, "N", false);
    }
    fn page_sql(&self, base: &str, order: Option<&Sort>, limit: usize, offset: usize) -> String {
        // OFFSET/FETCH 必须有 ORDER BY；没有排序时用 (SELECT NULL) 占位
        let order_by = match order {
            Some(o) => format!("{} {}", self.quote_ident(&o.column), if o.desc { "DESC" } else { "ASC" }),
            None => "(SELECT NULL)".to_string(),
        };
        if self.major >= 11 {
            format!("{base} ORDER BY {order_by} OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")
        } else {
            // 2005–2008 R2：ROW_NUMBER 包一层。base 形如 "SELECT * FROM t [WHERE …]"
            let inner = base.replacen("SELECT ", &format!("SELECT ROW_NUMBER() OVER (ORDER BY {order_by}) AS __qimen_rn, "), 1);
            format!(
                "SELECT * FROM ({inner}) AS __qimen_page WHERE __qimen_rn > {offset} AND __qimen_rn <= {} ORDER BY __qimen_rn",
                offset + limit
            )
        }
    }
    fn is_numeric_type(&self, type_name: &str) -> bool {
        let t = type_name.trim().to_ascii_lowercase();
        let base = t.split('(').next().unwrap_or("").trim();
        matches!(
            base,
            "int" | "bigint" | "smallint" | "tinyint" | "bit" | "decimal" | "numeric" | "money" | "smallmoney" | "float" | "real"
        )
    }
    fn hex_literal(&self, hex: &str) -> String {
        format!("0x{hex}")
    }
}

pub fn map_err(e: tiberius::error::Error) -> AppError {
    use tiberius::error::Error as E;
    match e {
        E::Server(t) => {
            let msg = format!("[{}] {}", t.code(), t.message());
            match t.code() {
                18456 => AppError::AuthFailed("用户名或密码错误（Login failed）".into()),
                18452 => AppError::AuthFailed("服务器只允许 Windows 身份验证，SQL 登录被拒绝".into()),
                4060 => AppError::Sql(format!("数据库不存在或无权访问：{}", t.message())),
                // 被 KILL 的会话：server 会给 233 / 596 / 10054 一类断线码；查询被 ATTENTION 取消时 tiberius 不报错而是正常结束
                233 | 596 | 10054 => AppError::Ssh("与 SQL Server 的连接已断开（会话可能已被终止）".into()),
                _ => AppError::Sql(msg),
            }
        }
        E::Io { kind, message } => io_to_app(&std::io::Error::new(kind, message)),
        E::Tls(m) => AppError::Ssh(format!("TLS 握手失败：{m}")),
        E::Routing { host, port } => AppError::Sql(format!("服务器要求改连 {host}:{port}（Azure 路由），当前版本尚不支持自动跳转")),
        E::Protocol(m) => AppError::Sql(format!("协议错误：{m}")),
        E::Encoding(m) => AppError::Sql(format!("编码错误：{m}")),
        E::Conversion(m) => AppError::Sql(format!("类型转换错误：{m}")),
        other => AppError::Sql(other.to_string()),
    }
}

/// SQL Server 把默认值存成带一层（或两层）括号的样子：`((0))`、`(getdate())`、`(N'x')`。去掉的只是最外面成对的那几层。
/// 原来是把两头的括号字符全去掉：`(getdate())` 成了 `getdate`（少了函数调用的括号），`((1)+(2))` 成了 `1)+(2`
fn strip_outer_parens(s: &str) -> &str {
    let mut t = s.trim();
    // 开头的 `(` 是不是和结尾的 `)` 配成一对（中间的引号、方括号里的括号不算）
    fn wraps(t: &str) -> bool {
        if !(t.starts_with('(') && t.ends_with(')')) {
            return false;
        }
        let (mut depth, mut quote) = (0i32, None::<char>);
        let last = t.len() - 1;
        for (i, c) in t.char_indices() {
            match quote {
                Some(q) => {
                    if c == q {
                        quote = None;
                    }
                }
                None => match c {
                    '\'' | '"' => quote = Some(c),
                    '[' => quote = Some(']'),
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        // 开头那个括号在半路上就关掉了：两头的不是一对
                        if depth == 0 && i < last {
                            return false;
                        }
                    }
                    _ => {}
                },
            }
        }
        depth == 0 && quote.is_none()
    }
    while wraps(t) {
        t = t[1..t.len() - 1].trim();
    }
    t
}

/// 连接参数（重连 / KILL 用）
#[derive(Clone)]
struct ConnParams {
    host: String,
    port: u16,
    instance: Option<String>,
    user: String,
    password: Option<String>,
    database: Option<String>,
    tls: String,
}

impl ConnParams {
    fn config(&self, encryption: EncryptionLevel) -> Config {
        let mut c = Config::new();
        c.host(&self.host);
        c.port(self.port);
        if let Some(i) = &self.instance {
            c.instance_name(i);
        }
        if let Some(db) = &self.database {
            c.database(db);
        }
        c.application_name("Qimen");
        c.encryption(encryption);
        // disable / prefer / require 都不校验证书（自签证书是 SQL Server 的常态）；verify 走系统信任链
        if self.tls != "verify" {
            c.trust_cert();
        }
        // 用户名含反斜杠（DOMAIN\user）按 Windows 认证（NTLM / SSPI），否则 SQL 登录
        let pw = self.password.clone().unwrap_or_default();
        if self.user.contains('\\') {
            #[cfg(windows)]
            {
                c.authentication(AuthMethod::windows(&self.user, pw));
            }
            #[cfg(not(windows))]
            {
                // 非 Windows 没有 SSPI：退回 SQL 登录，服务端会给 18456
                c.authentication(AuthMethod::sql_server(&self.user, pw));
            }
        } else {
            c.authentication(AuthMethod::sql_server(&self.user, pw));
        }
        // 自己在外层用 CONNECT_TIMEOUT / QUERY_TIMEOUT 控制，不让驱动的 30 秒命令超时抢先报错
        c.command_timeout(None);
        c
    }
}

pub struct MssqlDriver {
    conn: Mutex<Conn>,
    params: ConnParams,
    /// 当前会话的 @@SPID，取消时 KILL 它
    spid: AtomicI32,
    /// 正在执行的查询被 KILL 后会话就没了：标记后下一次 execute 自动重连
    dead: AtomicBool,
    dialect: MssqlDialect,
    product: String,
    version: String,
}

async fn open(params: &ConnParams) -> AppResult<Conn> {
    let level = match params.tls.as_str() {
        "disable" => EncryptionLevel::NotSupported,
        "require" | "verify" => EncryptionLevel::Required,
        _ => EncryptionLevel::On,
    };
    match connect_with(params, level).await {
        Ok(c) => Ok(c),
        // prefer：服务端没开加密时回落明文（老 SQL Server 2008 常见）
        Err(e) if level == EncryptionLevel::On && e.to_string().contains("encryption level") => {
            tracing::warn!(host = %params.host, "SQL Server 不支持加密，回落为明文连接");
            connect_with(params, EncryptionLevel::NotSupported).await
        }
        Err(e) => Err(e),
    }
}

async fn connect_with(params: &ConnParams, level: EncryptionLevel) -> AppResult<Conn> {
    let config = params.config(level);
    let tcp = if params.instance.is_some() {
        use tiberius::SqlBrowser;
        TcpStream::connect_named(&config).await.map_err(map_err)?
    } else {
        // 先单独解析域名，错误信息更准
        let mut addrs = tokio::net::lookup_host((params.host.as_str(), params.port))
            .await
            .map_err(|e| AppError::Ssh(format!("域名解析失败：{} ({e})", params.host)))?;
        let addr = addrs.next().ok_or_else(|| AppError::Ssh(format!("域名解析失败：{}", params.host)))?;
        let s = TcpStream::connect(addr).await.map_err(|e| io_to_app(&e))?;
        let _ = s.set_nodelay(true);
        s
    };
    Client::connect(config, tcp.compat_write()).await.map_err(map_err)
}

impl MssqlDriver {
    pub async fn connect(spec: &DbSpec, host: &str, port: u16) -> AppResult<Self> {
        // host\instance 写法：实例名交给 SQL Browser
        let (host, instance) = match host.split_once('\\') {
            Some((h, i)) if !i.trim().is_empty() => (h.to_string(), Some(i.trim().to_string())),
            _ => (host.to_string(), None),
        };
        let params = ConnParams {
            host,
            port,
            instance,
            user: if spec.username.is_empty() { "sa".into() } else { spec.username.clone() },
            password: spec.password.as_ref().map(|p| p.to_string()),
            database: spec.database.clone(),
            tls: spec.tls.clone(),
        };
        let mut conn = open(&params).await?;
        let (spid, product, version, major) = session_info(&mut conn).await?;
        Ok(Self {
            conn: Mutex::new(conn),
            params,
            spid: AtomicI32::new(spid),
            dead: AtomicBool::new(false),
            dialect: MssqlDialect { major },
            product,
            version,
        })
    }

    pub fn dialect(&self) -> &dyn Dialect {
        &self.dialect
    }

    /// 被 KILL 过就重连；返回的锁守卫持有可用连接
    async fn conn(&self) -> AppResult<tokio::sync::MutexGuard<'_, Conn>> {
        let mut g = self.conn.lock().await;
        if self.dead.swap(false, Ordering::SeqCst) {
            let mut c = open(&self.params).await?;
            let (spid, ..) = session_info(&mut c).await?;
            self.spid.store(spid, Ordering::SeqCst);
            *g = c;
        }
        Ok(g)
    }

    pub async fn ping(&self) -> AppResult<(String, String, Option<String>)> {
        let mut c = self.conn().await?;
        let row = c.simple_query("SELECT SCHEMA_NAME()").await.map_err(map_err)?.into_row().await.map_err(map_err)?;
        let schema = row.and_then(|r| r.get::<&str, _>(0).map(str::to_string));
        Ok((self.product.clone(), self.version.clone(), schema.or_else(|| Some("dbo".into()))))
    }

    pub async fn schemas(&self) -> AppResult<Vec<SchemaInfo>> {
        let mut c = self.conn().await?;
        let rows = c
            .simple_query("SELECT name FROM sys.schemas ORDER BY CASE WHEN name = 'dbo' THEN 0 ELSE 1 END, name")
            .await
            .map_err(map_err)?
            .into_first_result()
            .await
            .map_err(map_err)?;
        Ok(rows
            .iter()
            .filter_map(|r| r.get::<&str, _>(0).map(str::to_string))
            .map(|name| SchemaInfo { is_system: SYSTEM_SCHEMAS.contains(&name.as_str()) || name.starts_with("db_"), name })
            .collect())
    }

    pub async fn tables(&self, schema: &str) -> AppResult<Vec<TableInfo>> {
        let mut c = self.conn().await?;
        // 行数从分区统计取（近似但不扫表）；大小 = 已用页 × 8KB
        let sql = format!(
            "SELECT o.name, o.type, \
                    (SELECT SUM(p.rows) FROM sys.partitions p WHERE p.object_id = o.object_id AND p.index_id IN (0, 1)) AS rows, \
                    (SELECT SUM(a.used_pages) * 8192 FROM sys.partitions p JOIN sys.allocation_units a ON a.container_id = p.partition_id WHERE p.object_id = o.object_id) AS bytes, \
                    CAST(ep.value AS NVARCHAR(4000)) AS comment \
             FROM sys.objects o \
             LEFT JOIN sys.extended_properties ep ON ep.major_id = o.object_id AND ep.minor_id = 0 AND ep.name = 'MS_Description' \
             WHERE o.schema_id = SCHEMA_ID({}) AND o.type IN ('U', 'V') \
             ORDER BY o.name",
            self.dialect.quote_str(schema)
        );
        let rows = c.simple_query(sql).await.map_err(map_err)?.into_first_result().await.map_err(map_err)?;
        Ok(rows
            .iter()
            .map(|r| TableInfo {
                name: r.get::<&str, _>(0).unwrap_or_default().to_string(),
                kind: if r.get::<&str, _>(1).unwrap_or_default().trim() == "V" { "view".into() } else { "table".into() },
                rows: cell_i64(r.get_column_data(2).ok()).map(|v| v.max(0) as u64),
                size_bytes: cell_i64(r.get_column_data(3).ok()).map(|v| v.max(0) as u64),
                engine: None,
                comment: r.get::<&str, _>(4).map(str::to_string),
            })
            .collect())
    }

    pub async fn columns(&self, schema: &str, table: &str) -> AppResult<Vec<ColumnInfo>> {
        let mut c = self.conn().await?;
        let sql = format!(
            "SELECT c.name, t.name AS type_name, c.max_length, c.precision, c.scale, c.is_nullable, \
                    OBJECT_DEFINITION(c.default_object_id) AS default_value, c.is_identity, c.is_computed, \
                    CASE WHEN EXISTS (SELECT 1 FROM sys.index_columns ic JOIN sys.indexes i ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
                                       WHERE ic.object_id = c.object_id AND ic.column_id = c.column_id AND i.is_primary_key = 1) THEN 'PRI' \
                         WHEN EXISTS (SELECT 1 FROM sys.index_columns ic JOIN sys.indexes i ON i.object_id = ic.object_id AND i.index_id = ic.index_id \
                                       WHERE ic.object_id = c.object_id AND ic.column_id = c.column_id AND i.is_unique = 1) THEN 'UNI' \
                         WHEN EXISTS (SELECT 1 FROM sys.index_columns ic WHERE ic.object_id = c.object_id AND ic.column_id = c.column_id) THEN 'MUL' \
                         ELSE NULL END AS key_kind, \
                    CAST(ep.value AS NVARCHAR(4000)) AS comment \
             FROM sys.columns c \
             JOIN sys.types t ON t.user_type_id = c.user_type_id \
             LEFT JOIN sys.extended_properties ep ON ep.major_id = c.object_id AND ep.minor_id = c.column_id AND ep.name = 'MS_Description' \
             WHERE c.object_id = OBJECT_ID({}) \
             ORDER BY c.column_id",
            self.dialect.quote_str(&format!("{}.{}", self.dialect.quote_ident(schema), self.dialect.quote_ident(table)))
        );
        let rows = c.simple_query(sql).await.map_err(map_err)?.into_first_result().await.map_err(map_err)?;
        Ok(rows
            .iter()
            .map(|r| {
                let base = r.get::<&str, _>(1).unwrap_or_default();
                let max_len = cell_i64(r.get_column_data(2).ok()).unwrap_or(0);
                let precision = cell_i64(r.get_column_data(3).ok()).unwrap_or(0);
                let scale = cell_i64(r.get_column_data(4).ok()).unwrap_or(0);
                let identity = r.get::<bool, _>(7).unwrap_or(false);
                let computed = r.get::<bool, _>(8).unwrap_or(false);
                let mut extra = Vec::new();
                if identity {
                    extra.push("identity");
                }
                if computed {
                    extra.push("computed");
                }
                ColumnInfo {
                    name: r.get::<&str, _>(0).unwrap_or_default().to_string(),
                    type_name: full_type_name(base, max_len, precision, scale),
                    nullable: r.get::<bool, _>(5).unwrap_or(true),
                    default: r.get::<&str, _>(6).map(|s| strip_outer_parens(s).to_string()),
                    key: r.get::<&str, _>(9).map(str::to_string),
                    extra: if extra.is_empty() { None } else { Some(extra.join(" ")) },
                    comment: r.get::<&str, _>(10).map(str::to_string),
                }
            })
            .collect())
    }

    pub async fn indexes(&self, schema: &str, table: &str) -> AppResult<Vec<IndexInfo>> {
        let mut c = self.conn().await?;
        let sql = format!(
            "SELECT i.name, i.is_unique, i.is_primary_key, i.type_desc, c.name AS col \
             FROM sys.indexes i \
             JOIN sys.index_columns ic ON ic.object_id = i.object_id AND ic.index_id = i.index_id \
             JOIN sys.columns c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
             WHERE i.object_id = OBJECT_ID({}) AND i.name IS NOT NULL AND ic.is_included_column = 0 \
             ORDER BY i.is_primary_key DESC, i.name, ic.key_ordinal",
            self.dialect.quote_str(&format!("{}.{}", self.dialect.quote_ident(schema), self.dialect.quote_ident(table)))
        );
        let rows = c.simple_query(sql).await.map_err(map_err)?.into_first_result().await.map_err(map_err)?;
        let mut out: Vec<IndexInfo> = Vec::new();
        for r in &rows {
            let name = r.get::<&str, _>(0).unwrap_or_default().to_string();
            let col = r.get::<&str, _>(4).unwrap_or_default().to_string();
            if let Some(ix) = out.iter_mut().find(|i| i.name == name) {
                ix.columns.push(col);
            } else {
                let primary = r.get::<bool, _>(2).unwrap_or(false);
                out.push(IndexInfo {
                    name,
                    unique: r.get::<bool, _>(1).unwrap_or(false),
                    kind: if primary { "primary".into() } else { r.get::<&str, _>(3).unwrap_or("INDEX").to_ascii_lowercase() },
                    columns: vec![col],
                });
            }
        }
        Ok(out)
    }

    /// SQL Server 没有 SHOW CREATE TABLE：视图用 OBJECT_DEFINITION，表由目录拼
    pub async fn ddl(&self, schema: &str, table: &str) -> AppResult<String> {
        let qualified = self.dialect.qualified(schema, table);
        {
            let mut c = self.conn().await?;
            let sql = format!("SELECT OBJECT_DEFINITION(OBJECT_ID({}))", self.dialect.quote_str(&qualified));
            let row = c.simple_query(sql).await.map_err(map_err)?.into_row().await.map_err(map_err)?;
            if let Some(def) = row.and_then(|r| r.get::<&str, _>(0).map(str::to_string)) {
                return Ok(def);
            }
        }
        let cols = self.columns(schema, table).await?;
        if cols.is_empty() {
            return Err(AppError::NotFound(format!("表 {qualified} 不存在")));
        }
        let idx = self.indexes(schema, table).await?;
        let mut lines: Vec<String> = cols
            .iter()
            .map(|c| {
                let mut s = format!("  {} {}", self.dialect.quote_ident(&c.name), c.type_name);
                if c.extra.as_deref().is_some_and(|e| e.contains("identity")) {
                    s.push_str(" IDENTITY(1,1)");
                }
                s.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
                if let Some(d) = &c.default {
                    s.push_str(&format!(" DEFAULT ({d})"));
                }
                s
            })
            .collect();
        for i in &idx {
            let cols_sql = i.columns.iter().map(|c| self.dialect.quote_ident(c)).collect::<Vec<_>>().join(", ");
            if i.kind == "primary" {
                lines.push(format!("  CONSTRAINT {} PRIMARY KEY ({cols_sql})", self.dialect.quote_ident(&i.name)));
            }
        }
        let mut ddl = format!("CREATE TABLE {qualified} (\n{}\n);", lines.join(",\n"));
        for i in idx.iter().filter(|i| i.kind != "primary") {
            let cols_sql = i.columns.iter().map(|c| self.dialect.quote_ident(c)).collect::<Vec<_>>().join(", ");
            ddl.push_str(&format!(
                "\nCREATE {}{}INDEX {} ON {qualified} ({cols_sql});",
                if i.unique { "UNIQUE " } else { "" },
                if i.kind == "clustered" { "CLUSTERED " } else { "" },
                self.dialect.quote_ident(&i.name)
            ));
        }
        Ok(ddl)
    }

    pub async fn execute(&self, sql: &str, _schema: Option<&str>, limit: usize) -> AppResult<ResultSet> {
        let mut c = self.conn().await?;
        let started = Instant::now();
        let r = run_query(&mut c, sql, limit).await;
        match r {
            Ok((columns, rows, truncated, affected)) => Ok(ResultSet {
                lost: false,
                statement: sql.to_string(),
                columns,
                rows,
                truncated,
                affected,
                elapsed_ms: started.elapsed().as_millis() as u64,
                error: None,
            }),
            Err(e) => {
                // 被 KILL / 断线：下次重连
                if matches!(e, AppError::Ssh(_)) {
                    self.dead.store(true, Ordering::SeqCst);
                    return Err(AppError::Cancelled);
                }
                Err(e)
            }
        }
    }

    /// 把一条查询的全部行读出来，一批一批交给 `on_rows`（不整个放进内存；转储用）。
    /// `on_rows` 出错（比如取消）之后不再交行，但要把剩下的读完再返回：TDS 的结果流不能半路丢下
    pub async fn stream(&self, sql: &str, batch: usize, on_rows: super::RowSink<'_>) -> AppResult<u64> {
        let mut c = self.conn().await?;
        let mut columns: Vec<Column> = Vec::new();
        let mut buf: Vec<Vec<J>> = Vec::with_capacity(batch);
        let mut total = 0u64;
        let mut stop: Option<AppError> = None;
        let mut stream = c.simple_query(sql).await.map_err(map_err)?;
        while let Some(item) = stream.next().await {
            match item.map_err(map_err)? {
                QueryItem::Metadata(meta) => {
                    if columns.is_empty() {
                        columns = meta.columns().iter().map(column_meta).collect();
                    }
                }
                QueryItem::Row(row) => {
                    if stop.is_some() {
                        continue;
                    }
                    buf.push(row.cells().map(|(_, d)| cell_json(d)).collect());
                    total += 1;
                    if buf.len() >= batch
                        && let Err(e) = on_rows(&columns, std::mem::take(&mut buf))
                    {
                        stop = Some(e);
                    }
                }
            }
        }
        drop(stream);
        if let Some(e) = stop {
            return Err(e);
        }
        if !buf.is_empty() {
            on_rows(&columns, buf)?;
        }
        Ok(total)
    }

    pub async fn cancel(&self) -> AppResult<bool> {
        // 主连接被查询占着：另开一条发 KILL。KILL 会结束整个会话，execute 那边收到断线后标记重连
        let spid = self.spid.load(Ordering::SeqCst);
        if spid <= 0 {
            return Ok(false);
        }
        let mut k = open(&self.params).await?;
        let r = k.simple_query(format!("KILL {spid}")).await;
        match r {
            Ok(stream) => {
                let _ = stream.into_results().await;
                self.dead.store(true, Ordering::SeqCst);
                Ok(true)
            }
            Err(e) => Err(map_err(e)),
        }
    }

    pub async fn close(self) {
        let c = self.conn.into_inner();
        let _ = c.close().await;
    }
}

/// 系统 schema（对象树里灰显）
const SYSTEM_SCHEMAS: &[&str] = &["sys", "INFORMATION_SCHEMA", "guest"];

/// 连接后取 @@SPID、产品名、版本；major 用来决定分页写法
async fn session_info(c: &mut Conn) -> AppResult<(i32, String, String, u32)> {
    let row = c
        .simple_query("SELECT @@SPID, CAST(SERVERPROPERTY('ProductVersion') AS NVARCHAR(64)), CAST(SERVERPROPERTY('Edition') AS NVARCHAR(128)), CAST(SERVERPROPERTY('EngineEdition') AS INT)")
        .await
        .map_err(map_err)?
        .into_row()
        .await
        .map_err(map_err)?
        .ok_or_else(|| AppError::Sql("无法读取服务器信息".into()))?;
    let spid = cell_i64(row.get_column_data(0).ok()).unwrap_or(0) as i32;
    let version = row.get::<&str, _>(1).unwrap_or("").to_string();
    let edition = row.get::<&str, _>(2).unwrap_or("").to_string();
    let engine = cell_i64(row.get_column_data(3).ok()).unwrap_or(0);
    let major: u32 = version.split('.').next().and_then(|s| s.parse().ok()).unwrap_or(0);
    // EngineEdition 5 = Azure SQL Database，8 = Azure SQL Managed Instance，9 = Azure SQL Edge
    let product = match engine {
        5 => "Azure SQL Database".to_string(),
        8 => "Azure SQL Managed Instance".to_string(),
        9 => "Azure SQL Edge".to_string(),
        _ => "SQL Server".to_string(),
    };
    let version = if edition.is_empty() { version } else { format!("{version} ({edition})") };
    Ok((spid, product, version, major))
}

/// 跑一条用户 SQL：第一个结果集取到 limit 行；流必须读完（TDS 不能半途丢）
async fn run_query(c: &mut Conn, sql: &str, limit: usize) -> AppResult<(Vec<Column>, Vec<Vec<J>>, bool, Option<u64>)> {
    let mut columns: Vec<Column> = Vec::new();
    let mut rows: Vec<Vec<J>> = Vec::new();
    let mut truncated = false;
    let mut first_set_done = false;
    let mut stream = c.simple_query(sql).await.map_err(map_err)?;
    while let Some(item) = stream.next().await {
        match item.map_err(map_err)? {
            QueryItem::Metadata(meta) => {
                if columns.is_empty() && !first_set_done {
                    columns = meta.columns().iter().map(column_meta).collect();
                } else {
                    // 第二个结果集开始：只取第一个，后面的读掉
                    first_set_done = true;
                }
            }
            QueryItem::Row(row) => {
                if first_set_done {
                    continue;
                }
                if rows.len() >= limit {
                    truncated = true;
                    continue;
                }
                rows.push(row.cells().map(|(_, d)| cell_json(d)).collect());
            }
        }
    }
    drop(stream);
    if columns.is_empty() {
        // 没有结果集：DML / DDL。tiberius 的 simple_query 不回传 DONE 行数，再用 @@ROWCOUNT 取
        let row = c.simple_query("SELECT @@ROWCOUNT").await.map_err(map_err)?.into_row().await.map_err(map_err)?;
        let affected = row.and_then(|r| cell_i64(r.get_column_data(0).ok())).map(|v| v.max(0) as u64);
        return Ok((columns, rows, false, affected));
    }
    Ok((columns, rows, truncated, None))
}

fn column_meta(c: &tiberius::Column) -> Column {
    let type_name = type_name(c.column_type());
    Column { numeric: is_numeric(c.column_type()), name: c.name().to_string(), type_name }
}

fn is_numeric(t: ColumnType) -> bool {
    use ColumnType::*;
    matches!(t, Bit | Int1 | Int2 | Int4 | Int8 | Float4 | Float8 | Money | Money4 | Intn | Bitn | Decimaln | Numericn | Floatn)
}

fn type_name(t: ColumnType) -> String {
    use ColumnType::*;
    match t {
        Null => "null",
        Bit | Bitn => "bit",
        Int1 => "tinyint",
        Int2 => "smallint",
        Int4 => "int",
        Int8 => "bigint",
        Intn => "int",
        Datetime4 => "smalldatetime",
        Datetime | Datetimen => "datetime",
        Float4 => "real",
        Float8 | Floatn => "float",
        Money => "money",
        Money4 => "smallmoney",
        Guid => "uniqueidentifier",
        Decimaln => "decimal",
        Numericn => "numeric",
        Daten => "date",
        Timen => "time",
        Datetime2 => "datetime2",
        DatetimeOffsetn => "datetimeoffset",
        BigVarBin => "varbinary",
        BigVarChar => "varchar",
        BigBinary => "binary",
        BigChar => "char",
        NVarchar => "nvarchar",
        NChar => "nchar",
        Xml => "xml",
        Udt => "udt",
        Text => "text",
        Image => "image",
        NText => "ntext",
        SSVariant => "sql_variant",
    }
    .to_string()
}

/// sys.types 的基础名 + 长度 / 精度拼成完整类型名（和 SSMS 展示一致）
fn full_type_name(base: &str, max_len: i64, precision: i64, scale: i64) -> String {
    match base {
        "varchar" | "char" | "varbinary" | "binary" => {
            if max_len < 0 {
                format!("{base}(max)")
            } else {
                format!("{base}({max_len})")
            }
        }
        "nvarchar" | "nchar" => {
            if max_len < 0 {
                format!("{base}(max)")
            } else {
                format!("{base}({})", max_len / 2)
            }
        }
        "decimal" | "numeric" => format!("{base}({precision},{scale})"),
        "datetime2" | "time" | "datetimeoffset" => format!("{base}({scale})"),
        "float" if precision != 53 => format!("float({precision})"),
        _ => base.to_string(),
    }
}

fn cell_i64(d: Option<&ColumnData<'static>>) -> Option<i64> {
    match d? {
        ColumnData::U8(v) => v.map(i64::from),
        ColumnData::I16(v) => v.map(i64::from),
        ColumnData::I32(v) => v.map(i64::from),
        ColumnData::I64(v) => *v,
        ColumnData::F64(v) => v.map(|f| f as i64),
        ColumnData::Numeric(v) => v.map(|n| n.int_part() as i64),
        _ => None,
    }
}

/// 值 → JSON：64 位整数和 decimal 走字符串避免前端精度丢失；二进制 `{"$hex"}`；日期自己格式化（不引 chrono）
fn cell_json(d: &ColumnData<'static>) -> J {
    match d {
        ColumnData::U8(v) => v.map_or(J::Null, J::from),
        ColumnData::I16(v) => v.map_or(J::Null, J::from),
        ColumnData::I32(v) => v.map_or(J::Null, J::from),
        ColumnData::I64(v) => v.map_or(J::Null, |i| J::String(i.to_string())),
        ColumnData::F32(v) => v.map_or(J::Null, |f| serde_json::Number::from_f64(f as f64).map_or(J::String(f.to_string()), J::Number)),
        ColumnData::F64(v) => v.map_or(J::Null, |f| serde_json::Number::from_f64(f).map_or(J::String(f.to_string()), J::Number)),
        ColumnData::Bit(v) => v.map_or(J::Null, J::Bool),
        ColumnData::String(v) => v.as_ref().map_or(J::Null, |s| J::String(s.to_string())),
        ColumnData::Guid(v) => v.map_or(J::Null, |g| J::String(g.to_string().to_ascii_uppercase())),
        ColumnData::Binary(v) => v.as_ref().map_or(J::Null, |b| serde_json::json!({ "$hex": hex::encode(b) })),
        ColumnData::Numeric(v) => v.map_or(J::Null, |n| J::String(numeric_str(n))),
        ColumnData::Xml(v) => v.as_ref().map_or(J::Null, |x| J::String(x.to_string())),
        ColumnData::DateTime(v) => v.map_or(J::Null, |dt| {
            // days 自 1900-01-01，1/300 秒
            let (y, m, d) = civil_from_days(i64::from(dt.days()) + DAYS_1900);
            let total_ms = (dt.seconds_fragments() as u64 * 1000) / 300;
            J::String(format!("{y:04}-{m:02}-{d:02} {}", hms(total_ms * 1_000_000, 3)))
        }),
        ColumnData::SmallDateTime(v) => v.map_or(J::Null, |dt| {
            let (y, m, d) = civil_from_days(i64::from(dt.days()) + DAYS_1900);
            let mins = dt.seconds_fragments() as u64;
            J::String(format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:00", mins / 60, mins % 60))
        }),
        ColumnData::Date(v) => v.map_or(J::Null, |dt| {
            // days 自 0001-01-01
            let (y, m, d) = civil_from_days(i64::from(dt.days()) + DAYS_0001);
            J::String(format!("{y:04}-{m:02}-{d:02}"))
        }),
        ColumnData::Time(v) => v.map_or(J::Null, |t| J::String(hms(nanos(t.increments(), t.scale()), t.scale() as usize))),
        ColumnData::DateTime2(v) => v.map_or(J::Null, |dt| {
            let (y, m, d) = civil_from_days(i64::from(dt.date().days()) + DAYS_0001);
            let t = dt.time();
            J::String(format!("{y:04}-{m:02}-{d:02} {}", hms(nanos(t.increments(), t.scale()), t.scale() as usize)))
        }),
        ColumnData::DateTimeOffset(v) => v.map_or(J::Null, |dto| {
            let dt = dto.datetime2();
            let (y, m, d) = civil_from_days(i64::from(dt.date().days()) + DAYS_0001);
            let t = dt.time();
            let off = dto.offset();
            let sign = if off < 0 { '-' } else { '+' };
            let off = off.unsigned_abs();
            J::String(format!(
                "{y:04}-{m:02}-{d:02} {} {sign}{:02}:{:02}",
                hms(nanos(t.increments(), t.scale()), t.scale() as usize),
                off / 60,
                off % 60
            ))
        }),
    }
}

/// decimal：整数部分 + 按 scale 补零的小数部分，不经过 f64
fn numeric_str(n: tiberius::numeric::Numeric) -> String {
    let scale = n.scale() as u32;
    let value = n.value();
    if scale == 0 {
        return value.to_string();
    }
    let p = 10i128.pow(scale);
    let int = value / p;
    let frac = (value % p).unsigned_abs();
    let sign = if value < 0 && int == 0 { "-" } else { "" };
    format!("{sign}{int}.{frac:0width$}", width = scale as usize)
}

/// 0001-01-01 和 1900-01-01 相对 1970-01-01 的天数
const DAYS_0001: i64 = -719_162;
const DAYS_1900: i64 = -25_567;

/// 自 1970-01-01 的天数 → (年, 月, 日)（Howard Hinnant 的 civil_from_days）
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn nanos(increments: u64, scale: u8) -> u64 {
    increments.saturating_mul(10u64.pow(9u32.saturating_sub(scale as u32)))
}

/// 自午夜的纳秒 → HH:MM:SS[.fff]，小数位数按列的 scale
fn hms(ns: u64, scale: usize) -> String {
    let secs = ns / 1_000_000_000;
    let frac = ns % 1_000_000_000;
    let base = format!("{:02}:{:02}:{:02}", secs / 3600, (secs / 60) % 60, secs % 60);
    if scale == 0 {
        base
    } else {
        let digits = format!("{frac:09}");
        format!("{base}.{}", &digits[..scale.min(9)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_values_lose_only_their_wrapping_parentheses() {
        for (stored, shown) in [
            ("((0))", "0"),
            ("(getdate())", "getdate()"),
            ("(newid())", "newid()"),
            ("(N'x')", "N'x'"),
            ("('a)b')", "'a)b'"),
            ("(')')", "')'"),
            ("((1)+(2))", "(1)+(2)"),
            ("(CONVERT([int],(0)))", "CONVERT([int],(0))"),
            ("([dbo].[f]((1)))", "[dbo].[f]((1))"),
            ("('it''s (ok)')", "'it''s (ok)'"),
            ("( (3) )", "3"),
            ("", ""),
            ("getdate()", "getdate()"),
            // 不成对的不动
            ("(1", "(1"),
            ("1)", "1)"),
        ] {
            assert_eq!(strip_outer_parens(stored), shown, "{stored}");
        }
    }

    #[test]
    fn dialect_quotes_and_paging() {
        let d = MssqlDialect { major: 15 };
        assert_eq!(d.quote_ident("a]b"), "[a]]b]");
        assert_eq!(d.quote_str("it's"), "N'it''s'");
        assert!(d.is_numeric_type("decimal(10,2)"));
        assert!(d.is_numeric_type("bigint"));
        assert!(!d.is_numeric_type("nvarchar(50)"));
        assert_eq!(
            d.page_sql("SELECT * FROM [dbo].[t]", Some(&Sort { column: "id".into(), desc: true }), 50, 100),
            "SELECT * FROM [dbo].[t] ORDER BY [id] DESC OFFSET 100 ROWS FETCH NEXT 50 ROWS ONLY"
        );
        assert_eq!(d.page_sql("SELECT * FROM [dbo].[t]", None, 10, 0), "SELECT * FROM [dbo].[t] ORDER BY (SELECT NULL) OFFSET 0 ROWS FETCH NEXT 10 ROWS ONLY");
        let old = MssqlDialect { major: 10 };
        let sql = old.page_sql("SELECT * FROM [dbo].[t] WHERE [a] = 1", None, 10, 20);
        assert!(sql.contains("ROW_NUMBER() OVER (ORDER BY (SELECT NULL))"), "{sql}");
        assert!(sql.contains("__qimen_rn > 20 AND __qimen_rn <= 30"), "{sql}");
    }

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(DAYS_1900), (1900, 1, 1));
        assert_eq!(civil_from_days(DAYS_0001), (1, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
        assert_eq!(hms(0, 0), "00:00:00");
        assert_eq!(hms(3_661_500_000_000, 3), "01:01:01.500");
        assert_eq!(hms(nanos(123_456_789, 7), 7), "00:00:12.3456789");
    }

    #[test]
    fn numerics() {
        use tiberius::numeric::Numeric;
        assert_eq!(numeric_str(Numeric::new_with_scale(12345, 2)), "123.45");
        assert_eq!(numeric_str(Numeric::new_with_scale(-5, 2)), "-0.05");
        assert_eq!(numeric_str(Numeric::new_with_scale(-12345, 2)), "-123.45");
        assert_eq!(numeric_str(Numeric::new_with_scale(7, 0)), "7");
        assert_eq!(numeric_str(Numeric::new_with_scale(100, 2)), "1.00");
    }

    #[test]
    fn type_names() {
        assert_eq!(full_type_name("nvarchar", -1, 0, 0), "nvarchar(max)");
        assert_eq!(full_type_name("nvarchar", 100, 0, 0), "nvarchar(50)");
        assert_eq!(full_type_name("varchar", 20, 0, 0), "varchar(20)");
        assert_eq!(full_type_name("decimal", 9, 10, 2), "decimal(10,2)");
        assert_eq!(full_type_name("datetime2", 8, 27, 7), "datetime2(7)");
        assert_eq!(full_type_name("int", 4, 10, 0), "int");
    }

    #[test]
    fn cells() {
        assert_eq!(cell_json(&ColumnData::I64(Some(9_007_199_254_740_993))), J::String("9007199254740993".into()));
        assert_eq!(cell_json(&ColumnData::I32(Some(7))), serde_json::json!(7));
        assert_eq!(cell_json(&ColumnData::Bit(Some(true))), J::Bool(true));
        assert_eq!(cell_json(&ColumnData::String(None)), J::Null);
        assert_eq!(cell_json(&ColumnData::Binary(Some(vec![0xde, 0xad].into()))), serde_json::json!({ "$hex": "deadbeef"[..4] }));
        let dt = tiberius::time::DateTime::new(0, 300 * 90); // 1900-01-01 00:01:30
        assert_eq!(cell_json(&ColumnData::DateTime(Some(dt))), J::String("1900-01-01 00:01:30.000".into()));
        let d = tiberius::time::Date::new(738_885); // 2024-01-01
        assert_eq!(cell_json(&ColumnData::Date(Some(d))), J::String("2024-01-01".into()));
    }
}
