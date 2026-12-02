//! 数据库集成测试：起本机 mysqld / clickhouse server（随机端口、临时目录），测试结束销毁。
//!
//! 运行：`cargo test --lib db::itest -- --ignored --test-threads=1`
//! 依赖：`brew install mysql clickhouse`（mysqld、clickhouse 在 PATH 里）。

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::{DbManager, DbSpec, Filter, Session, Sort, open_driver};
use crate::error::AppError;
use crate::model::ConnectionKind;
use crate::ssh::itest::free_port;

fn which(bin: &str) -> Option<String> {
    for dir in ["/opt/homebrew/bin", "/opt/homebrew/opt/mysql/bin", "/usr/local/bin", "/usr/local/mysql/bin"] {
        let p = format!("{dir}/{bin}");
        if std::path::Path::new(&p).exists() {
            return Some(p);
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths).map(|d| d.join(bin)).find(|p| p.exists()).map(|p| p.to_string_lossy().into_owned())
    })
}

struct Server {
    child: Child,
    port: u16,
    _dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_tcp(port: u16, secs: u64) -> bool {
    for _ in 0..(secs * 10) {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

/// 初始化一个空的 MySQL 数据目录并启动（root 无密码）
fn mysqld() -> Server {
    let bin = which("mysqld").expect("需要 mysqld（brew install mysql）");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let st = Command::new(&bin)
        .args(["--no-defaults", "--initialize-insecure"])
        .arg(format!("--datadir={}", data.display()))
        .arg(format!("--log-error={}", dir.path().join("init.log").display()))
        .status()
        .unwrap();
    assert!(st.success(), "mysqld --initialize 失败");
    let port = free_port();
    let child = Command::new(&bin)
        // 不能加 --skip-name-resolve：initialize 只建了 root@localhost，TCP 连进来要靠反解成 localhost 才匹配
        .args(["--no-defaults", "--bind-address=127.0.0.1", "--mysqlx=OFF"])
        .arg(format!("--datadir={}", data.display()))
        .arg(format!("--port={port}"))
        .arg(format!("--socket={}", dir.path().join("mysql.sock").display()))
        .arg(format!("--log-error={}", dir.path().join("err.log").display()))
        .arg(format!("--pid-file={}", dir.path().join("pid").display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let s = Server { child, port, _dir: dir };
    assert!(wait_tcp(port, 30), "mysqld 未能在端口 {port} 启动");
    // 端口通了之后 mysqld 还要一点时间才接受连接
    std::thread::sleep(Duration::from_millis(500));
    s
}

fn clickhouse() -> Server {
    let bin = which("clickhouse").expect("需要 clickhouse（brew install clickhouse）");
    let dir = tempfile::tempdir().unwrap();
    let http = free_port();
    let tcp = free_port();
    let root = dir.path().display().to_string();
    std::fs::write(
        dir.path().join("config.xml"),
        format!(
            r#"<clickhouse>
  <logger><level>warning</level><console>0</console><log>{root}/ch.log</log><errorlog>{root}/ch.err</errorlog></logger>
  <http_port>{http}</http_port><tcp_port>{tcp}</tcp_port><listen_host>127.0.0.1</listen_host>
  <path>{root}/data/</path><tmp_path>{root}/tmp/</tmp_path>
  <user_files_path>{root}/user_files/</user_files_path><format_schema_path>{root}/format_schemas/</format_schema_path>
  <mark_cache_size>268435456</mark_cache_size>
  <user_directories><users_xml><path>users.xml</path></users_xml></user_directories>
</clickhouse>"#
        ),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("users.xml"),
        r#"<clickhouse>
  <profiles><default/></profiles>
  <users>
    <default><password></password><networks><ip>::1</ip><ip>127.0.0.1</ip></networks><profile>default</profile><quota>default</quota><access_management>1</access_management></default>
    <locked><password>pw-123</password><networks><ip>::1</ip><ip>127.0.0.1</ip></networks><profile>default</profile><quota>default</quota></locked>
  </users>
  <quotas><default/></quotas>
</clickhouse>"#,
    )
    .unwrap();
    let child = Command::new(&bin)
        .args(["server"])
        .arg(format!("--config-file={}", dir.path().join("config.xml").display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let s = Server { child, port: http, _dir: dir };
    assert!(wait_tcp(http, 60), "clickhouse 未能在端口 {http} 启动");
    s
}

fn spec(kind: ConnectionKind, port: u16, user: &str, password: Option<&str>, database: Option<&str>) -> DbSpec {
    DbSpec {
        kind,
        host: "127.0.0.1".into(),
        port,
        username: user.into(),
        password: password.map(|p| zeroize::Zeroizing::new(p.to_string())),
        database: database.map(str::to_string),
        tls: "prefer".into(),
    }
}

async fn session(spec: &DbSpec, protected: bool, read_only: bool) -> (DbManager, String) {
    let driver = open_driver(spec, "127.0.0.1", spec.port).await.unwrap();
    let mgr = DbManager::new();
    mgr.put("c", Arc::new(Session::new(driver, None, protected, read_only, spec.database.clone()))).unwrap();
    (mgr, "c".to_string())
}

fn cell_str(v: &serde_json::Value) -> String {
    v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())
}

#[tokio::test]
#[ignore]
async fn mysql_end_to_end() {
    let srv = mysqld();
    let (m, id) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), false, false).await;
    let info = m.server_info(&id).await.unwrap();
    assert!(info.product == "MySQL" || info.product == "MariaDB", "{info:?}");
    assert!(!info.version.is_empty());

    // 建库建表：覆盖常见类型
    let setup = r#"
        CREATE DATABASE qimen_t;
        USE qimen_t;
        CREATE TABLE items (
            id INT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY,
            name VARCHAR(64) NOT NULL COMMENT '名称',
            price DECIMAL(10,2) NULL,
            big BIGINT UNSIGNED NULL,
            ratio DOUBLE NULL,
            flags BIT(8) NULL,
            raw VARBINARY(16) NULL,
            note TEXT NULL,
            doc JSON NULL,
            born DATE NULL,
            seen DATETIME(3) NULL,
            tag ENUM('a','b') NULL,
            KEY idx_name (name),
            UNIQUE KEY uq_big (big)
        ) ENGINE=InnoDB COMMENT='测试表';
        INSERT INTO items (name, price, big, ratio, flags, raw, note, doc, born, seen, tag) VALUES
          ('苹果', 3.50, 18446744073709551615, 0.25, b'00000101', X'DEADBEEF', 'hello', '{"k": [1,2]}', '2024-02-29', '2024-02-29 12:34:56.789', 'a'),
          ('pear', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
          ('banana', 1.00, 2, 1.5, b'00000001', 'abc', '中文', '[]', '2000-01-01', '2000-01-01 00:00:00', 'b');
        CREATE VIEW cheap AS SELECT id, name FROM items WHERE price < 2;
    "#;
    let sets = m.query(id.clone(), setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    assert_eq!(sets.len(), 5);
    assert_eq!(sets[3].affected, Some(3));
    // USE 之后当前库记住了
    assert_eq!(m.server_info(&id).await.unwrap().current_schema.as_deref(), Some("qimen_t"));

    // 元数据
    let schemas = m.schemas(id.clone()).await.unwrap();
    assert!(schemas.iter().any(|s| s.name == "qimen_t" && !s.is_system));
    assert!(schemas.iter().any(|s| s.name == "mysql" && s.is_system));
    let tables = m.tables(id.clone(), "qimen_t".into()).await.unwrap();
    let items = tables.iter().find(|t| t.name == "items").unwrap();
    assert_eq!((items.kind.as_str(), items.engine.as_deref(), items.comment.as_deref()), ("table", Some("InnoDB"), Some("测试表")));
    assert_eq!(tables.iter().find(|t| t.name == "cheap").unwrap().kind, "view");
    let cols = m.columns(id.clone(), "qimen_t".into(), "items".into()).await.unwrap();
    assert_eq!(cols.len(), 12);
    assert_eq!((cols[0].name.as_str(), cols[0].type_name.as_str(), cols[0].nullable, cols[0].key.as_deref(), cols[0].extra.as_deref()), ("id", "int unsigned", false, Some("PRI"), Some("auto_increment")));
    assert_eq!((cols[1].type_name.as_str(), cols[1].comment.as_deref()), ("varchar(64)", Some("名称")));
    let idx = m.indexes(id.clone(), "qimen_t".into(), "items".into()).await.unwrap();
    assert!(idx.iter().any(|i| i.name == "PRIMARY" && i.unique && i.columns == ["id"]));
    assert!(idx.iter().any(|i| i.name == "uq_big" && i.unique));
    assert!(idx.iter().any(|i| i.name == "idx_name" && !i.unique && i.kind == "BTREE"));
    let ddl = m.ddl(id.clone(), "qimen_t".into(), "items".into()).await.unwrap();
    assert!(ddl.starts_with("CREATE TABLE `items`"), "{ddl}");

    // 类型转换
    let sets = m.query(id.clone(), "SELECT * FROM items ORDER BY id".into(), None, false).await.unwrap();
    let r = &sets[0];
    assert_eq!(r.columns.iter().map(|c| c.type_name.as_str()).collect::<Vec<_>>(), ["int unsigned", "varchar", "decimal", "bigint unsigned", "double", "bit", "varbinary", "text", "json", "date", "datetime", "enum"]);
    assert!(r.columns[0].numeric && r.columns[2].numeric && !r.columns[1].numeric);
    let row = &r.rows[0];
    assert_eq!(row[0], json!(1));
    assert_eq!(row[1], json!("苹果"));
    assert_eq!(row[2], json!("3.50"), "DECIMAL 保持字符串");
    assert_eq!(row[3], json!(18446744073709551615u64));
    assert_eq!(row[4], json!(0.25));
    assert_eq!(row[5], json!({ "$hex": "05" }));
    assert_eq!(row[6], json!({ "$hex": "deadbeef" }));
    assert_eq!(row[7], json!("hello"));
    assert!(cell_str(&row[8]).contains("\"k\""));
    assert_eq!(row[9], json!("2024-02-29"));
    assert_eq!(row[10], json!("2024-02-29 12:34:56.789"));
    assert_eq!(row[11], json!("a"));
    let row2 = &r.rows[1];
    assert!(row2[2].is_null() && row2[5].is_null() && row2[9].is_null());
    assert_eq!(r.rows[2][6], json!("abc"), "VARBINARY 里的合法 UTF-8 直接显示");
    assert_eq!(r.rows[2][7], json!("中文"));

    // 表数据分页 / 排序 / 筛选 / 计数
    let page = m
        .table_rows(id.clone(), "qimen_t".into(), "items".into(), Some(Sort { column: "name".into(), desc: true }), vec![], 2, 0, true)
        .await
        .unwrap();
    assert_eq!(page.total, Some(3));
    assert_eq!(page.set.rows.len(), 2);
    assert!(page.set.truncated);
    assert_eq!(page.set.rows[0][1], json!("苹果"));
    assert!(page.sql.contains("ORDER BY `name` DESC LIMIT 3 OFFSET 0"), "{}", page.sql);
    let page2 = m.table_rows(id.clone(), "qimen_t".into(), "items".into(), Some(Sort { column: "name".into(), desc: true }), vec![], 2, 2, false).await.unwrap();
    assert_eq!((page2.set.rows.len(), page2.total, page2.set.truncated), (1, None, false));
    let filtered = m
        .table_rows(
            id.clone(),
            "qimen_t".into(),
            "items".into(),
            None,
            vec![
                Filter { column: "price".into(), op: ">=".into(), value: Some("1".into()) },
                Filter { column: "name".into(), op: "like".into(), value: Some("%an%".into()) },
            ],
            100,
            0,
            true,
        )
        .await
        .unwrap();
    assert_eq!((filtered.set.rows.len(), filtered.total), (1, Some(1)));
    assert_eq!(filtered.set.rows[0][1], json!("banana"));
    let nulls = m.table_rows(id.clone(), "qimen_t".into(), "items".into(), None, vec![Filter { column: "price".into(), op: "isNull".into(), value: None }], 100, 0, true).await.unwrap();
    assert_eq!(nulls.total, Some(1));

    // 多语句，中途出错：前面的结果保留，错误带在最后一个
    let sets = m.query(id.clone(), "SELECT 1 AS a; SELECT * FROM nope; SELECT 3".into(), None, false).await.unwrap();
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0].rows[0][0], json!(1));
    assert!(sets[1].error.as_deref().unwrap().contains("1146"), "{:?}", sets[1].error);
    // limit 截断
    let sets = m.query(id.clone(), "SELECT * FROM items".into(), Some(2), false).await.unwrap();
    assert!(sets[0].truncated && sets[0].rows.len() == 2);
    // 非查询返回 affected
    let sets = m.query(id.clone(), "UPDATE items SET note = 'x' WHERE id IN (1,2)".into(), None, false).await.unwrap();
    assert_eq!(sets[0].affected, Some(2));

    // 取消：另开连接 KILL QUERY
    let m = Arc::new(m);
    let (m2, id2) = (m.clone(), id.clone());
    let h = tokio::spawn(async move { m2.query(id2, "SELECT SLEEP(20)".into(), None, false).await });
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert!(m.cancel(id.clone()).await.unwrap());
    let sets = tokio::time::timeout(Duration::from_secs(5), h).await.expect("取消后应很快返回").unwrap().unwrap();
    // MySQL 对被 KILL 的 SLEEP 要么报 1317，要么返回 1（被中断）
    let interrupted = sets[0].error.as_deref().is_some_and(|e| e.contains("已取消") || e.contains("1317")) || sets[0].rows.first().is_some_and(|r| r[0] == json!(1));
    assert!(interrupted, "{sets:?}");
    // 取消后连接仍可用
    assert_eq!(m.query(id.clone(), "SELECT 42".into(), None, false).await.unwrap()[0].rows[0][0], json!(42));

    // 认证失败 / 库不存在
    let e = open_driver(&spec(ConnectionKind::Mysql, srv.port, "root", Some("wrong"), None), "127.0.0.1", srv.port).await.err().unwrap();
    assert!(matches!(e, AppError::AuthFailed(_)), "{e}");
    let e = open_driver(&spec(ConnectionKind::Mysql, srv.port, "root", None, Some("nope_db")), "127.0.0.1", srv.port).await.err().unwrap();
    assert!(matches!(e, AppError::Sql(ref s) if s.contains("数据库不存在")), "{e}");
    // 连接被拒绝
    let e = open_driver(&spec(ConnectionKind::Mysql, free_port(), "root", None, None), "127.0.0.1", 1).await.err().unwrap();
    assert!(e.to_string().contains("拒绝") || e.to_string().contains("网络"), "{e}");
}

#[tokio::test]
#[ignore]
async fn mysql_guards_readonly_and_production() {
    let srv = mysqld();
    let (ro, id) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), false, true).await;
    assert!(ro.query(id.clone(), "SELECT 1".into(), None, false).await.is_ok());
    let e = ro.query(id.clone(), "CREATE DATABASE x".into(), None, false).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(ref m) if m.contains("只读")), "{e}");

    let (p, id) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), true, false).await;
    p.query(id.clone(), "CREATE DATABASE g; USE g; CREATE TABLE t (a INT); INSERT INTO t VALUES (1),(2)".into(), None, false).await.unwrap();
    for sql in ["DROP TABLE t", "TRUNCATE t", "DELETE FROM t", "UPDATE t SET a = 0", "ALTER TABLE t DROP COLUMN a"] {
        let e = p.query(id.clone(), sql.into(), None, false).await.unwrap_err();
        assert!(matches!(e, AppError::NeedsConfirm(_)), "{sql} → {e}");
    }
    // 带 WHERE 的不拦；确认后放行
    assert_eq!(p.query(id.clone(), "DELETE FROM t WHERE a = 1".into(), None, false).await.unwrap()[0].affected, Some(1));
    assert_eq!(p.query(id.clone(), "DELETE FROM t".into(), None, true).await.unwrap()[0].affected, Some(1));
    // 混合批次里只要有一条危险就整体拦，不会执行一半
    let e = p.query(id.clone(), "INSERT INTO t VALUES (9); DROP TABLE t".into(), None, false).await.unwrap_err();
    assert!(matches!(e, AppError::NeedsConfirm(_)));
    assert_eq!(p.query(id.clone(), "SELECT COUNT(*) FROM t".into(), None, false).await.unwrap()[0].rows[0][0], json!(0), "INSERT 不应被执行");
}

#[tokio::test]
#[ignore]
async fn clickhouse_end_to_end() {
    let srv = clickhouse();
    let (m, id) = session(&spec(ConnectionKind::ClickHouse, srv.port, "default", None, None), false, false).await;
    let info = m.server_info(&id).await.unwrap();
    assert_eq!(info.product, "ClickHouse");
    assert!(!info.version.is_empty());

    let setup = r#"
        CREATE DATABASE qimen_t;
        CREATE TABLE qimen_t.events (
            id UInt64,
            small UInt8,
            name String,
            price Decimal(18, 2),
            ratio Float64,
            tags Array(String),
            note Nullable(String),
            ts DateTime,
            d Date
        ) ENGINE = MergeTree ORDER BY id COMMENT '事件表';
        INSERT INTO qimen_t.events VALUES
          (18446744073709551615, 7, '苹果', 3.50, 0.25, ['a','b'], NULL, '2024-02-29 12:34:56', '2024-02-29'),
          (2, 1, 'pear', 1.00, 1.5, [], 'hi', '2000-01-01 00:00:00', '2000-01-01');
        CREATE VIEW qimen_t.v AS SELECT id, name FROM qimen_t.events;
    "#;
    let sets = m.query(id.clone(), setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    assert_eq!(sets[2].affected, Some(2), "written_rows");

    let schemas = m.schemas(id.clone()).await.unwrap();
    assert!(schemas.iter().any(|s| s.name == "qimen_t" && !s.is_system));
    assert!(schemas.iter().any(|s| s.name == "system" && s.is_system));
    let tables = m.tables(id.clone(), "qimen_t".into()).await.unwrap();
    let ev = tables.iter().find(|t| t.name == "events").unwrap();
    assert_eq!((ev.kind.as_str(), ev.engine.as_deref(), ev.rows, ev.comment.as_deref()), ("table", Some("MergeTree"), Some(2), Some("事件表")));
    assert_eq!(tables.iter().find(|t| t.name == "v").unwrap().kind, "view");
    let cols = m.columns(id.clone(), "qimen_t".into(), "events".into()).await.unwrap();
    assert_eq!(cols.len(), 9);
    assert_eq!((cols[0].name.as_str(), cols[0].type_name.as_str(), cols[0].key.as_deref()), ("id", "UInt64", Some("PK")));
    assert!(cols[6].nullable && cols[6].type_name == "Nullable(String)");
    let idx = m.indexes(id.clone(), "qimen_t".into(), "events".into()).await.unwrap();
    assert!(idx.iter().any(|i| i.kind == "primary" && i.columns == ["id"]));
    assert!(m.ddl(id.clone(), "qimen_t".into(), "events".into()).await.unwrap().contains("MergeTree"));

    // 类型
    let sets = m.query(id.clone(), "SELECT * FROM qimen_t.events ORDER BY small DESC".into(), None, false).await.unwrap();
    let r = &sets[0];
    assert_eq!(r.columns[0].type_name, "UInt64");
    assert!(r.columns[0].numeric && r.columns[3].numeric && !r.columns[2].numeric);
    let row = &r.rows[0];
    assert_eq!(row[0], json!("18446744073709551615"), "64 位整数按字符串返回，避免精度丢失");
    assert_eq!(row[1], json!(7));
    assert_eq!(row[2], json!("苹果"));
    assert_eq!(cell_str(&row[3]), "3.5");
    assert_eq!(row[4], json!(0.25));
    assert_eq!(row[5], json!(["a", "b"]));
    assert!(row[6].is_null());
    assert_eq!(row[7], json!("2024-02-29 12:34:56"));
    assert_eq!(row[8], json!("2024-02-29"));

    // 分页 / 筛选 / 计数（数字列的筛选值不加引号）
    let page = m
        .table_rows(id.clone(), "qimen_t".into(), "events".into(), Some(Sort { column: "name".into(), desc: false }), vec![Filter { column: "small".into(), op: ">".into(), value: Some("1".into()) }], 10, 0, true)
        .await
        .unwrap();
    assert_eq!((page.set.rows.len(), page.total), (1, Some(1)));
    assert_eq!(page.set.rows[0][2], json!("苹果"));
    assert!(page.sql.contains("`small` > 1"), "{}", page.sql);

    // 错误 / 截断 / 多语句
    let sets = m.query(id.clone(), "SELECT 1 AS a; SELECT * FROM qimen_t.nope".into(), None, false).await.unwrap();
    assert_eq!(sets.len(), 2);
    assert!(sets[1].error.as_deref().unwrap().contains("UNKNOWN_TABLE") || sets[1].error.as_deref().unwrap().contains("not exist") || sets[1].error.as_deref().unwrap().contains("doesn't exist"), "{:?}", sets[1].error);
    let sets = m.query(id.clone(), "SELECT number FROM numbers(100000)".into(), Some(10), false).await.unwrap();
    assert!(sets[0].truncated && sets[0].rows.len() == 10);

    // 取消：sleepEachRow 20 秒，中途 KILL
    let m = Arc::new(m);
    let (m2, id2) = (m.clone(), id.clone());
    let h = tokio::spawn(async move { m2.query(id2, "SELECT sleepEachRow(1) FROM numbers(20) SETTINGS max_block_size = 1".into(), None, false).await });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(m.cancel(id.clone()).await.unwrap());
    let sets = tokio::time::timeout(Duration::from_secs(8), h).await.expect("取消后应很快返回").unwrap().unwrap();
    assert!(sets[0].error.is_some(), "被取消的查询应带错误：{sets:?}");
    assert_eq!(m.query(id.clone(), "SELECT 42".into(), None, false).await.unwrap()[0].rows[0][0], json!(42));

    // 认证
    let e = open_driver(&spec(ConnectionKind::ClickHouse, srv.port, "locked", Some("bad"), None), "127.0.0.1", srv.port).await.err().unwrap();
    assert!(matches!(e, AppError::AuthFailed(_)), "{e}");
    assert!(open_driver(&spec(ConnectionKind::ClickHouse, srv.port, "locked", Some("pw-123"), None), "127.0.0.1", srv.port).await.is_ok());
    let e = open_driver(&spec(ConnectionKind::ClickHouse, srv.port, "default", None, Some("nope_db")), "127.0.0.1", srv.port).await.err().unwrap();
    assert!(matches!(e, AppError::Sql(ref s) if s.contains("数据库不存在")), "{e}");

    // 生产保护
    let (p, pid) = session(&spec(ConnectionKind::ClickHouse, srv.port, "default", None, Some("qimen_t")), true, false).await;
    assert!(matches!(p.query(pid.clone(), "DROP TABLE events".into(), None, false).await.unwrap_err(), AppError::NeedsConfirm(_)));
    assert!(matches!(p.query(pid.clone(), "TRUNCATE TABLE events".into(), None, false).await.unwrap_err(), AppError::NeedsConfirm(_)));
    assert!(p.query(pid.clone(), "SELECT count() FROM events".into(), None, false).await.is_ok());
}
