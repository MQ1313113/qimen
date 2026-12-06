//! 部署（部署编排）的存储：选的包、参数、节点清单；密码类参数加密后放在 `deployment_secrets`。
//!
//! 和连接的凭据同一个规矩：明文只进不出。这里的读取方法只给 Rust 内部用（执行命令时交给节点脚本、
//! 用户点「复制」时由后端写进剪贴板），没有把明文返回前端的命令。

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{Store, new_id, now_ms};
use crate::error::{AppError, AppResult};
use crate::secret::Vault;

/// 部署里的一个节点：连接树里的一条 SSH 连接 + 它担任的角色
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployNode {
    pub conn_id: String,
    /// 节点之间互相访问用的地址；不填就用连接的主机地址（经公网 IP 连、集群内走内网 IP 时要填）
    #[serde(default)]
    pub address: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentInput {
    pub name: String,
    pub pack_id: String,
    /// 非密码类参数。密码类的走 `set_deploy_secret`，不放这里
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default)]
    pub nodes: Vec<DeployNode>,
    #[serde(default)]
    pub prod: bool,
    /// 部署方式：single / local / cluster。建好之后不能改
    #[serde(default = "default_layout")]
    pub layout: String,
}

pub fn default_layout() -> String {
    "cluster".into()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Deployment {
    pub id: String,
    pub name: String,
    pub pack_id: String,
    pub params: BTreeMap<String, String>,
    pub nodes: Vec<DeployNode>,
    pub prod: bool,
    pub layout: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// 已经保存了值的密码类参数（只有名字，没有值）
    pub secret_keys: Vec<String>,
}

/// AAD：把密文绑定到「这个部署的这个参数」，挪到别处解不开
fn aad(deploy_id: &str, key: &str) -> String {
    format!("deploy:{deploy_id}|{key}")
}

fn bad_json(what: &str) -> AppError {
    AppError::Internal(format!("配置库里部署的{what}损坏，无法读取"))
}

/// 表里的一行（JSON 还没解析）
type Row = (String, String, String, String, String, bool, i64, i64, String);
const COLUMNS: &str = "id, name, pack_id, params_json, nodes_json, prod, created_at, updated_at, layout";

fn read_row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
}

impl Store {
    fn deployment_from_row(&self, row: Row) -> AppResult<Deployment> {
        let (id, name, pack_id, params, nodes, prod, created_at, updated_at, layout) = row;
        let secret_keys = self.deploy_secret_keys(&id)?;
        Ok(Deployment {
            params: serde_json::from_str(&params).map_err(|_| bad_json("参数"))?,
            nodes: serde_json::from_str(&nodes).map_err(|_| bad_json("节点清单"))?,
            id,
            name,
            pack_id,
            prod,
            layout,
            created_at,
            updated_at,
            secret_keys,
        })
    }

    pub fn list_deployments(&self) -> AppResult<Vec<Deployment>> {
        let mut stmt = self.db.prepare(&format!("SELECT {COLUMNS} FROM deployments ORDER BY name COLLATE NOCASE"))?;
        let rows = stmt.query_map([], read_row)?.collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().map(|r| self.deployment_from_row(r)).collect()
    }

    pub fn get_deployment(&self, id: &str) -> AppResult<Deployment> {
        let row = self
            .db
            .query_row(&format!("SELECT {COLUMNS} FROM deployments WHERE id = ?1"), [id], read_row)
            .optional()?
            .ok_or_else(|| AppError::NotFound("部署（可能已被删除）".into()))?;
        self.deployment_from_row(row)
    }

    /// 新建（`id` 为 None）或更新。已有部署不能换包：参数和角色都对不上
    pub fn save_deployment(&self, id: Option<&str>, input: &DeploymentInput) -> AppResult<Deployment> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(AppError::Invalid("部署名称不能为空".into()));
        }
        let clash: Option<String> = self.db.query_row("SELECT id FROM deployments WHERE name = ?1", [name], |r| r.get(0)).optional()?;
        if clash.as_deref().is_some_and(|c| Some(c) != id) {
            return Err(AppError::Invalid(format!("已经有一个叫「{name}」的部署")));
        }
        let params = serde_json::to_string(&input.params).map_err(|e| AppError::Internal(e.to_string()))?;
        let nodes = serde_json::to_string(&input.nodes).map_err(|e| AppError::Internal(e.to_string()))?;
        let now = now_ms();
        let id = match id {
            Some(id) => {
                let old = self.get_deployment(id)?;
                if old.pack_id != input.pack_id {
                    return Err(AppError::Invalid("已有的部署不能换成另一个部署包，请新建一个部署".into()));
                }
                if old.layout != input.layout {
                    return Err(AppError::Invalid("已有的部署不能改部署方式（单节点 / 单机集群 / 多机集群），请新建一个部署".into()));
                }
                self.db.execute(
                    "UPDATE deployments SET name = ?2, params_json = ?3, nodes_json = ?4, prod = ?5, updated_at = ?6 WHERE id = ?1",
                    params![id, name, params, nodes, input.prod, now],
                )?;
                id.to_string()
            }
            None => {
                let id = new_id();
                self.db.execute(
                    "INSERT INTO deployments (id, name, pack_id, params_json, nodes_json, prod, created_at, updated_at, layout) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8)",
                    params![id, name, input.pack_id, params, nodes, input.prod, now, input.layout],
                )?;
                id
            }
        };
        self.get_deployment(&id)
    }

    /// 从备份恢复一个部署：按原 ID 写入（已有同 ID 的就整个换成备份里的），保留原来的创建时间。
    /// 名字被另一个部署占了时在后面加「（来自备份）」；返回最后用的名字
    pub fn restore_deployment(&self, id: &str, input: &DeploymentInput, created_at: i64, updated_at: i64) -> AppResult<String> {
        let base = input.name.trim();
        if base.is_empty() || id.trim().is_empty() {
            return Err(AppError::Invalid("备份里有一个没有名字或没有 ID 的部署".into()));
        }
        let taken = |name: &str| -> AppResult<bool> {
            let other: Option<String> = self.db.query_row("SELECT id FROM deployments WHERE name = ?1", [name], |r| r.get(0)).optional()?;
            Ok(other.is_some_and(|o| o != id))
        };
        let mut name = base.to_string();
        let mut n = 1;
        while taken(&name)? {
            name = if n == 1 { format!("{base}（来自备份）") } else { format!("{base}（来自备份 {n}）") };
            n += 1;
        }
        let params = serde_json::to_string(&input.params).map_err(|e| AppError::Internal(e.to_string()))?;
        let nodes = serde_json::to_string(&input.nodes).map_err(|e| AppError::Internal(e.to_string()))?;
        self.db.execute(
            "INSERT INTO deployments (id, name, pack_id, params_json, nodes_json, prod, created_at, updated_at, layout) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (id) DO UPDATE SET name = excluded.name, pack_id = excluded.pack_id, params_json = excluded.params_json, nodes_json = excluded.nodes_json, prod = excluded.prod, updated_at = excluded.updated_at, layout = excluded.layout",
            params![id, name, input.pack_id, params, nodes, input.prod, created_at, updated_at, input.layout],
        )?;
        Ok(name)
    }

    /// 清掉一个部署保存的全部密码（从备份覆盖时先清，结果才和备份一致）
    pub fn clear_deploy_secrets(&self, deploy_id: &str) -> AppResult<()> {
        self.db.execute("DELETE FROM deployment_secrets WHERE deploy_id = ?1", [deploy_id])?;
        Ok(())
    }

    /// 只删 Qimen 里的记录（连同保存的密码）；节点上的东西不动
    pub fn delete_deployment(&self, id: &str) -> AppResult<()> {
        self.db.execute("DELETE FROM deployments WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn deploy_secret_keys(&self, deploy_id: &str) -> AppResult<Vec<String>> {
        let mut stmt = self.db.prepare("SELECT key FROM deployment_secrets WHERE deploy_id = ?1 ORDER BY key")?;
        let v = stmt.query_map([deploy_id], |r| r.get(0))?.collect::<Result<Vec<String>, _>>()?;
        Ok(v)
    }

    pub fn set_deploy_secret(&self, vault: &Vault, deploy_id: &str, key: &str, value: &str) -> AppResult<()> {
        let sealed = vault.seal(&aad(deploy_id, key), value.as_bytes())?;
        self.db.execute(
            "INSERT INTO deployment_secrets (deploy_id, key, nonce, ciphertext) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (deploy_id, key) DO UPDATE SET nonce = excluded.nonce, ciphertext = excluded.ciphertext",
            params![deploy_id, key, sealed.nonce, sealed.ciphertext],
        )?;
        Ok(())
    }

    /// 解密读取（只在 Rust 内部使用，不暴露为前端命令）
    pub fn get_deploy_secret(&self, vault: &Vault, deploy_id: &str, key: &str) -> AppResult<Option<Zeroizing<String>>> {
        let row: Option<(Vec<u8>, Vec<u8>)> = self
            .db
            .query_row("SELECT nonce, ciphertext FROM deployment_secrets WHERE deploy_id = ?1 AND key = ?2", params![deploy_id, key], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((nonce, ct)) = row else { return Ok(None) };
        let plain = vault.open(&aad(deploy_id, key), &nonce, &ct)?;
        let s = String::from_utf8(plain.to_vec()).map_err(|_| AppError::SecretUnavailable)?;
        Ok(Some(Zeroizing::new(s)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret::testing::MemorySource;

    fn input(name: &str) -> DeploymentInput {
        DeploymentInput {
            name: name.into(),
            pack_id: "clickhouse".into(),
            params: [("BASE_DIR".to_string(), "/opt/ch".to_string())].into(),
            nodes: vec![DeployNode { conn_id: "c1".into(), address: Some("10.0.0.11".into()), roles: vec!["ch".into(), "keeper".into()], fields: [("shard".to_string(), "1".to_string())].into() }],
            prod: true,
            layout: "cluster".into(),
        }
    }

    #[test]
    fn deployments_round_trip_and_enforce_rules() {
        let store = Store::open_in_memory().unwrap();
        let d = store.save_deployment(None, &input(" 订单集群 ")).unwrap();
        assert_eq!((d.name.as_str(), d.pack_id.as_str(), d.prod), ("订单集群", "clickhouse", true));
        assert_eq!(d.nodes, input("x").nodes);
        assert_eq!(d.params["BASE_DIR"], "/opt/ch");
        assert!(d.secret_keys.is_empty());

        // 改名、改参数；重名和空名被拒绝；不能换包
        let mut next = input("订单集群-新");
        next.params.insert("VIP".into(), "10.0.0.100".into());
        next.prod = false;
        let d2 = store.save_deployment(Some(&d.id), &next).unwrap();
        assert_eq!((d2.id.as_str(), d2.name.as_str(), d2.prod), (d.id.as_str(), "订单集群-新", false));
        assert_eq!(d2.params["VIP"], "10.0.0.100");
        // 自己保存成自己的名字不算重名
        store.save_deployment(Some(&d.id), &next).unwrap();
        let other = store.save_deployment(None, &input("另一个")).unwrap();
        let e = store.save_deployment(Some(&other.id), &next).unwrap_err().to_string();
        assert!(e.contains("已经有一个叫「订单集群-新」的部署"), "{e}");
        assert!(store.save_deployment(None, &input("  ")).is_err());
        let mut swapped = next.clone();
        swapped.pack_id = "redis".into();
        let e = store.save_deployment(Some(&d.id), &swapped).unwrap_err().to_string();
        assert!(e.contains("不能换成另一个部署包"), "{e}");
        // 部署方式：新建时记下来，之后不能改
        assert_eq!(d2.layout, "cluster");
        let mut relaid = next.clone();
        relaid.layout = "single".into();
        let e = store.save_deployment(Some(&d.id), &relaid).unwrap_err().to_string();
        assert!(e.contains("不能改部署方式"), "{e}");
        let mut one = input("单节点的");
        one.layout = "single".into();
        let one = store.save_deployment(None, &one).unwrap();
        assert_eq!(store.get_deployment(&one.id).unwrap().layout, "single");
        store.delete_deployment(&one.id).unwrap();

        let names: Vec<String> = store.list_deployments().unwrap().into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["另一个", "订单集群-新"]);
        assert!(store.get_deployment("nope").is_err());
    }

    #[test]
    fn secrets_are_encrypted_bound_to_their_slot_and_deleted_with_the_deployment() {
        let store = Store::open_in_memory().unwrap();
        let vault = Vault::unlock(&MemorySource::default()).unwrap();
        let a = store.save_deployment(None, &input("a")).unwrap();
        let b = store.save_deployment(None, &input("b")).unwrap();
        store.set_deploy_secret(&vault, &a.id, "DEFAULT_PASSWORD", "Sup3r-Secret!").unwrap();
        store.set_deploy_secret(&vault, &a.id, "APP_PASSWORD", "app-pass").unwrap();
        assert_eq!(store.get_deploy_secret(&vault, &a.id, "DEFAULT_PASSWORD").unwrap().unwrap().as_str(), "Sup3r-Secret!");
        assert!(store.get_deploy_secret(&vault, &a.id, "NOPE").unwrap().is_none());
        assert_eq!(store.get_deployment(&a.id).unwrap().secret_keys, ["APP_PASSWORD", "DEFAULT_PASSWORD"]);
        // 覆盖
        store.set_deploy_secret(&vault, &a.id, "APP_PASSWORD", "new-pass").unwrap();
        assert_eq!(store.get_deploy_secret(&vault, &a.id, "APP_PASSWORD").unwrap().unwrap().as_str(), "new-pass");

        // 库里没有明文
        let (nonce, ct): (Vec<u8>, Vec<u8>) = store.db.query_row("SELECT nonce, ciphertext FROM deployment_secrets WHERE deploy_id = ?1 AND key = 'DEFAULT_PASSWORD'", [&a.id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert!(!ct.windows(5).any(|w| w == b"Sup3r"));
        // 把密文挪到另一个部署 / 另一个参数名下都解不开
        store.db.execute("INSERT INTO deployment_secrets (deploy_id, key, nonce, ciphertext) VALUES (?1, 'DEFAULT_PASSWORD', ?2, ?3)", params![b.id, nonce, ct]).unwrap();
        assert!(store.get_deploy_secret(&vault, &b.id, "DEFAULT_PASSWORD").is_err());
        store.db.execute("UPDATE deployment_secrets SET key = 'MOVED' WHERE deploy_id = ?1 AND key = 'DEFAULT_PASSWORD'", [&a.id]).unwrap();
        assert!(store.get_deploy_secret(&vault, &a.id, "MOVED").is_err());

        // 删部署时密码一起删
        store.delete_deployment(&a.id).unwrap();
        let left: i64 = store.db.query_row("SELECT COUNT(*) FROM deployment_secrets WHERE deploy_id = ?1", [&a.id], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
        assert!(store.get_deployment(&a.id).is_err());
    }
}
