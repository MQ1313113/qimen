//! Redis 集成测试：起本机 redis-server（随机端口），直连 + 经本机 sshd 隧道两条路径。
//!
//! 运行：`cargo test --lib redis::itest -- --ignored --test-threads=1`
//! 依赖：`brew install redis`（redis-server 在 PATH 里）；隧道用例另需 /usr/sbin/sshd。

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::{open_session, RedisManager, RedisSpec, Session};
use crate::error::AppError;
use crate::ssh::client::connect_chain;
use crate::ssh::itest::{accept, ctx, env, free_port, hop, key_auth, sshd};
use crate::ssh::prompt::testing::ScriptedAsker;

struct RedisServer {
    child: Child,
    port: u16,
}

impl Drop for RedisServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn redis_server(password: Option<&str>) -> RedisServer {
    let port = free_port();
    let mut cmd = Command::new("redis-server");
    cmd.args(["--port", &port.to_string(), "--bind", "127.0.0.1", "--save", "", "--appendonly", "no", "--loglevel", "warning"]);
    if let Some(p) = password {
        cmd.args(["--requirepass", p]);
    }
    let child = cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("需要 redis-server（brew install redis）");
    // 先装进带 Drop 的结构，启动失败时 panic 也能回收子进程
    let server = RedisServer { child, port };
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return server;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("redis-server 未能在端口 {port} 启动");
}

fn spec(port: u16, password: Option<&str>) -> RedisSpec {
    RedisSpec {
        host: "127.0.0.1".into(),
        port,
        username: String::new(),
        password: password.map(|p| zeroize::Zeroizing::new(p.to_string())),
        db: 0,
        tls: false,
    }
}

async fn manager_with(session: Session) -> (RedisManager, String) {
    let mgr = RedisManager::new();
    mgr.put("c1", Arc::new(session)).unwrap();
    (mgr, "c1".to_string())
}

#[tokio::test]
#[ignore]
async fn direct_connect_and_all_types() {
    let srv = redis_server(None);
    let (session, info) = open_session(&spec(srv.port, None), None).await.unwrap();
    assert!(!info.version.is_empty(), "应读到版本号");
    assert!(!info.via_tunnel);
    let (m, id) = manager_with(session).await;

    // String + TTL
    m.string_set(id.clone(), "s:1".into(), "你好 world".into(), Some(100)).await.unwrap();
    let v = m.key_value(id.clone(), "s:1".into()).await.unwrap();
    assert_eq!(v["type"], "string");
    assert_eq!(v["value"], "你好 world");
    assert!(v["ttl"].as_i64().unwrap() > 0 && v["ttl"].as_i64().unwrap() <= 100);
    m.key_expire(id.clone(), "s:1".into(), None).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "s:1".into()).await.unwrap().ttl, -1);

    // Hash
    m.hash_set(id.clone(), "h:1".into(), "f1".into(), "v1".into()).await.unwrap();
    m.hash_set(id.clone(), "h:1".into(), "f2".into(), "v2".into()).await.unwrap();
    let v = m.key_value(id.clone(), "h:1".into()).await.unwrap();
    assert_eq!(v["type"], "hash");
    // HGETALL 在 RESP2 下是平铺数组，RESP3 下是 map：两种都接受
    let flat = v["value"].as_array().map(|a| a.len()).unwrap_or(0);
    let map = v["value"].as_object().map(|o| o.len()).unwrap_or(0);
    assert!(flat == 4 || map == 2, "hash 值形状异常：{v}");
    m.hash_del(id.clone(), "h:1".into(), "f1".into()).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "h:1".into()).await.unwrap().len, Some(1));

    // List：推入、按下标改、按下标删
    for x in ["a", "b", "c"] {
        m.list_push(id.clone(), "l:1".into(), x.into(), false).await.unwrap();
    }
    m.list_push(id.clone(), "l:1".into(), "z".into(), true).await.unwrap();
    m.list_set(id.clone(), "l:1".into(), 1, "A".into()).await.unwrap();
    m.list_remove(id.clone(), "l:1".into(), 0).await.unwrap();
    let v = m.key_value(id.clone(), "l:1".into()).await.unwrap();
    assert_eq!(v["value"], json!(["A", "b", "c"]));

    // Set / ZSet
    m.set_add(id.clone(), "set:1".into(), "m1".into()).await.unwrap();
    m.set_add(id.clone(), "set:1".into(), "m2".into()).await.unwrap();
    m.set_remove(id.clone(), "set:1".into(), "m1".into()).await.unwrap();
    assert_eq!(m.key_value(id.clone(), "set:1".into()).await.unwrap()["value"], json!(["m2"]));
    m.zset_add(id.clone(), "z:1".into(), "p1".into(), 1.5).await.unwrap();
    m.zset_add(id.clone(), "z:1".into(), "p2".into(), 0.5).await.unwrap();
    let v = m.key_value(id.clone(), "z:1".into()).await.unwrap();
    assert_eq!(v["type"], "zset");
    let s = v["value"].to_string();
    assert!(s.contains("p2") && s.contains("p1"), "{s}");
    m.zset_remove(id.clone(), "z:1".into(), "p1".into()).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "z:1".into()).await.unwrap().len, Some(1));

    // SCAN 带模式 + 重命名 + 删除
    let page = m.scan(id.clone(), 0, "s:*".into(), 100).await.unwrap();
    assert_eq!(page.keys, vec!["s:1".to_string()]);
    m.key_rename(id.clone(), "s:1".into(), "s:2".into()).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "s:1".into()).await.unwrap().kind, "none");
    assert_eq!(m.key_delete(id.clone(), "s:2".into()).await.unwrap(), 1);

    // 切库后互不可见
    m.select(id.clone(), 3).await.unwrap();
    assert_eq!(m.dbsize(id.clone()).await.unwrap(), 0);
    m.select(id.clone(), 0).await.unwrap();
    assert!(m.dbsize(id.clone()).await.unwrap() >= 4);

    // 命令行：引号、二进制、错误
    let r = m.exec(id.clone(), "SET q \"a b\"".into()).await.unwrap();
    assert_eq!(r, "OK");
    assert_eq!(m.exec(id.clone(), "GET q".into()).await.unwrap(), "a b");
    let e = m.exec(id.clone(), "NOSUCHCMD".into()).await.unwrap_err();
    assert!(matches!(e, AppError::Redis(ref s) if s.to_lowercase().contains("unknown")), "{e}");
    // 不存在的会话
    assert!(matches!(m.dbsize("nope".into()).await, Err(AppError::NotFound(_))));
}

#[tokio::test]
#[ignore]
async fn auth_required_and_wrong_password() {
    let srv = redis_server(Some("pw-123"));
    let e = open_session(&spec(srv.port, None), None).await.err().expect("无密码应失败");
    assert!(matches!(e, AppError::AuthFailed(_)), "{e}");
    let e = open_session(&spec(srv.port, Some("bad")), None).await.err().expect("错密码应失败");
    assert!(matches!(e, AppError::AuthFailed(_)), "{e}");
    let (_s, info) = open_session(&spec(srv.port, Some("pw-123")), None).await.unwrap();
    assert!(!info.version.is_empty());
}

#[tokio::test]
#[ignore]
async fn connection_refused_is_readable() {
    let port = free_port();
    let e = open_session(&spec(port, None), None).await.err().unwrap();
    let msg = e.to_string();
    assert!(msg.contains("拒绝") || msg.contains("网络") || msg.contains("连接"), "{msg}");
}

#[tokio::test]
#[ignore]
async fn via_ssh_tunnel() {
    let srv = redis_server(None);
    let s = sshd("", "ed25519");
    let e = env();
    let asker = Arc::new(ScriptedAsker::new(vec![accept(true)]));
    let c = ctx(&e, asker);
    let hops = [hop("jump", s.port, key_auth("ed25519_plain", None))];
    let mgr = RedisManager::new();
    let lease = mgr.tunnels.forward("jump-conn", "127.0.0.1", srv.port, || connect_chain(&hops, &c)).await.unwrap();
    // 隧道端口不是 redis 自己的端口
    assert_ne!(lease.local_port, srv.port);
    let (session, info) = open_session(&spec(9, None), Some(lease)).await.unwrap();
    assert!(info.via_tunnel);
    mgr.put("r", Arc::new(session)).unwrap();
    mgr.string_set("r".into(), "t".into(), "via-tunnel".into(), None).await.unwrap();
    assert_eq!(mgr.key_value("r".into(), "t".into()).await.unwrap()["value"], "via-tunnel");
    // 共享连接在用
    assert_eq!(mgr.tunnels.active().await.len(), 1);
    mgr.close("r".into()).await.unwrap();
}
