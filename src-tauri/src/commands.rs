//! Tauri commands: the thin layer the React frontend calls.

use crate::models::*;
use crate::{compare, db, locations, scan, sync, AppState};
use anyhow::anyhow;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};

type CmdResult<T> = Result<T, String>;

fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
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

fn register_op(state: &AppState, key: &str) -> CmdResult<Arc<AtomicBool>> {
    let mut ops = state.ops.lock().map_err(err)?;
    if ops.contains_key(key) {
        return Err("This operation is already running".to_string());
    }
    let cancel = Arc::new(AtomicBool::new(false));
    ops.insert(key.to_string(), cancel.clone());
    Ok(cancel)
}

fn unregister_op(app: &AppHandle, key: &str) {
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(mut ops) = state.ops.lock() {
            ops.remove(key);
        }
    }
}

// ---------------------------------------------------------------- locations

#[tauri::command]
pub fn list_disks() -> Vec<DiskInfo> {
    locations::list_disks()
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

#[tauri::command]
pub fn add_location(
    state: State<AppState>,
    name: String,
    kind: String,
    root_path: String,
) -> CmdResult<Location> {
    let root_path = root_path.trim().to_string();
    let root = Path::new(&root_path);
    if !root.is_dir() {
        return Err(format!("Folder does not exist: {root_path}"));
    }
    let name = name.trim().to_string();
    if name.is_empty() {
        return Err("Give the location a name".to_string());
    }
    let conn = state.db.conn().map_err(err)?;
    if let Some(existing) = locations::read_marker(root) {
        if let Some(other) = db::get_location(&conn, &existing).map_err(err)? {
            return Err(format!(
                "This folder is already registered as '{}'",
                other.name
            ));
        }
    }
    let id = uuid::Uuid::new_v4().to_string();
    // A read-only device cannot take a marker; it is then tracked by path.
    let _ = locations::write_marker(root, &id, &name);
    let mut loc = Location {
        id,
        name,
        kind,
        root_path,
        created_at: db::now(),
        ..Default::default()
    };
    locations::resolve(&mut loc, &locations::list_disks());
    db::insert_location(&conn, &loc).map_err(err)?;
    Ok(loc)
}

#[tauri::command]
pub fn update_location(
    state: State<AppState>,
    id: String,
    name: String,
    kind: String,
) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    db::update_location(&conn, &id, name.trim(), &kind).map_err(err)
}

#[tauri::command]
pub fn remove_location(state: State<AppState>, id: String) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    if let Some(loc) = db::get_location(&conn, &id).map_err(err)? {
        let root = Path::new(&loc.root_path);
        if locations::read_marker(root).as_deref() == Some(id.as_str()) {
            let _ = std::fs::remove_file(root.join(locations::MARKER));
        }
    }
    db::delete_location(&conn, &id).map_err(err)
}

#[tauri::command]
pub fn start_scan(
    app: AppHandle,
    state: State<AppState>,
    location_id: String,
    deep: bool,
) -> CmdResult<String> {
    let conn = state.db.conn().map_err(err)?;
    let mut loc = db::get_location(&conn, &location_id)
        .map_err(err)?
        .ok_or_else(|| "Location not found".to_string())?;
    if locations::resolve(&mut loc, &locations::list_disks()) {
        db::update_location_meta(&conn, &loc).map_err(err)?;
    }
    if !loc.online {
        return Err(format!("'{}' is offline. Plug it in and try again.", loc.name));
    }
    let key = format!("scan:{location_id}");
    let cancel = register_op(&state, &key)?;
    let db = state.db.clone();
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        scan::scan_location(&db, &app2, &key2, &loc, deep, cancel);
        unregister_op(&app2, &key2);
    });
    Ok(key)
}

#[tauri::command]
pub fn cancel_op(state: State<AppState>, op_id: String) -> CmdResult<()> {
    let ops = state.ops.lock().map_err(err)?;
    if let Some(cancel) = ops.get(&op_id) {
        cancel.store(true, Ordering::Relaxed);
    }
    Ok(())
}

#[tauri::command]
pub fn active_ops(state: State<AppState>) -> CmdResult<Vec<String>> {
    let ops = state.ops.lock().map_err(err)?;
    Ok(ops.keys().cloned().collect())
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
        && job.source_subpath.trim().trim_matches(['/', '\\'])
            == job.dest_subpath.trim().trim_matches(['/', '\\'])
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
    let cancel = register_op(&state, &key)?;
    let run_id = match db::insert_run(&conn, &job.id, &db::now()) {
        Ok(id) => id,
        Err(e) => {
            unregister_op(&app, &key);
            return Err(err(e));
        }
    };
    let db = state.db.clone();
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        sync::run_job(&db, &app2, &job, &src, &dst, run_id, cancel);
        unregister_op(&app2, &key2);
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
pub fn list_duplicates(
    state: State<AppState>,
    scope: Option<String>,
    limit: Option<i64>,
) -> CmdResult<DupResult> {
    let conn = state.db.conn().map_err(err)?;
    db::duplicates(
        &conn,
        scope.as_deref().unwrap_or("within"),
        limit.unwrap_or(200).clamp(1, 2000),
    )
    .map_err(err)
}

#[tauri::command]
pub fn start_hash_candidates(app: AppHandle, state: State<AppState>) -> CmdResult<String> {
    let key = "hash-candidates".to_string();
    let cancel = register_op(&state, &key)?;
    let db = state.db.clone();
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        scan::hash_candidates(&db, &app2, &key2, cancel);
        unregister_op(&app2, &key2);
    });
    Ok(key)
}
