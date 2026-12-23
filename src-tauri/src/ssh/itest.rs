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
        Some(TransferEvent::Done { transferred, files_done, files_skipped, .. }) => {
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

/// 传完了的那一条事件：（传成几个, 没传成的, 没照原样传的说明）
fn done_details(events: &[TransferEvent]) -> (u64, Vec<sftp::FailedItem>, Vec<String>) {
    match events.last() {
        Some(TransferEvent::Done { files_done, files_failed, failed, notes, .. }) => {
            assert_eq!(*files_failed as usize, failed.len());
            (*files_done, failed.clone(), notes.clone())
        }
        other => panic!("传输未成功结束：{other:?}"),
    }
}

fn chmod(p: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn mode_of(p: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
}

fn mkfifo(p: &std::path::Path) {
    assert!(Command::new("mkfifo").arg(p).status().unwrap().success());
}

#[tokio::test]
#[ignore]
async fn sftp_folder_transfer_goes_on_past_bad_items_and_does_not_chase_link_loops() {
    use std::os::unix::fs::symlink;
    let (_s, _e, link) = sftp_link().await;
    let h = Arc::new(sftp::open(&link, "UTF-8").await.unwrap());
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let rbase = remote.path().to_string_lossy().into_owned();

    // ---- 上传一个文件夹 ----
    let tree = local.path().join("tree");
    std::fs::create_dir_all(tree.join("sub")).unwrap();
    std::fs::create_dir_all(tree.join("sub2")).unwrap();
    std::fs::write(tree.join("a.txt"), b"a").unwrap();
    std::fs::write(tree.join("sub/b.txt"), b"bb").unwrap();
    std::fs::write(tree.join("sub2/c.txt"), b"ccc").unwrap();
    // 读不了的文件（没权限）
    std::fs::write(tree.join("locked.txt"), b"secret").unwrap();
    chmod(&tree.join("locked.txt"), 0o000);
    // 指回上级的链接（跟进去会绕圈）、指向的东西不存在的链接、自己指自己的链接、管道
    symlink("..", tree.join("sub/loop")).unwrap();
    symlink("nowhere", tree.join("dangling")).unwrap();
    symlink("self", tree.join("self")).unwrap();
    mkfifo(&tree.join("pipe"));
    // 正常的链接：指向文件夹的跟进去，指向文件的传内容
    symlink("sub2", tree.join("linkdir")).unwrap();
    symlink("a.txt", tree.join("linkfile")).unwrap();
    // 只能列出名字、进不去的文件夹（没有 x 权限）：里面的东西查不了
    std::fs::create_dir(tree.join("nox")).unwrap();
    std::fs::write(tree.join("nox/inner.txt"), b"i").unwrap();
    chmod(&tree.join("nox"), 0o444);

    // 原来：碰到「dangling」整个上传就失败了；没有它的话，「loop」会一层层绕下去，直到系统报错
    let ev = transfer(&h, Direction::Upload, &tree, &format!("{rbase}/tree"), OnExists::Overwrite).await;
    chmod(&tree.join("nox"), 0o755);
    let (done, mut failed, notes) = done_details(&ev);
    failed.sort_by(|a, b| a.name.cmp(&b.name));
    let up = remote.path().join("tree");
    assert_eq!(done, 5, "{ev:?}");
    for (f, want) in [("a.txt", "a"), ("sub/b.txt", "bb"), ("sub2/c.txt", "ccc"), ("linkdir/c.txt", "ccc"), ("linkfile", "a")] {
        assert_eq!(std::fs::read_to_string(up.join(f)).unwrap(), want, "{f}");
    }
    // 没传成的那两个：说清是谁、为什么
    assert_eq!(failed.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["locked.txt", "nox/inner.txt"], "{failed:?}");
    for f in &failed {
        assert!(f.message.contains("读不了本机的") && f.message.ends_with("没有权限"), "{failed:?}");
    }
    assert!(!up.join("locked.txt").exists() && !up.join("nox/inner.txt").exists());
    // 没照原样传的：各说一句
    assert_eq!(notes.len(), 3, "{notes:?}");
    assert!(notes[0].starts_with("1 个链接指回了上级的文件夹") && notes[0].ends_with("sub/loop"), "{notes:?}");
    assert!(notes[1].starts_with("2 个链接指向的东西不存在") && notes[1].contains("dangling") && notes[1].contains("self"), "{notes:?}");
    assert!(notes[2].starts_with("1 个不是普通文件的") && notes[2].ends_with("pipe"), "{notes:?}");
    assert!(!up.join("sub/loop").exists(), "绕圈的链接不应该跟进去");
    // 总的进度走到了头（没传成的那个也算过去了）
    let total: u64 = ["a", "bb", "ccc", "ccc", "a", "secret"].iter().map(|s| s.len() as u64).sum();
    assert!(matches!(ev[0], TransferEvent::Start { total_bytes, total_files: 6 } if total_bytes == total), "{:?}", ev[0]);
    assert!(matches!(ev.last(), Some(TransferEvent::Done { transferred, .. }) if *transferred == total), "{:?}", ev.last());

    // ---- 下载一个文件夹 ----
    let src = remote.path().join("src");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(src.join("noread")).unwrap();
    std::fs::write(src.join("a.txt"), b"a").unwrap();
    std::fs::write(src.join("sub/b.txt"), b"bb").unwrap();
    std::fs::write(src.join("noread/x.txt"), b"x").unwrap();
    std::fs::write(src.join("secret.txt"), b"secret").unwrap();
    chmod(&src.join("secret.txt"), 0o000);
    chmod(&src.join("noread"), 0o000);
    symlink("..", src.join("sub/loop")).unwrap();
    symlink("nowhere", src.join("dangling")).unwrap();
    symlink("sub", src.join("linkdir")).unwrap();
    mkfifo(&src.join("pipe"));
    let back = local.path().join("back");
    let ev = transfer(&h, Direction::Download, &back, &format!("{rbase}/src"), OnExists::Overwrite).await;
    // 先把权限放回去（不然临时目录删不掉），再看结果
    chmod(&src.join("noread"), 0o755);
    let (done, mut failed, notes) = done_details(&ev);
    assert_eq!(done, 3, "{ev:?}");
    for (f, want) in [("a.txt", "a"), ("sub/b.txt", "bb"), ("linkdir/b.txt", "bb")] {
        assert_eq!(std::fs::read_to_string(back.join(f)).unwrap(), want, "{f}");
    }
    failed.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(failed.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["noread", "secret.txt"], "{failed:?}");
    assert_eq!(failed[0].message, "读不了这个文件夹：没有权限");
    assert_eq!(failed[1].message, "打不开服务器上的这个文件：没有权限");
    assert_eq!(notes.len(), 3, "{notes:?}");
    assert!(notes[0].ends_with("sub/loop") && notes[1].ends_with("dangling") && notes[2].ends_with("pipe"), "{notes:?}");
    assert!(!back.join("sub/loop").exists() && !back.join("secret.txt").exists());

    // 只传一个文件、它传不了：还是整个算失败（和原来一样）
    let ev = transfer(&h, Direction::Upload, &tree.join("locked.txt"), &format!("{rbase}/l.txt"), OnExists::Overwrite).await;
    assert!(matches!(ev.last(), Some(TransferEvent::Error { message, .. }) if message.ends_with("没有权限")), "{:?}", ev.last());
    // 传文件夹，但最上面那一层就读不了 / 建不了：整个算失败
    let ev = transfer(&h, Direction::Download, &local.path().join("x"), &format!("{rbase}/src/noread-gone"), OnExists::Overwrite).await;
    assert!(matches!(ev.last(), Some(TransferEvent::Error { message, .. }) if message.contains("不存在")), "{:?}", ev.last());
    chmod(&tree.join("locked.txt"), 0o644);
}

#[tokio::test]
#[ignore]
async fn sftp_overwriting_keeps_the_old_file_until_the_new_one_is_complete() {
    use std::os::unix::fs::{MetadataExt, symlink};
    let (_s, _e, link) = sftp_link().await;
    let h = Arc::new(sftp::open(&link, "UTF-8").await.unwrap());
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let rbase = remote.path().to_string_lossy().into_owned();
    let big = local.path().join("big.bin");
    write_pattern(&big, 40 * 1024 * 1024);
    let small = local.path().join("small.txt");
    std::fs::write(&small, b"new content").unwrap();
    // 一次写不完的（比一个分块大一点）
    let mid = local.path().join("mid.bin");
    write_pattern(&mid, 256 * 1024 + 1);
    let mid_sum = sha256(&mid);

    // ---- 上传，覆盖服务器上已有的文件 ----
    let target = remote.path().join("app.conf");
    std::fs::write(&target, b"old content").unwrap();
    chmod(&target, 0o640);
    let first = std::fs::metadata(&target).unwrap().ino();
    // 小文件（一次就写完了）：照原来那样直接写，文件还是原来那一个——
    // 单独挂进容器的配置文件，传上去之后容器里马上看得到新的
    let ev = transfer(&h, Direction::Upload, &small, &format!("{rbase}/app.conf"), OnExists::Overwrite).await;
    assert_eq!(last_done(&ev).1, 1, "{ev:?}");
    assert_eq!(std::fs::read(&target).unwrap(), b"new content");
    assert_eq!(std::fs::metadata(&target).unwrap().ino(), first, "小文件应该是直接写的");
    assert_eq!(mode_of(&target), 0o640);

    // 一次写不完的：先写到旁边、再换上来（文件换了一个）；权限还是原来的；临时文件没有留下
    let ev = transfer(&h, Direction::Upload, &mid, &format!("{rbase}/app.conf"), OnExists::Overwrite).await;
    assert_eq!(last_done(&ev).1, 1, "{ev:?}");
    assert_eq!(sha256(&target), mid_sum);
    assert_ne!(std::fs::metadata(&target).unwrap().ino(), first, "应该是先写临时文件再换上去的");
    assert_eq!(mode_of(&target), 0o640);
    assert!(!remote.path().join("app.conf.qimen-part").exists());

    // 传到一半被取消：原来的内容一个字节都没动（原来一开始传就把它清空了，留下的是半个文件）
    let (ch, events) = progress_channel();
    let req = TransferRequest { direction: Direction::Upload, local: big.clone(), remote: format!("{rbase}/app.conf"), on_exists: OnExists::Overwrite };
    let task = tokio::spawn(sftp::run_transfer(h.clone(), req, ch));
    wait_async("应该已经在传了", 20, || size_of(&remote.path().join("app.conf.qimen-part")) > (1 << 20)).await;
    assert!(events.lock().unwrap().iter().any(|e| matches!(e, TransferEvent::Progress { .. })));
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(sha256(&target), mid_sum, "取消之后原来的文件应该原样还在");
    wait_async("没传完的临时文件应该删掉", 10, || !remote.path().join("app.conf.qimen-part").exists()).await;

    // 文件属于另一个组（我们也在那个组里）：换上去之后还是那个组
    std::fs::write(&target, b"old content").unwrap();
    let groups = String::from_utf8_lossy(&Command::new("id").arg("-G").output().unwrap().stdout).into_owned();
    let mine = std::fs::metadata(&target).unwrap().gid();
    if let Some(other) = groups.split_whitespace().filter_map(|g| g.parse::<u32>().ok()).find(|g| *g != mine) {
        assert!(Command::new("chgrp").arg(other.to_string()).arg(&target).status().unwrap().success());
        let ev = transfer(&h, Direction::Upload, &mid, &format!("{rbase}/app.conf"), OnExists::Overwrite).await;
        assert_eq!(last_done(&ev).1, 1, "{ev:?}");
        assert_eq!(std::fs::metadata(&target).unwrap().gid(), other, "属组应该保持不变");
        assert_eq!(sha256(&target), mid_sum);
    } else {
        eprintln!("跳过：当前用户只在一个组里，测不了「属组不同」");
    }

    // 目标是一个链接：照原来那样写进它指向的文件，链接还是链接
    std::fs::write(remote.path().join("real.txt"), b"old").unwrap();
    symlink("real.txt", remote.path().join("alias.txt")).unwrap();
    let ev = transfer(&h, Direction::Upload, &mid, &format!("{rbase}/alias.txt"), OnExists::Overwrite).await;
    assert_eq!(last_done(&ev).1, 1, "{ev:?}");
    assert!(std::fs::symlink_metadata(remote.path().join("alias.txt")).unwrap().file_type().is_symlink());
    assert_eq!(sha256(&remote.path().join("real.txt")), mid_sum);

    // 文件夹不让建新文件（只有这个文件自己能写）：退回直接写，照样传得上去
    let ro = remote.path().join("ro");
    std::fs::create_dir(&ro).unwrap();
    std::fs::write(ro.join("f.txt"), b"old").unwrap();
    chmod(&ro, 0o555);
    let ev = transfer(&h, Direction::Upload, &mid, &format!("{rbase}/ro/f.txt"), OnExists::Overwrite).await;
    chmod(&ro, 0o755);
    assert_eq!(last_done(&ev).1, 1, "{ev:?}");
    assert_eq!(sha256(&ro.join("f.txt")), mid_sum);

    // 目标的名字已经是一个文件夹：说清楚（原来只有一句 Failure）
    std::fs::create_dir(remote.path().join("taken")).unwrap();
    let ev = transfer(&h, Direction::Upload, &small, &format!("{rbase}/taken"), OnExists::Overwrite).await;
    match ev.last() {
        Some(TransferEvent::Error { message, .. }) => {
            assert!(message.contains("服务器上写不了这个文件，服务器没有说原因") && message.contains("这个名字已经是一个文件夹了"), "{message}");
            assert!(!message.contains("Failure"), "{message}");
        }
        other => panic!("{other:?}"),
    }

    // ---- 下载，覆盖本机已有的文件 ----
    std::fs::write(remote.path().join("big.bin"), std::fs::read(&big).unwrap()).unwrap();
    let dst = local.path().join("report.bin");
    std::fs::write(&dst, b"old local").unwrap();
    chmod(&dst, 0o600);
    let (ch, _events) = progress_channel();
    let req = TransferRequest { direction: Direction::Download, local: dst.clone(), remote: format!("{rbase}/big.bin"), on_exists: OnExists::Overwrite };
    let task = tokio::spawn(sftp::run_transfer(h.clone(), req, ch));
    let part = local.path().join("report.bin.qimen-part");
    wait_async("应该已经在下载了", 20, || size_of(&part) > (1 << 20)).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(std::fs::read(&dst).unwrap(), b"old local", "取消之后本机原来的文件应该原样还在");
    assert!(!part.exists(), "没下载完的临时文件应该删掉");
    // 下载完：内容是新的，权限还是原来的，没有临时文件
    let ev = transfer(&h, Direction::Download, &dst, &format!("{rbase}/big.bin"), OnExists::Overwrite).await;
    assert_eq!(last_done(&ev).1, 1, "{ev:?}");
    assert_eq!(sha256(&dst), sha256(&big));
    assert_eq!(mode_of(&dst), 0o600);
    assert!(!part.exists());
}

#[tokio::test]
#[ignore]
async fn sftp_errors_say_what_went_wrong_instead_of_just_failure() {
    let (_s, _e, link) = sftp_link().await;
    let h = Arc::new(sftp::open(&link, "UTF-8").await.unwrap());
    let root = tempfile::tempdir().unwrap();
    let base = root.path().to_string_lossy().into_owned();
    std::fs::write(root.path().join("file.txt"), b"x").unwrap();
    std::fs::create_dir(root.path().join("dir")).unwrap();

    // 新建文件夹：已经有同名的了（服务器对这个只回一句 Failure）
    let e = sftp::mkdir(&h, &format!("{base}/dir")).await.unwrap_err().to_string();
    assert_eq!(e, "这里已经有一个叫「dir」的了，没有新建");
    let e = sftp::mkdir(&h, &format!("{base}/file.txt")).await.unwrap_err().to_string();
    assert_eq!(e, "这里已经有一个叫「file.txt」的了，没有新建");
    // 真的建得了的照常建
    sftp::mkdir(&h, &format!("{base}/dir/new")).await.unwrap();
    assert!(root.path().join("dir/new").is_dir());

    // 删一个文件夹，里面有一项删不掉：说清是哪一项
    let tree = root.path().join("tree");
    std::fs::create_dir_all(tree.join("keep")).unwrap();
    std::fs::write(tree.join("keep/pinned.txt"), b"x").unwrap();
    chmod(&tree.join("keep"), 0o555);
    let e = sftp::remove(&h, &format!("{base}/tree")).await.unwrap_err().to_string();
    chmod(&tree.join("keep"), 0o755);
    assert_eq!(e, format!("{base}/tree/keep/pinned.txt：没有权限"));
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

/// 可以一边看输出一边发输入的终端会话（`shell_with` 是把命令按固定的间隔一次发完的，等不了「传到一半」这种时机）
struct LiveShell {
    tx: mpsc::Sender<Input>,
    out: Arc<Mutex<Vec<u8>>>,
    task: tokio::task::JoinHandle<(CloseReason, String)>,
    link: Arc<super::client::Link>,
}

impl LiveShell {
    async fn open(hops: &[HopSpec], ctx: &ConnectCtx, asker: Arc<dyn Asker>, download_dir: PathBuf) -> Self {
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
        let opts =
            PtyOptions { cols: 120, rows: 40, encoding: "UTF-8".into(), session_tag: "itest".into(), download_dir, asker };
        let l = link.clone();
        let task = tokio::spawn(async move { run_shell(l, opts, chan, Arc::new(|_| {}), flow, rx).await });
        Self { tx, out, task, link }
    }

    async fn send(&self, s: &str) {
        self.tx.send(Input::Data(s.as_bytes().to_vec())).await.expect("会话已经结束");
    }

    fn bytes(&self) -> Vec<u8> {
        self.out.lock().unwrap().clone()
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes()).into_owned()
    }

    async fn wait_for(&self, what: &str, secs: u64) {
        for _ in 0..secs * 20 {
            if self.text().contains(what) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("没等到「{what}」；已收到的输出：\n{}", self.text());
    }

    /// 等会话结束
    async fn finish(self, secs: u64) -> (CloseReason, String, Vec<u8>) {
        let out = self.out.clone();
        let r = match tokio::time::timeout(Duration::from_secs(secs), self.task).await {
            Ok(r) => r.expect("会话任务异常"),
            Err(_) => panic!("会话超时；已收到的输出：\n{}", String::from_utf8_lossy(&out.lock().unwrap())),
        };
        self.link.disconnect().await;
        let bytes = out.lock().unwrap().clone();
        (r.0, r.1, bytes)
    }
}

/// 一个很大的文件（稀疏的，不占硬盘）：传它要好一会儿，才来得及在半路上停下
fn big_file(dir: &std::path::Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::File::create(&p).unwrap().set_len(1 << 30).unwrap();
    p
}

fn size_of(p: &std::path::Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

#[tokio::test]
#[ignore]
async fn zmodem_sz_download_stops_on_ctrl_c() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz");
        return;
    }
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();
    // 名字里带进程号：后面按名字找服务器上的 sz 进程时只会找到这次测试起的
    let name = format!("qimen-big-{}.bin", std::process::id());
    let big = big_file(src_dir.path(), &name);
    // 保存的文件夹里已经有一个同名的（旧版本）：传到一半停下，它应该原样还在
    let old = dst_dir.path().join(&name);
    std::fs::write(&old, b"the previous version").unwrap();
    let part = dst_dir.path().join(format!("{name}.qimen-part"));
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Text {
        value: Zeroizing::new(dst_dir.path().to_string_lossy().into_owned()),
        remember: false,
    }]));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let sh = LiveShell::open(&h, &c, asker, std::env::temp_dir()).await;
    sh.send(&format!("sz '{}'; echo SZ_EXIT=$?\n", big.display())).await;
    sh.wait_for(&format!("接收 {name}"), 20).await;
    // 第一个文件那一行告诉用户怎么停
    assert!(sh.text().contains("按 Ctrl+C 取消"), "{}", sh.text());
    wait_async("应该已经在收数据了", 20, || size_of(&part) > (1 << 20)).await;
    // 传输中敲的键不发给服务器，传完 / 停下之后也不会当成命令落进 shell
    sh.send("echo SHOULD_NOT_RUN\n").await;
    let t0 = std::time::Instant::now();
    sh.send("\u{3}").await;
    // 原来：按了没反应，一直传到完（1GB），这句话等不到
    sh.wait_for("已取消", 20).await;
    assert!(t0.elapsed() < Duration::from_secs(15), "{:?}", t0.elapsed());
    // 停下之后 shell 照常能用
    sh.send("echo AFTER_$((40+2)); exit\n").await;
    let (reason, _, out) = sh.finish(30).await;
    let text = String::from_utf8_lossy(&out);
    assert_eq!(reason, CloseReason::Exited, "{text}");
    assert!(text.contains(&format!("已取消。没收完的「{name}」没有保留")), "{text}");
    assert!(text.contains("AFTER_42"), "{text}");
    assert!(!text.contains("接收完成") && !text.contains("SHOULD_NOT_RUN"), "{text}");
    // sz 知道被中止了（退出码不是 0），没有留在服务器上；它退出之后 shell 说的话照常显示出来了
    assert_eq!(exit_code(&text, "SZ_EXIT"), Some(false), "{text}");
    wait_async("服务器上的 sz 应该已经退出", 10, || !alive(&format!("sz .*{name}"))).await;
    // 没收完的不留下；原来那个同名文件还是原来的内容
    assert!(!part.exists(), "没收完的临时文件应该删掉");
    assert_eq!(std::fs::read(&old).unwrap(), b"the previous version");
    // 停下之后对方还在路上的文件数据不能当成终端输出显示出来：里面全是 ZMODEM 的转义符（0x18）
    assert!(!out.contains(&0x18), "终端里出现了传输数据：共 {} 字节", out.len());
    assert!(out.len() < 256 * 1024, "终端输出太多：{} 字节", out.len());
}

#[tokio::test]
#[ignore]
async fn zmodem_transfer_ends_when_the_tab_is_closed() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz");
        return;
    }
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();
    let name = format!("qimen-close-{}.bin", std::process::id());
    let big = big_file(src_dir.path(), &name);
    let part = dst_dir.path().join(format!("{name}.qimen-part"));
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Text {
        value: Zeroizing::new(dst_dir.path().to_string_lossy().into_owned()),
        remember: false,
    }]));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let sh = LiveShell::open(&h, &c, asker, std::env::temp_dir()).await;
    sh.send(&format!("sz '{}'\n", big.display())).await;
    wait_async("应该已经在收数据了", 20, || size_of(&part) > (1 << 20)).await;
    // 关标签。原来：这一条排在队列里没人读，传输在后台一直传到完，会话也一直连着
    sh.tx.send(Input::Close).await.unwrap();
    let t0 = std::time::Instant::now();
    let (reason, msg, _) = sh.finish(15).await;
    assert_eq!((reason, msg.as_str()), (CloseReason::Closed, "已关闭"));
    assert!(t0.elapsed() < Duration::from_secs(10), "{:?}", t0.elapsed());
    assert!(!part.exists() && !dst_dir.path().join(&name).exists(), "没收完的文件不应该留下");
    wait_async("服务器上的 sz 应该已经退出", 10, || !alive(&format!("sz .*{name}"))).await;
}

#[tokio::test]
#[ignore]
async fn zmodem_stops_at_once_even_when_the_other_side_has_gone_quiet() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz");
        return;
    }
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();
    let name = format!("qimen-quiet-{}.bin", std::process::id());
    let big = big_file(src_dir.path(), &name);
    let part = dst_dir.path().join(format!("{name}.qimen-part"));
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Text {
        value: Zeroizing::new(dst_dir.path().to_string_lossy().into_owned()),
        remember: false,
    }]));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let sh = LiveShell::open(&h, &c, asker, std::env::temp_dir()).await;
    sh.send(&format!("sz '{}'; echo SZ_EXIT=$?\n", big.display())).await;
    wait_async("应该已经在收数据了", 20, || size_of(&part) > (1 << 20)).await;
    // 对方不动了（网络卡住了）：把这条连接在服务器那头的进程冻住，等路上的数据收完。
    // 不能去冻 sz 自己——交互式的 shell 会当成「任务被挂起」，接着往外输出提示符
    let mark = format!("sz .*{name}");
    let frozen = sshd_descendants(s.child.id());
    assert!(!frozen.is_empty(), "应该找得到这条连接的 sshd 进程");
    signal("-STOP", &frozen);
    let mut last = size_of(&part);
    let mut stalled = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let now = size_of(&part);
        if now == last {
            stalled = true;
            break;
        }
        last = now;
    }
    if !stalled {
        signal("-CONT", &frozen);
        panic!("数据应该停下来（连接没冻住？）");
    }
    // 这时候按 Ctrl+C：马上就停，不用等到「对方 10 秒没响应」那一下才发现
    let t0 = std::time::Instant::now();
    sh.send("\u{3}").await;
    sh.wait_for("已取消", 20).await;
    let took = t0.elapsed();
    signal("-CONT", &frozen);
    assert!(took < Duration::from_secs(6), "{took:?}");
    assert!(!part.exists(), "没收完的临时文件应该删掉");
    // 对方缓过来之后看到了中止，退出；shell 照常能用
    wait_async("sz 应该退出", 20, || exit_code(&sh.text(), "SZ_EXIT").is_some()).await;
    sh.send("echo AFTER_$((40+2)); exit\n").await;
    let (reason, _, out) = sh.finish(30).await;
    let text = String::from_utf8_lossy(&out);
    assert_eq!(reason, CloseReason::Exited, "{text}");
    assert!(text.contains("AFTER_42"), "{text}");
    assert_eq!(exit_code(&text, "SZ_EXIT"), Some(false), "{text}");
    wait_async("服务器上的 sz 应该已经退出", 10, || !alive(&mark)).await;
}

/// 这个 sshd 下面所有的 sshd 进程（每条连接一个，新版本的 OpenSSH 是两三层）。不包括 shell 和它起的程序
fn sshd_descendants(root: u32) -> Vec<String> {
    let mut found = Vec::new();
    let mut todo = vec![root.to_string()];
    while let Some(pid) = todo.pop() {
        let kids = Command::new("pgrep").args(["-P", &pid]).output().unwrap();
        for kid in String::from_utf8_lossy(&kids.stdout).split_whitespace() {
            let comm = Command::new("ps").args(["-o", "comm=", "-p", kid]).output().unwrap();
            if String::from_utf8_lossy(&comm.stdout).contains("sshd") {
                found.push(kid.to_string());
                todo.push(kid.to_string());
            }
        }
    }
    found
}

fn signal(sig: &str, pids: &[String]) {
    let _ = Command::new("kill").arg(sig).args(pids).status();
}

/// 输出里有没有 `NAME=<数字>`，以及是不是 0（命令行的回显里也有 `NAME=$?`，不能只找 `NAME=`）
fn exit_code(text: &str, name: &str) -> Option<bool> {
    text.split(&format!("{name}=")).skip(1).find_map(|rest| {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        (!digits.is_empty()).then_some(digits == "0")
    })
}

/// 问了不回答的「用户」（对话框开着，人不在）
struct NeverAnswers(Arc<std::sync::atomic::AtomicBool>);

impl Asker for NeverAnswers {
    fn ask(&self, _session: &str, _prompt: Prompt) -> super::prompt::BoxFuture<'_, crate::error::AppResult<Answer>> {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
#[ignore]
async fn zmodem_a_closed_tab_does_not_wait_for_the_save_dialog() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz");
        return;
    }
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let src_dir = tempfile::tempdir().unwrap();
    let name = format!("qimen-ask-{}.txt", std::process::id());
    std::fs::write(src_dir.path().join(&name), b"hello").unwrap();
    let asked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let sh = LiveShell::open(&h, &c, Arc::new(NeverAnswers(asked.clone())), std::env::temp_dir()).await;
    sh.send(&format!("sz '{}'\n", src_dir.path().join(&name).display())).await;
    // 「保存到哪」的对话框开着
    wait_async("应该问了保存到哪", 20, || asked.load(std::sync::atomic::Ordering::SeqCst)).await;
    // 这时候关标签：会话马上结束。原来要等这个提问超时（3 分钟），这期间会话一直连着、sz 一直等着
    sh.tx.send(Input::Close).await.unwrap();
    let t0 = std::time::Instant::now();
    let (reason, msg, _) = sh.finish(10).await;
    assert_eq!((reason, msg.as_str()), (CloseReason::Closed, "已关闭"));
    assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
    wait_async("服务器上的 sz 应该已经退出", 10, || !alive(&format!("sz .*{name}"))).await;
}

#[tokio::test]
#[ignore]
async fn zmodem_rz_upload_stops_on_ctrl_c() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz");
        return;
    }
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let name = format!("qimen-up-{}.bin", std::process::id());
    let big = big_file(local.path(), &name);
    let landed = remote.path().join(&name);
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Texts { values: vec![Zeroizing::new(big.to_string_lossy().into_owned())] }]));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let sh = LiveShell::open(&h, &c, asker, std::env::temp_dir()).await;
    sh.send(&format!("cd '{}' && rz -y; echo RZ_EXIT=$?\n", remote.path().display())).await;
    sh.wait_for(&format!("发送 {name}"), 20).await;
    assert!(sh.text().contains("按 Ctrl+C 取消"), "{}", sh.text());
    wait_async("应该已经在发数据了", 20, || size_of(&landed) > (1 << 20)).await;
    sh.send("echo SHOULD_NOT_RUN\n").await;
    let t0 = std::time::Instant::now();
    // ZMODEM 自己约定的中止键是 Ctrl+X，也认
    sh.send("\u{18}").await;
    sh.wait_for("已取消", 20).await;
    assert!(t0.elapsed() < Duration::from_secs(15), "{:?}", t0.elapsed());
    sh.send("echo AFTER_$((40+2)); exit\n").await;
    let (reason, _, out) = sh.finish(30).await;
    let text = String::from_utf8_lossy(&out);
    assert_eq!(reason, CloseReason::Exited, "{text}");
    // 收了一半的文件：各发行版自带的老版本 rz 留着不删（本机这个新版本会删），所以只能说「可能」
    assert!(text.contains(&format!("已取消。服务器上可能留着没传完的「{name}」，看一眼，有的话删掉或者重新传")), "{text}");
    assert!(size_of(&landed) < (1 << 30), "不应该传完");
    assert!(text.contains("AFTER_42"), "{text}");
    assert!(!text.contains("发送完成") && !text.contains("SHOULD_NOT_RUN"), "{text}");
    assert_eq!(exit_code(&text, "RZ_EXIT"), Some(false), "{text}");
    assert!(!out.contains(&0x18), "终端里出现了协议数据");
}

#[tokio::test]
#[ignore]
async fn zmodem_download_stops_when_sz_dies_midway() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz");
        return;
    }
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let src_dir = tempfile::tempdir().unwrap();
    let dst_dir = tempfile::tempdir().unwrap();
    let name = format!("qimen-szdead-{}.bin", std::process::id());
    let big = big_file(src_dir.path(), &name);
    let part = dst_dir.path().join(format!("{name}.qimen-part"));
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Text {
        value: Zeroizing::new(dst_dir.path().to_string_lossy().into_owned()),
        remember: false,
    }]));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let sh = LiveShell::open(&h, &c, asker, std::env::temp_dir()).await;
    // sz 后面跟一条会输出好几 KB 的命令：sz 没了之后来的东西够多，接收的状态机才会马上发现「这不是传输数据」
    // （只有短短一个提示符的话它认不出来，要等到一分钟没动静才放弃——这一点和原来一样，没有改）
    sh.send(&format!("sz '{}'; echo SZ_EXIT=$?; printf '%6000s\\n' | tr ' ' '#'\n", big.display())).await;
    wait_async("应该已经在收数据了", 20, || size_of(&part) > (1 << 20)).await;
    // 服务器上的 sz 中途被结束。它来得及的话退出之前会发一串 CAN（认得出来：「对方中止」）；
    // 来不及的话后面直接就是 shell 的输出（「对方发来的不是传输数据」）。两种都要马上收尾、说清楚
    assert!(Command::new("pkill").args(["-TERM", "-f", &format!("sz .*{name}")]).status().unwrap().success());
    let t0 = std::time::Instant::now();
    let said = |text: &str| {
        [super::zmodem::PEER_CANCELLED, super::zmodem::GARBLED].iter().any(|why| text.contains(&format!("{why}。没收完的「{name}」没有保留")))
    };
    wait_async("应该说清是对方那边停了", 20, || said(&sh.text())).await;
    assert!(t0.elapsed() < Duration::from_secs(8), "{:?}", t0.elapsed());
    assert!(!part.exists() && !dst_dir.path().join(&name).exists(), "没收完的文件不应该留下");
    // 它退出时说的话、之后的提示符照常显示；会话接着能用
    sh.send("echo AFTER_$((40+2)); exit\n").await;
    let (reason, _, out) = sh.finish(30).await;
    let text = String::from_utf8_lossy(&out);
    assert_eq!(reason, CloseReason::Exited, "{text}");
    assert!(text.contains("AFTER_42"), "{text}");
    // sz 没了之后 shell 说的话没有被吞掉
    assert_eq!(exit_code(&text, "SZ_EXIT"), Some(false), "{text}");
    assert!(text.contains(&"#".repeat(200)), "{text}");
    assert!(!out.contains(&0x18), "终端里出现了传输数据 / 中止序列");
}

/// 换一个发送窗口，用完放回去（测试是一条一条跑的）
struct SendWindow;

impl SendWindow {
    fn set(n: usize) -> Self {
        super::zmodem::TEST_SEND_WINDOW.store(n, std::sync::atomic::Ordering::SeqCst);
        Self
    }
}

impl Drop for SendWindow {
    fn drop(&mut self) {
        super::zmodem::TEST_SEND_WINDOW.store(0, std::sync::atomic::Ordering::SeqCst);
    }
}

#[tokio::test]
#[ignore]
async fn zmodem_upload_keeps_reading_the_other_side_while_sending() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz");
        return;
    }
    // rz 收文件时终端开着流控：数据来得快，终端就不停地往回发 XOFF / XON，每个都是单独的一条。
    // 发的时候不收的话，这条通道的队列（100 条）一满，整条 SSH 连接就卡死——
    // 一口气发得越多越容易撞上，所以这里把发送窗口放到很大（1MB）来验
    let _w = SendWindow::set(1024);
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let f = local.path().join("wide.bin");
    write_pattern(&f, 6 * 1024 * 1024 + 11);
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Texts { values: vec![Zeroizing::new(f.to_string_lossy().into_owned())] }]));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let script = format!("cd '{}' && rz -y; echo RZ_EXIT=$?; exit\n", remote.path().display());
    let (_, _, out) = shell_with(&h, &c, "UTF-8", &script, asker, std::env::temp_dir()).await;
    let text = String::from_utf8_lossy(&out);
    assert!(text.contains("发送完成：1 个文件"), "{text}");
    assert_eq!(exit_code(&text, "RZ_EXIT"), Some(true), "{text}");
    assert_eq!(sha256(&f), sha256(&remote.path().join("wide.bin")));
}

#[tokio::test]
#[ignore]
async fn zmodem_upload_stops_when_rz_dies_midway() {
    if !has_lrzsz() {
        eprintln!("跳过：未安装 lrzsz");
        return;
    }
    let s = sshd("", "ed25519");
    let e = env();
    let c = ctx(&e, Arc::new(ScriptedAsker::new(vec![accept(false)])));
    let local = tempfile::tempdir().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let name = format!("qimen-dead-{}.bin", std::process::id());
    let big = big_file(local.path(), &name);
    let landed = remote.path().join(&name);
    let asker = Arc::new(ScriptedAsker::new(vec![Answer::Texts { values: vec![Zeroizing::new(big.to_string_lossy().into_owned())] }]));
    let h = [hop("srv", s.port, key_auth("ed25519_plain", None))];
    let sh = LiveShell::open(&h, &c, asker, std::env::temp_dir()).await;
    // 给 rz 带一个只有这次测试才有的参数，好按命令行找到它（-M 只有和 -m 一起用才起作用，单独带着没有影响）
    let mark = format!("rz -y -M {}", 100_000 + std::process::id());
    sh.send(&format!("cd '{}' && {mark}; echo RZ_EXIT=$?\n", remote.path().display())).await;
    sh.wait_for(&format!("发送 {name}"), 20).await;
    wait_async("应该已经在发数据了", 20, || size_of(&landed) > (1 << 20)).await;
    // rz 中途没了（被管理员结束）。它退出之前的中止序列有时候发得出来（「对方中止」），
    // 有时候一个字都没有、后面直接是 shell 的输出（「对方…不再确认」）——在本机的 lrzsz 上两种都见过。
    // 原来第二种是：把 shell 的输出当杂音跳过，干等一分钟才说「对方长时间无响应」
    assert!(Command::new("pkill").args(["-TERM", "-f", &mark]).status().unwrap().success());
    let t0 = std::time::Instant::now();
    wait_async("应该说清是对方那边停了", 30, || {
        let text = sh.text();
        text.contains(super::zmodem::PEER_CANCELLED) || text.contains("对方发来的不是传输数据，也不再确认")
    })
    .await;
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
    assert!(sh.text().contains(&format!("服务器上可能留着没传完的「{name}」")), "{}", sh.text());
    // rz 退出之后 shell 说的话没有被吞掉
    wait_async("shell 的输出应该显示出来", 10, || exit_code(&sh.text(), "RZ_EXIT") == Some(false)).await;
    // 会话照常能用。先按一下 Ctrl+C：rz 退出之后、我们停下之前发过去的那一点文件内容落在了命令行上
    sh.send("\u{3}").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    sh.send("echo AFTER_$((40+2)); exit\n").await;
    let (reason, _, out) = sh.finish(40).await;
    let text = String::from_utf8_lossy(&out);
    assert_eq!(reason, CloseReason::Exited, "{}", &text[text.len().saturating_sub(600)..]);
    assert!(text.contains("AFTER_42"), "{}", &text[text.len().saturating_sub(600)..]);
    assert!(!text.contains("发送完成"), "不应该传完");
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
