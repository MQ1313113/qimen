//! 主机指纹校验。
//!
//! - 系统 `~/.ssh/known_hosts`：只读。命令行 ssh 连过的服务器直接信任。
//! - Qimen 自己的 `known_hosts`（应用数据目录）：用户在 Qimen 里确认的指纹写在这里，不改动系统文件。
//!
//! 支持 OpenSSH 格式的常见写法：`|1|salt|hash` 哈希主机名、`[host]:port`、逗号分隔多个主机、
//! `*` / `?` 通配符、`!` 否定、`@revoked` 吊销标记；`@cert-authority` 行忽略（Qimen 不使用主机证书）。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use hmac::{Hmac, KeyInit, Mac};
use russh::keys::{HashAlg, PublicKey};
use sha1::Sha1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyStatus {
    Trusted,
    /// 从未记录过这台主机（或只记录过别的密钥类型）
    Unknown,
    /// 记录过同类型但不同的密钥：可能是重装了系统，也可能是中间人攻击
    Changed {
        old_fingerprint: String,
    },
    /// 密钥在 `@revoked` 列表里
    Revoked,
}

pub struct KnownHosts {
    system: Option<PathBuf>,
    app: PathBuf,
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// known_hosts 里的主机写法：默认端口只写主机名，其他端口写 `[host]:port`
fn host_entry(host: &str, port: u16) -> String {
    if port == 22 { host.to_string() } else { format!("[{host}]:{port}") }
}

/// 通配符匹配（`*` 任意串，`?` 单个字符），忽略大小写
fn wildcard(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

fn hashed_match(entry: &str, name: &str) -> bool {
    let mut parts = entry.trim_start_matches("|1|").splitn(2, '|');
    let (Some(salt), Some(hash)) = (parts.next(), parts.next()) else { return false };
    let (Ok(salt), Ok(hash)) = (B64.decode(salt), B64.decode(hash)) else { return false };
    let Ok(mut mac) = Hmac::<Sha1>::new_from_slice(&salt) else { return false };
    mac.update(name.as_bytes());
    mac.verify_slice(&hash).is_ok()
}

/// 主机字段是否匹配。OpenSSH 规则：任一否定模式命中即不匹配。
fn hosts_match(field: &str, name: &str) -> bool {
    let mut matched = false;
    for pat in field.split(',') {
        if let Some(neg) = pat.strip_prefix('!') {
            if wildcard(neg, name) {
                return false;
            }
        } else if pat.starts_with("|1|") {
            matched |= hashed_match(pat, name);
        } else {
            matched |= wildcard(pat, name);
        }
    }
    matched
}

struct Entry {
    revoked: bool,
    key: PublicKey,
}

/// 读取文件中与该主机匹配的条目。文件不存在或某行格式有误都不报错（跳过）。
fn matching_entries(path: &Path, name: &str) -> Vec<Entry> {
    let Ok(text) = fs::read_to_string(path) else { return vec![] };
    let mut out = vec![];
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let mut first = fields.next().unwrap_or_default();
        let mut revoked = false;
        if first.starts_with('@') {
            match first {
                "@revoked" => revoked = true,
                _ => continue, // @cert-authority 等
            }
            first = fields.next().unwrap_or_default();
        }
        let (Some(_algo), Some(b64)) = (fields.next(), fields.next()) else { continue };
        if !hosts_match(first, name) {
            continue;
        }
        if let Ok(key) = russh::keys::parse_public_key_base64(b64) {
            out.push(Entry { revoked, key });
        }
    }
    out
}

impl KnownHosts {
    pub fn new(app_file: PathBuf) -> Self {
        let system = std::env::home_dir().map(|h| h.join(".ssh").join("known_hosts"));
        Self { system, app: app_file }
    }

    #[cfg(test)]
    pub fn with_paths(system: Option<PathBuf>, app: PathBuf) -> Self {
        Self { system, app }
    }

    pub fn check(&self, host: &str, port: u16, key: &PublicKey) -> HostKeyStatus {
        let name = host_entry(host, port);
        let mut entries = matching_entries(&self.app, &name);
        if let Some(sys) = &self.system {
            entries.extend(matching_entries(sys, &name));
        }
        // 吊销优先；其次只要有一条相同的密钥就信任；同类型不同密钥才算「已变更」
        if entries.iter().any(|e| e.revoked && e.key.key_data() == key.key_data()) {
            return HostKeyStatus::Revoked;
        }
        let live: Vec<&Entry> = entries.iter().filter(|e| !e.revoked).collect();
        if live.iter().any(|e| e.key.key_data() == key.key_data()) {
            return HostKeyStatus::Trusted;
        }
        match live.iter().find(|e| e.key.algorithm() == key.algorithm()) {
            Some(old) => HostKeyStatus::Changed { old_fingerprint: fingerprint(&old.key) },
            None => HostKeyStatus::Unknown,
        }
    }

    /// 保存到 Qimen 自己的文件；同一主机同类型的旧条目先删除。
    pub fn save(&self, host: &str, port: u16, key: &PublicKey) -> std::io::Result<()> {
        let name = host_entry(host, port);
        let algo = key.algorithm();
        let existing = fs::read_to_string(&self.app).unwrap_or_default();
        let mut kept: Vec<&str> = existing
            .lines()
            .filter(|line| {
                let mut f = line.split_whitespace();
                let (Some(h), Some(_), Some(b64)) = (f.next(), f.next(), f.next()) else { return true };
                let same_host = !h.starts_with('@') && hosts_match(h, &name);
                let same_algo =
                    russh::keys::parse_public_key_base64(b64).map(|k| k.algorithm() == algo).unwrap_or(false);
                !(same_host && same_algo)
            })
            .collect();
        let openssh = key.to_openssh().map_err(std::io::Error::other)?;
        let mut parts = openssh.split_whitespace();
        let line = format!("{name} {} {}", parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        kept.push(&line);

        if let Some(dir) = self.app.parent() {
            fs::create_dir_all(dir)?;
        }
        // 先写临时文件再改名，避免写到一半崩溃导致文件损坏
        let tmp = self.app.with_extension("tmp");
        {
            let mut f = fs::File::create(&tmp)?;
            for l in &kept {
                writeln!(f, "{l}")?;
            }
            f.sync_all()?;
        }
        fs::rename(&tmp, &self.app)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED_A: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";
    const ED_B: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIA6rWI3G1sz07DnfFlrouTcysQlj2P+jpNSOEWD9OJ3X";

    fn key(b64: &str) -> PublicKey {
        russh::keys::parse_public_key_base64(b64).unwrap()
    }

    fn hashed(name: &str) -> String {
        let salt = b"0123456789abcdefghij";
        let mut mac = Hmac::<Sha1>::new_from_slice(salt).unwrap();
        mac.update(name.as_bytes());
        format!("|1|{}|{}", B64.encode(salt), B64.encode(mac.finalize().into_bytes()))
    }

    #[test]
    fn wildcard_rules() {
        assert!(wildcard("*.example.com", "web.EXAMPLE.com"));
        assert!(wildcard("10.0.0.?", "10.0.0.7"));
        assert!(!wildcard("10.0.0.?", "10.0.0.17"));
        assert!(hosts_match("*.corp,!bad.corp", "ok.corp"));
        assert!(!hosts_match("*.corp,!bad.corp", "bad.corp"));
    }

    #[test]
    fn statuses_from_system_file() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        fs::write(
            &sys,
            format!(
                "# comment\n\n{}\tssh-ed25519   {ED_A}  host-a\n[gw.local]:2222,10.1.1.1 ssh-ed25519 {ED_A}\n@cert-authority *.corp ssh-ed25519 {ED_B}\n@revoked evil ssh-ed25519 {ED_B}\ngarbage line\n",
                hashed("hashed.example")
            ),
        )
        .unwrap();
        let kh = KnownHosts::with_paths(Some(sys), dir.path().join("app"));

        assert_eq!(kh.check("hashed.example", 22, &key(ED_A)), HostKeyStatus::Trusted);
        assert_eq!(kh.check("gw.local", 2222, &key(ED_A)), HostKeyStatus::Trusted);
        // 同一主机名、不同端口视为不同主机
        assert_eq!(kh.check("gw.local", 22, &key(ED_A)), HostKeyStatus::Unknown);
        assert!(matches!(kh.check("hashed.example", 22, &key(ED_B)), HostKeyStatus::Changed { .. }));
        assert_eq!(kh.check("x.corp", 22, &key(ED_B)), HostKeyStatus::Unknown);
        assert_eq!(kh.check("evil", 22, &key(ED_B)), HostKeyStatus::Revoked);
    }

    #[test]
    fn save_replaces_same_algorithm_and_keeps_system_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let sys = dir.path().join("sys");
        fs::write(&sys, format!("srv ssh-ed25519 {ED_A}\n")).unwrap();
        let before = fs::read(&sys).unwrap();
        let kh = KnownHosts::with_paths(Some(sys.clone()), dir.path().join("sub/app"));

        // 服务器重装后换了密钥：用户确认更新
        assert!(matches!(kh.check("srv", 22, &key(ED_B)), HostKeyStatus::Changed { .. }));
        kh.save("srv", 22, &key(ED_B)).unwrap();
        assert_eq!(kh.check("srv", 22, &key(ED_B)), HostKeyStatus::Trusted);
        kh.save("srv", 22, &key(ED_B)).unwrap();
        kh.save("other", 2200, &key(ED_A)).unwrap();
        let app = fs::read_to_string(dir.path().join("sub/app")).unwrap();
        assert_eq!(app.lines().count(), 2, "{app}");
        assert!(app.contains("[other]:2200 ssh-ed25519 "));
        assert_eq!(fs::read(&sys).unwrap(), before, "不得修改系统 known_hosts");
    }
}
