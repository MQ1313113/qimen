//! 配置备份：把全部分组、连接和已保存的凭据导出成一个加密文件（`.qimen-backup`），换电脑后导入。
//!
//! 文件格式：JSON 信封
//! ```json
//! { "format": "qimen-backup", "version": 1, "kdf": {"algo":"argon2id","salt":"…","mCost":…,"tCost":…,"pCost":…},
//!   "nonce": "…", "ciphertext": "…" }
//! ```
//! 密文内容是 [`Payload`] 的 JSON，用 Argon2id 从用户口令导出的 256 位密钥做 AES-256-GCM 加密，
//! 信封里的明文字段作为 AAD 一并校验。口令错误时解密失败，不会得到乱码数据。

use std::collections::HashMap;

use aes_gcm::aead::{Aead, Generate, KeyInit, Payload as AeadPayload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{AppError, AppResult};
use crate::model::{Connection, ConnectionInput, Group, SecretField};
use crate::secret::Vault;
use crate::store::Store;

const FORMAT: &str = "qimen-backup";
const VERSION: u32 = 1;
const MIN_PASSWORD: usize = 6;
// Argon2id 参数：19MB / 2 轮，与 OWASP 当前建议一致；普通电脑约 50–100ms
const M_COST: u32 = 19 * 1024;
const T_COST: u32 = 2;
const P_COST: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Kdf {
    algo: String,
    salt: String,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    format: String,
    version: u32,
    created_at: i64,
    kdf: Kdf,
    nonce: String,
    ciphertext: String,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Payload {
    groups: Vec<Group>,
    connections: Vec<Connection>,
    /// 连接 ID → 字段 → 明文（只存在于加密后的密文里）
    secrets: HashMap<String, HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSummary {
    pub groups: usize,
    pub connections: usize,
    pub secrets: usize,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Conflict {
    /// 同 ID 的连接 / 分组跳过，保留本机的
    Skip,
    /// 同 ID 的用备份覆盖
    Overwrite,
}

fn derive_key(password: &str, kdf: &Kdf) -> AppResult<Zeroizing<[u8; 32]>> {
    if kdf.algo != "argon2id" {
        return Err(AppError::Invalid(format!("不支持的密钥派生算法：{}", kdf.algo)));
    }
    let salt = B64.decode(&kdf.salt).map_err(|_| AppError::Invalid("备份文件已损坏（salt）".into()))?;
    let params = argon2::Params::new(kdf.m_cost, kdf.t_cost, kdf.p_cost, Some(32))
        .map_err(|e| AppError::Invalid(format!("备份文件的派生参数无效：{e}")))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    a.hash_password_into(password.as_bytes(), &salt, key.as_mut())
        .map_err(|e| AppError::Internal(format!("派生密钥失败：{e}")))?;
    Ok(key)
}

fn aad(env: &Envelope) -> Vec<u8> {
    format!("{}|{}|{}|{}", env.format, env.version, env.created_at, env.kdf.salt).into_bytes()
}

/// 导出全部配置为加密 JSON 文本
pub fn export(store: &Store, vault: &Vault, password: &str) -> AppResult<(String, BackupSummary)> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(AppError::Invalid(format!("备份口令至少 {MIN_PASSWORD} 个字符")));
    }
    let tree = store.list_tree()?;
    let mut secrets: HashMap<String, HashMap<String, String>> = HashMap::new();
    for c in &tree.connections {
        for f in &c.saved_secrets {
            if let Some(v) = store.get_secret(vault, &c.id, *f)? {
                secrets.entry(c.id.clone()).or_default().insert(f.as_str().to_string(), v.to_string());
            }
        }
    }
    let summary = BackupSummary {
        groups: tree.groups.len(),
        connections: tree.connections.len(),
        secrets: secrets.values().map(|m| m.len()).sum(),
        created_at: now_ms(),
    };
    let payload = Zeroizing::new(
        serde_json::to_vec(&Payload { groups: tree.groups, connections: tree.connections, secrets })
            .map_err(|e| AppError::Internal(format!("序列化备份失败：{e}")))?,
    );

    let salt = random_salt();
    let kdf = Kdf { algo: "argon2id".into(), salt: B64.encode(salt), m_cost: M_COST, t_cost: T_COST, p_cost: P_COST };
    let mut env = Envelope {
        format: FORMAT.into(),
        version: VERSION,
        created_at: summary.created_at,
        kdf,
        nonce: String::new(),
        ciphertext: String::new(),
    };
    let key = derive_key(password, &env.kdf)?;
    let cipher = Aes256Gcm::new_from_slice(key.as_ref()).map_err(|e| AppError::Internal(e.to_string()))?;
    let nonce = Nonce::generate();
    let ct = cipher
        .encrypt(&nonce, AeadPayload { msg: &payload, aad: &aad(&env) })
        .map_err(|_| AppError::Internal("加密失败".into()))?;
    env.nonce = B64.encode(nonce);
    env.ciphertext = B64.encode(ct);
    let text = serde_json::to_string_pretty(&env).map_err(|e| AppError::Internal(format!("序列化备份失败：{e}")))?;
    Ok((text, summary))
}

fn parse_envelope(text: &str) -> AppResult<Envelope> {
    let env: Envelope = serde_json::from_str(text).map_err(|_| AppError::Invalid("这不是 Qimen 备份文件".into()))?;
    if env.format != FORMAT {
        return Err(AppError::Invalid("这不是 Qimen 备份文件".into()));
    }
    if env.version > VERSION {
        return Err(AppError::Invalid(format!("备份由更新版本的 Qimen 创建（格式 v{}），请先升级", env.version)));
    }
    Ok(env)
}

fn decrypt(text: &str, password: &str) -> AppResult<(Envelope, Payload)> {
    let env = parse_envelope(text)?;
    let key = derive_key(password, &env.kdf)?;
    let cipher = Aes256Gcm::new_from_slice(key.as_ref()).map_err(|e| AppError::Internal(e.to_string()))?;
    let nonce_bytes = B64.decode(&env.nonce).map_err(|_| AppError::Invalid("备份文件已损坏（nonce）".into()))?;
    let nonce =
        Nonce::try_from(nonce_bytes.as_slice()).map_err(|_| AppError::Invalid("备份文件已损坏（nonce）".into()))?;
    let ct = B64.decode(&env.ciphertext).map_err(|_| AppError::Invalid("备份文件已损坏（ciphertext）".into()))?;
    let plain = Zeroizing::new(
        cipher
            .decrypt(&nonce, AeadPayload { msg: &ct, aad: &aad(&env) })
            .map_err(|_| AppError::AuthFailed("口令错误，或备份文件已被改动".into()))?,
    );
    let payload: Payload = serde_json::from_slice(&plain).map_err(|_| AppError::Invalid("备份内容无法解析".into()))?;
    Ok((env, payload))
}

/// 只校验口令并返回摘要（导入前预览）
pub fn inspect(text: &str, password: &str) -> AppResult<BackupSummary> {
    let (env, p) = decrypt(text, password)?;
    Ok(BackupSummary {
        groups: p.groups.len(),
        connections: p.connections.len(),
        secrets: p.secrets.values().map(|m| m.len()).sum(),
        created_at: env.created_at,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreResult {
    pub groups_created: usize,
    pub connections_created: usize,
    pub connections_updated: usize,
    pub skipped: usize,
    pub secrets_restored: usize,
}

/// 导入备份。分组 / 连接按原 ID 合并：不存在的新建（保留原 ID，跳板关系因此不变），存在的按 `conflict` 处理。
pub fn restore(
    store: &Store,
    vault: &Vault,
    text: &str,
    password: &str,
    conflict: Conflict,
) -> AppResult<RestoreResult> {
    let (_, payload) = decrypt(text, password)?;
    let existing = store.list_tree()?;
    let have_group: std::collections::HashSet<_> = existing.groups.iter().map(|g| g.id.clone()).collect();
    let have_conn: std::collections::HashSet<_> = existing.connections.iter().map(|c| c.id.clone()).collect();
    let mut r = RestoreResult {
        groups_created: 0,
        connections_created: 0,
        connections_updated: 0,
        skipped: 0,
        secrets_restored: 0,
    };

    // 分组：父在前（按深度排序），保证外键成立
    let mut groups = payload.groups.clone();
    let depth = |g: &Group, all: &[Group]| {
        let mut d = 0;
        let mut p = g.parent_id.clone();
        while let Some(pid) = p {
            d += 1;
            p = all.iter().find(|x| x.id == pid).and_then(|x| x.parent_id.clone());
            if d > 64 {
                break;
            }
        }
        d
    };
    groups.sort_by_key(|g| depth(g, &payload.groups));
    for g in &groups {
        if have_group.contains(&g.id) {
            if conflict == Conflict::Overwrite {
                store.rename_group(&g.id, &g.name)?;
                let _ = store.move_group(&g.id, g.parent_id.as_deref());
            } else {
                r.skipped += 1;
            }
            continue;
        }
        store.insert_group_with_id(g)?;
        r.groups_created += 1;
    }

    // 连接：先建全部（不带 tunnel），再回填 tunnel，避免引用顺序问题
    let mut to_link = Vec::new();
    for c in &payload.connections {
        let input = ConnectionInput {
            group_id: c.group_id.clone(),
            kind: c.kind,
            name: c.name.clone(),
            host: c.host.clone(),
            port: c.port,
            username: c.username.clone(),
            env: c.env,
            driver_mode: c.driver_mode,
            tunnel_id: None,
            options: c.options.clone(),
        };
        if have_conn.contains(&c.id) {
            if conflict == Conflict::Overwrite {
                store.update_connection(&c.id, &input)?;
                r.connections_updated += 1;
            } else {
                r.skipped += 1;
                continue;
            }
        } else {
            store.insert_connection_with_id(&c.id, &input, c.sort, c.created_at)?;
            r.connections_created += 1;
        }
        if c.tunnel_id.is_some() {
            to_link.push((c.id.clone(), input, c.tunnel_id.clone()));
        }
        if let Some(fields) = payload.secrets.get(&c.id) {
            for (f, v) in fields {
                if let Ok(field) = f.parse::<SecretField>() {
                    store.set_secret(vault, &c.id, field, v)?;
                    r.secrets_restored += 1;
                }
            }
        }
    }
    for (id, mut input, tunnel) in to_link {
        input.tunnel_id = tunnel;
        // 跳板不存在（备份里没带、本机也没有）时保持直连
        if store.update_connection(&id, &input).is_err() {
            input.tunnel_id = None;
            let _ = store.update_connection(&id, &input);
        }
    }
    Ok(r)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// 16 字节随机 salt（取自与 nonce 相同的系统随机源）
fn random_salt() -> [u8; 16] {
    let k = Key::<Aes256Gcm>::generate();
    let mut b = [0u8; 16];
    b.copy_from_slice(&k[..16]);
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ConnectionKind, DriverMode, Env};
    use crate::secret::testing::MemorySource;

    fn conn(name: &str, group: Option<&str>, tunnel: Option<&str>) -> ConnectionInput {
        ConnectionInput {
            group_id: group.map(String::from),
            kind: ConnectionKind::Ssh,
            name: name.into(),
            host: "h".into(),
            port: Some(22),
            username: "u".into(),
            env: Env::Prod,
            driver_mode: DriverMode::Native,
            tunnel_id: tunnel.map(String::from),
            options: serde_json::json!({ "auth": "password", "forwards": [{ "bindHost": "127.0.0.1", "bindPort": 1, "remoteHost": "r", "remotePort": 2 }] }),
        }
    }

    #[test]
    fn export_import_roundtrip_with_secrets_and_tunnels() {
        let src = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        let g = src.create_group("生产", None).unwrap();
        let sub = src.create_group("数据库", Some(&g.id)).unwrap();
        let jump = src.create_connection(&conn("jump", Some(&g.id), None)).unwrap();
        let db = src.create_connection(&conn("db", Some(&sub.id), Some(&jump.id))).unwrap();
        src.set_secret(&vault, &jump.id, SecretField::Password, "jump-pw").unwrap();
        src.set_secret(&vault, &db.id, SecretField::PrivateKey, "-----KEY-----").unwrap();

        let (text, summary) = export(&src, &vault, "backup-pass-1").unwrap();
        assert_eq!((summary.groups, summary.connections, summary.secrets), (2, 2, 2));
        assert!(!text.contains("jump-pw") && !text.contains("KEY-----"), "明文不得出现在备份文件里");
        assert!(text.contains("\"format\": \"qimen-backup\""));

        // 错误口令
        assert!(matches!(inspect(&text, "wrong").unwrap_err(), AppError::AuthFailed(_)));
        assert!(matches!(inspect("{\"hello\":1}", "x").unwrap_err(), AppError::Invalid(_)));
        // 篡改密文
        let tampered = text.replacen("\"version\": 1", "\"version\": 0", 1);
        assert!(inspect(&tampered, "backup-pass-1").is_err());

        // 导入到空库（另一台电脑，不同主密钥）
        let dst = Store::open_in_memory().unwrap();
        let vault2 = Vault::unlock(&MemorySource::default()).unwrap();
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip).unwrap();
        assert_eq!((r.groups_created, r.connections_created, r.secrets_restored, r.skipped), (2, 2, 2, 0));
        let tree = dst.list_tree().unwrap();
        let db2 = tree.connections.iter().find(|c| c.name == "db").unwrap();
        let jump2 = tree.connections.iter().find(|c| c.name == "jump").unwrap();
        assert_eq!(db2.id, db.id, "保留原 ID");
        assert_eq!(db2.tunnel_id.as_deref(), Some(jump2.id.as_str()));
        assert_eq!(db2.options["forwards"][0]["remotePort"], 2);
        assert_eq!(
            dst.get_secret(&vault2, &jump2.id, SecretField::Password).unwrap().as_deref().map(|s| s.as_str()),
            Some("jump-pw")
        );
        let sub2 = tree.groups.iter().find(|g| g.name == "数据库").unwrap();
        assert_eq!(sub2.parent_id.as_deref(), Some(g.id.as_str()));

        // 再导一次：Skip 全部跳过；Overwrite 以备份为准
        dst.rename_group(&g.id, "改名了").unwrap();
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Skip).unwrap();
        assert_eq!((r.connections_created, r.skipped), (0, 4));
        assert_eq!(dst.list_tree().unwrap().groups.iter().find(|x| x.id == g.id).unwrap().name, "改名了");
        let r = restore(&dst, &vault2, &text, "backup-pass-1", Conflict::Overwrite).unwrap();
        assert_eq!(r.connections_updated, 2);
        assert_eq!(dst.list_tree().unwrap().groups.iter().find(|x| x.id == g.id).unwrap().name, "生产");
    }

    #[test]
    fn rejects_short_password() {
        let s = Store::open_in_memory().unwrap();
        let v = Vault::unlock(&MemorySource::default()).unwrap();
        assert!(matches!(export(&s, &v, "12345").unwrap_err(), AppError::Invalid(_)));
    }
}
