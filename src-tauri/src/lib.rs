mod apply;
mod commands;
mod compare;
mod db;
mod layout;
mod locations;
mod models;
mod ops;
mod plan;
mod roles;
mod scan;
mod schedule;
mod sync;
mod tray;
mod watch;

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tauri::Manager;

/// Shared application state: the catalog database and the cancellation
/// flags of every long-running operation (scans, hashing, backup runs).
pub struct AppState {
    pub db: db::Db,
    pub ops: Mutex<HashMap<String, Arc<AtomicBool>>>,
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            let db = db::Db::open(&dir)?;
            app.manage(AppState {
                db,
                ops: Mutex::new(HashMap::new()),
            });
            tray::setup(app.handle())?;
            watch::start(app.handle().clone());
            Ok(())
        })
        .on_window_event(tray::on_window_event)
        .invoke_handler(tauri::generate_handler![
            commands::list_disks,
            commands::list_locations,
            commands::add_location,
            commands::update_location,
            commands::role_history,
            commands::folder_vaults,
            commands::set_folder_vault,
            commands::list_sessions,
            commands::get_settings,
            commands::set_settings,
            commands::recommendation,
            commands::remove_location,
            commands::start_scan,
            commands::cancel_op,
            commands::active_ops,
            commands::list_jobs,
            commands::save_job,
            commands::delete_job,
            commands::start_job,
            commands::list_runs,
            commands::compare_job,
            commands::search_files,
            commands::list_duplicates,
            commands::start_hash_candidates,
            commands::list_actions,
            commands::set_actions_status,
            commands::decide_all,
            commands::apply_actions,
            commands::rebuild_plan,
            commands::plan_summary,
            commands::prepare_disconnect,
            commands::check_layout,
            commands::standard_folders,
            commands::reset_catalog,
            commands::catalog_health,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
