//! Tauri commands: the thin layer the React frontend calls.

use crate::models::*;
use crate::{compare, db, layout, locations, ops, AppState};
use crate::roles;
use crate::schedule;
use crate::trash;
use anyhow::anyhow;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use tauri::{AppHandle, State};

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

fn load_location(conn: &rusqlite::Connection, id: &str) -> CmdResult<Location> {
    let mut loc = db::get_location(conn, id)
        .map_err(err)?
        .ok_or_else(|| "Location not found".to_string())?;
    if locations::resolve(&mut loc, &locations::list_disks()) {
        db::update_location_meta(conn, &loc).map_err(err)?;
    }
    Ok(loc)
}

/// Load both ends of a job and make sure they are reachable right now.
fn resolve_pair(conn: &rusqlite::Connection, job: &Job) -> anyhow::Result<(Location, Location)> {
    let disks = locations::list_disks();
    let mut s = db::get_location(conn, &job.source_location_id)?
        .ok_or_else(|| anyhow!("The source location no longer exists"))?;
    let mut d = db::get_location(conn, &job.dest_location_id)?
        .ok_or_else(|| anyhow!("The destination location no longer exists"))?;
    if locations::resolve(&mut s, &disks) {
        db::update_location_meta(conn, &s)?;
    }
    if locations::resolve(&mut d, &disks) {
        db::update_location_meta(conn, &d)?;
    }
    if !s.online {
        anyhow::bail!("Source '{}' is offline. Plug it in and try again.", s.name);
    }
    if !d.online {
        anyhow::bail!("Destination '{}' is offline. Plug it in and try again.", d.name);
    }
    Ok((s, d))
}

// ---------------------------------------------------------------- locations

#[tauri::command]
pub fn list_disks() -> Vec<DiskInfo> {
    locations::list_disks()
}

#[tauri::command]
pub fn standard_folders() -> Vec<String> {
    layout::STANDARD_FOLDERS.iter().map(|s| s.to_string()).collect()
}

#[tauri::command]
pub fn list_locations(state: State<AppState>) -> CmdResult<Vec<Location>> {
    let conn = state.db.conn().map_err(err)?;
    let disks = locations::list_disks();
    let mut locs = db::list_locations(&conn).map_err(err)?;
    for loc in locs.iter_mut() {
        locations::resolve(loc, &disks);
        if loc.online {
            db::update_location_meta(&conn, loc).map_err(err)?;
        }
        let (count, bytes, last) = db::location_stats(&conn, &loc.id).map_err(err)?;
        loc.file_count = count;
        loc.byte_count = bytes;
        loc.last_scan = last;
    }
    Ok(locs)
}

/// Register a drive or folder. Vaults are used as chosen and get the
/// standard folders at their root; devices and synced folders are tracked
/// through a `to Backup` folder inside the chosen path, created on demand.
#[tauri::command]
pub fn add_location(
    app: AppHandle,
    state: State<AppState>,
    name: String,
    kind: String,
    root_path: String,
) -> CmdResult<Location> {
    let chosen = Path::new(root_path.trim());
    if !chosen.is_dir() {
        return Err(format!("Folder does not exist: {}", chosen.display()));
    }
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("Give the location a name".to_string());
    }
    let kind = roles::normalise(&kind).to_string();
    if !roles::is_valid(&kind) {
        return Err("Unknown location type".to_string());
    }
    let root = layout::location_root_for(&kind, chosen);
    std::fs::create_dir_all(&root).map_err(|e| format!("Cannot create {}: {e}", root.display()))?;
    let conn = state.db.conn().map_err(err)?;
    if let Some(existing) = locations::read_marker(&root) {
        if let Some(other) = db::get_location(&conn, &existing).map_err(err)? {
            return Err(format!("This folder is already registered as '{}'", other.name));
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    // A read-only device cannot take a marker; it is then tracked by path.
    let has_marker = locations::write_marker(&root, &id, &name, &kind).is_ok();
    let mut loc = Location {
        id,
        name,
        kind,
        root_path: root.to_string_lossy().to_string(),
        created_at: db::now(),
        has_marker,
        ..Default::default()
    };
    locations::resolve(&mut loc, &locations::list_disks());
    db::insert_location(&conn, &loc).map_err(err)?;
    drop(conn);
    // The watcher will notice the new location on its next pass and run the
    // layout check plus the automatic scan; rebuild the plan right away so
    // the UI counts are current.
    ops::rebuild_plan(&app);
    Ok(loc)
}

/// Rename a location and/or change its role. A role change may move the
/// folder, reset the records or retire a vault (see `roles::change_role`).
#[tauri::command]
pub fn update_location(app: AppHandle, state: State<AppState>, id: String, name: String, kind: String) -> CmdResult<Location> {
    let conn = state.db.conn().map_err(err)?;
    let mut loc = load_location(&conn, &id)?;
    let name = name.trim();
    if name.is_empty() {
        return Err("Give the location a name".to_string());
    }
    if name != loc.name {
        db::rename_location(&conn, &id, name).map_err(err)?;
        loc.name = name.to_string();
    }
    let kind = roles::normalise(&kind).to_string();
    let role_changed = kind != loc.kind;
    if role_changed {
        if ops::is_running(&app, &format!("scan:{id}")) || ops::is_running(&app, &format!("apply:{id}")) {
            return Err("Stop the running scan or apply first".to_string());
        }
        let changed = roles::change_role(&conn, &loc, &kind).map_err(err)?;
        if changed.records_reset {
            eprintln!("{}: role changed to {}, folder moved to {}, records reset", changed.location.name, kind, changed.location.root_path);
        }
        loc = changed.location;
    }
    drop(conn);
    if role_changed && loc.online {
        ops::on_attached(&app, &loc);
    } else if loc.online {
        locations::refresh_marker(Path::new(&loc.root_path), &loc);
    }
    ops::rebuild_plan(&app);
    Ok(loc)
}

#[tauri::command]
pub fn folder_vaults(state: State<AppState>) -> CmdResult<Vec<FolderVault>> {
    let conn = state.db.conn().map_err(err)?;
    let map = db::folder_vaults(&conn).map_err(err)?;
    Ok(layout::STANDARD_FOLDERS
        .iter()
        .map(|f| FolderVault { folder: f.to_string(), location_id: map.get(*f).cloned() })
        .collect())
}

/// Assign (or unassign with None) the vault a standard folder's files go to.
#[tauri::command]
pub fn set_folder_vault(app: AppHandle, state: State<AppState>, folder: String, location_id: Option<String>) -> CmdResult<()> {
    if !layout::is_standard(&folder) {
        return Err(format!("'{folder}' is not one of the standard folders"));
    }
    let conn = state.db.conn().map_err(err)?;
    if let Some(id) = &location_id {
        let loc = load_location(&conn, id)?;
        if loc.kind != roles::VAULT {
            return Err(format!("'{}' is not a vault", loc.name));
        }
    }
    let folder = layout::STANDARD_FOLDERS.iter().find(|f| f.eq_ignore_ascii_case(&folder)).copied().unwrap_or(&folder);
    db::set_folder_vault(&conn, folder, location_id.as_deref()).map_err(err)?;
    drop(conn);
    ops::rebuild_plan(&app);
    Ok(())
}

#[tauri::command]
pub fn list_sessions(state: State<AppState>, limit: Option<i64>) -> CmdResult<Vec<Session>> {
    let conn = state.db.conn().map_err(err)?;
    db::list_sessions(&conn, limit.unwrap_or(20)).map_err(err)
}

// ------------------------------------------------------------------ settings

#[tauri::command]
pub fn get_settings(state: State<AppState>) -> CmdResult<Settings> {
    let conn = state.db.conn().map_err(err)?;
    schedule::settings(&conn).map_err(err)
}

#[tauri::command]
pub fn set_settings(app: AppHandle, state: State<AppState>, settings: Settings) -> CmdResult<Settings> {
    let conn = state.db.conn().map_err(err)?;
    schedule::save_settings(&conn, &settings).map_err(err)?;
    crate::tray::sync_autostart(&app, settings.start_with_windows);
    schedule::settings(&conn).map_err(err)
}

/// The backup calendar and which drives should meet, from the waiting
/// changes.
#[tauri::command]
pub fn recommendation(state: State<AppState>) -> CmdResult<Recommendation> {
    let conn = state.db.conn().map_err(err)?;
    let disks = locations::list_disks();
    let mut locs = db::list_locations(&conn).map_err(err)?;
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    let settings = schedule::settings(&conn).map_err(err)?;
    schedule::recommendation(&conn, &locs, schedule::today(), &settings.recommend_weeks).map_err(err)
}

// --------------------------------------------------------------------- files

#[tauri::command]
pub fn list_dir(state: State<AppState>, path: String) -> CmdResult<DirListing> {
    let conn = state.db.conn().map_err(err)?;
    crate::files::list_dir(&conn, &path).map_err(err)
}

#[tauri::command]
pub fn make_dir(parent: String, name: String) -> CmdResult<String> {
    crate::files::make_dir(&parent, &name).map_err(err)
}

#[tauri::command]
pub fn rename_path(path: String, new_name: String) -> CmdResult<String> {
    crate::files::rename(&path, &new_name).map_err(err)
}

#[tauri::command]
pub fn delete_to_trash(paths: Vec<String>) -> CmdResult<TrashReport> {
    crate::files::delete_to_trash(&paths).map_err(err)
}

#[tauri::command]
pub fn file_checksum(path: String) -> CmdResult<String> {
    crate::files::checksum(&path).map_err(err)
}

/// Copy or move a selection into a folder, as a background operation.
#[tauri::command]
pub fn start_transfer(app: AppHandle, state: State<AppState>, sources: Vec<String>, dest_dir: String, is_move: bool, policy: Option<String>) -> CmdResult<String> {
    let policy = match policy {
        Some(p) => crate::engine::Policy::parse(&p),
        None => {
            let conn = state.db.conn().map_err(err)?;
            let s = schedule::settings(&conn).map_err(err)?;
            if s.default_conflict == "ask" { crate::engine::Policy::Ask } else { crate::engine::Policy::parse(&s.default_conflict) }
        }
    };
    crate::files::start_transfer(&app, crate::files::Transfer { sources, dest_dir, is_move, policy })
}

#[tauri::command]
pub fn reveal_path(app: AppHandle, path: String) -> CmdResult<()> {
    crate::files::reveal(&app, &path).map_err(err)
}

// --------------------------------------------------------------- administrator

/// Retry files Windows refused, as administrator (one prompt). The touched
/// locations are rescanned afterwards so the catalog follows.
#[tauri::command]
pub async fn retry_elevated(app: AppHandle, items: Vec<CopyItem>, is_move: bool, verify: bool, trash_root: String) -> CmdResult<crate::worker::WorkerResult> {
    let touched: Vec<String> = items.iter().map(|i| i.dst.clone()).collect();
    let job = crate::worker::WorkerJob::Copy { items, is_move, verify, trash_root };
    let r = tauri::async_runtime::spawn_blocking(move || crate::worker::run_elevated(&job)).await.map_err(err)?.map_err(err)?;
    if r.copied > 0 {
        crate::files::rescan_paths(&app, &touched);
    }
    Ok(r)
}

#[tauri::command]
pub fn drive_info(state: State<AppState>, drive: String) -> CmdResult<DriveToolsInfo> {
    let conn = state.db.conn().map_err(err)?;
    crate::drives::info(Some(&conn), &drive).map_err(err)
}

/// Run a drive tool as administrator after the guards; `typed` confirms a format.
#[tauri::command]
pub async fn drive_tool(state: State<'_, AppState>, op: crate::drives::DriveOp, typed: Option<String>) -> CmdResult<String> {
    let conn = state.db.conn().map_err(err)?;
    tauri::async_runtime::spawn_blocking(move || crate::drives::run_as_admin(&conn, op, typed.as_deref())).await.map_err(err)?.map_err(err)
}

// --------------------------------------------------------------------- trash

fn online_root(conn: &rusqlite::Connection, id: &str) -> CmdResult<(Location, std::path::PathBuf)> {
    let loc = load_location(conn, id)?;
    if !loc.online {
        return Err(format!("'{}' is not connected", loc.name));
    }
    let root = std::path::PathBuf::from(&loc.root_path);
    Ok((loc, root))
}

#[tauri::command]
pub fn list_trash(state: State<AppState>, location_id: String) -> CmdResult<Vec<TrashBatch>> {
    let conn = state.db.conn().map_err(err)?;
    let (_, root) = online_root(&conn, &location_id)?;
    trash::list(&root).map_err(err)
}

/// Put a trash batch back in place, then rescan the drive so the catalog
/// knows the files again.
#[tauri::command]
pub fn restore_trash(app: AppHandle, state: State<AppState>, location_id: String, base: String, stamp: String) -> CmdResult<TrashReport> {
    let conn = state.db.conn().map_err(err)?;
    let (loc, root) = online_root(&conn, &location_id)?;
    if ops::is_running(&app, &format!("apply:{}", loc.id)) {
        return Err("Wait for the running changes on this drive to finish first".to_string());
    }
    let report = trash::restore(&root, &base, &stamp).map_err(err)?;
    drop(conn);
    if report.restored > 0 {
        let _ = ops::start_scan(&app, loc, false);
    }
    Ok(report)
}

/// Delete one batch (or, with no stamp, every batch) for good.
#[tauri::command]
pub fn purge_trash(state: State<AppState>, location_id: String, base: Option<String>, stamp: Option<String>) -> CmdResult<TrashReport> {
    let conn = state.db.conn().map_err(err)?;
    let (_, root) = online_root(&conn, &location_id)?;
    trash::purge(&root, base.as_deref(), stamp.as_deref()).map_err(err)
}

#[tauri::command]
pub fn role_history(state: State<AppState>, location_id: String) -> CmdResult<Vec<RoleChange>> {
    let conn = state.db.conn().map_err(err)?;
    db::list_role_changes(&conn, &location_id).map_err(err)
}

#[tauri::command]
pub fn remove_location(app: AppHandle, state: State<AppState>, id: String) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    if let Some(loc) = db::get_location(&conn, &id).map_err(err)? {
        let root = Path::new(&loc.root_path);
        if locations::read_marker(root).as_deref() == Some(id.as_str()) {
            let _ = std::fs::remove_file(root.join(locations::MARKER));
        }
    }
    db::delete_location(&conn, &id).map_err(err)?;
    drop(conn);
    ops::rebuild_plan(&app);
    Ok(())
}

#[tauri::command]
pub fn check_layout(state: State<AppState>, location_id: String) -> CmdResult<LayoutReport> {
    let conn = state.db.conn().map_err(err)?;
    let loc = load_location(&conn, &location_id)?;
    if !loc.online {
        return Err(format!("'{}' is offline.", loc.name));
    }
    roles::layout_for(&loc.kind, Path::new(&loc.root_path)).map_err(err)
}

#[tauri::command]
pub fn start_scan(app: AppHandle, state: State<AppState>, location_id: String, deep: bool) -> CmdResult<String> {
    let conn = state.db.conn().map_err(err)?;
    let loc = load_location(&conn, &location_id)?;
    drop(conn);
    ops::start_scan(&app, loc, deep)
}

#[tauri::command]
pub fn prepare_disconnect(app: AppHandle, state: State<AppState>, location_id: String) -> CmdResult<String> {
    let conn = state.db.conn().map_err(err)?;
    let loc = load_location(&conn, &location_id)?;
    drop(conn);
    ops::start_disconnect(&app, loc)
}

#[tauri::command]
pub fn cancel_op(app: AppHandle, op_id: String) -> CmdResult<()> {
    ops::cancel(&app, &op_id);
    Ok(())
}

#[tauri::command]
pub fn active_ops(app: AppHandle) -> CmdResult<Vec<String>> {
    Ok(ops::active(&app))
}

#[tauri::command]
pub fn op_states(app: AppHandle) -> CmdResult<Vec<OpState>> {
    Ok(ops::states(&app))
}

#[tauri::command]
pub fn pause_op(app: AppHandle, op_id: String, paused: bool) -> CmdResult<()> {
    ops::set_paused(&app, &op_id, paused);
    Ok(())
}

/// The window's answer to a "file already exists" question.
#[tauri::command]
pub fn answer_conflict(state: State<AppState>, id: String, answer: ConflictAnswer) -> CmdResult<()> {
    let qs = state.questions.lock().map_err(err)?;
    match qs.get(&id) {
        Some(tx) => tx.send(answer).map_err(|_| "the operation is no longer waiting".to_string()),
        None => Err("this question was already answered".to_string()),
    }
}

/// Move a damaged catalog aside and start over. Refused while an operation
/// is writing to it.
#[tauri::command]
pub fn reset_catalog(app: AppHandle, state: State<AppState>) -> CmdResult<String> {
    if !ops::active(&app).is_empty() {
        return Err("Wait for the running operations to finish (or stop them) first".to_string());
    }
    let stamp = state.db.quarantine().map_err(err)?;
    drop(state);
    ops::rebuild_plan(&app);
    Ok(stamp)
}

#[tauri::command]
pub fn catalog_health(state: State<AppState>) -> CmdResult<String> {
    state.db.health().map(|_| "ok".to_string()).map_err(|h| match h {
        db::Health::Corrupt(d) => format!("damaged: {d}"),
        db::Health::Unavailable(d) => format!("could not be checked: {d}"),
    })
}

// --------------------------------------------------------------------- plan

#[tauri::command]
pub fn list_actions(
    state: State<AppState>,
    status: Option<String>,
    location_id: Option<String>,
    limit: Option<i64>,
) -> CmdResult<Vec<Action>> {
    let conn = state.db.conn().map_err(err)?;
    db::list_actions(
        &conn,
        status.as_deref().filter(|s| !s.is_empty()),
        location_id.as_deref().filter(|s| !s.is_empty()),
        limit.unwrap_or(2000).clamp(1, 20_000),
    )
    .map_err(err)
}

#[tauri::command]
pub fn set_actions_status(app: AppHandle, state: State<AppState>, ids: Vec<i64>, status: String) -> CmdResult<usize> {
    if !matches!(status.as_str(), "pending" | "approved" | "rejected") {
        return Err("Status must be pending, approved or rejected".to_string());
    }
    let conn = state.db.conn().map_err(err)?;
    let n = db::set_actions_status(&conn, &ids, &status).map_err(err)?;
    drop(conn);
    if let Some(summary) = ops::current_plan(&app) {
        use tauri::Emitter;
        let _ = app.emit("plan-updated", &summary);
    }
    Ok(n)
}

/// Approve or reject every pending change of one vault in one go.
#[tauri::command]
pub fn decide_all(app: AppHandle, state: State<AppState>, location_id: String, status: String) -> CmdResult<usize> {
    if !matches!(status.as_str(), "approved" | "rejected") {
        return Err("Status must be approved or rejected".to_string());
    }
    let conn = state.db.conn().map_err(err)?;
    let n = db::set_actions_status_for_vault(&conn, &location_id, "pending", &status).map_err(err)?;
    drop(conn);
    if let Some(summary) = ops::current_plan(&app) {
        use tauri::Emitter;
        let _ = app.emit("plan-updated", &summary);
    }
    Ok(n)
}

#[tauri::command]
pub fn apply_actions(app: AppHandle, state: State<AppState>, location_id: String) -> CmdResult<String> {
    let conn = state.db.conn().map_err(err)?;
    let loc = load_location(&conn, &location_id)?;
    drop(conn);
    ops::start_apply(&app, loc)
}

#[tauri::command]
pub async fn rebuild_plan(app: AppHandle) -> CmdResult<PlanSummary> {
    tauri::async_runtime::spawn_blocking(move || ops::rebuild_plan(&app))
        .await
        .map_err(err)?
        .ok_or_else(|| "Could not rebuild the plan".to_string())
}

#[tauri::command]
pub fn plan_summary(app: AppHandle) -> CmdResult<PlanSummary> {
    ops::current_plan(&app).ok_or_else(|| "Could not read the plan".to_string())
}

// --------------------------------------------------------------------- jobs

#[tauri::command]
pub fn list_jobs(state: State<AppState>) -> CmdResult<Vec<Job>> {
    let conn = state.db.conn().map_err(err)?;
    db::list_jobs(&conn).map_err(err)
}

#[tauri::command]
pub fn save_job(state: State<AppState>, job: JobInput) -> CmdResult<Job> {
    if job.name.trim().is_empty() {
        return Err("Give the job a name".to_string());
    }
    if job.source_location_id == job.dest_location_id
        && job.source_subpath.trim().trim_matches(['/', '\\']) == job.dest_subpath.trim().trim_matches(['/', '\\'])
    {
        return Err("Source and destination are the same folder".to_string());
    }
    if job.mode != "mirror" && job.mode != "add" {
        return Err("Mode must be 'mirror' or 'add'".to_string());
    }
    let conn = state.db.conn().map_err(err)?;
    db::save_job(&conn, &job).map_err(err)
}

#[tauri::command]
pub fn delete_job(state: State<AppState>, id: String) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    db::delete_job(&conn, &id).map_err(err)
}

#[tauri::command]
pub fn start_job(app: AppHandle, state: State<AppState>, job_id: String) -> CmdResult<StartedRun> {
    let conn = state.db.conn().map_err(err)?;
    let job = db::get_job(&conn, &job_id)
        .map_err(err)?
        .ok_or_else(|| "Job not found".to_string())?;
    let (src, dst) = resolve_pair(&conn, &job).map_err(err)?;
    let key = format!("job:{}", job.id);
    let flags = ops::register(&app, &key)?;
    let run_id = match db::insert_run(&conn, &job.id, &db::now()) {
        Ok(id) => id,
        Err(e) => {
            ops::unregister(&app, &key);
            return Err(err(e));
        }
    };
    let mut opts = schedule::settings(&conn).map(|s| schedule::engine_options(&s)).unwrap_or_default();
    opts.verify = job.verify;
    drop(conn);
    let db = state.db.clone();
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        crate::sync::run_job(&db, &app2, &job, &src, &dst, run_id, flags.cancel, flags.pause, &opts);
        ops::unregister(&app2, &key2);
        ops::rebuild_plan(&app2);
    });
    Ok(StartedRun { run_id, op_id: key })
}

#[tauri::command]
pub fn list_runs(state: State<AppState>, job_id: String, limit: Option<i64>) -> CmdResult<Vec<Run>> {
    let conn = state.db.conn().map_err(err)?;
    db::list_runs(&conn, &job_id, limit.unwrap_or(20)).map_err(err)
}

#[tauri::command]
pub async fn compare_job(state: State<'_, AppState>, job_id: String) -> CmdResult<CompareResult> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || -> anyhow::Result<CompareResult> {
        let conn = db.conn()?;
        let job = db::get_job(&conn, &job_id)?.ok_or_else(|| anyhow!("Job not found"))?;
        let (src, dst) = resolve_pair(&conn, &job)?;
        compare::compare(&job, &src, &dst, &AtomicBool::new(false))
    })
    .await
    .map_err(err)?
    .map_err(err)
}

// ------------------------------------------------------------------ catalog

#[tauri::command]
pub fn search_files(
    state: State<AppState>,
    query: String,
    location_id: Option<String>,
    limit: Option<i64>,
) -> CmdResult<Vec<FileEntry>> {
    let conn = state.db.conn().map_err(err)?;
    db::search_files(
        &conn,
        &query,
        location_id.as_deref().filter(|s| !s.is_empty()),
        limit.unwrap_or(500).clamp(1, 5000),
    )
    .map_err(err)
}

#[tauri::command]
pub fn list_duplicates(state: State<AppState>, scope: Option<String>, limit: Option<i64>) -> CmdResult<DupResult> {
    let conn = state.db.conn().map_err(err)?;
    db::duplicates(&conn, scope.as_deref().unwrap_or("within"), limit.unwrap_or(200).clamp(1, 2000)).map_err(err)
}

#[tauri::command]
pub fn start_hash_candidates(app: AppHandle) -> CmdResult<String> {
    ops::start_hash_candidates(&app)
}
