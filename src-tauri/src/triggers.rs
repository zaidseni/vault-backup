//! When routines act (design v6 §3.4, M20). The planner works out what a
//! routine would change; for a routine that acts without asking those
//! changes wait as `scheduled` until its trigger releases them (`approved`),
//! and the drives that hold released work are started once they are free.
//! A routine that asks first never gets here: its changes wait for the
//! owner, and a clock or free-space trigger only sends a reminder.
//!
//! Two rails hold for every erase nobody was asked about: another vault
//! must hold a copy, and one routine erases at most `ERASE_CAP` files or
//! `ERASE_BYTES` a day.

use crate::models::*;
use crate::{db, ops, roles, routines, schedule, tray, AppState};
use anyhow::Result;
use chrono::{DateTime, Local, NaiveDateTime, NaiveTime};
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

/// The most one routine erases in a day without asking.
pub const ERASE_BYTES: i64 = 50 << 30;
/// A backup day missed is made up for within the week, like its reminder.
const CATCH_UP_DAYS: i64 = 6;
/// A change that did not go through is not tried again by itself before this.
const RETRY: Duration = Duration::from_secs(6 * 3600);

pub fn parse_time(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
}

fn local(ts: &str) -> Option<NaiveDateTime> {
    DateTime::parse_from_rfc3339(ts).ok().map(|t| t.with_timezone(&Local).naive_local())
}

/// Is the routine's moment here? `connected` is always open, `manual` and
/// `after_scan` never open by the clock. Saving a new trigger stamps
/// `last_fired`, so a moment already past that day does not fire at once.
pub fn is_open(r: &Routine, now: NaiveDateTime, weeks: &[u8]) -> bool {
    let fired = r.last_fired.as_deref().and_then(local);
    match r.trigger.kind.as_str() {
        "connected" => true,
        "backup_days" => {
            let today = now.date();
            let Some(day) = schedule::previous_backup_day(today, weeks) else { return false };
            day == today || ((today - day).num_days() <= CATCH_UP_DAYS && fired.is_some_and(|f| f.date() < day))
        }
        "at_time" => {
            let Some(t) = r.trigger.time.as_deref().and_then(parse_time) else { return false };
            let at = now.date().and_time(t);
            now >= at && fired.map_or(true, |f| f < at)
        }
        "low_space" => fired.map_or(true, |f| f.date() < now.date()),
        _ => false,
    }
}

/// The next day (YYYY-MM-DD) a clock trigger opens, for the list.
pub fn next_run(r: &Routine, now: NaiveDateTime, weeks: &[u8]) -> Option<String> {
    match r.trigger.kind.as_str() {
        "backup_days" if is_open(r, now, weeks) => Some(now.date().to_string()),
        "backup_days" => schedule::next_backup_day(now.date(), weeks).map(|d| d.to_string()),
        "at_time" => {
            let t = parse_time(r.trigger.time.as_deref()?)?;
            let today = now < now.date().and_time(t) || is_open(r, now, weeks);
            Some(if today { now.date() } else { now.date() + chrono::Duration::days(1) }.to_string())
        }
        _ => None,
    }
}

fn is_erase(r: &Routine) -> bool {
    r.action.kind == "erase"
}

/// Does the routine run by itself, with every drive it names still there?
fn acts_alone(r: &Routine, locs: &[Location]) -> bool {
    r.enabled && r.status == routines::ACTIVE && !r.ask_first && routines::pause_reason(r, locs).is_none()
}

/// After a plan rebuild: changes of routines that act without asking leave
/// the "waiting for you" pile, and those with no trigger to wait for are
/// released at once. Conflicts, and erases with no other copy to stand on,
/// stay with the owner.
pub fn schedule_plan(conn: &Connection, locs: &[Location]) -> Result<()> {
    for r in routines::list_raw(conn)?.iter().filter(|r| acts_alone(r, locs)) {
        conn.execute(
            "UPDATE actions SET status = 'scheduled' WHERE status = 'pending' AND routine_id = ?1 AND kind <> 'conflict'
             AND NOT (kind = 'delete' AND source_location_id = target_location_id)",
            params![r.id],
        )?;
        if r.trigger.kind == "connected" {
            release(conn, r, i64::MAX, |_| true)?;
        }
    }
    Ok(())
}

/// A scheduled change, as much of it as a trigger looks at.
pub struct Waiting {
    pub kind: String,
    pub target: String,
    pub source: String,
}

impl Waiting {
    fn is_erase(&self) -> bool {
        matches!(self.kind.as_str(), "delete" | "release")
    }

    /// Can it be carried out with these drives connected?
    fn doable(&self, online: &HashSet<&str>) -> bool {
        // An erase needs the drive of the copy that stays, unless it stands alone.
        online.contains(self.target.as_str()) && ((self.is_erase() && self.source.is_empty()) || online.contains(self.source.as_str()))
    }
}

/// Approve the routine's scheduled changes that `pick` accepts and whose
/// due date has come, longest-unchanged files first. An erase routine stops
/// at the daily cap, or once `bytes` are released.
pub fn release(conn: &Connection, r: &Routine, bytes: i64, pick: impl Fn(&Waiting) -> bool) -> Result<usize> {
    let ts = db::now();
    let (mut files_left, mut bytes_left) = (usize::MAX, i64::MAX);
    if is_erase(r) {
        let day = Local::now().date_naive().and_time(NaiveTime::MIN).and_local_timezone(Local).earliest().map(|t| t.with_timezone(&chrono::Utc).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)).unwrap_or_else(|| ts.clone());
        let (n, b): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM actions WHERE routine_id = ?1 AND kind = 'delete' AND (status = 'approved' OR (status = 'done' AND updated_at >= ?2))",
            params![r.id, day],
            |x| Ok((x.get(0)?, x.get(1)?)),
        )?;
        files_left = routines::ERASE_CAP.saturating_sub(n as usize);
        bytes_left = (ERASE_BYTES - b).max(0);
    }
    let mut st = conn.prepare(
        "SELECT a.id, a.kind, a.target_location_id, a.source_location_id, a.size FROM actions a
         LEFT JOIN files f ON f.location_id = a.target_location_id AND f.rel_path = a.target_rel
         WHERE a.routine_id = ?1 AND a.status = 'scheduled' AND (a.due_at IS NULL OR a.due_at <= ?2)
         ORDER BY COALESCE(f.mtime, 0), a.id",
    )?;
    let rows: Vec<(i64, Waiting, i64)> = st
        .query_map(params![r.id, ts], |x| Ok((x.get(0)?, Waiting { kind: x.get(1)?, target: x.get(2)?, source: x.get(3)? }, x.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut approve = conn.prepare("UPDATE actions SET status = 'approved', updated_at = ?2 WHERE id = ?1 AND status = 'scheduled'")?;
    let (mut n, mut released) = (0usize, 0i64);
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| -> Result<()> {
        for (id, _, size) in rows.iter().filter(|(_, w, _)| pick(w)) {
            if n >= files_left || released >= bytes {
                break;
            }
            if *size > bytes_left {
                continue; // over today's cap; a smaller file may still fit
            }
            n += approve.execute(params![id, ts])?;
            released += size;
            bytes_left -= size;
        }
        Ok(())
    })();
    conn.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" })?;
    result.map(|_| n)
}

fn mark_fired(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("UPDATE routines SET last_fired = ?2 WHERE id = ?1", params![id, db::now()])?;
    Ok(())
}

/// What a pass has to tell the owner.
#[derive(Default)]
pub struct Fired {
    pub released: usize,
    pub notices: Vec<String>,
}

fn plural(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// Clock and free-space triggers: release what can be done with the drives
/// connected now, and remind about routines that ask first. A moment that
/// finds nothing to do stays open, so a drive plugged in later that day
/// still gets its turn. `trash_bytes` measures a drive's trash.
pub fn fire(conn: &Connection, locs: &[Location], now: NaiveDateTime, weeks: &[u8], trash_bytes: impl Fn(&Location) -> i64) -> Result<Fired> {
    let mut out = Fired::default();
    let online: HashSet<&str> = locs.iter().filter(|l| l.online).map(|l| l.id.as_str()).collect();
    for r in routines::list_raw(conn)? {
        let live = r.enabled && r.status == routines::ACTIVE && routines::pause_reason(&r, locs).is_none();
        if !live || !is_open(&r, now, weeks) {
            continue;
        }
        if r.trigger.kind == "low_space" {
            low_space(conn, locs, &r, &trash_bytes, &mut out)?;
            continue;
        }
        if r.ask_first {
            // Backup days have a reminder of their own.
            if r.trigger.kind == "at_time" {
                let n = waiting_for_owner(conn, &r, None)?;
                if n > 0 {
                    out.notices.push(format!("\u{201c}{}\u{201d}: {} for your decision.", r.name, if n == 1 { "1 change waits".to_string() } else { format!("{n} changes wait") }));
                    mark_fired(conn, &r.id)?;
                }
            }
            continue;
        }
        let n = release(conn, &r, i64::MAX, |w| w.doable(&online))?;
        if n > 0 {
            out.released += n;
            if r.trigger.kind != "connected" {
                mark_fired(conn, &r.id)?;
                routines::touch_run(conn, &r.id)?;
            }
        }
    }
    Ok(out)
}

fn waiting_for_owner(conn: &Connection, r: &Routine, target: Option<&str>) -> Result<usize> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM actions WHERE routine_id = ?1 AND status = 'pending' AND (due_at IS NULL OR due_at <= ?2) AND (?3 IS NULL OR target_location_id = ?3)",
        params![r.id, db::now(), target],
        |x| x.get(0),
    )?;
    Ok(n as usize)
}

/// An erase moves files to the trash of the same drive, so it frees nothing
/// until that trash is emptied. Release only what is missing after counting
/// the trash, or the routine would eat everything it matches.
fn low_space(conn: &Connection, locs: &[Location], r: &Routine, trash_bytes: &impl Fn(&Location) -> i64, out: &mut Fired) -> Result<()> {
    let Some(limit) = r.trigger.under_gb.filter(|g| *g > 0).map(|g| g << 30) else { return Ok(()) };
    let mut acted = false;
    for l in locs.iter().filter(|l| l.online && in_scope(r, l)) {
        let Some(free) = l.free_bytes.filter(|f| *f < limit) else { continue };
        let has_work: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM actions WHERE routine_id = ?1 AND target_location_id = ?2 AND status IN ('pending', 'scheduled') AND (due_at IS NULL OR due_at <= ?3))",
            params![r.id, l.id, db::now()],
            |x| x.get(0),
        )?;
        if !has_work {
            continue;
        }
        let space = crate::format_bytes(free.max(0) as u64);
        let trash = trash_bytes(l);
        let missing = limit - free - trash;
        if missing <= 0 {
            out.notices.push(format!("{} has {space} free. Emptying its trash gives back {}.", l.name, crate::format_bytes(trash as u64)));
        } else if r.ask_first {
            let n = waiting_for_owner(conn, r, Some(&l.id))?;
            if n == 0 {
                continue;
            }
            out.notices.push(format!("{} has {space} free. \u{201c}{}\u{201d} can erase {} once you approve.", l.name, r.name, plural(n, "file")));
        } else {
            let n = release(conn, r, missing, |w| w.target == l.id)?;
            if n == 0 {
                continue;
            }
            out.released += n;
            routines::touch_run(conn, &r.id)?;
            out.notices.push(format!("{} has {space} free. \u{201c}{}\u{201d} moves {} to its trash; empty the trash to get the space back.", l.name, r.name, plural(n, "file")));
        }
        acted = true;
    }
    if acted {
        mark_fired(conn, &r.id)?;
    }
    Ok(())
}

/// Is this drive one the routine looks at?
pub fn in_scope(r: &Routine, l: &Location) -> bool {
    match r.scope.location_id.as_deref().filter(|s| !s.is_empty()) {
        Some(id) => id == l.id,
        None => matches!(r.scope.location_kind.as_deref(), None | Some("any")) || r.scope.location_kind.as_deref() == Some(l.kind.as_str()),
    }
}

/// "After every scan": release what the scan of `loc` turned up. What needs
/// a drive that is away stays approved and goes when it is back.
pub fn fire_after_scan(conn: &Connection, locs: &[Location], loc: &Location) -> Result<usize> {
    let mut total = 0;
    for r in routines::list_raw(conn)? {
        if r.trigger.kind != "after_scan" || !acts_alone(&r, locs) || !in_scope(&r, loc) {
            continue;
        }
        let n = release(conn, &r, i64::MAX, |w| w.source == loc.id || w.target == loc.id)?;
        if n > 0 {
            mark_fired(conn, &r.id)?;
            routines::touch_run(conn, &r.id)?;
            total += n;
        }
    }
    Ok(total)
}

/// Released work that can start now, per target drive: the change ids and
/// the routines behind them. Changes tried recently are left out.
pub fn ready(conn: &Connection, locs: &[Location], tried: &dyn Fn(i64) -> bool) -> Result<BTreeMap<String, (Vec<i64>, Vec<String>)>> {
    let online: HashSet<&str> = locs.iter().filter(|l| l.online).map(|l| l.id.as_str()).collect();
    let mut st = conn.prepare(
        "SELECT a.id, a.kind, a.target_location_id, a.source_location_id, r.name FROM actions a JOIN routines r ON r.id = a.routine_id
         WHERE a.status = 'approved' AND r.ask_first = 0 AND r.enabled = 1 AND r.status = 'active' AND (a.due_at IS NULL OR a.due_at <= ?1)",
    )?;
    let mut out: BTreeMap<String, (Vec<i64>, Vec<String>)> = BTreeMap::new();
    let rows = st.query_map(params![db::now()], |x| Ok((x.get::<_, i64>(0)?, Waiting { kind: x.get(1)?, target: x.get(2)?, source: x.get(3)? }, x.get::<_, String>(4)?)))?;
    for row in rows {
        let (id, w, name) = row?;
        if tried(id) || !w.doable(&online) {
            continue;
        }
        let e = out.entry(w.target).or_default();
        e.0.push(id);
        if !e.1.contains(&name) {
            e.1.push(name);
        }
    }
    Ok(out)
}

// ----------------------------------------------------------------- the app

/// Changes already started by themselves, so one that fails (or waits for
/// Windows to check a disk) is not started again every half minute.
static TRIED: Mutex<Option<HashMap<i64, Instant>>> = Mutex::new(None);

/// A drive was connected: whatever failed for want of it may be tried again.
pub fn forget_attempts() {
    if let Ok(mut t) = TRIED.lock() {
        *t = None;
    }
}

/// Start the drives that hold released work and are free.
fn start_ready(app: &AppHandle, conn: &Connection, locs: &[Location]) -> Result<()> {
    let mut guard = TRIED.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
    let tried = guard.get_or_insert_with(HashMap::new);
    tried.retain(|_, at| at.elapsed() < RETRY);
    // By itself only on drives scanned since they came.
    let work = ready(conn, &crate::fresh::only_checked(locs), &|id| tried.contains_key(&id))?;
    for (target, (ids, names)) in work {
        let Some(t) = locs.iter().find(|l| l.id == target) else { continue };
        // Being ejected, scanned or already written to: its turn comes.
        if ["disconnect", "apply"].iter().any(|op| ops::is_running(app, &format!("{op}:{target}"))) || crate::ready::walking(app, &target) {
            continue;
        }
        if ops::start_apply_now(app, t.clone(), Some(ids.clone())).is_err() {
            continue;
        }
        let now = Instant::now();
        tried.extend(ids.iter().map(|id| (*id, now)));
        let who = if names.len() == 1 { format!("\u{201c}{}\u{201d}", names[0]) } else { plural(names.len(), "routine") };
        let _ = app.emit("rule-run", format!("{who}: {} on {}.", plural(ids.len(), "change"), t.name));
    }
    Ok(())
}

fn announce(app: &AppHandle, conn: &Connection, fired: &Fired) {
    let notify = schedule::settings(conn).map(|s| s.notifications).unwrap_or(false);
    for n in &fired.notices {
        let _ = app.emit("rule-run", n);
        if notify {
            tray::notify(app, "Routine", n);
        }
    }
    if fired.released > 0 {
        if let Some(summary) = ops::current_plan(app) {
            let _ = app.emit("plan-updated", &summary);
        }
    }
}

/// One pass of the clock, from the drive watcher.
pub fn tick(app: &AppHandle, locs: &[Location]) -> Result<()> {
    let state = app.state::<AppState>();
    let conn = state.db.conn()?;
    let weeks = schedule::settings(&conn)?.recommend_weeks;
    let trash = |l: &Location| crate::trash::list(Path::new(&l.root_path)).map(|b| b.iter().map(|x| x.bytes).sum::<i64>()).unwrap_or(0);
    let fired = fire(&conn, locs, Local::now().naive_local(), &weeks, trash)?;
    announce(app, &conn, &fired);
    start_ready(app, &conn, locs)
}

/// A scan has written its record and the plan follows it.
pub fn after_scan(app: &AppHandle, loc: &Location) -> Result<()> {
    let state = app.state::<AppState>();
    let conn = state.db.conn()?;
    let locs = crate::rules::resolved_locations(&conn)?;
    let released = fire_after_scan(&conn, &locs, loc)?;
    announce(app, &conn, &Fired { released, notices: Vec::new() });
    start_ready(app, &conn, &locs)
}

/// The free-space trigger only makes sense where a routine may erase.
pub fn check(t: &Trigger, action: &str, scope_kind: &str) -> Result<Trigger> {
    let mut out = Trigger { kind: t.kind.clone(), ..Default::default() };
    match t.kind.as_str() {
        "at_time" => {
            let at = t.time.as_deref().and_then(parse_time).ok_or_else(|| anyhow::anyhow!("Give the time as hours and minutes, like 02:00"))?;
            out.time = Some(at.format("%H:%M").to_string());
        }
        "low_space" => {
            if action != "erase" || !matches!(scope_kind, roles::VAULT | roles::STAGING | roles::CLOUD) {
                anyhow::bail!("Running when space is low is for routines that erase");
            }
            out.under_gb = Some(t.under_gb.filter(|g| (1..=100_000).contains(g)).ok_or_else(|| anyhow::anyhow!("Say how many GB should stay free"))?);
        }
        _ => {}
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::plan::rebuild_with;

    const WEEKS: [u8; 2] = [1, 3];

    fn at(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    /// A local wall-clock moment as the catalog stores it.
    fn stamp(s: &str) -> Option<String> {
        Some(at(s).and_local_timezone(Local).unwrap().with_timezone(&chrono::Utc).to_rfc3339())
    }

    fn routine(kind: &str, fired: Option<String>) -> Routine {
        Routine { trigger: Trigger { kind: kind.into(), time: Some("14:00".into()), under_gb: None }, last_fired: fired, ..Default::default() }
    }

    fn loc(id: &str, kind: &str, online: bool) -> Location {
        Location { id: id.into(), name: id.to_uppercase(), kind: kind.into(), root_path: format!("X:\\{id}"), online, free_bytes: Some(500 << 30), last_seen: Some(db::now()), created_at: db::now(), ..Default::default() }
    }

    fn fresh(tag: &str, locs: &[Location]) -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("vault-backup-triggers-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let dbh = Db::open(&dir).unwrap();
        let c = dbh.conn().unwrap();
        for l in locs {
            db::insert_location(&c, l).unwrap();
        }
        (dbh, dir)
    }

    fn keep(kind: &str, ask: bool) -> RoutineInput {
        RoutineInput {
            name: "Pictures".into(),
            scope: Scope { location_id: Some("ph".into()), folder_kind: Some("top".into()), folder: "Pictures".into(), recursive: true, ..Default::default() },
            action: RoutineAction { kind: "keep".into(), target_location_id: Some("va".into()), ..Default::default() },
            trigger: Some(Trigger { kind: kind.into(), time: Some("14:00".into()), under_gb: None }),
            ask_first: Some(ask),
            ..Default::default()
        }
    }

    fn erase(trigger: Trigger, copies: Option<&str>) -> RoutineInput {
        RoutineInput {
            name: "Old shots".into(),
            scope: Scope { location_id: Some("va".into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
            matcher: Match { copies: copies.map(Into::into), ..Default::default() },
            action: RoutineAction { kind: "erase".into(), ..Default::default() },
            trigger: Some(trigger),
            ask_first: Some(false),
            ..Default::default()
        }
    }

    fn statuses(c: &Connection, rel: &str) -> Vec<String> {
        db::list_actions(c, None, None, 100).unwrap().into_iter().filter(|a| a.target_rel == rel && a.routine_id.is_some()).map(|a| a.status).collect()
    }

    #[test]
    fn the_clock_opens_each_trigger_at_its_moment() {
        // 2026-12-20 is the third Sunday of December.
        let days = routine("backup_days", stamp("2026-12-10 09:00"));
        assert!(!is_open(&days, at("2026-12-19 12:00"), &WEEKS));
        assert!(is_open(&days, at("2026-12-20 00:05"), &WEEKS));
        assert!(is_open(&days, at("2026-12-23 12:00"), &WEEKS), "a missed backup day is made up for");
        assert!(!is_open(&days, at("2026-12-27 12:00"), &WEEKS), "but not a week later");
        let done = routine("backup_days", stamp("2026-12-20 10:00"));
        assert!(is_open(&done, at("2026-12-20 18:00"), &WEEKS), "a second drive the same day");
        assert!(!is_open(&done, at("2026-12-21 08:00"), &WEEKS), "done for this backup day");
        assert!(!is_open(&days, at("2026-12-20 12:00"), &[]), "no backup day chosen");
        assert_eq!(next_run(&done, at("2026-12-21 08:00"), &WEEKS).as_deref(), Some("2027-01-03"));

        let t = routine("at_time", stamp("2026-12-19 14:00"));
        assert!(!is_open(&t, at("2026-12-20 13:59"), &WEEKS));
        assert!(is_open(&t, at("2026-12-20 14:00"), &WEEKS));
        assert!(is_open(&t, at("2026-12-20 22:00"), &WEEKS), "a drive connected later that day");
        let t = routine("at_time", stamp("2026-12-20 15:00"));
        assert!(!is_open(&t, at("2026-12-20 22:00"), &WEEKS), "saved, or run, after today's moment");
        assert_eq!(next_run(&t, at("2026-12-20 22:00"), &WEEKS).as_deref(), Some("2026-12-21"));

        assert!(is_open(&routine("connected", None), at("2026-12-20 12:00"), &WEEKS));
        assert!(!is_open(&routine("manual", None), at("2026-12-20 12:00"), &WEEKS));
        assert!(!is_open(&routine("after_scan", None), at("2026-12-20 12:00"), &WEEKS));
    }

    #[test]
    fn work_waits_for_its_trigger_and_for_its_drives() {
        let mut locs = vec![loc("ph", "device", true), loc("va", "vault", true)];
        let (dbh, dir) = fresh("wait", &locs);
        let c = dbh.conn().unwrap();
        db::upsert_file(&c, "ph", "Pictures/a.jpg", 10, 1_700_000_000, None, "s").unwrap();
        let status = |c: &Connection| statuses(c, "Pictures/a.jpg").join(",");
        let none = |_: &Location| 0;

        // By hand: never released by the clock, a scan or a rebuild.
        let r = routines::save(&c, &locs, &keep("manual", false)).unwrap();
        rebuild_with(&dbh, locs.clone()).unwrap();
        assert_eq!(status(&c), "scheduled", "not waiting for a decision, and not approved either");
        assert_eq!(fire(&c, &locs, at("2026-12-20 12:00"), &WEEKS, none).unwrap().released, 0);
        assert_eq!(fire_after_scan(&c, &locs, &locs[0]).unwrap(), 0);
        let sum = db::plan_summary(&c, &locs).unwrap();
        assert_eq!((sum.pending, sum.approved, sum.scheduled), (0, 0, 1));

        // Backup days: not before, and only with both drives connected.
        let days = |c: &Connection, locs: &[Location]| routines::save(c, locs, &RoutineInput { id: Some(r.id.clone()), ..keep("backup_days", false) }).unwrap();
        days(&c, &locs);
        rebuild_with(&dbh, locs.clone()).unwrap();
        assert_eq!(fire(&c, &locs, at("2026-12-19 12:00"), &WEEKS, none).unwrap().released, 0);
        locs[1].online = false;
        assert_eq!(fire(&c, &locs, at("2026-12-20 12:00"), &WEEKS, none).unwrap().released, 0, "the vault is away");
        locs[1].online = true;
        assert!(ready(&c, &locs, &|_| false).unwrap().is_empty());
        assert_eq!(fire(&c, &locs, at("2026-12-20 12:00"), &WEEKS, none).unwrap().released, 1);
        let work = ready(&c, &locs, &|_| false).unwrap();
        assert_eq!(work["va"].1, vec!["Pictures".to_string()]);
        let id = work["va"].0[0];
        assert!(ready(&c, &locs, &|x| x == id).unwrap().is_empty(), "tried a moment ago");
        rebuild_with(&dbh, locs.clone()).unwrap();
        assert_eq!(status(&c), "approved", "a rebuild keeps what was released");

        // Moving the trigger takes back what the old one released.
        routines::save(&c, &locs, &RoutineInput { id: Some(r.id.clone()), ..keep("after_scan", false) }).unwrap();
        rebuild_with(&dbh, locs.clone()).unwrap();
        assert_eq!(status(&c), "scheduled");
        assert_eq!(fire_after_scan(&c, &locs, &locs[0]).unwrap(), 1);

        // Asking first: a time only reminds, once.
        routines::save(&c, &locs, &RoutineInput { id: Some(r.id.clone()), ..keep("at_time", true) }).unwrap();
        c.execute("UPDATE routines SET last_fired = '2026-12-01T00:00:00Z' WHERE id = ?1", params![r.id]).unwrap();
        rebuild_with(&dbh, locs.clone()).unwrap();
        assert_eq!(status(&c), "pending");
        let f = fire(&c, &locs, Local::now().date_naive().and_hms_opt(14, 0, 0).unwrap(), &WEEKS, none).unwrap();
        assert_eq!((f.released, f.notices.len()), (0, 1), "{:?}", f.notices);
        assert_eq!(status(&c), "pending");
        drop(c);
        drop(dbh);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn erases_nobody_approved_need_a_copy_and_stop_at_what_is_missing() {
        let mut locs = vec![loc("va", "vault", true), loc("vb", "vault", true)];
        let (dbh, dir) = fresh("erase", &locs);
        let c = dbh.conn().unwrap();
        let gb = 1i64 << 30;
        // Three files on A with a copy on B, oldest first; one with none.
        for (i, name) in ["old.mp4", "mid.mp4", "new.mp4"].iter().enumerate() {
            for l in ["va", "vb"] {
                db::upsert_file(&c, l, &format!("Videos/{name}"), 10 * gb, 1_600_000_000 + i as i64 * 1000, None, "s").unwrap();
            }
        }
        db::upsert_file(&c, "va", "Videos/lone.mp4", gb, 1_500_000_000, None, "s").unwrap();
        let low = Trigger { kind: "low_space".into(), under_gb: Some(100), time: None };

        // Without the copy condition the routine is made to ask.
        let asks = routines::save(&c, &locs, &erase(low.clone(), None)).unwrap();
        assert!(asks.ask_first, "an erase that may take the only copy asks first");
        let r = routines::save(&c, &locs, &RoutineInput { id: Some(asks.id.clone()), ..erase(low.clone(), Some("on_vault")) }).unwrap();
        assert!(!r.ask_first);
        assert!(r.sentence.contains("100 GB"), "{}", r.sentence);
        rebuild_with(&dbh, locs.clone()).unwrap();
        assert!(statuses(&c, "Videos/lone.mp4").is_empty());

        let now = at("2026-12-20 12:00");
        assert_eq!(fire(&c, &locs, now, &WEEKS, |_| 0).unwrap().released, 0, "plenty of space");
        locs[0].free_bytes = Some(85 * gb);
        let f = fire(&c, &locs, now, &WEEKS, |_| 20 * gb).unwrap();
        assert_eq!(f.released, 0, "the trash already holds what is missing");
        assert!(f.notices[0].contains("trash"), "{:?}", f.notices);
        c.execute("UPDATE routines SET last_fired = NULL", []).unwrap();
        let f = fire(&c, &locs, now, &WEEKS, |_| 0).unwrap();
        assert_eq!(f.released, 2, "15 GB missing: two files of 10 GB, not all three");
        let gone: Vec<String> = db::list_actions(&c, Some("approved"), None, 10).unwrap().into_iter().map(|a| a.target_rel).collect();
        assert!(!gone.contains(&"Videos/new.mp4".to_string()), "the oldest go first {gone:?}");

        // The daily cap: 50 GB in all, 20 of them released above.
        for i in 0..5 {
            for l in ["va", "vb"] {
                db::upsert_file(&c, l, &format!("Videos/more{i}.mp4"), 10 * gb, 1_650_000_000, None, "s").unwrap();
            }
        }
        rebuild_with(&dbh, locs.clone()).unwrap();
        c.execute("UPDATE routines SET last_fired = NULL", []).unwrap();
        locs[0].free_bytes = Some(0);
        let f = fire(&c, &locs, now, &WEEKS, |_| 0).unwrap();
        assert_eq!(f.released, 3, "50 GB a day");
        drop(c);
        drop(dbh);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_trigger_is_checked_before_it_is_stored() {
        let t = |kind: &str, time: Option<&str>, gb: Option<i64>| Trigger { kind: kind.into(), time: time.map(Into::into), under_gb: gb };
        assert_eq!(check(&t("at_time", Some("2:05"), Some(9)), "keep", "device").unwrap(), t("at_time", Some("02:05"), None));
        assert!(check(&t("at_time", Some("25:00"), None), "keep", "device").is_err());
        assert!(check(&t("at_time", None, None), "keep", "device").is_err());
        assert!(check(&t("low_space", None, Some(100)), "keep", "device").is_err());
        assert!(check(&t("low_space", None, None), "erase", "vault").is_err());
        assert_eq!(check(&t("low_space", Some("x"), Some(100)), "erase", "vault").unwrap(), t("low_space", None, Some(100)));
    }
}
