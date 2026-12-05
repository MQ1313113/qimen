//! 数据库集成测试：起本机 mysqld / clickhouse server（随机端口、临时目录），测试结束销毁。
//!
//! 运行：`cargo test --lib db::itest -- --ignored --test-threads=1`
//! 依赖：`brew install mysql clickhouse`（mysqld、clickhouse 在 PATH 里）。

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::edit::{CellValue, RowEdit};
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

/// 初始化并启动一个临时 PostgreSQL（postgres 用户 trust；locked 用户要密码，用来测认证失败）
fn postgres() -> Server {
    let bin = which("pg_ctl").or_else(|| Some("/opt/homebrew/opt/postgresql@17/bin/pg_ctl".into())).unwrap();
    let bindir = std::path::Path::new(&bin).parent().unwrap().to_path_buf();
    assert!(bindir.join("initdb").exists(), "需要 PostgreSQL（brew install postgresql@17）");
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let st = Command::new(bindir.join("initdb"))
        .env("LC_ALL", "en_US.UTF-8")
        .args(["-U", "postgres", "--auth=trust", "--no-locale", "-E", "UTF8", "-D"])
        .arg(&data)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success(), "initdb 失败");
    // locked 用户走密码认证；其余 trust。pg_hba 按首条匹配生效，所以 locked 行放前面
    std::fs::write(
        data.join("pg_hba.conf"),
        "host all locked 127.0.0.1/32 scram-sha-256
host all all 127.0.0.1/32 trust
local all all trust
",
    )
    .unwrap();
    let port = free_port();
    let child = Command::new(bindir.join("postgres"))
        .env("LC_ALL", "en_US.UTF-8")
        .arg("-D")
        .arg(&data)
        .args(["-p", &port.to_string(), "-c", "listen_addresses=127.0.0.1", "-k"])
        .arg(dir.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let s = Server { child, port, _dir: dir };
    assert!(wait_tcp(port, 30), "postgres 未能在端口 {port} 启动");
    std::thread::sleep(Duration::from_millis(300));
    // 建带密码的用户
    let psql = bindir.join("psql");
    let st = Command::new(psql)
        .args(["-h", "127.0.0.1", "-p", &port.to_string(), "-U", "postgres", "-c", "CREATE ROLE locked LOGIN PASSWORD 'pw-123'"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success(), "创建 locked 用户失败");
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
    let initial_schema = if matches!(spec.kind, ConnectionKind::Postgres | ConnectionKind::Kingbase | ConnectionKind::Sqlite | ConnectionKind::SqlServer) { None } else { spec.database.clone() };
    mgr.put("c", Arc::new(Session::new(driver, None, protected, read_only, initial_schema))).unwrap();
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

/// 临时 SQLite 文件（在系统临时目录）
fn sqlite_temp() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.db");
    (dir, path.to_str().unwrap().to_string())
}

#[tokio::test]
#[ignore]
async fn sqlite_end_to_end() {
    let (_dir, path) = sqlite_temp();
    let (m, id) = session(&spec(ConnectionKind::Sqlite, 0, "", None, Some(&path)), false, false).await;
    let info = m.server_info(&id).await.unwrap();
    assert_eq!(info.product, "SQLite", "{info:?}");
    assert!(info.version.starts_with("3."), "{info:?}");
    assert_eq!(info.current_schema.as_deref(), Some("main"));

    let setup = r#"
        CREATE TABLE items (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            price REAL,
            big INTEGER,
            ok INTEGER,
            raw BLOB,
            note TEXT
        );
        CREATE INDEX idx_items_name ON items (name);
        CREATE VIEW cheap AS SELECT id, name FROM items WHERE price < 2;
        INSERT INTO items (name, price, big, ok, raw, note) VALUES
          ('苹果', 3.5, 9223372036854775807, 1, X'DEADBEEF', 'hello'),
          ('pear', NULL, NULL, NULL, NULL, NULL),
          ('banana', 1.0, 2, 0, X'616263', '中文');
    "#;
    let sets = m.query(id.clone(), setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    assert!(sets.iter().any(|s| s.affected == Some(3)));

    // 元数据：只有 main；表、列、索引、DDL
    let schemas = m.schemas(id.clone()).await.unwrap();
    assert_eq!(schemas.len(), 1);
    assert_eq!(schemas[0].name, "main");
    let tables = m.tables(id.clone(), "main".into()).await.unwrap();
    let items = tables.iter().find(|t| t.name == "items").unwrap();
    assert_eq!(items.kind, "table");
    let view = tables.iter().find(|t| t.name == "cheap").unwrap();
    assert_eq!(view.kind, "view");
    let cols = m.columns(id.clone(), "main".into(), "items".into()).await.unwrap();
    assert_eq!(cols.len(), 7);
    assert_eq!((cols[0].name.as_str(), cols[0].type_name.as_str(), cols[0].nullable, cols[0].key.as_deref()), ("id", "INTEGER", true, Some("PRI")));
    assert_eq!((cols[1].name.as_str(), cols[1].nullable), ("name", false));
    let idx = m.indexes(id.clone(), "main".into(), "items".into()).await.unwrap();
    assert!(idx.iter().any(|i| i.kind == "primary" && i.columns == ["id"]));
    assert!(idx.iter().any(|i| i.name == "idx_items_name" && i.columns == ["name"]));
    let ddl = m.ddl(id.clone(), "main".into(), "items".into()).await.unwrap();
    assert!(ddl.starts_with("CREATE TABLE"), "{ddl}");
    let vddl = m.ddl(id.clone(), "main".into(), "cheap".into()).await.unwrap();
    assert!(vddl.contains("price < 2"), "{vddl}");

    // 类型转换
    let sets = m.query(id.clone(), "SELECT * FROM items ORDER BY id".into(), None, false).await.unwrap();
    let r = &sets[0];
    assert_eq!(r.columns.iter().map(|c| c.type_name.as_str()).collect::<Vec<_>>(), ["INTEGER", "TEXT", "REAL", "INTEGER", "INTEGER", "BLOB", "TEXT"]);
    let row = &r.rows[0];
    assert_eq!(row[0], json!(1));
    assert_eq!(row[1], json!("苹果"));
    assert_eq!(row[2], json!(3.5));
    assert_eq!(row[3], json!(9223372036854775807i64));
    assert_eq!(row[4], json!(1));
    assert_eq!(row[5], json!({ "$hex": "deadbeef" }));
    assert_eq!(row[6], json!("hello"));
    let row2 = &r.rows[1];
    assert!(row2[2].is_null() && row2[5].is_null());
    assert_eq!(r.rows[2][4], json!(0));
    assert_eq!(r.rows[2][6], json!("中文"));

    // 分页 / 排序 / 筛选 / 计数
    let page = m
        .table_rows(id.clone(), "main".into(), "items".into(), Some(Sort { column: "name".into(), desc: true }), vec![], 2, 0, true)
        .await
        .unwrap();
    assert_eq!((page.total, page.set.rows.len(), page.set.truncated), (Some(3), 2, true));
    assert!(page.sql.contains(r#"ORDER BY "name" DESC LIMIT 3 OFFSET 0"#), "{}", page.sql);
    let filtered = m
        .table_rows(
            id.clone(),
            "main".into(),
            "items".into(),
            None,
            vec![
                crate::db::Filter { column: "price".into(), op: ">=".into(), value: Some("1".into()) },
                crate::db::Filter { column: "name".into(), op: "like".into(), value: Some("%an%".into()) },
            ],
            100,
            0,
            true,
        )
        .await
        .unwrap();
    assert_eq!((filtered.set.rows.len(), filtered.total), (1, Some(1)));

    // 多语句出错 / 截断 / affected
    let sets = m.query(id.clone(), "SELECT 1 AS a; SELECT * FROM nope; SELECT 3".into(), None, false).await.unwrap();
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0].rows[0][0], json!(1));
    assert!(sets[1].error.is_some());
    let sets = m.query(id.clone(), "SELECT * FROM (WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM cnt LIMIT 100000) SELECT x FROM cnt)".into(), Some(5), false).await.unwrap();
    assert!(sets[0].truncated && sets[0].rows.len() == 5);
    assert_eq!(m.query(id.clone(), "UPDATE items SET note = 'x' WHERE id IN (1,2)".into(), None, false).await.unwrap()[0].affected, Some(2));
    // 截断后连接仍可用
    assert_eq!(m.query(id.clone(), "SELECT 42".into(), None, false).await.unwrap()[0].rows[0][0], json!(42));

    // 取消：用 10 万行 CTE 模拟慢查询
    let m = Arc::new(m);
    let (m2, id2) = (m.clone(), id.clone());
    let h = tokio::spawn(async move {
        m2.query(
            id2,
            "SELECT x, length(randomblob(1000000)) FROM (WITH RECURSIVE cnt(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM cnt LIMIT 10000) SELECT x FROM cnt)".into(),
            None,
            false,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(m.cancel(id.clone()).await.unwrap());
    let sets = tokio::time::timeout(Duration::from_secs(5), h).await.expect("取消后应很快返回").unwrap().unwrap();
    assert!(sets[0].error.is_some());
    // 取消后连接仍可用
    assert_eq!(m.query(id.clone(), "SELECT 43".into(), None, false).await.unwrap()[0].rows[0][0], json!(43));

    // 文件不存在 / 权限不足
    let e = open_driver(&spec(ConnectionKind::Sqlite, 0, "", None, Some("/nonexistent/x.db")), "", 0).await.err().unwrap();
    assert!(e.to_string().contains("无法打开") || e.to_string().contains("unable"), "{e}");

    // 只读 / 生产保护
    let (ro, rid) = session(&spec(ConnectionKind::Sqlite, 0, "", None, Some(&path)), false, true).await;
    assert!(matches!(ro.query(rid.clone(), "CREATE TABLE x (a int)".into(), None, false).await.unwrap_err(), AppError::Invalid(ref s) if s.contains("只读")));
    let (p, pid) = session(&spec(ConnectionKind::Sqlite, 0, "", None, Some(&path)), true, false).await;
    assert!(matches!(p.query(pid.clone(), "DROP TABLE items".into(), None, false).await.unwrap_err(), AppError::NeedsConfirm(_)));
    assert!(matches!(p.query(pid.clone(), "DELETE FROM items".into(), None, false).await.unwrap_err(), AppError::NeedsConfirm(_)));
    assert_eq!(p.query(pid.clone(), "DELETE FROM items WHERE id = 3".into(), None, false).await.unwrap()[0].affected, Some(1));
}

#[tokio::test]
#[ignore]
async fn postgres_end_to_end() {
    macro_rules! phase {
        ($name:expr) => {
            eprintln!("PG-PHASE {}", $name);
        };
    }
    phase!("spawn server");
    let srv = postgres();
    phase!("server up");
    let (m, id) = session(&spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres")), false, false).await;
    phase!("session ready");
    let info = m.server_info(&id).await.unwrap();
    phase!("server_info");
    assert_eq!(info.product, "PostgreSQL", "{info:?}");
    assert!(info.version.starts_with("1") || info.version.starts_with("9"), "{info:?}");
    assert_eq!(info.current_schema.as_deref(), Some("public"));

    let setup = r#"
        CREATE SCHEMA app;
        CREATE TABLE app.items (
            id bigserial PRIMARY KEY,
            name varchar(64) NOT NULL,
            price numeric(10,2),
            big bigint,
            ratio double precision,
            ok boolean,
            raw bytea,
            note text,
            doc jsonb,
            tags text[],
            born date,
            seen timestamp(3),
            CONSTRAINT uq_big UNIQUE (big)
        );
        COMMENT ON TABLE app.items IS '测试表';
        COMMENT ON COLUMN app.items.name IS '名称';
        CREATE INDEX idx_items_name ON app.items (name);
        INSERT INTO app.items (name, price, big, ratio, ok, raw, note, doc, tags, born, seen) VALUES
          ('苹果', 3.50, 9223372036854775807, 0.25, true, '\xDEADBEEF', 'hello', '{"k": [1,2]}', ARRAY['a','b'], '2024-02-29', '2024-02-29 12:34:56.789'),
          ('pear', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
          ('banana', 1.00, 2, 1.5, false, 'abc', '中文', '[]', ARRAY[]::text[], '2000-01-01', '2000-01-01 00:00:00');
        CREATE VIEW app.cheap AS SELECT id, name FROM app.items WHERE price < 2;
    "#;
    let sets = m.query(id.clone(), setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    assert_eq!(sets.len(), 7);
    assert_eq!(sets[5].affected, Some(3));

    phase!("setup done");
    // 元数据：schema 列表、表、列、索引、DDL
    let schemas = m.schemas(id.clone()).await.unwrap();
    phase!("schemas");
    assert!(schemas.iter().any(|s| s.name == "app" && !s.is_system));
    assert!(schemas.iter().any(|s| s.name == "public" && !s.is_system));
    assert!(schemas.iter().any(|s| s.name == "pg_catalog" && s.is_system));
    let tables = m.tables(id.clone(), "app".into()).await.unwrap();
    let items = tables.iter().find(|t| t.name == "items").unwrap();
    assert_eq!((items.kind.as_str(), items.comment.as_deref()), ("table", Some("测试表")));
    assert!(items.size_bytes.unwrap_or(0) > 0);
    assert_eq!(tables.iter().find(|t| t.name == "cheap").unwrap().kind, "view");
    let cols = m.columns(id.clone(), "app".into(), "items".into()).await.unwrap();
    assert_eq!(cols.len(), 12);
    assert_eq!((cols[0].name.as_str(), cols[0].type_name.as_str(), cols[0].nullable, cols[0].key.as_deref(), cols[0].extra.as_deref()), ("id", "bigint", false, Some("PRI"), Some("serial")));
    assert_eq!((cols[1].type_name.as_str(), cols[1].comment.as_deref()), ("character varying(64)", Some("名称")));
    assert_eq!(cols[3].key.as_deref(), Some("UNI"));
    let idx = m.indexes(id.clone(), "app".into(), "items".into()).await.unwrap();
    assert!(idx.iter().any(|i| i.kind == "primary" && i.unique && i.columns == ["id"]));
    assert!(idx.iter().any(|i| i.name == "uq_big" && i.unique));
    assert!(idx.iter().any(|i| i.name == "idx_items_name" && !i.unique && i.kind == "btree" && i.columns == ["name"]));
    let ddl = m.ddl(id.clone(), "app".into(), "items".into()).await.unwrap();
    assert!(ddl.starts_with("CREATE TABLE \"app\".\"items\""), "{ddl}");
    assert!(ddl.contains("PRIMARY KEY") && ddl.contains("idx_items_name") && ddl.contains("COMMENT ON TABLE"), "{ddl}");
    let vddl = m.ddl(id.clone(), "app".into(), "cheap".into()).await.unwrap();
    assert!(vddl.starts_with("CREATE VIEW") && vddl.contains("price < 2"), "{vddl}");
    phase!("metadata done");

    // 类型转换
    phase!("select types");
    let sets = m.query(id.clone(), "SELECT * FROM app.items ORDER BY id".into(), None, false).await.unwrap();
    phase!("select types done");
    let r = &sets[0];
    assert_eq!(r.columns.iter().map(|c| c.type_name.as_str()).collect::<Vec<_>>(), ["int8", "varchar", "numeric", "int8", "float8", "bool", "bytea", "text", "jsonb", "text[]", "date", "timestamp"]);
    assert!(r.columns[0].numeric && r.columns[2].numeric && !r.columns[1].numeric && !r.columns[9].numeric);
    let row = &r.rows[0];
    assert_eq!(row[0], json!(1));
    assert_eq!(row[1], json!("苹果"));
    assert_eq!(row[2], json!("3.50"), "numeric 保持字符串");
    assert_eq!(row[3], json!(9223372036854775807i64));
    assert_eq!(row[4], json!(0.25));
    assert_eq!(row[5], json!(true));
    assert_eq!(row[6], json!({ "$hex": "deadbeef" }));
    assert_eq!(row[7], json!("hello"));
    assert!(cell_str(&row[8]).contains("\"k\""));
    assert_eq!(row[9], json!("{a,b}"));
    assert_eq!(row[10], json!("2024-02-29"));
    assert_eq!(row[11], json!("2024-02-29 12:34:56.789"));
    let row2 = &r.rows[1];
    assert!(row2[2].is_null() && row2[5].is_null() && row2[9].is_null());
    assert_eq!(r.rows[2][5], json!(false));
    assert_eq!(r.rows[2][7], json!("中文"));

    // 分页 / 排序 / 筛选 / 计数（双引号标识符）
    let page = m
        .table_rows(id.clone(), "app".into(), "items".into(), Some(Sort { column: "name".into(), desc: true }), vec![], 2, 0, true)
        .await
        .unwrap();
    assert_eq!((page.total, page.set.rows.len(), page.set.truncated), (Some(3), 2, true));
    assert!(page.sql.contains("ORDER BY \"name\" DESC LIMIT 3 OFFSET 0"), "{}", page.sql);
    let filtered = m
        .table_rows(
            id.clone(),
            "app".into(),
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
    assert!(filtered.sql.contains("\"price\" >= 1 AND \"name\" LIKE '%an%'"), "{}", filtered.sql);

    phase!("paging done");
    // 多语句出错 / 截断 / affected / 错误位置
    let sets = m.query(id.clone(), "SELECT 1 AS a; SELECT * FROM app.nope; SELECT 3".into(), None, false).await.unwrap();
    phase!("multi-statement done");
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0].rows[0][0], json!(1));
    assert!(sets[1].error.as_deref().unwrap().contains("42P01"), "{:?}", sets[1].error);
    phase!("truncation test");
    let sets = m.query(id.clone(), "SELECT generate_series(1, 100000)".into(), Some(5), false).await.unwrap();
    phase!("truncation done");
    assert!(sets[0].truncated && sets[0].rows.len() == 5);
    assert_eq!(m.query(id.clone(), "UPDATE app.items SET note = 'x' WHERE id IN (1,2)".into(), None, false).await.unwrap()[0].affected, Some(2));
    // 截断后连接仍可用
    assert_eq!(m.query(id.clone(), "SELECT 42".into(), None, false).await.unwrap()[0].rows[0][0], json!(42));

    phase!("misc done");
    // 取消：pg_sleep 20 秒，中途 cancel
    let m = Arc::new(m);
    let (m2, id2) = (m.clone(), id.clone());
    let h = tokio::spawn(async move { m2.query(id2, "SELECT pg_sleep(20)".into(), None, false).await });
    tokio::time::sleep(Duration::from_millis(700)).await;
    phase!("cancel issuing");
    assert!(m.cancel(id.clone()).await.unwrap());
    phase!("cancel sent");
    let sets = tokio::time::timeout(Duration::from_secs(5), h).await.expect("取消后应很快返回").unwrap().unwrap();
    phase!("cancel settled");
    assert!(sets[0].error.as_deref().is_some_and(|e| e.contains("已取消")), "{sets:?}");
    assert_eq!(m.query(id.clone(), "SELECT 43".into(), None, false).await.unwrap()[0].rows[0][0], json!(43));

    phase!("auth tests");
    // 认证失败 / 库不存在 / 连接被拒绝
    let e = open_driver(&spec(ConnectionKind::Postgres, srv.port, "locked", Some("bad"), Some("postgres")), "127.0.0.1", srv.port).await.err().unwrap();
    assert!(matches!(e, AppError::AuthFailed(_)), "{e}");
    assert!(open_driver(&spec(ConnectionKind::Postgres, srv.port, "locked", Some("pw-123"), Some("postgres")), "127.0.0.1", srv.port).await.is_ok());
    let e = open_driver(&spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("nope_db")), "127.0.0.1", srv.port).await.err().unwrap();
    assert!(matches!(e, AppError::Sql(ref s) if s.contains("数据库不存在")), "{e}");
    let e = open_driver(&spec(ConnectionKind::Postgres, 1, "postgres", None, None), "127.0.0.1", 1).await.err().unwrap();
    assert!(e.to_string().contains("拒绝") || e.to_string().contains("网络"), "{e}");
    // tls=require 但服务器没开 TLS：明确提示
    let mut req = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    req.tls = "require".into();
    let e = open_driver(&req, "127.0.0.1", srv.port).await.err().unwrap();
    assert!(e.to_string().contains("TLS"), "{e}");

    phase!("guards");
    // 只读 / 生产保护
    let (ro, rid) = session(&spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres")), false, true).await;
    assert!(matches!(ro.query(rid.clone(), "CREATE TABLE x (a int)".into(), None, false).await.unwrap_err(), AppError::Invalid(ref s) if s.contains("只读")));
    let (p, pid) = session(&spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres")), true, false).await;
    assert!(matches!(p.query(pid.clone(), "DROP TABLE app.items".into(), None, false).await.unwrap_err(), AppError::NeedsConfirm(_)));
    assert!(matches!(p.query(pid.clone(), "DELETE FROM app.items".into(), None, false).await.unwrap_err(), AppError::NeedsConfirm(_)));
    assert_eq!(p.query(pid.clone(), "DELETE FROM app.items WHERE id = 3".into(), None, false).await.unwrap()[0].affected, Some(1));
    phase!("done");
}

/// SQL Server 没法像 mysqld 那样本机起临时实例（macOS 上只能跑 Docker 镜像）。
/// 用环境变量指定现成的服务器：`QIMEN_MSSQL=host,port,user,password[,database]`，没设就跳过。
/// 例：`QIMEN_MSSQL=127.0.0.1,1433,sa,YourStrong!Passw0rd cargo test --lib db::itest::mssql -- --ignored --nocapture`
fn mssql_spec() -> Option<DbSpec> {
    let v = std::env::var("QIMEN_MSSQL").ok()?;
    let parts: Vec<&str> = v.split(',').collect();
    if parts.len() < 4 {
        eprintln!("QIMEN_MSSQL 格式应为 host,port,user,password[,database]");
        return None;
    }
    let mut spec = spec(ConnectionKind::SqlServer, parts[1].parse().ok()?, parts[2], Some(parts[3]), parts.get(4).copied().filter(|d| !d.is_empty()));
    spec.host = parts[0].to_string();
    Some(spec)
}

#[tokio::test]
#[ignore]
async fn mssql_end_to_end() {
    let Some(spec) = mssql_spec() else {
        eprintln!("未设置 QIMEN_MSSQL，跳过 SQL Server 集成测试");
        return;
    };
    let driver = open_driver(&spec, &spec.host, spec.port).await.unwrap();
    let m = DbManager::new();
    m.put("c", Arc::new(Session::new(driver, None, false, false, None))).unwrap();
    let id = "c".to_string();
    let info = m.server_info(&id).await.unwrap();
    assert!(info.product.contains("SQL"), "{info:?}");
    assert_eq!(info.current_schema.as_deref(), Some("dbo"), "{info:?}");

    // 临时 schema，测完删掉
    let _ = m.query(id.clone(), "DROP TABLE IF EXISTS qimen_t.items; DROP SCHEMA IF EXISTS qimen_t".into(), None, true).await;
    let r = m.query(id.clone(), "CREATE SCHEMA qimen_t".into(), None, false).await.unwrap();
    assert!(r[0].error.is_none(), "{r:?}");
    let setup = r#"
        CREATE TABLE qimen_t.items (
            id INT IDENTITY(1,1) PRIMARY KEY,
            name NVARCHAR(50) NOT NULL,
            price DECIMAL(10,2),
            big BIGINT,
            ok BIT,
            raw VARBINARY(16),
            d DATE, t TIME(3), dt DATETIME, dt2 DATETIME2(7), dto DATETIMEOFFSET(2), sdt SMALLDATETIME,
            u UNIQUEIDENTIFIER DEFAULT NEWID(),
            x XML,
            note NVARCHAR(MAX)
        );
        CREATE INDEX idx_name ON qimen_t.items (name);
        INSERT INTO qimen_t.items (name, price, big, ok, raw, d, t, dt, dt2, dto, sdt, x, note) VALUES
          (N'苹果', 1.50, 9007199254740993, 1, 0xDEADBEEF, '2024-01-02', '13:14:15.123', '2024-01-02 13:14:15.997', '2024-01-02 13:14:15.1234567', '2024-01-02 13:14:15.12 +08:00', '2024-01-02 13:14', '<a>1</a>', NULL),
          (N'banana', 0.25, -1, 0, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, N'it''s'),
          (N'cherry', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, N'x')
    "#;
    let r = m.query(id.clone(), setup.into(), None, false).await.unwrap();
    for set in &r {
        assert!(set.error.is_none(), "{set:?}");
    }
    assert_eq!(r.last().unwrap().affected, Some(3));

    // 元数据
    let schemas = m.schemas(id.clone()).await.unwrap();
    assert!(schemas.iter().any(|s| s.name == "qimen_t" && !s.is_system));
    assert!(schemas.iter().any(|s| s.name == "sys" && s.is_system));
    let tables = m.tables(id.clone(), "qimen_t".into()).await.unwrap();
    assert_eq!(tables.len(), 1);
    assert_eq!((tables[0].name.as_str(), tables[0].kind.as_str()), ("items", "table"));
    let cols = m.columns(id.clone(), "qimen_t".into(), "items".into()).await.unwrap();
    let by = |n: &str| cols.iter().find(|c| c.name == n).unwrap_or_else(|| panic!("缺列 {n}: {cols:?}"));
    assert_eq!(by("id").key.as_deref(), Some("PRI"));
    assert_eq!(by("id").extra.as_deref(), Some("identity"));
    assert_eq!(by("name").type_name, "nvarchar(50)");
    assert_eq!(by("name").key.as_deref(), Some("MUL"));
    assert_eq!(by("price").type_name, "decimal(10,2)");
    assert_eq!(by("note").type_name, "nvarchar(max)");
    assert_eq!(by("dt2").type_name, "datetime2(7)");
    assert!(by("u").default.as_deref().is_some_and(|d| d.to_ascii_lowercase().contains("newid")));
    let idx = m.indexes(id.clone(), "qimen_t".into(), "items".into()).await.unwrap();
    assert!(idx.iter().any(|i| i.kind == "primary" && i.columns == ["id"]), "{idx:?}");
    assert!(idx.iter().any(|i| i.name == "idx_name" && !i.unique && i.columns == ["name"]), "{idx:?}");
    let ddl = m.ddl(id.clone(), "qimen_t".into(), "items".into()).await.unwrap();
    assert!(ddl.contains("CREATE TABLE [qimen_t].[items]") && ddl.contains("IDENTITY") && ddl.contains("idx_name"), "{ddl}");

    // 值类型
    let sets = m.query(id.clone(), "SELECT * FROM qimen_t.items ORDER BY id".into(), None, false).await.unwrap();
    let set = &sets[0];
    let col = |n: &str| set.columns.iter().position(|c| c.name == n).unwrap();
    let r0 = &set.rows[0];
    assert_eq!(r0[col("name")], json!("苹果"));
    assert_eq!(r0[col("price")], json!("1.50"));
    assert_eq!(r0[col("big")], json!("9007199254740993"));
    assert_eq!(r0[col("ok")], json!(true));
    assert_eq!(r0[col("raw")], json!({ "$hex": "deadbeef" }));
    assert_eq!(r0[col("d")], json!("2024-01-02"));
    assert_eq!(r0[col("t")], json!("13:14:15.123"));
    assert_eq!(r0[col("dt")], json!("2024-01-02 13:14:15.997"));
    assert_eq!(r0[col("dt2")], json!("2024-01-02 13:14:15.1234567"));
    assert_eq!(r0[col("dto")], json!("2024-01-02 13:14:15.12 +08:00"));
    assert_eq!(r0[col("sdt")], json!("2024-01-02 13:14:00"));
    assert!(r0[col("u")].as_str().is_some_and(|s| s.len() == 36));
    assert_eq!(r0[col("x")], json!("<a>1</a>"));
    assert_eq!(set.rows[1][col("note")], json!("it's"));
    assert_eq!(set.rows[1][col("price")], json!("0.25"));
    assert_eq!(set.rows[2][col("price")], json!(null));
    assert!(set.columns[col("price")].numeric && !set.columns[col("name")].numeric);

    // 分页 / 排序 / 筛选
    let page = m.table_rows(id.clone(), "qimen_t".into(), "items".into(), Some(Sort { column: "name".into(), desc: true }), vec![], 2, 0, true).await.unwrap();
    assert_eq!((page.total, page.set.rows.len(), page.set.truncated), (Some(3), 2, true));
    assert!(page.sql.contains("ORDER BY [name] DESC OFFSET 0 ROWS FETCH NEXT 3 ROWS ONLY"), "{}", page.sql);
    let filtered = m
        .table_rows(
            id.clone(),
            "qimen_t".into(),
            "items".into(),
            None,
            vec![
                Filter { column: "price".into(), op: ">=".into(), value: Some("1".into()) },
                Filter { column: "name".into(), op: "like".into(), value: Some("%果%".into()) },
            ],
            100,
            0,
            true,
        )
        .await
        .unwrap();
    assert_eq!((filtered.set.rows.len(), filtered.total), (1, Some(1)));

    // 多语句出错 / 截断 / affected / 多结果集只取第一个
    let sets = m.query(id.clone(), "SELECT 1 AS a; SELECT * FROM qimen_t.nope; SELECT 3".into(), None, false).await.unwrap();
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0].rows[0][0], json!(1));
    assert!(sets[1].error.as_deref().is_some_and(|e| e.contains("208")), "{sets:?}");
    let sets = m.query(id.clone(), "SELECT TOP 100000 ROW_NUMBER() OVER (ORDER BY a.object_id) AS n FROM sys.all_columns a CROSS JOIN sys.all_columns b".into(), Some(5), false).await.unwrap();
    assert!(sets[0].truncated && sets[0].rows.len() == 5, "{:?}", sets[0]);
    assert_eq!(m.query(id.clone(), "UPDATE qimen_t.items SET note = N'x' WHERE id IN (1,2)".into(), None, false).await.unwrap()[0].affected, Some(2));
    let sets = m.query(id.clone(), "EXEC sp_help 'qimen_t.items'".into(), None, false).await.unwrap();
    assert!(sets[0].error.is_none() && !sets[0].columns.is_empty(), "{:?}", sets[0]);
    // 截断后连接仍可用
    assert_eq!(m.query(id.clone(), "SELECT 42".into(), None, false).await.unwrap()[0].rows[0][0], json!(42));

    // 取消：WAITFOR 20 秒，中途 KILL
    let m = Arc::new(m);
    let (m2, id2) = (m.clone(), id.clone());
    let h = tokio::spawn(async move { m2.query(id2, "WAITFOR DELAY '00:00:20'; SELECT 1".into(), None, false).await });
    tokio::time::sleep(Duration::from_millis(1000)).await;
    assert!(m.cancel(id.clone()).await.unwrap());
    let sets = tokio::time::timeout(Duration::from_secs(8), h).await.expect("取消后应很快返回").unwrap().unwrap();
    assert!(sets[0].error.as_deref().is_some_and(|e| e.contains("已取消")), "{sets:?}");
    // 取消后自动重连，连接仍可用
    assert_eq!(m.query(id.clone(), "SELECT 43".into(), None, false).await.unwrap()[0].rows[0][0], json!(43));

    // 认证失败 / 库不存在
    let mut bad = spec.clone();
    bad.password = Some(zeroize::Zeroizing::new("wrong-password".into()));
    let e = open_driver(&bad, &bad.host, bad.port).await.err().unwrap();
    assert!(matches!(e, AppError::AuthFailed(_)), "{e}");
    let mut nodb = spec.clone();
    nodb.database = Some("qimen_nope_db".into());
    let e = open_driver(&nodb, &nodb.host, nodb.port).await.err().unwrap();
    assert!(e.to_string().contains("数据库不存在") || e.to_string().contains("4060"), "{e}");

    // 只读 / 生产保护
    let (ro, rid) = session(&spec, false, true).await;
    assert!(matches!(ro.query(rid.clone(), "CREATE TABLE qimen_t.x (a int)".into(), None, false).await.unwrap_err(), AppError::Invalid(ref s) if s.contains("只读")));
    let (p, pid) = session(&spec, true, false).await;
    assert!(matches!(p.query(pid.clone(), "DROP TABLE qimen_t.items".into(), None, false).await.unwrap_err(), AppError::NeedsConfirm(_)));
    assert!(matches!(p.query(pid.clone(), "DELETE FROM qimen_t.items".into(), None, false).await.unwrap_err(), AppError::NeedsConfirm(_)));
    assert_eq!(p.query(pid.clone(), "DELETE FROM qimen_t.items WHERE id = 3".into(), None, false).await.unwrap()[0].affected, Some(1));

    let _ = m.query(id.clone(), "DROP TABLE qimen_t.items; DROP SCHEMA qimen_t".into(), None, true).await;
}

// ---------------- 行内编辑 ----------------

fn cv(column: &str, value: serde_json::Value) -> CellValue {
    CellValue { column: column.into(), value }
}

/// 三种带事务的库共用的场景。`m` 普通会话、`ro` 只读会话、`prod` 生产会话，都连到同一个库；
/// 调用方已建好 people（自增主键）、nokey（没有任何键）、uq（非空唯一索引）三张表，people 里有 3 行。
async fn edit_scenario(m: &DbManager, ro: &DbManager, prod: &DbManager, schema: &str) {
    let id = "c".to_string();
    let sc = schema.to_string();
    let people = || async {
        let r = m.query(id.clone(), format!("SELECT id, name, price, note FROM {schema}.people ORDER BY id"), None, false).await.unwrap();
        assert!(r[0].error.is_none(), "{:?}", r[0].error);
        r[0].rows.clone()
    };
    let before = people().await;
    assert_eq!(before.len(), 3);
    // 键值原样用查询返回的单元格（前端就是这么送的）
    let key = |row: usize| vec![cv("id", before[row][0].clone())];

    // 定位列：主键 / 非空唯一索引 / 没有
    let info = m.edit_info(id.clone(), sc.clone(), "people".into()).await.unwrap();
    assert_eq!((info.key_columns.as_slice(), info.can_modify, info.can_insert, info.transactional), (&["id".to_string()][..], true, true, true), "{info:?}");
    let info = m.edit_info(id.clone(), sc.clone(), "uq".into()).await.unwrap();
    assert_eq!((info.key_columns.as_slice(), info.can_modify), (&["code".to_string()][..], true), "{info:?}");
    let info = m.edit_info(id.clone(), sc.clone(), "nokey".into()).await.unwrap();
    assert!(info.key_columns.is_empty() && !info.can_modify && info.can_insert && info.reason.as_deref().unwrap_or("").contains("主键"), "{info:?}");
    let info = ro.edit_info(id.clone(), sc.clone(), "people".into()).await.unwrap();
    assert!(!info.can_modify && !info.can_insert, "{info:?}");

    // 一批：改（含引号 / 分号 / 反斜杠 / 中文 / 置 NULL）、删、增两行
    let tricky = "o'k; DROP TABLE people; -- \\ \"中文\"";
    let edits = vec![
        RowEdit::Delete { key: key(1) },
        RowEdit::Update { key: key(0), set: vec![cv("name", json!(tricky)), cv("price", serde_json::Value::Null)] },
        RowEdit::Insert { values: vec![cv("name", json!("new")), cv("price", json!("9.90")), cv("note", json!(""))] },
        RowEdit::Insert { values: vec![cv("name", json!("only-name"))] },
    ];
    let preview = m.edit_preview(id.clone(), sc.clone(), "people".into(), edits.clone()).await.unwrap();
    assert_eq!(preview.len(), 4);
    assert!(preview[0].starts_with("DELETE FROM") && preview[1].starts_with("UPDATE") && preview[2].starts_with("INSERT INTO"), "{preview:?}");
    assert_eq!(people().await, before, "预览不能改数据");
    let out = m.edit_apply(id.clone(), sc.clone(), "people".into(), edits, false).await.unwrap();
    assert_eq!((out.statements, out.affected), (preview, 4));
    let after = people().await;
    assert_eq!(after.len(), 4, "{after:?}");
    assert_eq!((cell_str(&after[0][1]), after[0][2].is_null()), (tricky.to_string(), true), "{after:?}");
    assert_eq!(after[1][0], before[2][0], "第 2 行应已删除");
    assert_eq!(cell_str(&after[2][1]), "new");
    assert!(cell_str(&after[2][2]).starts_with("9.9"), "{after:?}");
    assert_eq!(after[2][3], json!(""), "空字符串不是 NULL");
    assert_eq!((cell_str(&after[3][1]), after[3][2].is_null(), after[3][3].is_null()), ("only-name".to_string(), true, true));

    // 新值和库里一样：MySQL 报影响 0 行，但这一行还在，应当成功
    let same = vec![RowEdit::Update { key: key(0), set: vec![cv("name", json!(tricky))] }];
    m.edit_apply(id.clone(), sc.clone(), "people".into(), same, false).await.unwrap();

    // 第 2 条定位不到行：整批回滚，第 1 条的修改也不留
    let stable = people().await;
    let e = m
        .edit_apply(
            id.clone(),
            sc.clone(),
            "people".into(),
            vec![RowEdit::Update { key: key(0), set: vec![cv("name", json!("zzz"))] }, RowEdit::Delete { key: vec![cv("id", json!(999_999))] }],
            false,
        )
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Sql(ref t) if t.contains("第 2 条") && t.contains("已回滚") && t.contains("不存在")), "{e}");
    assert_eq!(people().await, stable, "失败后不应留下任何修改");

    // 服务端报错（NOT NULL 列置 NULL）：同样整批回滚；之后连接还能正常用（没有卡在事务里）
    let e = m
        .edit_apply(
            id.clone(),
            sc.clone(),
            "people".into(),
            vec![RowEdit::Insert { values: vec![cv("name", json!("ghost"))] }, RowEdit::Update { key: key(0), set: vec![cv("name", serde_json::Value::Null)] }],
            false,
        )
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Sql(ref t) if t.contains("第 2 条") && t.contains("已回滚")), "{e}");
    assert_eq!(people().await, stable);
    m.edit_apply(id.clone(), sc.clone(), "people".into(), vec![RowEdit::Insert { values: vec![] }], false).await.unwrap_err(); // name NOT NULL 且无默认值
    assert_eq!(people().await, stable);

    // 定位列被换成别的列：拒绝，不执行
    let e = m.edit_apply(id.clone(), sc.clone(), "people".into(), vec![RowEdit::Delete { key: vec![cv("name", json!("new"))] }], false).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(_)), "{e}");

    // 没有键的表：只能新增
    let e = m.edit_apply(id.clone(), sc.clone(), "nokey".into(), vec![RowEdit::Delete { key: vec![cv("a", json!(1))] }], false).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(_)), "{e}");
    m.edit_apply(id.clone(), sc.clone(), "nokey".into(), vec![RowEdit::Insert { values: vec![cv("a", json!("7")), cv("b", json!("x"))] }], false).await.unwrap();
    let r = m.query(id.clone(), format!("SELECT a, b FROM {schema}.nokey"), None, false).await.unwrap();
    assert_eq!(r[0].rows.len(), 1);
    assert_eq!((cell_str(&r[0].rows[0][0]), cell_str(&r[0].rows[0][1])), ("7".to_string(), "x".to_string()));

    // 用非空唯一索引定位
    m.edit_apply(id.clone(), sc.clone(), "uq".into(), vec![RowEdit::Update { key: vec![cv("code", json!("a"))], set: vec![cv("v", json!("42"))] }], false).await.unwrap();
    let r = m.query(id.clone(), format!("SELECT v FROM {schema}.uq WHERE code = 'a'"), None, false).await.unwrap();
    assert_eq!(cell_str(&r[0].rows[0][0]), "42");

    // 只读连接拒绝；生产连接要确认
    let one = || vec![RowEdit::Insert { values: vec![cv("name", json!("p"))] }];
    let e = ro.edit_apply(id.clone(), sc.clone(), "people".into(), one(), true).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(ref t) if t.contains("只读")), "{e}");
    let e = prod.edit_apply(id.clone(), sc.clone(), "people".into(), one(), false).await.unwrap_err();
    assert!(matches!(e, AppError::NeedsConfirm(_)), "{e}");
    assert_eq!(people().await, stable, "未确认不应执行");
    prod.edit_apply(id.clone(), sc.clone(), "people".into(), one(), true).await.unwrap();
    assert_eq!(people().await.len(), stable.len() + 1);
}

#[tokio::test]
#[ignore]
async fn mysql_inline_edit() {
    let srv = mysqld();
    let sp = spec(ConnectionKind::Mysql, srv.port, "root", None, None);
    let (m, id) = session(&sp, false, false).await;
    let setup = r#"
        CREATE DATABASE ed; USE ed;
        CREATE TABLE people (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(64) NOT NULL, price DECIMAL(10,2) NULL, note TEXT NULL) ENGINE=InnoDB;
        CREATE TABLE nokey (a INT, b VARCHAR(8));
        CREATE TABLE uq (code VARCHAR(8) NOT NULL, v INT, UNIQUE KEY uq_code (code));
        INSERT INTO people (name, price, note) VALUES ('a', 1.50, 'x'), ('b', NULL, NULL), ('c', 3.00, 'z');
        INSERT INTO uq VALUES ('a', 1), ('b', 2);
    "#;
    let sets = m.query(id, setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    let (ro, _) = session(&sp, false, true).await;
    let (prod, _) = session(&sp, true, false).await;
    edit_scenario(&m, &ro, &prod, "ed").await;
}

#[tokio::test]
#[ignore]
async fn postgres_inline_edit() {
    let srv = postgres();
    let sp = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    let (m, id) = session(&sp, false, false).await;
    let setup = r#"
        CREATE SCHEMA ed;
        CREATE TABLE ed.people (id serial PRIMARY KEY, name varchar(64) NOT NULL, price numeric(10,2), note text);
        CREATE TABLE ed.nokey (a int, b varchar(8));
        CREATE TABLE ed.uq (code varchar(8) NOT NULL UNIQUE, v int);
        INSERT INTO ed.people (name, price, note) VALUES ('a', 1.50, 'x'), ('b', NULL, NULL), ('c', 3.00, 'z');
        INSERT INTO ed.uq VALUES ('a', 1), ('b', 2);
    "#;
    let sets = m.query(id, setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    let (ro, _) = session(&sp, false, true).await;
    let (prod, _) = session(&sp, true, false).await;
    edit_scenario(&m, &ro, &prod, "ed").await;
}

#[tokio::test]
#[ignore]
async fn sqlite_inline_edit() {
    let (_dir, path) = sqlite_temp();
    let sp = spec(ConnectionKind::Sqlite, 0, "", None, Some(&path));
    let (m, id) = session(&sp, false, false).await;
    let setup = r#"
        CREATE TABLE people (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, price NUMERIC, note TEXT);
        CREATE TABLE nokey (a INTEGER, b TEXT);
        CREATE TABLE uq (code TEXT NOT NULL UNIQUE, v INTEGER);
        INSERT INTO people (name, price, note) VALUES ('a', 1.5, 'x'), ('b', NULL, NULL), ('c', 3, 'z');
        INSERT INTO uq VALUES ('a', 1), ('b', 2);
    "#;
    let sets = m.query(id.clone(), setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    // 顺带验证：值里带分号的语句不会被拆坏（以前按原始分号拆）
    let r = m.query(id.clone(), "INSERT INTO nokey VALUES (1, 'a;b'); SELECT b FROM nokey; DELETE FROM nokey WHERE a = 1".into(), None, false).await.unwrap();
    assert!(r.iter().all(|s| s.error.is_none()), "{:?}", r.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    assert_eq!(r[1].rows[0][0], json!("a;b"));
    let (ro, _) = session(&sp, false, true).await;
    let (prod, _) = session(&sp, true, false).await;
    edit_scenario(&m, &ro, &prod, "main").await;
}

#[tokio::test]
#[ignore]
async fn clickhouse_inline_edit_is_insert_only() {
    let srv = clickhouse();
    let (m, id) = session(&spec(ConnectionKind::ClickHouse, srv.port, "default", None, None), false, false).await;
    let sets = m
        .query(id.clone(), "CREATE DATABASE ed; CREATE TABLE ed.ev (id UInt64, name String, note Nullable(String)) ENGINE = MergeTree ORDER BY id".into(), None, false)
        .await
        .unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    let info = m.edit_info(id.clone(), "ed".into(), "ev".into()).await.unwrap();
    assert!(!info.can_modify && info.can_insert && !info.transactional && info.reason.as_deref().unwrap_or("").contains("ClickHouse"), "{info:?}");
    let out = m
        .edit_apply(
            id.clone(),
            "ed".into(),
            "ev".into(),
            vec![
                RowEdit::Insert { values: vec![cv("id", json!("1")), cv("name", json!("it's; 中文")), cv("note", serde_json::Value::Null)] },
                RowEdit::Insert { values: vec![cv("id", json!("2")), cv("name", json!("b"))] },
            ],
            false,
        )
        .await
        .unwrap();
    assert_eq!(out.affected, 2);
    let r = m.query(id.clone(), "SELECT id, name, note FROM ed.ev ORDER BY id".into(), None, false).await.unwrap();
    assert_eq!(r[0].rows.len(), 2, "{:?}", r[0]);
    assert_eq!((cell_str(&r[0].rows[0][0]), cell_str(&r[0].rows[0][1]), r[0].rows[0][2].is_null()), ("1".to_string(), "it's; 中文".to_string(), true));
    // 修改 / 删除一律拒绝
    let e = m.edit_apply(id.clone(), "ed".into(), "ev".into(), vec![RowEdit::Delete { key: vec![cv("id", json!(1))] }], false).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(_)), "{e}");
    // 没有事务：第 2 条失败时第 1 条已经生效，报错里要说清楚
    let e = m
        .edit_apply(
            id.clone(),
            "ed".into(),
            "ev".into(),
            vec![RowEdit::Insert { values: vec![cv("id", json!("3")), cv("name", json!("c"))] }, RowEdit::Insert { values: vec![cv("id", json!("not-a-number"))] }],
            false,
        )
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Sql(ref t) if t.contains("没有事务") && t.contains("前 1 条已经生效")), "{e}");
    let r = m.query(id.clone(), "SELECT count() FROM ed.ev".into(), None, false).await.unwrap();
    assert_eq!(cell_str(&r[0].rows[0][0]), "3");
}
