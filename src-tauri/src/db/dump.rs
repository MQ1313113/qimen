//! 转储 SQL 文件：把一个库（或其中几张表）的结构和数据写成一个 .sql 文件（Navicat 的「转储 SQL 文件」）。
//! 写出来的文件用「运行 SQL 文件」（[`super::sqlfile`]）能原样导回去，也能给各库自己的命令行工具用。
//!
//! 几条共同的规矩：
//! - 数据不整个读进内存：每张表一条 SELECT，边读边写（MySQL / PostgreSQL / SQLite / ClickHouse / SQL Server 都是流式的）。
//! - 多行拼成一条 INSERT（每条最多 [`ROWS_PER_INSERT`] 行 / [`BYTES_PER_INSERT`] 字节）：导回去时快得多，
//!   又不会超过服务器对单条语句大小的限制。INSERT 都带列名，生成列 / 计算列不在里面。
//! - 先写 `<目标>.qimen-part`，全部写完才改名成目标文件；失败或取消就删掉，不留半截文件。
//! - 转储期间独占这条连接（界面上别的查询等它做完），会话里临时改过的设置做完都放回去。
//!
//! 各库不一样的地方见各自的函数。SQL Server 的那一段没有在真实服务器上跑过（本机没有），文件里和结果里都会说明。

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value as J;

use super::clickhouse::{ChDriver, values_row_text};
use super::edit;
use super::mssql::MssqlDriver;
use super::mysql::MysqlDriver;
use super::pg::PgDriver;
use super::sqlite::SqliteDriver;
use super::{Column, ColumnInfo, DbManager, Dialect, Driver, JobProgress};
use crate::error::{AppError, AppResult};

/// 一条 INSERT 最多带多少行（SQL Server 一条最多 1000 行）
const ROWS_PER_INSERT: usize = 500;
/// 一条 INSERT 最多多大（MySQL 5.5 / 5.6 默认的 max_allowed_packet 是 1MB）
const BYTES_PER_INSERT: usize = 512 * 1024;
/// ClickHouse 每条 INSERT 生成一个数据片段，批越大越好
const CH_ROWS_PER_INSERT: usize = 10_000;
const CH_BYTES_PER_INSERT: usize = 4 * 1024 * 1024;
/// 流式读取时一次交过来多少行
const READ_BATCH: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Content {
    /// 结构和数据
    #[default]
    All,
    /// 仅结构
    Structure,
    /// 仅数据
    Data,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DumpOptions {
    #[serde(default)]
    pub content: Content,
    /// 只转储这几张表 / 视图；不给 = 整个库（连同视图、存储过程、函数、触发器、事件）
    #[serde(default)]
    pub tables: Option<Vec<String>>,
    /// 建之前先写 DROP … IF EXISTS（导回去时覆盖同名的表）
    #[serde(default = "yes")]
    pub drop_first: bool,
    /// MySQL：去掉视图 / 存储过程 / 触发器 / 事件定义里的 DEFINER。
    /// 留着的话，导入到没有那个账号的服务器上会建不了、或者建了用不了
    #[serde(default = "yes")]
    pub strip_definer: bool,
}

impl Default for DumpOptions {
    fn default() -> Self {
        Self { content: Content::All, tables: None, drop_first: true, strip_definer: true }
    }
}

impl DumpOptions {
    fn structure(&self) -> bool {
        self.content != Content::Data
    }
    fn data(&self) -> bool {
        self.content != Content::Structure
    }
    fn whole(&self) -> bool {
        self.tables.is_none()
    }
    fn wants(&self, name: &str) -> bool {
        self.tables.as_ref().is_none_or(|l| l.iter().any(|x| x == name))
    }
    /// 点名要的表 / 视图都得在；`have` 是库里实际有的
    fn check_names(&self, schema: &str, have: &[&str]) -> AppResult<()> {
        for t in self.tables.iter().flatten() {
            if !have.contains(&t.as_str()) {
                return Err(AppError::NotFound(format!("表 {schema}.{t} 不存在（可能刚被删掉，刷新一下再试）")));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DumpSummary {
    pub path: String,
    pub tables: u64,
    pub views: u64,
    /// 存储过程、函数、触发器、事件、序列、类型这些「别的对象」一共多少个
    pub routines: u64,
    pub rows: u64,
    pub bytes: u64,
    pub elapsed_ms: u64,
    /// 要让用户知道的事（哪些东西没有导出、为什么）
    pub notes: Vec<String>,
}

// ---------------- 写文件 ----------------

struct Ctx<'a> {
    w: BufWriter<File>,
    cancel: &'a AtomicBool,
    progress: &'a (dyn Fn(JobProgress) + Send + Sync),
    sum: DumpSummary,
    done: u64,
    total: u64,
    label: Option<String>,
    last_report: Instant,
}

impl Ctx<'_> {
    fn check(&self) -> AppResult<()> {
        if self.cancel.load(Ordering::Relaxed) { Err(AppError::Cancelled) } else { Ok(()) }
    }
    fn put(&mut self, s: &str) -> AppResult<()> {
        self.w.write_all(s.as_bytes())?;
        Ok(())
    }
    fn line(&mut self, s: &str) -> AppResult<()> {
        self.put(s)?;
        self.put("\n")
    }
    /// 一条语句：保证以分号结尾
    fn stmt(&mut self, s: &str) -> AppResult<()> {
        self.put(s.trim_end().trim_end_matches(';'))?;
        self.put(";\n")
    }
    fn banner(&mut self, title: &str) -> AppResult<()> {
        self.put(&banner_text(title))
    }
    fn note(&mut self, text: String) {
        if !self.sum.notes.contains(&text) {
            self.sum.notes.push(text);
        }
    }
    fn begin_table(&mut self, name: &str) -> AppResult<()> {
        self.check()?;
        self.label = Some(name.to_string());
        self.report(true);
        Ok(())
    }
    fn end_table(&mut self) {
        self.done += 1;
        self.sum.tables += 1;
        self.report(true);
    }
    fn report(&mut self, force: bool) {
        if force || self.last_report.elapsed() >= Duration::from_millis(200) {
            self.last_report = Instant::now();
            (self.progress)(JobProgress { rows: self.sum.rows, done: self.done, total: self.total, label: self.label.clone() });
        }
    }
}

/// 把一行一行的值拼成多行的 INSERT
struct Inserts {
    head: String,
    tail: &'static str,
    max_rows: usize,
    max_bytes: usize,
    n: usize,
    bytes: usize,
}

impl Inserts {
    fn new(head: String) -> Self {
        Self { head, tail: ";\n", max_rows: ROWS_PER_INSERT, max_bytes: BYTES_PER_INSERT, n: 0, bytes: 0 }
    }
    fn row(&mut self, c: &mut Ctx<'_>, tuple: &str) -> AppResult<()> {
        if self.n == 0 {
            c.put(&self.head)?;
            c.put("\n")?;
        } else {
            c.put(",\n")?;
        }
        c.put(tuple)?;
        self.n += 1;
        self.bytes += tuple.len();
        c.sum.rows += 1;
        if self.n >= self.max_rows || self.bytes >= self.max_bytes {
            self.end(c)?;
        }
        Ok(())
    }
    fn end(&mut self, c: &mut Ctx<'_>) -> AppResult<()> {
        if self.n > 0 {
            c.put(self.tail)?;
            self.n = 0;
            self.bytes = 0;
        }
        Ok(())
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".qimen-part");
    dest.with_file_name(name)
}

/// 现在的时间（UTC），写在文件开头
fn now_utc() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // 天数 → 年月日（Howard Hinnant 的算法）
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// 写进注释行里的文字：换行（和别的控制字符）换成空格。
///
/// 表名、库名是服务器上的人起的，名字里可以有换行。原样写进 `-- 表结构：名字` 的话，换行后面的那半截
/// 就不在注释里了——名字是「x⏎DROP TABLE users; --」的表会让转储出来的文件里多出一行真的 DROP，
/// 以后谁运行这个文件谁就执行了它（mysqldump 当年有过同样的毛病）
pub(super) fn one_line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn banner_text(title: &str) -> String {
    format!("\n-- ----------------------------\n-- {}\n-- ----------------------------\n", one_line(title))
}

fn header(c: &mut Ctx<'_>, server: &str, what: &str, opts: &DumpOptions) -> AppResult<()> {
    let content = match opts.content {
        Content::All => "结构和数据",
        Content::Structure => "仅结构",
        Content::Data => "仅数据",
    };
    let scope = match &opts.tables {
        None => "整个库".to_string(),
        Some(t) => format!("{} 张表 / 视图", t.len()),
    };
    c.put(&format!("-- Qimen 转储 SQL 文件\n-- 来源：{}（{}）\n-- 范围：{scope}，{content}\n-- 时间：{}\n\n", one_line(what), one_line(server), now_utc()))
}

fn opt(row: &[Option<String>], i: usize) -> Option<&str> {
    row.get(i).and_then(|v| v.as_deref())
}
fn txt(row: &[Option<String>], i: usize) -> &str {
    opt(row, i).unwrap_or("")
}

// ---------------- MySQL / MariaDB ----------------

static DEFINER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s+DEFINER\s*=\s*(?:`(?:[^`]|``)*`|'[^']*'|[\w.%-]+)\s*@\s*(?:`(?:[^`]|``)*`|'[^']*'|[\w.%-]+)|\s+DEFINER\s*=\s*CURRENT_USER(?:\(\))?").expect("regex"));

/// 去掉定义开头的 `DEFINER=…`（只去第一处：它总在 CREATE 那一行，正文里的不动）
fn strip_definer(sql: &str) -> String {
    DEFINER.replacen(sql, 1, "").into_owned()
}

/// MySQL 的字符串字面量。除了反斜杠和引号，换行、NUL、Ctrl-Z 也转义（和 mysqldump 一样）：
/// 文件用别的工具、在 Windows 上导入时不会被改动
fn mysql_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\0' => out.push_str("\\0"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{1a}' => out.push_str("\\Z"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

fn mysql_literal(v: &J, numeric: bool) -> String {
    match v {
        J::Null => "NULL".into(),
        J::Bool(b) => (if *b { "1" } else { "0" }).into(),
        J::Number(n) => n.to_string(),
        J::String(s) if numeric && edit::is_plain_number(s.trim()) => s.trim().to_string(),
        J::String(s) => mysql_quote(s),
        J::Object(o) => match o.get("$hex").and_then(|h| h.as_str()) {
            Some(h) if o.len() == 1 && h.len() % 2 == 0 && h.bytes().all(|c| c.is_ascii_hexdigit()) => format!("X'{h}'"),
            _ => mysql_quote(&v.to_string()),
        },
        other => mysql_quote(&other.to_string()),
    }
}

fn mysql_tuple(cols: &[Column], row: &[J]) -> String {
    let mut t = String::from("(");
    for (i, v) in row.iter().enumerate() {
        if i > 0 {
            t.push_str(", ");
        }
        t.push_str(&mysql_literal(v, cols.get(i).is_some_and(|c| c.numeric)));
    }
    t.push(')');
    t
}

fn mysql_generated(c: &ColumnInfo) -> bool {
    c.extra.as_deref().is_some_and(|e| {
        let e = e.to_ascii_uppercase();
        e.contains("GENERATED") || e == "VIRTUAL" || e == "PERSISTENT" || e == "STORED"
    })
}

/// 存储过程 / 函数 / 触发器 / 事件：正文里有分号，用 DELIMITER 包起来；建的时候用它原来的 sql_mode
fn mysql_routine(c: &mut Ctx<'_>, drop: Option<String>, sql_mode: &str, time_zone: Option<&str>, create: &str, strip: bool) -> AppResult<()> {
    if let Some(d) = drop {
        c.line(&d)?;
    }
    let mode_ok = sql_mode.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b',');
    if mode_ok {
        c.line(&format!("SET @QIMEN_SAVED_SQL_MODE = @@SQL_MODE, SQL_MODE = '{sql_mode}';"))?;
    }
    if let Some(tz) = time_zone {
        c.line(&format!("SET @QIMEN_SAVED_TIME_ZONE = @@TIME_ZONE, TIME_ZONE = {};", mysql_quote(tz)))?;
    }
    c.line("DELIMITER ;;")?;
    let body = if strip { strip_definer(create) } else { create.to_string() };
    c.line(&format!("{} ;;", body.trim_end().trim_end_matches(';')))?;
    c.line("DELIMITER ;")?;
    if time_zone.is_some() {
        c.line("SET TIME_ZONE = @QIMEN_SAVED_TIME_ZONE;")?;
    }
    if mode_ok {
        c.line("SET SQL_MODE = @QIMEN_SAVED_SQL_MODE;")?;
    }
    c.sum.routines += 1;
    Ok(())
}

async fn dump_mysql(d: &MysqlDriver, schema: &str, opts: &DumpOptions, c: &mut Ctx<'_>, server: &str) -> AppResult<()> {
    // 把会话切到这个库：SHOW CREATE VIEW 只对「当前库」里的表省掉库名前缀，文件才能导进别的库
    d.execute("SELECT 1", Some(schema), 1).await?;
    // 时间戳按 UTC 写出来（文件开头也会把导入的会话设成 UTC），两边时区不一样也不会差几个小时
    let tz_ok = d.execute("SET @QIMEN_DUMP_TZ = @@SESSION.time_zone", None, 1).await.is_ok() && d.execute("SET time_zone = '+00:00'", None, 1).await.is_ok();
    // 一致的快照：转储期间别人写进来的数据不会让几张表对不上（InnoDB）
    let _ = d.execute("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ", None, 1).await;
    let tx_ok = d.execute("START TRANSACTION /*!40100 WITH CONSISTENT SNAPSHOT */", None, 1).await.is_ok();
    let r = mysql_body(d, schema, opts, c, server, tz_ok).await;
    if tx_ok {
        let _ = d.execute("COMMIT", None, 1).await;
    }
    if tz_ok {
        let _ = d.execute("SET time_zone = @QIMEN_DUMP_TZ", None, 1).await;
    }
    r
}

async fn mysql_body(d: &MysqlDriver, schema: &str, opts: &DumpOptions, c: &mut Ctx<'_>, server: &str, tz_utc: bool) -> AppResult<()> {
    let dl = d.dialect();
    let q = |s: &str| dl.quote_ident(s);
    let lit = dl.quote_str(schema);
    let all = d.rows_text(&format!("SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = {lit} ORDER BY TABLE_NAME")).await?;
    opts.check_names(schema, &all.iter().map(|r| txt(r, 0)).collect::<Vec<_>>())?;
    let mut tables: Vec<(String, bool)> = Vec::new();
    let mut views: Vec<String> = Vec::new();
    for r in &all {
        let (name, kind) = (txt(r, 0).to_string(), txt(r, 1).to_ascii_uppercase());
        if !opts.wants(&name) {
            continue;
        }
        if kind.contains("VIEW") { views.push(name) } else { tables.push((name, kind == "SEQUENCE")) }
    }
    c.total = tables.len() as u64;

    header(c, server, &format!("数据库 {schema}"), opts)?;
    c.line("SET NAMES utf8mb4;")?;
    c.line("SET @OLD_FOREIGN_KEY_CHECKS = @@FOREIGN_KEY_CHECKS, FOREIGN_KEY_CHECKS = 0;")?;
    c.line("SET @OLD_UNIQUE_CHECKS = @@UNIQUE_CHECKS, UNIQUE_CHECKS = 0;")?;
    c.line("SET @OLD_SQL_MODE = @@SQL_MODE, SQL_MODE = 'NO_AUTO_VALUE_ON_ZERO';")?;
    if tz_utc {
        c.line("SET @OLD_TIME_ZONE = @@TIME_ZONE, TIME_ZONE = '+00:00';")?;
    }

    for (t, is_sequence) in &tables {
        c.begin_table(t)?;
        if opts.structure() {
            c.banner(&format!("表结构：{t}"))?;
            if opts.drop_first {
                c.line(&format!("DROP {} IF EXISTS {};", if *is_sequence { "SEQUENCE" } else { "TABLE" }, q(t)))?;
            }
            c.stmt(&d.ddl(schema, t).await?)?;
        }
        if opts.data() && !is_sequence {
            let cols = d.columns(schema, t).await?;
            let keep: Vec<String> = cols.iter().filter(|x| !mysql_generated(x)).map(|x| q(&x.name)).collect();
            if !keep.is_empty() {
                let list = keep.join(", ");
                c.banner(&format!("数据：{t}"))?;
                let mut ins = Inserts::new(format!("INSERT INTO {} ({list}) VALUES", q(t)));
                d.stream(&format!("SELECT {list} FROM {}", dl.qualified(schema, t)), None, READ_BATCH, &mut |cols: &[Column], rows: Vec<Vec<J>>| {
                    c.check()?;
                    for row in &rows {
                        ins.row(c, &mysql_tuple(cols, row))?;
                    }
                    c.report(false);
                    Ok(())
                })
                .await?;
                ins.end(c)?;
            }
        }
        c.end_table();
    }
    c.label = None;

    if opts.structure() {
        // 触发器放在数据后面：导回去灌数据的时候它们不会被触发
        let by_order = format!("SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {lit} ORDER BY EVENT_OBJECT_TABLE, EVENT_MANIPULATION, ACTION_TIMING, ACTION_ORDER, TRIGGER_NAME");
        let by_name = format!("SELECT TRIGGER_NAME, EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {lit} ORDER BY EVENT_OBJECT_TABLE, TRIGGER_NAME");
        let triggers = match d.rows_text(&by_order).await {
            Ok(r) => r,
            Err(_) => d.rows_text(&by_name).await.unwrap_or_default(),
        };
        let mut first = true;
        for r in triggers.iter().filter(|r| tables.iter().any(|(t, _)| t == txt(r, 1))) {
            c.check()?;
            let name = txt(r, 0);
            let rows = d.rows_text(&format!("SHOW CREATE TRIGGER {}", dl.qualified(schema, name))).await?;
            let Some(def) = rows.first().and_then(|x| opt(x, 2)) else {
                c.note(format!("触发器 {name} 没有导出：当前账号看不到它的定义（需要 TRIGGER 权限）"));
                continue;
            };
            if first {
                c.banner("触发器")?;
                first = false;
            }
            let mode = rows.first().map(|x| txt(x, 1).to_string()).unwrap_or_default();
            mysql_routine(c, opts.drop_first.then(|| format!("DROP TRIGGER IF EXISTS {};", q(name))), &mode, None, def, opts.strip_definer)?;
        }
    }
    if opts.structure() && opts.whole() {
        let events = d.rows_text(&format!("SELECT EVENT_NAME FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {lit} ORDER BY EVENT_NAME")).await.unwrap_or_default();
        let mut first = true;
        for r in &events {
            c.check()?;
            let name = txt(r, 0);
            let rows = d.rows_text(&format!("SHOW CREATE EVENT {}", dl.qualified(schema, name))).await?;
            let Some(def) = rows.first().and_then(|x| opt(x, 3)) else {
                c.note(format!("事件 {name} 没有导出：当前账号看不到它的定义（需要 EVENT 权限）"));
                continue;
            };
            if first {
                c.banner("事件")?;
                first = false;
            }
            let (mode, tz) = rows.first().map(|x| (txt(x, 1).to_string(), txt(x, 2).to_string())).unwrap_or_default();
            mysql_routine(c, opts.drop_first.then(|| format!("DROP EVENT IF EXISTS {};", q(name))), &mode, Some(&tz).filter(|z| !z.is_empty()).map(String::as_str), def, opts.strip_definer)?;
        }
        // 函数排在存储过程前面（过程里常调函数）；两者都在视图前面（视图里可能用到函数）
        let routines = d.rows_text(&format!("SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = {lit} ORDER BY ROUTINE_TYPE, ROUTINE_NAME")).await.unwrap_or_default();
        let mut first = true;
        for r in &routines {
            c.check()?;
            let (name, kind) = (txt(r, 0), txt(r, 1).to_ascii_uppercase());
            if kind != "FUNCTION" && kind != "PROCEDURE" {
                continue;
            }
            let label = if kind == "FUNCTION" { "函数" } else { "存储过程" };
            let rows = d.rows_text(&format!("SHOW CREATE {kind} {}", dl.qualified(schema, name))).await?;
            let Some(def) = rows.first().and_then(|x| opt(x, 2)) else {
                c.note(format!("{label} {name} 没有导出：当前账号看不到它的定义（要是它的创建者，或者有 SHOW_ROUTINE / 对 mysql.proc 的 SELECT 权限）"));
                continue;
            };
            if first {
                c.banner("函数和存储过程")?;
                first = false;
            }
            let mode = rows.first().map(|x| txt(x, 1).to_string()).unwrap_or_default();
            mysql_routine(c, opts.drop_first.then(|| format!("DROP {kind} IF EXISTS {};", q(name))), &mode, None, def, opts.strip_definer)?;
        }
    }
    if opts.structure() && !views.is_empty() {
        // 视图之间可能互相引用，谁先谁后不好排：先都建成同名的空壳，再一个个换成真的（mysqldump 也是这么做的）
        let shells = opts.drop_first && views.len() > 1;
        if shells {
            c.banner("视图（先占位，下面再换成真正的定义）")?;
            for v in &views {
                let cols = d.columns(schema, v).await?;
                let list = cols.iter().map(|x| format!("1 AS {}", q(&x.name))).collect::<Vec<_>>().join(", ");
                c.line(&format!("DROP VIEW IF EXISTS {};", q(v)))?;
                c.line(&format!("CREATE VIEW {} AS SELECT {list};", q(v)))?;
            }
        }
        c.banner("视图")?;
        for v in &views {
            c.check()?;
            if opts.drop_first {
                c.line(&format!("DROP VIEW IF EXISTS {};", q(v)))?;
            }
            let ddl = d.ddl(schema, v).await?;
            c.stmt(&if opts.strip_definer { strip_definer(&ddl) } else { ddl })?;
            c.sum.views += 1;
        }
    }

    c.put("\n")?;
    if tz_utc {
        c.line("SET TIME_ZONE = @OLD_TIME_ZONE;")?;
    }
    c.line("SET SQL_MODE = @OLD_SQL_MODE;")?;
    c.line("SET UNIQUE_CHECKS = @OLD_UNIQUE_CHECKS;")?;
    c.line("SET FOREIGN_KEY_CHECKS = @OLD_FOREIGN_KEY_CHECKS;")?;
    Ok(())
}

// ---------------- SQLite ----------------

async fn dump_sqlite(d: &SqliteDriver, opts: &DumpOptions, c: &mut Ctx<'_>, server: &str) -> AppResult<()> {
    let dl = d.dialect();
    let q = |s: &str| dl.quote_ident(s);
    // [类型, 名字, 所属的表, 建它的语句]，按创建的先后
    let objs = d.rows_text("SELECT type, name, tbl_name, sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%' ORDER BY rowid").await?;
    opts.check_names("main", &objs.iter().filter(|r| matches!(txt(r, 0), "table" | "view")).map(|r| txt(r, 1)).collect::<Vec<_>>())?;
    // 虚拟表（全文索引等）自己会建几张「影子表」，名字是「虚拟表名_xxx」：建虚拟表时它们跟着出来，不单独导
    let virtuals: Vec<&str> = objs.iter().filter(|r| txt(r, 0) == "table" && txt(r, 3).trim_start().to_ascii_uppercase().starts_with("CREATE VIRTUAL TABLE")).map(|r| txt(r, 1)).collect();
    let shadow = |name: &str| virtuals.iter().any(|v| name.len() > v.len() + 1 && name.starts_with(v) && name.as_bytes()[v.len()] == b'_');
    let tables: Vec<&Vec<Option<String>>> = objs.iter().filter(|r| txt(r, 0) == "table" && opts.wants(txt(r, 1)) && !shadow(txt(r, 1))).collect();
    let others: Vec<&Vec<Option<String>>> = objs
        .iter()
        .filter(|r| match txt(r, 0) {
            "view" => opts.wants(txt(r, 1)),
            "index" | "trigger" => tables.iter().any(|t| txt(t, 1) == txt(r, 2)) || (opts.whole() && !shadow(txt(r, 2))),
            _ => false,
        })
        .collect();
    c.total = tables.len() as u64;

    header(c, server, "SQLite 数据库", opts)?;
    c.line("PRAGMA foreign_keys=OFF;")?;
    c.line("BEGIN TRANSACTION;")?;
    for t in &tables {
        let name = txt(t, 1);
        c.begin_table(name)?;
        if opts.structure() {
            c.banner(&format!("表结构：{name}"))?;
            if opts.drop_first {
                c.line(&format!("DROP TABLE IF EXISTS {};", q(name)))?;
            }
            c.stmt(txt(t, 3))?;
        }
        if opts.data() {
            // table_xinfo 的最后一栏：0 普通列，1 虚拟表的隐藏列，2 / 3 生成列——只有普通列能插入
            let cols = d.rows_text(&format!("PRAGMA table_xinfo({})", q(name))).await?;
            let keep: Vec<String> = cols.iter().filter(|r| txt(r, 6) == "0").map(|r| q(txt(r, 1))).collect();
            if !keep.is_empty() {
                let list = keep.join(", ");
                c.banner(&format!("数据：{name}"))?;
                let mut ins = Inserts::new(format!("INSERT INTO {} ({list}) VALUES", q(name)));
                let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<String>>(4);
                let reader = d.stream_tuples(format!("SELECT {list} FROM {}", q(name)), READ_BATCH, tx);
                let mut failed: Option<AppError> = None;
                while let Some(rows) = rx.recv().await {
                    let wrote = (|| -> AppResult<()> {
                        c.check()?;
                        for row in &rows {
                            ins.row(c, row)?;
                        }
                        Ok(())
                    })();
                    if let Err(e) = wrote {
                        failed = Some(e);
                        break;
                    }
                    c.report(false);
                }
                // 不收了：读的那一头下一次送的时候就会停下
                drop(rx);
                let read = reader.await.map_err(|e| AppError::Internal(format!("读取任务异常结束：{e}")))?;
                if let Some(e) = failed {
                    return Err(e);
                }
                read?;
                ins.end(c)?;
            }
        }
        c.end_table();
    }
    c.label = None;
    if opts.data() && opts.whole() {
        // 自增列的计数器（建过 AUTOINCREMENT 的表才有这张表）
        if let Ok(seq) = d.rows_text("SELECT name, seq FROM sqlite_sequence ORDER BY name").await
            && !seq.is_empty()
        {
            c.banner("自增计数器")?;
            c.line("DELETE FROM sqlite_sequence;")?;
            for r in &seq {
                c.line(&format!("INSERT INTO sqlite_sequence (name, seq) VALUES ({}, {});", dl.quote_str(txt(r, 0)), txt(r, 1).parse::<i64>().unwrap_or(0)))?;
            }
        }
    }
    if opts.structure() && !others.is_empty() {
        c.banner("索引、触发器、视图")?;
        for o in &others {
            let (kind, name) = (txt(o, 0), txt(o, 1));
            if opts.drop_first {
                c.line(&format!("DROP {} IF EXISTS {};", kind.to_ascii_uppercase(), q(name)))?;
            }
            c.stmt(txt(o, 3))?;
            match kind {
                "view" => c.sum.views += 1,
                "trigger" => c.sum.routines += 1,
                _ => {}
            }
        }
    }
    c.line("COMMIT;")?;
    if !virtuals.is_empty() {
        c.note(format!("虚拟表（{}）的内部存储表没有单独导出：导回去时建虚拟表会自动重建它们，内容由虚拟表自己的数据还原", virtuals.join("、")));
    }
    Ok(())
}

// ---------------- ClickHouse ----------------

/// 数据就存在这张表自己身上的引擎。别的（视图、Distributed、Kafka、外部表…）只导结构
fn ch_holds_data(engine: &str) -> bool {
    engine.ends_with("MergeTree") || matches!(engine, "Memory" | "Log" | "TinyLog" | "StripeLog" | "EmbeddedRocksDB" | "KeeperMap")
}

async fn dump_ch(d: &ChDriver, schema: &str, opts: &DumpOptions, c: &mut Ctx<'_>, server: &str) -> AppResult<()> {
    let dl = d.dialect();
    let lit = dl.quote_str(schema);
    let with_uuid = format!("SELECT name, engine, toString(uuid) FROM system.tables WHERE database = {lit} AND NOT is_temporary ORDER BY name");
    let without = format!("SELECT name, engine, '' FROM system.tables WHERE database = {lit} AND NOT is_temporary ORDER BY name");
    let set = match d.execute(&with_uuid, None, usize::MAX).await {
        Ok(s) => s,
        Err(_) => d.execute(&without, None, usize::MAX).await?,
    };
    let s = |row: &[J], i: usize| row.get(i).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let all: Vec<(String, String, String)> = set.rows.iter().map(|r| (s(r, 0), s(r, 1), s(r, 2))).collect();
    opts.check_names(schema, &all.iter().map(|(n, _, _)| n.as_str()).collect::<Vec<_>>())?;
    let names: Vec<&str> = all.iter().map(|(n, _, _)| n.as_str()).collect();
    // 先后：普通表 → 建在别的表上面的（Distributed / Merge / Buffer）→ 字典 → 视图 → 物化视图
    let rank = |engine: &str| match engine {
        "Distributed" | "Merge" | "Buffer" => 1,
        "Dictionary" => 2,
        "View" | "LiveView" | "WindowView" => 3,
        "MaterializedView" => 4,
        _ => 0,
    };
    let mut list: Vec<&(String, String, String)> = all.iter().filter(|(n, _, _)| opts.wants(n) && !n.starts_with(".inner")).collect();
    list.sort_by_key(|(n, e, _)| (rank(e), n.clone()));
    c.total = list.len() as u64;

    header(c, server, &format!("数据库 {schema}"), opts)?;
    c.line(&format!("CREATE DATABASE IF NOT EXISTS {};", dl.quote_ident(schema)))?;
    let mut skipped: Vec<(String, String)> = Vec::new();
    for (name, engine, uuid) in list {
        c.begin_table(name)?;
        let qn = dl.qualified(schema, name);
        let is_view = rank(engine) >= 3;
        if opts.structure() {
            c.banner(&format!("{}：{name}", if engine == "Dictionary" { "字典" } else if is_view { "视图" } else { "表结构" }))?;
            if opts.drop_first {
                c.line(&format!("DROP {} IF EXISTS {qn};", if engine == "Dictionary" { "DICTIONARY" } else { "TABLE" }))?;
            }
            c.stmt(&d.ddl(schema, name).await?)?;
        }
        // 物化视图没有写 TO 的话，数据在它自己的内部表里：读、写都经过物化视图本身
        let own_inner = engine == "MaterializedView" && (names.contains(&format!(".inner.{name}").as_str()) || (!uuid.is_empty() && names.contains(&format!(".inner_id.{uuid}").as_str())));
        if opts.data() {
            if ch_holds_data(engine) || own_inner {
                let cols = d.columns(schema, name).await?;
                // MATERIALIZED / ALIAS / EPHEMERAL 的列是算出来的，不能插入
                let keep: Vec<String> = cols
                    .iter()
                    .filter(|x| !x.default.as_deref().is_some_and(|k| ["MATERIALIZED", "ALIAS", "EPHEMERAL"].iter().any(|p| k.starts_with(p))))
                    .map(|x| dl.quote_ident(&x.name))
                    .collect();
                if !keep.is_empty() {
                    let cols = keep.join(", ");
                    c.banner(&format!("数据：{name}"))?;
                    let mut ins = Inserts::new(format!("INSERT INTO {qn} ({cols}) VALUES"));
                    ins.max_rows = CH_ROWS_PER_INSERT;
                    ins.max_bytes = CH_BYTES_PER_INSERT;
                    let mut n = 0usize;
                    d.stream_values(&format!("SELECT {cols} FROM {qn} FORMAT Values"), None, &mut |row: &[u8]| {
                        n += 1;
                        if n.is_multiple_of(READ_BATCH) {
                            c.check()?;
                            c.report(false);
                        }
                        ins.row(c, &values_row_text(row))
                    })
                    .await?;
                    ins.end(c)?;
                }
            } else if engine != "View" && engine != "MaterializedView" && engine != "Dictionary" {
                skipped.push((engine.clone(), name.clone()));
            }
        }
        if is_view {
            c.done += 1;
            c.sum.views += 1;
            c.report(true);
        } else {
            c.end_table();
        }
    }
    c.label = None;
    skipped.sort();
    for engine in skipped.iter().map(|(e, _)| e.clone()).collect::<std::collections::BTreeSet<_>>() {
        let names: Vec<&str> = skipped.iter().filter(|(e, _)| *e == engine).map(|(_, n)| n.as_str()).collect();
        c.note(format!("引擎是 {engine} 的表只导出了结构，没有导数据（数据不存在这张表自己身上）：{}", names.join("、")));
    }
    Ok(())
}

// ---------------- PostgreSQL / 人大金仓 ----------------

fn pg_is_number_type(ty: &str) -> bool {
    let t = ty.trim().to_ascii_lowercase();
    !t.ends_with("[]") && ["smallint", "integer", "bigint", "numeric", "decimal", "real", "double precision", "oid"].iter().any(|p| t.starts_with(p))
}

/// 文本形式的值 → 字面量。数字原样、布尔写成 true / false，别的一律写成字符串（PostgreSQL 会按列的类型去解释）
fn pg_literal(dl: &dyn Dialect, v: Option<&str>, ty: &str) -> String {
    let Some(s) = v else { return "NULL".into() };
    if ty.eq_ignore_ascii_case("boolean") {
        match s {
            "t" => return "true".into(),
            "f" => return "false".into(),
            _ => {}
        }
    }
    if pg_is_number_type(ty) && edit::is_plain_number(s) {
        return s.to_string();
    }
    dl.quote_str(s)
}

struct PgTable {
    oid: String,
    name: String,
    /// r 普通表 / p 分区表（数据在各个分区里）
    kind: String,
    is_partition: bool,
    bound: Option<String>,
    parent: Option<String>,
    part_key: Option<String>,
    comment: Option<String>,
}

struct PgColumn {
    name: String,
    ty: String,
    not_null: bool,
    default: Option<String>,
    /// a = ALWAYS，d = BY DEFAULT，空 = 不是自增列
    identity: String,
    generated: bool,
    collation: Option<String>,
    comment: Option<String>,
    /// 自增列背后的序列：(序列的选项, 带模式名的序列名)
    identity_seq: Option<(String, String)>,
}

async fn pg_columns(d: &PgDriver, oid: &str) -> AppResult<Vec<PgColumn>> {
    let sql = |identity: &str, generated: &str, seq: &str| {
        format!(
            "SELECT a.attname, format_type(a.atttypid, a.atttypmod), a.attnotnull::text, pg_get_expr(ad.adbin, ad.adrelid), {identity}, {generated}, \
                    CASE WHEN a.attcollation <> t.typcollation THEN (SELECT quote_ident(cn.nspname) || '.' || quote_ident(co.collname) FROM pg_collation co JOIN pg_namespace cn ON cn.oid = co.collnamespace WHERE co.oid = a.attcollation) END, \
                    col_description(a.attrelid, a.attnum), {seq} \
             FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid LEFT JOIN pg_attrdef ad ON ad.adrelid = a.attrelid AND ad.adnum = a.attnum \
             WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum"
        )
    };
    let seq = "(SELECT 'INCREMENT BY ' || s.seqincrement || ' MINVALUE ' || s.seqmin || ' MAXVALUE ' || s.seqmax || ' START WITH ' || s.seqstart || ' CACHE ' || s.seqcache || CASE WHEN s.seqcycle THEN ' CYCLE' ELSE '' END \
               || '|' || quote_ident(sn.nspname) || '.' || quote_ident(sc.relname) \
               FROM pg_depend dp JOIN pg_sequence s ON s.seqrelid = dp.objid JOIN pg_class sc ON sc.oid = dp.objid JOIN pg_namespace sn ON sn.oid = sc.relnamespace \
               WHERE dp.classid = 'pg_class'::regclass AND dp.refobjid = a.attrelid AND dp.refobjsubid = a.attnum AND dp.deptype = 'i' LIMIT 1)";
    // 新的版本才有生成列（12）、自增列（10）：老服务器上这些列不存在，一级一级退
    let rows = match d.rows_text(&sql("a.attidentity::text", "a.attgenerated::text", seq)).await {
        Ok(r) => r,
        Err(_) => match d.rows_text(&sql("a.attidentity::text", "''", seq)).await {
            Ok(r) => r,
            Err(_) => d.rows_text(&sql("''", "''", "NULL")).await?,
        },
    };
    Ok(rows
        .iter()
        .map(|r| PgColumn {
            name: txt(r, 0).to_string(),
            ty: txt(r, 1).to_string(),
            not_null: txt(r, 2) == "true",
            default: opt(r, 3).map(str::to_string),
            identity: txt(r, 4).to_string(),
            generated: !txt(r, 5).is_empty(),
            collation: opt(r, 6).map(str::to_string),
            comment: opt(r, 7).map(str::to_string),
            identity_seq: opt(r, 8).and_then(|x| x.split_once('|')).map(|(a, b)| (a.to_string(), b.to_string())),
        })
        .collect())
}

async fn dump_pg(d: &PgDriver, schema: &str, opts: &DumpOptions, c: &mut Ctx<'_>, server: &str) -> AppResult<()> {
    // search_path 清空：系统函数吐出来的定义就都带着模式名。日期、浮点数、二进制用固定的写法，换一台服务器也读得回去
    for sql in ["SELECT pg_catalog.set_config('search_path', '', false)", "SET DateStyle = ISO", "SET IntervalStyle = postgres", "SET extra_float_digits = 3", "SET bytea_output = hex"] {
        let _ = d.rows_text(sql).await;
    }
    // 整个转储在同一个只读的快照里做（pg_dump 也是这样）。原来每条查询各看各的：转储期间别人改了数据的话，
    // 先读的表是改之前的、后读的表是改之后的——文件里的表互相对不上（子表里有了行，父表里还没有）
    let snapshot = d.rows_text("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await.is_ok();
    let r = pg_body(d, schema, opts, c, server).await;
    if snapshot {
        // 什么都没改，提交和回滚是一回事；中途出错 / 取消时事务已经作废，只能回滚
        let _ = d.rows_text(if r.is_ok() { "COMMIT" } else { "ROLLBACK" }).await;
    }
    for sql in ["RESET DateStyle", "RESET IntervalStyle", "RESET extra_float_digits", "RESET bytea_output", "RESET search_path"] {
        let _ = d.rows_text(sql).await;
    }
    d.forget_schema();
    r
}

async fn pg_body(d: &PgDriver, schema: &str, opts: &DumpOptions, c: &mut Ctx<'_>, server: &str) -> AppResult<()> {
    let dl = d.dialect();
    let q = |s: &str| dl.qualified(schema, s);
    let lit = dl.quote_str(schema);

    // ---- 有哪些表、视图 ----
    let full = format!(
        "SELECT c.oid::text, c.relname, c.relkind::text, c.relispartition::text, pg_get_expr(c.relpartbound, c.oid), \
                (SELECT quote_ident(pn.nspname) || '.' || quote_ident(pc.relname) FROM pg_inherits i JOIN pg_class pc ON pc.oid = i.inhparent JOIN pg_namespace pn ON pn.oid = pc.relnamespace WHERE i.inhrelid = c.oid LIMIT 1), \
                CASE WHEN c.relkind = 'p' THEN pg_get_partkeydef(c.oid) END, obj_description(c.oid, 'pg_class') \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {lit} AND c.relkind IN ('r','p') ORDER BY c.relispartition, c.relname"
    );
    let basic = format!(
        "SELECT c.oid::text, c.relname, 'r', 'false', NULL, NULL, NULL, obj_description(c.oid, 'pg_class') \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {lit} AND c.relkind = 'r' ORDER BY c.relname"
    );
    let rels = match d.rows_text(&full).await {
        Ok(r) => r,
        Err(_) => d.rows_text(&basic).await?,
    };
    let view_rows = d
        .rows_text(&format!(
            "SELECT c.oid::text, c.relname, c.relkind::text, pg_get_viewdef(c.oid), obj_description(c.oid, 'pg_class') \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {lit} AND c.relkind IN ('v','m') ORDER BY c.oid"
        ))
        .await?;
    opts.check_names(schema, &rels.iter().chain(view_rows.iter()).map(|r| txt(r, 1)).collect::<Vec<_>>())?;
    let tables: Vec<PgTable> = rels
        .iter()
        .filter(|r| opts.wants(txt(r, 1)))
        .map(|r| PgTable {
            oid: txt(r, 0).to_string(),
            name: txt(r, 1).to_string(),
            kind: txt(r, 2).to_string(),
            is_partition: txt(r, 3) == "true",
            bound: opt(r, 4).map(str::to_string),
            parent: opt(r, 5).map(str::to_string),
            part_key: opt(r, 6).map(str::to_string),
            comment: opt(r, 7).map(str::to_string),
        })
        .collect();
    let views: Vec<&Vec<Option<String>>> = view_rows.iter().filter(|r| opts.wants(txt(r, 1))).collect();
    c.total = tables.len() as u64;

    // ---- 序列（自增列自带的那种不算：建表时会自己出来）----
    // [名字, 类型, 起始, 步长, 最小, 最大, 缓存, 循环, 属于哪张表, 属于哪一列（带模式名）]
    let seqs = d
        .rows_text(&format!(
            "SELECT c.relname, format_type(s.seqtypid, NULL), s.seqstart::text, s.seqincrement::text, s.seqmin::text, s.seqmax::text, s.seqcache::text, s.seqcycle::text, \
                    (SELECT tc.relname FROM pg_depend dp JOIN pg_class tc ON tc.oid = dp.refobjid WHERE dp.classid = 'pg_class'::regclass AND dp.objid = c.oid AND dp.deptype = 'a' LIMIT 1), \
                    (SELECT quote_ident(tn.nspname) || '.' || quote_ident(tc.relname) || '.' || quote_ident(a.attname) FROM pg_depend dp JOIN pg_class tc ON tc.oid = dp.refobjid JOIN pg_namespace tn ON tn.oid = tc.relnamespace \
                       JOIN pg_attribute a ON a.attrelid = dp.refobjid AND a.attnum = dp.refobjsubid WHERE dp.classid = 'pg_class'::regclass AND dp.objid = c.oid AND dp.deptype = 'a' LIMIT 1) \
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_sequence s ON s.seqrelid = c.oid \
             WHERE n.nspname = {lit} AND c.relkind = 'S' \
               AND NOT EXISTS (SELECT 1 FROM pg_depend dp WHERE dp.classid = 'pg_class'::regclass AND dp.objid = c.oid AND dp.deptype = 'i') ORDER BY c.relname"
        ))
        .await;
    let seqs: Vec<Vec<Option<String>>> = match seqs {
        Ok(rows) => rows.into_iter().filter(|r| opts.whole() || opt(r, 8).is_some_and(|t| tables.iter().any(|x| x.name == t))).collect(),
        Err(e) => {
            c.note(format!("序列没有导出（这台服务器查不了 pg_sequence，多半是版本太老）：{e}"));
            Vec::new()
        }
    };

    // ---- 文件开头 ----
    header(c, server, &format!("模式 {schema}"), opts)?;
    c.line("SET client_encoding = 'UTF8';")?;
    c.line("SET standard_conforming_strings = on;")?;
    c.line("SET check_function_bodies = false;")?;
    c.line("SET client_min_messages = warning;")?;
    c.line(&format!("CREATE SCHEMA IF NOT EXISTS {};", dl.quote_ident(schema)))?;

    if opts.structure() && opts.drop_first {
        c.banner("先删掉同名的对象")?;
        // 不带 CASCADE。原来带着：这个文件范围之外还有东西依赖这些表的话（别的模式里的视图、别的表指过来的外键），
        // 导回原库时它们会被悄悄一起删掉，文件里又没有它们，导完就少了东西。
        // 现在遇到这种情况是在这里报错停下；整段放在一个事务里，有一个删不掉就一个都不删
        c.line("-- 范围之外还有东西依赖下面这些对象时（别的模式里的视图、别的表的外键），会在这里报错停下、一个都不删。")?;
        c.line("-- 用 psql 导入请加 -v ON_ERROR_STOP=1，不然它会不管这个报错接着往下执行。")?;
        c.line("START TRANSACTION;")?;
        for v in views.iter().rev() {
            c.line(&format!("DROP {} IF EXISTS {};", if txt(v, 2) == "m" { "MATERIALIZED VIEW" } else { "VIEW" }, q(txt(v, 1))))?;
        }
        // 表写在同一条 DROP 里：这几张表互相之间的外键不碍事（一条语句里一起删的对象之间的依赖不算），
        // 用不着知道谁指着谁、该先删哪张
        if !tables.is_empty() {
            c.line(&format!("DROP TABLE IF EXISTS {};", tables.iter().map(|t| q(&t.name)).collect::<Vec<_>>().join(", ")))?;
        }
        if !seqs.is_empty() {
            c.line(&format!("DROP SEQUENCE IF EXISTS {};", seqs.iter().map(|s| q(txt(s, 0))).collect::<Vec<_>>().join(", ")))?;
        }
        c.line("COMMIT;")?;
    }

    // ---- 类型、函数（整个模式时才带；它们得在表前面）----
    if opts.structure() && opts.whole() {
        let enums = d
            .rows_text(&format!(
                "SELECT t.typname, (SELECT string_agg(quote_literal(e.enumlabel), ', ' ORDER BY e.enumsortorder) FROM pg_enum e WHERE e.enumtypid = t.oid) \
                 FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace WHERE n.nspname = {lit} AND t.typtype = 'e' ORDER BY t.typname"
            ))
            .await
            .unwrap_or_default();
        if !enums.is_empty() {
            c.banner("枚举类型")?;
            for e in &enums {
                if opts.drop_first {
                    c.line(&format!("DROP TYPE IF EXISTS {};", q(txt(e, 0))))?;
                }
                c.line(&format!("CREATE TYPE {} AS ENUM ({});", q(txt(e, 0)), txt(e, 1)))?;
                c.sum.routines += 1;
            }
        }
        let other_types = d
            .rows_text(&format!(
                "SELECT t.typname FROM pg_type t JOIN pg_namespace n ON n.oid = t.typnamespace \
                 WHERE n.nspname = {lit} AND (t.typtype = 'd' OR (t.typtype = 'c' AND EXISTS (SELECT 1 FROM pg_class tc WHERE tc.oid = t.typrelid AND tc.relkind = 'c'))) ORDER BY t.typname"
            ))
            .await
            .unwrap_or_default();
        if !other_types.is_empty() {
            c.note(format!("域类型 / 组合类型没有导出，用到它们的表导回去之前要先手工建好：{}", other_types.iter().map(|r| txt(r, 0)).collect::<Vec<_>>().join("、")));
        }
        let funcs_new = format!(
            "SELECT pg_get_functiondef(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = {lit} AND p.prokind IN ('f','p') \
               AND NOT EXISTS (SELECT 1 FROM pg_depend dp WHERE dp.classid = 'pg_proc'::regclass AND dp.objid = p.oid AND dp.deptype = 'e') ORDER BY p.proname, p.oid"
        );
        let funcs_old = format!(
            "SELECT pg_get_functiondef(p.oid) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE n.nspname = {lit} AND NOT p.proisagg AND NOT p.proiswindow \
               AND NOT EXISTS (SELECT 1 FROM pg_depend dp WHERE dp.classid = 'pg_proc'::regclass AND dp.objid = p.oid AND dp.deptype = 'e') ORDER BY p.proname, p.oid"
        );
        let funcs = match d.rows_text(&funcs_new).await {
            Ok(r) => r,
            Err(_) => d.rows_text(&funcs_old).await.unwrap_or_default(),
        };
        if !funcs.is_empty() {
            c.banner("函数和存储过程")?;
            for f in &funcs {
                c.stmt(txt(f, 0))?;
                c.sum.routines += 1;
            }
        }
    }

    // ---- 序列 ----
    if opts.structure() && !seqs.is_empty() {
        c.banner("序列")?;
        for s in &seqs {
            c.line(&format!(
                "CREATE SEQUENCE {} AS {} INCREMENT BY {} MINVALUE {} MAXVALUE {} START WITH {} CACHE {}{};",
                q(txt(s, 0)),
                txt(s, 1),
                txt(s, 3),
                txt(s, 4),
                txt(s, 5),
                txt(s, 2),
                txt(s, 6),
                if txt(s, 7) == "true" { " CYCLE" } else { "" }
            ))?;
            c.sum.routines += 1;
        }
    }

    // ---- 表：结构 + 数据 ----
    let mut identity_seqs: Vec<String> = Vec::new();
    for t in &tables {
        c.begin_table(&t.name)?;
        let cols = pg_columns(d, &t.oid).await?;
        let qn = q(&t.name);
        if opts.structure() {
            c.banner(&format!("表结构：{}", t.name))?;
            match (&t.bound, &t.parent) {
                (Some(bound), Some(parent)) if t.is_partition => {
                    let key = t.part_key.as_ref().map(|k| format!(" PARTITION BY {k}")).unwrap_or_default();
                    c.line(&format!("CREATE TABLE {qn} PARTITION OF {parent} {bound}{key};"))?;
                }
                _ => {
                    if t.parent.is_some() {
                        c.note(format!("表 {} 是继承来的（INHERITS）：这里按一张独立的表导出，继承关系没有带上", t.name));
                    }
                    let lines: Vec<String> = cols
                        .iter()
                        .map(|col| {
                            let mut l = format!("  {} {}", dl.quote_ident(&col.name), col.ty);
                            if let Some(co) = &col.collation {
                                l.push_str(&format!(" COLLATE {co}"));
                            }
                            if col.generated {
                                l.push_str(&format!(" GENERATED ALWAYS AS ({}) STORED", col.default.as_deref().unwrap_or("NULL")));
                            } else if !col.identity.is_empty() {
                                let kind = if col.identity == "a" { "ALWAYS" } else { "BY DEFAULT" };
                                match &col.identity_seq {
                                    Some((o, name)) => l.push_str(&format!(" GENERATED {kind} AS IDENTITY (SEQUENCE NAME {name} {o})")),
                                    None => l.push_str(&format!(" GENERATED {kind} AS IDENTITY")),
                                }
                            } else if let Some(def) = &col.default {
                                l.push_str(&format!(" DEFAULT {def}"));
                            }
                            if col.not_null {
                                l.push_str(" NOT NULL");
                            }
                            l
                        })
                        .collect();
                    let key = t.part_key.as_ref().map(|k| format!(" PARTITION BY {k}")).unwrap_or_default();
                    c.line(&format!("CREATE TABLE {qn} (\n{}\n){key};", lines.join(",\n")))?;
                }
            }
            if let Some(tc) = &t.comment {
                c.line(&format!("COMMENT ON TABLE {qn} IS {};", dl.quote_str(tc)))?;
            }
            for col in cols.iter().filter(|x| x.comment.is_some()) {
                c.line(&format!("COMMENT ON COLUMN {qn}.{} IS {};", dl.quote_ident(&col.name), dl.quote_str(col.comment.as_deref().unwrap_or(""))))?;
            }
            for s in seqs.iter().filter(|s| opt(s, 8) == Some(t.name.as_str())) {
                if let Some(owner) = opt(s, 9) {
                    c.line(&format!("ALTER SEQUENCE {} OWNED BY {owner};", q(txt(s, 0))))?;
                }
            }
        }
        identity_seqs.extend(cols.iter().filter_map(|x| x.identity_seq.as_ref().map(|(_, n)| n.clone())));
        // 分区表本身没有数据（都在分区里）；ONLY：继承下来的子表各导各的，不重复
        if opts.data() && t.kind == "r" {
            let keep: Vec<&PgColumn> = cols.iter().filter(|x| !x.generated).collect();
            if !keep.is_empty() {
                let list = keep.iter().map(|x| dl.quote_ident(&x.name)).collect::<Vec<_>>().join(", ");
                let types: Vec<String> = keep.iter().map(|x| x.ty.clone()).collect();
                let always = if keep.iter().any(|x| x.identity == "a") { " OVERRIDING SYSTEM VALUE" } else { "" };
                c.banner(&format!("数据：{}", t.name))?;
                let mut ins = Inserts::new(format!("INSERT INTO {qn} ({list}){always} VALUES"));
                d.stream_text(&format!("SELECT {list} FROM ONLY {qn}"), READ_BATCH, &mut |rows: Vec<Vec<Option<String>>>| {
                    c.check()?;
                    for row in &rows {
                        let mut tup = String::from("(");
                        for (i, v) in row.iter().enumerate() {
                            if i > 0 {
                                tup.push_str(", ");
                            }
                            tup.push_str(&pg_literal(dl, v.as_deref(), types.get(i).map(String::as_str).unwrap_or("")));
                        }
                        tup.push(')');
                        ins.row(c, &tup)?;
                    }
                    c.report(false);
                    Ok(())
                })
                .await?;
                ins.end(c)?;
            }
        }
        c.end_table();
    }
    c.label = None;

    // ---- 序列现在数到哪了 ----
    if opts.data() {
        let mut first = true;
        for name in seqs.iter().map(|s| q(txt(s, 0))).chain(identity_seqs.iter().cloned()) {
            c.check()?;
            let Ok(rows) = d.rows_text(&format!("SELECT last_value::text, is_called::text FROM {name}")).await else {
                c.note(format!("序列 {name} 现在数到哪没有读出来（没有权限？）：导回去之后它会从头开始数"));
                continue;
            };
            if let Some(r) = rows.first() {
                if first {
                    c.banner("序列当前的值")?;
                    first = false;
                }
                c.line(&format!("SELECT pg_catalog.setval({}, {}, {});", dl.quote_str(&name), txt(r, 0), txt(r, 1)))?;
            }
        }
    }

    // ---- 数据灌完之后再建的：主键 / 唯一 / 检查约束、索引、外键、视图、触发器 ----
    if opts.structure() {
        let mut fks: Vec<String> = Vec::new();
        let mut triggers: Vec<String> = Vec::new();
        let mut first = true;
        for t in &tables {
            c.check()?;
            let qn = q(&t.name);
            // 从上一级分区表继承下来的约束不重复建（coninhcount > 0）
            let cons = d
                .rows_text(&format!(
                    "SELECT con.conname, con.contype::text, pg_get_constraintdef(con.oid) FROM pg_constraint con \
                     WHERE con.conrelid = {} AND con.contype IN ('p','u','c','x','f') AND con.coninhcount = 0 ORDER BY (con.contype <> 'p'), con.conname",
                    t.oid
                ))
                .await?;
            let idx = d
                .rows_text(&format!(
                    "SELECT pg_get_indexdef(i.indexrelid) FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid \
                     WHERE i.indrelid = {} AND NOT EXISTS (SELECT 1 FROM pg_constraint con WHERE con.conindid = i.indexrelid) \
                       AND NOT EXISTS (SELECT 1 FROM pg_inherits ih WHERE ih.inhrelid = i.indexrelid) ORDER BY ic.relname",
                    t.oid
                ))
                .await?;
            for r in &cons {
                let stmt = format!("ALTER TABLE {qn} ADD CONSTRAINT {} {};", dl.quote_ident(txt(r, 0)), txt(r, 2));
                if txt(r, 1) == "f" {
                    fks.push(stmt);
                } else {
                    if first {
                        c.banner("主键、唯一约束、检查约束、索引")?;
                        first = false;
                    }
                    c.line(&stmt)?;
                }
            }
            for r in &idx {
                if first {
                    c.banner("主键、唯一约束、检查约束、索引")?;
                    first = false;
                }
                c.stmt(txt(r, 0))?;
            }
            // 分区上克隆出来的触发器（tgparentid）不重复建；老版本没有这一列就不筛
            let own = format!("SELECT pg_get_triggerdef(tg.oid) FROM pg_trigger tg WHERE tg.tgrelid = {} AND NOT tg.tgisinternal AND tg.tgparentid = 0 ORDER BY tg.tgname", t.oid);
            let any = format!("SELECT pg_get_triggerdef(tg.oid) FROM pg_trigger tg WHERE tg.tgrelid = {} AND NOT tg.tgisinternal ORDER BY tg.tgname", t.oid);
            let trg = match d.rows_text(&own).await {
                Ok(r) => r,
                Err(_) => d.rows_text(&any).await.unwrap_or_default(),
            };
            triggers.extend(trg.iter().map(|r| txt(r, 0).to_string()));
        }
        if !fks.is_empty() {
            c.banner("外键")?;
            for f in &fks {
                c.line(f)?;
            }
        }
        if !views.is_empty() {
            c.banner("视图")?;
            for v in &views {
                c.check()?;
                let (qn, def) = (q(txt(v, 1)), txt(v, 3).trim().trim_end_matches(';'));
                if txt(v, 2) == "m" {
                    c.line(&format!("CREATE MATERIALIZED VIEW {qn} AS\n{def}\n  WITH NO DATA;"))?;
                    let idx = d
                        .rows_text(&format!("SELECT pg_get_indexdef(i.indexrelid) FROM pg_index i JOIN pg_class ic ON ic.oid = i.indexrelid WHERE i.indrelid = {} ORDER BY ic.relname", txt(v, 0)))
                        .await
                        .unwrap_or_default();
                    for r in &idx {
                        c.stmt(txt(r, 0))?;
                    }
                } else {
                    c.line(&format!("CREATE VIEW {qn} AS\n{def};"))?;
                }
                if let Some(vc) = opt(v, 4) {
                    c.line(&format!("COMMENT ON {} {qn} IS {};", if txt(v, 2) == "m" { "MATERIALIZED VIEW" } else { "VIEW" }, dl.quote_str(vc)))?;
                }
                c.sum.views += 1;
            }
            if opts.data() {
                for v in views.iter().filter(|v| txt(v, 2) == "m") {
                    c.line(&format!("REFRESH MATERIALIZED VIEW {};", q(txt(v, 1))))?;
                }
            }
        }
        if !triggers.is_empty() {
            c.banner("触发器")?;
            for t in &triggers {
                c.stmt(t)?;
                c.sum.routines += 1;
            }
        }
    }

    c.put("\n")?;
    c.line("RESET check_function_bodies;")?;
    c.line("RESET client_min_messages;")?;
    Ok(())
}

// ---------------- SQL Server ----------------

async fn dump_mssql(d: &MssqlDriver, schema: &str, opts: &DumpOptions, c: &mut Ctx<'_>, server: &str) -> AppResult<()> {
    let dl = d.dialect();
    let q = |s: &str| dl.qualified(schema, s);
    c.note("SQL Server 的转储还没有在真实的服务器上验证过：重要的数据请同时用 SSMS 或 sqlcmd 备份一份".into());
    let all = d.tables(schema).await?;
    opts.check_names(schema, &all.iter().map(|t| t.name.as_str()).collect::<Vec<_>>())?;
    let tables: Vec<&str> = all.iter().filter(|t| t.kind == "table" && opts.wants(&t.name)).map(|t| t.name.as_str()).collect();
    c.total = tables.len() as u64;

    header(c, server, &format!("模式 {schema}"), opts)?;
    c.line("-- 注意：SQL Server 的转储没有在真实服务器上验证过。表结构是按列、主键、索引拼出来的，")?;
    c.line("-- 外键、CHECK 约束、计算列的公式没有带上。")?;
    c.line("SET NOCOUNT ON;\nGO")?;
    for t in &tables {
        c.begin_table(t)?;
        let qn = q(t);
        if opts.structure() {
            c.banner(&format!("表结构：{t}"))?;
            if opts.drop_first {
                c.line(&format!("IF OBJECT_ID({}, N'U') IS NOT NULL DROP TABLE {qn};\nGO", dl.quote_str(&qn)))?;
            }
            c.line(&format!("{}\nGO", d.ddl(schema, t).await?.trim_end()))?;
        }
        if opts.data() {
            let cols = d.columns(schema, t).await?;
            let computed = |x: &ColumnInfo| x.extra.as_deref().is_some_and(|e| e.contains("computed")) || matches!(x.type_name.to_ascii_lowercase().as_str(), "timestamp" | "rowversion");
            let keep: Vec<String> = cols.iter().filter(|x| !computed(x)).map(|x| dl.quote_ident(&x.name)).collect();
            let identity = cols.iter().any(|x| x.extra.as_deref().is_some_and(|e| e.contains("identity")));
            if !keep.is_empty() {
                let list = keep.join(", ");
                c.banner(&format!("数据：{t}"))?;
                let before = c.sum.rows;
                let mut ins = Inserts::new(format!("INSERT INTO {qn} ({list}) VALUES"));
                ins.tail = ";\nGO\n";
                let mut opened = false;
                d.stream(&format!("SELECT {list} FROM {qn}"), READ_BATCH, &mut |cols: &[Column], rows: Vec<Vec<J>>| {
                    c.check()?;
                    if identity && !opened {
                        opened = true;
                        c.line(&format!("SET IDENTITY_INSERT {qn} ON;"))?;
                    }
                    for row in &rows {
                        let mut tup = String::from("(");
                        for (i, v) in row.iter().enumerate() {
                            if i > 0 {
                                tup.push_str(", ");
                            }
                            let numeric = cols.get(i).is_some_and(|x| x.numeric);
                            tup.push_str(&edit::literal(dl, v, numeric).unwrap_or_else(|_| dl.quote_str(&v.to_string())));
                        }
                        tup.push(')');
                        ins.row(c, &tup)?;
                    }
                    c.report(false);
                    Ok(())
                })
                .await?;
                ins.end(c)?;
                if identity && c.sum.rows > before {
                    c.line(&format!("SET IDENTITY_INSERT {qn} OFF;\nGO"))?;
                }
            }
        }
        c.end_table();
    }
    c.label = None;
    if opts.structure() {
        // 函数 → 视图 → 存储过程 → 触发器；每个定义必须独占一批
        let lit = dl.quote_str(schema);
        let modules = d
            .execute(
                &format!(
                    "SELECT o.name, RTRIM(o.type), m.definition FROM sys.sql_modules m JOIN sys.objects o ON o.object_id = m.object_id JOIN sys.schemas s ON s.schema_id = o.schema_id \
                     WHERE s.name = {lit} AND o.type IN ('V','P','FN','IF','TF','TR') \
                     ORDER BY CASE RTRIM(o.type) WHEN 'V' THEN 2 WHEN 'P' THEN 3 WHEN 'TR' THEN 4 ELSE 1 END, o.name"
                ),
                None,
                usize::MAX,
            )
            .await;
        match modules {
            Ok(set) => {
                let mut first = true;
                for row in &set.rows {
                    let s = |i: usize| row.get(i).and_then(|v| v.as_str()).unwrap_or("");
                    let (name, kind, def) = (s(0), s(1), s(2));
                    let is_view = kind == "V";
                    if def.is_empty() || (is_view && !opts.wants(name)) || (!is_view && !opts.whole()) {
                        continue;
                    }
                    if first {
                        c.banner("函数、视图、存储过程、触发器")?;
                        first = false;
                    }
                    let what = match kind {
                        "V" => "VIEW",
                        "P" => "PROCEDURE",
                        "TR" => "TRIGGER",
                        _ => "FUNCTION",
                    };
                    if opts.drop_first {
                        c.line(&format!("IF OBJECT_ID({}) IS NOT NULL DROP {what} {};\nGO", dl.quote_str(&q(name)), q(name)))?;
                    }
                    c.line(&format!("{}\nGO", def.trim()))?;
                    if is_view { c.sum.views += 1 } else { c.sum.routines += 1 }
                }
            }
            Err(e) => c.note(format!("视图、存储过程、函数、触发器没有导出：{e}")),
        }
        c.note("SQL Server 的表结构是按列、主键、索引拼出来的：外键、CHECK 约束、计算列的公式没有带上".into());
    }
    Ok(())
}

// ---------------- 入口 ----------------

impl DbManager {
    /// 把 `schema` 这个库（或 `opts.tables` 点名的几张表）转储成一个 SQL 文件。
    /// `progress`：每做完一张表、以及写数据的过程中隔一会儿回调一次
    pub async fn dump(&self, conn_id: String, schema: String, path: String, opts: DumpOptions, cancel: &AtomicBool, progress: &(dyn Fn(JobProgress) + Send + Sync)) -> AppResult<DumpSummary> {
        let s = self.get(&conn_id)?;
        if opts.tables.as_ref().is_some_and(|t| t.is_empty()) {
            return Err(AppError::Invalid("没有选要转储的表".into()));
        }
        let dest = PathBuf::from(&path);
        let part = part_path(&dest);
        let started = Instant::now();
        // 独占这条连接：转储期间会话里的设置（时区、search_path、事务）不能被别的语句打乱
        let _gate = s.gate.write().await;
        // 转储要在这条连接上开快照事务、改会话设置：用户的事务还开着的话会被提前提交
        s.refuse_inside_user_tx("转储").await?;
        let (product, version, _) = s.driver.ping().await?;
        let server = format!("{product} {version}");
        let file = File::create(&part).map_err(|e| AppError::Invalid(format!("无法写入 {}：{e}", dest.display())))?;
        let mut c = Ctx {
            w: BufWriter::with_capacity(256 * 1024, file),
            cancel,
            progress,
            sum: DumpSummary { path: path.clone(), ..Default::default() },
            done: 0,
            total: 0,
            label: None,
            last_report: Instant::now(),
        };
        let r = match &s.driver {
            Driver::Mysql(d) => dump_mysql(d, &schema, &opts, &mut c, &server).await,
            Driver::Sqlite(d) => dump_sqlite(d, &opts, &mut c, &server).await,
            Driver::ClickHouse(d) => dump_ch(d, &schema, &opts, &mut c, &server).await,
            Driver::Pg(d) => dump_pg(d, &schema, &opts, &mut c, &server).await,
            Driver::Mssql(d) => dump_mssql(d, &schema, &opts, &mut c, &server).await,
        };
        let done = r.and_then(|()| {
            c.w.flush()?;
            std::fs::rename(&part, &dest).map_err(|e| AppError::Invalid(format!("无法写入 {}：{e}", dest.display())))
        });
        if let Err(e) = done {
            drop(c);
            let _ = std::fs::remove_file(&part);
            return Err(e);
        }
        let mut sum = c.sum;
        sum.bytes = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
        sum.elapsed_ms = started.elapsed().as_millis() as u64;
        Ok(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_with_line_breaks_stay_inside_the_comment() {
        // 表名里带换行：后半截不能跑到注释外面去变成一条语句
        let text = banner_text("表结构：x\nDROP TABLE users; --\r\nSELECT 1");
        for line in text.lines().filter(|l| !l.is_empty()) {
            assert!(line.starts_with("-- "), "这一行不在注释里：{line:?}");
        }
        assert!(text.contains("-- 表结构：x DROP TABLE users; --  SELECT 1\n"), "{text}");
        assert_eq!(one_line("普通的名字 a_b"), "普通的名字 a_b");
        assert_eq!(one_line("a\tb\u{0}c"), "a b c");
    }

    #[test]
    fn definer_is_stripped_from_the_head_only() {
        assert_eq!(
            strip_definer("CREATE ALGORITHM=UNDEFINED DEFINER=`root`@`localhost` SQL SECURITY DEFINER VIEW `v` AS select 1"),
            "CREATE ALGORITHM=UNDEFINED SQL SECURITY DEFINER VIEW `v` AS select 1"
        );
        assert_eq!(strip_definer("CREATE DEFINER=`app`@`%` PROCEDURE `p`()\nBEGIN SELECT 'DEFINER=`x`@`y`'; END"), "CREATE PROCEDURE `p`()\nBEGIN SELECT 'DEFINER=`x`@`y`'; END");
        assert_eq!(strip_definer("CREATE DEFINER = 'a b'@'10.0.0.%' TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET @a = 1"), "CREATE TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET @a = 1");
        assert_eq!(strip_definer("CREATE DEFINER=root@localhost FUNCTION f() RETURNS int RETURN 1"), "CREATE FUNCTION f() RETURNS int RETURN 1");
        assert_eq!(strip_definer("CREATE DEFINER=CURRENT_USER EVENT e ON SCHEDULE EVERY 1 DAY DO SELECT 1"), "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO SELECT 1");
        // 没有 DEFINER 的原样
        assert_eq!(strip_definer("CREATE TABLE t (definer int)"), "CREATE TABLE t (definer int)");
    }

    #[test]
    fn mysql_literals_round_trip_awkward_values() {
        assert_eq!(mysql_quote("it's \\ ok\nline\r\0\u{1a}"), "'it\\'s \\\\ ok\\nline\\r\\0\\Z'");
        let cols = vec![
            Column { name: "id".into(), type_name: "bigint".into(), numeric: true },
            Column { name: "price".into(), type_name: "decimal".into(), numeric: true },
            Column { name: "name".into(), type_name: "varchar".into(), numeric: false },
            Column { name: "raw".into(), type_name: "blob".into(), numeric: false },
            Column { name: "doc".into(), type_name: "json".into(), numeric: false },
        ];
        let row = vec![serde_json::json!(18446744073709551615u64), serde_json::json!("12.50"), serde_json::json!("12.50"), serde_json::json!({ "$hex": "ff00" }), J::Null];
        assert_eq!(mysql_tuple(&cols, &row), "(18446744073709551615, 12.50, '12.50', X'ff00', NULL)");
        // 数字列里不是数字的文本（NaN 之类）照样加引号；空的二进制
        assert_eq!(mysql_literal(&serde_json::json!("abc"), true), "'abc'");
        assert_eq!(mysql_literal(&serde_json::json!({ "$hex": "" }), false), "X''");
    }

    #[test]
    fn postgres_literals_by_type() {
        let d = crate::db::pg::PgDialect;
        assert_eq!(pg_literal(&d, None, "integer"), "NULL");
        assert_eq!(pg_literal(&d, Some("42"), "integer"), "42");
        assert_eq!(pg_literal(&d, Some("-1.5e10"), "double precision"), "-1.5e10");
        assert_eq!(pg_literal(&d, Some("NaN"), "numeric(10,2)"), "'NaN'");
        assert_eq!(pg_literal(&d, Some("t"), "boolean"), "true");
        assert_eq!(pg_literal(&d, Some("f"), "boolean"), "false");
        assert_eq!(pg_literal(&d, Some("{1,2}"), "integer[]"), "'{1,2}'");
        assert_eq!(pg_literal(&d, Some("it's \\ ok"), "text"), "'it''s \\ ok'");
        assert_eq!(pg_literal(&d, Some("\\xff00"), "bytea"), "'\\xff00'");
        assert_eq!(pg_literal(&d, Some("42"), "character varying(10)"), "'42'");
    }

    #[test]
    fn inserts_are_batched_by_rows_and_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.sql");
        let cancel = AtomicBool::new(false);
        let progress = |_: JobProgress| {};
        let mut c = Ctx { w: BufWriter::new(File::create(&path).unwrap()), cancel: &cancel, progress: &progress, sum: DumpSummary::default(), done: 0, total: 0, label: None, last_report: Instant::now() };
        let mut ins = Inserts::new("INSERT INTO `t` (`a`) VALUES".into());
        ins.max_rows = 2;
        for i in 0..5 {
            ins.row(&mut c, &format!("({i})")).unwrap();
        }
        ins.end(&mut c).unwrap();
        // 一行就超过字节上限：自己成一条
        ins.max_rows = 100;
        ins.max_bytes = 4;
        ins.row(&mut c, "(123456)").unwrap();
        ins.row(&mut c, "(7)").unwrap();
        ins.end(&mut c).unwrap();
        // 没有行的时候什么都不写
        ins.end(&mut c).unwrap();
        c.w.flush().unwrap();
        assert_eq!(c.sum.rows, 7);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "INSERT INTO `t` (`a`) VALUES\n(0),\n(1);\nINSERT INTO `t` (`a`) VALUES\n(2),\n(3);\nINSERT INTO `t` (`a`) VALUES\n(4);\nINSERT INTO `t` (`a`) VALUES\n(123456);\nINSERT INTO `t` (`a`) VALUES\n(7);\n"
        );
    }

    #[test]
    fn options_default_to_everything_with_drops() {
        let o: DumpOptions = serde_json::from_str("{}").unwrap();
        assert!(o.structure() && o.data() && o.whole() && o.drop_first && o.strip_definer);
        let o: DumpOptions = serde_json::from_str(r#"{"content":"structure","tables":["a"],"dropFirst":false}"#).unwrap();
        assert!(o.structure() && !o.data() && !o.whole() && !o.drop_first);
        assert!(o.wants("a") && !o.wants("b"));
        assert!(o.check_names("s", &["a", "b"]).is_ok());
        assert!(o.check_names("s", &["b"]).unwrap_err().to_string().contains("s.a"));
        // 时间的格式
        let t = now_utc();
        assert!(t.len() == 23 && t.ends_with(" UTC") && t.as_bytes()[4] == b'-' && t.as_bytes()[13] == b':', "{t}");
    }

    #[test]
    fn clickhouse_engines_that_hold_their_own_data() {
        for e in ["MergeTree", "ReplicatedReplacingMergeTree", "SummingMergeTree", "Memory", "TinyLog", "EmbeddedRocksDB"] {
            assert!(ch_holds_data(e), "{e}");
        }
        for e in ["View", "MaterializedView", "Distributed", "Kafka", "Dictionary", "URL", "MySQL", "Merge", "Buffer", "Null", "GenerateRandom"] {
            assert!(!ch_holds_data(e), "{e}");
        }
    }
}
