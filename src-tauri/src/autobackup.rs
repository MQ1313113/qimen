//! 定时自动备份（2026-12-23 用户要求：之前清理时配置全没了、又没有备份）。
//!
//! 每一份都是标准的 `.qimen-backup`（和「导出备份」同一种文件），
//! 在「从备份恢复…」里直接能用，换电脑也能用。
//!
//! - 设置在数据目录的 `auto-backup.json`（600）：开没开、存到哪个文件夹、多久一次、留几份、上次的结果。
//!   用「用口令加密」时，口令用主密钥加密后放在里面（AAD `auto-backup|password`），**明文只进不出**。
//! - 三种加密方式（2026-12-23 用户要求）：
//!   - `password`：用口令加密，换电脑也能恢复；
//!   - `keychain`（默认）：不设口令，用本机钥匙串里的主密钥加密（`backup::Lock::Keychain`），恢复不用输口令，但只能在这台电脑上恢复；
//!   - `plain`：不加密（`backup::Lock::Plain`），任何电脑都能直接恢复——**文件里的所有密码都是明文**，谁拿到文件谁就能看。
//! - 什么时候做由界面定时来问（`run(force = false)`）：没开、没到时间直接返回，不碰钥匙串。
//! - 三条护栏：
//!   ① 配置是空的（没有连接、部署、片段、收藏）就不备份——不然「清理」之后自动备份会拿空的把好的挤掉；
//!   ② 内容和上一份一样就不写新文件（指纹见 `backup::export_with_digest`）；
//!   ③ 只删自己写的旧文件（`qimen-auto-*.qimen-backup`），文件夹里别的东西一律不碰。
//! - 不许放在 Qimen 自己的数据目录里：那个目录被清掉时备份会跟着没。
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

use crate::backup::BackupSummary;
use crate::error::{AppError, AppResult};
use crate::secret::Vault;
use crate::store::Store;

const PREFIX: &str = "qimen-auto-";
const SUFFIX: &str = ".qimen-backup";
const AAD: &str = "auto-backup|password";
/// 失败之后多久再试（不按间隔等：间隔是一周的话，一次失败就等一周太久）
const RETRY_MS: i64 = 60 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SealedPw {
    nonce: String,
    ciphertext: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    enabled: bool,
    dir: String,
    interval_hours: u32,
    keep: u32,
    #[serde(default)]
    password: Option<SealedPw>,
    /// password / keychain / plain；老设置文件里没有这一项时按有没有口令推
    #[serde(default)]
    mode: Option<String>,
    /// 上次看过（写了、内容没变、空的都算）
    #[serde(default)]
    last_checked_at: Option<i64>,
    /// 上次真的写出一份文件
    #[serde(default)]
    last_at: Option<i64>,
    #[serde(default)]
    last_file: Option<String>,
    #[serde(default)]
    last_digest: Option<String>,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    last_note: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub enabled: bool,
    /// 老的字段（只有两种方式时）：true = 口令，false = 钥匙串。新界面同时送 `mode`
    #[serde(default)]
    pub use_password: Option<bool>,
    /// password / keychain / plain；没给时按 `use_password` 推
    #[serde(default)]
    pub mode: Option<String>,
    pub dir: String,
    pub interval_hours: u32,
    pub keep: u32,
}

impl Settings {
    fn mode(&self) -> AppResult<&'static str> {
        match self.mode.as_deref() {
            Some("password") => Ok("password"),
            Some("keychain") => Ok("keychain"),
            Some("plain") => Ok("plain"),
            None if self.use_password.unwrap_or(false) => Ok("password"),
            None => Ok("keychain"),
            Some(m) => Err(AppError::Invalid(format!("不认识的加密方式：{m}"))),
        }
    }
}

fn mode_of(mode: Option<&str>, has_password: bool) -> &'static str {
    match mode {
        Some("plain") => "plain",
        Some("keychain") => "keychain",
        Some("password") => "password",
        None if has_password => "password",
        _ => "keychain",
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileItem {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub modified_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub enabled: bool,
    pub dir: String,
    pub default_dir: String,
    pub interval_hours: u32,
    pub keep: u32,
    pub has_password: bool,
    /// password / keychain / plain
    pub mode: &'static str,
    pub last_checked_at: Option<i64>,
    pub last_at: Option<i64>,
    pub last_file: Option<String>,
    pub last_error: Option<String>,
    pub last_note: Option<String>,
    // 这里**不放**备份文件夹里的文件清单：列它要读用户选的文件夹（默认在「文稿」里），
    // 打开设置时一读就会弹 macOS「想访问文稿文件夹」的权限框。清单另走 `files()`（命令 `backup_auto_files`）。
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunOutcome {
    /// disabled / notDue / written / unchanged / empty
    pub kind: &'static str,
    pub file: Option<String>,
    pub summary: Option<BackupSummary>,
    pub message: String,
}

pub struct AutoBackup {
    config: PathBuf,
    data_dir: PathBuf,
    default_dir: PathBuf,
    lock: Mutex<()>,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// 先写临时文件、设好权限再改名：写到一半断电不会留下半个文件
fn write_private(path: &Path, bytes: &[u8]) -> AppResult<()> {
    let part = path.with_extension(format!("{}.qimen-part", path.extension().and_then(|e| e.to_str()).unwrap_or("")));
    {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&part)?;
        use std::io::Write;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&part, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })?;
    Ok(())
}

fn is_ours(name: &str) -> bool {
    name.starts_with(PREFIX) && name.ends_with(SUFFIX)
}

impl AutoBackup {
    pub fn new(config: PathBuf, data_dir: PathBuf, default_dir: PathBuf) -> Self {
        AutoBackup { config, data_dir, default_dir, lock: Mutex::new(()) }
    }

    fn load(&self) -> Stored {
        std::fs::read(&self.config).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| Stored {
            enabled: false,
            dir: String::new(),
            interval_hours: 24,
            keep: 30,
            password: None,
            mode: None,
            last_checked_at: None,
            last_at: None,
            last_file: None,
            last_digest: None,
            last_error: None,
            last_note: None,
        })
    }

    fn save_stored(&self, s: &Stored) -> AppResult<()> {
        if let Some(d) = self.config.parent() {
            std::fs::create_dir_all(d)?;
        }
        write_private(&self.config, &serde_json::to_vec_pretty(s).map_err(|e| AppError::Internal(e.to_string()))?)
    }

    fn dir_of(&self, s: &Stored) -> PathBuf {
        if s.dir.trim().is_empty() { self.default_dir.clone() } else { PathBuf::from(s.dir.trim()) }
    }

    fn files_in(dir: &Path) -> Vec<FileItem> {
        let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
        let mut v: Vec<FileItem> = rd
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_string();
                if !is_ours(&name) {
                    return None;
                }
                let m = e.metadata().ok()?;
                if !m.is_file() {
                    return None;
                }
                let modified_at = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0);
                Some(FileItem { path: e.path().to_string_lossy().into_owned(), name, size: m.len(), modified_at })
            })
            .collect();
        // 文件名里就是时间，按名字倒排 = 新的在前
        v.sort_by(|a, b| b.name.cmp(&a.name));
        v
    }

    /// 现在的设置和上次的结果。**只读数据目录里的 auto-backup.json，不碰备份文件夹**（见 `Status` 的说明）
    pub fn status(&self) -> Status {
        let s = self.load();
        Status {
            enabled: s.enabled,
            dir: s.dir.clone(),
            default_dir: self.default_dir.to_string_lossy().into_owned(),
            interval_hours: s.interval_hours,
            keep: s.keep,
            has_password: s.password.is_some(),
            mode: mode_of(s.mode.as_deref(), s.password.is_some()),
            last_checked_at: s.last_checked_at,
            last_at: s.last_at,
            last_file: s.last_file,
            last_error: s.last_error,
            last_note: s.last_note,
        }
    }

    /// 备份文件夹里自动写的备份，新的在前（最多 50 个）。**会读用户的文件夹**（默认在「文稿」里），
    /// 只在用户主动要看、或者刚做完一次备份时调；打开设置时不调。
    pub fn files(&self) -> Vec<FileItem> {
        let s = self.load();
        let mut v = Self::files_in(&self.dir_of(&s));
        v.truncate(50);
        v
    }

    /// 保存设置。`password` 有值 = 换口令（要用主密钥加密，所以要 vault）；没值 = 口令不变
    pub fn save(&self, settings: &Settings, password: Option<&str>, vault: impl FnOnce() -> AppResult<std::sync::Arc<Vault>>) -> AppResult<Status> {
        let _g = self.lock.lock().map_err(|_| AppError::Internal("自动备份锁已损坏".into()))?;
        if !(1..=24 * 31).contains(&settings.interval_hours) {
            return Err(AppError::Invalid("备份间隔要在 1 小时到 31 天之间".into()));
        }
        if !(1..=365).contains(&settings.keep) {
            return Err(AppError::Invalid("保留份数要在 1 到 365 之间".into()));
        }
        let dir = settings.dir.trim();
        if !dir.is_empty() {
            let p = Path::new(dir);
            if !p.is_absolute() {
                return Err(AppError::Invalid("备份文件夹要写完整路径".into()));
            }
            if p.starts_with(&self.data_dir) {
                return Err(AppError::Invalid("备份不要放在 Qimen 自己的数据目录里：那个目录被清掉时，备份会跟着一起没。换一个文件夹（最好是网盘同步的文件夹或者另一块盘）".into()));
            }
        }
        let mode = settings.mode()?;
        let mut s = self.load();
        if mode == "password" {
            if let Some(pw) = password {
                if pw.chars().count() < 6 {
                    return Err(AppError::Invalid("备份口令至少 6 个字符".into()));
                }
                let sealed = vault()?.seal(AAD, pw.as_bytes())?;
                s.password = Some(SealedPw { nonce: B64.encode(sealed.nonce), ciphertext: B64.encode(sealed.ciphertext) });
                // 口令换了，指纹跟着变；下一次一定写一份新的（用新口令加密）
                s.last_digest = None;
            }
            if s.password.is_none() {
                return Err(AppError::Invalid("选了「用口令加密」就要填一个口令；不想记口令可以选「不设口令」或「不加密」".into()));
            }
        } else if s.password.is_some() {
            // 改成不设口令 / 不加密：存着的口令清掉
            s.password = None;
            s.last_digest = None;
        }
        s.mode = Some(mode.to_string());
        let moved = s.dir.trim() != dir;
        s.enabled = settings.enabled;
        s.dir = dir.to_string();
        s.interval_hours = settings.interval_hours;
        s.keep = settings.keep;
        if moved {
            // 换了文件夹：新文件夹里还没有，下一次照常写
            s.last_digest = None;
        }
        s.last_error = None;
        self.save_stored(&s)?;
        drop(_g);
        Ok(self.status())
    }

    /// 做一次。`force` = 「立即备份」：不看开没开、到没到时间（还是要有口令）
    pub fn run(&self, store: &Mutex<Store>, vault: impl FnOnce() -> AppResult<std::sync::Arc<Vault>>, flash: Option<serde_json::Value>, force: bool) -> AppResult<RunOutcome> {
        self.run_at(store, vault, flash, force, now_ms())
    }

    fn run_at(&self, store: &Mutex<Store>, vault: impl FnOnce() -> AppResult<std::sync::Arc<Vault>>, flash: Option<serde_json::Value>, force: bool, now: i64) -> AppResult<RunOutcome> {
        let _g = self.lock.lock().map_err(|_| AppError::Internal("自动备份锁已损坏".into()))?;
        let mut s = self.load();
        let out = |kind, message: String| Ok(RunOutcome { kind, file: None, summary: None, message });
        if !force && !s.enabled {
            return out("disabled", "自动备份没有打开".into());
        }
        if !force && s.last_checked_at.is_some_and(|t| now - t < s.interval_hours as i64 * HOUR_MS) {
            return out("notDue", "还没到时间".into());
        }
        let sealed = s.password.clone();
        match self.do_run(&mut s, store, vault, sealed.as_ref(), flash, now) {
            Ok(o) => {
                s.last_checked_at = Some(now);
                s.last_error = None;
                s.last_note = Some(o.message.clone());
                self.save_stored(&s)?;
                Ok(o)
            }
            Err(e) => {
                // 一小时后再试（间隔更短的照间隔）
                let wait = (s.interval_hours as i64 * HOUR_MS).min(RETRY_MS);
                s.last_checked_at = Some(now - s.interval_hours as i64 * HOUR_MS + wait);
                s.last_error = Some(e.to_string());
                let _ = self.save_stored(&s);
                Err(e)
            }
        }
    }

    fn do_run(&self, s: &mut Stored, store: &Mutex<Store>, vault: impl FnOnce() -> AppResult<std::sync::Arc<Vault>>, sealed: Option<&SealedPw>, flash: Option<serde_json::Value>, now: i64) -> AppResult<RunOutcome> {
        let vault = vault()?;
        let pw = match sealed {
            Some(sealed) => {
                let nonce = B64.decode(&sealed.nonce).map_err(|_| AppError::SecretUnavailable)?;
                let ct = B64.decode(&sealed.ciphertext).map_err(|_| AppError::SecretUnavailable)?;
                let pw = vault.open(AAD, &nonce, &ct).map_err(|_| AppError::Invalid("读不出保存的备份口令（系统钥匙串里的主密钥换过了）。到设置里重新填一次备份口令".into()))?;
                Some(zeroize::Zeroizing::new(std::str::from_utf8(&pw).map_err(|_| AppError::SecretUnavailable)?.to_string()))
            }
            None => None,
        };
        let lock = match mode_of(s.mode.as_deref(), sealed.is_some()) {
            "plain" => crate::backup::Lock::Plain,
            "keychain" => crate::backup::Lock::Keychain,
            _ => crate::backup::Lock::Password(pw.as_deref().ok_or_else(|| AppError::Invalid("读不出保存的备份口令。到设置里重新填一次备份口令".into()))?),
        };
        let (text, summary, digest) = {
            let st = store.lock().map_err(|_| AppError::Internal("配置库锁已损坏".into()))?;
            crate::backup::export_with_digest(&st, &vault, lock, flash)?
        };
        if summary.connections == 0 && summary.deployments == 0 && summary.snippets == 0 && summary.favorites == 0 && summary.groups == 0 {
            return Ok(RunOutcome {
                kind: "empty",
                file: None,
                summary: Some(summary),
                message: "现在没有任何连接、部署、命令片段和查询收藏，没有备份（不拿空的配置去挤掉以前的备份）".into(),
            });
        }
        let dir = self.dir_of(s);
        if s.last_digest.as_deref() == Some(digest.as_str()) && s.last_file.as_ref().is_some_and(|f| dir.join(f).is_file()) {
            return Ok(RunOutcome { kind: "unchanged", file: s.last_file.clone(), summary: Some(summary), message: "和上一份比没有变化，没有写新文件".into() });
        }
        std::fs::create_dir_all(&dir).map_err(|e| AppError::Invalid(format!("建不了备份文件夹 {}：{e}", dir.display())))?;
        let stamp = chrono::DateTime::from_timestamp_millis(now).map(|t| t.with_timezone(&chrono::Local).format("%Y%m%d-%H%M%S").to_string()).unwrap_or_else(|| now.to_string());
        let mut name = format!("{PREFIX}{stamp}{SUFFIX}");
        let mut n = 2;
        while dir.join(&name).exists() {
            name = format!("{PREFIX}{stamp}-{n}{SUFFIX}");
            n += 1;
        }
        write_private(&dir.join(&name), text.as_bytes()).map_err(|e| AppError::Invalid(format!("写不进备份文件夹 {}：{e}", dir.display())))?;
        s.last_at = Some(now);
        s.last_file = Some(name.clone());
        s.last_digest = Some(digest);
        // 只留最近的 keep 份（只看自己写的文件）
        let mut removed = 0;
        for f in Self::files_in(&dir).into_iter().skip(s.keep as usize) {
            if std::fs::remove_file(&f.path).is_ok() {
                removed += 1;
            }
        }
        let tail = if removed > 0 { format!("，删掉了 {removed} 份最旧的") } else { String::new() };
        Ok(RunOutcome {
            kind: "written",
            file: Some(dir.join(&name).to_string_lossy().into_owned()),
            message: format!("已备份 {} 个连接、{} 个部署{tail}", summary.connections, summary.deployments),
            summary: Some(summary),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ConnectionInput, ConnectionKind, DriverMode, Env};
    use crate::secret::testing::MemorySource;
    use std::sync::Arc;

    fn setup() -> (tempfile::TempDir, AutoBackup, Mutex<Store>, Arc<Vault>) {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        let ab = AutoBackup::new(data.join("auto-backup.json"), data.clone(), t.path().join("备份"));
        (t, ab, Mutex::new(Store::open_in_memory().unwrap()), Arc::new(Vault::unlock(&MemorySource::default()).unwrap()))
    }

    fn add_conn(store: &Mutex<Store>, name: &str) {
        store
            .lock()
            .unwrap()
            .create_connection(&ConnectionInput {
                group_id: None,
                kind: ConnectionKind::Ssh,
                name: name.into(),
                host: "h".into(),
                port: Some(22),
                username: "u".into(),
                env: Env::Local,
                driver_mode: DriverMode::Native,
                tunnel_id: None,
                options: serde_json::json!({}),
                deploy_project: None,
            })
            .unwrap();
    }

    fn on(ab: &AutoBackup, keep: u32, v: &Arc<Vault>, pw: Option<&str>) -> AppResult<Status> {
        ab.save(&Settings { enabled: true, use_password: Some(true), mode: None, dir: String::new(), interval_hours: 24, keep }, pw, || Ok(v.clone()))
    }

    #[test]
    fn password_is_optional_and_the_data_dir_is_refused() {
        let (t, ab, _st, v) = setup();
        assert!(on(&ab, 3, &v, None).unwrap_err().to_string().contains("口令"));
        assert!(on(&ab, 3, &v, Some("12345")).is_err());
        let inside = Settings { enabled: true, use_password: Some(true), mode: None, dir: t.path().join("data/bk").to_string_lossy().into(), interval_hours: 24, keep: 3 };
        assert!(ab.save(&inside, Some("secret1"), || Ok(v.clone())).unwrap_err().to_string().contains("数据目录"));
        let st = on(&ab, 3, &v, Some("secret1")).unwrap();
        assert!(st.has_password && st.enabled);
        // 设置文件里没有口令的明文
        let raw = std::fs::read_to_string(t.path().join("data/auto-backup.json")).unwrap();
        assert!(!raw.contains("secret1"));
        // 不打开时不碰钥匙串
        ab.save(&Settings { enabled: false, use_password: Some(true), mode: None, dir: String::new(), interval_hours: 24, keep: 3 }, None, || panic!("不该读钥匙串")).unwrap();
        let o = ab.run(&Mutex::new(Store::open_in_memory().unwrap()), || panic!("不该读钥匙串"), None, false).unwrap();
        assert_eq!(o.kind, "disabled");
    }

    #[test]
    fn without_a_password_files_open_with_this_machines_key_only() {
        let (_t, ab, st, v) = setup();
        let s = ab.save(&Settings { enabled: true, use_password: Some(false), mode: None, dir: String::new(), interval_hours: 24, keep: 3 }, None, || panic!("不设口令时保存不碰钥匙串")).unwrap();
        assert!(s.enabled && !s.has_password);
        add_conn(&st, "a");
        let o = ab.run(&st, || Ok(v.clone()), None, true).unwrap();
        assert_eq!(o.kind, "written");
        let text = std::fs::read_to_string(o.file.unwrap()).unwrap();
        assert!(crate::backup::uses_keychain(&text));
        assert_eq!(crate::backup::inspect_with(&text, "", Some(&v)).unwrap().connections, 1);
        // 先设过口令、再改成不设：口令去掉，下一份用钥匙串
        on(&ab, 3, &v, Some("secret1")).unwrap();
        assert!(ab.status().has_password);
        ab.save(&Settings { enabled: true, use_password: Some(false), mode: None, dir: String::new(), interval_hours: 24, keep: 3 }, None, || Ok(v.clone())).unwrap();
        assert!(!ab.status().has_password);
        // 选了「用口令」却没有口令：拒绝
        assert!(ab.save(&Settings { enabled: true, use_password: Some(true), mode: None, dir: String::new(), interval_hours: 24, keep: 3 }, None, || Ok(v.clone())).is_err());
    }

    #[test]
    fn plain_mode_writes_an_unencrypted_file_anyone_can_open() {
        let (t, ab, st, v) = setup();
        let s = ab.save(&Settings { enabled: true, use_password: None, mode: Some("plain".into()), dir: String::new(), interval_hours: 24, keep: 3 }, None, || panic!("不加密时保存不碰钥匙串")).unwrap();
        assert_eq!(s.mode, "plain");
        assert!(!s.has_password);
        add_conn(&st, "a");
        let o = ab.run(&st, || Ok(v.clone()), None, true).unwrap();
        assert_eq!(o.kind, "written");
        let text = std::fs::read_to_string(o.file.unwrap()).unwrap();
        assert!(!crate::backup::uses_keychain(&text));
        assert!(text.contains("\"algo\": \"none\""));
        // 不用口令、不用主密钥就能打开
        assert_eq!(crate::backup::inspect(&text, "").unwrap().connections, 1);
        // 内容没变不重复写
        assert_eq!(ab.run(&st, || Ok(v.clone()), None, true).unwrap().kind, "unchanged");
        // 从口令改成不加密：口令清掉，写一份新的
        on(&ab, 3, &v, Some("secret1")).unwrap();
        let _ = std::fs::remove_dir_all(t.path().join("备份"));
        assert!(ab.status().has_password);
        let s = ab.save(&Settings { enabled: true, use_password: None, mode: Some("plain".into()), dir: String::new(), interval_hours: 24, keep: 3 }, None, || Ok(v.clone())).unwrap();
        assert_eq!(s.mode, "plain");
        assert!(!s.has_password);
        assert_eq!(ab.run(&st, || Ok(v.clone()), None, true).unwrap().kind, "written");
        // 不认识的加密方式：拒绝
        assert!(ab.save(&Settings { enabled: true, use_password: None, mode: Some("rot13".into()), dir: String::new(), interval_hours: 24, keep: 3 }, None, || Ok(v.clone())).is_err());
        // 老设置文件里没有 mode：按有没有口令推
        let raw = std::fs::read_to_string(t.path().join("data/auto-backup.json")).unwrap();
        assert!(raw.contains("\"mode\": \"plain\""));
    }

    #[test]
    fn writes_skips_empty_and_unchanged_keeps_n_and_restores() {
        let (t, ab, st, v) = setup();
        on(&ab, 2, &v, Some("secret1")).unwrap();
        let t0 = 1_800_000_000_000i64;
        // 空的配置：不写
        assert_eq!(ab.run_at(&st, || Ok(v.clone()), None, false, t0).unwrap().kind, "empty");
        assert!(ab.files().is_empty());
        // 没到时间：不碰钥匙串
        assert_eq!(ab.run_at(&st, || panic!("不该读钥匙串"), None, false, t0 + HOUR_MS).unwrap().kind, "notDue");
        add_conn(&st, "a");
        let o = ab.run_at(&st, || Ok(v.clone()), None, true, t0 + HOUR_MS).unwrap();
        assert_eq!(o.kind, "written");
        // 内容没变：不写
        assert_eq!(ab.run_at(&st, || Ok(v.clone()), None, false, t0 + 30 * HOUR_MS).unwrap().kind, "unchanged");
        // 文件夹里别人的文件不碰；只留 2 份
        let dir = t.path().join("备份");
        std::fs::write(dir.join("我的笔记.txt"), "x").unwrap();
        std::fs::write(dir.join("qimen-backup-手动.qimen-backup"), "x").unwrap();
        for (i, n) in ["b", "c", "d"].iter().enumerate() {
            add_conn(&st, n);
            assert_eq!(ab.run_at(&st, || Ok(v.clone()), None, true, t0 + (40 + i as i64) * HOUR_MS).unwrap().kind, "written");
        }
        let files = ab.files();
        assert_eq!(files.len(), 2);
        assert!(dir.join("我的笔记.txt").exists() && dir.join("qimen-backup-手动.qimen-backup").exists());
        // 最新那份是标准备份文件：用口令打得开、四个连接都在
        let text = std::fs::read_to_string(&files[0].path).unwrap();
        assert_eq!(crate::backup::inspect(&text, "secret1").unwrap().connections, 4);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&files[0].path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // 换口令之后，下一次一定写一份新的（用新口令）
        on(&ab, 2, &v, Some("secret2")).unwrap();
        let o = ab.run_at(&st, || Ok(v.clone()), None, false, t0 + 100 * HOUR_MS).unwrap();
        assert_eq!(o.kind, "written");
        assert!(crate::backup::inspect(&std::fs::read_to_string(o.file.unwrap()).unwrap(), "secret2").is_ok());
    }

    #[test]
    fn status_does_not_read_the_backup_folder_only_files_does() {
        // 打开设置时只调 status()：它不能去读备份文件夹（默认在「文稿」里，macOS 会弹权限框）。
        // 文件夹里的清单只在用户要看、或者刚备份完时另调 files() 才读。
        let (t, ab, st, v) = setup();
        on(&ab, 3, &v, Some("secret1")).unwrap();
        add_conn(&st, "a");
        assert_eq!(ab.run(&st, || Ok(v.clone()), None, true).unwrap().kind, "written");
        // Status 里不再带文件清单（结构上保证 status() 不用去读文件夹）
        let json = serde_json::to_value(ab.status()).unwrap();
        assert!(json.get("files").is_none(), "status 里不该再有文件清单: {json}");
        // 清单要另调 files()
        let files = ab.files();
        assert_eq!(files.len(), 1);
        assert!(files[0].name.starts_with("qimen-auto-"));
        // 文件夹不存在 / 读不了时，status() 照常返回，files() 给空的
        let ab2 = AutoBackup::new(t.path().join("data2/auto-backup.json"), t.path().join("data2"), t.path().join("不存在/也没有"));
        assert!(!ab2.status().enabled);
        assert!(ab2.files().is_empty());
    }

    #[test]
    fn a_failure_is_recorded_and_retried_within_an_hour() {
        let (_t, ab, st, v) = setup();
        on(&ab, 3, &v, Some("secret1")).unwrap();
        add_conn(&st, "a");
        let t0 = 1_800_000_000_000i64;
        assert!(ab.run_at(&st, || Err(AppError::Keyring("拒绝".into())), None, false, t0).is_err());
        assert!(ab.status().last_error.unwrap().contains("拒绝"));
        assert_eq!(ab.run_at(&st, || Ok(v.clone()), None, false, t0 + HOUR_MS / 2).unwrap().kind, "notDue");
        assert_eq!(ab.run_at(&st, || Ok(v.clone()), None, false, t0 + HOUR_MS + 1).unwrap().kind, "written");
        assert!(ab.status().last_error.is_none());
    }
}
