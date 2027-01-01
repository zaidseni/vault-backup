//! Tauri commands: the thin layer the React frontend calls.

use crate::models::*;
use crate::{compare, db, layout, locations, ops, AppState};
use crate::roles;
use crate::schedule;
use crate::trash;
use anyhow::anyhow;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use tauri::{AppHandle, Manager, State};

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

// Every command runs away from the window's own thread, which a plain
// `#[tauri::command]` on a plain `fn` does not: there, one slow drive or a
// busy catalog freezes the whole window. `window_never_waits` holds this.

#[tauri::command(async)]
pub fn list_disks() -> Vec<DiskInfo> {
    locations::list_disks()
}

#[tauri::command(async)]
pub fn standard_folders() -> Vec<String> {
    layout::STANDARD_FOLDERS.iter().map(|s| s.to_string()).collect()
}

#[tauri::command]
pub async fn list_locations(state: State<'_, AppState>) -> CmdResult<Vec<Location>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<Vec<Location>> {
        let conn = db.conn().map_err(err)?;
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
            loc.twins = db::count_twins(&conn, &loc.id).map_err(err)?;
            loc.gone = crate::gone::kept(&conn, &loc.id).map_err(err)?;
        }
        Ok(locs)
    })
    .await
    .map_err(err)?
}

/// Register a drive or folder. Vaults are used as chosen and get the
/// standard folders at their root; devices and synced folders are tracked
/// through a `to Backup` folder inside the chosen path, created on demand.
#[tauri::command]
pub async fn add_location(app: AppHandle, state: State<'_, AppState>, name: String, kind: String, root_path: String) -> CmdResult<Location> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || add_location_inner(&app, &db, name, kind, root_path)).await.map_err(err)?
}

fn add_location_inner(app: &AppHandle, db: &db::Db, name: String, kind: String, root_path: String) -> CmdResult<Location> {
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
    let conn = db.conn().map_err(err)?;
    if let Some(existing) = locations::read_marker(&root) {
        if let Some(other) = db::get_location(&conn, &existing).map_err(err)? {
            return Err(format!("This folder is already registered as '{}'", other.name));
        }
    }
    if kind == "vault" {
        let mut locs = db::list_locations(&conn).map_err(err)?;
        let disks = locations::list_disks();
        for l in locs.iter_mut() {
            locations::resolve(l, &disks);
        }
        if let Some(other) = locations::overlapping(&root, locs.iter()) {
            return Err(format!("This folder and the vault '{}' share the same files; a vault cannot be inside another", other.name));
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
    ops::rebuild_plan(app);
    Ok(loc)
}

/// Rename a location and/or change its role. A role change may move the
/// folder, reset the records or retire a vault (see `roles::change_role`).
#[tauri::command(async)]
pub fn update_location(app: AppHandle, state: State<AppState>, id: String, name: String, kind: String) -> CmdResult<Location> {
    let conn = state.db.conn().map_err(err)?;
    let mut loc = load_location(&conn, &id)?;
    if loc.kind == roles::COMPUTER {
        return Err("The folders of this computer are managed on their own page.".to_string());
    }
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
        no_format(&conn, &id)?;
        let changed = roles::change_role(&conn, &loc, &kind).map_err(err)?;
        if changed.records_reset {
            eprintln!("{}: role changed to {}, folder moved to {}, records reset", changed.location.name, kind, changed.location.root_path);
        }
        loc = changed.location;
    }
    drop(conn);
    if role_changed && loc.online {
        ops::on_attached(&app, &loc, None);
    } else if loc.online {
        locations::refresh_marker(Path::new(&loc.root_path), &loc);
    }
    ops::rebuild_plan(&app);
    Ok(loc)
}

#[tauri::command(async)]
pub fn folder_vaults(state: State<AppState>) -> CmdResult<Vec<FolderVault>> {
    let conn = state.db.conn().map_err(err)?;
    let map = db::folder_vaults(&conn).map_err(err)?;
    Ok(layout::STANDARD_FOLDERS
        .iter()
        .map(|f| FolderVault { folder: f.to_string(), location_id: map.get(*f).cloned() })
        .collect())
}

/// Assign (or unassign with None) the vault a standard folder's files go to.
#[tauri::command(async)]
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

#[tauri::command(async)]
pub fn list_sessions(state: State<AppState>, limit: Option<i64>) -> CmdResult<Vec<Session>> {
    let conn = state.db.conn().map_err(err)?;
    db::list_sessions(&conn, limit.unwrap_or(20)).map_err(err)
}

// ------------------------------------------------------------------ settings

#[tauri::command(async)]
pub fn get_settings(state: State<AppState>) -> CmdResult<Settings> {
    let conn = state.db.conn().map_err(err)?;
    schedule::settings(&conn).map_err(err)
}

#[tauri::command(async)]
pub fn set_settings(app: AppHandle, state: State<AppState>, settings: Settings) -> CmdResult<Settings> {
    let conn = state.db.conn().map_err(err)?;
    schedule::save_settings(&conn, &settings).map_err(err)?;
    crate::tray::sync_autostart(&app, settings.start_with_windows);
    crate::claude::sync(settings.claude);
    // Apply the keep-awake choice to whatever is running right now.
    let running = state.ops.lock().map(|o| !o.is_empty()).unwrap_or(false);
    crate::power::sync(&app, running);
    schedule::settings(&conn).map_err(err)
}

/// The backup calendar and which drives should meet, from the waiting
/// changes.
#[tauri::command(async)]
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

#[tauri::command(async)]
pub fn list_dir(state: State<AppState>, path: String) -> CmdResult<DirListing> {
    let conn = state.db.conn().map_err(err)?;
    crate::files::list_dir(&conn, &path).map_err(err)
}

/// How many files a selection holds, and how much.
#[tauri::command(async)]
pub fn measure(state: State<AppState>, paths: Vec<String>) -> CmdResult<Measure> {
    let conn = state.db.conn().map_err(err)?;
    crate::files::measure(&conn, &paths).map_err(err)
}

#[tauri::command(async)]
pub fn make_dir(parent: String, name: String) -> CmdResult<String> {
    crate::files::make_dir(&parent, &name).map_err(err)
}

#[tauri::command(async)]
pub fn rename_path(app: AppHandle, state: State<AppState>, path: String, new_name: String) -> CmdResult<String> {
    ops::may_change(&app, Path::new(path.trim()))?;
    let to = crate::files::rename(&path, &new_name).map_err(err)?;
    // The next scan would find out as well, but not always which file it was.
    if let Err(e) = state.db.conn().and_then(|mut c| crate::names::on_disk(&mut c, &[(Path::new(path.trim()), Path::new(&to))])) {
        eprintln!("{to}: the new name is not on record yet: {e}");
    }
    Ok(to)
}

/// To the trash of the registered location that holds the file (shown on
/// Drives), else of its drive.
#[tauri::command]
pub async fn delete_to_trash(app: AppHandle, state: State<'_, AppState>, paths: Vec<String>) -> CmdResult<TrashReport> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        for p in &paths {
            ops::may_change(&app, Path::new(p.trim()))?;
        }
        let roots = db.conn().map(|c| crate::files::registered_roots(&c)).unwrap_or_default();
        crate::files::delete_to_trash(&paths, &roots).map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub async fn file_checksum(path: String) -> CmdResult<String> {
    tauri::async_runtime::spawn_blocking(move || crate::files::checksum(&path).map_err(err)).await.map_err(err)?
}

/// Copy or move a selection into a folder, as a background operation.
#[tauri::command(async)]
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

/// Plan a copy or move for when the drives are here.
#[tauri::command]
pub async fn plan_transfer(app: AppHandle, state: State<'_, AppState>, sources: Vec<String>, dest_dir: String, is_move: bool) -> CmdResult<PlannedReport> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        let r = crate::planned::plan(&conn, &locs, &sources, &dest_dir, is_move).map_err(err)?;
        ops::rebuild_plan(&app);
        Ok(r)
    })
    .await
    .map_err(err)?
}

#[tauri::command(async)]
pub fn reveal_path(app: AppHandle, path: String) -> CmdResult<()> {
    crate::files::reveal(&app, &path).map_err(err)
}

/// Show a file or folder of a registered drive in Explorer; one that is not
/// there yet opens the nearest folder that is.
#[tauri::command(async)]
pub fn reveal_in(app: AppHandle, state: State<AppState>, location_id: String, rel: String) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    let loc = load_location(&conn, &location_id)?;
    drop(conn);
    let path = crate::files::nearest(std::path::Path::new(&loc.root_path), &rel).ok_or_else(|| format!("{} is not connected", loc.name))?;
    crate::files::reveal(&app, &path.to_string_lossy()).map_err(err)
}

// --------------------------------------------------------------- administrator

/// Retry files Windows refused, as administrator (one prompt). The touched
/// locations are rescanned afterwards so the catalog follows.
#[tauri::command]
pub async fn retry_elevated(app: AppHandle, items: Vec<CopyItem>, is_move: bool, verify: bool, trash_root: String) -> CmdResult<crate::worker::WorkerResult> {
    let _busy = crate::finish::Busy::hold();
    crate::finish::worked();
    let touched: Vec<String> = items.iter().map(|i| i.dst.clone()).collect();
    for i in &items {
        ops::may_change(&app, Path::new(&i.dst))?;
        if is_move {
            ops::may_change(&app, Path::new(&i.src))?;
        }
    }
    let job = crate::worker::WorkerJob::Copy { items, is_move, verify, trash_root };
    let r = tauri::async_runtime::spawn_blocking(move || crate::worker::run_elevated(&job)).await.map_err(err)?.map_err(err)?;
    if r.copied > 0 {
        crate::files::rescan_paths(&app, &touched);
    }
    Ok(r)
}

fn drive_busy(app: &AppHandle, letter: &str) -> Option<String> {
    ops::drive_in_use(app, letter).then(|| "A scan, copy or backup is using this drive right now: wait for it to finish, or stop it from Activity".to_string())
}

#[tauri::command(async)]
pub fn drive_info(app: AppHandle, state: State<AppState>, drive: String) -> CmdResult<DriveToolsInfo> {
    let conn = state.db.conn().map_err(err)?;
    let mut info = crate::drives::info(Some(&conn), &drive).map_err(err)?;
    if let Some(b) = drive_busy(&app, &info.letter) {
        info.blockers.push(b);
    }
    Ok(info)
}

/// Run a drive tool as administrator after the guards; `typed` confirms a format.
#[tauri::command]
pub async fn drive_tool(app: AppHandle, state: State<'_, AppState>, op: crate::drives::DriveOp, typed: Option<String>) -> CmdResult<String> {
    let _busy = crate::finish::Busy::hold();
    if let Some(b) = drive_busy(&app, op.letter()) {
        return Err(b);
    }
    let conn = state.db.conn().map_err(err)?;
    tauri::async_runtime::spawn_blocking(move || crate::drives::run_as_admin(&conn, op, typed.as_deref())).await.map_err(err)?.map_err(err)
}

/// Give the drive in Windows the name it has here. May ask for an
/// administrator.
#[tauri::command]
pub async fn match_label(app: AppHandle, state: State<'_, AppState>, location_id: String) -> CmdResult<String> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let (loc, root) = online_root(&conn, &location_id)?;
        ops::may_change(&app, &root)?;
        let base = roles::base_of(&loc);
        if crate::files::drive_root(&base) != base {
            return Err(format!("{} is a folder, not a whole drive", loc.name));
        }
        crate::drives::match_label(&conn, &base.to_string_lossy(), &loc.name).map_err(err)
    })
    .await
    .map_err(err)?
}

// ------------------------------------------- formatting a registered drive

fn no_format(conn: &rusqlite::Connection, id: &str) -> CmdResult<()> {
    match crate::reformat::tied(conn, id).map_err(err)? {
        Some(j) => Err(format!("Finish the format of {} first", j.name)),
        None => Ok(()),
    }
}

/// Formats that are not over.
#[tauri::command(async)]
pub fn list_reformats(state: State<AppState>) -> CmdResult<Vec<Reformat>> {
    let conn = state.db.conn().map_err(err)?;
    crate::reformat::open_jobs(&conn).map_err(err)
}

/// Bring the files to safety. The drive is formatted by a later
/// `resume_reformat` with its typed name.
#[tauri::command]
pub async fn start_reformat(app: AppHandle, state: State<'_, AppState>, ask: ReformatAsk) -> CmdResult<String> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        let mut j = crate::reformat::new_job(&conn, &locs, &ask).map_err(err)?;
        crate::reformat::save(&conn, &mut j).map_err(err)?;
        crate::reformat::start(&app, &j.id, crate::reformat::Go::On(None))
    })
    .await
    .map_err(err)?
}

/// Go on where it stands. `typed`: the drive's name, for the format itself.
#[tauri::command]
pub async fn resume_reformat(app: AppHandle, state: State<'_, AppState>, id: String, holder_id: Option<String>, typed: Option<String>) -> CmdResult<String> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let mut j = crate::reformat::get(&conn, &id).map_err(err)?.ok_or("This format is over")?;
        if let Some(h) = holder_id {
            if j.holder_id.is_some() || !matches!(j.state.as_str(), "saving" | "short") {
                return Err("The files have their drive already".to_string());
            }
            let locs = resolved_locations(&conn).map_err(err)?;
            let loc = locs.iter().find(|l| l.id == j.location_id).ok_or("This drive is not registered")?;
            crate::reformat::fit_holder(&conn, &locs, loc, &h).map_err(err)?;
            j.holder_id = Some(h);
            crate::reformat::save(&conn, &mut j).map_err(err)?;
        }
        crate::reformat::start(&app, &id, crate::reformat::Go::On(typed))
    })
    .await
    .map_err(err)?
}

/// Call it off: before the format the copies go to the trash, after it they
/// stay as a folder on the drive they are on.
#[tauri::command(async)]
pub fn drop_reformat(app: AppHandle, id: String, leave: bool) -> CmdResult<String> {
    crate::reformat::start(&app, &id, crate::reformat::Go::Off(leave))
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
pub async fn list_trash(state: State<'_, AppState>, location_id: String) -> CmdResult<Vec<TrashBatch>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let (loc, _) = online_root(&conn, &location_id)?;
        trash::of(&loc).map_err(err)
    })
    .await
    .map_err(err)?
}

/// Put a trash batch back in place, then rescan the drive so the catalog
/// knows the files again.
#[tauri::command]
pub async fn restore_trash(app: AppHandle, state: State<'_, AppState>, location_id: String, base: String, stamp: String) -> CmdResult<TrashReport> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let (loc, root) = online_root(&conn, &location_id)?;
        ops::may_change(&app, &root.join(locations::TRASH_DIR))?;
        if ops::is_running(&app, &format!("apply:{}", loc.id)) {
            return Err("Wait for the running changes on this drive to finish first".to_string());
        }
        let report = trash::restore(&root, &base, &stamp).map_err(err)?;
        drop(conn);
        if report.restored > 0 {
            let _ = ops::start_scan(&app, loc, false);
        }
        Ok(report)
    })
    .await
    .map_err(err)?
}

/// Delete one batch (or, with no stamp, every batch) for good.
#[tauri::command]
pub async fn purge_trash(app: AppHandle, state: State<'_, AppState>, location_id: String, base: Option<String>, stamp: Option<String>) -> CmdResult<TrashReport> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let (loc, root) = online_root(&conn, &location_id)?;
        ops::may_change(&app, &root.join(locations::TRASH_DIR))?;
        trash::purge_of(&loc, base.as_deref(), stamp.as_deref()).map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command(async)]
pub fn role_history(state: State<AppState>, location_id: String) -> CmdResult<Vec<RoleChange>> {
    let conn = state.db.conn().map_err(err)?;
    db::list_role_changes(&conn, &location_id).map_err(err)
}

#[tauri::command]
pub async fn remove_location(app: AppHandle, state: State<'_, AppState>, id: String) -> CmdResult<()> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        no_format(&conn, &id)?;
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
    })
    .await
    .map_err(err)?
}

#[tauri::command(async)]
pub fn check_layout(app: AppHandle, state: State<AppState>, location_id: String) -> CmdResult<LayoutReport> {
    let conn = state.db.conn().map_err(err)?;
    let loc = load_location(&conn, &location_id)?;
    if !loc.online {
        return Err(format!("'{}' is offline.", loc.name));
    }
    ops::may_change(&app, &Path::new(&loc.root_path).join(locations::MARKER))?;
    let r = ops::lay_out(&app, &loc).map_err(err)?;
    if ops::sorting_unlisted(&conn, &loc, &r.moved) {
        drop(conn);
        // Already being scanned: that scan sorts and lists it too.
        if let Err(e) = ops::start_scan(&app, loc, false) {
            eprintln!("no scan after sorting: {e}");
        }
    }
    Ok(r)
}

#[tauri::command(async)]
pub fn start_scan(app: AppHandle, state: State<AppState>, location_id: String, deep: bool, verify: Option<bool>) -> CmdResult<String> {
    let conn = state.db.conn().map_err(err)?;
    let loc = load_location(&conn, &location_id)?;
    drop(conn);
    let mode = crate::scan::ScanMode::for_kind(&loc.kind, deep, verify.unwrap_or(false));
    ops::start_scan_mode(&app, loc, mode)
}

/// `stamp`: the missing files the owner was shown and calls their own doing.
#[tauri::command(async)]
pub fn accept_gone(app: AppHandle, state: State<AppState>, location_id: String, stamp: String) -> CmdResult<String> {
    let conn = state.db.conn().map_err(err)?;
    no_format(&conn, &location_id)?;
    let loc = load_location(&conn, &location_id)?;
    drop(conn);
    ops::start_scan_agreed(&app, loc, stamp)
}

#[tauri::command(async)]
pub fn prepare_disconnect(app: AppHandle, state: State<AppState>, location_id: String, refresh: bool, writing: String) -> CmdResult<DisconnectStart> {
    let conn = state.db.conn().map_err(err)?;
    let loc = load_location(&conn, &location_id)?;
    drop(conn);
    ops::start_disconnect(&app, loc, refresh, &writing)
}

/// End a program that blocks an eject; only one the app just named.
#[tauri::command(async)]
pub fn end_blocker(pid: u32) -> CmdResult<String> {
    crate::eject::end_program(pid).map_err(err)
}

#[tauri::command(async)]
pub fn cancel_op(app: AppHandle, op_id: String) -> CmdResult<()> {
    ops::cancel(&app, &op_id);
    crate::finish::stopped(&app);
    Ok(())
}

/// What the computer does when everything is done.
#[tauri::command(async)]
pub fn finish_state(app: AppHandle) -> CmdResult<FinishState> {
    Ok(crate::finish::state(&app))
}

/// `action`: "sleep", "hibernate", "shutdown", or "none" to stay on.
#[tauri::command(async)]
pub fn set_finish(app: AppHandle, action: String, force: bool) -> CmdResult<FinishState> {
    let act = match action.as_str() {
        "none" => None,
        a => Some(crate::finish::Act::parse(a).ok_or_else(|| format!("Unknown action: {a}"))?),
    };
    crate::finish::choose(&app, act, force).map_err(err)
}

/// Do not wait for the rest of the countdown.
#[tauri::command(async)]
pub fn finish_now() -> CmdResult<()> {
    crate::finish::now();
    Ok(())
}

#[tauri::command(async)]
pub fn take_finish_report(state: State<AppState>) -> CmdResult<Option<FinishReport>> {
    let conn = state.db.conn().map_err(err)?;
    crate::finish::take_report(&conn).map_err(err)
}

#[tauri::command(async)]
pub fn active_ops(app: AppHandle) -> CmdResult<Vec<String>> {
    Ok(ops::active(&app))
}

#[tauri::command(async)]
pub fn op_states(app: AppHandle) -> CmdResult<Vec<OpState>> {
    Ok(ops::states(&app))
}

#[tauri::command(async)]
pub fn pause_op(app: AppHandle, op_id: String, paused: bool) -> CmdResult<()> {
    ops::set_paused(&app, &op_id, paused);
    Ok(())
}

/// The window's answer to a "file already exists" question.
#[tauri::command(async)]
pub fn answer_conflict(state: State<AppState>, id: String, answer: ConflictAnswer) -> CmdResult<()> {
    let qs = state.questions.lock().map_err(err)?;
    match qs.get(&id) {
        Some((tx, _)) => tx.send(answer).map_err(|_| "the operation is no longer waiting".to_string()),
        None => Err("this question was already answered".to_string()),
    }
}

/// Questions still waiting for an answer, for a window that was not
/// listening when they were asked (opened from the tray, reloaded).
#[tauri::command(async)]
pub fn pending_questions(state: State<AppState>) -> CmdResult<Vec<ConflictQuestion>> {
    let qs = state.questions.lock().map_err(err)?;
    Ok(qs.values().map(|(_, q)| q.clone()).collect())
}

/// Move a damaged catalog aside and start over. Refused while an operation
/// is writing to it.
#[tauri::command(async)]
pub fn reset_catalog(app: AppHandle, state: State<AppState>) -> CmdResult<String> {
    if !ops::active(&app).is_empty() {
        return Err("Wait for the running operations to finish (or stop them) first".to_string());
    }
    // The list of what waits where is in it.
    if let Some(j) = state.db.conn().and_then(|c| crate::reformat::open_jobs(&c)).unwrap_or_default().first() {
        return Err(format!("Finish the format of {} first", j.name));
    }
    let stamp = state.db.quarantine().map_err(err)?;
    crate::claude::sync(false); // the settings are in it too
    drop(state);
    ops::rebuild_plan(&app);
    Ok(stamp)
}

#[tauri::command]
pub async fn catalog_health(state: State<'_, AppState>) -> CmdResult<String> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        db.health().map(|_| "ok".to_string()).map_err(|h| match h {
            db::Health::Corrupt(d) => format!("damaged: {d}"),
            db::Health::Unavailable(d) => format!("could not be checked: {d}"),
        })
    })
    .await
    .map_err(err)?
}

// ----------------------------------------------------------- maintenance

#[tauri::command(async)]
pub fn reset_settings(app: AppHandle, state: State<AppState>) -> CmdResult<Settings> {
    let conn = state.db.conn().map_err(err)?;
    let s = schedule::reset_settings(&conn).map_err(err)?;
    crate::tray::sync_autostart(&app, s.start_with_windows);
    crate::claude::sync(s.claude);
    Ok(s)
}

fn worker_temp_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|b| std::path::PathBuf::from(b).join("vault-backup").join("worker"))
}

fn dir_totals(dir: &std::path::Path) -> (i64, i64) {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).fold((0, 0), |(n, b), m| (n + 1, b + m.len() as i64)))
        .unwrap_or((0, 0))
}

/// Facts for the Settings page: where the data lives and how big it is.
#[tauri::command]
pub async fn catalog_info(app: AppHandle, state: State<'_, AppState>) -> CmdResult<CatalogInfo> {
    let db = state.db.clone();
    let data_dir = app.path().app_data_dir().map_err(err)?;
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<CatalogInfo> {
        let conn = db.conn().map_err(err)?;
        let size_of = |p: &std::path::Path| std::fs::metadata(p).map(|m| m.len() as i64).unwrap_or(0);
        let path = db.path().to_path_buf();
        let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
        let (wt_files, wt_bytes) = worker_temp_dir().map(|d| dir_totals(&d)).unwrap_or((0, 0));
        let quarantined = std::fs::read_dir(&data_dir)
            .map(|rd| rd.flatten().filter(|e| e.file_name().to_string_lossy().contains(".corrupt-") && !e.file_name().to_string_lossy().ends_with("-wal") && !e.file_name().to_string_lossy().ends_with("-shm")).count() as i64)
            .unwrap_or(0);
        let q = |sql: &str| db::count(&conn, sql).map_err(err);
        Ok(CatalogInfo {
            data_dir: data_dir.to_string_lossy().to_string(),
            catalog_path: path.to_string_lossy().to_string(),
            catalog_bytes: size_of(&path) + size_of(&wal),
            files: q("SELECT COUNT(*) FROM files")?,
            locations: q("SELECT COUNT(*) FROM locations")?,
            actions_pending: q("SELECT COUNT(*) FROM actions WHERE status = 'pending'")?,
            actions_approved: q("SELECT COUNT(*) FROM actions WHERE status = 'approved'")?,
            actions_done: q("SELECT COUNT(*) FROM actions WHERE status IN ('done', 'failed', 'rejected')")?,
            scans: q("SELECT COUNT(*) FROM scans")?,
            sessions: q("SELECT COUNT(*) FROM sessions")?,
            runs: q("SELECT COUNT(*) FROM runs")?,
            worker_temp_files: wt_files,
            worker_temp_bytes: wt_bytes,
            quarantined_catalogs: quarantined,
        })
    })
    .await
    .map_err(err)?
}

/// Housekeeping chosen on the Settings page. Nothing here touches a file
/// on a drive; only the app's own records and temp files.
#[tauri::command]
pub async fn maintain(app: AppHandle, state: State<'_, AppState>, kind: String) -> CmdResult<String> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    let busy = !ops::active(&app).is_empty();
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<String> {
        let conn = db.conn().map_err(err)?;
        match kind.as_str() {
            "plan" => {
                if busy {
                    return Err("Wait for the running operations to finish (or stop them) first".to_string());
                }
                let n = conn.execute("DELETE FROM actions WHERE status = 'pending'", []).map_err(err)?;
                drop(conn);
                ops::rebuild_plan(&app2);
                Ok(format!("Cleared {n} proposed changes and rebuilt the plan from the catalog. Your approvals and rejections were kept."))
            }
            "history" => {
                let a = conn.execute("DELETE FROM actions WHERE status IN ('done', 'failed')", []).map_err(err)?;
                let s = conn.execute("DELETE FROM scans WHERE id NOT IN (SELECT MAX(id) FROM scans GROUP BY location_id)", []).map_err(err)?;
                let cutoff = (chrono::Utc::now() - chrono::Duration::days(90)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                let r = conn.execute("DELETE FROM runs WHERE started_at < ?1", rusqlite::params![cutoff]).map_err(err)?;
                let se = conn.execute("DELETE FROM sessions WHERE started_at < ?1", rusqlite::params![cutoff]).map_err(err)?;
                Ok(format!("Removed {a} finished changes, {s} old scan entries, {r} job runs and {se} sessions older than 90 days. The latest scan of every drive was kept."))
            }
            "worker_temp" => {
                let Some(dir) = worker_temp_dir() else { return Ok("No temp folder to clear".to_string()) };
                let (n, b) = dir_totals(&dir);
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for e in rd.flatten() {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
                Ok(format!("Removed {n} temp file(s), {}", crate::format_bytes(b as u64)))
            }
            "compact" => {
                if busy {
                    return Err("Wait for the running operations to finish (or stop them) first".to_string());
                }
                let before = std::fs::metadata(db.path()).map(|m| m.len()).unwrap_or(0);
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM; PRAGMA optimize;").map_err(err)?;
                let after = std::fs::metadata(db.path()).map(|m| m.len()).unwrap_or(0);
                Ok(format!("Catalog compacted: {} before, {} after", crate::format_bytes(before), crate::format_bytes(after)))
            }
            "quarantined" => {
                let dir = db.path().parent().map(|p| p.to_path_buf()).ok_or("no data folder")?;
                let mut n = 0;
                if let Ok(rd) = std::fs::read_dir(&dir) {
                    for e in rd.flatten() {
                        if e.file_name().to_string_lossy().contains(".corrupt-") && std::fs::remove_file(e.path()).is_ok() {
                            n += 1;
                        }
                    }
                }
                Ok(format!("Removed {n} file(s) of old, damaged catalogs"))
            }
            other => Err(format!("unknown maintenance task '{other}'")),
        }
    })
    .await
    .map_err(err)?
}

/// A copy of the catalog in `dest_dir`, named with the date. Keep one on a
/// vault: retired-vault records, approvals and folder assignments live
/// only in the catalog.
#[tauri::command]
pub async fn backup_catalog(state: State<'_, AppState>, dest_dir: String) -> CmdResult<String> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<String> {
        let dir = std::path::PathBuf::from(dest_dir.trim());
        if !dir.is_dir() {
            return Err(format!("Folder not found: {}", dir.display()));
        }
        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
        let dest = dir.join(format!("vault-backup-catalog-{stamp}.sqlite"));
        db.backup_to(&dest).map_err(err)?;
        Ok(dest.to_string_lossy().to_string())
    })
    .await
    .map_err(err)?
}

#[tauri::command(async)]
pub fn open_data_folder(app: AppHandle) -> CmdResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let dir = app.path().app_data_dir().map_err(err)?;
    app.opener().open_path(dir.to_string_lossy().to_string(), None::<&str>).map_err(err)
}

// --------------------------------------------------------------------- plan

#[tauri::command(async)]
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

#[tauri::command(async)]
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

/// The changes on all drives as folders, for the review.
#[tauri::command]
pub async fn review_folders(state: State<'_, AppState>, status: Option<String>) -> CmdResult<ReviewList> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        let folders = crate::review::folders(&conn, status.as_deref().filter(|s| !s.is_empty())).map_err(err)?;
        Ok(ReviewList { folders, rooms: crate::keep_on::rooms(&conn, &locs).map_err(err)? })
    })
    .await
    .map_err(err)?
}

/// Everything decided and not done yet, by what it waits for.
#[tauri::command]
pub async fn scheduled_view(state: State<'_, AppState>) -> CmdResult<ScheduledView> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::scheduled::view(&conn, &locs).map_err(err)
    })
    .await
    .map_err(err)?
}

fn tell_plan(app: &AppHandle) {
    if let Some(summary) = ops::current_plan(app) {
        use tauri::Emitter;
        let _ = app.emit("plan-updated", &summary);
    }
}

/// Take changes off the schedule; no file is touched.
#[tauri::command(async)]
pub fn scheduled_cancel(app: AppHandle, state: State<AppState>, ids: Vec<i64>) -> CmdResult<Cancelled> {
    let out = crate::scheduled::cancel(&state.db.conn().map_err(err)?, &ids).map_err(err)?;
    tell_plan(&app);
    Ok(out)
}

#[tauri::command(async)]
pub fn scheduled_undo(app: AppHandle, state: State<AppState>, token: i64) -> CmdResult<usize> {
    let n = crate::scheduled::undo(&state.db.conn().map_err(err)?, token).map_err(err)?;
    tell_plan(&app);
    Ok(n)
}

/// Start these decided changes and no others.
#[tauri::command(async)]
pub fn scheduled_start(app: AppHandle, state: State<AppState>, ids: Vec<i64>) -> CmdResult<Cleaning> {
    let conn = state.db.conn().map_err(err)?;
    let locs = resolved_locations(&conn).map_err(err)?;
    let todo = crate::scheduled::ready(&conn, &ids).map_err(err)?;
    drop(conn);
    start_these(&app, &locs, &todo)
}

/// Choose which drive keeps the files behind these changes: one that has
/// them (in this folder, when it has them twice), one that gets a copy
/// first, or (no drive) what the app recommends.
#[tauri::command]
pub async fn keep_on(app: AppHandle, state: State<'_, AppState>, ids: Vec<i64>, location_id: Option<String>, folder: Option<String>) -> CmdResult<KeptOn> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        let groups = crate::keep_on::groups_of(&conn, &ids).map_err(err)?;
        let to = location_id.as_deref().map_or(crate::keep_on::To::Recommended, |id| crate::keep_on::To::Drive(id, folder.as_deref()));
        let done = crate::keep_on::keep_on(&conn, &locs, &groups, to).map_err(err)?;
        drop(conn);
        ops::rebuild_plan(&app);
        Ok(done)
    })
    .await
    .map_err(err)?
}

/// Approve or reject every pending change of one vault in one go.
#[tauri::command(async)]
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

#[tauri::command(async)]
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

#[tauri::command(async)]
pub fn plan_summary(app: AppHandle) -> CmdResult<PlanSummary> {
    ops::current_plan(&app).ok_or_else(|| "Could not read the plan".to_string())
}

// --------------------------------------------------------------------- jobs

#[tauri::command(async)]
pub fn list_jobs(state: State<AppState>) -> CmdResult<Vec<Job>> {
    let conn = state.db.conn().map_err(err)?;
    db::list_jobs(&conn).map_err(err)
}

#[tauri::command(async)]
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

#[tauri::command(async)]
pub fn delete_job(state: State<AppState>, id: String) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    db::delete_job(&conn, &id).map_err(err)
}

#[tauri::command(async)]
pub fn start_job(app: AppHandle, state: State<AppState>, job_id: String) -> CmdResult<StartedRun> {
    let conn = state.db.conn().map_err(err)?;
    let job = db::get_job(&conn, &job_id)
        .map_err(err)?
        .ok_or_else(|| "Job not found".to_string())?;
    let (src, dst) = resolve_pair(&conn, &job).map_err(err)?;
    let key = format!("job:{}", job.id);
    let flags = ops::register_with(&app, &key, vec![src.root_path.clone(), dst.root_path.clone()])?;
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

#[tauri::command(async)]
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

#[tauri::command(async)]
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

// -------------------------------------------------------------------- rules

/// What each routine matches on the last scans (slow on a big catalog, so
/// asked for apart from the list).
#[tauri::command]
pub async fn routine_stats(state: State<'_, AppState>) -> CmdResult<Vec<RoutineStats>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        crate::routines::stats(&conn).map_err(err)
    })
    .await
    .map_err(err)?
}

/// Leave a suggested folder out of backups (the suggestion becomes a Skip).
#[tauri::command(async)]
pub fn dismiss_suggestion(app: AppHandle, state: State<AppState>, id: String) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    crate::routines::dismiss_suggestion(&conn, &id).map_err(err)?;
    drop(conn);
    ops::rebuild_plan(&app);
    Ok(())
}

#[tauri::command]
pub async fn device_report(state: State<'_, AppState>, device_id: String) -> CmdResult<DeviceReport> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::rules::device_report(&conn, &locs, &device_id).map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command(async)]
pub fn drive_history(state: State<AppState>, location_id: String, limit: Option<i64>) -> CmdResult<Vec<DriveEventRow>> {
    let conn = state.db.conn().map_err(err)?;
    db::drive_history(&conn, &location_id, limit.unwrap_or(100).clamp(1, 1000)).map_err(err)
}

// ------------------------------------------------------------------ library

/// One folder of the Library: everything the catalog knows under `path`,
/// merged across drives, with metrics (design v4 §6).
#[tauri::command]
pub async fn library_folder(state: State<'_, AppState>, path: String, limit: Option<usize>) -> CmdResult<FolderView> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        crate::library::folder_view(&conn, &path, limit.unwrap_or(2000).clamp(50, 10_000)).map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub async fn library_search(state: State<'_, AppState>, query: String, filter: Option<SearchFilter>, sort: Option<SearchSort>, limit: Option<usize>) -> CmdResult<SearchResult> {
    let filter = filter.unwrap_or_default();
    if query.trim().is_empty() && filter.is_empty() {
        return Ok(SearchResult::default());
    }
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        crate::library::search(&conn, &query, &filter, &sort.unwrap_or_default(), limit.unwrap_or(500).clamp(10, 5000)).map_err(err)
    })
    .await
    .map_err(err)?
}

/// Locations with their online flags resolved against the drives here now.
fn resolved_locations(conn: &rusqlite::Connection) -> anyhow::Result<Vec<Location>> {
    let mut locs = db::list_locations(conn)?;
    let disks = locations::list_disks();
    for l in locs.iter_mut() {
        if locations::resolve(l, &disks) {
            db::update_location_meta(conn, l)?;
        }
    }
    Ok(locs)
}

/// Space per vault and what would free some.
#[tauri::command]
pub async fn space_report(state: State<'_, AppState>) -> CmdResult<SpaceReport> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::library::space_report(&conn, &locs).map_err(err)
    })
    .await
    .map_err(err)?
}

/// Duplicates on the vaults as folder pairs, keeper chosen by the keep rule.
#[tauri::command]
pub async fn dedup_pairs(state: State<'_, AppState>, opts: DedupOptions, limit: Option<usize>) -> CmdResult<DupReport> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::library::dedup_pairs(&conn, &opts, &locs, limit.unwrap_or(300).clamp(10, 2000)).map_err(err)
    })
    .await
    .map_err(err)?
}

/// The files behind one row of duplicates.
#[tauri::command]
pub async fn dedup_files(state: State<'_, AppState>, opts: DedupOptions, key: String, limit: Option<usize>) -> CmdResult<Vec<DupSample>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        crate::library::dedup_files(&conn, &opts, &key, limit.unwrap_or(1000).clamp(10, 100_000)).map_err(err)
    })
    .await
    .map_err(err)?
}

/// Ask for the picked extra copies to be erased: pending changes for the
/// Pending page, never a direct delete.
#[tauri::command]
pub async fn dedup_erase(app: AppHandle, state: State<'_, AppState>, opts: DedupOptions, picks: Vec<DupPick>) -> CmdResult<usize> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    let n = tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::library::dedup_erase(&conn, &opts, &locs, &picks).map_err(err)
    })
    .await
    .map_err(err)??;
    if n > 0 {
        if let Some(summary) = ops::current_plan(&app) {
            use tauri::Emitter;
            let _ = app.emit("plan-updated", &summary);
        }
    }
    Ok(n)
}

/// Files with the same path and different content on two vaults.
#[tauri::command]
pub async fn version_pairs(state: State<'_, AppState>, opts: DedupOptions) -> CmdResult<Vec<VersionPair>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::library::versions(&conn, &opts, &locs, 300).map_err(err)
    })
    .await
    .map_err(err)?
}

#[tauri::command]
pub async fn decide_versions(app: AppHandle, state: State<'_, AppState>, opts: DedupOptions, key: String, keep: String) -> CmdResult<usize> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        let n = crate::library::decide_versions(&conn, &opts, &locs, &key, &keep).map_err(err)?;
        ops::rebuild_plan(&app);
        Ok(n)
    })
    .await
    .map_err(err)?
}

/// Which copy of a duplicate stays: one rule for Find and the planner.
#[tauri::command(async)]
pub fn keep_rule(state: State<AppState>) -> CmdResult<KeepRule> {
    crate::library::keep_rule(&state.db.conn().map_err(err)?).map_err(err)
}

#[tauri::command]
pub async fn set_keep_rule(app: AppHandle, state: State<'_, AppState>, rule: KeepRule) -> CmdResult<()> {
    crate::library::set_keep_rule(&state.db.conn().map_err(err)?, &rule).map_err(err)?;
    tauri::async_runtime::spawn_blocking(move || ops::rebuild_plan(&app)).await.map_err(err)?;
    Ok(())
}

/// Choose where the picked duplicates are kept: "other", "recommended" or the
/// id of a drive, which gets a copy first when it has none.
#[tauri::command]
pub async fn dedup_keep(app: AppHandle, state: State<'_, AppState>, opts: DedupOptions, picks: Vec<DupPick>, to: String) -> CmdResult<KeptOn> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        let done = crate::library::dedup_keep(&conn, &opts, &locs, &picks, &to).map_err(err);
        drop(conn);
        ops::rebuild_plan(&app);
        done
    })
    .await
    .map_err(err)?
}

/// Start approved changes and no others, on the drives that are here. What
/// needs another drive waits for it like everything approved.
fn start_these(app: &AppHandle, locs: &[Location], todo: &[Action]) -> CmdResult<Cleaning> {
    let mut out = Cleaning { files: todo.len() as i64, bytes: todo.iter().map(|a| a.size).sum(), ..Default::default() };
    let mut by_drive: std::collections::BTreeMap<String, Vec<i64>> = Default::default();
    for a in todo {
        let mut here = true;
        for l in locs.iter().filter(|l| !l.online && (l.id == a.target_location_id || l.id == a.source_location_id)) {
            here = false;
            if !out.missing.contains(&l.name) {
                out.missing.push(l.name.clone());
            }
        }
        if here {
            by_drive.entry(a.target_location_id.clone()).or_default().push(a.id);
        }
    }
    let mut trouble = None;
    for (id, ids) in by_drive {
        let Some(l) = locs.iter().find(|l| l.id == id) else { continue };
        match crate::ready::start_only(app, l.clone(), ids) {
            Ok(_) => out.started.push(id),
            Err(e) => trouble = Some(e),
        }
    }
    if let Some(summary) = ops::current_plan(app) {
        use tauri::Emitter;
        let _ = app.emit("plan-updated", &summary);
    }
    match trouble {
        Some(e) if out.started.is_empty() => Err(e),
        _ => Ok(out),
    }
}

/// "Clean up" these rows: compare both copies in full, then the extra ones go
/// to the trash of their drive. Only these; nothing else that is approved.
#[tauri::command]
pub async fn dedup_clean(app: AppHandle, state: State<'_, AppState>, opts: DedupOptions, picks: Vec<DupPick>) -> CmdResult<Cleaning> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        let todo = crate::library::dedup_clean(&conn, &opts, &locs, &picks).map_err(err)?;
        drop(conn);
        start_these(&app, &locs, &todo)
    })
    .await
    .map_err(err)?
}

/// Both copies stay, now and later.
#[tauri::command]
pub async fn dedup_both(app: AppHandle, state: State<'_, AppState>, opts: DedupOptions, picks: Vec<DupPick>) -> CmdResult<usize> {
    on_catalog(app, state, move |c| crate::library::dedup_both(c, &opts, &picks)).await
}

/// Ask about copies again that were to stay both.
#[tauri::command]
pub async fn dedup_again(app: AppHandle, state: State<'_, AppState>, opts: DedupOptions, picks: Vec<DupPick>) -> CmdResult<usize> {
    on_catalog(app, state, move |c| crate::library::dedup_again(c, &opts, &picks)).await
}

/// Folders of copies made on purpose.
#[tauri::command(async)]
pub fn left_folders(state: State<AppState>) -> CmdResult<Vec<LeftFolder>> {
    let conn = state.db.conn().map_err(err)?;
    let locs = db::list_locations(&conn).map_err(err)?;
    let name = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_default();
    Ok(crate::keep::left_folders(&conn).map_err(err)?.into_iter().map(|(location_id, folder)| LeftFolder { name: name(&location_id), location_id, folder }).collect())
}

#[tauri::command]
pub async fn leave_folder(app: AppHandle, state: State<'_, AppState>, location_id: String, folder: String, on: bool) -> CmdResult<()> {
    on_catalog(app, state, move |c| crate::keep::leave_folder(c, &location_id, &folder, on)).await
}

/// A decision about duplicates, and the plan that follows from it.
async fn on_catalog<T: Send + 'static>(app: AppHandle, state: State<'_, AppState>, f: impl FnOnce(&rusqlite::Connection) -> anyhow::Result<T> + Send + 'static) -> CmdResult<T> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let out = f(&conn).map_err(err);
        drop(conn);
        ops::rebuild_plan(&app);
        out
    })
    .await
    .map_err(err)?
}

/// The room on each vault, with what is on its way there.
#[tauri::command(async)]
pub fn drive_rooms(state: State<AppState>) -> CmdResult<Vec<DriveRoom>> {
    let conn = state.db.conn().map_err(err)?;
    let locs = resolved_locations(&conn).map_err(err)?;
    crate::keep_on::rooms(&conn, &locs).map_err(err)
}

/// Take approvals that no longer hold off the list.
#[tauri::command(async)]
pub fn clear_void(app: AppHandle, state: State<AppState>, location_id: Option<String>) -> CmdResult<usize> {
    let n = crate::approvals::clear_void(&state.db.conn().map_err(err)?, location_id.as_deref()).map_err(err)?;
    if let Some(summary) = ops::current_plan(&app) {
        use tauri::Emitter;
        let _ = app.emit("plan-updated", &summary);
    }
    Ok(n)
}

#[tauri::command(async)]
pub fn start_hash_candidates(app: AppHandle) -> CmdResult<String> {
    ops::start_hash_candidates(&app)
}

// -------------------------------------------------------------------- health

/// One drive's health light. Windows' flag and the app's own evidence are
/// free; `smart` also runs smartctl through the administrator worker (one
/// UAC prompt) and the numbers are kept for the session.
#[tauri::command]
pub async fn drive_health(state: State<'_, AppState>, location_id: String, smart: bool, device_type: Option<String>) -> CmdResult<DriveHealth> {
    let db = state.db.clone();
    let previous = state.health.lock().ok().and_then(|h| h.get(&location_id).cloned());
    let id = location_id.clone();
    let health = tauri::async_runtime::spawn_blocking(move || -> CmdResult<DriveHealth> {
        let conn = db.conn().map_err(err)?;
        let mut loc = load_location(&conn, &id)?;
        let disks = locations::list_disks();
        locations::resolve(&mut loc, &disks);
        let phys = crate::health::physical_disks();
        let mount = locations::disk_for(Path::new(&loc.root_path), &disks).map(|d| d.mount_point.clone()).unwrap_or_default();
        let disk = crate::health::disk_at(&phys, &mount).cloned();
        // Remember what the disk is, for the shelf-time advice while it is away.
        if let Some(d) = disk.as_ref() {
            if !d.media.is_empty() && d.media != "Unspecified" && loc.disk_media.as_deref() != Some(d.media.as_str()) {
                let _ = conn.execute("UPDATE locations SET disk_media=?1 WHERE id=?2", rusqlite::params![d.media, loc.id]);
                loc.disk_media = Some(d.media.clone());
            }
        }
        let verify_months = schedule::settings(&conn).map(|s| s.verify_months).unwrap_or(6);
        let ev = crate::health::evidence_for(&conn, &loc, verify_months);
        let needs_check = loc.online && !mount.is_empty() && crate::health::volume_dirty(&mount) == Some(true);
        drop(conn);
        let (mut smart_info, mut smart_error) = match previous {
            Some(p) if p.disk.as_ref().map(|d| d.serial.clone()) == disk.as_ref().map(|d| d.serial.clone()) => (p.smart, p.smart_error),
            _ => (None, None),
        };
        if smart && loc.online {
            match disk.as_ref() {
                None => smart_error = Some("Windows did not say which physical disk this is".into()),
                Some(d) => match crate::worker::run_elevated(&crate::worker::WorkerJob::Smart { number: d.number, device_type }) {
                    Ok(r) if r.ok => match crate::health::parse_smart(&r.message) {
                        Ok(s) => {
                            // Each read joins the trend, unless the disk was asleep and nothing was read.
                            if !s.standby {
                                if let Ok(c) = db.conn() {
                                    let _ = crate::db::insert_smart_reading(&c, &loc.id, &s);
                                }
                            }
                            smart_info = Some(s);
                            smart_error = None;
                        }
                        Err(e) => smart_error = Some(format!("smartctl's answer could not be read: {e}")),
                    },
                    Ok(r) => smart_error = Some(r.message),
                    Err(e) => smart_error = Some(e.to_string()),
                },
            }
        }
        Ok(crate::health::build(loc.online, disk.as_ref(), smart_info, smart_error, ev, needs_check))
    })
    .await
    .map_err(err)??;
    if let Ok(mut h) = state.health.lock() {
        h.insert(location_id, health.clone());
    }
    Ok(health)
}

/// The change log: every change the app made, newest first, with whether
/// each can still be undone (checked on disk for connected drives).
#[tauri::command]
pub async fn list_changes(state: State<'_, AppState>, location_id: Option<String>, session_id: Option<i64>, folder: Option<String>, limit: Option<i64>) -> CmdResult<Vec<Change>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<Vec<Change>> {
        let conn = db.conn().map_err(err)?;
        let mut rows = db::list_changes(&conn, location_id.as_deref(), session_id, folder.as_deref(), limit.unwrap_or(500).clamp(1, 5000)).map_err(err)?;
        let disks = locations::list_disks();
        let mut locs = db::list_locations(&conn).map_err(err)?;
        for l in locs.iter_mut() {
            locations::resolve(l, &disks);
        }
        for ch in rows.iter_mut() {
            crate::undo::judge(&conn, &locs, ch).map_err(err)?;
        }
        // Verification mismatches are changes the drive made, logged beside the app's.
        if session_id.is_none() {
            for l in locs.iter().filter(|l| location_id.as_deref().is_none_or(|id| id == l.id)) {
                for m in db::list_mismatches(&conn, &l.id).map_err(err)?.into_iter().filter(|m| folder.as_deref().is_none_or(|f| crate::planned::same_or_below(&m.rel_path, f))) {
                    let mut ch = Change { id: -(rows.len() as i64 + 1), location_id: l.id.clone(), location_name: l.name.clone(), kind: "mismatch".into(), rel_path: m.rel_path, at: m.found_at, reason: "Content no longer matches the checksum on record".into(), ..Default::default() };
                    crate::undo::annotate(&mut ch, Some(l));
                    rows.push(ch);
                }
            }
            rows.sort_by(|a, b| b.at.cmp(&a.at));
        }
        Ok(rows)
    })
    .await
    .map_err(err)?
}

/// Undo one change on a connected drive.
#[tauri::command]
pub async fn undo_change(app: AppHandle, state: State<'_, AppState>, change_id: i64) -> CmdResult<String> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<String> {
        let conn = db.conn().map_err(err)?;
        let mut ch = db::get_change(&conn, change_id).map_err(err)?.ok_or_else(|| "no such change".to_string())?;
        let (loc, root) = online_root(&conn, &ch.location_id)?;
        ops::may_change(&app, &root.join(&ch.rel_path))?;
        if ops::is_running(&app, &format!("apply:{}", loc.id)) {
            return Err("Wait for the running changes on this drive to finish first".to_string());
        }
        let stamp = format!("{}_undo", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"));
        let locs = resolved_locations(&conn).map_err(err)?;
        let note = crate::undo::undo_one(&conn, &locs, &mut ch, &stamp).map_err(err)?;
        drop(conn);
        ops::rebuild_plan(&app);
        Ok(note)
    })
    .await
    .map_err(err)?
}

/// What undoing a whole session would do (shown before the user confirms).
#[tauri::command(async)]
pub fn undo_session_plan(state: State<AppState>, session_id: i64) -> CmdResult<UndoPlan> {
    let conn = state.db.conn().map_err(err)?;
    let disks = locations::list_disks();
    let mut locs = db::list_locations(&conn).map_err(err)?;
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    crate::undo::plan_session(&conn, &locs, session_id).map_err(err)
}

/// Undo every change of a session that still can be, newest first.
#[tauri::command]
pub async fn undo_session(app: AppHandle, state: State<'_, AppState>, session_id: i64) -> CmdResult<UndoReport> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<UndoReport> {
        let conn = db.conn().map_err(err)?;
        let s = db::get_session(&conn, session_id).map_err(err)?.ok_or_else(|| "no such session".to_string())?;
        if ops::is_running(&app, &format!("apply:{}", s.location_id)) {
            return Err("Wait for the running changes on this drive to finish first".to_string());
        }
        let disks = locations::list_disks();
        let mut locs = db::list_locations(&conn).map_err(err)?;
        for l in locs.iter_mut() {
            locations::resolve(l, &disks);
        }
        if let Some(l) = locs.iter().find(|l| l.id == s.location_id) {
            ops::may_change(&app, &Path::new(&l.root_path).join(locations::TRASH_DIR))?;
        }
        drop(conn);
        let report = crate::undo::undo_session(&db, &locs, session_id).map_err(err)?;
        ops::rebuild_plan(&app);
        Ok(report)
    })
    .await
    .map_err(err)?
}

/// How many changes emptying a trash batch (or the whole trash) would make final.
#[tauri::command(async)]
pub fn changes_in_trash(state: State<AppState>, location_id: String, stamp: Option<String>) -> CmdResult<i64> {
    let conn = state.db.conn().map_err(err)?;
    db::count_changes_in_trash(&conn, &location_id, stamp.as_deref()).map_err(err)
}

/// Of the files erased into a drive's trash, how many have no other copy on
/// record any more: emptying the trash would lose them.
#[tauri::command]
pub async fn last_in_trash(state: State<'_, AppState>, location_id: String, stamp: Option<String>) -> CmdResult<i64> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::undo::last_in_trash(&conn, &locs, &location_id, stamp.as_deref()).map_err(err)
    })
    .await
    .map_err(err)?
}

/// SMART reads of a drive, oldest first, for the trend sparkline.
#[tauri::command(async)]
pub fn smart_history(state: State<AppState>, location_id: String, limit: Option<i64>) -> CmdResult<Vec<SmartReading>> {
    let conn = state.db.conn().map_err(err)?;
    crate::db::smart_readings(&conn, &location_id, limit.unwrap_or(120).clamp(2, 2000)).map_err(err)
}

/// Files of a drive whose content no longer matches the checksum on record.
#[tauri::command(async)]
pub fn list_mismatches(state: State<AppState>, location_id: String) -> CmdResult<Vec<Mismatch>> {
    let conn = state.db.conn().map_err(err)?;
    crate::db::list_mismatches(&conn, &location_id).map_err(err)
}

/// Files of a drive whose names differ only in capitals.
#[tauri::command(async)]
pub fn list_twins(state: State<AppState>, location_id: String) -> CmdResult<Vec<Twin>> {
    let conn = state.db.conn().map_err(err)?;
    crate::db::list_twins(&conn, &location_id).map_err(err)
}

/// Start the drive's own self-test through smartctl (administrator prompt).
/// Returns the message to show; the result appears in SMART when read later.
#[tauri::command]
pub async fn start_self_test(state: State<'_, AppState>, location_id: String, long: bool, device_type: Option<String>) -> CmdResult<String> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || -> CmdResult<String> {
        let conn = db.conn().map_err(err)?;
        let mut loc = load_location(&conn, &location_id)?;
        drop(conn);
        let disks = locations::list_disks();
        locations::resolve(&mut loc, &disks);
        if !loc.online {
            return Err(format!("'{}' is not connected.", loc.name));
        }
        let mount = locations::disk_for(Path::new(&loc.root_path), &disks).map(|d| d.mount_point.clone()).unwrap_or_default();
        let phys = crate::health::physical_disks();
        let Some(disk) = crate::health::disk_at(&phys, &mount) else {
            return Err("Windows did not say which physical disk this is".into());
        };
        let r = crate::worker::run_elevated(&crate::worker::WorkerJob::SelfTest { number: disk.number, device_type, long }).map_err(err)?;
        if r.ok { Ok(r.message) } else { Err(r.message) }
    })
    .await
    .map_err(err)?
}

/// A registered drive came back formatted (same physical disk, no marker):
/// take it back under its old record. The file records are rebuilt by the
/// scan that follows; name, role, history and folder assignments survive.
#[tauri::command]
pub async fn readopt_location(app: AppHandle, state: State<'_, AppState>, id: String, mount_point: String) -> CmdResult<Location> {
    let db = state.db.clone();
    let loc = tauri::async_runtime::spawn_blocking(move || -> CmdResult<Location> {
        let conn = db.conn().map_err(err)?;
        no_format(&conn, &id)?;
        let mut loc = load_location(&conn, &id)?;
        if loc.online {
            return Err(format!("'{}' is already connected", loc.name));
        }
        let root = layout::location_root_for(&loc.kind, Path::new(mount_point.trim()));
        std::fs::create_dir_all(&root).map_err(|e| format!("Cannot create {}: {e}", root.display()))?;
        if let Some(existing) = locations::read_marker(&root) {
            if existing != loc.id {
                return Err("That drive already belongs to another registration".to_string());
            }
        }
        locations::write_marker(&root, &loc.id, &loc.name, &loc.kind).map_err(|e| format!("Cannot write the marker: {e}"))?;
        db::reset_records(&conn, &loc.id).map_err(err)?;
        loc.root_path = root.to_string_lossy().to_string();
        loc.has_marker = true;
        loc.volume_serial = None;
        db::set_has_marker(&conn, &loc.id, true).map_err(err)?;
        locations::resolve(&mut loc, &locations::list_disks());
        db::update_location_meta(&conn, &loc).map_err(err)?;
        Ok(loc)
    })
    .await
    .map_err(err)??;
    if loc.online {
        ops::on_attached(&app, &loc, None);
    }
    ops::rebuild_plan(&app);
    Ok(loc)
}

/// How well each standard folder is protected, across every drive the app
/// knows: on a vault, on a vault and in the cloud folder, or only on a
/// device / the staging drive.
#[tauri::command]
pub async fn protection(state: State<'_, AppState>) -> CmdResult<Vec<FolderProtection>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        protection_inner(&conn).map_err(err)
    })
    .await
    .map_err(err)?
}

pub(crate) fn protection_inner(conn: &rusqlite::Connection) -> anyhow::Result<Vec<FolderProtection>> {
    use std::collections::{HashMap, HashSet};
    let mut st = conn.prepare(
        "SELECT l.kind, f.rel_path, f.size, f.hash FROM (SELECT location_id, rel_path, size, hash FROM files UNION ALL SELECT location_id, rel_path, size, NULL FROM twins) f
         JOIN locations l ON l.id = f.location_id WHERE l.kind IN ('vault','staging','device','cloud')",
    )?;
    let rows: Vec<(String, String, i64, Option<String>)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let key = |rel: &str, size: i64| format!("{}|{size}", rel.replace('\\', "/").to_lowercase());
    let top = |rel: &str| -> String {
        let norm = rel.replace('\\', "/");
        let first = norm.split('/').next().unwrap_or("");
        layout::STANDARD_FOLDERS.iter().find(|f| f.eq_ignore_ascii_case(first)).map(|f| f.to_string()).unwrap_or_else(|| "Other".to_string())
    };
    let mut vault_keys: HashSet<String> = HashSet::new();
    let mut vault_hashes: HashSet<String> = HashSet::new();
    let mut cloud_keys: HashSet<String> = HashSet::new();
    let mut cloud_hashes: HashSet<String> = HashSet::new();
    for (kind, rel, size, hash) in &rows {
        match kind.as_str() {
            "vault" => { vault_keys.insert(key(rel, *size)); if let Some(h) = hash { vault_hashes.insert(h.clone()); } }
            "cloud" => { cloud_keys.insert(key(rel, *size)); if let Some(h) = hash { cloud_hashes.insert(h.clone()); } }
            _ => {}
        }
    }
    let mut by_folder: HashMap<String, FolderProtection> = HashMap::new();
    for f in layout::STANDARD_FOLDERS {
        by_folder.insert(f.to_string(), FolderProtection { folder: f.to_string(), ..Default::default() });
    }
    for (kind, rel, size, hash) in &rows {
        let folder = top(rel);
        let entry = by_folder.entry(folder.clone()).or_insert_with(|| FolderProtection { folder, ..Default::default() });
        let k = key(rel, *size);
        match kind.as_str() {
            "vault" => {
                entry.files += 1;
                entry.bytes += size;
                entry.on_vault += 1;
                entry.on_vault_bytes += size;
                if cloud_keys.contains(&k) || hash.as_ref().is_some_and(|h| cloud_hashes.contains(h)) {
                    entry.second_copy += 1;
                    entry.second_copy_bytes += size;
                }
            }
            "device" | "staging" => {
                // A copy of something a vault already holds is that file's
                // source, not a file of its own.
                if vault_keys.contains(&k) || hash.as_ref().is_some_and(|h| vault_hashes.contains(h)) {
                    continue;
                }
                entry.files += 1;
                entry.bytes += size;
                entry.unprotected += 1;
                entry.unprotected_bytes += size;
            }
            _ => {}
        }
    }
    let mut out: Vec<FolderProtection> = by_folder.into_values().collect();
    let order = |f: &str| layout::STANDARD_FOLDERS.iter().position(|s| *s == f).unwrap_or(99);
    out.sort_by_key(|p| order(&p.folder));
    Ok(out)
}

// ------------------------------------------------------------ suggestions

/// What Claude suggests and is not decided, then the last answers.
#[tauri::command(async)]
pub fn list_suggestions(state: State<AppState>) -> CmdResult<Vec<Suggestion>> {
    let conn = state.db.conn().map_err(err)?;
    let locs = db::list_locations(&conn).map_err(err)?;
    crate::suggest::list(&conn, &locs, 10).map_err(err)
}

#[tauri::command(async)]
pub fn suggested_files(state: State<AppState>, id: i64, limit: Option<usize>) -> CmdResult<Vec<SuggestedFile>> {
    let conn = state.db.conn().map_err(err)?;
    let locs = db::list_locations(&conn).map_err(err)?;
    crate::suggest::files(&conn, &locs, id, limit.unwrap_or(500).clamp(1, 5000)).map_err(err)
}

/// The owner's answer: "agree" makes approved changes of the files that still
/// hold, "no" puts it aside, "again" brings it back. Only the window has this;
/// Claude's requests are in `claude::answer`.
#[tauri::command]
pub async fn answer_suggestion(app: AppHandle, state: State<'_, AppState>, id: i64, answer: String) -> CmdResult<SuggestionTaken> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let mut out = SuggestionTaken::default();
        match answer.as_str() {
            "agree" => {
                let locs = resolved_locations(&conn).map_err(err)?;
                let t = crate::suggest::agree(&conn, &locs, id).map_err(err)?;
                drop(conn);
                ops::rebuild_plan(&app);
                out = SuggestionTaken { files: t.files, bytes: t.bytes, left_out: t.left(), why: crate::suggest::told(&t) };
            }
            "no" => crate::suggest::decline(&conn, id).map_err(err)?,
            "again" => crate::suggest::reopen(&conn, id).map_err(err)?,
            _ => return Err("The answer must be agree, no or again".to_string()),
        }
        Ok(out)
    })
    .await
    .map_err(err)?
}

#[tauri::command(async)]
pub fn claude_state() -> ClaudeState {
    crate::claude::state()
}

// ----------------------------------------------------------------- routines

/// Every routine with its sentence, names and pause reason (design v6).
#[tauri::command]
pub async fn list_routines(state: State<'_, AppState>) -> CmdResult<Vec<Routine>> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::routines::sync_suggestions(&conn, &locs).map_err(err)?;
        crate::routines::list(&conn, &locs).map_err(err)
    })
    .await
    .map_err(err)?
}

/// Create or change a routine; the plan follows it at once.
#[tauri::command(async)]
pub fn save_routine(app: AppHandle, state: State<AppState>, routine: RoutineInput) -> CmdResult<Routine> {
    let conn = state.db.conn().map_err(err)?;
    let locs = resolved_locations(&conn).map_err(err)?;
    let saved = crate::routines::save(&conn, &locs, &routine).map_err(err)?;
    drop(conn);
    ops::rebuild_plan(&app);
    Ok(saved)
}

#[tauri::command(async)]
pub fn delete_routine(app: AppHandle, state: State<AppState>, id: String) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    crate::routines::delete(&conn, &id).map_err(err)?;
    drop(conn);
    ops::rebuild_plan(&app);
    Ok(())
}

/// active | paused | dismissed (suggested is set by the app).
#[tauri::command(async)]
pub fn set_routine_status(app: AppHandle, state: State<AppState>, id: String, status: String) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    crate::routines::set_status(&conn, &id, &status).map_err(err)?;
    drop(conn);
    ops::rebuild_plan(&app);
    Ok(())
}

#[tauri::command(async)]
pub fn reorder_routines(app: AppHandle, state: State<AppState>, ids: Vec<String>) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    crate::routines::reorder(&conn, &ids).map_err(err)?;
    drop(conn);
    ops::rebuild_plan(&app);
    Ok(())
}

/// What a routine would match on the last scans, before it is saved.
#[tauri::command]
pub async fn preview_routine(state: State<'_, AppState>, routine: RoutineInput, limit: Option<usize>) -> CmdResult<RoutinePreview> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::routines::preview(&conn, &locs, &routine, limit.unwrap_or(200).clamp(1, 2000)).map_err(err)
    })
    .await
    .map_err(err)?
}

/// Starter routines, pre-filled for the drives registered.
#[tauri::command(async)]
pub fn routine_templates(state: State<AppState>) -> CmdResult<Vec<RoutineTemplate>> {
    let conn = state.db.conn().map_err(err)?;
    let locs = resolved_locations(&conn).map_err(err)?;
    Ok(crate::routines::templates(&locs))
}

/// Run one routine now: approve what the plan holds for it (erasures only
/// once due) and start applying on every connected drive concerned.
#[tauri::command(async)]
pub fn run_routine(app: AppHandle, state: State<AppState>, id: String) -> CmdResult<RuleRun> {
    let conn = state.db.conn().map_err(err)?;
    let locs = resolved_locations(&conn).map_err(err)?;
    let routine = crate::routines::get(&conn, &id).map_err(err)?.ok_or_else(|| "Routine not found".to_string())?;
    let now = db::now();
    let n = conn
        .execute(
            "UPDATE actions SET status = 'approved', updated_at = ?2 WHERE status IN ('pending', 'scheduled') AND routine_id = ?1 AND kind <> 'conflict' AND (due_at IS NULL OR due_at <= ?2)",
            rusqlite::params![id, now],
        )
        .map_err(err)?;
    let mut targets = conn
        .prepare("SELECT DISTINCT target_location_id FROM actions WHERE routine_id = ?1 AND status = 'approved'")
        .map_err(err)?;
    let target_ids: Vec<String> = targets.query_map(rusqlite::params![id], |r| r.get(0)).map_err(err)?.collect::<Result<_, _>>().map_err(err)?;
    drop(targets);
    crate::routines::touch_run(&conn, &id).map_err(err)?;
    drop(conn);
    let mut started = Vec::new();
    let mut waiting = Vec::new();
    let mut op_id = None;
    for tid in target_ids {
        let Some(t) = locs.iter().find(|l| l.id == tid) else { continue };
        if !t.online {
            waiting.push(t.name.clone());
            continue;
        }
        match ops::start_apply(&app, t.clone()) {
            Ok(op) => {
                op_id.get_or_insert(op);
                started.push(t.name.clone());
            }
            Err(e) => waiting.push(format!("{} ({e})", t.name)),
        }
    }
    let message = if n == 0 && started.is_empty() {
        format!("Nothing is waiting for \u{201c}{}\u{201d} right now.", routine.name)
    } else {
        let mut m = format!("{n} change{} approved for \u{201c}{}\u{201d}", if n == 1 { "" } else { "s" }, routine.name);
        if !started.is_empty() {
            m.push_str(&format!("; working on {}", started.join(", ")));
        }
        if !waiting.is_empty() {
            m.push_str(&format!("; waiting for {}", waiting.join(", ")));
        }
        m.push('.');
        m
    };
    if let Some(summary) = ops::current_plan(&app) {
        use tauri::Emitter;
        let _ = app.emit("plan-updated", &summary);
    }
    Ok(RuleRun { approved: n as i64, target_location_id: None, target_name: None, op_id, message })
}

#[cfg(test)]
mod tests {
    /// A plain command on a plain function runs on the window's thread.
    #[test]
    fn window_never_waits() {
        let lines: Vec<&str> = include_str!("commands.rs").lines().collect();
        let bad: Vec<&str> = lines.windows(2).filter(|w| w[0].trim() == "#[tauri::command]" && !w[1].contains("async fn")).map(|w| w[1]).collect();
        assert!(bad.is_empty(), "mark these #[tauri::command(async)]: {bad:?}");
    }
}

// ------------------------------------------------------------ this computer

/// The standard folders of this user, as Windows has them now, and those
/// with the usual names in the user folder when Windows points elsewhere.
fn standard_places(app: &AppHandle) -> CmdResult<(std::path::PathBuf, Vec<(String, std::path::PathBuf)>)> {
    let p = app.path();
    let home = p.home_dir().map_err(err)?;
    let known = [("Downloads", p.download_dir()), ("Desktop", p.desktop_dir()), ("Documents", p.document_dir()), ("Pictures", p.picture_dir()), ("Music", p.audio_dir()), ("Videos", p.video_dir())];
    let mut out: Vec<(String, std::path::PathBuf)> = Vec::new();
    for (name, dir) in &known {
        out.extend(dir.as_ref().ok().map(|d| (name.to_string(), d.clone())));
    }
    let mut clouds: Vec<std::path::PathBuf> = std::fs::read_dir(&home).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("OneDrive"))).collect()).unwrap_or_default();
    clouds.extend(["OneDrive", "OneDriveConsumer", "OneDriveCommercial"].iter().filter_map(|v| std::env::var_os(v)).map(Into::into));
    out.extend(clouds.into_iter().map(|p| (p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "OneDrive".into()), p)));
    for (name, dir) in &known {
        let here = home.join(name);
        // Left behind when the folder moved, to OneDrive as a rule.
        if dir.as_ref().is_ok_and(|d| !crate::files::starts_with_ci(d, &here)) {
            out.push((format!("{name} (old place)"), here));
        }
    }
    Ok((home, out))
}

/// Run something about this computer's folders off the main thread.
async fn on_computer<T: Send + 'static>(state: State<'_, AppState>, f: impl FnOnce(&mut rusqlite::Connection, Vec<Location>) -> anyhow::Result<T> + Send + 'static) -> CmdResult<T> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        f(&mut conn, locs).map_err(err)
    })
    .await
    .map_err(err)?
}

/// The chosen folders and what is in them; the first call chooses the
/// standard ones.
#[tauri::command]
pub async fn computer_view(app: AppHandle, state: State<'_, AppState>) -> CmdResult<ComputerView> {
    let (home, standard) = standard_places(&app)?;
    {
        let mut conn = state.db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        crate::computer::set_up(&mut conn, &locs, &home, &standard).map_err(err)?;
    }
    on_computer(state, |c, locs| crate::computer::view(c, &locs)).await
}

#[tauri::command]
pub async fn computer_list(state: State<'_, AppState>, location_id: String, rel: String) -> CmdResult<Vec<ComputerRow>> {
    on_computer(state, move |c, locs| crate::computer::list(c, &locs, &location_id, &rel)).await
}

/// Names, sizes and dates again, in every chosen folder.
#[tauri::command]
pub async fn computer_look(app: AppHandle, state: State<'_, AppState>) -> CmdResult<()> {
    let locs = on_computer(state, |_, locs| Ok(locs)).await?;
    for l in locs.into_iter().filter(|l| l.kind == roles::COMPUTER && l.online) {
        if !ops::is_running(&app, &format!("scan:{}", l.id)) {
            ops::start_scan(&app, l, false)?;
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn computer_add_folder(state: State<'_, AppState>, path: String) -> CmdResult<()> {
    on_computer(state, move |c, locs| crate::computer::add_folder(c, &locs, &path)).await
}

#[tauri::command]
pub async fn computer_remove_folder(app: AppHandle, state: State<'_, AppState>, location_id: String, rel: String) -> CmdResult<()> {
    if ops::is_running(&app, &format!("scan:{location_id}")) || ops::is_running(&app, &format!("apply:{location_id}")) {
        return Err("Wait until the app is done looking or freeing space here.".to_string());
    }
    on_computer(state, move |c, _| crate::computer::remove_folder(c, &location_id, &rel)).await?;
    ops::rebuild_plan(&app);
    Ok(())
}

#[tauri::command]
pub async fn computer_let_claude(state: State<'_, AppState>, location_id: String, rel: String, on: bool) -> CmdResult<()> {
    on_computer(state, move |c, _| crate::computer::let_claude(c, &location_id, &rel, on)).await
}

#[tauri::command]
pub async fn computer_leave(app: AppHandle, state: State<'_, AppState>, picks: Vec<ComputerPick>, on: bool) -> CmdResult<()> {
    on_computer(state, move |c, locs| crate::computer::leave(c, &locs, &picks, on)).await?;
    ops::rebuild_plan(&app);
    Ok(())
}

#[tauri::command]
pub async fn computer_usual_vault(state: State<'_, AppState>, folder: String) -> CmdResult<Option<String>> {
    on_computer(state, move |c, locs| crate::computer::usual_vault(c, &locs, &folder)).await
}

#[tauri::command]
pub async fn computer_back_up(app: AppHandle, state: State<'_, AppState>, picks: Vec<ComputerPick>, vault_id: String, folder: String) -> CmdResult<PlannedReport> {
    let _busy = crate::finish::Busy::hold();
    let r = on_computer(state, move |c, locs| crate::computer::back_up(c, &locs, &picks, &vault_id, &folder)).await?;
    ops::rebuild_plan(&app);
    Ok(r)
}

#[tauri::command]
pub async fn computer_free(app: AppHandle, state: State<'_, AppState>, picks: Vec<ComputerPick>) -> CmdResult<PlannedReport> {
    let _busy = crate::finish::Busy::hold();
    let r = on_computer(state, move |c, locs| crate::computer::free(c, &locs, &picks)).await?;
    ops::rebuild_plan(&app);
    Ok(r)
}

// --------------------------------------------------------------- folders

/// Look something up for the folder pages, off the window's thread.
async fn folder_look<T: Send + 'static>(state: &State<'_, AppState>, f: impl FnOnce(&rusqlite::Connection, &[Location]) -> anyhow::Result<T> + Send + 'static) -> CmdResult<T> {
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        f(&conn, &locs).map_err(err)
    })
    .await
    .map_err(err)?
}

/// Approve some work and start what can be started.
async fn folder_do(app: AppHandle, state: &State<'_, AppState>, f: impl FnOnce(&rusqlite::Connection, &[Location]) -> anyhow::Result<Vec<Action>> + Send + 'static) -> CmdResult<Cleaning> {
    let _busy = crate::finish::Busy::hold();
    let db = state.db.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let conn = db.conn().map_err(err)?;
        let locs = resolved_locations(&conn).map_err(err)?;
        let todo = f(&conn, &locs).map_err(err)?;
        drop(conn);
        start_these(&app, &locs, &todo)
    })
    .await
    .map_err(err)?
}

/// A folder and what is in it, each with its state over all drives.
#[tauri::command]
pub async fn folder_tree(state: State<'_, AppState>, path: String) -> CmdResult<FolderTree> {
    folder_look(&state, move |c, locs| crate::folders::tree(c, locs, &path)).await
}

/// Files that are there twice, per folder.
#[tauri::command]
pub async fn folder_twice(state: State<'_, AppState>) -> CmdResult<Vec<TwiceRow>> {
    folder_look(&state, |c, _| crate::folders::twice(c)).await
}

/// What changed in the folders since last time.
#[tauri::command]
pub async fn folder_news(state: State<'_, AppState>) -> CmdResult<Vec<NewsRow>> {
    folder_look(&state, crate::folders::news_rows).await
}

/// Take a row off that list, or (no drive) all that ask for nothing.
#[tauri::command]
pub async fn news_seen(state: State<'_, AppState>, location_id: Option<String>, what: String, folder: String) -> CmdResult<usize> {
    folder_look(&state, move |c, _| match &location_id {
        Some(id) => crate::folders::seen(c, id, &what, &folder),
        None => crate::folders::seen_all(c),
    })
    .await
}

/// Back up what is new and changed in a folder; with a drive, only what the
/// list of changes showed for it.
#[tauri::command]
pub async fn folder_back_up(app: AppHandle, state: State<'_, AppState>, path: String, location_id: Option<String>, what: Option<String>) -> CmdResult<Cleaning> {
    folder_do(app, &state, move |c, _| crate::folders::back_up(c, &path, location_id.as_deref().zip(what.as_deref()))).await
}

/// Files moved on a device move on the vaults too.
#[tauri::command]
pub async fn folder_follow(app: AppHandle, state: State<'_, AppState>, location_id: String, folder: String) -> CmdResult<Cleaning> {
    folder_do(app, &state, move |c, locs| crate::folders::follow(c, locs, &location_id, &folder)).await
}

/// The charts of Home and the wires of the map.
#[tauri::command]
pub async fn board(state: State<'_, AppState>) -> CmdResult<Board> {
    folder_look(&state, |c, _| crate::board::view(c)).await
}

#[tauri::command]
pub async fn tidy_view(state: State<'_, AppState>) -> CmdResult<TidyView> {
    folder_look(&state, crate::tidy::view).await
}

#[tauri::command]
pub async fn tidy_files(state: State<'_, AppState>, key: String) -> CmdResult<Vec<TidyFile>> {
    folder_look(&state, move |c, locs| crate::tidy::files(c, locs, &key, 5000)).await
}

#[tauri::command]
pub async fn tidy_set(state: State<'_, AppState>, settings: TidySettings) -> CmdResult<TidyView> {
    folder_look(&state, move |c, locs| {
        crate::tidy::set(c, &settings)?;
        crate::tidy::view(c, locs)
    })
    .await
}

/// Yes or no to these files of one subfolder. Yes renames them now on the
/// drives that are here, and on the others when they are back.
#[tauri::command]
pub async fn tidy_answer(app: AppHandle, state: State<'_, AppState>, key: String, picks: Vec<TidyPick>, yes: bool) -> CmdResult<Cleaning> {
    folder_do(app, &state, move |c, locs| Ok(crate::tidy::answer(c, locs, &key, &picks, yes)?.1)).await
}

/// Yes to a suggested card. One that looks for certain files goes to the top,
/// where a wider one cannot take them first.
#[tauri::command(async)]
pub fn accept_card(app: AppHandle, state: State<AppState>, id: String) -> CmdResult<()> {
    let conn = state.db.conn().map_err(err)?;
    crate::routines::accept(&conn, &id).map_err(err)?;
    drop(conn);
    ops::rebuild_plan(&app);
    Ok(())
}

/// Files gone from a device are copied back to it.
#[tauri::command]
pub async fn folder_put_back(app: AppHandle, state: State<'_, AppState>, location_id: String, folder: String) -> CmdResult<Cleaning> {
    folder_do(app, &state, move |c, locs| crate::folders::put_back(c, locs, &location_id, &folder)).await
}

/// This folder stays where it is and is not backed up, or is again.
#[tauri::command]
pub async fn folder_keep_here(app: AppHandle, state: State<'_, AppState>, path: String, on: bool) -> CmdResult<()> {
    folder_look(&state, move |c, locs| crate::folders::keep_here(c, locs, &path, on)).await?;
    tauri::async_runtime::spawn_blocking(move || ops::rebuild_plan(&app)).await.map_err(err)?;
    Ok(())
}
