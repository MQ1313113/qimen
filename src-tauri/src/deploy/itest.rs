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
    let req = Script { body, args: &args, env: &envs, sudo: transport::Sudo::No, timeout: Duration::from_secs(timeout) };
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
    transport::push_files(&link, &files, dest.to_str().unwrap(), &transport::Sudo::No, Duration::from_secs(30), &never).await.unwrap();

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
    let e = transport::push_files(&link, &files, dest.join("keep.txt").to_str().unwrap(), &transport::Sudo::No, Duration::from_secs(30), &never).await.unwrap_err();
    assert!(e.to_string().contains("推送文件到"), "{e}");
    // 相对路径直接拒绝
    assert!(transport::push_files(&link, &files, "relative", &transport::Sudo::No, Duration::from_secs(30), &never).await.is_err());
}

// ---------------- 整条命令 ----------------

fn mode_of(p: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn uploads_a_big_file_verified_and_never_leaves_half_a_file() {
    let server = sshd("", "ed25519");
    let link = link_to(&server).await;
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let dest = remote.path().join("包 目录/images");
    let dest_s = dest.to_str().unwrap();
    let never = CancellationToken::new();
    let t = Duration::from_secs(120);

    // 6MB、内容不重复的文件：传上去内容一致，权限 600，没有留下临时文件
    let src = local.path().join("redis-7.4.tar");
    let data: Vec<u8> = (0..6_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    let seen: Arc<Mutex<Vec<u64>>> = Default::default();
    let s = seen.clone();
    let r = transport::upload_file(&link, &src, dest_s, "redis-7.4.tar", &transport::Sudo::No, t, &never, Box::new(move |p| s.lock().unwrap().push(p))).await.unwrap();
    assert_eq!(r, transport::Uploaded::Sent);
    assert_eq!(std::fs::read(dest.join("redis-7.4.tar")).unwrap(), data);
    assert_eq!(mode_of(&dest.join("redis-7.4.tar")), 0o600);
    let names = |d: &Path| -> Vec<String> { std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect() };
    assert_eq!(names(&dest), ["redis-7.4.tar"]);
    // 进度一路往上涨，最后到 100
    let pcts = seen.lock().unwrap().clone();
    assert!(pcts.len() > 3 && pcts.windows(2).all(|w| w[0] < w[1]) && pcts.last() == Some(&100), "{pcts:?}");

    // 再传一次：节点上已有内容相同的，不重复传（进度回调一次都不会被调用）
    let r = transport::upload_file(&link, &src, dest_s, "redis-7.4.tar", &transport::Sudo::No, t, &never, Box::new(|_| panic!("不该再读文件"))).await.unwrap();
    assert_eq!(r, transport::Uploaded::AlreadyThere);

    // 本机文件换了内容（同名）：重新传，节点上换成新的
    std::fs::write(&src, b"new content").unwrap();
    let r = transport::upload_file(&link, &src, dest_s, "redis-7.4.tar", &transport::Sudo::No, t, &never, Box::new(|_| {})).await.unwrap();
    assert_eq!(r, transport::Uploaded::Sent);
    assert_eq!(std::fs::read(dest.join("redis-7.4.tar")).unwrap(), b"new content");

    // 空文件也能传
    let empty = local.path().join("empty.bin");
    std::fs::write(&empty, b"").unwrap();
    assert_eq!(transport::upload_file(&link, &empty, dest_s, "empty.bin", &transport::Sudo::No, t, &never, Box::new(|_| {})).await.unwrap(), transport::Uploaded::Sent);
    assert_eq!(std::fs::read(dest.join("empty.bin")).unwrap(), b"");

    // 传到一半取消：节点上既没有这个文件，也没有留下临时文件；原来已有的文件不受影响
    let big_name = format!("big-{}.tar", std::process::id());
    let big = local.path().join(&big_name);
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&big).unwrap();
        let chunk: Vec<u8> = (0..1_048_576u32).map(|i| (i % 251) as u8).collect();
        for _ in 0..200 {
            f.write_all(&chunk).unwrap();
        }
    }
    let cancel = CancellationToken::new();
    let c = cancel.clone();
    let started = Instant::now();
    let r = transport::upload_file(&link, &big, dest_s, &big_name, &transport::Sudo::No, t, &cancel, Box::new(move |p| {
        if p >= 5 {
            c.cancel();
        }
    }))
    .await;
    assert!(matches!(r, Err(AppError::Cancelled)), "{r:?}");
    assert!(started.elapsed() < Duration::from_secs(60));
    let part = dest.join(format!(".{big_name}.qimen-part"));
    wait_for("取消后临时文件被清掉", move || !part.exists()).await;
    assert!(!dest.join(&big_name).exists(), "取消后不该有这个文件");
    assert_eq!(std::fs::read(dest.join("redis-7.4.tar")).unwrap(), b"new content");
    wait_for("节点上接收文件的进程结束", || procs_with(&big_name) == 0).await;

    // 节点上收到的内容和本机算的校验值对不上（比如传的过程中本机文件被改了）：不生效，原来的文件还在，不留临时文件
    let wrong = "0".repeat(64);
    let e = transport::send_verified(&link, Box::new(std::io::Cursor::new(b"tampered".to_vec())), &wrong, dest_s, "redis-7.4.tar", &transport::Sudo::No, t, &never).await.unwrap_err();
    assert!(e.to_string().contains("校验不对"), "{e}");
    assert_eq!(std::fs::read(dest.join("redis-7.4.tar")).unwrap(), b"new content");
    assert!(!dest.join(".redis-7.4.tar.qimen-part").exists());

    // 本机文件不存在、目标不是绝对路径、文件名带目录：直接拒绝
    assert!(transport::upload_file(&link, &local.path().join("nope"), dest_s, "nope", &transport::Sudo::No, t, &never, Box::new(|_| {})).await.is_err());
    assert!(transport::upload_file(&link, &src, "relative", "x", &transport::Sudo::No, t, &never, Box::new(|_| {})).await.is_err());
    assert!(transport::upload_file(&link, &src, dest_s, "../x", &transport::Sudo::No, t, &never, Box::new(|_| {})).await.is_err());
    // 目标目录建不出来（上一级是个文件）：报错并带原因
    let e = transport::upload_file(&link, &src, dest.join("redis-7.4.tar/sub").to_str().unwrap(), "x", &transport::Sudo::No, t, &never, Box::new(|_| {})).await.unwrap_err();
    assert!(e.to_string().contains("上传 x 到"), "{e}");
}

const UPLOAD_PACK: &str = r#"
[pack]
id = "uptest"
name = "上传测试包"
version = "0.0.1"

[[param]]
key = "WORK"
label = "工作目录"
type = "string"
required = true

[[param]]
key = "IMAGE_TAR"
label = "离线镜像包"
type = "file"

[[role]]
id = "data"
label = "数据节点"
min = 1

[[step]]
id = "upload"
label = "上传离线镜像包"
action = "upload"
file = "IMAGE_TAR"
dest = "${WORK}/images"
mode = "serial"
timeout = 120

[[step]]
id = "use"
label = "使用"
action = "run"
script = "remote/use.sh"
mode = "serial"

[[command]]
id = "install"
label = "安装"
steps = ["upload", "use"]
"#;

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn an_upload_step_sends_the_chosen_file_and_scripts_only_see_its_name() {
    let server = sshd("", "ed25519");
    let link = link_to(&server).await;
    let pack_dir = write_pack(UPLOAD_PACK, &[("remote/use.sh", "echo \"tar=[$IMAGE_TAR]\"\nif [ -n \"$IMAGE_TAR\" ]; then wc -c <\"$WORK/images/$IMAGE_TAR\" | tr -d ' '; fi\n")]);
    let pack = Arc::new(Pack::load(pack_dir.path()).expect("测试包应该能加载"));
    let work = tempfile::tempdir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let src = local.path().join("私有 目录").join("redis-7.4.tar");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, vec![7u8; 123_456]).unwrap();

    let go = |file: &str| {
        let events: Arc<Mutex<Vec<Event>>> = Default::default();
        let (ev, l) = (events.clone(), link.clone());
        let run = Run {
            pack: pack.clone(),
            nodes: vec![node("n1", &["data"], None), node("n2", &["data"], None)],
            params: vec![("WORK".into(), work.path().to_str().unwrap().into()), ("IMAGE_TAR".into(), file.to_string())],
            force: false,
            connector: Arc::new(move |_| {
                let l = l.clone();
                async move { Ok(l) }.boxed()
            }),
            cancel: CancellationToken::new(),
            emit: Arc::new(move |e| ev.lock().unwrap().push(e)),
            collected: Default::default(),
            sudos: Default::default(),
        };
        (run, events)
    };
    let lines = |events: &Arc<Mutex<Vec<Event>>>| -> Vec<String> { events.lock().unwrap().iter().filter_map(|e| if let Event::Line { text, .. } = e { Some(text.clone()) } else { None }).collect() };

    // 选了文件：传到节点；两台「节点」是同一台机器，第二台发现已经有了就不再传
    let (run, events) = go(src.to_str().unwrap());
    run.run_command("install").await.unwrap();
    let got = lines(&events);
    assert_eq!(std::fs::read(work.path().join("images/redis-7.4.tar")).unwrap().len(), 123_456);
    assert_eq!(got.iter().filter(|l| l.contains("redis-7.4.tar 已传到") && l.contains("校验一致")).count(), 1, "{got:?}");
    assert_eq!(got.iter().filter(|l| l.contains("已有内容相同的 redis-7.4.tar，不用再传")).count(), 1, "{got:?}");
    // 节点脚本拿到的是文件名，不是这台电脑上的路径
    assert_eq!(got.iter().filter(|l| *l == "tar=[redis-7.4.tar]").count(), 2, "{got:?}");
    assert_eq!(got.iter().filter(|l| *l == "123456").count(), 2, "{got:?}");
    assert!(!got.iter().any(|l| l.contains("私有 目录")), "本机的目录不该出现在输出里：{got:?}");

    // 没选文件：这一步跳过，后面的照常
    std::fs::remove_dir_all(work.path().join("images")).unwrap();
    let (run, events) = go("");
    run.run_command("install").await.unwrap();
    let got = lines(&events);
    // 整步跳过（不带节点——界面上不会给它打上「每台都完成」），并说清是哪一项没选（用的是参数的名字）
    let skipped: Vec<(Vec<String>, Option<String>)> = {
        let ev = events.lock().unwrap();
        let nodes = ev.iter().find_map(|e| if let Event::StepStart { step, nodes, .. } = e { (step == "upload").then(|| nodes.clone()) } else { None }).unwrap();
        let said = ev.iter().find_map(|e| if let Event::StepEnd { step, ok: true, message } = e { (step == "upload").then(|| message.clone()) } else { None }).unwrap();
        vec![(nodes, said)]
    };
    assert_eq!(skipped, [(vec![], Some("没有选「离线镜像包」，这一步跳过".to_string()))]);
    assert!(!got.iter().any(|l| l.contains("这一步跳过")), "不再每台说一句：{got:?}");
    assert_eq!(got.iter().filter(|l| *l == "tar=[]").count(), 2, "{got:?}");
    assert!(!work.path().join("images").exists());

    // 「服务器上的文件」：不从本机传，直接在服务器上复制过去；文件名取路径的最后一段
    let on_server = local.path().join("ip-cert").join("fullchain.pem");
    std::fs::create_dir_all(on_server.parent().unwrap()).unwrap();
    std::fs::write(&on_server, b"cert-bytes").unwrap();
    let (run, events) = go(&format!("server:{}", on_server.to_str().unwrap()));
    run.run_command("install").await.unwrap();
    let got = lines(&events);
    assert_eq!(std::fs::read(work.path().join("images/fullchain.pem")).unwrap(), b"cert-bytes");
    assert_eq!(mode_of(&work.path().join("images/fullchain.pem")), 0o600);
    assert_eq!(got.iter().filter(|l| *l == "tar=[fullchain.pem]").count(), 2, "{got:?}");
    assert!(got.iter().any(|l| l.contains("已把这台服务器上的")), "{got:?}");
    assert!(!work.path().join("images/.fullchain.pem.qimen-part").exists());
    // 服务器上没有这个文件：这一步失败、说清楚，后面的不做
    let (run, events) = go(&format!("server:{}", local.path().join("ip-cert/none.pem").to_str().unwrap()));
    let e = run.run_command("install").await.unwrap_err().to_string();
    assert!(e.contains("这台服务器上没有"), "{e}");
    assert!(!lines(&events).iter().any(|l| l.starts_with("tar=")));

    // 本机文件没了：这一步失败，后面的不做
    let (run, events) = go(local.path().join("gone.tar").to_str().unwrap());
    let e = run.run_command("install").await.unwrap_err().to_string();
    assert!(e.contains("读不了本机文件"), "{e}");
    assert!(!lines(&events).iter().any(|l| l.starts_with("tar=")));
}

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

[[param]]
key = "REPLICAS"
label = "副本数"
type = "int"
default = "3"

[[layout]]
id = "single"
label = "单节点"
[layout.params]
REPLICAS = "1"
[[layout.node]]
roles = ["data", "proxy"]
[layout.node.fields]
shard = "1"

[[param]]
key = "NET"
label = "内部网段"
type = "string"
default = "172.30.9"
layouts = ["local"]

[[param]]
key = "TAG"
label = "标签"
type = "string"
default = "all"

[[layout]]
id = "local"
label = "单机集群"
[[layout.node]]
roles = ["data", "proxy"]
address = "${NET}.11"
[layout.node.params]
TAG = "first-${REPLICAS}"
[layout.node.fields]
shard = "1"
[[layout.node]]
roles = ["data"]
address = "${NET}.12"
[layout.node.fields]
shard = "1"
[[layout.node]]
roles = ["data"]
address = "${NET}.13"
[layout.node.fields]
shard = "2"

[[layout]]
id = "cluster"
label = "多机集群"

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

[[step]]
id = "local-only"
label = "只在单机集群下做的事"
layouts = ["local"]
action = "run"
script = "remote/local-only.sh"
args = ["${WORK}", "${TAG}"]

[[command]]
id = "localcheck"
label = "单机集群检查"
steps = ["local-only"]

[[param]]
key = "PORT"
label = "服务端口"
type = "int"
default = "8000"

[[claim]]
kind = "port"
value = "${PORT}"
on = ["proxy"]

# 值里用到了「单节点」固定的参数（REPLICAS 固定为 1）
[[claim]]
kind = "port"
value = "900${REPLICAS}"
label = "副本端口"
on = ["proxy"]
layouts = ["single"]

[[command]]
id = "guarded"
label = "带冲突检查的安装"
steps = ["start"]
checkConflicts = true

[[command]]
id = "guarded-danger"
label = "带冲突检查的危险命令"
steps = ["start"]
checkConflicts = true
danger = true
confirm = "这是危险命令。"

[[step]]
id = "hw"
label = "采集"
action = "run"
script = "remote/hw.sh"
collect = "HW"

[[step]]
id = "use-hw"
label = "使用采集结果"
on = ["proxy"]
action = "run"
script = "remote/use-hw.sh"

[[command]]
id = "collect"
label = "采集并使用"
steps = ["hw", "use-hw"]

[[command]]
id = "use-only"
label = "没采集就用"
steps = ["use-hw"]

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
         echo \"layout=${QIMEN_LAYOUT:-} replicas=${REPLICAS:-}\" > \"$d/layout\"\n\
         echo \"login with $ADMIN_PASSWORD\"\n(sleep 1; touch \"$d/ready\") >/dev/null 2>&1 &\necho \"started $QIMEN_NODE_HOST\"\n",
    ),
    // 探测：ready 在就是健康；有 broken 文件时按它写的方式出问题
    (
        "remote/healthy.sh",
        "d=\"$WORK/$QIMEN_NODE_HOST\"\nif [ -f \"$d/broken\" ]; then\n  case \"$(cat \"$d/broken\")\" in\n    crash) echo '查询失败' >&2; exit 2 ;;\n    hang) sleep 60 ;;\n    *) echo '复制延迟 99 秒'; exit 1 ;;\n  esac\nfi\n\
         [ -f \"$d/ready\" ] && exit 0\necho '还没就绪'\nexit 1\n",
    ),
    ("remote/proxy.sh", "echo \"proxy on $QIMEN_NODE_HOST\"\n"),
    ("remote/local-only.sh", "mkdir -p \"$1/$QIMEN_NODE_HOST\"\necho \"arg=$2 env=$TAG suffix=[$QIMEN_SUFFIX] instance=[$QIMEN_INSTANCE] layout=$QIMEN_LAYOUT\" > \"$1/$QIMEN_NODE_HOST/local\"\n"),
    // 采集：最后一行非空输出算数；silent 文件在时什么都不输出
    ("remote/hw.sh", "[ -f \"$WORK/silent\" ] && exit 0\necho '探测中…'\necho \"cores-of-$QIMEN_NODE_HOST 16384\"\necho\n"),
    ("remote/use-hw.sh", "printf '%s\\n' \"${QIMEN_COLLECT_HW-未采集}\" > \"$WORK/collected\"\n"),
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
    Node { id: format!("id-{host}"), name: host.to_string(), host: host.to_string(), ssh_host: host.to_string(), user: "root".into(), ssh_port: 22, sudo: false, roles: roles.iter().map(|r| r.to_string()).collect(), fields, params: vec![] }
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
            collected: Default::default(),
            sudos: Default::default(),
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

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn collected_output_reaches_later_steps() {
    let b = bench().await;
    // 每台节点采集到的最后一行，后面的步骤按节点清单的顺序拿到整张表
    b.run(three_nodes(), false, CancellationToken::new()).run_command("collect").await.unwrap();
    assert_eq!(b.read("collected"), "n1 cores-of-n1 16384\nn2 cores-of-n2 16384\nn3 cores-of-n3 16384\n");
    // 没有采集步骤的命令里，这个变量不存在（不会带着上一次执行的结果）
    b.run(three_nodes(), false, CancellationToken::new()).run_command("use-only").await.unwrap();
    assert_eq!(b.read("collected"), "未采集\n");
    // 该采集的步骤什么都没输出：当场报错，不让后面的步骤拿着空表往下做
    b.mark("silent", "");
    let e = b.run(three_nodes(), false, CancellationToken::new()).run_command("collect").await.unwrap_err().to_string();
    assert!(e.contains("没有输出任何内容"), "{e}");
    assert!(b.states("use-hw").is_empty());
}

// ---------------- 内置包接在引擎上真的跑一遍 ----------------

/// 用真实引擎、真实的内置包清单和脚本，对着本机 sshd 跑「更新配置」（校验 → 采集 → 生成配置 → 同步）。
/// 单节点、不带 VIP：验证的是包和引擎接得上（环境变量、步骤顺序、采集结果传给渲染、文件落到部署目录）。
/// Docker、EMQX、ClickHouse 本身的行为这里测不到。
#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn builtin_packs_reconfigure_through_the_engine() {
    let server = sshd("", "ed25519");
    let link = link_to(&server).await;
    let work = tempfile::tempdir().unwrap();
    // 开发机上没有、或者不能真的执行的命令：换成只记一笔的替身
    let fake = work.path().join("fakebin");
    std::fs::create_dir_all(&fake).unwrap();
    let calls = work.path().join("calls.log");
    std::fs::write(fake.join("chown"), format!("#!/bin/bash\necho \"chown $*\" >> '{}'\n", calls.display())).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(fake.join("chown"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // （包、部署方式、做完后应该有的文件）。节点的角色和字段、固定的参数都取自包里这种部署方式的预设——
    // 用户在界面上选「单节点」「单机集群」时用的就是它们
    type Case = (&'static str, &'static str, &'static [&'static str]);
    let cases: [Case; 16] = [
        ("minio", "single", &["minio/minio.env", "minio/endpoints.txt", "docker-compose.yml", ".env"]),
        ("minio", "local", &["n1/minio/minio.env", "n4/minio/endpoints.txt", "n4/docker-compose.yml", "n5/haproxy/haproxy.cfg", "n5/docker-compose.yml"]),
        ("emqx", "single", &["emqx/emqx.conf", "emqx/api_keys.txt", "docker-compose.yml", ".env", ".hardware"]),
        ("kafka", "single", &["kafka/server.properties", "kafka/start.sh", "kafka/admin.properties", "kafka/jmx_prometheus_javaagent.jar", "docker-compose.yml", ".env"]),
        ("rocketmq", "single", &["rocketmq/namesrv.conf", "rocketmq/broker.conf", "rocketmq/rmq-proxy.json", "rocketmq/start.sh", "rocketmq/tools.yml", "dashboard/users.properties", "docker-compose.yml", ".env"]),
        ("rabbitmq", "single", &["rabbitmq/rabbitmq.conf", "rabbitmq/definitions.json", "rabbitmq/enabled_plugins", "docker-compose.yml", ".env"]),
        ("clickhouse", "single", &["clickhouse/config.d/cluster.xml", "clickhouse/users.d/users.xml", "keeper/keeper_config.xml", "docker-compose.yml", ".env", "sql/smoke_test.sql"]),
        // 单机集群：四个节点各有各的部署目录（n1～n4）
        ("clickhouse", "local", &["n1/clickhouse/config.d/cluster.xml", "n1/keeper/keeper_config.xml", "n1/docker-compose.yml", "n2/clickhouse/config.d/cluster.xml", "n3/keeper/keeper_config.xml", "n3/docker-compose.yml", "n4/haproxy/haproxy.cfg", "n4/docker-compose.yml"]),
        ("emqx", "local", &["n1/emqx/emqx.conf", "n3/emqx/emqx.conf", "n3/docker-compose.yml", "n4/haproxy/haproxy.cfg", "n4/docker-compose.yml"]),
        ("rabbitmq", "local", &["n1/rabbitmq/rabbitmq.conf", "n3/rabbitmq/definitions.json", "n3/docker-compose.yml", "n4/haproxy/haproxy.cfg", "n4/docker-compose.yml"]),
        ("rocketmq", "local", &["n1/rocketmq/namesrv.conf", "n1/rocketmq/broker.conf", "n2/rocketmq/broker.conf", "n3/rocketmq/rmq-proxy.json", "n3/dashboard/users.properties", "n3/docker-compose.yml"]),
        ("kafka", "local", &["n1/kafka/server.properties", "n2/kafka/server.properties", "n3/kafka/server.properties", "n3/docker-compose.yml"]),
        // MySQL 的「重新计算配置」把结果写到每个实例目录的 my.cnf.new（数据目录下）
        ("mysql", "single", &["../data/docker-3306/conf/my.cnf", "../data/docker-3306/docker-compose.yml"]),
        ("mysql", "local", &["../data/3306/my.cnf.new", "../data/3307/my.cnf.new", "../data/3308/my.cnf.new"]),
        // Redis 没有部署目录，东西都在数据目录下（和部署目录同级的 data/）
        ("redis", "single", &["../data/topology.txt", "../data/7000/conf/redis.conf"]),
        ("redis", "local", &["../data/topology.txt", "../data/7000/conf/redis.conf", "../data/7002/conf/redis.conf", "../data/7005/conf/redis.conf"]),
    ];
    for (id, layout_id, files) in cases {
        // 同一个包的两种部署方式各用各的目录
        let work = tempfile::tempdir().unwrap();
        let calls = work.path().join("calls.log");
        std::fs::write(fake.join("chown"), format!("#!/bin/bash\necho \"chown $*\" >> '{}'\n", calls.display())).unwrap();
        let pack = Arc::new(Pack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("packs").join(id)).unwrap());
        let layout = pack.layout(layout_id).unwrap_or_else(|| panic!("{id} 没有部署方式 {layout_id}"));
        assert!(!layout.nodes.is_empty(), "{id} 的 {layout_id} 没有预设节点");
        let base = work.path().join(id).join("deploy dir");
        std::fs::create_dir_all(&base).unwrap();
        if id == "kafka" {
            // 监控用的 jar 平时由节点从网上下载；测试里先放好（脚本看到已有就不下载）。单机集群时每个节点各有各的部署目录
            for dir in if layout_id == "local" { vec!["n1/.cache", "n2/.cache", "n3/.cache"] } else { vec![".cache"] } {
                std::fs::create_dir_all(base.join(dir)).unwrap();
                std::fs::write(base.join(dir).join("jmx_prometheus_javaagent-1.0.1.jar"), b"fake-jar").unwrap();
            }
        }
        // 参数：自动生成的密码填上，部署目录指到临时目录，其余全用清单里的默认值
        let mut input: BTreeMap<String, String> = BTreeMap::new();
        for p in pack.params.iter().filter(|p| p.generate.is_some()) {
            input.insert(p.key.clone(), super::generate_secret(p.generate.as_deref().unwrap()).unwrap());
        }
        // 内存上限关掉：下面核对的是「按采集到的硬件算出来的值」，和没有上限时一样（带上限的算法由各包的离线测试守着）
        if pack.params.iter().any(|p| p.key == "MEM_LIMIT_MB") {
            input.insert("MEM_LIMIT_MB".into(), "0".into());
        }
        input.insert("BASE_DIR".into(), base.to_str().unwrap().into());
        // 数据目录也指到临时目录：RabbitMQ 的同步步骤会往里写节点间 Cookie
        let data = work.path().join(id).join("data");
        input.insert("DATA_DIR".into(), data.to_str().unwrap().into());
        if id == "mysql" {
            // 这个包的数据目录叫 DATA_ROOT；BASE_DIR 在这里是「指向当前版本的软链接」，路径里不能有空格
            input.insert("DATA_ROOT".into(), data.to_str().unwrap().into());
            input.insert("BASE_DIR".into(), work.path().join("mysql/link").to_str().unwrap().into());
            for k in ["OPT_DIR", "ROUTER_DIR"] {
                input.insert(k.into(), work.path().join("mysql").join(k.to_lowercase()).to_str().unwrap().into());
            }
        }
        // 这种部署方式固定的参数（如单节点的 MySQL 允许少于 3 个实例、单节点的 Redis 是单机版）
        for (k, v) in &layout.params {
            input.insert(k.clone(), v.clone());
        }
        // BASE_DIR 的格式校验不认空格和临时目录里的字符：这里直接走引擎，不经过表单校验
        let mut params: Vec<(String, String)> = pack.params.iter().map(|p| (p.key.clone(), input.get(&p.key).cloned().or_else(|| p.default.clone()).unwrap_or_default())).collect();
        let secret = params.iter().find(|(k, _)| k == "DASHBOARD_PASSWORD" || k == "DEFAULT_PASSWORD" || k == "ADMIN_PASSWORD" || k == "REDIS_PASSWORD" || k == "ROOT_PASSWORD").unwrap().1.clone();
        params.extend([
            ("PATH".to_string(), format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", fake.display())),
            ("QIMEN_ALLOW_NONROOT".to_string(), "1".to_string()),
            ("QIMEN_ASSUME_HW".to_string(), "8 16384".to_string()),
            ("QIMEN_ASSUME_CPU".to_string(), "8".to_string()),
            ("QIMEN_ASSUME_MEM_MB".to_string(), "16384".to_string()),
            ("QIMEN_LAYOUT".to_string(), layout_id.to_string()),
        ]);
        // 用户挑的那一台服务器，按预设展开成节点（和正式执行走的是同一个函数）
        let server = Node { id: "n1".into(), name: "node-1".into(), host: "10.0.0.11".into(), ssh_host: "10.0.0.11".into(), user: "root".into(), ssh_port: 22, sudo: false, roles: vec![], fields: BTreeMap::new(), params: vec![] };
        let nodes = super::preset_nodes(layout, &server, &params).unwrap();
        assert_eq!(nodes.len(), layout.nodes.len());
        // 预设的节点过得了包自己的节点清单检查
        let problems = pack.check_nodes(&nodes.iter().map(|n| super::pack::NodeSpec { host: n.host.clone(), roles: n.roles.clone(), fields: n.fields.clone() }).collect::<Vec<_>>());
        assert!(problems.is_empty(), "{id} / {layout_id}：{problems:?}");
        let events: Arc<Mutex<Vec<Event>>> = Default::default();
        let (ev, l) = (events.clone(), link.clone());
        let run = Run {
            pack: pack.clone(),
            nodes,
            params,
            force: false,
            connector: Arc::new(move |_| {
                let l = l.clone();
                async move { Ok(l) }.boxed()
            }),
            cancel: CancellationToken::new(),
            emit: Arc::new(move |e| ev.lock().unwrap().push(e)),
            collected: Default::default(),
            sudos: Default::default(),
        };
        let result = run.run_command("reconfigure").await;
        let lines: Vec<String> = events.lock().unwrap().iter().filter_map(|e| if let Event::Line { step, text, .. } = e { Some(format!("[{step}] {text}")) } else { None }).collect();
        result.unwrap_or_else(|e| panic!("{id}（{layout_id}）的「更新配置」没有跑通：{e}\n{}", lines.join("\n")));

        // 每一步都做了（带 VIP 的两步因为没填 VIP 被跳过，也算完成）
        let ends: Vec<(String, bool)> = events.lock().unwrap().iter().filter_map(|e| if let Event::StepEnd { step, ok, .. } = e { Some((step.clone(), *ok)) } else { None }).collect();
        let want: Vec<&str> = pack.command("reconfigure").unwrap().steps.iter().map(String::as_str).collect();
        assert_eq!(ends.iter().map(|(s, _)| s.as_str()).collect::<Vec<_>>(), want, "{id}");
        assert!(ends.iter().all(|(_, ok)| *ok), "{id}: {ends:?}");
        // 被跳过的步骤只报一次结束，并带着「已跳过」的说明（曾经报两次，第二次把说明冲掉了）
        if !["kafka", "rocketmq", "redis", "mysql", "minio"].contains(&id) {
            let skipped: Vec<Option<String>> = events.lock().unwrap().iter().filter_map(|e| if let Event::StepEnd { step, message, .. } = e { (step == "vip-check").then(|| message.clone()) } else { None }).collect();
            assert_eq!(skipped, [Some("这次的参数用不到这一步，已跳过".to_string())], "{id}");
        }
        // 配置落到了部署目录，暂存目录已经清掉
        for f in files {
            assert!(base.join(f).is_file(), "{id}：部署目录里没有 {f}\n{}", lines.join("\n"));
        }
        assert!(!base.join(".incoming").exists() && !base.join("n1/.incoming").exists(), "{id}：暂存目录没有清掉");
        // 送给界面的输出里没有密码
        assert!(!lines.iter().any(|l| l.contains(&secret)), "{id}：输出里出现了密码");
        match id {
            "clickhouse" if layout_id == "local" => {
                let read = |rel: &str| std::fs::read_to_string(base.join(rel)).unwrap_or_else(|e| panic!("{rel}：{e}"));
                // 集群配置里是四个节点的内部地址：两个副本、三个 Keeper
                let cluster: String = std::fs::read_dir(base.join("n2/clickhouse/config.d")).unwrap().flatten().map(|e| std::fs::read_to_string(e.path()).unwrap()).collect();
                for want in ["<replica><host>172.30.71.11</host>", "<replica><host>172.30.71.12</host>", "<node><host>172.30.71.13</host>"] {
                    assert!(cluster.contains(want), "缺 {want}：\n{cluster}");
                }
                assert!(!cluster.contains("10.0.0.11"), "配置里不该出现服务器自己的地址");
                // 入口把两个副本都挂在后面
                let ha = read("n4/haproxy/haproxy.cfg");
                assert!(ha.contains("172.30.71.11:") && ha.contains("172.30.71.12:"), "{ha}");
                // 16GB、8 核，两个 ClickHouse 平分：每个按 8GB、4 核算
                assert_eq!(std::fs::read_to_string(base.join("n1/.hardware")).unwrap().trim(), "4 8192");
                // Keeper 节点不受 ClickHouse 个数影响的那部分照常；只有 Keeper 的节点没有 clickhouse 目录
                assert!(!base.join("n3/clickhouse").exists() && !base.join("n4/keeper").exists());

                // compose：每个节点一个只占地址的 net 容器，其余容器和它共用网络；容器名带节点的后缀
                let c1 = read("n1/docker-compose.yml");
                for want in [
                    "name: clickhouse-ck_cluster-1\n",
                    "  network_mode: \"service:net\"\n  depends_on: [net]\n",
                    "  net:\n    image: ${KEEPER_IMAGE}\n    container_name: clickhouse-net-1\n",
                    "        ipv4_address: 172.30.71.11\n",
                    "    container_name: ch-keeper-1\n",
                    "    container_name: ch-server-1\n",
                    "networks:\n  cluster:\n    external: true\n    name: qimen-172-30-71\n",
                ] {
                    assert!(c1.contains(want), "n1 的 compose 里缺 {want:?}：\n{c1}");
                }
                assert!(!c1.contains("network_mode: host") && !c1.contains("ports:"), "数据节点不对外开端口：\n{c1}");
                // 只有入口节点把端口映射到服务器上
                let c4 = read("n4/docker-compose.yml");
                assert!(c4.contains("    container_name: ch-haproxy-4\n") && c4.contains("        ipv4_address: 172.30.71.14\n"), "{c4}");
                assert!(c4.contains("    ports:\n      - \"8123:8123\"\n      - \"9000:9000\"\n      - \"8405:8405\"\n"), "{c4}");
                assert!(lines.iter().any(|l| l.contains("节点 172.30.71.14：容器名加后缀 -4；对外的端口（服务器端口:节点端口）：8123:8123 9000:9000 8405:8405")), "{lines:?}");
                assert!(lines.iter().any(|l| l.contains("节点 172.30.71.13：容器名加后缀 -3；不对外开端口")), "{lines:?}");
            }
            // ---- 四个包的单机集群：各节点的配置里是内部地址，compose 改成了共用网络，只有入口对外 ----
            _ if layout_id == "local" && ["emqx", "rabbitmq", "rocketmq", "kafka"].contains(&id) => {
                let read = |rel: &str| std::fs::read_to_string(base.join(rel)).unwrap_or_else(|e| panic!("{id} {rel}：{e}"));
                let net = match id {
                    "emqx" => "172.30.72",
                    "kafka" => "172.30.73",
                    "rocketmq" => "172.30.74",
                    _ => "172.30.75",
                };
                // 每个节点的 compose：共用网络、容器名带后缀、项目名带序号且只有一个
                let last = layout.nodes.len();
                for k in 1..=last {
                    let c = read(&format!("n{k}/docker-compose.yml"));
                    assert!(c.contains("  network_mode: \"service:net\"\n  depends_on: [net]\n") && !c.contains("network_mode: host"), "{id} n{k}：\n{c}");
                    assert!(c.contains(&format!("        ipv4_address: {net}.1{k}\n")) && c.contains(&format!("    name: qimen-{}\n", net.replace('.', "-"))), "{id} n{k}：\n{c}");
                    assert_eq!(c.lines().filter(|l| l.starts_with("name: ")).count(), 1, "{id} n{k}：项目名只能有一个\n{c}");
                    assert!(c.lines().any(|l| l.starts_with("name: ") && l.ends_with(&format!("-{k}"))), "{id} n{k}：\n{c}");
                    for l in c.lines().filter(|l| l.trim_start().starts_with("container_name: ")) {
                        assert!(l.ends_with(&format!("-{k}")), "{id} n{k} 的容器名没有带后缀：{l}");
                    }
                }
                let ports_of = |k: usize| -> Vec<String> {
                    let c = read(&format!("n{k}/docker-compose.yml"));
                    c.lines().filter_map(|l| l.trim().strip_prefix("- \"").and_then(|x| x.strip_suffix('"')).filter(|x| x.split(':').all(|p| p.parse::<u16>().is_ok())).map(str::to_string)).collect()
                };
                match id {
                    "emqx" => {
                        // 三个节点互为种子，节点名用内部地址；16GB / 8 核三个节点平分
                        let conf = read("n2/emqx/emqx.conf");
                        assert!(conf.contains("name = \"emqx@172.30.72.12\"") && conf.contains("emqx@172.30.72.11") && conf.contains("emqx@172.30.72.13"), "{}", &conf[..600.min(conf.len())]);
                        assert!(conf.contains("（2核 5GB，"), "硬件应该按 3 个节点平分：{}", &conf[..300.min(conf.len())]);
                        let ha = read("n4/haproxy/haproxy.cfg");
                        for ip in ["172.30.72.11", "172.30.72.12", "172.30.72.13"] {
                            assert!(ha.contains(ip), "入口的后端里缺 {ip}");
                        }
                        // 对外只有入口：MQTT、WebSocket、管理界面、状态页
                        assert_eq!(ports_of(4), ["1883:1883", "8083:8083", "18083:18083", "8405:8405"]);
                        assert!((1..=3).all(|k| ports_of(k).is_empty()));
                    }
                    "rabbitmq" => {
                        let conf = read("n3/rabbitmq/rabbitmq.conf");
                        for (i, ip) in ["172.30.75.11", "172.30.75.12", "172.30.75.13"].iter().enumerate() {
                            assert!(conf.contains(&format!("cluster_formation.classic_config.nodes.{} = rabbit@{ip}", i + 1)), "{conf}");
                        }
                        // 三个节点：仲裁队列 3 副本；内存告警线按 16GB ÷ 3 的 60% 算
                        assert!(conf.contains("target_group_size = 3") && conf.contains("vm_memory_high_watermark.absolute = 3276MB"), "{conf}");
                        // 三个节点算出来的账号定义文件完全一样（盐是从 Cookie 和密码派生的）
                        assert_eq!(read("n1/rabbitmq/definitions.json"), read("n3/rabbitmq/definitions.json"));
                        // 每个节点的 Cookie 在各自的数据目录里
                        for k in 1..=3 {
                            assert_eq!(std::fs::read_to_string(data.join(format!("n{k}/data/.erlang.cookie"))).unwrap(), *input.get("ERLANG_COOKIE").unwrap());
                        }
                        assert_eq!(ports_of(4), ["5672:5672", "15672:15672", "8405:8405"]);
                        assert!((1..=3).all(|k| ports_of(k).is_empty()));
                    }
                    "rocketmq" => {
                        let b1 = read("n1/rocketmq/broker.conf");
                        let b2 = read("n2/rocketmq/broker.conf");
                        // 两个 broker 同一个组，各用各的内部地址；三个 NameServer 都认识
                        assert!(b1.contains("brokerName=broker-a") && b2.contains("brokerName=broker-a") && b1.contains("brokerIP1=172.30.74.11") && b2.contains("brokerIP1=172.30.74.12"), "{b1}");
                        assert!(b1.contains("namesrvAddr=172.30.74.11:9876;172.30.74.12:9876;172.30.74.13:9876"), "{b1}");
                        // 16GB 两个 broker 平分：每个按 8GB 算，堆取下限 2048
                        assert!(b1.contains("堆 2048MB）"), "{b1}");
                        assert!(!base.join("n3/rocketmq/broker.conf").exists());
                        // 对外只有 Proxy 和管理界面（都在第 3 个节点上）
                        assert_eq!(ports_of(3), ["8081:8081", "8082:8082", "8180:8180"]);
                        assert!(ports_of(1).is_empty() && ports_of(2).is_empty());
                    }
                    _ => {
                        for k in 1..=3usize {
                            let conf = read(&format!("n{k}/kafka/server.properties"));
                            let ext = 19091 + k;
                            // 集群内用内部地址；另有一个给外面客户端的监听，通告的是服务器的地址和这个 broker 自己的对外端口
                            assert!(conf.contains(&format!("node.id={k}\n")) && conf.contains("controller.quorum.voters=1@172.30.73.11:9093,2@172.30.73.12:9093,3@172.30.73.13:9093"), "{conf}");
                            assert!(conf.contains(&format!("listeners=BROKER://0.0.0.0:9092,CONTROLLER://0.0.0.0:9093,EXTERNAL://0.0.0.0:{ext}\n")), "{conf}");
                            assert!(conf.contains(&format!("advertised.listeners=BROKER://172.30.73.1{k}:9092,EXTERNAL://10.0.0.11:{ext}\n")), "{conf}");
                            assert!(conf.contains("listener.security.protocol.map=BROKER:SASL_PLAINTEXT,CONTROLLER:SASL_PLAINTEXT,EXTERNAL:SASL_PLAINTEXT\n"), "{conf}");
                            assert!(conf.contains("listener.name.external.sasl.enabled.mechanisms=SCRAM-SHA-512\n") && conf.contains("listener.name.external.scram-sha-512.sasl.jaas.config="), "{conf}");
                            // 三个 broker：副本数 3；16GB 三个平分
                            assert!(conf.contains("default.replication.factor=3"), "{conf}");
                            // 每个 broker 只把自己的对外端口映射出来；第 3 个节点多一个管理界面
                            assert_eq!(ports_of(k), if k == 3 { vec![format!("{ext}:{ext}"), "8080:8080".to_string()] } else { vec![format!("{ext}:{ext}")] });
                        }
                    }
                }
            }
            "emqx" => {
                let conf = std::fs::read_to_string(base.join("emqx/emqx.conf")).unwrap();
                // 采集到的硬件（8 核 16GB）真的传到了渲染：连接上限按它算出来
                assert!(conf.contains("name = \"emqx@10.0.0.11\"") && conf.contains("（8核 16GB，单节点连接上限 419000）"), "{}", &conf[..300.min(conf.len())]);
                assert!(conf.contains(&format!("default_password = \"{secret}\"")));
                assert!(conf.contains("static.seeds = [\"emqx@10.0.0.11\"]"));
                // 没有入口节点：没有 haproxy，也没有端口池监听
                assert!(!base.join("haproxy").exists() && !conf.contains("listeners.tcp.lb0"));
                assert!(lines.iter().any(|l| l.contains("校验通过：EMQX 1 台（core 1），入口 0 台；种子节点 10.0.0.11")), "{lines:?}");
            }
            "mysql" if layout_id == "single" => {
                // 单节点是 Docker 里的一个实例：my.cnf、compose 文件、root 密码文件都在 <数据目录>/docker-3306 下
                let dir = data.join("docker-3306");
                let conf = std::fs::read_to_string(dir.join("conf/my.cnf")).unwrap();
                // 16GB 的机器、没填内存：按一半（8192MB）算，缓冲池 65% 再按 5 个池对齐
                assert!(conf.contains("port = 3306") && conf.contains("innodb_buffer_pool_size = 5120M") && conf.contains("mysqlx = OFF"), "{conf}");
                assert!(!conf.contains(&secret), "my.cnf 里不该有密码");
                let compose = std::fs::read_to_string(dir.join("docker-compose.yml")).unwrap();
                assert!(compose.contains("container_name: mysql-3306") && compose.contains("image: \"mysql:8.4\"") && !compose.contains(&secret), "{compose}");
                // root 密码只在这个文件里，别人读不了
                assert_eq!(std::fs::read_to_string(dir.join("secrets/root-password")).unwrap().trim(), secret);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(std::fs::metadata(dir.join("secrets/root-password")).unwrap().permissions().mode() & 0o777, 0o400);
                    assert_eq!(std::fs::metadata(dir.join("secrets")).unwrap().permissions().mode() & 0o777, 0o700);
                }
                // 集群那一套（安装包 + systemd）的步骤在单节点下一步都不做
                assert!(!data.join("3306").exists(), "单节点不该再生成安装包版的实例目录");
            }
            "mysql" => {
                // 服务器清单里的「实例端口」变成了两个实例；16GB、本机还有 Router：（16384 - 1638 - 512）÷ 2
                // 单节点：一个实例独占内存（16384 - 1638 系统预留 - 512 给同机的 Router）；单机集群：三个实例平分
                let (port, count, mem, sid) = if layout_id == "single" { ("3306", 1, 14234, "11307") } else { ("3307", 3, 4744, "11308") };
                let conf = std::fs::read_to_string(data.join(port).join("my.cnf.new")).unwrap();
                assert!(conf.contains(&format!("port = {port}")) && conf.contains("report_host = 10.0.0.11") && conf.contains(&format!("本机实例数 {count}，本实例分配: 内存 {mem} MB")), "{}", &conf[..900.min(conf.len())]);
                // server_id 由地址和端口算出：(0×256 + 11)×1000 + 端口后三位 + 1
                assert!(conf.lines().any(|l| l.replace(' ', "") == format!("server_id={sid}")), "{conf}");
                assert_eq!(data.join("3307").exists(), layout_id == "local", "单节点只有一个实例");
                assert!(!conf.contains(&secret), "my.cnf 里不该有密码");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(std::fs::metadata(data.join(port).join("my.cnf.new")).unwrap().permissions().mode() & 0o777, 0o640);
                }
                assert!(lines.iter().any(|l| l.contains(&format!("校验通过：数据库实例 {count} 个（1 台服务器），Router 1 台，VIP 未配置；初始主节点 10.0.0.11:3306"))), "{lines:?}");
                assert!(lines.iter().any(|l| l.contains("实例 3306 还没有安装")), "{lines:?}");
            }
            "redis" if layout_id == "single" => {
                // 单机版：一个实例，配置里没有任何 Cluster 的东西；内存上限是 16GB × 0.6（不用和别的实例分）
                let topo = std::fs::read_to_string(data.join("topology.txt")).unwrap();
                assert_eq!(topo.lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>(), ["0 master 10.0.0.11 7000"]);
                let conf = std::fs::read_to_string(data.join("7000/conf/redis.conf")).unwrap();
                assert!(conf.contains("port 7000") && conf.contains("maxmemory 9830mb") && conf.contains(&format!("requirepass \"{secret}\"")), "{conf}");
                assert!(!conf.lines().any(|l| l.starts_with("cluster-")), "单机版不该有 Cluster 的配置：{conf}");
                assert!(!data.join("7001").exists());
                assert!(lines.iter().any(|l| l.contains("单机版 Redis（不是 Cluster）")), "{lines:?}");
            }
            "redis" => {
                // 「读取已有拓扑」采集到的结果真的传到了「规划」：3 主 3 从全在这一台上，端口 7000～7005
                let topo = std::fs::read_to_string(data.join("topology.txt")).unwrap();
                assert_eq!(topo.lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>(), ["0 master 10.0.0.11 7000", "1 master 10.0.0.11 7001", "2 master 10.0.0.11 7002", "0 replica 10.0.0.11 7003", "1 replica 10.0.0.11 7004", "2 replica 10.0.0.11 7005"]);
                let conf = std::fs::read_to_string(data.join("7003/conf/redis.conf")).unwrap();
                assert!(conf.contains("bind 10.0.0.11 127.0.0.1") && conf.contains("port 7003") && conf.contains("cluster-enabled yes"), "{}", &conf[..400.min(conf.len())]);
                // 16GB × 0.6 ÷ 6 个实例
                assert!(conf.contains("maxmemory 1638mb") && conf.contains(&format!("requirepass \"{secret}\"")), "{conf}");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(std::fs::metadata(data.join("7003/conf/redis.conf")).unwrap().permissions().mode() & 0o777, 0o600);
                }
                assert!(lines.iter().any(|l| l.contains("7005: 已生成 redis.conf")), "{lines:?}");
            }
            "rabbitmq" => {
                let conf = std::fs::read_to_string(base.join("rabbitmq/rabbitmq.conf")).unwrap();
                assert!(conf.contains("cluster_formation.classic_config.nodes.1 = rabbit@10.0.0.11") && conf.contains("cluster_partition_handling = pause_minority"), "{}", &conf[..400.min(conf.len())]);
                // 单节点：仲裁队列副本数自动降为 1；16GB 的 60%
                assert!(conf.contains("target_group_size = 1") && conf.contains("vm_memory_high_watermark.absolute = 9830MB"), "{conf}");
                let defs = std::fs::read_to_string(base.join("rabbitmq/definitions.json")).unwrap();
                let v: serde_json::Value = serde_json::from_str(&defs).unwrap_or_else(|e| panic!("账号定义文件不是合法的 JSON：{e}\n{defs}"));
                assert_eq!(v["users"].as_array().unwrap().len(), 3);
                assert!(!defs.contains(&secret), "账号定义文件里不该有明文密码");
                // 节点间 Cookie 写到了数据目录，内容就是参数里的值，权限 400
                let cookie_path = data.join("data/.erlang.cookie");
                assert_eq!(std::fs::read_to_string(&cookie_path).unwrap(), *input.get("ERLANG_COOKIE").unwrap());
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(std::fs::metadata(&cookie_path).unwrap().permissions().mode() & 0o777, 0o400);
                }
                assert!(!lines.iter().any(|l| l.contains(input.get("ERLANG_COOKIE").unwrap().as_str())), "输出里出现了节点间 Cookie");
                assert!(lines.iter().any(|l| l.contains("校验通过：rabbit 1 台，入口 0 台；仲裁队列副本数 1")), "{lines:?}");
            }
            "rocketmq" => {
                let conf = std::fs::read_to_string(base.join("rocketmq/broker.conf")).unwrap();
                assert!(conf.contains("brokerName=broker-a") && conf.contains("brokerIP1=10.0.0.11") && conf.contains("namesrvAddr=10.0.0.11:9876"), "{}", &conf[..400.min(conf.len())]);
                assert!(conf.contains("controllerAddr=10.0.0.11:9878") && conf.contains("enableControllerMode=true"));
                // 8 核 16GB：broker 堆 = 内存的 25%
                assert!(conf.contains("（8核 / 堆 4096MB）"), "{conf}");
                assert!(conf.contains(&format!("initAuthenticationUser={{\"username\":\"rocketmq\",\"password\":\"{secret}\"}}")));
                let ns = std::fs::read_to_string(base.join("rocketmq/namesrv.conf")).unwrap();
                assert!(ns.contains("controllerDLegerPeers=n0-10.0.0.11:9878") && ns.contains("controllerDLegerSelfId=n0"), "{ns}");
                let compose = std::fs::read_to_string(base.join("docker-compose.yml")).unwrap();
                for svc in ["  namesrv:", "  broker:", "  proxy:", "  dashboard:"] {
                    assert!(compose.contains(svc), "compose 里没有 {svc}");
                }
                assert!(lines.iter().any(|l| l.contains("校验通过：namesrv 1 台，broker 1 台（组：broker-a×1），grpc 1 台，dashboard 1 台")), "{lines:?}");
                let calls = std::fs::read_to_string(&calls).unwrap();
                assert!(calls.contains("chown -R 3000:3000") && calls.contains("chown -R 0:0"), "{calls}");
            }
            "kafka" => {
                let conf = std::fs::read_to_string(base.join("kafka/server.properties")).unwrap();
                let cid = input.get("CLUSTER_ID").unwrap();
                assert!(conf.contains("process.roles=broker,controller") && conf.contains("node.id=1") && !conf.contains("broker.rack="), "{}", &conf[..400.min(conf.len())]);
                assert!(conf.contains("controller.quorum.voters=1@10.0.0.11:9093") && conf.contains("default.replication.factor=1"));
                // 8 核 16GB：broker 堆 4096 + controller 堆 1638
                assert!(conf.contains("（8核 / 堆 5734MB）"), "{conf}");
                let start = std::fs::read_to_string(base.join("kafka/start.sh")).unwrap();
                assert!(start.contains(&format!("format --ignore-formatted -t {cid} ")) && start.contains(&format!("name=admin,password={secret}")), "{start}");
                assert_eq!(std::fs::read(base.join("kafka/jmx_prometheus_javaagent.jar")).unwrap(), b"fake-jar");
                let compose = std::fs::read_to_string(base.join("docker-compose.yml")).unwrap();
                assert!(compose.contains("  kafka:") && compose.contains("  kafka-ui:") && compose.contains("-javaagent:/etc/kafka/mq/jmx_prometheus_javaagent.jar=7071"));
                assert!(lines.iter().any(|l| l.contains("校验通过：controller 1 台，broker 1 台，ui 1 台；副本数 1")), "{lines:?}");
                assert!(lines.iter().any(|l| l.contains("不用下载")), "{lines:?}");
            }
            "minio" => {
                // 管理员密码只在 minio.env 里；compose 文件、硬盘列表、入口的配置里都没有
                let env_at = if layout_id == "single" { "minio/minio.env" } else { "n1/minio/minio.env" };
                let env = std::fs::read_to_string(base.join(env_at)).unwrap();
                assert!(env.contains("MINIO_ROOT_USER=minioadmin") && env.contains(&format!("MINIO_ROOT_PASSWORD={secret}")), "{env}");
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    assert_eq!(std::fs::metadata(base.join(env_at)).unwrap().permissions().mode() & 0o777, 0o600);
                }
                if layout_id == "single" {
                    // 单机：硬盘就是本机的目录，不带地址
                    assert_eq!(std::fs::read_to_string(base.join("minio/endpoints.txt")).unwrap(), "/data1\n");
                    let compose = std::fs::read_to_string(base.join("docker-compose.yml")).unwrap();
                    assert!(compose.contains("command: [\"server\", \"--address\", \":9002\", \"--console-address\", \":9001\", \"/data1\"]") && !compose.contains("haproxy") && !compose.contains(&secret), "{compose}");
                    assert!(lines.iter().any(|l| l.contains("校验通过：MinIO 单机（1 台，1 块盘），入口 0 台")), "{lines:?}");
                } else {
                    // 单机集群：四个节点各自算出来的硬盘列表一模一样，写的是内部网段里的地址
                    let want = "http://172.30.76.11:9002/data1\nhttp://172.30.76.12:9002/data1\nhttp://172.30.76.13:9002/data1\nhttp://172.30.76.14:9002/data1\n";
                    for n in ["n1", "n2", "n3", "n4"] {
                        assert_eq!(std::fs::read_to_string(base.join(n).join("minio/endpoints.txt")).unwrap(), want, "{n}");
                    }
                    let c1 = std::fs::read_to_string(base.join("n1/docker-compose.yml")).unwrap();
                    assert!(c1.contains("container_name: minio-1") && c1.contains("network_mode: \"service:net\"") && c1.contains("ipv4_address: 172.30.76.11") && !c1.contains("ports:"), "{c1}");
                    // 入口：只有它把端口映射到服务器上，后面挂着四个节点
                    let c5 = std::fs::read_to_string(base.join("n5/docker-compose.yml")).unwrap();
                    assert!(c5.contains("container_name: minio-haproxy-5") && c5.contains("- \"9002:9002\"") && c5.contains("- \"9001:9001\"") && !c5.contains("  minio:"), "{c5}");
                    assert!(!base.join("n5/minio").exists(), "入口节点不该有 MinIO 的配置");
                    let ha = std::fs::read_to_string(base.join("n5/haproxy/haproxy.cfg")).unwrap();
                    for n in 1..=4 {
                        assert!(ha.contains(&format!("server minio{n} 172.30.76.1{n}:9002 check")) && ha.contains(&format!("server minio{n} 172.30.76.1{n}:9001 check port 9002")), "{ha}");
                    }
                    assert!(!ha.contains(&secret), "入口的配置里不该有管理员密码");
                    assert!(lines.iter().any(|l| l.contains("校验通过：MinIO 4 台 × 每台 1 块盘 = 4 块，入口 1 台")), "{lines:?}");
                }
            }
            _ => {
                let macros = std::fs::read_to_string(base.join("clickhouse/config.d/macros.xml")).unwrap();
                assert!(macros.contains("<shard>1</shard>") && macros.contains("<replica>s1r1</replica>"), "{macros}");
                let perf = std::fs::read_to_string(base.join("clickhouse/config.d/performance.xml")).unwrap();
                assert!(perf.contains("8 核 / 16384 MB"), "{perf}");
                assert!(std::fs::read_to_string(&calls).unwrap().contains("chown -R 101:101"));
            }
        }
    }
}

// ---------------- 从「保存的部署」到「跑完一条命令」 ----------------

use std::collections::BTreeMap as Map;

use super::{DeployManager, RunRequest};
use crate::commands::AppState;
use crate::model::{ConnectionInput, ConnectionKind, DriverMode, Env as ConnEnv};
use crate::secret::testing::MemorySource;
use crate::ssh::client::AuthSpec;
use crate::ssh::itest::Env as SshEnv;
use crate::store::deploy::DeployNode;
use crate::store::{DeploymentInput, Store};

struct Stack {
    server: Sshd,
    _dirs: tempfile::TempDir,
    work: tempfile::TempDir,
    state: AppState,
    mgr: DeployManager,
    ssh_env: SshEnv,
    asker: Arc<ScriptedAsker>,
    events: Arc<Mutex<Vec<Event>>>,
    conns: Vec<String>,
}

fn key_path() -> String {
    match key_auth("ed25519_plain", None) {
        AuthSpec::Key { path, .. } => path,
        _ => unreachable!(),
    }
}

fn ssh_conn(state: &AppState, name: &str, port: u16) -> String {
    let input = ConnectionInput {
        group_id: None,
        kind: ConnectionKind::Ssh,
        name: name.into(),
        host: "127.0.0.1".into(),
        port: Some(port),
        username: std::env::var("USER").unwrap(),
        env: ConnEnv::Local,
        driver_mode: DriverMode::Native,
        tunnel_id: None,
        options: serde_json::json!({ "auth": "key", "privateKeyPath": key_path() }),
        deploy_project: None,
    };
    state.store().unwrap().create_connection(&input).unwrap().id
}

fn stack() -> Stack {
    stack_on(sshd("", "ed25519"))
}

fn stack_on(server: Sshd) -> Stack {
    let dirs = tempfile::tempdir().unwrap();
    // 用户包目录里放测试包（密码改成自动生成）
    let pack_dir = dirs.path().join("packs/itest");
    std::fs::create_dir_all(&pack_dir).unwrap();
    let toml = PACK.replacen("type = \"password\"\nrequired = true", "type = \"password\"\ngenerate = \"password:20\"", 1);
    assert_ne!(toml, PACK);
    std::fs::write(pack_dir.join("pack.toml"), toml).unwrap();
    for (rel, body) in FILES {
        let p = pack_dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    let state = AppState::new(Store::open_in_memory().unwrap(), Box::new(MemorySource::default()));
    let conns = ["node-1", "node-2", "node-3"].iter().map(|n| ssh_conn(&state, n, server.port)).collect();
    Stack {
        mgr: DeployManager::new(dirs.path().join("packs-builtin"), dirs.path().join("packs")).with_history(dirs.path().join("deploy-runs")),
        server,
        _dirs: dirs,
        work: tempfile::tempdir().unwrap(),
        state,
        ssh_env: env(),
        asker: Arc::new(ScriptedAsker::new(vec![accept(true)])),
        events: Default::default(),
        conns,
    }
}

impl Stack {
    fn input(&self, name: &str) -> DeploymentInput {
        let nodes = self
            .conns
            .iter()
            .enumerate()
            .map(|(i, c)| DeployNode {
                conn_id: c.clone(),
                // 三条连接其实是同一台机器，用「集群内地址」把它们区分开
                address: Some(format!("n{}", i + 1)),
                public_address: None,
                roles: if i == 1 { vec!["data".into(), "proxy".into()] } else { vec!["data".into()] },
                fields: [("shard".to_string(), if i == 2 { "2" } else { "1" }.to_string())].into(),
            })
            .collect();
        DeploymentInput { name: name.into(), project: "默认".into(), pack_id: "itest".into(), params: [("WORK".to_string(), self.work.path().to_str().unwrap().to_string())].into(), nodes, prod: false, layout: "cluster".into() }
    }

    fn request(&self, deploy_id: &str, run_id: &str, command: &str, confirmed: bool) -> RunRequest {
        RunRequest { deploy_id: deploy_id.into(), run_id: run_id.into(), command: command.into(), params: Map::new(), force: false, confirmed }
    }

    fn emit(&self) -> super::runner::Emit {
        let events = self.events.clone();
        Arc::new(move |e| events.lock().unwrap().push(e))
    }

    /// 和正式的 `run` 一样，只是把节点改成「不用 sudo」：本机 sshd 以当前用户运行，不是 root
    async fn run(&self, req: RunRequest) -> Result<(), AppError> {
        self.events.lock().unwrap().clear();
        let mut prepared = super::prepare(&self.state, &self.mgr, &req.deploy_id, Some(&req.command), &req.params)?;
        for n in &mut prepared.nodes {
            n.sudo = false;
        }
        super::execute(&self.mgr, self.ssh_env.kh.clone(), self.asker.clone(), prepared, &req, self.emit()).await
    }

    fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }

    /// 这个部署留下的执行记录（从新到旧）：（执行 ID，结果）
    fn history(&self, deploy_id: &str) -> Vec<(String, super::history::Status)> {
        super::history::list(self.mgr.history_dir().unwrap(), deploy_id, None).unwrap().into_iter().map(|r| (r.run_id, r.status)).collect()
    }

    fn step_ends(&self) -> Vec<(String, bool)> {
        self.events().into_iter().filter_map(|e| if let Event::StepEnd { step, ok, .. } = e { Some((step, ok)) } else { None }).collect()
    }

    fn secret(&self, deploy_id: &str, key: &str) -> Option<String> {
        let vault = self.state.vault().unwrap();
        self.state.store().unwrap().get_deploy_secret(&vault, deploy_id, key).unwrap().map(|z| z.to_string())
    }
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn a_saved_deployment_installs_end_to_end() {
    let s = stack();
    let none = Map::new();

    // 保存：密码自动生成一次，之后再保存不会变；自己填的优先
    let d = super::save(&s.state, &s.mgr, None, s.input("测试集群"), &none).unwrap();
    assert_eq!(d.secret_keys, ["ADMIN_PASSWORD"]);
    let generated = s.secret(&d.id, "ADMIN_PASSWORD").unwrap();
    assert_eq!(generated.len(), 20);
    let d = super::save(&s.state, &s.mgr, Some(&d.id), s.input("测试集群"), &none).unwrap();
    assert_eq!(s.secret(&d.id, "ADMIN_PASSWORD").unwrap(), generated);
    // 保存的结果里没有密码的值
    assert!(!serde_json::to_string(&d).unwrap().contains(&generated));

    // 保存时的校验：问题一次说全
    let mut bad = s.input("坏的");
    bad.params.insert("NOPE".into(), "1".into());
    bad.params.insert("ADMIN_PASSWORD".into(), "plain".into());
    bad.nodes[0].roles.push("ghost".into());
    bad.nodes.push(bad.nodes[1].clone());
    let e = super::save(&s.state, &s.mgr, None, bad, &none).unwrap_err().to_string();
    // 包不认识的参数（老部署里留下的）不报错，存的时候丢掉；其余的问题照样一次说全
    for want in ["「密码」是密码，不能当普通参数保存", "没有角色 ghost", "同一台服务器选了两次"] {
        assert!(e.contains(want), "{e}\n应包含：{want}");
    }
    let mut gone = s.input("少了连接");
    gone.nodes[0].conn_id = "deleted".into();
    assert!(super::save(&s.state, &s.mgr, None, gone, &none).unwrap_err().to_string().contains("已经被删除"));
    let mut wrong_pack = s.input("没有这个包");
    wrong_pack.pack_id = "nope".into();
    assert!(super::save(&s.state, &s.mgr, None, wrong_pack, &none).is_err());

    // 安装：先连接全部节点，再按清单一步步做
    s.run(s.request(&d.id, "run-1", "install", false)).await.unwrap();
    assert_eq!(s.step_ends(), [("connect", true), ("push", true), ("start", true), ("wait", true), ("proxy", true)].map(|(a, b)| (a.to_string(), b)));
    let work = s.work.path();
    assert_eq!(std::fs::read_to_string(work.join("n3/nodes")).unwrap(), "n1 22 data 1\nn2 22 data,proxy 1\nn3 22 data 2\n".replace(" 22 ", &format!(" {} ", s.server.port)));
    assert!(work.join("n1/ready").exists() && work.join("shared/hello.txt").exists());
    // 节点事件用的是连接 ID；脚本打印出来的密码已经打码
    assert!(s.events().iter().any(|e| matches!(e, Event::Node { step, node, state: NodeState::Ok, .. } if step == "connect" && *node == s.conns[2])));
    let lines: Vec<String> = s.events().into_iter().filter_map(|e| if let Event::Line { text, .. } = e { Some(text) } else { None }).collect();
    assert!(lines.iter().any(|l| l == "login with ******"), "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains(&generated)));
    // 只问了一次主机指纹（三条连接是同一台机器）
    assert_eq!(s.asker.asked.lock().unwrap().len(), 1);

    // 执行记录：这次执行落了盘，读回来和界面收到的事件一模一样；文件里没有密码
    use super::history::Status;
    let runs_dir = s.mgr.history_dir().unwrap().to_path_buf();
    let recs = super::history::list(&runs_dir, &d.id, None).unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!((recs[0].run_id.as_str(), recs[0].command.as_str(), recs[0].label.as_str(), recs[0].deployment.as_str(), recs[0].status), ("run-1", "install", "安装", "测试集群", Status::Ok));
    assert_eq!(recs[0].nodes.iter().map(|n| (n.name.as_str(), n.host.as_str())).collect::<Vec<_>>(), [("node-1", "n1"), ("node-2", "n2"), ("node-3", "n3")]);
    let log = super::history::read(&runs_dir, &d.id, "run-1").unwrap();
    assert_eq!(log.events, s.events());
    let on_disk = std::fs::read_to_string(&recs[0].path).unwrap();
    assert!(on_disk.contains("login with ******") && !on_disk.contains(&generated), "记录文件里不该有密码");

    // 改了密码再跑：节点拿到的是新密码
    super::save(&s.state, &s.mgr, Some(&d.id), s.input("测试集群"), &[("ADMIN_PASSWORD".to_string(), "My-Own-Passw0rd".to_string())].into()).unwrap();
    assert_eq!(s.secret(&d.id, "ADMIN_PASSWORD").unwrap(), "My-Own-Passw0rd");

    // 危险命令：没确认时不执行，并把部署名和台数告诉用户；生产环境有醒目前缀
    let ask = |prod: bool| {
        let mut input = s.input("测试集群");
        input.prod = prod;
        super::save(&s.state, &s.mgr, Some(&d.id), input, &none).unwrap();
        super::run(&s.state, &s.mgr, s.ssh_env.kh.clone(), s.asker.clone(), s.request(&d.id, "run-2", "restart", false), s.emit())
    };
    s.events.lock().unwrap().clear();
    match ask(false).await {
        // 写明是哪几台（只写「3 台」的话，点「继续」之前没法核对）
        Err(AppError::NeedsConfirm(m)) => assert!(m.starts_with("测试集群（3 台服务器：node-1（") && m.contains("@127.0.0.1:") && m.contains("、node-3（") && m.contains("确认执行「滚动重启」"), "{m}"),
        other => panic!("应该要求确认：{other:?}"),
    }
    match ask(true).await {
        Err(AppError::NeedsConfirm(m)) => assert!(m.starts_with("【生产环境】测试集群（3 台服务器：node-1（"), "{m}"),
        other => panic!("应该要求确认：{other:?}"),
    }
    assert!(s.events().is_empty(), "没确认就不该连接任何节点");
    // 没执行的（等确认的）不留记录
    assert_eq!(s.history(&d.id), [("run-1".to_string(), Status::Ok)]);
    s.run(s.request(&d.id, "run-3", "restart", true)).await.unwrap();
    assert_eq!(std::fs::read_to_string(work.join("restart-order")).unwrap(), "n1\nn2\nn3\n");
    assert_eq!(s.history(&d.id), [("run-3".to_string(), Status::Ok), ("run-1".to_string(), Status::Ok)]);

    // 节点清单不合规（少了必填字段、角色台数不够）：执行前就拦下，问题一次列全
    let mut thin = s.input("测试集群");
    thin.nodes.truncate(1);
    thin.nodes[0].fields.clear();
    thin.nodes[0].address = Some("bad host".into());
    super::save(&s.state, &s.mgr, Some(&d.id), thin, &none).unwrap();
    let e = super::prepare(&s.state, &s.mgr, &d.id, None, &none).err().unwrap().to_string();
    assert!(e.contains("地址不能为空，也不能含空白") && e.contains("还没有选节点"), "{e}");
    // 这条命令没有的参数
    super::save(&s.state, &s.mgr, Some(&d.id), s.input("测试集群"), &none).unwrap();
    let e = super::prepare(&s.state, &s.mgr, &d.id, Some("install"), &[("IMAGE".to_string(), "x".to_string())].into()).err().unwrap().to_string();
    assert!(e.contains("这条命令没有参数 IMAGE"), "{e}");
    assert!(super::prepare(&s.state, &s.mgr, &d.id, Some("nope"), &none).is_err());
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn single_node_layout_fills_in_the_node_and_pins_params() {
    let s = stack();
    let none = Map::new();
    // 选「单节点」：只挑一台服务器，角色和字段照包里的预设来——用户在节点上填的不算
    let mut input = s.input("单节点的");
    input.layout = "single".into();
    input.nodes.truncate(1);
    input.nodes[0].roles = vec!["data".into()];
    input.nodes[0].fields = [("shard".to_string(), "9".to_string())].into();
    // 这种方式下固定的参数：用户填了也不存
    input.params.insert("REPLICAS".into(), "5".into());
    let d = super::save(&s.state, &s.mgr, None, input, &none).unwrap();
    assert_eq!(d.layout, "single");
    assert_eq!(d.nodes[0].roles, ["data", "proxy"]);
    assert_eq!(d.nodes[0].fields, [("shard".to_string(), "1".to_string())].into());
    assert!(!d.params.contains_key("REPLICAS"), "{:?}", d.params);

    // 执行时：固定的参数以包里的为准；节点脚本知道这是哪种部署方式
    let prepared = super::prepare(&s.state, &s.mgr, &d.id, Some("install"), &none).unwrap();
    assert!(prepared.params.contains(&("REPLICAS".to_string(), "1".to_string())), "{:?}", prepared.params);
    s.run(s.request(&d.id, "run-1", "install", false)).await.unwrap();
    assert_eq!(s.step_ends().iter().filter(|(_, ok)| *ok).count(), 5);
    assert_eq!(std::fs::read_to_string(s.work.path().join("n1/layout")).unwrap(), "layout=single replicas=1\n");
    assert_eq!(std::fs::read_to_string(s.work.path().join("n1/info")).unwrap(), "shard=1 index=0 roles=data,proxy pack=itest\n");

    // 多了一台：拒绝，并说清楚这种方式只用一台
    let mut two = s.input("单节点的");
    two.layout = "single".into();
    two.nodes.truncate(2);
    let e = super::save(&s.state, &s.mgr, Some(&d.id), two, &none).unwrap_err().to_string();
    assert!(e.contains("「单节点」只用一台服务器，现在选了 2 台"), "{e}");
    // 还没挑服务器也能先存成草稿；这时不能执行，原因说得出来
    let mut draft = s.input("草稿");
    draft.layout = "single".into();
    draft.nodes.clear();
    let draft = super::save(&s.state, &s.mgr, None, draft, &none).unwrap();
    assert!(super::prepare(&s.state, &s.mgr, &draft.id, None, &none).err().unwrap().to_string().contains("还没有选节点"));
    // 包不认的部署方式；建好之后不能改部署方式
    let mut odd = s.input("乱写的");
    odd.layout = "nope".into();
    let e = super::save(&s.state, &s.mgr, None, odd, &none).unwrap_err().to_string();
    assert!(e.contains("不支持部署方式 nope"), "{e}");
    // 只在单机集群下做的步骤：别的方式下整步跳过（脚本没有执行）
    s.run(s.request(&d.id, "run-2", "localcheck", false)).await.unwrap();
    assert!(s.events().iter().any(|e| matches!(e, Event::StepEnd { step, ok: true, message: Some(m) } if step == "local-only" && m.contains("已跳过"))));
    assert!(!s.work.path().join("n1/local").exists());
    let mut moved = s.input("单节点的");
    moved.layout = "cluster".into();
    let e = super::save(&s.state, &s.mgr, Some(&d.id), moved, &none).unwrap_err().to_string();
    assert!(e.contains("不能改部署方式"), "{e}");

    // 多机集群：不固定参数，用户填多少是多少；节点照用户配的来
    let mut many = s.input("多机的");
    many.params.insert("REPLICAS".into(), "5".into());
    let many = super::save(&s.state, &s.mgr, None, many, &none).unwrap();
    assert_eq!((many.layout.as_str(), many.nodes.len(), many.params["REPLICAS"].as_str()), ("cluster", 3, "5"));
    let prepared = super::prepare(&s.state, &s.mgr, &many.id, Some("install"), &none).unwrap();
    assert!(prepared.params.contains(&("REPLICAS".to_string(), "5".to_string())) && prepared.params.contains(&("QIMEN_LAYOUT".to_string(), "cluster".to_string())));
    // 每个节点都带着「Qimen 用什么方式登录它」（服务器准备包的「禁止密码登录」靠它把关）
    // 外网地址没填 = 连接的主机地址（内网地址填的是 n1…，服务之间用它）
    assert!(prepared.nodes.iter().all(|n| n.params == [("QIMEN_NODE_AUTH".to_string(), "key".to_string()), ("QIMEN_PUBLIC_HOST".to_string(), "127.0.0.1".to_string())]), "{:?}", prepared.nodes.iter().map(|n| &n.params).collect::<Vec<_>>());
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn local_cluster_layout_runs_several_nodes_on_one_server() {
    let s = stack();
    let none = Map::new();
    let mut input = s.input("单机集群");
    input.layout = "local".into();
    input.nodes.truncate(1);
    // 外网地址：对外通告（Kafka 给外面的客户端用的监听）用它，节点之间仍用内部地址
    input.nodes[0].public_address = Some("203.0.113.7".into());
    input.params.insert("REPLICAS".into(), "2".into());
    let d = super::save(&s.state, &s.mgr, None, input, &none).unwrap();
    // 存下来的只是「哪台服务器」；角色记的是几个预设节点的并集，字段不存
    assert_eq!((d.nodes.len(), d.nodes[0].roles.clone(), d.nodes[0].fields.len()), (1, vec!["data".to_string(), "proxy".to_string()], 0));

    // 执行前展开成三个节点：都在这一台服务器上，各有各的地址；第一个节点有自己的参数
    let prepared = super::prepare(&s.state, &s.mgr, &d.id, Some("install"), &none).unwrap();
    let conn = s.conns[0].clone();
    assert_eq!(prepared.nodes.iter().map(|n| (n.id.clone(), n.name.clone(), n.host.clone(), n.roles.join(","))).collect::<Vec<_>>(), [
        (format!("{conn}#1"), "node-1 #1".to_string(), "172.30.9.11".to_string(), "data,proxy".to_string()),
        (format!("{conn}#2"), "node-1 #2".to_string(), "172.30.9.12".to_string(), "data".to_string()),
        (format!("{conn}#3"), "node-1 #3".to_string(), "172.30.9.13".to_string(), "data".to_string()),
    ]);
    // 每个节点还知道自己所在的服务器对外的地址（部署里填的「外网地址」）
    let p = |v: &[(&str, &str)]| v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>();
    assert_eq!(prepared.nodes[0].params, p(&[("TAG", "first-2"), ("QIMEN_SERVER_HOST", "203.0.113.7"), ("QIMEN_NODE_AUTH", "key"), ("QIMEN_PUBLIC_HOST", "203.0.113.7")]));
    assert_eq!(prepared.nodes[1].params, p(&[("QIMEN_SERVER_HOST", "203.0.113.7"), ("QIMEN_NODE_AUTH", "key"), ("QIMEN_PUBLIC_HOST", "203.0.113.7")]));
    assert_eq!(prepared.hops.len(), 1);

    s.run(s.request(&d.id, "run-1", "install", false)).await.unwrap();
    // 只连了一次（三个节点共用一条连接），界面上三个节点都显示连上了
    assert_eq!(s.asker.asked.lock().unwrap().len(), 1);
    let connected: Vec<String> = s.events().into_iter().filter_map(|e| if let Event::Node { step, node, state: NodeState::Ok, .. } = e { (step == "connect").then_some(node) } else { None }).collect();
    assert_eq!(connected, [format!("{conn}#1"), format!("{conn}#2"), format!("{conn}#3")]);
    // 本来同时做的步骤改成了一个一个来：前一个节点做完，后一个才开始
    let order: Vec<(String, NodeState)> = s.events().into_iter().filter_map(|e| if let Event::Node { step, node, state, .. } = e { (step == "start").then_some((node, state)) } else { None }).collect();
    assert_eq!(order, [1, 2, 3].iter().flat_map(|k| [(format!("{conn}#{k}"), NodeState::Running), (format!("{conn}#{k}"), NodeState::Ok)]).collect::<Vec<_>>());
    // 每个节点看到的清单是三个地址；各自知道自己是谁
    let work = s.work.path();
    let port = s.server.port;
    assert_eq!(std::fs::read_to_string(work.join("172.30.9.12/nodes")).unwrap(), format!("172.30.9.11 {port} data,proxy 1\n172.30.9.12 {port} data 1\n172.30.9.13 {port} data 2\n"));
    assert_eq!(std::fs::read_to_string(work.join("172.30.9.13/info")).unwrap(), "shard=2 index=2 roles=data pack=itest\n");
    assert_eq!(std::fs::read_to_string(work.join("172.30.9.11/layout")).unwrap(), "layout=local replicas=2\n");

    // 只在单机集群下做的步骤：这回执行了。第一个节点拿到的是它自己的参数值（命令行参数和环境变量都是），后缀和序号各不相同
    s.run(s.request(&d.id, "run-2", "localcheck", false)).await.unwrap();
    assert_eq!(std::fs::read_to_string(work.join("172.30.9.11/local")).unwrap(), "arg=first-2 env=first-2 suffix=[-1] instance=[1] layout=local\n");
    assert_eq!(std::fs::read_to_string(work.join("172.30.9.13/local")).unwrap(), "arg=all env=all suffix=[-3] instance=[3] layout=local\n");
    // 执行记录里记的是带序号的名字
    let recs = super::history::list(s.mgr.history_dir().unwrap(), &d.id, None).unwrap();
    assert_eq!(recs[0].nodes.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(), ["node-1 #1", "node-1 #2", "node-1 #3"]);

    // 单节点的部署不带后缀和序号（脚本里的容器名和以前一样）
    let mut one = s.input("对照：单节点");
    one.layout = "single".into();
    one.nodes = vec![DeployNode { conn_id: s.conns[1].clone(), address: Some("solo".into()), public_address: None, roles: vec![], fields: Map::new() }];
    let one = super::save(&s.state, &s.mgr, None, one, &none).unwrap();
    let prepared = super::prepare(&s.state, &s.mgr, &one.id, Some("install"), &none).unwrap();
    assert_eq!(prepared.nodes.iter().map(|n| n.id.clone()).collect::<Vec<_>>(), [s.conns[1].clone()]);

    // 网段是普通参数，可以改；改成带空白的被拦下
    let mut moved = s.input("单机集群");
    moved.layout = "local".into();
    moved.nodes.truncate(1);
    moved.params.insert("NET".into(), "10.99.0".into());
    super::save(&s.state, &s.mgr, Some(&d.id), moved, &none).unwrap();
    let prepared = super::prepare(&s.state, &s.mgr, &d.id, Some("install"), &none).unwrap();
    assert_eq!(prepared.nodes[2].host, "10.99.0.13");
    // 选了两台服务器：这种方式只用一台
    let mut two = s.input("单机集群");
    two.layout = "local".into();
    two.nodes.truncate(2);
    let e = super::save(&s.state, &s.mgr, Some(&d.id), two, &none).unwrap_err().to_string();
    assert!(e.contains("「单机集群」只用一台服务器，现在选了 2 台"), "{e}");
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn an_unreachable_node_stops_everything_before_any_change() {
    let s = stack();
    // 第二台指向一个没人监听的端口
    let dead = ssh_conn(&s.state, "坏掉的节点", crate::ssh::itest::free_port());
    let mut input = s.input("有坏节点");
    input.nodes[1].conn_id = dead.clone();
    let d = super::save(&s.state, &s.mgr, None, input, &Map::new()).unwrap();
    let e = s.run(s.request(&d.id, "run-1", "install", false)).await.unwrap_err();
    // 已经开始了（连过节点）的失败不是「没有执行」：它是一次失败的执行，有步骤、有记录
    assert!(!matches!(e, AppError::NotStarted(_)), "{e:?}");
    let e = e.to_string();
    assert!(e.starts_with("连不上 坏掉的节点：") && e.ends_with("还没有在任何节点上执行操作"), "{e}");
    assert_eq!(s.step_ends(), [("connect".to_string(), false)]);
    let states: Vec<(String, NodeState)> = s.events().into_iter().filter_map(|e| if let Event::Node { node, state, .. } = e { (state != NodeState::Running).then_some((node, state)) } else { None }).collect();
    assert_eq!(states, [(s.conns[0].clone(), NodeState::Ok), (dead, NodeState::Failed), (s.conns[2].clone(), NodeState::Skipped)]);
    assert!(std::fs::read_dir(s.work.path()).unwrap().next().is_none(), "连不上时不应该在任何节点上留下东西");
    // 失败的执行也有记录：结果、原因、停在哪一步都在
    let recs = super::history::list(s.mgr.history_dir().unwrap(), &d.id, None).unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].status, super::history::Status::Failed);
    assert!(recs[0].error.as_deref().is_some_and(|e| e.starts_with("连不上 坏掉的节点：")), "{:?}", recs[0].error);
    let log = super::history::read(s.mgr.history_dir().unwrap(), &d.id, "run-1").unwrap();
    assert_eq!(log.events, s.events());

}

// ---------------- 打开部署页面不碰系统钥匙串 ----------------

/// 用户反馈：每次点进「部署」都弹系统钥匙串的授权框。原因是「这个部署能不能执行」的检查顺手把保存的密码解了密。
/// 这里用一把一读就报错的钥匙串来守着：检查、保存没有密码的部署，都不许去读它
#[test]
fn checking_a_deployment_never_touches_the_keychain() {
    use crate::secret::KeySource;
    struct Locked;
    impl KeySource for Locked {
        fn load(&self) -> crate::error::AppResult<Option<zeroize::Zeroizing<Vec<u8>>>> {
            Err(AppError::Keyring("测试：这里不该去读系统钥匙串".into()))
        }
        fn save(&self, _: &[u8]) -> crate::error::AppResult<()> {
            Err(AppError::Keyring("测试：这里不该去写系统钥匙串".into()))
        }
    }
    let dirs = tempfile::tempdir().unwrap();
    let pack_dir = dirs.path().join("packs/itest");
    std::fs::create_dir_all(&pack_dir).unwrap();
    std::fs::write(pack_dir.join("pack.toml"), PACK.replacen("type = \"password\"\nrequired = true", "type = \"password\"\ngenerate = \"password:20\"", 1)).unwrap();
    for (rel, body) in FILES {
        let p = pack_dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    // 内置包用仓库里真的那些（「服务器准备」没有任何密码类的全局参数）
    let mgr = DeployManager::new(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("packs"), dirs.path().join("packs"));
    let db = dirs.path().join("config.db");
    let conn = |state: &AppState, name: &str| {
        let input = ConnectionInput {
            group_id: None,
            kind: ConnectionKind::Ssh,
            name: name.into(),
            host: "10.0.0.9".into(),
            port: Some(22),
            username: "lenovo".into(),
            env: ConnEnv::Local,
            driver_mode: DriverMode::Native,
            tunnel_id: None,
            options: serde_json::json!({ "auth": "password" }),
            deploy_project: None,
        };
        state.store().unwrap().create_connection(&input).unwrap().id
    };
    let none = Map::new();

    // 第一次打开 Qimen：钥匙串可用。连接保存了登录密码；建两套部署
    let (server_id, cluster_id, conns) = {
        let state = AppState::new(Store::open(&db).unwrap(), Box::new(MemorySource::default()));
        let conns: Vec<String> = ["a", "b", "c"].iter().map(|n| conn(&state, n)).collect();
        let vault = state.vault().unwrap();
        for c in &conns {
            state.store().unwrap().set_secret(&vault, c, crate::model::SecretField::Password, "login-pw").unwrap();
        }
        let server = DeploymentInput { name: "工作站".into(), project: "默认".into(), pack_id: "server".into(), params: Map::new(), nodes: vec![DeployNode { conn_id: conns[0].clone(), address: None, public_address: None, roles: vec![], fields: Map::new() }], prod: false, layout: "single".into() };
        let nodes = conns
            .iter()
            .enumerate()
            .map(|(i, c)| DeployNode { conn_id: c.clone(), address: Some(format!("n{}", i + 1)), public_address: None, roles: if i == 1 { vec!["data".into(), "proxy".into()] } else { vec!["data".into()] }, fields: [("shard".to_string(), "1".to_string())].into() })
            .collect();
        let cluster = DeploymentInput { name: "带密码的集群".into(), project: "默认".into(), pack_id: "itest".into(), params: [("WORK".to_string(), "/tmp/x".to_string())].into(), nodes, prod: false, layout: "cluster".into() };
        let a = super::save(&state, &mgr, None, server, &none).unwrap();
        let b = super::save(&state, &mgr, None, cluster, &none).unwrap();
        assert!(a.secret_keys.is_empty() && !b.secret_keys.is_empty(), "一套没有密码、一套有（自动生成的）");
        (a.id, b.id, conns)
    };

    // 重新打开 Qimen：钥匙串还没授权（一读就报错）
    let state = AppState::new(Store::open(&db).unwrap(), Box::new(Locked));
    // 打开部署页面时做的三件事都不碰它
    super::check(&state, &mgr, &server_id).unwrap();
    super::check(&state, &mgr, &cluster_id).unwrap();
    assert!(super::conflicts(&state, &mgr, &server_id).is_ok());
    assert!(!state.store().unwrap().list_deployments().unwrap().is_empty());
    // 检查照样查得出问题（不是什么都放过）
    let broken = state.store().unwrap().get_deployment(&cluster_id).unwrap();
    let input = DeploymentInput { name: broken.name.clone(), project: "默认".into(), pack_id: broken.pack_id.clone(), params: broken.params.clone(), nodes: vec![], prod: false, layout: "cluster".into() };
    super::save(&state, &mgr, Some(&cluster_id), input, &none).unwrap();
    assert!(matches!(super::check(&state, &mgr, &cluster_id), Err(AppError::Invalid(_))));
    // 保存没有密码的部署：也不碰
    let again = DeploymentInput { name: "工作站".into(), project: "默认".into(), pack_id: "server".into(), params: [("TZ_NAME".to_string(), "Asia/Tokyo".to_string())].into(), nodes: vec![DeployNode { conn_id: conns[0].clone(), address: None, public_address: None, roles: vec![], fields: Map::new() }], prod: false, layout: "single".into() };
    super::save(&state, &mgr, Some(&server_id), again, &none).unwrap();
    // 对照：真要执行时才需要钥匙串（连接保存的登录密码要解出来）——这时候弹授权框是应该的
    let e = super::prepare(&state, &mgr, &server_id, Some("check"), &none).err().map(|e| e.to_string()).unwrap_or_default();
    assert!(e.contains("这里不该去读系统钥匙串"), "真要执行时应该去读钥匙串（这把假的会报错）：{e}");
    // 对照：往部署里存一个新密码，也需要
    let with_pw = DeploymentInput { name: "又一套".into(), project: "默认".into(), pack_id: "itest".into(), params: [("WORK".to_string(), "/tmp/y".to_string())].into(), nodes: vec![], prod: false, layout: "cluster".into() };
    assert!(matches!(super::save(&state, &mgr, None, with_pw, &none), Err(AppError::Keyring(_))));
}

// ---------------- 选项到服务器上去问 ----------------

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn a_params_choices_are_read_from_the_server() {
    let s = stack();
    // 给测试包加一个「列选项」的步骤和一条用它的命令
    let dir = s._dirs.path().join("packs/itest");
    let mut toml = std::fs::read_to_string(dir.join("pack.toml")).unwrap();
    toml.push_str(
        r#"
[[step]]
id = "opts"
label = "列出可选的"
on = ["proxy"]
action = "run"
script = "remote/opts.sh"
args = ["${WORK}"]

[[command]]
id = "pick"
label = "挑一个"
steps = ["start"]
[[command.param]]
key = "WHICH"
label = "哪一个"
type = "string"
required = true
optionsFrom = "opts"
"#,
    );
    std::fs::write(dir.join("pack.toml"), toml).unwrap();
    let script = "[ ! -f \"$1/opts-broken\" ] || { echo '磁盘列不出来' >&2; exit 4; }\necho '提示：这一行在标准错误里' >&2\nprintf '/dev/x\\t盘 x（在 %s 上，密码 %s）\\n' \"$QIMEN_NODE_HOST\" \"$ADMIN_PASSWORD\"\necho\necho plain\ntouch \"$1/opts-ran\"\n";
    std::fs::write(dir.join("remote/opts.sh"), script).unwrap();
    let d = super::save(&s.state, &s.mgr, None, s.input("挑选"), &Map::new()).unwrap();
    let ask = || async {
        let mut prepared = super::prepare(&s.state, &s.mgr, &d.id, None, &Map::new()).unwrap();
        for n in &mut prepared.nodes {
            n.sudo = false;
        }
        super::param_options_on(&s.mgr, s.ssh_env.kh.clone(), s.asker.clone(), prepared, "pick", "WHICH", "deploy-opts-1").await
    };
    // 在第一台担任这个角色的服务器上问（n2 是 proxy），输出按「值<TAB>说明」拆开；参数照常给到脚本
    let got: Vec<(String, String)> = ask().await.unwrap().into_iter().map(|o| (o.value, o.label)).collect();
    assert_eq!(got.len(), 2, "{got:?}");
    assert_eq!(got[0].0, "/dev/x");
    // 选项会显示在界面上：脚本就算把密码打了出来，也要打码
    assert_eq!(got[0].1, "盘 x（在 n2 上，密码 ******）");
    assert_eq!(got[1], ("plain".to_string(), "plain".to_string()));
    assert!(s.work.path().join("opts-ran").exists(), "脚本应该真的在节点上跑过");
    // 这不算一次执行：没有执行记录，也没有占着部署
    assert!(super::history::list(s.mgr.history_dir().unwrap(), &d.id, None).unwrap().is_empty());
    assert!(!s.mgr.is_running(&d.id));
    // 脚本失败：把它说的原因带回来，并说明是哪台
    std::fs::write(s.work.path().join("opts-broken"), "").unwrap();
    let e = ask().await.unwrap_err().to_string();
    assert!(e.contains("node-2") && e.contains("磁盘列不出来"), "{e}");
    // 问的不是「选项来自服务器」的参数
    let mut prepared = super::prepare(&s.state, &s.mgr, &d.id, None, &Map::new()).unwrap();
    prepared.nodes.iter_mut().for_each(|n| n.sudo = false);
    assert!(super::param_options_on(&s.mgr, s.ssh_env.kh.clone(), s.asker.clone(), prepared, "pick", "NOPE", "x").await.is_err());
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn reading_a_servers_network_cards_connects_runs_the_probe_and_disconnects() {
    let s = stack();
    // macOS 上没有 `ip`：探测照常跑完（命令不存在不算失败），只是一块网卡都没有
    let got = super::node_network(&s.state, s.ssh_env.kh.clone(), s.asker.clone(), &s.conns[0], "deploy-net-1").await.unwrap();
    if std::process::Command::new("ip").arg("-V").output().is_err() {
        assert_eq!(got, super::netinfo::NodeNetwork::default());
    }
    // 不存在的连接：说清楚，不 panic
    assert!(super::node_network(&s.state, s.ssh_env.kh.clone(), s.asker.clone(), "nope", "deploy-net-2").await.is_err());
}

// ---------------- sudo 要密码 ----------------

/// 一个假的 sudo：行为由 `<dir>/mode`（nopasswd / password / notsudoer / tty）和 `<dir>/password` 决定，
/// 每次调用的参数记在 `<dir>/calls`，输错密码记在 `<dir>/failures`。
/// 和真的一样：`-n` 时要密码就拒绝；`-S` 时**一个字节一个字节地**从标准输入读一行当密码，剩下的留给后面的命令；
/// 没带 `-k` 就当成「用上了之前的免密时间窗」——不读密码直接执行（真 sudo 这时也不读）
struct FakeSudo {
    dir: tempfile::TempDir,
}

impl FakeSudo {
    fn new(mode: &str, password: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().canonicalize().unwrap();
        let script = format!(
            r#"#!/bin/bash
D='{d}'
printf '%s\n' "$*" >>"$D/calls"
mode=$(cat "$D/mode")
n=0; k=0; S=0
while [ $# -gt 0 ]; do
  case "$1" in -n) n=1 ;; -k) k=1 ;; -S) S=1 ;; -p) shift ;; *) break ;; esac
  shift
done
export QIMEN_FAKE_ROOT=1
case "$mode" in
  nopasswd) exec "$@" ;;
  tty) echo "sudo: sorry, you must have a tty to run sudo" >&2; exit 1 ;;
esac
if [ "$n" = 1 ]; then echo "sudo: a password is required" >&2; exit 1; fi
if [ "$S" != 1 ]; then echo "sudo: a terminal is required to read the password" >&2; exit 1; fi
if [ "$k" != 1 ]; then exec "$@"; fi
want=$(cat "$D/password")
tries=0
while :; do
  if ! IFS= read -r pw; then echo "sudo: no password was provided" >&2; exit 1; fi
  if [ "$pw" = "$want" ]; then break; fi
  echo fail >>"$D/failures"
  tries=$((tries + 1))
  echo "Sorry, try again." >&2
  if [ "$tries" -ge 3 ]; then echo "sudo: 3 incorrect password attempts" >&2; exit 1; fi
done
if [ "$mode" = notsudoer ]; then echo "$(id -un) is not in the sudoers file." >&2; exit 1; fi
exec "$@"
"#,
            d = d.display()
        );
        let bin = d.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("sudo"), script).unwrap();
        std::fs::set_permissions(bin.join("sudo"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let me = Self { dir };
        me.set("mode", mode);
        me.set("password", password);
        me
    }

    fn path(&self) -> std::path::PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    fn set(&self, name: &str, value: &str) {
        std::fs::write(self.path().join(name), value).unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.path().join(name)).unwrap_or_default()
    }

    fn failures(&self) -> usize {
        self.read("failures").lines().count()
    }

    /// 起一个 sshd，登录进去之后 PATH 里排在最前面的是这个假 sudo
    fn sshd(&self) -> Sshd {
        sshd(&format!("SetEnv PATH={}:/usr/bin:/bin:/usr/sbin:/sbin", self.path().join("bin").display()), "ed25519")
    }
}

fn pw(s: &str) -> Arc<zeroize::Zeroizing<String>> {
    Arc::new(zeroize::Zeroizing::new(s.to_string()))
}

async fn run_sudo(link: &Link, body: &str, sudo: transport::Sudo, cancel: &CancellationToken) -> (Result<transport::Exit, AppError>, Vec<(Stream, String)>) {
    let lines: Lines = Default::default();
    let l = lines.clone();
    let req = Script { body, args: &["arg-1".to_string()], env: &[("GREETING".to_string(), "你好".to_string())], sudo, timeout: Duration::from_secs(60) };
    let r = transport::run_script(link, &req, cancel, &mut move |s, t| l.lock().unwrap().push((s, t.to_string()))).await;
    let got = lines.lock().unwrap().clone();
    (r, got)
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn sudo_with_a_password_feeds_it_on_stdin_and_nowhere_else() {
    let secret = "S3cret pw'\"$x";
    let fake = FakeSudo::new("password", secret);
    let server = fake.sshd();
    let link = link_to(&server).await;
    let never = CancellationToken::new();

    // 先问清楚：要密码；错的认得出是错的（只算一次失败），对的通过
    assert_eq!(transport::sudo_probe(&link, &never).await.unwrap(), transport::SudoProbe::NeedsPassword, "PATH 里排在最前面的应该是假 sudo");
    assert_eq!(transport::sudo_check(&link, &pw("nope"), &never).await.unwrap(), transport::SudoCheck::WrongPassword);
    assert_eq!(fake.failures(), 1, "试一个错的密码只应该算一次失败");
    assert_eq!(transport::sudo_check(&link, &pw(""), &never).await.unwrap(), transport::SudoCheck::WrongPassword);
    assert_eq!(transport::sudo_check(&link, &pw("a\nb"), &never).await.unwrap(), transport::SudoCheck::WrongPassword);
    assert_eq!(fake.failures(), 1, "空的、带换行的密码不用送到服务器上去试");
    assert_eq!(transport::sudo_check(&link, &pw(secret), &never).await.unwrap(), transport::SudoCheck::Ok);

    // 跑脚本：经过了 sudo；参数、变量照常；脚本里读标准输入的命令读不到密码，也读不到脚本的后半段
    let body = "echo \"root=$QIMEN_FAKE_ROOT arg=$1 env=$GREETING\"\necho \"stdin=[$(cat)]\"\necho tail";
    let (r, lines) = run_sudo(&link, body, transport::Sudo::Password(pw(secret)), &never).await;
    assert!(r.unwrap().ok(), "{lines:?}");
    assert_eq!(out_of(&lines), ["root=1 arg=arg-1 env=你好", "stdin=[]", "tail"]);
    assert!(lines.iter().all(|(_, t)| !t.contains(secret)), "密码出现在了输出里：{lines:?}");

    // 推文件、传大文件：密码那一行不能混进文件内容里
    let work = tempfile::tempdir().unwrap();
    let dest = work.path().canonicalize().unwrap().join("pushed");
    let files = vec![transport::FileEntry { path: "a/b.txt".into(), data: b"hello\n".to_vec(), mode: 0o644 }];
    let sudo = transport::Sudo::Password(pw(secret));
    transport::push_files(&link, &files, dest.to_str().unwrap(), &sudo, Duration::from_secs(30), &never).await.unwrap();
    assert_eq!(std::fs::read(dest.join("a/b.txt")).unwrap(), b"hello\n");
    let src = work.path().join("blob.bin");
    let blob: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src, &blob).unwrap();
    let up = work.path().canonicalize().unwrap().join("up");
    let r = transport::upload_file(&link, &src, up.to_str().unwrap(), "blob.bin", &sudo, Duration::from_secs(60), &never, Box::new(|_| {})).await.unwrap();
    assert_eq!(r, transport::Uploaded::Sent);
    assert_eq!(std::fs::read(up.join("blob.bin")).unwrap(), blob);

    // 取消：结束远程进程的那条命令也要过 sudo
    let marker = format!("8{}7", std::process::id());
    let cancel = CancellationToken::new();
    let (c, m) = (cancel.clone(), marker.clone());
    tokio::spawn(async move {
        wait_for("远程进程起来", || procs_with(&format!("sleep {m}")) >= 1).await;
        c.cancel();
    });
    let (r, _) = run_sudo(&link, &format!("sleep {marker}"), transport::Sudo::Password(pw(secret)), &cancel).await;
    assert!(matches!(r, Err(AppError::Cancelled)), "{r:?}");
    wait_for("取消后远程进程结束", || procs_with(&format!("sleep {marker}")) == 0).await;

    // 整个过程里：密码从没出现在任何一条 sudo 的命令行上；带密码的那些全都带了 -k（每次都问，不吃免密时间窗）
    let calls = fake.read("calls");
    assert!(!calls.contains(secret) && !calls.contains("S3cret"), "密码进了命令行：{calls}");
    for line in calls.lines().filter(|l| l.contains("-S")) {
        assert!(line.starts_with("-k -S -p "), "带密码的 sudo 要有 -k：{line}");
    }
    assert_eq!(fake.failures(), 1, "对的密码不该再产生失败记录");

    // 别的几种情况都认得出来，说得清楚
    fake.set("mode", "nopasswd");
    assert_eq!(transport::sudo_probe(&link, &never).await.unwrap(), transport::SudoProbe::NoPassword);
    let (r, lines) = run_sudo(&link, "echo \"root=$QIMEN_FAKE_ROOT\"", transport::Sudo::NoPassword, &never).await;
    assert!(r.unwrap().ok());
    assert_eq!(out_of(&lines), ["root=1"]);
    fake.set("mode", "tty");
    assert!(matches!(transport::sudo_probe(&link, &never).await.unwrap(), transport::SudoProbe::Unavailable(m) if m.contains("requiretty")));
    fake.set("mode", "notsudoer");
    assert!(matches!(transport::sudo_check(&link, &pw(secret), &never).await.unwrap(), transport::SudoCheck::Refused(m) if m.contains("没有 sudo 权限")));
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn a_non_root_account_whose_sudo_needs_a_password_can_run_commands() {
    let secret = "Sud0-Passw0rd!";
    let fake = FakeSudo::new("password", secret);
    let s = stack_on(fake.sshd());
    let text = |v: &str, remember: bool| crate::ssh::prompt::Answer::Text { value: zeroize::Zeroizing::new(v.to_string()), remember };
    let sudo_prompts = |s: &Stack| -> Vec<bool> { s.asker.asked.lock().unwrap().iter().filter_map(|p| if let crate::ssh::prompt::Prompt::Sudo { retry, .. } = p { Some(*retry) } else { None }).collect() };
    let run = |run_id: &'static str, d: &str| super::run(&s.state, &s.mgr, s.ssh_env.kh.clone(), s.asker.clone(), s.request(d, run_id, "install", false), s.emit());
    let mut one = s.input("普通账号");
    one.nodes.truncate(1);
    let d = super::save(&s.state, &s.mgr, None, one, &Map::new()).unwrap();

    // 没勾「记住」：这一次能做完，但密码不留着，下次还要问
    s.asker.answers.lock().unwrap().extend([text(secret, false)]);
    run("run-0", &d.id).await.unwrap();
    assert_eq!(sudo_prompts(&s), [false]);
    assert!(s.mgr.sudo_cached(&s.conns[0]).is_none(), "没勾记住就不能留着密码");

    // 这一次：先输错一次，再输对并勾「记住」。命令照常做完，东西是经 sudo 做的
    s.asker.answers.lock().unwrap().extend([text("wrong-one", false), text(secret, true)]);
    s.events.lock().unwrap().clear();
    run("run-1", &d.id).await.unwrap();
    assert_eq!(sudo_prompts(&s), [false, false, true], "输错之后再问，要告诉用户上一次不对");
    assert_eq!(fake.failures(), 1);
    assert!(s.work.path().join("n1").is_dir(), "安装应该在节点上留下东西");
    assert!(fake.read("calls").lines().any(|l| l.starts_with("-k -S -p  bash -s --")), "脚本应该是带着密码经 sudo 跑的：{}", fake.read("calls"));
    // 界面收到的、落盘的记录里都没有密码
    let shown = format!("{:?}", s.events());
    assert!(!shown.contains(secret), "sudo 密码出现在了送给界面的事件里");
    let log = super::history::read(s.mgr.history_dir().unwrap(), &d.id, "run-1").unwrap();
    assert!(!format!("{:?}", log.events).contains(secret));
    for f in std::fs::read_dir(s.mgr.history_dir().unwrap().join(&d.id)).unwrap() {
        assert!(!std::fs::read_to_string(f.unwrap().path()).unwrap().contains(secret), "sudo 密码被写进了执行记录文件");
    }

    // 第二次：记住了，不再问
    s.events.lock().unwrap().clear();
    run("run-2", &d.id).await.unwrap();
    assert_eq!(sudo_prompts(&s).len(), 3, "勾了记住之后不该再问");
    assert!(s.mgr.sudo_cached(&s.conns[0]).is_some());
    assert_eq!(fake.failures(), 1);

    // 服务器上把密码改了：记住的那个不对了 → 忘掉它、重新问；用户取消 = 什么都不做
    fake.set("password", "changed-pw");
    let before = fake.read("calls").lines().filter(|l| l.contains("bash -s")).count();
    s.events.lock().unwrap().clear();
    let e = run("run-3", &d.id).await.unwrap_err();
    assert!(matches!(e, AppError::Cancelled), "{e}");
    assert_eq!(sudo_prompts(&s), [false, false, true, false]);
    assert!(s.mgr.sudo_cached(&s.conns[0]).is_none(), "不对的密码不能还记着");
    assert_eq!(fake.read("calls").lines().filter(|l| l.contains("bash -s")).count(), before, "没拿到 root 权限时不应该跑任何脚本");
    assert_eq!(s.step_ends(), [("connect".to_string(), false)]);

    // 连错三次：停下并说明，不再往下试
    let fails = fake.failures();
    s.asker.answers.lock().unwrap().extend([text("x1", false), text("x2", false), text("x3", false), text("changed-pw", false)]);
    s.events.lock().unwrap().clear();
    let e = run("run-4", &d.id).await.unwrap_err().to_string();
    assert!(e.contains("普通账号") || e.contains("node-1"), "{e}");
    assert!(e.contains("拿不到 root 权限") && e.contains("试了 3 次都不对") && e.ends_with("还没有在任何节点上执行操作"), "{e}");
    assert_eq!(fake.failures(), fails + 3, "最多只试 3 次");
    s.asker.answers.lock().unwrap().clear();

    // 这个账号压根没有 sudo 权限：说清楚
    fake.set("mode", "notsudoer");
    s.asker.answers.lock().unwrap().extend([text("changed-pw", false)]);
    let e = run("run-5", &d.id).await.unwrap_err().to_string();
    assert!(e.contains("没有 sudo 权限"), "{e}");

    // 免密 sudo：和以前一样，一句都不问
    fake.set("mode", "nopasswd");
    let asked = s.asker.asked.lock().unwrap().len();
    s.events.lock().unwrap().clear();
    run("run-6", &d.id).await.unwrap();
    assert_eq!(s.asker.asked.lock().unwrap().len(), asked);
    assert!(fake.read("calls").lines().any(|l| l.starts_with("-n bash -s --")));
}

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn one_command_at_a_time_and_cancel_works() {
    let s = stack();
    let d = super::save(&s.state, &s.mgr, None, s.input("忙碌的集群"), &Map::new()).unwrap();
    // n1 永远不健康：安装会停在「等待就绪」
    std::fs::create_dir_all(s.work.path().join("n1")).unwrap();
    std::fs::write(s.work.path().join("n1/broken"), "sick").unwrap();

    let first = s.run(s.request(&d.id, "run-1", "install", false));
    let meanwhile = async {
        let events = s.events.clone();
        wait_for("进入等待步骤", || events.lock().unwrap().iter().any(|e| matches!(e, Event::StepStart { step, .. } if step == "wait"))).await;
        // 同一个部署同时只能跑一条命令；也不能改、不能取消一个不存在的任务
        let prepared = super::prepare(&s.state, &s.mgr, &d.id, Some("start"), &Map::new()).unwrap();
        let busy = super::execute(&s.mgr, s.ssh_env.kh.clone(), s.asker.clone(), prepared, &s.request(&d.id, "run-2", "start", false), Arc::new(|_| {})).await.unwrap_err();
        // 「没有执行」单独一类（界面据此把原因显示在命令的对话框里，不记成一次失败的执行）
        assert!(matches!(busy, AppError::NotStarted(_)), "{busy:?}");
        let busy = busy.to_string();
        assert!(busy.contains("正在执行另一条命令") && !busy.contains("参数无效"), "{busy}");
        let locked = super::save(&s.state, &s.mgr, Some(&d.id), s.input("忙碌的集群"), &Map::new()).unwrap_err().to_string();
        assert!(locked.contains("正在执行命令"), "{locked}");
        // 正在执行的这一次：文件已经在写了，但「以前的执行记录」里不列它（它不是「中断」）
        assert_eq!(s.history(&d.id), [("run-1".to_string(), super::history::Status::Interrupted)]);
        assert!(super::history::list(s.mgr.history_dir().unwrap(), &d.id, s.mgr.running_run(&d.id).as_deref()).unwrap().is_empty());
        assert!(!s.mgr.cancel("run-nope"));
        assert!(s.mgr.cancel("run-1"));
    };
    let started = Instant::now();
    let (r, ()) = tokio::join!(first, meanwhile);
    assert!(matches!(r, Err(AppError::Cancelled)), "{r:?}");
    assert!(started.elapsed() < Duration::from_secs(20), "取消后没有及时停下：{:?}", started.elapsed());

    // 被取消的执行记成「已取消」；被拒绝的那一次（run-2）根本没开始，不留记录
    assert_eq!(s.history(&d.id), [("run-1".to_string(), super::history::Status::Cancelled)]);

    // 结束之后位置让出来了：可以改，可以再跑；已经结束的任务取消不到
    assert!(!s.mgr.cancel("run-1"));
    super::save(&s.state, &s.mgr, Some(&d.id), s.input("忙碌的集群"), &Map::new()).unwrap();
    std::fs::remove_file(s.work.path().join("n1/broken")).unwrap();
    s.run(s.request(&d.id, "run-3", "install", false)).await.unwrap();
}

// ---------------- 同一台服务器上的几套部署撞不撞 ----------------

#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn conflicting_deployments_need_a_confirmation_before_install() {
    let s = stack();
    let none = Map::new();
    let a = super::save(&s.state, &s.mgr, None, s.input("甲"), &none).unwrap();
    // 只有一套：不撞
    assert!(super::conflicts(&s.state, &s.mgr, &a.id).unwrap().is_empty());
    s.run(s.request(&a.id, "run-0", "guarded", false)).await.unwrap();
    let run = |id: &str, run_id: &str, cmd: &str, confirmed: bool| super::run(&s.state, &s.mgr, s.ssh_env.kh.clone(), s.asker.clone(), s.request(id, run_id, cmd, confirmed), s.emit());

    // 第二套用了同一批服务器、同一个端口：撞在第二台上（只有它担任 proxy）
    let b = super::save(&s.state, &s.mgr, None, s.input("乙"), &none).unwrap();
    let clash = super::conflicts(&s.state, &s.mgr, &b.id).unwrap();
    assert_eq!(clash, ["服务器 node-2 上：这里的「服务端口」（端口 8000），和部署「甲」的「服务端口」（端口 8000）撞了"]);
    assert_eq!(super::conflicts(&s.state, &s.mgr, &a.id).unwrap(), ["服务器 node-2 上：这里的「服务端口」（端口 8000），和部署「乙」的「服务端口」（端口 8000）撞了"]);

    // 带冲突检查的命令：先要确认，说清楚撞在哪；没确认之前不连任何服务器
    s.events.lock().unwrap().clear();
    match run(&b.id, "run-1", "guarded", false).await {
        Err(AppError::NeedsConfirm(m)) => {
            assert!(m.starts_with("乙（3 台服务器：") && m.contains("· 服务器 node-2 上：这里的「服务端口」（端口 8000），和部署「甲」的「服务端口」（端口 8000）撞了") && m.contains("建议先取消"), "{m}");
        }
        other => panic!("应该要求确认：{other:?}"),
    }
    assert!(s.events().is_empty() && s.history(&b.id).is_empty());
    // 危险命令又撞了：一个确认框里两件事都说
    match run(&b.id, "run-2", "guarded-danger", false).await {
        Err(AppError::NeedsConfirm(m)) => assert!(m.contains("撞了") && m.contains("这是危险命令。"), "{m}"),
        other => panic!("应该要求确认：{other:?}"),
    }
    // 不带冲突检查的命令（状态、重启这类）不受影响
    s.run(s.request(&b.id, "run-3", "start", false)).await.unwrap();
    // 用户确认之后照常执行
    s.run(s.request(&b.id, "run-4", "guarded", true)).await.unwrap();

    // 把端口错开：不撞了，也不用再确认
    let mut moved = s.input("乙");
    moved.params.insert("PORT".into(), "8001".into());
    super::save(&s.state, &s.mgr, Some(&b.id), moved, &none).unwrap();
    assert!(super::conflicts(&s.state, &s.mgr, &b.id).unwrap().is_empty());
    assert!(super::conflicts(&s.state, &s.mgr, &a.id).unwrap().is_empty());
    let prepared = super::prepare(&s.state, &s.mgr, &b.id, Some("guarded"), &none).unwrap();
    assert!(prepared.params.contains(&("PORT".to_string(), "8001".to_string())));
    s.run(s.request(&b.id, "run-5", "guarded", false)).await.unwrap();

    // 标着「生产环境」的部署：带冲突检查的命令（各包的「安装」）不撞也先问一句——一点就跑几十步，手滑点到要有个拦的
    let mut prod = s.input("乙");
    prod.params.insert("PORT".into(), "8001".into());
    prod.prod = true;
    super::save(&s.state, &s.mgr, Some(&b.id), prod, &none).unwrap();
    let before = s.events().len();
    match run(&b.id, "run-6", "guarded", false).await {
        Err(AppError::NeedsConfirm(m)) => assert!(m.starts_with("【生产环境】乙（3 台服务器：") && m.contains("这套部署标着「生产环境」。确认执行「") && !m.contains("撞了"), "{m}"),
        other => panic!("生产环境的安装应该先确认：{other:?}"),
    }
    assert_eq!(s.events().len(), before, "没确认就不该连接任何节点");
    s.run(s.request(&b.id, "run-7", "guarded", true)).await.unwrap();
    // 不带冲突检查的普通命令在生产环境也照旧直接做
    s.run(s.request(&b.id, "run-8", "start", false)).await.unwrap();

    // 还没开始就被拒绝的（这里是包里没有这条命令；参数不对、文件找不到同理）：单独一类 `NotStarted`，
    // 原因的文字不变，不连任何节点、不留执行记录——界面据此把原因显示在命令的对话框里，不当成一次失败的执行
    let (before, records) = (s.events().len(), s.history(&b.id).len());
    let e = run(&b.id, "run-9", "no-such-command", false).await.unwrap_err();
    assert!(matches!(e, AppError::NotStarted(_)), "{e:?}");
    assert!(e.to_string().contains("no-such-command"), "{e}");
    assert_eq!((s.events().len(), s.history(&b.id).len()), (before, records));

    // 部署方式固定的参数算数：两套「单节点」的副本数都被固定成 1（清单里的默认值是 3），所以撞的是 9001 不是 9003
    let single = |name: &str| {
        let mut input = s.input(name);
        input.layout = "single".into();
        input.nodes.truncate(1);
        input.params.insert("PORT".into(), if name == "丁" { "8100" } else { "8200" }.into());
        super::save(&s.state, &s.mgr, None, input, &none).unwrap()
    };
    let (c, d) = (single("丙"), single("丁"));
    assert_eq!(super::conflicts(&s.state, &s.mgr, &d.id).unwrap(), ["服务器 node-1 上：这里的「副本端口」（端口 9001），和部署「丙」的「副本端口」（端口 9001）撞了"]);
    for id in [&c.id, &d.id] {
        s.state.store().unwrap().delete_deployment(id).unwrap();
    }

    // 把对方删掉也就不撞了；没填全的草稿（没有服务器）不参与比对，也不报错
    super::save(&s.state, &s.mgr, Some(&b.id), s.input("乙"), &none).unwrap();
    let mut draft = s.input("草稿");
    draft.nodes.clear();
    let draft = super::save(&s.state, &s.mgr, None, draft, &none).unwrap();
    assert!(super::conflicts(&s.state, &s.mgr, &draft.id).unwrap().is_empty());
    s.state.store().unwrap().delete_deployment(&a.id).unwrap();
    assert!(super::conflicts(&s.state, &s.mgr, &b.id).unwrap().is_empty());
    assert!(super::conflicts(&s.state, &s.mgr, "nope").is_err());
}

/// 部署服务器绑定项目：别的项目的服务器存不进来、执行前也拦下；项目改名服务器跟着走；项目里还有服务器不许删；
/// 连接设置里标着生产环境的服务器，部署没标生产也按生产对待（确认框）。不连任何服务器
#[tokio::test]
async fn deploy_servers_belong_to_one_project() {
    let state = AppState::new(Store::open_in_memory().unwrap(), Box::new(MemorySource::default()));
    let dirs = tempfile::tempdir().unwrap();
    let mgr = DeployManager::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("packs"), dirs.path().join("none"));
    let server = |name: &str, project: Option<&str>, env: ConnEnv| {
        let input = ConnectionInput { group_id: None, kind: ConnectionKind::Ssh, name: name.into(), host: "10.0.0.11".into(), port: Some(2222), username: "ops".into(), env, driver_mode: DriverMode::Native, tunnel_id: None, options: serde_json::json!({ "auth": "password" }), deploy_project: project.map(String::from) };
        state.store().unwrap().create_connection(&input)
    };
    // 绑定项目的服务器：项目没有时自动建；只能是 SSH；不放进分组
    let a1 = server("a-1", Some("甲项目"), ConnEnv::Local).unwrap();
    assert!(state.store().unwrap().list_deploy_projects().unwrap().iter().any(|p| p.name == "甲项目"));
    let b1 = server("b-1", Some("乙项目"), ConnEnv::Prod).unwrap();
    let mut bad = ConnectionInput { group_id: None, kind: ConnectionKind::Mysql, name: "x".into(), host: "h".into(), port: None, username: String::new(), env: ConnEnv::Local, driver_mode: DriverMode::Native, tunnel_id: None, options: serde_json::json!({}), deploy_project: Some("甲项目".into()) };
    assert!(state.store().unwrap().create_connection(&bad).unwrap_err().to_string().contains("只能是 SSH"));
    bad.kind = ConnectionKind::Ssh;
    bad.group_id = Some("g".into());
    assert!(state.store().unwrap().create_connection(&bad).unwrap_err().to_string().contains("不放进连接分组"));

    let none = Map::new();
    let input = |project: &str, conn: &str| DeploymentInput {
        name: "主机准备".into(),
        project: project.into(),
        pack_id: "server".into(),
        params: Map::new(),
        nodes: vec![DeployNode { conn_id: conn.into(), address: None, public_address: None, roles: vec![], fields: Map::new() }],
        prod: false,
        layout: "single".into(),
    };
    // 别的项目的服务器：存不进来
    let e = super::save(&state, &mgr, None, input("甲项目", &b1.id), &none).unwrap_err().to_string();
    assert!(e.contains("「b-1」是项目「乙项目」的服务器"), "{e}");
    let d = super::save(&state, &mgr, None, input("甲项目", &a1.id), &none).unwrap();
    // 老的普通连接（没绑定项目）照样能用，不让老部署一下子都存不了
    let legacy = server("老连接", None, ConnEnv::Local).unwrap();
    super::save(&state, &mgr, None, input("甲项目", &legacy.id), &none).unwrap();

    // 部署挪到别的项目，服务器没跟着走：执行前拦下
    state.store().unwrap().save_deployment(Some(&d.id), &input("乙项目", &a1.id)).unwrap();
    let e = super::check(&state, &mgr, &d.id).unwrap_err().to_string();
    assert!(e.contains("「a-1」是项目「甲项目」的服务器"), "{e}");
    state.store().unwrap().save_deployment(Some(&d.id), &input("甲项目", &a1.id)).unwrap();
    super::check(&state, &mgr, &d.id).unwrap();

    // 项目改名：服务器和部署一起跟着改
    let proj = |name: &str| state.store().unwrap().list_deploy_projects().unwrap().into_iter().find(|p| p.name == name).unwrap();
    // （先取出 id 再拿锁：参数里再去拿同一把锁会自己等自己）
    let jia = proj("甲项目").id;
    state.store().unwrap().rename_deploy_project(&jia, "甲二").unwrap();
    assert_eq!(state.store().unwrap().get_connection(&a1.id).unwrap().deploy_project.as_deref(), Some("甲二"));
    super::check(&state, &mgr, &d.id).unwrap();
    // 项目里还有服务器：不许删（部署删了也不行）
    let yi = proj("乙项目").id;
    let e = state.store().unwrap().delete_deploy_project(&yi).unwrap_err().to_string();
    assert!(e.contains("1 台部署服务器"), "{e}");

    // 标着生产环境的服务器：部署没标生产，「安装」这类命令也要先确认，确认框里写明账号和地址
    let p = super::save(&state, &mgr, None, input("乙项目", &b1.id), &none).unwrap();
    let prepared = super::prepare(&state, &mgr, &p.id, None, &none).unwrap();
    assert_eq!(prepared.prod_servers, ["b-1"]);
    assert_eq!(super::servers_text(&prepared.nodes), "1 台服务器：b-1（ops@10.0.0.11:2222）");
}

/// 用真的内置包：同一台服务器上装两套，默认参数下哪些会撞、哪些不会。不连任何服务器
#[test]
fn builtin_packs_report_conflicts_on_a_shared_server() {
    let state = AppState::new(Store::open_in_memory().unwrap(), Box::new(MemorySource::default()));
    let dirs = tempfile::tempdir().unwrap();
    let mgr = DeployManager::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("packs"), dirs.path().join("none"));
    let conn = |name: &str| {
        let input = ConnectionInput { group_id: None, kind: ConnectionKind::Ssh, name: name.into(), host: "10.0.0.11".into(), port: Some(22), username: "root".into(), env: ConnEnv::Local, driver_mode: DriverMode::Native, tunnel_id: None, options: serde_json::json!({ "auth": "password" }), deploy_project: None };
        state.store().unwrap().create_connection(&input).unwrap().id
    };
    let (box1, box2) = (conn("box-1"), conn("box-2"));
    let none = Map::new();
    let make = |name: &str, pack: &str, layout: &str, server: &str, params: &[(&str, &str)]| {
        let input = DeploymentInput {
            name: name.into(),
            project: "默认".into(),
            pack_id: pack.into(),
            params: params.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            nodes: vec![DeployNode { conn_id: server.into(), address: None, public_address: None, roles: vec![], fields: Map::new() }],
            prod: false,
            layout: layout.into(),
        };
        super::save(&state, &mgr, None, input, &none).unwrap_or_else(|e| panic!("{name}：{e}")).id
    };
    let clash = |id: &str| super::conflicts(&state, &mgr, id).unwrap();

    // 每个包的三种装法，自己和自己都不撞（单机集群里几个节点的目录、端口已经错开）
    let mut ids = Vec::new();
    for (i, pack) in ["clickhouse", "emqx", "kafka", "rocketmq", "rabbitmq", "redis", "mysql"].iter().enumerate() {
        for layout in ["single", "local"] {
            let server = conn(&format!("alone-{pack}-{layout}"));
            let id = make(&format!("{pack}-{layout}"), pack, layout, &server, &[]);
            assert_eq!(clash(&id), Vec::<String>::new(), "{pack} / {layout} 自己和自己撞了");
            ids.push(id);
        }
        let _ = i;
    }

    // 同一台服务器上：ClickHouse 单机集群 + Kafka 单机集群，默认参数不撞
    let ch = make("ch", "clickhouse", "local", &box1, &[]);
    let kafka = make("kafka", "kafka", "local", &box1, &[]);
    assert_eq!(clash(&kafka), Vec::<String>::new());
    // 再加一套 EMQX 单机集群：它的入口状态页和 ClickHouse 的入口状态页默认都是 8405
    let emqx = make("emqx", "emqx", "local", &box1, &[]);
    assert_eq!(clash(&emqx), ["服务器 box-1 上：这里的「HAProxy 状态页端口」（端口 8405），和部署「ch」的「HAProxy 状态页端口」（端口 8405）撞了"]);
    // 错开就好
    let moved = DeploymentInput { name: "emqx".into(), project: "默认".into(), pack_id: "emqx".into(), params: [("LB_STATS_PORT".to_string(), "8406".to_string())].into(), nodes: vec![DeployNode { conn_id: box1.clone(), address: None, public_address: None, roles: vec![], fields: Map::new() }], prod: false, layout: "local".into() };
    super::save(&state, &mgr, Some(&emqx), moved, &none).unwrap();
    assert_eq!(clash(&emqx), Vec::<String>::new());

    // 同一台服务器上再装一套 ClickHouse（单节点）：容器名是固定的，只能有一套；目录也在对方的里面
    let ch2 = make("ch-2", "clickhouse", "single", &box1, &[]);
    let c = clash(&ch2);
    assert!(c.iter().any(|l| l.contains("已经有部署「ch」的ClickHouse 容器") && l.contains("只能有一份")), "{c:?}");
    assert!(c.iter().any(|l| l.contains("目录 /opt/chcluster") && l.contains("撞了")), "{c:?}");
    // 数据节点的端口不算撞：单机集群那一套的 ClickHouse 端口在内部地址上，只有入口占着服务器的 8123 / 9000——
    // 而单节点这一套的 ClickHouse 正好也用 8123 / 9000，这是真的会撞
    assert!(c.iter().any(|l| l.contains("「ClickHouse HTTP 端口」（端口 8123）") && l.contains("部署「ch」的「入口 HTTP 端口」（端口 8123）")), "{c:?}");
    // 换一台服务器就都没事
    let ch3 = make("ch-3", "clickhouse", "single", &box2, &[]);
    assert_eq!(clash(&ch3), Vec::<String>::new());

    // 两套 Redis 单机集群：端口段和目录撞；改了起始端口和目录就不撞（Redis 的容器名带集群名，可以并存）
    let r1 = make("redis-a", "redis", "local", &box2, &[]);
    let r2 = make("redis-b", "redis", "local", &box2, &[("CLUSTER_NAME", "cache-b"), ("BASE_PORT", "7100"), ("DATA_DIR", "/data/redis-b")]);
    assert_eq!(clash(&r2), Vec::<String>::new());
    let r3 = make("redis-c", "redis", "local", &box2, &[("CLUSTER_NAME", "cache-c")]);
    let c = clash(&r3);
    assert!(c.iter().any(|l| l.contains("端口 7000-7031") && l.contains("部署「redis-a」")) && c.iter().any(|l| l.contains("目录 /data/redis-cluster")), "{c:?}");
    // 两套 MySQL：单节点（Docker 里的一个实例，3306）和单机集群（3306 / 3307 / 3308）在同一台上——端口撞。
    // 单节点没有 Router，所以 Router 不撞；再来一套单机集群，Router 才撞（一台服务器上只能有一个）
    let m1 = make("mysql-a", "mysql", "single", &box2, &[]);
    let m2 = make("mysql-b", "mysql", "local", &box2, &[]);
    let c = clash(&m2);
    assert!(c.iter().any(|l| l.contains("「实例端口」（端口 3306）") && l.contains("部署「mysql-a」的「MySQL 端口」")), "{c:?}");
    assert!(!c.iter().any(|l| l.contains("MySQL Router")), "{c:?}");
    let m3 = make("mysql-c", "mysql", "local", &box2, &[("CLUSTER_NAME", "c3")]);
    let c = clash(&m3);
    assert!(c.iter().any(|l| l.contains("已经有部署「mysql-b」的MySQL Router")), "{c:?}");
    let _ = (ch, r1, m1, ids);
}

/// 「修改账号密码」这类命令：服务里改成了才把新密码存进部署；清单写了 `after` 的，那一步之后的步骤拿到的已经是新密码
#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn a_changed_password_is_saved_only_after_the_service_took_it() {
    let s = stack();
    let dir = s._dirs.path().join("packs/itest");
    let mut toml = std::fs::read_to_string(dir.join("pack.toml")).unwrap();
    toml.push_str(
        r#"
[[step]]
id = "chpw"
label = "到服务里改密码"
on = ["proxy"]
action = "run"
script = "remote/chpw.sh"
args = ["${WORK}", "change"]

[[step]]
id = "reconf"
label = "把配置里的也换掉"
on = ["proxy"]
action = "run"
script = "remote/chpw.sh"
args = ["${WORK}", "reconf"]

[[command]]
id = "passwd"
label = "修改账号密码"
steps = ["chpw", "reconf"]
[command.saves]
param = "NEW_PASSWORD"
by = "ACCOUNT"
after = "chpw"
[command.saves.to]
admin = "ADMIN_PASSWORD"
[[command.param]]
key = "ACCOUNT"
label = "哪个账号"
type = "enum"
options = ["admin"]
optionLabels = ["管理员"]
default = "admin"
[[command.param]]
key = "NEW_PASSWORD"
label = "新密码"
type = "password"
"#,
    );
    std::fs::write(dir.join("pack.toml"), toml).unwrap();
    // change：记下拿到的旧密码和新密码（有 chpw-broken 就失败）；reconf：记下这时候的「部署的密码」（有 reconf-broken 就失败）
    let script = "set -eu\ncase \"$2\" in\n  change) [ ! -f \"$1/chpw-broken\" ] || { echo \"服务不让改（新密码 $NEW_PASSWORD）\" >&2; exit 3; }\n    printf '%s\\n%s\\n' \"$ADMIN_PASSWORD\" \"$NEW_PASSWORD\" > \"$1/chpw-seen\"; echo \"改成了 $NEW_PASSWORD\" ;;\n  reconf) [ ! -f \"$1/reconf-broken\" ] || { echo '配置写不进去' >&2; exit 4; }\n    printf '%s\\n' \"$ADMIN_PASSWORD\" > \"$1/reconf-seen\" ;;\nesac\n";
    std::fs::write(dir.join("remote/chpw.sh"), script).unwrap();
    let d = super::save(&s.state, &s.mgr, None, s.input("改密码"), &Map::new()).unwrap();
    let old = s.secret(&d.id, "ADMIN_PASSWORD").unwrap();
    let work = s.work.path().to_path_buf();
    let seen = |name: &str| std::fs::read_to_string(work.join(name)).unwrap_or_default();
    let run = async |run_id: &str, new: &str| -> Result<(), AppError> {
        s.events.lock().unwrap().clear();
        let mut req = s.request(&d.id, run_id, "passwd", true);
        if !new.is_empty() {
            req.params.insert("NEW_PASSWORD".into(), new.into());
        }
        let mut prepared = super::prepare(&s.state, &s.mgr, &req.deploy_id, Some(&req.command), &req.params)?;
        for n in &mut prepared.nodes {
            n.sudo = false;
        }
        let (state, id) = (&s.state, d.id.clone());
        let saver = move |key: &str, value: &str| -> crate::error::AppResult<()> {
            let vault = state.vault()?;
            state.store()?.set_deploy_secret(&vault, &id, key, value)
        };
        super::execute_saving(&s.mgr, s.ssh_env.kh.clone(), s.asker.clone(), prepared, &req, s.emit(), Some(&saver)).await
    };
    let text = |s: &Stack| serde_json::to_string(&s.events()).unwrap();

    // ① 服务不让改：什么都不存，后面的步骤不做；报错和输出里都没有新密码
    std::fs::write(work.join("chpw-broken"), "").unwrap();
    let e = run("pw-1", "Fresh-Secret-001").await.unwrap_err().to_string();
    assert_eq!(s.secret(&d.id, "ADMIN_PASSWORD").unwrap(), old, "没改成就不能存");
    assert!(!work.join("reconf-seen").exists());
    assert!(!e.contains("Fresh-Secret-001") && !text(&s).contains("Fresh-Secret-001"), "{e}");
    assert!(!s.step_ends().iter().any(|(id, _)| id == super::SAVE_STEP));
    std::fs::remove_file(work.join("chpw-broken")).unwrap();

    // ② 改成了：改的那一步拿到的是旧密码和新密码；存好之后，后面的步骤拿到的「部署的密码」已经是新的
    run("pw-2", "Fresh-Secret-002").await.unwrap();
    assert_eq!(seen("chpw-seen"), format!("{old}\nFresh-Secret-002\n"));
    assert_eq!(seen("reconf-seen"), "Fresh-Secret-002\n");
    assert_eq!(s.secret(&d.id, "ADMIN_PASSWORD").unwrap(), "Fresh-Secret-002");
    assert_eq!(s.step_ends(), vec![("connect".to_string(), true), ("chpw".to_string(), true), (super::SAVE_STEP.to_string(), true), ("reconf".to_string(), true)]);
    assert!(!text(&s).contains("Fresh-Secret-002") && !text(&s).contains(&old), "输出里的新旧密码都要打码");
    // 执行记录里也没有
    let logs = s.mgr.history_dir().unwrap().join(&d.id);
    for f in std::fs::read_dir(&logs).unwrap() {
        let body = std::fs::read_to_string(f.unwrap().path()).unwrap();
        assert!(!body.contains("Fresh-Secret-00") && !body.contains(&old), "{body}");
    }

    // ③ 新密码留空：按那个密码的规则现生成一个（20 位），照样存下来
    run("pw-3", "").await.unwrap();
    let generated = s.secret(&d.id, "ADMIN_PASSWORD").unwrap();
    assert!(generated.len() == 20 && generated != "Fresh-Secret-002", "{}", generated.len());
    assert_eq!(seen("chpw-seen"), format!("Fresh-Secret-002\n{generated}\n"));
    assert_eq!(seen("reconf-seen"), format!("{generated}\n"));

    // ④ 改成了、但后面的步骤失败：密码已经存了（和服务里的一致），报错里说清楚
    std::fs::write(work.join("reconf-broken"), "").unwrap();
    let e = run("pw-4", "Fresh-Secret-004").await.unwrap_err().to_string();
    assert_eq!(s.secret(&d.id, "ADMIN_PASSWORD").unwrap(), "Fresh-Secret-004");
    assert!(e.contains("密码已经改成新的、也已经保存到这个部署") && !e.contains("Fresh-Secret-004"), "{e}");

    // ⑤ 新密码不合那个密码的格式（换行）：还没连服务器就拒绝
    let e = run("pw-5", "bad\nvalue").await.unwrap_err().to_string();
    assert!(e.contains("不能换行"), "{e}");
    assert_eq!(s.secret(&d.id, "ADMIN_PASSWORD").unwrap(), "Fresh-Secret-004");
}

/// 包升级后新加了一个「留空自动生成」的密码：老部署照样能执行（执行时补生成一次、存下来），检查时不碰凭据库
#[tokio::test]
#[ignore = "需要 /usr/sbin/sshd"]
async fn a_generated_secret_added_by_a_newer_pack_is_filled_in_for_old_deployments() {
    let s = stack();
    let d = super::save(&s.state, &s.mgr, None, s.input("老部署"), &Map::new()).unwrap();
    assert_eq!(d.secret_keys, vec!["ADMIN_PASSWORD".to_string()]);
    // 包「升级」：多了一个自动生成的密码
    let dir = s._dirs.path().join("packs/itest");
    let toml = std::fs::read_to_string(dir.join("pack.toml")).unwrap();
    let toml = toml.replacen("[[param]]\nkey = \"REPLICAS\"", "[[param]]\nkey = \"EXTRA_PASSWORD\"\nlabel = \"后来加的密码\"\ntype = \"password\"\ngenerate = \"password:16\"\n\n[[param]]\nkey = \"REPLICAS\"", 1);
    assert!(toml.contains("EXTRA_PASSWORD"));
    std::fs::write(dir.join("pack.toml"), toml).unwrap();
    assert!(s.secret(&d.id, "EXTRA_PASSWORD").is_none());
    // 只做检查：过得去，而且没有生成
    super::check(&s.state, &s.mgr, &d.id).unwrap();
    assert!(s.secret(&d.id, "EXTRA_PASSWORD").is_none());
    // 真执行：补生成、存下来，脚本拿得到；再执行一次不换
    let p1 = super::prepare(&s.state, &s.mgr, &d.id, Some("start"), &Map::new()).unwrap();
    let v1 = s.secret(&d.id, "EXTRA_PASSWORD").unwrap();
    assert_eq!(v1.len(), 16);
    assert!(p1.params.iter().any(|(k, v)| k == "EXTRA_PASSWORD" && v == &v1));
    let p2 = super::prepare(&s.state, &s.mgr, &d.id, Some("start"), &Map::new()).unwrap();
    assert!(p2.params.iter().any(|(k, v)| k == "EXTRA_PASSWORD" && v == &v1));
    assert_eq!(s.secret(&d.id, "EXTRA_PASSWORD").unwrap(), v1);
    assert!(s.state.store().unwrap().get_deployment(&d.id).unwrap().secret_keys.contains(&"EXTRA_PASSWORD".to_string()));
}
