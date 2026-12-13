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
use super::prompt::{Answer, Asker, Prompt};
use crate::error::AppError;
use super::session::{CloseReason, Flow, Input, PtyOptions, run_shell};

fn keys_dir() -> PathBuf {
    super::testkeys::dir().to_path_buf()
}

pub(crate) fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn user() -> String {
    std::env::var("USER").unwrap()
}

pub(crate) struct Sshd {
    child: Child,
    pub(crate) port: u16,
    _dir: tempfile::TempDir,
}

impl Drop for Sshd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 启动一个 sshd。`extra` 为追加的 sshd_config 行；`host_key_type` 如 "ed25519" / "rsa"
pub(crate) fn sshd(extra: &str, host_key_type: &str) -> Sshd {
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
             PubkeyAuthentication yes\nAllowTcpForwarding yes\nAcceptEnv LANG LC_*\nLogLevel QUIET\n\
             Subsystem sftp internal-sftp\n",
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

pub(crate) fn hop(name: &str, port: u16, auth: AuthSpec) -> HopSpec {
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

pub(crate) fn key_auth(file: &str, pass: Option<&str>) -> AuthSpec {
    AuthSpec::Key {
        path: keys_dir().join(file).to_string_lossy().into_owned(),
        passphrase: pass.map(|p| Zeroizing::new(p.to_string())),
    }
}

pub(crate) struct Env {
    _kh_dir: tempfile::TempDir,
    pub(crate) kh: Arc<KnownHosts>,
}

pub(crate) fn env() -> Env {
    let d = tempfile::tempdir().unwrap();
    // 系统 known_hosts 指向不存在的文件，测试不受本机配置影响
    let kh = Arc::new(KnownHosts::with_paths(None, d.path().join("known_hosts")));
    Env { _kh_dir: d, kh }
}

pub(crate) fn ctx(env: &Env, asker: Arc<ScriptedAsker>) -> ConnectCtx {
    ConnectCtx {
        session_id: "test".into(),
        forwarded: None,
        known_hosts: env.kh.clone(),
        asker,
        save_secret: None,
        progress: Arc::new(|_| {}),
    }
}

pub(crate) fn accept(save: bool) -> Answer {
    Answer::Accept { save }
}

/// 打开 shell，依次发送命令，收集全部输出直到会话结束。ack=false 时模拟前端不确认（测背压）。
async fn shell(hops: &[HopSpec], ctx: &ConnectCtx, encoding: &str, script: &str) -> (CloseReason, String, Vec<u8>) {
    shell_with(hops, ctx, encoding, script, ctx.asker.clone(), std::env::temp_dir()).await
}

async fn shell_with(
    hops: &[HopSpec],
    ctx: &ConnectCtx,
    encoding: &str,
    script: &str,
    asker: Arc<dyn Asker>,
    download_dir: PathBuf,
) -> (CloseReason, String, Vec<u8>) {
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
    let opts =
        PtyOptions { cols: 120, rows: 40, encoding: encoding.into(), session_tag: "itest".into(), download_dir, asker };
    let (reason, msg) = match tokio::time::timeout(
        Duration::from_secs(60),
        run_shell(link.clone(), opts, chan, Arc::new(|_| {}), flow, rx),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => panic!("会话超时；已收到的输出：\n{}", String::from_utf8_lossy(&out.lock().unwrap())),
    };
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

// ---------------- SFTP ----------------

use super::client::Link;
use crate::ssh::sftp::{self, Direction, OnExists, TransferEvent, TransferRequest};

fn sha256(path: &std::path::Path) -> String {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    h.update(std::fs::read(path).unwrap());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn write_pattern(path: &std::path::Path, len: usize) {
    let data: Vec<u8> = (0..len as u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(path, data).unwrap();
}

async fn sftp_link() -> (Sshd, Env, Arc<Link>) {
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let link = Arc::new(connect_chain(&[hop("srv", s.port, key_auth("ed25519_plain", None))], &c).await.unwrap());
    (s, e, link)
}

/// 收集传输事件
fn progress_channel() -> (IpcChannel<TransferEvent>, Arc<Mutex<Vec<TransferEvent>>>) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let ev = events.clone();
    let ch = IpcChannel::new(move |body| {
        if let InvokeResponseBody::Json(j) = body {
            // 事件以 JSON 送出；这里反序列化回来便于断言
            let v: serde_json::Value = serde_json::from_str(&j).unwrap();
            ev.lock().unwrap().push(serde_json::from_value(v).unwrap());
        }
        Ok(())
    });
    (ch, events)
}

async fn transfer(
    h: &Arc<sftp::SftpHandle>,
    dir: Direction,
    local: &std::path::Path,
    remote: &str,
    on_exists: OnExists,
) -> Vec<TransferEvent> {
    let (ch, events) = progress_channel();
    let req = TransferRequest { direction: dir, local: local.to_path_buf(), remote: remote.to_string(), on_exists };
    tokio::time::timeout(Duration::from_secs(120), sftp::run_transfer(h.clone(), req, ch)).await.expect("传输超时");
    events.lock().unwrap().clone()
}

fn last_done(events: &[TransferEvent]) -> (u64, u64, u64) {
    match events.last() {
        Some(TransferEvent::Done { transferred, files_done, files_skipped }) => {
            (*transferred, *files_done, *files_skipped)
        }
        other => panic!("传输未成功结束：{other:?}"),
    }
}

#[tokio::test]
#[ignore]
async fn sftp_browse_and_file_ops() {
    let (_s, _e, link) = sftp_link().await;
    let h = Arc::new(sftp::open(&link, "UTF-8").await.unwrap());
    let home = sftp::home(&h).await.unwrap();
    assert!(home.starts_with('/'));

    let root = tempfile::tempdir().unwrap();
    let base = root.path().to_string_lossy().into_owned();
    std::fs::write(root.path().join("a.txt"), b"hello").unwrap();
    std::fs::create_dir(root.path().join("sub")).unwrap();
    std::fs::write(root.path().join("sub/inner.log"), b"x").unwrap();
    std::os::unix::fs::symlink("sub", root.path().join("link-to-sub")).unwrap();
    std::os::unix::fs::symlink("a.txt", root.path().join("link-to-file")).unwrap();

    let listing = sftp::list(&h, &base).await.unwrap();
    let find = |n: &str| listing.entries.iter().find(|e| e.name == n).unwrap_or_else(|| panic!("缺少 {n}")).clone();
    assert_eq!(find("a.txt").kind, "file");
    assert_eq!(find("a.txt").size, 5);
    assert!(find("a.txt").mtime.is_some());
    assert_eq!(find("sub").kind, "dir");
    let l = find("link-to-sub");
    assert_eq!((l.kind, l.link_is_dir, l.link_target.as_deref()), ("symlink", true, Some("sub")));
    assert!(!find("link-to-file").link_is_dir);
    // macOS 的 /var 是 /private/var 的链接：条目路径以规范化后的目录为前缀
    assert!(listing.entries.iter().all(|e| e.path.starts_with(&listing.path)), "{listing:?}");

    // 相对路径 / `..` 会被规范化
    let up = sftp::list(&h, &format!("{base}/sub/..")).await.unwrap();
    assert_eq!(up.path, listing.path);

    sftp::mkdir(&h, &format!("{base}/newdir")).await.unwrap();
    assert!(root.path().join("newdir").is_dir());
    sftp::rename(&h, &format!("{base}/a.txt"), &format!("{base}/newdir/b.txt")).await.unwrap();
    assert!(root.path().join("newdir/b.txt").exists());
    sftp::chmod(&h, &format!("{base}/newdir/b.txt"), 0o600).await.unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(root.path().join("newdir/b.txt")).unwrap().permissions().mode() & 0o777, 0o600);

    // 改名：新名字已经有东西占着就不改（原来会把那个文件悄悄顶掉）
    std::fs::write(root.path().join("newdir/c.txt"), b"keep me").unwrap();
    let err = sftp::rename(&h, &format!("{base}/newdir/b.txt"), &format!("{base}/newdir/c.txt")).await.unwrap_err();
    assert!(err.to_string().contains("已经有一个叫「c.txt」的了"), "{err}");
    assert_eq!(std::fs::read(root.path().join("newdir/c.txt")).unwrap(), b"keep me");
    assert_eq!(std::fs::read(root.path().join("newdir/b.txt")).unwrap(), b"hello");
    // 不分大小写的文件系统（macOS 默认就是）：改成 C.TXT 也查得到 c.txt，同样不能顶掉它
    if root.path().join("NEWDIR/C.TXT").exists() {
        let err = sftp::rename(&h, &format!("{base}/newdir/b.txt"), &format!("{base}/newdir/C.TXT")).await.unwrap_err();
        assert!(err.to_string().contains("已经有一个叫「C.TXT」的了"), "{err}");
        assert_eq!(std::fs::read(root.path().join("newdir/c.txt")).unwrap(), b"keep me");
    }
    // 只改大小写：放行（不分大小写的文件系统上，新名字「已经存在」其实就是它自己）
    sftp::rename(&h, &format!("{base}/newdir/b.txt"), &format!("{base}/newdir/B.txt")).await.unwrap();
    let names: Vec<String> = std::fs::read_dir(root.path().join("newdir")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert!(names.contains(&"B.txt".to_string()) && !names.contains(&"b.txt".to_string()), "{names:?}");
    sftp::rename(&h, &format!("{base}/newdir/B.txt"), &format!("{base}/newdir/b.txt")).await.unwrap();
    std::fs::remove_file(root.path().join("newdir/c.txt")).unwrap();

    // 递归删除：含子目录和符号链接（只删链接，不动目标）
    std::fs::create_dir_all(root.path().join("sub/deep/deeper")).unwrap();
    std::fs::write(root.path().join("sub/deep/deeper/f"), b"1").unwrap();
    std::os::unix::fs::symlink(root.path().join("newdir"), root.path().join("sub/link-out")).unwrap();
    sftp::remove(&h, &format!("{base}/sub")).await.unwrap();
    assert!(!root.path().join("sub").exists());
    assert!(root.path().join("newdir/b.txt").exists(), "符号链接目标不应被删除");

    let err = sftp::list(&h, &format!("{base}/nope")).await.err().unwrap();
    assert!(err.to_string().contains("不存在"), "{err}");
    let err = sftp::remove(&h, "/etc/hosts").await.err().unwrap();
    assert!(err.to_string().contains("权限"), "{err}");
}

#[tokio::test]
#[ignore]
async fn sftp_transfer_roundtrip_resume_and_policies() {
    let (_s, _e, link) = sftp_link().await;
    let h = Arc::new(sftp::open(&link, "UTF-8").await.unwrap());
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let rbase = remote.path().to_string_lossy().into_owned();

    // 上传 5MB → 下载 → 校验
    let src = local.path().join("big.bin");
    write_pattern(&src, 5 * 1024 * 1024 + 123);
    let ev = transfer(&h, Direction::Upload, &src, &format!("{rbase}/big.bin"), OnExists::Overwrite).await;
    assert!(
        matches!(ev[0], TransferEvent::Start { total_bytes, total_files: 1 } if total_bytes == 5 * 1024 * 1024 + 123)
    );
    assert!(ev.iter().any(|e| matches!(e, TransferEvent::Progress { .. })), "应有进度事件");
    assert_eq!(last_done(&ev), (5 * 1024 * 1024 + 123, 1, 0));
    assert_eq!(sha256(&src), sha256(&remote.path().join("big.bin")));

    let dst = local.path().join("down.bin");
    let ev = transfer(&h, Direction::Download, &dst, &format!("{rbase}/big.bin"), OnExists::Overwrite).await;
    assert_eq!(last_done(&ev).1, 1);
    assert_eq!(sha256(&src), sha256(&dst));

    // 下载续传：本地只剩前 1MB
    let partial = std::fs::read(&dst).unwrap()[..1024 * 1024].to_vec();
    std::fs::write(&dst, &partial).unwrap();
    let ev = transfer(&h, Direction::Download, &dst, &format!("{rbase}/big.bin"), OnExists::Resume).await;
    assert_eq!(last_done(&ev).1, 1);
    assert_eq!(sha256(&src), sha256(&dst), "续传后内容应完整一致");

    // 上传续传：远端只剩前 2MB
    let rfile = remote.path().join("big.bin");
    let partial = std::fs::read(&rfile).unwrap()[..2 * 1024 * 1024].to_vec();
    std::fs::write(&rfile, &partial).unwrap();
    let ev = transfer(&h, Direction::Upload, &src, &format!("{rbase}/big.bin"), OnExists::Resume).await;
    assert_eq!(last_done(&ev).1, 1);
    assert_eq!(sha256(&src), sha256(&rfile));

    // 已完整：Resume 跳过；Skip 跳过；Rename 生成 "(1)"
    assert_eq!(
        last_done(&transfer(&h, Direction::Upload, &src, &format!("{rbase}/big.bin"), OnExists::Resume).await).2,
        1
    );
    assert_eq!(
        last_done(&transfer(&h, Direction::Upload, &src, &format!("{rbase}/big.bin"), OnExists::Skip).await).2,
        1
    );
    transfer(&h, Direction::Upload, &src, &format!("{rbase}/big.bin"), OnExists::Rename).await;
    assert!(remote.path().join("big (1).bin").exists());
    transfer(&h, Direction::Download, &dst, &format!("{rbase}/big.bin"), OnExists::Rename).await;
    assert!(local.path().join("down (1).bin").exists());

    // 目录上传 / 下载保持结构
    let tree = local.path().join("tree");
    std::fs::create_dir_all(tree.join("x/y")).unwrap();
    std::fs::write(tree.join("root.txt"), b"r").unwrap();
    std::fs::write(tree.join("x/y/leaf.txt"), b"leaf").unwrap();
    std::fs::write(tree.join("x/中文 文件.txt"), "中文".as_bytes()).unwrap();
    let ev = transfer(&h, Direction::Upload, &tree, &format!("{rbase}/tree"), OnExists::Overwrite).await;
    assert_eq!(last_done(&ev).1, 3);
    assert_eq!(std::fs::read(remote.path().join("tree/x/y/leaf.txt")).unwrap(), b"leaf");
    assert_eq!(std::fs::read_to_string(remote.path().join("tree/x/中文 文件.txt")).unwrap(), "中文");
    let back = local.path().join("tree-back");
    let ev = transfer(&h, Direction::Download, &back, &format!("{rbase}/tree"), OnExists::Overwrite).await;
    assert_eq!(last_done(&ev).1, 3);
    assert_eq!(std::fs::read(back.join("x/y/leaf.txt")).unwrap(), b"leaf");

    // 远端不存在：错误事件
    let ev = transfer(&h, Direction::Download, &dst, &format!("{rbase}/missing"), OnExists::Overwrite).await;
    assert!(
        matches!(ev.last(), Some(TransferEvent::Error { message, .. }) if message.contains("不存在")),
        "{:?}",
        ev.last()
    );
}

#[tokio::test]
#[ignore]
async fn sftp_cancel_mid_transfer() {
    let (_s, _e, link) = sftp_link().await;
    let h = Arc::new(sftp::open(&link, "UTF-8").await.unwrap());
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let src = local.path().join("huge.bin");
    write_pattern(&src, 40 * 1024 * 1024);
    let (ch, events) = progress_channel();
    let req = TransferRequest {
        direction: Direction::Upload,
        local: src.clone(),
        remote: format!("{}/huge.bin", remote.path().display()),
        on_exists: OnExists::Overwrite,
    };
    let task = tokio::spawn(sftp::run_transfer(h.clone(), req, ch));
    // 等到有进度再取消
    for _ in 0..200 {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if events.lock().unwrap().iter().any(|e| matches!(e, TransferEvent::Progress { .. })) {
            break;
        }
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let len = std::fs::metadata(remote.path().join("huge.bin")).map(|m| m.len()).unwrap_or(0);
    assert!(len < 40 * 1024 * 1024, "取消后不应传完");
    // 取消后 SFTP 会话仍可用
    sftp::home(&h).await.unwrap();
}

#[tokio::test]
#[ignore]
async fn sftp_gbk_filenames() {
    use std::os::unix::ffi::OsStrExt;
    let (_s, _e, link) = sftp_link().await;
    let h = Arc::new(sftp::open(&link, "GBK").await.unwrap());
    let remote = tempfile::tempdir().unwrap();
    // 服务器上一个 GBK 编码文件名的文件（模拟老的 GBK 系统）
    let (gbk, _, _) = encoding_rs::GBK.encode("报表.txt");
    let raw_name = std::ffi::OsStr::from_bytes(&gbk);
    if let Err(e) = std::fs::write(remote.path().join(raw_name), b"gbk") {
        // macOS（APFS）不允许非 UTF-8 文件名，这条只能在 Linux 服务器上跑；编码往返由 names_roundtrip_gbk 单元测试覆盖
        eprintln!("跳过：本机文件系统不支持 GBK 文件名（{e}）");
        return;
    }

    let listing = sftp::list(&h, &remote.path().to_string_lossy()).await.unwrap();
    let e = listing.entries.iter().find(|e| e.name == "报表.txt").expect("GBK 文件名应被正确解码");
    // 用解码后的路径操作，底层按 GBK 编回去
    let local = tempfile::tempdir().unwrap();
    let dst = local.path().join("out.txt");
    let ev = transfer(&h, Direction::Download, &dst, &e.path, OnExists::Overwrite).await;
    assert_eq!(last_done(&ev).1, 1);
    assert_eq!(std::fs::read(&dst).unwrap(), b"gbk");
    sftp::rename(&h, &e.path, &format!("{}/月报.txt", remote.path().display())).await.unwrap();
    let (gbk2, _, _) = encoding_rs::GBK.encode("月报.txt");
    assert!(remote.path().join(std::ffi::OsStr::from_bytes(&gbk2)).exists(), "重命名应以 GBK 写入");
}

#[tokio::test]
#[ignore]
async fn detect_cwd_without_proc_returns_none() {
    // macOS 没有 /proc：应返回 None 而不是报错（Linux 路径由 pick_cwd 单元测试覆盖）
    let (_s, _e, link) = sftp_link().await;
    let r = sftp::detect_cwd(&link, sftp::Names::new("UTF-8"), "itest").await.unwrap();
    if std::path::Path::new("/proc/self").exists() {
        eprintln!("Linux 上的结果：{r:?}");
    } else {
        assert_eq!(r, None);
    }
    assert!(sftp::detect_cwd(&link, sftp::Names::new("UTF-8"), "bad;rm -rf /").await.is_err());
}

#[tokio::test]
#[ignore]
async fn monitor_sample_runs_on_its_own_channel() {
    // 监控栏的采样：另开通道执行固定脚本。本机是 macOS 时只取得到系统、核数、内存总量、负载和硬盘
    let (_s, _e, link) = sftp_link().await;
    let a = super::monitor::sample(&link).await.unwrap();
    assert!(!a.os.is_empty() && !a.hostname.is_empty(), "{a:?}");
    assert!(a.cores.is_some_and(|c| c > 0) && a.mem_total_kb.is_some_and(|m| m > 0) && a.load1.is_some(), "{a:?}");
    assert!(a.disks.iter().any(|d| d.mount == "/" && d.total_kb >= d.used_kb), "{a:?}");
    if std::path::Path::new("/proc/stat").exists() {
        assert!(a.cpu_total.is_some() && a.net_rx.is_some() && a.uptime_secs.is_some(), "{a:?}");
    }
    // 同一条连接上可以反复取，也可以几个一起取（每次各开各的通道）
    let (b, c) = tokio::join!(super::monitor::sample(&link), super::monitor::sample(&link));
    let (b, c) = (b.unwrap(), c.unwrap());
    assert_eq!((b.hostname.as_str(), c.hostname.as_str()), (a.hostname.as_str(), a.hostname.as_str()));
    assert!(b.at_ms >= a.at_ms);
}

/// 本机上还有没有命令行里带这段字样的进程
fn alive(mark: &str) -> bool {
    Command::new("pgrep").args(["-f", mark]).output().is_ok_and(|o| !o.stdout.is_empty())
}

#[tokio::test]
#[ignore]
async fn a_command_on_its_own_channel_never_leaves_the_channel_or_the_process_behind() {
    // 一条连接上最多 3 个会话：通道漏了的话，下面很快就开不出新的
    let s = sshd("MaxSessions 3", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let link = connect_chain(&[hop("srv", s.port, key_auth("ed25519_plain", None))], &c).await.unwrap();
    // 用进程号做标记：只会匹配到这次测试起的进程
    let mark = format!("3{:05}", std::process::id() % 100_000);

    // 卡住不回来的命令（服务器上挂着的网络盘断了时 df 就是这样）：到时限就回来，手里是卡住之前的输出；
    // 那条命令被结束掉、通道关掉——连着来 5 次（超过会话上限），之后照样开得出新的
    for i in 0..5 {
        let got = link.capture(&format!("echo before; sleep {mark}.1"), Duration::from_millis(700), 1 << 20).await.unwrap();
        assert!(got.timed_out && !got.refused, "第 {i} 次：{got:?}");
        assert_eq!(String::from_utf8_lossy(&got.out), "before\n");
    }
    let ok = link.capture("echo fine", Duration::from_secs(10), 1 << 20).await.unwrap();
    assert_eq!((String::from_utf8_lossy(&ok.out).as_ref(), ok.timed_out), ("fine\n", false));
    wait_async("卡住的命令应该被结束掉", 10, || !alive(&format!("sleep {mark}.1"))).await;

    // 输出超过上限就不读了：通道关掉之后，那条还在往外写的命令也跟着结束（写不出去了）
    let got = link.capture(&format!("yes qimen-{mark}"), Duration::from_secs(10), 4096).await.unwrap();
    assert!(got.out.len() > 4096 && !got.timed_out, "{}", got.out.len());
    wait_async("输出读够之后那条命令应该结束", 10, || !alive(&format!("yes qimen-{mark}"))).await;

    // 状态栏：脚本卡在最后一段（硬盘）上——前面读到的照常给，硬盘说读不出来，并且告诉界面这一次是等到时限才回来的
    let stuck = "echo '##os'; echo 'Linux 9.9'; echo 'Test OS'; echo '##host'; echo box; echo '##cores'; echo 4; echo '##disk'; sleep 600";
    let smp = super::monitor::sample_with(&link, stuck, Duration::from_millis(700)).await.unwrap();
    assert!(smp.disk_stuck && smp.timed_out && smp.disks.is_empty(), "{smp:?}");
    assert_eq!((smp.os.as_str(), smp.hostname.as_str(), smp.cores), ("Test OS", "box", Some(4)));
    // 还没走到硬盘那一段就卡住了：算取不到
    let early = super::monitor::sample_with(&link, "echo '##os'; sleep 600", Duration::from_millis(700)).await.unwrap_err();
    assert!(matches!(early, AppError::Timeout(_)), "{early}");
    // 根本不是这个脚本的输出：不能执行命令
    let odd = super::monitor::sample_with(&link, "echo hello", Duration::from_secs(10)).await.unwrap_err();
    assert!(odd.to_string().contains("不能执行命令"), "{odd}");
    // 一路下来通道都没漏：真的脚本照常取得到
    let real = super::monitor::sample(&link).await.unwrap();
    assert!(!real.os.is_empty() && !real.timed_out && !real.disk_stuck, "{real:?}");
}

#[tokio::test]
#[ignore]
async fn a_port_that_accepts_but_never_speaks_ssh_gives_up_instead_of_hanging() {
    // 接上之后一个字都不说（开着但不是 SSH 的端口、卡死的服务器）
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((s, _)) = l.accept().await {
            held.push(s);
        }
    });
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![])));
    let t0 = std::time::Instant::now();
    // 原来这里永远不返回：终端里一直「连接中…」；经 SSH 隧道的数据库 / Redis 连同后面排队的全都卡住
    let r = tokio::time::timeout(Duration::from_secs(30), connect_chain(&[hop("silent", port, key_auth("ed25519_plain", None))], &c))
        .await
        .expect("对方不说话时握手应该自己放弃");
    let err = r.err().expect("不该连得上");
    assert!(matches!(err, AppError::Timeout(_)), "{err}");
    assert!(err.to_string().contains(&format!("127.0.0.1:{port} 接上了")) && err.to_string().contains("没有按 SSH 协议回应"), "{err}");
    assert!(t0.elapsed() >= Duration::from_secs(4), "{:?}", t0.elapsed());
    server.abort();

    // 正常的服务器不受影响：指纹要等用户确认时（这里拖了 7 秒，比测试里 5 秒的握手时限长）也照样连得上
    let s = sshd("", "ed25519");
    struct Slow(ScriptedAsker);
    impl Asker for Slow {
        fn ask(&self, session: &str, prompt: Prompt) -> super::prompt::BoxFuture<'_, crate::error::AppResult<Answer>> {
            let session = session.to_string();
            Box::pin(async move {
                tokio::time::sleep(Duration::from_secs(7)).await;
                self.0.ask(&session, prompt).await
            })
        }
    }
    let slow: Arc<dyn Asker> = Arc::new(Slow(ScriptedAsker::new(vec![accept(false)])));
    let c2 = ConnectCtx { session_id: "slow".into(), forwarded: None, known_hosts: e.kh.clone(), asker: slow, save_secret: None, progress: Arc::new(|_| {}) };
    let link = connect_chain(&[hop("srv", s.port, key_auth("ed25519_plain", None))], &c2).await.unwrap();
    assert!(!link.is_closed());
}

// ---------------- rz / sz ----------------

fn has_lrzsz() -> bool {
    Command::new("sz").arg("--version").output().is_ok_and(|o| o.status.success())
}

#[tokio::test]
#[ignore]
async fn zmodem_sz_receive() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz（brew install lrzsz）");
        return;
    }
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();
    let f1 = src_dir.path().join("报表 2026.bin");
    let f2 = src_dir.path().join("small.txt");
    write_pattern(&f1, 3 * 1024 * 1024 + 77);
    std::fs::write(&f2, b"hello zmodem").unwrap();
    // 保存的文件夹里已经有同名的文件：一个比要收的小（旧版本），一个比要收的大。都是整个覆盖。
    // 原来「本地的比较小」就接在它后面收，得到「旧文件的开头 + 新文件的后半截」，不报错，文件是坏的
    std::fs::write(dst_dir.path().join("报表 2026.bin"), vec![0xEE; 1000]).unwrap();
    std::fs::write(dst_dir.path().join("small.txt"), vec![b'x'; 500]).unwrap();
    // 保存目录由"用户"选择
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Text {
        value: Zeroizing::new(dst_dir.path().to_string_lossy().into_owned()),
        remember: false,
    }]));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let script = format!("sz '{}' '{}'; echo SZ_EXIT=$?; exit\n", f1.display(), f2.display());
    let (_, _, out) = shell_with(&h, &c, "UTF-8", &script, asker.clone(), std::env::temp_dir()).await;
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("接收完成：2 个文件"), "{text}");
    assert!(text.contains("SZ_EXIT=0"), "{text}");
    assert_eq!(sha256(&f1), sha256(&dst_dir.path().join("报表 2026.bin")));
    assert_eq!(std::fs::read(dst_dir.path().join("small.txt")).unwrap(), b"hello zmodem");
    assert_eq!(text.matches("覆盖已有的同名文件").count(), 2, "{text}");
    assert!(!text.contains("续传"), "{text}");
    assert!(
        matches!(asker.asked.lock().unwrap()[0], Prompt::ZmodemReceive { ref file_name, .. } if file_name == "报表 2026.bin")
    );
    // 协议字节不应泄漏到终端
    assert!(!text.contains("**\x18B"), "终端里不应出现 ZMODEM 原始帧");
}

#[tokio::test]
#[ignore]
async fn zmodem_rz_send_and_cancel() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz");
        return;
    }
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let f1 = local.path().join("upload-1.bin");
    let f2 = local.path().join("upload-2.txt");
    write_pattern(&f1, 2 * 1024 * 1024 + 5);
    std::fs::write(&f2, b"second").unwrap();
    let asker = Arc::new(ScriptedAsker::new(vec![
        Answer::Texts {
            values: vec![
                Zeroizing::new(f1.to_string_lossy().into_owned()),
                Zeroizing::new(f2.to_string_lossy().into_owned()),
            ],
        },
        // 第二次 rz：用户取消
        Answer::Cancel,
    ]));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let script = format!(
        "cd '{}' && rz -y; echo RZ_EXIT=$?; rz; echo RZ2_EXIT=$?; echo STILL_ALIVE; exit\n",
        remote.path().display()
    );
    let (_, _, out) = shell_with(&h, &c, "UTF-8", &script, asker, std::env::temp_dir()).await;
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("发送完成：2 个文件"), "{text}");
    assert!(text.contains("RZ_EXIT=0"), "{text}");
    assert_eq!(sha256(&f1), sha256(&remote.path().join("upload-1.bin")));
    assert_eq!(std::fs::read(remote.path().join("upload-2.txt")).unwrap(), b"second");
    // 取消后 rz 退出，shell 继续可用
    assert!(text.contains("已取消"), "{text}");
    assert!(text.contains("STILL_ALIVE"), "{text}");
}

#[tokio::test]
#[ignore]
async fn test_connection_probe() {
    use crate::conntest::probe_ssh;
    let s = sshd("", "ed25519");
    let e = env();
    // 能登录：成功；指纹提问照常出现（接受但不保存）
    let asker = Arc::new(ScriptedAsker::new(vec![accept(false)]));
    let msg = probe_ssh(&[hop("srv", s.port, key_auth("ed25519_plain", None))], &ctx(&e, asker)).await.unwrap();
    assert_eq!(msg, "登录成功");
    // 经跳板：消息里带路线
    let asker = Arc::new(ScriptedAsker::new(vec![accept(false), accept(false)]));
    let chain = [hop("jump", s.port, key_auth("ed25519_plain", None)), hop("inner", s.port, key_auth("ed25519_plain", None))];
    let msg = probe_ssh(&chain, &ctx(&e, asker)).await.unwrap();
    assert_eq!(msg, "登录成功：jump → inner");
    // 拒绝指纹 / 端口没人听：失败
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Cancel]));
    assert!(probe_ssh(&[hop("srv", s.port, key_auth("ed25519_plain", None))], &ctx(&e, asker)).await.is_err());
    let asker = Arc::new(ScriptedAsker::new(vec![]));
    assert!(probe_ssh(&[hop("srv", free_port(), key_auth("ed25519_plain", None))], &ctx(&e, asker)).await.is_err());
}

// ---------------- 远程转发 / 动态转发（SOCKS5） ----------------

/// 等某个条件成立。必须异步等待：要等的事情（转发取消、监听关闭）由本进程的异步任务完成，
/// 测试运行时是单线程的，同步阻塞着等，那些任务根本没机会跑
async fn wait_async(what: &str, secs: u64, mut ok: impl FnMut() -> bool) {
    for _ in 0..secs * 20 {
        if ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("等待超时：{what}");
}

#[tokio::test]
#[ignore]
async fn remote_forward_listens_on_the_server_and_reaches_local() {
    use crate::tunnel::{ForwardRouter, start_remote_forward};
    let echo = echo_server().await;
    let s = sshd("", "ed25519");
    let e = env();
    let router = ForwardRouter::new();
    let mut c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(true)])));
    c.forwarded = Some(router.clone());
    let link = Arc::new(connect_chain(&[hop("srv", s.port, key_auth("ed25519_plain", None))], &c).await.unwrap());

    // 让服务器分配端口：真正连的是服务器上那个端口，数据回到本机的 echo 服务
    let f = start_remote_forward(link.clone(), "127.0.0.1", 0, "127.0.0.1", echo, &router).await.unwrap();
    assert_ne!(f.server_port, 0);
    assert_eq!(roundtrip(f.server_port as u16, b"hello-remote").await, b"hello-remote");
    // 多个连接同时走
    let (a, b) = tokio::join!(roundtrip(f.server_port as u16, b"aaaa"), roundtrip(f.server_port as u16, b"bbbb"));
    assert_eq!((a, b), (b"aaaa".to_vec(), b"bbbb".to_vec()));

    // 指定端口：服务器就监听那个端口
    let wanted = free_port();
    let f2 = start_remote_forward(link.clone(), "127.0.0.1", wanted as u32, "127.0.0.1", echo, &router).await.unwrap();
    assert_eq!(f2.server_port, wanted as u32);
    assert_eq!(roundtrip(wanted, b"fixed").await, b"fixed");

    // 本机目标不可达：这条连接被关掉，但转发本身还在（下一个连接能正常走）
    let dead = free_port();
    let f3 = start_remote_forward(link.clone(), "127.0.0.1", 0, "127.0.0.1", dead, &router).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(10), async {
        use tokio::io::AsyncReadExt;
        let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", f3.server_port as u16)).await.unwrap();
        let mut one = [0u8; 1];
        matches!(tcp.read(&mut one).await, Ok(0) | Err(_))
    })
    .await
    .unwrap());

    // 丢掉句柄：服务器停止监听
    let random_port = f.server_port as u16;
    drop(f);
    drop(f3);
    wait_async("服务器停止监听", 10, || std::net::TcpStream::connect(("127.0.0.1", random_port)).is_err()).await;
    // 另一个还在
    assert_eq!(roundtrip(wanted, b"still").await, b"still");
    drop(f2);
    wait_async("第二个也停了", 10, || std::net::TcpStream::connect(("127.0.0.1", wanted)).is_err()).await;

    // 服务器不允许端口转发：说清楚原因
    let locked = sshd("AllowTcpForwarding no", "ed25519");
    let e2 = env();
    let mut c2 = ctx(&e2, Arc::new(ScriptedAsker::new(vec![accept(true)])));
    c2.forwarded = Some(router.clone());
    let link2 = Arc::new(connect_chain(&[hop("srv", locked.port, key_auth("ed25519_plain", None))], &c2).await.unwrap());
    let err = start_remote_forward(link2, "127.0.0.1", 0, "127.0.0.1", echo, &router).await.err().unwrap().to_string();
    assert!(err.contains("AllowTcpForwarding") || err.contains("禁止"), "{err}");
}

#[tokio::test]
#[ignore]
async fn socks5_tunnels_through_the_ssh_connection() {
    use crate::tunnel::start_socks;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let s = sshd("", "ed25519");
    let e = env();
    let link = Arc::new(connect_chain(&[hop("srv", s.port, key_auth("ed25519_plain", None))], &ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(true)])))).await.unwrap());
    let socks = start_socks(link.clone(), "127.0.0.1", 0).await.unwrap();
    let port = socks.local_addr.port();

    // 完整的一次 SOCKS5：握手、CONNECT 到服务器自己的 22 端口（域名地址），拿到 SSH banner
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tcp.write_all(&[5, 2, 0, 1]).await.unwrap();
    let mut method = [0u8; 2];
    tcp.read_exact(&mut method).await.unwrap();
    assert_eq!(method, [5, 0]);
    let mut req = vec![5, 1, 0, 3, 9];
    req.extend(b"localhost");
    req.extend((s.port).to_be_bytes());
    tcp.write_all(&req).await.unwrap();
    let mut ok = [0u8; 10];
    tcp.read_exact(&mut ok).await.unwrap();
    assert_eq!(ok[0], 5);
    assert_eq!(ok[1], 0, "应该连上了");
    let mut banner = [0u8; 8];
    tokio::time::timeout(Duration::from_secs(10), tcp.read_exact(&mut banner)).await.unwrap().unwrap();
    assert!(banner.starts_with(b"SSH-2.0"));

    // 目标不可达：回「连接失败」
    let dead = free_port();
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tcp.write_all(&[5, 1, 0]).await.unwrap();
    let mut method = [0u8; 2];
    tcp.read_exact(&mut method).await.unwrap();
    let mut req = vec![5, 1, 0, 1, 127, 0, 0, 1];
    req.extend((dead).to_be_bytes());
    tcp.write_all(&req).await.unwrap();
    let mut reply = [0u8; 10];
    tcp.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], 5, "应为「连接被拒」");

    // 只提供用户名密码认证的客户端：拒绝
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tcp.write_all(&[5, 1, 2]).await.unwrap();
    let mut method = [0u8; 2];
    tcp.read_exact(&mut method).await.unwrap();
    assert_eq!(method, [5, 0xFF]);

    // 不支持的命令（BIND）：回 7
    let mut tcp = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    tcp.write_all(&[5, 1, 0]).await.unwrap();
    let mut method = [0u8; 2];
    tcp.read_exact(&mut method).await.unwrap();
    let req = vec![5, 2, 0, 1, 127, 0, 0, 1, 0, 22];
    tcp.write_all(&req).await.unwrap();
    let mut reply = [0u8; 10];
    tcp.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply[1], 7);

    // 丢掉句柄：本地停止监听
    drop(socks);
    wait_async("SOCKS 停止监听", 10, || std::net::TcpStream::connect(("127.0.0.1", port)).is_err()).await;
}
