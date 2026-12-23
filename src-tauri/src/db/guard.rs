//! 查询页要执行的 SQL：按各库自己的规矩拆成一条条语句，并判断每一条是只读、写、还是危险（要二次确认）。
//!
//! 拆语句和「运行 SQL 文件」用的是同一个拆分器（[`Splitter`]）：引号、注释、美元引号、`DELIMITER`、`GO`
//! 都按各库自己的规矩来。原来这里另有一个按 MySQL 的规矩写的拆法（反斜杠是转义、`#` 是注释），用在别的库上会拆错——
//! PostgreSQL 里 `SELECT 'C:\'; DROP TABLE t` 被当成一条只读的语句：只读连接上表真的被删了，生产连接上不经确认就执行了
//! （2026-12-13 在真的 PostgreSQL 上核实过）；`#>>` 这样的运算符、SQL Server 的 `#临时表` 从 `#` 起被当成注释丢掉；
//! `DO $$ … $$`、带正文的函数被里面的分号拆断。
//!
//! 判断一条语句是什么，看的是它的「代码骨架」（[`super::sqlfile::Extra::bare`]：注释去掉、带引号的内容掏空），不看原文——
//! 字符串、注释里出现的 `where`、`drop` 不算数（原来 `DELETE FROM t -- where` 会被当成带了 WHERE）。
//!
//! 这是防手滑的护栏，不是安全边界：它按语句开头的词归类，函数里有副作用的 `SELECT` 这类它看不出来。

use super::edit::Flavor;
use super::sqlfile::{Item, Rules, Splitter};
use crate::error::{AppError, AppResult};

/// 语句分类（从轻到重）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    /// 只读：SELECT / SHOW / DESCRIBE / EXPLAIN / USE / 只管这次会话的 SET
    ReadOnly,
    /// 普通写操作
    Write,
    /// 危险：需要二次确认（带说明）
    Dangerous(String),
}

/// 查询页里的一条语句
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stmt {
    /// 发给服务器的文本
    pub text: String,
    pub class: Class,
}

/// 把一段 SQL 拆成一条条语句并分好类。有执行不了的东西（psql 的 `\命令`、带数据的 `COPY … FROM stdin`）时
/// 整批拒绝并说明，一条都不执行
pub fn parse(sql: &str, flavor: Flavor) -> AppResult<Vec<Stmt>> {
    parse_with(sql, flavor, false)
}

/// 同 [`parse`]。`no_backslash`：MySQL 的会话开着 NO_BACKSLASH_ESCAPES（引号里的反斜杠不是转义）——
/// 拆语句、分类都要照服务器实际的读法来，不然把关把的是另一段 SQL
pub fn parse_with(sql: &str, flavor: Flavor, no_backslash: bool) -> AppResult<Vec<Stmt>> {
    parse_at(sql, flavor, no_backslash, 0)
}

/// 这条语句是不是在改 sql_mode（`SET … sql_mode = …`，包括写在会被执行的注释里的）
pub fn sets_sql_mode(stmt: &str) -> bool {
    let t = stmt.trim_start().to_ascii_lowercase();
    (t.starts_with("set") || t.starts_with("/*!")) && t.contains("sql_mode")
}

fn parse_at(sql: &str, flavor: Flavor, nbe: bool, depth: usize) -> AppResult<Vec<Stmt>> {
    let mut sp = Splitter::new(sql.as_bytes(), encoding_rs::UTF_8, Rules::for_query(flavor).no_backslash(nbe)).tracking();
    let mut out = Vec::new();
    while let Some(item) = sp.next_item()? {
        let raw = match item {
            Item::Meta { text, .. } => {
                let head: String = text.chars().take(40).collect();
                return Err(AppError::Invalid(format!("「{head}」是 psql 客户端自己的命令，不是 SQL，这里执行不了（这一批都没有执行）。把这一行去掉再执行")));
            }
            Item::Statement { text, .. } => text,
        };
        let x = sp.extra();
        let toks = tokens(&x.bare);
        if flavor == Flavor::Pg && toks.first().is_some_and(|t| t.word == "COPY") && toks.windows(2).any(|w| w[0].word == "FROM" && w[1].word == "STDIN") {
            return Err(AppError::Invalid(
                "COPY … FROM stdin 后面跟着的是数据，查询页里送不进去（这一批都没有执行）。把它存成 .sql 文件，用「运行 SQL 文件」执行".into(),
            ));
        }
        if flavor == Flavor::Pg && copy_to_stdout(&toks) {
            // 服务器会把数据直接流回来，这里的查询通道接不住——连接当场就断了，要重新连接才能接着用
            return Err(AppError::Invalid(
                "COPY … TO STDOUT 是把数据直接输出给客户端的，查询页里接不住（这一批都没有执行）。要看数据直接写 SELECT；要存成文件，在表上点右键用「导出」".into(),
            ));
        }
        let mut class = if toks.is_empty() {
            // 骨架里一个词都没有：整条是空的（或者只有一段会被执行的注释，下面单独看）算只读；只有符号的不认识，按写算
            if x.bare.trim().is_empty() { Class::ReadOnly } else { Class::Write }
        } else {
            classify_stmt(&toks, flavor)
        };
        // MySQL 会被执行的注释（`/*!50003 … */`）：里面的内容也会执行，取最重的那一档。
        // 只认开头是语句的（`/*!40000 ALTER TABLE … */`）；`/*!40001 SQL_NO_CACHE */` 这种半截的修饰不算
        for inner in &x.exec {
            let parts = if depth < 3 { parse_at(inner, flavor, nbe, depth + 1).unwrap_or_default() } else { Vec::new() };
            for (part, s) in parts.iter().enumerate() {
                let known = part > 0 || tokens(&bare_of(&s.text, flavor, nbe)).first().is_some_and(|t| STATEMENT_VERBS.contains(&t.word.as_str()));
                if known {
                    class = worse(class, s.class.clone());
                }
            }
        }
        // 存储过程 / 函数 / 触发器 / 事件：正文原样发，里面的注释是它的一部分（存进服务器的就是这段文字）。
        // 别的语句和原来一样，发的是去掉注释的
        let text = if is_routine(&toks) { raw } else { x.clean.trim().to_string() };
        if !text.is_empty() {
            out.push(Stmt { text, class });
        }
    }
    Ok(out)
}

/// 一条语句的代码骨架（只给上面分辨「注释里的内容是不是一条语句」用）
fn bare_of(stmt: &str, flavor: Flavor, nbe: bool) -> String {
    let mut sp = Splitter::new(stmt.as_bytes(), encoding_rs::UTF_8, Rules::for_query(flavor).no_backslash(nbe)).tracking();
    match sp.next_item() {
        Ok(Some(Item::Statement { .. })) => sp.extra().bare.clone(),
        _ => String::new(),
    }
}

/// 能当一条语句开头的词（判断「会被执行的注释」里面是不是一条完整的语句）
const STATEMENT_VERBS: &[&str] = &[
    "SELECT", "INSERT", "UPDATE", "DELETE", "REPLACE", "MERGE", "DROP", "TRUNCATE", "ALTER", "CREATE", "RENAME", "GRANT", "REVOKE", "SET", "CALL", "LOCK", "UNLOCK", "LOAD", "FLUSH", "RESET", "PURGE",
    "KILL", "SHUTDOWN", "RESTART", "START", "BEGIN", "COMMIT", "ROLLBACK", "USE", "ANALYZE", "OPTIMIZE", "REPAIR", "CHECK", "DO", "HANDLER", "INSTALL", "UNINSTALL", "CHANGE", "STOP", "EXECUTE", "PREPARE",
    "DEALLOCATE", "WITH", "TABLE", "VALUES", "SHOW", "DESC", "DESCRIBE", "EXPLAIN", "XA", "CACHE", "BINLOG", "IMPORT", "CLONE",
];

fn rank(c: &Class) -> u8 {
    match c {
        Class::ReadOnly => 0,
        Class::Write => 1,
        Class::Dangerous(_) => 2,
    }
}

/// 两档里重的那一个
fn worse(a: Class, b: Class) -> Class {
    if rank(&b) > rank(&a) { b } else { a }
}

/// 骨架里的一个词
#[derive(Debug)]
struct Tok {
    /// 大写的
    word: String,
    /// 在几层括号里
    depth: usize,
    /// 是不是一对括号里的第一个词
    opens: bool,
}

/// 把骨架切成词（字母、数字、`_ . @ # $` 连在一起算一个词），记下每个词在几层括号里
fn tokens(bare: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut after_paren = false;
    let mut cur = String::new();
    for c in bare.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() || matches!(c, '_' | '.' | '@' | '#' | '$') {
            cur.push(c.to_ascii_uppercase());
            continue;
        }
        if !cur.is_empty() {
            out.push(Tok { word: std::mem::take(&mut cur), depth, opens: after_paren });
            after_paren = false;
        }
        match c {
            '(' => {
                depth += 1;
                after_paren = true;
            }
            ')' => {
                depth = depth.saturating_sub(1);
                after_paren = false;
            }
            c if c.is_whitespace() => {}
            _ => after_paren = false,
        }
    }
    out
}

fn copy_to_stdout(toks: &[Tok]) -> bool {
    toks.first().is_some_and(|t| t.word == "COPY") && toks.windows(2).any(|w| w[0].word == "TO" && w[1].word == "STDOUT")
}

/// 这条语句是不是 PostgreSQL 的 `COPY … TO STDOUT`（把数据直接输出给客户端的那种）。
/// 「运行 SQL 文件」用：硬发过去连接会断，后面的语句全都执行不了
pub fn is_copy_to_stdout(sql: &str) -> bool {
    let mut sp = Splitter::new(sql.as_bytes(), encoding_rs::UTF_8, Rules::for_query(Flavor::Pg)).tracking();
    match sp.next_item() {
        Ok(Some(Item::Statement { .. })) => copy_to_stdout(&tokens(&sp.extra().bare)),
        _ => false,
    }
}

/// 是不是在建 / 改存储过程、函数、触发器、事件
fn is_routine(t: &[Tok]) -> bool {
    let Some(first) = t.first() else { return false };
    matches!(first.word.as_str(), "CREATE" | "ALTER") && t.iter().take(8).any(|x| x.depth == first.depth && matches!(x.word.as_str(), "PROCEDURE" | "PROC" | "FUNCTION" | "TRIGGER" | "EVENT" | "PACKAGE"))
}

/// 一条语句是只读、写、还是危险。`bare` 是它的代码骨架
#[cfg(test)]
fn classify(bare: &str, flavor: Flavor) -> Class {
    let toks = tokens(bare);
    if toks.is_empty() { Class::ReadOnly } else { classify_tokens(&toks, flavor) }
}

/// SQL Server 里能当一条语句开头、而且是保留字的词。保留字不能直接当名字用（要写成 `[delete]`，骨架里已经掏空了），
/// 所以它们出现在最外层（不在括号里）就是一条语句的开头
const TSQL_STARTERS: &[&str] = &[
    "SELECT", "INSERT", "UPDATE", "DELETE", "MERGE", "DROP", "TRUNCATE", "ALTER", "CREATE", "EXEC", "EXECUTE", "GRANT", "REVOKE", "DENY", "BACKUP", "RESTORE", "KILL", "SHUTDOWN", "DBCC", "BULK",
    "RECONFIGURE", "CHECKPOINT", "WRITETEXT", "UPDATETEXT", "SETUSER", "REVERT", "DUMP", "LOAD",
];

/// 拆出来的一条语句算哪一档。`t` 不能是空的。
///
/// SQL Server 要多看一步：T-SQL 的语句之间可以不写分号，按分号和 `GO` 拆出来的「一条」里可能其实有好几条
/// （SSMS 里的脚本大多这么写）。原来只看第一个词：
///
/// ```sql
/// SELECT * FROM dbo.Orders WHERE Id = 5
/// DELETE FROM dbo.Orders WHERE Id = 5
/// ```
///
/// 整段算只读，只读连接上 DELETE 照样执行；开头是 `SET NOCOUNT ON`、`USE Sales` 也一样。
/// 现在在每个语句开头的词那里切开，各算各的，取最重的——宁可多拦，不少拦
fn classify_stmt(t: &[Tok], flavor: Flavor) -> Class {
    if flavor != Flavor::Mssql || is_routine(t) {
        // 存储过程 / 函数 / 触发器：正文现在不执行，按「建东西」算
        return classify_tokens(t, flavor);
    }
    let base = t[0].depth;
    let word = |i: usize| t.get(i).map(|x| x.word.as_str()).unwrap_or("");
    let privileges = |w: &str| matches!(w, "GRANT" | "REVOKE" | "DENY");
    let mut class = Class::ReadOnly;
    let mut start = 0;
    // 权限清单（GRANT SELECT, UPDATE, DELETE ON … TO …）里的词不是语句：到 TO / FROM 为止
    let mut in_privileges = privileges(word(0));
    // WITH 开头的（CTE）：后面第一个 SELECT / INSERT / UPDATE / DELETE / MERGE 是它自己的正主，不另算一条
    let mut cte_open = word(0) == "WITH";
    for i in 1..t.len() {
        if t[i].depth != base {
            continue;
        }
        let w = word(i);
        if in_privileges {
            if matches!(w, "TO" | "FROM") {
                in_privileges = false;
            }
            continue;
        }
        if !TSQL_STARTERS.contains(&w) {
            continue;
        }
        let (prev, next, next2) = (word(i - 1), word(i + 1), word(i + 2));
        // 这几种不是语句的开头：
        // 外键的 ON DELETE / ON UPDATE 后面跟的是 CASCADE / NO ACTION / SET NULL / SET DEFAULT
        // （只认这几种跟法——`SET NOCOUNT ON` 后面换行就是 DELETE 的脚本到处都是，那个 DELETE 是语句）
        let fk_action = prev == "ON" && matches!(w, "DELETE" | "UPDATE") && (next == "CASCADE" || (next == "NO" && next2 == "ACTION") || (next == "SET" && matches!(next2, "NULL" | "DEFAULT")));
        // MERGE 的 THEN UPDATE / INSERT / DELETE；游标的 FOR UPDATE；WITH GRANT OPTION；连接提示 MERGE JOIN；ALTER … DROP
        let part = fk_action || prev == "THEN" || prev == "FOR" || (w == "GRANT" && prev == "WITH") || (w == "MERGE" && next == "JOIN") || (w == "DROP" && word(start) == "ALTER");
        if part {
            continue;
        }
        if cte_open && matches!(w, "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "MERGE") {
            cte_open = false;
            continue;
        }
        class = worse(class, classify_tokens(&t[start..i], flavor));
        start = i;
        in_privileges = privileges(w);
        cte_open = false;
    }
    worse(class, classify_tokens(&t[start..], flavor))
}

/// 按开头的词分类。`t` 不能是空的
fn classify_tokens(t: &[Tok], flavor: Flavor) -> Class {
    let first = &t[0];
    let base = first.depth;
    let word = |i: usize| t.get(i).map(|x| x.word.as_str()).unwrap_or("");
    // 这条语句自己这一层（不在更里面的括号里）有没有 WHERE：子查询里的 WHERE 不算
    let has_where = t.iter().skip(1).take_while(|x| x.depth >= base).any(|x| x.depth == base && x.word == "WHERE");
    match first.word.as_str() {
        "SELECT" | "VALUES" | "TABLE" => {
            // SELECT … INTO 表 会建表，INTO OUTFILE 会在服务器上写文件；INTO @变量 只是赋值，不算
            let into = t.iter().enumerate().any(|(i, x)| x.depth == base && x.word == "INTO" && !word(i + 1).starts_with('@'));
            if into { Class::Write } else { Class::ReadOnly }
        }
        "SHOW" | "USE" | "HELP" | "EXISTS" | "CHECK" => Class::ReadOnly,
        "EXPLAIN" | "DESC" | "DESCRIBE" => {
            // 光是 EXPLAIN 不执行语句；带 ANALYZE 的会真的执行一遍（PostgreSQL 的 EXPLAIN ANALYZE DELETE … 真的会删）
            const VERBS: &[&str] = &["SELECT", "WITH", "INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE", "VALUES", "TABLE", "CREATE", "EXECUTE", "CALL"];
            match t.iter().skip(1).position(|x| x.depth == base && VERBS.contains(&x.word.as_str())) {
                Some(i) if t[1..=i].iter().any(|x| x.word == "ANALYZE" || x.word == "ANALYSE") => classify_tokens(&t[i + 1..], flavor),
                _ => Class::ReadOnly,
            }
        }
        "WITH" => {
            // CTE 后面跟的才是正主：SELECT 是只读，INSERT / UPDATE / DELETE / MERGE 按它自己算
            const MAIN: &[&str] = &["SELECT", "VALUES", "TABLE", "INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE"];
            let mut class = match t.iter().skip(1).position(|x| x.depth == base && MAIN.contains(&x.word.as_str())) {
                Some(i) => classify_tokens(&t[i + 1..], flavor),
                // 没找到正主：不认识的写法，按写算
                None => Class::Write,
            };
            // CTE 里面也可以是改数据的语句（PostgreSQL：WITH d AS (DELETE FROM t RETURNING *) SELECT …）
            for (i, x) in t.iter().enumerate() {
                if x.opens && x.depth == base + 1 && matches!(x.word.as_str(), "INSERT" | "UPDATE" | "DELETE" | "MERGE") {
                    let end = t[i..].iter().position(|y| y.depth < x.depth).map_or(t.len(), |n| i + n);
                    class = worse(class, classify_tokens(&t[i..end], flavor));
                }
            }
            class
        }
        "SET" => {
            // 只管这次会话的设置不算写；改全局设置、改密码、改默认角色的算
            let global = matches!(word(1), "GLOBAL" | "PERSIST" | "PERSIST_ONLY" | "PASSWORD" | "DEFAULT") || t.iter().any(|x| x.word.starts_with("@@GLOBAL.") || x.word.starts_with("@@PERSIST"));
            if global { Class::Write } else { Class::ReadOnly }
        }
        // SQL Server：sp_help / sp_columns 这类系统存储过程只读；其他 EXEC 当写操作
        "EXEC" | "EXECUTE" => {
            let proc_name = word(1);
            if proc_name.starts_with("SP_HELP") || proc_name.starts_with("SP_COLUMNS") || proc_name.starts_with("SP_TABLES") || proc_name == "SP_WHO" || proc_name == "SP_WHO2" {
                Class::ReadOnly
            } else {
                Class::Write
            }
        }
        "DROP" => Class::Dangerous(format!("DROP {}", word(1))),
        "TRUNCATE" => Class::Dangerous("TRUNCATE 会清空整张表".into()),
        // PostgreSQL 的 RESET 只是把这次会话的一项设置改回默认（和 SET 一样）；MySQL 的 RESET MASTER / RESET REPLICA 影响整个服务器
        "RESET" if flavor == Flavor::Pg => Class::ReadOnly,
        "SHUTDOWN" | "FLUSH" | "RESET" | "PURGE" | "KILL" => Class::Dangerous(format!("{} 影响整个服务器", first.word)),
        "ALTER" => {
            if t.iter().any(|x| x.word == "DROP") {
                Class::Dangerous("ALTER … DROP 会删除列 / 索引 / 分区".into())
            } else {
                Class::Write
            }
        }
        "DELETE" => {
            if has_where {
                Class::Write
            } else {
                Class::Dangerous("DELETE 没有 WHERE，会删除整张表的数据".into())
            }
        }
        "UPDATE" => {
            if has_where {
                Class::Write
            } else {
                Class::Dangerous("UPDATE 没有 WHERE，会修改整张表的数据".into())
            }
        }
        "RENAME" => Class::Dangerous("RENAME 会改变表名，依赖它的程序会出错".into()),
        _ => Class::Write,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(sql: &str, flavor: Flavor) -> Vec<String> {
        parse(sql, flavor).unwrap().into_iter().map(|s| s.text).collect()
    }
    /// 每条语句的分类：r 只读，w 写，D 危险
    fn classes(sql: &str, flavor: Flavor) -> String {
        parse(sql, flavor)
            .unwrap()
            .iter()
            .map(|s| match s.class {
                Class::ReadOnly => 'r',
                Class::Write => 'w',
                Class::Dangerous(_) => 'D',
            })
            .collect()
    }

    /// MySQL 的会话开着 NO_BACKSLASH_ESCAPES：引号里的反斜杠不是转义，拆语句、分类都照这个读法来
    #[test]
    fn mysql_statements_are_read_the_servers_way_under_no_backslash_escapes() {
        let texts = |sql: &str, nbe: bool| parse_with(sql, Flavor::Mysql, nbe).unwrap().into_iter().map(|s| s.text).collect::<Vec<_>>();
        let sql = r"SELECT 'C:\' AS p; DROP TABLE t";
        // 默认的读法：\' 是转义的引号，字符串一直没有结束——整段是一条
        assert_eq!(texts(sql, false).len(), 1);
        // 这种会话里 'C:\' 是一个完整的字符串，后面是另一条语句：危险的那一条要认得出来
        let got = parse_with(sql, Flavor::Mysql, true).unwrap();
        assert_eq!(got.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), [r"SELECT 'C:\' AS p", "DROP TABLE t"]);
        assert!(matches!(got[0].class, Class::ReadOnly) && matches!(got[1].class, Class::Dangerous(_)));
        // 双引号的字符串一样
        let dq = r#"SELECT "a\"; DELETE FROM t"#;
        assert_eq!((texts(dq, true).len(), texts(dq, false).len()), (2, 1));
        // 反过来：这种会话里 \' 不是引号，'it\'s; x' 在第二个引号那里就结束了，后面的分号是真的分号
        assert_eq!(texts(r"SELECT 'it\'s; x'", false).len(), 1);
        assert_eq!(texts(r"SELECT 'it\' AS a; SELECT 's'", true), [r"SELECT 'it\' AS a", "SELECT 's'"]);
        // 写在会被执行的注释里的也照这个读法
        let inner = parse_with(r"/*!50003 SELECT 'C:\' */; DROP TABLE t", Flavor::Mysql, true).unwrap();
        assert!(inner.len() == 2 && matches!(inner[1].class, Class::Dangerous(_)), "{}", inner.len());
        // 会被执行的注释里面的也照这个读法拆：里面藏着的第二条语句要认得出来
        let hidden = parse_with(r"/*!50003 SELECT 'C:\'; DROP TABLE t */", Flavor::Mysql, true).unwrap();
        assert!(hidden.iter().any(|s| matches!(s.class, Class::Dangerous(_))), "注释里的 DROP 没认出来");
        let plain = parse_with(r"/*!50003 SELECT 'C:\'; DROP TABLE t */", Flavor::Mysql, false).unwrap();
        assert!(!plain.iter().any(|s| matches!(s.class, Class::Dangerous(_))), "默认的读法下那是字符串里的字");
        // 别的库没有这个模式，本来就不把反斜杠当转义
        assert_eq!(parse_with(sql, Flavor::Pg, false).unwrap().len(), 2);

        // 哪些语句是在改 sql_mode
        for yes in ["SET SESSION sql_mode = ''", "set @a = 1, SQL_MODE = 'x'", "/*!40101 SET SQL_MODE = '' */", "  SET @@sql_mode = CONCAT(@@sql_mode, ',NO_BACKSLASH_ESCAPES')"] {
            assert!(sets_sql_mode(yes), "{yes}");
        }
        for no in ["SELECT @@sql_mode", "SET NAMES utf8mb4", "INSERT INTO t VALUES ('sql_mode')"] {
            assert!(!sets_sql_mode(no), "{no}");
        }
    }

    #[test]
    fn mysql_splits_as_before_and_drops_comments() {
        let sql = "SELECT 'a;b', \"c;d\", `e;f`; -- comment; here\nINSERT INTO t VALUES ('x''y;z'); /* multi;\nline */ UPDATE t SET a=1 # tail;\n;;";
        let v = texts(sql, Flavor::Mysql);
        assert_eq!(v, ["SELECT 'a;b', \"c;d\", `e;f`", "INSERT INTO t VALUES ('x''y;z')", "UPDATE t SET a=1"]);
        assert!(parse("   \n -- 只有注释\n /* 也是 */ ", Flavor::Mysql).unwrap().is_empty());
        assert_eq!(texts("select 1", Flavor::Mysql), ["select 1"]);
        // 反斜杠在 MySQL 里是转义：'it\'s; here' 是一个字符串
        assert_eq!(texts(r"SELECT 'it\'s; here'; SELECT 2", Flavor::Mysql), [r"SELECT 'it\'s; here'", "SELECT 2"]);
        // `--` 后面要有空白才是注释：1--1 是算式（原来被当成注释，算出来是 1 不是 2）
        assert_eq!(texts("SELECT 1--1; SELECT 2 -- 注释", Flavor::Mysql), ["SELECT 1--1", "SELECT 2"]);
        // 块注释换成一个空格，不把两边的词粘在一起
        assert_eq!(texts("SELECT/* x */1", Flavor::Mysql), ["SELECT 1"]);
        // 给优化器的提示、会被执行的注释留着（原来一起丢掉了）
        assert_eq!(texts("SELECT /*+ MAX_EXECUTION_TIME(1000) */ 1; CREATE TABLE t (a int) /*!50100 ENGINE=InnoDB */", Flavor::Mysql), ["SELECT /*+ MAX_EXECUTION_TIME(1000) */ 1", "CREATE TABLE t (a int) /*!50100 ENGINE=InnoDB */"]);
        // DELIMITER：存储过程整个是一条，正文原样（注释也在）
        let v = texts("DELIMITER //\nCREATE PROCEDURE p()\nBEGIN\n  -- 第一步\n  SELECT 1; SELECT 2;\nEND//\nDELIMITER ;\nSELECT 3 -- 尾巴", Flavor::Mysql);
        assert_eq!(v, ["CREATE PROCEDURE p()\nBEGIN\n  -- 第一步\n  SELECT 1; SELECT 2;\nEND", "SELECT 3"]);
    }

    #[test]
    fn other_databases_follow_their_own_quoting_rules() {
        // PostgreSQL / SQL Server / SQLite：反斜杠不是转义，'C:\' 到第二个引号就结束了——后面的是另一条语句。
        // 原来整段被当成一条 SELECT：只读连接上 DROP 真的执行了
        for flavor in [Flavor::Pg, Flavor::Mssql, Flavor::Sqlite] {
            assert_eq!(texts(r"SELECT 'C:\' AS p; DROP TABLE t1", flavor), [r"SELECT 'C:\' AS p", "DROP TABLE t1"], "{flavor:?}");
            assert_eq!(classes(r"SELECT 'C:\' AS p; DROP TABLE t1", flavor), "rD", "{flavor:?}");
            assert_eq!(classes(r"UPDATE cfg SET path = 'C:\data\' WHERE id = 1; DELETE FROM logs", flavor), "wD", "{flavor:?}");
        }
        // PostgreSQL：E'…' 里反斜杠才是转义；美元引号里的分号、引号都是内容；# 是运算符不是注释；注释可以嵌套
        let v = texts("SELECT E'it\\'s; ok', $$a;b$$, doc #>> '{a,b}' FROM t /* 外 /* 内 ; */ 还在 ; */ WHERE 1 # 2 = 3; DO $body$ BEGIN PERFORM 1; PERFORM 2; END $body$; SELECT 2", Flavor::Pg);
        assert_eq!(v, ["SELECT E'it\\'s; ok', $$a;b$$, doc #>> '{a,b}' FROM t   WHERE 1 # 2 = 3", "DO $body$ BEGIN PERFORM 1; PERFORM 2; END $body$", "SELECT 2"]);
        let f = "CREATE FUNCTION f() RETURNS int AS $$ BEGIN -- 注释留着\n RETURN 1; END; $$ LANGUAGE plpgsql";
        assert_eq!(texts(&format!("{f}; SELECT f()"), Flavor::Pg), [f, "SELECT f()"]);
        // SQL Server：# 是临时表；[ ] 里的东西是名字；GO 也分隔
        assert_eq!(texts("SELECT * FROM #tmp; SELECT [a;b'] FROM t\nGO\nSELECT 3", Flavor::Mssql), ["SELECT * FROM #tmp", "SELECT [a;b'] FROM t", "SELECT 3"]);
        // SQLite：触发器整个是一条
        let tr = "CREATE TRIGGER tr AFTER INSERT ON t BEGIN UPDATE c SET n = n + 1; INSERT INTO log VALUES ('x;y'); END";
        assert_eq!(texts(&format!("{tr}; SELECT 1"), Flavor::Sqlite), [tr, "SELECT 1"]);
        // ClickHouse：反斜杠是转义
        assert_eq!(texts(r"SELECT 'a\'; b'; SELECT 2", Flavor::ClickHouse), [r"SELECT 'a\'; b'", "SELECT 2"]);
    }

    #[test]
    fn sql_server_statements_without_semicolons_are_each_looked_at() {
        let c = |sql: &str| classes(sql, Flavor::Mssql);
        // T-SQL 的语句之间可以不写分号。原来只看第一个词：这几段整段算只读，只读连接上后面的照样执行
        assert_eq!(c("SELECT * FROM dbo.Orders WHERE Id = 5\nDELETE FROM dbo.Orders WHERE Id = 5"), "w");
        assert_eq!(c("SET NOCOUNT ON\nDELETE FROM dbo.Orders"), "D");
        assert_eq!(c("USE Sales\nDROP TABLE dbo.Orders"), "D");
        assert_eq!(c("SELECT 1\nTRUNCATE TABLE t"), "D");
        assert_eq!(c("SELECT 1 KILL 55"), "D");
        assert_eq!(c("SELECT 1\nEXEC dbo.DoThing"), "w");
        assert_eq!(c("SELECT 1\nINSERT INTO t (a) VALUES (1)"), "w");
        assert_eq!(c("SELECT 1\nUPDATE t SET a = 1 WHERE id = 2"), "w");
        assert_eq!(c("PRINT 'x'\nBACKUP DATABASE d TO DISK = 'x'"), "w");
        // 有没有 WHERE 各看各的：后面那条 SELECT 的 WHERE 不算前面那条 DELETE 的
        assert_eq!(c("DELETE FROM a\nSELECT * FROM b WHERE x = 1"), "D");
        assert_eq!(c("DECLARE @n int = 1\nUPDATE t SET a = @n\nSELECT * FROM t WHERE a = @n"), "D");
        assert_eq!(c("IF EXISTS (SELECT 1 FROM sys.tables WHERE name = 't') DROP TABLE t"), "D");
        assert_eq!(c("GRANT SELECT ON t TO u WITH GRANT OPTION\nDELETE FROM t"), "D");
        assert_eq!(c("ALTER TABLE t ADD c int\nDROP TABLE u"), "D");
        // 只读的还是只读：几条 SELECT、表提示、CTE、连接提示、名字里带着这些词的列
        for sql in [
            "SELECT * FROM t1\nSELECT * FROM t2 WHERE a = 1",
            "SET NOCOUNT ON\nSELECT 1",
            "SELECT a FROM t WITH (NOLOCK) WHERE x = 1 OPTION (RECOMPILE)",
            "WITH c AS (SELECT 1 AS a) SELECT * FROM c",
            "SELECT * FROM a INNER MERGE JOIN b ON a.id = b.id",
            "SELECT 1 UNION ALL SELECT 2",
            "SELECT deleted_at, updated, [delete], [update] FROM t ORDER BY inserted",
            "SELECT x FROM t FOR XML PATH('')",
            "SELECT 1\nEXEC sp_who",
            "USE Sales\nSELECT * FROM (SELECT 1 AS a) x",
        ] {
            assert_eq!(c(sql), "r", "{sql}");
        }
        // 一条语句里本来就带着这些词的，不多拦：MERGE 的各个动作、外键的 ON DELETE / ON UPDATE、权限清单、INSERT … SELECT
        for sql in [
            "MERGE t USING s ON t.id = s.id WHEN MATCHED THEN UPDATE SET a = s.a WHEN NOT MATCHED THEN INSERT (id) VALUES (s.id) WHEN NOT MATCHED BY SOURCE THEN DELETE",
            "ALTER TABLE c ADD CONSTRAINT fk FOREIGN KEY (pid) REFERENCES p (id) ON DELETE CASCADE ON UPDATE NO ACTION",
            "ALTER TABLE c ADD CONSTRAINT fk FOREIGN KEY (pid) REFERENCES p (id) ON DELETE SET NULL",
            "GRANT SELECT, INSERT, UPDATE, DELETE ON dbo.t TO u",
            "REVOKE DELETE, UPDATE ON dbo.t FROM u",
            "INSERT INTO t (a) SELECT a FROM u WHERE x = 1",
            "UPDATE t SET a = 1 FROM t INNER JOIN u ON u.id = t.id WHERE u.x = 1",
            "WITH c AS (SELECT id FROM t) DELETE FROM t WHERE id IN (SELECT id FROM c)",
            "DECLARE c CURSOR FOR SELECT a FROM t FOR UPDATE OF a",
            // 存储过程的正文现在不执行
            "CREATE PROCEDURE p AS BEGIN SET NOCOUNT ON\nDELETE FROM t END",
        ] {
            assert_eq!(c(sql), "w", "{sql}");
        }
        assert_eq!(c("WITH c AS (SELECT 1 AS a) DELETE FROM t"), "D");
        assert_eq!(c("ALTER TABLE t DROP COLUMN c"), "D");
        // 别的库不这么切（它们的语句之间必须有分号，写在一起服务器自己就报错了）
        assert_eq!(classes("SELECT 1 DELETE FROM t", Flavor::Mysql), "r");
        assert_eq!(classes("SELECT 1 DELETE FROM t", Flavor::Pg), "r");
    }

    #[test]
    fn things_that_cannot_run_here_refuse_the_whole_batch() {
        let e = parse("SELECT 1;\n\\d users\nSELECT 2", Flavor::Pg).unwrap_err();
        assert!(matches!(e, AppError::Invalid(ref m) if m.contains("\\d users") && m.contains("psql") && m.contains("都没有执行")), "{e}");
        let e = parse("COPY t (a, b) FROM stdin;\n1\tx\n\\.\n", Flavor::Pg).unwrap_err();
        assert!(matches!(e, AppError::Invalid(ref m) if m.contains("运行 SQL 文件")), "{e}");
        // 往客户端输出的 COPY 也执行不了（接不住，连接会断）；字符串里的字样不算
        let e = parse("SELECT 1; COPY (SELECT * FROM t) TO STDOUT WITH (FORMAT csv)", Flavor::Pg).unwrap_err();
        assert!(e.to_string().contains("COPY … TO STDOUT") && e.to_string().contains("这一批都没有执行"), "{e}");
        // 读写服务器上的文件 / 程序的 COPY 不拦
        assert_eq!(classes("COPY t TO '/tmp/out.csv'; COPY t FROM '/tmp/x.csv'; COPY (SELECT ' TO STDOUT') TO PROGRAM 'gzip > /tmp/x.gz'", Flavor::Pg), "www");
        // 别的库里反斜杠开头不是什么特别的东西（让服务器去报错）
        assert_eq!(texts("\\d users", Flavor::Mysql), ["\\d users"]);
    }

    #[test]
    fn classifies_statements() {
        let c = |bare: &str| classify(bare, Flavor::Mysql);
        assert_eq!(c("select * from t"), Class::ReadOnly);
        assert_eq!(c("  SHOW TABLES"), Class::ReadOnly);
        assert_eq!(c("WITH x AS (SELECT 1) SELECT * FROM x"), Class::ReadOnly);
        assert_eq!(c("EXPLAIN SELECT 1"), Class::ReadOnly);
        assert_eq!(c("(SELECT 1) UNION (SELECT 2)"), Class::ReadOnly);
        assert_eq!(c("insert into t values (1)"), Class::Write);
        assert_eq!(c("UPDATE t SET a=1 WHERE id=2"), Class::Write);
        assert_eq!(c("DELETE FROM t WHERE name=''"), Class::Write);
        assert!(matches!(c("UPDATE t SET a=''"), Class::Dangerous(_)));
        assert!(matches!(c("delete from t"), Class::Dangerous(_)));
        assert!(matches!(c("DROP TABLE t"), Class::Dangerous(m) if m.contains("DROP TABLE")));
        assert!(matches!(c("truncate t"), Class::Dangerous(_)));
        assert!(matches!(c("ALTER TABLE t DROP COLUMN c"), Class::Dangerous(_)));
        assert!(matches!(c("ALTER TABLE t\n\tDROP\nCOLUMN c"), Class::Dangerous(_)));
        assert_eq!(c("ALTER TABLE t ADD COLUMN c INT"), Class::Write);
        assert!(matches!(c("FLUSH TABLES"), Class::Dangerous(_)));
        assert_eq!(c("EXEC sp_help ''"), Class::ReadOnly);
        assert_eq!(c("exec dbo.do_something 1"), Class::Write);
        assert_eq!(c(""), Class::ReadOnly);
        // 子查询里的 WHERE 不算这条语句自己的：整张表都会被改
        assert!(matches!(c("UPDATE t SET a = (SELECT max(x) FROM u WHERE u.id = 1)"), Class::Dangerous(_)));
        assert!(matches!(c("DELETE FROM t USING (SELECT id FROM u WHERE x = 1) s"), Class::Dangerous(_)));
        assert_eq!(c("DELETE FROM t WHERE id IN (SELECT id FROM u)"), Class::Write);
        assert_eq!(c("UPDATE t SET a = (SELECT 1) WHERE id = 2"), Class::Write);
        // SET：只管这次会话的不算写；改全局设置、改密码的算
        assert_eq!(c("SET @a = 1"), Class::ReadOnly);
        assert_eq!(c("SET NAMES utf8mb4"), Class::ReadOnly);
        assert_eq!(c("SET GLOBAL max_connections = 10"), Class::Write);
        assert_eq!(c("SET @@global.max_connections = 10"), Class::Write);
        assert_eq!(c("SET PERSIST max_connections = 10"), Class::Write);
        assert_eq!(c("SET PASSWORD = ''"), Class::Write);
        // SELECT … INTO：建表、往服务器上写文件算写；INTO @变量 不算
        assert_eq!(c("SELECT * INTO backup FROM t"), Class::Write);
        assert_eq!(c("SELECT * FROM t INTO OUTFILE ''"), Class::Write);
        assert_eq!(c("SELECT count(*) INTO @n FROM t"), Class::ReadOnly);
        assert_eq!(c("SELECT (SELECT 1) FROM t"), Class::ReadOnly);
        // EXPLAIN：光看计划不执行；带 ANALYZE 的会真的执行一遍
        assert_eq!(c("EXPLAIN DELETE FROM t"), Class::ReadOnly);
        assert_eq!(c("EXPLAIN ANALYZE SELECT * FROM t"), Class::ReadOnly);
        assert!(matches!(c("EXPLAIN ANALYZE DELETE FROM t"), Class::Dangerous(_)));
        assert_eq!(c("EXPLAIN (ANALYZE, BUFFERS) UPDATE t SET a = 1 WHERE id = 2"), Class::Write);
        assert_eq!(c("explain analyse insert into t values (1)"), Class::Write);
        assert_eq!(c("DESC users"), Class::ReadOnly);
        // WITH：看后面跟的是什么；CTE 里面改数据的也算
        assert_eq!(c("WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x"), Class::Write);
        assert!(matches!(c("WITH x AS (SELECT id FROM u WHERE a = 1) DELETE FROM t"), Class::Dangerous(_)));
        assert_eq!(c("WITH x AS (SELECT 1) UPDATE t SET a = 1 WHERE id IN (SELECT * FROM x)"), Class::Write);
        assert!(matches!(c("WITH d AS (DELETE FROM t RETURNING *) SELECT count(*) FROM d"), Class::Dangerous(_)));
        assert_eq!(c("WITH d AS (DELETE FROM t WHERE id = 1 RETURNING *) SELECT * FROM d"), Class::Write);
        assert_eq!(c("WITH x AS (SELECT 1) SELECT * FROM x FOR UPDATE"), Class::ReadOnly);
        // RESET：PostgreSQL 里只是这次会话的设置
        assert_eq!(classify("RESET search_path", Flavor::Pg), Class::ReadOnly);
        assert!(matches!(c("RESET MASTER"), Class::Dangerous(_)));
    }

    #[test]
    fn strings_and_comments_cannot_fool_the_guard() {
        let my = |sql: &str| classes(sql, Flavor::Mysql);
        // 注释里、字符串里的 where 不算 WHERE（原来都算）
        assert_eq!(my("DELETE FROM t -- where 1 = 1"), "D");
        assert_eq!(my("DELETE FROM t /* where */"), "D");
        assert_eq!(my("UPDATE t SET a = 'where'"), "D");
        assert_eq!(my(r"UPDATE t SET a = 'x\' where '"), "D");
        assert_eq!(my("DELETE FROM `where`"), "D");
        assert_eq!(my("DELETE FROM t WHERE a = '-- x'"), "w");
        // 开头的注释不影响认出是什么语句
        assert_eq!(my("/* 清理 */ DROP TABLE t; -- 说明\nTRUNCATE t"), "DD");
        // 会被执行的注释：里面的也要看
        assert_eq!(my("/*!50003 DROP TABLE t */"), "D");
        assert_eq!(my("/*!40000 ALTER TABLE t DISABLE KEYS */; /*!40101 SET NAMES utf8mb4 */"), "wr");
        assert_eq!(my("SELECT /*!40001 SQL_NO_CACHE */ * FROM t"), "r");
        // 版本号够不上的话这段不会执行：WHERE 不能算数
        assert_eq!(my("DELETE FROM t /*!99999 WHERE id = 1 */"), "D");
        assert_eq!(my("CREATE TABLE t (a int) /*!50100 ENGINE=InnoDB */"), "w");
        // 别的库里 /*! 只是普通注释
        assert_eq!(classes("/*!50003 DROP TABLE t */ SELECT 1", Flavor::Pg), "r");
        // PostgreSQL：美元引号里的东西是字符串
        assert_eq!(classes("SELECT $$; DROP TABLE t; $$", Flavor::Pg), "r");
        assert_eq!(classes("UPDATE t SET note = $$ where $$; UPDATE t SET note = $w$x$w$ WHERE a = 1", Flavor::Pg), "Dw");
        assert_eq!(classes("DELETE FROM t WHERE note = $q$it's$q$; DELETE FROM u -- WHERE", Flavor::Pg), "wD");
        // 一批里各算各的
        assert_eq!(my("SELECT 1; INSERT INTO t VALUES (1); DROP TABLE t"), "rwD");
    }
}
