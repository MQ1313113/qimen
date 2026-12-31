mod autobackup;
mod backup;
mod commands;
mod conntest;
mod db;
mod deploy;
mod error;
mod flash;
mod git;
mod importer;
mod jdbc_bridge;
mod logging;
mod model;
mod mq;
mod redis;
mod secret;
mod ssh;
mod store;
mod stress;
mod tunnel;
mod uartlog;
mod updater;

use tauri::Manager;

use crate::commands::AppState;
use crate::secret::{KEYRING_SERVICE, KeyringSource};
use crate::store::Store;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let builder = tauri::Builder::default();
    // macOS 默认菜单把 ⌘W 绑定为关闭窗口，会和"关闭标签"冲突，所以自定义菜单
    #[cfg(target_os = "macos")]
    let builder = builder.menu(macos_menu).on_menu_event(|app, event| {
        // 「Qimen → 设置…」：让界面把设置对话框打开
        if event.id().as_ref() == "settings" {
            use tauri::Emitter;
            let _ = app.emit("qimen://open-settings", ());
        }
    });
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            let paths = app.path();
            logging::init(&paths.app_log_dir()?);
            let db_path = paths.app_data_dir()?.join("qimen.db");
            tracing::info!(version = env!("CARGO_PKG_VERSION"), ?db_path, "Qimen 启动");
            let store = Store::open(&db_path)?;
            app.manage(AppState::new(store, Box::new(KeyringSource::new(KEYRING_SERVICE))));
            let known_hosts = paths.app_data_dir()?.join("known_hosts");
            app.manage(ssh::SshManager::new(app.handle().clone(), known_hosts));
            app.manage(redis::RedisManager::new());
            app.manage(db::DbManager::new());
            // 内置部署包释放到数据目录；用户自己的包放在旁边的 packs/ 里
            let data_dir = paths.app_data_dir()?;
            let builtin_packs = data_dir.join("packs-builtin");
            if let Err(e) = deploy::install_builtin(&builtin_packs) {
                tracing::error!(error = %e, "内置部署包没能释放到数据目录，部署功能里将看不到它们");
            }
            app.manage(flash::FlashManager::new());
            app.manage(uartlog::UartManager::new());
            app.manage(stress::StressManager::new());
            app.manage(updater::UpdaterState::new());
            app.manage(git::GitManager::new(data_dir.join("git-repos.json")));
            app.manage(mq::MqManager::new());
            // 开发版（debug）和装好的正式版用不同的数据目录（标识符 com.qimen.app.dev，见 tauri.dev.conf.json）和备份文件夹，互不干扰
            let backup_name = if cfg!(debug_assertions) { "Qimen备份-dev" } else { "Qimen备份" };
            let backup_dir = paths.document_dir().map(|d| d.join(backup_name)).unwrap_or_else(|_| data_dir.join("..").join(backup_name));
            app.manage(autobackup::AutoBackup::new(data_dir.join("auto-backup.json"), data_dir.clone(), backup_dir));
            app.manage(deploy::DeployManager::new(builtin_packs, data_dir.join("packs")).with_history(data_dir.join("deploy-runs")));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            flash::flash_chips,
            flash::flash_flm_info,
            flash::flash_probes,
            flash::flash_mcu_connect,
            flash::flash_mcu_disconnect,
            flash::flash_firmware_info,
            flash::flash_mcu_run,
            flash::flash_cancel,
            flash::flash_serial_ports,
            flash::flash_esp_probe_file,
            flash::flash_esp_run,
            flash::flash_esp_combine,
            flash::flash_save_text,
            uartlog::uartlog_start,
            uartlog::uartlog_stop,
            uartlog::uartlog_status,
            uartlog::uartlog_snapshot,
            uartlog::uartlog_send,
            uartlog::uartlog_mark,
            uartlog::uartlog_new_file,
            stress::stress_load_start,
            stress::stress_load_stop,
            stress::stress_load_status,
            stress::stress_device_start,
            stress::stress_device_stop,
            stress::stress_device_status,
            stress::stress_device_publish,
            stress::stress_device_sensor,
            commands::list_tree,
            commands::create_group,
            commands::rename_group,
            commands::move_group,
            commands::delete_group,
            commands::create_connection,
            commands::update_connection,
            commands::move_connection,
            commands::delete_connection,
            commands::undo_delete_connection,
            commands::set_secret,
            conntest::connection_test,
            commands::snippet_list,
            commands::snippet_save,
            commands::snippet_delete,
            commands::app_paths,
            updater::app_version,
            mq::mq_connect,
            mq::mq_publish,
            mq::mq_subscribe,
            mq::mq_unsubscribe,
            mq::mq_disconnect,
            git::git_version,
            git::git_repos,
            git::git_repo_add,
            git::git_repo_update,
            git::git_repo_remove,
            git::git_scan,
            git::git_summaries,
            git::git_status,
            git::git_diff,
            git::git_stage,
            git::git_unstage,
            git::git_discard,
            git::git_make_patch,
            git::git_apply_patch,
            git::git_commit,
            git::git_last_message,
            git::git_log,
            git::git_show,
            git::git_commit_diff,
            git::git_branches,
            git::git_checkout,
            git::git_branch_create,
            git::git_branch_rename,
            git::git_branch_delete,
            git::git_merge,
            git::git_operation,
            git::git_tag_create,
            git::git_tag_delete,
            git::git_stashes,
            git::git_stash_save,
            git::git_stash_action,
            git::git_reset,
            git::git_revert,
            git::git_cherry_pick,
            git::git_remotes,
            git::git_remote_set,
            git::git_remote_remove,
            git::git_sync,
            git::git_clone,
            git::git_init,
            git::git_cancel,
            git::git_identity,
            git::git_identity_set,
            git::git_ignore_add,
            updater::update_check,
            updater::update_install,
            updater::app_restart,
            commands::import_scan,
            commands::import_apply,
            commands::backup_export,
            commands::backup_inspect,
            commands::backup_auto_status,
            commands::backup_auto_files,
            commands::backup_auto_save,
            commands::backup_auto_run,
            commands::backup_restore,
            ssh::manager::ssh_open,
            ssh::manager::ssh_write,
            ssh::manager::ssh_resize,
            ssh::manager::ssh_ack,
            ssh::manager::ssh_close,
            ssh::manager::ssh_answer,
            ssh::manager::ssh_detect_cwd,
            ssh::manager::ssh_monitor,
            ssh::manager::sftp_home,
            ssh::manager::sftp_list,
            ssh::manager::sftp_mkdir,
            ssh::manager::sftp_rename,
            ssh::manager::sftp_remove,
            ssh::manager::sftp_chmod,
            ssh::manager::sftp_transfer,
            ssh::manager::sftp_cancel,
            redis::redis_connect,
            redis::redis_close,
            redis::redis_select,
            redis::redis_dbsize,
            redis::redis_scan,
            redis::redis_key_info,
            redis::redis_key_value,
            redis::redis_key_create,
            redis::redis_keys_preview,
            redis::redis_keys_delete,
            redis::redis_key_delete,
            redis::redis_undo_delete,
            redis::redis_key_rename,
            redis::redis_key_expire,
            redis::redis_string_set,
            redis::redis_hash_set,
            redis::redis_hash_del,
            redis::redis_list_push,
            redis::redis_list_set,
            redis::redis_list_remove,
            redis::redis_set_add,
            redis::redis_set_remove,
            redis::redis_zset_add,
            redis::redis_zset_remove,
            redis::redis_exec,
            redis::redis_ping,
            redis::decode::redis_decode,
            redis::pubsub::redis_subscribe,
            redis::pubsub::redis_unsubscribe,
            redis::pubsub::redis_publish,
            redis::monitor::redis_info,
            redis::monitor::redis_keyspace,
            redis::monitor::redis_slowlog,
            redis::monitor::redis_slowlog_reset,
            db::db_connect,
            db::db_close,
            db::db_ping,
            db::db_session_state,
            db::db_schemas,
            db::db_tables,
            db::db_columns,
            db::db_indexes,
            db::db_ddl,
            db::db_query,
            db::db_table_rows,
            db::db_edit_info,
            db::db_edit_preview,
            db::db_edit_apply,
            db::db_design_preview,
            db::db_design_apply,
            db::db_create_table_preview,
            db::db_create_table_apply,
            db::db_export_table,
            db::db_export_rows,
            db::db_import_preview,
            db::db_import_csv,
            db::db_transfer_cancel,
            db::db_dump,
            db::db_run_sql_file,
            db::db_database_options,
            db::db_database_create_preview,
            db::db_database_create,
            db::db_database_drop_preview,
            db::db_database_drop,
            db::db_table_op_preview,
            db::db_table_op,
            db::db_cancel,
            db::db_history,
            db::db_history_clear,
            db::db_favorites,
            db::db_favorite_save,
            db::db_favorite_delete,
            deploy::deploy_packs,
            deploy::deploy_list,
            deploy::deploy_projects,
            deploy::deploy_project_create,
            deploy::deploy_project_rename,
            deploy::deploy_project_delete,
            deploy::deploy_project_move,
            deploy::deploy_project_move_to,
            deploy::deploy_move,
            deploy::deploy_save,
            deploy::deploy_delete,
            deploy::deploy_check,
            deploy::deploy_conflicts,
            deploy::deploy_secret_copy,
            deploy::deploy_run,
            deploy::deploy_cancel,
            deploy::deploy_param_options,
            deploy::deploy_node_network,
            deploy::deploy_runs,
            deploy::deploy_run_log,
        ])
        .run(tauri::generate_context!())
        .expect("Qimen 启动失败");
}

#[cfg(target_os = "macos")]
fn macos_menu(app: &tauri::AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{MenuBuilder, MenuItemBuilder, SubmenuBuilder};
    // 「设置…」放在应用菜单里：macOS 上找设置都先到这里来（原来只有窗口右下角的小齿轮）。⌘, 由菜单接管
    let settings = MenuItemBuilder::with_id("settings", "设置…").accelerator("Cmd+,").build(app)?;
    let menu_title = if cfg!(debug_assertions) { "Qimen 开发版" } else { "Qimen" };
    let app_menu = SubmenuBuilder::new(app, menu_title)
        .about(None)
        .separator()
        .item(&settings)
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .quit()
        .build()?;
    // 编辑菜单必须保留，否则 WebView 里 ⌘C / ⌘V 等不可用
    let edit = SubmenuBuilder::new(app, "编辑").undo().redo().separator().cut().copy().paste().select_all().build()?;
    let window = SubmenuBuilder::new(app, "窗口").minimize().maximize().separator().fullscreen().build()?;
    MenuBuilder::new(app).items(&[&app_menu, &edit, &window]).build()
}
