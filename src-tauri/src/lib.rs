mod commands;
mod compare;
mod db;
mod locations;
mod models;
mod scan;
mod sync;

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
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            let db = db::Db::open(&dir)?;
            app.manage(AppState {
                db,
                ops: Mutex::new(HashMap::new()),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_disks,
            commands::list_locations,
            commands::add_location,
            commands::update_location,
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
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
