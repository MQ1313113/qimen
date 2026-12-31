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
    /// 兜底清理：命令行里含有这段文字的进程在结束时一并杀掉（必须是这台实例独有的，如它的临时配置路径）
    also_kill: Option<String>,
    /// 先用这个信号请它自己退出（如 "INT"），几秒内不退再强杀。强杀的进程来不及释放系统级资源
    stop_signal: Option<&'static str>,
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(sig) = self.stop_signal {
            let _ = Command::new("kill").args([&format!("-{sig}"), &self.child.id().to_string()]).stdout(Stdio::null()).stderr(Stdio::null()).status();
            for _ in 0..100 {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        // 有的服务会自己再分出子进程（见 clickhouse()）：只杀我们启动的那个，子进程会变成孤儿一直占着内存
        if let Some(pattern) = &self.also_kill {
            // `--`：后面是匹配内容，不是选项
            let _ = Command::new("pkill").args(["-KILL", "-f", "--", pattern]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    }
}

/// 命令行里含有 `pattern` 的进程数
fn count_processes(pattern: &str) -> usize {
    let out = Command::new("pgrep").args(["-f", "--", pattern]).output().expect("需要 pgrep");
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).count()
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
    let s = Server { child, port, _dir: dir, also_kill: None, stop_signal: None };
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
    // PostgreSQL 启动时要占一个 System V 共享内存段，只有正常关闭才会释放；macOS 全系统只有 32 个名额。
    // 以前直接强杀，每跑一条用到它的测试就漏一个，漏满 32 个之后 initdb 就再也起不来。
    // SIGINT = 快速关闭：断开客户端、正常收尾、释放共享内存
    let s = Server { child, port, _dir: dir, also_kill: None, stop_signal: Some("INT") };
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
    // 这台实例独有的配置路径：既是启动参数，也是兜底清理时认它的依据
    let config_path = dir.path().join("config.xml").display().to_string();
    let child = Command::new(&bin)
        .args(["server"])
        .arg(format!("--config-file={config_path}"))
        // `clickhouse server` 默认会分出一个看门狗：我们启动的是看门狗，真正的服务是它的子进程。
        // 测试结束时只杀得到看门狗，服务进程就成了孤儿（每个占 300 多 MB，跑一次漏一个）。关掉看门狗，只留一个进程
        .env("CLICKHOUSE_WATCHDOG_ENABLE", "0")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    // 万一某个版本不认这个环境变量：按这台实例独有的配置路径兜底清理
    let s = Server { child, port: http, _dir: dir, also_kill: Some(config_path), stop_signal: None };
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
    mgr.put("c", Arc::new(Session::new(driver, None, protected, read_only, initial_schema).with_origin(spec.clone(), "127.0.0.1".into(), spec.port))).unwrap();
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
    // 界面（JS）存不准的大整数给字符串，每一位都在（原来给的是数字，到界面上变成 18446744073709552000）
    assert_eq!(row[3], json!("18446744073709551615"));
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
    // 界面（JS）存不准的大整数给字符串，每一位都在
    assert_eq!(row[3], json!("9223372036854775807"));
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
    // 界面（JS）存不准的大整数给字符串，每一位都在
    assert_eq!(row[3], json!("9223372036854775807"));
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
    m.put("c", Arc::new(Session::new(driver, None, false, false, None).with_origin(spec.clone(), spec.host.clone(), spec.port))).unwrap();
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

#[tokio::test]
#[ignore]
async fn test_connection_probe_reports_version_or_reason() {
    use crate::conntest::probe_db;
    let srv = mysqld();
    let ok = spec(ConnectionKind::Mysql, srv.port, "root", None, None);
    let msg = probe_db(&ok, "127.0.0.1", srv.port, false).await.unwrap();
    assert!(msg.starts_with("连接成功：MySQL ") || msg.starts_with("连接成功：MariaDB "), "{msg}");
    // 密码错 / 库不存在 / 端口没人听：都要报错，并且说得出原因
    let bad = spec(ConnectionKind::Mysql, srv.port, "root", Some("wrong"), None);
    let e = probe_db(&bad, "127.0.0.1", srv.port, false).await.unwrap_err();
    assert!(!e.to_string().is_empty(), "{e}");
    let nodb = spec(ConnectionKind::Mysql, srv.port, "root", None, Some("no_such_db"));
    assert!(probe_db(&nodb, "127.0.0.1", srv.port, false).await.is_err());
    let closed = free_port();
    assert!(probe_db(&spec(ConnectionKind::Mysql, closed, "root", None, None), "127.0.0.1", closed, false).await.is_err());
    // 测完不留连接：服务器上只剩查询用的这一条
    let (m, id) = session(&ok, false, false).await;
    let r = m.query(id, "SELECT COUNT(*) FROM information_schema.processlist WHERE user = 'root'".into(), None, false).await.unwrap();
    assert_eq!(cell_str(&r[0].rows[0][0]), "1", "测试连接用过的连接应已关闭");
}

// ---------------- 导出 / 导入 ----------------

use super::transfer::{CsvOptions, ExportOptions, Format, ImportOptions, parse_csv};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

fn export_opts(format: Format) -> ExportOptions {
    ExportOptions { format, bom: false, include_ddl: true }
}

/// 导出 → 再导入的往返，三种带事务的库共用。调用方已建好：
/// big(id 主键, name, amount)：12,345 行（跨 3 页，走键集翻页）；nokey(a, b)：7 行（没有键，走 OFFSET）；dst：和 big 同结构的空表。
async fn transfer_scenario(m: &DbManager, ro: &DbManager, prod: &DbManager, schema: &str) {
    let id = "c".to_string();
    let sc = schema.to_string();
    let dir = tempfile::tempdir().unwrap();
    let never = AtomicBool::new(false);
    let seen = AtomicU64::new(0);
    let progress = |n: u64| seen.store(n, Ordering::Relaxed);
    let count = |t: &'static str| {
        let (id, sc) = (id.clone(), sc.clone());
        async move {
            let r = m.query(id, format!("SELECT COUNT(*) FROM {sc}.{t}"), None, false).await.unwrap();
            cell_str(&r[0].rows[0][0]).parse::<u64>().unwrap()
        }
    };

    // 整表导出 CSV：行数对、顺序按主键、首尾行正确、进度回调到了总数
    let csv = dir.path().join("big.csv");
    let out = m.export_table(id.clone(), sc.clone(), "big".into(), None, vec![], csv.to_str().unwrap().into(), export_opts(Format::Csv), &never, &progress).await.unwrap();
    assert_eq!((out.rows, seen.load(Ordering::Relaxed)), (12_345, 12_345));
    let rows = parse_csv(&std::fs::read_to_string(&csv).unwrap(), ',').unwrap();
    assert_eq!(rows.len(), 12_346);
    assert_eq!(rows[0], ["id", "name", "amount"]);
    assert_eq!((rows[1][0].as_str(), rows[1][1].as_str()), ("1", "n1, \"q\""));
    assert_eq!(rows[12_345][0], "12345");
    // 没有重复、没有遗漏（键集翻页的页边界）
    let ids: Vec<u64> = rows[1..].iter().map(|r| r[0].parse().unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[1] == w[0] + 1), "导出的 id 应连续递增");
    // 第 3 行 amount 是 NULL → 空
    assert_eq!(rows[3][2], "");

    // 带筛选 + 排序（走 OFFSET 翻页）
    let f = dir.path().join("filtered.csv");
    let out = m
        .export_table(
            id.clone(),
            sc.clone(),
            "big".into(),
            Some(Sort { column: "id".into(), desc: true }),
            vec![Filter { column: "id".into(), op: "<=".into(), value: Some("6000".into()) }],
            f.to_str().unwrap().into(),
            export_opts(Format::Csv),
            &never,
            &progress,
        )
        .await
        .unwrap();
    assert_eq!(out.rows, 6000);
    let rows = parse_csv(&std::fs::read_to_string(&f).unwrap(), ',').unwrap();
    assert_eq!((rows[1][0].as_str(), rows[6000][0].as_str()), ("6000", "1"));

    // 没有键的表
    let f = dir.path().join("nokey.csv");
    assert_eq!(m.export_table(id.clone(), sc.clone(), "nokey".into(), None, vec![], f.to_str().unwrap().into(), export_opts(Format::Csv), &never, &progress).await.unwrap().rows, 7);

    // Excel：真的能解开，行数对
    let x = dir.path().join("big.xlsx");
    let out = m.export_table(id.clone(), sc.clone(), "big".into(), None, vec![], x.to_str().unwrap().into(), export_opts(Format::Xlsx), &never, &progress).await.unwrap();
    assert_eq!(out.rows, 12_345);
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&x).unwrap()).unwrap();
    let mut sheet = String::new();
    std::io::Read::read_to_string(&mut zip.by_name("xl/worksheets/sheet1.xml").unwrap(), &mut sheet).unwrap();
    assert_eq!(sheet.matches("<row ").count(), 12_346);
    assert!(sheet.contains(r#"<row r="12346"><c r="A12346"><v>12345</v></c>"#), "最后一行不对");

    // SQL：带建表语句；把 INSERT 改个表名在同一个库里重放，数据逐行一致
    let q = dir.path().join("big.sql");
    m.export_table(id.clone(), sc.clone(), "big".into(), None, vec![], q.to_str().unwrap().into(), export_opts(Format::Sql), &never, &progress).await.unwrap();
    let text = std::fs::read_to_string(&q).unwrap();
    assert!(text.to_ascii_uppercase().contains("CREATE TABLE"), "应带建表语句");
    let inserts: Vec<&str> = text.lines().filter(|l| l.starts_with("INSERT INTO ")).collect();
    assert_eq!(inserts.len(), 12_345);
    let replay = inserts[..300].join("\n").replace("INSERT INTO `big`", "INSERT INTO `dst`").replace("INSERT INTO \"big\"", "INSERT INTO \"dst\"");
    let replay = if schema == "main" { replay } else { format!("{}{replay}", if schema == "tr" && text.contains('`') { "USE tr;\n" } else { "SET search_path TO tr;\n" }) };
    let r = m.query(id.clone(), replay, None, false).await.unwrap();
    assert!(r.iter().all(|s| s.error.is_none()), "{:?}", r.iter().find_map(|s| s.error.clone()));
    let diff = m.query(id.clone(), format!("SELECT COUNT(*) FROM {sc}.dst d JOIN {sc}.big b ON b.id = d.id WHERE b.name = d.name AND (b.amount = d.amount OR (b.amount IS NULL AND d.amount IS NULL))"), None, false).await.unwrap();
    assert_eq!(cell_str(&diff[0].rows[0][0]), "300", "重放出来的数据应和原表逐行一致");
    m.query(id.clone(), format!("DELETE FROM {sc}.dst WHERE id > 0"), None, false).await.unwrap();

    // 取消：不留任何文件
    let stop = AtomicBool::new(true);
    let c = dir.path().join("cancel.csv");
    let e = m.export_table(id.clone(), sc.clone(), "big".into(), None, vec![], c.to_str().unwrap().into(), export_opts(Format::Csv), &stop, &progress).await.unwrap_err();
    assert!(matches!(e, AppError::Cancelled), "{e}");
    assert!(!c.exists() && !dir.path().join("cancel.csv.qimen-part").exists());
    // 表不存在：报错，也不留文件
    assert!(m.export_table(id.clone(), sc.clone(), "no_such".into(), None, vec![], c.to_str().unwrap().into(), export_opts(Format::Csv), &never, &progress).await.is_err());
    assert!(!c.exists() && !dir.path().join("cancel.csv.qimen-part").exists());

    // 查询结果导出
    let r = m.query(id.clone(), format!("SELECT id, name FROM {sc}.big WHERE id <= 3 ORDER BY id"), None, false).await.unwrap();
    let f = dir.path().join("result.csv");
    let out = m.export_rows(id.clone(), "result".into(), r[0].columns.clone(), r[0].rows.clone(), f.to_str().unwrap().into(), export_opts(Format::Csv)).await.unwrap();
    assert_eq!(out.rows, 3);

    // 导入：把刚导出的 CSV 导进 dst，整表一致
    let all = |mapping: Vec<Option<&str>>| ImportOptions { csv: CsvOptions { header: true, ..Default::default() }, mapping: mapping.into_iter().map(|c| c.map(str::to_string)).collect(), empty_as_null: true };
    let map3 = || all(vec![Some("id"), Some("name"), Some("amount")]);
    seen.store(0, Ordering::Relaxed);
    let out = m.import_csv(id.clone(), sc.clone(), "dst".into(), csv.to_str().unwrap().into(), map3(), false, &never, &progress).await.unwrap();
    assert_eq!((out.rows, seen.load(Ordering::Relaxed), count("dst").await), (12_345, 12_345, 12_345));
    let same = m.query(id.clone(), format!("SELECT COUNT(*) FROM {sc}.dst d JOIN {sc}.big b ON b.id = d.id WHERE b.name = d.name AND (b.amount = d.amount OR (b.amount IS NULL AND d.amount IS NULL))"), None, false).await.unwrap();
    assert_eq!(cell_str(&same[0].rows[0][0]), "12345", "导入的数据应和原表逐行一致");

    // 再导一次：主键冲突 → 整批回滚，表里还是原来那些
    let e = m.import_csv(id.clone(), sc.clone(), "dst".into(), csv.to_str().unwrap().into(), map3(), false, &never, &progress).await.unwrap_err();
    assert!(matches!(e, AppError::Sql(ref t) if t.contains("第 1–1000 行") && t.contains("已全部回滚")), "{e}");
    assert_eq!(count("dst").await, 12_345);

    // 中途才出错（前面几批已经执行）：同样一行不留
    m.query(id.clone(), format!("DELETE FROM {sc}.dst WHERE id > 0"), None, false).await.unwrap();
    let bad = dir.path().join("bad.csv");
    let mut body = String::from("id,name,amount\n");
    for i in 1..=450 {
        body.push_str(&format!("{i},x{i},1\n"));
    }
    body.push_str("9,dup,1\n");
    std::fs::write(&bad, body).unwrap();
    let e = m.import_csv(id.clone(), sc.clone(), "dst".into(), bad.to_str().unwrap().into(), map3(), false, &never, &progress).await.unwrap_err();
    assert!(matches!(e, AppError::Sql(ref t) if t.contains("第 1–451 行") && t.contains("已全部回滚")), "{e}");
    assert_eq!(count("dst").await, 0, "这一批也应回滚");

    // 只导部分列、GBK 编码、分号分隔、空当 NULL
    let gbk = dir.path().join("gbk.csv");
    let (bytes, _, _) = encoding_rs::GBK.encode("编号;忽略;名称\n1;x;甲 乙\n2;y;\n");
    std::fs::write(&gbk, bytes).unwrap();
    let out = m.import_csv(id.clone(), sc.clone(), "dst".into(), gbk.to_str().unwrap().into(), all(vec![Some("id"), None, Some("name")]), false, &never, &progress).await;
    // name 是 NOT NULL：第 2 行的空名称应被拒绝并回滚
    assert!(out.is_err());
    assert_eq!(count("dst").await, 0);
    let mut o = all(vec![Some("id"), None, Some("name")]);
    o.empty_as_null = false;
    assert_eq!(m.import_csv(id.clone(), sc.clone(), "dst".into(), gbk.to_str().unwrap().into(), o, false, &never, &progress).await.unwrap().rows, 2);
    let r = m.query(id.clone(), format!("SELECT name, amount FROM {sc}.dst ORDER BY id"), None, false).await.unwrap();
    assert_eq!((cell_str(&r[0].rows[0][0]), r[0].rows[0][1].is_null(), cell_str(&r[0].rows[1][0])), ("甲 乙".to_string(), true, String::new()));

    // 取消：回滚
    let e = m.import_csv(id.clone(), sc.clone(), "dst".into(), bad.to_str().unwrap().into(), map3(), false, &stop, &progress).await.unwrap_err();
    assert!(matches!(e, AppError::Cancelled), "{e}");
    assert_eq!(count("dst").await, 2);

    // 文件里有按这个编码解不出来的字节（GBK 的文件末尾断了半个字 / 选错了编码）：不导入，说清原因。
    // 原来悄悄换成 � 照样导进去——表里存进去的就是乱码
    let half = dir.path().join("half.csv");
    let (bytes, _, _) = encoding_rs::GBK.encode("编号;忽略;名称\n7;x;丙\n8;y;丁");
    std::fs::write(&half, [&bytes[..], &[0x81]].concat()).unwrap();
    let mut o = all(vec![Some("id"), None, Some("name")]);
    o.empty_as_null = false;
    let e = m.import_csv(id.clone(), sc.clone(), "dst".into(), half.to_str().unwrap().into(), o.clone(), false, &never, &progress).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(ref t) if t.contains("按「GBK」解不出来的字节") && t.contains("没有导入")), "{e}");
    o.csv.encoding = Some("utf-8".into());
    let e = m.import_csv(id.clone(), sc.clone(), "dst".into(), gbk.to_str().unwrap().into(), o, false, &never, &progress).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(ref t) if t.contains("按「utf-8」解不出来的字节")), "{e}");
    assert_eq!(count("dst").await, 2, "读不通的文件一行都不应该导进去");

    // 只读拒绝；生产要确认
    let e = ro.import_csv(id.clone(), sc.clone(), "dst".into(), gbk.to_str().unwrap().into(), map3(), true, &never, &progress).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(ref t) if t.contains("只读")), "{e}");
    let e = prod.import_csv(id.clone(), sc.clone(), "dst".into(), gbk.to_str().unwrap().into(), map3(), false, &never, &progress).await.unwrap_err();
    assert!(matches!(e, AppError::NeedsConfirm(ref t) if t.contains("2 行")), "{e}");
    assert_eq!(count("dst").await, 2);
    // 只读连接可以导出
    assert!(ro.export_table(id.clone(), sc.clone(), "nokey".into(), None, vec![], dir.path().join("ro.csv").to_str().unwrap().into(), export_opts(Format::Csv), &never, &progress).await.is_ok());
}

#[tokio::test]
#[ignore]
async fn mysql_export_import() {
    let srv = mysqld();
    let sp = spec(ConnectionKind::Mysql, srv.port, "root", None, None);
    let (m, id) = session(&sp, false, false).await;
    let setup = r#"
        CREATE DATABASE tr; USE tr;
        CREATE TABLE big (id INT PRIMARY KEY, name VARCHAR(64) NOT NULL, amount DECIMAL(12,2) NULL);
        CREATE TABLE dst (id INT PRIMARY KEY, name VARCHAR(64) NOT NULL, amount DECIMAL(12,2) NULL);
        CREATE TABLE nokey (a INT, b VARCHAR(8));
        SET SESSION cte_max_recursion_depth = 20000;
        INSERT INTO big WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 12345)
          SELECT i, CONCAT('n', i, ', "q"'), IF(i = 3, NULL, i * 1.5) FROM s;
        INSERT INTO nokey VALUES (1,'a'),(2,'b'),(3,'c'),(4,'d'),(5,'e'),(6,'f'),(7,'g');
    "#;
    let sets = m.query(id, setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    let (ro, _) = session(&sp, false, true).await;
    let (prod, _) = session(&sp, true, false).await;
    transfer_scenario(&m, &ro, &prod, "tr").await;
}

#[tokio::test]
#[ignore]
async fn postgres_export_import() {
    let srv = postgres();
    let sp = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    let (m, id) = session(&sp, false, false).await;
    let setup = r#"
        CREATE SCHEMA tr;
        CREATE TABLE tr.big (id int PRIMARY KEY, name varchar(64) NOT NULL, amount numeric(12,2));
        CREATE TABLE tr.dst (id int PRIMARY KEY, name varchar(64) NOT NULL, amount numeric(12,2));
        CREATE TABLE tr.nokey (a int, b varchar(8));
        INSERT INTO tr.big SELECT i, 'n' || i || ', "q"', CASE WHEN i = 3 THEN NULL ELSE i * 1.5 END FROM generate_series(1, 12345) AS i;
        INSERT INTO tr.nokey VALUES (1,'a'),(2,'b'),(3,'c'),(4,'d'),(5,'e'),(6,'f'),(7,'g');
    "#;
    let sets = m.query(id, setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    let (ro, _) = session(&sp, false, true).await;
    let (prod, _) = session(&sp, true, false).await;
    transfer_scenario(&m, &ro, &prod, "tr").await;
}

#[tokio::test]
#[ignore]
async fn sqlite_export_import() {
    let (_dir, path) = sqlite_temp();
    let sp = spec(ConnectionKind::Sqlite, 0, "", None, Some(&path));
    let (m, id) = session(&sp, false, false).await;
    let setup = r#"
        CREATE TABLE big (id INTEGER PRIMARY KEY, name TEXT NOT NULL, amount NUMERIC);
        CREATE TABLE dst (id INTEGER PRIMARY KEY, name TEXT NOT NULL, amount NUMERIC);
        CREATE TABLE nokey (a INTEGER, b TEXT);
        INSERT INTO big WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 12345)
          SELECT i, 'n' || i || ', "q"', CASE WHEN i = 3 THEN NULL ELSE i * 1.5 END FROM s;
        INSERT INTO nokey VALUES (1,'a'),(2,'b'),(3,'c'),(4,'d'),(5,'e'),(6,'f'),(7,'g');
    "#;
    let sets = m.query(id, setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    let (ro, _) = session(&sp, false, true).await;
    let (prod, _) = session(&sp, true, false).await;
    transfer_scenario(&m, &ro, &prod, "main").await;
}

#[tokio::test]
#[ignore]
async fn clickhouse_export_import_without_transactions() {
    let srv = clickhouse();
    let (m, id) = session(&spec(ConnectionKind::ClickHouse, srv.port, "default", None, None), false, false).await;
    let setup = "CREATE DATABASE tr; \
        CREATE TABLE tr.big (id UInt32, name String, tags Array(String)) ENGINE = MergeTree ORDER BY id; \
        CREATE TABLE tr.dst (id UInt32, name String) ENGINE = MergeTree ORDER BY id; \
        INSERT INTO tr.big SELECT number + 1, concat('n', toString(number + 1)), ['a', 'b'] FROM numbers(12345)";
    let sets = m.query(id.clone(), setup.into(), None, false).await.unwrap();
    assert!(sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().filter_map(|s| s.error.clone()).collect::<Vec<_>>());
    let dir = tempfile::tempdir().unwrap();
    let never = AtomicBool::new(false);
    let progress = |_: u64| {};
    // ClickHouse 没有唯一键：走 OFFSET 翻页；数组列按 JSON 文本
    let csv = dir.path().join("big.csv");
    let out = m.export_table(id.clone(), "tr".into(), "big".into(), Some(Sort { column: "id".into(), desc: false }), vec![], csv.to_str().unwrap().into(), export_opts(Format::Csv), &never, &progress).await.unwrap();
    assert_eq!(out.rows, 12_345);
    let rows = parse_csv(&std::fs::read_to_string(&csv).unwrap(), ',').unwrap();
    assert_eq!((rows.len(), rows[1][2].as_str(), rows[12_345][0].as_str()), (12_346, "[\"a\",\"b\"]", "12345"));
    let o = ImportOptions { csv: CsvOptions { header: true, ..Default::default() }, mapping: vec![Some("id".into()), Some("name".into()), None], empty_as_null: true };
    assert_eq!(m.import_csv(id.clone(), "tr".into(), "dst".into(), csv.to_str().unwrap().into(), o.clone(), false, &never, &progress).await.unwrap().rows, 12_345);
    let r = m.query(id.clone(), "SELECT count(), sum(id) FROM tr.dst".into(), None, false).await.unwrap();
    assert_eq!((cell_str(&r[0].rows[0][0]), cell_str(&r[0].rows[0][1])), ("12345".to_string(), (12_345u64 * 12_346 / 2).to_string()));
    // 没有事务：中途失败时前面的批次已经生效，报错里要说清楚有多少行
    let bad = dir.path().join("bad.csv");
    let mut body = String::from("id,name,x\n");
    // 一批 1000 行：第一排放得进去，第二排（1001–1200）里有一行不对
    (1..=1199).for_each(|i| body.push_str(&format!("{i},n,\n")));
    body.push_str("not-a-number,n,\n");
    std::fs::write(&bad, body).unwrap();
    let e = m.import_csv(id.clone(), "tr".into(), "dst".into(), bad.to_str().unwrap().into(), o, false, &never, &progress).await.unwrap_err();
    assert!(matches!(e, AppError::Sql(ref t) if t.contains("第 1001–1200 行") && t.contains("前 1000 行已经导入")), "{e}");
}

// ---------------- 表设计器 ----------------

use super::design::{ColumnDef, DefaultChange, DesignOp, IndexDef, TableDef};

fn cdef(name: &str, ty: &str) -> ColumnDef {
    ColumnDef { name: name.into(), type_name: ty.into(), nullable: true, default: None, comment: None, primary: false, auto_increment: false }
}
fn alter(name: &str) -> (String, Option<String>, Option<bool>, Option<DefaultChange>, Option<String>) {
    (name.to_string(), None, None, None, None)
}
fn alter_op(a: (String, Option<String>, Option<bool>, Option<DefaultChange>, Option<String>)) -> DesignOp {
    DesignOp::AlterColumn { name: a.0, type_name: a.1, nullable: a.2, default: a.3, comment: a.4 }
}

#[tokio::test]
#[ignore]
async fn mysql_table_designer() {
    let srv = mysqld();
    let sp = spec(ConnectionKind::Mysql, srv.port, "root", None, None);
    let (m, id) = session(&sp, false, false).await;
    let (sc, t) = ("dz".to_string(), "items".to_string());
    m.query(id.clone(), "CREATE DATABASE dz DEFAULT CHARACTER SET utf8mb4; USE dz".into(), None, false).await.unwrap();

    // 新建表：自增主键、注释、默认值、唯一索引
    let def = TableDef {
        name: "items".into(),
        comment: Some("物品".into()),
        columns: vec![
            ColumnDef { primary: true, auto_increment: true, nullable: false, ..cdef("id", "int unsigned") },
            ColumnDef { nullable: false, comment: Some("名称 'x'".into()), ..cdef("name", "varchar(32)") },
            ColumnDef { default: Some("0.00".into()), ..cdef("price", "decimal(10,2)") },
            ColumnDef { default: Some("CURRENT_TIMESTAMP".into()), ..cdef("ts", "timestamp") },
        ],
        indexes: vec![IndexDef { name: "uq_name".into(), columns: vec!["name".into()], unique: true }],
    };
    let preview = m.create_table_preview(id.clone(), sc.clone(), def.clone()).await.unwrap();
    assert!(m.tables(id.clone(), sc.clone()).await.unwrap().is_empty(), "预览不建表");
    assert_eq!(m.create_table_apply(id.clone(), sc.clone(), def.clone(), false).await.unwrap(), preview);
    let tables = m.tables(id.clone(), sc.clone()).await.unwrap();
    assert_eq!((tables[0].name.as_str(), tables[0].comment.as_deref()), ("items", Some("物品")));
    let cols = m.columns(id.clone(), sc.clone(), t.clone()).await.unwrap();
    assert_eq!(cols.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.nullable)).collect::<Vec<_>>(), [("id", "int unsigned", false), ("name", "varchar(32)", false), ("price", "decimal(10,2)", true), ("ts", "timestamp", true)]);
    assert_eq!((cols[0].extra.as_deref(), cols[1].comment.as_deref(), cols[2].default.as_deref()), (Some("auto_increment"), Some("名称 'x'"), Some("0.00")));
    assert!(m.indexes(id.clone(), sc.clone(), t.clone()).await.unwrap().iter().any(|i| i.name == "uq_name" && i.unique));
    // 同名再建：报错
    assert!(m.create_table_apply(id.clone(), sc.clone(), def, false).await.is_err());

    // 准备一列带「非默认字符集 + ON UPDATE」的，验证改别的属性时它们不丢
    m.query(id.clone(), "ALTER TABLE items ADD COLUMN code varchar(16) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'a' COMMENT 'c1', ADD COLUMN upd timestamp NULL DEFAULT NULL ON UPDATE CURRENT_TIMESTAMP; INSERT INTO items (name, code) VALUES ('n1', 'x'), ('n2', 'y')".into(), None, false).await.unwrap();
    let show = || async { m.ddl(id.clone(), sc.clone(), t.clone()).await.unwrap() };

    let ops = vec![
        DesignOp::DropIndex { name: "uq_name".into() },
        // 自增主键改名：自增不能丢
        DesignOp::RenameColumn { name: "id".into(), to: "item_id".into() },
        // 只加长：字符集 / 排序规则 / 默认值 / 注释都要原样保留
        alter_op((.., Some("varchar(64)".to_string()), ..).pipe("code")),
        // 只改注释：ON UPDATE 不能丢
        alter_op((.., .., .., .., Some("更新时间".to_string())).pipe5("upd")),
        // 改名后接着改可空和默认值
        DesignOp::RenameColumn { name: "name".into(), to: "title".into() },
        DesignOp::AlterColumn { name: "title".into(), type_name: None, nullable: Some(true), default: Some(DefaultChange::Set { value: "'无题'".into() }), comment: Some("".into()) },
        DesignOp::AlterColumn { name: "price".into(), type_name: Some("decimal(12,4)".into()), nullable: Some(false), default: Some(DefaultChange::Drop), comment: None },
        DesignOp::DropColumn { name: "ts".into() },
        DesignOp::AddColumn { column: ColumnDef { nullable: false, default: Some("7".into()), comment: Some("分".into()), ..cdef("score", "int") } },
        DesignOp::AddIndex { name: "idx_ts".into(), columns: vec!["title".into(), "score".into()], unique: false },
    ];
    let preview = m.design_preview(id.clone(), sc.clone(), t.clone(), ops.clone()).await.unwrap();
    assert!(show().await.contains("`name`"), "预览不改表");
    assert_eq!(m.design_apply(id.clone(), sc.clone(), t.clone(), ops, false).await.unwrap(), preview);
    let ddl = show().await;
    assert!(ddl.contains("`item_id` int unsigned NOT NULL AUTO_INCREMENT"), "改名后自增应保留：\n{ddl}");
    assert!(ddl.contains("`code` varchar(64) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'a' COMMENT 'c1'"), "只改长度，其余属性应保留：\n{ddl}");
    assert!(ddl.contains("`upd` timestamp NULL DEFAULT NULL ON UPDATE CURRENT_TIMESTAMP COMMENT '更新时间'"), "ON UPDATE 应保留：\n{ddl}");
    assert!(ddl.contains("`title` varchar(32) DEFAULT '无题'") && !ddl.contains("名称"), "{ddl}");
    assert!(ddl.contains("`price` decimal(12,4) NOT NULL,"), "{ddl}");
    assert!(ddl.contains("`score` int NOT NULL DEFAULT '7' COMMENT '分'") && !ddl.contains("`ts`"), "{ddl}");
    assert!(ddl.contains("KEY `idx_ts` (`title`,`score`)") && !ddl.contains("uq_name"), "{ddl}");
    // 数据还在，自增还能用
    m.query(id.clone(), "INSERT INTO items (code, price) VALUES ('z', 1)".into(), None, false).await.unwrap();
    let r = m.query(id.clone(), "SELECT item_id, title, score FROM items ORDER BY item_id".into(), None, false).await.unwrap();
    assert_eq!(r[0].rows.iter().map(|x| (cell_str(&x[0]), cell_str(&x[1]), cell_str(&x[2]))).collect::<Vec<_>>(), [("1".into(), "n1".into(), "7".into()), ("2".into(), "n2".into(), "7".into()), ("3".to_string(), "无题".to_string(), "7".to_string())]);

    // MySQL 的结构修改不能回滚：第 2 条失败时第 1 条已经生效，报错里要说清楚
    let e = m
        .design_apply(id.clone(), sc.clone(), t.clone(), vec![DesignOp::AddColumn { column: cdef("extra1", "int") }, DesignOp::AddIndex { name: "idx_ts".into(), columns: vec!["score".into()], unique: false }], false)
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Sql(ref x) if x.contains("第 2 条") && x.contains("前 1 条已经生效")), "{e}");
    assert!(show().await.contains("`extra1`"));

    // 只读拒绝；生产要确认
    let (ro, _) = session(&sp, false, true).await;
    assert!(ro.design_preview(id.clone(), sc.clone(), t.clone(), vec![DesignOp::DropColumn { name: "score".into() }]).await.unwrap_err().to_string().contains("只读"));
    let (prod, _) = session(&sp, true, false).await;
    let e = prod.design_apply(id.clone(), sc.clone(), t.clone(), vec![DesignOp::DropColumn { name: "score".into() }], false).await.unwrap_err();
    assert!(matches!(e, AppError::NeedsConfirm(_)), "{e}");
    assert!(show().await.contains("`score`"), "未确认不应执行");
    prod.design_apply(id.clone(), sc.clone(), t.clone(), vec![DesignOp::DropColumn { name: "score".into() }], true).await.unwrap();
    assert!(!show().await.contains("`score`"));
}

// 让上面的 alter_op 调用写得短一点：只填用到的那一项
trait AlterArgs {
    fn pipe(self, name: &str) -> (String, Option<String>, Option<bool>, Option<DefaultChange>, Option<String>);
}
impl AlterArgs for (std::ops::RangeFull, Option<String>, std::ops::RangeFull) {
    fn pipe(self, name: &str) -> (String, Option<String>, Option<bool>, Option<DefaultChange>, Option<String>) {
        let mut a = alter(name);
        a.1 = self.1;
        a
    }
}
trait AlterArgs5 {
    fn pipe5(self, name: &str) -> (String, Option<String>, Option<bool>, Option<DefaultChange>, Option<String>);
}
impl AlterArgs5 for (std::ops::RangeFull, std::ops::RangeFull, std::ops::RangeFull, std::ops::RangeFull, Option<String>) {
    fn pipe5(self, name: &str) -> (String, Option<String>, Option<bool>, Option<DefaultChange>, Option<String>) {
        let mut a = alter(name);
        a.4 = self.4;
        a
    }
}

#[tokio::test]
#[ignore]
async fn postgres_table_designer_is_transactional() {
    let srv = postgres();
    let sp = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    let (m, id) = session(&sp, false, false).await;
    let (sc, t) = ("dz".to_string(), "items".to_string());
    m.query(id.clone(), "CREATE SCHEMA dz".into(), None, false).await.unwrap();
    let def = TableDef {
        name: "items".into(),
        comment: Some("物品".into()),
        columns: vec![
            ColumnDef { primary: true, nullable: false, ..cdef("id", "bigserial") },
            ColumnDef { nullable: false, comment: Some("名称 'x'".into()), ..cdef("name", "varchar(32)") },
            ColumnDef { default: Some("0".into()), ..cdef("price", "numeric(10,2)") },
        ],
        indexes: vec![IndexDef { name: "uq_name".into(), columns: vec!["name".into()], unique: true }],
    };
    m.create_table_apply(id.clone(), sc.clone(), def, false).await.unwrap();
    let tables = m.tables(id.clone(), sc.clone()).await.unwrap();
    assert_eq!((tables[0].name.as_str(), tables[0].comment.as_deref()), ("items", Some("物品")));
    let cols = m.columns(id.clone(), sc.clone(), t.clone()).await.unwrap();
    assert_eq!((cols[1].comment.as_deref(), cols[1].nullable, cols[2].default.as_deref()), (Some("名称 'x'"), false, Some("0")));
    m.query(id.clone(), "INSERT INTO dz.items (name) VALUES ('n1'), ('n2')".into(), None, false).await.unwrap();

    let ops = vec![
        DesignOp::DropIndex { name: "uq_name".into() },
        DesignOp::RenameColumn { name: "name".into(), to: "title".into() },
        DesignOp::AlterColumn { name: "title".into(), type_name: Some("varchar(200)".into()), nullable: Some(true), default: Some(DefaultChange::Set { value: "'无题'".into() }), comment: Some("".into()) },
        DesignOp::AlterColumn { name: "price".into(), type_name: Some("numeric(12,4)".into()), nullable: Some(false), default: Some(DefaultChange::Drop), comment: Some("价".into()) },
        DesignOp::AddColumn { column: ColumnDef { nullable: false, default: Some("7".into()), comment: Some("分".into()), ..cdef("score", "int") } },
        DesignOp::AddIndex { name: "idx_ts".into(), columns: vec!["title".into(), "score".into()], unique: false },
    ];
    m.design_apply(id.clone(), sc.clone(), t.clone(), ops, false).await.unwrap();
    let cols = m.columns(id.clone(), sc.clone(), t.clone()).await.unwrap();
    let got: Vec<_> = cols.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.nullable, c.comment.as_deref())).collect();
    assert_eq!(got[1].0, "title");
    assert!(got[1].1.contains("200") && got[1].2 && got[1].3.is_none(), "{got:?}");
    assert!(got[2].1.contains("12,4") && !got[2].2 && got[2].3 == Some("价") && cols[2].default.is_none(), "{got:?}");
    assert_eq!((got[3].0, got[3].2, got[3].3, cols[3].default.as_deref()), ("score", false, Some("分"), Some("7")));
    let idx = m.indexes(id.clone(), sc.clone(), t.clone()).await.unwrap();
    assert!(idx.iter().any(|i| i.name == "idx_ts" && i.columns == ["title", "score"]) && !idx.iter().any(|i| i.name == "uq_name"), "{idx:?}");

    // 事务：第 2 条失败，第 1 条（加列）也不留；之后连接照常可用
    let before = m.columns(id.clone(), sc.clone(), t.clone()).await.unwrap();
    let e = m
        .design_apply(id.clone(), sc.clone(), t.clone(), vec![DesignOp::AddColumn { column: cdef("extra1", "int") }, DesignOp::AlterColumn { name: "title".into(), type_name: Some("int".into()), nullable: None, default: None, comment: None }], false)
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Sql(ref x) if x.contains("第 2 条") && x.contains("已回滚")), "{e}");
    assert_eq!(m.columns(id.clone(), sc.clone(), t.clone()).await.unwrap(), before, "失败后表结构不应有任何变化");
    assert_eq!(cell_str(&m.query(id.clone(), "SELECT COUNT(*) FROM dz.items".into(), None, false).await.unwrap()[0].rows[0][0]), "2");
}

#[tokio::test]
#[ignore]
async fn sqlite_table_designer() {
    let (_dir, path) = sqlite_temp();
    let (m, id) = session(&spec(ConnectionKind::Sqlite, 0, "", None, Some(&path)), false, false).await;
    let (sc, t) = ("main".to_string(), "items".to_string());
    let def = TableDef {
        name: "items".into(),
        comment: None,
        columns: vec![ColumnDef { primary: true, auto_increment: true, nullable: false, ..cdef("id", "INTEGER") }, ColumnDef { nullable: false, ..cdef("name", "TEXT") }, ColumnDef { default: Some("0".into()), ..cdef("price", "REAL") }],
        indexes: vec![IndexDef { name: "uq_name".into(), columns: vec!["name".into()], unique: true }],
    };
    m.create_table_apply(id.clone(), sc.clone(), def, false).await.unwrap();
    assert!(m.ddl(id.clone(), sc.clone(), t.clone()).await.unwrap().contains("PRIMARY KEY AUTOINCREMENT"));
    m.query(id.clone(), "INSERT INTO items (name) VALUES ('n1')".into(), None, false).await.unwrap();
    let ops = vec![
        DesignOp::DropIndex { name: "uq_name".into() },
        DesignOp::RenameColumn { name: "name".into(), to: "title".into() },
        DesignOp::DropColumn { name: "price".into() },
        DesignOp::AddColumn { column: ColumnDef { nullable: false, default: Some("7".into()), ..cdef("score", "INTEGER") } },
        DesignOp::AddIndex { name: "idx_ts".into(), columns: vec!["title".into(), "score".into()], unique: false },
    ];
    m.design_apply(id.clone(), sc.clone(), t.clone(), ops, false).await.unwrap();
    let cols = m.columns(id.clone(), sc.clone(), t.clone()).await.unwrap();
    assert_eq!(cols.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["id", "title", "score"]);
    let idx = m.indexes(id.clone(), sc.clone(), t.clone()).await.unwrap();
    assert!(idx.iter().any(|i| i.name == "idx_ts") && !idx.iter().any(|i| i.name == "uq_name"), "{idx:?}");
    let r = m.query(id.clone(), "SELECT id, title, score FROM items".into(), None, false).await.unwrap();
    assert_eq!((cell_str(&r[0].rows[0][1]), cell_str(&r[0].rows[0][2])), ("n1".to_string(), "7".to_string()));
    // 改类型：SQLite 做不到，直接说明，不动表
    let e = m.design_apply(id.clone(), sc.clone(), t.clone(), vec![DesignOp::AlterColumn { name: "title".into(), type_name: Some("INTEGER".into()), nullable: None, default: None, comment: None }], false).await.unwrap_err();
    assert!(e.to_string().contains("SQLite 不支持"), "{e}");
    // 事务：第 2 条失败时第 1 条也回滚
    let e = m.design_apply(id.clone(), sc.clone(), t.clone(), vec![DesignOp::AddColumn { column: cdef("extra1", "TEXT") }, DesignOp::AddIndex { name: "idx_ts".into(), columns: vec!["score".into()], unique: false }], false).await.unwrap_err();
    assert!(matches!(e, AppError::Sql(ref x) if x.contains("已回滚")), "{e}");
    assert_eq!(m.columns(id.clone(), sc.clone(), t.clone()).await.unwrap().len(), 3);
}

#[tokio::test]
#[ignore]
async fn clickhouse_table_designer() {
    let srv = clickhouse();
    let (m, id) = session(&spec(ConnectionKind::ClickHouse, srv.port, "default", None, None), false, false).await;
    let (sc, t) = ("dz".to_string(), "ev".to_string());
    m.query(id.clone(), "CREATE DATABASE dz".into(), None, false).await.unwrap();
    let def = TableDef {
        name: "ev".into(),
        comment: Some("事件".into()),
        columns: vec![ColumnDef { primary: true, ..cdef("id", "UInt64") }, ColumnDef { comment: Some("名称".into()), ..cdef("name", "String") }, ColumnDef { default: Some("0".into()), ..cdef("n", "UInt8") }],
        indexes: vec![],
    };
    m.create_table_apply(id.clone(), sc.clone(), def, false).await.unwrap();
    let tables = m.tables(id.clone(), sc.clone()).await.unwrap();
    assert_eq!((tables[0].engine.as_deref(), tables[0].comment.as_deref()), (Some("MergeTree"), Some("事件")));
    m.query(id.clone(), "INSERT INTO dz.ev (id, name) VALUES (1, 'a')".into(), None, false).await.unwrap();
    let ops = vec![
        DesignOp::RenameColumn { name: "name".into(), to: "title".into() },
        DesignOp::AlterColumn { name: "title".into(), type_name: Some("Nullable(String)".into()), nullable: None, default: None, comment: Some("标题 'x'".into()) },
        DesignOp::AlterColumn { name: "n".into(), type_name: Some("UInt32".into()), nullable: None, default: Some(DefaultChange::Set { value: "9".into() }), comment: None },
        DesignOp::AddColumn { column: ColumnDef { default: Some("'d'".into()), comment: Some("标".into()), ..cdef("tag", "String") } },
    ];
    m.design_apply(id.clone(), sc.clone(), t.clone(), ops, false).await.unwrap();
    let cols = m.columns(id.clone(), sc.clone(), t.clone()).await.unwrap();
    let got: Vec<_> = cols.iter().map(|c| (c.name.as_str(), c.type_name.as_str(), c.comment.as_deref())).collect();
    assert_eq!(got, [("id", "UInt64", None), ("title", "Nullable(String)", Some("标题 'x'")), ("n", "UInt32", None), ("tag", "String", Some("标"))]);
    assert!(cols[2].default.as_deref().is_some_and(|d| d.contains('9')), "{:?}", cols[2].default);
    m.design_apply(id.clone(), sc.clone(), t.clone(), vec![DesignOp::AlterColumn { name: "n".into(), type_name: None, nullable: None, default: Some(DefaultChange::Drop), comment: None }, DesignOp::DropColumn { name: "tag".into() }], false).await.unwrap();
    let cols = m.columns(id.clone(), sc.clone(), t.clone()).await.unwrap();
    assert_eq!((cols.len(), cols[2].default.clone()), (3, None));
    assert_eq!(cell_str(&m.query(id.clone(), "SELECT title FROM dz.ev".into(), None, false).await.unwrap()[0].rows[0][0]), "a");
    assert!(m.design_preview(id.clone(), sc.clone(), t.clone(), vec![DesignOp::AddIndex { name: "i".into(), columns: vec!["id".into()], unique: false }]).await.is_err());
}

/// 回归：测试用的 ClickHouse 结束后不能留下任何进程（以前每跑一条用到它的测试就漏一个服务进程）
#[tokio::test]
#[ignore]
async fn clickhouse_test_server_leaves_no_process_behind() {
    let srv = clickhouse();
    let pattern = srv.also_kill.clone().expect("clickhouse() 应登记兜底清理的特征");
    assert_eq!(count_processes(&pattern), 1, "关掉看门狗后应该只有一个进程");
    // 真的能用
    let (m, id) = session(&spec(ConnectionKind::ClickHouse, srv.port, "default", None, None), false, false).await;
    assert_eq!(m.server_info(&id).await.unwrap().product, "ClickHouse");
    drop(srv);
    assert_eq!(count_processes(&pattern), 0, "测试结束后不应残留 ClickHouse 进程");
}

/// 当前用户名下的 System V 共享内存段个数
fn shm_segments() -> usize {
    let out = Command::new("ipcs").arg("-m").output().expect("需要 ipcs");
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.starts_with("m ")).count()
}

/// 回归：测试用的 PostgreSQL 结束后要把共享内存段还回去（以前每次漏一个，漏满系统上限后 initdb 全部失败）
#[tokio::test]
#[ignore]
async fn postgres_test_server_releases_shared_memory() {
    let before = shm_segments();
    for _ in 0..3 {
        let srv = postgres();
        assert!(shm_segments() > before, "运行中的 PostgreSQL 应占着一个共享内存段（否则这条测试测不到东西）");
        // 带着一条没关的客户端连接去停它：快速关闭不应被客户端拖住
        let (m, id) = session(&spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres")), false, false).await;
        assert_eq!(m.server_info(&id).await.unwrap().product, "PostgreSQL");
        let started = std::time::Instant::now();
        drop(srv);
        assert!(started.elapsed() < Duration::from_secs(4), "停止用了 {:?}，应该是正常退出而不是等到超时强杀", started.elapsed());
    }
    assert_eq!(shm_segments(), before, "起停 3 次后共享内存段个数应和开始时一样");
}

// ---------------- 转储 SQL 文件 / 运行 SQL 文件 / 新建、删除库和表 ----------------
//
// 做法：建一个什么类型都有的库 → 转储 → 导进另一个库（或者删掉原来的再导回去）→ 逐表比对。
// 建库用的那段 SQL 本身也是经「运行 SQL 文件」跑进去的。另外拿官方的 mysqldump / pg_dump 导出的文件来试导入。

use std::sync::atomic::Ordering as AtomicOrdering;

use super::JobProgress;
use super::dump::{Content, DumpOptions};
use super::manage::{DatabaseDef, TableOp};
use super::sqlfile::{RunFileOptions, RunFileSummary};

fn quiet(_: JobProgress) {}

async fn sql_ok(m: &DbManager, sql: &str) {
    let sets = m.query("c".into(), sql.into(), Some(10_000), true).await.unwrap();
    for s in &sets {
        assert!(s.error.is_none(), "{}：{:?}", s.statement, s.error);
    }
}

async fn sql_err(m: &DbManager, sql: &str) -> String {
    let sets = m.query("c".into(), sql.into(), Some(10), true).await.unwrap();
    sets.last().and_then(|s| s.error.clone()).unwrap_or_else(|| panic!("本该出错：{sql}"))
}

async fn rows_of(m: &DbManager, sql: &str) -> Vec<Vec<serde_json::Value>> {
    let mut sets = m.query("c".into(), sql.into(), Some(10_000), true).await.unwrap();
    let s = sets.pop().unwrap();
    assert!(s.error.is_none(), "{sql}：{:?}", s.error);
    assert!(!s.truncated, "{sql} 的结果被截断了");
    s.rows
}

async fn one(m: &DbManager, sql: &str) -> String {
    cell_str(&rows_of(m, sql).await[0][0])
}

async fn run_file(m: &DbManager, path: &std::path::Path, schema: Option<&str>, keep_going: bool) -> RunFileSummary {
    let never = AtomicBool::new(false);
    m.run_sql_file("c".into(), path.to_str().unwrap().into(), RunFileOptions { schema: schema.map(str::to_string), continue_on_error: keep_going }, true, &never, &quiet).await.unwrap()
}

async fn run_clean(m: &DbManager, path: &std::path::Path, schema: Option<&str>) -> RunFileSummary {
    let s = run_file(m, path, schema, false).await;
    assert!(s.failed == 0 && !s.stopped && !s.cancelled, "{}：{:#?}", path.display(), s.errors);
    s
}

async fn dump_to(m: &DbManager, schema: &str, path: &std::path::Path, opts: DumpOptions) -> super::dump::DumpSummary {
    let never = AtomicBool::new(false);
    let s = m.dump("c".into(), schema.into(), path.to_str().unwrap().into(), opts, &never, &quiet).await.unwrap();
    assert!(path.exists() && !path.with_file_name(format!("{}.qimen-part", path.file_name().unwrap().to_str().unwrap())).exists());
    s
}

const MYSQL_SETUP: &str = r#"-- 建一个什么都有的库
CREATE DATABASE src CHARACTER SET utf8mb4;
USE src;
SET time_zone = '+08:00';
CREATE TABLE z_parent (id INT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY, name VARCHAR(64) NOT NULL COMMENT '名称; 带分号') ENGINE=InnoDB;
# 子表的名字排在父表前面：导回去时外键检查得是关着的
CREATE TABLE a_child (
  id BIGINT NOT NULL AUTO_INCREMENT PRIMARY KEY,
  parent_id INT UNSIGNED NOT NULL,
  price DECIMAL(12,2) NULL,
  big BIGINT UNSIGNED NULL,
  ratio DOUBLE NULL,
  flags BIT(8) NULL,
  raw VARBINARY(16) NULL,
  note TEXT NULL,
  doc JSON NULL,
  born DATE NULL,
  seen DATETIME(3) NULL,
  ts TIMESTAMP NULL,
  dur TIME NULL,
  tag ENUM('a','b') NULL,
  tags SET('x','y','z') NULL,
  doubled DECIMAL(14,2) AS (price * 2) STORED,
  label VARCHAR(80) AS (CONCAT('#', parent_id)) VIRTUAL,
  CONSTRAINT fk_parent FOREIGN KEY (parent_id) REFERENCES z_parent (id)
);
CREATE TABLE pairs (a INT NOT NULL, b INT NOT NULL, v VARCHAR(32), PRIMARY KEY (a, b));
CREATE TABLE nokey (x INT, y VARCHAR(8));
CREATE TABLE audit (id INT AUTO_INCREMENT PRIMARY KEY, msg VARCHAR(200));
CREATE TABLE zero (id INT NOT NULL AUTO_INCREMENT PRIMARY KEY, v INT);
SET SESSION sql_mode = CONCAT(@@sql_mode, ',NO_AUTO_VALUE_ON_ZERO');
INSERT INTO zero VALUES (0, 10), (5, 50);
INSERT INTO z_parent (id, name) VALUES (1, '甲'), (2, 'it''s "乙"; \\ back');
INSERT INTO a_child (id, parent_id, price, big, ratio, flags, raw, note, doc, born, seen, ts, dur, tag, tags) VALUES
 (1, 1, 12.50, 18446744073709551615, 1.5e100, b'10100101', X'00FF10', 'line1\nline2\r\n\ttab ''q'' "dq" \\ back \0 nul 😀 中文;', '{"k": [1, "二"]}', '2024-02-29', '2024-02-29 23:59:59.123', '2024-06-01 08:00:00', '-12:30:45', 'b', 'x,z'),
 (2, 2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL),
 (3, 1, -0.01, 0, 0.1, b'0', '', '', '[]', '1000-01-01', '1000-01-01 00:00:00.000', '1970-01-02 00:00:01', '838:59:59', 'a', '');
SET SESSION cte_max_recursion_depth = 5000;
INSERT INTO pairs WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1300) SELECT i DIV 7, i, CONCAT('v', i) FROM s;
INSERT INTO nokey VALUES (1,'a'),(1,'a'),(NULL,NULL);
CREATE VIEW v_b AS SELECT id, name FROM z_parent;
/* v_a 依赖 v_b，名字却排在前面 */
CREATE VIEW v_a AS SELECT b.id, b.name, COUNT(c.id) AS kids FROM v_b b LEFT JOIN a_child c ON c.parent_id = b.id GROUP BY b.id, b.name;
DELIMITER ;;
CREATE FUNCTION f_double(x INT) RETURNS INT DETERMINISTIC BEGIN DECLARE r INT; SET r = x * 2; RETURN r; END;;
CREATE PROCEDURE p_note(IN t VARCHAR(50)) BEGIN
  -- 正文里的注释和分号都要原样留着
  INSERT INTO audit (msg) VALUES (CONCAT('proc; ', t));
END;;
CREATE TRIGGER trg_parent AFTER INSERT ON z_parent FOR EACH ROW BEGIN INSERT INTO audit (msg) VALUES (CONCAT('new parent ', NEW.name)); END;;
CREATE EVENT ev_clean ON SCHEDULE EVERY 1 DAY STARTS '2030-01-01 03:00:00' DISABLE DO BEGIN DELETE FROM audit WHERE id < 0; END;;
DELIMITER ;
"#;

const MYSQL_TABLES: [&str; 6] = ["a_child", "audit", "nokey", "pairs", "z_parent", "zero"];

async fn mysql_same(m: &DbManager, a: &str, b: &str) {
    for t in MYSQL_TABLES {
        let order = if t == "nokey" { "x, y" } else { "1, 2" };
        let (ra, rb) = (rows_of(m, &format!("SELECT * FROM {a}.{t} ORDER BY {order}")).await, rows_of(m, &format!("SELECT * FROM {b}.{t} ORDER BY {order}")).await);
        assert_eq!(ra, rb, "{a}.{t} 和 {b}.{t} 的数据不一样");
        let (da, db) = (rows_of(m, &format!("SHOW CREATE TABLE {a}.{t}")).await, rows_of(m, &format!("SHOW CREATE TABLE {b}.{t}")).await);
        assert_eq!(da[0][1], db[0][1], "{t} 的结构不一样");
    }
    for v in ["v_a", "v_b"] {
        assert_eq!(rows_of(m, &format!("SELECT * FROM {a}.{v} ORDER BY 1")).await, rows_of(m, &format!("SELECT * FROM {b}.{v} ORDER BY 1")).await, "{v}");
    }
}

#[tokio::test]
#[ignore]
async fn mysql_dump_and_run_sql_file() {
    let srv = mysqld();
    let sp = spec(ConnectionKind::Mysql, srv.port, "root", None, None);
    let (m, id) = session(&sp, false, false).await;
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    std::fs::write(file("setup.sql"), MYSQL_SETUP).unwrap();
    let setup = run_clean(&m, &file("setup.sql"), None).await;
    assert_eq!(setup.encoding, "UTF-8");
    assert_eq!(rows_of(&m, "SELECT COUNT(*) FROM src.pairs").await[0][0], json!(1300));
    assert_eq!(one(&m, "SELECT ROUTINE_DEFINITION FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = 'src' AND ROUTINE_NAME = 'p_note'").await.matches("-- 正文里的注释").count(), 1, "存储过程正文里的注释被吃掉了");
    let mode_before = one(&m, "SELECT @@sql_mode").await;
    // 给这个会话设一个不是默认的时区：后面要核对转储、导入之后它没有被改掉
    // （setup.sql 里也有一句 SET time_zone，那只管运行文件用的那条连接）
    assert_eq!(one(&m, "SELECT @@session.time_zone").await, "SYSTEM", "文件里的 SET 不该留在这个会话上");
    sql_ok(&m, "SET time_zone = '+08:00'").await;

    // ---- 整库转储 ----
    let sum = dump_to(&m, "src", &file("src.sql"), DumpOptions::default()).await;
    assert_eq!((sum.tables, sum.views, sum.routines, sum.rows), (6, 2, 4, 1310), "{sum:?}");
    assert!(sum.notes.is_empty(), "{:?}", sum.notes);
    let text = std::fs::read_to_string(file("src.sql")).unwrap();
    assert!(text.contains("DROP TABLE IF EXISTS `a_child`;") && text.contains("DELIMITER ;;") && text.contains("SET FOREIGN_KEY_CHECKS = @OLD_FOREIGN_KEY_CHECKS;"), "{}", &text[..400]);
    assert_eq!(text.matches("INSERT INTO `pairs` (`a`, `b`, `v`) VALUES").count(), 3, "1300 行应该拼成 3 条 INSERT");
    assert!(!text.contains("DEFINER=`root`") && !text.contains("`src`."), "DEFINER 和原库名不该留在文件里");
    assert!(text.contains("INSERT INTO `a_child` (`id`, `parent_id`") && !text.contains("`doubled`, `label`) VALUES"), "生成列不该出现在 INSERT 里");
    // 会话里临时改过的东西都放回去了：时区、事务
    assert_eq!(one(&m, "SELECT @@session.time_zone").await, "+08:00");
    assert_eq!(one(&m, "SELECT COUNT(*) FROM information_schema.INNODB_TRX WHERE trx_mysql_thread_id = CONNECTION_ID()").await, "0");

    // ---- 导进另一个库，逐表比对 ----
    sql_ok(&m, "CREATE DATABASE dst").await;
    let back = run_clean(&m, &file("src.sql"), Some("dst")).await;
    assert!(back.statements > 30, "{back:?}");
    mysql_same(&m, "src", "dst").await;
    assert_eq!(one(&m, "SELECT @@sql_mode").await, mode_before, "文件里临时改的 sql_mode 要放回去");
    assert_eq!(one(&m, "SELECT @@session.time_zone").await, "+08:00");
    assert_eq!(one(&m, "SELECT @@foreign_key_checks").await, "1");
    // 视图指向的是新库自己的表
    assert!(!cell_str(&rows_of(&m, "SHOW CREATE VIEW dst.v_a").await[0][1]).contains("src"));
    // 函数、存储过程、触发器、事件都能用，自增接着原来的数
    assert_eq!(one(&m, "SELECT dst.f_double(21)").await, "42");
    sql_ok(&m, "CALL dst.p_note('x'); INSERT INTO dst.z_parent (name) VALUES ('丙')").await;
    assert_eq!(rows_of(&m, "SELECT msg FROM dst.audit ORDER BY id").await, vec![vec![json!("proc; x")], vec![json!("new parent 丙")]]);
    assert_eq!(one(&m, "SELECT MAX(id) FROM dst.z_parent").await, "3");
    let ev = |db: &'static str| format!("SELECT STATUS, TIME_ZONE, STARTS, EVENT_DEFINITION FROM information_schema.EVENTS WHERE EVENT_SCHEMA = '{db}'");
    assert_eq!(rows_of(&m, &ev("src")).await, rows_of(&m, &ev("dst")).await);
    assert_eq!(rows_of(&m, &ev("dst")).await[0][1], json!("+08:00"));
    let modes = |db: &'static str| format!("SELECT ROUTINE_NAME, SQL_MODE FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = '{db}' ORDER BY 1");
    assert_eq!(rows_of(&m, &modes("src")).await, rows_of(&m, &modes("dst")).await, "存储过程的 sql_mode 要和原来一样");

    // ---- 仅结构 / 只要几张表 / 点名的表不存在 ----
    let s = dump_to(&m, "src", &file("structure.sql"), DumpOptions { content: Content::Structure, ..Default::default() }).await;
    let t = std::fs::read_to_string(file("structure.sql")).unwrap();
    assert!(s.rows == 0 && !t.contains("INSERT INTO `") && t.contains("CREATE TABLE `pairs`") && t.contains("CREATE PROCEDURE"), "{s:?}");
    let s = dump_to(&m, "src", &file("some.sql"), DumpOptions { tables: Some(vec!["pairs".into(), "v_b".into(), "z_parent".into()]), ..Default::default() }).await;
    let t = std::fs::read_to_string(file("some.sql")).unwrap();
    assert_eq!((s.tables, s.views, s.routines, s.rows), (2, 1, 1, 1302), "只带上这两张表、这个视图和表上的触发器");
    assert!(!t.contains("a_child") && !t.contains("PROCEDURE") && t.contains("TRIGGER") && t.contains("VIEW `v_b`"));
    let s = dump_to(&m, "src", &file("data.sql"), DumpOptions { content: Content::Data, tables: Some(vec!["nokey".into()]), ..Default::default() }).await;
    let t = std::fs::read_to_string(file("data.sql")).unwrap();
    assert!(s.rows == 3 && !t.contains("CREATE TABLE") && !t.contains("DROP TABLE") && t.contains("(1, 'a'),\n(1, 'a'),\n(NULL, NULL);"), "{t}");
    let never = AtomicBool::new(false);
    let e = m.dump(id.clone(), "src".into(), file("x.sql").to_str().unwrap().into(), DumpOptions { tables: Some(vec!["nope".into()]), ..Default::default() }, &never, &quiet).await.unwrap_err();
    assert!(e.to_string().contains("src.nope 不存在"), "{e}");
    assert!(!file("x.sql").exists() && !file("x.sql.qimen-part").exists(), "失败了不该留下文件");

    // ---- 取消：不留半截文件，连接还能用，时区照样放回去 ----
    let cancel = AtomicBool::new(false);
    let stop_after = |p: JobProgress| {
        if p.rows >= 500 {
            cancel.store(true, AtomicOrdering::Relaxed);
        }
    };
    let e = m.dump(id.clone(), "src".into(), file("c.sql").to_str().unwrap().into(), DumpOptions::default(), &cancel, &stop_after).await.unwrap_err();
    assert!(matches!(e, AppError::Cancelled), "{e}");
    assert!(!file("c.sql").exists() && !file("c.sql.qimen-part").exists());
    assert_eq!(one(&m, "SELECT @@session.time_zone").await, "+08:00");
    assert_eq!(one(&m, "SELECT COUNT(*) FROM src.pairs").await, "1300");

    // ---- 官方 mysqldump 导出的文件也导得进来 ----
    if let Some(bin) = which("mysqldump") {
        let out = Command::new(bin).args(["--no-defaults", "-h127.0.0.1", "-uroot", "--protocol=tcp", "--routines", "--events", "--triggers", "--hex-blob"]).arg(format!("-P{}", srv.port)).arg("src").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        std::fs::write(file("md.sql"), &out.stdout).unwrap();
        sql_ok(&m, "CREATE DATABASE md").await;
        let s = run_clean(&m, &file("md.sql"), Some("md")).await;
        assert!(s.statements > 40, "{s:?}");
        // 开着 GTID 的服务器导出的文件里有一句 GTID_PURGED：跳过并说明，不让整个导入卡在第一步
        if String::from_utf8_lossy(&out.stdout).contains("GTID_PURGED") {
            assert!(s.notes.iter().any(|n| n.contains("GTID_PURGED")), "{:?}", s.notes);
        }
        mysql_same(&m, "src", "md").await;
        assert_eq!(one(&m, "SELECT md.f_double(4)").await, "8");
    }

    // ---- 运行 SQL 文件：出错停下 / 继续、只读、生产确认、GBK、取消 ----
    std::fs::write(file("bad.sql"), "CREATE TABLE rf (id INT PRIMARY KEY);\nINSERT INTO rf VALUES (1);\n\nINSERT INTO rf\n  VALUES (1);\nINSERT INTO rf VALUES (2);\n").unwrap();
    let s = run_file(&m, &file("bad.sql"), Some("dst"), false).await;
    assert_eq!((s.statements, s.failed, s.stopped, s.errors.len()), (2, 1, true, 1), "{s:?}");
    assert!(s.errors[0].line == 4 && s.errors[0].statement == "INSERT INTO rf VALUES (1)" && s.errors[0].message.contains("Duplicate"), "{:?}", s.errors);
    assert_eq!(one(&m, "SELECT COUNT(*) FROM dst.rf").await, "1", "出错之前的照样生效，之后的不执行");
    sql_ok(&m, "DROP TABLE dst.rf").await;
    let s = run_file(&m, &file("bad.sql"), Some("dst"), true).await;
    assert_eq!((s.statements, s.failed, s.stopped), (3, 1, false), "{s:?}");
    assert_eq!(one(&m, "SELECT COUNT(*) FROM dst.rf").await, "2");
    let (ro, _) = session(&sp, false, true).await;
    let never = AtomicBool::new(false);
    let e = ro.run_sql_file(id.clone(), file("bad.sql").to_str().unwrap().into(), RunFileOptions::default(), true, &never, &quiet).await.unwrap_err();
    assert!(e.to_string().contains("只读"), "{e}");
    let (prod, _) = session(&sp, true, false).await;
    let e = prod.run_sql_file(id.clone(), file("bad.sql").to_str().unwrap().into(), RunFileOptions::default(), false, &never, &quiet).await.unwrap_err();
    assert!(matches!(&e, AppError::NeedsConfirm(t) if t.contains("bad.sql")), "{e}");
    assert!(prod.table_op(id.clone(), "dst".into(), "rf".into(), TableOp::Truncate, false).await.is_err_and(|e| matches!(e, AppError::NeedsConfirm(_))));
    let (gbk, _, _) = encoding_rs::GB18030.encode("CREATE TABLE zh (名称 VARCHAR(20));\nINSERT INTO zh VALUES ('中文数据; 带分号');\n");
    std::fs::write(file("gbk.sql"), &gbk).unwrap();
    let s = run_clean(&m, &file("gbk.sql"), Some("dst")).await;
    assert!(s.encoding.contains("GBK"), "{}", s.encoding);
    assert_eq!(one(&m, "SELECT 名称 FROM dst.zh").await, "中文数据; 带分号");
    std::fs::write(file("slow.sql"), "SELECT SLEEP(60);\nCREATE TABLE never_made (id INT);\n").unwrap();
    let flag = Arc::new(AtomicBool::new(false));
    let f2 = flag.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(600)).await;
        f2.store(true, AtomicOrdering::Relaxed);
    });
    let started = std::time::Instant::now();
    let s = m.run_sql_file(id.clone(), file("slow.sql").to_str().unwrap().into(), RunFileOptions { schema: Some("dst".into()), continue_on_error: false }, true, &flag, &quiet).await.unwrap();
    assert!(s.cancelled && started.elapsed() < Duration::from_secs(20), "{s:?}");
    assert_eq!(one(&m, "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'dst' AND TABLE_NAME = 'never_made'").await, "0");

    // ---- 新建 / 删除数据库，删除 / 清空 / 重命名表 ----
    let o = m.database_options(id.clone()).await.unwrap();
    assert_eq!(o.kinds, vec!["database"]);
    assert!(o.charsets.iter().any(|c| c.name == "utf8mb4" && !c.default_collation.is_empty()) && o.collations.iter().any(|c| c.charset == "utf8mb4") && o.default_charset.is_some(), "{o:?}");
    let def = DatabaseDef { name: "新库 a".into(), kind: None, charset: Some("utf8mb4".into()), collation: Some("utf8mb4_bin".into()) };
    assert_eq!(m.database_create_preview(id.clone(), def.clone()).await.unwrap(), vec!["CREATE DATABASE `新库 a` CHARACTER SET utf8mb4 COLLATE utf8mb4_bin"]);
    m.database_create(id.clone(), def.clone()).await.unwrap();
    assert!(m.schemas(id.clone()).await.unwrap().iter().any(|s| s.name == "新库 a" && !s.is_system));
    assert_eq!(one(&m, "SELECT DEFAULT_COLLATION_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = '新库 a'").await, "utf8mb4_bin");
    assert!(m.database_create(id.clone(), def.clone()).await.is_err(), "同名的库建不了第二次");
    assert!(ro.database_create(id.clone(), DatabaseDef { name: "x".into(), ..Default::default() }).await.unwrap_err().to_string().contains("只读"));
    sql_ok(&m, "CREATE TABLE `新库 a`.t (id INT PRIMARY KEY, v INT); INSERT INTO `新库 a`.t VALUES (1, 1), (2, 2); CREATE VIEW `新库 a`.v AS SELECT * FROM `新库 a`.t").await;
    let db = || "新库 a".to_string();
    assert_eq!(m.table_op_preview(id.clone(), db(), "t".into(), TableOp::Rename { to: "t2".into() }).await.unwrap(), vec!["RENAME TABLE `新库 a`.`t` TO `新库 a`.`t2`"]);
    m.table_op(id.clone(), db(), "t".into(), TableOp::Rename { to: "t2".into() }, false).await.unwrap();
    assert!(m.table_op(id.clone(), db(), "t".into(), TableOp::Drop, false).await.unwrap_err().to_string().contains("不存在"));
    m.table_op(id.clone(), db(), "t2".into(), TableOp::Truncate, false).await.unwrap();
    assert_eq!(one(&m, "SELECT COUNT(*) FROM `新库 a`.t2").await, "0");
    assert!(m.table_op(id.clone(), db(), "v".into(), TableOp::Truncate, false).await.is_err());
    m.table_op(id.clone(), db(), "v".into(), TableOp::Drop, false).await.unwrap();
    m.table_op(id.clone(), db(), "t2".into(), TableOp::Drop, false).await.unwrap();
    assert!(m.tables(id.clone(), db()).await.unwrap().is_empty());
    assert!(ro.table_op(id.clone(), "dst".into(), "rf".into(), TableOp::Drop, true).await.unwrap_err().to_string().contains("只读"));
    // 删库：名字要原样再输一遍；系统库不让删
    assert!(m.database_drop(id.clone(), db(), "新库".into()).await.unwrap_err().to_string().contains("不一致"));
    assert!(m.database_drop(id.clone(), "mysql".into(), "mysql".into()).await.unwrap_err().to_string().contains("系统自带"));
    assert!(m.schemas(id.clone()).await.unwrap().iter().any(|s| s.name == "新库 a"));
    assert_eq!(m.database_drop(id.clone(), db(), db()).await.unwrap(), vec!["DROP DATABASE `新库 a`"]);
    assert!(!m.schemas(id.clone()).await.unwrap().iter().any(|s| s.name == "新库 a"));
}

const SQLITE_SETUP: &str = r#"PRAGMA foreign_keys=ON;
CREATE TABLE parent (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL);
CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent(id), amount REAL, n INTEGER, raw BLOB, note TEXT,
  doubled REAL GENERATED ALWAYS AS (amount * 2) STORED, [odd;col] TEXT, "quo""te" TEXT);
CREATE TABLE kv (k TEXT PRIMARY KEY, v) WITHOUT ROWID;
CREATE TABLE audit (msg TEXT);
CREATE INDEX child_parent ON child (parent_id);
CREATE VIEW v_child AS SELECT c.id, p.name FROM child c JOIN parent p ON p.id = c.parent_id;
-- 触发器的正文里有分号，还有 CASE … END
CREATE TRIGGER trg_parent AFTER INSERT ON parent BEGIN
  INSERT INTO audit VALUES ('new; ' || NEW.name);
  UPDATE audit SET msg = CASE WHEN msg IS NULL THEN '' ELSE msg END;
END;
CREATE VIRTUAL TABLE docs USING fts5(title, body);
INSERT INTO parent (name) VALUES ('甲'), ('it''s "乙"; \ back');
DELETE FROM audit;
INSERT INTO child (id, parent_id, amount, n, raw, note, [odd;col], "quo""te") VALUES
 (1, 1, 1.5, 9223372036854775807, X'00FF10', 'line1' || char(10) || 'line2 ''q'' 😀;', 'x', 'y'),
 (2, 2, NULL, NULL, NULL, NULL, NULL, NULL),
 (3, 1, 1e100, -9223372036854775808, X'', '', '', ''),
 (4, 1, 0.1, 0, NULL, 'nul' || char(0) || 'inside', NULL, NULL);
INSERT INTO kv VALUES ('a', 1), ('b', 'text'), ('c', X'AB'), ('d', 2.5), ('e', NULL);
INSERT INTO docs (title, body) VALUES ('你好 hello', 'world 世界'), ('second', 'body two');
"#;

#[tokio::test]
#[ignore]
async fn sqlite_dump_and_run_sql_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    let open = |name: &str| spec(ConnectionKind::Sqlite, 0, "", None, Some(file(name).to_str().unwrap()));
    let (m, id) = session(&open("src.db"), false, false).await;
    std::fs::write(file("setup.sql"), SQLITE_SETUP).unwrap();
    let fk_before = one(&m, "PRAGMA foreign_keys").await;
    run_clean(&m, &file("setup.sql"), None).await;
    assert_eq!(one(&m, "SELECT COUNT(*) FROM child").await, "4");
    assert_eq!(one(&m, "PRAGMA foreign_keys").await, fk_before, "文件里改的外键开关要放回去");

    let sum = dump_to(&m, "main", &file("src.sql"), DumpOptions::default()).await;
    assert_eq!((sum.tables, sum.views, sum.routines), (5, 1, 1), "{sum:?}");
    assert_eq!(sum.rows, 2 + 4 + 5 + 2, "{sum:?}");
    assert!(sum.notes.iter().any(|n| n.contains("docs")), "{:?}", sum.notes);
    let text = std::fs::read_to_string(file("src.sql")).unwrap();
    assert!(text.contains("CAST(X'6e756c00696e73696465' AS TEXT)") && text.contains("INSERT INTO sqlite_sequence") && !text.contains("docs_data") && !text.contains("\"doubled\") VALUES"), "{text}");

    // 导进一个全新的库文件，逐表比对
    let (n, _) = session(&open("dst.db"), false, false).await;
    run_clean(&n, &file("src.sql"), None).await;
    for q in [
        "SELECT * FROM parent ORDER BY 1",
        "SELECT *, typeof(amount), typeof(n), typeof(raw), typeof(note) FROM child ORDER BY 1",
        "SELECT k, v, typeof(v) FROM kv ORDER BY 1",
        "SELECT * FROM audit",
        "SELECT rowid, title, body FROM docs ORDER BY 1",
        "SELECT * FROM v_child ORDER BY 1",
        "SELECT * FROM sqlite_sequence ORDER BY 1",
        "SELECT type, name, tbl_name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' AND name NOT LIKE 'docs_%' ORDER BY type, name",
        "SELECT hex(note) FROM child WHERE id = 4",
    ] {
        assert_eq!(rows_of(&m, q).await, rows_of(&n, q).await, "{q}");
    }
    // 触发器、全文索引、自增在新库里都是好的
    sql_ok(&n, "INSERT INTO parent (name) VALUES ('丙')").await;
    assert_eq!(rows_of(&n, "SELECT msg FROM audit").await, vec![vec![json!("new; 丙")]]);
    assert_eq!(one(&n, "SELECT MAX(id) FROM parent").await, "3");
    assert_eq!(one(&n, "SELECT title FROM docs WHERE docs MATCH 'world'").await, "你好 hello");

    // 只要几张表：索引、触发器跟着表走，别的不带
    let s = dump_to(&m, "main", &file("some.sql"), DumpOptions { tables: Some(vec!["child".into(), "v_child".into()]), ..Default::default() }).await;
    let t = std::fs::read_to_string(file("some.sql")).unwrap();
    assert!((s.tables, s.views, s.rows) == (1, 1, 4) && t.contains("child_parent") && !t.contains("trg_parent") && !t.contains("sqlite_sequence"), "{s:?}\n{t}");

    // 两万条单行 INSERT：没有替它包事务的话每条各落一次盘，要跑几分钟
    let mut big = String::from("CREATE TABLE bulk (id INTEGER PRIMARY KEY, v TEXT);\n");
    for i in 0..20_000 {
        big.push_str(&format!("INSERT INTO bulk VALUES ({i}, 'v{i}');\n"));
    }
    big.push_str("BEGIN;\nINSERT INTO bulk VALUES (-1, 'own tx');\nCOMMIT;\nINSERT INTO bulk VALUES (-2, 'after');\n");
    std::fs::write(file("bulk.sql"), big).unwrap();
    let started = std::time::Instant::now();
    let s = run_clean(&n, &file("bulk.sql"), None).await;
    assert_eq!(s.statements, 20_005);
    assert!(started.elapsed() < Duration::from_secs(60), "太慢了：{:?}", started.elapsed());
    assert_eq!(one(&n, "SELECT COUNT(*) FROM bulk").await, "20002");
    // 出错停下：前面的已经落盘（另开一条连接也看得到）
    std::fs::write(file("bad.sql"), "INSERT INTO bulk VALUES (-3, 'kept');\nINSERT INTO bulk VALUES (-3, 'dup');\nINSERT INTO bulk VALUES (-4, 'never');\n").unwrap();
    let s = run_file(&n, &file("bad.sql"), None, false).await;
    assert_eq!((s.statements, s.failed, s.stopped, s.errors[0].line), (1, 1, true, 2), "{s:?}");
    let (again, _) = session(&open("dst.db"), false, false).await;
    assert_eq!(one(&again, "SELECT COUNT(*) FROM bulk WHERE id IN (-3, -4)").await, "1");
    // 文件自己开了事务、停在半路：撤销掉并说明，连接不会停在一个没提交的事务里
    std::fs::write(file("tx.sql"), "CREATE TABLE leak (id INTEGER PRIMARY KEY);\nINSERT INTO leak VALUES (1);\nBEGIN;\nINSERT INTO leak VALUES (2);\nINSERT INTO leak VALUES (2);\nCOMMIT;\n").unwrap();
    let s = run_file(&n, &file("tx.sql"), None, false).await;
    assert!(s.stopped && s.rolled_back && s.notes.iter().any(|x| x.contains("没有提交")), "{s:?}");
    assert_eq!(rows_of(&n, "SELECT id FROM leak").await, vec![vec![json!(1)]]);
    sql_ok(&n, "BEGIN; INSERT INTO leak VALUES (3); COMMIT").await;
    let (third, _) = session(&open("dst.db"), false, false).await;
    assert_eq!(one(&third, "SELECT COUNT(*) FROM leak").await, "2", "后面写的数据要真的落盘（没有落在一个没提交的事务里）");
    // SQLite 没有「新建数据库」；表的改名、清空、删除照常
    assert!(m.database_options(id.clone()).await.unwrap().kinds.is_empty());
    assert!(m.database_create(id.clone(), DatabaseDef { name: "x".into(), ..Default::default() }).await.is_err());
    n.table_op(id.clone(), "main".into(), "bulk".into(), TableOp::Rename { to: "bulk2".into() }, false).await.unwrap();
    n.table_op(id.clone(), "main".into(), "bulk2".into(), TableOp::Truncate, false).await.unwrap();
    assert_eq!(one(&n, "SELECT COUNT(*) FROM bulk2").await, "0");
    n.table_op(id.clone(), "main".into(), "bulk2".into(), TableOp::Drop, false).await.unwrap();
    n.table_op(id.clone(), "main".into(), "v_child".into(), TableOp::Drop, false).await.unwrap();
    assert!(!n.tables(id.clone(), "main".into()).await.unwrap().iter().any(|t| t.name == "bulk2" || t.name == "v_child"));
}

const PG_SETUP: &str = r#"CREATE SCHEMA src;
SET search_path = src;
CREATE TYPE mood AS ENUM ('sad', 'ok', 'it''s great');
CREATE SEQUENCE ticket_seq START WITH 100 INCREMENT BY 5;
CREATE TABLE parent (id serial PRIMARY KEY, name text NOT NULL UNIQUE, feeling mood DEFAULT 'ok', ticket bigint DEFAULT nextval('ticket_seq'));
COMMENT ON TABLE parent IS '父表; 带分号';
COMMENT ON COLUMN parent.name IS '名''称';
CREATE TABLE child (
  id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
  parent_id int NOT NULL REFERENCES parent (id) ON DELETE CASCADE,
  amount numeric(12,2),
  ok boolean,
  raw bytea,
  tags text[],
  doc jsonb,
  seen timestamptz,
  day date,
  span interval,
  ratio double precision,
  note text,
  doubled numeric(14,2) GENERATED ALWAYS AS (amount * 2) STORED,
  CONSTRAINT amount_floor CHECK (amount IS NULL OR amount > -1000)
);
CREATE INDEX child_parent_idx ON child (parent_id) WHERE ok;
CREATE TABLE by_default (id int GENERATED BY DEFAULT AS IDENTITY (START WITH 10) PRIMARY KEY, v text);
CREATE TABLE events (id int NOT NULL, at date NOT NULL, what text, PRIMARY KEY (id, at)) PARTITION BY RANGE (at);
CREATE TABLE events_2024 PARTITION OF events FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');
CREATE TABLE events_rest PARTITION OF events DEFAULT;
CREATE TABLE audit (id serial PRIMARY KEY, msg text);
INSERT INTO parent (name, feeling) VALUES ('甲', 'sad'), ('it''s "乙"; \ back', 'it''s great');
INSERT INTO child (parent_id, amount, ok, raw, tags, doc, seen, day, span, ratio, note) VALUES
 (1, 12.50, true, '\x00ff10', ARRAY['a,b', 'c "d"', NULL], '{"k": [1, "二"]}', '2024-02-29 23:59:59.123456+08', '2024-02-29', '1 day 02:03:04', 1.5e100, E'line1\nline2\ttab ''q'' \\ back 😀;'),
 (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 'NaN', NULL),
 (1, -0.01, false, '', '{}', '[]', 'infinity', '0001-01-01', '-1 mon', '-Infinity', '');
INSERT INTO by_default (v) VALUES ('a'), ('b');
INSERT INTO events SELECT g, DATE '2023-12-01' + g, 'e' || g FROM generate_series(1, 2000) g;
CREATE FUNCTION log_parent() RETURNS trigger LANGUAGE plpgsql AS $fn$
BEGIN
  INSERT INTO src.audit (msg) VALUES ('new parent; ' || NEW.name);
  RETURN NEW;
END;
$fn$;
CREATE TRIGGER trg_parent AFTER INSERT ON parent FOR EACH ROW EXECUTE FUNCTION log_parent();
CREATE FUNCTION twice(x int) RETURNS int LANGUAGE sql IMMUTABLE AS 'SELECT x * 2';
CREATE VIEW v_parent AS SELECT p.id, p.name, count(c.id) AS kids FROM parent p LEFT JOIN child c ON c.parent_id = p.id GROUP BY p.id, p.name;
CREATE MATERIALIZED VIEW mv_totals AS SELECT parent_id, sum(amount) AS total FROM child GROUP BY parent_id;
CREATE UNIQUE INDEX mv_totals_idx ON mv_totals (parent_id);
SELECT nextval('ticket_seq');
"#;

const PG_CHECKS: [&str; 9] = [
    "SELECT * FROM src.parent ORDER BY 1",
    "SELECT * FROM src.child ORDER BY 1",
    "SELECT * FROM src.by_default ORDER BY 1",
    "SELECT * FROM src.events ORDER BY 1",
    "SELECT tableoid::regclass::text, count(*) FROM src.events GROUP BY 1 ORDER BY 1",
    "SELECT * FROM src.audit ORDER BY 1",
    "SELECT * FROM src.v_parent ORDER BY 1",
    "SELECT * FROM src.mv_totals ORDER BY 1",
    "SELECT c.relname, a.attname, col_description(c.oid, a.attnum), obj_description(c.oid, 'pg_class') FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace JOIN pg_attribute a ON a.attrelid = c.oid \
     WHERE n.nspname = 'src' AND c.relkind IN ('r','p') AND a.attnum > 0 ORDER BY 1, a.attnum",
];

async fn pg_snapshot(m: &DbManager) -> Vec<Vec<Vec<serde_json::Value>>> {
    let mut out = Vec::new();
    for q in PG_CHECKS {
        out.push(rows_of(m, q).await);
    }
    out
}

#[tokio::test]
#[ignore]
async fn postgres_dump_and_run_sql_file() {
    let srv = postgres();
    let sp = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    let (m, id) = session(&sp, false, false).await;
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    std::fs::write(file("setup.sql"), PG_SETUP).unwrap();
    run_clean(&m, &file("setup.sql"), None).await;
    // 文件里改过 search_path；跑完之后界面上按模式查表照样对（驱动会重新设）
    assert_eq!(m.table_rows(id.clone(), "src".into(), "by_default".into(), None, vec![], 10, 0, true).await.unwrap().total, Some(2));
    let before = pg_snapshot(&m).await;
    assert_eq!(before[3].len(), 2000);

    let sum = dump_to(&m, "src", &file("src.sql"), DumpOptions::default()).await;
    assert!(sum.notes.is_empty(), "{:?}", sum.notes);
    assert_eq!((sum.tables, sum.views), (7, 2), "{sum:?}");
    assert_eq!(sum.rows, 2 + 3 + 2 + 2000, "{sum:?}");
    let text = std::fs::read_to_string(file("src.sql")).unwrap();
    for must in [
        "CREATE TYPE \"src\".\"mood\" AS ENUM ('sad', 'ok', 'it''s great');",
        "PARTITION OF src.events FOR VALUES FROM ('2024-01-01') TO ('2025-01-01');",
        "PARTITION BY RANGE (at);",
        "OVERRIDING SYSTEM VALUE VALUES",
        "GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME src.child_id_seq",
        "SELECT pg_catalog.setval('\"src\".\"ticket_seq\"', 110, true);",
        "ALTER SEQUENCE \"src\".\"parent_id_seq\" OWNED BY src.parent.id;",
        "REFRESH MATERIALIZED VIEW \"src\".\"mv_totals\";",
        "START TRANSACTION;\nDROP ",
        "\nDROP TABLE IF EXISTS \"src\".\"",
        "\"src\".\"child\", ",
    ] {
        assert!(text.contains(must), "文件里没有：{must}\n{}", &text[..text.len().min(3000)]);
    }
    assert!(!text.contains("\"doubled\") VALUES") && !text.contains("\"doubled\") OVERRIDING"), "生成列不该出现在 INSERT 里");
    assert!(!text.lines().any(|l| l.starts_with("DROP ") && l.contains("CASCADE")), "DROP 不带 CASCADE（见 postgres_dump_file_never_drops_things_outside_its_scope）");
    // 转储期间改过的会话设置都放回去了
    assert_eq!(m.table_rows(id.clone(), "src".into(), "parent".into(), None, vec![], 10, 0, true).await.unwrap().total, Some(2));
    assert_eq!(one(&m, "SHOW extra_float_digits").await, "1");

    // 删掉整个模式，用文件导回去，和原来逐项比对
    sql_ok(&m, "DROP SCHEMA src CASCADE").await;
    run_clean(&m, &file("src.sql"), None).await;
    assert_eq!(pg_snapshot(&m).await, before);
    // 没删就再导一遍（文件开头会先删同名的对象）：结果一样
    run_clean(&m, &file("src.sql"), None).await;
    assert_eq!(pg_snapshot(&m).await, before);
    // 序列、自增列接着原来的数；触发器、外键、检查约束、函数、部分索引都在
    assert_eq!(rows_of(&m, "INSERT INTO src.parent (name) VALUES ('丙') RETURNING id, ticket").await, vec![vec![json!(3), json!(115)]]);
    assert_eq!(rows_of(&m, "SELECT msg FROM src.audit").await, vec![vec![json!("new parent; 丙")]]);
    assert_eq!(rows_of(&m, "INSERT INTO src.child (parent_id, amount) VALUES (3, 1) RETURNING id, doubled").await, vec![vec![json!(4), json!("2.00")]]);
    assert_eq!(rows_of(&m, "INSERT INTO src.by_default (v) VALUES ('c') RETURNING id").await, vec![vec![json!(12)]]);
    assert!(sql_err(&m, "INSERT INTO src.child (parent_id) VALUES (999)").await.contains("child_parent_id_fkey"));
    assert!(sql_err(&m, "INSERT INTO src.child (parent_id, amount) VALUES (1, -5000)").await.contains("amount_floor"));
    assert_eq!(one(&m, "SELECT src.twice(21)").await, "42");
    assert!(one(&m, "SELECT indexdef FROM pg_indexes WHERE schemaname = 'src' AND indexname = 'child_parent_idx'").await.contains("WHERE ok"));
    assert_eq!(one(&m, "SELECT count(*) FROM pg_indexes WHERE schemaname = 'src' AND indexname = 'mv_totals_idx'").await, "1");

    // 只要一张表：它的序列、约束、索引跟着，别的表和函数不带
    let s = dump_to(&m, "src", &file("one.sql"), DumpOptions { tables: Some(vec!["parent".into()]), ..Default::default() }).await;
    let t = std::fs::read_to_string(file("one.sql")).unwrap();
    assert!(s.tables == 1 && s.rows == 3 && t.contains("CREATE SEQUENCE \"src\".\"parent_id_seq\"") && !t.contains("ticket_seq\" AS") && !t.contains("\"child\"") && !t.contains("CREATE TYPE") && !t.contains("FUNCTION src.twice"), "{s:?}\n{t}");

    // ---- 官方 pg_dump 默认格式的文件（数据是 COPY … FROM stdin）也导得进来 ----
    // 物化视图是导回来那一刻算的，之后又插过数据：先刷新，快照才是 pg_dump 导回来之后该有的样子
    sql_ok(&m, "REFRESH MATERIALIZED VIEW src.mv_totals").await;
    let snapshot = pg_snapshot(&m).await;
    let bindir = std::path::Path::new(&which("pg_ctl").unwrap_or_else(|| "/opt/homebrew/opt/postgresql@17/bin/pg_ctl".into())).parent().unwrap().to_path_buf();
    if bindir.join("pg_dump").exists() {
        let out = Command::new(bindir.join("pg_dump")).args(["-h", "127.0.0.1", "-U", "postgres", "-n", "src", "-p"]).arg(srv.port.to_string()).arg("postgres").output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let dumped = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(dumped.contains("FROM stdin;"), "pg_dump 的默认格式应该是 COPY");
        std::fs::write(file("pgd.sql"), &out.stdout).unwrap();
        sql_ok(&m, "DROP SCHEMA src CASCADE").await;
        let s = run_clean(&m, &file("pgd.sql"), None).await;
        if dumped.contains("\\restrict") {
            assert!(s.notes.iter().any(|n| n.contains("psql")), "{:?}", s.notes);
        }
        for ((q, got), want) in PG_CHECKS.iter().zip(pg_snapshot(&m).await).zip(&snapshot) {
            assert!(&got == want, "pg_dump 的文件导回来之后和原来不一样：{q}\n现在 {} 行，原来 {} 行", got.len(), want.len());
        }
        // COPY 的数据不合格式：这一段不算数，后面的语句照样对得上位置
        std::fs::write(file("badcopy.sql"), "CREATE TABLE src.cp (id int PRIMARY KEY, v text);\nCOPY src.cp (id, v) FROM stdin;\n1\ta\nnot-a-number\tb\n\\.\nINSERT INTO src.cp VALUES (9, 'after; copy');\n").unwrap();
        let s = run_file(&m, &file("badcopy.sql"), None, true).await;
        assert_eq!((s.statements, s.failed), (2, 1), "{s:?}");
        assert_eq!(rows_of(&m, "SELECT * FROM src.cp").await, vec![vec![json!(9), json!("after; copy")]]);
    }

    // ---- 文件停在事务中间、清空了 search_path、改了超时：都不留在用户正在用的会话里 ----
    sql_ok(&m, "CREATE TABLE public.leak (id int PRIMARY KEY)").await;
    std::fs::write(
        file("leak.sql"),
        "SELECT pg_catalog.set_config('search_path', '', false);\nSET statement_timeout = '45s';\nINSERT INTO public.leak VALUES (1);\nBEGIN;\nINSERT INTO public.leak VALUES (2);\nINSERT INTO public.leak VALUES (2);\nCOMMIT;\n",
    )
    .unwrap();
    let s = run_file(&m, &file("leak.sql"), None, false).await;
    assert!(s.stopped && s.rolled_back && s.notes.iter().any(|n| n.contains("没有提交")), "{s:?}");
    assert_eq!(rows_of(&m, "SELECT id FROM public.leak ORDER BY id").await, vec![vec![json!(1)]], "事务外面的生效，事务里的撤销");
    assert_eq!(one(&m, "SHOW statement_timeout").await, "0");
    assert_eq!(one(&m, "SELECT count(*) FROM leak").await, "1", "用户会话的 search_path 不该被文件清空");
    // 事务好好的、只是文件里少了 COMMIT：也撤销并说明；提交了的没有这句话
    std::fs::write(file("nocommit.sql"), "BEGIN;\nINSERT INTO public.leak VALUES (3);\n").unwrap();
    let s = run_file(&m, &file("nocommit.sql"), None, false).await;
    assert!(!s.stopped && s.failed == 0 && s.rolled_back, "{s:?}");
    std::fs::write(file("committed.sql"), "BEGIN;\nINSERT INTO public.leak VALUES (4);\nCOMMIT;\n").unwrap();
    let s = run_clean(&m, &file("committed.sql"), None).await;
    assert!(!s.rolled_back && s.notes.is_empty(), "{s:?}");
    assert_eq!(rows_of(&m, "SELECT id FROM public.leak ORDER BY id").await, vec![vec![json!(1)], vec![json!(4)]]);
    // 运行文件用的连接都关掉了
    assert_eq!(one(&m, "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid() AND backend_type = 'client backend'").await, "0", "运行文件用的专用连接没有关");

    // ---- 新建 / 删除模式；表的改名、清空、删除 ----
    let o = m.database_options(id.clone()).await.unwrap();
    assert_eq!(o.kinds, vec!["schema", "database"]);
    m.database_create(id.clone(), DatabaseDef { name: "新 模式".into(), ..Default::default() }).await.unwrap();
    assert!(m.schemas(id.clone()).await.unwrap().iter().any(|s| s.name == "新 模式"));
    sql_ok(&m, "CREATE TABLE \"新 模式\".t (id int PRIMARY KEY); INSERT INTO \"新 模式\".t VALUES (1); CREATE MATERIALIZED VIEW \"新 模式\".mv AS SELECT * FROM \"新 模式\".t").await;
    let ns = || "新 模式".to_string();
    m.table_op(id.clone(), ns(), "t".into(), TableOp::Rename { to: "t2".into() }, false).await.unwrap();
    m.table_op(id.clone(), ns(), "t2".into(), TableOp::Truncate, false).await.unwrap();
    assert_eq!(one(&m, "SELECT count(*) FROM \"新 模式\".t2").await, "0");
    assert_eq!(m.table_op_preview(id.clone(), ns(), "mv".into(), TableOp::Drop).await.unwrap(), vec!["DROP MATERIALIZED VIEW \"新 模式\".\"mv\""]);
    m.table_op(id.clone(), ns(), "mv".into(), TableOp::Drop, false).await.unwrap();
    assert!(m.database_drop(id.clone(), ns(), "新".into()).await.is_err());
    assert!(m.database_drop(id.clone(), "public".into(), "public".into()).await.unwrap_err().to_string().contains("系统自带"));
    assert_eq!(m.database_drop(id.clone(), ns(), ns()).await.unwrap(), vec!["DROP SCHEMA \"新 模式\" CASCADE"]);
    assert!(!m.schemas(id.clone()).await.unwrap().iter().any(|s| s.name == "新 模式"));
    // 也能新建数据库（建好之后要另建一个连接去用它）
    m.database_create(id.clone(), DatabaseDef { name: "otherdb".into(), kind: Some("database".into()), ..Default::default() }).await.unwrap();
    assert_eq!(one(&m, "SELECT count(*) FROM pg_database WHERE datname = 'otherdb'").await, "1");
}

/// 运行 SQL 文件用的是另开的一条连接：文件怎么折腾会话（改时区、关外键检查、锁表、事务开着不提交），
/// 都不留在用户正在用的这条连接上。另外拿别的工具的文件来回试：Navicat 导出的导得进来，我们导出的 mysql 命令行导得进去
#[tokio::test]
#[ignore]
async fn mysql_sql_files_leave_the_session_alone_and_work_with_other_tools() {
    let srv = mysqld();
    let sp = spec(ConnectionKind::Mysql, srv.port, "root", None, None);
    let (m, id) = session(&sp, false, false).await;
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    std::fs::write(file("setup.sql"), MYSQL_SETUP).unwrap();
    run_clean(&m, &file("setup.sql"), None).await;
    let mode_before = one(&m, "SELECT @@sql_mode").await;
    sql_ok(&m, "CREATE DATABASE dst").await;
    dump_to(&m, "src", &file("src.sql"), DumpOptions::default()).await;

    // ---- 文件跑到一半停下：它改过的会话设置、锁着的表、没提交的事务，都不能留在用户正在用的这条连接上 ----
    sql_ok(&m, "CREATE TABLE dst.leak (id INT PRIMARY KEY); CREATE TABLE dst.other (id INT)").await;
    let tz = one(&m, "SELECT @@session.time_zone").await;
    let db_before = one(&m, "SELECT IFNULL(DATABASE(), '')").await;
    std::fs::write(
        file("leak.sql"),
        "SET time_zone = '+00:00';\nSET FOREIGN_KEY_CHECKS = 0;\nSET UNIQUE_CHECKS = 0;\nSET sql_mode = '';\nINSERT INTO leak VALUES (1);\nBEGIN;\nINSERT INTO leak VALUES (2);\nINSERT INTO leak VALUES (2);\nCOMMIT;\n",
    )
    .unwrap();
    let s = run_file(&m, &file("leak.sql"), Some("dst"), false).await;
    assert!(s.stopped && s.rolled_back && s.notes.iter().any(|n| n.contains("没有提交")), "{s:?}");
    // 事务外面的那条生效了；事务里的那条跟着事务一起撤销
    assert_eq!(rows_of(&m, "SELECT id FROM dst.leak ORDER BY id").await, vec![vec![json!(1)]]);
    // 用户的会话原封不动
    assert_eq!(one(&m, "SELECT @@session.time_zone").await, tz);
    assert_eq!(one(&m, "SELECT CONCAT(@@foreign_key_checks, @@unique_checks, @@autocommit)").await, "111");
    assert_eq!(one(&m, "SELECT @@sql_mode").await, mode_before);
    assert_eq!(one(&m, "SELECT IFNULL(DATABASE(), '')").await, db_before, "文件是在 dst 里跑的，用户的会话不该被切到 dst");
    assert_ne!(db_before, "dst");
    // 锁着表的时候停下：用户的会话照样能查别的表、能写这张表（锁跟着那条专用连接一起没了）
    std::fs::write(file("lock.sql"), "LOCK TABLES leak WRITE;\nINSERT INTO leak VALUES (1);\nUNLOCK TABLES;\n").unwrap();
    let s = run_file(&m, &file("lock.sql"), Some("dst"), false).await;
    assert!(s.stopped && !s.rolled_back, "{s:?}");
    assert_eq!(one(&m, "SELECT COUNT(*) FROM dst.other").await, "0");
    tokio::time::timeout(Duration::from_secs(20), sql_ok(&m, "INSERT INTO dst.leak VALUES (5)")).await.expect("表还被锁着：运行文件用的那条连接没有关掉");
    // 关掉了自动提交、最后又没有 COMMIT：同样撤销并说明
    std::fs::write(file("noac.sql"), "SET autocommit = 0;\nINSERT INTO leak VALUES (7);\n").unwrap();
    let s = run_file(&m, &file("noac.sql"), Some("dst"), false).await;
    assert!(!s.stopped && s.failed == 0 && s.statements == 2 && s.rolled_back, "{s:?}");
    assert_eq!(one(&m, "SELECT COUNT(*) FROM dst.leak WHERE id = 7").await, "0");
    // 正常提交了的文件没有这句话；文件里的 USE 只管文件自己
    std::fs::write(file("usedb.sql"), "USE src;\nBEGIN;\nINSERT INTO dst.leak VALUES (8);\nCOMMIT;\nSELECT COUNT(*) FROM pairs;\n").unwrap();
    let s = run_clean(&m, &file("usedb.sql"), Some("dst")).await;
    assert!(!s.rolled_back && s.notes.is_empty(), "{s:?}");
    assert_eq!(one(&m, "SELECT COUNT(*) FROM dst.leak WHERE id = 8").await, "1");
    // 目标库不存在：一条都不执行，说清原因
    let never = AtomicBool::new(false);
    let e = m.run_sql_file(id.clone(), file("usedb.sql").to_str().unwrap().into(), RunFileOptions { schema: Some("no_such_db".into()), continue_on_error: true }, true, &never, &quiet).await.unwrap_err();
    assert!(e.to_string().contains("no_such_db") && e.to_string().contains("没有运行"), "{e}");
    assert_eq!(one(&m, "SELECT COUNT(*) FROM dst.leak WHERE id = 8").await, "1");
    // 运行文件用的连接都关掉了：服务器上只剩下测试自己的这几条
    assert_eq!(one(&m, "SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE COMMAND = 'Sleep' AND DB = 'dst'").await, "0", "运行文件用的专用连接没有关");

    // ---- Navicat「转储 SQL 文件」导出的文件（小写的 delimiter、每张表的数据包在 BEGIN / COMMIT 里、反斜杠转义的引号）----
    std::fs::write(file("navicat.sql"), NAVICAT_DUMP).unwrap();
    sql_ok(&m, "CREATE DATABASE nv").await;
    let s = run_clean(&m, &file("navicat.sql"), Some("nv")).await;
    assert!(!s.rolled_back && s.notes.is_empty() && s.statements >= 20, "{s:?}");
    assert_eq!(one(&m, "SELECT note FROM nv.nv_orders WHERE id = 1").await, "it's; ok");
    assert_eq!(one(&m, "SELECT name FROM nv.nv_users WHERE id = 2").await, "O'Brien\\path -- 不是注释 /* 也不是 */");
    assert_eq!(one(&m, "SELECT nv.nv_total(2)").await, "100.00");
    sql_ok(&m, "CALL nv.nv_add(1, -5)").await;
    assert_eq!(one(&m, "SELECT CONCAT(COUNT(*), '/', MIN(amount)) FROM nv.nv_v").await, "3/0.00", "视图、存储过程、触发器都要能用");
    assert_eq!(one(&m, "SELECT COLUMN_COMMENT FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'nv' AND TABLE_NAME = 'nv_orders' AND COLUMN_NAME = 'note'").await, "备注；带分号");

    // ---- 我们转储出来的文件，官方的 mysql 命令行也导得进去（不是只有 Qimen 自己认）----
    if let Some(bin) = which("mysql") {
        sql_ok(&m, "CREATE DATABASE cli").await;
        let out = Command::new(bin)
            .args(["--no-defaults", "-h127.0.0.1", "-uroot", "--protocol=tcp", "--default-character-set=utf8mb4"])
            .arg(format!("-P{}", srv.port))
            .arg("cli")
            .stdin(std::fs::File::open(file("src.sql")).unwrap())
            .output()
            .unwrap();
        assert!(out.status.success(), "mysql 命令行导入我们转储的文件失败：{}", String::from_utf8_lossy(&out.stderr));
        mysql_same(&m, "src", "cli").await;
        assert_eq!(one(&m, "SELECT cli.f_double(5)").await, "10");
    }
}

/// 照 Navicat「转储 SQL 文件 → 结构和数据」的样子写的文件
const NAVICAT_DUMP: &str = r#"/*
 Navicat Premium Data Transfer

 Source Server         : local
 Source Server Type    : MySQL
 Source Server Version : 80036
 Source Host           : localhost:3306
 Source Schema         : shop

 Target Server Type    : MySQL
 Target Server Version : 80036
 File Encoding         : 65001

 Date: 12/12/2026 10:00:00
*/

SET NAMES utf8mb4;
SET FOREIGN_KEY_CHECKS = 0;

-- ----------------------------
-- Table structure for nv_orders
-- ----------------------------
DROP TABLE IF EXISTS `nv_orders`;
CREATE TABLE `nv_orders`  (
  `id` bigint NOT NULL AUTO_INCREMENT,
  `user_id` int NOT NULL,
  `amount` decimal(10, 2) NOT NULL DEFAULT 0.00,
  `note` varchar(255) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci NULL DEFAULT NULL COMMENT '备注；带分号',
  `created_at` datetime NULL DEFAULT CURRENT_TIMESTAMP,
  PRIMARY KEY (`id`) USING BTREE,
  INDEX `idx_user`(`user_id` ASC) USING BTREE,
  CONSTRAINT `fk_nv_user` FOREIGN KEY (`user_id`) REFERENCES `nv_users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT
) ENGINE = InnoDB AUTO_INCREMENT = 3 CHARACTER SET = utf8mb4 COLLATE = utf8mb4_0900_ai_ci COMMENT = '订单' ROW_FORMAT = Dynamic;

-- ----------------------------
-- Records of nv_orders
-- ----------------------------
BEGIN;
INSERT INTO `nv_orders` VALUES (1, 1, 9.50, 'it\'s; ok', '2024-01-01 10:00:00');
INSERT INTO `nv_orders` VALUES (2, 2, 100.00, NULL, '2024-01-02 10:00:00');
COMMIT;

-- ----------------------------
-- Table structure for nv_users
-- ----------------------------
DROP TABLE IF EXISTS `nv_users`;
CREATE TABLE `nv_users`  (
  `id` int NOT NULL AUTO_INCREMENT,
  `name` varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci NOT NULL,
  PRIMARY KEY (`id`) USING BTREE
) ENGINE = InnoDB AUTO_INCREMENT = 3 CHARACTER SET = utf8mb4 COLLATE = utf8mb4_0900_ai_ci ROW_FORMAT = Dynamic;

-- ----------------------------
-- Records of nv_users
-- ----------------------------
BEGIN;
INSERT INTO `nv_users` VALUES (1, '张三');
INSERT INTO `nv_users` VALUES (2, 'O\'Brien\\path -- 不是注释 /* 也不是 */');
COMMIT;

-- ----------------------------
-- View structure for nv_v
-- ----------------------------
DROP VIEW IF EXISTS `nv_v`;
CREATE ALGORITHM = UNDEFINED SQL SECURITY DEFINER VIEW `nv_v` AS select `o`.`id` AS `id`,`u`.`name` AS `name`,`o`.`amount` AS `amount` from (`nv_orders` `o` join `nv_users` `u` on((`u`.`id` = `o`.`user_id`)));

-- ----------------------------
-- Procedure structure for nv_add
-- ----------------------------
DROP PROCEDURE IF EXISTS `nv_add`;
delimiter ;;
CREATE PROCEDURE `nv_add`(IN uid INT, IN amt DECIMAL(10,2))
BEGIN
  -- 过程里的注释; 带分号
  INSERT INTO nv_orders (user_id, amount) VALUES (uid, amt);
END
;;
delimiter ;

-- ----------------------------
-- Function structure for nv_total
-- ----------------------------
DROP FUNCTION IF EXISTS `nv_total`;
delimiter ;;
CREATE FUNCTION `nv_total`(uid INT)
 RETURNS decimal(12,2)
  READS SQL DATA 
BEGIN
  DECLARE t DECIMAL(12,2);
  SELECT IFNULL(SUM(amount), 0) INTO t FROM nv_orders WHERE user_id = uid;
  RETURN t;
END
;;
delimiter ;

-- ----------------------------
-- Triggers structure for table nv_orders
-- ----------------------------
DROP TRIGGER IF EXISTS `nv_orders_bi`;
delimiter ;;
CREATE TRIGGER `nv_orders_bi` BEFORE INSERT ON `nv_orders` FOR EACH ROW BEGIN
  IF NEW.amount < 0 THEN
    SET NEW.amount = 0;
  END IF;
END
;;
delimiter ;

SET FOREIGN_KEY_CHECKS = 1;
"#;

const CH_SETUP: &str = r#"CREATE DATABASE src;
CREATE TABLE src.events (id UInt64, name String, tags Array(String), attrs Map(String, UInt32), pair Tuple(Int32, String), opt Nullable(Float64),
  at DateTime64(3, 'UTC'), day Date, amount Decimal(18, 4), lc LowCardinality(String), kind Enum8('a' = 1, 'b\'q' = 2), uid UUID, fx FixedString(4),
  big UInt64 MATERIALIZED id * 2, shout String ALIAS concat(name, '!')) ENGINE = MergeTree ORDER BY id;
CREATE TABLE src.totals (kind String, n UInt64) ENGINE = SummingMergeTree ORDER BY kind;
CREATE MATERIALIZED VIEW src.mv_to TO src.totals AS SELECT toString(kind) AS kind, count() AS n FROM src.events GROUP BY kind;
CREATE MATERIALIZED VIEW src.mv_inner ENGINE = AggregatingMergeTree ORDER BY day AS SELECT day, countState() AS c FROM src.events GROUP BY day;
CREATE VIEW src.v_names AS SELECT id, name FROM src.events WHERE id < 10;
CREATE TABLE src.mem (k String, v Int32) ENGINE = Memory;
CREATE TABLE src.sink (x UInt8) ENGINE = Null;
INSERT INTO src.events (id, name, tags, attrs, pair, opt, at, day, amount, lc, kind, uid, fx) VALUES
 (1, 'it\'s "x"; \\ back\nline 中文 😀', ['a,b', 'c\'d', ''], {'k1': 1, 'k;2': 2}, (-5, 't(1)'), NULL, '2024-02-29 23:59:59.123', '2024-02-29', -12.3456, 'lc', 'b\'q', '123e4567-e89b-12d3-a456-426614174000', 'ab\0\xff'),
 (2, '', [], {}, (0, ''), 1.5e100, '1970-01-01 00:00:00.000', '1970-01-01', 0, '', 'a', '00000000-0000-0000-0000-000000000000', 'zzzz');
INSERT INTO src.events (id, name, tags, attrs, pair, opt, at, day, amount, lc, kind, uid, fx) SELECT number + 10, concat('n', toString(number)), [toString(number)], map('n', toUInt32(number)), (toInt32(number), 'p'), number / 3, toDateTime64('2024-01-01 00:00:00', 3, 'UTC') + number, toDate('2024-01-01') + number % 30, number / 7, 'x', 'a', generateUUIDv4(), 'abcd' FROM numbers(25000);
INSERT INTO src.mem VALUES ('a', 1), ('b', -2);
"#;

const CH_CHECKS: [&str; 6] = [
    "SELECT count(), sum(cityHash64(id, name, tags, attrs, pair, opt, at, day, amount, lc, kind, uid, fx, big, shout)) FROM src.events",
    "SELECT id, name, tags, attrs, pair, opt, at, day, amount, lc, kind, uid, hex(fx), big, shout FROM src.events WHERE id < 12 ORDER BY id",
    "SELECT kind, sum(n) FROM src.totals GROUP BY kind ORDER BY kind",
    "SELECT day, countMerge(c) FROM src.mv_inner GROUP BY day ORDER BY day",
    "SELECT * FROM src.mem ORDER BY k",
    "SELECT * FROM src.v_names ORDER BY id",
];

#[tokio::test]
#[ignore]
async fn clickhouse_dump_and_run_sql_file() {
    let srv = clickhouse();
    let sp = spec(ConnectionKind::ClickHouse, srv.port, "default", None, None);
    let (m, id) = session(&sp, false, false).await;
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    std::fs::write(file("setup.sql"), CH_SETUP).unwrap();
    run_clean(&m, &file("setup.sql"), None).await;
    let mut before = Vec::new();
    for q in CH_CHECKS {
        before.push(rows_of(&m, q).await);
    }
    assert_eq!(before[0][0][0], json!("25002"));

    let sum = dump_to(&m, "src", &file("src.sql"), DumpOptions::default()).await;
    assert_eq!((sum.tables, sum.views), (4, 3), "{sum:?}");
    assert!(sum.notes.len() == 1 && sum.notes[0].contains("Null") && sum.notes[0].contains("sink"), "{:?}", sum.notes);
    let text = std::fs::read_to_string(file("src.sql")).unwrap();
    assert!(std::str::from_utf8(text.as_bytes()).is_ok());
    assert!(text.contains("'ab\\0\\xFF'"), "不是合法 UTF-8 的字节要写成 \\xHH");
    assert!(!text.contains(".inner") && !text.contains("`big`,") && !text.contains("`shout`)"), "内部表、算出来的列不该导出");
    assert_eq!(text.matches("INSERT INTO `src`.`events` (").count(), 3, "25002 行应该拼成 3 条 INSERT");
    // 视图排在表后面，物化视图排在最后
    let pos = |s: &str| text.find(s).unwrap_or_else(|| panic!("文件里没有 {s}"));
    assert!(pos("CREATE TABLE src.totals") < pos("CREATE VIEW src.v_names") && pos("CREATE VIEW src.v_names") < pos("CREATE MATERIALIZED VIEW src.mv_to"));

    sql_ok(&m, "DROP DATABASE src SYNC").await;
    run_clean(&m, &file("src.sql"), None).await;
    for (q, want) in CH_CHECKS.iter().zip(&before) {
        assert_eq!(&rows_of(&m, q).await, want, "{q}");
    }
    // 物化视图导回来之后还在工作
    sql_ok(&m, "INSERT INTO src.events (id, name, kind, day) VALUES (99999, 'new', 'b\\'q', '2030-01-01')").await;
    assert_eq!(one(&m, "SELECT sum(n) FROM src.totals WHERE kind = 'b\\'q'").await, "2");
    assert_eq!(one(&m, "SELECT countMerge(c) FROM src.mv_inner WHERE day = '2030-01-01'").await, "1");

    // 取消：不留文件
    let cancel = AtomicBool::new(false);
    let stop_after = |p: JobProgress| {
        if p.rows >= 1000 {
            cancel.store(true, AtomicOrdering::Relaxed);
        }
    };
    let e = m.dump(id.clone(), "src".into(), file("c.sql").to_str().unwrap().into(), DumpOptions::default(), &cancel, &stop_after).await.unwrap_err();
    assert!(matches!(e, AppError::Cancelled), "{e}");
    assert!(!file("c.sql").exists() && !file("c.sql.qimen-part").exists());
    assert_eq!(one(&m, "SELECT count() FROM src.events").await, "25003");

    // 文件里的 USE：后面的语句落在那个库里
    std::fs::write(file("use.sql"), "CREATE DATABASE other;\nUSE other;\nCREATE TABLE t (a UInt8) ENGINE = Memory;\nINSERT INTO t VALUES (1), (2);\n").unwrap();
    run_clean(&m, &file("use.sql"), None).await;
    assert_eq!(one(&m, "SELECT count() FROM other.t").await, "2");

    // 新建 / 删除数据库，表的改名、清空、删除
    assert_eq!(m.database_options(id.clone()).await.unwrap().kinds, vec!["database"]);
    m.database_create(id.clone(), DatabaseDef { name: "newdb".into(), ..Default::default() }).await.unwrap();
    assert!(m.schemas(id.clone()).await.unwrap().iter().any(|s| s.name == "newdb"));
    m.table_op(id.clone(), "other".into(), "t".into(), TableOp::Rename { to: "t2".into() }, false).await.unwrap();
    m.table_op(id.clone(), "other".into(), "t2".into(), TableOp::Truncate, false).await.unwrap();
    assert_eq!(one(&m, "SELECT count() FROM other.t2").await, "0");
    m.table_op(id.clone(), "other".into(), "t2".into(), TableOp::Drop, false).await.unwrap();
    m.table_op(id.clone(), "src".into(), "v_names".into(), TableOp::Drop, false).await.unwrap();
    assert!(m.database_drop(id.clone(), "system".into(), "system".into()).await.is_err());
    m.database_drop(id.clone(), "newdb".into(), "newdb".into()).await.unwrap();
    assert!(!m.schemas(id.clone()).await.unwrap().iter().any(|s| s.name == "newdb"));
}

async fn query_in_db(m: &DbManager, db: Option<&str>, sql: &str) -> Vec<super::ResultSet> {
    m.query_in("c".into(), sql.into(), db.map(str::to_string), None, false).await.unwrap()
}

fn last_cell(sets: &[super::ResultSet]) -> String {
    let s = sets.last().unwrap();
    assert!(s.error.is_none(), "{:?}", s.error);
    cell_str(&s.rows[0][0])
}

/// 每个查询页自己选的库：语句就在那个库里执行，几个查询页互不串；批里的 USE 只管这一批。
/// 服务器断开之后的报错带着「连接断了」的记号（界面上据此给「重新连接」）
#[tokio::test]
#[ignore]
async fn query_tabs_run_in_their_own_database() {
    // ---- MySQL：连接没有默认库 ----
    let srv = mysqld();
    let (m, _) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), false, false).await;
    sql_ok(&m, "CREATE DATABASE qa; CREATE DATABASE qb; CREATE TABLE qa.t (v VARCHAR(8)); CREATE TABLE qb.t (v VARCHAR(8)); INSERT INTO qa.t VALUES ('in-a'); INSERT INTO qb.t VALUES ('in-b')").await;
    // 没选库：和以前一样，不带库名的表查不了
    let r = query_in_db(&m, None, "SELECT v FROM t").await;
    assert!(r[0].error.as_deref().is_some_and(|e| e.contains("1046")) && !r[0].lost, "{r:?}");
    assert_eq!(last_cell(&query_in_db(&m, Some("qa"), "SELECT v FROM t").await), "in-a");
    assert_eq!(last_cell(&query_in_db(&m, Some("qb"), "SELECT v FROM t").await), "in-b");
    // 另一个查询页刚在 qb 里跑过，这一页仍然在 qa
    assert_eq!(last_cell(&query_in_db(&m, Some("qa"), "SELECT v FROM t").await), "in-a");
    // 批里的 USE 只管这一批后面的语句（小写、带反引号也认），下一批回到这一页选的库
    assert_eq!(last_cell(&query_in_db(&m, Some("qa"), "use `qb`; SELECT v FROM t").await), "in-b");
    assert_eq!(last_cell(&query_in_db(&m, Some("qa"), "SELECT v FROM t").await), "in-a");
    // 不指定库的老调用方式：USE 之后会话记住；指定了库的那一页不受它影响，也不把它带偏
    sql_ok(&m, "USE qb").await;
    assert_eq!(one(&m, "SELECT v FROM t").await, "in-b");
    assert_eq!(last_cell(&query_in_db(&m, Some("qa"), "SELECT v FROM t").await), "in-a");
    assert_eq!(one(&m, "SELECT v FROM t").await, "in-b");
    // 选的库不存在：说清原因，不算「连接断了」
    let r = query_in_db(&m, Some("nope"), "SELECT 1").await;
    assert!(r[0].error.as_deref().is_some_and(|e| e.contains("nope")) && !r[0].lost, "{r:?}");
    // 保活：连接好着的时候不报错
    m.ping("c").await.unwrap();
    // 闲太久被服务器掐掉的连接（wait_timeout）：服务器是先回一个错误包（4031）再断开的，这也要算「连接断了」
    let (idle, _) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), false, false).await;
    sql_ok(&idle, "SET SESSION wait_timeout = 1").await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let r = query_in_db(&idle, None, "SELECT 1").await;
    assert!(r[0].lost, "闲太久被 MySQL 断开之后的报错没有带上记号：{r:?}");
    assert!(matches!(idle.ping("c").await, Err(AppError::Ssh(_))), "保活要能认出闲太久被断开的连接");
    // 服务器没了
    drop(srv);
    let started = std::time::Instant::now();
    let r = query_in_db(&m, Some("qa"), "SELECT 1").await;
    assert!(r[0].lost && r[0].error.is_some(), "MySQL 断开之后的报错没有带上记号：{r:?}");
    assert!(started.elapsed() < Duration::from_secs(8), "服务器没了之后等了 {:?} 才报错", started.elapsed());
    assert!(matches!(m.ping("c").await, Err(AppError::Ssh(_))), "保活要能认出连接已经断了");

    // ---- PostgreSQL：选的是模式（search_path）----
    let pg = postgres();
    let (p, _) = session(&spec(ConnectionKind::Postgres, pg.port, "postgres", None, Some("postgres")), false, false).await;
    sql_ok(&p, "CREATE SCHEMA s1; CREATE SCHEMA s2; CREATE TABLE s1.t (v text); CREATE TABLE s2.t (v text); INSERT INTO s1.t VALUES ('in-s1'); INSERT INTO s2.t VALUES ('in-s2')").await;
    assert_eq!(last_cell(&query_in_db(&p, Some("s1"), "SELECT v FROM t").await), "in-s1");
    assert_eq!(last_cell(&query_in_db(&p, Some("s2"), "SELECT v FROM t").await), "in-s2");
    assert_eq!(last_cell(&query_in_db(&p, Some("s1"), "SELECT v FROM t").await), "in-s1");
    p.ping("c").await.unwrap();
    // 闲太久被服务器掐掉的连接（idle_session_timeout，PostgreSQL 14 起）
    let (idle, _) = session(&spec(ConnectionKind::Postgres, pg.port, "postgres", None, Some("postgres")), false, false).await;
    sql_ok(&idle, "SET idle_session_timeout = '1s'").await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let r = query_in_db(&idle, None, "SELECT 1").await;
    assert!(r[0].lost, "闲太久被 PostgreSQL 断开之后的报错没有带上记号：{r:?}");
    assert!(matches!(idle.ping("c").await, Err(AppError::Ssh(_))), "保活要能认出闲太久被断开的连接");
    drop(pg);
    let pinged = p.ping("c").await;
    assert!(matches!(pinged, Err(AppError::Ssh(_))), "保活要能认出连接已经断了：{pinged:?}");
    let started = std::time::Instant::now();
    let r = query_in_db(&p, Some("s1"), "SELECT 1").await;
    assert!(r[0].lost && r[0].error.as_deref().is_some_and(|e| e.contains("断开")), "PostgreSQL 断开之后的报错没有带上记号：{r:?}");
    // 原来会空转 30 秒，最后报一句「结果被截断后…」
    assert!(started.elapsed() < Duration::from_secs(8), "服务器没了之后等了 {:?} 才报错", started.elapsed());
    // 再来一次：直接说连接断了，同样带着记号
    let r = query_in_db(&p, Some("s1"), "SELECT 1").await;
    assert!(r[0].lost && r[0].error.as_deref().is_some_and(|e| e.contains("重新连接")), "{r:?}");

    // ---- ClickHouse：每条语句各带各的库 ----
    let ch = clickhouse();
    let (c, _) = session(&spec(ConnectionKind::ClickHouse, ch.port, "default", None, None), false, false).await;
    sql_ok(&c, "CREATE DATABASE qa; CREATE DATABASE qb; CREATE TABLE qa.t (v String) ENGINE = Memory; CREATE TABLE qb.t (v String) ENGINE = Memory; INSERT INTO qa.t VALUES ('in-a'); INSERT INTO qb.t VALUES ('in-b')").await;
    assert_eq!(last_cell(&query_in_db(&c, Some("qa"), "SELECT v FROM t").await), "in-a");
    assert_eq!(last_cell(&query_in_db(&c, Some("qb"), "SELECT v FROM t").await), "in-b");
    assert_eq!(last_cell(&query_in_db(&c, Some("qa"), "USE qb; SELECT v FROM t").await), "in-b");
    assert_eq!(last_cell(&query_in_db(&c, Some("qa"), "SELECT v FROM t").await), "in-a");
}

/// 查询页拆语句、把关（只读 / 生产确认）按 PostgreSQL 自己的规矩来。
/// 原来用的是按 MySQL 写的拆法（反斜杠是转义、# 是注释）：`SELECT 'C:\'; DROP TABLE t` 整段被当成一条只读的 SELECT，
/// 只读连接上表真的被删了；`#>>` 之后的内容被当成注释丢掉；函数体被里面的分号拆断
#[tokio::test]
#[ignore]
async fn postgres_query_page_splits_and_guards_by_postgres_rules() {
    let srv = postgres();
    let sp = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    let (m, _) = session(&sp, false, false).await;
    sql_ok(&m, "CREATE TABLE t1 (a int, note text); CREATE TABLE t2 (a int); INSERT INTO t1 VALUES (1, 'x'), (2, 'y'); INSERT INTO t2 VALUES (1)").await;
    let ok = |sets: &[super::ResultSet]| sets.iter().all(|s| s.error.is_none());

    // 只读连接：反斜杠结尾的字符串后面的 DROP 是另一条语句——整批拒绝，表还在
    let (ro, id) = session(&sp, false, true).await;
    let e = ro.query(id.clone(), r"SELECT 'C:\' AS p; DROP TABLE t1".into(), None, false).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(ref m) if m.contains("只读")), "{e}");
    assert_eq!(one(&m, "SELECT count(*) FROM pg_tables WHERE tablename = 't1'").await, "1", "只读连接上表被删了");
    // 别的会改数据的写法也拦：EXPLAIN ANALYZE 会真的执行一遍；CTE 里面改数据；SELECT … INTO 建表；注释里的 WHERE 不算
    for sql in ["EXPLAIN ANALYZE DELETE FROM t1", "WITH d AS (DELETE FROM t1 RETURNING *) SELECT count(*) FROM d", "SELECT * INTO t3 FROM t1", "DELETE FROM t1 -- WHERE a = 1"] {
        let e = ro.query(id.clone(), sql.into(), None, false).await.unwrap_err();
        assert!(matches!(e, AppError::Invalid(ref m) if m.contains("只读")), "{sql} → {e}");
    }
    assert_eq!(one(&m, "SELECT count(*) FROM t1").await, "2");
    // 只读的照常执行：不带 ANALYZE 的 EXPLAIN、分析 SELECT、# 开头的运算符（原来从 # 起被当成注释丢掉）、带反斜杠和分号的字符串
    let sets = ro
        .query(id.clone(), r#"EXPLAIN DELETE FROM t1; EXPLAIN ANALYZE SELECT * FROM t1; SELECT '{"a":{"b":"深"}}'::jsonb #>> '{a,b}' AS v; SELECT 'C:\' || ';' AS p"#.into(), None, false)
        .await
        .unwrap();
    assert!(sets.len() == 4 && ok(&sets), "{:?}", sets.iter().map(|s| (&s.statement, &s.error)).collect::<Vec<_>>());
    assert_eq!(cell_str(&sets[2].rows[0][0]), "深");
    assert_eq!(cell_str(&sets[3].rows[0][0]), r"C:\;");
    assert_eq!(one(&m, "SELECT count(*) FROM t1").await, "2", "EXPLAIN 不该真的删");

    // 生产连接：同样的写法要先确认；确认之前这一批一条都不执行
    let (p, pid) = session(&sp, true, false).await;
    for sql in [
        r"SELECT 'C:\' AS p; DROP TABLE t2",
        "DELETE FROM t1 -- WHERE a = 1",
        "UPDATE t1 SET note = 'where'",
        "EXPLAIN ANALYZE DELETE FROM t1",
        "WITH d AS (DELETE FROM t1 RETURNING *) SELECT count(*) FROM d",
        r"INSERT INTO t2 VALUES (9); UPDATE t1 SET note = E'it\'s' /* WHERE a = 1 */",
    ] {
        let e = p.query(pid.clone(), sql.into(), None, false).await.unwrap_err();
        assert!(matches!(e, AppError::NeedsConfirm(_)), "{sql} → {e}");
    }
    assert_eq!(one(&m, "SELECT count(*) FROM pg_tables WHERE tablename = 't2'").await, "1");
    assert_eq!(one(&m, "SELECT count(*) FROM t2").await, "1", "被拦下的那一批里前面的 INSERT 不应该执行");
    // 带 WHERE 的不问
    let sets = p.query(pid.clone(), r"UPDATE t1 SET note = 'C:\' WHERE a = 1; SELECT note FROM t1 WHERE a = 1".into(), None, false).await.unwrap();
    assert!(sets.len() == 2 && ok(&sets));
    assert_eq!(cell_str(&sets[1].rows[0][0]), r"C:\");
    // 确认之后放行
    let sets = p.query(pid.clone(), r"SELECT 'C:\' AS p; DROP TABLE t2".into(), None, true).await.unwrap();
    assert!(sets.len() == 2 && ok(&sets));
    assert_eq!(one(&m, "SELECT count(*) FROM pg_tables WHERE tablename = 't2'").await, "0");

    // DO 块、带正文的函数：美元引号里的分号不拆（原来在查询页里执行不了）；函数的正文原样存进去，注释还在
    let sets = m
        .query("c".into(), "DO $$ BEGIN PERFORM 1; PERFORM 2; END $$; CREATE FUNCTION f1(n int) RETURNS int AS $body$\nBEGIN\n  -- 加一\n  RETURN n + 1;\nEND;\n$body$ LANGUAGE plpgsql; SELECT f1(41) AS v".into(), None, true)
        .await
        .unwrap();
    assert!(sets.len() == 3 && ok(&sets), "{:?}", sets.iter().map(|s| (&s.statement, &s.error)).collect::<Vec<_>>());
    assert_eq!(cell_str(&sets[2].rows[0][0]), "42");
    assert!(one(&m, "SELECT prosrc FROM pg_proc WHERE proname = 'f1'").await.contains("-- 加一"));
    // 语句里的注释不发给服务器（和原来一样），提示留着
    let sets = m.query("c".into(), "SELECT /*+ SeqScan(t1) */ count(*) /* 行数 */ FROM t1 -- 尾巴".into(), None, true).await.unwrap();
    assert_eq!(sets[0].statement, "SELECT /*+ SeqScan(t1) */ count(*)   FROM t1");

    // 库上把 standard_conforming_strings 关了（老系统会这么配）：我们的连接照样按「反斜杠不是转义」来。
    // 不然服务器会把 'a\' ' 读成一个字符串，后面的 DROP 就成了一条真的语句——而我们看到的它在字符串里，只读连接也拦不住
    sql_ok(&m, "CREATE TABLE t9 (a int); ALTER DATABASE postgres SET standard_conforming_strings = off").await;
    let (ro2, rid2) = session(&sp, false, true).await;
    assert_eq!(cell_str(&ro2.query(rid2.clone(), "SHOW standard_conforming_strings".into(), None, false).await.unwrap()[0].rows[0][0]), "on");
    let sets = ro2.query(rid2.clone(), r"SELECT 'a\' ' ; DROP TABLE t9 ; SELECT ''".into(), None, false).await.unwrap();
    assert!(sets.len() == 1 && sets[0].error.is_some(), "{:?}", sets.iter().map(|s| (&s.statement, &s.error)).collect::<Vec<_>>());
    assert_eq!(one(&m, "SELECT count(*) FROM pg_tables WHERE tablename = 't9'").await, "1", "只读连接上表被删了");
    // 带反斜杠的值照原样写进去、读出来
    let (w2, wid2) = session(&sp, false, false).await;
    let sets = w2.query(wid2.clone(), r"INSERT INTO t9 VALUES (1); SELECT 'C:\new\' || 'x' AS p".into(), None, false).await.unwrap();
    assert_eq!(cell_str(&sets[1].rows[0][0]), r"C:\new\x");

    // psql 的命令、后面跟着数据的 COPY：整批拒绝并说明，前面的语句也不执行
    let e = m.query("c".into(), "INSERT INTO t1 VALUES (5, 'z');\n\\d t1".into(), None, true).await.unwrap_err();
    assert!(e.to_string().contains("psql") && e.to_string().contains("\\d t1"), "{e}");
    let e = m.query("c".into(), "INSERT INTO t1 VALUES (5, 'z'); COPY t1 FROM stdin;\n7\tq\n\\.\n".into(), None, true).await.unwrap_err();
    assert!(e.to_string().contains("运行 SQL 文件"), "{e}");
    assert_eq!(one(&m, "SELECT count(*) FROM t1 WHERE a = 5").await, "0");
}

/// 同一件事在 MySQL 上：注释、字符串里的 where 不算 WHERE；会被执行的注释（`/*! … */`）里的语句也要把关、也真的会执行；
/// `DELIMITER`、`1--1`、给优化器的提示按 MySQL 的规矩来
#[tokio::test]
#[ignore]
async fn mysql_query_page_splits_and_guards_by_mysql_rules() {
    let srv = mysqld();
    let sp = spec(ConnectionKind::Mysql, srv.port, "root", None, None);
    let (m, _) = session(&sp, false, false).await;
    sql_ok(&m, "CREATE DATABASE g2; USE g2; CREATE TABLE t (a INT, note VARCHAR(40)); INSERT INTO t VALUES (1, 'x'), (2, 'y')").await;

    let (p, pid) = session(&sp, true, false).await;
    p.query(pid.clone(), "USE g2".into(), None, false).await.unwrap();
    for sql in [
        "DELETE FROM t -- where a = 1",
        "UPDATE t SET a = 0 /* where */",
        "UPDATE t SET note = 'where'",
        r"UPDATE t SET note = 'x\' where '",
        "/*!50003 DROP TABLE t */",
        "DELETE FROM t /*!99999 WHERE a = 1 */",
        "UPDATE t SET a = (SELECT 1 FROM dual WHERE 1 = 1)",
        "INSERT INTO t VALUES (9, 'z'); /* 清空 */ TRUNCATE t",
    ] {
        let e = p.query(pid.clone(), sql.into(), None, false).await.unwrap_err();
        assert!(matches!(e, AppError::NeedsConfirm(_)), "{sql} → {e}");
    }
    assert_eq!(one(&m, "SELECT COUNT(*) FROM g2.t").await, "2", "没确认之前什么都不该执行");
    // 不危险的不问：WHERE 在字符串后面、反斜杠转义的引号
    let sets = p.query(pid.clone(), r"UPDATE t SET note = 'it\'s; ok' WHERE a = 1; SELECT note FROM t WHERE a = 1".into(), None, false).await.unwrap();
    assert!(sets.len() == 2 && sets.iter().all(|s| s.error.is_none()));
    assert_eq!(cell_str(&sets[1].rows[0][0]), "it's; ok");

    // 只读连接：会被执行的注释里的写操作、改全局设置都拦；mysqldump 开头那种只管会话的照常
    let (ro, rid) = session(&sp, false, true).await;
    for sql in ["/*!50003 DROP TABLE g2.t */", "/*!40000 ALTER TABLE g2.t DISABLE KEYS */", "SET GLOBAL max_connections = 300", "SELECT * FROM g2.t INTO OUTFILE '/tmp/qimen-should-not-exist'"] {
        let e = ro.query(rid.clone(), sql.into(), None, false).await.unwrap_err();
        assert!(matches!(e, AppError::Invalid(ref m) if m.contains("只读")), "{sql} → {e}");
    }
    let sets = ro.query(rid.clone(), "/*!40101 SET NAMES utf8mb4 */; SELECT /*!40001 SQL_NO_CACHE */ COUNT(*) FROM g2.t; SELECT 1--1 AS v; SELECT /*+ MAX_EXECUTION_TIME(5000) */ 2 AS h # 尾巴".into(), None, false).await.unwrap();
    assert!(sets.len() == 4 && sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().map(|s| (&s.statement, &s.error)).collect::<Vec<_>>());
    assert_eq!(cell_str(&sets[1].rows[0][0]), "2");
    // 1--1 是算式（原来 --1 被当成注释，结果是 1）
    assert_eq!(cell_str(&sets[2].rows[0][0]), "2");
    assert_eq!(sets[3].statement, "SELECT /*+ MAX_EXECUTION_TIME(5000) */ 2 AS h");

    // 会被执行的注释真的会执行（原来被当成普通注释整个丢掉，这种语句等于没执行）
    sql_ok(&m, "USE g2; /*!50003 CREATE TABLE ec (a INT) */; CREATE TABLE eng (a INT) /*!50100 ENGINE=MyISAM */").await;
    assert_eq!(one(&m, "SELECT COUNT(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'g2' AND TABLE_NAME = 'ec'").await, "1");
    assert_eq!(one(&m, "SELECT ENGINE FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'g2' AND TABLE_NAME = 'eng'").await, "MyISAM");
    // DELIMITER：存储过程整个是一条（原来被正文里的分号拆断），正文里的注释存得进去
    sql_ok(&m, "USE g2;\nDELIMITER //\nCREATE PROCEDURE bump(IN n INT)\nBEGIN\n  -- 先加一\n  UPDATE t SET a = a + n WHERE a = 1;\n  SELECT COUNT(*) FROM t;\nEND//\nDELIMITER ;\nCALL bump(10)").await;
    assert_eq!(one(&m, "SELECT COUNT(*) FROM g2.t WHERE a = 11").await, "1");
    assert!(one(&m, "SELECT ROUTINE_DEFINITION FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = 'g2' AND ROUTINE_NAME = 'bump'").await.contains("-- 先加一"));
}

/// SQLite：触发器在查询页里整个是一条（原来被正文里的分号拆断）；反斜杠不是转义，后面的 DROP 逃不过确认
#[tokio::test]
#[ignore]
async fn sqlite_query_page_keeps_triggers_whole_and_guards_by_sqlite_rules() {
    let (_dir, path) = sqlite_temp();
    let sp = spec(ConnectionKind::Sqlite, 0, "", None, Some(&path));
    let (m, _) = session(&sp, false, false).await;
    let sets = m
        .query(
            "c".into(),
            "CREATE TABLE t (a INTEGER); CREATE TABLE log (n INTEGER);\n\
             CREATE TRIGGER tr AFTER INSERT ON t BEGIN\n  -- 记两笔\n  INSERT INTO log VALUES (NEW.a);\n  INSERT INTO log VALUES (NEW.a * 10);\nEND;\n\
             INSERT INTO t VALUES (7); SELECT group_concat(n) FROM (SELECT n FROM log ORDER BY n)"
                .into(),
            None,
            true,
        )
        .await
        .unwrap();
    assert!(sets.len() == 5 && sets.iter().all(|s| s.error.is_none()), "{:?}", sets.iter().map(|s| (&s.statement, &s.error)).collect::<Vec<_>>());
    assert_eq!(cell_str(&sets[4].rows[0][0]), "7,70");
    assert!(one(&m, "SELECT sql FROM sqlite_master WHERE name = 'tr'").await.contains("-- 记两笔"));

    let (p, pid) = session(&sp, true, false).await;
    for sql in [r"SELECT 'C:\' AS p; DROP TABLE t", "DELETE FROM t -- WHERE a = 7", "UPDATE t SET a = 'where'"] {
        let e = p.query(pid.clone(), sql.into(), None, false).await.unwrap_err();
        assert!(matches!(e, AppError::NeedsConfirm(_)), "{sql} → {e}");
    }
    assert_eq!(one(&m, "SELECT count(*) FROM t").await, "1");
    let sets = p.query(pid.clone(), r"SELECT 'C:\' || ';' AS p; SELECT 2".into(), None, false).await.unwrap();
    assert_eq!((sets.len(), cell_str(&sets[0].rows[0][0])), (2, r"C:\;".to_string()));
}

/// 结果超过行数上限时只取前面的——不能因此把用户的事务、把这条语句本身悄悄作废。
///
/// 原来一到上限就请服务器「取消」这条语句。①在事务里：取消让整个事务进入失败状态，那个报错又被吞掉了，
/// 之后的 COMMIT 服务器回的是 ROLLBACK（不算出错）——界面上一路都是成功，改动其实没了；
/// ②`DELETE … RETURNING` 这类会改数据又返回很多行的：语句被取消、整条回滚，界面上却是「前 500 行，成功」
#[tokio::test]
#[ignore]
async fn postgres_truncating_a_result_never_quietly_undoes_the_users_work() {
    let srv = postgres();
    let sp = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    let (m, id) = session(&sp, false, false).await;
    sql_ok(
        &m,
        "CREATE TABLE big (id int PRIMARY KEY, pad text); INSERT INTO big SELECT g, repeat('x', 200) FROM generate_series(1, 300000) g; \
         CREATE TABLE acct (id int PRIMARY KEY, n int); INSERT INTO acct VALUES (1, 0); \
         CREATE TABLE par (id int PRIMARY KEY, pad text); INSERT INTO par SELECT g, repeat('x', 100) FROM generate_series(1, 200000) g; \
         CREATE TABLE kid (pid int REFERENCES par DEFERRABLE INITIALLY DEFERRED)",
    )
    .await;
    let q = |sql: &str| m.query(id.clone(), sql.to_string(), Some(500), true);
    let fine = |sets: &[super::ResultSet]| sets.iter().all(|s| s.error.is_none());
    // 另一条连接：看提交了的数据
    let (other, _) = session(&sp, false, false).await;

    // ① 事务里改了数据，再看一张大表（被截断），然后提交：改动要在
    let sets = q("BEGIN; UPDATE acct SET n = 7 WHERE id = 1").await.unwrap();
    assert!(fine(&sets), "{:?}", sets.iter().map(|s| &s.error).collect::<Vec<_>>());
    let sets = q("SELECT * FROM big").await.unwrap();
    assert!(fine(&sets) && sets[0].truncated && sets[0].rows.len() == 500, "{:?}", sets[0].error);
    let sets = q("COMMIT").await.unwrap();
    assert!(fine(&sets), "{:?}", sets[0].error);
    assert_eq!(one(&other, "SELECT n FROM acct WHERE id = 1").await, "7", "事务里看了一眼大表，提交之后改动没了");

    // ② 不在事务里：DELETE … RETURNING 返回的行超过上限。界面上说成功，那就要真的删掉。
    //    服务器是先整条做完、再把结果发回来的，发的途中不理会取消；但提交时还有活要干的（这里是延迟检查的外键，
    //    每删一行查一次）会被那个还挂着的取消打断——整条 DELETE 回滚，界面上却是「前 500 行，成功」
    let sets = q("DELETE FROM par RETURNING *").await.unwrap();
    assert!(fine(&sets) && sets[0].truncated && sets[0].rows.len() == 500, "{:?}", sets[0].error);
    assert_eq!(one(&other, "SELECT count(*) FROM par").await, "0", "说是成功了，行却还在");

    // ③ 不在事务里的纯查询：照旧请服务器停下，不用把读不完的结果读完（两张表交叉连接，九百亿行）；之后连接照常能用
    let t0 = std::time::Instant::now();
    let sets = q("SELECT a.id FROM big a, big b").await.unwrap();
    assert!(fine(&sets) && sets[0].truncated && sets[0].rows.len() == 500, "{:?}", sets[0].error);
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
    assert_eq!(one(&m, "SELECT n FROM acct WHERE id = 1").await, "7");

    // ④ 事务里只是「读完丢掉」的途中用户点了停止：这条语句没做成，要照实报出来（原来截断之后的报错一律吞掉）
    assert!(fine(&q("BEGIN").await.unwrap()));
    let (res, _) = tokio::join!(q("SELECT a.id FROM big a, big b"), async {
        tokio::time::sleep(Duration::from_millis(800)).await;
        m.cancel(id.clone()).await
    });
    let sets = res.unwrap();
    assert!(sets[0].error.is_some(), "被停下来的语句不能算成功");
    assert!(fine(&q("ROLLBACK").await.unwrap()));

    // ⑤ 事务里换过模式、事务又出了错：ROLLBACK 要发得出去（原来先发的那句 SET search_path 自己就报错，ROLLBACK 永远发不出去）；
    //    事务里设的 search_path 跟着回滚掉了，之后要重新设（原来以为还是上次设的那个，语句悄悄跑到另一个模式里）
    sql_ok(&m, "CREATE SCHEMA s1; CREATE SCHEMA s2; CREATE TABLE s1.t (v text); CREATE TABLE s2.t (v text); INSERT INTO s1.t VALUES ('one'); INSERT INTO s2.t VALUES ('two')").await;
    let qin = |sql: &str, schema: &str| m.query_in(id.clone(), sql.to_string(), Some(schema.to_string()), Some(500), true);
    assert_eq!(cell_str(&qin("SELECT v FROM t", "s1").await.unwrap()[0].rows[0][0]), "one");
    assert!(fine(&qin("BEGIN", "s1").await.unwrap()));
    assert_eq!(cell_str(&qin("SELECT v FROM t", "s2").await.unwrap()[0].rows[0][0]), "two");
    assert!(qin("SELECT 1/0", "s2").await.unwrap()[0].error.is_some());
    let sets = qin("ROLLBACK", "s1").await.unwrap();
    assert!(fine(&sets), "事务作废之后换了模式，ROLLBACK 发不出去：{:?}", sets[0].error);
    assert_eq!(cell_str(&qin("SELECT v FROM t", "s2").await.unwrap()[0].rows[0][0]), "two", "回滚之后语句跑到了另一个模式里");

    // ⑥ COPY … TO STDOUT：服务器会把数据直接流回来，这里的查询通道接不住——原来发过去之后连接当场就断了，要重新连接。
    //    查询页里整批拒绝（一条都不执行），连接照常能用
    let e = q("CREATE TABLE never_made (a int); COPY (SELECT 1) TO STDOUT").await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(ref t) if t.contains("COPY … TO STDOUT") && t.contains("都没有执行")), "{e}");
    assert_eq!(one(&m, "SELECT count(*) FROM pg_tables WHERE tablename = 'never_made'").await, "0");
    //    SQL 文件里的：跳过并提醒，后面的语句照常执行（原来那条连接断了，后面的全都执行不了）
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("copy.sql");
    std::fs::write(&f, "CREATE TABLE cp (a int);\nCOPY cp TO STDOUT WITH (FORMAT csv, DELIMITER ';');\nINSERT INTO cp VALUES (1);\n").unwrap();
    let sum = run_file(&m, &f, None, false).await;
    assert_eq!((sum.statements, sum.failed), (2, 0), "{:?}", sum.errors);
    assert!(sum.notes.iter().any(|n| n.contains("COPY … TO STDOUT")), "{:?}", sum.notes);
    assert_eq!(one(&m, "SELECT count(*) FROM cp").await, "1");
}

/// 大整数（雪花 ID）每一位都在；表格里改那一行，改到的就是它
#[tokio::test]
#[ignore]
async fn mysql_big_ids_keep_every_digit() {
    let srv = mysqld();
    let (m, id) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), false, false).await;
    sql_ok(
        &m,
        "CREATE DATABASE big; CREATE TABLE big.t (id BIGINT PRIMARY KEY, u BIGINT UNSIGNED, n INT, name VARCHAR(20)); \
         INSERT INTO big.t VALUES (1765432109876543211, 18446744073709551615, 7, 'a'), (1765432109876543200, 9007199254740991, 8, 'b'), (-9007199254740993, 5, 9, 'c')",
    )
    .await;
    let sets = m.query(id.clone(), "SELECT id, u, n FROM big.t ORDER BY name".into(), None, true).await.unwrap();
    // 界面存不准的给字符串；存得准的照旧是数字
    assert_eq!(
        sets[0].rows,
        vec![
            vec![json!("1765432109876543211"), json!("18446744073709551615"), json!(7)],
            vec![json!("1765432109876543200"), json!(9_007_199_254_740_991u64), json!(8)],
            vec![json!("-9007199254740993"), json!(5), json!(9)],
        ]
    );
    // 原来界面拿到的是 1765432109876543200（被取整了）：改 a 这一行，实际改到的是 b
    let edits = vec![RowEdit::Update { key: vec![cv("id", json!("1765432109876543211"))], set: vec![cv("name", json!("changed"))] }];
    m.edit_apply(id.clone(), "big".into(), "t".into(), edits, false).await.unwrap();
    assert_eq!(one(&m, "SELECT GROUP_CONCAT(name ORDER BY n) FROM big.t").await, "changed,b,c");
}

/// 主键列名要带引号的表（名字里有大写字母、是保留字、是中文）也认得出主键；大整数每一位都在
#[tokio::test]
#[ignore]
async fn postgres_quoted_key_names_and_big_ids() {
    let srv = postgres();
    let sp = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    let (m, id) = session(&sp, false, false).await;
    // EF Core、TypeORM 建的表就是这样
    sql_ok(
        &m,
        r#"CREATE TABLE "Users" ("Id" bigint PRIMARY KEY, "userName" text NOT NULL, "order" int UNIQUE NOT NULL, "备注" text);
           INSERT INTO "Users" VALUES (1765432109876543211, 'a', 1, NULL), (1765432109876543200, 'b', 2, NULL), (42, 'c', 3, NULL);
           CREATE INDEX users_lower ON "Users" (lower("userName"), "备注")"#,
    )
    .await;
    let idx = m.indexes(id.clone(), "public".into(), "Users".into()).await.unwrap();
    // 原来给的是 "Id"（带着双引号），和列清单里的 Id 对不上，这张表被当成「没有主键」
    assert_eq!(idx.iter().find(|i| i.kind == "primary").map(|i| i.columns.clone()), Some(vec!["Id".to_string()]), "{idx:?}");
    assert!(idx.iter().any(|i| i.unique && i.columns == ["order"]), "{idx:?}");
    // 表达式索引的那一项还是表达式的写法，普通列是列自己的名字
    assert_eq!(idx.iter().find(|i| i.name == "users_lower").map(|i| i.columns.clone()), Some(vec![r#"lower("userName")"#.to_string(), "备注".to_string()]), "{idx:?}");

    let sets = m.query(id.clone(), r#"SELECT "Id" FROM "Users" ORDER BY "order""#.into(), None, true).await.unwrap();
    assert_eq!(sets[0].rows, vec![vec![json!("1765432109876543211")], vec![json!("1765432109876543200")], vec![json!(42)]]);
    // 表格里改 a 这一行：认得出主键，改到的就是它
    let edits = vec![RowEdit::Update { key: vec![cv("Id", json!("1765432109876543211"))], set: vec![cv("userName", json!("changed"))] }];
    m.edit_apply(id.clone(), "public".into(), "Users".into(), edits, false).await.unwrap();
    assert_eq!(one(&m, r#"SELECT string_agg("userName", ',' ORDER BY "order") FROM "Users""#).await, "changed,b,c");
}

/// 大整数每一位都在；勾了「只读」的连接，文件真的按只读打开
#[tokio::test]
#[ignore]
async fn sqlite_big_integers_and_read_only_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.db");
    let sp = spec(ConnectionKind::Sqlite, 0, "", None, Some(path.to_str().unwrap()));
    let (m, id) = session(&sp, false, false).await;
    sql_ok(&m, "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO t VALUES (1765432109876543211, 'a'), (5, 'b')").await;
    let sets = m.query(id.clone(), "SELECT id FROM t ORDER BY name".into(), None, true).await.unwrap();
    assert_eq!(sets[0].rows, vec![vec![json!("1765432109876543211")], vec![json!(5)]]);
    let edits = vec![RowEdit::Update { key: vec![cv("id", json!("1765432109876543211"))], set: vec![cv("name", json!("changed"))] }];
    m.edit_apply(id.clone(), "main".into(), "t".into(), edits, false).await.unwrap();
    assert_eq!(one(&m, "SELECT group_concat(name) FROM (SELECT name FROM t ORDER BY id)").await, "b,changed");

    // 只读：绕过「拆语句把关」那一层直接让驱动去写，SQLite 自己就不让（原来文件是按读写打开的，只读全靠那一层）
    let ro = super::open_driver_as(&sp, "", 0, true).await.unwrap();
    assert!(ro.execute("INSERT INTO t VALUES (6, 'c')", None, 10).await.is_err());
    assert!(ro.execute("DROP TABLE t", None, 10).await.is_err());
    assert_eq!(cell_str(&ro.execute("SELECT count(*) FROM t", None, 10).await.unwrap().rows[0][0]), "2");
    // 路径写错了：只读的连接不会顺手建一个空文件出来
    let missing = dir.path().join("nope.db");
    let sp2 = spec(ConnectionKind::Sqlite, 0, "", None, Some(missing.to_str().unwrap()));
    assert!(super::open_driver_as(&sp2, "", 0, true).await.is_err());
    assert!(!missing.exists());
}

/// 用户在查询页里开的事务还没结束：界面上的写操作不做（原来行内编辑的那句 START TRANSACTION 会把用户的事务顺手提交掉）
#[tokio::test]
#[ignore]
async fn mysql_ui_writes_wait_for_the_users_transaction() {
    let srv = mysqld();
    let (m, id) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), false, false).await;
    sql_ok(&m, "CREATE DATABASE shop; CREATE TABLE shop.orders (id INT PRIMARY KEY, note VARCHAR(20)); INSERT INTO shop.orders VALUES (1, 'a'), (2, 'b'), (3, 'c')").await;
    let edit = || vec![RowEdit::Update { key: vec![cv("id", json!(1))], set: vec![cv("note", json!("x"))] }];
    let refused = |e: AppError| assert!(matches!(e, AppError::Invalid(ref t) if t.contains("还没结束的事务") && t.contains("什么都没有执行")), "{e}");
    let never = AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("d.sql");

    // 在查询页里开了事务、删了一行，还没决定是提交还是回滚
    sql_ok(&m, "START TRANSACTION; DELETE FROM shop.orders WHERE id = 3").await;
    refused(m.edit_apply(id.clone(), "shop".into(), "orders".into(), edit(), false).await.unwrap_err());
    refused(m.table_op(id.clone(), "shop".into(), "orders".into(), TableOp::Rename { to: "o2".into() }, true).await.unwrap_err());
    refused(m.design_apply(id.clone(), "shop".into(), "orders".into(), vec![DesignOp::DropColumn { name: "note".into() }], true).await.unwrap_err());
    refused(m.database_create(id.clone(), DatabaseDef { name: "other".into(), ..Default::default() }).await.unwrap_err());
    refused(m.dump(id.clone(), "shop".into(), file.to_str().unwrap().into(), DumpOptions::default(), &never, &quiet).await.unwrap_err());
    assert!(!file.exists());
    let import = ImportOptions { csv: CsvOptions { header: true, ..Default::default() }, mapping: vec![Some("id".into()), Some("note".into())], empty_as_null: true };
    refused(m.import_csv(id.clone(), "shop".into(), "orders".into(), dir.path().join("in.csv").to_str().unwrap().into(), import, true, &never, &|_| {}).await.unwrap_err());
    // 回滚：删掉的那一行回来了——上面那些要是做了，这个事务早就被提交掉了，回滚不回来
    sql_ok(&m, "ROLLBACK").await;
    assert_eq!(one(&m, "SELECT COUNT(*) FROM shop.orders").await, "3");
    // 事务结束之后照常
    m.edit_apply(id.clone(), "shop".into(), "orders".into(), edit(), false).await.unwrap();
    assert_eq!(one(&m, "SELECT note FROM shop.orders WHERE id = 1").await, "x");

    // 关掉了自动提交：每条语句都在事务里，也不做；打开之后照常
    sql_ok(&m, "SET autocommit = 0").await;
    refused(m.edit_apply(id.clone(), "shop".into(), "orders".into(), edit(), false).await.unwrap_err());
    sql_ok(&m, "COMMIT").await;
    refused(m.edit_apply(id.clone(), "shop".into(), "orders".into(), edit(), false).await.unwrap_err());
    sql_ok(&m, "SET autocommit = 1").await;
    m.edit_apply(id.clone(), "shop".into(), "orders".into(), edit(), false).await.unwrap();
    // 回滚到保存点不算结束；COMMIT 才算
    sql_ok(&m, "BEGIN; SAVEPOINT a; ROLLBACK TO a").await;
    refused(m.edit_apply(id.clone(), "shop".into(), "orders".into(), edit(), false).await.unwrap_err());
    sql_ok(&m, "COMMIT").await;
    m.dump(id.clone(), "shop".into(), file.to_str().unwrap().into(), DumpOptions::default(), &never, &quiet).await.unwrap();
    // 转储自己开的快照事务收了尾：之后照常
    m.edit_apply(id.clone(), "shop".into(), "orders".into(), edit(), false).await.unwrap();
}

/// 同上，PostgreSQL：原来行内编辑的 COMMIT 会替用户把事务提交掉
#[tokio::test]
#[ignore]
async fn postgres_ui_writes_wait_for_the_users_transaction() {
    let srv = postgres();
    let sp = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    let (m, id) = session(&sp, false, false).await;
    let (other, _) = session(&sp, false, false).await;
    sql_ok(
        &m,
        "CREATE TABLE orders (id int PRIMARY KEY, note text); INSERT INTO orders VALUES (1, 'a'), (2, 'b'), (3, 'c'); \
         CREATE TABLE p (id int PRIMARY KEY); CREATE TABLE ch (pid int REFERENCES p DEFERRABLE INITIALLY DEFERRED)",
    )
    .await;
    let edit = || vec![RowEdit::Update { key: vec![cv("id", json!(1))], set: vec![cv("note", json!("x"))] }];
    let apply = || m.edit_apply(id.clone(), "public".into(), "orders".into(), edit(), false);
    let refused = |e: AppError| assert!(matches!(e, AppError::Invalid(ref t) if t.contains("还没结束的事务") && t.contains("什么都没有执行")), "{e}");
    let never = AtomicBool::new(false);
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("d.sql");

    sql_ok(&m, "BEGIN; DELETE FROM orders WHERE id = 3").await;
    refused(apply().await.unwrap_err());
    refused(m.table_op(id.clone(), "public".into(), "orders".into(), TableOp::Truncate, true).await.unwrap_err());
    refused(m.design_apply(id.clone(), "public".into(), "orders".into(), vec![DesignOp::DropColumn { name: "note".into() }], true).await.unwrap_err());
    refused(m.dump(id.clone(), "public".into(), file.to_str().unwrap().into(), DumpOptions::default(), &never, &quiet).await.unwrap_err());
    // 别的连接上看：没有被替用户提交
    assert_eq!(one(&other, "SELECT count(*) FROM orders").await, "3");
    sql_ok(&m, "ROLLBACK").await;
    apply().await.unwrap();
    assert_eq!(one(&other, "SELECT note FROM orders WHERE id = 1").await, "x");

    // 事务因为出错作废了：还在事务块里，ROLLBACK 之后才算结束
    sql_ok(&m, "BEGIN").await;
    sql_err(&m, "SELECT 1/0").await;
    refused(apply().await.unwrap_err());
    sql_ok(&m, "ROLLBACK").await;
    apply().await.unwrap();
    // 提交的时候才出错的（延迟检查的外键）：事务也结束了，不会一直说「还没结束」
    sql_ok(&m, "BEGIN; INSERT INTO ch VALUES (99)").await;
    let e = sql_err(&m, "COMMIT").await;
    assert!(e.contains("23503"), "{e}");
    apply().await.unwrap();
    // 事务里可以照常转储之外的只读操作；提交之后转储照常
    m.dump(id.clone(), "public".into(), file.to_str().unwrap().into(), DumpOptions::default(), &never, &quiet).await.unwrap();
    apply().await.unwrap();
}

/// 运行 SQL 文件：不是 UTF-8 的文件
#[tokio::test]
#[ignore]
async fn mysql_sql_files_in_other_encodings() {
    let srv = mysqld();
    let (m, id) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), false, false).await;
    sql_ok(&m, "CREATE DATABASE dst").await;
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    let never = AtomicBool::new(false);
    // GBK 的文件开头写着 SET NAMES gbk（老工具导出的常这样）：内容已经转成 UTF-8 发了，这一句不能再执行——
    // 原来执行了，服务器把后面的字节又当成 GBK 读一遍，中文存成乱码，结果还是「成功」
    let (gbk, _, _) = encoding_rs::GB18030.encode("SET NAMES gbk;\n/*!40101 SET character_set_client = gbk */;\nCREATE TABLE zh2 (名称 VARCHAR(20));\nINSERT INTO zh2 VALUES ('誠意数据');\n");
    std::fs::write(file("gbk2.sql"), &gbk).unwrap();
    let s = run_clean(&m, &file("gbk2.sql"), Some("dst")).await;
    assert_eq!(s.statements, 2, "{:?}", s.notes);
    assert!(s.notes.iter().any(|n| n.contains("SET NAMES") && n.contains("GBK")), "{:?}", s.notes);
    assert_eq!(one(&m, "SELECT 名称 FROM dst.zh2").await, "誠意数据");
    assert_eq!(one(&m, "SELECT HEX(名称) FROM dst.zh2").await, "E8AAA0E6848FE695B0E68DAE");
    // 夹着二进制数据的 UTF-8 文件（mysqldump 不带 --hex-blob）：不执行，说清原因
    let mut raw = "CREATE TABLE never_bin (a VARCHAR(20), b BLOB);\nINSERT INTO never_bin VALUES ('中文', _binary '".as_bytes().to_vec();
    raw.extend_from_slice(&[0x89, 0xFF, 0x00, 0x80, 0xFE]);
    raw.extend_from_slice("');\n".as_bytes());
    std::fs::write(file("rawbin.sql"), &raw).unwrap();
    let e = m.run_sql_file(id.clone(), file("rawbin.sql").to_str().unwrap().into(), RunFileOptions { schema: Some("dst".into()), ..Default::default() }, true, &never, &quiet).await.unwrap_err();
    assert!(matches!(&e, AppError::Invalid(t) if t.contains("--hex-blob")), "{e}");
    assert_eq!(one(&m, "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'dst' AND table_name = 'never_bin'").await, "0");
}

/// 改表结构的语句可以等很久（大表要重建、要等别的事务放开表）：不再像改一行数据那样到点就掐掉
#[tokio::test]
#[ignore]
async fn mysql_table_designer_waits_for_slow_ddl() {
    let srv = mysqld();
    let sp = spec(ConnectionKind::Mysql, srv.port, "root", None, None);
    let (m, id) = session(&sp, false, false).await;
    let (other, oid) = session(&sp, false, false).await;
    sql_ok(&m, "CREATE DATABASE slow; CREATE TABLE slow.t (id INT PRIMARY KEY, name VARCHAR(20)); INSERT INTO slow.t VALUES (1, 'a')").await;
    // 另一条连接在事务里读过这张表：它不结束，ALTER 就一直等着（「Waiting for table metadata lock」）
    let held = other.query(oid.clone(), "BEGIN; SELECT * FROM slow.t".into(), None, true).await.unwrap();
    assert!(held.iter().all(|x| x.error.is_none()));
    let add = vec![DesignOp::AddColumn { column: ColumnDef { name: "extra".into(), type_name: "INT".into(), nullable: true, default: None, comment: None, primary: false, auto_increment: false } }];
    let t0 = std::time::Instant::now();
    // 7 秒之后那边才提交——比测试里「改一行数据」的 5 秒时限长。原来改表结构用的也是那个时限：到点就被取消，表结构改不成
    let (r, _) = tokio::join!(m.design_apply(id.clone(), "slow".into(), "t".into(), add, true), async {
        tokio::time::sleep(Duration::from_secs(7)).await;
        let done = other.query(oid.clone(), "COMMIT".into(), None, true).await.unwrap();
        assert!(done[0].error.is_none());
    });
    r.unwrap();
    assert!(t0.elapsed() >= Duration::from_secs(6), "{:?}", t0.elapsed());
    assert_eq!(one(&m, "SELECT COUNT(*) FROM information_schema.columns WHERE table_schema = 'slow' AND table_name = 't' AND column_name = 'extra'").await, "1");
}

/// MySQL 的会话开着 NO_BACKSLASH_ESCAPES（引号里的反斜杠不是转义）：拆语句、把关、生成的字面量都照服务器的读法来。
/// 原来一律按「反斜杠是转义」：只读连接上 `SELECT 'C:\' AS p; DROP TABLE t` 被当成一条只读的 SELECT 放过去；
/// 单元格 / CSV 里的一个值（`\'; DROP TABLE … -- `）能从引号里跑出来当成语句执行
#[tokio::test]
#[ignore]
async fn mysql_sessions_with_no_backslash_escapes_are_read_and_written_the_servers_way() {
    let srv = mysqld();
    let root = spec(ConnectionKind::Mysql, srv.port, "root", None, None);
    let (m, id) = session(&root, false, false).await;
    let nbe = |m: &DbManager| m.get("c").unwrap().driver.no_backslash();
    let victim = "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'nb' AND table_name = 'victim'";
    sql_ok(&m, r"CREATE DATABASE nb; CREATE TABLE nb.t (id INT PRIMARY KEY, v VARCHAR(200), w VARCHAR(20) DEFAULT 'a\\b' COMMENT 'plain'); INSERT INTO nb.t (id, v) VALUES (1, 'one'); CREATE TABLE nb.victim (id INT)").await;
    assert!(!nbe(&m));
    // 用户在查询页里把它打开：驱动照服务器每条应答里带的状态跟上
    sql_ok(&m, "SET SESSION sql_mode = CONCAT(@@sql_mode, ',NO_BACKSLASH_ESCAPES')").await;
    assert!(nbe(&m), "SET 之后应该跟上");
    assert_eq!(one(&m, r"SELECT LENGTH('a\b')").await, "3");
    assert!(nbe(&m), "查询之后还是开着");
    // 界面上「复制为 INSERT」在这种会话里用的写法（引号写两遍、反斜杠不进引号）：两种读法下读出来都是同一个值
    let any_mode = r"SELECT CONCAT('C:', _utf8mb4 0x5C, 'temp', _utf8mb4 0x5C, 'it''s', _utf8mb4 0x5C), _utf8mb4 0x5C5C, 'plain ''q'''";
    let any_want = vec![serde_json::json!(r"C:\temp\it's\"), serde_json::json!(r"\\"), serde_json::json!("plain 'q'")];
    assert_eq!(rows_of(&m, any_mode).await[0], any_want, "开着 NO_BACKSLASH_ESCAPES 的会话里");
    assert!(m.session_state("c").await.unwrap().no_backslash_escapes);

    // 行内编辑：值里有反斜杠、引号、分号。存进去的要一个字不差，也不能从引号里跑出来变成语句
    let tricky = r"C:\temp\'; DROP TABLE nb.victim; -- \";
    let edits = vec![
        RowEdit::Update { key: vec![cv("id", serde_json::json!(1))], set: vec![cv("v", tricky.into())] },
        RowEdit::Insert { values: vec![cv("id", serde_json::json!(2)), cv("v", tricky.into())] },
    ];
    let shown = m.edit_preview(id.clone(), "nb".into(), "t".into(), edits.clone()).await.unwrap();
    assert!(shown[0].contains(r"'C:\temp\''; DROP TABLE nb.victim; -- \'"), "{shown:?}");
    m.edit_apply(id.clone(), "nb".into(), "t".into(), edits, false).await.unwrap();
    assert_eq!(rows_of(&m, "SELECT v FROM nb.t ORDER BY id").await, vec![vec![serde_json::json!(tricky)], vec![serde_json::json!(tricky)]]);
    assert_eq!(one(&m, victim).await, "1", "值里的 DROP 不应该被执行");
    // 筛选：拿同一个值找得到这两行
    let page = m.table_rows(id.clone(), "nb".into(), "t".into(), None, vec![Filter { column: "v".into(), op: "=".into(), value: Some(tricky.into()) }], 10, 0, false).await.unwrap();
    assert_eq!(page.set.rows.len(), 2, "{}", page.sql);

    // 导出为 SQL：文件里的字符串照默认的规矩写（和服务器给的建表语句一致），开头有一句把导入的会话调成这种读法
    let dir = tempfile::tempdir().unwrap();
    let exported = dir.path().join("t.sql");
    let never = AtomicBool::new(false);
    m.export_table(id.clone(), "nb".into(), "t".into(), None, vec![], exported.to_str().unwrap().into(), export_opts(Format::Sql), &never, &|_| {}).await.unwrap();
    let text = std::fs::read_to_string(&exported).unwrap();
    assert!(text.contains("SET @QIMEN_OLD_SQL_MODE = @@SQL_MODE, SQL_MODE = TRIM(") && text.trim_end().ends_with("SET SQL_MODE = @QIMEN_OLD_SQL_MODE;"), "{text}");
    assert!(text.contains(r"DEFAULT 'a\\b'") && text.contains(r"\\temp\\\'; DROP"), "{text}");

    // 整库转储本来就自己在文件开头换 sql_mode、照默认的规矩写：在这种会话里转储出来的文件也一样（后面导回去核对）
    let dumped = dir.path().join("nb-in-this-mode.sql");
    dump_to(&m, "nb", &dumped, DumpOptions::default()).await;

    // 表设计器：手写的默认值照这个会话的读法查；原定义里有反斜杠的列不改（服务器给的原定义在这种会话里读出来不是原来的值）
    let set_default = |col: &str, v: &str| vec![DesignOp::AlterColumn { name: col.into(), type_name: None, nullable: None, default: Some(DefaultChange::Set { value: v.into() }), comment: None }];
    m.design_apply(id.clone(), "nb".into(), "t".into(), set_default("v", r"'D:\'"), false).await.unwrap();
    assert_eq!(one(&m, "SELECT COLUMN_DEFAULT FROM information_schema.columns WHERE table_schema = 'nb' AND table_name = 't' AND column_name = 'v'").await, r"D:\");
    let e = m.design_preview(id.clone(), "nb".into(), "t".into(), set_default("v", r"'a\'; DROP TABLE nb.victim; -- '")).await.unwrap_err();
    assert!(e.to_string().contains("分号"), "{e}");
    let wider = vec![DesignOp::AlterColumn { name: "w".into(), type_name: Some("varchar(40)".into()), nullable: None, default: None, comment: None }];
    let e = m.design_preview(id.clone(), "nb".into(), "t".into(), wider.clone()).await.unwrap_err();
    assert!(e.to_string().contains("列 w") && e.to_string().contains("没有改"), "{e}");
    assert_eq!(one(&m, "SELECT COLUMN_DEFAULT FROM information_schema.columns WHERE table_schema = 'nb' AND table_name = 't' AND column_name = 'w'").await, r"a\b");
    m.design_apply(id.clone(), "nb".into(), "t".into(), set_default("v", "NULL"), false).await.unwrap();

    // 拆语句、把关：'C:\' 在这里是一个完整的字符串，后面的 DROP 是另一条语句
    let sets = m.query("c".into(), r"SELECT 'C:\' AS p; SELECT 2".into(), None, true).await.unwrap();
    assert_eq!((sets.len(), cell_str(&sets[0].rows[0][0]).as_str()), (2, r"C:\"));
    sql_ok(&m, "SET GLOBAL sql_mode = CONCAT(@@GLOBAL.sql_mode, ',NO_BACKSLASH_ESCAPES')").await;
    // 新连上来的只读会话：一连上就知道是这个模式
    let (ro, _) = session(&root, false, true).await;
    assert!(nbe(&ro), "连上时就该知道");
    let e = ro.query("c".into(), r"SELECT 'C:\' AS p; DROP TABLE nb.victim".into(), None, true).await.unwrap_err();
    assert!(e.to_string().contains("只读"), "{e}");
    assert_eq!(one(&m, victim).await, "1", "只读连接上 DROP 不应该被执行");

    // 改 sql_mode 的语句会改变它后面的语句怎么读：牵涉到这一项时要单独执行
    let e = m.query("c".into(), "SET SESSION sql_mode = ''; SELECT 1".into(), None, true).await.unwrap_err();
    assert!(e.to_string().contains("单独执行"), "{e}");
    assert!(nbe(&m), "被拒绝的那一批一条都没有执行");
    sql_ok(&m, "SET SESSION sql_mode = ''").await;
    assert!(!nbe(&m), "关掉之后也跟得上");
    assert_eq!(rows_of(&m, any_mode).await[0], any_want, "普通的会话里");
    let e = m.query("c".into(), "SET SESSION sql_mode = 'NO_BACKSLASH_ESCAPES'; SELECT 1".into(), None, true).await.unwrap_err();
    assert!(e.to_string().contains("单独执行"), "{e}");
    // 上面那道检查认不出来的改法（值放在变量里）：执行到那一句，服务器说读法变了——后面的是照旧读法拆的，不再发。
    // 不然这一批里 'a\' 后面的 DROP 在我们眼里还在字符串里，服务器执行的却是另一条语句
    sql_ok(&m, "SET @nbe_mode = CONCAT(@@sql_mode, ',NO_BACKSLASH_ESCAPES')").await;
    let sets = m.query("c".into(), r"SET SESSION sql_mode = @nbe_mode; SELECT 'a\'; DROP TABLE nb.victim; -- '".into(), None, true).await.unwrap();
    assert_eq!(sets.len(), 2, "{sets:?}");
    assert!(sets[0].error.is_none() && sets[1].error.as_deref().is_some_and(|e| e.contains("没有执行") && e.contains("NO_BACKSLASH_ESCAPES")), "{sets:?}");
    assert!(nbe(&m), "那一句 SET 是执行了的");
    assert_eq!(one(&m, victim).await, "1", "读法变了之后，照旧读法拆的语句不应该再发");
    // 改 sql_mode 的是最后一句：后面没有要发的，照常
    sql_ok(&m, "SELECT 1; SET SESSION sql_mode = ''").await;
    assert!(!nbe(&m));
    // 没牵涉到它的照常（把 mysqldump 文件的开头贴进来执行）
    sql_ok(&m, "SET @OLD_SQL_MODE = @@SQL_MODE, SQL_MODE = 'NO_AUTO_VALUE_ON_ZERO'; SELECT 1; SET SQL_MODE = @OLD_SQL_MODE").await;
    // 普通的会话里还是原来的写法，同一个值照样一个字不差
    let back = vec![RowEdit::Update { key: vec![cv("id", serde_json::json!(2))], set: vec![cv("v", format!("{tricky} again").into())] }];
    assert!(m.edit_preview(id.clone(), "nb".into(), "t".into(), back.clone()).await.unwrap()[0].contains(r"\\temp\\\'; DROP"));
    m.edit_apply(id.clone(), "nb".into(), "t".into(), back, false).await.unwrap();
    assert_eq!(one(&m, "SELECT v FROM nb.t WHERE id = 2").await, format!("{tricky} again"));

    // 普通的会话里，原定义里有反斜杠的列照常改得了，默认值还是原来的
    m.design_apply(id.clone(), "nb".into(), "t".into(), wider, false).await.unwrap();
    assert_eq!(one(&m, "SELECT CONCAT(COLUMN_TYPE, ' ', COLUMN_DEFAULT) FROM information_schema.columns WHERE table_schema = 'nb' AND table_name = 't' AND column_name = 'w'").await, r"varchar(40) a\b");

    // 前面在那种会话里导出的文件：在全局开着这个模式的服务器上导得回去（另开的那条连接一连上就是这个模式），
    // 值一个字不差、值里的 DROP 没有被执行、带反斜杠的默认值也是原来的
    sql_ok(&m, "CREATE DATABASE nb3").await;
    run_clean(&m, &exported, Some("nb3")).await;
    assert_eq!(rows_of(&m, "SELECT v FROM nb3.t ORDER BY id").await, vec![vec![serde_json::json!(tricky)], vec![serde_json::json!(tricky)]]);
    assert_eq!(one(&m, "SELECT COLUMN_DEFAULT FROM information_schema.columns WHERE table_schema = 'nb3' AND table_name = 't' AND column_name = 'w'").await, r"a\b");
    assert_eq!(one(&m, victim).await, "1", "导入的文件里，值里的 DROP 不应该被执行");
    sql_ok(&m, "CREATE DATABASE nb4").await;
    run_clean(&m, &dumped, Some("nb4")).await;
    assert_eq!(rows_of(&m, "SELECT v FROM nb4.t ORDER BY id").await, vec![vec![serde_json::json!(tricky)], vec![serde_json::json!(tricky)]]);
    assert_eq!(one(&m, "SELECT COLUMN_DEFAULT FROM information_schema.columns WHERE table_schema = 'nb4' AND table_name = 't' AND column_name = 'w'").await, r"a\b");

    // 运行 SQL 文件：另开的那条连接一连上是这个模式（全局开着）；文件中途改 sql_mode，后面的语句跟着换读法
    let hand = dir.path().join("hand.sql");
    std::fs::write(&hand, "INSERT INTO t (id, v) VALUES (10, 'C:\\');\nSET @old = @@sql_mode, sql_mode = '';\nINSERT INTO t (id, v) VALUES (11, 'it\\'s; fine');\nSET sql_mode = @old;\nINSERT INTO t (id, v) VALUES (12, 'D:\\');\n").unwrap();
    let s = run_clean(&m, &hand, Some("nb")).await;
    assert_eq!(s.statements, 5, "{s:?}");
    let got = rows_of(&m, "SELECT v FROM nb.t WHERE id >= 10 ORDER BY id").await;
    assert_eq!(got, vec![vec![serde_json::json!(r"C:\")], vec![serde_json::json!("it's; fine")], vec![serde_json::json!(r"D:\")]]);
    // 转储出来的文件开头自己把 sql_mode 换掉，里面是照「反斜杠是转义」写的：在这种服务器上也导得回去
    sql_ok(&m, "CREATE DATABASE nb2").await;
    let f = dir.path().join("nb.sql");
    dump_to(&m, "nb", &f, DumpOptions::default()).await;
    run_clean(&m, &f, Some("nb2")).await;
    assert_eq!(rows_of(&m, "SELECT id, v FROM nb.t ORDER BY id").await, rows_of(&m, "SELECT id, v FROM nb2.t ORDER BY id").await);
}

/// MySQL 的查询页没有选库时：连接在哪个库里（别的页面切过去的），不带库名的语句原来就悄悄落在哪个库里
#[tokio::test]
#[ignore]
async fn mysql_a_query_tab_without_a_database_never_runs_in_some_other_one() {
    let srv = mysqld();
    let (m, _) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), false, false).await;
    let none = |sql: &'static str| query_in_db(&m, Some(""), sql);
    sql_ok(&m, "CREATE DATABASE ua; CREATE DATABASE ub; CREATE TABLE ua.orders (id INT); INSERT INTO ua.orders VALUES (1), (2)").await;
    // 连接还不在任何库里：没选库的查询页照常能用
    assert_eq!(m.session_state("c").await.unwrap().database, None);
    assert_eq!(last_cell(&none("SELECT COUNT(*) FROM ua.orders").await), "2");
    let r = none("SELECT * FROM orders").await;
    assert!(r[0].error.as_deref().is_some_and(|e| e.contains("1046")), "{r:?}");
    // 别的页面（看 ua 里的表）把连接切到了 ua
    assert_eq!(last_cell(&query_in_db(&m, Some("ua"), "SELECT COUNT(*) FROM orders").await), "2");
    assert_eq!(m.session_state("c").await.unwrap().database.as_deref(), Some("ua"));
    // 这时候没选库的查询页里执行不带库名的语句：原来悄悄落在 ua 里（这条 DELETE 就把 ua.orders 清空了）
    let r = none("DELETE FROM orders").await;
    let why = r[0].error.clone().unwrap_or_default();
    assert!(why.contains("这个查询页没有选库") && why.contains("「ua」") && why.contains("没有执行"), "{r:?}");
    assert_eq!(last_cell(&query_in_db(&m, Some("ua"), "SELECT COUNT(*) FROM orders").await), "2", "不应该删掉");
    // 一批里前面的拒绝了，后面的也不执行
    let r = none("SELECT 1; CREATE TABLE stray (id INT)").await;
    assert!(r.len() == 1 && r[0].error.is_some(), "{r:?}");
    assert_eq!(last_cell(&query_in_db(&m, Some("ua"), "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'ua' AND table_name = 'stray'").await), "0");
    // 自己先 USE 的那一批照常：USE 之后的语句就在那个库里
    let r = none("USE ub; CREATE TABLE made (id INT); SELECT DATABASE()").await;
    assert_eq!(last_cell(&r), "ub");
    assert_eq!(last_cell(&query_in_db(&m, Some("ub"), "SELECT COUNT(*) FROM information_schema.tables WHERE table_schema = 'ub' AND table_name = 'made'").await), "1");
    // 没选库的页里 USE 过，不改会话记着的「当前库」（那是给老的调用方式用的）；老的调用方式照旧
    assert_eq!(m.get("c").unwrap().current_schema(), None, "没选库的页里 USE 过，会话记着的「当前库」不跟着变");
    assert_eq!(last_cell(&query_in_db(&m, None, "SELECT 40 + 2").await), "42");
    // 选了库的查询页不受影响
    assert_eq!(last_cell(&query_in_db(&m, Some("ua"), "SELECT DATABASE()").await), "ua");
}

/// ClickHouse：Decimal 一位不差；查询跑到一半出的错就是错，不是「成功了、数据少一截」
#[tokio::test]
#[ignore]
async fn clickhouse_decimals_keep_every_digit_and_midquery_errors_are_errors() {
    let srv = clickhouse();
    let (m, id) = session(&spec(ConnectionKind::ClickHouse, srv.port, "default", None, None), false, false).await;
    // Decimal：原来按 JSON 数字取，超过十几位有效数字的经过浮点数就不是原来的数了
    // （末尾的 0 是 ClickHouse 自己不输出的，它的命令行里也是 0.1）
    let r = rows_of(&m, "SELECT toDecimal128('12345678901234567890.123456789012345678', 18) AS d, toDecimal64('0.10', 2) AS e, toDecimal32('-7.5', 1) AS f").await;
    assert_eq!(r[0], vec![json!("12345678901234567890.123456789012345678"), json!("0.1"), json!("-7.5")]);
    // 存进去、读出来、导出：都是原样
    sql_ok(&m, "CREATE DATABASE dx; CREATE TABLE dx.money (id UInt32, amount Decimal(38, 10)) ENGINE = MergeTree ORDER BY id").await;
    let big = "1234567890123456789012345678.0123456789";
    m.edit_apply(id.clone(), "dx".into(), "money".into(), vec![RowEdit::Insert { values: vec![cv("id", json!(1)), cv("amount", json!(big))] }], false).await.unwrap();
    assert_eq!(one(&m, "SELECT amount FROM dx.money").await, big);
    let dir = tempfile::tempdir().unwrap();
    let never = AtomicBool::new(false);
    let f = dir.path().join("money.csv");
    m.export_table(id.clone(), "dx".into(), "money".into(), None, vec![], f.to_str().unwrap().into(), export_opts(Format::Csv), &never, &|_| {}).await.unwrap();
    assert!(std::fs::read_to_string(&f).unwrap().contains(big));

    // 还没开始输出就出错：服务器回的是出错的状态，正文就是那句话
    let e = sql_err(&m, "SELECT sum(throwIf(number = 1000, 'boom-early')) FROM numbers(100000)").await;
    assert!(e.contains("boom-early"), "{e}");
    // 输出了几十 MB 之后才出错（响应头早就发出去了）。本机这一版是把报错夹在数据后面、再把连接掐断；
    // 第二种写法（写成一行 JSON，24.x～25.x 的默认）用查询自己的 SETTINGS 逼出来
    let s = m.get("c").unwrap();
    let super::Driver::ClickHouse(d) = &s.driver else { panic!("应该是 ClickHouse") };
    // 连上时探过：这一版的服务器两个输出设置都认（都带上了），报错不会被写成一行 JSON
    assert_eq!(d.output_settings(), (true, true, false));
    // （出错得够晚：服务器要等输出了一阵子才把响应头发出来，在那之前出的错还是按「出错的状态」回的）
    let late = "SELECT number, throwIf(number = 4000000, 'boom-late') AS t FROM numbers(10000000)";
    for (sql, what) in [(late.to_string(), "默认的写法"), (format!("{late} SETTINGS http_write_exception_in_output_format = 1"), "写成一行 JSON")] {
        let mut seen = 0u64;
        let e = d
            .stream(&sql, None, 1000, &mut |cols, rows| {
                assert_eq!(cols.len(), 2);
                assert!(rows.iter().all(|r| r.len() == 2), "报错不能混在数据里交出来");
                seen += rows.len() as u64;
                Ok(())
            })
            .await
            .unwrap_err();
        assert!(matches!(&e, AppError::Sql(msg) if msg.contains("boom-late")), "{what}：{e:?}");
        assert!(seen > 0 && seen <= 4_000_000, "{what}：{seen}");
    }
    // 整表导出读到一半出错：是错，不留半截文件；之后这条连接照常能用
    sql_ok(&m, "CREATE VIEW dx.boomv AS SELECT number, throwIf(number = 4000000, 'boom-view') AS t FROM numbers(10000000)").await;
    let out = dir.path().join("boom.csv");
    let e = m.export_table(id.clone(), "dx".into(), "boomv".into(), None, vec![], out.to_str().unwrap().into(), export_opts(Format::Csv), &never, &|_| {}).await.unwrap_err();
    assert!(e.to_string().contains("boom-view"), "{e}");
    assert!(!out.exists() && !dir.path().join("boom.csv.qimen-part").exists());
    assert_eq!(one(&m, "SELECT 40 + 2").await, "42");
}

/// 导出的 CSV 里除表头外的各行
fn csv_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap().lines().skip(1).map(str::to_string).collect()
}

/// 整表导出：没有能拿来翻页的键、或者指定了排序时，是一条 SELECT 从头读到尾。
/// 原来是 LIMIT / OFFSET 一页一页读——各页是各查各的：没有 ORDER BY 时服务器不保证两次扫描的顺序一样，
/// 有 ORDER BY 时同值的行在各页之间的先后也不定，页与页之间会重复、会漏行
#[tokio::test]
#[ignore]
async fn mysql_exporting_without_a_usable_key_reads_the_table_in_one_pass() {
    let srv = mysqld();
    let (m, id) = session(&spec(ConnectionKind::Mysql, srv.port, "root", None, None), false, false).await;
    let setup = "CREATE DATABASE ex; CREATE TABLE ex.nokey (grp INT, v VARCHAR(20)); CREATE TABLE ex.keyed (id INT PRIMARY KEY, grp INT); CREATE TABLE ex.blank (a INT, b VARCHAR(8)); \
        SET SESSION cte_max_recursion_depth = 20000; \
        INSERT INTO ex.nokey WITH RECURSIVE s(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM s WHERE i < 12344) SELECT i % 7, CONCAT('v', i) FROM s; \
        INSERT INTO ex.keyed SELECT ROW_NUMBER() OVER (), grp FROM ex.nokey";
    sql_ok(&m, setup).await;
    // 服务器把收到的每条语句都记下来：好看清导出到底是怎么读的
    sql_ok(&m, "SET GLOBAL log_output = 'TABLE'").await;
    sql_ok(&m, "SET GLOBAL general_log = 'ON'").await;
    let dir = tempfile::tempdir().unwrap();
    let never = AtomicBool::new(false);
    let file = |n: &str| dir.path().join(n);
    let sent = |table: &'static str| {
        let m = &m;
        async move { rows_of(m, &format!("SELECT CONVERT(argument USING utf8mb4) FROM mysql.general_log WHERE argument LIKE 'SELECT * FROM `ex`.`{table}`%' ORDER BY event_time")).await.into_iter().map(|r| cell_str(&r[0])).collect::<Vec<_>>() }
    };

    // 没有键的表：一条语句、没有 LIMIT；一行不多一行不少
    let f = file("nokey.csv");
    let hold = AtomicU64::new(0);
    let out = m
        .export_table_with(id.clone(), "ex".into(), "nokey".into(), None, vec![], f.to_str().unwrap().into(), export_opts(Format::Csv), &never, &|_| {}, &|| {
            hold.fetch_add(1, Ordering::Relaxed);
        })
        .await
        .unwrap();
    assert_eq!(out.rows, 12_345);
    assert_eq!(sent("nokey").await, ["SELECT * FROM `ex`.`nokey`"]);
    assert_eq!(hold.load(Ordering::Relaxed), 1, "占着连接读的，要告诉界面一声");
    let mut got = csv_lines(&f);
    got.sort();
    let mut want: Vec<String> = (0..12_345).map(|i| format!("{},v{i}", i % 7)).collect();
    want.sort();
    assert!(got == want, "导出的行应该和表里的一模一样");

    // 指定了排序（那一列只有 7 种值）、带筛选：还是一条语句，带着 ORDER BY、没有 LIMIT；文件里是排好序的
    sql_ok(&m, "TRUNCATE TABLE mysql.general_log").await;
    let f = file("sorted.csv");
    let filters = vec![Filter { column: "grp".into(), op: "<".into(), value: Some("5".into()) }];
    let out = m.export_table(id.clone(), "ex".into(), "keyed".into(), Some(Sort { column: "grp".into(), desc: true }), filters, f.to_str().unwrap().into(), export_opts(Format::Csv), &never, &|_| {}).await.unwrap();
    assert_eq!(sent("keyed").await, ["SELECT * FROM `ex`.`keyed` WHERE (`grp` < 5) ORDER BY `grp` DESC"]);
    let grps: Vec<i64> = csv_lines(&f).iter().map(|l| l.split(',').nth(1).unwrap().parse().unwrap()).collect();
    assert_eq!(out.rows as usize, grps.len());
    assert_eq!(grps.len(), (0..12_345).filter(|i| i % 7 < 5).count());
    assert!(grps.windows(2).all(|w| w[0] >= w[1]), "应该是按 grp 从大到小");
    let mut ids: Vec<String> = csv_lines(&f).iter().map(|l| l.split(',').next().unwrap().to_string()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), grps.len(), "不应该有重复的行");

    // 有单列主键、没指定排序：照旧按键一页一页读（页与页之间别的语句还能用这条连接），不占着连接
    sql_ok(&m, "TRUNCATE TABLE mysql.general_log").await;
    let hold = AtomicU64::new(0);
    let f = file("keyed.csv");
    let out = m
        .export_table_with(id.clone(), "ex".into(), "keyed".into(), None, vec![], f.to_str().unwrap().into(), export_opts(Format::Csv), &never, &|_| {}, &|| {
            hold.fetch_add(1, Ordering::Relaxed);
        })
        .await
        .unwrap();
    let pages = sent("keyed").await;
    assert_eq!((out.rows, pages.len(), hold.load(Ordering::Relaxed)), (12_345, 3, 0), "{pages:?}");
    assert!(pages.iter().all(|p| p.contains("ORDER BY `id` ASC LIMIT 5000")), "{pages:?}");
    sql_ok(&m, "SET GLOBAL general_log = 'OFF'").await;

    // 一行都没有的表：文件里只有表头
    let f = file("blank.csv");
    let out = m.export_table(id.clone(), "ex".into(), "blank".into(), None, vec![], f.to_str().unwrap().into(), export_opts(Format::Csv), &never, &|_| {}).await.unwrap();
    assert_eq!((out.rows, std::fs::read_to_string(&f).unwrap().trim()), (0, "a,b"));

    // 读到一半取消：不留半截文件，服务器上那条查询被结束掉，之后这条连接照常能用
    let stop = AtomicBool::new(false);
    let reached = AtomicU64::new(0);
    let f = file("cancel.csv");
    let e = m
        .export_table(id.clone(), "ex".into(), "nokey".into(), None, vec![], f.to_str().unwrap().into(), export_opts(Format::Csv), &stop, &|n| {
            reached.fetch_max(n, Ordering::Relaxed);
            if n >= 5000 {
                stop.store(true, Ordering::Relaxed);
            }
        })
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Cancelled), "{e}");
    assert_eq!(reached.load(Ordering::Relaxed), 5000, "取消之后不应该接着往下读、往下写");
    assert!(!f.exists() && !file("cancel.csv.qimen-part").exists());
    assert_eq!(one(&m, "SELECT COUNT(*) FROM ex.nokey").await, "12345");
}

/// PostgreSQL / ClickHouse：没有键的表同样是一条 SELECT 读完；PostgreSQL 上用户自己的事务还开着时不这么读
#[tokio::test]
#[ignore]
async fn postgres_and_clickhouse_export_tables_without_a_key_in_one_pass() {
    let dir = tempfile::tempdir().unwrap();
    let never = AtomicBool::new(false);
    let want = |n: usize| {
        let mut v: Vec<String> = (0..n).map(|i| format!("{},v{i}", i % 7)).collect();
        v.sort();
        v
    };
    // ---- PostgreSQL ----
    let pg = postgres();
    let (m, id) = session(&spec(ConnectionKind::Postgres, pg.port, "postgres", None, Some("postgres")), false, false).await;
    sql_ok(&m, "CREATE SCHEMA ex; CREATE TABLE ex.nokey (grp INT, v TEXT); INSERT INTO ex.nokey SELECT i % 7, 'v' || i FROM generate_series(0, 12344) i").await;
    let f = dir.path().join("pg.csv");
    let hold = AtomicU64::new(0);
    let export = |path: std::path::PathBuf| {
        let (m, id, never, hold) = (&m, id.clone(), &never, &hold);
        async move {
            m.export_table_with(id, "ex".into(), "nokey".into(), None, vec![], path.to_str().unwrap().into(), export_opts(Format::Csv), never, &|_| {}, &|| {
                hold.fetch_add(1, Ordering::Relaxed);
            })
            .await
        }
    };
    assert_eq!(export(f.clone()).await.unwrap().rows, 12_345);
    assert_eq!(hold.load(Ordering::Relaxed), 1);
    let mut got = csv_lines(&f);
    got.sort();
    assert!(got == want(12_345), "PostgreSQL：导出的行应该和表里的一模一样");
    // 用户在查询页里开的事务还没结束：照老办法一页一页读（流式读中途取消要请服务器中断查询，那会把用户的事务作废）；
    // 导出不碰这个事务——之后照常提交得了
    sql_ok(&m, "BEGIN").await;
    sql_ok(&m, "UPDATE ex.nokey SET v = 'changed' WHERE v = 'v3'").await;
    let f2 = dir.path().join("pg-in-tx.csv");
    assert_eq!(export(f2.clone()).await.unwrap().rows, 12_345);
    assert_eq!(hold.load(Ordering::Relaxed), 1, "事务里不是占着连接读的");
    assert!(csv_lines(&f2).iter().any(|l| l == "3,changed"), "事务里改的，这条连接自己看得到");
    sql_ok(&m, "COMMIT").await;
    assert_eq!(one(&m, "SELECT count(*) FROM ex.nokey WHERE v = 'changed'").await, "1");
    drop(m);

    // ---- ClickHouse（它的表全都没有唯一键）----
    let ch = clickhouse();
    let (m, id) = session(&spec(ConnectionKind::ClickHouse, ch.port, "default", None, None), false, false).await;
    sql_ok(&m, "CREATE DATABASE ex; CREATE TABLE ex.nokey (grp UInt8, v String) ENGINE = MergeTree ORDER BY tuple(); INSERT INTO ex.nokey SELECT number % 7, concat('v', toString(number)) FROM numbers(12345)").await;
    let f = dir.path().join("ch.csv");
    let out = m.export_table(id.clone(), "ex".into(), "nokey".into(), None, vec![], f.to_str().unwrap().into(), export_opts(Format::Csv), &never, &|_| {}).await.unwrap();
    assert_eq!(out.rows, 12_345);
    let mut got = csv_lines(&f);
    got.sort();
    assert!(got == want(12_345), "ClickHouse：导出的行应该和表里的一模一样");
    // 带排序和筛选
    let f = dir.path().join("ch-sorted.csv");
    let filters = vec![Filter { column: "grp".into(), op: "=".into(), value: Some("3".into()) }];
    let out = m.export_table(id.clone(), "ex".into(), "nokey".into(), Some(Sort { column: "v".into(), desc: false }), filters, f.to_str().unwrap().into(), export_opts(Format::Csv), &never, &|_| {}).await.unwrap();
    let lines = csv_lines(&f);
    assert_eq!((out.rows as usize, lines.len()), ((0..12_345).filter(|i| i % 7 == 3).count(), (0..12_345).filter(|i| i % 7 == 3).count()));
    assert!(lines.windows(2).all(|w| w[0] <= w[1]) && lines.iter().all(|l| l.starts_with("3,")));
}

/// PostgreSQL 的转储文件开头不再是 `DROP … CASCADE`：导回原库时，文件范围之外依赖这些表的东西
/// （别的模式里的视图、别的表指过来的外键）原来会被悄悄一起删掉
#[tokio::test]
#[ignore]
async fn postgres_dump_file_never_drops_things_outside_its_scope() {
    let srv = postgres();
    let (m, _) = session(&spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres")), false, false).await;
    sql_ok(
        &m,
        "CREATE SCHEMA src; CREATE SCHEMA other; \
         CREATE TABLE src.parent (id INT PRIMARY KEY, name TEXT); \
         CREATE TABLE src.child (id INT PRIMARY KEY, pid INT REFERENCES src.parent (id)); \
         ALTER TABLE src.parent ADD COLUMN fav INT REFERENCES src.child (id); \
         CREATE SEQUENCE src.counter; \
         CREATE VIEW src.v AS SELECT id, name FROM src.parent; \
         CREATE MATERIALIZED VIEW src.mv AS SELECT count(*) AS n FROM src.v; \
         INSERT INTO src.parent (id, name) VALUES (1, 'a'), (2, 'b'); INSERT INTO src.child VALUES (10, 1), (11, 2); UPDATE src.parent SET fav = 10 WHERE id = 1; \
         CREATE VIEW other.ov AS SELECT name FROM src.parent; \
         CREATE TABLE other.ref (pid INT REFERENCES src.parent (id)); INSERT INTO other.ref VALUES (2)",
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("src.sql");
    dump_to(&m, "src", &f, DumpOptions::default()).await;
    let text = std::fs::read_to_string(&f).unwrap();
    assert!(!text.lines().any(|l| l.starts_with("DROP ") && l.contains("CASCADE")), "DROP 不应该再带 CASCADE");
    assert!(text.contains("START TRANSACTION;\nDROP MATERIALIZED VIEW IF EXISTS \"src\".\"mv\";\nDROP VIEW IF EXISTS \"src\".\"v\";\nDROP TABLE IF EXISTS \"src\".\"child\", \"src\".\"parent\";\nDROP SEQUENCE IF EXISTS \"src\".\"counter\";\nCOMMIT;"), "{}", &text[..text.len().min(2500)]);

    let outside = "SELECT (SELECT count(*) FROM pg_views WHERE schemaname = 'other' AND viewname = 'ov') + (SELECT count(*) FROM pg_constraint WHERE conrelid = 'other.ref'::regclass AND contype = 'f')";
    // （物化视图是在表里还没有数据的时候建的：n 现在是 0，导回去之后会刷新成 2）
    let inside = "SELECT (SELECT count(*) FROM src.parent) + (SELECT count(*) FROM src.child) + (SELECT n FROM src.mv) + (SELECT count(*) FROM src.v)";
    // 导回原库：范围之外还有东西依赖着——在删表那一步停下，说清是谁；删到一半的也撤回去，库里什么都没变
    let s = run_file(&m, &f, Some("src"), false).await;
    assert!(s.stopped && s.failed == 1 && s.rolled_back, "{s:#?}");
    assert!(s.errors[0].statement.starts_with("DROP TABLE") && s.errors[0].message.contains("other"), "{:#?}", s.errors);
    assert_eq!(one(&m, outside).await, "2", "范围之外的视图和外键都应该还在");
    assert_eq!(one(&m, inside).await, "6", "删到一半的应该撤回去了");
    assert_eq!(one(&m, "SELECT name FROM other.ov ORDER BY 1 LIMIT 1").await, "a");

    // 把范围之外的那两样拿掉之后：导得回去。两张表互相有外键（谁先删都不行）也不碍事
    sql_ok(&m, "DROP VIEW other.ov; ALTER TABLE other.ref DROP CONSTRAINT ref_pid_fkey; UPDATE src.parent SET name = 'changed' WHERE id = 1").await;
    run_clean(&m, &f, Some("src")).await;
    assert_eq!(one(&m, inside).await, "8");
    assert_eq!(one(&m, "SELECT name FROM src.parent WHERE id = 1").await, "a", "应该换回了文件里的内容");
    assert_eq!(one(&m, "SELECT count(*) FROM pg_constraint WHERE contype = 'f' AND connamespace = 'src'::regnamespace").await, "2");
}

/// PostgreSQL 的转储是在同一个快照里做的：转储期间别人改的数据，要么都在文件里，要么都不在
#[tokio::test]
#[ignore]
async fn postgres_dump_reads_everything_from_one_snapshot() {
    let srv = postgres();
    let sp = spec(ConnectionKind::Postgres, srv.port, "postgres", None, Some("postgres"));
    let (m, _) = session(&sp, false, false).await;
    let (other, _) = session(&sp, false, false).await;
    sql_ok(&m, "CREATE SCHEMA snap; CREATE TABLE snap.a_big (id INT, pad TEXT); CREATE TABLE snap.z_late (id INT, v TEXT); INSERT INTO snap.a_big SELECT i, repeat('x', 40) FROM generate_series(1, 600000) i; INSERT INTO snap.z_late VALUES (1, 'early')").await;
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("snap.sql");
    // 转储读到第一张（大）表的时候，另一条连接往最后才读的那张表里加一行
    let at = std::sync::Mutex::new(String::new());
    let never = AtomicBool::new(false);
    let progress = |p: JobProgress| {
        if let Some(l) = p.label {
            *at.lock().unwrap() = l;
        }
    };
    let dump = m.dump("c".into(), "snap".into(), f.to_str().unwrap().into(), DumpOptions::default(), &never, &progress);
    let write = async {
        for _ in 0..2000 {
            if at.lock().unwrap().contains("a_big") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        sql_ok(&other, "INSERT INTO snap.z_late VALUES (2, 'written-during-dump')").await;
        at.lock().unwrap().clone()
    };
    let (out, during) = tokio::join!(dump, write);
    out.unwrap();
    assert!(during.contains("a_big"), "那一行应该是在转储读第一张表的时候写进去的（这时候是「{during}」）：把第一张表弄大一点");
    assert_eq!(one(&m, "SELECT count(*) FROM snap.z_late").await, "2");
    let text = std::fs::read_to_string(&f).unwrap();
    assert!(text.contains("'early'"), "转储开始之前就有的行在文件里");
    // 原来每条查询各看各的：这一行是在读第一张表之后才写的，轮到读 z_late 时已经看得到了——文件里前后两张表不是同一个时刻的
    assert!(!text.contains("written-during-dump"), "转储开始之后才写的行不应该在文件里");
    // 转储完这条连接不在事务里，照常能用、能写
    sql_ok(&m, "INSERT INTO snap.z_late VALUES (3, 'after')").await;
    assert_eq!(m.get("c").unwrap().driver.open_tx().await, Some(false));
}
