//! Long-running operations: one background thread each, registered under a
//! key so the UI can see what runs and cancel it. Every operation that
//! changes the catalog finishes by rebuilding the plan.

use crate::models::*;
use crate::{apply, db, locations, plan, scan, AppState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager};

pub fn register(app: &AppHandle, key: &str) -> Result<Arc<AtomicBool>, String> {
    let state = app.state::<AppState>();
    let mut ops = state.ops.lock().map_err(|e| e.to_string())?;
    if ops.contains_key(key) {
        return Err("This operation is already running".to_string());
    }
    let cancel = Arc::new(AtomicBool::new(false));
    ops.insert(key.to_string(), cancel.clone());
    Ok(cancel)
}

pub fn unregister(app: &AppHandle, key: &str) {
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(mut ops) = state.ops.lock() {
            ops.remove(key);
        }
    }
}

pub fn is_running(app: &AppHandle, key: &str) -> bool {
    app.try_state::<AppState>()
        .and_then(|s| s.ops.lock().ok().map(|o| o.contains_key(key)))
        .unwrap_or(false)
}

pub fn cancel(app: &AppHandle, key: &str) {
    if let Some(state) = app.try_state::<AppState>() {
        if let Ok(ops) = state.ops.lock() {
            if let Some(c) = ops.get(key) {
                c.store(true, Ordering::Relaxed);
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
    if !loc.online {
        return Err(format!("'{}' is offline. Plug it in and try again.", loc.name));
    }
    let key = format!("scan:{}", loc.id);
    let cancel = register(app, &key)?;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        scan::scan_location(&db, &app2, &key2, &loc, deep, cancel);
        unregister(&app2, &key2);
        rebuild_plan(&app2);
    });
    Ok(key)
}

pub fn start_apply(app: &AppHandle, vault: Location) -> Result<String, String> {
    if !vault.online {
        return Err(format!("'{}' is offline. Plug it in and try again.", vault.name));
    }
    let key = format!("apply:{}", vault.id);
    let cancel = register(app, &key)?;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        apply::apply(&db, &app2, &vault, cancel);
        unregister(&app2, &key2);
        rebuild_plan(&app2);
    });
    Ok(key)
}

pub fn start_hash_candidates(app: &AppHandle) -> Result<String, String> {
    let key = "hash-candidates".to_string();
    let cancel = register(app, &key)?;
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
pub fn start_disconnect(app: &AppHandle, loc: Location) -> Result<String, String> {
    if !loc.online {
        return Err(format!("'{}' is not connected.", loc.name));
    }
    let key = format!("disconnect:{}", loc.id);
    let cancel = register(app, &key)?;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        if !is_running(&app2, &format!("scan:{}", loc.id)) {
            scan::scan_location(&db, &app2, &key2, &loc, false, cancel.clone());
        }
        rebuild_plan(&app2);
        let mount = locations::disk_for(std::path::Path::new(&loc.root_path), &locations::list_disks())
            .map(|d| d.mount_point.clone())
            .unwrap_or_else(|| loc.root_path.clone());
        let (kind, message) = if cancel.load(Ordering::Relaxed) {
            ("eject_failed", "Disconnect cancelled".to_string())
        } else {
            match locations::eject(&mount) {
                Ok(()) => ("ejected", format!("Record updated. {} can be unplugged.", loc.name)),
                Err(e) => ("eject_failed", format!("Record updated, but Windows did not eject {mount}: {e}. Use 'Safely remove hardware' in the taskbar.")),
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
    let report = match crate::roles::layout_for(&loc.kind, root) {
        Ok(r) => Some(r),
        Err(e) => {
            eprintln!("layout check failed for {}: {e}", loc.name);
            None
        }
    };
    if let Some(deep) = crate::roles::auto_scan(&loc.kind) {
        let _ = start_scan(app, loc.clone(), deep);
    }
    report
}
