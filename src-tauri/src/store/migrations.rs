//! 本地配置库的版本化迁移。只追加，不修改已发布的迁移。

use std::path::Path;

use rusqlite::Connection;

use crate::error::AppResult;

const MIGRATIONS: &[&str] = &[
    // v1：分组、连接、加密凭据
    r#"
    CREATE TABLE groups (
        id         TEXT PRIMARY KEY,
        parent_id  TEXT REFERENCES groups(id) ON DELETE SET NULL,
        name       TEXT NOT NULL,
        sort       INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE connections (
        id           TEXT PRIMARY KEY,
        group_id     TEXT REFERENCES groups(id) ON DELETE SET NULL,
        kind         TEXT NOT NULL,
        name         TEXT NOT NULL,
        host         TEXT NOT NULL DEFAULT '',
        port         INTEGER,
        username     TEXT NOT NULL DEFAULT '',
        env          TEXT NOT NULL DEFAULT 'local',
        driver_mode  TEXT NOT NULL DEFAULT 'native',
        tunnel_id    TEXT REFERENCES connections(id) ON DELETE SET NULL,
        options_json TEXT NOT NULL DEFAULT '{}',
        sort         INTEGER NOT NULL DEFAULT 0,
        created_at   INTEGER NOT NULL,
        updated_at   INTEGER NOT NULL
    );
    CREATE INDEX idx_connections_group ON connections(group_id);
    CREATE TABLE secrets (
        conn_id    TEXT NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
        field      TEXT NOT NULL,
        nonce      BLOB NOT NULL,
        ciphertext BLOB NOT NULL,
        PRIMARY KEY (conn_id, field)
    );
    "#,
    // v2：数据库查询历史
    r#"
    CREATE TABLE query_history (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        conn_id    TEXT NOT NULL,
        sql        TEXT NOT NULL,
        ok         INTEGER NOT NULL,
        elapsed_ms INTEGER NOT NULL,
        rows       INTEGER,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX idx_query_history_conn ON query_history(conn_id, id DESC);
    "#,
    // v3：收藏的查询（按连接；连接删除时一起删）
    r#"
    CREATE TABLE query_favorites (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        conn_id    TEXT NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        sql        TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        UNIQUE (conn_id, name)
    );
    "#,
    // v4：命令片段（终端撰写栏里取用；全局的，不属于某个连接）
    r#"
    CREATE TABLE snippets (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        name       TEXT NOT NULL UNIQUE,
        content    TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    "#,
    // v5：部署（部署编排）。一个部署 = 选的包 + 参数 + 节点清单；密码类参数加密后单独存
    r#"
    CREATE TABLE deployments (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL UNIQUE,
        pack_id     TEXT NOT NULL,
        params_json TEXT NOT NULL DEFAULT '{}',
        nodes_json  TEXT NOT NULL DEFAULT '[]',
        prod        INTEGER NOT NULL DEFAULT 0,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL
    );
    CREATE TABLE deployment_secrets (
        deploy_id  TEXT NOT NULL REFERENCES deployments(id) ON DELETE CASCADE,
        key        TEXT NOT NULL,
        nonce      BLOB NOT NULL,
        ciphertext BLOB NOT NULL,
        PRIMARY KEY (deploy_id, key)
    );
    "#,
    // v6：部署方式（single 单节点 / local 单机集群 / cluster 多机集群）。已有的部署都是多机集群
    r#"
    ALTER TABLE deployments ADD COLUMN layout TEXT NOT NULL DEFAULT 'cluster';
    "#,
];

pub const LATEST: i64 = MIGRATIONS.len() as i64;

fn current_version(db: &Connection) -> AppResult<i64> {
    Ok(db.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

/// 执行未应用的迁移。已有数据的库在迁移前先用 `VACUUM INTO` 做一致性备份。
pub fn run(db: &mut Connection, db_path: Option<&Path>) -> AppResult<()> {
    let version = current_version(db)?;
    if version >= LATEST {
        return Ok(());
    }
    if let Some(path) = db_path.filter(|_| version > 0) {
        let backup = path.with_extension(format!("db.bak-v{version}"));
        let _ = std::fs::remove_file(&backup);
        db.execute("VACUUM INTO ?1", [backup.to_string_lossy()])?;
        tracing::info!(?backup, "迁移前已备份配置库");
    }
    let tx = db.transaction()?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tracing::info!(to = i + 1, "配置库迁移完成");
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 老版本（v2）的库升级到最新：原有数据原样保留，新表可用
    #[test]
    fn upgrades_a_v2_database_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qimen.db");
        let mut db = Connection::open(&path).unwrap();
        // 只建到 v2，模拟老版本留下的库
        for (i, sql) in MIGRATIONS.iter().enumerate().take(2) {
            db.execute_batch(sql).unwrap();
            db.pragma_update(None, "user_version", (i + 1) as i64).unwrap();
        }
        db.execute("INSERT INTO connections (id, kind, name, created_at, updated_at) VALUES ('c1', 'mysql', '老连接', 1, 1)", []).unwrap();
        db.execute("INSERT INTO query_history (conn_id, sql, ok, elapsed_ms, created_at) VALUES ('c1', 'SELECT 1', 1, 3, 1)", []).unwrap();
        assert_eq!(current_version(&db).unwrap(), 2);

        run(&mut db, Some(&path)).unwrap();
        assert_eq!(current_version(&db).unwrap(), LATEST);
        let name: String = db.query_row("SELECT name FROM connections WHERE id = 'c1'", [], |r| r.get(0)).unwrap();
        let history: i64 = db.query_row("SELECT COUNT(*) FROM query_history", [], |r| r.get(0)).unwrap();
        assert_eq!((name.as_str(), history), ("老连接", 1));
        db.execute("INSERT INTO query_favorites (conn_id, name, sql, created_at, updated_at) VALUES ('c1', 'f', 'SELECT 1', 1, 1)", []).unwrap();
        db.execute("INSERT INTO snippets (name, content, created_at, updated_at) VALUES ('s', 'uptime', 1, 1)", []).unwrap();
        db.execute("INSERT INTO deployments (id, name, pack_id, created_at, updated_at) VALUES ('d1', '集群', 'clickhouse', 1, 1)", []).unwrap();
        // 升级前留了一份备份
        assert!(dir.path().join("qimen.db.bak-v2").exists());
        // 再跑一次什么都不做
        run(&mut db, Some(&path)).unwrap();
        assert_eq!(current_version(&db).unwrap(), LATEST);
    }
}
