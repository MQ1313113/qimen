//! 凭据加密。
//!
//! 系统凭据库（macOS 钥匙串 / Windows 凭据管理器）里只存一把 256 位主密钥；
//! 所有密码、私钥用 AES-256-GCM 加密后存进 SQLite。这样：
//! - macOS 只在首次读取主密钥时弹一次授权，不会每个连接弹一次；
//! - 绕开 Windows 凭据管理器单条 2560 字节的上限（私钥会超）。
//!
//! 密文绑定 AAD = "连接ID|字段名"，防止把一条密文挪到别的连接上使用。

use aes_gcm::aead::{Aead, Generate, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use zeroize::Zeroizing;

use crate::error::{AppError, AppResult};

/// 钥匙串里的服务名：开发版单独一条（和装好的正式版互不影响；和 tauri.dev.conf.json 里的标识符一致）
pub const KEYRING_SERVICE: &str = if cfg!(debug_assertions) { "com.qimen.app.dev" } else { "com.qimen.app" };
const KEYRING_USER: &str = "master-key";
const KEY_LEN: usize = 32;
#[cfg(test)]
const NONCE_LEN: usize = 12;

/// 主密钥来源。生产环境用系统凭据库，测试用内存固定密钥。
pub trait KeySource: Send + Sync {
    /// 读取主密钥；不存在时返回 Ok(None)。
    fn load(&self) -> AppResult<Option<Zeroizing<Vec<u8>>>>;
    fn save(&self, key: &[u8]) -> AppResult<()>;
}

pub struct KeyringSource {
    service: String,
}

impl KeyringSource {
    pub fn new(service: impl Into<String>) -> Self {
        Self { service: service.into() }
    }

    fn entry(&self) -> AppResult<keyring::Entry> {
        Ok(keyring::Entry::new(&self.service, KEYRING_USER)?)
    }

    #[cfg(test)]
    pub fn delete(&self) -> AppResult<()> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

impl KeySource for KeyringSource {
    fn load(&self) -> AppResult<Option<Zeroizing<Vec<u8>>>> {
        match self.entry()?.get_secret() {
            Ok(k) => Ok(Some(Zeroizing::new(k))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, key: &[u8]) -> AppResult<()> {
        Ok(self.entry()?.set_secret(key)?)
    }
}

/// 加解密器，持有已解锁的主密钥。
pub struct Vault {
    cipher: Aes256Gcm,
    /// 「不设口令的备份」用的钥匙：由主密钥单向派生（拿到它推不回主密钥），只有这台电脑的钥匙串里有
    backup_key: Zeroizing<[u8; 32]>,
    /// 本次启动新生成了主密钥（若库里已有密文，说明旧密钥丢失）。
    pub newly_created: bool,
}

pub struct Sealed {
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

impl Vault {
    /// 读取主密钥，不存在则生成并保存。
    pub fn unlock(source: &dyn KeySource) -> AppResult<Self> {
        let (key, newly_created) = match source.load()? {
            Some(k) => (k, false),
            None => {
                let k = Key::<Aes256Gcm>::generate();
                source.save(k.as_slice())?;
                tracing::info!("已生成新的主密钥并写入系统凭据库");
                (Zeroizing::new(k.to_vec()), true)
            }
        };
        if key.len() != KEY_LEN {
            return Err(AppError::Keyring(format!("主密钥长度异常：{} 字节", key.len())));
        }
        let cipher = Aes256Gcm::new_from_slice(&key).map_err(|e| AppError::Internal(e.to_string()))?;
        let backup_key = {
            use sha2::Digest;
            let mut h = sha2::Sha256::new();
            h.update(b"qimen-backup-keychain-v1\0");
            h.update(&key[..]);
            let mut k = Zeroizing::new([0u8; 32]);
            k.copy_from_slice(&h.finalize());
            k
        };
        Ok(Self { cipher, backup_key, newly_created })
    }

    /// 不设口令的备份文件用的钥匙（每个文件再混进自己的 salt）
    pub fn backup_key(&self, salt: &[u8]) -> Zeroizing<[u8; 32]> {
        use sha2::Digest;
        let mut h = sha2::Sha256::new();
        h.update(&self.backup_key[..]);
        h.update(salt);
        let mut k = Zeroizing::new([0u8; 32]);
        k.copy_from_slice(&h.finalize());
        k
    }

    pub fn seal(&self, aad: &str, plaintext: &[u8]) -> AppResult<Sealed> {
        let nonce = Nonce::generate();
        let ciphertext = self
            .cipher
            .encrypt(&nonce, Payload { msg: plaintext, aad: aad.as_bytes() })
            .map_err(|_| AppError::Internal("加密失败".into()))?;
        Ok(Sealed { nonce: nonce.to_vec(), ciphertext })
    }

    pub fn open(&self, aad: &str, nonce: &[u8], ciphertext: &[u8]) -> AppResult<Zeroizing<Vec<u8>>> {
        let nonce = Nonce::try_from(nonce).map_err(|_| AppError::SecretUnavailable)?;
        self.cipher
            .decrypt(&nonce, Payload { msg: ciphertext, aad: aad.as_bytes() })
            .map(Zeroizing::new)
            .map_err(|_| AppError::SecretUnavailable)
    }
}

pub fn aad(conn_id: &str, field: &str) -> String {
    format!("{conn_id}|{field}")
}

#[cfg(test)]
pub mod testing {
    use std::sync::Mutex;

    use super::*;

    /// 内存密钥源，用于单元测试。
    #[derive(Default)]
    pub struct MemorySource(pub Mutex<Option<Vec<u8>>>);

    impl KeySource for MemorySource {
        fn load(&self) -> AppResult<Option<Zeroizing<Vec<u8>>>> {
            Ok(self.0.lock().unwrap().clone().map(Zeroizing::new))
        }
        fn save(&self, key: &[u8]) -> AppResult<()> {
            *self.0.lock().unwrap() = Some(key.to_vec());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::MemorySource;
    use super::*;

    #[test]
    fn seal_open_roundtrip() {
        let src = MemorySource::default();
        let v = Vault::unlock(&src).unwrap();
        assert!(v.newly_created);
        let s = v.seal("c1|password", "p@ss 中文".as_bytes()).unwrap();
        assert_eq!(s.nonce.len(), NONCE_LEN);
        assert_eq!(&*v.open("c1|password", &s.nonce, &s.ciphertext).unwrap(), "p@ss 中文".as_bytes());

        // 第二次解锁复用同一把密钥
        let v2 = Vault::unlock(&src).unwrap();
        assert!(!v2.newly_created);
        assert!(v2.open("c1|password", &s.nonce, &s.ciphertext).is_ok());
    }

    #[test]
    fn wrong_aad_or_key_fails() {
        let v = Vault::unlock(&MemorySource::default()).unwrap();
        let s = v.seal("c1|password", b"x").unwrap();
        assert!(matches!(v.open("c2|password", &s.nonce, &s.ciphertext), Err(AppError::SecretUnavailable)));

        let other = Vault::unlock(&MemorySource::default()).unwrap();
        assert!(matches!(other.open("c1|password", &s.nonce, &s.ciphertext), Err(AppError::SecretUnavailable)));
    }

    /// 真实读写系统凭据库（macOS 会弹授权框），默认忽略：`cargo test -- --ignored keyring`
    #[test]
    #[ignore]
    fn keyring_roundtrip() {
        let src = KeyringSource::new("com.qimen.app.test");
        src.delete().unwrap();
        let v = Vault::unlock(&src).unwrap();
        assert!(v.newly_created);
        let s = v.seal("a|b", b"secret").unwrap();
        let v2 = Vault::unlock(&src).unwrap();
        assert!(!v2.newly_created);
        assert_eq!(&*v2.open("a|b", &s.nonce, &s.ciphertext).unwrap(), b"secret");
        src.delete().unwrap();
    }
}
