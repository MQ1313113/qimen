//! 部署引擎集成测试：对着本机起的真实 sshd（当前用户、高位端口）跑脚本、推文件、跑整条命令。
//!
//! 运行：`cargo test --lib deploy::itest -- --ignored --test-threads=1`
//!
//! 这里验证的是引擎本身（传输、调度、探测、取消）。包里的脚本在真实 Linux 节点上的行为
//! （Docker、systemd、keepalived）本机测不了。

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use tokio_util::sync::CancellationToken;

use super::pack::Pack;
use super::pack::tests::write_pack;
use super::runner::{Connector, Event, Health, Node, NodeState, Run};
use super::transport::{self, FileEntry, Script, Stream};
use crate::error::AppError;
use crate::ssh::client::{Link, connect_chain};
use crate::ssh::itest::{Sshd, accept, ctx, env, hop, key_auth, sshd};
use crate::ssh::prompt::testing::ScriptedAsker;

async fn link_to(server: &Sshd) -> Arc<Link> {
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(true)])));
    Arc::new(connect_chain(&[hop("node", server.port, key_auth("ed25519_plain", None))], &c).await.expect("连接本机 sshd 失败"))
}

type Lines = Arc<Mutex<Vec<(Stream, String)>>>;

async fn run(link: &Link, body: &str, args: &[&str], envs: &[(&str, &str)], timeout: u64, cancel: &CancellationToken) -> (Result<transport::Exit, AppError>, Vec<(Stream, String)>) {
    let lines: Lines = Default::default();
    let l = lines.clone();
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let envs: Vec<(String, String)> = envs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let req = Script { body, args: &args, env: &envs, sudo: false, timeout: Duration::from_secs(timeout) };
    let r = transport::run_script(link, &req, cancel, &mut move |s, t| l.lock().unwrap().push((s, t.to_string()))).await;
    let got = lines.lock().unwrap().clone();
    (r, got)
}

fn out_of(lines: &[(Stream, String)]) -> Vec<&str> {
    lines.iter().filter(|(s, _)| *s == Stream::Out).map(|(_, t)| t.as_str()).collect()
}

/// 本机上命令行里带着这个标记的进程数
fn procs_with(marker: &str) -> usize {
    let out = std::process::Command::new("pgrep").args(["-f", "--", marker]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).count()
}

async fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    for _ in 0..100 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("等不到：{what}");
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn script_gets_args_env_and_reports_exit_code() {
    let server = sshd("", "ed25519");
    let link = link_to(&server).await;
    let never = CancellationToken::new();

    // 位置参数、环境变量（含各种特殊字符）原样到达；两路输出分开；退出码如实返回
    let tricky = "p@ss'w0rd \"x\" $HOME `id` \\ 中文";
    let body = "echo \"args=$1|$2\"\necho \"pw=$DB_PASSWORD\"\necho warn >&2\nprintf 'no-newline'\nexit 7";
    let (r, lines) = run(&link, body, &["up", "it's here"], &[("DB_PASSWORD", tricky)], 20, &never).await;
    assert_eq!(r.unwrap().code, Some(7));
    assert_eq!(out_of(&lines), ["args=up|it's here", &format!("pw={tricky}"), "no-newline"]);
    assert!(lines.contains(&(Stream::Err, "warn".into())));

    // 脚本里读标准输入的命令拿到的是文件结尾，不会把后半段脚本吃掉
    let (r, lines) = run(&link, "cat\necho after-cat\nread -r x; echo \"read=[$x]\"", &[], &[], 20, &never).await;
    assert!(r.unwrap().ok());
    assert_eq!(out_of(&lines), ["after-cat", "read=[]"]);

    // 空脚本、Windows 换行都能跑
    assert!(run(&link, "", &[], &[], 20, &never).await.0.unwrap().ok());
    let (r, lines) = run(&link, "echo a\r\necho b\r\n", &[], &[], 20, &never).await;
    assert!(r.unwrap().ok());
    assert_eq!(out_of(&lines), ["a", "b"]);

    // 脚本留了个后台进程占着输出：不会一直等它
    let started = Instant::now();
    let (r, _) = run(&link, "(sleep 30 &) ; echo done", &[], &[], 60, &never).await;
    assert!(r.unwrap().ok());
    assert!(started.elapsed() < Duration::from_secs(10), "被后台进程拖住了：{:?}", started.elapsed());
    let _ = std::process::Command::new("pkill").args(["-f", "--", "sleep 30"]).status();
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn secrets_never_show_up_in_the_process_list() {
    let server = sshd("", "ed25519");
    let link = link_to(&server).await;
    let secret = format!("qimen-secret-{}", std::process::id());
    // 脚本运行期间看一眼整机的进程列表：密码只在环境里，不在任何命令行上
    let body = "ps -axww -o args= | grep -c -- \"$SECRET\" || true";
    let (r, lines) = run(&link, body, &["visible-arg"], &[("SECRET", &secret)], 20, &CancellationToken::new()).await;
    assert!(r.unwrap().ok());
    // grep 自己的命令行里是变量展开后的值，所以正好 1 行；多于 1 行说明还有别的进程带着它
    assert_eq!(out_of(&lines), ["1"], "密码出现在了进程列表里");
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn cancel_and_timeout_kill_the_remote_process_tree() {
    let server = sshd("", "ed25519");
    let link = link_to(&server).await;

    // 取消：脚本和它起的子进程都要结束
    let marker = format!("9{}1", std::process::id());
    let body = format!("echo started\n( sleep {marker} ) &\nsleep {marker}\necho never");
    let cancel = CancellationToken::new();
    let c = cancel.clone();
    let m = marker.clone();
    tokio::spawn(async move {
        wait_for("远程进程起来", || procs_with(&format!("sleep {m}")) >= 2).await;
        c.cancel();
    });
    let (r, lines) = run(&link, &body, &[], &[], 120, &cancel).await;
    assert!(matches!(r, Err(AppError::Cancelled)), "{r:?}");
    assert_eq!(out_of(&lines), ["started"]);
    wait_for("取消后远程进程全部结束", || procs_with(&format!("sleep {marker}")) == 0).await;

    // 超时：同样要结束远程进程，并说明是超时
    let marker = format!("9{}2", std::process::id());
    let (r, _) = run(&link, &format!("sleep {marker}"), &[], &[], 1, &CancellationToken::new()).await;
    match r {
        Err(AppError::Timeout(m)) => assert!(m.contains("超过 1 秒"), "{m}"),
        other => panic!("应该超时：{other:?}"),
    }
    wait_for("超时后远程进程结束", || procs_with(&format!("sleep {marker}")) == 0).await;

    // 连接还能接着用
    let (r, lines) = run(&link, "echo still-alive", &[], &[], 20, &CancellationToken::new()).await;
    assert!(r.unwrap().ok());
    assert_eq!(out_of(&lines), ["still-alive"]);
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn pushes_files_without_touching_the_others() {
    let server = sshd("", "ed25519");
    let link = link_to(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("部署 目录/conf");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("keep.txt"), "别人的文件").unwrap();
    std::fs::write(dest.join("a.conf"), "旧内容").unwrap();

    let files = vec![
        FileEntry { path: "a.conf".into(), data: "新内容\n".into(), mode: 0o600 },
        FileEntry { path: "bin/run.sh".into(), data: b"#!/bin/sh\necho ran\n".to_vec(), mode: 0o755 },
        FileEntry { path: "big.bin".into(), data: (0..300_000u32).map(|i| (i % 253) as u8).collect(), mode: 0o644 },
    ];
    let never = CancellationToken::new();
    transport::push_files(&link, &files, dest.to_str().unwrap(), false, Duration::from_secs(30), &never).await.unwrap();

    assert_eq!(std::fs::read_to_string(dest.join("a.conf")).unwrap(), "新内容\n");
    assert_eq!(std::fs::read_to_string(dest.join("keep.txt")).unwrap(), "别人的文件");
    assert_eq!(std::fs::read(dest.join("big.bin")).unwrap(), files[2].data);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dest.join("bin/run.sh")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(std::fs::metadata(dest.join("a.conf")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // 推不进去（目标是个文件）要报错并带上原因
    let e = transport::push_files(&link, &files, dest.join("keep.txt").to_str().unwrap(), false, Duration::from_secs(30), &never).await.unwrap_err();
    assert!(e.to_string().contains("推送文件到"), "{e}");
    // 相对路径直接拒绝
    assert!(transport::push_files(&link, &files, "relative", false, Duration::from_secs(30), &never).await.is_err());
}

// ---------------- 整条命令 ----------------

/// 测试用的包：每台「节点」其实都是本机，各自往 `$WORK/<节点地址>/` 下写文件，互不干扰
const PACK: &str = r#"
[pack]
id = "itest"
name = "集成测试包"
version = "0.0.1"

[[param]]
key = "WORK"
label = "工作目录"
type = "string"
required = true

[[param]]
key = "ADMIN_PASSWORD"
label = "密码"
type = "password"
required = true

[[role]]
id = "data"
label = "数据节点"
min = 1
[[role.field]]
key = "shard"
label = "分片号"
type = "int"
required = true

[[role]]
id = "proxy"
label = "入口"

[[probe]]
id = "healthy"
label = "服务健康"
script = "remote/healthy.sh"
timeout = 10

[[step]]
id = "push"
label = "分发"
# 测试里的几台「节点」其实是同一台机器，同时往同一个目录解包会撞车，所以逐台推
mode = "serial"
action = "push"
src = "files"
dest = "${WORK}/shared"

[[step]]
id = "start"
label = "启动"
on = ["data"]
action = "run"
script = "remote/start.sh"
args = ["${WORK}"]

[[step]]
id = "wait"
label = "等待就绪"
on = ["data"]
action = "wait"
probe = "healthy"
timeout = 20
interval = 1

[[step]]
id = "proxy"
label = "配置入口"
on = ["proxy"]
mode = "serial"
action = "run"
script = "remote/proxy.sh"

[[step]]
id = "restart"
label = "滚动重启"
on = ["data"]
mode = "rolling"
action = "run"
script = "remote/restart.sh"
precheck = "healthy"
gate = "healthy"
gate_timeout = 4
interval = 1

[[step]]
id = "stop"
label = "逐台停止"
on = ["data"]
mode = "serial"
action = "run"
script = "remote/stop.sh"

[[command]]
id = "install"
label = "安装"
steps = ["push", "start", "wait", "proxy"]

[[command]]
id = "start"
label = "启动"
steps = ["start"]

[[command]]
id = "restart"
label = "滚动重启"
steps = ["restart"]
danger = true

[[command]]
id = "stop"
label = "停止"
steps = ["stop", "proxy"]
danger = true
"#;

const FILES: &[(&str, &str)] = &[
    ("files/hello.txt", "hello\n"),
    // 启动：记下自己拿到的东西，1 秒后才「就绪」（让 wait 真的等一下）
    (
        "remote/start.sh",
        "set -eu\nd=\"$1/$QIMEN_NODE_HOST\"\nmkdir -p \"$d\"\nprintf '%s\\n' \"$QIMEN_NODES\" > \"$d/nodes\"\n\
         echo \"shard=$QIMEN_FIELD_SHARD index=$QIMEN_NODE_INDEX roles=$QIMEN_NODE_ROLES pack=$QIMEN_PACK_ID\" > \"$d/info\"\n\
         echo \"login with $ADMIN_PASSWORD\"\n(sleep 1; touch \"$d/ready\") >/dev/null 2>&1 &\necho \"started $QIMEN_NODE_HOST\"\n",
    ),
    // 探测：ready 在就是健康；有 broken 文件时按它写的方式出问题
    (
        "remote/healthy.sh",
        "d=\"$WORK/$QIMEN_NODE_HOST\"\nif [ -f \"$d/broken\" ]; then\n  case \"$(cat \"$d/broken\")\" in\n    crash) echo '查询失败' >&2; exit 2 ;;\n    hang) sleep 60 ;;\n    *) echo '复制延迟 99 秒'; exit 1 ;;\n  esac\nfi\n\
         [ -f \"$d/ready\" ] && exit 0\necho '还没就绪'\nexit 1\n",
    ),
    ("remote/proxy.sh", "echo \"proxy on $QIMEN_NODE_HOST\"\n"),
    // 重启：记一笔顺序；有 break-after-restart 时重启完就变得不健康
    (
        "remote/restart.sh",
        "d=\"$WORK/$QIMEN_NODE_HOST\"\necho \"$QIMEN_NODE_HOST\" >> \"$WORK/restart-order\"\n[ -f \"$d/break-after-restart\" ] && echo sick > \"$d/broken\"\necho restarted\n",
    ),
    ("remote/stop.sh", "d=\"$WORK/$QIMEN_NODE_HOST\"\necho \"$QIMEN_NODE_HOST\" >> \"$WORK/stop-order\"\n[ -f \"$d/fail-stop\" ] && { echo '停不下来' >&2; exit 3; }\nrm -f \"$d/ready\"\n"),
];

struct Bench {
    _server: Sshd,
    _pack_dir: tempfile::TempDir,
    work: tempfile::TempDir,
    pack: Arc<Pack>,
    connector: Connector,
    connects: Arc<Mutex<usize>>,
    events: Arc<Mutex<Vec<Event>>>,
}

fn node(host: &str, roles: &[&str], shard: Option<&str>) -> Node {
    let fields: BTreeMap<String, String> = shard.map(|s| ("shard".to_string(), s.to_string())).into_iter().collect();
    Node { id: format!("id-{host}"), name: host.to_string(), host: host.to_string(), ssh_port: 22, sudo: false, roles: roles.iter().map(|r| r.to_string()).collect(), fields }
}

fn three_nodes() -> Vec<Node> {
    vec![node("n1", &["data"], Some("1")), node("n2", &["data", "proxy"], Some("1")), node("n3", &["data"], Some("2"))]
}

async fn bench() -> Bench {
    let server = sshd("", "ed25519");
    let pack_dir = write_pack(PACK, FILES);
    let pack = Arc::new(Pack::load(pack_dir.path()).expect("测试包应该能加载"));
    // 所有「节点」共用一条到本机 sshd 的连接；down 开头的主机名模拟连不上的节点
    let link = link_to(&server).await;
    let connects = Arc::new(Mutex::new(0usize));
    let n = connects.clone();
    let cache: Arc<Mutex<HashMap<String, Arc<Link>>>> = Default::default();
    let connector: Connector = Arc::new(move |node: Node| {
        let (link, n, cache) = (link.clone(), n.clone(), cache.clone());
        async move {
            if node.host.starts_with("down") {
                return Err(AppError::Ssh("连接被拒绝".into()));
            }
            let mut c = cache.lock().unwrap();
            if !c.contains_key(&node.id) {
                *n.lock().unwrap() += 1;
                c.insert(node.id.clone(), link.clone());
            }
            Ok(c[&node.id].clone())
        }
        .boxed()
    });
    Bench { _server: server, _pack_dir: pack_dir, work: tempfile::tempdir().unwrap(), pack, connector, connects, events: Default::default() }
}

impl Bench {
    fn work(&self) -> &Path {
        self.work.path()
    }

    fn run(&self, nodes: Vec<Node>, force: bool, cancel: CancellationToken) -> Run {
        let events = self.events.clone();
        self.events.lock().unwrap().clear();
        Run {
            pack: self.pack.clone(),
            nodes,
            params: vec![("WORK".into(), self.work().to_str().unwrap().into()), ("ADMIN_PASSWORD".into(), "Sup3r-Secret!".into())],
            force,
            connector: self.connector.clone(),
            cancel,
            emit: Arc::new(move |e| events.lock().unwrap().push(e)),
        }
    }

    fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }

    fn lines(&self) -> Vec<String> {
        self.events().into_iter().filter_map(|e| if let Event::Line { text, .. } = e { Some(text) } else { None }).collect()
    }

    /// 某一步里各节点的最终状态
    fn states(&self, step: &str) -> Vec<(String, NodeState)> {
        let mut last: Vec<(String, NodeState)> = Vec::new();
        for e in self.events() {
            if let Event::Node { step: s, node, state, .. } = e
                && s == step
            {
                match last.iter_mut().find(|(n, _)| *n == node) {
                    Some(slot) => slot.1 = state,
                    None => last.push((node, state)),
                }
            }
        }
        last
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.work().join(rel)).unwrap_or_default()
    }

    fn mark(&self, rel: &str, body: &str) {
        std::fs::write(self.work().join(rel), body).unwrap();
    }
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn install_runs_every_step_in_order_and_hides_passwords() {
    let b = bench().await;
    b.run(three_nodes(), false, CancellationToken::new()).run_command("install").await.unwrap();

    // 文件推到了，每台节点都启动了，拿到了自己的字段和整张节点表
    assert_eq!(b.read("shared/hello.txt"), "hello\n");
    assert_eq!(b.read("n1/info"), "shard=1 index=0 roles=data pack=itest\n");
    assert_eq!(b.read("n2/info"), "shard=1 index=1 roles=data,proxy pack=itest\n");
    assert_eq!(b.read("n3/nodes"), "n1 22 data 1\nn2 22 data,proxy 1\nn3 22 data 2\n");
    // wait 这一步真的等到了就绪
    for n in ["n1", "n2", "n3"] {
        assert!(b.work().join(n).join("ready").exists(), "{n} 应该已就绪");
    }
    // 步骤按清单顺序，全部成功；只有 proxy 角色的节点跑了「配置入口」
    let steps: Vec<(String, bool)> = b.events().into_iter().filter_map(|e| if let Event::StepEnd { step, ok, .. } = e { Some((step, ok)) } else { None }).collect();
    assert_eq!(steps, [("push", true), ("start", true), ("wait", true), ("proxy", true)].map(|(s, ok)| (s.to_string(), ok)));
    assert_eq!(b.states("proxy"), [("id-n2".to_string(), NodeState::Ok)]);
    assert_eq!(b.states("start").len(), 3);
    // 探测先报「不健康：还没就绪」，后来变健康
    let probes: Vec<Health> = b.events().into_iter().filter_map(|e| if let Event::Probe { node, health, .. } = e { (node == "id-n1").then_some(health) } else { None }).collect();
    assert_eq!(probes.first(), Some(&Health::Unhealthy("还没就绪".into())));
    assert_eq!(probes.last(), Some(&Health::Healthy));
    // 脚本把密码打印出来了：送给界面的输出里已经打码
    let lines = b.lines();
    assert!(lines.iter().any(|l| l == "login with ******"), "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("Sup3r-Secret!")));
    // 同一个节点只连一次
    assert_eq!(*b.connects.lock().unwrap(), 3);
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn rolling_restart_checks_everything_first_and_stops_at_a_failed_gate() {
    let b = bench().await;
    let never = CancellationToken::new;
    b.run(three_nodes(), false, never()).run_command("install").await.unwrap();

    // 一切正常：逐台重启，顺序就是节点顺序
    b.run(three_nodes(), false, never()).run_command("restart").await.unwrap();
    assert_eq!(b.read("restart-order"), "n1\nn2\nn3\n");
    std::fs::remove_file(b.work().join("restart-order")).unwrap();

    // 开始前就有一台不健康：一台都不动，并说清楚是哪台、为什么
    b.mark("n3/broken", "sick");
    let e = b.run(three_nodes(), false, never()).run_command("restart").await.unwrap_err().to_string();
    assert!(e.contains("一台都没有动") && e.contains("n3（不健康：复制延迟 99 秒）"), "{e}");
    assert!(e.contains("跳过开始前的检查"), "{e}");
    assert_eq!(b.read("restart-order"), "", "检查没过不应该重启任何节点");

    // 查不出来（探测脚本自己出错 / 超时 / 连不上）同样不放行，而且和「不健康」分开说
    b.mark("n3/broken", "crash");
    let e = b.run(three_nodes(), false, never()).run_command("restart").await.unwrap_err().to_string();
    assert!(e.contains("n3（查不出来：探测脚本自己出错了（退出码 2）：查询失败）"), "{e}");
    b.mark("n3/broken", "hang");
    let e = b.run(three_nodes(), false, never()).run_command("restart").await.unwrap_err().to_string();
    assert!(e.contains("n3（查不出来：探测超过 10 秒没有返回）"), "{e}");
    std::fs::remove_file(b.work().join("n3/broken")).unwrap();
    let mut with_down = three_nodes();
    with_down.push(node("down1", &["data"], Some("2")));
    let e = b.run(with_down, false, never()).run_command("restart").await.unwrap_err().to_string();
    assert!(e.contains("down1（查不出来：连不上节点：连接被拒绝）"), "{e}");
    assert_eq!(b.read("restart-order"), "");

    // 第二台重启完没恢复：停在它那里，第三台不动
    b.mark("n2/break-after-restart", "");
    let e = b.run(three_nodes(), false, never()).run_command("restart").await.unwrap_err().to_string();
    assert!(e.contains("在 n2 上失败，后面的 1 台没有动") && e.contains("仍然不健康：复制延迟 99 秒"), "{e}");
    assert_eq!(b.read("restart-order"), "n1\nn2\n");
    assert_eq!(b.states("restart"), [("id-n1", NodeState::Ok), ("id-n2", NodeState::Failed), ("id-n3", NodeState::Skipped)].map(|(n, s)| (n.to_string(), s)));
    std::fs::remove_file(b.work().join("restart-order")).unwrap();

    // 强制：跳过开始前的检查（n2 现在不健康），但每台之后的检查跳不过——n1 过了，n2 还是停
    let e = b.run(three_nodes(), true, never()).run_command("restart").await.unwrap_err().to_string();
    assert!(e.contains("在 n2 上失败"), "{e}");
    assert_eq!(b.read("restart-order"), "n1\nn2\n");
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn a_failed_step_stops_the_command_and_cancel_stops_everything() {
    let b = bench().await;
    b.run(three_nodes(), false, CancellationToken::new()).run_command("install").await.unwrap();

    // 串行步骤里第二台失败：第三台不动，后面的步骤（配置入口）也不做
    b.mark("n2/fail-stop", "");
    let e = b.run(three_nodes(), false, CancellationToken::new()).run_command("stop").await.unwrap_err().to_string();
    assert!(e.contains("「逐台停止」在 n2 上失败，后面的 1 台没有动") && e.contains("退出码 3"), "{e}");
    assert_eq!(b.read("stop-order"), "n1\nn2\n");
    assert_eq!(b.states("stop"), [("id-n1", NodeState::Ok), ("id-n2", NodeState::Failed), ("id-n3", NodeState::Skipped)].map(|(n, s)| (n.to_string(), s)));
    assert!(b.states("proxy").is_empty(), "前一步失败后不应该再跑后面的步骤");
    assert!(b.lines().iter().any(|l| l == "停不下来"));
    assert!(b.work().join("n3/ready").exists());

    // 并行步骤：有一台连不上，其余照常做完，最后报出是哪台
    let mut nodes = three_nodes();
    nodes.push(node("down1", &["data"], Some("2")));
    let e = b.run(nodes, false, CancellationToken::new()).run_command("start").await.unwrap_err().to_string();
    assert!(e.contains("「启动」在 1 台节点上失败——down1：连接被拒绝"), "{e}");
    assert_eq!(b.states("start"), [("id-n1", NodeState::Ok), ("id-n2", NodeState::Ok), ("id-n3", NodeState::Ok), ("id-down1", NodeState::Failed)].map(|(n, s)| (n.to_string(), s)));

    // 取消：正在等待的步骤立刻停下，返回「已取消」
    // n1 标成不健康：等待这一步会一直等下去，直到被取消
    b.mark("n1/broken", "sick");
    let cancel = CancellationToken::new();
    let c = cancel.clone();
    let events = b.events.clone();
    tokio::spawn(async move {
        wait_for("进入等待步骤", || events.lock().unwrap().iter().any(|e| matches!(e, Event::StepStart { step, .. } if step == "wait"))).await;
        c.cancel();
    });
    let started = Instant::now();
    let r = b.run(three_nodes(), false, cancel).run_command("install").await;
    assert!(matches!(r, Err(AppError::Cancelled)), "{r:?}");
    assert!(started.elapsed() < Duration::from_secs(15), "取消后没有及时停下：{:?}", started.elapsed());
    assert!(b.states("proxy").is_empty());

    // 不存在的命令
    assert!(b.run(three_nodes(), false, CancellationToken::new()).run_command("nope").await.is_err());
}
