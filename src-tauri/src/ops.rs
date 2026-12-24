//! Long-running operations: one background thread each, registered under a
//! key so the UI can see what runs and cancel it. Every operation that
//! changes the catalog finishes by rebuilding the plan.

use crate::models::*;
use crate::{apply, db, locations, plan, scan, AppState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager};

/// The two switches every operation watches.
#[derive(Clone, Default)]
pub struct OpFlags {
    pub cancel: Arc<AtomicBool>,
    pub pause: Arc<AtomicBool>,
    /// Paths the operation reads or writes, so drive tools can refuse to
    /// touch a drive that is in use.
    pub paths: Arc<Vec<String>>,
}

pub fn register(app: &AppHandle, key: &str) -> Result<OpFlags, String> {
    register_with(app, key, Vec::new())
}

pub fn register_with(app: &AppHandle, key: &str, paths: Vec<String>) -> Result<OpFlags, String> {
    let state = app.state::<AppState>();
    let mut ops = state.ops.lock().map_err(|e| e.to_string())?;
    if ops.contains_key(key) {
        return Err("This operation is already running".to_string());
    }
    let flags = OpFlags { paths: Arc::new(paths), ..Default::default() };
    ops.insert(key.to_string(), flags.clone());
    drop(ops);
    crate::power::sync(app, true);
    Ok(flags)
}

/// Is any running operation reading or writing the drive with this letter?
pub fn drive_in_use(app: &AppHandle, letter: &str) -> bool {
    let Some(l) = letter.trim().chars().next() else { return false };
    app.try_state::<AppState>()
        .and_then(|s| {
            s.ops.lock().ok().map(|o| {
                o.values().any(|f| {
                    f.paths.iter().any(|p| {
                        crate::files::drive_root(std::path::Path::new(p)).to_string_lossy().chars().next().is_some_and(|c| c.eq_ignore_ascii_case(&l))
                    })
                })
            })
        })
        .unwrap_or(false)
}

pub fn set_paused(app: &AppHandle, key: &str, paused: bool) {
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(ops) = state.ops.lock() {
            if let Some(f) = ops.get(key) {
                f.pause.store(paused, Ordering::Relaxed);
            }
        }
    }
}

pub fn states(app: &AppHandle) -> Vec<OpState> {
    let Some(s) = app.try_state::<AppState>() else { return Vec::new() };
    let waiting: Vec<String> = s.questions.lock().map(|q| q.values().map(|(_, q)| q.op_id.clone()).collect()).unwrap_or_default();
    s.ops
        .lock()
        .ok()
        .map(|o| o.iter().map(|(k, f)| OpState { key: k.clone(), paused: f.pause.load(Ordering::Relaxed), waiting: waiting.contains(k) }).collect())
        .unwrap_or_default()
}

pub fn unregister(app: &AppHandle, key: &str) {
    let mut any = false;
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(mut ops) = state.ops.lock() {
            ops.remove(key);
            any = !ops.is_empty();
        }
    }
    crate::power::sync(app, any);
}

pub fn is_running(app: &AppHandle, key: &str) -> bool {
    app.try_state::<AppState>()
        .and_then(|s| s.ops.lock().ok().map(|o| o.contains_key(key)))
        .unwrap_or(false)
}

fn cancel_op(app: &AppHandle, key: &str) {
    cancel(app, key)
}

pub fn cancel(app: &AppHandle, key: &str) {
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(ops) = state.ops.lock() {
            if let Some(f) = ops.get(key) {
                f.cancel.store(true, Ordering::Relaxed);
                f.pause.store(false, Ordering::Relaxed);
            }
        }
    }
}

pub fn active(app: &AppHandle) -> Vec<String> {
    app.try_state::<AppState>()
        .and_then(|s| s.ops.lock().ok().map(|o| o.keys().cloned().collect()))
        .unwrap_or_default()
}

/// Recompute the plan from the catalog and tell the window.
pub fn rebuild_plan(app: &AppHandle) -> Option<PlanSummary> {
    let state = app.try_state::<AppState>()?;
    if let Err(e) = plan::rebuild(&state.db) {
        eprintln!("plan rebuild failed: {e}");
    }
    let summary = current_plan(app)?;
    let _ = app.emit("plan-updated", &summary);
    Some(summary)
}

pub fn current_plan(app: &AppHandle) -> Option<PlanSummary> {
    let state = app.try_state::<AppState>()?;
    let conn = state.db.conn().ok()?;
    let disks = locations::list_disks();
    let mut locs = db::list_locations(&conn).ok()?;
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    db::plan_summary(&conn, &locs).ok()
}

pub fn start_scan(app: &AppHandle, loc: Location, deep: bool) -> Result<String, String> {
    start_scan_mode(app, loc, scan::ScanMode::from_flags(deep, false))
}

pub fn start_scan_mode(app: &AppHandle, loc: Location, mode: scan::ScanMode) -> Result<String, String> {
    if !loc.online {
        return Err(format!("'{}' is offline. Plug it in and try again.", loc.name));
    }
    // A scan during an apply would prune the rows the apply just wrote and
    // have the planner propose the same copies again.
    if is_running(app, &format!("apply:{}", loc.id)) {
        return Err(format!("'{}' is receiving changes right now; the scan can run when that is done.", loc.name));
    }
    let key = format!("scan:{}", loc.id);
    let cancel = register_with(app, &key, vec![loc.root_path.clone()])?.cancel;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        // The plan is rebuilt (and a device's report sent) as soon as the
        // walk is written, through the sink; the rebuild here folds in the
        // checksums a deep scan added after that.
        scan::scan_location_mode(&db, &app2, &key2, &loc, mode, cancel.clone());
        unregister(&app2, &key2);
        if mode != scan::ScanMode::Quick {
            rebuild_plan(&app2);
        }
    });
    Ok(key)
}

pub fn start_apply(app: &AppHandle, vault: Location) -> Result<String, String> {
    if !vault.online {
        return Err(format!("'{}' is offline. Plug it in and try again.", vault.name));
    }
    if is_running(app, &format!("scan:{}", vault.id)) {
        return Err(format!("'{}' is being scanned; apply the changes when the scan is done.", vault.name));
    }
    let key = format!("apply:{}", vault.id);
    let flags = register_with(app, &key, vec![vault.root_path.clone()])?;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        let opts = crate::schedule::engine_options_db(&db);
        apply::apply(&db, &app2, &vault, flags.cancel, flags.pause, &opts);
        unregister(&app2, &key2);
        rebuild_plan(&app2);
    });
    Ok(key)
}

pub fn start_hash_candidates(app: &AppHandle) -> Result<String, String> {
    let key = "hash-candidates".to_string();
    let cancel = register(app, &key)?.cancel;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        scan::hash_candidates(&db, &app2, &key2, cancel);
        unregister(&app2, &key2);
        rebuild_plan(&app2);
    });
    Ok(key)
}

/// Refresh a vault's record, rebuild the plan, then ask Windows to eject it.
/// Safe disconnect: stop whatever the app itself still does on the drive,
/// optionally refresh its record with a quick scan, then eject it. The
/// eject is tried a few times: the scan's last file handle and the folder
/// watcher take a moment to close.
pub fn start_disconnect(app: &AppHandle, loc: Location, refresh: bool) -> Result<String, String> {
    if !loc.online {
        return Err(format!("'{}' is not connected.", loc.name));
    }
    let key = format!("disconnect:{}", loc.id);
    let cancel = register_with(app, &key, vec![loc.root_path.clone()])?.cancel;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        // A scan still running on the drive holds a file open; stop it and
        // wait until it has let go (a cancelled hash gives up within a chunk).
        let scan_key = format!("scan:{}", loc.id);
        if is_running(&app2, &scan_key) {
            cancel_op(&app2, &scan_key);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while is_running(&app2, &scan_key) && !cancel.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        }
        if refresh && !cancel.load(Ordering::Relaxed) {
            scan::scan_location(&db, &app2, &key2, &loc, false, cancel.clone());
            rebuild_plan(&app2);
        }
        let mount = locations::disk_for(std::path::Path::new(&loc.root_path), &locations::list_disks())
            .map(|d| d.mount_point.clone())
            .unwrap_or_else(|| loc.root_path.clone());
        let done = if refresh { "Record updated. " } else { "" };
        let (kind, message) = if cancel.load(Ordering::Relaxed) {
            ("eject_failed", "Disconnect cancelled".to_string())
        } else {
            // The folder watcher holds a handle on watched roles; Windows
            // refuses the eject while it is open.
            crate::watch::release(&loc.id);
            let mut result = locations::eject(&mount);
            for _ in 0..2 {
                if result.is_ok() || cancel.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(1500));
                result = locations::eject(&mount);
            }
            match result {
                Ok(()) => ("ejected", format!("{done}{} can be unplugged.", loc.name)),
                Err(e) => {
                    crate::watch::rewatch(&loc.id);
                    ("eject_failed", format!("{done}Windows did not eject {mount}: {e}. Close any Explorer window or program that has a file open on it, then use 'Safely remove hardware' in the taskbar."))
                }
            }
        };
        let _ = app2.emit(
            "drive-event",
            &DriveEvent {
                kind: kind.into(),
                mount_point: mount,
                disk: None,
                location: Some(loc.clone()),
                message: Some(message),
            },
        );
        unregister(&app2, &key2);
    });
    Ok(key)
}

/// Called when a registered location becomes reachable, and after a role
/// change while connected: the marker is brought up to date, the folders
/// for the role are checked, and roles that scan automatically are scanned.
pub fn on_attached(app: &AppHandle, loc: &Location) -> Option<LayoutReport> {
    let root = std::path::Path::new(&loc.root_path);
    crate::locations::refresh_marker(root, loc);
    // A location registered without a marker that now has one is identified
    // by the marker from here on.
    if !loc.has_marker && crate::locations::read_marker(root).as_deref() == Some(loc.id.as_str()) {
        if let Some(c) = app.try_state::<AppState>().and_then(|s| s.db.conn().ok()) {
            let _ = db::set_has_marker(&c, &loc.id, true);
        }
    }
    // Leftovers of a copy cut short (drive pulled, power lost).
    let leftovers = crate::trash::clean_temp(root);
    if leftovers > 0 {
        eprintln!("{}: removed {leftovers} interrupted copies (.vbtmp)", loc.name);
    }
    let report = match crate::roles::layout_for(&loc.kind, root) {
        Ok(r) => Some(r),
        Err(e) => {
            eprintln!("layout check failed for {}: {e}", loc.name);
            None
        }
    };
    let settings = app
        .try_state::<AppState>()
        .and_then(|s| s.db.conn().ok())
        .and_then(|c| crate::schedule::settings(&c).ok());
    if let Some(days) = settings.as_ref().map(|s| s.trash_keep_days).filter(|d| *d > 0) {
        match crate::trash::purge_older_than(root, days) {
            Ok(r) if r.purged > 0 => eprintln!("{}: purged {} files older than {days} days from the trash", loc.name, r.purged),
            Ok(_) => {}
            Err(e) => eprintln!("{}: trash purge failed: {e}", loc.name),
        }
    }
    if settings.as_ref().is_some_and(|s| s.pause_auto_scans) {
        return report;
    }
    if let Some(deep) = crate::roles::auto_scan(&loc.kind) {
        // A vault whose full verification is overdue gets it now, on the
        // schedule from Settings, instead of the usual deep scan.
        let verify = deep
            && settings.as_ref().is_some_and(|s| s.verify_months > 0)
            && app
                .try_state::<AppState>()
                .and_then(|s| s.db.conn().ok())
                .map(|c| crate::health::verify_due(&crate::health::evidence_for(&c, &loc, settings.as_ref().map(|s| s.verify_months).unwrap_or(0))))
                .unwrap_or(false);
        let _ = start_scan_mode(app, loc.clone(), scan::ScanMode::from_flags(deep, verify));
    }
    report
}

pub fn auto_scans_paused(app: &AppHandle) -> bool {
    app.try_state::<AppState>()
        .and_then(|s| s.db.conn().ok())
        .and_then(|c| crate::schedule::settings(&c).ok())
        .is_some_and(|s| s.pause_auto_scans)
}
