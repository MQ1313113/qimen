//! 本地配置库（SQLite）：分组、连接、加密凭据。

pub mod deploy;
mod migrations;

pub use deploy::{DeployProject, Deployment, DeploymentInput};

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection as Db, OptionalExtension, Row, params};
use zeroize::Zeroizing;

use crate::error::{AppError, AppResult};
use crate::model::{Connection, ConnectionInput, Group, SecretField, Tree};
use crate::secret::{self, Vault};

pub struct Store {
    db: Db,
}

/// 删除连接时留下的快照（只在内存里，给「撤销删除」用）
#[derive(Clone)]
pub struct DeletedConnection {
    pub conn: Connection,
    /// 加密的凭据原样：字段名、nonce、密文
    pub secrets: Vec<(String, Vec<u8>, Vec<u8>)>,
    /// 收藏的查询：名称、SQL、创建和更新时间
    pub favorites: Vec<(String, String, i64, i64)>,
    /// 删之前拿它当隧道的连接
    pub tunnel_dependents: Vec<String>,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// 把 TEXT 列解析成字符串枚举，解析失败转成 rusqlite 错误。
fn parse_col<T: std::str::FromStr<Err = AppError>>(row: &Row, idx: usize) -> rusqlite::Result<T> {
    let s: String = row.get(idx)?;
    s.parse().map_err(|e: AppError| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Text, e.to_string().into())
    })
}

const CONN_COLS: &str = "id, group_id, kind, name, host, port, username, env, driver_mode, tunnel_id, options_json, sort, created_at, updated_at, deploy_project";

fn row_to_connection(row: &Row) -> rusqlite::Result<Connection> {
    let options_json: String = row.get(10)?;
    Ok(Connection {
        id: row.get(0)?,
        group_id: row.get(1)?,
        kind: parse_col(row, 2)?,
        name: row.get(3)?,
        host: row.get(4)?,
        port: row.get(5)?,
        username: row.get(6)?,
        env: parse_col(row, 7)?,
        driver_mode: parse_col(row, 8)?,
        tunnel_id: row.get(9)?,
        options: serde_json::from_str(&options_json).unwrap_or_else(|_| serde_json::json!({})),
        sort: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
        saved_secrets: Vec::new(),
        deploy_project: row.get(14)?,
    })
}

impl Store {
    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let db = Db::open(path)?;
        Self::init(db, Some(path))
    }

    #[cfg(test)]
    pub fn open_in_memory() -> AppResult<Self> {
        Self::init(Db::open_in_memory()?, None)
    }

    fn init(mut db: Db, path: Option<&Path>) -> AppResult<Self> {
        // WAL：崩溃安全、读写不互斥；busy_timeout 避免偶发锁冲突直接报错
        db.pragma_update(None, "journal_mode", "WAL")?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        db.pragma_update(None, "foreign_keys", true)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        migrations::run(&mut db, path)?;
        Ok(Self { db })
    }

    // ---------- 分组 ----------

    pub fn create_group(&self, name: &str, parent_id: Option<&str>) -> AppResult<Group> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::Invalid("分组名称不能为空".into()));
        }
        if let Some(p) = parent_id {
            self.ensure_group(p)?;
        }
        let sort: i64 = self.db.query_row(
            "SELECT COALESCE(MAX(sort), -1) + 1 FROM groups WHERE parent_id IS ?1",
            [parent_id],
            |r| r.get(0),
        )?;
        let g = Group { id: new_id(), parent_id: parent_id.map(Into::into), name: name.into(), sort };
        self.db.execute(
            "INSERT INTO groups (id, parent_id, name, sort) VALUES (?1, ?2, ?3, ?4)",
            params![g.id, g.parent_id, g.name, g.sort],
        )?;
        Ok(g)
    }

    pub fn rename_group(&self, id: &str, name: &str) -> AppResult<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::Invalid("分组名称不能为空".into()));
        }
        let n = self.db.execute("UPDATE groups SET name = ?2 WHERE id = ?1", params![id, name])?;
        if n == 0 {
            return Err(AppError::NotFound(format!("分组 {id}")));
        }
        Ok(())
    }

    pub fn move_group(&self, id: &str, parent_id: Option<&str>) -> AppResult<()> {
        self.ensure_group(id)?;
        if let Some(p) = parent_id {
            self.ensure_group(p)?;
            // 不允许移到自己或自己的子孙下面，避免成环
            let cyclic: bool = self.db.query_row(
                "WITH RECURSIVE up(id) AS (SELECT ?1 UNION SELECT g.parent_id FROM groups g JOIN up ON g.id = up.id WHERE g.parent_id IS NOT NULL)
                 SELECT EXISTS(SELECT 1 FROM up WHERE id = ?2)",
                params![p, id],
                |r| r.get(0),
            )?;
            if cyclic {
                return Err(AppError::Invalid("不能把分组移到它自己的子分组里".into()));
            }
        }
        self.db.execute("UPDATE groups SET parent_id = ?2 WHERE id = ?1", params![id, parent_id])?;
        Ok(())
    }

    /// 删除分组。**里面还有连接（包括子分组里的）就不许删**——先把连接移走或删掉；
    /// 只剩空的子分组时，子分组上移到父分组（不会删任何连接）。
    pub fn delete_group(&mut self, id: &str) -> AppResult<()> {
        let (name, parent): (String, Option<String>) = self
            .db
            .query_row("SELECT name, parent_id FROM groups WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("分组 {id}")))?;
        // 整棵子树里的连接数（用户 2026-12-08 定的规矩：有连接就不让删）
        let inside: i64 = self.db.query_row(
            "WITH RECURSIVE sub(id) AS (SELECT ?1 UNION ALL SELECT g.id FROM groups g JOIN sub ON g.parent_id = sub.id)
             SELECT COUNT(*) FROM connections WHERE group_id IN (SELECT id FROM sub)",
            [&id],
            |r| r.get(0),
        )?;
        if inside > 0 {
            return Err(AppError::Invalid(format!("分组「{name}」里还有 {inside} 个连接（包括子分组里的），先把它们移走或删掉，再删分组")));
        }
        let tx = self.db.transaction()?;
        tx.execute("UPDATE connections SET group_id = ?2 WHERE group_id = ?1", params![id, parent])?;
        tx.execute("UPDATE groups SET parent_id = ?2 WHERE parent_id = ?1", params![id, parent])?;
        tx.execute("DELETE FROM groups WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    fn ensure_group(&self, id: &str) -> AppResult<()> {
        let exists: bool =
            self.db.query_row("SELECT EXISTS(SELECT 1 FROM groups WHERE id = ?1)", [id], |r| r.get(0))?;
        if exists { Ok(()) } else { Err(AppError::NotFound(format!("分组 {id}"))) }
    }

    // ---------- 连接 ----------

    pub fn list_tree(&self) -> AppResult<Tree> {
        let mut stmt = self.db.prepare("SELECT id, parent_id, name, sort FROM groups ORDER BY sort, name")?;
        let groups = stmt
            .query_map([], |r| Ok(Group { id: r.get(0)?, parent_id: r.get(1)?, name: r.get(2)?, sort: r.get(3)? }))?
            .collect::<Result<Vec<_>, _>>()?;

        let mut stmt = self.db.prepare(&format!("SELECT {CONN_COLS} FROM connections ORDER BY sort, name"))?;
        let mut connections = stmt.query_map([], row_to_connection)?.collect::<Result<Vec<_>, _>>()?;

        let mut stmt = self.db.prepare("SELECT conn_id, field FROM secrets")?;
        let mut saved: std::collections::HashMap<String, Vec<SecretField>> = Default::default();
        for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, parse_col::<SecretField>(r, 1)?)))? {
            let (cid, f) = row?;
            saved.entry(cid).or_default().push(f);
        }
        for c in &mut connections {
            c.saved_secrets = saved.remove(&c.id).unwrap_or_default();
        }
        Ok(Tree { groups, connections })
    }

    pub fn get_connection(&self, id: &str) -> AppResult<Connection> {
        let mut c = self
            .db
            .query_row(&format!("SELECT {CONN_COLS} FROM connections WHERE id = ?1"), [id], row_to_connection)
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("连接 {id}")))?;
        c.saved_secrets = self.secret_fields(id)?;
        Ok(c)
    }

    fn check_refs(&self, input: &ConnectionInput, self_id: Option<&str>) -> AppResult<()> {
        if let Some(p) = &input.deploy_project {
            if input.group_id.is_some() {
                return Err(AppError::Invalid("部署服务器不放进连接分组".into()));
            }
            // 项目还没建（新建部署时填的新项目名）：先建出来
            self.ensure_deploy_project(p.trim())?;
        }
        if let Some(g) = &input.group_id {
            self.ensure_group(g)?;
        }
        if let Some(t) = &input.tunnel_id {
            if Some(t.as_str()) == self_id {
                return Err(AppError::Invalid("连接不能经由自己建立隧道".into()));
            }
            let kind: Option<String> =
                self.db.query_row("SELECT kind FROM connections WHERE id = ?1", [t], |r| r.get(0)).optional()?;
            match kind.as_deref() {
                Some("ssh") => {}
                Some(_) => return Err(AppError::Invalid("隧道只能经由 SSH 连接".into())),
                None => return Err(AppError::NotFound(format!("隧道连接 {t}"))),
            }
        }
        Ok(())
    }

    pub fn create_connection(&self, input: &ConnectionInput) -> AppResult<Connection> {
        input.validate()?;
        self.check_refs(input, None)?;
        let id = new_id();
        let now = now_ms();
        let sort: i64 = self.db.query_row(
            "SELECT COALESCE(MAX(sort), -1) + 1 FROM connections WHERE group_id IS ?1",
            [&input.group_id],
            |r| r.get(0),
        )?;
        self.db.execute(
            &format!("INSERT INTO connections ({CONN_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13, ?14)"),
            params![
                id,
                input.group_id,
                input.kind.as_str(),
                input.name.trim(),
                input.host.trim(),
                input.port,
                input.username,
                input.env.as_str(),
                input.driver_mode.as_str(),
                input.tunnel_id,
                input.options.to_string(),
                sort,
                now,
                input.deploy_project.as_deref().map(str::trim),
            ],
        )?;
        self.get_connection(&id)
    }

    pub fn update_connection(&self, id: &str, input: &ConnectionInput) -> AppResult<Connection> {
        input.validate()?;
        self.check_refs(input, Some(id))?;
        let n = self.db.execute(
            "UPDATE connections SET group_id = ?2, kind = ?3, name = ?4, host = ?5, port = ?6, username = ?7, env = ?8,
             driver_mode = ?9, tunnel_id = ?10, options_json = ?11, updated_at = ?12, deploy_project = ?13 WHERE id = ?1",
            params![
                id,
                input.group_id,
                input.kind.as_str(),
                input.name.trim(),
                input.host.trim(),
                input.port,
                input.username,
                input.env.as_str(),
                input.driver_mode.as_str(),
                input.tunnel_id,
                input.options.to_string(),
                now_ms(),
                input.deploy_project.as_deref().map(str::trim),
            ],
        )?;
        if n == 0 {
            return Err(AppError::NotFound(format!("连接 {id}")));
        }
        self.get_connection(id)
    }

    pub fn move_connection(&self, id: &str, group_id: Option<&str>) -> AppResult<()> {
        if let Some(g) = group_id {
            self.ensure_group(g)?;
        }
        let n = self.db.execute("UPDATE connections SET group_id = ?2 WHERE id = ?1", params![id, group_id])?;
        if n == 0 {
            return Err(AppError::NotFound(format!("连接 {id}")));
        }
        Ok(())
    }

    /// 删除连接（其凭据级联删除；以它为隧道的连接自动改为直连）。
    pub fn delete_connection(&self, id: &str) -> AppResult<()> {
        let n = self.db.execute("DELETE FROM connections WHERE id = ?1", [id])?;
        if n == 0 {
            return Err(AppError::NotFound(format!("连接 {id}")));
        }
        Ok(())
    }

    /// 删除之前把这条连接整个记下来（「撤销删除」用）：连接行、加密的凭据（原样，不解密）、收藏的查询、
    /// 以及拿它当隧道的连接（删除时 tunnel_id 被置成 NULL，恢复时放回去）。只在内存里留着
    pub fn snapshot_connection(&self, id: &str) -> AppResult<DeletedConnection> {
        let conn = self.get_connection(id)?;
        let mut st = self.db.prepare("SELECT field, nonce, ciphertext FROM secrets WHERE conn_id = ?1 ORDER BY field")?;
        let secrets = st
            .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?, r.get::<_, Vec<u8>>(2)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut st = self.db.prepare("SELECT name, sql, created_at, updated_at FROM query_favorites WHERE conn_id = ?1 ORDER BY id")?;
        let favorites = st
            .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut st = self.db.prepare("SELECT id FROM connections WHERE tunnel_id = ?1")?;
        let tunnel_dependents = st.query_map([id], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(DeletedConnection { conn, secrets, favorites, tunnel_dependents })
    }

    /// 把快照里的连接放回去（原 ID、原来的排序和时间、原来的密码密文、原来的收藏）。
    /// 同 ID 的连接已经在了就拒绝（不覆盖）；分组 / 隧道 / 被它挑的跳板机已经不在了就放宽成不设
    pub fn restore_connection(&self, snap: &DeletedConnection) -> AppResult<()> {
        let c = &snap.conn;
        let tx = self.db.unchecked_transaction()?;
        let exists: Option<i64> = tx.query_row("SELECT 1 FROM connections WHERE id = ?1", [&c.id], |r| r.get(0)).optional()?;
        if exists.is_some() {
            return Err(AppError::Invalid("已经有一条同样 ID 的连接了，没有重复恢复".into()));
        }
        let group_ok: Option<String> = match &c.group_id {
            Some(g) => {
                let ok: Option<i64> = tx.query_row("SELECT 1 FROM groups WHERE id = ?1", [g], |r| r.get(0)).optional()?;
                ok.map(|_| g.clone())
            }
            None => None,
        };
        let tunnel_ok: Option<String> = match &c.tunnel_id {
            Some(t) => {
                let ok: Option<i64> = tx.query_row("SELECT 1 FROM connections WHERE id = ?1", [t], |r| r.get(0)).optional()?;
                ok.map(|_| t.clone())
            }
            None => None,
        };
        tx.execute(
            &format!("INSERT INTO connections ({CONN_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"),
            params![
                c.id,
                group_ok,
                c.kind.as_str(),
                c.name,
                c.host,
                c.port,
                c.username,
                c.env.as_str(),
                c.driver_mode.as_str(),
                tunnel_ok,
                c.options.to_string(),
                c.sort,
                c.created_at,
                c.updated_at,
                c.deploy_project.as_deref(),
            ],
        )?;
        for (field, nonce, ciphertext) in &snap.secrets {
            tx.execute(
                "INSERT INTO secrets (conn_id, field, nonce, ciphertext) VALUES (?1, ?2, ?3, ?4)",
                params![c.id, field, nonce, ciphertext],
            )?;
        }
        for (name, sql, created_at, updated_at) in &snap.favorites {
            tx.execute(
                "INSERT OR IGNORE INTO query_favorites (conn_id, name, sql, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![c.id, name, sql, created_at, updated_at],
            )?;
        }
        for dep in &snap.tunnel_dependents {
            tx.execute("UPDATE connections SET tunnel_id = ?1 WHERE id = ?2 AND tunnel_id IS NULL", params![c.id, dep])?;
        }
        tx.commit()?;
        Ok(())
    }

    // ---------- 备份恢复：按原 ID 写入 ----------

    pub fn insert_group_with_id(&self, g: &Group) -> AppResult<()> {
        if let Some(p) = &g.parent_id {
            self.ensure_group(p)?;
        }
        self.db.execute(
            "INSERT INTO groups (id, parent_id, name, sort) VALUES (?1, ?2, ?3, ?4)",
            params![g.id, g.parent_id, g.name, g.sort],
        )?;
        Ok(())
    }

    pub fn insert_connection_with_id(
        &self,
        id: &str,
        input: &ConnectionInput,
        sort: i64,
        created_at: i64,
    ) -> AppResult<()> {
        input.validate()?;
        // 分组不存在时放到根（备份里可能没带这个分组）
        let group_id = match &input.group_id {
            Some(g) if self.ensure_group(g).is_ok() => Some(g.clone()),
            _ => None,
        };
        self.db.execute(
            &format!("INSERT INTO connections ({CONN_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?11, ?12, ?13, ?14)"),
            params![
                id,
                group_id,
                input.kind.as_str(),
                input.name.trim(),
                input.host.trim(),
                input.port,
                input.username,
                input.env.as_str(),
                input.driver_mode.as_str(),
                input.options.to_string(),
                sort,
                created_at,
                now_ms(),
                input.deploy_project.as_deref().map(str::trim),
            ],
        )?;
        Ok(())
    }

    // ---------- 凭据 ----------

    pub fn secret_fields(&self, conn_id: &str) -> AppResult<Vec<SecretField>> {
        let mut stmt = self.db.prepare("SELECT field FROM secrets WHERE conn_id = ?1 ORDER BY field")?;
        let v = stmt.query_map([conn_id], |r| parse_col(r, 0))?.collect::<Result<Vec<_>, _>>()?;
        Ok(v)
    }

    pub fn has_any_secret(&self) -> AppResult<bool> {
        Ok(self.db.query_row("SELECT EXISTS(SELECT 1 FROM secrets)", [], |r| r.get(0))?)
    }

    pub fn set_secret(&self, vault: &Vault, conn_id: &str, field: SecretField, value: &str) -> AppResult<()> {
        self.get_connection(conn_id)?;
        let sealed = vault.seal(&secret::aad(conn_id, field.as_str()), value.as_bytes())?;
        self.db.execute(
            "INSERT INTO secrets (conn_id, field, nonce, ciphertext) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (conn_id, field) DO UPDATE SET nonce = excluded.nonce, ciphertext = excluded.ciphertext",
            params![conn_id, field.as_str(), sealed.nonce, sealed.ciphertext],
        )?;
        Ok(())
    }

    pub fn clear_secret(&self, conn_id: &str, field: SecretField) -> AppResult<()> {
        self.db.execute("DELETE FROM secrets WHERE conn_id = ?1 AND field = ?2", params![conn_id, field.as_str()])?;
        Ok(())
    }

    /// 解密读取（只在 Rust 内部使用，不暴露为前端命令）。
    pub fn get_secret(&self, vault: &Vault, conn_id: &str, field: SecretField) -> AppResult<Option<Zeroizing<String>>> {
        let row: Option<(Vec<u8>, Vec<u8>)> = self
            .db
            .query_row(
                "SELECT nonce, ciphertext FROM secrets WHERE conn_id = ?1 AND field = ?2",
                params![conn_id, field.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((nonce, ct)) = row else { return Ok(None) };
        let plain = vault.open(&secret::aad(conn_id, field.as_str()), &nonce, &ct)?;
        let s = String::from_utf8(plain.to_vec()).map_err(|_| AppError::SecretUnavailable)?;
        Ok(Some(Zeroizing::new(s)))
    }
}

/// 数据库查询历史（M3）
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryHistoryItem {
    pub id: i64,
    pub sql: String,
    pub ok: bool,
    pub elapsed_ms: i64,
    pub rows: Option<i64>,
    pub created_at: i64,
}

impl Store {
    pub fn add_query_history(&self, conn_id: &str, sql: &str, ok: bool, elapsed_ms: i64, rows: Option<i64>) -> AppResult<()> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        self.db.execute(
            "INSERT INTO query_history (conn_id, sql, ok, elapsed_ms, rows, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![conn_id, sql, ok as i64, elapsed_ms, rows, now],
        )?;
        // 每个连接最多留 500 条
        self.db.execute(
            "DELETE FROM query_history WHERE conn_id = ?1 AND id NOT IN (SELECT id FROM query_history WHERE conn_id = ?1 ORDER BY id DESC LIMIT 500)",
            params![conn_id],
        )?;
        Ok(())
    }

    pub fn list_query_history(&self, conn_id: &str, limit: i64) -> AppResult<Vec<QueryHistoryItem>> {
        let mut st = self.db.prepare(
            "SELECT id, sql, ok, elapsed_ms, rows, created_at FROM query_history WHERE conn_id = ?1 ORDER BY id DESC LIMIT ?2",
        )?;
        let rows = st
            .query_map(params![conn_id, limit.clamp(1, 500)], |r| {
                Ok(QueryHistoryItem {
                    id: r.get(0)?,
                    sql: r.get(1)?,
                    ok: r.get::<_, i64>(2)? != 0,
                    elapsed_ms: r.get(3)?,
                    rows: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn clear_query_history(&self, conn_id: &str) -> AppResult<()> {
        self.db.execute("DELETE FROM query_history WHERE conn_id = ?1", params![conn_id])?;
        Ok(())
    }
}

/// 命令片段
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snippet {
    pub id: i64,
    pub name: String,
    pub content: String,
    pub updated_at: i64,
}

impl Store {
    pub fn list_snippets(&self) -> AppResult<Vec<Snippet>> {
        let mut st = self.db.prepare("SELECT id, name, content, updated_at FROM snippets ORDER BY name COLLATE NOCASE")?;
        let rows = st.query_map([], |r| Ok(Snippet { id: r.get(0)?, name: r.get(1)?, content: r.get(2)?, updated_at: r.get(3)? }))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// `id` 为空 = 新建；否则修改那一条。名称不能和别的片段重复
    pub fn save_snippet(&self, id: Option<i64>, name: &str, content: &str) -> AppResult<Snippet> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::Invalid("片段的名称不能为空".into()));
        }
        if content.trim().is_empty() {
            return Err(AppError::Invalid("片段的内容不能为空".into()));
        }
        let clash: Option<i64> = self.db.query_row("SELECT id FROM snippets WHERE name = ?1", params![name], |r| r.get(0)).optional()?;
        if clash.is_some() && clash != id {
            return Err(AppError::Invalid(format!("已经有一个叫「{name}」的片段")));
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        let id = match id {
            Some(id) => {
                let n = self.db.execute("UPDATE snippets SET name = ?1, content = ?2, updated_at = ?3 WHERE id = ?4", params![name, content, now, id])?;
                if n == 0 {
                    return Err(AppError::NotFound("这个片段已经被删除".into()));
                }
                id
            }
            None => {
                self.db.execute("INSERT INTO snippets (name, content, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)", params![name, content, now])?;
                self.db.last_insert_rowid()
            }
        };
        Ok(Snippet { id, name: name.to_string(), content: content.to_string(), updated_at: now })
    }

    pub fn delete_snippet(&self, id: i64) -> AppResult<()> {
        self.db.execute("DELETE FROM snippets WHERE id = ?1", params![id])?;
        Ok(())
    }
}

/// 收藏的查询
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryFavorite {
    pub id: i64,
    pub name: String,
    pub sql: String,
    pub updated_at: i64,
}

impl Store {
    /// 保存收藏。`overwrite=false` 时同名已存在会报错（让界面先问用户要不要覆盖）。
    pub fn save_query_favorite(&self, conn_id: &str, name: &str, sql: &str, overwrite: bool) -> AppResult<QueryFavorite> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::Invalid("收藏的名称不能为空".into()));
        }
        if sql.trim().is_empty() {
            return Err(AppError::Invalid("没有可收藏的 SQL".into()));
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
        let existing: Option<i64> = self.db.query_row("SELECT id FROM query_favorites WHERE conn_id = ?1 AND name = ?2", params![conn_id, name], |r| r.get(0)).optional()?;
        let id = match existing {
            Some(_) if !overwrite => return Err(AppError::Invalid(format!("已经有一个叫「{name}」的收藏"))),
            Some(id) => {
                self.db.execute("UPDATE query_favorites SET sql = ?1, updated_at = ?2 WHERE id = ?3", params![sql, now, id])?;
                id
            }
            None => {
                self.db.execute("INSERT INTO query_favorites (conn_id, name, sql, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)", params![conn_id, name, sql, now])?;
                self.db.last_insert_rowid()
            }
        };
        Ok(QueryFavorite { id, name: name.to_string(), sql: sql.to_string(), updated_at: now })
    }

    pub fn list_query_favorites(&self, conn_id: &str) -> AppResult<Vec<QueryFavorite>> {
        let mut st = self.db.prepare("SELECT id, name, sql, updated_at FROM query_favorites WHERE conn_id = ?1 ORDER BY name COLLATE NOCASE")?;
        let rows = st.query_map(params![conn_id], |r| Ok(QueryFavorite { id: r.get(0)?, name: r.get(1)?, sql: r.get(2)?, updated_at: r.get(3)? }))?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_query_favorite(&self, conn_id: &str, id: i64) -> AppResult<()> {
        self.db.execute("DELETE FROM query_favorites WHERE conn_id = ?1 AND id = ?2", params![conn_id, id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ConnectionKind, DriverMode, Env};
    use crate::secret::testing::MemorySource;

    fn input(kind: ConnectionKind, name: &str) -> ConnectionInput {
        ConnectionInput {
            group_id: None,
            kind,
            name: name.into(),
            host: "10.0.0.1".into(),
            port: Some(22),
            username: "root".into(),
            env: Env::Test,
            driver_mode: DriverMode::Native,
            tunnel_id: None,
            options: serde_json::json!({ "auth": "password" }),
            deploy_project: None,
        }
    }

    #[test]
    fn connection_crud() {
        let s = Store::open_in_memory().unwrap();
        let g = s.create_group("生产", None).unwrap();
        let mut i = input(ConnectionKind::Ssh, "web-01");
        i.group_id = Some(g.id.clone());
        let c = s.create_connection(&i).unwrap();
        assert_eq!(c.kind, ConnectionKind::Ssh);
        assert_eq!(c.options["auth"], "password");

        i.name = "web-01-renamed".into();
        i.env = Env::Prod;
        let c2 = s.update_connection(&c.id, &i).unwrap();
        assert_eq!(c2.name, "web-01-renamed");
        assert_eq!(c2.env, Env::Prod);
        assert_eq!(c2.created_at, c.created_at);

        let t = s.list_tree().unwrap();
        assert_eq!(t.groups.len(), 1);
        assert_eq!(t.connections.len(), 1);

        s.delete_connection(&c.id).unwrap();
        assert!(s.list_tree().unwrap().connections.is_empty());
        assert!(matches!(s.delete_connection(&c.id), Err(AppError::NotFound(_))));
    }

    #[test]
    fn validation() {
        let s = Store::open_in_memory().unwrap();
        let mut i = input(ConnectionKind::Mysql, " ");
        assert!(matches!(s.create_connection(&i), Err(AppError::Invalid(_))));
        i.name = "db".into();
        i.host = "".into();
        assert!(matches!(s.create_connection(&i), Err(AppError::Invalid(_))));
        // SQLite 不需要主机
        let mut q = input(ConnectionKind::Sqlite, "local");
        q.host = "".into();
        q.port = None;
        assert!(s.create_connection(&q).is_ok());
    }

    #[test]
    fn tunnel_rules() {
        let s = Store::open_in_memory().unwrap();
        let jump = s.create_connection(&input(ConnectionKind::Ssh, "jump")).unwrap();
        let mut r = input(ConnectionKind::Redis, "redis");
        r.tunnel_id = Some(jump.id.clone());
        let redis = s.create_connection(&r).unwrap();

        // 非 SSH 连接不能做隧道
        let mut m = input(ConnectionKind::Mysql, "mysql");
        m.tunnel_id = Some(redis.id.clone());
        assert!(matches!(s.create_connection(&m), Err(AppError::Invalid(_))));

        // 删除跳板机后，依赖它的连接改为直连
        s.delete_connection(&jump.id).unwrap();
        assert_eq!(s.get_connection(&redis.id).unwrap().tunnel_id, None);
    }

    #[test]
    fn delete_group_is_refused_while_it_still_has_connections() {
        let mut s = Store::open_in_memory().unwrap();
        let parent = s.create_group("A", None).unwrap();
        let child = s.create_group("B", Some(&parent.id)).unwrap();
        let mut i = input(ConnectionKind::Ssh, "x");
        i.group_id = Some(child.id.clone());
        let c = s.create_connection(&i).unwrap();

        // 有连接（包括子分组里的）：上级也不许删
        let e = s.delete_group(&child.id).unwrap_err().to_string();
        assert!(e.contains("还有 1 个连接"), "{e}");
        let e = s.delete_group(&parent.id).unwrap_err().to_string();
        assert!(e.contains("还有 1 个连接"), "{e}");
        // 把连接挪出来之后就能删；空的子分组上移到父分组，不会被删
        s.move_connection(&c.id, None).unwrap();
        s.delete_group(&child.id).unwrap();
        s.delete_group(&parent.id).unwrap();
        assert_eq!(s.get_connection(&c.id).unwrap().group_id, None);
    }

    #[test]
    fn snippets_save_list_delete() {
        let s = Store::open_in_memory().unwrap();
        let a = s.save_snippet(None, "  看负载 ", "uptime").unwrap();
        assert_eq!(a.name, "看负载");
        // 内容原样保存（多行、引号、制表符、行尾空白都不动）
        let multi = "cd /var/log\ntail -n 50 'app log'.txt\t \n";
        let b = s.save_snippet(None, "Tail", multi).unwrap();
        assert_eq!(s.list_snippets().unwrap().iter().map(|x| (x.name.as_str(), x.content.as_str())).collect::<Vec<_>>(), [("Tail", multi), ("看负载", "uptime")]);
        // 重名：新建和改名都拒绝；改自己（名字不变）可以
        assert!(matches!(s.save_snippet(None, "看负载", "w").unwrap_err(), AppError::Invalid(ref m) if m.contains("看负载")));
        assert!(s.save_snippet(Some(b.id), "看负载", "w").is_err());
        let a2 = s.save_snippet(Some(a.id), "看负载", "uptime; w").unwrap();
        assert_eq!((a2.id, a2.content.as_str()), (a.id, "uptime; w"));
        // 空的拒绝；改一个不存在的报错
        assert!(s.save_snippet(None, " ", "x").is_err());
        assert!(s.save_snippet(None, "x", " \n").is_err());
        assert!(matches!(s.save_snippet(Some(9999), "y", "z").unwrap_err(), AppError::NotFound(_)));
        s.delete_snippet(a.id).unwrap();
        assert_eq!(s.list_snippets().unwrap().len(), 1);
    }

    #[test]
    fn query_favorites_save_list_delete() {
        let s = Store::open_in_memory().unwrap();
        let a = s.create_connection(&input(ConnectionKind::Mysql, "a")).unwrap();
        let b = s.create_connection(&input(ConnectionKind::Mysql, "b")).unwrap();
        let f1 = s.save_query_favorite(&a.id, "  日报  ", "SELECT 1", false).unwrap();
        assert_eq!(f1.name, "日报", "名称去掉首尾空白");
        s.save_query_favorite(&a.id, "Alpha", "SELECT 'x;y'\n-- 注释", false).unwrap();
        s.save_query_favorite(&b.id, "日报", "SELECT 2", false).unwrap();
        // 同名：不覆盖时报错，内容不变；覆盖时更新内容、ID 不变
        let e = s.save_query_favorite(&a.id, "日报", "SELECT 9", false).unwrap_err();
        assert!(matches!(e, AppError::Invalid(ref m) if m.contains("日报")), "{e}");
        let f2 = s.save_query_favorite(&a.id, "日报", "SELECT 9", true).unwrap();
        assert_eq!((f2.id, f2.sql.as_str()), (f1.id, "SELECT 9"));
        // 按名称排序（不分大小写）；各连接互不可见
        let list = s.list_query_favorites(&a.id).unwrap();
        assert_eq!(list.iter().map(|f| (f.name.as_str(), f.sql.as_str())).collect::<Vec<_>>(), [("Alpha", "SELECT 'x;y'\n-- 注释"), ("日报", "SELECT 9")]);
        assert_eq!(s.list_query_favorites(&b.id).unwrap().len(), 1);
        // 空名称 / 空 SQL 拒绝
        assert!(s.save_query_favorite(&a.id, "  ", "SELECT 1", false).is_err());
        assert!(s.save_query_favorite(&a.id, "x", " \n", false).is_err());
        // 不能用别的连接的 ID 删
        s.delete_query_favorite(&b.id, f1.id).unwrap();
        assert_eq!(s.list_query_favorites(&a.id).unwrap().len(), 2);
        s.delete_query_favorite(&a.id, f1.id).unwrap();
        assert_eq!(s.list_query_favorites(&a.id).unwrap().len(), 1);
        // 连接删除时收藏一起删
        s.delete_connection(&a.id).unwrap();
        assert!(s.list_query_favorites(&a.id).unwrap().is_empty());
        assert_eq!(s.list_query_favorites(&b.id).unwrap().len(), 1);
    }

    #[test]
    fn move_group_rejects_cycle() {
        let s = Store::open_in_memory().unwrap();
        let a = s.create_group("A", None).unwrap();
        let b = s.create_group("B", Some(&a.id)).unwrap();
        assert!(matches!(s.move_group(&a.id, Some(&b.id)), Err(AppError::Invalid(_))));
        assert!(matches!(s.move_group(&a.id, Some(&a.id)), Err(AppError::Invalid(_))));
        s.move_group(&b.id, None).unwrap();
    }

    #[test]
    fn secrets_encrypted_and_cascade() {
        let s = Store::open_in_memory().unwrap();
        let v = Vault::unlock(&MemorySource::default()).unwrap();
        let c = s.create_connection(&input(ConnectionKind::Ssh, "x")).unwrap();
        s.set_secret(&v, &c.id, SecretField::Password, "hunter2").unwrap();

        // 库里没有明文
        let ct: Vec<u8> = s.db.query_row("SELECT ciphertext FROM secrets", [], |r| r.get(0)).unwrap();
        assert!(!ct.windows(7).any(|w| w == b"hunter2"));

        assert_eq!(
            s.get_secret(&v, &c.id, SecretField::Password).unwrap().as_deref().map(|s| s.as_str()),
            Some("hunter2")
        );
        assert_eq!(s.get_connection(&c.id).unwrap().saved_secrets, vec![SecretField::Password]);

        s.clear_secret(&c.id, SecretField::Password).unwrap();
        assert!(s.get_secret(&v, &c.id, SecretField::Password).unwrap().is_none());

        s.set_secret(&v, &c.id, SecretField::PrivateKey, "-----BEGIN-----").unwrap();
        s.delete_connection(&c.id).unwrap();
        assert!(!s.has_any_secret().unwrap());
    }

    #[test]
    fn deleting_a_connection_can_be_undone() {
        let mut s = Store::open_in_memory().unwrap();
        let v = Vault::unlock(&MemorySource::default()).unwrap();
        let g = s.create_group("生产", None).unwrap();
        let mut i = input(ConnectionKind::Ssh, "jump");
        i.group_id = Some(g.id.clone());
        let jump = s.create_connection(&i).unwrap();
        s.set_secret(&v, &jump.id, SecretField::Password, "hunter2").unwrap();
        s.save_query_favorite(&jump.id, "看版本", "SELECT version()", false).unwrap();
        let mut dep_in = input(ConnectionKind::Mysql, "via-jump");
        dep_in.tunnel_id = Some(jump.id.clone());
        let dep = s.create_connection(&dep_in).unwrap();

        let snap = s.snapshot_connection(&jump.id).unwrap();
        s.delete_connection(&jump.id).unwrap();
        assert!(s.get_connection(&jump.id).is_err());
        assert_eq!(s.get_connection(&dep.id).unwrap().tunnel_id, None);
        assert!(s.list_query_favorites(&jump.id).unwrap().is_empty());

        // 恢复：原 ID、分组、排序和时间、密码（密文原样，解出来还是原来的）、收藏、经它连出去的连接
        s.restore_connection(&snap).unwrap();
        let back = s.get_connection(&jump.id).unwrap();
        assert_eq!(back.group_id, Some(g.id.clone()));
        assert_eq!(back.sort, jump.sort);
        assert_eq!(back.created_at, jump.created_at);
        assert_eq!(s.get_secret(&v, &jump.id, SecretField::Password).unwrap().as_deref().map(|s| s.as_str()), Some("hunter2"));
        let favs = s.list_query_favorites(&jump.id).unwrap();
        assert_eq!(favs.len(), 1);
        assert_eq!((favs[0].name.as_str(), favs[0].sql.as_str()), ("看版本", "SELECT version()"));
        assert_eq!(s.get_connection(&dep.id).unwrap().tunnel_id, Some(jump.id.clone()));
        // 已经在了就不再插第二次（不覆盖现在的）
        assert!(matches!(s.restore_connection(&snap), Err(AppError::Invalid(_))));

        // 依赖的那台（跳板机）不在了：恢复出来只是不设隧道，不报错
        let dep_snap = s.snapshot_connection(&dep.id).unwrap();
        let jump_snap = s.snapshot_connection(&jump.id).unwrap();
        s.delete_connection(&dep.id).unwrap();
        s.delete_connection(&jump.id).unwrap();
        s.restore_connection(&dep_snap).unwrap();
        assert_eq!(s.get_connection(&dep.id).unwrap().tunnel_id, None);

        // 分组后来被删了：恢复出来放到最外层
        s.restore_connection(&jump_snap).unwrap();
        assert_eq!(s.get_connection(&jump.id).unwrap().group_id, Some(g.id.clone()));
        s.move_connection(&jump.id, None).unwrap();
        let jump_snap2 = s.snapshot_connection(&jump.id).unwrap();
        s.move_connection(&jump.id, Some(&g.id)).unwrap();
        let jump_snap3 = s.snapshot_connection(&jump.id).unwrap();
        s.delete_connection(&jump.id).unwrap();
        s.delete_group(&g.id).unwrap();
        s.restore_connection(&jump_snap3).unwrap();
        assert_eq!(s.get_connection(&jump.id).unwrap().group_id, None);
        let _ = jump_snap2;
    }

    #[test]
    fn file_db_persists_and_migrates_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qimen.db");
        {
            let s = Store::open(&path).unwrap();
            s.create_connection(&input(ConnectionKind::Redis, "r")).unwrap();
        }
        let s = Store::open(&path).unwrap();
        assert_eq!(s.list_tree().unwrap().connections.len(), 1);
        let v: i64 = s.db.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(v, migrations::LATEST);
        let mode: String = s.db.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
    }
}
