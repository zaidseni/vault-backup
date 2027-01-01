mod apply;
mod approvals;
mod board;
mod claude;
mod commands;
mod compare;
mod computer;
#[cfg(test)]
mod computer_tests;
#[cfg(test)]
mod dups_tests;
#[cfg(test)]
mod names_tests;
#[cfg(test)]
mod rv3_tests;
mod db;
mod drives;
mod eject;
mod engine;
mod files;
mod finish;
mod folders;
#[cfg(test)]
mod folders_tests;
#[cfg(test)]
mod review_tests;
#[cfg(test)]
mod speed_tests;
mod fresh;
mod gone;
mod health;
mod keep;
mod keep_on;
mod lanes;
mod layout;
mod library;
mod locations;
mod meter;
mod models;
mod names;
mod news;
#[cfg(test)]
mod offline_tests;
mod ops;
mod plan;
mod planned;
mod power;
mod ready;
mod reformat;
mod review;
mod scheduled;
mod roles;
mod routines;
mod rules;
mod scan;
mod schedule;
mod search;
mod stream;
mod suggest;
mod sync;
mod trash;
mod tidy;
mod tray;
mod triggers;
mod twins;
mod undo;
mod watch;
mod worker;

use std::collections::HashMap;
use std::sync::Mutex;
use tauri::Manager;

/// Shared application state: the catalog database and the cancellation
/// flags of every long-running operation (scans, hashing, backup runs).
/// "1.2 GB" style, for messages.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", UNITS[i]) }
}

pub struct AppState {
    pub db: db::Db,
    pub ops: Mutex<HashMap<String, ops::OpFlags>>,
    /// Conflict questions waiting for the window's answer, by question id.
    pub questions: Mutex<HashMap<String, (std::sync::mpsc::Sender<models::ConflictAnswer>, models::ConflictQuestion)>>,
    /// The last health reading per location, so SMART (read on demand, one
    /// administrator prompt each) is kept for the session.
    pub health: health::HealthCache,
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    worker::maybe_run_as_worker();
    claude::maybe_run_as_helper();
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            let db = db::Db::open(&dir)?;
            if let Ok(c) = db.conn() {
                reformat::know(&c);
            }
            claude::start(app.handle().clone(), db.clone());
            app.manage(AppState {
                db,
                ops: Mutex::new(HashMap::new()),
                questions: Mutex::new(HashMap::new()),
                health: Mutex::new(HashMap::new()),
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
            commands::reset_settings,
            commands::catalog_info,
            commands::maintain,
            commands::backup_catalog,
            commands::open_data_folder,
            commands::recommendation,
            commands::list_trash,
            commands::list_dir,
            commands::measure,
            commands::make_dir,
            commands::rename_path,
            commands::delete_to_trash,
            commands::file_checksum,
            commands::start_transfer,
            commands::plan_transfer,
            commands::reveal_path,
            commands::restore_trash,
            commands::purge_trash,
            commands::remove_location,
            commands::start_scan,
            commands::accept_gone,
            commands::list_suggestions,
            commands::suggested_files,
            commands::answer_suggestion,
            commands::claude_state,
            commands::computer_view,
            commands::computer_list,
            commands::computer_look,
            commands::computer_add_folder,
            commands::computer_remove_folder,
            commands::computer_let_claude,
            commands::computer_leave,
            commands::computer_usual_vault,
            commands::computer_back_up,
            commands::computer_free,
            commands::cancel_op,
            commands::pause_op,
            commands::op_states,
            commands::finish_state,
            commands::set_finish,
            commands::finish_now,
            commands::take_finish_report,
            commands::answer_conflict,
            commands::pending_questions,
            commands::retry_elevated,
            commands::drive_info,
            commands::drive_tool,
            commands::match_label,
            commands::list_reformats,
            commands::start_reformat,
            commands::resume_reformat,
            commands::drop_reformat,
            commands::active_ops,
            commands::list_jobs,
            commands::save_job,
            commands::delete_job,
            commands::start_job,
            commands::list_runs,
            commands::compare_job,
            commands::search_files,
            commands::library_folder,
            commands::library_search,
            commands::space_report,
            commands::dedup_pairs,
            commands::dedup_files,
            commands::dedup_erase,
            commands::version_pairs,
            commands::decide_versions,
            commands::keep_rule,
            commands::set_keep_rule,
            commands::dedup_keep,
            commands::dedup_clean,
            commands::dedup_both,
            commands::folder_tree,
            commands::folder_twice,
            commands::folder_news,
            commands::news_seen,
            commands::folder_back_up,
            commands::folder_follow,
            commands::folder_put_back,
            commands::board,
            commands::tidy_view,
            commands::tidy_files,
            commands::tidy_set,
            commands::tidy_answer,
            commands::accept_card,
            commands::folder_keep_here,
            commands::dedup_again,
            commands::left_folders,
            commands::leave_folder,
            commands::drive_rooms,
            commands::clear_void,
            commands::list_routines,
            commands::save_routine,
            commands::delete_routine,
            commands::set_routine_status,
            commands::reorder_routines,
            commands::preview_routine,
            commands::routine_templates,
            commands::routine_stats,
            commands::dismiss_suggestion,
            commands::run_routine,
            commands::device_report,
            commands::drive_history,
            commands::start_hash_candidates,
            commands::list_actions,
            commands::review_folders,
            commands::scheduled_view,
            commands::scheduled_cancel,
            commands::scheduled_undo,
            commands::scheduled_start,
            commands::keep_on,
            commands::reveal_in,
            commands::set_actions_status,
            commands::decide_all,
            commands::apply_actions,
            commands::rebuild_plan,
            commands::plan_summary,
            commands::prepare_disconnect,
            commands::end_blocker,
            commands::check_layout,
            commands::standard_folders,
            commands::reset_catalog,
            commands::catalog_health,
            commands::drive_health,
            commands::smart_history,
            commands::list_changes,
            commands::undo_change,
            commands::undo_session_plan,
            commands::undo_session,
            commands::changes_in_trash,
            commands::last_in_trash,
            commands::list_mismatches,
            commands::list_twins,
            commands::start_self_test,
            commands::readopt_location,
            commands::protection,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
