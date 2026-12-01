//! SSH 集成测试：以当前用户身份在高位端口启动系统自带的 sshd（不需要 root，不改系统配置），
//! 用真实的 OpenSSH 服务端验证连接、认证、跳板、老算法、编码和背压。
//!
//! 运行：`cargo test --lib ssh::itest -- --ignored --test-threads=1`
//! 依赖：/usr/sbin/sshd、ssh-agent、ssh-add、ssh-keygen（macOS / Linux 自带）

use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::ipc::{Channel as IpcChannel, InvokeResponseBody};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::client::{AuthSpec, ConnectCtx, HopSpec, connect_chain};
use super::known_hosts::KnownHosts;
use super::prompt::testing::ScriptedAsker;
use super::prompt::{Answer, Prompt};
use super::session::{CloseReason, Flow, Input, PtyOptions, run_shell};

fn keys_dir() -> PathBuf {
    super::testkeys::dir().to_path_buf()
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn user() -> String {
    std::env::var("USER").unwrap()
}

struct Sshd {
    child: Child,
    port: u16,
    _dir: tempfile::TempDir,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 启动一个 sshd。`extra` 为追加的 sshd_config 行；`host_key_type` 如 "ed25519" / "rsa"
fn sshd(extra: &str, host_key_type: &str) -> Sshd {
    let dir = tempfile::tempdir().unwrap();
    let hk = dir.path().join("host_key");
    let st = Command::new("ssh-keygen").args(["-q", "-t", host_key_type, "-N", "", "-f"]).arg(&hk).status().unwrap();
    assert!(st.success());
    let ak = dir.path().join("authorized_keys");
    let mut keys = String::new();
    for f in ["ed25519_plain", "ed25519_enc", "rsa_pem_plain", "ecdsa_pkcs8_enc"] {
        keys += &std::fs::read_to_string(keys_dir().join(format!("{f}.pub"))).unwrap();
    }
    std::fs::write(&ak, keys).unwrap();
    let port = free_port();
    let cfg = dir.path().join("sshd_config");
    std::fs::write(
        &cfg,
        format!(
            // sshd 以第一次出现的配置为准，所以覆盖项放在最前面
            "{extra}\nPort {port}\nListenAddress 127.0.0.1\nHostKey {}\nPidFile {}\nAuthorizedKeysFile {}\n\
             StrictModes no\nUsePAM no\nPasswordAuthentication no\nKbdInteractiveAuthentication no\n\
             PubkeyAuthentication yes\nAllowTcpForwarding yes\nAcceptEnv LANG LC_*\nLogLevel QUIET\n",
            hk.display(),
            dir.path().join("pid").display(),
            ak.display()
        ),
    )
    .unwrap();
    let child = Command::new("/usr/sbin/sshd")
        .args(["-D", "-e", "-f"])
        .arg(&cfg)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("无法启动 /usr/sbin/sshd");
    // 先交给 Sshd 管理，任何路径退出都会经 Drop 结束并回收进程
    let server = Sshd { child, port, _dir: dir };
    for _ in 0..100 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return server;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("sshd 未能在端口 {port} 启动");
}

fn hop(name: &str, port: u16, auth: AuthSpec) -> HopSpec {
    HopSpec {
        conn_id: None,
        name: name.into(),
        host: "127.0.0.1".into(),
        port,
        username: user(),
        auth,
        keepalive_secs: 30,
    }
}

fn key_auth(file: &str, pass: Option<&str>) -> AuthSpec {
    AuthSpec::Key {
        path: keys_dir().join(file).to_string_lossy().into_owned(),
        passphrase: pass.map(|p| Zeroizing::new(p.to_string())),
    }
}

struct Env {
    _kh_dir: tempfile::TempDir,
    kh: Arc<KnownHosts>,
}

fn env() -> Env {
    let d = tempfile::tempdir().unwrap();
    // 系统 known_hosts 指向不存在的文件，测试不受本机配置影响
    let kh = Arc::new(KnownHosts::with_paths(None, d.path().join("known_hosts")));
    Env { _kh_dir: d, kh }
}

fn ctx(env: &Env, asker: Arc<ScriptedAsker>) -> ConnectCtx {
    ConnectCtx {
        session_id: "test".into(),
        known_hosts: env.kh.clone(),
        asker,
        save_secret: None,
        progress: Arc::new(|_| {}),
    }
}

fn accept(save: bool) -> Answer {
    Answer::Accept { save }
}

/// 打开 shell，依次发送命令，收集全部输出直到会话结束。ack=false 时模拟前端不确认（测背压）。
async fn shell(hops: &[HopSpec], ctx: &ConnectCtx, encoding: &str, script: &str) -> (CloseReason, String, Vec<u8>) {
    let link = Arc::new(connect_chain(hops, ctx).await.expect("连接失败"));
    let out = Arc::new(Mutex::new(Vec::<u8>::new()));
    let flow = Arc::new(Flow::default());
    let (o, f) = (out.clone(), flow.clone());
    let chan = IpcChannel::new(move |body| {
        if let InvokeResponseBody::Raw(b) = body {
            f.ack(b.len() as u64);
            o.lock().unwrap().extend_from_slice(&b);
        }
        Ok(())
    });
    let (tx, rx) = mpsc::channel(16);
    // 用 \u{1} 分隔的多段命令逐段发送（如先切换 shell，等它就绪后再发后续命令）
    let parts: Vec<Vec<u8>> = script.split('\u{1}').map(|p| p.as_bytes().to_vec()).collect();
    // 保留一个发送端直到会话结束：所有发送端都释放会被会话视为「关闭」
    let _keep = tx.clone();
    tokio::spawn(async move {
        for (i, p) in parts.into_iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            let _ = tx.send(Input::Data(p)).await;
        }
    });
    let opts = PtyOptions { cols: 120, rows: 40, encoding: encoding.into(), session_tag: "itest".into() };
    let (reason, msg) =
        tokio::time::timeout(Duration::from_secs(60), run_shell(link.clone(), opts, chan, Arc::new(|_| {}), flow, rx))
            .await
            .expect("会话超时");
    link.disconnect().await;
    let bytes = out.lock().unwrap().clone();
    (reason, msg, bytes)
}

#[tokio::test]
#[ignore]
async fn pubkey_hostkey_and_shell() {
    let s = sshd("", "ed25519");
    let e = env();

    // 首次连接：询问指纹，接受并保存
    let asker = Arc::new(ScriptedAsker::new(vec![accept(true)]));
    let c = ctx(&e, asker.clone());
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let (reason, _, out) = shell(&h, &c, "UTF-8", "echo QIMEN_$((40+2)); echo \"sid=$LC_QIMEN_SID\"; exit 3\n").await;
    let out = String::from_utf8_lossy(&out);
    assert!(out.contains("QIMEN_42"), "{out}");
    assert!(out.contains("sid=itest"), "会话标记环境变量应传到服务器：{out}");
    assert_eq!(reason, CloseReason::Exited);
    assert!(matches!(asker.asked.lock().unwrap()[0], Prompt::HostKey { status: "unknown", .. }));

    // 第二次：指纹已保存，不再询问
    let asker = Arc::new(ScriptedAsker::new(vec![]));
    let c = ctx(&e, asker.clone());
    connect_chain(&h, &c).await.expect("已保存指纹后应直接连接");
    assert!(asker.asked.lock().unwrap().is_empty());

    // 拒绝指纹 → HostKeyRejected
    let e2 = env();
    let c = ctx(&e2, Arc::new(ScriptedAsker::new(vec![Answer::Cancel])));
    let err = connect_chain(&h, &c).await.err().expect("拒绝指纹应失败");
    assert!(err.to_string().contains("指纹") || err.to_string().contains("取消"), "{err}");
}

#[tokio::test]
#[ignore]
async fn host_key_changed_is_detected() {
    let e = env();
    let s1 = sshd("", "ed25519");
    let port = s1.port;
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(true)])));
    connect_chain(&[hop("srv", port, key_auth("ed25519_plain", None))], &c).await.unwrap();
    drop(s1);
    // 同一端口换一台主机密钥不同的服务器（模拟重装系统 / 中间人）
    let mut s2 = sshd("", "ed25519");
    if s2.port != port {
        // 端口被占用时改写 known_hosts 的端口来模拟
        let text = std::fs::read_to_string(e._kh_dir.path().join("known_hosts")).unwrap();
        std::fs::write(e._kh_dir.path().join("known_hosts"), text.replace(&port.to_string(), &s2.port.to_string()))
            .unwrap();
    }
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Cancel]));
    let c = ctx(&e, asker.clone());
    assert!(connect_chain(&[hop("srv", s2.port, key_auth("ed25519_plain", None))], &c).await.is_err());
    match &asker.asked.lock().unwrap()[0] {
        Prompt::HostKey { status, old_fingerprint, .. } => {
            assert_eq!(*status, "changed");
            assert!(old_fingerprint.is_some());
        }
        p => panic!("应提示指纹变化，实际：{p:?}"),
    }
    let _ = s2.child.kill();
}

#[tokio::test]
#[ignore]
async fn key_formats_and_passphrase_prompt() {
    let s = sshd("", "ed25519");
    let e = env();
    // 已保存口令
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(true)])));
    connect_chain(&[hop("srv", s.port, key_auth("ed25519_enc", Some("test-pass")))], &c).await.unwrap();
    // RSA PEM（服务器支持 rsa-sha2-512）
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![])));
    connect_chain(&[hop("srv", s.port, key_auth("rsa_pem_plain", None))], &c).await.unwrap();
    // 未保存口令：先输错一次，再输对
    let asker = Arc::new(ScriptedAsker::new(vec![
        Answer::Text { value: Zeroizing::new("wrong".into()), remember: false },
        Answer::Text { value: Zeroizing::new("test-pass".into()), remember: false },
    ]));
    let c = ctx(&e, asker.clone());
    connect_chain(&[hop("srv", s.port, key_auth("ecdsa_pkcs8_enc", None))], &c).await.unwrap();
    {
        let asked = asker.asked.lock().unwrap();
        assert!(matches!(asked[0], Prompt::Passphrase { retry: false, .. }));
        assert!(matches!(asked[1], Prompt::Passphrase { retry: true, .. }));
    }
    // 服务器不认识的私钥
    let s2 = sshd("AuthorizedKeysFile /dev/null", "ed25519");
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let err = connect_chain(&[hop("srv", s2.port, key_auth("ed25519_plain", None))], &c).await.err().unwrap();
    assert!(err.to_string().contains("authorized_keys"), "{err}");
}

#[tokio::test]
#[ignore]
async fn ppk_key() {
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    connect_chain(&[hop("srv", s.port, key_auth("ed25519_plain.ppk", None))], &c).await.unwrap();
}

#[tokio::test]
#[ignore]
async fn legacy_only_server() {
    // 模拟 CentOS 6 / 老交换机：只有 sha1 密钥交换、3des、hmac-sha1、ssh-rsa 主机密钥
    let s = sshd(
        "KexAlgorithms diffie-hellman-group1-sha1\nCiphers 3des-cbc\nMACs hmac-sha1\n\
         HostKeyAlgorithms ssh-rsa\nPubkeyAcceptedAlgorithms ssh-rsa,ssh-ed25519",
        "rsa",
    );
    let e = env();
    let asker = Arc::new(ScriptedAsker::new(vec![accept(false)]));
    let c = ctx(&e, asker.clone());
    let h = [hop("old", s.port, key_auth("rsa_pem_plain", None))];
    let (_, _, out) = shell(&h, &c, "UTF-8", "echo LEGACY_OK; exit\n").await;
    assert!(String::from_utf8_lossy(&out).contains("LEGACY_OK"));
    assert!(matches!(&asker.asked.lock().unwrap()[0], Prompt::HostKey { algorithm, .. } if algorithm == "ssh-rsa"));
}

#[tokio::test]
#[ignore]
async fn two_level_jump() {
    let jump = sshd("", "ed25519");
    let inner = sshd("", "ecdsa");
    let e = env();
    let asker = Arc::new(ScriptedAsker::new(vec![accept(true), accept(true)]));
    let c = ctx(&e, asker.clone());
    let h = [
        hop("jump", jump.port, key_auth("ed25519_plain", None)),
        hop("inner", inner.port, key_auth("rsa_pem_plain", None)),
    ];
    let (_, _, out) = shell(&h, &c, "UTF-8", "echo JUMPED_$((6*7)); exit\n").await;
    assert!(String::from_utf8_lossy(&out).contains("JUMPED_42"));
    assert_eq!(asker.asked.lock().unwrap().len(), 2, "两跳各确认一次指纹");

    // 跳板机禁止转发时给出明确提示
    let locked = sshd("AllowTcpForwarding no", "ed25519");
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let h = [
        hop("locked", locked.port, key_auth("ed25519_plain", None)),
        hop("inner", inner.port, key_auth("ed25519_plain", None)),
    ];
    let err = connect_chain(&h, &c).await.err().unwrap();
    assert!(err.to_string().contains("AllowTcpForwarding"), "{err}");
}

#[tokio::test]
#[ignore]
async fn ssh_agent_auth() {
    let s = sshd("", "ed25519");
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent.sock");
    let mut agent = Command::new("ssh-agent").args(["-D", "-a"]).arg(&sock).stdout(Stdio::null()).spawn().unwrap();
    for _ in 0..50 {
        if sock.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let k = keys_dir().join("ed25519_plain");
    // ssh-add 要求私钥权限为 600
    let tmp_key = dir.path().join("k");
    std::fs::copy(&k, &tmp_key).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tmp_key, std::fs::Permissions::from_mode(0o600)).unwrap();
    let st = Command::new("ssh-add").arg(&tmp_key).env("SSH_AUTH_SOCK", &sock).stderr(Stdio::null()).status().unwrap();
    assert!(st.success());
    // SAFETY: 测试以 --test-threads=1 运行，没有其他线程同时读写环境变量
    unsafe { std::env::set_var("SSH_AUTH_SOCK", &sock) };
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let r = connect_chain(&[hop("srv", s.port, AuthSpec::Agent)], &c).await;
    let _ = agent.kill();
    let _ = agent.wait();
    r.expect("Agent 认证应成功");
}

#[tokio::test]
#[ignore]
async fn gbk_encoding() {
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    // 服务器输出 GBK 编码的「你好」；输入的「中」应以 GBK 发给服务器（od 显示为 d6 d0）
    let (reason, msg, out) = shell(
        &h,
        &c,
        "GBK",
        // 模拟 GBK 服务器：shell 运行在 zh_CN.GBK locale 下（与真实 GBK 服务器一致）
        "exec env LANG=zh_CN.GBK LC_ALL=zh_CN.GBK /bin/sh\n\u{1}printf 'A\\304\\343\\272\\303B\\n'; printf '%s' '中' | od -An -tx1; exit\n",
    )
    .await;
    let out = String::from_utf8(out).expect("输出必须是合法 UTF-8");
    assert!(out.contains("A你好B"), "{reason:?} {msg} {out}");
    // od 的字节间距因系统而异（macOS 两个空格，Linux 一个），先压缩空白再比较
    let squeezed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(squeezed.contains("d6 d0"), "{out}");
}

#[tokio::test]
#[ignore]
async fn large_output_completes() {
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    // 约 20MB 输出，经过合并和背压后应完整到达
    let (reason, _, out) =
        shell(&h, &c, "UTF-8", "stty -echo; head -c 15000000 /dev/zero | base64; echo END_MARK; exit\n").await;
    assert_eq!(reason, CloseReason::Exited);
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("END_MARK"));
    assert!(out.len() > 20_000_000, "收到 {} 字节", out.len());
}

// ---------------- 端口转发 / 共享连接池 ----------------

/// 本地回显服务：收到什么就发回什么
async fn echo_server() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { break };
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
        }
    });
    port
}

async fn roundtrip(port: u16, payload: &[u8]) -> Vec<u8> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut r, mut w) = s.into_split();
    let data = payload.to_vec();
    let writer = tokio::spawn(async move {
        w.write_all(&data).await.unwrap();
        w.shutdown().await.unwrap();
    });
    let mut out = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), r.read_to_end(&mut out)).await.expect("转发读取超时").unwrap();
    writer.await.unwrap();
    out
}

#[tokio::test]
#[ignore]
async fn local_port_forward() {
    use crate::tunnel::{ForwardSpec, start_forward, start_forwards};
    let s = sshd("", "ed25519");
    let echo = echo_server().await;
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let link = Arc::new(connect_chain(&[hop("srv", s.port, key_auth("ed25519_plain", None))], &c).await.unwrap());

    let f = start_forward(link.clone(), "127.0.0.1", 0, "127.0.0.1".into(), echo).await.unwrap();
    let port = f.local_addr.port();
    assert_eq!(roundtrip(port, b"ping").await, b"ping");
    // 大数据 + 多个并发连接
    let big: Vec<u8> = (0..8_000_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let (a, b) = tokio::join!(roundtrip(port, &big), roundtrip(port, b"second"));
    assert!(a == big, "大数据经转发后不一致（{} / {} 字节）", a.len(), big.len());
    assert_eq!(b, b"second");

    // 端口被占用：给出明确提示，且不影响其他条目
    let specs = vec![
        ForwardSpec {
            bind_host: "127.0.0.1".into(),
            bind_port: port,
            remote_host: "127.0.0.1".into(),
            remote_port: echo,
        },
        ForwardSpec { bind_host: "127.0.0.1".into(), bind_port: 0, remote_host: "127.0.0.1".into(), remote_port: echo },
        ForwardSpec { bind_host: "127.0.0.1".into(), bind_port: 0, remote_host: "".into(), remote_port: 0 },
    ];
    let (running, statuses) = start_forwards(link.clone(), &specs).await;
    assert!(statuses[0].error.as_deref().unwrap().contains("已被占用"), "{:?}", statuses[0]);
    assert!(statuses[1].error.is_none());
    assert!(statuses[2].error.is_some());
    assert_eq!(running.len(), 1);
    assert_eq!(roundtrip(statuses[1].local_port.unwrap(), b"ok").await, b"ok");

    // 远端不可达：本地连接被关闭，不会卡住
    let dead = start_forward(link.clone(), "127.0.0.1", 0, "127.0.0.1".into(), free_port()).await.unwrap();
    {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut sock = tokio::net::TcpStream::connect(dead.local_addr).await.unwrap();
        let _ = sock.write_all(b"x").await;
        let mut buf = Vec::new();
        // 正常关闭（EOF）或被重置都可以，关键是不会一直挂着
        let r = tokio::time::timeout(Duration::from_secs(20), sock.read_to_end(&mut buf)).await.expect("应很快被关闭");
        assert!(r.is_err() || buf.is_empty());
    }

    // 停止转发后端口释放
    drop(f);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err(), "转发停止后端口应关闭");
    link.disconnect().await;
}

#[tokio::test]
#[ignore]
async fn shared_link_pool() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::tunnel::{TunnelManager, set_test_linger};
    set_test_linger(Duration::from_millis(300));
    let s = sshd("", "ed25519");
    let echo = echo_server().await;
    let e = Arc::new(env());
    let logins = Arc::new(AtomicUsize::new(0));
    let pool = TunnelManager::new();
    let connect = || {
        let (e, logins, port) = (e.clone(), logins.clone(), s.port);
        async move {
            logins.fetch_add(1, Ordering::SeqCst);
            let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(true)])));
            connect_chain(&[hop("srv", port, key_auth("ed25519_plain", None))], &c).await
        }
    };

    // 两个用户同时要隧道：只登录一次
    let (a, b) = tokio::join!(
        pool.forward("conn-1", "127.0.0.1", echo, connect),
        pool.forward("conn-1", "127.0.0.1", echo, connect)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(logins.load(Ordering::SeqCst), 1);
    assert_ne!(a.local_port, b.local_port);
    assert_eq!(roundtrip(a.local_port, b"A").await, b"A");
    assert_eq!(roundtrip(b.local_port, b"B").await, b"B");
    assert_eq!(pool.active().await, vec![("conn-1".to_string(), 2)]);

    // 全部释放后在保留期内重新使用：不重新登录
    drop(a);
    drop(b);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let c = pool.forward("conn-1", "127.0.0.1", echo, connect).await.unwrap();
    assert_eq!(logins.load(Ordering::SeqCst), 1);
    drop(c);

    // 超过保留期：连接断开；再用时重新登录
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(pool.active().await.is_empty(), "空闲超时后应断开");
    let d = pool.forward("conn-1", "127.0.0.1", echo, connect).await.unwrap();
    assert_eq!(logins.load(Ordering::SeqCst), 2);
    assert_eq!(roundtrip(d.local_port, b"D").await, b"D");
}
