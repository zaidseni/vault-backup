//! Background coordinator: notices drives coming and going, enforces the
//! folder layout, starts the automatic scans, and watches every connected
//! "to Backup" folder so changes there turn into pending vault changes.

use crate::models::*;
use crate::{db, locations, ops, schedule, tray, AppState};
use anyhow::Result;
use notify::{RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

const POLL: Duration = Duration::from_secs(2);
const SETTLE: Duration = Duration::from_secs(6);
/// Passes between two looks at the routines' triggers (about half a minute).
const TRIGGER_TICKS: u64 = 15;

/// Requests from other threads to the watcher loop.
enum Cmd {
    /// Drop the folder watch on a location (before an eject) and reply when done.
    Release(String, mpsc::Sender<()>),
    /// Watch it again (the eject failed; the drive is still here).
    Rewatch(String),
    /// Look at the drives now instead of at the next pass.
    Look,
}

static CMDS: std::sync::Mutex<Option<mpsc::Sender<Cmd>>> = std::sync::Mutex::new(None);

fn send(cmd: Cmd) -> bool {
    CMDS.lock().ok().and_then(|g| g.as_ref().map(|tx| tx.send(cmd).is_ok())).unwrap_or(false)
}

/// Close the folder watch on `location_id` so Windows can eject the drive.
/// Waits (briefly) until the watcher has let go.
pub fn release(location_id: &str) {
    let (ack_tx, ack_rx) = mpsc::channel::<()>();
    if send(Cmd::Release(location_id.to_string(), ack_tx)) {
        let _ = ack_rx.recv_timeout(Duration::from_secs(8));
    }
}

/// Undo `release` after a failed eject.
pub fn rewatch(location_id: &str) {
    send(Cmd::Rewatch(location_id.to_string()));
}

/// A drive was just ejected (or not): notice it at once.
pub fn look() {
    send(Cmd::Look);
}

pub fn start(app: AppHandle) {
    std::thread::spawn(move || {
        // Give the window time to register its event listeners.
        std::thread::sleep(Duration::from_secs(3));
        if let Err(e) = run(app) {
            eprintln!("drive watcher stopped: {e}");
        }
    });
}

pub fn is_system_drive(mount: &str) -> bool {
    let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    mount.trim_end_matches(['\\', '/']).eq_ignore_ascii_case(sys.trim_end_matches(['\\', '/']))
}

/// A drive that carries a marker from an earlier catalog (for example after
/// the catalog had to be reset) is registered again without asking.
fn adopt_from_marker(state: &AppState, locs: &[Location], mount: &str) -> bool {
    let candidates = [PathBuf::from(mount), Path::new(mount).join(crate::layout::TO_BACKUP)];
    for root in candidates {
        let Some(marker) = locations::read_marker_full(&root) else { continue };
        if locs.iter().any(|l| l.id == marker.id) {
            return false;
        }
        let kind = crate::roles::normalise(marker.kind.as_deref().unwrap_or("vault")).to_string();
        let loc = Location {
            id: marker.id.clone(),
            name: marker.name.clone(),
            kind,
            root_path: root.to_string_lossy().to_string(),
            created_at: marker.created_at.clone(),
            ..Default::default()
        };
        if let Ok(conn) = state.db.conn() {
            if db::insert_location(&conn, &loc).is_ok() {
                eprintln!("re-adopted {} from its marker at {}", loc.name, loc.root_path);
                return true;
            }
        }
    }
    false
}

fn run(app: AppHandle) -> Result<()> {
    let (tx, rx) = mpsc::channel::<PathBuf>();
    let mut watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
        if let Ok(ev) = res {
            for p in ev.paths {
                let _ = tx.send(p);
            }
        }
    })?;
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    if let Ok(mut g) = CMDS.lock() {
        *g = Some(cmd_tx);
    }
    let mut known_mounts: HashSet<String> = HashSet::new();
    let mut online: HashSet<String> = HashSet::new();
    let mut watched: HashMap<String, PathBuf> = HashMap::new();
    // Locations whose watch was released for an eject; not re-watched until told.
    let mut released: HashSet<String> = HashSet::new();
    let mut dirty: HashMap<String, Instant> = HashMap::new();
    let mut prompted: HashSet<String> = HashSet::new();
    let mut second_look: HashSet<String> = HashSet::new();
    let mut first = true;
    let mut ticks: u64 = 0;
    let mut corruption_reported = false;
    let mut next: Option<Cmd> = None;

    loop {
        // Catalog health check every ~2 hours (startup already checked once);
        // a quick_check over a large catalog is not free.
        if ticks > 0 && ticks % 3600 == 0 && !corruption_reported {
            let state = app.state::<AppState>();
            // Only real corruption is reported: a busy catalog must never
            // lead the user to reset a sound one.
            if let Err(db::Health::Corrupt(detail)) = state.db.health() {
                corruption_reported = true;
                let _ = app.emit(
                    "drive-event",
                    &DriveEvent {
                        kind: "catalog_corrupt".into(),
                        mount_point: String::new(),
                        disk: None,
                        location: None,
                        message: Some(format!("The catalog database failed its integrity check ({detail}). Reset it to start a fresh record; your drives are re-registered from their marker files and rescanned.")),
                    },
                );
            }
        }
        ticks += 1;

        // The backup calendar: shortly after startup (once the window
        // listens) and then once an hour.
        if ticks == 5 || ticks % 1800 == 0 {
            if let Err(e) = check_schedule(&app) {
                eprintln!("schedule check failed: {e}");
            }
        }

        while let Ok(p) = rx.try_recv() {
            if let Some((id, _)) = watched.iter().find(|(_, root)| p.starts_with(root)) {
                dirty.insert(id.clone(), Instant::now());
            }
        }
        for cmd in next.take().into_iter().chain(cmd_rx.try_iter()) {
            match cmd {
                Cmd::Release(id, ack) => {
                    if let Some(root) = watched.remove(&id) {
                        let _ = watcher.unwatch(&root);
                    }
                    dirty.remove(&id);
                    released.insert(id);
                    let _ = ack.send(());
                }
                Cmd::Rewatch(id) => {
                    released.remove(&id);
                }
                Cmd::Look => {}
            }
        }
        // While Windows is asked to eject a drive nothing here touches one:
        // reading a marker could block it, and a drive that blinks away and
        // back after a refusal would be taken for a new one and scanned.
        if crate::eject::active() {
            next = cmd_rx.recv_timeout(Duration::from_millis(200)).ok();
            continue;
        }

        let mut disks = locations::list_disks();
        let mounts: HashSet<String> = disks.iter().map(|d| d.mount_point.clone()).collect();
        if mounts != known_mounts {
            // A drive came or went: ask Windows again which physical disks
            // are behind the letters (serials, health flag).
            crate::health::invalidate();
            disks = locations::list_disks();
        }
        let state = app.state::<AppState>();
        // A busy catalog must not end drive detection for the session.
        let (conn, mut locs) = match state.db.conn().and_then(|c| db::list_locations(&c).map(|l| (c, l))) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("watcher: catalog busy, retrying: {e}");
                std::thread::sleep(POLL);
                continue;
            }
        };
        for l in locs.iter_mut() {
            if locations::resolve(l, &disks) {
                let _ = db::update_location_meta(&conn, l);
            }
        }
        drop(conn);

        // Drives that just appeared and are not registered. One that is not
        // known at first sight gets a second look before the owner is asked:
        // Windows shows the letter before the files can be read.
        let again = std::mem::take(&mut second_look);
        for m in mounts.iter().filter(|m| !known_mounts.contains(*m) || again.contains(*m)) {
            let disk = disks.iter().find(|d| &d.mount_point == m).cloned();
            if adopt_from_marker(&state, &locs, m) {
                // Registered in an earlier catalog: picked up on the next pass.
                continue;
            }
            let registered = locs.iter().any(|l| l.online && Path::new(&l.root_path).starts_with(m));
            let removable = disk.as_ref().map(|d| d.removable).unwrap_or(false);
            if registered || is_system_drive(m) || (first && !removable) {
                continue;
            }
            if !again.contains(m) {
                second_look.insert(m.clone());
                continue;
            }
            // Formatted by the app itself, which knows whose it is.
            if state.db.conn().and_then(|c| crate::reformat::open_jobs(&c)).is_ok_and(|j| j.iter().any(|j| matches!(j.state.as_str(), "formatting" | "back") && j.root.eq_ignore_ascii_case(m))) {
                continue;
            }
            if prompted.insert(m.clone()) {
                // The same physical disk as a registered drive, but no marker
                // and (usually) a new volume serial: it was formatted. Offer
                // the old record back instead of a blank registration.
                if let Some(old) = locations::formatted_match(&locs, m, &disks) {
                    let _ = app.emit(
                        "drive-event",
                        &DriveEvent { kind: "formatted".into(), mount_point: m.clone(), disk, location: Some(old.clone()), message: None },
                    );
                    continue;
                }
                let _ = app.emit(
                    "drive-event",
                    &DriveEvent { kind: "unknown".into(), mount_point: m.clone(), disk, location: None, message: None },
                );
            }
        }
        for m in known_mounts.difference(&mounts) {
            prompted.remove(m);
        }

        // Registered locations going online or offline.
        let mut plan_dirty = false;
        for l in &locs {
            let was = online.contains(&l.id);
            if l.online && !was {
                plan_dirty = true;
                online.insert(l.id.clone());
                crate::triggers::forget_attempts();
                crate::fresh::forget(&l.id);
                let report = ops::on_attached(&app, l, Some(std::time::SystemTime::now()));
                if crate::roles::is_watched(&l.kind) {
                    let root = PathBuf::from(&l.root_path);
                    if watcher.watch(&root, RecursiveMode::Recursive).is_ok() {
                        watched.insert(l.id.clone(), root);
                    }
                }
                let message = report.map(|r| {
                    let mut parts = Vec::new();
                    if !r.created.is_empty() {
                        parts.push(format!("created {}", r.created.join(", ")));
                    }
                    if !r.moved.is_empty() {
                        parts.push(format!("moved {} item(s) into Unprocessed", r.moved.len()));
                    }
                    parts.join("; ")
                });
                let _ = app.emit(
                    "drive-event",
                    &DriveEvent {
                        kind: "attached".into(),
                        mount_point: l.root_path.clone(),
                        disk: locations::disk_for(Path::new(&l.root_path), &disks).cloned(),
                        location: Some(l.clone()),
                        message: message.filter(|m| !m.is_empty()),
                    },
                );
            } else if l.online && was && !released.contains(&l.id) && crate::roles::is_watched(&l.kind) && !watched.contains_key(&l.id) {
                // Watch again after a failed eject (or a role change to a watched role).
                let root = PathBuf::from(&l.root_path);
                if watcher.watch(&root, RecursiveMode::Recursive).is_ok() {
                    watched.insert(l.id.clone(), root);
                }
            } else if !l.online && was {
                plan_dirty = true;
                online.remove(&l.id);
                crate::fresh::forget(&l.id);
                crate::ready::left(&app, &l.id);
                dirty.remove(&l.id);
                released.remove(&l.id);
                if let Some(root) = watched.remove(&l.id) {
                    let _ = watcher.unwatch(&root);
                }
                let _ = app.emit(
                    "drive-event",
                    &DriveEvent { kind: "detached".into(), mount_point: l.root_path.clone(), disk: None, location: Some(l.clone()), message: None },
                );
            }
        }

        // Folders that changed and have been quiet for a moment get rescanned.
        let due: Vec<String> = dirty
            .iter()
            .filter(|(_, t)| t.elapsed() > SETTLE)
            .map(|(k, _)| k.clone())
            .collect();
        if !due.is_empty() && ops::auto_scans_paused(&app) {
            for id in &due {
                dirty.remove(id);
            }
        }
        for id in due {
            // Already scanning, or receiving changes: look again later.
            if ops::is_running(&app, &format!("scan:{id}")) || ops::is_running(&app, &format!("apply:{id}")) {
                continue;
            }
            dirty.remove(&id);
            if let Some(l) = locs.iter().find(|l| l.id == id) {
                let _ = crate::finish::as_upkeep(|| ops::start_scan(&app, l.clone(), false));
            }
        }

        if plan_dirty {
            // Online state changes what the planner proposes (direct copies
            // while the staging drive is away, suggested vaults).
            ops::rebuild_plan(&app);
            tray::sync_drives(&app, &locs);
        }
        crate::ready::run_queue(&app, &locs);
        // Routines whose moment has come, and released work whose drives are
        // connected and free.
        if plan_dirty || ticks % TRIGGER_TICKS == 0 {
            if let Err(e) = crate::triggers::tick(&app, &locs) {
                eprintln!("routine triggers: {e}");
            }
        }
        known_mounts = mounts;
        first = false;
        // Commands are answered at once: an eject waits for `Release`.
        next = cmd_rx.recv_timeout(POLL).ok();
    }
}

/// On a backup day (or within the week after one the machine missed) work
/// out which drives should meet, tell the window and, if allowed, Windows.
fn check_schedule(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let conn = state.db.conn()?;
    let settings = schedule::settings(&conn)?;
    let today = schedule::today();
    if !schedule::reminder_due(today, &settings.recommend_weeks, settings.last_recommended.as_deref()) {
        return Ok(());
    }
    let disks = locations::list_disks();
    let mut locs = db::list_locations(&conn)?;
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    let rec = schedule::recommendation(&conn, &locs, today, &settings.recommend_weeks)?;
    schedule::mark_recommended(&conn)?;
    drop(conn);
    let _ = app.emit("recommendation", &rec);
    if settings.notifications {
        let body = if rec.targets.is_empty() {
            "Backup day: nothing is waiting. Every file the app knows about is on a vault.".to_string()
        } else {
            let lines: Vec<String> = rec
                .targets
                .iter()
                .take(3)
                .map(|t| {
                    let with: Vec<&str> = t.sources.iter().map(|s| s.name.as_str()).take(3).collect();
                    if with.is_empty() {
                        format!("Connect {} ({} changes)", t.name, t.pending + t.approved)
                    } else {
                        format!("Connect {} together with {} ({} changes)", t.name, with.join(", "), t.pending + t.approved)
                    }
                })
                .collect();
            lines.join("\n")
        };
        tray::notify(app, "Backup day", &body);
    }
    Ok(())
}
