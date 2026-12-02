//! SQL 文本处理：按分号拆分语句（忽略字符串 / 注释里的分号），以及危险语句识别。

/// 把一段 SQL 按分号拆成独立语句。支持 '…'、"…"、`…`、-- 注释、# 注释、/* … */。
pub fn split_statements(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = sql.chars().peekable();
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' && q != '`' {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            } else if c == q {
                // '' 这种转义：下一个还是引号则仍在字符串里
                if chars.peek() == Some(&q) {
                    cur.push(chars.next().unwrap());
                } else {
                    quote = None;
                }
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                cur.push(c);
            }
            '-' if chars.peek() == Some(&'-') => {
                // 行注释：丢弃到行尾（保留换行，便于错误定位行号）
                for n in chars.by_ref() {
                    if n == '\n' {
                        cur.push('\n');
                        break;
                    }
                }
            }
            '#' => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        cur.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = '\0';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            ';' => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// 语句分类
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    /// 只读：SELECT / SHOW / DESCRIBE / EXPLAIN / WITH / USE / SET
    ReadOnly,
    /// 普通写操作
    Write,
    /// 危险：需要二次确认（带说明）
    Dangerous(String),
}

fn first_words(stmt: &str, n: usize) -> Vec<String> {
    stmt.split(|c: char| c.is_whitespace() || c == '(' || c == ';')
        .filter(|w| !w.is_empty())
        .take(n)
        .map(|w| w.to_ascii_uppercase())
        .collect()
}

/// 粗略判断 UPDATE / DELETE 有没有 WHERE（在字符串外找关键字）
fn has_where(stmt: &str) -> bool {
    let mut quote: Option<char> = None;
    let bytes: Vec<char> = stmt.chars().collect();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '\'' || c == '"' || c == '`' {
            quote = Some(c);
            i += 1;
            continue;
        }
        if i + 5 <= bytes.len() {
            let word: String = bytes[i..i + 5].iter().collect();
            let before_ok = i == 0 || !bytes[i - 1].is_alphanumeric();
            let after_ok = i + 5 == bytes.len() || !bytes[i + 5].is_alphanumeric();
            if before_ok && after_ok && word.eq_ignore_ascii_case("WHERE") {
                return true;
            }
        }
        i += 1;
    }
    false
}

pub fn classify(stmt: &str) -> Class {
    let words = first_words(stmt, 4);
    let Some(first) = words.first() else { return Class::ReadOnly };
    match first.as_str() {
        "SELECT" | "SHOW" | "DESC" | "DESCRIBE" | "EXPLAIN" | "WITH" | "USE" | "SET" | "HELP" | "VALUES" | "TABLE" | "EXISTS" | "CHECK" => {
            Class::ReadOnly
        }
        // SQL Server：sp_help / sp_columns 这类系统存储过程只读；其他 EXEC 当写操作
        "EXEC" | "EXECUTE" => {
            let proc_name = words.get(1).cloned().unwrap_or_default();
            if proc_name.starts_with("SP_HELP") || proc_name.starts_with("SP_COLUMNS") || proc_name.starts_with("SP_TABLES") || proc_name == "SP_WHO" || proc_name == "SP_WHO2" {
                Class::ReadOnly
            } else {
                Class::Write
            }
        }
        "DROP" => Class::Dangerous(format!("DROP {}", words.get(1).cloned().unwrap_or_default())),
        "TRUNCATE" => Class::Dangerous("TRUNCATE 会清空整张表".into()),
        "SHUTDOWN" | "FLUSH" | "RESET" | "PURGE" | "KILL" => Class::Dangerous(format!("{first} 影响整个服务器")),
        "ALTER" => {
            let upper = stmt.to_ascii_uppercase();
            if upper.contains(" DROP ") || upper.contains("\tDROP ") || upper.contains("\nDROP ") {
                Class::Dangerous("ALTER … DROP 会删除列 / 索引 / 分区".into())
            } else {
                Class::Write
            }
        }
        "DELETE" => {
            if has_where(stmt) {
                Class::Write
            } else {
                Class::Dangerous("DELETE 没有 WHERE，会删除整张表的数据".into())
            }
        }
        "UPDATE" => {
            if has_where(stmt) {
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

    #[test]
    fn splits_respecting_quotes_and_comments() {
        let sql = "SELECT 'a;b', \"c;d\", `e;f`; -- comment; here\nINSERT INTO t VALUES ('x''y;z'); /* multi;\nline */ UPDATE t SET a=1 # tail;\n;;";
        let v = split_statements(sql);
        assert_eq!(v.len(), 3, "{v:?}");
        assert_eq!(v[0], "SELECT 'a;b', \"c;d\", `e;f`");
        assert_eq!(v[1], "INSERT INTO t VALUES ('x''y;z')");
        assert_eq!(v[2], "UPDATE t SET a=1");
        assert!(split_statements("   \n ").is_empty());
        assert_eq!(split_statements("select 1").len(), 1);
    }

    #[test]
    fn classifies_statements() {
        assert_eq!(classify("select * from t"), Class::ReadOnly);
        assert_eq!(classify("  SHOW TABLES"), Class::ReadOnly);
        assert_eq!(classify("WITH x AS (SELECT 1) SELECT * FROM x"), Class::ReadOnly);
        assert_eq!(classify("EXPLAIN SELECT 1"), Class::ReadOnly);
        assert_eq!(classify("insert into t values (1)"), Class::Write);
        assert_eq!(classify("UPDATE t SET a=1 WHERE id=2"), Class::Write);
        assert_eq!(classify("DELETE FROM t WHERE name='where'"), Class::Write);
        assert!(matches!(classify("UPDATE t SET a='WHERE'"), Class::Dangerous(_)));
        assert!(matches!(classify("delete from t"), Class::Dangerous(_)));
        assert!(matches!(classify("DROP TABLE t"), Class::Dangerous(m) if m.contains("DROP TABLE")));
        assert!(matches!(classify("truncate t"), Class::Dangerous(_)));
        assert!(matches!(classify("ALTER TABLE t DROP COLUMN c"), Class::Dangerous(_)));
        assert_eq!(classify("ALTER TABLE t ADD COLUMN c INT"), Class::Write);
        assert!(matches!(classify("FLUSH TABLES"), Class::Dangerous(_)));
        assert_eq!(classify("EXEC sp_help 't'"), Class::ReadOnly);
        assert_eq!(classify("exec dbo.do_something 1"), Class::Write);
    }
}
