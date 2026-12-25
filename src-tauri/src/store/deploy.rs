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
    /// 外面的人 / 系统连这台服务器上的服务用的地址（连接信息里给出的、要对外通告的）。
    /// 不填就是连接的主机地址；云主机的公网 IP 不在网卡上，经内网 / VPN 连它时要填
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_address: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeploymentInput {
    pub name: String,
    /// 项目：部署列表按它分组；同一个项目里的名字要唯一
    #[serde(default = "default_project")]
    pub project: String,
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

pub fn default_project() -> String {
    "默认".into()
}

/// 部署的项目（左侧列表按它分组；和连接的分组一样能新建、改名、删除、排序）
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployProject {
    pub id: String,
    pub name: String,
    /// 上级项目（子项目）；None = 顶层
    #[serde(default)]
    pub parent_id: Option<String>,
    pub sort: i64,
}

pub fn default_layout() -> String {
    "cluster".into()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Deployment {
    pub id: String,
    pub name: String,
    pub project: String,
    pub pack_id: String,
    pub params: BTreeMap<String, String>,
    pub nodes: Vec<DeployNode>,
    pub prod: bool,
    pub layout: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// 在自己项目里的先后（小的在前；新建的排在最后；左侧列表拖动换位置）
    pub sort: i64,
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
type Row = (String, String, String, String, String, String, bool, i64, i64, String, i64);
const COLUMNS: &str = "id, name, project, pack_id, params_json, nodes_json, prod, created_at, updated_at, layout, sort";

fn read_row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?))
}

impl Store {
    fn deployment_from_row(&self, row: Row) -> AppResult<Deployment> {
        let (id, name, project, pack_id, params, nodes, prod, created_at, updated_at, layout, sort) = row;
        let secret_keys = self.deploy_secret_keys(&id)?;
        Ok(Deployment {
            params: serde_json::from_str(&params).map_err(|_| bad_json("参数"))?,
            nodes: serde_json::from_str(&nodes).map_err(|_| bad_json("节点清单"))?,
            id,
            name,
            project,
            pack_id,
            prod,
            layout,
            created_at,
            updated_at,
            sort,
            secret_keys,
        })
    }

    /// 全部部署：按项目（「默认」在第一个、其余按项目名）、项目里的先后（sort）、再按名字。
    /// 界面上左侧是按项目分组后各自按这个顺序排的
    pub fn list_deployments(&self) -> AppResult<Vec<Deployment>> {
        let mut stmt = self.db.prepare(&format!("SELECT {COLUMNS} FROM deployments ORDER BY CASE WHEN project = '默认' THEN 0 ELSE 1 END, project, sort, name COLLATE NOCASE"))?;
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
        let project = input.project.trim();
        let project = if project.is_empty() { default_project() } else { project.to_string() };
        // 同一个项目里重名：不报错，自动加编号（用户要的是「按部署类型起名、不用手动输入」）
        let taken = |name: &str| -> AppResult<bool> {
            let other: Option<String> = self.db.query_row("SELECT id FROM deployments WHERE name = ?1 AND project = ?2", params![name, project], |r| r.get(0)).optional()?;
            Ok(other.is_some_and(|o| Some(o.as_str()) != id))
        };
        let base = name.to_string();
        let mut name = base.clone();
        let mut n = 1;
        while taken(&name)? {
            n += 1;
            name = format!("{base} {n}");
        }
        self.ensure_deploy_project(&project)?;
        let params = serde_json::to_string(&input.params).map_err(|e| AppError::Internal(e.to_string()))?;
        let nodes = serde_json::to_string(&input.nodes).map_err(|e| AppError::Internal(e.to_string()))?;
        let now = now_ms();
        // 排在所在项目的最后（换了项目也排到新项目的最后）
        let next_sort = |project: &str| -> AppResult<i64> {
            Ok(self.db.query_row("SELECT COALESCE(MAX(sort), -1) + 1 FROM deployments WHERE project = ?1", [project], |r| r.get(0))?)
        };
        let id = match id {
            Some(id) => {
                let old = self.get_deployment(id)?;
                if old.pack_id != input.pack_id {
                    return Err(AppError::Invalid("已有的部署不能换成另一个部署包，请新建一个部署".into()));
                }
                if old.layout != input.layout {
                    return Err(AppError::Invalid("已有的部署不能改部署方式（单节点 / 单机集群 / 多机集群），请新建一个部署".into()));
                }
                let sort = if old.project != project { next_sort(&project)? } else { old.sort };
                self.db.execute(
                    "UPDATE deployments SET name = ?2, project = ?7, params_json = ?3, nodes_json = ?4, prod = ?5, updated_at = ?6, sort = ?8 WHERE id = ?1",
                    params![id, name, params, nodes, input.prod, now, project, sort],
                )?;
                id.to_string()
            }
            None => {
                let id = new_id();
                let sort = next_sort(&project)?;
                self.db.execute(
                    "INSERT INTO deployments (id, name, project, pack_id, params_json, nodes_json, prod, created_at, updated_at, layout, sort) VALUES (?1, ?2, ?9, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?10)",
                    params![id, name, input.pack_id, params, nodes, input.prod, now, input.layout, project, sort],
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
        let project = input.project.trim();
        let project = if project.is_empty() { default_project() } else { project.to_string() };
        let taken = |name: &str| -> AppResult<bool> {
            let other: Option<String> = self.db.query_row("SELECT id FROM deployments WHERE name = ?1 AND project = ?2", params![name, project], |r| r.get(0)).optional()?;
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
            "INSERT INTO deployments (id, name, project, pack_id, params_json, nodes_json, prod, created_at, updated_at, layout) VALUES (?1, ?2, ?10, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT (id) DO UPDATE SET name = excluded.name, project = excluded.project, pack_id = excluded.pack_id, params_json = excluded.params_json, nodes_json = excluded.nodes_json, prod = excluded.prod, updated_at = excluded.updated_at, layout = excluded.layout",
            params![id, name, input.pack_id, params, nodes, input.prod, created_at, updated_at, input.layout, project],
        )?;
        Ok(name)
    }

    // ---------- 部署的项目 ----------

    /// 全部项目（平的，按 sort、名字排）；父子的先后由界面按 parentId 拼
    pub fn list_deploy_projects(&self) -> AppResult<Vec<DeployProject>> {
        let mut stmt = self.db.prepare("SELECT id, name, parent_id, sort FROM deploy_projects ORDER BY sort, name")?;
        let v = stmt.query_map([], |r| Ok(DeployProject { id: r.get(0)?, name: r.get(1)?, parent_id: r.get(2)?, sort: r.get(3)? }))?.collect::<Result<Vec<_>, _>>()?;
        Ok(v)
    }

    /// 新建一个项目（`parent` 给了就是它的子项目）；同名的不重复建，直接返回现有的
    pub fn create_deploy_project(&self, name: &str, parent: Option<&str>) -> AppResult<DeployProject> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::Invalid("项目名称不能为空".into()));
        }
        if let Some(p) = self.db.query_row("SELECT id, name, parent_id, sort FROM deploy_projects WHERE name = ?1", [name], |r| Ok(DeployProject { id: r.get(0)?, name: r.get(1)?, parent_id: r.get(2)?, sort: r.get(3)? })).optional()? {
            return Ok(p);
        }
        if let Some(p) = parent {
            let exists: bool = self.db.query_row("SELECT EXISTS(SELECT 1 FROM deploy_projects WHERE id = ?1)", [p], |r| r.get(0))?;
            if !exists {
                return Err(AppError::NotFound(format!("上级项目 {p}")));
            }
        }
        let sort: i64 = self.db.query_row("SELECT COALESCE(MAX(sort), -1) + 1 FROM deploy_projects WHERE parent_id IS ?1", [parent], |r| r.get(0))?;
        let p = DeployProject { id: new_id(), name: name.into(), parent_id: parent.map(Into::into), sort };
        self.db.execute("INSERT INTO deploy_projects (id, name, parent_id, sort) VALUES (?1, ?2, ?3, ?4)", params![p.id, p.name, p.parent_id, p.sort])?;
        Ok(p)
    }

    /// 改名：里面的部署跟着改（它们存的是项目名）
    pub fn rename_deploy_project(&self, id: &str, name: &str) -> AppResult<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::Invalid("项目名称不能为空".into()));
        }
        let old: String = self.db.query_row("SELECT name FROM deploy_projects WHERE id = ?1", [id], |r| r.get(0)).optional()?.ok_or_else(|| AppError::NotFound(format!("项目 {id}")))?;
        if old == name {
            return Ok(());
        }
        if self.db.query_row("SELECT EXISTS(SELECT 1 FROM deploy_projects WHERE name = ?1)", [name], |r| r.get::<_, bool>(0))? {
            return Err(AppError::Invalid(format!("已经有一个叫「{name}」的项目")));
        }
        let tx = self.db.unchecked_transaction()?;
        tx.execute("UPDATE deploy_projects SET name = ?2 WHERE id = ?1", params![id, name])?;
        tx.execute("UPDATE deployments SET project = ?2 WHERE project = ?1", params![old, name])?;
        // 绑定在这个项目上的部署服务器跟着改
        tx.execute("UPDATE connections SET deploy_project = ?2 WHERE deploy_project = ?1", params![old, name])?;
        tx.commit()?;
        Ok(())
    }

    /// 删除项目。**里面还有部署（包括子项目里的）就不许删**——先把部署移走或删掉；
    /// 只剩空的子项目时，子项目上移到它的上级（用户 2026-12-08 定的规矩，和连接的分组一样）
    pub fn delete_deploy_project(&mut self, id: &str) -> AppResult<()> {
        let (old, parent): (String, Option<String>) = self
            .db
            .query_row("SELECT name, parent_id FROM deploy_projects WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("项目 {id}")))?;
        if old == default_project() && parent.is_none() {
            return Err(AppError::Invalid("「默认」项目不能删除".into()));
        }
        // 整棵子树（含子项目）里的部署数：有部署就不让删
        let inside: i64 = self.db.query_row(
            "WITH RECURSIVE sub(id, name) AS (SELECT id, name FROM deploy_projects WHERE id = ?1 UNION ALL SELECT p.id, p.name FROM deploy_projects p JOIN sub ON p.parent_id = sub.id)
             SELECT COUNT(*) FROM deployments WHERE project IN (SELECT name FROM sub)",
            [id],
            |r| r.get(0),
        )?;
        if inside > 0 {
            return Err(AppError::Invalid(format!("项目「{old}」里还有 {inside} 个部署（包括子项目里的），先把它们移走或删掉，再删项目")));
        }
        // 绑定在这棵子树里的部署服务器也不许留在没有项目的状态
        let servers: i64 = self.db.query_row(
            "WITH RECURSIVE sub(id, name) AS (SELECT id, name FROM deploy_projects WHERE id = ?1 UNION ALL SELECT p.id, p.name FROM deploy_projects p JOIN sub ON p.parent_id = sub.id)
             SELECT COUNT(*) FROM connections WHERE deploy_project IN (SELECT name FROM sub)",
            [id],
            |r| r.get(0),
        )?;
        if servers > 0 {
            return Err(AppError::Invalid(format!("项目「{old}」里还有 {servers} 台部署服务器（包括子项目里的），先把它们删掉，再删项目")));
        }
        let tx = self.db.transaction()?;
        // 空项目：子项目挂到上级（没有上级就到顶层）
        tx.execute("UPDATE deploy_projects SET parent_id = ?2 WHERE parent_id = ?1", params![id, parent])?;
        tx.execute("DELETE FROM deploy_projects WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// 在**同一级**里往上 / 往下挪一位（整串重新编号，sort 有重复也换得开）
    pub fn move_deploy_project(&self, id: &str, up: bool) -> AppResult<()> {
        let all = self.list_deploy_projects()?;
        let parent = all.iter().find(|p| p.id == id).ok_or_else(|| AppError::NotFound(format!("项目 {id}")))?.parent_id.clone();
        let mut siblings: Vec<DeployProject> = all.into_iter().filter(|p| p.parent_id == parent).collect();
        let i = siblings.iter().position(|p| p.id == id).ok_or_else(|| AppError::NotFound(format!("项目 {id}")))?;
        let j = if up { i.checked_sub(1) } else { (i + 1 < siblings.len()).then_some(i + 1) };
        let Some(j) = j else { return Ok(()) };
        siblings.swap(i, j);
        let tx = self.db.unchecked_transaction()?;
        for (k, p) in siblings.iter().enumerate() {
            tx.execute("UPDATE deploy_projects SET sort = ?2 WHERE id = ?1", params![p.id, k as i64])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 拖拽换位置：把项目挪到同一级里 `before` 那个项目的前面（None = 挪到最后）。只在同一级里换
    pub fn move_deploy_project_to(&self, id: &str, before: Option<&str>) -> AppResult<()> {
        let all = self.list_deploy_projects()?;
        let me = all.iter().find(|p| p.id == id).ok_or_else(|| AppError::NotFound(format!("项目 {id}")))?;
        let parent = me.parent_id.clone();
        let mut sibs: Vec<String> = all.iter().filter(|p| p.parent_id == parent).map(|p| p.id.clone()).collect();
        sibs.retain(|x| x != id);
        match before {
            Some(b) => {
                if b == id {
                    return Ok(());
                }
                let Some(i) = sibs.iter().position(|x| x == b) else { return Ok(()) };
                sibs.insert(i, id.to_string());
            }
            None => sibs.push(id.to_string()),
        }
        let tx = self.db.unchecked_transaction()?;
        for (k, sid) in sibs.iter().enumerate() {
            tx.execute("UPDATE deploy_projects SET sort = ?2 WHERE id = ?1", params![sid, k as i64])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 拖拽换位置：把这个部署挪到 `project` 项目里、`before` 那个部署的前面（None = 放到那个项目的最后）。
    /// 同一个项目里就是换顺序；项目不一样 = 移到那个项目里。两边的先后都整串重新编号
    pub fn move_deployment(&self, id: &str, project: &str, before: Option<&str>) -> AppResult<()> {
        let list: Vec<(String, String)> = {
            let mut stmt = self.db.prepare("SELECT id, project FROM deployments ORDER BY CASE WHEN project = '默认' THEN 0 ELSE 1 END, project, sort, name COLLATE NOCASE")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<Vec<_>, _>>()?
        };
        let old_project = list.iter().find(|(i, _)| i == id).map(|(_, p)| p.clone()).ok_or_else(|| AppError::NotFound("部署（可能已被删除）".into()))?;
        let target = project.trim();
        let target = if target.is_empty() { default_project() } else { target.to_string() };
        if target != old_project {
            let exists: bool = self.db.query_row("SELECT EXISTS(SELECT 1 FROM deploy_projects WHERE name = ?1)", [&target], |r| r.get(0))?;
            if !exists {
                return Err(AppError::NotFound(format!("项目「{target}」")));
            }
        }
        let mut target_ids: Vec<String> = list.iter().filter(|(i, p)| p == &target && i != id).map(|(i, _)| i.clone()).collect();
        match before {
            Some(b) if b != id => {
                let Some(pos) = target_ids.iter().position(|x| x == b) else { return Ok(()) };
                target_ids.insert(pos, id.to_string());
            }
            // before 就是自己：不动
            Some(_) => return Ok(()),
            None => target_ids.push(id.to_string()),
        }
        // 挪到别的项目时，那边有同名的：和保存时一样自动加编号（同一个项目里名字不能重复）
        let mut new_name: Option<String> = None;
        if old_project != target {
            let base: String = self.db.query_row("SELECT name FROM deployments WHERE id = ?1", [id], |r| r.get(0))?;
            let taken = |name: &str| -> AppResult<bool> {
                let other: Option<String> = self.db.query_row("SELECT id FROM deployments WHERE name = ?1 AND project = ?2", params![name, target], |r| r.get(0)).optional()?;
                Ok(other.is_some_and(|o| o != id))
            };
            if taken(&base)? {
                let mut name = base.clone();
                let mut n = 2;
                while taken(&name)? {
                    name = format!("{base} {n}");
                    n += 1;
                }
                new_name = Some(name);
            }
        }
        let tx = self.db.unchecked_transaction()?;
        for (k, did) in target_ids.iter().enumerate() {
            tx.execute("UPDATE deployments SET sort = ?2 WHERE id = ?1", params![did, k as i64])?;
        }
        if old_project != target {
            let old_ids: Vec<String> = list.iter().filter(|(i, p)| p == &old_project && i != id).map(|(i, _)| i.clone()).collect();
            for (k, did) in old_ids.iter().enumerate() {
                tx.execute("UPDATE deployments SET sort = ?2 WHERE id = ?1", params![did, k as i64])?;
            }
            match &new_name {
                Some(name) => tx.execute("UPDATE deployments SET project = ?2, name = ?3, updated_at = ?4 WHERE id = ?1", params![id, target, name, now_ms()])?,
                None => tx.execute("UPDATE deployments SET project = ?2, updated_at = ?3 WHERE id = ?1", params![id, target, now_ms()])?,
            };
        }
        tx.commit()?;
        Ok(())
    }

    /// 保存部署时确保它的项目在表里（填了新项目名就自动建一个）
    pub fn ensure_deploy_project(&self, name: &str) -> AppResult<()> {
        let exists: bool = self.db.query_row("SELECT EXISTS(SELECT 1 FROM deploy_projects WHERE name = ?1)", [name], |r| r.get(0))?;
        if !exists {
            self.create_deploy_project(name, None)?;
        }
        Ok(())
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
            project: "默认".into(),
            pack_id: "clickhouse".into(),
            params: [("BASE_DIR".to_string(), "/opt/ch".to_string())].into(),
            nodes: vec![DeployNode { conn_id: "c1".into(), address: Some("10.0.0.11".into()), public_address: None, roles: vec!["ch".into(), "keeper".into()], fields: [("shard".to_string(), "1".to_string())].into() }],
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
        // 同一个项目里重名：自动加编号，不报错
        let other = store.save_deployment(None, &input("另一个")).unwrap();
        let renamed = store.save_deployment(Some(&other.id), &next).unwrap();
        assert_eq!(renamed.name, "订单集群-新 2");
        // 不同项目可以同名
        let mut p2 = input("订单集群-新");
        p2.project = "项目二".into();
        let in_p2 = store.save_deployment(None, &p2).unwrap();
        assert_eq!((in_p2.name.as_str(), in_p2.project.as_str()), ("订单集群-新", "项目二"));
        store.delete_deployment(&in_p2.id).unwrap();
        // 名字不能是空的（空着按部署类型起名是上层的事）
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
        // 按项目、再按名字排（「另一个」在重名那次被改成了「订单集群-新 2」）
        assert_eq!(names, ["订单集群-新", "订单集群-新 2"]);
        assert!(store.get_deployment("nope").is_err());
    }

    #[test]
    fn projects_can_be_created_renamed_deleted_and_reordered() {
        let mut store = Store::open_in_memory().unwrap();
        // 空库里一个项目都没有；保存部署时自动建
        assert!(store.list_deploy_projects().unwrap().is_empty());
        let d = store.save_deployment(None, &input("甲")).unwrap();
        assert_eq!(d.project, "默认");
        assert_eq!(store.list_deploy_projects().unwrap().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["默认"]);
        // 新建：按先后排；同名的直接返回现有的
        let ops = store.create_deploy_project("运维", None).unwrap();
        let same = store.create_deploy_project(" 运维 ", None).unwrap();
        assert_eq!(ops.id, same.id);
        let backup = store.create_deploy_project("备份", None).unwrap();
        // 顶层项目的先后（子项目挂在上级下面，不在这个列表里）
        let order = |s: &Store| s.list_deploy_projects().unwrap().into_iter().filter(|p| p.parent_id.is_none()).map(|p| p.name).collect::<Vec<_>>();
        assert_eq!(order(&store), ["默认", "运维", "备份"]);
        assert!(store.create_deploy_project("  ", None).is_err());
        // 上移下移：到头了不动
        store.move_deploy_project(&backup.id, true).unwrap();
        assert_eq!(order(&store), ["默认", "备份", "运维"]);
        store.move_deploy_project(&backup.id, true).unwrap();
        store.move_deploy_project(&backup.id, true).unwrap();
        assert_eq!(order(&store), ["备份", "默认", "运维"]);
        store.move_deploy_project(&backup.id, false).unwrap();
        assert_eq!(order(&store), ["默认", "备份", "运维"]);
        // 改名：里面的部署跟着改；重名拒绝
        let mut moved = input("乙");
        moved.project = "备份".into();
        let b = store.save_deployment(None, &moved).unwrap();
        store.rename_deploy_project(&backup.id, "冷备").unwrap();
        assert_eq!(store.get_deployment(&b.id).unwrap().project, "冷备");
        assert!(store.rename_deploy_project(&backup.id, "运维").unwrap_err().to_string().contains("已经有一个叫「运维」的项目"));
        // 删除：里面有部署就不许删（先把部署移走或删掉）；「默认」不能删
        let e = store.delete_deploy_project(&backup.id).unwrap_err().to_string();
        assert!(e.contains("还有 1 个部署"), "{e}");
        store.delete_deployment(&b.id).unwrap();
        store.delete_deploy_project(&backup.id).unwrap();
        assert_eq!(order(&store), ["默认", "运维"]);
        let keep = store.list_deploy_projects().unwrap().into_iter().find(|p| p.name == "默认").unwrap();
        assert!(store.delete_deploy_project(&keep.id).unwrap_err().to_string().contains("不能删除"));
        // 子项目：挂在上级下面；同级里上移下移；删掉时子项目和部署都挪到上级
        let sub1 = store.create_deploy_project("子一", Some(&ops.id)).unwrap();
        let sub2 = store.create_deploy_project("子二", Some(&ops.id)).unwrap();
        assert_eq!((sub1.parent_id.as_deref(), sub2.parent_id.as_deref()), (Some(ops.id.as_str()), Some(ops.id.as_str())));
        assert!(store.create_deploy_project("孤儿", Some("nope")).is_err());
        store.move_deploy_project(&sub2.id, true).unwrap();
        let sibs: Vec<String> = store.list_deploy_projects().unwrap().into_iter().filter(|p| p.parent_id.as_deref() == Some(ops.id.as_str())).map(|p| p.name).collect();
        assert_eq!(sibs, ["子二", "子一"]);
        let mut in_sub = input("子项目里的");
        in_sub.project = "子二".into();
        let sd = store.save_deployment(None, &in_sub).unwrap();
        let mut in_parent = input("上级里的");
        in_parent.project = "运维".into();
        let pd = store.save_deployment(None, &in_parent).unwrap();
        // 里面有部署（包括子项目里的）：不许删
        let e = store.delete_deploy_project(&ops.id).unwrap_err().to_string();
        assert!(e.contains("还有 2 个部署"), "{e}");
        let e = store.delete_deploy_project(&sub2.id).unwrap_err().to_string();
        assert!(e.contains("还有 1 个部署"), "{e}");
        // 把部署删掉之后就能删；空的子项目挂到上级（没有上级就到顶层）
        store.delete_deployment(&sd.id).unwrap();
        store.delete_deployment(&pd.id).unwrap();
        store.delete_deploy_project(&ops.id).unwrap();
        let sub2_now = store.list_deploy_projects().unwrap().into_iter().find(|p| p.id == sub2.id).unwrap();
        assert_eq!(sub2_now.parent_id, None);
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

    #[test]
    fn deployments_can_be_reordered_by_drag_and_moved_between_projects() {
        let store = Store::open_in_memory().unwrap();
        // 新建的按先后排在项目最后（不再按名字排）
        let c = store.save_deployment(None, &input("c")).unwrap();
        let a = store.save_deployment(None, &input("a")).unwrap();
        let b = store.save_deployment(None, &input("b")).unwrap();
        let names = |s: &Store, project: &str| s.list_deployments().unwrap().into_iter().filter(|d| d.project == project).map(|d| d.name).collect::<Vec<_>>();
        assert_eq!(names(&store, "默认"), ["c", "a", "b"]);
        // 拖到某个的前面
        store.move_deployment(&b.id, "默认", Some(&c.id)).unwrap();
        assert_eq!(names(&store, "默认"), ["b", "c", "a"]);
        store.move_deployment(&b.id, "默认", Some(&a.id)).unwrap();
        assert_eq!(names(&store, "默认"), ["c", "b", "a"]);
        // 不给 before = 放到最后
        store.move_deployment(&c.id, "默认", None).unwrap();
        assert_eq!(names(&store, "默认"), ["b", "a", "c"]);
        // 拖到自己身上、或者 before 不在这个项目里：不做任何事
        store.move_deployment(&b.id, "默认", Some(&b.id)).unwrap();
        store.move_deployment(&b.id, "默认", Some("nope")).unwrap();
        assert_eq!(names(&store, "默认"), ["b", "a", "c"]);
        // 移到另一个项目：排到那个项目里指定位置；没有这个项目报错
        store.create_deploy_project("项目二", None).unwrap();
        let e = store.move_deployment(&a.id, "没有的项目", None).unwrap_err().to_string();
        assert!(e.contains("没有的项目"), "{e}");
        store.move_deployment(&a.id, "项目二", None).unwrap();
        assert_eq!(names(&store, "默认"), ["b", "c"]);
        assert_eq!(names(&store, "项目二"), ["a"]);
        store.move_deployment(&b.id, "项目二", Some(&a.id)).unwrap();
        assert_eq!(names(&store, "默认"), ["c"]);
        assert_eq!(names(&store, "项目二"), ["b", "a"]);
        // 在编辑部署里换了项目：排在新项目的最后
        let mut moved = input("c");
        moved.project = "项目二".into();
        store.save_deployment(Some(&c.id), &moved).unwrap();
        assert_eq!(names(&store, "项目二"), ["b", "a", "c"]);
        // 拖进别的项目时那边有同名的：自动加编号（同一个项目里名字不能重复）
        let dup = store.save_deployment(None, &input("b")).unwrap();
        store.move_deployment(&dup.id, "项目二", Some(&a.id)).unwrap();
        assert_eq!(names(&store, "项目二"), ["b", "b 2", "a", "c"]);
    }

    #[test]
    fn projects_can_be_reordered_by_drag_among_siblings() {
        let store = Store::open_in_memory().unwrap();
        let p1 = store.create_deploy_project("一", None).unwrap();
        let p2 = store.create_deploy_project("二", None).unwrap();
        let p3 = store.create_deploy_project("三", None).unwrap();
        let order = |s: &Store| s.list_deploy_projects().unwrap().into_iter().filter(|p| p.parent_id.is_none()).map(|p| p.name).collect::<Vec<_>>();
        assert_eq!(order(&store), ["一", "二", "三"]);
        store.move_deploy_project_to(&p3.id, Some(&p1.id)).unwrap();
        assert_eq!(order(&store), ["三", "一", "二"]);
        store.move_deploy_project_to(&p1.id, Some(&p2.id)).unwrap();
        assert_eq!(order(&store), ["三", "一", "二"]);
        store.move_deploy_project_to(&p3.id, None).unwrap();
        assert_eq!(order(&store), ["一", "二", "三"]);
        // 子项目只在同级里换；before 不是同级的不动
        let s1 = store.create_deploy_project("子一", Some(&p1.id)).unwrap();
        let s2 = store.create_deploy_project("子二", Some(&p1.id)).unwrap();
        store.move_deploy_project_to(&s2.id, Some(&s1.id)).unwrap();
        store.move_deploy_project_to(&s1.id, Some(&p2.id)).unwrap();
        let subs: Vec<String> = store.list_deploy_projects().unwrap().into_iter().filter(|p| p.parent_id.as_deref() == Some(p1.id.as_str())).map(|p| p.name).collect();
        assert_eq!(subs, ["子二", "子一"]);
        assert_eq!(order(&store), ["一", "二", "三"]);
        // 上移下移的旧做法照样能用
        store.move_deploy_project(&p3.id, true).unwrap();
        assert_eq!(order(&store), ["一", "三", "二"]);
    }
}
