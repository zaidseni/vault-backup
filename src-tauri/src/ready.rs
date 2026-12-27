//! What approved work can be done right now, what waits and for which drive,
//! and the one notice about it when drives connect: after the scan of every
//! drive that just came has listed it, never before.

use crate::models::*;
use crate::ops;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};

/// The approved changes of one target drive.
#[derive(Debug, Clone, Default)]
pub struct Readiness {
    pub ready: i64,
    pub bytes: i64,
    pub waiting: Vec<WaitingFor>,
}

struct Group {
    kind: String,
    target: String,
    source: String,
    files: i64,
    bytes: i64,
    /// Not due yet.
    later: Option<String>,
}

fn groups(c: &Connection) -> Result<Vec<Group>> {
    let mut st = c.prepare(
        "SELECT kind, target_location_id, CASE WHEN source_location_id = target_location_id THEN '' ELSE source_location_id END AS src,
                COUNT(*), COALESCE(SUM(size), 0), CASE WHEN due_at > ?1 THEN substr(due_at, 1, 10) END AS later
         FROM actions WHERE status = 'approved' GROUP BY kind, target_location_id, src, later",
    )?;
    let rows = st.query_map(params![crate::db::now()], |r| Ok(Group { kind: r.get(0)?, target: r.get(1)?, source: r.get(2)?, files: r.get(3)?, bytes: r.get(4)?, later: r.get(5)? }))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What a change between these drives still needs; empty when it can start.
pub fn missing(locs: &[Location], ids: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in ids.iter().filter(|i| !i.is_empty()) {
        let need = match locs.iter().find(|l| l.id == *id) {
            Some(l) if l.online && l.checked => continue,
            Some(l) if l.online => format!("a scan of {}", l.name),
            Some(l) => l.name.clone(),
            None => "a drive that is no longer registered".to_string(),
        };
        if !out.contains(&need) {
            out.push(need);
        }
    }
    out
}

fn needs(g: &Group, locs: &[Location]) -> Option<String> {
    let missing = missing(locs, &[&g.target, &g.source]);
    if !missing.is_empty() {
        return Some(missing.join(" and "));
    }
    g.later.as_ref().map(|d| format!("its day, {d}"))
}

pub fn by_target(c: &Connection, locs: &[Location]) -> Result<HashMap<String, Readiness>> {
    let mut out: HashMap<String, Readiness> = HashMap::new();
    for g in groups(c)? {
        let e = out.entry(g.target.clone()).or_default();
        match needs(&g, locs) {
            None => {
                e.ready += g.files;
                e.bytes += g.bytes;
            }
            Some(what) => match e.waiting.iter_mut().find(|w| w.what == what) {
                Some(w) => w.files += g.files,
                None => e.waiting.push(WaitingFor { what, files: g.files }),
            },
        }
    }
    Ok(out)
}

/// The notice for drives that just came: only work that involves one of them.
pub fn report(c: &Connection, locs: &[Location], arrived: &[String]) -> Result<ReadyReport> {
    let here = |id: &str| arrived.iter().any(|a| a == id);
    let mut out = ReadyReport { drives: locs.iter().filter(|l| here(&l.id)).map(|l| DriveRef { location_id: l.id.clone(), name: l.name.clone(), kind: l.kind.clone() }).collect(), ..Default::default() };
    let mut waiting: BTreeMap<String, i64> = BTreeMap::new();
    for g in groups(c)?.into_iter().filter(|g| here(&g.target) || here(&g.source)) {
        if let Some(what) = needs(&g, locs) {
            *waiting.entry(what).or_default() += g.files;
            continue;
        }
        match g.kind.as_str() {
            "move" => out.moves += g.files,
            "delete" | "release" => out.erases += g.files,
            _ => out.copies += g.files,
        }
        if !matches!(g.kind.as_str(), "delete" | "release") {
            out.copy_bytes += g.bytes;
        }
        if !out.targets.contains(&g.target) {
            out.targets.push(g.target.clone());
        }
    }
    out.ready = out.copies + out.moves + out.erases;
    out.waiting = waiting.into_iter().map(|(what, files)| WaitingFor { what, files }).collect();
    out.waiting.sort_by_key(|w| std::cmp::Reverse(w.files));

    // What a scan took back: by reason, with a few names for the tooltip.
    let mut st = c.prepare(
        "SELECT a.fault, a.target_rel, COALESCE(a.note, ''), a.target_location_id, a.source_location_id FROM actions a
         WHERE a.fault IS NOT NULL AND a.status IN ('pending', 'void') ORDER BY a.updated_at DESC",
    )?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?)))?;
    for row in rows {
        let (kind, rel, note, target, source) = row?;
        if !here(&target) && !here(&source) {
            continue;
        }
        let i = out.faults.iter().position(|f| f.kind == kind).unwrap_or_else(|| {
            out.faults.push(FaultCount { kind, ..Default::default() });
            out.faults.len() - 1
        });
        let f = &mut out.faults[i];
        f.files += 1;
        if f.sample.len() < 6 {
            f.sample.push(format!("{rel}: {note}"));
        }
        if out.review.is_none() {
            out.review = Some(target);
        }
    }
    let mut st = c.prepare("SELECT target_location_id, source_location_id, COUNT(*) FROM actions WHERE status = 'pending' AND fault IS NULL GROUP BY 1, 2")?;
    for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))? {
        let (target, source, n) = row?;
        let online = locs.iter().any(|l| l.id == target && l.online);
        if online && (here(&target) || here(&source)) {
            out.to_decide += n;
            out.review.get_or_insert(target);
        }
    }
    Ok(out)
}

// ------------------------------------------------------------- the arrivals

/// Drives that came and are not in a notice yet, and those of them that are
/// still being listed.
#[derive(Default)]
struct Arrivals {
    came: Vec<String>,
    listing: HashSet<String>,
    /// Drives that were here already, unscanned, and got their scan because
    /// a drive that came has approved work with them. Once per connection.
    asked: HashSet<String>,
}

static ARRIVALS: Mutex<Option<Arrivals>> = Mutex::new(None);

fn arrivals<R: Default>(f: impl FnOnce(&mut Arrivals) -> R) -> R {
    ARRIVALS.lock().map(|mut a| f(a.get_or_insert_with(Arrivals::default))).unwrap_or_default()
}

impl Arrivals {
    fn came(&mut self, id: &str) {
        self.add(id);
        self.listing.insert(id.to_string());
    }
    fn add(&mut self, id: &str) {
        if !self.came.iter().any(|c| c == id) {
            self.came.push(id.to_string());
        }
    }
    fn left(&mut self, id: &str) {
        self.came.retain(|c| c != id);
        self.listing.remove(id);
        self.asked.remove(id);
    }
    /// The drives to tell about, once none is left to list.
    fn take(&mut self) -> Vec<String> {
        if self.listing.is_empty() { std::mem::take(&mut self.came) } else { Vec::new() }
    }
}

/// A drive came and is about to be scanned.
pub fn came(id: &str) {
    arrivals(|a| a.came(id));
}

/// Is a notice about this drive on its way?
pub fn expected(id: &str) -> bool {
    arrivals(|a| a.came.iter().any(|c| c == id))
}

/// It went away again. The others may only have waited for it.
pub fn left(app: &AppHandle, id: &str) {
    queue(|q| q.retain(|w| w.target != id));
    let ready = arrivals(|a| {
        a.left(id);
        a.take()
    });
    announce(app, ready);
}

/// A drive is listed, or its scan ended some other way.
pub fn listed(app: &AppHandle, id: &str) {
    let ready = arrivals(|a| if a.listing.remove(id) { a.take() } else { Vec::new() });
    announce(app, ready);
}

/// Drives connected but not scanned yet that have approved work with one of
/// these: they are scanned too, so the notice can say what is ready.
fn partners(conn: &Connection, locs: &[Location], arrived: &[String]) -> Result<Vec<Location>> {
    let mut out: Vec<Location> = Vec::new();
    for g in groups(conn)? {
        let other = match (arrived.contains(&g.target), arrived.contains(&g.source)) {
            (true, false) => &g.source,
            (false, true) => &g.target,
            _ => continue,
        };
        if let Some(l) = locs.iter().find(|l| l.id == *other && l.online && !l.checked) {
            if !out.iter().any(|o| o.id == l.id) {
                out.push(l.clone());
            }
        }
    }
    Ok(out)
}

/// Tell the owner, in the window and, when nobody looks at it, by Windows.
fn announce(app: &AppHandle, arrived: Vec<String>) {
    if arrived.is_empty() {
        return;
    }
    let Some(state) = app.try_state::<crate::AppState>() else { return };
    let Ok(conn) = state.db.conn() else { return };
    let Ok(locs) = crate::rules::resolved_locations(&conn) else { return };
    let mut scanning = false;
    for p in partners(&conn, &locs, &arrived).unwrap_or_default() {
        if !arrivals(|a| a.asked.insert(p.id.clone())) {
            continue;
        }
        came(&p.id);
        if ops::start_scan_mode(app, p.clone(), crate::scan::ScanMode::Quick).is_ok() || ops::is_running(app, &format!("scan:{}", p.id)) {
            scanning = true;
        } else {
            arrivals(|a| a.listing.remove(&p.id));
        }
    }
    if scanning {
        arrivals(|a| arrived.iter().for_each(|id| a.add(id)));
        return;
    }
    let r = match report(&conn, &locs, &arrived) {
        Ok(r) => r,
        Err(e) => return eprintln!("the notice about approved work failed: {e}"),
    };
    let back: i64 = r.faults.iter().map(|f| f.files).sum();
    // A device has a report of its own for what is new on it.
    let only_devices = r.drives.iter().all(|d| d.kind == crate::roles::DEVICE);
    if r.ready + back == 0 && r.waiting.is_empty() && (r.to_decide == 0 || only_devices) {
        return;
    }
    let _ = app.emit("work-ready", &r);
    let looking = app.get_webview_window("main").is_some_and(|w| w.is_focused().unwrap_or(false));
    if !looking && r.ready + back > 0 && crate::schedule::settings(&conn).map(|s| s.notifications).unwrap_or(false) {
        let mut parts = Vec::new();
        if r.ready > 0 {
            parts.push(format!("{} approved change{} can be done now", r.ready, if r.ready == 1 { "" } else { "s" }));
        }
        if back > 0 {
            parts.push(format!("{back} no longer valid"));
        }
        let names: Vec<&str> = r.drives.iter().map(|d| d.name.as_str()).collect();
        crate::tray::notify(app, &format!("{} checked", names.join(", ")), &format!("{}.", parts.join("; ")));
    }
}

// ------------------------------------------------------------ "do it now"

/// Work the owner started that waits for a scan of the drives it needs.
struct Queued {
    target: String,
    drives: Vec<String>,
    /// These changes and no others; all that is approved when `None`.
    only: Option<Vec<i64>>,
}

static QUEUE: Mutex<Vec<Queued>> = Mutex::new(Vec::new());

fn queue<R: Default>(f: impl FnOnce(&mut Vec<Queued>) -> R) -> R {
    QUEUE.lock().map(|mut q| f(&mut q)).unwrap_or_default()
}

/// Being walked right now. (Comparing the ends of files, which follows the
/// walk on a vault, takes nothing back and may go on beside a copy.)
pub fn walking(app: &AppHandle, id: &str) -> bool {
    ops::is_running(app, &format!("scan:{id}")) && !crate::fresh::is_reading(id)
}

/// The owner says go. Drives that are here but were not scanned since they
/// came are scanned first, and the work follows by itself.
pub fn start(app: &AppHandle, target: Location) -> Result<String, String> {
    start_these(app, target, None)
}

/// `start` for some of the approved changes and no others ("Clean up" on a
/// row of duplicates). One that comes while the drive is still busy with the
/// last takes its turn after it.
pub fn start_only(app: &AppHandle, target: Location, ids: Vec<i64>) -> Result<String, String> {
    start_these(app, target, Some(ids))
}

/// Add work to the queue: two lots for one drive become one. Chosen changes
/// and "everything approved" stay apart, so that each is a session of its own
/// and can be undone by itself.
fn enqueue(q: &mut Vec<Queued>, new: Queued) {
    match q.iter_mut().find(|w| w.target == new.target && w.only.is_some() == new.only.is_some()) {
        Some(w) => {
            w.drives.extend(new.drives);
            w.only = match (w.only.take(), new.only) {
                (Some(mut a), Some(b)) => {
                    a.extend(b);
                    Some(a)
                }
                _ => None,
            };
        }
        None => q.push(new),
    }
}

fn start_these(app: &AppHandle, target: Location, only: Option<Vec<i64>>) -> Result<String, String> {
    if !target.online {
        return Err(format!("'{}' is offline. Plug it in and try again.", target.name));
    }
    let key = format!("apply:{}", target.id);
    let involved: Vec<Location> = {
        let state = app.state::<crate::AppState>();
        let conn = state.db.conn().map_err(|e| e.to_string())?;
        let locs = crate::rules::resolved_locations(&conn).map_err(|e| e.to_string())?;
        let sources: Vec<String> = match &only {
            Some(ids) => ids.iter().filter_map(|id| crate::db::get_action(&conn, *id).ok().flatten()).map(|a| a.source_location_id).collect::<std::collections::HashSet<_>>().into_iter().collect(),
            None => groups(&conn).map_err(|e| e.to_string())?.into_iter().filter(|g| g.target == target.id).map(|g| g.source).collect(),
        };
        locs.into_iter().filter(|l| l.online && (l.id == target.id || sources.contains(&l.id))).collect()
    };
    let mut wait: Vec<&Location> = Vec::new();
    for l in &involved {
        let id = &l.id;
        if walking(app, id) || (!l.checked && ops::start_scan_mode(app, l.clone(), crate::scan::ScanMode::Quick).is_ok()) {
            wait.push(l);
        }
    }
    if wait.is_empty() {
        if only.is_none() || !ops::is_running(app, &key) {
            return ops::start_apply_now(app, target, only);
        }
        queue(|q| enqueue(q, Queued { target: target.id.clone(), drives: Vec::new(), only }));
        return Ok(key);
    }
    let names: Vec<&str> = wait.iter().map(|l| l.name.as_str()).collect();
    let _ = app.emit("rule-run", format!("Starts as soon as {} {} scanned.", names.join(" and "), if names.len() == 1 { "is" } else { "are" }));
    let drives = wait.iter().map(|l| l.id.clone()).collect();
    queue(|q| enqueue(q, Queued { target: target.id.clone(), drives, only }));
    Ok(key)
}

/// Is work the owner started still waiting for its scan?
pub fn queued() -> bool {
    queue(|q| !q.is_empty())
}

/// What waits, for the list of running work: the target, and the drives that
/// are scanned first.
pub fn waiting() -> Vec<(String, Vec<String>)> {
    queue(|q| q.iter().map(|w| (w.target.clone(), w.drives.clone())).collect())
}

/// The owner stopped it before it began. The changes stay approved.
pub fn withdraw(target: &str) {
    queue(|q| q.retain(|w| w.target != target));
}

/// Start what waited for a scan. Called on every pass of the drive watcher.
pub fn run_queue(app: &AppHandle, locs: &[Location]) {
    let free = queue(|q| {
        let mut started: Vec<String> = Vec::new();
        let (go, stay): (Vec<Queued>, Vec<Queued>) = std::mem::take(q).into_iter().partition(|w| {
            // One lot at a time on a drive, in the order they were asked for.
            let go = !started.contains(&w.target) && !w.drives.iter().any(|d| walking(app, d)) && !ops::is_running(app, &format!("apply:{}", w.target));
            started.push(w.target.clone());
            go
        });
        *q = stay;
        go
    });
    for w in free {
        let Some(t) = locs.iter().find(|l| l.id == w.target) else { continue };
        if let Err(e) = ops::start_apply_now(app, t.clone(), w.only) {
            let _ = app.emit("rule-run", e);
        }
    }
}

/// The owner stopped a scan: what waited for it does not start by itself.
pub fn scan_stopped(id: &str) {
    queue(|q| q.retain(|w| !w.drives.iter().any(|d| d == id)));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The computer is not turned off between the scan and what waits for it.
    #[test]
    fn started_work_is_queued_until_its_scan_ends_or_is_stopped() {
        assert!(!queued());
        queue(|q| q.push(Queued { target: "v".into(), drives: vec!["p".into(), "v".into()], only: None }));
        assert_eq!(waiting(), [("v".to_string(), vec!["p".to_string(), "v".to_string()])]);
        scan_stopped("other");
        assert!(queued());
        scan_stopped("p");
        assert!(!queued());
        queue(|q| q.push(Queued { target: "v".into(), drives: vec!["p".into()], only: None }));
        withdraw("other");
        assert!(queued());
        withdraw("v");
        assert!(!queued());
    }

    #[test]
    fn work_for_one_drive_is_joined_but_everything_stays_apart() {
        let of = |drives: &[&str], only: Option<Vec<i64>>| Queued { target: "v".into(), drives: drives.iter().map(|d| d.to_string()).collect(), only };
        let mut q = Vec::new();
        enqueue(&mut q, of(&["p"], Some(vec![1])));
        enqueue(&mut q, of(&[], Some(vec![2, 3])));
        assert_eq!((q.len(), q[0].drives.len(), q[0].only.clone()), (1, 1, Some(vec![1, 2, 3])));
        enqueue(&mut q, of(&["v"], None));
        enqueue(&mut q, of(&[], None));
        enqueue(&mut q, of(&[], Some(vec![4])));
        assert_eq!((q.len(), q[0].only.clone(), q[1].only.clone()), (2, Some(vec![1, 2, 3, 4]), None));
    }

    #[test]
    fn one_notice_once_every_drive_that_came_is_listed() {
        let mut a = Arrivals::default();
        a.came("a");
        a.came("b");
        a.listing.remove("a");
        assert!(a.take().is_empty(), "b is still being listed");
        a.listing.remove("b");
        assert_eq!(a.take(), ["a", "b"]);
        assert!(a.take().is_empty(), "told once");
        a.came("a");
        a.came("b");
        a.listing.remove("a");
        a.left("b");
        assert_eq!(a.take(), ["a"], "a drive pulled again is not waited for");
    }
}
