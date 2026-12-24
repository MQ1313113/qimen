//! Redis 集成测试：起本机 redis-server（随机端口），直连 + 经本机 sshd 隧道两条路径。
//!
//! 运行：`cargo test --lib redis::itest -- --ignored --test-threads=1`
//! 依赖：`brew install redis`（redis-server 在 PATH 里）；隧道用例另需 /usr/sbin/sshd。

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;

use super::{open_session, Forwarder, Mode, RedisManager, RedisSpec, Session, TlsOptions, TlsVerify};
use crate::error::AppError;
use crate::ssh::itest::{accept, env, free_port, hop, key_auth, sshd};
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
        tls_opts: Default::default(),
        mode: Mode::Standalone,
    }
}

/// 经测试用 sshd 的转发器（和正式代码里 `tunnel_forwarder` 走同一条路）
fn forwarder(mgr: &RedisManager, hops: Vec<crate::ssh::client::HopSpec>, e: &crate::ssh::itest::Env, asker: Arc<ScriptedAsker>) -> Forwarder {
    super::tunnel_forwarder(mgr.tunnels.clone(), "jump-conn".into(), hops, "test".into(), e.kh.clone(), asker)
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
    let v = m.key_value(id.clone(), "s:1".into(), None).await.unwrap();
    assert_eq!(v["type"], "string");
    assert_eq!(v["value"], "你好 world");
    assert!(v["ttl"].as_i64().unwrap() > 0 && v["ttl"].as_i64().unwrap() <= 100);
    m.key_expire(id.clone(), "s:1".into(), None).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "s:1".into()).await.unwrap().ttl, -1);

    // Hash
    m.hash_set(id.clone(), "h:1".into(), "f1".into(), "v1".into()).await.unwrap();
    m.hash_set(id.clone(), "h:1".into(), "f2".into(), "v2".into()).await.unwrap();
    let v = m.key_value(id.clone(), "h:1".into(), None).await.unwrap();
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
    let v = m.key_value(id.clone(), "l:1".into(), None).await.unwrap();
    assert_eq!(v["value"], json!(["A", "b", "c"]));

    // Set / ZSet
    m.set_add(id.clone(), "set:1".into(), "m1".into()).await.unwrap();
    m.set_add(id.clone(), "set:1".into(), "m2".into()).await.unwrap();
    m.set_remove(id.clone(), "set:1".into(), "m1".into()).await.unwrap();
    assert_eq!(m.key_value(id.clone(), "set:1".into(), None).await.unwrap()["value"], json!(["m2"]));
    m.zset_add(id.clone(), "z:1".into(), "p1".into(), 1.5).await.unwrap();
    m.zset_add(id.clone(), "z:1".into(), "p2".into(), 0.5).await.unwrap();
    let v = m.key_value(id.clone(), "z:1".into(), None).await.unwrap();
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
    // 改名成已经有的名字：不改，两个键都原样（原来用的 RENAME 会把 h:1 整个顶掉）
    let err = m.key_rename(id.clone(), "s:2".into(), "h:1".into()).await.unwrap_err();
    assert!(err.to_string().contains("已经有一个叫「h:1」的键了"), "{err}");
    assert_eq!(m.key_info(id.clone(), "h:1".into()).await.unwrap().kind, "hash");
    assert_eq!(m.key_info(id.clone(), "s:2".into()).await.unwrap().kind, "string");
    // 键已经不在了：说明白，不是一句 ERR no such key
    let err = m.key_rename(id.clone(), "s:gone".into(), "s:3".into()).await.unwrap_err();
    assert!(err.to_string().contains("键「s:gone」已经不在了"), "{err}");
    // 名字没变：什么都不做（RENAMENX 对同一个名字会回「已存在」）
    m.key_rename(id.clone(), "s:2".into(), "s:2".into()).await.unwrap();
    assert_eq!(m.key_delete(id.clone(), "s:2".into(), None).await.unwrap(), 1);

    // 切库后互不可见
    m.select(id.clone(), 3).await.unwrap();
    assert_eq!(m.dbsize(id.clone()).await.unwrap(), 0);
    // 各库的键数（界面的库下拉框用）：空的库不在里面；不管现在选的是哪个库，问到的都是全部
    let counts = m.keyspace(id.clone()).await.unwrap();
    assert!(counts.iter().all(|c| c.db != 3), "{counts:?}");
    m.exec(id.clone(), "SET only-in-3 1".into(), false).await.unwrap();
    m.select(id.clone(), 0).await.unwrap();
    let size0 = m.dbsize(id.clone()).await.unwrap();
    assert!(size0 >= 4);
    let counts = m.keyspace(id.clone()).await.unwrap();
    assert_eq!(counts.iter().find(|c| c.db == 0).map(|c| c.keys), Some(size0), "{counts:?}");
    assert_eq!(counts.iter().find(|c| c.db == 3).map(|c| c.keys), Some(1), "{counts:?}");
    assert!(matches!(m.keyspace("nope".into()).await, Err(AppError::NotFound(_))));

    // 命令行：引号、二进制、错误
    let r = m.exec(id.clone(), "SET q \"a b\"".into(), false).await.unwrap();
    assert_eq!(r, "OK");
    assert_eq!(m.exec(id.clone(), "GET q".into(), false).await.unwrap(), "a b");
    let e = m.exec(id.clone(), "NOSUCHCMD".into(), false).await.unwrap_err();
    assert!(matches!(e, AppError::Redis(ref s) if s.to_lowercase().contains("unknown")), "{e}");
    // 不存在的会话
    assert!(matches!(m.dbsize("nope".into()).await, Err(AppError::NotFound(_))));

    // 内存占用（Redis 4+）
    assert!(m.key_info(id.clone(), "h:1".into()).await.unwrap().memory.unwrap_or(0) > 0);

    // 新建键：各类型；已存在拒绝
    m.key_create(id.clone(), "n:s".into(), "string".into(), json!("v"), Some(60)).await.unwrap();
    m.key_create(id.clone(), "n:h".into(), "hash".into(), json!({"a": "1", "b": 2}), None).await.unwrap();
    m.key_create(id.clone(), "n:l".into(), "list".into(), json!(["x", "y"]), None).await.unwrap();
    m.key_create(id.clone(), "n:set".into(), "set".into(), json!(["x"]), None).await.unwrap();
    m.key_create(id.clone(), "n:z".into(), "zset".into(), json!({"p": 1.5, "q": "2"}), None).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "n:h".into()).await.unwrap().len, Some(2));
    assert_eq!(m.key_info(id.clone(), "n:z".into()).await.unwrap().len, Some(2));
    assert!(m.key_info(id.clone(), "n:s".into()).await.unwrap().ttl > 0);
    assert!(matches!(m.key_create(id.clone(), "n:s".into(), "string".into(), json!("v"), None).await, Err(AppError::Invalid(_))));
    assert!(matches!(m.key_create(id.clone(), "n:bad".into(), "zset".into(), json!({"p": "x"}), None).await, Err(AppError::Invalid(_))));

    // 大 key：total / truncated / 字段过滤
    for i in 0..1500 {
        m.hash_set(id.clone(), "big:h".into(), format!("field{i}"), i.to_string()).await.unwrap();
    }
    let v = m.key_value(id.clone(), "big:h".into(), None).await.unwrap();
    assert_eq!(v["total"], 1500);
    assert_eq!(v["truncated"], true);
    let v = m.key_value(id.clone(), "big:h".into(), Some("field99*".into())).await.unwrap();
    // field99, field990..field999 共 11 个
    let n = v["value"].as_array().map(|a| a.len() / 2).or_else(|| v["value"].as_object().map(|o| o.len())).unwrap();
    assert_eq!(n, 11, "{v}");
    // 列表不在后端筛选：带着筛选词来，回来的也是原样的全部（界面按下标改 / 删，筛掉一部分之后下标就对不上了）
    let v = m.key_value(id.clone(), "l:1".into(), Some("B".into())).await.unwrap();
    assert_eq!(v["value"], json!(["A", "b", "c"]));

    // 批量删除：预览 + 删除；空模式 / * 拒绝
    let p = m.keys_preview(id.clone(), "n:*".into(), 100).await.unwrap();
    assert_eq!(p["keys"].as_array().unwrap().len(), 5);
    assert_eq!(p["more"], false);
    let p2 = m.keys_preview(id.clone(), "n:*".into(), 2).await.unwrap();
    assert_eq!((p2["keys"].as_array().unwrap().len(), p2["more"].as_bool()), (2, Some(true)));
    assert!(matches!(m.keys_preview(id.clone(), "*".into(), 10).await, Err(AppError::Invalid(_))));
    let keys: Vec<String> = p["keys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().to_string()).collect();
    assert_eq!(m.keys_delete(id.clone(), keys, None).await.unwrap(), 5);
    assert_eq!(m.keys_preview(id.clone(), "n:*".into(), 100).await.unwrap()["keys"].as_array().unwrap().len(), 0);
}

/// 名字不是 UTF-8 文本的键（Java 的序列化器、带二进制前缀的键…）：扫得出来、打得开、改得了、删得掉。
/// 原来键名一律按 UTF-8 转成字符串，转不了的字节变成 �，名字回不到服务器上去——界面上读出来是「键不存在」
#[tokio::test]
#[ignore]
async fn keys_whose_names_are_not_text_can_be_opened_changed_and_deleted() {
    let srv = redis_server(None);
    let (session, _) = open_session(&spec(srv.port, None), None).await.unwrap();
    let (m, id) = manager_with(session).await;

    // 命令行里双引号中的 \xHH 是一个字节：写进去两个名字不是文本的键
    assert_eq!(m.exec(id.clone(), r#"SET "\xff\xfecache:1" v1"#.into(), false).await.unwrap(), "OK");
    m.exec(id.clone(), r#"HSET "\xff\xfecache:h" f v"#.into(), false).await.unwrap();
    m.exec(id.clone(), "SET plain 1".into(), false).await.unwrap();
    // 服务器上确实是那几个字节（redis-cli 自己把读不出来的字节写成 \xHH）
    let listed = cli(srv.port, &["--no-raw", "KEYS", "*cache:1"]);
    assert!(listed.contains(r"\xff\xfecache:1"), "{listed}");
    assert_eq!(m.exec(id.clone(), r#"GET "\xff\xfecache:1""#.into(), false).await.unwrap(), "v1");

    // 扫出来的是编号：文本的键就是它自己，不是文本的带着标记；拿编号能原样找回那个键
    let bin = super::key_out(b"\xff\xfecache:1");
    let bin_h = super::key_out(b"\xff\xfecache:h");
    let mut keys = m.scan(id.clone(), 0, "*".into(), 100).await.unwrap().keys;
    keys.sort();
    let mut want = vec![bin.clone(), bin_h.clone(), "plain".to_string()];
    want.sort();
    assert_eq!(keys, want);
    assert!(!bin.contains('\u{fffd}'), "编号里不该有 �：{bin:?}");

    // 打开：类型、值、长度都读得到
    assert_eq!(m.key_info(id.clone(), bin.clone()).await.unwrap().kind, "string");
    assert_eq!(m.key_value(id.clone(), bin.clone(), None).await.unwrap()["value"], "v1");
    // 改值（过期时间不动）、设过期时间
    m.key_expire(id.clone(), bin.clone(), Some(300)).await.unwrap();
    m.string_set_keep_ttl(id.clone(), bin.clone(), "v2".into()).await.unwrap();
    let v = m.key_value(id.clone(), bin.clone(), None).await.unwrap();
    assert_eq!(v["value"], "v2");
    assert!((1..=300).contains(&v["ttl"].as_i64().unwrap()), "{v}");
    m.string_set(id.clone(), bin.clone(), "v3".into(), None).await.unwrap();
    assert_eq!(m.key_info(id.clone(), bin.clone()).await.unwrap().ttl, -1);
    // 集合类：加一项、删一项
    m.hash_set(id.clone(), bin_h.clone(), "g".into(), "w".into()).await.unwrap();
    assert_eq!(m.key_info(id.clone(), bin_h.clone()).await.unwrap().len, Some(2));
    m.hash_del(id.clone(), bin_h.clone(), "f".into()).await.unwrap();
    assert_eq!(m.key_value(id.clone(), bin_h.clone(), None).await.unwrap()["value"], json!(["g", "w"]));

    // 批量删除：预览里列的也是编号，照着删得掉
    let p = m.keys_preview(id.clone(), "*cache:h".into(), 10).await.unwrap();
    assert_eq!(p["keys"], json!([bin_h]));
    assert_eq!(m.keys_delete(id.clone(), vec![bin_h.clone()], None).await.unwrap(), 1);
    assert_eq!(m.key_info(id.clone(), bin_h.clone()).await.unwrap().kind, "none");

    // 改名：名字被占着时不改，报错里的名字是给人看的写法（不是编号）
    let err = m.key_rename(id.clone(), "plain".into(), bin.clone()).await.unwrap_err();
    assert!(err.to_string().contains(r"已经有一个叫「\xff\xfecache:1」的键了"), "{err}");
    // 改成一个文本的名字
    m.key_rename(id.clone(), bin.clone(), "cache:1".into()).await.unwrap();
    assert_eq!(m.key_value(id.clone(), "cache:1".into(), None).await.unwrap()["value"], "v3");
    assert_eq!(m.key_info(id.clone(), bin.clone()).await.unwrap().kind, "none");
    // 新建、已经有了拒绝、删掉
    m.key_create(id.clone(), bin.clone(), "list".into(), json!(["a", "b"]), None).await.unwrap();
    assert_eq!(m.key_value(id.clone(), bin.clone(), None).await.unwrap()["value"], json!(["a", "b"]));
    m.list_push(id.clone(), bin.clone(), "c".into(), false).await.unwrap();
    m.list_set(id.clone(), bin.clone(), 0, "A".into()).await.unwrap();
    m.list_remove(id.clone(), bin.clone(), 1).await.unwrap();
    assert_eq!(m.key_value(id.clone(), bin.clone(), None).await.unwrap()["value"], json!(["A", "c"]));
    let err = m.key_create(id.clone(), bin.clone(), "string".into(), json!("x"), None).await.unwrap_err();
    assert!(err.to_string().contains(r"键「\xff\xfecache:1」已存在"), "{err}");
    assert_eq!(m.key_delete(id.clone(), bin.clone(), None).await.unwrap(), 1);
    assert_eq!(cli(srv.port, &["--no-raw", "KEYS", "*cache*"]), "1) \"cache:1\"");

    // 字段名、成员也一样：不是文本的能改值、改分数、删掉（原来名字送不回服务器，界面上不给删）
    m.exec(id.clone(), r#"HSET hb "\xff\x01" v1 plain v2"#.into(), false).await.unwrap();
    m.exec(id.clone(), r#"SADD sb "\xfe\x02" plain"#.into(), false).await.unwrap();
    m.exec(id.clone(), r#"ZADD zb 1 "\xfd\x03" 2 plain"#.into(), false).await.unwrap();
    let fb = super::key_out(b"\xff\x01");
    // 读回来的值里，不是文本的名字是 {"$binaryHex": …}（界面把它换成编号再送回来）
    let h = m.key_value(id.clone(), "hb".into(), None).await.unwrap();
    assert!(h["value"].to_string().contains(r#"{"$binaryHex":"ff01"}"#), "{h}");
    m.hash_set(id.clone(), "hb".into(), fb.clone(), "v1-改".into()).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "hb".into()).await.unwrap().len, Some(2), "改的是原来那个字段，不是多出一个");
    assert_eq!(m.exec(id.clone(), r#"HGET hb "\xff\x01""#.into(), false).await.unwrap(), "v1-改");
    m.hash_del(id.clone(), "hb".into(), fb.clone()).await.unwrap();
    assert_eq!(m.key_value(id.clone(), "hb".into(), None).await.unwrap()["value"], json!(["plain", "v2"]));
    m.set_remove(id.clone(), "sb".into(), super::key_out(b"\xfe\x02")).await.unwrap();
    assert_eq!(m.key_value(id.clone(), "sb".into(), None).await.unwrap()["value"], json!(["plain"]));
    m.set_add(id.clone(), "sb".into(), super::key_out(b"\xfe\x09")).await.unwrap();
    assert_eq!(m.exec(id.clone(), r#"SISMEMBER sb "\xfe\x09""#.into(), false).await.unwrap(), 1);
    let zm = super::key_out(b"\xfd\x03");
    m.zset_add(id.clone(), "zb".into(), zm.clone(), 9.0).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "zb".into()).await.unwrap().len, Some(2));
    assert_eq!(m.exec(id.clone(), r#"ZSCORE zb "\xfd\x03""#.into(), false).await.unwrap(), "9");
    m.zset_remove(id.clone(), "zb".into(), zm).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "zb".into()).await.unwrap().len, Some(1));
    // 文本的字段名 / 成员照原来的
    m.hash_set(id.clone(), "hb".into(), "plain".into(), "v3".into()).await.unwrap();
    assert_eq!(m.key_value(id.clone(), "hb".into(), None).await.unwrap()["value"], json!(["plain", "v3"]));

    // 名字正好以那个标记开头的文本键（极少见）：也是换一种写法传，来回还是它自己
    let odd = super::key_out("\u{1}hex:zz".as_bytes());
    m.key_create(id.clone(), odd.clone(), "string".into(), json!("odd"), None).await.unwrap();
    assert!(m.scan(id.clone(), 0, "*hex*".into(), 100).await.unwrap().keys.contains(&odd));
    assert_eq!(m.key_value(id.clone(), odd.clone(), None).await.unwrap()["value"], "odd");
    // 写坏了的编号：直接拒绝，不发给服务器
    assert!(matches!(m.key_info(id.clone(), "\u{1}hex:zz".into()).await, Err(AppError::Invalid(_))));
    assert!(matches!(m.keys_delete(id.clone(), vec!["plain".into(), "\u{1}hex:f".into()], None).await, Err(AppError::Invalid(_))));
    assert_eq!(m.key_info(id.clone(), "plain".into()).await.unwrap().kind, "string", "有一个编号不对时一个都不删");
}

/// ZSet 能倒着看（分数从高到低）；带着筛选的也按分数排（ZSCAN 自己的先后等于乱的）。
/// 保活的 PING：报出现在读写的节点、连接正忙就跳过、服务器没了报「断了」
#[tokio::test]
#[ignore]
async fn zset_order_and_keepalive_ping() {
    let srv = redis_server(None);
    let (session, _) = open_session(&spec(srv.port, None), None).await.unwrap();
    let (m, id) = manager_with(session).await;
    let members = |v: &serde_json::Value| v["value"].as_array().unwrap().iter().step_by(2).map(|x| x.as_str().unwrap().to_string()).collect::<Vec<_>>();

    for (member, score) in [("m:c", 3.0), ("m:a", 1.0), ("x:z", 9.5), ("m:b", 2.0), ("m:b2", 2.0)] {
        m.zset_add(id.clone(), "z".into(), member.into(), score).await.unwrap();
    }
    let v = m.key_value_upto(id.clone(), "z".into(), None, None, false, false).await.unwrap();
    assert_eq!(members(&v), ["m:a", "m:b", "m:b2", "m:c", "x:z"]);
    let v = m.key_value_upto(id.clone(), "z".into(), None, None, true, false).await.unwrap();
    assert_eq!(members(&v), ["x:z", "m:c", "m:b2", "m:b", "m:a"]);
    assert_eq!(v["value"][1], "9.5", "分数跟着成员走");
    assert_eq!(members(&m.key_value_upto(id.clone(), "z".into(), Some("m:*".into()), None, true, false).await.unwrap()), ["m:c", "m:b2", "m:b", "m:a"]);
    assert_eq!(members(&m.key_value_upto(id.clone(), "z".into(), Some("m:".into()), None, false, false).await.unwrap()), ["m:a", "m:b", "m:b2", "m:c"]);

    // 大一点的 ZSet（服务器换成跳表存，ZSCAN 的先后和分数无关）：带着筛选取回来的仍然按分数排
    let mut line = String::from("ZADD zbig");
    for i in 0..400 {
        line.push_str(&format!(" {} k{i}", (i * 37) % 400));
    }
    m.exec(id.clone(), line, false).await.unwrap();
    let scores = |v: &serde_json::Value| v["value"].as_array().unwrap().iter().skip(1).step_by(2).map(|x| x.as_str().unwrap().parse::<f64>().unwrap()).collect::<Vec<_>>();
    let up = scores(&m.key_value_upto(id.clone(), "zbig".into(), Some("k*".into()), None, false, false).await.unwrap());
    assert_eq!(up.len(), 400);
    assert!(up.windows(2).all(|w| w[0] <= w[1]), "应该按分数从低到高：{:?}", &up[..12]);
    let down = scores(&m.key_value_upto(id.clone(), "zbig".into(), Some("k*".into()), None, true, false).await.unwrap());
    assert!(down.windows(2).all(|w| w[0] >= w[1]), "应该按分数从高到低：{:?}", &down[..12]);
    // 超过上限的：倒着看拿到的是分数最高的那一批
    let mut line = String::from("ZADD zhuge");
    for i in 0..1200 {
        line.push_str(&format!(" {i} k{i}"));
    }
    m.exec(id.clone(), line, false).await.unwrap();
    let v = m.key_value_upto(id.clone(), "zhuge".into(), None, None, true, false).await.unwrap();
    assert_eq!((v["truncated"].as_bool(), v["total"].as_i64()), (Some(true), Some(1200)));
    let top = scores(&v);
    assert_eq!((top.len(), top[0], top[999]), (1000, 1199.0, 200.0));

    // List 从尾巴看起：拿到的是最后那一批，offset 是第一项的下标——照着下标改、删，动的就是看到的那一项
    let mut line = String::from("RPUSH q");
    for i in 0..1203 {
        line.push_str(&format!(" v{i}"));
    }
    m.exec(id.clone(), line, false).await.unwrap();
    let head = m.key_value_upto(id.clone(), "q".into(), None, None, false, false).await.unwrap();
    assert_eq!((head["offset"].as_u64(), head["value"][0].as_str(), head["value"].as_array().unwrap().len(), head["truncated"].as_bool()), (Some(0), Some("v0"), 1000, Some(true)));
    let tail = m.key_value_upto(id.clone(), "q".into(), None, None, false, true).await.unwrap();
    let items = tail["value"].as_array().unwrap();
    assert_eq!((tail["offset"].as_u64(), items.len(), items[0].as_str(), items[999].as_str(), tail["truncated"].as_bool()), (Some(203), 1000, Some("v203"), Some("v1202"), Some(true)));
    // 界面上最上面那一行是最后一项：下标 = offset + 999
    m.list_set(id.clone(), "q".into(), 203 + 999, "LAST".into()).await.unwrap();
    m.list_remove(id.clone(), "q".into(), 203).await.unwrap();
    assert_eq!(cli(srv.port, &["LRANGE", "q", "-1", "-1"]), "LAST");
    assert_eq!(cli(srv.port, &["LINDEX", "q", "203"]), "v204");
    // 短的列表：从哪头看都是全部，offset 是 0
    m.exec(id.clone(), "RPUSH short a b c".into(), false).await.unwrap();
    let v = m.key_value_upto(id.clone(), "short".into(), None, None, false, true).await.unwrap();
    assert_eq!((v["offset"].as_u64(), v["truncated"].as_bool()), (Some(0), Some(false)));
    assert_eq!(v["value"], json!(["a", "b", "c"]));
    // 「再多显示」之后尾巴那一批跟着变大
    let v = m.key_value_upto(id.clone(), "q".into(), None, Some(2000), false, true).await.unwrap();
    assert_eq!((v["offset"].as_u64(), v["value"].as_array().unwrap().len(), v["truncated"].as_bool()), (Some(0), 1202, Some(false)));

    // 保活
    assert_eq!(m.ping(id.clone()).await.unwrap(), Some(vec![format!("127.0.0.1:{}", srv.port)]));
    assert!(matches!(m.ping("nope".into()).await, Err(AppError::NotFound(_))));
    {
        // 连接正忙（有别的命令拿着它）：不排队等，这一次跳过
        let s = m.get(&id).unwrap();
        let _held = s.conn.lock().await;
        let r = tokio::time::timeout(Duration::from_secs(5), m.ping(id.clone())).await.expect("连接正忙时不该排队等");
        assert_eq!(r.unwrap(), None);
    }
    // 服务器卡住不回应、连接还在（闲着的连接被防火墙悄悄丢掉也是这个样子）：等一阵没有回应就算「断了」，不是一直等下去
    let signal = |sig: &str| {
        let _ = Command::new("kill").args([sig, &srv.child.id().to_string()]).status();
    };
    signal("-STOP");
    let started = std::time::Instant::now();
    let err = m.ping(id.clone()).await.unwrap_err();
    signal("-CONT");
    assert!(matches!(err, AppError::Ssh(ref t) if t.contains("没有回应")), "{err:?}");
    assert!(started.elapsed() < Duration::from_secs(20), "等了 {:?} 才报出来", started.elapsed());
    // 服务器缓过来了：这条连接接着能用
    assert_eq!(m.ping(id.clone()).await.unwrap(), Some(vec![format!("127.0.0.1:{}", srv.port)]));
    // 服务器没了：报的是「连接断了」那一类（界面靠这个出「重新连接」）
    drop(srv);
    let err = m.ping(id.clone()).await.unwrap_err();
    assert!(matches!(err, AppError::Ssh(_)), "{err:?}");
}

/// 三件事：慢一点的命令不会被库里默认的 0.5 秒响应超时掐掉；只改值的时候过期时间原样留着；
/// 列表带着筛选取回来的仍然是全部元素（界面按下标改、删，少了几个下标就对不上了）
#[tokio::test]
#[ignore]
async fn slow_commands_ttl_kept_and_list_indexes() {
    let srv = redis_server(None);
    let (session, _) = open_session(&spec(srv.port, None), None).await.unwrap();
    let (m, id) = manager_with(session).await;

    // BLPOP 等满 1 秒才回：比 redis 库默认的响应超时（500ms）长
    let started = std::time::Instant::now();
    let v = m.exec(id.clone(), "BLPOP __qimen_no_such_list__ 1".into(), false).await.unwrap();
    assert!(v.is_null(), "{v}");
    assert!(started.elapsed() >= Duration::from_millis(900), "{:?}", started.elapsed());

    // 命令行里敲会把这条连接弄坏的命令：不执行、说明原因；之后界面照常能用
    // （不拦的话：SUBSCRIBE 之后读什么都报 only … allowed in this context，MULTI 之后全回 QUEUED，只能关掉标签重开）
    for (line, word) in [("SUBSCRIBE foo", "发布 / 订阅"), ("MONITOR", "没有执行"), ("MULTI", "EVAL"), ("CLIENT REPLY OFF", "卡住"), ("BLPOP q 0", "超时写的是 0")] {
        let e = m.exec(id.clone(), line.into(), false).await.unwrap_err();
        assert!(matches!(e, AppError::Redis(_)) && e.to_string().contains(word), "{line}：{e}");
    }
    m.string_set(id.clone(), "still:ok".into(), "1".into(), None).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "still:ok".into()).await.unwrap().kind, "string");
    assert_eq!(m.exec(id.clone(), "GET still:ok".into(), false).await.unwrap(), json!("1"));

    // 带着模式扫描：库里 3000 个别的键、3 个要找的。一页就该把它们找出来，而且知道扫完了
    // （原来一次只看 count 个键，头一页多半是空的、游标还不是 0，界面上就成了「没有匹配的键」）
    for chunk in (0..3000).collect::<Vec<_>>().chunks(500) {
        let mut line = String::from("MSET");
        for i in chunk {
            line.push_str(&format!(" bulk:{i} v"));
        }
        m.exec(id.clone(), line, false).await.unwrap();
    }
    for i in 0..3 {
        m.string_set(id.clone(), format!("needle:{i}"), "v".into(), None).await.unwrap();
    }
    let page = m.scan(id.clone(), 0, "needle:*".into(), 100).await.unwrap();
    let mut found = page.keys.clone();
    found.sort();
    assert_eq!((found, page.cursor), (vec!["needle:0".to_string(), "needle:1".to_string(), "needle:2".to_string()], 0));
    // 不带模式：一页回来的不重复，够一页就回（不会一口气把 3000 个都扫回来）
    let page = m.scan(id.clone(), 0, "*".into(), 100).await.unwrap();
    let unique: std::collections::HashSet<_> = page.keys.iter().collect();
    assert!(page.cursor != 0 && page.keys.len() >= 100 && page.keys.len() < 1500 && unique.len() == page.keys.len(), "{} 个，游标 {}", page.keys.len(), page.cursor);

    // 集合类默认只取前 1000 项；界面上点「再多显示一些」时可以多取，最多 2 万
    let mut line = String::from("RPUSH long:list");
    for i in 0..2500 {
        line.push_str(&format!(" e{i}"));
    }
    m.exec(id.clone(), line, false).await.unwrap();
    let v = m.key_value(id.clone(), "long:list".into(), None).await.unwrap();
    assert_eq!((v["value"].as_array().unwrap().len(), v["truncated"].as_bool(), v["total"].as_i64()), (1000, Some(true), Some(2500)));
    let v = m.key_value_upto(id.clone(), "long:list".into(), None, Some(2000), false, false).await.unwrap();
    assert_eq!((v["value"].as_array().unwrap().len(), v["truncated"].as_bool()), (2000, Some(true)));
    assert_eq!(v["value"][1999], "e1999");
    let v = m.key_value_upto(id.clone(), "long:list".into(), None, Some(1_000_000), false, false).await.unwrap();
    assert_eq!((v["value"].as_array().unwrap().len(), v["truncated"].as_bool()), (2500, Some(false)));
    // 流：最新的在前
    for i in 1..=3 {
        m.exec(id.clone(), format!("XADD ev:s {i}-0 n {i}"), false).await.unwrap();
    }
    let v = m.key_value(id.clone(), "ev:s".into(), None).await.unwrap();
    assert!(v["value"].to_string().find("3-0").unwrap() < v["value"].to_string().find("1-0").unwrap(), "{v}");

    // 只改值：TTL 接着原来的走（两条路都试：KEEPTTL，和老版本服务器的退路）
    m.string_set(id.clone(), "t:1".into(), "v1".into(), Some(100)).await.unwrap();
    m.string_set_keep_ttl(id.clone(), "t:1".into(), "v2".into()).await.unwrap();
    let v = m.key_value(id.clone(), "t:1".into(), None).await.unwrap();
    assert_eq!(v["value"], "v2");
    let ttl = v["ttl"].as_i64().unwrap();
    assert!(ttl > 90 && ttl <= 100, "{ttl}");
    m.string_set_keep_ttl_legacy(id.clone(), "t:1".into(), "v3".into()).await.unwrap();
    let v = m.key_value(id.clone(), "t:1".into(), None).await.unwrap();
    assert_eq!(v["value"], "v3");
    let ttl = v["ttl"].as_i64().unwrap();
    assert!(ttl > 90 && ttl <= 100, "{ttl}");
    // 原来是永久的仍然永久；原来没有这个键就建出来（永久）
    m.string_set(id.clone(), "t:2".into(), "a".into(), None).await.unwrap();
    m.string_set_keep_ttl(id.clone(), "t:2".into(), "b".into()).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "t:2".into()).await.unwrap().ttl, -1);
    m.string_set_keep_ttl_legacy(id.clone(), "t:2".into(), "c".into()).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "t:2".into()).await.unwrap().ttl, -1);
    m.string_set_keep_ttl(id.clone(), "t:3".into(), "new".into()).await.unwrap();
    m.string_set_keep_ttl_legacy(id.clone(), "t:4".into(), "new".into()).await.unwrap();
    assert_eq!(m.key_info(id.clone(), "t:3".into()).await.unwrap().ttl, -1);
    assert_eq!(m.key_info(id.clone(), "t:4".into()).await.unwrap().ttl, -1);
    // 明确给了 TTL 的老用法不变
    m.string_set(id.clone(), "t:1".into(), "v4".into(), Some(50)).await.unwrap();
    let ttl = m.key_info(id.clone(), "t:1".into()).await.unwrap().ttl;
    assert!(ttl > 40 && ttl <= 50, "{ttl}");

    // 列表：带筛选也是全部元素、原来的顺序
    for x in ["a", "b1", "c", "b2"] {
        m.list_push(id.clone(), "l:f".into(), x.into(), false).await.unwrap();
    }
    let v = m.key_value(id.clone(), "l:f".into(), Some("b".into())).await.unwrap();
    assert_eq!(v["value"], json!(["a", "b1", "c", "b2"]));
    // 所以界面上筛出来的「b2」是第 3 个：按这个下标删，删的就是它
    m.list_remove(id.clone(), "l:f".into(), 3).await.unwrap();
    assert_eq!(m.key_value(id.clone(), "l:f".into(), None).await.unwrap()["value"], json!(["a", "b1", "c"]));
}

#[tokio::test]
#[ignore]
async fn deleting_keys_can_be_undone() {
    let srv = redis_server(None);
    let (session, _) = open_session(&spec(srv.port, None), None).await.unwrap();
    let (m, id) = manager_with(session).await;

    // 单键：值、类型、剩下的过期时间都恢复；同一组只能撤销一次
    m.string_set(id.clone(), "k1".into(), "hello".into(), Some(60)).await.unwrap();
    assert_eq!(m.key_delete(id.clone(), "k1".into(), Some("g1".into())).await.unwrap(), 1);
    assert_eq!(m.key_info(id.clone(), "k1".into()).await.unwrap().kind, "none");
    let r = m.undo_delete(id.clone(), "g1".into()).await.unwrap();
    assert_eq!((r["restored"].as_u64(), r["total"].as_u64()), (Some(1), Some(1)));
    assert_eq!(m.key_value(id.clone(), "k1".into(), None).await.unwrap()["value"], "hello");
    let ttl = m.key_info(id.clone(), "k1".into()).await.unwrap().ttl;
    assert!(ttl > 0 && ttl <= 60, "ttl={ttl}");
    let r = m.undo_delete(id.clone(), "g1".into()).await.unwrap();
    assert_eq!((r["restored"].as_u64(), r["total"].as_u64()), (Some(0), Some(0)));

    // 批量（几批用同一个组号）：一次撤销都恢复；后来新建的同名键不覆盖
    m.exec(id.clone(), "MSET a 1 b 2 c 3".into(), false).await.unwrap();
    assert_eq!(m.keys_delete(id.clone(), vec!["a".into(), "b".into()], Some("g2".into())).await.unwrap(), 2);
    assert_eq!(m.keys_delete(id.clone(), vec!["c".into()], Some("g2".into())).await.unwrap(), 1);
    m.string_set(id.clone(), "b".into(), "new".into(), None).await.unwrap();
    let r = m.undo_delete(id.clone(), "g2".into()).await.unwrap();
    assert_eq!((r["restored"].as_u64(), r["total"].as_u64()), (Some(2), Some(3)));
    assert_eq!(m.key_value(id.clone(), "a".into(), None).await.unwrap()["value"], "1");
    assert_eq!(m.key_value(id.clone(), "b".into(), None).await.unwrap()["value"], "new");
    assert_eq!(m.key_value(id.clone(), "c".into(), None).await.unwrap()["value"], "3");

    // 没给组号（或删的时候键已经不在）：记不下快照，撤销时什么也没有
    m.string_set(id.clone(), "plain".into(), "x".into(), None).await.unwrap();
    assert_eq!(m.key_delete(id.clone(), "plain".into(), None).await.unwrap(), 1);
    assert_eq!(m.key_delete(id.clone(), "gone".into(), Some("g3".into())).await.unwrap(), 0);
    let r = m.undo_delete(id.clone(), "g3".into()).await.unwrap();
    assert_eq!((r["restored"].as_u64(), r["total"].as_u64()), (Some(0), Some(0)));
}

#[tokio::test]
#[ignore]
async fn production_guard_blocks_dangerous_commands_until_confirmed() {
    let srv = redis_server(None);
    let (session, info) = super::open_session_with(&spec(srv.port, None), None, true).await.unwrap();
    assert!(info.protected);
    let (m, id) = manager_with(session).await;
    let e = m.exec(id.clone(), "FLUSHDB".into(), false).await.unwrap_err();
    assert!(matches!(e, AppError::NeedsConfirm(_)), "{e}");
    // 普通命令不受影响
    assert_eq!(m.exec(id.clone(), "PING".into(), false).await.unwrap(), "PONG");
    // 确认后可执行
    assert_eq!(m.exec(id.clone(), "flushdb".into(), true).await.unwrap(), "OK");
    // 非生产连接不拦
    let (s2, _) = open_session(&spec(srv.port, None), None).await.unwrap();
    let m2 = RedisManager::new();
    m2.put("x", Arc::new(s2)).unwrap();
    assert_eq!(m2.exec("x".into(), "FLUSHDB".into(), false).await.unwrap(), "OK");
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
    let hops = [hop("jump", s.port, key_auth("ed25519_plain", None))];
    let mgr = RedisManager::new();
    let fw = forwarder(&mgr, hops.to_vec(), &e, asker.clone());
    // 填的是服务器自己的地址和端口；实际连的是本地转发端口（Redis 只听 127.0.0.1，能连上就说明走了隧道）
    let (session, info) = open_session(&spec(srv.port, None), Some(fw)).await.unwrap();
    assert!(info.via_tunnel);
    mgr.put("r", Arc::new(session)).unwrap();
    mgr.string_set("r".into(), "t".into(), "via-tunnel".into(), None).await.unwrap();
    assert_eq!(mgr.key_value("r".into(), "t".into(), None).await.unwrap()["value"], "via-tunnel");
    // 共享连接在用
    assert_eq!(mgr.tunnels.active().await.len(), 1);
    mgr.close("r".into()).await.unwrap();
}

#[tokio::test]
#[ignore]
async fn test_connection_probe() {
    use crate::conntest::probe_redis;
    let srv = redis_server(Some("pw-123"));
    let msg = probe_redis(&spec(srv.port, Some("pw-123")), None).await.unwrap();
    assert!(msg.starts_with("连接成功：Redis ") && msg.contains("db0 有 0 个键") && !msg.contains("隧道"), "{msg}");
    assert!(probe_redis(&spec(srv.port, Some("bad")), None).await.is_err());
    assert!(probe_redis(&spec(srv.port, None), None).await.is_err());
    let closed = free_port();
    assert!(probe_redis(&spec(closed, None), None).await.is_err());
}

// ---------------- 哨兵 / 集群 ----------------

/// 一组子进程 + 它们的临时目录，丢弃时全部回收
struct Procs {
    children: Vec<Child>,
    _dir: tempfile::TempDir,
}

impl Drop for Procs {
    fn drop(&mut self) {
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn cli(port: u16, args: &[&str]) -> String {
    let out = Command::new("redis-cli").args(["-p", &port.to_string()]).args(args).output().expect("需要 redis-cli");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn wait_port(port: u16) {
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("端口 {port} 没有起来");
}

fn wait_until(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    for _ in 0..secs * 10 {
        if ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("等待超时：{what}");
}

/// 起一个 redis-server；起不来（参数不被这个版本接受等）时返回 None
fn try_spawn_redis(dir: &std::path::Path, port: u16, extra: &[&str]) -> Option<Child> {
    let d = dir.join(port.to_string());
    std::fs::create_dir_all(&d).unwrap();
    let mut child = Command::new("redis-server")
        .args(["--port", &port.to_string(), "--bind", "127.0.0.1", "--save", "", "--appendonly", "no", "--loglevel", "warning", "--dir", d.to_str().unwrap()])
        .args(extra)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("需要 redis-server（brew install redis）");
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return Some(child);
        }
        // 进程已经退出：不用再等
        if child.try_wait().ok().flatten().is_some() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

fn spawn_redis(dir: &std::path::Path, port: u16, extra: &[&str]) -> Child {
    try_spawn_redis(dir, port, extra).unwrap_or_else(|| panic!("redis-server 未能在端口 {port} 启动"))
}

/// 一主一从 + 三个哨兵（quorum 2，下线判定 1 秒）。返回 (进程, 主端口, 从端口, 哨兵端口)
fn sentinel_setup(password: Option<&str>) -> (Procs, u16, u16, Vec<u16>) {
    let dir = tempfile::tempdir().unwrap();
    let (m, r) = (free_port(), free_port());
    let auth: Vec<&str> = password.map(|p| vec!["--requirepass", p, "--masterauth", p]).unwrap_or_default();
    let mut children = vec![spawn_redis(dir.path(), m, &auth)];
    let mut rargs = vec!["--replicaof", "127.0.0.1"];
    let ms = m.to_string();
    rargs.push(&ms);
    rargs.extend(&auth);
    children.push(spawn_redis(dir.path(), r, &rargs));
    let mut sentinels = Vec::new();
    for _ in 0..3 {
        let sp = free_port();
        let conf = dir.path().join(format!("sentinel-{sp}.conf"));
        let mut text = format!(
            "port {sp}\nbind 127.0.0.1\ndir {}\nsentinel monitor mymaster 127.0.0.1 {m} 2\nsentinel down-after-milliseconds mymaster 1000\nsentinel failover-timeout mymaster 6000\nsentinel parallel-syncs mymaster 1\n",
            dir.path().display()
        );
        if let Some(p) = password {
            text.push_str(&format!("sentinel auth-pass mymaster {p}\n"));
        }
        std::fs::write(&conf, text).unwrap();
        children.push(Command::new("redis-sentinel").arg(&conf).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("需要 redis-sentinel"));
        wait_port(sp);
        sentinels.push(sp);
    }
    let procs = Procs { children, _dir: dir };
    // 等哨兵互相发现、并且看到了从节点：这之后故障切换才做得起来
    wait_until("哨兵就绪", 30, || {
        sentinels.iter().all(|sp| {
            let info = cli(*sp, &["sentinel", "master", "mymaster"]);
            let field = |name: &str| info.lines().skip_while(|l| *l != name).nth(1).unwrap_or("").to_string();
            field("num-other-sentinels") == "2" && field("num-slaves") == "1"
        })
    });
    (procs, m, r, sentinels)
}

fn sentinel_spec(port: u16, master: &str, password: Option<&str>) -> RedisSpec {
    RedisSpec { mode: Mode::Sentinel { master: master.into() }, ..spec(port, password) }
}

#[tokio::test]
#[ignore]
async fn sentinel_finds_master_and_follows_failover() {
    let (mut procs, m, r, sentinels) = sentinel_setup(Some("pw-s"));
    // 填的是哨兵地址；实际连到主节点
    let (session, info) = open_session(&sentinel_spec(sentinels[0], "mymaster", Some("pw-s")), None).await.unwrap();
    assert_eq!((info.mode.as_str(), info.nodes.clone()), ("sentinel", vec![format!("127.0.0.1:{m}")]));
    let (mgr, id) = manager_with(session).await;
    mgr.string_set(id.clone(), "k".into(), "before".into(), None).await.unwrap();
    assert_eq!(mgr.key_value(id.clone(), "k".into(), None).await.unwrap()["value"], "before");
    // 切库：重开连接，仍然在主节点上
    mgr.select(id.clone(), 3).await.unwrap();
    mgr.string_set(id.clone(), "in3".into(), "x".into(), None).await.unwrap();
    assert_eq!(cli(m, &["-a", "pw-s", "--no-auth-warning", "-n", "3", "get", "in3"]), "x");
    mgr.select(id.clone(), 0).await.unwrap();
    // 等从节点同步到这条数据，故障切换后才读得到
    wait_until("从节点同步", 10, || cli(r, &["-a", "pw-s", "--no-auth-warning", "get", "k"]) == "before");

    // 名称不对：说出哨兵实际监控的名字；填的不是哨兵：说明该填什么；密码不对：认证失败
    let e = open_session(&sentinel_spec(sentinels[0], "nope", Some("pw-s")), None).await.err().unwrap();
    assert!(matches!(e, AppError::Invalid(ref t) if t.contains("不认识主节点名称") && t.contains("mymaster")), "{e}");
    let e = open_session(&sentinel_spec(m, "mymaster", Some("pw-s")), None).await.err().unwrap();
    assert!(matches!(e, AppError::Invalid(ref t) if t.contains("不是哨兵")), "{e}");
    let e = open_session(&sentinel_spec(sentinels[0], "mymaster", Some("wrong")), None).await.err().unwrap();
    assert!(matches!(e, AppError::AuthFailed(_)), "{e}");

    // 杀掉主节点：哨兵把从节点提升为主；我们的会话应当自己切过去，不用重新连接
    let _ = procs.children[0].kill();
    let _ = procs.children[0].wait();
    wait_until("哨兵完成故障切换", 40, || cli(sentinels[1], &["sentinel", "get-master-addr-by-name", "mymaster"]).ends_with(&r.to_string()));
    // 第一条命令会撞上断开的连接（如实报错，不重发）；之后的命令落在新主节点上
    let mut ok = false;
    for _ in 0..40 {
        if mgr.string_set(id.clone(), "k2".into(), "after".into(), None).await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(ok, "故障切换后会话应自动连到新主节点");
    assert_eq!(cli(r, &["-a", "pw-s", "--no-auth-warning", "get", "k2"]), "after");
    assert_eq!(mgr.key_value(id.clone(), "k".into(), None).await.unwrap()["value"], "before", "切换前写的数据还在");
    // 最初填的那个哨兵挂了也能连：会话里记着其他哨兵（这里换一个哨兵地址重新连接来验证主节点地址）
    let (_s2, info2) = open_session(&sentinel_spec(sentinels[2], "mymaster", Some("pw-s")), None).await.unwrap();
    assert_eq!(info2.nodes, vec![format!("127.0.0.1:{r}")]);
}

#[tokio::test]
#[ignore]
async fn sentinel_planned_failover_recovers_without_reconnecting() {
    // 哨兵主动切换（运维常做的操作）：旧主节点还活着，但被改成了从节点
    let (_procs, m, r, sentinels) = sentinel_setup(None);
    let (session, _) = open_session(&sentinel_spec(sentinels[0], "mymaster", None), None).await.unwrap();
    let (mgr, id) = manager_with(session).await;
    mgr.string_set(id.clone(), "a".into(), "1".into(), None).await.unwrap();
    wait_until("从节点同步", 10, || cli(r, &["get", "a"]) == "1");
    // 保活的 PING 顺带报出现在读写的是谁（界面上「主节点 …」那一格靠它跟着换）
    assert_eq!(mgr.ping(id.clone()).await.unwrap(), Some(vec![format!("127.0.0.1:{m}")]));
    assert_eq!(cli(sentinels[0], &["sentinel", "failover", "mymaster"]), "OK");
    wait_until("主从互换", 40, || cli(sentinels[0], &["sentinel", "get-master-addr-by-name", "mymaster"]).ends_with(&r.to_string()) && cli(m, &["role"]).starts_with("slave"));
    // 哨兵切换时会断开旧主节点上的客户端连接：第一条命令如实报错（它可能已经执行，不能重发），
    // 之后的命令应落在新主节点上；绝不能「写成功了但写在只读的旧主节点上」
    let mut failures = 0;
    let mut ok = false;
    for _ in 0..40 {
        match mgr.string_set(id.clone(), "b".into(), "2".into(), None).await {
            Ok(()) => {
                ok = true;
                break;
            }
            Err(_) => failures += 1,
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(ok, "切换后会话应自动连到新主节点");
    assert!(failures <= 3, "不应该要失败很多次才恢复（失败了 {failures} 次）");
    assert_eq!(cli(r, &["get", "b"]), "2");
    assert_eq!(mgr.ping(id.clone()).await.unwrap(), Some(vec![format!("127.0.0.1:{r}")]), "切换之后报出来的应该是新的主节点");
    assert_eq!(mgr.key_value(id.clone(), "a".into(), None).await.unwrap()["value"], "1");
}

/// 集群节点还要占用「端口 + 10000」做节点间通信，所以端口不能太高：在 20000–45000 里找一个两头都空着的
fn cluster_port(taken: &[u16]) -> u16 {
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos() as u64 + u64::from(std::process::id());
    for i in 0..2000u64 {
        let p = 20000 + ((seed.wrapping_mul(6364136223846793005).wrapping_add(i * 7919)) % 25000) as u16;
        if taken.contains(&p) {
            continue;
        }
        if std::net::TcpListener::bind(("127.0.0.1", p)).is_ok() && std::net::TcpListener::bind(("127.0.0.1", p + 10000)).is_ok() {
            return p;
        }
    }
    panic!("找不到可用的集群端口");
}

/// 3 主 3 从的集群。返回 (进程, 六个端口)
fn cluster_setup(password: Option<&str>) -> (Procs, Vec<u16>) {
    let dir = tempfile::tempdir().unwrap();
    let mut ports: Vec<u16> = Vec::new();
    for _ in 0..6 {
        let p = cluster_port(&ports);
        ports.push(p);
    }
    let mut children = Vec::new();
    for p in &ports {
        // validity-factor 0：从节点不管和主节点断开多久都肯接班。默认值下，刚建好的测试集群里从节点会以
        // 「断开时间超过允许值」为由拒绝接班，集群就一直停在 fail
        let mut extra = vec!["--cluster-enabled", "yes", "--cluster-node-timeout", "2000", "--cluster-config-file", "nodes.conf", "--cluster-replica-validity-factor", "0"];
        if let Some(pw) = password {
            extra.extend(["--requirepass", pw, "--masterauth", pw]);
        }
        // 新版 Redis（8.x）不开 TLS 的集群要显式声明「节点间通信端口只对可信主机开放」才肯启动；
        // 测试实例只听 127.0.0.1。老版本不认识这个选项，带着它起不来时去掉再试
        let mut with_flag = extra.clone();
        with_flag.extend(["--cluster-bus-port-protected-mode", "no"]);
        let child = try_spawn_redis(dir.path(), *p, &with_flag).unwrap_or_else(|| spawn_redis(dir.path(), *p, &extra));
        children.push(child);
    }
    let procs = Procs { children, _dir: dir };
    let addrs: Vec<String> = ports.iter().map(|p| format!("127.0.0.1:{p}")).collect();
    let mut create = Command::new("redis-cli");
    create.args(["--cluster", "create"]).args(&addrs).args(["--cluster-replicas", "1", "--cluster-yes"]);
    if let Some(pw) = password {
        create.args(["-a", pw, "--no-auth-warning"]);
    }
    let out = create.output().expect("需要 redis-cli");
    assert!(out.status.success(), "建集群失败：{}", String::from_utf8_lossy(&out.stdout));
    let auth: Vec<&str> = password.map(|p| vec!["-a", p, "--no-auth-warning"]).unwrap_or_default();
    wait_until("集群就绪", 40, || {
        ports.iter().all(|p| {
            let mut a = auth.clone();
            a.extend(["cluster", "info"]);
            let info = cli(*p, &a);
            let mut r = auth.clone();
            r.extend(["info", "replication"]);
            let repl = cli(*p, &r);
            // 从节点要已经和主节点同步上，之后的故障切换才做得起来
            let synced = repl.contains("role:master") || repl.contains("master_link_status:up");
            info.contains("cluster_state:ok") && info.contains("cluster_slots_assigned:16384") && info.contains("cluster_known_nodes:6") && synced
        })
    });
    (procs, ports)
}

fn cluster_spec(port: u16, password: Option<&str>) -> RedisSpec {
    RedisSpec { mode: Mode::Cluster, ..spec(port, password) }
}

#[tokio::test]
#[ignore]
async fn cluster_routes_scans_and_survives_failover() {
    let (mut procs, ports) = cluster_setup(Some("pw-c"));
    let a = ["-a", "pw-c", "--no-auth-warning"];
    // 随便填一个节点（这里故意填一个从节点）：能读到分布，连上三个主节点
    let (session, info) = open_session(&cluster_spec(ports[5], Some("pw-c")), None).await.unwrap();
    assert_eq!((info.mode.as_str(), info.nodes.len(), info.db), ("cluster", 3, 0), "{info:?}");
    let (mgr, id) = manager_with(session).await;

    // 300 个键分散在三个主节点上：每个都写得进、读得回
    for i in 0..300 {
        mgr.string_set(id.clone(), format!("k:{i}"), format!("v{i}"), None).await.unwrap();
    }
    for i in [0, 7, 150, 299] {
        assert_eq!(mgr.key_value(id.clone(), format!("k:{i}"), None).await.unwrap()["value"], format!("v{i}"));
    }
    let per_node: Vec<u64> = info.nodes.iter().map(|n| cli(n.rsplit(':').next().unwrap().parse().unwrap(), &[a[0], a[1], a[2], "dbsize"]).parse().unwrap()).collect();
    assert!(per_node.iter().all(|n| *n > 0) && per_node.iter().sum::<u64>() == 300, "键应分散在各节点：{per_node:?}");
    // DBSIZE 是各主节点之和
    assert_eq!(mgr.dbsize(id.clone()).await.unwrap(), 300);
    // 各库的键数同样是各主节点加起来的（集群只有 db0）
    let counts = mgr.keyspace(id.clone()).await.unwrap();
    assert_eq!(counts.iter().map(|c| (c.db, c.keys)).collect::<Vec<_>>(), [(0, 300)]);

    // 各种类型都能用（路由对了才行）；键信息里的 MEMORY USAGE / OBJECT ENCODING 的键不在第一个参数
    mgr.hash_set(id.clone(), "h".into(), "f".into(), "1".into()).await.unwrap();
    mgr.list_push(id.clone(), "l".into(), "x".into(), false).await.unwrap();
    mgr.zset_add(id.clone(), "z".into(), "m".into(), 1.5).await.unwrap();
    let ki = mgr.key_info(id.clone(), "h".into()).await.unwrap();
    assert_eq!((ki.kind.as_str(), ki.len), ("hash", Some(1)));
    assert!(ki.encoding.is_some() && ki.memory.is_some(), "{ki:?}");
    mgr.key_rename(id.clone(), "{t}a".into(), "{t}b".into()).await.unwrap_err(); // 源键不存在：报错但不崩
    mgr.string_set(id.clone(), "{t}a".into(), "1".into(), None).await.unwrap();
    mgr.key_rename(id.clone(), "{t}a".into(), "{t}b".into()).await.unwrap();
    assert_eq!(mgr.key_value(id.clone(), "{t}b".into(), None).await.unwrap()["value"], "1");
    // 新旧名字不在同一个槽位：集群不让改，说明原因和办法
    let err = mgr.key_rename(id.clone(), "{t}b".into(), "{u}b".into()).await.unwrap_err();
    assert!(err.to_string().contains("同一个槽位"), "{err}");
    assert_eq!(mgr.key_value(id.clone(), "{t}b".into(), None).await.unwrap()["value"], "1");

    // 扫描：翻完所有页，不重不漏，覆盖全部节点
    let mut seen = std::collections::HashSet::new();
    let mut cur = 0u64;
    let mut pages = 0;
    loop {
        let page = mgr.scan(id.clone(), cur, "k:*".into(), 50).await.unwrap();
        for k in page.keys {
            assert!(seen.insert(k.clone()), "扫描出了重复的键 {k}");
        }
        cur = page.cursor;
        pages += 1;
        assert!(cur < (1u64 << 53), "游标要能被前端的数字类型精确表示");
        if cur == 0 {
            break;
        }
        assert!(pages < 200, "扫描没有结束");
    }
    assert_eq!(seen.len(), 300);

    // 按模式批量删除：预览跨节点，删除逐键路由
    let preview = mgr.keys_preview(id.clone(), "k:1*".into(), 1000).await.unwrap();
    let keys: Vec<String> = preview["keys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().to_string()).collect();
    assert_eq!(keys.len(), 111, "k:1 k:10..19 k:100..199");
    assert_eq!(mgr.keys_delete(id.clone(), keys, None).await.unwrap(), 111);
    assert_eq!(mgr.dbsize(id.clone()).await.unwrap(), 300 - 111 + 4);

    // 命令行：带键的命令自动路由；KEYS 合并各节点；SELECT 非 0 库说明原因
    assert_eq!(mgr.exec(id.clone(), "GET k:0".into(), false).await.unwrap(), json!("v0"));
    assert_eq!(mgr.exec(id.clone(), "KEYS k:2?".into(), false).await.unwrap().as_array().unwrap().len(), 10);
    let e = mgr.select(id.clone(), 1).await.unwrap_err();
    assert!(e.to_string().contains("只有 db0"), "{e}");
    mgr.select(id.clone(), 0).await.unwrap();
    // 多键命令跨槽位：把 Redis 的原话报出来
    let e = mgr.exec(id.clone(), "MGET k:0 k:2".into(), false).await.unwrap_err();
    assert!(e.to_string().to_uppercase().contains("CROSSSLOT"), "{e}");

    // 槽位迁到别的节点（MOVED）：会话自己跟过去，读写照常
    let slot = super::backend::key_slot(b"moved-key");
    mgr.string_set(id.clone(), "moved-key".into(), "here".into(), None).await.unwrap();
    let nodes_txt = cli(ports[0], &[a[0], a[1], a[2], "cluster", "nodes"]);
    let masters: Vec<(String, u16)> = nodes_txt.lines().filter(|l| l.contains("master")).map(|l| { let f: Vec<&str> = l.split(' ').collect(); (f[0].to_string(), f[1].split('@').next().unwrap().rsplit(':').next().unwrap().parse().unwrap()) }).collect();
    let owner_port: u16 = cli(ports[0], &[a[0], a[1], a[2], "cluster", "shards"]).len() as u16; // 只为确认命令可用
    let _ = owner_port;
    let src = masters.iter().find(|(_, p)| cli(*p, &[a[0], a[1], a[2], "exists", "moved-key"]) == "1").expect("找不到持有该键的主节点").clone();
    let dst = masters.iter().find(|(nid, _)| *nid != src.0).unwrap().clone();
    let out = Command::new("redis-cli")
        .args(["--cluster", "reshard", &format!("127.0.0.1:{}", src.1), "--cluster-from", &src.0, "--cluster-to", &dst.0, "--cluster-slots", "1", "--cluster-yes", "-a", "pw-c", "--no-auth-warning"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
    // reshard 挪的是源节点编号最小的一个槽位，不一定是我们的键所在的槽位：再精确地把那个槽位也挪过去
    let s = slot.to_string();
    if cli(src.1, &[a[0], a[1], a[2], "exists", "moved-key"]) == "1" {
        cli(dst.1, &[a[0], a[1], a[2], "cluster", "setslot", &s, "importing", &src.0]);
        cli(src.1, &[a[0], a[1], a[2], "cluster", "setslot", &s, "migrating", &dst.0]);
        // 迁移进行中（ASK）：键还在源节点，读得到；新键会被指到目标节点
        assert_eq!(mgr.key_value(id.clone(), "moved-key".into(), None).await.unwrap()["value"], "here");
        let out = Command::new("redis-cli").args(["-p", &src.1.to_string(), "-a", "pw-c", "--no-auth-warning", "migrate", "127.0.0.1", &dst.1.to_string(), "", "0", "5000", "AUTH", "pw-c", "KEYS", "moved-key"]).output().unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("OK"), "{}", String::from_utf8_lossy(&out.stdout));
        // 键已经搬走但槽位还没正式交接：源节点回 ASK，会话带 ASKING 去目标节点读
        assert_eq!(mgr.key_value(id.clone(), "moved-key".into(), None).await.unwrap()["value"], "here", "迁移中应跟随 ASK");
        for (_, p) in &masters {
            cli(*p, &[a[0], a[1], a[2], "cluster", "setslot", &s, "node", &dst.0]);
        }
    }
    // 正式交接后（MOVED）：照常读写
    assert_eq!(mgr.key_value(id.clone(), "moved-key".into(), None).await.unwrap()["value"], "here", "交接后应跟随 MOVED");
    mgr.string_set(id.clone(), "moved-key".into(), "there".into(), None).await.unwrap();
    assert_eq!(cli(dst.1, &[a[0], a[1], a[2], "get", "moved-key"]), "there");

    // 杀掉一个主节点：它的从节点被提升；会话不用重连，之后全部键仍可读写
    let victim = masters[0].1;
    let vi = ports.iter().position(|p| *p == victim).unwrap();
    let _ = procs.children[vi].kill();
    let _ = procs.children[vi].wait();
    let alive = *ports.iter().find(|p| **p != victim).unwrap();
    wait_until("集群完成故障切换", 60, || {
        let info = cli(alive, &[a[0], a[1], a[2], "cluster", "info"]);
        let nodes = cli(alive, &[a[0], a[1], a[2], "cluster", "nodes"]);
        // 被杀的节点已被判定下线、它的从节点已接班（又是 3 个可用的主节点）、集群状态恢复
        let victim_failed = nodes.lines().any(|l| l.contains(&format!(":{victim}@")) && l.contains("fail"));
        victim_failed && info.contains("cluster_state:ok") && nodes.lines().filter(|l| l.contains("master") && !l.contains("fail")).count() == 3
    });
    // 头几条命令会撞上断开的连接（如实报错，不重发）；随后应自己恢复，不需要重新连接
    let started = std::time::Instant::now();
    let mut last_err = String::new();
    let mut recovered = false;
    while started.elapsed() < Duration::from_secs(40) {
        let mut all_ok = true;
        for i in [0, 2, 3, 4, 5, 6, 7, 8, 9, 20, 21, 22, 23, 250, 299] {
            if let Err(e) = mgr.string_set(id.clone(), format!("k:{i}"), "post".into(), None).await {
                last_err = e.to_string();
                all_ok = false;
                break;
            }
        }
        if all_ok {
            recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert!(recovered, "主节点挂掉、从节点提升后，会话应自动恢复；最后一次的错误：{last_err}");
    assert!(started.elapsed() < Duration::from_secs(20), "恢复用了 {:?}，太慢", started.elapsed());
    assert_eq!(mgr.key_value(id.clone(), "k:299".into(), None).await.unwrap()["value"], "post");
    assert!(mgr.dbsize(id.clone()).await.unwrap() > 0);
}

#[tokio::test]
#[ignore]
async fn cluster_mode_mismatch_and_auth_are_explained() {
    // 单机服务器按集群模式连：说明该改成单机
    let srv = redis_server(None);
    let e = open_session(&cluster_spec(srv.port, None), None).await.err().unwrap();
    assert!(matches!(e, AppError::Invalid(ref t) if t.contains("没有开启集群模式") && t.contains("单机")), "{e}");
    // 集群密码不对
    let (_procs, ports) = cluster_setup(Some("pw-c"));
    let e = open_session(&cluster_spec(ports[0], Some("bad")), None).await.err().unwrap();
    assert!(matches!(e, AppError::AuthFailed(_)), "{e}");
    // 集群节点按单机模式连：能连，但键不在这个节点时把 MOVED 原话报出来（不会静默出错）
    let (session, info) = open_session(&spec(ports[0], Some("pw-c")), None).await.unwrap();
    assert_eq!(info.mode, "standalone");
    let (mgr, id) = manager_with(session).await;
    let mut moved = 0;
    for i in 0..20 {
        if let Err(e) = mgr.string_set(id.clone(), format!("x{i}"), "1".into(), None).await {
            assert!(e.to_string().to_uppercase().contains("MOVED"), "{e}");
            moved += 1;
        }
    }
    assert!(moved > 0, "20 个键里应该有不属于这个节点的");
}

#[tokio::test]
#[ignore]
async fn cluster_and_sentinel_via_ssh_tunnel() {
    // 节点只听 127.0.0.1；经 sshd 转发时，每个节点各占一个本地端口
    let s = sshd("", "ed25519");
    let e = env();
    let hops = vec![hop("jump", s.port, key_auth("ed25519_plain", None))];

    let (_cp, ports) = cluster_setup(None);
    let mgr = RedisManager::new();
    let asker = Arc::new(ScriptedAsker::new(vec![accept(true)]));
    let (session, info) = open_session(&cluster_spec(ports[0], None), Some(forwarder(&mgr, hops.clone(), &e, asker.clone()))).await.unwrap();
    assert!(info.via_tunnel && info.nodes.len() == 3, "{info:?}");
    mgr.put("c", Arc::new(session)).unwrap();
    for i in 0..60 {
        mgr.string_set("c".into(), format!("t:{i}"), "v".into(), None).await.unwrap();
    }
    assert_eq!(mgr.dbsize("c".into()).await.unwrap(), 60);
    // 一条 SSH 连接上开了多个转发
    assert_eq!(mgr.tunnels.active().await.len(), 1);
    mgr.close("c".into()).await.unwrap();

    let (_sp, m, _r, sentinels) = sentinel_setup(None);
    let (session, info) = open_session(&sentinel_spec(sentinels[0], "mymaster", None), Some(forwarder(&mgr, hops, &e, asker))).await.unwrap();
    assert_eq!((info.via_tunnel, info.nodes.clone()), (true, vec![format!("127.0.0.1:{m}")]));
    mgr.put("s", Arc::new(session)).unwrap();
    mgr.string_set("s".into(), "via".into(), "tunnel".into(), None).await.unwrap();
    assert_eq!(cli(m, &["get", "via"]), "tunnel");
}

#[tokio::test]
#[ignore]
async fn select_survives_reconnect() {
    // 切到 db5 后把连接从服务端踢掉：自动重连后必须还在 db5（否则之后的读写会悄悄落在 db0）
    let srv = redis_server(None);
    let (session, _) = open_session(&spec(srv.port, None), None).await.unwrap();
    let (mgr, id) = manager_with(session).await;
    mgr.select(id.clone(), 5).await.unwrap();
    mgr.string_set(id.clone(), "a".into(), "1".into(), None).await.unwrap();
    assert_eq!(cli(srv.port, &["-n", "5", "get", "a"]), "1");
    assert!(cli(srv.port, &["client", "kill", "type", "normal"]).parse::<i64>().unwrap_or(0) >= 1);
    let mut ok = false;
    for _ in 0..40 {
        if mgr.string_set(id.clone(), "b".into(), "2".into(), None).await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(ok, "应自动重连");
    assert_eq!(cli(srv.port, &["-n", "5", "get", "b"]), "2", "重连后应仍在 db5");
    assert_eq!(cli(srv.port, &["-n", "0", "exists", "b"]), "0", "不应写进 db0");
    // 命令行里敲 SELECT 也一样
    assert_eq!(mgr.exec(id.clone(), "SELECT 7".into(), false).await.unwrap(), json!("OK"));
    mgr.string_set(id.clone(), "c".into(), "3".into(), None).await.unwrap();
    assert_eq!(cli(srv.port, &["-n", "7", "get", "c"]), "3");
}

// ---------------- 监控：INFO / 慢日志 ----------------

fn info_value(n: &super::monitor::NodeInfo, section: &str, key: &str) -> Option<String> {
    n.sections.iter().find(|s| s.name.eq_ignore_ascii_case(section))?.items.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
}

#[tokio::test]
#[ignore]
async fn info_and_slowlog_on_a_single_server() {
    let srv = redis_server(None);
    let (session, _) = open_session(&spec(srv.port, None), None).await.unwrap();
    let (mgr, id) = manager_with(session).await;
    for i in 0..5 {
        mgr.string_set(id.clone(), format!("k{i}"), "v".into(), None).await.unwrap();
    }

    // INFO：一个节点，常用的几节都在，数值和服务器一致
    let info = mgr.info(id.clone()).await.unwrap();
    assert_eq!(info.len(), 1);
    let n = &info[0];
    assert_eq!((n.node.clone(), n.error.clone()), (format!("127.0.0.1:{}", srv.port), None));
    for section in ["Server", "Clients", "Memory", "Stats", "Replication", "Keyspace"] {
        assert!(n.sections.iter().any(|s| s.name == section), "缺少 {section} 小节：{:?}", n.sections.iter().map(|s| &s.name).collect::<Vec<_>>());
    }
    assert!(info_value(n, "Server", "redis_version").is_some_and(|v| !v.is_empty()));
    assert_eq!(info_value(n, "Replication", "role").as_deref(), Some("master"));
    assert!(info_value(n, "Keyspace", "db0").is_some_and(|v| v.starts_with("keys=5,")), "{:?}", info_value(n, "Keyspace", "db0"));
    assert!(info_value(n, "Memory", "used_memory").and_then(|v| v.parse::<u64>().ok()).is_some_and(|b| b > 0));

    // 慢日志：把阈值调到 0（每条命令都记），执行一条带空格参数的命令
    assert_eq!(cli(srv.port, &["config", "set", "slowlog-log-slower-than", "0"]), "OK");
    mgr.string_set(id.clone(), "slow:key".into(), "value with space".into(), None).await.unwrap();
    let log = mgr.slowlog(id.clone(), 50).await.unwrap();
    assert_eq!((log.threshold_micros, log.errors.len()), (Some(0), 0));
    let hit = log.entries.iter().find(|e| e.command.contains("slow:key")).expect("慢日志里应有刚执行的 SET");
    assert_eq!(hit.command, "SET slow:key \"value with space\"", "带空格的参数要加引号");
    assert_eq!(hit.node, format!("127.0.0.1:{}", srv.port));
    assert!(hit.micros >= 0 && hit.client.as_deref().is_some_and(|c| c.starts_with("127.0.0.1:")), "{hit:?}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    assert!((now - hit.time).abs() < 60, "时间应是 Unix 秒：{} vs {now}", hit.time);
    // 新的在前
    assert!(log.entries.windows(2).all(|w| (w[0].time, w[0].id) >= (w[1].time, w[1].id)));
    assert!(log.total.is_some_and(|t| t >= log.entries.len() as i64));
    // 条数上限生效
    assert!(mgr.slowlog(id.clone(), 2).await.unwrap().entries.len() <= 2);

    // 关掉记录后清空：之后是空的
    assert_eq!(cli(srv.port, &["config", "set", "slowlog-log-slower-than", "-1"]), "OK");
    mgr.slowlog_reset(id.clone(), false).await.unwrap();
    let log = mgr.slowlog(id.clone(), 50).await.unwrap();
    assert_eq!((log.entries.len(), log.total, log.threshold_micros), (0, Some(0), Some(-1)));

    // 生产连接：清空要确认
    let (ps, _) = super::open_session_with(&spec(srv.port, None), None, true).await.unwrap();
    let (prod, pid) = manager_with(ps).await;
    let e = prod.slowlog_reset(pid.clone(), false).await.unwrap_err();
    assert!(matches!(e, AppError::NeedsConfirm(_)), "{e}");
    prod.slowlog_reset(pid.clone(), true).await.unwrap();
    // 看 INFO 和慢日志不需要确认
    assert_eq!(prod.info(pid.clone()).await.unwrap().len(), 1);
    prod.slowlog(pid, 10).await.unwrap();
}

#[tokio::test]
#[ignore]
async fn info_and_slowlog_cover_every_cluster_master() {
    let (mut procs, ports) = cluster_setup(None);
    let (session, start) = open_session(&cluster_spec(ports[0], None), None).await.unwrap();
    let (mgr, id) = manager_with(session).await;
    for p in &ports {
        cli(*p, &["config", "set", "slowlog-log-slower-than", "0"]);
    }
    for i in 0..60 {
        mgr.string_set(id.clone(), format!("c:{i}"), "v".into(), None).await.unwrap();
    }
    // 每个主节点一份 INFO
    let info = mgr.info(id.clone()).await.unwrap();
    assert_eq!(info.len(), 3);
    let mut nodes: Vec<String> = info.iter().map(|n| n.node.clone()).collect();
    nodes.sort();
    let mut expected = start.nodes.clone();
    expected.sort();
    assert_eq!(nodes, expected);
    assert!(info.iter().all(|n| n.error.is_none() && info_value(n, "Replication", "role").as_deref() == Some("master") && info_value(n, "Cluster", "cluster_enabled").as_deref() == Some("1")));
    let keys: u64 = info.iter().filter_map(|n| info_value(n, "Keyspace", "db0")).filter_map(|v| v.strip_prefix("keys=").and_then(|r| r.split(',').next()).and_then(|k| k.parse::<u64>().ok())).sum();
    assert_eq!(keys, 60, "三个节点的键数加起来应是全部");
    // 慢日志合并了三个节点的记录，每条带着它来自哪个节点
    let log = mgr.slowlog(id.clone(), 200).await.unwrap();
    let from: std::collections::HashSet<&str> = log.entries.iter().filter(|e| e.command.starts_with("SET c:")).map(|e| e.node.as_str()).collect();
    assert_eq!(from.len(), 3, "三个主节点都应有记录");
    assert_eq!(log.entries.iter().filter(|e| e.command.starts_with("SET c:")).count(), 60);
    assert!(log.errors.is_empty() && log.threshold_micros == Some(0));
    mgr.slowlog_reset(id.clone(), false).await.unwrap();

    // 杀掉一个主节点后立刻查看：不能整体失败。坏的那个节点单独报错，其余照常
    let victim: u16 = start.nodes[0].rsplit(':').next().unwrap().parse().unwrap();
    let vi = ports.iter().position(|p| *p == victim).unwrap();
    let _ = procs.children[vi].kill();
    let _ = procs.children[vi].wait();
    let info = mgr.info(id.clone()).await.unwrap();
    let ok = info.iter().filter(|n| n.error.is_none()).count();
    assert!(ok >= 2 && info.len() >= 2, "应至少有两个节点正常返回：{:?}", info.iter().map(|n| (&n.node, &n.error)).collect::<Vec<_>>());
    if let Some(bad) = info.iter().find(|n| n.error.is_some()) {
        assert_eq!(bad.node, start.nodes[0]);
        assert!(bad.sections.is_empty());
    }
}

// ---------------- TLS：自定义 CA / 客户端证书 / 校验级别 ----------------

/// 用 openssl 现做一套证书（仓库里不放任何证书和私钥）：
/// `ca.crt`、服务器证书（只写了 DNS:localhost，没有 IP）、客户端证书，以及一个不相干的 `other-ca.crt`
struct Pki {
    dir: tempfile::TempDir,
}

impl Pki {
    fn path(&self, name: &str) -> String {
        self.dir.path().join(name).to_string_lossy().into_owned()
    }
}

fn openssl(dir: &std::path::Path, args: &[&str]) {
    let out = Command::new("openssl").current_dir(dir).args(args).output().expect("需要 openssl");
    assert!(out.status.success(), "openssl {args:?} 失败：{}", String::from_utf8_lossy(&out.stderr));
}

fn pki() -> Pki {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    let ca_cnf = |cn: &str| format!("[req]\ndistinguished_name=dn\nx509_extensions=v3\nprompt=no\n[dn]\nCN={cn}\n[v3]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n");
    let leaf_cnf = |cn: &str| format!("[req]\ndistinguished_name=dn\nprompt=no\n[dn]\nCN={cn}\n");
    std::fs::write(d.join("ca.cnf"), ca_cnf("qimen-test-ca")).unwrap();
    std::fs::write(d.join("other.cnf"), ca_cnf("some-other-ca")).unwrap();
    std::fs::write(d.join("server.cnf"), leaf_cnf("localhost")).unwrap();
    std::fs::write(d.join("client.cnf"), leaf_cnf("qimen-client")).unwrap();
    std::fs::write(d.join("server.ext"), "subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\n").unwrap();
    std::fs::write(d.join("client.ext"), "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\n").unwrap();
    for (cnf, key, crt) in [("ca.cnf", "ca.key", "ca.crt"), ("other.cnf", "other-ca.key", "other-ca.crt")] {
        openssl(d, &["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", key, "-out", crt, "-days", "2", "-config", cnf]);
    }
    for name in ["server", "client"] {
        openssl(d, &["req", "-newkey", "rsa:2048", "-nodes", "-keyout", &format!("{name}.key"), "-out", &format!("{name}.csr"), "-config", &format!("{name}.cnf")]);
        openssl(d, &["x509", "-req", "-in", &format!("{name}.csr"), "-CA", "ca.crt", "-CAkey", "ca.key", "-CAcreateserial", "-out", &format!("{name}.crt"), "-days", "2", "-extfile", &format!("{name}.ext")]);
    }
    Pki { dir }
}

/// 只开 TLS 端口的 redis-server；`require_client_cert` = 双向认证
fn tls_redis(pki: &Pki, require_client_cert: bool) -> RedisServer {
    let port = free_port();
    let child = Command::new("redis-server")
        .args(["--port", "0", "--tls-port", &port.to_string(), "--bind", "127.0.0.1", "-::1", "--save", "", "--appendonly", "no", "--loglevel", "warning"])
        .args(["--tls-cert-file", &pki.path("server.crt"), "--tls-key-file", &pki.path("server.key"), "--tls-ca-cert-file", &pki.path("ca.crt")])
        .args(["--tls-auth-clients", if require_client_cert { "yes" } else { "no" }])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("需要 redis-server（带 TLS 支持）");
    let server = RedisServer { child, port };
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return server;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("带 TLS 的 redis-server 未能在端口 {port} 启动");
}

fn tls_spec(host: &str, port: u16, verify: TlsVerify, ca: Option<String>, client: Option<(String, String)>) -> RedisSpec {
    let (cert_path, key_path) = match client {
        Some((c, k)) => (Some(c), Some(k)),
        None => (None, None),
    };
    RedisSpec { host: host.into(), tls: true, tls_opts: TlsOptions { verify, ca_path: ca, cert_path, key_path }, ..spec(port, None) }
}

async fn tls_err(s: RedisSpec) -> String {
    open_session(&s, None).await.err().expect("应当连接失败").to_string()
}

#[tokio::test]
#[ignore]
async fn tls_custom_ca_and_verify_levels() {
    let pki = pki();
    let srv = tls_redis(&pki, false);
    let ca = || Some(pki.path("ca.crt"));

    // 自己的 CA + 名字对得上：完整校验通过，读写正常
    let (session, info) = open_session(&tls_spec("localhost", srv.port, TlsVerify::Full, ca(), None), None).await.unwrap();
    assert!(!info.version.is_empty());
    let (mgr, id) = manager_with(session).await;
    mgr.string_set(id.clone(), "t".into(), "over-tls".into(), None).await.unwrap();
    assert_eq!(mgr.key_value(id.clone(), "t".into(), None).await.unwrap()["value"], "over-tls");
    // 切库要重开连接：TLS 设置要跟着带过去
    mgr.select(id.clone(), 2).await.unwrap();
    mgr.string_set(id.clone(), "in2".into(), "x".into(), None).await.unwrap();

    // 不填 CA（只信系统根证书）/ 填了别的 CA：说明证书不受信任，并指出该填 CA
    let e = tls_err(tls_spec("localhost", srv.port, TlsVerify::Full, None, None)).await;
    assert!(e.contains("不是受信任的机构签发") && e.contains("CA 证书文件"), "{e}");
    let e = tls_err(tls_spec("localhost", srv.port, TlsVerify::Full, Some(pki.path("other-ca.crt")), None)).await;
    assert!(e.contains("不是受信任的机构签发"), "{e}");

    // 证书里只有 localhost，按 IP 连：完整校验说主机名对不上；「不校验主机名」能连
    let e = tls_err(tls_spec("127.0.0.1", srv.port, TlsVerify::Full, ca(), None)).await;
    assert!(e.contains("主机名和连接地址对不上") && e.contains("不校验主机名"), "{e}");
    open_session(&tls_spec("127.0.0.1", srv.port, TlsVerify::ChainOnly, ca(), None), None).await.unwrap();
    // 「不校验主机名」仍然校验证书链：换成别的 CA 就不行
    let e = tls_err(tls_spec("127.0.0.1", srv.port, TlsVerify::ChainOnly, Some(pki.path("other-ca.crt")), None)).await;
    assert!(e.contains("不是受信任的机构签发"), "{e}");
    let e = tls_err(tls_spec("127.0.0.1", srv.port, TlsVerify::ChainOnly, None, None)).await;
    assert!(e.contains("不是受信任的机构签发"), "{e}");
    // 「不校验」：什么都不填也能连
    open_session(&tls_spec("127.0.0.1", srv.port, TlsVerify::None, None, None), None).await.unwrap();

    // 证书文件的问题说清楚
    let e = tls_err(tls_spec("localhost", srv.port, TlsVerify::Full, Some(pki.path("nope.crt")), None)).await;
    assert!(e.contains("CA 证书文件读不了"), "{e}");
    let junk = pki.path("junk.crt");
    std::fs::write(&junk, b"\x30\x82 not pem").unwrap();
    let e = tls_err(tls_spec("localhost", srv.port, TlsVerify::Full, Some(junk), None)).await;
    assert!(e.contains("不是 PEM 格式"), "{e}");
    let e = tls_err(tls_spec("localhost", srv.port, TlsVerify::Full, ca(), Some((pki.path("client.crt"), String::new())))).await;
    assert!(e.contains("要一起填"), "{e}");

    // 对着没开 TLS 的端口用 TLS：服务器不回应，只能等到超时；提示里要指出这种可能
    let plain = redis_server(None);
    let e = tls_err(tls_spec("127.0.0.1", plain.port, TlsVerify::None, None, None)).await;
    assert!(e.contains("超时") && e.contains("没有启用 TLS"), "{e}");
    // 反过来：不勾 TLS 去连只开了 TLS 的端口
    let e = open_session(&spec(srv.port, None), None).await.err().expect("应当连接失败").to_string();
    assert!(e.contains("中断") && e.contains("勾选「使用 TLS 连接」"), "{e}");

    // 测试连接走的是同一条路
    let msg = crate::conntest::probe_redis(&tls_spec("localhost", srv.port, TlsVerify::Full, ca(), None), None).await.unwrap();
    assert!(msg.starts_with("连接成功：Redis "), "{msg}");
}

#[tokio::test]
#[ignore]
async fn tls_client_certificate() {
    let pki = pki();
    let srv = tls_redis(&pki, true);
    let ca = || Some(pki.path("ca.crt"));
    // 服务器要求客户端证书：不带就连不上，并提示可能要客户端证书
    let e = tls_err(tls_spec("localhost", srv.port, TlsVerify::Full, ca(), None)).await;
    assert!(e.contains("客户端证书"), "{e}");
    // 带上证书和私钥：能连
    let client = || Some((pki.path("client.crt"), pki.path("client.key")));
    let (session, _) = open_session(&tls_spec("localhost", srv.port, TlsVerify::Full, ca(), client()), None).await.unwrap();
    let (mgr, id) = manager_with(session).await;
    mgr.string_set(id.clone(), "m".into(), "mtls".into(), None).await.unwrap();
    assert_eq!(mgr.key_value(id, "m".into(), None).await.unwrap()["value"], "mtls");
    // 带口令的私钥：明确说不支持，并给出去掉口令的办法
    openssl(pki.dir.path(), &["pkey", "-in", "client.key", "-out", "client-enc.key", "-aes256", "-passout", "pass:secret"]);
    let e = tls_err(tls_spec("localhost", srv.port, TlsVerify::Full, ca(), Some((pki.path("client.crt"), pki.path("client-enc.key"))))).await;
    assert!(e.contains("带口令") && e.contains("openssl pkey"), "{e}");
}

#[tokio::test]
#[ignore]
async fn tls_through_ssh_tunnel_checks_chain_but_not_hostname() {
    let pki = pki();
    let srv = tls_redis(&pki, false);
    let s = sshd("", "ed25519");
    let e = env();
    let hops = vec![hop("jump", s.port, key_auth("ed25519_plain", None))];
    let mgr = RedisManager::new();
    let fw = |asker: Arc<ScriptedAsker>| forwarder(&mgr, hops.clone(), &e, asker);
    // 经隧道时实际连的是 127.0.0.1 的转发端口，证书里的 localhost 对不上：完整校验也只校验证书链
    let asker = Arc::new(ScriptedAsker::new(vec![accept(true)]));
    let (session, info) = open_session(&tls_spec("localhost", srv.port, TlsVerify::Full, Some(pki.path("ca.crt")), None), Some(fw(asker.clone()))).await.unwrap();
    assert!(info.via_tunnel);
    mgr.put("t", Arc::new(session)).unwrap();
    mgr.string_set("t".into(), "k".into(), "v".into(), None).await.unwrap();
    // 证书链仍然要对：换成别的 CA 连不上
    let err = open_session(&tls_spec("localhost", srv.port, TlsVerify::Full, Some(pki.path("other-ca.crt")), None), Some(fw(asker))).await.err().unwrap().to_string();
    assert!(err.contains("不是受信任的机构签发"), "{err}");
}

// ---------------- 发布 / 订阅 ----------------

use super::pubsub::{PubSubBatch, PubSubSink};

/// 和 `wait_until` 一样，但等待时不阻塞线程：被等的事情要靠本进程里的异步任务去完成时必须用它
/// （测试的运行时是单线程的，阻塞着等，那些任务根本没机会运行）
async fn wait_async(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    for _ in 0..secs * 20 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("等待超时：{what}");
}

/// 收集订阅送来的批次
#[derive(Clone, Default)]
struct Inbox(Arc<std::sync::Mutex<Vec<PubSubBatch>>>);

impl Inbox {
    fn sink(&self) -> PubSubSink {
        let store = self.0.clone();
        Arc::new(move |b| store.lock().unwrap().push(b))
    }
    fn messages(&self) -> Vec<(String, Option<String>, serde_json::Value)> {
        self.0.lock().unwrap().iter().flat_map(|b| b.messages.iter().map(|m| (m.channel.clone(), m.pattern.clone(), m.payload.clone()))).collect()
    }
    fn dropped(&self) -> u64 {
        self.0.lock().unwrap().iter().map(|b| b.dropped).sum()
    }
    fn closed(&self) -> Option<String> {
        self.0.lock().unwrap().iter().find_map(|b| b.closed.clone())
    }
    async fn wait(&self, what: &str, mut ok: impl FnMut(&Inbox) -> bool) {
        for _ in 0..100 {
            if ok(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("等待超时：{what}；已收到 {:?}", self.messages().iter().take(5).collect::<Vec<_>>());
    }
}

#[tokio::test]
#[ignore]
async fn pubsub_receives_until_unsubscribed() {
    let srv = redis_server(Some("pw-p"));
    let (session, _) = open_session(&spec(srv.port, Some("pw-p")), None).await.unwrap();
    let (mgr, id) = manager_with(session).await;
    let a = ["-a", "pw-p", "--no-auth-warning"];

    // 没填频道：拒绝
    let e = mgr.subscribe(id.clone(), "s0".into(), vec![" ".into()], vec![], Inbox::default().sink()).await.unwrap_err();
    assert!(matches!(e, AppError::Invalid(_)), "{e}");

    // 订阅一个频道和一个模式（订阅连接要自己带上密码）
    let inbox = Inbox::default();
    mgr.subscribe(id.clone(), "s1".into(), vec!["news".into()], vec!["user:*".into()], inbox.sink()).await.unwrap();
    // 主会话照常能用（订阅占的是另一条连接）
    mgr.string_set(id.clone(), "k".into(), "v".into(), None).await.unwrap();
    assert_eq!(mgr.publish(id.clone(), "news".into(), "你好 world".into()).await.unwrap(), 1, "有 1 个订阅者收到");
    assert_eq!(mgr.publish(id.clone(), "user:42".into(), "{\"id\":42}".into()).await.unwrap(), 1);
    assert_eq!(mgr.publish(id.clone(), "other".into(), "x".into()).await.unwrap(), 0, "没人订阅的频道");
    // 别的客户端发的也收得到；二进制内容不乱码
    cli(srv.port, &[a[0], a[1], a[2], "publish", "news", "from-cli"]);
    let mut raw = redis::Client::open(format!("redis://:pw-p@127.0.0.1:{}/", srv.port)).unwrap().get_multiplexed_async_connection().await.unwrap();
    let _: i64 = redis::cmd("PUBLISH").arg("news").arg(&[0xff_u8, 0x00, 0x41][..]).query_async(&mut raw).await.unwrap();
    inbox.wait("四条消息", |i| i.messages().len() == 4).await;
    assert_eq!(
        inbox.messages(),
        vec![
            ("news".to_string(), None, json!("你好 world")),
            ("user:42".to_string(), Some("user:*".to_string()), json!("{\"id\":42}")),
            ("news".to_string(), None, json!("from-cli")),
            ("news".to_string(), None, json!({"$binaryHex": "ff0041"})),
        ]
    );
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    assert!(inbox.0.lock().unwrap().iter().flat_map(|b| b.messages.iter()).all(|m| (now - m.time_ms).abs() < 60_000));

    // 同一个订阅 ID 换成别的频道：旧的停掉，只收新的
    let inbox2 = Inbox::default();
    mgr.subscribe(id.clone(), "s1".into(), vec!["alerts".into()], vec![], inbox2.sink()).await.unwrap();
    wait_async("旧订阅退出", 5, || cli(srv.port, &[a[0], a[1], a[2], "pubsub", "numsub", "news"]).ends_with('0')).await;
    assert_eq!(mgr.publish(id.clone(), "news".into(), "gone".into()).await.unwrap(), 0);
    assert_eq!(mgr.publish(id.clone(), "alerts".into(), "fire".into()).await.unwrap(), 1);
    inbox2.wait("新频道的消息", |i| i.messages().len() == 1).await;
    assert_eq!(inbox.messages().len(), 4, "旧订阅不应再收到东西");

    // 停止订阅：服务器上不再有订阅者，之后也收不到
    assert!(mgr.unsubscribe("s1"));
    assert!(!mgr.unsubscribe("s1"), "已经停了");
    wait_async("订阅连接关闭", 5, || cli(srv.port, &[a[0], a[1], a[2], "pubsub", "numsub", "alerts"]).ends_with('0')).await;
    assert_eq!(mgr.publish(id.clone(), "alerts".into(), "late".into()).await.unwrap(), 0);
    assert_eq!((inbox2.messages().len(), inbox2.closed()), (1, None), "主动停止不算「断开」");

    // 关掉连接：它名下的订阅一起停
    mgr.subscribe(id.clone(), "s2".into(), vec!["x".into()], vec![], Inbox::default().sink()).await.unwrap();
    wait_async("订阅建立", 5, || cli(srv.port, &[a[0], a[1], a[2], "pubsub", "numsub", "x"]).ends_with('1')).await;
    mgr.close(id.clone()).await.unwrap();
    wait_async("随连接关闭而停止", 5, || cli(srv.port, &[a[0], a[1], a[2], "pubsub", "numsub", "x"]).ends_with('0')).await;
    assert!(!mgr.unsubscribe("s2"));
}

#[tokio::test]
#[ignore]
async fn pubsub_counts_what_it_drops_and_reports_disconnects() {
    let srv = redis_server(None);
    let (session, _) = open_session(&spec(srv.port, None), None).await.unwrap();
    let (mgr, id) = manager_with(session).await;
    let inbox = Inbox::default();
    mgr.subscribe(id.clone(), "flood".into(), vec!["f".into()], vec![], inbox.sink()).await.unwrap();

    // 一口气发 5000 条：收到的 + 丢弃的 = 5000，一条都不能凭空消失；每批不超过上限
    let mut raw = redis::Client::open(format!("redis://127.0.0.1:{}/", srv.port)).unwrap().get_multiplexed_async_connection().await.unwrap();
    let mut pipe = redis::pipe();
    for i in 0..5000 {
        pipe.cmd("PUBLISH").arg("f").arg(i).ignore();
    }
    pipe.query_async::<()>(&mut raw).await.unwrap();
    inbox.wait("5000 条都有着落", |i| i.messages().len() as u64 + i.dropped() == 5000).await;
    assert!(inbox.0.lock().unwrap().iter().all(|b| b.messages.len() <= 500), "每批最多 500 条");
    assert!(inbox.dropped() > 0, "这么快应该有丢弃（否则这条测试没测到丢弃计数）");
    // 没丢的那些保持发送顺序
    let got: Vec<i64> = inbox.messages().iter().map(|m| m.2.as_str().unwrap().parse().unwrap()).collect();
    assert!(got.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(got[0], 0);

    // 服务器没了：告诉前端订阅已断开，并从订阅表里拿掉
    drop(srv);
    inbox.wait("断开通知", |i| i.closed().is_some()).await;
    assert!(inbox.closed().unwrap().contains("已断开"));
    assert!(!mgr.unsubscribe("flood"), "断开后订阅表里不应再有它");
}

#[tokio::test]
#[ignore]
async fn pubsub_over_tls_tunnel_and_cluster() {
    // TLS：订阅连接要带着同一套证书设置
    let pki = pki();
    let tls = tls_redis(&pki, true);
    let s = tls_spec("localhost", tls.port, TlsVerify::Full, Some(pki.path("ca.crt")), Some((pki.path("client.crt"), pki.path("client.key"))));
    let (session, _) = open_session(&s, None).await.unwrap();
    let (mgr, id) = manager_with(session).await;
    let inbox = Inbox::default();
    mgr.subscribe(id.clone(), "t".into(), vec!["secure".into()], vec![], inbox.sink()).await.unwrap();
    assert_eq!(mgr.publish(id.clone(), "secure".into(), "over tls".into()).await.unwrap(), 1);
    inbox.wait("TLS 上的消息", |i| i.messages().len() == 1).await;

    // 经 SSH 隧道：订阅连接也走隧道
    let srv = redis_server(None);
    let sshd_ = sshd("", "ed25519");
    let e = env();
    let mgr2 = RedisManager::new();
    let fw = forwarder(&mgr2, vec![hop("jump", sshd_.port, key_auth("ed25519_plain", None))], &e, Arc::new(ScriptedAsker::new(vec![accept(true)])));
    let (session, info) = open_session(&spec(srv.port, None), Some(fw)).await.unwrap();
    assert!(info.via_tunnel);
    mgr2.put("c", Arc::new(session)).unwrap();
    let inbox = Inbox::default();
    mgr2.subscribe("c".into(), "t".into(), vec!["tun".into()], vec![], inbox.sink()).await.unwrap();
    assert_eq!(cli(srv.port, &["publish", "tun", "via ssh"]), "1");
    inbox.wait("隧道里的消息", |i| i.messages().len() == 1).await;
    assert_eq!(inbox.messages()[0].2, json!("via ssh"));

    // 集群：订阅连在一个主节点上，在别的节点发布也收得到（集群会广播）
    let (_procs, ports) = cluster_setup(None);
    let (session, start) = open_session(&cluster_spec(ports[0], None), None).await.unwrap();
    let (mgr3, id3) = manager_with(session).await;
    let inbox = Inbox::default();
    mgr3.subscribe(id3.clone(), "c".into(), vec!["bus".into()], vec![], inbox.sink()).await.unwrap();
    let subscribed_on: u16 = start.nodes[0].rsplit(':').next().unwrap().parse().unwrap();
    let other = *ports.iter().find(|p| **p != subscribed_on).unwrap();
    cli(other, &["publish", "bus", "from another node"]);
    mgr3.publish(id3.clone(), "bus".into(), "from qimen".into()).await.unwrap();
    inbox.wait("集群广播的消息", |i| i.messages().len() == 2).await;
    let mut got: Vec<String> = inbox.messages().iter().map(|m| m.2.as_str().unwrap().to_string()).collect();
    got.sort();
    assert_eq!(got, ["from another node", "from qimen"]);
}
