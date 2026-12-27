//! Long-running operations: one background thread each, registered under a
//! key so the UI can see what runs and cancel it. Every operation that
//! changes the catalog finishes by rebuilding the plan.

use crate::models::*;
use crate::{apply, db, eject, locations, plan, scan, AppState};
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

/// Held from the last look at the files until the drive is formatted: every
/// other operation on these drives is refused.
const WIPE: &str = "wipe:";
const FORMATTING: &str = "A drive is being formatted; try again in a moment";
const AWAY: &str = "The files of this drive are on another one while it is formatted; finish that first";

/// Given back when dropped.
pub struct Alone {
    app: AppHandle,
    key: String,
}

impl Drop for Alone {
    fn drop(&mut self) {
        unregister(&self.app, &self.key);
    }
}

/// Have these drives for the format `id` alone: nothing new starts on them
/// from now on, and what runs is waited for. `None` when stopped.
pub fn alone(app: &AppHandle, id: &str, paths: Vec<String>, cancel: &AtomicBool, wait: &mut dyn FnMut()) -> Result<Option<Alone>, String> {
    let key = format!("{WIPE}{id}");
    let flags = OpFlags { paths: Arc::new(paths), ..Default::default() };
    let mine = letters_of(&flags);
    {
        let state = app.state::<AppState>();
        let mut ops = state.ops.lock().map_err(|e| e.to_string())?;
        if ops.iter().any(|(k, f)| k.starts_with("disconnect:") && letters_of(f).iter().any(|l| mine.contains(l))) {
            return Err("The drive is being ejected".to_string());
        }
        if ops.iter().any(|(k, f)| k.starts_with(WIPE) && letters_of(f).iter().any(|l| mine.contains(l))) {
            return Err(FORMATTING.to_string());
        }
        ops.insert(key.clone(), flags);
    }
    let alone = Alone { app: app.clone(), key: key.clone() };
    let own = format!("format:{id}");
    while ops_on(app, &mine).iter().any(|k| *k != own && *k != key) {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        wait();
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(Some(alone))
}

/// For the commands that change files at once, without an operation.
pub fn may_change(app: &AppHandle, path: &std::path::Path) -> Result<(), String> {
    if crate::reformat::files_are_away(path) {
        return Err(AWAY.to_string());
    }
    if crate::reformat::is_held(path) {
        return Err("Files wait here for their drive to be formatted; they go back by themselves".to_string());
    }
    let letter = path.to_string_lossy().chars().next().map(|c| c.to_ascii_uppercase());
    let wiping = app.state::<AppState>().ops.lock().map(|o| o.iter().any(|(k, f)| k.starts_with(WIPE) && letter.is_some_and(|l| letters_of(f).contains(&l)))).unwrap_or(true);
    if wiping { Err(FORMATTING.to_string()) } else { Ok(()) }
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
    // Nothing new starts on a drive that is being ejected.
    let mine = letters_of(&flags);
    let taken = |kind: &str| ops.iter().any(|(k, f)| k.starts_with(kind) && (key == "hash-candidates" || letters_of(f).iter().any(|l| mine.contains(l))));
    if taken("disconnect:") {
        return Err("The drive is being ejected".to_string());
    }
    if taken(WIPE) {
        return Err(FORMATTING.to_string());
    }
    // A drive that waits for its files would be recorded as empty.
    if !key.starts_with("format:") && flags.paths.iter().any(|p| crate::reformat::files_are_away(std::path::Path::new(p))) {
        return Err(AWAY.to_string());
    }
    ops.insert(key.to_string(), flags.clone());
    drop(ops);
    crate::finish::worked();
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
    let mut out: Vec<OpState> = s.ops
        .lock()
        .ok()
        .map(|o| o.iter().filter(|(k, _)| !k.starts_with(WIPE)).map(|(k, f)| OpState { key: k.clone(), paused: f.pause.load(Ordering::Relaxed), waiting: waiting.contains(k), after: Vec::new() }).collect())
        .unwrap_or_default();
    for (target, after) in crate::ready::waiting() {
        let key = format!("apply:{target}");
        if !out.iter().any(|o| o.key == key) {
            out.push(OpState { key, paused: false, waiting: false, after });
        }
    }
    out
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
    if let Some(target) = key.strip_prefix("apply:") {
        crate::ready::withdraw(target);
    }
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

/// Is anything running that was not told to stop? Ejects are left out.
pub fn working(app: &AppHandle) -> bool {
    app.try_state::<AppState>()
        .and_then(|s| s.ops.lock().ok().map(|o| o.iter().any(|(k, f)| !k.starts_with("disconnect:") && !f.cancel.load(Ordering::Relaxed))))
        .unwrap_or(false)
}

/// Recompute the plan from the catalog and tell the window.
pub fn rebuild_plan(app: &AppHandle) -> Option<PlanSummary> {
    let _busy = crate::finish::Busy::hold();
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
    let mode = scan::ScanMode::for_kind(&loc.kind, deep, false);
    start_scan_mode(app, loc, mode)
}

pub fn start_scan_mode(app: &AppHandle, loc: Location, mode: scan::ScanMode) -> Result<String, String> {
    scan_then(app, loc, mode, None, None, |_| {})
}

/// The owner says that what the last scan missed is gone on purpose: scan
/// again and, if the same files are missing, forget them.
pub fn start_scan_agreed(app: &AppHandle, loc: Location, stamp: String) -> Result<String, String> {
    let mode = scan::ScanMode::for_kind(&loc.kind, false, false);
    scan_then(app, loc, mode, None, Some(stamp), |_| {})
}

/// The folders for the role, and on a device everything else into
/// `Unprocessed`. What was planned for it is planned anew.
pub fn lay_out(app: &AppHandle, loc: &Location) -> anyhow::Result<LayoutReport> {
    let r = crate::roles::layout_for(&loc.kind, std::path::Path::new(&loc.root_path))?;
    if !r.moved.is_empty() {
        let conn = app.state::<AppState>().db.conn()?;
        for name in &r.moved {
            db::forget_moved(&conn, &loc.id, name)?;
        }
    }
    Ok(r)
}

/// Does a device need a scan because its files were sorted? Yes when `moved`
/// says so now, and when an earlier sorting was never followed by a whole
/// scan: the record still has things outside the standard folders that are
/// not there any more, and the plan would ask about files nobody can find.
pub fn sorting_unlisted(c: &rusqlite::Connection, loc: &Location, moved: &[String]) -> bool {
    let root = std::path::Path::new(&loc.root_path);
    loc.kind == crate::roles::DEVICE
        && (!moved.is_empty()
            || db::top_names(c, &loc.id).unwrap_or_default().iter().any(|n| !crate::layout::is_standard(n) && matches!(root.join(n).try_exists(), Ok(false))))
}

/// Files put into "to Backup" since the drive came are sorted before they
/// are listed, not only when it connects. Never under a copy that reads them;
/// a folder that is still being filled is in use, and stays for the next scan.
fn sort_strays(app: &AppHandle, loc: &Location, own: &str) {
    let mine = letters_of(&OpFlags { paths: Arc::new(vec![loc.root_path.clone()]), ..Default::default() });
    if loc.kind != crate::roles::DEVICE || ops_on(app, &mine).iter().any(|k| k != own) || !std::path::Path::new(&loc.root_path).is_dir() {
        return;
    }
    match lay_out(app, loc) {
        Ok(r) if !r.moved.is_empty() => {
            let n = r.moved.len();
            let _ = app.emit("rule-run", format!("{}: {n} {} outside the standard folders moved into Unprocessed.", loc.name, if n == 1 { "thing" } else { "things" }));
        }
        Ok(_) => {}
        Err(e) => eprintln!("layout check failed for {}: {e}", loc.name),
    }
}

/// Scans in the background. `connected` is given for a drive that just came
/// (see `scan::scan_tidying`); `after` runs on the same thread when the scan
/// ends, unless it was stopped.
fn scan_then(app: &AppHandle, loc: Location, mode: scan::ScanMode, connected: Option<std::time::SystemTime>, agreed: Option<String>, after: impl FnOnce(&Location) + Send + 'static) -> Result<String, String> {
    if !loc.online {
        return Err(format!("'{}' is offline. Plug it in and try again.", loc.name));
    }
    // A scan during an apply would prune the rows the apply just wrote and
    // have the planner propose the same copies again.
    if is_running(app, &format!("apply:{}", loc.id)) {
        return Err(format!("'{}' is receiving changes right now; the scan can run when that is done.", loc.name));
    }
    let key = format!("scan:{}", loc.id);
    let OpFlags { cancel, pause, .. } = register_with(app, &key, vec![loc.root_path.clone()])?;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        sort_strays(&app2, &loc, &key2);
        // The plan is rebuilt (and a device's report sent) as soon as the
        // walk is written, through the sink; the rebuild here folds in the
        // checksums a deep scan added after that.
        scan::scan_tidying(&db, &app2, &key2, &loc, mode, connected, agreed.as_deref(), cancel.clone(), pause);
        if !cancel.load(Ordering::Relaxed) {
            after(&loc);
        } else {
            crate::ready::scan_stopped(&loc.id);
        }
        unregister(&app2, &key2);
        crate::ready::listed(&app2, &loc.id);
        if mode != scan::ScanMode::Quick {
            rebuild_plan(&app2);
        }
    });
    Ok(key)
}

/// Carry out what is approved for a drive; drives not scanned since they
/// came are scanned first.
pub fn start_apply(app: &AppHandle, vault: Location) -> Result<String, String> {
    crate::ready::start(app, vault)
}

/// `only`: a routine starts its own changes, nothing else.
pub fn start_apply_now(app: &AppHandle, vault: Location, only: Option<Vec<i64>>) -> Result<String, String> {
    if !vault.online {
        return Err(format!("'{}' is offline. Plug it in and try again.", vault.name));
    }
    if crate::ready::walking(app, &vault.id) {
        return Err(format!("'{}' is being scanned; apply the changes when the scan is done.", vault.name));
    }
    let key = format!("apply:{}", vault.id);
    let flags = register_with(app, &key, vec![vault.root_path.clone()])?;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        let opts = crate::schedule::engine_options_db(&db);
        apply::apply_only(&db, &app2, &vault, only.as_deref(), flags.cancel.clone(), flags.pause, &opts);
        let _busy = crate::finish::Busy::hold();
        // Copies made on the drive chosen for them: the old ones follow.
        let follow = db.conn().and_then(|c| crate::keep_on::arrived(&c)).unwrap_or_default();
        unregister(&app2, &key2);
        rebuild_plan(&app2);
        if !follow.is_empty() && !flags.cancel.load(Ordering::Relaxed) {
            erase_old_copies(&app2, &follow);
        }
    });
    Ok(key)
}

/// The second half of "keep it on another drive", which the owner started
/// with the copy. Drives that are not here keep theirs, approved, for later.
fn erase_old_copies(app: &AppHandle, ids: &[i64]) {
    let Some(conn) = app.try_state::<AppState>().and_then(|s| s.db.conn().ok()) else { return };
    let Ok(locs) = crate::rules::resolved_locations(&conn) else { return };
    for l in locs.iter().filter(|l| l.online && l.checked) {
        let on: Vec<i64> = ids.iter().copied().filter(|id| matches!(db::get_action(&conn, *id), Ok(Some(a)) if a.target_location_id == l.id && a.status == "approved")).collect();
        if !on.is_empty() {
            if let Err(e) = start_apply_now(app, l.clone(), Some(on)) {
                eprintln!("{}: the old copies stay for now: {e}", l.name);
            }
        }
    }
}

pub fn start_hash_candidates(app: &AppHandle) -> Result<String, String> {
    let key = "hash-candidates".to_string();
    let OpFlags { cancel, pause, .. } = register(app, &key)?;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let db = app2.state::<AppState>().db.clone();
        scan::hash_candidates(&db, &app2, &key2, cancel, pause);
        unregister(&app2, &key2);
        rebuild_plan(&app2);
    });
    Ok(key)
}

/// Letters of the drives an operation touches.
fn letters_of(flags: &OpFlags) -> Vec<char> {
    flags.paths.iter().filter_map(|p| p.chars().next()).filter(|c| c.is_ascii_alphabetic()).map(|c| c.to_ascii_uppercase()).collect()
}

/// Running operations that touch any of these drives, ejects left out.
/// Checksums of duplicate candidates read whatever is connected.
fn ops_on(app: &AppHandle, letters: &[char]) -> Vec<String> {
    app.try_state::<AppState>()
        .and_then(|s| s.ops.lock().ok().map(|o| o.iter().filter(|(k, f)| !k.starts_with("disconnect:") && (*k == "hash-candidates" || letters_of(f).iter().any(|l| letters.contains(l)))).map(|(k, _)| k.clone()).collect()))
        .unwrap_or_default()
}

/// An operation that writes files; the rest only read and are stopped freely.
fn writes(key: &str) -> bool {
    ["apply:", "job:", "files:", "format:"].iter().any(|p| key.starts_with(p))
}

/// Safe disconnect. What Windows ejects is a device, which may carry several
/// drives (a two-disk dock), so everything here is about all of them: new
/// work on them is refused from this moment (`register_with`), the app's own
/// work is stopped or, for copies when asked, finished, the folder watches
/// are closed, and then Windows is asked until it agrees.
///
/// `writing` says what to do with a copy that is running: "stop" it between
/// two blocks (its temporary file is removed, and the change stays approved
/// for next time), "wait" for it, or "ask", which starts nothing and answers
/// with what is running.
pub fn start_disconnect(app: &AppHandle, loc: Location, refresh: bool, writing: &str) -> Result<DisconnectStart, String> {
    if !loc.online {
        return Err(format!("'{}' is not connected.", loc.name));
    }
    let unit = eject::unit_for(&loc.root_path).map_err(|e| e.to_string())?;
    let on_unit = |l: &Location| l.root_path.chars().next().is_some_and(|c| unit.letters.contains(&c.to_ascii_uppercase()));
    let mut locs = vec![loc.clone()];
    {
        let state = app.state::<AppState>();
        let conn = state.db.conn().map_err(|e| e.to_string())?;
        let disks = locations::list_disks();
        for mut l in db::list_locations(&conn).map_err(|e| e.to_string())? {
            locations::resolve(&mut l, &disks);
            if l.online && l.id != loc.id && on_unit(&l) {
                locs.push(l);
            }
        }
    }
    let mut drives: Vec<String> = locs.iter().map(|l| l.name.clone()).collect();
    for c in &unit.letters {
        if !locs.iter().any(|l| l.root_path.to_ascii_uppercase().starts_with(*c)) {
            drives.push(format!("{c}:"));
        }
    }
    let writers: Vec<String> = ops_on(app, &unit.letters).into_iter().filter(|k| writes(k)).collect();
    if writing == "ask" && !writers.is_empty() {
        return Ok(DisconnectStart { started: false, drives, writing: writers.len() });
    }
    let wait = writing == "wait";

    // Claim every drive of the device in one step.
    let keys: Vec<String> = locs.iter().map(|l| format!("disconnect:{}", l.id)).collect();
    let flags = OpFlags { paths: Arc::new(unit.letters.iter().map(|c| format!("{c}:\\")).collect()), ..Default::default() };
    {
        let state = app.state::<AppState>();
        let mut ops = state.ops.lock().map_err(|e| e.to_string())?;
        if ops.iter().any(|(k, f)| k.starts_with("disconnect:") && letters_of(f).iter().any(|l| unit.letters.contains(l))) {
            return Err(format!("{} is already being ejected.", eject::join(&drives)));
        }
        if ops.iter().any(|(k, f)| k.starts_with(WIPE) && letters_of(f).iter().any(|l| unit.letters.contains(l))) {
            return Err(FORMATTING.to_string());
        }
        for k in &keys {
            ops.insert(k.clone(), flags.clone());
        }
    }
    crate::power::sync(app, true);

    let answer = DisconnectStart { started: true, drives: drives.clone(), writing: writers.len() };
    let app2 = app.clone();
    std::thread::spawn(move || {
        let cancel = flags.cancel.clone();
        let say = |phase: &str, message: String, blockers: &[eject::Blocker]| {
            let _ = app2.emit("eject-progress", &EjectProgress { location_id: loc.id.clone(), phase: phase.into(), message, drives: drives.clone(), blockers: blockers.to_vec() });
        };
        // 1. The app's own work.
        let busy = ops_on(&app2, &unit.letters);
        for k in busy.iter().filter(|k| !(wait && writes(k))) {
            cancel_op(&app2, k);
        }
        let copying = wait && busy.iter().any(|k| writes(k));
        say(if copying { "waiting" } else { "stopping" }, if copying { "Finishing the copy first".into() } else { "Stopping the app's own work".into() }, &[]);
        let mut limit = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let left = ops_on(&app2, &unit.letters);
            if left.is_empty() || cancel.load(Ordering::Relaxed) {
                break;
            }
            if wait && left.iter().any(|k| writes(k)) {
                limit = std::time::Instant::now() + std::time::Duration::from_secs(60);
            } else if std::time::Instant::now() > limit {
                break; // still holding a file: Windows will refuse, and say so
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // 2. The record, when asked.
        if refresh && !cancel.load(Ordering::Relaxed) && !crate::reformat::files_are_away(std::path::Path::new(&loc.root_path)) {
            say("refreshing", format!("Updating the record of {}", loc.name), &[]);
            let db = app2.state::<AppState>().db.clone();
            scan::scan_location(&db, &app2, &keys[0], &loc, false, cancel.clone());
            rebuild_plan(&app2);
        }
        // 3. The folder watches, then Windows.
        let result = if cancel.load(Ordering::Relaxed) {
            Ok(false)
        } else {
            say("ejecting", "Asking Windows to let go".into(), &[]);
            for l in &locs {
                crate::watch::release(&l.id);
            }
            let _quiet = eject::Quiet::begin();
            eject::keep_asking(|| eject::ask(&unit), &cancel, eject::KEEP_TRYING, |b| {
                let who = if b.is_empty() { "Windows".to_string() } else { eject::names(b) };
                let message = if b.iter().all(|x| x.passing) { format!("Waiting for {who} to finish with it") } else { format!("{who} has it open. It ejects as soon as that is closed.") };
                say("blocked", message, b);
            })
        };
        if !matches!(result, Ok(true)) {
            for l in &locs {
                crate::watch::rewatch(&l.id);
            }
        }
        for k in &keys {
            unregister(&app2, k);
        }
        crate::watch::look();
        let all = eject::join(&drives);
        match result {
            Ok(true) => {
                let message = format!("{all} can be unplugged now.");
                notify_unseen(&app2, "Safe to unplug", &message);
                say("ejected", message.clone(), &[]);
                let _ = app2.emit("drive-event", &DriveEvent { kind: "ejected".into(), mount_point: loc.root_path.clone(), disk: None, location: Some(loc.clone()), message: Some(message) });
            }
            Ok(false) => say("cancelled", format!("{all} stays connected."), &[]),
            Err((why, blockers)) => {
                notify_unseen(&app2, "Do not unplug yet", &format!("{all} could not be ejected. {why}"));
                say("failed", why, &blockers);
            }
        }
    });
    Ok(answer)
}

/// A Windows notification, when nobody is looking at the window.
pub fn notify_unseen(app: &AppHandle, title: &str, body: &str) {
    if !app.get_webview_window("main").is_some_and(|w| w.is_focused().unwrap_or(false)) {
        crate::tray::notify(app, title, body);
    }
}

/// Called when a registered location becomes reachable, and after a role
/// change while connected: the marker is brought up to date, the folders
/// for the role are checked, and roles that scan automatically are scanned.
/// `connected` is when the drive came, and `None` for one that was already
/// here: only then is an unfinished copy on it sure to be a leftover.
pub fn on_attached(app: &AppHandle, loc: &Location, connected: Option<std::time::SystemTime>) -> Option<LayoutReport> {
    // This computer is always here. Nothing is written, sorted or cleaned in
    // the owner's folders; they are looked at when approved work needs it.
    if loc.kind == crate::roles::COMPUTER {
        if connected.is_some() && app.try_state::<AppState>().and_then(|s| s.db.conn().ok()).and_then(|c| crate::approvals::has_work(&c, &loc.id).ok()).unwrap_or(false) {
            crate::ready::came(&loc.id);
            if start_scan(app, loc.clone(), false).is_err() && !is_running(app, &format!("scan:{}", loc.id)) {
                crate::ready::listed(app, &loc.id);
            }
        }
        return None;
    }
    let root = std::path::Path::new(&loc.root_path);
    // It waits for its files: nothing is tidied, scanned or sorted yet.
    if crate::reformat::files_are_away(root) {
        return None;
    }
    if let Some(c) = app.try_state::<AppState>().and_then(|s| s.db.conn().ok()) {
        for (name, at) in crate::reformat::tidy_held(&c, root) {
            crate::tray::notify(app, "Files were waiting here", &format!("The files of {name} are in {}.", at.display()));
        }
    }
    crate::locations::refresh_marker(root, loc);
    // A location registered without a marker that now has one is identified
    // by the marker from here on.
    if !loc.has_marker && crate::locations::read_marker(root).as_deref() == Some(loc.id.as_str()) {
        if let Some(c) = app.try_state::<AppState>().and_then(|s| s.db.conn().ok()) {
            let _ = db::set_has_marker(&c, &loc.id, true);
        }
    }
    let report = match lay_out(app, loc) {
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
    let keep_days = settings.as_ref().map(|s| s.trash_keep_days).unwrap_or(0);
    // Unfinished copies (drive pulled, power lost) and old trash go with the
    // scan: finding them takes a look at the whole drive, which is most of
    // the wait on one that just connected, and the scan shows how far it is.
    let paused = settings.as_ref().is_some_and(|s| s.pause_auto_scans);
    // A device is scanned by itself when its files were just sorted.
    let sorted = !paused && report.as_ref().is_some_and(|r| app.try_state::<AppState>().and_then(|s| s.db.conn().ok()).is_some_and(|c| sorting_unlisted(&c, loc, &r.moved)));
    let auto = crate::roles::auto_scan(&loc.kind) && !paused;
    // Approved work waits for this drive: it is looked at first, whatever
    // the role or the pause, and the notice follows (see `ready`).
    let work = connected.is_some() && app.try_state::<AppState>().and_then(|s| s.db.conn().ok()).and_then(|c| crate::approvals::has_work(&c, &loc.id).ok()).unwrap_or(false);
    if auto || work || sorted {
        // A vault whose full verification is overdue gets it now, on the
        // schedule from Settings, instead of the usual scan.
        let verify = auto
            && !work
            && loc.kind == crate::roles::VAULT
            && settings.as_ref().is_some_and(|s| s.verify_months > 0)
            && app
                .try_state::<AppState>()
                .and_then(|s| s.db.conn().ok())
                .map(|c| crate::health::verify_due(&crate::health::evidence_for(&c, &loc, settings.as_ref().map(|s| s.verify_months).unwrap_or(0))))
                .unwrap_or(false);
        let mode = if auto { scan::ScanMode::for_kind(&loc.kind, false, verify) } else { scan::ScanMode::Quick };
        if connected.is_some() {
            crate::ready::came(&loc.id);
        }
        if scan_then(app, loc.clone(), mode, connected, None, move |l| purge_old_trash(l, keep_days)).is_err() && !is_running(app, &format!("scan:{}", loc.id)) {
            crate::ready::listed(app, &loc.id);
        }
        return report;
    }
    let leftovers = connected.map_or(0, |at| crate::trash::clean_temp(root, at));
    if leftovers > 0 {
        eprintln!("{}: removed {leftovers} interrupted copies (.vbtmp)", loc.name);
    }
    purge_old_trash(loc, keep_days);
    report
}

fn purge_old_trash(loc: &Location, days: u32) {
    if days == 0 {
        return;
    }
    match crate::trash::purge_older_than(std::path::Path::new(&loc.root_path), days) {
        Ok(r) if r.purged > 0 => eprintln!("{}: purged {} files older than {days} days from the trash", loc.name, r.purged),
        Ok(_) => {}
        Err(e) => eprintln!("{}: trash purge failed: {e}", loc.name),
    }
}

pub fn auto_scans_paused(app: &AppHandle) -> bool {
    app.try_state::<AppState>()
        .and_then(|s| s.db.conn().ok())
        .and_then(|c| crate::schedule::settings(&c).ok())
        .is_some_and(|s| s.pause_auto_scans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sorted_device_needs_a_scan_until_its_record_follows() {
        let dir = std::env::temp_dir().join(format!("vault-backup-sorted-{}", uuid::Uuid::new_v4()));
        let root = dir.join("to Backup");
        std::fs::create_dir_all(root.join("Trip")).unwrap();
        std::fs::write(root.join("Trip/a.jpg"), b"a").unwrap();
        let dbh = db::Db::open(&dir.join("data")).unwrap();
        let c = dbh.conn().unwrap();
        let at = |id: &str, kind: &str| Location { id: id.into(), name: id.into(), kind: kind.into(), root_path: root.to_string_lossy().into(), online: true, created_at: db::now(), ..Default::default() };
        let (d, v) = (at("d", "device"), at("v", "vault"));
        for l in [&d, &v] {
            db::insert_location(&c, l).unwrap();
            for f in ["Trip/a.jpg", "pictures/b.jpg"] {
                db::upsert_file(&c, &l.id, f, 1, 1_600_000_000, None, "s").unwrap();
            }
        }
        // On record where it is, though outside the standard folders (it could
        // not be moved): no scan each time the drive comes.
        assert!(!sorting_unlisted(&c, &d, &[]));

        let moved = crate::roles::layout_for("device", &root).unwrap().moved;
        assert_eq!(moved, ["Trip"]);
        assert!(sorting_unlisted(&c, &d, &moved), "just sorted");
        assert!(sorting_unlisted(&c, &d, &[]), "sorted earlier, and the scan never finished");
        assert!(!sorting_unlisted(&c, &v, &[]), "only devices are sorted");

        c.execute("UPDATE files SET rel_path = 'Unprocessed/Trip/a.jpg' WHERE rel_path = 'Trip/a.jpg'", []).unwrap();
        assert!(!sorting_unlisted(&c, &d, &[]), "the record follows");
        drop(c);
        drop(dbh);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
