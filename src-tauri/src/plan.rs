//! The planner: cross the catalog of every device, staging drive, cloud
//! folder and vault and decide what has to change so that every file in a
//! "to Backup" folder ends up on exactly one vault, up to date, with no two
//! vaults holding the same file, and `Documents` mirrored to the cloud folder.
//!
//! Routing (see docs/PROJECT.md, section 4):
//! - With a staging drive registered, new and changed files from devices and
//!   the cloud folder go to the staging drive first, unless the source and
//!   its vault are both connected: then the copy goes straight to the vault
//!   and the transit drive is left alone (design v4 §8, step 4).
//! - The vault for a device file follows the hierarchy: the Keep routine (or
//!   old backup rule) that matches it, the folder's assigned vault, a Prefer
//!   routine, the vault that already holds that folder, then the vault with
//!   the most free space (marked as a suggestion). A Skip routine (or a
//!   dismissed rule) keeps files out.
//! - Cloud routines add a second copy of matching vault files to the cloud
//!   folder; Erase routines schedule erasures with a due date (design v6).
//! - A staged copy whose vault copy is in place is released (moved to the
//!   staging drive's trash).
//! - Retired vaults are copied straight to a vault in service.
//! - `Documents` on a vault that are missing or older in the cloud folder
//!   are copied there; newer cloud documents flow back like device files.

use crate::db::{self, Db};
use crate::keep::{compare, Copy, Keep, Proof};
use crate::models::*;
use crate::names::VAULT_HAS_IT;
use crate::roles;
use crate::routines::{FileFacts, Router};
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};

const MTIME_TOLERANCE: i64 = 2;
/// Only against a runaway plan: what is over it is not planned, and a drive
/// with more files than this would be backed up in parts.
const MAX_ACTIONS: usize = 300_000;

struct Ctx<'a> {
    vaults: Vec<&'a Location>,
    staging: Option<&'a Location>,
    clouds: Vec<&'a Location>,
    assignments: HashMap<String, String>,
    names: HashMap<&'a str, &'a str>,
    online: HashMap<&'a str, bool>,
    /// Drives whose record is recent enough to justify erasing a copy
    /// elsewhere: connected now, or seen within `FRESH_DAYS`.
    fresh: HashMap<&'a str, bool>,
    /// Routines and old rules, in the order the planner consults them.
    router: Router,
    /// The vault holding the most files of each standard folder.
    neighbours: HashMap<String, (String, i64)>,
    /// Which copy of a duplicate stays.
    keep: Keep,
    /// Copies the owner approved, by the file they are of: (kind, target).
    approved: HashMap<(String, String), Vec<(String, String)>>,
}

/// How long a vault's record stays trustworthy as the copy a routine's erase
/// relies on. (Nothing is erased on a record alone: see `apply`.)
pub const FRESH_DAYS: i64 = 30;

/// True when a location is connected, or was last seen within `FRESH_DAYS`.
pub fn record_is_fresh(l: &Location) -> bool {
    if l.online {
        return true;
    }
    l.last_seen
        .as_deref()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| chrono::Utc::now().signed_duration_since(t.with_timezone(&chrono::Utc)).num_days() <= FRESH_DAYS)
        .unwrap_or(false)
}

impl Ctx<'_> {
    fn name(&self, id: &str) -> &str {
        self.names.get(id).copied().unwrap_or("a drive")
    }

    fn is_online(&self, id: &str) -> bool {
        self.online.get(id).copied().unwrap_or(false)
    }

    fn is_fresh(&self, id: &str) -> bool {
        self.fresh.get(id).copied().unwrap_or(false)
    }

    /// The vault a file should live on, and whether that is the user's
    /// assignment (true) or only a suggestion (false).
    fn vault_for(&self, rel: &str) -> Option<(&Location, bool)> {
        let folder = rel.split('/').next().unwrap_or("");
        if let Some(id) = self.assignments.get(folder) {
            if let Some(v) = self.vaults.iter().find(|v| &v.id == id) {
                return Some((v, true));
            }
        }
        choose_vault(&self.vaults).map(|v| (v, false))
    }

    /// The hierarchy for a device file: the Keep routine (or old rule) that
    /// matches it, the folder's assigned vault, a Prefer routine, the vault
    /// that already holds the folder, then free space. Returns the vault,
    /// the note for the reason and the routine behind the choice.
    fn vault_for_src(&self, conn: &Connection, f: &FileFacts) -> Option<(&Location, String, Option<String>)> {
        let rel = f.rel;
        let folder = rel.split('/').next().unwrap_or("");
        let mut routine: Option<String> = None;
        if let Some(k) = self.router.keep(conn, f) {
            routine = Some(k.id().to_string());
            if let Some(v) = k.routine.action.target_location_id.as_deref().and_then(|vid| self.vaults.iter().find(|v| v.id == vid)) {
                let note = if k.id().starts_with("rule:") {
                    format!("; the rule for {folder} on {} sends it here", self.name(f.location_id))
                } else {
                    format!("; the routine \u{201c}{}\u{201d} sends it here", k.routine.name)
                };
                return Some((v, note, routine));
            }
            if k.routine.action.target.as_deref() == Some("free_space") {
                return choose_vault(&self.vaults).map(|v| (v, format!("; the routine \u{201c}{}\u{201d} picks the vault with the most free space", k.routine.name), routine));
            }
        }
        if let Some((v, true)) = self.vault_for(rel) {
            return Some((v, format!("; {}", self.assignment_note(rel, true)), routine));
        }
        if let Some(p) = self.router.prefer(conn, f) {
            let picked = match p.routine.action.target_location_id.as_deref() {
                Some(vid) => self.vaults.iter().find(|v| v.id == vid).copied(),
                None => choose_vault(&self.vaults),
            };
            if let Some(v) = picked {
                return Some((v, format!("; the routine \u{201c}{}\u{201d} prefers it", p.routine.name), routine.or_else(|| Some(p.id().to_string()))));
            }
        }
        if let Some((vid, n)) = self.neighbours.get(&crate::library::top_folder(rel)) {
            if let Some(v) = self.vaults.iter().find(|v| &v.id == vid) {
                return Some((v, format!("; {} already holds {n} file{} of {folder}; assign a vault for {folder} to change", v.name, if *n == 1 { "" } else { "s" }), routine));
            }
        }
        self.vault_for(rel).map(|(v, a)| (v, format!("; {}", self.assignment_note(rel, a)), routine))
    }

    /// Copies of this file already approved. They stand while the file is
    /// what was approved, so a drive that connects never makes the planner
    /// withdraw a decision in favour of another way there.
    fn approved_for(&self, src: &str, rel: &str) -> &[(String, String)] {
        self.approved.get(&(src.to_string(), rel.to_lowercase())).map(Vec::as_slice).unwrap_or_default()
    }

    fn assignment_note(&self, rel: &str, assigned: bool) -> String {
        let folder = rel.split('/').next().unwrap_or("");
        if assigned {
            format!("{folder} is assigned to this vault")
        } else {
            format!("suggested by free space; assign a vault for {folder} to change")
        }
    }
}

/// Rebuild the plan from the catalog. Online state is resolved against the
/// drives attached right now.
pub fn rebuild(db: &Db) -> Result<usize> {
    let conn = db.conn()?;
    let mut locs = db::list_locations(&conn)?;
    let disks = crate::locations::list_disks();
    for l in locs.iter_mut() {
        crate::locations::resolve(l, &disks);
    }
    drop(conn);
    rebuild_with(db, locs)
}

/// Rebuild the plan for the given locations (their `online` flags are taken
/// as they are).
pub fn rebuild_with(db: &Db, locs: Vec<Location>) -> Result<usize> {
    let conn = db.conn()?;
    // First what the scans mean for the approvals already given.
    crate::approvals::recheck(&conn)?;
    crate::keep_on::arrived(&conn)?;
    crate::keep_on::tidy(&conn)?;
    let vaults: Vec<&Location> = locs.iter().filter(|l| l.kind == roles::VAULT).collect();
    let staging = locs
        .iter()
        .filter(|l| l.kind == roles::STAGING)
        .max_by_key(|l| (l.online, l.free_bytes.unwrap_or(0)));
    let clouds: Vec<&Location> = locs.iter().filter(|l| l.kind == roles::CLOUD).collect();
    let names: HashMap<&str, &str> = locs.iter().map(|l| (l.id.as_str(), l.name.as_str())).collect();
    let online: HashMap<&str, bool> = locs.iter().map(|l| (l.id.as_str(), l.online)).collect();
    let fresh: HashMap<&str, bool> = locs.iter().map(|l| (l.id.as_str(), record_is_fresh(l))).collect();
    let assignments = db::folder_vaults(&conn)?;
    let router = Router::load(&conn)?;
    let neighbours = crate::rules::folder_holders(&conn)?;
    let ctx = Ctx { vaults, staging, clouds, assignments, names, online, fresh, router, neighbours, keep: Keep::load(&conn)?, approved: approved_copies(&conn)? };
    let mut out: Vec<NewAction> = Vec::new();
    if !ctx.vaults.is_empty() || ctx.staging.is_some() {
        route_sources(&conn, &ctx, &mut out)?;
    }
    if !ctx.vaults.is_empty() {
        staging_to_vault(&conn, &ctx, &mut out)?;
        release_staged(&conn, &ctx, &mut out)?;
        vault_duplicates(&conn, &ctx, &mut out)?;
        out.extend(crate::keep_on::to_fetch(&conn, &ctx.keep, |id| ctx.name(id).to_string())?);
    }
    routine_cloud(&conn, &ctx, &mut out)?;
    routine_erases(&conn, &ctx, &mut out)?;
    drop_opposites(&conn, &mut out)?;
    // Twins have no record, so a file elsewhere can look missing beside them:
    // nothing is planned to or from their names (see twins.rs).
    let twins = db::twin_keys(&conn)?;
    if !twins.is_empty() {
        let is_twin = |loc: &str, rel: &str| twins.contains(&(loc.to_string(), crate::twins::key(rel)));
        out.retain(|a| !is_twin(&a.target_location_id, &a.target_rel) && !is_twin(&a.source_location_id, &a.source_rel));
    }
    // A file that was moved on a device and is to follow on its vault: no
    // second copy is proposed while that rename waits (see folders.rs).
    let following: HashSet<String> = conn
        .prepare("SELECT target_rel FROM actions WHERE kind = 'move' AND status = 'approved' AND source_location_id = target_location_id")?
        .query_map([], |r| r.get::<_, String>(0))?
        .map(|r| r.map(|s| crate::twins::key(&s)))
        .collect::<rusqlite::Result<_>>()?;
    if !following.is_empty() {
        out.retain(|a| a.kind != "copy" || !following.contains(&crate::twins::key(&a.source_rel)));
    }
    // Deduplicate on the same key the table enforces.
    let mut seen = HashSet::new();
    out.retain(|a| seen.insert((a.kind.clone(), a.target_location_id.clone(), a.target_rel.clone(), a.source_location_id.clone())));
    cap_fairly(&mut out, MAX_ACTIONS);
    let n = db::replace_pending_actions(&conn, &out)?;
    // Routines that act without asking: their changes wait for the trigger,
    // not for the owner.
    crate::triggers::schedule_plan(&conn, &locs)?;
    Ok(n)
}

/// Over the cap, every kind of change keeps a share (taken in turns) instead
/// of the last passes (cloud copies, duplicate erases) being dropped whole.
fn cap_fairly(out: &mut Vec<NewAction>, cap: usize) {
    if out.len() <= cap {
        return;
    }
    let mut buckets: Vec<(String, std::collections::VecDeque<NewAction>)> = Vec::new();
    for a in out.drain(..) {
        match buckets.iter_mut().find(|(k, _)| *k == a.kind) {
            Some((_, b)) => b.push_back(a),
            None => buckets.push((a.kind.clone(), std::collections::VecDeque::from([a]))),
        }
    }
    'fill: loop {
        let mut any = false;
        for (_, b) in buckets.iter_mut() {
            if let Some(a) = b.pop_front() {
                out.push(a);
                any = true;
                if out.len() == cap {
                    break 'fill;
                }
            }
        }
        if !any {
            break;
        }
    }
}

fn approved_copies(conn: &Connection) -> Result<HashMap<(String, String), Vec<(String, String)>>> {
    let mut out: HashMap<(String, String), Vec<(String, String)>> = HashMap::new();
    let mut st = conn.prepare("SELECT source_location_id, source_rel, kind, target_location_id FROM actions WHERE status = 'approved' AND kind IN ('copy', 'replace') AND source_rel = target_rel COLLATE NOCASE")?;
    for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))? {
        let (src, rel, kind, target) = row?;
        out.entry((src, rel.to_lowercase())).or_default().push((kind, target));
    }
    Ok(out)
}

/// Fallback when no vault is assigned for a folder: the connected vault with
/// the most free space, else the one with the most free space last seen.
fn choose_vault<'a>(vaults: &[&'a Location]) -> Option<&'a Location> {
    vaults.iter().copied().max_by_key(|v| (v.online, v.free_bytes.unwrap_or(0)))
}

fn when(mtime: i64) -> String {
    chrono::DateTime::from_timestamp(mtime, 0)
        .map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| mtime.to_string())
}

fn up_to_date(existing: Option<(i64, i64)>, size: i64, mtime: i64) -> bool {
    matches!(existing, Some((s, m)) if s == size && m >= mtime - MTIME_TOLERANCE)
}

fn action(kind: &str, target: &str, rel: &str, source: &str, size: i64, reason: String) -> NewAction {
    NewAction {
        kind: kind.into(),
        target_location_id: target.into(),
        target_rel: rel.into(),
        source_location_id: source.into(),
        source_rel: rel.into(),
        size,
        reason,
        routine_id: None,
        due_at: None,
        proof: String::new(),
    }
}

/// Devices, the cloud folder (Documents only) and retired vaults: anything
/// not on a vault up to date goes to staging, or straight to a vault.
fn route_sources(conn: &Connection, ctx: &Ctx, out: &mut Vec<NewAction>) -> Result<()> {
    let mut candidates = conn.prepare(&format!(
        "SELECT d.location_id, d.rel_path, d.size, d.mtime, ld.kind, ld.retired_vault
         FROM files d JOIN locations ld ON ld.id = d.location_id
         WHERE (ld.kind IN ('device') OR ld.retired_vault = 1 OR (ld.kind = 'cloud' AND d.rel_path LIKE 'Documents/%'))
           AND NOT EXISTS (
            SELECT 1 FROM files v JOIN locations lv ON lv.id = v.location_id
            WHERE lv.kind = 'vault' AND v.rel_path = d.rel_path
              AND v.size = d.size AND v.mtime >= d.mtime - ?1)
           AND NOT {VAULT_HAS_IT}
           AND NOT EXISTS (
            SELECT 1 FROM actions r WHERE r.status = 'rejected'
              AND r.source_location_id = d.location_id AND r.source_rel = d.rel_path)
         ORDER BY d.rel_path LIMIT ?2",
    ))?;
    let mut vault_holders = conn.prepare(
        "SELECT v.location_id, v.size, v.mtime FROM files v JOIN locations lv ON lv.id = v.location_id
         WHERE lv.kind = 'vault' AND v.rel_path = ?1",
    )?;
    let mut one = conn.prepare("SELECT size, mtime FROM files WHERE location_id = ?1 AND rel_path = ?2")?;
    let rows: Vec<(String, String, i64, i64, String, i64)> = candidates
        .query_map(params![MTIME_TOLERANCE, MAX_ACTIONS as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (src_id, rel, size, mtime, src_kind, retired) in rows {
        let src_online = ctx.is_online(&src_id);
        let facts = FileFacts { location_id: &src_id, location_kind: &src_kind, rel: &rel, size, mtime, hash: None };
        if ctx.router.skips(conn, &facts) {
            continue; // a Skip routine, or a dismissed rule, keeps it out
        }
        let origin = if retired != 0 {
            format!("retired vault {}", ctx.name(&src_id))
        } else if src_kind == roles::CLOUD {
            format!("cloud folder {}", ctx.name(&src_id))
        } else {
            ctx.name(&src_id).to_string()
        };
        let existing: Vec<(String, i64, i64)> = vault_holders
            .query_map(params![rel], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let holder = existing.iter().max_by_key(|e| (e.2, e.1));
        if let Some((vid, _, vmtime)) = holder {
            if *vmtime > mtime + MTIME_TOLERANCE {
                // The vault has a newer, different version (same-size older
                // copies never get here: the candidate query treats them as
                // covered). Devices and the cloud folder get a visible
                // conflict the user decides (keep the vault's, or replace
                // it); retired vaults simply have nothing to add.
                if retired == 0 {
                    out.push(action(
                        "conflict",
                        vid,
                        &rel,
                        &src_id,
                        size,
                        format!(
                            "The vault's copy is newer than the one on {origin} (vault {}, {origin} {}). Keep the vault's copy, or replace it with this one.",
                            when(*vmtime),
                            when(mtime)
                        ),
                    ));
                }
                continue;
            }
        }
        let is_update = holder.is_some();
        let direct_kind = if is_update { "replace" } else { "copy" };
        let direct_reason = |via: &str| {
            if retired != 0 {
                format!("Only on {origin}; move it to a vault that stays in service")
            } else if is_update {
                format!("Newer version on {origin}; the vault copy is outdated{via}")
            } else {
                format!("Not on any vault yet (from {origin}){via}")
            }
        };
        // Where would it go on a vault?
        let vault_target: Option<(&Location, String, Option<String>)> = match holder {
            Some((vid, _, _)) => ctx.vaults.iter().find(|v| &v.id == vid).map(|v| (*v, String::new(), None)),
            None if src_kind == roles::DEVICE => ctx.vault_for_src(conn, &facts),
            None => ctx.vault_for(&rel).map(|(v, assigned)| (v, format!("; {}", ctx.assignment_note(&rel, assigned)), None)),
        };
        let routine_id = vault_target.as_ref().and_then(|t| t.2.clone());

        // What the owner already approved for this file stays, unless it goes
        // to a vault the folder or a routine has been turned away from since.
        let decided = holder.is_some() || routine_id.is_some() || ctx.assignments.contains_key(rel.split('/').next().unwrap_or(""));
        let mut standing = false; // approved, and its drive is here or no quicker way is
        for (kind, target) in ctx.approved_for(&src_id, &rel) {
            let to_stage = ctx.staging.is_some_and(|s| s.id == *target);
            let to_vault = ctx.vaults.iter().any(|v| v.id == *target);
            if !(to_stage && retired == 0 || to_vault) || (to_vault && decided && vault_target.as_ref().is_some_and(|t| t.0.id != *target)) {
                continue;
            }
            let mut a = action(kind, target, &rel, &src_id, size, if to_stage { format!("To the staging drive, from {origin}") } else { direct_reason("") });
            a.routine_id = routine_id.clone();
            out.push(a);
            standing |= ctx.is_online(target) || !(src_online && vault_target.as_ref().is_some_and(|t| t.0.online));
        }
        if standing {
            continue;
        }

        let via_staging = ctx.staging.filter(|_| retired == 0);
        match via_staging {
            Some(stage) => {
                let on_stage = one.query_row(params![stage.id, rel], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).ok();
                if up_to_date(on_stage, size, mtime) {
                    continue; // staged already: staging_to_vault takes it from here
                }
                // Source and vault both connected: straight to the vault, the
                // transit drive is left alone (design v4 §8, step 4).
                if let Some((v, note, _)) = &vault_target {
                    if src_online && v.online {
                        let via = if stage.online { "" } else { " (direct: the staging drive is not needed while both are connected)" };
                        let mut a = action(direct_kind, &v.id, &rel, &src_id, size, format!("{}{}{}", direct_reason(""), note, via));
                        a.routine_id = routine_id;
                        out.push(a);
                        continue;
                    }
                }
                let kind = if on_stage.is_some() { "replace" } else { "copy" };
                let what = if is_update { "newer version" } else { "new file" };
                let mut a = action(kind, &stage.id, &rel, &src_id, size, format!("To the staging drive: {what} from {origin}, not on any vault yet"));
                a.routine_id = routine_id;
                out.push(a);
            }
            None => {
                if let Some((v, note, _)) = &vault_target {
                    let mut a = action(direct_kind, &v.id, &rel, &src_id, size, format!("{}{}", direct_reason(""), note));
                    a.routine_id = routine_id;
                    out.push(a);
                }
            }
        }
    }
    Ok(())
}

/// Staged files not on a vault up to date: copy or update on the vault.
fn staging_to_vault(conn: &Connection, ctx: &Ctx, out: &mut Vec<NewAction>) -> Result<()> {
    let Some(stage) = ctx.staging else { return Ok(()) };
    let mut candidates = conn.prepare(&format!(
        "SELECT d.rel_path, d.size, d.mtime FROM files d
         WHERE d.location_id = ?1 AND NOT EXISTS (
            SELECT 1 FROM files v JOIN locations lv ON lv.id = v.location_id
            WHERE lv.kind = 'vault' AND v.rel_path = d.rel_path
              AND v.size = d.size AND v.mtime >= d.mtime - ?2)
           AND NOT {VAULT_HAS_IT}
           AND NOT EXISTS (
            SELECT 1 FROM actions r WHERE r.status = 'rejected' AND r.kind <> 'release'
              AND r.source_location_id = d.location_id AND r.source_rel = d.rel_path)
         ORDER BY d.rel_path LIMIT ?3",
    ))?;
    let mut vault_holders = conn.prepare(
        "SELECT v.location_id, v.size, v.mtime FROM files v JOIN locations lv ON lv.id = v.location_id
         WHERE lv.kind = 'vault' AND v.rel_path = ?1",
    )?;
    let rows: Vec<(String, i64, i64)> = candidates
        .query_map(params![stage.id, MTIME_TOLERANCE, MAX_ACTIONS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let stage_name = ctx.name(&stage.id);
    for (rel, size, mtime) in rows {
        let existing: Vec<(String, i64, i64)> = vault_holders
            .query_map(params![rel], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if let Some((vid, _, vmtime)) = existing.iter().max_by_key(|e| (e.2, e.1)) {
            if *vmtime > mtime + MTIME_TOLERANCE {
                out.push(action(
                    "conflict",
                    vid,
                    &rel,
                    &stage.id,
                    size,
                    format!(
                        "The vault's copy is newer than the staged one (vault {}, staging drive {stage_name} {}). Keep the vault's copy, or replace it with the staged one.",
                        when(*vmtime),
                        when(mtime)
                    ),
                ));
                continue;
            }
            out.push(action("replace", vid, &rel, &stage.id, size, format!("Newer version waiting on the staging drive {stage_name}; the vault copy is outdated")));
        } else if let Some((v, assigned)) = ctx.vault_for(&rel) {
            // An approved copy keeps its vault while the vault was only a suggestion.
            let v = ctx.approved_for(&stage.id, &rel).iter().find_map(|(_, t)| ctx.vaults.iter().find(|x| !assigned && x.id == *t).copied()).unwrap_or(v);
            out.push(action("copy", &v.id, &rel, &stage.id, size, format!("From the staging drive {stage_name}; {}", ctx.assignment_note(&rel, assigned))));
        }
    }
    Ok(())
}

/// Staged files whose vault copy is in place: release the staged copy.
fn release_staged(conn: &Connection, ctx: &Ctx, out: &mut Vec<NewAction>) -> Result<()> {
    let Some(stage) = ctx.staging else { return Ok(()) };
    // By path, then under the name the vault's copy had before.
    let mut done = conn.prepare(
        "WITH done AS (
            SELECT d.location_id, d.rel_path, d.size, v.location_id AS vault, v.rel_path AS there FROM files d
            JOIN files v ON v.rel_path = d.rel_path AND v.size = d.size AND v.mtime >= d.mtime - ?2
            WHERE d.location_id = ?1
            UNION
            SELECT d.location_id, d.rel_path, d.size, v.location_id, v.rel_path FROM files d
            JOIN names n ON n.was = d.rel_path
            JOIN files v ON v.location_id = n.location_id AND v.rel_path = n.rel_path AND v.size = d.size
                AND (v.hash = d.hash OR (n.sure = 1 AND (v.hash IS NULL OR d.hash IS NULL) AND v.mtime >= d.mtime - ?2))
            WHERE d.location_id = ?1)
         SELECT d.rel_path, d.size, d.vault, d.there FROM done d
         JOIN locations lv ON lv.id = d.vault AND lv.kind = 'vault'
         WHERE NOT EXISTS (
            SELECT 1 FROM actions r WHERE r.status = 'rejected' AND r.kind = 'release'
              AND r.target_location_id = d.location_id AND r.target_rel = d.rel_path)
         ORDER BY d.rel_path LIMIT ?3",
    )?;
    let rows: Vec<(String, i64, String, String)> = done
        .query_map(params![stage.id, MTIME_TOLERANCE, MAX_ACTIONS as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (rel, size, vault_id, there) in rows {
        out.push(NewAction {
            kind: "release".into(),
            target_location_id: stage.id.clone(),
            target_rel: rel,
            // The vault that holds the copy, so the release can be re-checked.
            source_location_id: vault_id.clone(),
            source_rel: there,
            size,
            reason: format!("Already on vault {}; the staged copy goes to the staging drive's trash", ctx.name(&vault_id)),
            ..Default::default()
        });
    }
    Ok(())
}

/// Cloud routines: a second copy in the cloud folder of the vault files
/// they match, kept up to date like `Documents`.
fn routine_cloud(conn: &Connection, ctx: &Ctx, out: &mut Vec<NewAction>) -> Result<()> {
    if ctx.clouds.is_empty() {
        return Ok(());
    }
    let mut one = conn.prepare("SELECT size, mtime FROM files WHERE location_id = ?1 AND rel_path = ?2")?;
    let mut rejected = conn.prepare("SELECT 1 FROM actions WHERE status = 'rejected' AND target_location_id = ?1 AND target_rel = ?2 LIMIT 1")?;
    // The cloud folder was sorted while this vault was away: it has the file
    // under the new name, and the vault's is about to follow.
    let mut ahead = conn.prepare(
        "SELECT EXISTS(SELECT 1 FROM names n JOIN files f ON f.location_id = n.location_id AND f.rel_path = n.rel_path
            WHERE n.location_id = ?1 AND n.was = ?2 AND f.size = ?3 AND ABS(f.mtime - ?4) <= ?5)
         OR EXISTS(SELECT 1 FROM actions WHERE kind = 'move' AND status = 'approved' AND source_location_id = ?6 AND source_rel = ?2 COLLATE NOCASE)",
    )?;
    for c in ctx.router.of_kind("cloud") {
        for (vault_id, kind, rel, size, mtime) in c.candidates(conn, MAX_ACTIONS)? {
            if kind != roles::VAULT || !ctx.vaults.iter().any(|v| v.id == vault_id && !v.retired_vault) {
                continue;
            }
            for cloud in &ctx.clouds {
                if rejected.exists(params![cloud.id, rel])? {
                    continue;
                }
                let in_cloud = one.query_row(params![cloud.id, rel], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).ok();
                if up_to_date(in_cloud, size, mtime) {
                    continue;
                }
                if in_cloud.is_none() && ahead.query_row(params![cloud.id, rel, size, mtime, MTIME_TOLERANCE, vault_id], |r| r.get(0))? {
                    continue;
                }
                // There already, under the name it had.
                let mut before = ctx.keep.was.of(&vault_id, &rel).iter().filter_map(|w| one.query_row(params![cloud.id, w], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))).ok());
                if before.any(|(s, m)| s == size && (m - mtime).abs() <= MTIME_TOLERANCE) {
                    continue;
                }
                if let Some((_, cm)) = in_cloud {
                    if cm > mtime + MTIME_TOLERANCE {
                        continue; // the cloud copy is newer
                    }
                }
                let kind = if in_cloud.is_some() { "replace" } else { "copy" };
                let mut a = action(kind, &cloud.id, &rel, &vault_id, size, format!("Second copy (routine \u{201c}{}\u{201d}): from vault {} to the cloud folder", c.routine.name, ctx.name(&vault_id)));
                a.routine_id = Some(c.id().to_string());
                out.push(a);
            }
        }
    }
    Ok(())
}

/// Erase routines: the matching files on a vault, the staging drive or the
/// cloud folder go to that drive's trash, on or after their due date. A
/// copy on another vault, when there is one, is recorded as the keeper and
/// is never erased by the same routine in the same pass (it goes in the
/// next, once it stands alone). With the "already on a vault" condition a
/// file without such a copy is left alone; without it, it goes, standing
/// for itself.
fn routine_erases(conn: &Connection, ctx: &Ctx, out: &mut Vec<NewAction>) -> Result<()> {
    let mut rejected = conn.prepare("SELECT 1 FROM actions WHERE status = 'rejected' AND kind = 'delete' AND target_location_id = ?1 AND target_rel = ?2 LIMIT 1")?;
    for c in ctx.router.of_kind("erase") {
        let needs_copy = c.routine.matcher.copies.as_deref() == Some("on_vault");
        let mut keepers: HashSet<(String, String)> = HashSet::new();
        let mut n = 0usize;
        for (loc, kind, rel, size, mtime) in c.candidates(conn, crate::routines::ERASE_CAP * 2)? {
            if !matches!(kind.as_str(), roles::VAULT | roles::STAGING | roles::CLOUD) || rejected.exists(params![loc, rel])? {
                continue;
            }
            if keepers.contains(&(loc.clone(), rel.to_lowercase())) {
                continue; // this copy justifies an earlier erase
            }
            // In a folder the owner leaves alone, or one of two they keep.
            let own = Copy { location_id: loc.clone(), rel: rel.clone(), size, mtime, ..Default::default() };
            if ctx.keep.left(&own) || ctx.keep.has_partner(&own) {
                continue;
            }
            let f = FileFacts { location_id: &loc, location_kind: &kind, rel: &rel, size, mtime, hash: None };
            let keeper = crate::routines::keeper_for(conn, &f)?.filter(|k| ctx.is_fresh(k));
            let (source, why) = match keeper {
                Some(k) => {
                    keepers.insert((k.clone(), rel.to_lowercase()));
                    let name = ctx.name(&k).to_string();
                    (k, format!("; a copy is on {name}"))
                }
                None if needs_copy => continue, // the condition asked for a copy; none can be checked
                None => (loc.clone(), "; no other copy on a vault".to_string()),
            };
            let due = c.due_at(mtime);
            out.push(NewAction {
                kind: "delete".into(),
                target_location_id: loc.clone(),
                target_rel: rel.clone(),
                source_location_id: source,
                source_rel: rel.clone(),
                size,
                reason: format!("Routine \u{201c}{}\u{201d}{why}{}", c.routine.name, due.as_deref().map(|d| format!("; due {}", &d[..10])).unwrap_or_default()),
                routine_id: Some(c.id().to_string()),
                due_at: due,
                proof: String::new(),
            });
            n += 1;
            if n >= crate::routines::ERASE_CAP {
                break;
            }
        }
    }
    Ok(())
}

/// The same file on two or more vaults: one copy stays (see `keep`), the
/// others are proposed for the trash. Files whose names and checksums match
/// (under different names they are listed in Find, for the owner); and files at
/// the same path that nothing tells apart yet, which are read in full before
/// anything is erased. Files known to differ are versions, not copies: Find
/// lists them, nothing is proposed.
fn vault_duplicates(conn: &Connection, ctx: &Ctx, out: &mut Vec<NewAction>) -> Result<()> {
    let row = |r: &rusqlite::Row| Ok(Copy { location_id: r.get(0)?, rel: r.get(1)?, size: r.get(2)?, mtime: r.get(3)?, hash: r.get(4)?, ends: r.get(5)? });
    const COLS: &str = "f.location_id, f.rel_path, f.size, f.mtime, f.hash, f.fingerprint";
    // What goes, and what others go for: a file is never both.
    let mut going: HashSet<(String, String)> = HashSet::new();
    let mut kept: HashSet<(String, String)> = HashSet::new();
    let key = |c: &Copy| (c.location_id.clone(), c.rel.to_lowercase());
    let mut settle = |mut copies: Vec<Copy>, proof: Proof, out: &mut Vec<NewAction>| {
        // Those that wait for a copy on another drive stay until it is there.
        // So do those the owner made on purpose.
        copies.retain(|c| ctx.keep.held(c).is_none() && !ctx.keep.left(c));
        let copies = &copies[..];
        let Some(keep) = ctx.keep.choose(copies).map(|i| &copies[i]) else { return };
        if going.contains(&key(keep)) {
            return;
        }
        for c in copies {
            if c.location_id == keep.location_id || kept.contains(&key(c)) || going.contains(&key(c)) || !ctx.keep.same_name(keep, c) || ctx.keep.both(keep, c) || ctx.keep.stays_beside(c, keep, copies) {
                continue; // copies inside the kept vault are a within-drive matter
            }
            going.insert(key(c));
            kept.insert(key(keep));
            let keep_name = ctx.name(&keep.location_id);
            out.push(NewAction {
                kind: "delete".into(),
                target_location_id: c.location_id.clone(),
                target_rel: c.rel.clone(),
                // The keeper, so the erase can be re-checked against it.
                source_location_id: keep.location_id.clone(),
                source_rel: keep.rel.clone(),
                size: c.size,
                reason: match proof {
                    Proof::Same => match ctx.keep.was.called(&keep.location_id, &keep.rel, &c.rel) {
                        Some(_) => format!("Same content as {keep_name}: {}, which had this name before", keep.rel),
                        None => format!("Same content as {keep_name}: {}", keep.rel),
                    },
                    _ => format!("Likely the same as on {keep_name}; both are read in full before this one is erased"),
                },
                proof: proof.as_str().into(),
                ..Default::default()
            });
        }
    };

    let hashes: Vec<String> = conn
        .prepare(
            "SELECT f.hash FROM files f JOIN locations l ON l.id = f.location_id
             WHERE l.kind = 'vault' AND f.hash IS NOT NULL AND f.size > 0
             GROUP BY f.hash HAVING COUNT(DISTINCT f.location_id) > 1
               AND f.hash NOT IN (
                SELECT rf.hash FROM actions r JOIN files rf ON rf.location_id = r.target_location_id AND rf.rel_path = r.target_rel
                WHERE r.status = 'rejected' AND r.kind = 'delete' AND rf.hash IS NOT NULL)
             LIMIT ?1",
        )?
        .query_map(params![MAX_ACTIONS as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut rows = conn.prepare(&format!("SELECT {COLS} FROM files f JOIN locations l ON l.id = f.location_id WHERE l.kind = 'vault' AND f.hash = ?1 AND NOT EXISTS (SELECT 1 FROM mismatches m WHERE m.location_id = f.location_id AND m.rel_path = f.rel_path)"))?;
    for hash in hashes {
        let copies: Vec<Copy> = rows.query_map(params![hash], row)?.collect::<rusqlite::Result<_>>()?;
        for copies in crate::keep::by_name(&copies, &ctx.keep.was) {
            settle(copies, Proof::Same, out);
        }
    }

    let paths: Vec<String> = conn
        .prepare(
            "SELECT f.rel_path FROM files f JOIN locations l ON l.id = f.location_id
             WHERE l.kind = 'vault' GROUP BY f.rel_path HAVING COUNT(DISTINCT f.location_id) > 1 AND SUM(f.hash IS NULL) > 0
               AND f.rel_path NOT IN (SELECT r.target_rel FROM actions r WHERE r.status = 'rejected' AND r.kind = 'delete')
             LIMIT ?1",
        )?
        .query_map(params![MAX_ACTIONS as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut rows = conn.prepare(&format!("SELECT {COLS} FROM files f JOIN locations l ON l.id = f.location_id WHERE l.kind = 'vault' AND f.rel_path = ?1 AND NOT EXISTS (SELECT 1 FROM mismatches m WHERE m.location_id = f.location_id AND m.rel_path = f.rel_path)"))?;
    for rel in paths {
        let copies: Vec<Copy> = rows.query_map(params![rel], row)?.collect::<rusqlite::Result<_>>()?;
        for group in alike(copies) {
            settle(group, Proof::Likely, out);
        }
    }
    Ok(())
}

/// The files at one path, split so that no group holds two known to differ.
pub fn alike(copies: Vec<Copy>) -> Vec<Vec<Copy>> {
    let mut groups: Vec<Vec<Copy>> = Vec::new();
    for c in copies {
        match groups.iter_mut().find(|g| g.iter().all(|o| compare(o, &c) != Proof::Different)) {
            Some(g) => g.push(c),
            None => groups.push(vec![c]),
        }
    }
    groups.retain(|g| g.len() > 1);
    groups
}

/// Two copies never go for each other's sake. What the owner asked for on
/// Find, and what a routine erases, come before the planner's own proposal.
fn drop_opposites(conn: &Connection, out: &mut Vec<NewAction>) -> Result<()> {
    type File = (String, String);
    let mut erased: HashSet<File> = HashSet::new();
    let mut kept: HashSet<File> = HashSet::new();
    let mut st = conn.prepare("SELECT target_location_id, target_rel, source_location_id, source_rel FROM actions WHERE kind = 'delete' AND seen_stamp = 'user' AND status IN ('pending', 'approved')")?;
    for row in st.query_map([], |r| Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?), (r.get::<_, String>(2)?, r.get::<_, String>(3)?))))? {
        let (t, s) = row?;
        erased.insert((t.0, t.1.to_lowercase()));
        kept.insert((s.0, s.1.to_lowercase()));
    }
    for a in out.iter().filter(|a| a.kind == "delete" && a.routine_id.is_some()) {
        erased.insert((a.target_location_id.clone(), a.target_rel.to_lowercase()));
    }
    if erased.is_empty() {
        return Ok(());
    }
    out.retain(|a| {
        a.kind != "delete"
            || a.routine_id.is_some()
            || (!erased.contains(&(a.source_location_id.clone(), a.source_rel.to_lowercase())) && !kept.contains(&(a.target_location_id.clone(), a.target_rel.to_lowercase())))
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    /// Times a rebuild on a copy of a real catalog, never the catalog itself.
    #[test]
    #[ignore]
    fn real_plan() {
        let Ok(dir) = std::env::var("VB_CATALOG_DIR") else { return };
        let t = std::time::Instant::now();
        let dbh = Db::open(std::path::Path::new(&dir)).unwrap();
        println!("open {:?}", t.elapsed());
        let c = dbh.conn().unwrap();
        let mut locs = db::list_locations(&c).unwrap();
        locs.iter_mut().for_each(|l| l.online = true);
        for round in 1..=2 {
            let t = std::time::Instant::now();
            let n = rebuild_with(&dbh, locs.clone()).unwrap();
            println!("rebuild {round}: {n} changes, {:?}", t.elapsed());
        }
        let t = std::time::Instant::now();
        db::plan_summary(&c, &locs).unwrap();
        println!("summary {:?}", t.elapsed());
        for l in locs.iter().filter(|l| l.kind == roles::DEVICE) {
            let t = std::time::Instant::now();
            let r = crate::rules::device_report(&c, &locs, &l.id).unwrap();
            println!("report: {} files wait, {:?}", r.waiting_files, t.elapsed());
        }
    }

    /// 20,000 files on a device beside a long list of changes: a question to
    /// the whole list for each file took half an hour.
    #[test]
    fn a_long_list_of_changes_does_not_slow_the_plan() {
        let (dbh, c) = {
            let d = Db::open(&std::env::temp_dir().join(format!("vault-backup-long-{}", uuid::Uuid::new_v4()))).unwrap();
            let c = d.conn().unwrap();
            (d, c)
        };
        let locs = vec![loc("d", "device", 0, true), loc("v", "vault", 1 << 40, true)];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        c.execute_batch("BEGIN").unwrap();
        for i in 0..20_000 {
            db::upsert_file(&c, "d", &format!("Pictures/{i}.jpg"), 10 + i, 1_600_000_000, None, "s").unwrap();
        }
        c.execute_batch("COMMIT").unwrap();
        assert_eq!(rebuild_with(&dbh, locs.clone()).unwrap(), 20_000);
        c.execute("UPDATE actions SET status = 'approved'", []).unwrap();
        for sql in [
            "SELECT 1 FROM files d WHERE NOT EXISTS (SELECT 1 FROM actions r WHERE r.status = 'rejected' AND r.source_location_id = d.location_id AND r.source_rel = d.rel_path)",
            "SELECT 1 FROM actions WHERE status = 'rejected' AND target_location_id = ?1 AND target_rel = ?2 LIMIT 1",
        ] {
            let mut st = c.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let n = st.parameter_count();
            let steps: Vec<String> = st.query_map(rusqlite::params_from_iter(vec!["x"; n]), |r| r.get(3)).unwrap().map(Result::unwrap).collect();
            assert!(steps.iter().any(|s| s.contains("idx_actions_")), "{steps:?}");
        }
        assert_eq!(rebuild_with(&dbh, locs).unwrap(), 20_000);
    }

    /// Sorted into Unprocessed by the app: asked again under the new path.
    #[test]
    fn what_was_planned_for_a_sorted_folder_is_planned_anew() {
        let dbh = Db::open(&std::env::temp_dir().join(format!("vault-backup-sorted-{}", uuid::Uuid::new_v4()))).unwrap();
        let c = dbh.conn().unwrap();
        let locs = vec![loc("d", "device", 0, true), loc("v", "vault", 1 << 40, true)];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let files = ["Trip/a.jpg", "Trip 2/b.jpg", "Pictures/c.jpg", "loose.txt"];
        for f in files {
            db::upsert_file(&c, "d", f, 5, 1_600_000_000, None, "s").unwrap();
        }
        rebuild_with(&dbh, locs.clone()).unwrap();
        c.execute("UPDATE actions SET status = 'approved'", []).unwrap();
        for name in ["trip", "loose.txt"] {
            assert_eq!(db::forget_moved(&c, "d", name).unwrap(), 1, "{name}");
        }
        for (from, to) in [("Trip/a.jpg", "Unprocessed/Trip/a.jpg"), ("loose.txt", "Unprocessed/loose.txt")] {
            c.execute("UPDATE files SET rel_path = ?2 WHERE rel_path = ?1", params![from, to]).unwrap();
        }
        rebuild_with(&dbh, locs).unwrap();
        let mut st = c.prepare("SELECT target_rel || ' ' || status FROM actions ORDER BY 1").unwrap();
        let now: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        assert_eq!(now, ["Pictures/c.jpg approved", "Trip 2/b.jpg approved", "Unprocessed/Trip/a.jpg pending", "Unprocessed/loose.txt pending"]);
    }

    fn loc(id: &str, kind: &str, free: i64, online: bool) -> Location {
        Location {
            id: id.into(),
            name: id.to_uppercase(),
            kind: kind.into(),
            root_path: format!("X:\\{id}"),
            free_bytes: Some(free),
            last_seen: online.then(db::now),
            created_at: db::now(),
            online,
            ..Default::default()
        }
    }

    fn find<'a>(actions: &'a [Action], kind: &str, target: &str, rel: &str) -> Option<&'a Action> {
        actions.iter().find(|a| a.kind == kind && a.target_location_id == target && a.target_rel == rel)
    }

    #[test]
    fn planner_without_staging_covers_backup_and_vault_duplicates() {
        let dir = std::env::temp_dir().join(format!("vault-backup-plan-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        let mut locs = vec![loc("phone", "device", 0, true), loc("vaulta", "vault", 500, true), loc("vaultb", "vault", 900, false)];
        // Vault B is away: its record is enough to plan with (and `apply`
        // waits for it).
        locs[2].last_seen = Some(db::now());
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let rebuild = |db: &Db| rebuild_with(db, locs.clone());
        let t = 1_700_000_000;
        // device files
        db::upsert_file(&c, "phone", "Pictures/new.jpg", 10, t, None, "s").unwrap();          // on no vault -> copy to vaulta (online beats free)
        db::upsert_file(&c, "phone", "Documents/report.docx", 20, t + 100, None, "s").unwrap(); // vault a older -> replace on a
        db::upsert_file(&c, "phone", "Music/song.mp3", 30, t, None, "s").unwrap();             // vault a same -> nothing
        db::upsert_file(&c, "phone", "Documents/old.txt", 6, t - 100, None, "s").unwrap();     // vault newer and different -> conflict to decide
        // vault files
        db::upsert_file(&c, "vaulta", "Documents/report.docx", 19, t, None, "s").unwrap();
        db::upsert_file(&c, "vaulta", "Music/song.mp3", 30, t + 1, None, "s").unwrap();
        db::upsert_file(&c, "vaulta", "Documents/old.txt", 5, t, None, "s").unwrap();
        // same path and size on both vaults, nothing read yet, b is older -> delete on a
        db::upsert_file(&c, "vaulta", "Videos/clip.mp4", 100, t + 50, None, "s").unwrap();
        db::upsert_file(&c, "vaultb", "Videos/clip.mp4", 100, t, None, "s").unwrap();
        // same path, other size: two versions, for the owner alone to decide
        db::upsert_file(&c, "vaulta", "Videos/cut.mp4", 90, t, None, "s").unwrap();
        db::upsert_file(&c, "vaultb", "Videos/cut.mp4", 95, t + 50, None, "s").unwrap();
        // identical content, one in Unprocessed -> delete the Unprocessed one on b
        db::upsert_file(&c, "vaulta", "Pictures/holiday.jpg", 40, t, Some("HH"), "s").unwrap();
        db::upsert_file(&c, "vaultb", "Unprocessed/holiday (1).jpg", 40, t + 10, Some("HH"), "s").unwrap();
        // the same under another name -> left to the owner, under Find
        db::upsert_file(&c, "vaultb", "Unprocessed/IMG_1.jpg", 40, t + 10, Some("HH"), "s").unwrap();

        let n = rebuild(&db).unwrap();
        assert_eq!(n, 5);
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        let conflict = find(&actions, "conflict", "vaulta", "Documents/old.txt").expect("older device copy is a conflict");
        assert!(conflict.reason.contains("newer than the one on PHONE"), "{}", conflict.reason);
        let new = find(&actions, "copy", "vaulta", "Pictures/new.jpg").expect("suggested vault");
        assert!(new.reason.contains("already holds 1 file of Pictures"), "{}", new.reason);
        assert!(find(&actions, "replace", "vaulta", "Documents/report.docx").is_some());
        let clip_delete = find(&actions, "delete", "vaulta", "Videos/clip.mp4").expect("the copy that is not kept");
        assert_eq!(clip_delete.proof, "likely");
        assert_eq!((clip_delete.source_location_id.as_str(), clip_delete.source_rel.as_str()), ("vaultb", "Videos/clip.mp4"), "the keeper is recorded");
        assert!(find(&actions, "delete", "vaultb", "Unprocessed/holiday (1).jpg").is_some());
        assert!(find(&actions, "delete", "vaultb", "Unprocessed/IMG_1.jpg").is_none());
        assert!(actions.iter().all(|a| a.status == "pending"));
        // Approve all leaves the conflict to its own click.
        assert_eq!(db::set_actions_status_for_vault(&c, "vaulta", "pending", "approved").unwrap(), 3, "copy, replace and the likely copy");
        db::set_actions_status_for_vault(&c, "vaulta", "approved", "pending").unwrap();

        // Assigning Pictures to vault B moves the proposal there.
        db::set_folder_vault(&c, "Pictures", Some("vaultb")).unwrap();
        rebuild(&db).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        let new = find(&actions, "copy", "vaultb", "Pictures/new.jpg").expect("assigned vault");
        assert!(new.reason.contains("assigned to this vault"));
        assert!(find(&actions, "copy", "vaulta", "Pictures/new.jpg").is_none());

        // Decisions survive a rebuild; stale proposals disappear.
        let clip = find(&actions, "delete", "vaulta", "Videos/clip.mp4").unwrap().id;
        db::set_actions_status(&c, &[clip], "approved").unwrap();
        db::delete_file(&c, "phone", "Pictures/new.jpg").unwrap();
        rebuild(&db).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        assert_eq!(actions.len(), 4);
        assert_eq!(actions.iter().find(|a| a.id == clip).unwrap().status, "approved");
        let summary = db::plan_summary(&c, &db::list_locations(&c).unwrap()).unwrap();
        assert_eq!((summary.pending, summary.approved), (3, 1));
        // "Keep the vault's" is a rejection that survives rebuilds.
        let conflict = find(&actions, "conflict", "vaulta", "Documents/old.txt").unwrap().id;
        db::set_actions_status(&c, &[conflict], "rejected").unwrap();
        rebuild(&db).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        assert_eq!(actions.iter().find(|a| a.id == conflict).unwrap().status, "rejected");
        drop(c);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn staging_flow_routes_release_and_direct_exception() {
        let dir = std::env::temp_dir().join(format!("vault-backup-plan2-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        let mut old = loc("oldvault", "ignored", 0, false);
        old.retired_vault = true;
        let mut locs = vec![loc("usb", "device", 0, true), loc("stage", "staging", 100, true), loc("vaulta", "vault", 500, true), old];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let t = 1_700_000_000;
        db::upsert_file(&c, "usb", "Pictures/a.jpg", 10, t, None, "s").unwrap();   // staged already -> staging proposes the vault copy
        db::upsert_file(&c, "stage", "Pictures/a.jpg", 10, t, None, "s").unwrap();
        db::upsert_file(&c, "usb", "Pictures/b.jpg", 11, t, None, "s").unwrap();   // new -> to staging
        db::upsert_file(&c, "stage", "Music/c.mp3", 12, t, None, "s").unwrap();    // staging only -> copy to vault
        db::upsert_file(&c, "stage", "Music/d.mp3", 13, t, None, "s").unwrap();    // on vault already -> release
        db::upsert_file(&c, "vaulta", "Music/d.mp3", 13, t, None, "s").unwrap();
        db::upsert_file(&c, "oldvault", "Videos/e.mp4", 14, t, None, "s").unwrap(); // retired vault -> straight to vaulta
        db::upsert_file(&c, "usb", "Documents/r.docx", 15, t + 100, None, "s").unwrap(); // newer than vault -> to staging as update
        db::upsert_file(&c, "vaulta", "Documents/r.docx", 14, t, None, "s").unwrap();

        rebuild_with(&db, locs.clone()).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        assert!(find(&actions, "copy", "stage", "Pictures/b.jpg").is_none(), "device and vault connected: the transit drive is left alone {actions:?}");
        assert!(find(&actions, "copy", "vaulta", "Pictures/b.jpg").is_some(), "device and vault connected: direct copy");
        assert!(find(&actions, "copy", "stage", "Pictures/a.jpg").is_none(), "already staged");
        let a = find(&actions, "copy", "vaulta", "Pictures/a.jpg").expect("staged file goes to the vault");
        assert_eq!(a.source_location_id, "stage");
        assert!(find(&actions, "copy", "vaulta", "Music/c.mp3").is_some());
        let rel = find(&actions, "release", "stage", "Music/d.mp3").expect("staged copy released");
        assert!(rel.reason.contains("VAULTA"));
        let moved = find(&actions, "copy", "vaulta", "Videos/e.mp4").expect("retired vault goes direct");
        assert_eq!(moved.source_location_id, "oldvault");
        let upd = find(&actions, "replace", "vaulta", "Documents/r.docx").expect("newer version goes straight to the connected vault");
        assert!(upd.reason.contains("Newer version"));
        assert!(find(&actions, "copy", "stage", "Documents/r.docx").is_none());
        assert_eq!(actions.len(), 6, "{actions:?}");

        // Vault away, staging connected: new files go to the transit drive.
        locs.iter_mut().find(|l| l.id == "vaulta").unwrap().online = false;
        rebuild_with(&db, locs.clone()).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        assert!(find(&actions, "copy", "vaulta", "Pictures/b.jpg").is_none(), "vault away: no direct copy");
        assert!(find(&actions, "copy", "stage", "Pictures/b.jpg").is_some(), "staged instead {actions:?}");
        let upd = find(&actions, "copy", "stage", "Documents/r.docx").expect("newer version staged");
        assert!(upd.reason.contains("newer version"));

        // Staging away too, vault back: direct again, with the note.
        locs.iter_mut().find(|l| l.id == "vaulta").unwrap().online = true;
        locs.iter_mut().find(|l| l.id == "stage").unwrap().online = false;
        rebuild_with(&db, locs.clone()).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        let direct = find(&actions, "copy", "vaulta", "Pictures/b.jpg").expect("direct copy");
        assert!(direct.reason.contains("staging drive is not needed"), "{}", direct.reason);
        assert!(find(&actions, "copy", "stage", "Pictures/b.jpg").is_none(), "no staging proposal while the vault is here");
        assert!(find(&actions, "replace", "vaulta", "Documents/r.docx").is_some());
        drop(c);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn documents_are_mirrored_to_the_cloud_folder() {
        let dir = std::env::temp_dir().join(format!("vault-backup-plan3-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        let locs = vec![loc("cloud", "cloud", 0, true), loc("vaulta", "vault", 500, true)];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let t = 1_700_000_000;
        db::upsert_file(&c, "vaulta", "Documents/a.docx", 10, t, None, "s").unwrap();   // missing in cloud -> copy to cloud
        db::upsert_file(&c, "vaulta", "Documents/b.docx", 11, t, None, "s").unwrap();   // cloud older -> replace in cloud
        db::upsert_file(&c, "cloud", "Documents/b.docx", 11, t - 100, None, "s").unwrap();
        db::upsert_file(&c, "vaulta", "Documents/c.docx", 12, t, None, "s").unwrap();   // cloud newer -> update the vault (no staging registered)
        db::upsert_file(&c, "cloud", "Documents/c.docx", 13, t + 100, None, "s").unwrap();
        db::upsert_file(&c, "vaulta", "Pictures/p.jpg", 5, t, None, "s").unwrap();      // not Documents -> never to the cloud
        db::upsert_file(&c, "cloud", "Pictures/q.jpg", 5, t, None, "s").unwrap();       // not Documents -> ignored as a source
        rebuild_with(&db, locs.clone()).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        assert!(find(&actions, "copy", "cloud", "Documents/a.docx").is_some(), "{actions:?}");
        assert!(find(&actions, "replace", "cloud", "Documents/b.docx").is_some());
        let back = find(&actions, "replace", "vaulta", "Documents/c.docx").expect("newer cloud copy flows back");
        assert_eq!(back.source_location_id, "cloud");
        assert!(find(&actions, "copy", "cloud", "Documents/c.docx").is_none());
        assert!(actions.iter().all(|a| !a.target_rel.starts_with("Pictures/")));
        assert_eq!(actions.len(), 3);
        drop(c);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn routines_skip_keep_prefer_cloud_and_erase() {
        use crate::routines;
        let dir = std::env::temp_dir().join(format!("vault-backup-plan4-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        // Free space would pick vault A; the big vault is B.
        let mut locs = vec![loc("phone", "device", 0, true), loc("vaulta", "vault", 900, true), loc("vaultb", "vault", 500, true), loc("cloud", "cloud", 0, true)];
        locs[2].total_bytes = Some(10_000);
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let now = chrono::Utc::now().timestamp();
        let old = now - 200 * 86_400;
        db::upsert_file(&c, "phone", "Pictures/Screenshots/s.png", 5, now, None, "s").unwrap(); // skipped
        db::upsert_file(&c, "phone", "Pictures/p.jpg", 10, now, None, "s").unwrap();             // keep -> vault B
        db::upsert_file(&c, "phone", "Videos/big.mp4", 2_000_000_000, now, None, "s").unwrap();   // prefer -> vault B
        db::upsert_file(&c, "phone", "Videos/small.mp4", 20, now, None, "s").unwrap();           // free space -> vault A
        db::upsert_file(&c, "vaulta", "Pictures/Family/f.jpg", 30, old, None, "s").unwrap();     // cloud routine
        db::upsert_file(&c, "vaulta", "Pictures/Screenshots/old.png", 40, old, None, "s").unwrap(); // erase, copy on B
        db::upsert_file(&c, "vaultb", "Pictures/Screenshots/old.png", 40, old, None, "s").unwrap();
        db::upsert_file(&c, "vaulta", "Pictures/Screenshots/lone.png", 41, old, None, "s").unwrap(); // erase needs a copy: left alone
        let any = |kind: &str| Scope { location_kind: Some(kind.into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() };
        let mk = |name: &str, scope: Scope, matcher: Match, action: RoutineAction, ask: Option<bool>| RoutineInput { name: name.into(), scope, matcher, action, ask_first: ask, ..Default::default() };
        routines::save(&c, &locs, &mk("Skip screenshots", Scope { folder_kind: Some("named".into()), folder: "Screenshots".into(), ..any("device") }, Match::default(), RoutineAction { kind: "skip".into(), ..Default::default() }, None)).unwrap();
        routines::save(&c, &locs, &mk("Pictures to B", Scope { location_id: Some("phone".into()), folder_kind: Some("top".into()), folder: "Pictures".into(), recursive: true, ..Default::default() }, Match::default(), RoutineAction { kind: "keep".into(), target_location_id: Some("vaultb".into()), ..Default::default() }, None)).unwrap();
        routines::save(&c, &locs, &mk("Big files to B", any("device"), Match { min_bytes: Some(1_000_000_000), ..Default::default() }, RoutineAction { kind: "prefer".into(), target_location_id: Some("vaultb".into()), ..Default::default() }, None)).unwrap();
        routines::save(&c, &locs, &mk("Family in the cloud", Scope { folder_kind: Some("path".into()), folder: "Pictures/Family".into(), ..any("vault") }, Match::default(), RoutineAction { kind: "cloud".into(), ..Default::default() }, None)).unwrap();
        let erase = routines::save(&c, &locs, &mk("Old screenshots", Scope { folder_kind: Some("named".into()), folder: "Screenshots".into(), ..any("vault") }, Match { older_than_days: Some(90), copies: Some("on_vault".into()), ..Default::default() }, RoutineAction { kind: "erase".into(), after_days: Some(400), ..Default::default() }, None)).unwrap();

        rebuild_with(&db, locs.clone()).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        assert!(actions.iter().all(|a| a.target_rel != "Pictures/Screenshots/s.png"), "skipped {actions:?}");
        let p = find(&actions, "copy", "vaultb", "Pictures/p.jpg").expect("keep routine names the vault");
        assert!(p.reason.contains("routine \u{201c}Pictures to B\u{201d} sends it here"), "{}", p.reason);
        assert_eq!(p.status, "approved", "keep acts without asking");
        assert!(p.routine_id.is_some());
        let big = find(&actions, "copy", "vaultb", "Videos/big.mp4").expect("prefer routine wins over free space");
        assert!(big.reason.contains("prefers it"), "{}", big.reason);
        let small = find(&actions, "copy", "vaulta", "Videos/small.mp4").expect("free space otherwise");
        assert_eq!((small.status.as_str(), small.routine_id.as_deref()), ("pending", None));
        let f = find(&actions, "copy", "cloud", "Pictures/Family/f.jpg").expect("cloud routine");
        assert!(f.reason.contains("Family in the cloud"), "{}", f.reason);
        assert_eq!(f.status, "approved");
        let erases: Vec<&Action> = actions.iter().filter(|a| a.kind == "delete" && a.routine_id.as_deref() == Some(erase.id.as_str())).collect();
        assert_eq!(erases.len(), 1, "one copy goes, the keeper stays {erases:?}");
        let e = erases[0];
        assert_ne!(e.source_location_id, e.target_location_id, "the other vault justifies it");
        assert_eq!(e.status, "pending", "erase asks first");
        assert!(e.due_at.as_deref().is_some_and(|d| d > db::now().as_str()), "due 400 days after the change: {:?}", e.due_at);
        assert!(e.reason.contains("due 20"), "{}", e.reason);
        assert!(find(&actions, "delete", "vaulta", "Pictures/Screenshots/lone.png").is_none(), "no copy to check: left alone");

        // Without the copy condition every match goes, each on its own, at once.
        routines::save(&c, &locs, &RoutineInput { id: Some(erase.id.clone()), name: "Old screenshots".into(), scope: Scope { folder_kind: Some("named".into()), folder: "Screenshots".into(), ..any("vault") }, matcher: Match { older_than_days: Some(90), ..Default::default() }, action: RoutineAction { kind: "erase".into(), ..Default::default() }, ask_first: Some(false), ..Default::default() }).unwrap();
        rebuild_with(&db, locs.clone()).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        let erases: Vec<&Action> = actions.iter().filter(|a| a.kind == "delete" && a.routine_id.as_deref() == Some(erase.id.as_str())).collect();
        // The lone file goes, standing for itself; of the pair one goes per
        // pass (its keeper is the other copy, which the planner's own
        // duplicate erase already lists against this one).
        assert_eq!(erases.len(), 2, "{erases:?}");
        // Not asking was refused: without the condition it may take the only copy.
        assert!(erases.iter().all(|a| a.status == "pending" && a.due_at.is_none()));
        let lone = find(&actions, "delete", "vaulta", "Pictures/Screenshots/lone.png").unwrap();
        assert_eq!(lone.source_location_id, "vaulta", "stands for itself");
        assert!(lone.reason.contains("no other copy"));
        assert!(find(&actions, "delete", "vaultb", "Pictures/Screenshots/old.png").is_none(), "the planner does not ask for the other half of the pair");

        // Pausing the routine withdraws what it planned.
        routines::set_status(&c, &erase.id, routines::PAUSED).unwrap();
        rebuild_with(&db, locs.clone()).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        assert!(actions.iter().all(|a| a.routine_id.as_deref() != Some(erase.id.as_str())));
        drop(c);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
