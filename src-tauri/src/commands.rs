//! 前端可调用的 Tauri 命令。全部为 async，在后台线程执行，不阻塞 UI 主线程。

use std::sync::{Arc, Mutex, MutexGuard};

use tauri::State;

use crate::error::{AppError, AppResult};
use crate::model::{Connection, ConnectionInput, Group, SecretField, Tree};
use crate::secret::{KeySource, Vault};
use crate::store::Store;

pub struct AppState {
    store: Mutex<Store>,
    key_source: Box<dyn KeySource>,
    /// 首次需要加解密时才读取主密钥（macOS 此时才弹钥匙串授权）。
    vault: Mutex<Option<Arc<Vault>>>,
}

impl AppState {
    pub fn new(store: Store, key_source: Box<dyn KeySource>) -> Self {
        Self { store: Mutex::new(store), key_source, vault: Mutex::new(None) }
    }

    pub fn store(&self) -> AppResult<MutexGuard<'_, Store>> {
        self.store.lock().map_err(|_| AppError::Internal("配置库锁已损坏".into()))
    }

    pub fn vault(&self) -> AppResult<Arc<Vault>> {
        let mut slot = self.vault.lock().map_err(|_| AppError::Internal("密钥锁已损坏".into()))?;
        if let Some(v) = slot.as_ref() {
            return Ok(v.clone());
        }
        let v = Arc::new(Vault::unlock(self.key_source.as_ref())?);
        if v.newly_created && self.store()?.has_any_secret()? {
            tracing::warn!("系统凭据库中的主密钥丢失，已生成新密钥；此前保存的密码需要重新输入");
        }
        *slot = Some(v.clone());
        Ok(v)
    }
}

#[tauri::command]
pub async fn list_tree(state: State<'_, AppState>) -> AppResult<Tree> {
    state.store()?.list_tree()
}

#[tauri::command]
pub async fn create_group(state: State<'_, AppState>, name: String, parent_id: Option<String>) -> AppResult<Group> {
    state.store()?.create_group(&name, parent_id.as_deref())
}

#[tauri::command]
pub async fn rename_group(state: State<'_, AppState>, id: String, name: String) -> AppResult<()> {
    state.store()?.rename_group(&id, &name)
}

#[tauri::command]
pub async fn move_group(state: State<'_, AppState>, id: String, parent_id: Option<String>) -> AppResult<()> {
    state.store()?.move_group(&id, parent_id.as_deref())
}

#[tauri::command]
pub async fn delete_group(state: State<'_, AppState>, id: String) -> AppResult<()> {
    state.store()?.delete_group(&id)
}

#[tauri::command]
pub async fn create_connection(state: State<'_, AppState>, input: ConnectionInput) -> AppResult<Connection> {
    state.store()?.create_connection(&input)
}

#[tauri::command]
pub async fn update_connection(
    state: State<'_, AppState>,
    id: String,
    input: ConnectionInput,
) -> AppResult<Connection> {
    state.store()?.update_connection(&id, &input)
}

#[tauri::command]
pub async fn move_connection(state: State<'_, AppState>, id: String, group_id: Option<String>) -> AppResult<()> {
    state.store()?.move_connection(&id, group_id.as_deref())
}

#[tauri::command]
pub async fn delete_connection(state: State<'_, AppState>, id: String) -> AppResult<()> {
    state.store()?.delete_connection(&id)
}

/// 保存或清除敏感字段（value 为 null 表示清除）。明文只进不出。
#[tauri::command]
pub async fn set_secret(
    state: State<'_, AppState>,
    conn_id: String,
    field: SecretField,
    value: Option<String>,
) -> AppResult<()> {
    match value.map(zeroize::Zeroizing::new) {
        Some(v) => {
            let vault = state.vault()?;
            state.store()?.set_secret(&vault, &conn_id, field, &v)
        }
        // 清除不需要主密钥，避免仅为删除而弹钥匙串授权
        None => state.store()?.clear_secret(&conn_id, field),
    }
}

#[tauri::command]
pub async fn snippet_list(state: State<'_, AppState>) -> AppResult<Vec<crate::store::Snippet>> {
    state.store()?.list_snippets()
}

#[tauri::command]
pub async fn snippet_save(state: State<'_, AppState>, id: Option<i64>, name: String, content: String) -> AppResult<crate::store::Snippet> {
    state.store()?.save_snippet(id, &name, &content)
}

#[tauri::command]
pub async fn snippet_delete(state: State<'_, AppState>, id: i64) -> AppResult<()> {
    state.store()?.delete_snippet(id)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPaths {
    pub data_dir: String,
    pub log_dir: String,
    pub config_db: String,
}

/// 应用数据 / 日志位置（设置页里「打开日志文件夹」等用）
#[tauri::command]
pub async fn app_paths(app: tauri::AppHandle) -> AppResult<AppPaths> {
    use tauri::Manager;
    let p = app.path();
    let data = p.app_data_dir().map_err(|e| AppError::Internal(e.to_string()))?;
    let log = p.app_log_dir().map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(AppPaths {
        config_db: data.join("qimen.db").to_string_lossy().into_owned(),
        data_dir: data.to_string_lossy().into_owned(),
        log_dir: log.to_string_lossy().into_owned(),
    })
}

#[tauri::command]
pub async fn import_scan(source: crate::importer::Source, path: Option<String>) -> AppResult<crate::importer::Preview> {
    crate::importer::scan(source, path.as_deref().map(std::path::Path::new))
}

#[tauri::command]
pub async fn import_apply(
    state: State<'_, AppState>,
    items: Vec<crate::importer::ImportItem>,
    group_id: Option<String>,
) -> AppResult<crate::importer::ImportResult> {
    let store = state.store()?;
    crate::importer::apply(&store, &items, group_id.as_deref())
}

/// 导出加密备份到指定路径
#[tauri::command]
pub async fn backup_export(
    state: State<'_, AppState>,
    path: String,
    password: String,
) -> AppResult<crate::backup::BackupSummary> {
    let vault = state.vault()?;
    let (text, summary) = {
        let store = state.store()?;
        crate::backup::export(&store, &vault, &password)?
    };
    std::fs::write(&path, text)?;
    Ok(summary)
}

#[tauri::command]
pub async fn backup_inspect(path: String, password: String) -> AppResult<crate::backup::BackupSummary> {
    let text = std::fs::read_to_string(&path).map_err(|e| AppError::Invalid(format!("无法读取备份文件：{e}")))?;
    crate::backup::inspect(&text, &password)
}

#[tauri::command]
pub async fn backup_restore(
    state: State<'_, AppState>,
    deploys: State<'_, crate::deploy::DeployManager>,
    path: String,
    password: String,
    conflict: crate::backup::Conflict,
) -> AppResult<crate::backup::RestoreResult> {
    let text = std::fs::read_to_string(&path).map_err(|e| AppError::Invalid(format!("无法读取备份文件：{e}")))?;
    let vault = state.vault()?;
    let store = state.store()?;
    crate::backup::restore(&store, &vault, &text, &password, conflict, &|id| deploys.is_running(id))
}
