//! 测试用的一次性密钥：首次使用时在临时目录生成，不进仓库。
//!
//! 生成的文件（口令统一为 `test-pass`）：
//! - `ed25519_plain` / `ed25519_enc`：OpenSSH 格式
//! - `rsa_pem_plain` / `rsa_pem_enc`：传统 PEM（`BEGIN RSA PRIVATE KEY`）
//! - `ecdsa_pkcs8_enc`：PKCS#8 加密（macOS ssh-keygen 导出为显式曲线参数）
//! - `rsa_pkcs8_3des_enc`：PKCS#8 + PBKDF2-HMAC-SHA1 + 3DES（需要 openssl，缺失时不生成）
//! - `ed25519_plain.ppk`：由 `ed25519_plain` 转换的 PuTTY PPK v2
//!
//! 依赖系统自带的 ssh-keygen（macOS、Linux、Windows 10+ 都有）。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use hmac::{Hmac, KeyInit, Mac};
use sha1::{Digest, Sha1};

pub const PASS: &str = "test-pass";

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// 测试密钥目录（同一测试进程内只生成一次）
pub fn dir() -> &'static Path {
    DIR.get_or_init(|| {
        // 测试进程结束后由系统清理临时目录；不在这里删除，避免并行测试仍在读取
        let d = tempfile::Builder::new().prefix("qimen-testkeys-").tempdir().unwrap().keep();
        let keygen = |args: &[&str], name: &str| {
            let out = d.join(name);
            let st = Command::new("ssh-keygen")
                .args(["-q", "-C", "qimen-test"])
                .args(args)
                .arg("-f")
                .arg(&out)
                .status()
                .expect("需要 ssh-keygen 才能运行该测试");
            assert!(st.success(), "ssh-keygen 生成 {name} 失败");
        };
        keygen(&["-t", "ed25519", "-N", ""], "ed25519_plain");
        keygen(&["-t", "ed25519", "-N", PASS], "ed25519_enc");
        keygen(&["-t", "rsa", "-b", "2048", "-m", "PEM", "-N", ""], "rsa_pem_plain");
        keygen(&["-t", "rsa", "-b", "2048", "-m", "PEM", "-N", PASS], "rsa_pem_enc");
        keygen(&["-t", "ecdsa", "-b", "256", "-m", "PKCS8", "-N", PASS], "ecdsa_pkcs8_enc");
        make_pkcs8_3des(&d);
        let ppk = to_ppk_v2(&std::fs::read_to_string(d.join("ed25519_plain")).unwrap());
        std::fs::write(d.join("ed25519_plain.ppk"), ppk).unwrap();
        d
    })
}

pub fn path(name: &str) -> PathBuf {
    dir().join(name)
}

pub fn read(name: &str) -> String {
    std::fs::read_to_string(path(name)).unwrap_or_else(|e| panic!("读取测试密钥 {name}：{e}"))
}

pub fn has(name: &str) -> bool {
    path(name).exists()
}

fn make_pkcs8_3des(d: &Path) {
    let tmp = d.join("rsa_tmp.pem");
    let ok = Command::new("openssl")
        .args(["genpkey", "-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048", "-out"])
        .arg(&tmp)
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
        && Command::new("openssl")
            .args(["pkcs8", "-topk8", "-v2", "des3", "-v2prf", "hmacWithSHA1", "-passout"])
            .arg(format!("pass:{PASS}"))
            .arg("-in")
            .arg(&tmp)
            .arg("-out")
            .arg(d.join("rsa_pkcs8_3des_enc"))
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
    let _ = std::fs::remove_file(&tmp);
    if !ok {
        eprintln!("未找到 openssl，跳过 PKCS#8 3DES 测试密钥");
    }
}

fn ssh_string(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
}

fn read_string<'a>(b: &'a [u8], pos: &mut usize) -> &'a [u8] {
    let n = u32::from_be_bytes(b[*pos..*pos + 4].try_into().unwrap()) as usize;
    let s = &b[*pos + 4..*pos + 4 + n];
    *pos += 4 + n;
    s
}

/// 未加密 OpenSSH ed25519 私钥 → PuTTY PPK v2（按 PuTTY 文档：公钥块、私钥块、HMAC-SHA1 校验）
fn to_ppk_v2(openssh: &str) -> String {
    let body: String = openssh.lines().filter(|l| !l.starts_with("-----")).collect();
    let b = B64.decode(body).unwrap();
    let mut pos = b"openssh-key-v1\0".len();
    read_string(&b, &mut pos); // cipher
    read_string(&b, &mut pos); // kdf
    read_string(&b, &mut pos); // kdf options
    pos += 4; // 密钥数量
    let public = read_string(&b, &mut pos).to_vec();
    let private_section = read_string(&b, &mut pos);
    let mut p = 8; // 两个 checkint
    read_string(private_section, &mut p); // 类型
    read_string(private_section, &mut p); // 公钥
    let secret = read_string(private_section, &mut p); // 64 字节：种子 + 公钥
    let mut private = Vec::new();
    ssh_string(&mut private, &secret[..32]);

    let comment = "qimen-test";
    let mac_key = Sha1::digest(b"putty-private-key-file-mac-key");
    let mut mac_data = Vec::new();
    for part in [b"ssh-ed25519".as_slice(), b"none", comment.as_bytes(), &public, &private] {
        ssh_string(&mut mac_data, part);
    }
    let mut mac = Hmac::<Sha1>::new_from_slice(&mac_key).unwrap();
    mac.update(&mac_data);
    let mac_hex: String = mac.finalize().into_bytes().iter().map(|x| format!("{x:02x}")).collect();

    let wrap = |data: &[u8]| -> Vec<String> {
        let t = B64.encode(data);
        t.as_bytes().chunks(64).map(|c| String::from_utf8(c.to_vec()).unwrap()).collect()
    };
    let (pl, vl) = (wrap(&public), wrap(&private));
    let mut out = vec![
        "PuTTY-User-Key-File-2: ssh-ed25519".to_string(),
        "Encryption: none".into(),
        format!("Comment: {comment}"),
        format!("Public-Lines: {}", pl.len()),
    ];
    out.extend(pl);
    out.push(format!("Private-Lines: {}", vl.len()));
    out.extend(vl);
    out.push(format!("Private-MAC: {mac_hex}"));
    out.join("\n") + "\n"
}
