//! 数据网格行内编辑：把前端攒下的改动（改单元格 / 新增行 / 删除行）变成 SQL 并在一个事务里执行。
//!
//! - 行的定位只用主键或「全部列非空的唯一索引」；两者都没有的表只允许新增行（否则一条 UPDATE 可能改到多行）。
//! - SQL 在后端生成（前端只送列名和值），列名必须是表里真实存在的列，值按列类型决定加不加引号。
//! - 有事务的库：BEGIN → 逐条执行并核对「恰好影响 1 行」→ COMMIT；任何一条不对就 ROLLBACK。
//! - ClickHouse 没有事务、主键也不唯一：只支持新增行，逐条执行。
//! - 执行期间独占会话（`Session::gate` 写锁），别的查询不会混进这个事务。

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value as J;

use super::{ColumnInfo, DbManager, Dialect, Driver, IndexInfo, Session, cell_u64, meta};
use crate::error::{AppError, AppResult};

/// 单条修改语句的等待上限（锁等待可能较久，但不能无限挂着独占会话）。测试里短一些（见 DDL_TIMEOUT 的测试）
const EDIT_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 60 });
/// 改表结构的语句等多久。大表上的 ALTER 要把整张表重建一遍，几十分钟都正常——
/// 原来和改一行数据用同一个 60 秒：到点就请服务器取消，报的还是「可能被别的事务锁住」，大表的结构在这里永远改不成。
/// 现在只留一个很长的兜底；不想等了，界面上有「停止」
pub(super) const DDL_TIMEOUT: Duration = Duration::from_secs(4 * 3600);
/// 一次最多提交多少处改动
const MAX_EDITS: usize = 5000;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CellValue {
    pub column: String,
    /// null / 字符串 / 数字 / 布尔 / `{"$hex": "..."}`
    #[serde(default)]
    pub value: J,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum RowEdit {
    /// `key`：定位列的**原值**；`set`：要改的列和新值
    Update { key: Vec<CellValue>, set: Vec<CellValue> },
    /// 只带用户填了的列，其余走列默认值
    Insert { values: Vec<CellValue> },
    Delete { key: Vec<CellValue> },
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EditInfo {
    /// 用来定位一行的列（主键或非空唯一索引）；为空表示不能修改 / 删除
    pub key_columns: Vec<String>,
    pub can_modify: bool,
    pub can_insert: bool,
    /// 提交是否在事务里（失败全部回滚）
    pub transactional: bool,
    /// 不能修改 / 删除时给用户看的原因
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditOutcome {
    pub statements: Vec<String>,
    pub affected: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Mysql,
    ClickHouse,
    Pg,
    Sqlite,
    Mssql,
}

impl Flavor {
    pub fn of(d: &Driver) -> Self {
        match d {
            Driver::Mysql(_) => Flavor::Mysql,
            Driver::ClickHouse(_) => Flavor::ClickHouse,
            Driver::Pg(_) => Flavor::Pg,
            Driver::Sqlite(_) => Flavor::Sqlite,
            Driver::Mssql(_) => Flavor::Mssql,
        }
    }

    /// (开始, 提交, 回滚)；没有事务的库返回 None
    pub(super) fn tx(self) -> Option<(&'static str, &'static str, &'static str)> {
        match self {
            Flavor::Mysql => Some(("START TRANSACTION", "COMMIT", "ROLLBACK")),
            Flavor::Pg | Flavor::Sqlite => Some(("BEGIN", "COMMIT", "ROLLBACK")),
            Flavor::Mssql => Some(("BEGIN TRANSACTION", "COMMIT TRANSACTION", "ROLLBACK TRANSACTION")),
            Flavor::ClickHouse => None,
        }
    }
}

/// 选出定位一行用的列；选不出来时返回给用户看的原因
pub fn pick_key(flavor: Flavor, cols: &[ColumnInfo], indexes: &[IndexInfo]) -> Result<Vec<String>, String> {
    if flavor == Flavor::ClickHouse {
        return Err("ClickHouse 的主键不保证唯一，无法准确定位一行：这里只能新增行，修改和删除请用 SQL".into());
    }
    let real = |name: &str| cols.iter().find(|c| c.name == name);
    let primary = indexes.iter().find(|i| {
        !i.columns.is_empty() && (i.kind.eq_ignore_ascii_case("primary") || (flavor == Flavor::Mysql && i.name == "PRIMARY")) && i.columns.iter().all(|c| real(c).is_some())
    });
    if let Some(p) = primary {
        return Ok(p.columns.clone());
    }
    // 没有主键：退到「所有列都非空」的唯一索引（可空的唯一索引允许多行 NULL，定位不了）
    let unique = indexes
        .iter()
        .find(|i| i.unique && !i.columns.is_empty() && i.columns.iter().all(|c| real(c).is_some_and(|ci| !ci.nullable)));
    if let Some(u) = unique {
        return Ok(u.columns.clone());
    }
    Err("这张表没有主键，也没有非空的唯一索引，无法准确定位一行：这里只能新增行，修改和删除请用 SQL".into())
}

/// 纯数字写法：可带符号、小数、指数。`inf` / `nan` / 十六进制都不算
pub(super) fn is_plain_number(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
        i += 1;
    }
    let digits = |i: &mut usize| {
        let st = *i;
        while *i < b.len() && b[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - st
    };
    let int = digits(&mut i);
    let mut frac = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        frac = digits(&mut i);
    }
    if int + frac == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'-' || b[i] == b'+') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == b.len()
}

/// 值 → SQL 字面量
pub(super) fn literal(d: &dyn Dialect, v: &J, numeric: bool) -> AppResult<String> {
    let mut out = String::new();
    write_literal(&mut out, d, v, numeric)?;
    Ok(out)
}

/// 同 [`literal`]，直接追加到 `out`（导出写 SQL、导入拼大 SQL 时用：每个值省一次 String 分配）
pub(super) fn write_literal(out: &mut String, d: &dyn Dialect, v: &J, numeric: bool) -> AppResult<()> {
    match v {
        J::Null => out.push_str("NULL"),
        J::Bool(b) if numeric => out.push_str(if *b { "1" } else { "0" }),
        J::Bool(b) => d.quote_str_into(if *b { "true" } else { "false" }, out),
        J::Number(n) => {
            use std::fmt::Write as _;
            let _ = write!(out, "{n}");
        }
        J::String(s) if numeric && is_plain_number(s.trim()) => out.push_str(s.trim()),
        J::String(s) => d.quote_str_into(s, out),
        J::Object(o) => match o.get("$hex").and_then(|h| h.as_str()) {
            Some(h) if o.len() == 1 && h.len() % 2 == 0 && h.bytes().all(|c| c.is_ascii_hexdigit()) => out.push_str(&d.hex_literal(h)),
            _ => return Err(AppError::Invalid("这种类型的值不能在网格里直接修改，请用 SQL".into())),
        },
        J::Array(_) => return Err(AppError::Invalid("数组类型的值不能在网格里直接修改，请用 SQL".into())),
    }
    Ok(())
}

struct Ctx<'a> {
    d: &'a dyn Dialect,
    flavor: Flavor,
    target: String,
    cols: &'a [ColumnInfo],
    key: &'a [String],
}

impl Ctx<'_> {
    fn numeric(&self, column: &str) -> AppResult<bool> {
        let c = self.cols.iter().find(|c| c.name == column).ok_or_else(|| AppError::Invalid(format!("表里没有列 {column}")))?;
        Ok(self.d.is_numeric_type(&c.type_name))
    }

    fn where_key(&self, key: &[CellValue]) -> AppResult<String> {
        if self.key.is_empty() {
            return Err(AppError::Invalid("这张表没有可用来定位一行的主键或唯一索引，不能修改或删除".into()));
        }
        // 不信任前端送来的列：必须恰好是后端选出的定位列
        if key.len() != self.key.len() || !self.key.iter().all(|k| key.iter().filter(|v| &v.column == k).count() == 1) {
            return Err(AppError::Invalid(format!("定位列不匹配（应为 {}），请刷新后重试", self.key.join(", "))));
        }
        let mut parts = Vec::with_capacity(self.key.len());
        for k in self.key {
            let v = key.iter().find(|v| &v.column == k).expect("上面已核对");
            let col = self.d.quote_ident(k);
            if v.value.is_null() {
                parts.push(format!("{col} IS NULL"));
            } else {
                parts.push(format!("{col} = {}", literal(self.d, &v.value, self.numeric(k)?)?));
            }
        }
        Ok(parts.join(" AND "))
    }

    fn no_dup(&self, vals: &[CellValue]) -> AppResult<()> {
        for (i, v) in vals.iter().enumerate() {
            if vals[..i].iter().any(|x| x.column == v.column) {
                return Err(AppError::Invalid(format!("列 {} 出现了两次", v.column)));
            }
        }
        Ok(())
    }

    fn sql(&self, e: &RowEdit) -> AppResult<String> {
        match e {
            RowEdit::Update { key, set } => {
                if set.is_empty() {
                    return Err(AppError::Invalid("没有要修改的列".into()));
                }
                self.no_dup(set)?;
                let mut sets = Vec::with_capacity(set.len());
                for v in set {
                    sets.push(format!("{} = {}", self.d.quote_ident(&v.column), literal(self.d, &v.value, self.numeric(&v.column)?)?));
                }
                Ok(format!("UPDATE {} SET {} WHERE {}", self.target, sets.join(", "), self.where_key(key)?))
            }
            RowEdit::Delete { key } => Ok(format!("DELETE FROM {} WHERE {}", self.target, self.where_key(key)?)),
            RowEdit::Insert { values } => {
                self.no_dup(values)?;
                if values.is_empty() {
                    return match self.flavor {
                        Flavor::Mysql => Ok(format!("INSERT INTO {} () VALUES ()", self.target)),
                        Flavor::Pg | Flavor::Sqlite | Flavor::Mssql => Ok(format!("INSERT INTO {} DEFAULT VALUES", self.target)),
                        Flavor::ClickHouse => Err(AppError::Invalid("新增的行至少要填一列".into())),
                    };
                }
                let mut names = Vec::with_capacity(values.len());
                let mut lits = Vec::with_capacity(values.len());
                for v in values {
                    names.push(self.d.quote_ident(&v.column));
                    lits.push(literal(self.d, &v.value, self.numeric(&v.column)?)?);
                }
                Ok(format!("INSERT INTO {} ({}) VALUES ({})", self.target, names.join(", "), lits.join(", ")))
            }
        }
    }

    fn count_sql(&self, key: &[CellValue]) -> AppResult<String> {
        Ok(format!("SELECT COUNT(*) FROM {} WHERE {}", self.target, self.where_key(key)?))
    }
}

/// 生成整批语句（纯函数，单元测试直接调）
pub fn build_statements(
    d: &dyn Dialect,
    flavor: Flavor,
    schema: &str,
    table: &str,
    cols: &[ColumnInfo],
    key: &[String],
    edits: &[RowEdit],
) -> AppResult<Vec<String>> {
    let ctx = Ctx { d, flavor, target: d.qualified(schema, table), cols, key };
    edits.iter().map(|e| ctx.sql(e)).collect()
}

struct Plan {
    flavor: Flavor,
    cols: Vec<ColumnInfo>,
    key: Vec<String>,
    statements: Vec<String>,
}

async fn plan(s: &Session, schema: &str, table: &str, edits: &[RowEdit]) -> AppResult<Plan> {
    if s.read_only {
        return Err(AppError::Invalid("该连接是只读模式，不能修改数据（可在连接设置里关闭只读）".into()));
    }
    if edits.is_empty() {
        return Err(AppError::Invalid("没有要提交的修改".into()));
    }
    if edits.len() > MAX_EDITS {
        return Err(AppError::Invalid(format!("一次最多提交 {MAX_EDITS} 处修改，请分批提交")));
    }
    let flavor = Flavor::of(&s.driver);
    let cols = meta(s.driver.columns(schema, table)).await?;
    if cols.is_empty() {
        return Err(AppError::NotFound(format!("表 {schema}.{table} 不存在或没有列")));
    }
    let indexes = meta(s.driver.indexes(schema, table)).await?;
    let key = pick_key(flavor, &cols, &indexes).unwrap_or_default();
    let statements = build_statements(s.driver.dialect(), flavor, schema, table, &cols, &key, edits)?;
    Ok(Plan { flavor, cols, key, statements })
}

pub(super) async fn run(s: &Session, sql: &str, schema: &str) -> AppResult<super::ResultSet> {
    run_within(s, sql, schema, EDIT_TIMEOUT).await
}

pub(super) async fn run_within(s: &Session, sql: &str, schema: &str, limit: Duration) -> AppResult<super::ResultSet> {
    match tokio::time::timeout(limit, s.driver.execute(sql, Some(schema), 1)).await {
        Ok(r) => r,
        Err(_) => {
            // 语句还占着连接：先取消，后面的 ROLLBACK 才发得出去
            let _ = tokio::time::timeout(Duration::from_secs(10), s.driver.cancel()).await;
            let waited = if limit.as_secs() >= 3600 { format!("{} 小时", limit.as_secs() / 3600) } else { format!("{} 秒", limit.as_secs()) };
            Err(AppError::Timeout(format!("等待超过 {waited}（可能被别的事务锁住）")))
        }
    }
}

/// 同 [`run`]，但不再核对 / 切换当前库：调用方已经确认这条连接就在这个库里。
/// 导入时每批一条 INSERT，批次之间一直拿着连接的写锁，没有别的语句会切换库；
/// 而 MySQL 每条语句前问一次 `SELECT DATABASE()` 是一整个往返，在远程服务器上就是每批多等一个来回
pub(super) async fn run_in_current(s: &Session, sql: &str) -> AppResult<super::ResultSet> {
    match tokio::time::timeout(EDIT_TIMEOUT, s.driver.execute(sql, None, 1)).await {
        Ok(r) => r,
        Err(_) => {
            let _ = tokio::time::timeout(Duration::from_secs(10), s.driver.cancel()).await;
            Err(AppError::Timeout(format!("等待超过 {} 秒（可能被别的事务锁住）", EDIT_TIMEOUT.as_secs())))
        }
    }
}

impl DbManager {
    /// 这张表能不能在网格里改，以及用哪些列定位一行
    pub async fn edit_info(&self, conn_id: String, schema: String, table: String) -> AppResult<EditInfo> {
        let s = self.get(&conn_id)?;
        let flavor = Flavor::of(&s.driver);
        let transactional = flavor.tx().is_some();
        if s.read_only {
            return Ok(EditInfo { key_columns: vec![], can_modify: false, can_insert: false, transactional, reason: Some("该连接是只读模式".into()) });
        }
        let cols = meta(s.driver.columns(&schema, &table)).await?;
        let indexes = meta(s.driver.indexes(&schema, &table)).await?;
        Ok(match pick_key(flavor, &cols, &indexes) {
            Ok(key) => EditInfo { key_columns: key, can_modify: true, can_insert: true, transactional, reason: None },
            Err(reason) => EditInfo { key_columns: vec![], can_modify: false, can_insert: true, transactional, reason: Some(reason) },
        })
    }

    /// 只生成 SQL，不执行（提交前给用户看）
    pub async fn edit_preview(&self, conn_id: String, schema: String, table: String, edits: Vec<RowEdit>) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        Ok(plan(&s, &schema, &table, &edits).await?.statements)
    }

    /// 执行整批修改。生产连接需 `confirmed`（前端在预览框里确认后带上）。
    pub async fn edit_apply(&self, conn_id: String, schema: String, table: String, edits: Vec<RowEdit>, confirmed: bool) -> AppResult<EditOutcome> {
        let s = self.get(&conn_id)?;
        // 放在最前面：事务已经因为出错作废的时候，下面读表结构的查询自己就会报错，轮不到说这句话
        s.refuse_inside_user_tx("提交表格里的修改").await?;
        let p = plan(&s, &schema, &table, &edits).await?;
        if s.protected && !confirmed {
            return Err(AppError::NeedsConfirm(format!("生产环境：将对 {schema}.{table} 执行 {} 条修改语句", p.statements.len())));
        }
        let ctx = Ctx { d: s.driver.dialect(), flavor: p.flavor, target: s.driver.dialect().qualified(&schema, &table), cols: &p.cols, key: &p.key };
        let tx = p.flavor.tx();
        // 独占会话：别的查询不能混进这个事务
        let _gate = s.gate.write().await;
        if let Some((begin, _, _)) = tx {
            run(&s, begin, &schema).await.map_err(|e| AppError::Sql(format!("无法开始事务，没有做任何修改：{e}")))?;
        }
        let mut affected = 0u64;
        let mut failure: Option<(usize, String)> = None;
        for (i, (edit, sql)) in edits.iter().zip(&p.statements).enumerate() {
            let problem = match run(&s, sql, &schema).await {
                Err(e) => Some(e.to_string()),
                Ok(set) => {
                    let n = set.affected.unwrap_or(0);
                    match edit {
                        RowEdit::Insert { .. } => {
                            affected += n.max(1);
                            None
                        }
                        RowEdit::Update { key, .. } if n == 0 => {
                            // 影响 0 行有两种可能：新值和库里的一样（MySQL 不计数），或这一行已经不在了
                            let exists = match ctx.count_sql(key) {
                                Ok(q) => run(&s, &q, &schema).await.ok().and_then(|r| r.rows.first().and_then(|row| row.first()).and_then(cell_u64)),
                                Err(_) => None,
                            };
                            match exists {
                                Some(1) => None,
                                Some(0) => Some("这一行已经不存在（可能被别人删除，或主键被改了）".into()),
                                Some(k) => Some(format!("定位条件匹配到 {k} 行，不是恰好 1 行")),
                                None => Some("无法确认这一行是否还在".into()),
                            }
                        }
                        RowEdit::Delete { .. } if n == 0 => Some("这一行已经不存在（可能已被别人删除）".into()),
                        RowEdit::Update { .. } | RowEdit::Delete { .. } if n > 1 => Some(format!("影响了 {n} 行，不是恰好 1 行")),
                        RowEdit::Update { .. } | RowEdit::Delete { .. } => {
                            affected += 1;
                            None
                        }
                    }
                }
            };
            if let Some(reason) = problem {
                failure = Some((i, reason));
                break;
            }
        }
        if let Some((i, reason)) = failure {
            let sql = &p.statements[i];
            let head = match tx {
                Some((_, _, rollback)) => match tokio::time::timeout(Duration::from_secs(15), s.driver.execute(rollback, Some(&schema), 1)).await {
                    Ok(Ok(_)) => format!("第 {} 条语句没有成功，全部修改已回滚，数据没有变化。", i + 1),
                    _ => format!("第 {} 条语句没有成功，回滚命令也没有发送成功（连接可能已断开，断开后服务端会自动回滚）。请重新连接后核对数据。", i + 1),
                },
                None if i == 0 => "第 1 条语句没有成功，数据没有变化。".to_string(),
                None => format!("第 {} 条语句没有成功。这个库没有事务，前 {i} 条已经生效，请刷新后核对。", i + 1),
            };
            return Err(AppError::Sql(format!("{head}\n原因：{reason}\n{sql}")));
        }
        if let Some((_, commit, rollback)) = tx
            && let Err(e) = run(&s, commit, &schema).await
        {
            let _ = tokio::time::timeout(Duration::from_secs(15), s.driver.execute(rollback, Some(&schema), 1)).await;
            return Err(AppError::Sql(format!("提交事务失败，修改没有生效：{e}")));
        }
        Ok(EditOutcome { statements: p.statements, affected })
    }
}

#[cfg(test)]
mod tests {
    use super::super::BacktickDialect;
    use super::*;
    use serde_json::json;

    fn col(name: &str, ty: &str, nullable: bool) -> ColumnInfo {
        ColumnInfo { name: name.into(), type_name: ty.into(), nullable, default: None, key: None, extra: None, comment: None }
    }
    fn idx(name: &str, cols: &[&str], unique: bool, kind: &str) -> IndexInfo {
        IndexInfo { name: name.into(), columns: cols.iter().map(|s| s.to_string()).collect(), unique, kind: kind.into() }
    }
    fn cv(c: &str, v: J) -> CellValue {
        CellValue { column: c.into(), value: v }
    }
    const D: BacktickDialect = BacktickDialect { numeric_prefixes: &["int", "bigint", "decimal"] };

    #[test]
    fn picks_primary_then_non_null_unique() {
        let cols = [col("id", "int", false), col("code", "varchar(8)", false), col("email", "varchar(64)", true)];
        // MySQL 的主键索引 kind 是 BTREE，靠名字 PRIMARY 认
        assert_eq!(pick_key(Flavor::Mysql, &cols, &[idx("uq", &["code"], true, "BTREE"), idx("PRIMARY", &["id"], true, "BTREE")]).unwrap(), ["id"]);
        assert_eq!(pick_key(Flavor::Pg, &cols, &[idx("t_pkey", &["id"], true, "primary")]).unwrap(), ["id"]);
        // 别的库里名叫 PRIMARY 的普通索引不算主键
        assert!(pick_key(Flavor::Pg, &cols, &[idx("PRIMARY", &["id"], false, "btree")]).is_err());
        // 可空的唯一索引不能用，非空的可以
        assert_eq!(pick_key(Flavor::Mysql, &cols, &[idx("uq_email", &["email"], true, "BTREE"), idx("uq_code", &["code"], true, "BTREE")]).unwrap(), ["code"]);
        assert!(pick_key(Flavor::Mysql, &cols, &[idx("uq_email", &["email"], true, "BTREE"), idx("i", &["code"], false, "BTREE")]).is_err());
        // 表达式索引（列名不是真实的列）不能用
        assert!(pick_key(Flavor::Pg, &cols, &[idx("uq_expr", &["lower(code)"], true, "btree")]).is_err());
        // ClickHouse 一律不行
        assert!(pick_key(Flavor::ClickHouse, &cols, &[idx("PRIMARY KEY", &["id"], false, "primary")]).unwrap_err().contains("ClickHouse"));
    }

    #[test]
    fn plain_number_is_strict() {
        for ok in ["0", "-1", "+2", "3.50", ".5", "5.", "1e5", "-1.2E-3"] {
            assert!(is_plain_number(ok), "{ok}");
        }
        for bad in ["", "-", ".", "1 OR 1=1", "inf", "NaN", "0x10", "1e", "1.2.3", "1,5", " 1"] {
            assert!(!is_plain_number(bad), "{bad}");
        }
    }

    #[test]
    fn builds_statements() {
        let cols = [col("id", "int unsigned", false), col("name", "varchar(64)", false), col("price", "decimal(10,2)", true), col("raw", "varbinary(8)", true)];
        let key = ["id".to_string()];
        let edits = vec![
            RowEdit::Delete { key: vec![cv("id", json!(7))] },
            RowEdit::Update { key: vec![cv("id", json!("3"))], set: vec![cv("name", json!("o'k; DROP TABLE t")), cv("price", J::Null)] },
            RowEdit::Update { key: vec![cv("id", json!(4))], set: vec![cv("price", json!(" 3.50 ")), cv("name", json!("12"))] },
            RowEdit::Insert { values: vec![cv("name", json!("新")), cv("price", json!("abc")), cv("raw", json!({"$hex": "dead"}))] },
            RowEdit::Insert { values: vec![] },
        ];
        let v = build_statements(&D, Flavor::Mysql, "s", "t", &cols, &key, &edits).unwrap();
        assert_eq!(
            v,
            [
                "DELETE FROM `s`.`t` WHERE `id` = 7",
                "UPDATE `s`.`t` SET `name` = 'o\\'k; DROP TABLE t', `price` = NULL WHERE `id` = 3",
                // 数字列：纯数字不加引号；文本列里的数字照样加引号
                "UPDATE `s`.`t` SET `price` = 3.50, `name` = '12' WHERE `id` = 4",
                // 数字列里填了非数字：加引号交给服务端报错，绝不裸拼
                "INSERT INTO `s`.`t` (`name`, `price`, `raw`) VALUES ('新', 'abc', X'dead')",
                "INSERT INTO `s`.`t` () VALUES ()",
            ]
        );
        assert_eq!(build_statements(&D, Flavor::Sqlite, "s", "t", &cols, &key, &[RowEdit::Insert { values: vec![] }]).unwrap(), ["INSERT INTO `s`.`t` DEFAULT VALUES"]);
        assert!(build_statements(&D, Flavor::ClickHouse, "s", "t", &cols, &[], &[RowEdit::Insert { values: vec![] }]).is_err());
    }

    #[test]
    fn rejects_bad_input() {
        let cols = [col("id", "int", false), col("a", "int", false), col("name", "varchar(8)", true)];
        let key = ["id".to_string(), "a".to_string()];
        let b = |e: RowEdit, key: &[String]| build_statements(&D, Flavor::Mysql, "s", "t", &cols, key, &[e]);
        // 复合键：两列都要，顺序按后端的来
        assert_eq!(
            b(RowEdit::Delete { key: vec![cv("a", json!(2)), cv("id", json!(1))] }, &key).unwrap(),
            ["DELETE FROM `s`.`t` WHERE `id` = 1 AND `a` = 2"]
        );
        // 少一列 / 多一列 / 换成别的列 / 同一列两次：都拒绝
        assert!(b(RowEdit::Delete { key: vec![cv("id", json!(1))] }, &key).is_err());
        assert!(b(RowEdit::Delete { key: vec![cv("id", json!(1)), cv("a", json!(2)), cv("name", json!("x"))] }, &key).is_err());
        assert!(b(RowEdit::Delete { key: vec![cv("id", json!(1)), cv("name", json!("x"))] }, &key).is_err());
        assert!(b(RowEdit::Delete { key: vec![cv("id", json!(1)), cv("id", json!(1))] }, &key).is_err());
        // 没有定位列的表不能改 / 删
        assert!(b(RowEdit::Delete { key: vec![] }, &[]).is_err());
        assert!(b(RowEdit::Update { key: vec![], set: vec![cv("name", json!("x"))] }, &[]).is_err());
        // 不存在的列、空 SET、重复列、坏的十六进制、数组
        assert!(b(RowEdit::Insert { values: vec![cv("nope", json!(1))] }, &key).is_err());
        assert!(b(RowEdit::Update { key: vec![cv("id", json!(1)), cv("a", json!(2))], set: vec![] }, &key).is_err());
        assert!(b(RowEdit::Insert { values: vec![cv("name", json!("x")), cv("name", json!("y"))] }, &key).is_err());
        assert!(b(RowEdit::Insert { values: vec![cv("name", json!({"$hex": "zz"}))] }, &key).is_err());
        assert!(b(RowEdit::Insert { values: vec![cv("name", json!({"$hex": "ab", "x": 1}))] }, &key).is_err());
        assert!(b(RowEdit::Insert { values: vec![cv("name", json!([1]))] }, &key).is_err());
    }

    #[test]
    fn edits_deserialize_from_frontend_shape() {
        let v: Vec<RowEdit> = serde_json::from_value(json!([
            { "op": "update", "key": [{ "column": "id", "value": 1 }], "set": [{ "column": "name", "value": null }] },
            { "op": "insert", "values": [{ "column": "name", "value": "x" }] },
            { "op": "delete", "key": [{ "column": "id", "value": "2" }] },
        ]))
        .unwrap();
        assert!(matches!(&v[0], RowEdit::Update { set, .. } if set[0].value.is_null()));
        assert!(matches!(&v[1], RowEdit::Insert { values } if values.len() == 1));
        assert!(matches!(&v[2], RowEdit::Delete { key } if key[0].value == json!("2")));
    }
}
