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
    // v7：部署按项目分组。同一个项目里的名字要唯一，不同项目可以同名。
    // 原来的表上 name 是全局唯一的，SQLite 改不了约束，只能重建；secrets 用外键指着它，
    // 事务里 PRAGMA foreign_keys 改不了，所以用 defer_foreign_keys 把检查推迟到提交时（那时新表已经在了）
    r#"
    PRAGMA defer_foreign_keys = ON;
    CREATE TABLE deployments_v7 (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL,
        project     TEXT NOT NULL DEFAULT '默认',
        pack_id     TEXT NOT NULL,
        params_json TEXT NOT NULL DEFAULT '{}',
        nodes_json  TEXT NOT NULL DEFAULT '[]',
        prod        INTEGER NOT NULL DEFAULT 0,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL,
        layout      TEXT NOT NULL DEFAULT 'cluster',
        UNIQUE (project, name)
    );
    INSERT INTO deployments_v7 (id, name, project, pack_id, params_json, nodes_json, prod, created_at, updated_at, layout)
        SELECT id, name, '默认', pack_id, params_json, nodes_json, prod, created_at, updated_at, layout FROM deployments;
    -- 外键是 ON DELETE CASCADE：DROP 会把保存的密码一起级联删掉，先拷一份
    CREATE TABLE deployment_secrets_v7 AS SELECT deploy_id, key, nonce, ciphertext FROM deployment_secrets;
    DROP TABLE deployments;
    ALTER TABLE deployments_v7 RENAME TO deployments;
    INSERT INTO deployment_secrets (deploy_id, key, nonce, ciphertext) SELECT deploy_id, key, nonce, ciphertext FROM deployment_secrets_v7;
    DROP TABLE deployment_secrets_v7;
    "#,
    // v8：部署的项目变成真表（和连接的分组一样）：新建、改名、删除、排序。
    // 已有的部署里出现过的项目搬进来，「默认」排第一个
    r#"
    CREATE TABLE deploy_projects (
        id   TEXT PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        sort INTEGER NOT NULL DEFAULT 0
    );
    INSERT INTO deploy_projects (id, name, sort)
        SELECT 'p-' || lower(hex(randomblob(8))), project,
               row_number() OVER (ORDER BY CASE WHEN project = '默认' THEN 0 ELSE 1 END, project) - 1
        FROM (SELECT DISTINCT project FROM deployments);
    "#,
    // v9：项目可以嵌套（子项目），和连接的分组一样
    r#"
    ALTER TABLE deploy_projects ADD COLUMN parent_id TEXT REFERENCES deploy_projects(id) ON DELETE SET NULL;
    "#,
    // v10：部署服务器绑定项目（在部署页面里按项目配置；不是 NULL 的连接只属于那个项目的部署，不出现在连接树里）
    r#"
    ALTER TABLE connections ADD COLUMN deploy_project TEXT;
    "#,
    // v11：部署在自己项目里的先后（左侧列表可以拖动换位置）。已有的部署都是 0，相互之间按名字排（和原来一样）
    r#"
    ALTER TABLE deployments ADD COLUMN sort INTEGER NOT NULL DEFAULT 0;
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

    /// v7 → v8：项目变成一张表，从已有部署里的项目名搬过来（「默认」排第一个）
    #[test]
    fn upgrades_to_deploy_projects_table() {
        let mut db = Connection::open_in_memory().unwrap();
        for (i, sql) in MIGRATIONS.iter().enumerate().take(7) {
            db.execute_batch(sql).unwrap();
            db.pragma_update(None, "user_version", (i + 1) as i64).unwrap();
        }
        db.execute("INSERT INTO deployments (id, name, project, pack_id, created_at, updated_at, layout) VALUES ('d1', 'a', '运维', 'clickhouse', 1, 1, 'single')", []).unwrap();
        db.execute("INSERT INTO deployments (id, name, project, pack_id, created_at, updated_at, layout) VALUES ('d2', 'b', '默认', 'clickhouse', 1, 1, 'single')", []).unwrap();
        db.execute("INSERT INTO deployments (id, name, project, pack_id, created_at, updated_at, layout) VALUES ('d3', 'c', '运维', 'clickhouse', 1, 1, 'single')", []).unwrap();
        run(&mut db, None).unwrap();
        let mut stmt = db.prepare("SELECT name FROM deploy_projects ORDER BY sort").unwrap();
        let names: Vec<String> = stmt.query_map([], |r| r.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(names, ["默认", "运维"]);
    }

    /// v6 → v7：部署加「项目」（老部署归到「默认」），密码表的外键跟着活下来，不同项目可以同名
    #[test]
    fn upgrades_deployments_to_projects_without_losing_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("qimen.db");
        let mut db = Connection::open(&path).unwrap();
        for (i, sql) in MIGRATIONS.iter().enumerate().take(6) {
            db.execute_batch(sql).unwrap();
            db.pragma_update(None, "user_version", (i + 1) as i64).unwrap();
        }
        db.pragma_update(None, "foreign_keys", true).unwrap();
        db.execute("INSERT INTO deployments (id, name, pack_id, created_at, updated_at, layout) VALUES ('d1', '集群', 'clickhouse', 1, 1, 'single')", []).unwrap();
        db.execute("INSERT INTO deployment_secrets (deploy_id, key, nonce, ciphertext) VALUES ('d1', 'P', x'00', x'11')", []).unwrap();

        run(&mut db, Some(&path)).unwrap();
        assert_eq!(current_version(&db).unwrap(), LATEST);
        let (name, project, layout): (String, String, String) = db.query_row("SELECT name, project, layout FROM deployments WHERE id = 'd1'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((name.as_str(), project.as_str(), layout.as_str()), ("集群", "默认", "single"));
        // 密码没丢，外键还指得对
        let secret: i64 = db.query_row("SELECT COUNT(*) FROM deployment_secrets WHERE deploy_id = 'd1'", [], |r| r.get(0)).unwrap();
        assert_eq!(secret, 1);
        // 同一个项目里不能同名，换一个项目可以
        db.execute("INSERT INTO deployments (id, name, project, pack_id, created_at, updated_at, layout) VALUES ('d2', '集群', '项目二', 'clickhouse', 1, 1, 'single')", []).unwrap();
        assert!(db.execute("INSERT INTO deployments (id, name, project, pack_id, created_at, updated_at, layout) VALUES ('d3', '集群', '默认', 'clickhouse', 1, 1, 'single')", []).is_err());
        // 删掉父记录，密码跟着级联删（外键还是活的）
        db.execute("DELETE FROM deployments WHERE id = 'd1'", []).unwrap();
        let left: i64 = db.query_row("SELECT COUNT(*) FROM deployment_secrets WHERE deploy_id = 'd1'", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}
