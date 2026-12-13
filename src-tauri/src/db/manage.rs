//! 库 / 模式和表的日常管理：新建、删除数据库（PostgreSQL、SQL Server 的树上那一层是模式），删除、清空、重命名表。
//!
//! SQL 只在后端生成：界面送来的是「要做什么」，先用 `*_preview` 拿到要执行的语句给用户看，确认后再执行。
//! 删库 / 删模式要求把名字原样再输一遍（`typed`），后端也核对——界面写错了也删不掉。

use serde::{Deserialize, Serialize};

use super::edit::Flavor;
use super::{DbManager, Dialect, Driver, meta};
use crate::error::{AppError, AppResult};

/// 要新建的库 / 模式
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseDef {
    pub name: String,
    /// `database` / `schema`；不给 = 这种数据库在对象树上显示的那一层
    #[serde(default)]
    pub kind: Option<String>,
    /// MySQL：字符集（不给 = 服务器的默认值）
    #[serde(default)]
    pub charset: Option<String>,
    /// MySQL / SQL Server：排序规则（不给 = 字符集 / 服务器的默认值）
    #[serde(default)]
    pub collation: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Charset {
    pub name: String,
    pub description: String,
    pub default_collation: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Collation {
    pub name: String,
    pub charset: String,
}

/// 「新建数据库」对话框要用的东西
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseOptions {
    /// 这个连接上能建什么：`database` / `schema`（第一个是对象树上显示的那一层）；空 = 不能建（SQLite 一个文件就是一个库）
    pub kinds: Vec<String>,
    pub charsets: Vec<Charset>,
    pub collations: Vec<Collation>,
    pub default_charset: Option<String>,
    pub default_collation: Option<String>,
}

/// 对一张表 / 视图做什么
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum TableOp {
    /// 删除表 / 视图
    Drop,
    /// 清空表（删掉全部行，结构留着）
    Truncate,
    /// 改名
    Rename { to: String },
}

fn default_kind(flavor: Flavor) -> AppResult<&'static str> {
    match flavor {
        Flavor::Mysql | Flavor::ClickHouse => Ok("database"),
        Flavor::Pg | Flavor::Mssql => Ok("schema"),
        Flavor::Sqlite => Err(AppError::Invalid("SQLite 一个文件就是一个数据库：要新的库，新建一个连接、填一个新的文件路径即可".into())),
    }
}

fn kind_label(kind: &str) -> &'static str {
    if kind == "schema" { "模式" } else { "数据库" }
}

fn check_name(what: &str, name: &str) -> AppResult<String> {
    let n = name.trim();
    if n.is_empty() {
        return Err(AppError::Invalid(format!("{what}名称不能为空")));
    }
    if n.chars().count() > 64 {
        return Err(AppError::Invalid(format!("{what}名称太长（最多 64 个字符）")));
    }
    if n.chars().any(|c| c.is_control()) {
        return Err(AppError::Invalid(format!("{what}名称里不能有换行这类控制字符")));
    }
    Ok(n.to_string())
}

/// 字符集 / 排序规则的名字只会是字母、数字、下划线
fn check_word(what: &str, v: &Option<String>) -> AppResult<Option<String>> {
    match v.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) if s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => Ok(Some(s.to_string())),
        Some(s) => Err(AppError::Invalid(format!("{what}的名字不对：{s}"))),
    }
}

fn is_system(flavor: Flavor, name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    match flavor {
        Flavor::Mysql => matches!(n.as_str(), "mysql" | "information_schema" | "performance_schema" | "sys"),
        Flavor::ClickHouse => matches!(n.as_str(), "system" | "information_schema" | "default"),
        Flavor::Pg => n == "information_schema" || n == "public" || n.starts_with("pg_") || n == "sys" || n.starts_with("sys_"),
        Flavor::Mssql => matches!(n.as_str(), "dbo" | "sys" | "guest" | "information_schema") || n.starts_with("db_"),
        Flavor::Sqlite => true,
    }
}

/// 新建库 / 模式的语句
pub fn create_database_sql(flavor: Flavor, d: &dyn Dialect, def: &DatabaseDef) -> AppResult<Vec<String>> {
    let kind = match def.kind.as_deref().filter(|k| !k.is_empty()) {
        Some(k) => k,
        None => default_kind(flavor)?,
    };
    let name = check_name(kind_label(kind), &def.name)?;
    let charset = check_word("字符集", &def.charset)?;
    let collation = check_word("排序规则", &def.collation)?;
    let q = d.quote_ident(&name);
    Ok(vec![match (flavor, kind) {
        (Flavor::Mysql, "database") => {
            let mut s = format!("CREATE DATABASE {q}");
            if let Some(cs) = charset {
                s.push_str(&format!(" CHARACTER SET {cs}"));
            }
            if let Some(co) = collation {
                s.push_str(&format!(" COLLATE {co}"));
            }
            s
        }
        (Flavor::ClickHouse, "database") => format!("CREATE DATABASE {q}"),
        (Flavor::Pg | Flavor::Mssql, "schema") => format!("CREATE SCHEMA {q}"),
        (Flavor::Pg, "database") => format!("CREATE DATABASE {q}"),
        (Flavor::Mssql, "database") => match collation {
            Some(co) => format!("CREATE DATABASE {q} COLLATE {co}"),
            None => format!("CREATE DATABASE {q}"),
        },
        (Flavor::Sqlite, _) => return Err(default_kind(flavor).unwrap_err()),
        (_, other) => return Err(AppError::Invalid(format!("这种数据库不能新建「{other}」"))),
    }])
}

/// 删除库 / 模式的语句（只删对象树上显示的那一层）
pub fn drop_database_sql(flavor: Flavor, d: &dyn Dialect, name: &str) -> AppResult<Vec<String>> {
    let kind = default_kind(flavor)?;
    let name = check_name(kind_label(kind), name)?;
    if is_system(flavor, &name) {
        return Err(AppError::Invalid(format!("{name} 是系统自带的{}，不能在这里删除", kind_label(kind))));
    }
    let q = d.quote_ident(&name);
    Ok(vec![match flavor {
        Flavor::Mysql | Flavor::ClickHouse => format!("DROP DATABASE {q}"),
        // PostgreSQL：连同里面的表、视图、函数一起删（不带 CASCADE 的话非空的模式删不掉）
        Flavor::Pg => format!("DROP SCHEMA {q} CASCADE"),
        // SQL Server 没有 CASCADE：里面还有东西时服务器会拒绝
        Flavor::Mssql => format!("DROP SCHEMA {q}"),
        Flavor::Sqlite => unreachable!("default_kind 已经拒绝"),
    }])
}

/// 表 / 视图上的操作。`kind`：table / view；`materialized`：PostgreSQL 的物化视图
pub fn table_op_sql(flavor: Flavor, d: &dyn Dialect, schema: &str, table: &str, kind: &str, materialized: bool, op: &TableOp) -> AppResult<Vec<String>> {
    let is_view = kind == "view";
    // SQLite 只有 main 一个库，不带前缀（带上的话 ALTER … RENAME 不认）
    let q = |name: &str| if flavor == Flavor::Sqlite { d.quote_ident(name) } else { d.qualified(schema, name) };
    let me = q(table);
    let what = if !is_view {
        "TABLE"
    } else if materialized && flavor == Flavor::Pg {
        "MATERIALIZED VIEW"
    } else {
        "VIEW"
    };
    Ok(vec![match op {
        TableOp::Drop => match flavor {
            // ClickHouse 的视图也是用 DROP TABLE 删
            Flavor::ClickHouse => format!("DROP TABLE {me}"),
            _ => format!("DROP {what} {me}"),
        },
        TableOp::Truncate => {
            if is_view {
                return Err(AppError::Invalid("视图里没有自己的数据，不能清空".into()));
            }
            match flavor {
                Flavor::Sqlite => format!("DELETE FROM {me}"),
                _ => format!("TRUNCATE TABLE {me}"),
            }
        }
        TableOp::Rename { to } => {
            let to = check_name("新的", to)?;
            if to == table {
                return Err(AppError::Invalid("新名字和现在的一样".into()));
            }
            match flavor {
                Flavor::Mysql | Flavor::ClickHouse => format!("RENAME TABLE {me} TO {}", q(&to)),
                Flavor::Pg => format!("ALTER {what} {me} RENAME TO {}", d.quote_ident(&to)),
                Flavor::Sqlite => {
                    if is_view {
                        return Err(AppError::Invalid("SQLite 的视图不能改名：删掉重建".into()));
                    }
                    format!("ALTER TABLE {me} RENAME TO {}", d.quote_ident(&to))
                }
                Flavor::Mssql => format!("EXEC sp_rename {}, {}", d.quote_str(&me), d.quote_str(&to)),
            }
        }
    }])
}

impl DbManager {
    /// 「新建数据库」对话框要用的：能建什么、有哪些字符集和排序规则
    pub async fn database_options(&self, conn_id: String) -> AppResult<DatabaseOptions> {
        let s = self.get(&conn_id)?;
        let mut out = DatabaseOptions::default();
        match &s.driver {
            Driver::Mysql(d) => {
                out.kinds = vec!["database".into()];
                // [字符集, 说明, 默认排序规则, …]
                let cs = meta(d.rows_text("SHOW CHARACTER SET")).await?;
                out.charsets = cs
                    .iter()
                    .filter_map(|r| Some(Charset { name: r.first()?.clone()?, description: r.get(1).cloned().flatten().unwrap_or_default(), default_collation: r.get(2).cloned().flatten().unwrap_or_default() }))
                    .collect();
                // [排序规则, 字符集, …]；MariaDB 新版本里有不属于任何字符集的排序规则，跳过
                let co = meta(d.rows_text("SHOW COLLATION")).await?;
                out.collations = co.iter().filter_map(|r| Some(Collation { name: r.first()?.clone()?, charset: r.get(1)?.clone()? })).collect();
                out.charsets.sort_by(|a, b| a.name.cmp(&b.name));
                out.collations.sort_by(|a, b| a.name.cmp(&b.name));
                if let Ok(rows) = meta(d.rows_text("SELECT @@character_set_server, @@collation_server")).await
                    && let Some(r) = rows.first()
                {
                    out.default_charset = r.first().cloned().flatten();
                    out.default_collation = r.get(1).cloned().flatten();
                }
            }
            Driver::ClickHouse(_) => out.kinds = vec!["database".into()],
            Driver::Pg(_) | Driver::Mssql(_) => out.kinds = vec!["schema".into(), "database".into()],
            Driver::Sqlite(_) => {}
        }
        Ok(out)
    }

    pub async fn database_create_preview(&self, conn_id: String, def: DatabaseDef) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        create_database_sql(Flavor::of(&s.driver), s.driver.dialect(), &def)
    }

    /// 新建库 / 模式。返回执行了的语句
    pub async fn database_create(&self, conn_id: String, def: DatabaseDef) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        if s.read_only {
            return Err(AppError::Invalid("该连接是只读模式，不能新建（可在连接设置里关闭只读）".into()));
        }
        let stmts = create_database_sql(Flavor::of(&s.driver), s.driver.dialect(), &def)?;
        let _gate = s.gate.read().await;
        s.refuse_inside_user_tx("新建").await?;
        for sql in &stmts {
            s.driver.execute(sql, None, 1).await?;
        }
        Ok(stmts)
    }

    pub async fn database_drop_preview(&self, conn_id: String, name: String) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        drop_database_sql(Flavor::of(&s.driver), s.driver.dialect(), &name)
    }

    /// 删除库 / 模式。`typed` 是用户照着名字又输了一遍的内容：和名字不一样就不删
    pub async fn database_drop(&self, conn_id: String, name: String, typed: String) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        if s.read_only {
            return Err(AppError::Invalid("该连接是只读模式，不能删除（可在连接设置里关闭只读）".into()));
        }
        let stmts = drop_database_sql(Flavor::of(&s.driver), s.driver.dialect(), &name)?;
        if typed != name.trim() {
            return Err(AppError::Invalid("输入的名称和要删除的不一致，没有删除".into()));
        }
        // 删的时候不能有别的语句在这条连接上跑
        let _gate = s.gate.write().await;
        s.refuse_inside_user_tx("删除").await?;
        for sql in &stmts {
            s.driver.execute(sql, None, 1).await?;
        }
        // 会话的当前库正是被删的那个：忘掉它
        if let Ok(mut cur) = s.schema.lock()
            && cur.as_deref() == Some(name.trim())
        {
            *cur = None;
        }
        s.driver.forget_session_state();
        Ok(stmts)
    }

    async fn table_op_statements(&self, conn_id: &str, schema: &str, table: &str, op: &TableOp) -> AppResult<Vec<String>> {
        let s = self.get(conn_id)?;
        let tables = meta(s.driver.tables(schema)).await?;
        let t = tables.iter().find(|t| t.name == table).ok_or_else(|| AppError::NotFound(format!("表 {schema}.{table} 不存在（可能刚被删掉，刷新一下再试）")))?;
        let materialized = t.engine.as_deref().is_some_and(|e| e.contains("materialized"));
        table_op_sql(Flavor::of(&s.driver), s.driver.dialect(), schema, table, &t.kind, materialized, op)
    }

    pub async fn table_op_preview(&self, conn_id: String, schema: String, table: String, op: TableOp) -> AppResult<Vec<String>> {
        self.table_op_statements(&conn_id, &schema, &table, &op).await
    }

    /// 删除 / 清空 / 重命名一张表。生产连接要 `confirmed`
    pub async fn table_op(&self, conn_id: String, schema: String, table: String, op: TableOp, confirmed: bool) -> AppResult<Vec<String>> {
        let s = self.get(&conn_id)?;
        if s.read_only {
            return Err(AppError::Invalid("该连接是只读模式，不能修改（可在连接设置里关闭只读）".into()));
        }
        s.refuse_inside_user_tx("这个操作").await?;
        let stmts = self.table_op_statements(&conn_id, &schema, &table, &op).await?;
        if s.protected && !confirmed {
            return Err(AppError::NeedsConfirm(format!("生产环境：{}", stmts.join("；"))));
        }
        let _gate = s.gate.read().await;
        for sql in &stmts {
            s.driver.execute(sql, Some(&schema), 1).await?;
        }
        Ok(stmts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::BacktickDialect;
    use crate::db::pg::PgDialect;

    const MY: BacktickDialect = BacktickDialect { numeric_prefixes: &[] };

    fn def(name: &str) -> DatabaseDef {
        DatabaseDef { name: name.into(), ..Default::default() }
    }

    #[test]
    fn create_statements_by_database() {
        assert_eq!(create_database_sql(Flavor::Mysql, &MY, &def(" shop ")).unwrap(), vec!["CREATE DATABASE `shop`"]);
        let full = DatabaseDef { name: "订单`库".into(), kind: None, charset: Some("utf8mb4".into()), collation: Some("utf8mb4_0900_ai_ci".into()) };
        assert_eq!(create_database_sql(Flavor::Mysql, &MY, &full).unwrap(), vec!["CREATE DATABASE `订单``库` CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci"]);
        assert_eq!(create_database_sql(Flavor::ClickHouse, &MY, &def("logs")).unwrap(), vec!["CREATE DATABASE `logs`"]);
        assert_eq!(create_database_sql(Flavor::Pg, &PgDialect, &def("app")).unwrap(), vec!["CREATE SCHEMA \"app\""]);
        let as_db = DatabaseDef { name: "app".into(), kind: Some("database".into()), ..Default::default() };
        assert_eq!(create_database_sql(Flavor::Pg, &PgDialect, &as_db).unwrap(), vec!["CREATE DATABASE \"app\""]);
        // 不合规的输入
        assert!(create_database_sql(Flavor::Mysql, &MY, &def("  ")).unwrap_err().to_string().contains("不能为空"));
        assert!(create_database_sql(Flavor::Mysql, &MY, &def(&"x".repeat(65))).is_err());
        assert!(create_database_sql(Flavor::Mysql, &MY, &def("a\nb")).is_err());
        let bad = DatabaseDef { name: "a".into(), charset: Some("utf8; DROP DATABASE x".into()), ..Default::default() };
        assert!(create_database_sql(Flavor::Mysql, &MY, &bad).unwrap_err().to_string().contains("字符集"));
        assert!(create_database_sql(Flavor::Sqlite, &PgDialect, &def("a")).unwrap_err().to_string().contains("一个文件就是一个数据库"));
        let schema_on_mysql = DatabaseDef { name: "a".into(), kind: Some("schema".into()), ..Default::default() };
        assert!(create_database_sql(Flavor::Mysql, &MY, &schema_on_mysql).is_err());
    }

    #[test]
    fn drop_statements_refuse_system_names() {
        assert_eq!(drop_database_sql(Flavor::Mysql, &MY, "shop").unwrap(), vec!["DROP DATABASE `shop`"]);
        assert_eq!(drop_database_sql(Flavor::Pg, &PgDialect, "app").unwrap(), vec!["DROP SCHEMA \"app\" CASCADE"]);
        for (f, name) in [(Flavor::Mysql, "mysql"), (Flavor::Mysql, "SYS"), (Flavor::ClickHouse, "system"), (Flavor::Pg, "public"), (Flavor::Pg, "pg_catalog"), (Flavor::Mssql, "dbo")] {
            assert!(drop_database_sql(f, &MY, name).unwrap_err().to_string().contains("系统自带"), "{name}");
        }
        assert!(drop_database_sql(Flavor::Sqlite, &MY, "main").is_err());
    }

    #[test]
    fn table_statements_by_database() {
        let op = |f, d: &dyn Dialect, kind, mat, op: TableOp| table_op_sql(f, d, "s", "t", kind, mat, &op).map(|v| v.join(";"));
        let rename = || TableOp::Rename { to: "t2".into() };
        assert_eq!(op(Flavor::Mysql, &MY, "table", false, TableOp::Drop).unwrap(), "DROP TABLE `s`.`t`");
        assert_eq!(op(Flavor::Mysql, &MY, "view", false, TableOp::Drop).unwrap(), "DROP VIEW `s`.`t`");
        assert_eq!(op(Flavor::Mysql, &MY, "table", false, TableOp::Truncate).unwrap(), "TRUNCATE TABLE `s`.`t`");
        assert_eq!(op(Flavor::Mysql, &MY, "table", false, rename()).unwrap(), "RENAME TABLE `s`.`t` TO `s`.`t2`");
        assert_eq!(op(Flavor::ClickHouse, &MY, "view", false, TableOp::Drop).unwrap(), "DROP TABLE `s`.`t`");
        assert_eq!(op(Flavor::Pg, &PgDialect, "view", true, TableOp::Drop).unwrap(), "DROP MATERIALIZED VIEW \"s\".\"t\"");
        assert_eq!(op(Flavor::Pg, &PgDialect, "table", false, rename()).unwrap(), "ALTER TABLE \"s\".\"t\" RENAME TO \"t2\"");
        assert_eq!(op(Flavor::Pg, &PgDialect, "view", false, rename()).unwrap(), "ALTER VIEW \"s\".\"t\" RENAME TO \"t2\"");
        assert_eq!(op(Flavor::Sqlite, &PgDialect, "table", false, TableOp::Truncate).unwrap(), "DELETE FROM \"t\"");
        assert_eq!(op(Flavor::Sqlite, &PgDialect, "table", false, rename()).unwrap(), "ALTER TABLE \"t\" RENAME TO \"t2\"");
        assert!(op(Flavor::Sqlite, &PgDialect, "view", false, rename()).is_err());
        assert!(op(Flavor::Mysql, &MY, "view", false, TableOp::Truncate).unwrap_err().to_string().contains("不能清空"));
        assert!(op(Flavor::Mysql, &MY, "table", false, TableOp::Rename { to: "t".into() }).is_err());
        assert!(op(Flavor::Mysql, &MY, "table", false, TableOp::Rename { to: " ".into() }).is_err());
    }
}
