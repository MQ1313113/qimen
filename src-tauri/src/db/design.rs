//! 表设计器：把「加列 / 删列 / 改名 / 改类型 / 改可空 / 改默认值 / 改注释 / 加索引 / 删索引 / 新建表」变成各库的 DDL。
//!
//! 原则：
//! - SQL 只在后端生成，执行前先给用户看（`design_preview`），确认后才执行（`design_apply`）。
//! - **只动用户改了的那一项**，不重写整列定义——重写很容易悄悄丢掉字符集、自增、ON UPDATE 这些属性。
//!   MySQL 的 MODIFY / CHANGE 语法要求给出完整定义，这里从 `SHOW CREATE TABLE` 取出该列的原文，只替换改动的片段。
//! - PostgreSQL / SQLite / SQL Server 的 DDL 可以放进事务：整批要么全成、要么全不成。
//!   MySQL / ClickHouse 的 DDL 不能回滚，失败时如实告诉用户前面几条已经生效。
//! - 做不到或有风险的（SQLite 改列类型、ClickHouse 的索引、SQL Server 的列注释和删默认值、MySQL 的生成列）直接拒绝并说明，
//!   不做「重建表再倒数据」这类隐含的大动作。
//! - 外键、主键变更、列顺序调整不在这一版里。

use std::collections::HashMap;
use std::time::Duration;

use serde::Deserialize;

use super::edit::{self, Flavor};
use super::{ColumnInfo, DbManager, Dialect, Session, meta};
use crate::error::{AppError, AppResult};

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnDef {
    pub name: String,
    /// 类型原文，如 `varchar(64)`、`numeric(10,2)`、`Nullable(String)`
    pub type_name: String,
    #[serde(default = "yes")]
    pub nullable: bool,
    /// 默认值表达式原文（`0`、`'abc'`、`CURRENT_TIMESTAMP`）；空 = 没有默认值
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub comment: Option<String>,
    /// 新建表时：是不是主键的一部分
    #[serde(default)]
    pub primary: bool,
    /// 新建表时：自增（MySQL AUTO_INCREMENT / SQLite AUTOINCREMENT / SQL Server IDENTITY）
    #[serde(default)]
    pub auto_increment: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DefaultChange {
    Set { value: String },
    Drop,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum DesignOp {
    AddColumn {
        column: ColumnDef,
    },
    DropColumn {
        name: String,
    },
    RenameColumn {
        name: String,
        to: String,
    },
    /// 只带改了的项；`comment: Some("")` 表示清空注释
    AlterColumn {
        name: String,
        #[serde(default)]
        type_name: Option<String>,
        #[serde(default)]
        nullable: Option<bool>,
        #[serde(default)]
        default: Option<DefaultChange>,
        #[serde(default)]
        comment: Option<String>,
    },
    AddIndex {
        name: String,
        columns: Vec<String>,
        #[serde(default)]
        unique: bool,
    },
    DropIndex {
        name: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexDef {
    pub name: String,
    pub columns: Vec<String>,
    #[serde(default)]
    pub unique: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableDef {
    pub name: String,
    pub columns: Vec<ColumnDef>,
    #[serde(default)]
    pub indexes: Vec<IndexDef>,
    #[serde(default)]
    pub comment: Option<String>,
}

// ---------------- 文本检查与扫描 ----------------

/// 在引号（' " `）和括号之外逐字符扫描，回调返回 false 时停止。回调参数：(字节位置, 字符)
fn scan_top_level(s: &str, mut f: impl FnMut(usize, char) -> bool) -> Result<(), &'static str> {
    let mut quote: Option<char> = None;
    let mut depth = 0i32;
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if let Some(q) = quote {
            if c == '\\' && q != '`' {
                it.next();
            } else if c == q {
                if it.peek().is_some_and(|n| n.1 == q) {
                    it.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return Err("括号不配对");
                }
            }
            _ if depth == 0 && !f(i, c) => return Ok(()),
            _ => {}
        }
    }
    if quote.is_some() {
        return Err("引号不配对");
    }
    if depth != 0 {
        return Err("括号不配对");
    }
    Ok(())
}

/// 用户手写的类型 / 默认值片段：不能为空、引号括号要配对、不能夹带分号或注释（否则就不止是一条语句了）
fn check_fragment(flavor: Flavor, nbe: bool, what: &str, s: &str) -> AppResult<String> {
    let t = s.trim();
    if t.is_empty() {
        return Err(AppError::Invalid(format!("{what}不能为空")));
    }
    match fragment_problem(flavor, nbe, t) {
        Some(why) => Err(AppError::Invalid(format!("{what}「{t}」{why}"))),
        None => Ok(t.to_string()),
    }
}

/// 片段有什么不对。引号、注释按这个库自己的规矩认——原来不管哪种库都按 MySQL 的来（反斜杠是转义、`#` 是注释）：
/// PostgreSQL / SQLite / SQL Server 里 `'C:\'` 是一个完整的字符串，却被说成「引号不配对」，默认值里带反斜杠的填不进去；
/// PostgreSQL 的 `#>>` 运算符被说成「不能包含注释」
///
/// `nbe`：MySQL 的会话开着 NO_BACKSLASH_ESCAPES——这时服务器也不把反斜杠当转义，照它的读法查
/// （不然 `'a\'; DROP TABLE t; -- '` 在我们眼里是一个字符串，服务器执行的却是两条语句）
fn fragment_problem(flavor: Flavor, nbe: bool, t: &str) -> Option<&'static str> {
    // '…' 和 "…" 里反斜杠是转义
    let backslash = (flavor == Flavor::Mysql && !nbe) || flavor == Flavor::ClickHouse;
    let backtick = matches!(flavor, Flavor::Mysql | Flavor::ClickHouse | Flavor::Sqlite);
    let bracket = matches!(flavor, Flavor::Sqlite | Flavor::Mssql);
    let hash_comment = matches!(flavor, Flavor::Mysql | Flavor::ClickHouse);
    let dollar_quote = matches!(flavor, Flavor::Pg | Flavor::ClickHouse);
    let c: Vec<char> = t.chars().collect();
    let ident = |x: char| x.is_alphanumeric() || x == '_';
    let mut depth = 0i32;
    let mut i = 0;
    while i < c.len() {
        let close = match c[i] {
            '\'' | '"' => Some(c[i]),
            '`' if backtick => Some('`'),
            '[' if bracket => Some(']'),
            _ => None,
        };
        if let Some(close) = close {
            let escapes = match c[i] {
                // PostgreSQL 的 E'…'：只有这种写法里反斜杠才是转义
                '\'' => backslash || (flavor == Flavor::Pg && i >= 1 && matches!(c[i - 1], 'E' | 'e') && (i < 2 || !ident(c[i - 2]))),
                '"' => backslash,
                _ => false,
            };
            i += 1;
            loop {
                match c.get(i) {
                    None => return Some("引号不配对"),
                    Some('\\') if escapes => i += 2,
                    Some(&x) if x == close => {
                        // 写两遍 = 引号本身
                        if c.get(i + 1) == Some(&close) {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    }
                    Some(_) => i += 1,
                }
            }
            continue;
        }
        match c[i] {
            ';' => return Some("不能包含分号"),
            '-' if c.get(i + 1) == Some(&'-') => return Some("不能包含注释（--）"),
            '/' if c.get(i + 1) == Some(&'*') => return Some("不能包含注释（/*）"),
            '#' if hash_comment => return Some("不能包含注释（#）"),
            // 美元引号（$$…$$、$tag$…$tag$）里面什么都可以有，这里不去认它的结尾：不让用
            '$' if dollar_quote && (i == 0 || !ident(c[i - 1])) => {
                let tag = c[i + 1..].iter().take_while(|x| ident(**x)).count();
                if c.get(i + 1 + tag) == Some(&'$') {
                    return Some("不能用美元引号（$$…$$），请用单引号");
                }
            }
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return Some("括号不配对");
                }
            }
            _ => {}
        }
        i += 1;
    }
    (depth != 0).then_some("括号不配对")
}

fn check_name(what: &str, s: &str) -> AppResult<String> {
    let t = s.trim();
    if t.is_empty() {
        return Err(AppError::Invalid(format!("{what}不能为空")));
    }
    if t.chars().any(|c| c.is_control()) {
        return Err(AppError::Invalid(format!("{what}里有不可见的控制字符")));
    }
    Ok(t.to_string())
}

fn opt_fragment(flavor: Flavor, nbe: bool, what: &str, s: &Option<String>) -> AppResult<Option<String>> {
    match s.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => Ok(Some(check_fragment(flavor, nbe, what, t)?)),
        None => Ok(None),
    }
}

// ---------------- MySQL：从 SHOW CREATE TABLE 取列定义并只改动一个片段 ----------------

/// `SHOW CREATE TABLE` 的输出 → 列名 → 该列定义原文（不含列名和行尾逗号）
pub fn mysql_column_defs(ddl: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for line in ddl.lines() {
        let l = line.trim();
        let Some(rest) = l.strip_prefix('`') else { continue };
        // 列名里的反引号写两遍
        let mut name = String::new();
        let mut it = rest.char_indices().peekable();
        let mut end = None;
        while let Some((i, c)) = it.next() {
            if c == '`' {
                if it.peek().is_some_and(|n| n.1 == '`') {
                    it.next();
                    name.push('`');
                } else {
                    end = Some(i);
                    break;
                }
            } else {
                name.push(c);
            }
        }
        if let Some(e) = end {
            let def = rest[e + 1..].trim().trim_end_matches(',').trim();
            if !def.is_empty() {
                out.insert(name, def.to_string());
            }
        }
    }
    out
}

/// 在引号和括号之外找关键字（不分大小写，前后必须是单词边界）；返回它在 `def` 里的字节位置
fn find_kw(def: &str, kw: &str, from: usize) -> Option<usize> {
    let upper = def.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut found = None;
    let _ = scan_top_level(def, |i, _| {
        if i < from || !upper[i..].starts_with(kw) {
            return true;
        }
        let before = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        let after = bytes.get(i + kw.len()).is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'));
        if before && after {
            found = Some(i);
            return false;
        }
        true
    });
    found
}

/// 从 `start` 起的那个「词」的结束位置：带引号的整段字符串、带括号的整段、或到下一个空白
fn token_end(def: &str, start: usize) -> usize {
    let s = &def[start..];
    let mut it = s.char_indices().peekable();
    let Some(&(_, first)) = it.peek() else { return def.len() };
    if first == '\'' || first == '"' {
        it.next();
        while let Some((i, c)) = it.next() {
            if c == '\\' {
                it.next();
            } else if c == first {
                if it.peek().is_some_and(|n| n.1 == first) {
                    it.next();
                } else {
                    return start + i + c.len_utf8();
                }
            }
        }
        return def.len();
    }
    let mut depth = 0;
    for (i, c) in it {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if c.is_whitespace() && depth <= 0 => return start + i,
            _ => {}
        }
    }
    def.len()
}

/// 去掉 `kw 后面一个词` 这一段（如 `CHARACTER SET utf8mb4`、`COMMENT '…'`）
fn remove_clause(def: &str, kw: &str) -> String {
    let Some(p) = find_kw(def, kw, 0) else { return def.to_string() };
    let value_start = p + kw.len() + def[p + kw.len()..].len() - def[p + kw.len()..].trim_start().len();
    let end = token_end(def, value_start);
    format!("{} {}", def[..p].trim_end(), def[end..].trim_start()).trim().to_string()
}

fn mysql_is_text_type(t: &str) -> bool {
    let t = t.trim().to_ascii_lowercase();
    ["char", "varchar", "tinytext", "text", "mediumtext", "longtext", "enum", "set"].iter().any(|p| t.starts_with(p))
}

/// 列定义原文里，类型后面第一个属性的位置（类型到这里结束）
fn mysql_type_end(def: &str) -> usize {
    ["CHARACTER SET", "COLLATE", "NOT NULL", "NULL", "DEFAULT", "AUTO_INCREMENT", "COMMENT", "GENERATED", "AS", "ON UPDATE", "INVISIBLE", "VIRTUAL", "STORED", "SRID", "COLUMN_FORMAT", "STORAGE"]
        .iter()
        .filter_map(|k| find_kw(def, k, 0))
        .min()
        .unwrap_or(def.len())
}

/// MySQL 的会话开着 NO_BACKSLASH_ESCAPES 时，服务器给的列定义（SHOW CREATE TABLE）仍然是照「反斜杠是转义」写的
/// （在真的 MySQL 上看过：默认值 `a\b` 两种模式下给的都是 `'a\\b'`）。里面有反斜杠的话，原样发回去
/// 读出来就不是原来的值了（默认值、注释、ENUM 的取值里的一个反斜杠变成两个）：这样的列不改，说清怎么办
fn mysql_def_as_given(d: &dyn Dialect, name: &str, def: &str) -> AppResult<()> {
    if d.no_backslash() && def.contains('\\') {
        return Err(AppError::Invalid(format!(
            "列 {name} 原来的定义里有反斜杠（默认值、注释或 ENUM 的取值），而这个会话开着 NO_BACKSLASH_ESCAPES：服务器给出的原定义在这种会话里读出来不是原来的值，所以没有改。请先在查询页里执行 SET SESSION sql_mode = REPLACE(@@sql_mode, 'NO_BACKSLASH_ESCAPES', '')，改完表结构再把它放回去"
        )));
    }
    Ok(())
}

/// 只替换改动的片段，其余原样保留
pub fn mysql_rewrite(def: &str, d: &dyn Dialect, new_type: Option<&str>, nullable: Option<bool>, comment: Option<&str>) -> AppResult<String> {
    if find_kw(def, "GENERATED", 0).is_some() || find_kw(def, "VIRTUAL", 0).is_some() || find_kw(def, "STORED", 0).is_some() {
        return Err(AppError::Invalid("这是生成列（由表达式计算出来的），请用 SQL 修改".into()));
    }
    let mut def = def.trim().to_string();
    if let Some(t) = new_type {
        let end = mysql_type_end(&def);
        let mut rest = def[end..].to_string();
        if !mysql_is_text_type(t) {
            // 新类型不是文本：字符集 / 排序规则不能再带着
            rest = remove_clause(&rest, "CHARACTER SET");
            rest = remove_clause(&rest, "COLLATE");
        }
        def = format!("{t} {}", rest.trim()).trim().to_string();
    }
    if let Some(n) = nullable {
        // 先去掉现有的 NOT NULL，或单独出现的 NULL（DEFAULT NULL 里的不算）
        if let Some(p) = find_kw(&def, "NOT NULL", 0) {
            def = format!("{} {}", def[..p].trim_end(), def[p + 8..].trim_start()).trim().to_string();
        } else {
            let mut from = 0;
            while let Some(p) = find_kw(&def, "NULL", from) {
                if def[..p].trim_end().to_ascii_uppercase().ends_with("DEFAULT") {
                    from = p + 4;
                    continue;
                }
                def = format!("{} {}", def[..p].trim_end(), def[p + 4..].trim_start()).trim().to_string();
                break;
            }
        }
        if !n {
            // 不可空的列不能再留着 DEFAULT NULL
            if let Some(p) = find_kw(&def, "DEFAULT", 0)
                && def[p + 7..].trim_start().to_ascii_uppercase().starts_with("NULL")
                && find_kw(&def, "NULL", p) == Some(p + 7 + (def[p + 7..].len() - def[p + 7..].trim_start().len()))
            {
                let null_at = find_kw(&def, "NULL", p).unwrap_or(p);
                def = format!("{} {}", def[..p].trim_end(), def[null_at + 4..].trim_start()).trim().to_string();
            }
        }
        // 插到类型（和字符集 / 排序规则）之后、其他属性之前
        let at = ["DEFAULT", "AUTO_INCREMENT", "COMMENT", "ON UPDATE", "INVISIBLE", "SRID", "COLUMN_FORMAT", "STORAGE"].iter().filter_map(|k| find_kw(&def, k, 0)).min().unwrap_or(def.len());
        def = format!("{} {} {}", def[..at].trim_end(), if n { "NULL" } else { "NOT NULL" }, def[at..].trim_start()).trim().to_string();
    }
    if let Some(c) = comment {
        def = remove_clause(&def, "COMMENT");
        if !c.is_empty() {
            def = format!("{def} COMMENT {}", d.quote_str(c));
        }
    }
    Ok(def)
}

// ---------------- 生成语句 ----------------

/// 新增列 / 建表时一列的定义（不含列名）
fn column_clause(flavor: Flavor, d: &dyn Dialect, c: &ColumnDef, in_create: bool) -> AppResult<String> {
    let ty = check_fragment(flavor, d.no_backslash(), "类型", &c.type_name)?;
    let default = opt_fragment(flavor, d.no_backslash(), "默认值", &c.default)?;
    let comment = c.comment.as_deref().map(str::trim).filter(|t| !t.is_empty());
    let mut s = ty;
    match flavor {
        Flavor::ClickHouse => {}
        Flavor::Mysql | Flavor::Mssql => s.push_str(if c.nullable && !c.primary { " NULL" } else { " NOT NULL" }),
        Flavor::Pg | Flavor::Sqlite => {
            if !c.nullable || c.primary {
                s.push_str(" NOT NULL");
            }
        }
    }
    if let Some(dv) = default {
        s.push_str(&format!(" DEFAULT {dv}"));
    }
    if in_create && c.auto_increment {
        match flavor {
            Flavor::Mysql => s.push_str(" AUTO_INCREMENT"),
            Flavor::Mssql => s.push_str(" IDENTITY(1,1)"),
            // SQLite 的自增只能写在「单列整数主键」上，建表时单独处理；PG 用 serial 类型，ClickHouse 没有自增
            _ => {}
        }
    }
    if let Some(cm) = comment {
        match flavor {
            Flavor::Mysql | Flavor::ClickHouse => s.push_str(&format!(" COMMENT {}", d.quote_str(cm))),
            // PG 用单独的 COMMENT ON 语句；SQLite / SQL Server 这里不支持
            _ => {}
        }
    }
    Ok(s)
}

fn index_columns(d: &dyn Dialect, columns: &[String]) -> AppResult<String> {
    if columns.is_empty() {
        return Err(AppError::Invalid("索引至少要有一列".into()));
    }
    Ok(columns.iter().map(|c| check_name("索引的列名", c).map(|c| d.quote_ident(&c))).collect::<AppResult<Vec<_>>>()?.join(", "))
}

fn create_index(flavor: Flavor, d: &dyn Dialect, schema: &str, table: &str, name: &str, columns: &[String], unique: bool) -> AppResult<String> {
    if flavor == Flavor::ClickHouse {
        return Err(AppError::Invalid("ClickHouse 的索引是跳数索引，和普通索引不是一回事，请用 SQL 管理".into()));
    }
    let name = check_name("索引名", name)?;
    let cols = index_columns(d, columns)?;
    let u = if unique { "UNIQUE " } else { "" };
    Ok(match flavor {
        // SQLite：库名跟着索引名，表名不能带库名
        Flavor::Sqlite => format!("CREATE {u}INDEX {}.{} ON {} ({cols})", d.quote_ident(schema), d.quote_ident(&name), d.quote_ident(table)),
        _ => format!("CREATE {u}INDEX {} ON {} ({cols})", d.quote_ident(&name), d.qualified(schema, table)),
    })
}

fn pg_comment(d: &dyn Dialect, target: &str, text: Option<&str>) -> String {
    match text.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => format!("COMMENT ON {target} IS {}", d.quote_str(t)),
        None => format!("COMMENT ON {target} IS NULL"),
    }
}

/// 改表：生成整批语句。`cols` 是表当前的列；`ddl` 是 MySQL 的 `SHOW CREATE TABLE` 输出（别的库不用）。
pub fn plan_alter(flavor: Flavor, d: &dyn Dialect, schema: &str, table: &str, cols: &[ColumnInfo], ddl: Option<&str>, ops: &[DesignOp]) -> AppResult<Vec<String>> {
    if ops.is_empty() {
        return Err(AppError::Invalid("没有要应用的修改".into()));
    }
    let t = d.qualified(schema, table);
    // 边生成边维护「改到这一步时表里有哪些列」：改名之后的操作要能用新名字找到它
    let mut live: Vec<(String, String, bool)> = cols.iter().map(|c| (c.name.clone(), c.type_name.clone(), c.nullable)).collect();
    let mut defs = ddl.map(mysql_column_defs).unwrap_or_default();
    let mut out = Vec::new();
    let pos = |live: &[(String, String, bool)], name: &str| live.iter().position(|c| c.0 == name).ok_or_else(|| AppError::Invalid(format!("表里没有列 {name}（可能已被别人改动，请刷新）")));
    for op in ops {
        match op {
            DesignOp::AddColumn { column } => {
                let name = check_name("列名", &column.name)?;
                if live.iter().any(|c| c.0 == name) {
                    return Err(AppError::Invalid(format!("列 {name} 已经存在")));
                }
                let clause = column_clause(flavor, d, column, false)?;
                let q = d.quote_ident(&name);
                out.push(match flavor {
                    Flavor::Mssql => format!("ALTER TABLE {t} ADD {q} {clause}"),
                    _ => format!("ALTER TABLE {t} ADD COLUMN {q} {clause}"),
                });
                if let Some(cm) = column.comment.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
                    match flavor {
                        Flavor::Pg => out.push(pg_comment(d, &format!("COLUMN {t}.{q}"), Some(cm))),
                        Flavor::Sqlite => return Err(AppError::Invalid("SQLite 不支持列注释".into())),
                        Flavor::Mssql => return Err(AppError::Invalid("SQL Server 的列注释是扩展属性，请用 SQL（sp_addextendedproperty）".into())),
                        _ => {}
                    }
                }
                defs.insert(name.clone(), clause);
                live.push((name, column.type_name.trim().to_string(), column.nullable));
            }
            DesignOp::DropColumn { name } => {
                let i = pos(&live, name)?;
                if live.len() == 1 {
                    return Err(AppError::Invalid("表至少要保留一列".into()));
                }
                let q = d.quote_ident(name);
                out.push(format!("ALTER TABLE {t} DROP COLUMN {q}"));
                live.remove(i);
                defs.remove(name);
            }
            DesignOp::RenameColumn { name, to } => {
                let i = pos(&live, name)?;
                let to = check_name("新列名", to)?;
                if live.iter().any(|c| c.0 == to) {
                    return Err(AppError::Invalid(format!("列 {to} 已经存在")));
                }
                let (q, q2) = (d.quote_ident(name), d.quote_ident(&to));
                out.push(match flavor {
                    Flavor::Mysql => {
                        // CHANGE 在所有版本都能用（RENAME COLUMN 要 8.0 / MariaDB 10.5），但必须带完整定义：用原文
                        let def = defs.get(name).cloned().ok_or_else(|| AppError::Internal(format!("没有从建表语句里找到列 {name} 的定义")))?;
                        mysql_def_as_given(d, name, &def)?;
                        format!("ALTER TABLE {t} CHANGE COLUMN {q} {q2} {def}")
                    }
                    Flavor::Mssql => format!("EXEC sp_rename {}, {}, N'COLUMN'", d.quote_str(&format!("{t}.{q}")), d.quote_str(&to)),
                    _ => format!("ALTER TABLE {t} RENAME COLUMN {q} TO {q2}"),
                });
                if let Some(def) = defs.remove(name) {
                    defs.insert(to.clone(), def);
                }
                live[i].0 = to;
            }
            DesignOp::AlterColumn { name, type_name, nullable, default, comment } => {
                let i = pos(&live, name)?;
                let q = d.quote_ident(name);
                let ty = match type_name {
                    Some(x) => Some(check_fragment(flavor, d.no_backslash(), "类型", x)?),
                    None => None,
                };
                let default = match default {
                    Some(DefaultChange::Set { value }) => Some(Some(check_fragment(flavor, d.no_backslash(), "默认值", value)?)),
                    Some(DefaultChange::Drop) => Some(None),
                    None => None,
                };
                if ty.is_none() && nullable.is_none() && default.is_none() && comment.is_none() {
                    return Err(AppError::Invalid(format!("列 {name} 没有要改的内容")));
                }
                match flavor {
                    Flavor::Mysql => {
                        if ty.is_some() || nullable.is_some() || comment.is_some() {
                            let old = defs.get(name).cloned().ok_or_else(|| AppError::Internal(format!("没有从建表语句里找到列 {name} 的定义")))?;
                            mysql_def_as_given(d, name, &old)?;
                            let new = mysql_rewrite(&old, d, ty.as_deref(), *nullable, comment.as_deref().map(str::trim))?;
                            out.push(format!("ALTER TABLE {t} MODIFY COLUMN {q} {new}"));
                            defs.insert(name.clone(), new);
                        }
                        match &default {
                            Some(Some(v)) => out.push(format!("ALTER TABLE {t} ALTER COLUMN {q} SET DEFAULT {v}")),
                            Some(None) => out.push(format!("ALTER TABLE {t} ALTER COLUMN {q} DROP DEFAULT")),
                            None => {}
                        }
                    }
                    Flavor::Pg => {
                        if let Some(x) = &ty {
                            out.push(format!("ALTER TABLE {t} ALTER COLUMN {q} TYPE {x}"));
                        }
                        // 先处理默认值再收紧可空（NOT NULL 之前把默认值准备好）
                        match &default {
                            Some(Some(v)) => out.push(format!("ALTER TABLE {t} ALTER COLUMN {q} SET DEFAULT {v}")),
                            Some(None) => out.push(format!("ALTER TABLE {t} ALTER COLUMN {q} DROP DEFAULT")),
                            None => {}
                        }
                        match nullable {
                            Some(true) => out.push(format!("ALTER TABLE {t} ALTER COLUMN {q} DROP NOT NULL")),
                            Some(false) => out.push(format!("ALTER TABLE {t} ALTER COLUMN {q} SET NOT NULL")),
                            None => {}
                        }
                        if let Some(c) = comment {
                            out.push(pg_comment(d, &format!("COLUMN {t}.{q}"), Some(c)));
                        }
                    }
                    Flavor::ClickHouse => {
                        if nullable.is_some() {
                            return Err(AppError::Invalid("ClickHouse 的可空写在类型里：把类型改成 Nullable(…) 或去掉 Nullable".into()));
                        }
                        if let Some(x) = &ty {
                            out.push(format!("ALTER TABLE {t} MODIFY COLUMN {q} {x}"));
                        }
                        match &default {
                            Some(Some(v)) => out.push(format!("ALTER TABLE {t} MODIFY COLUMN {q} DEFAULT {v}")),
                            Some(None) => out.push(format!("ALTER TABLE {t} MODIFY COLUMN {q} REMOVE DEFAULT")),
                            None => {}
                        }
                        if let Some(c) = comment {
                            out.push(format!("ALTER TABLE {t} COMMENT COLUMN {q} {}", d.quote_str(c.trim())));
                        }
                    }
                    Flavor::Sqlite => {
                        return Err(AppError::Invalid("SQLite 不支持修改已有列的类型、可空、默认值和注释（只能加列、删列、改列名）。要改只能重建表，请用 SQL 操作".into()));
                    }
                    Flavor::Mssql => {
                        if comment.is_some() {
                            return Err(AppError::Invalid("SQL Server 的列注释是扩展属性，请用 SQL（sp_addextendedproperty / sp_updateextendedproperty）".into()));
                        }
                        if ty.is_some() || nullable.is_some() {
                            // ALTER COLUMN 必须同时写类型和可空：没改的那一项用现在的值
                            let x = ty.clone().unwrap_or_else(|| live[i].1.clone());
                            let n = nullable.unwrap_or(live[i].2);
                            out.push(format!("ALTER TABLE {t} ALTER COLUMN {q} {x} {}", if n { "NULL" } else { "NOT NULL" }));
                        }
                        match &default {
                            Some(Some(v)) => out.push(format!("ALTER TABLE {t} ADD DEFAULT {v} FOR {q}")),
                            Some(None) => return Err(AppError::Invalid("SQL Server 的默认值是一个带名字的约束，删除它要先查出约束名，请用 SQL（ALTER TABLE … DROP CONSTRAINT …）".into())),
                            None => {}
                        }
                    }
                }
                if let Some(x) = ty {
                    live[i].1 = x;
                }
                if let Some(n) = nullable {
                    live[i].2 = *n;
                }
            }
            DesignOp::AddIndex { name, columns, unique } => {
                for c in columns {
                    pos(&live, c)?;
                }
                out.push(create_index(flavor, d, schema, table, name, columns, *unique)?);
            }
            DesignOp::DropIndex { name } => {
                let name = check_name("索引名", name)?;
                let q = d.quote_ident(&name);
                out.push(match flavor {
                    Flavor::ClickHouse => return Err(AppError::Invalid("ClickHouse 的索引是跳数索引，请用 SQL 管理".into())),
                    Flavor::Mysql | Flavor::Mssql => format!("DROP INDEX {q} ON {t}"),
                    Flavor::Pg | Flavor::Sqlite => format!("DROP INDEX {}.{q}", d.quote_ident(schema)),
                });
            }
        }
    }
    Ok(out)
}

/// 新建表：CREATE TABLE，外加注释 / 索引各自的语句
pub fn plan_create(flavor: Flavor, d: &dyn Dialect, schema: &str, def: &TableDef) -> AppResult<Vec<String>> {
    let table = check_name("表名", &def.name)?;
    if def.columns.is_empty() {
        return Err(AppError::Invalid("至少要有一列".into()));
    }
    let t = d.qualified(schema, &table);
    let mut names: Vec<String> = Vec::new();
    for c in &def.columns {
        let n = check_name("列名", &c.name)?;
        if names.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
            return Err(AppError::Invalid(format!("列名 {n} 重复了")));
        }
        names.push(n);
    }
    let pk: Vec<&ColumnDef> = def.columns.iter().filter(|c| c.primary).collect();
    let autos: Vec<&ColumnDef> = def.columns.iter().filter(|c| c.auto_increment).collect();
    if autos.len() > 1 {
        return Err(AppError::Invalid("一张表只能有一个自增列".into()));
    }
    if let Some(a) = autos.first() {
        match flavor {
            Flavor::Pg => return Err(AppError::Invalid("PostgreSQL 的自增请把类型写成 serial / bigserial".into())),
            Flavor::ClickHouse => return Err(AppError::Invalid("ClickHouse 没有自增列".into())),
            Flavor::Mysql | Flavor::Sqlite if !a.primary => return Err(AppError::Invalid("自增列必须是主键".into())),
            Flavor::Sqlite if pk.len() != 1 || !a.type_name.trim().eq_ignore_ascii_case("integer") => {
                return Err(AppError::Invalid("SQLite 的自增只能用在「单独一列、类型为 INTEGER」的主键上".into()));
            }
            _ => {}
        }
    }
    // SQLite：自增要把 PRIMARY KEY AUTOINCREMENT 直接写在那一列后面
    let sqlite_inline_pk = flavor == Flavor::Sqlite && !autos.is_empty();
    let mut lines = Vec::new();
    for (c, n) in def.columns.iter().zip(&names) {
        let mut clause = column_clause(flavor, d, c, true)?;
        if sqlite_inline_pk && c.primary {
            clause = format!("{} PRIMARY KEY AUTOINCREMENT", check_fragment(flavor, d.no_backslash(), "类型", &c.type_name)?);
            if let Some(dv) = opt_fragment(flavor, d.no_backslash(), "默认值", &c.default)? {
                clause.push_str(&format!(" DEFAULT {dv}"));
            }
        }
        lines.push(format!("  {} {clause}", d.quote_ident(n)));
    }
    let pk_cols = pk.iter().map(|c| d.quote_ident(c.name.trim())).collect::<Vec<_>>().join(", ");
    if !pk.is_empty() && !sqlite_inline_pk && flavor != Flavor::ClickHouse {
        lines.push(format!("  PRIMARY KEY ({pk_cols})"));
    }
    let comment = def.comment.as_deref().map(str::trim).filter(|x| !x.is_empty());
    let mut create = format!("CREATE TABLE {t} (\n{}\n)", lines.join(",\n"));
    match flavor {
        Flavor::ClickHouse => {
            create.push_str(&format!(" ENGINE = MergeTree ORDER BY {}", if pk.is_empty() { "tuple()".to_string() } else { format!("({pk_cols})") }));
            if let Some(c) = comment {
                create.push_str(&format!(" COMMENT {}", d.quote_str(c)));
            }
        }
        Flavor::Mysql => {
            if let Some(c) = comment {
                create.push_str(&format!(" COMMENT={}", d.quote_str(c)));
            }
        }
        _ => {}
    }
    let mut out = vec![create];
    if flavor == Flavor::Pg {
        if let Some(c) = comment {
            out.push(pg_comment(d, &format!("TABLE {t}"), Some(c)));
        }
        for (c, n) in def.columns.iter().zip(&names) {
            if let Some(cm) = c.comment.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
                out.push(pg_comment(d, &format!("COLUMN {t}.{}", d.quote_ident(n)), Some(cm)));
            }
        }
    }
    let mut ix_names: Vec<&str> = Vec::new();
    for ix in &def.indexes {
        for c in &ix.columns {
            if !names.iter().any(|n| n == c.trim()) {
                return Err(AppError::Invalid(format!("索引 {} 用到了不存在的列 {c}", ix.name)));
            }
        }
        if ix_names.contains(&ix.name.trim()) {
            return Err(AppError::Invalid(format!("索引名 {} 重复了", ix.name)));
        }
        ix_names.push(ix.name.trim());
        out.push(create_index(flavor, d, schema, &table, &ix.name, &ix.columns, ix.unique)?);
    }
    Ok(out)
}

// ---------------- 执行 ----------------

/// 这些库的 DDL 能放进事务里回滚
fn ddl_tx(flavor: Flavor) -> Option<(&'static str, &'static str, &'static str)> {
    match flavor {
        Flavor::Pg | Flavor::Sqlite | Flavor::Mssql => flavor.tx(),
        Flavor::Mysql | Flavor::ClickHouse => None,
    }
}

async fn run_ddl(s: &Session, schema: &str, statements: &[String]) -> AppResult<()> {
    let tx = ddl_tx(Flavor::of(&s.driver));
    let _gate = s.gate.write().await;
    s.refuse_inside_user_tx("改表结构").await?;
    if let Some((begin, _, _)) = tx {
        edit::run(s, begin, schema).await.map_err(|e| AppError::Sql(format!("无法开始事务，没有做任何修改：{e}")))?;
    }
    for (i, sql) in statements.iter().enumerate() {
        // 改表结构的语句可以跑很久（大表要重建），不用改数据的那个 60 秒
        if let Err(e) = edit::run_within(s, sql, schema, edit::DDL_TIMEOUT).await {
            let head = match tx {
                Some((_, _, rollback)) => match tokio::time::timeout(Duration::from_secs(15), s.driver.execute(rollback, Some(schema), 1)).await {
                    Ok(Ok(_)) => format!("第 {} 条语句没有成功，全部修改已回滚，表结构没有变化。", i + 1),
                    _ => format!("第 {} 条语句没有成功，回滚命令也没有发送成功（连接可能已断开，断开后服务端会自动回滚）。请重新连接后核对表结构。", i + 1),
                },
                None if i == 0 => "第 1 条语句没有成功，表结构没有变化。".to_string(),
                None => format!("第 {} 条语句没有成功。这个库的结构修改不能回滚，前 {i} 条已经生效，请刷新后核对。", i + 1),
            };
            return Err(AppError::Sql(format!("{head}\n原因：{e}\n{sql}")));
        }
    }
    if let Some((_, commit, rollback)) = tx
        && let Err(e) = edit::run(s, commit, schema).await
    {
        let _ = tokio::time::timeout(Duration::from_secs(15), s.driver.execute(rollback, Some(schema), 1)).await;
        return Err(AppError::Sql(format!("提交事务失败，修改没有生效：{e}")));
    }
    Ok(())
}

fn check_writable(s: &Session) -> AppResult<()> {
    if s.read_only {
        return Err(AppError::Invalid("该连接是只读模式，不能修改表结构（可在连接设置里关闭只读）".into()));
    }
    Ok(())
}

impl DbManager {
    async fn plan_alter_for(&self, s: &Session, schema: &str, table: &str, ops: &[DesignOp]) -> AppResult<Vec<String>> {
        check_writable(s)?;
        let flavor = Flavor::of(&s.driver);
        let cols = meta(s.driver.columns(schema, table)).await?;
        if cols.is_empty() {
            return Err(AppError::NotFound(format!("表 {schema}.{table} 不存在或没有列")));
        }
        let ddl = if flavor == Flavor::Mysql { Some(meta(s.driver.ddl(schema, table)).await?) } else { None };
        plan_alter(flavor, s.driver.dialect(), schema, table, &cols, ddl.as_deref(), ops)
    }

    /// 只生成 SQL，不执行
    pub async fn design_preview(&self, conn_id: String, schema: String, table: String, ops: Vec<DesignOp>) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        self.plan_alter_for(&s, &schema, &table, &ops).await
    }

    /// 执行改表。生产连接需 `confirmed`（前端在预览框里确认后带上）。
    pub async fn design_apply(&self, conn_id: String, schema: String, table: String, ops: Vec<DesignOp>, confirmed: bool) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        let statements = self.plan_alter_for(&s, &schema, &table, &ops).await?;
        if s.protected && !confirmed {
            return Err(AppError::NeedsConfirm(format!("生产环境：将修改 {schema}.{table} 的表结构（{} 条语句）", statements.len())));
        }
        run_ddl(&s, &schema, &statements).await?;
        Ok(statements)
    }

    pub async fn create_table_preview(&self, conn_id: String, schema: String, def: TableDef) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        check_writable(&s)?;
        plan_create(Flavor::of(&s.driver), s.driver.dialect(), &schema, &def)
    }

    pub async fn create_table_apply(&self, conn_id: String, schema: String, def: TableDef, confirmed: bool) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        check_writable(&s)?;
        let statements = plan_create(Flavor::of(&s.driver), s.driver.dialect(), &schema, &def)?;
        if s.protected && !confirmed {
            return Err(AppError::NeedsConfirm(format!("生产环境：将在 {schema} 里新建表 {}", def.name.trim())));
        }
        run_ddl(&s, &schema, &statements).await?;
        Ok(statements)
    }
}

#[cfg(test)]
mod tests {
    use super::super::BacktickDialect;
    use super::*;

    const D: BacktickDialect = BacktickDialect { numeric_prefixes: &["int"] };

    fn col(name: &str, ty: &str, nullable: bool) -> ColumnInfo {
        ColumnInfo { name: name.into(), type_name: ty.into(), nullable, default: None, key: None, extra: None, comment: None }
    }
    fn cdef(name: &str, ty: &str) -> ColumnDef {
        ColumnDef { name: name.into(), type_name: ty.into(), nullable: true, default: None, comment: None, primary: false, auto_increment: false }
    }

    const SHOW_CREATE: &str = "CREATE TABLE `t` (\n  `id` int unsigned NOT NULL AUTO_INCREMENT,\n  `name` varchar(64) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'a,b' COMMENT 'it''s (x), NOT NULL',\n  `note` text,\n  `ts` timestamp NULL DEFAULT NULL ON UPDATE CURRENT_TIMESTAMP,\n  `amt` decimal(10,2) DEFAULT '0.00',\n  `we``ird` int DEFAULT NULL,\n  `gen` int GENERATED ALWAYS AS ((`id` + 1)) VIRTUAL,\n  PRIMARY KEY (`id`),\n  KEY `idx_name` (`name`)\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4";

    #[test]
    fn reads_column_definitions_from_show_create() {
        let d = mysql_column_defs(SHOW_CREATE);
        assert_eq!(d.len(), 7, "键的行不算列");
        assert_eq!(d["id"], "int unsigned NOT NULL AUTO_INCREMENT");
        assert_eq!(d["name"], "varchar(64) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'a,b' COMMENT 'it''s (x), NOT NULL'");
        assert_eq!(d["note"], "text");
        assert_eq!(d["we`ird"], "int DEFAULT NULL");
    }

    #[test]
    fn mysql_rewrite_touches_only_what_changed() {
        let d = mysql_column_defs(SHOW_CREATE);
        let rw = |name: &str, ty: Option<&str>, n: Option<bool>, c: Option<&str>| mysql_rewrite(&d[name], &D, ty, n, c).unwrap();
        // 改类型：字符集、排序规则、默认值、注释原样保留；注释里的 NOT NULL / 括号 / 逗号不受干扰
        assert_eq!(rw("name", Some("varchar(128)"), None, None), "varchar(128) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'a,b' COMMENT 'it''s (x), NOT NULL'");
        // 改成非文本类型：字符集和排序规则去掉
        assert_eq!(rw("name", Some("int"), None, None), "int NOT NULL DEFAULT 'a,b' COMMENT 'it''s (x), NOT NULL'");
        // 自增保留
        assert_eq!(rw("id", Some("bigint unsigned"), None, None), "bigint unsigned NOT NULL AUTO_INCREMENT");
        // 改可空：NOT NULL ↔ NULL，位置在类型（和字符集）之后
        assert_eq!(rw("name", None, Some(true), None), "varchar(64) CHARACTER SET latin1 COLLATE latin1_bin NULL DEFAULT 'a,b' COMMENT 'it''s (x), NOT NULL'");
        assert_eq!(rw("note", None, Some(false), None), "text NOT NULL");
        assert_eq!(rw("amt", None, Some(false), None), "decimal(10,2) NOT NULL DEFAULT '0.00'");
        // 改成不可空时 DEFAULT NULL 不能留；ON UPDATE 保留
        assert_eq!(rw("ts", None, Some(false), None), "timestamp NOT NULL ON UPDATE CURRENT_TIMESTAMP");
        assert_eq!(rw("we`ird", None, Some(false), None), "int NOT NULL");
        // 显式的 NULL 不会重复
        assert_eq!(rw("ts", None, Some(true), None), "timestamp NULL DEFAULT NULL ON UPDATE CURRENT_TIMESTAMP");
        // 改注释 / 清空注释 / 加注释
        assert_eq!(rw("name", None, None, Some("新 'x'")), "varchar(64) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'a,b' COMMENT '新 \\'x\\''");
        assert_eq!(rw("name", None, None, Some("")), "varchar(64) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'a,b'");
        assert_eq!(rw("note", None, None, Some("备注")), "text COMMENT '备注'");
        // 生成列拒绝
        assert!(mysql_rewrite(&d["gen"], &D, Some("bigint"), None, None).is_err());
    }

    /// MySQL 的会话开着 NO_BACKSLASH_ESCAPES：原定义里有反斜杠的列不改（原样发回去读出来不是原来的值），别的列照常
    #[test]
    fn mysql_columns_whose_definition_has_a_backslash_are_left_alone_under_no_backslash_escapes() {
        use super::super::NoBackslashDialect;
        const N: NoBackslashDialect = NoBackslashDialect { numeric_prefixes: &["int"] };
        let ddl = "CREATE TABLE `t` (\n  `id` int NOT NULL,\n  `path` varchar(64) DEFAULT 'a\\\\b' COMMENT 'plain',\n  `note` varchar(64) DEFAULT 'x''y' COMMENT 'no slash',\n  PRIMARY KEY (`id`)\n) ENGINE=InnoDB";
        let cols = [col("id", "int", false), col("path", "varchar(64)", true), col("note", "varchar(64)", true)];
        let alter = |name: &str| vec![DesignOp::AlterColumn { name: name.into(), type_name: Some("varchar(128)".into()), nullable: None, default: None, comment: None }];
        let rename = |name: &str| vec![DesignOp::RenameColumn { name: name.into(), to: "renamed".into() }];
        for ops in [alter("path"), rename("path")] {
            let e = plan_alter(Flavor::Mysql, &N, "s", "t", &cols, Some(ddl), &ops).unwrap_err().to_string();
            assert!(e.contains("列 path") && e.contains("NO_BACKSLASH_ESCAPES") && e.contains("没有改"), "{e}");
            // 普通的会话里照常：原样发回去，服务器读出来就是原来的值
            let v = plan_alter(Flavor::Mysql, &D, "s", "t", &cols, Some(ddl), &ops).unwrap();
            assert!(v[0].contains(r"DEFAULT 'a\\b'"), "{v:?}");
        }
        // 没有反斜杠的列：两种会话里都改得了；注释照这个会话的写法写（引号写两遍，反斜杠就是反斜杠）
        assert_eq!(plan_alter(Flavor::Mysql, &N, "s", "t", &cols, Some(ddl), &alter("note")).unwrap(), ["ALTER TABLE `s`.`t` MODIFY COLUMN `note` varchar(128) DEFAULT 'x''y' COMMENT 'no slash'"]);
        let ops = vec![DesignOp::AlterColumn { name: "note".into(), type_name: None, nullable: None, default: None, comment: Some(r"C:\dir's".into()) }];
        assert_eq!(plan_alter(Flavor::Mysql, &N, "s", "t", &cols, Some(ddl), &ops).unwrap(), [r"ALTER TABLE `s`.`t` MODIFY COLUMN `note` varchar(64) DEFAULT 'x''y' COMMENT 'C:\dir''s'"]);
        // 删列不用带原定义：照常
        assert!(plan_alter(Flavor::Mysql, &N, "s", "t", &cols, Some(ddl), &[DesignOp::DropColumn { name: "path".into() }]).is_ok());
        // 手写的默认值照这个会话的读法查
        let set = |v: &str| vec![DesignOp::AlterColumn { name: "note".into(), type_name: None, nullable: None, default: Some(DefaultChange::Set { value: v.into() }), comment: None }];
        assert_eq!(plan_alter(Flavor::Mysql, &N, "s", "t", &cols, Some(ddl), &set(r"'C:\'")).unwrap(), [r"ALTER TABLE `s`.`t` ALTER COLUMN `note` SET DEFAULT 'C:\'"]);
        assert!(plan_alter(Flavor::Mysql, &D, "s", "t", &cols, Some(ddl), &set(r"'C:\'")).unwrap_err().to_string().contains("引号不配对"));
        assert!(plan_alter(Flavor::Mysql, &N, "s", "t", &cols, Some(ddl), &set(r"'a\'; DROP TABLE t; -- '")).unwrap_err().to_string().contains("分号"));
    }

    #[test]
    fn fragments_cannot_smuggle_statements() {
        for ok in ["varchar(64)", "numeric(10, 2)", "'a;b'", "'it''s -- fine'", "CURRENT_TIMESTAMP", "Nullable(String)", "enum('a','b')", "(now() + 1)", "\"x\""] {
            assert!(check_fragment(Flavor::Mysql, false, "类型", ok).is_ok(), "{ok}");
        }
        for bad in ["", "  ", "int; DROP TABLE t", "int -- x", "int /* x */", "int # x", "varchar(64", "'abc", "int)", "(1;2)"] {
            assert!(check_fragment(Flavor::Mysql, false, "类型", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn fragments_are_read_by_each_databases_own_quoting_rules() {
        use Flavor::*;
        let ok = |f: Flavor, s: &str| assert!(check_fragment(f, false, "默认值", s).is_ok(), "{f:?} 应该收下 {s}：{:?}", check_fragment(f, false, "默认值", s));
        let why = |f: Flavor, s: &str| check_fragment(f, false, "默认值", s).expect_err(&format!("{f:?} 不该收下 {s}")).to_string();
        // MySQL 的会话开着 NO_BACKSLASH_ESCAPES：服务器不把反斜杠当转义，照它的读法查
        let nbe = |s: &str| check_fragment(Mysql, true, "默认值", s).map_err(|e| e.to_string());
        assert!(nbe(r"'C:\'").is_ok());
        assert!(nbe(r"'a\'; DROP TABLE t; -- '").unwrap_err().contains("分号"));
        assert!(nbe(r"'it\'s'").unwrap_err().contains("引号不配对"));
        // ClickHouse 没有这个模式
        assert!(check_fragment(ClickHouse, true, "默认值", r"'C:\'").is_err());
        // 反斜杠：只有 MySQL / ClickHouse 里是转义。别的库里 'C:\' 是一个完整的字符串（原来被说成引号不配对）
        for f in [Pg, Sqlite, Mssql] {
            ok(f, r"'C:\'");
            ok(f, r"'a\'");
            ok(f, r"'C:\temp\'");
            // 字符串在反斜杠后面那个引号就结束了，后面的是另一条语句
            assert!(why(f, r"'C:\' ; DROP TABLE t --'").contains("分号"), "{f:?}");
        }
        for f in [Mysql, ClickHouse] {
            assert!(why(f, r"'C:\'").contains("引号不配对"), "{f:?}");
            ok(f, r"'C:\\'");
            ok(f, r"'it\'s'");
            ok(f, r"'a\'; b'");
        }
        // PostgreSQL 的 E'…' 里反斜杠才是转义；普通标识符结尾的 e 不算
        ok(Pg, r"E'it\'s'");
        assert!(why(Pg, r"E'\'").contains("引号不配对"));
        ok(Pg, r"e'a\\'");
        assert!(why(Pg, r"type'a\'b'").contains("引号不配对"));
        // `#` 只在 MySQL / ClickHouse 里是注释：PostgreSQL 的 JSON 运算符、SQL Server 的临时表名里都有它
        ok(Pg, "('{}'::jsonb #>> '{a}')");
        ok(Mssql, "#tmp");
        assert!(why(Mysql, "1 # x").contains("注释"));
        // 方括号是 SQL Server / SQLite 的标识符引号：里面的分号不算
        ok(Mssql, "[dbo].[f;g]()");
        ok(Sqlite, "[a b]");
        assert!(why(Mssql, "[dbo").contains("引号不配对"));
        ok(Pg, "ARRAY[1,2]");
        ok(Pg, "'{}'::int[]");
        // 反引号在 PostgreSQL / SQL Server 里不是引号
        assert!(why(Pg, "`a;b`").contains("分号"));
        ok(Mysql, "`a;b`");
        // 美元引号：里面什么都可以有，认不过来，不让用；`$1`、名字里的 `$` 不算
        assert!(why(Pg, "$$it's; fine$$").contains("美元引号"));
        assert!(why(Pg, "$q$x$q$").contains("美元引号"));
        assert!(why(ClickHouse, "$$x$$").contains("美元引号"));
        ok(Pg, "nextval('s$1')");
        ok(Pg, "a$b$c");
        ok(Mssql, "$$x$$");
        // 各库都一样的
        for f in [Mysql, ClickHouse, Pg, Sqlite, Mssql] {
            ok(f, "'a;b -- c /* d */'");
            ok(f, "'it''s'");
            ok(f, "(now())");
            for bad in ["1; DROP TABLE t", "1 -- x", "1 /* x */", "(1", "1)", "'abc", "\"abc"] {
                why(f, bad);
            }
        }
    }

    #[test]
    fn plans_mysql_alter() {
        let cols = [col("id", "int unsigned", false), col("name", "varchar(64)", false), col("note", "text", true), col("ts", "timestamp", true)];
        let ops = vec![
            DesignOp::DropIndex { name: "idx_name".into() },
            DesignOp::DropColumn { name: "note".into() },
            DesignOp::RenameColumn { name: "name".into(), to: "title".into() },
            // 改名之后用新名字接着改
            DesignOp::AlterColumn { name: "title".into(), type_name: Some("varchar(200)".into()), nullable: Some(true), default: Some(DefaultChange::Drop), comment: Some("标题".into()) },
            DesignOp::AlterColumn { name: "id".into(), type_name: None, nullable: None, default: None, comment: Some("主键".into()) },
            DesignOp::AddColumn { column: ColumnDef { default: Some("0".into()), nullable: false, comment: Some("分数".into()), ..cdef("score", "int") } },
            DesignOp::AlterColumn { name: "score".into(), type_name: None, nullable: None, default: Some(DefaultChange::Set { value: "10".into() }), comment: None },
            DesignOp::AddIndex { name: "uq_title".into(), columns: vec!["title".into(), "score".into()], unique: true },
        ];
        let v = plan_alter(Flavor::Mysql, &D, "s", "t", &cols, Some(SHOW_CREATE), &ops).unwrap();
        assert_eq!(
            v,
            [
                "DROP INDEX `idx_name` ON `s`.`t`",
                "ALTER TABLE `s`.`t` DROP COLUMN `note`",
                "ALTER TABLE `s`.`t` CHANGE COLUMN `name` `title` varchar(64) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'a,b' COMMENT 'it''s (x), NOT NULL'",
                "ALTER TABLE `s`.`t` MODIFY COLUMN `title` varchar(200) CHARACTER SET latin1 COLLATE latin1_bin NULL DEFAULT 'a,b' COMMENT '标题'",
                "ALTER TABLE `s`.`t` ALTER COLUMN `title` DROP DEFAULT",
                "ALTER TABLE `s`.`t` MODIFY COLUMN `id` int unsigned NOT NULL AUTO_INCREMENT COMMENT '主键'",
                "ALTER TABLE `s`.`t` ADD COLUMN `score` int NOT NULL DEFAULT 0 COMMENT '分数'",
                "ALTER TABLE `s`.`t` ALTER COLUMN `score` SET DEFAULT 10",
                "CREATE UNIQUE INDEX `uq_title` ON `s`.`t` (`title`, `score`)",
            ]
        );
    }

    #[test]
    fn plan_rejects_bad_requests() {
        let cols = [col("id", "int", false), col("name", "varchar(8)", true)];
        let p = |flavor: Flavor, op: DesignOp| plan_alter(flavor, &D, "s", "t", &cols, Some("CREATE TABLE `t` (\n  `id` int NOT NULL,\n  `name` varchar(8) DEFAULT NULL\n)"), &[op]);
        assert!(plan_alter(Flavor::Mysql, &D, "s", "t", &cols, None, &[]).is_err());
        assert!(p(Flavor::Mysql, DesignOp::DropColumn { name: "nope".into() }).is_err());
        assert!(p(Flavor::Mysql, DesignOp::RenameColumn { name: "id".into(), to: "name".into() }).is_err(), "改成已存在的名字");
        assert!(p(Flavor::Mysql, DesignOp::AddColumn { column: cdef("name", "int") }).is_err(), "加已存在的列");
        assert!(p(Flavor::Mysql, DesignOp::AddColumn { column: cdef("x", "int; DROP TABLE t") }).is_err());
        assert!(p(Flavor::Mysql, DesignOp::AddColumn { column: ColumnDef { default: Some("1); DROP TABLE t; --".into()), ..cdef("x", "int") } }).is_err());
        assert!(p(Flavor::Mysql, DesignOp::AddIndex { name: "i".into(), columns: vec![], unique: false }).is_err());
        assert!(p(Flavor::Mysql, DesignOp::AddIndex { name: "i".into(), columns: vec!["nope".into()], unique: false }).is_err());
        assert!(p(Flavor::Mysql, DesignOp::AlterColumn { name: "id".into(), type_name: None, nullable: None, default: None, comment: None }).is_err(), "什么都没改");
        // 各库做不到的：直接说明，不硬来
        let alter = || DesignOp::AlterColumn { name: "id".into(), type_name: Some("bigint".into()), nullable: None, default: None, comment: None };
        assert!(p(Flavor::Sqlite, alter()).unwrap_err().to_string().contains("SQLite 不支持"));
        assert!(p(Flavor::ClickHouse, DesignOp::AddIndex { name: "i".into(), columns: vec!["id".into()], unique: false }).unwrap_err().to_string().contains("跳数索引"));
        assert!(p(Flavor::ClickHouse, DesignOp::AlterColumn { name: "id".into(), type_name: None, nullable: Some(true), default: None, comment: None }).unwrap_err().to_string().contains("Nullable"));
        assert!(p(Flavor::Mssql, DesignOp::AlterColumn { name: "id".into(), type_name: None, nullable: None, default: Some(DefaultChange::Drop), comment: None }).is_err());
        // 只剩一列时不能再删
        let one = [col("id", "int", false)];
        assert!(plan_alter(Flavor::Mysql, &D, "s", "t", &one, None, &[DesignOp::DropColumn { name: "id".into() }]).is_err());
        // ClickHouse 能做的
        let v = plan_alter(Flavor::ClickHouse, &D, "s", "t", &cols, None, &[alter(), DesignOp::RenameColumn { name: "name".into(), to: "n2".into() }, DesignOp::AlterColumn { name: "n2".into(), type_name: None, nullable: None, default: Some(DefaultChange::Drop), comment: Some("c".into()) }]).unwrap();
        assert_eq!(v, ["ALTER TABLE `s`.`t` MODIFY COLUMN `id` bigint", "ALTER TABLE `s`.`t` RENAME COLUMN `name` TO `n2`", "ALTER TABLE `s`.`t` MODIFY COLUMN `n2` REMOVE DEFAULT", "ALTER TABLE `s`.`t` COMMENT COLUMN `n2` 'c'"]);
    }

    #[test]
    fn plans_create_table() {
        let def = TableDef {
            name: "orders".into(),
            comment: Some("订单".into()),
            columns: vec![
                ColumnDef { primary: true, auto_increment: true, nullable: false, ..cdef("id", "bigint unsigned") },
                ColumnDef { nullable: false, comment: Some("编号".into()), ..cdef("no", "varchar(32)") },
                ColumnDef { default: Some("0.00".into()), ..cdef("amount", "decimal(10,2)") },
            ],
            indexes: vec![IndexDef { name: "uq_no".into(), columns: vec!["no".into()], unique: true }],
        };
        let v = plan_create(Flavor::Mysql, &D, "shop", &def).unwrap();
        assert_eq!(
            v,
            [
                "CREATE TABLE `shop`.`orders` (\n  `id` bigint unsigned NOT NULL AUTO_INCREMENT,\n  `no` varchar(32) NOT NULL COMMENT '编号',\n  `amount` decimal(10,2) NULL DEFAULT 0.00,\n  PRIMARY KEY (`id`)\n) COMMENT='订单'",
                "CREATE UNIQUE INDEX `uq_no` ON `shop`.`orders` (`no`)",
            ]
        );
        // ClickHouse：主键列进 ORDER BY；没有主键用 tuple()
        let ch = TableDef { name: "ev".into(), comment: None, indexes: vec![], columns: vec![ColumnDef { primary: true, ..cdef("id", "UInt64") }, cdef("name", "String")] };
        assert_eq!(plan_create(Flavor::ClickHouse, &D, "d", &ch).unwrap(), ["CREATE TABLE `d`.`ev` (\n  `id` UInt64,\n  `name` String\n) ENGINE = MergeTree ORDER BY (`id`)"]);
        let ch2 = TableDef { columns: vec![cdef("x", "String")], ..ch.clone() };
        assert!(plan_create(Flavor::ClickHouse, &D, "d", &ch2).unwrap()[0].ends_with("ORDER BY tuple()"));
        // 校验
        let bad = |f: &dyn Fn(&mut TableDef)| {
            let mut d = def.clone();
            f(&mut d);
            plan_create(Flavor::Mysql, &D, "shop", &d).is_err()
        };
        assert!(bad(&|d| d.name = " ".into()));
        assert!(bad(&|d| d.columns.clear()));
        assert!(bad(&|d| d.columns[1].name = "ID".into()), "列名重复（不分大小写）");
        assert!(bad(&|d| d.columns[1].auto_increment = true), "两个自增列");
        assert!(bad(&|d| d.columns[0].primary = false), "自增列不是主键");
        assert!(bad(&|d| d.indexes[0].columns = vec!["nope".into()]));
        assert!(bad(&|d| d.columns[2].type_name = "int); DROP TABLE x; --".into()));
        assert!(plan_create(Flavor::Pg, &D, "s", &def).unwrap_err().to_string().contains("serial"));
    }

    #[test]
    fn ops_deserialize_from_frontend_shape() {
        let v: Vec<DesignOp> = serde_json::from_value(serde_json::json!([
            { "op": "addColumn", "column": { "name": "a", "typeName": "int", "nullable": false, "default": "0" } },
            { "op": "renameColumn", "name": "a", "to": "b" },
            { "op": "alterColumn", "name": "b", "typeName": "bigint", "default": { "kind": "set", "value": "1" } },
            { "op": "alterColumn", "name": "b", "default": { "kind": "drop" }, "comment": "" },
            { "op": "addIndex", "name": "i", "columns": ["b"], "unique": true },
            { "op": "dropIndex", "name": "i" },
            { "op": "dropColumn", "name": "b" },
        ]))
        .unwrap();
        assert!(matches!(&v[0], DesignOp::AddColumn { column } if !column.nullable && column.default.as_deref() == Some("0") && !column.primary));
        assert!(matches!(&v[2], DesignOp::AlterColumn { type_name: Some(t), nullable: None, default: Some(DefaultChange::Set { value }), comment: None, .. } if t == "bigint" && value == "1"));
        assert!(matches!(&v[3], DesignOp::AlterColumn { default: Some(DefaultChange::Drop), comment: Some(c), .. } if c.is_empty()));
        assert!(matches!(&v[4], DesignOp::AddIndex { unique: true, .. }));
    }
}
