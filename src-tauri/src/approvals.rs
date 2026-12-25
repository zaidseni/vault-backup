//! What an approval is for. Approving a change records the files it concerns
//! as the catalog has them at that moment (size, date, checksum when known).
//! After every scan the approved changes are held against the new record, and
//! `apply` holds them against the disk once more: a file that is not the one
//! approved takes the change back to the owner, with the reason.

use crate::db;
use crate::models::Action;
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

/// FAT stores times in steps of two seconds.
const TOLERANCE: i64 = 2;

/// A file as the catalog or the disk has it.
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub size: i64,
    pub mtime: i64,
    pub hash: Option<String>,
}

impl Seen {
    pub fn same_as(&self, other: &Seen) -> bool {
        self.size == other.size && (self.mtime - other.mtime).abs() <= TOLERANCE && !matches!((&self.hash, &other.hash), (Some(a), Some(b)) if a != b)
    }
}

/// The two files an approval was given for.
#[derive(Debug, Clone, Default)]
pub struct Agreed {
    pub source: Option<Seen>,
    pub target: Option<Seen>,
}

/// Why an approval no longer holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Fault {
    pub kind: &'static str,
    pub why: String,
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.why)
    }
}
impl std::error::Error for Fault {}

impl Fault {
    /// Where the change goes: back to the owner when it can still be done
    /// after a new look, else aside.
    pub fn status(&self) -> &'static str {
        if matches!(self.kind, "changed" | "in_way" | "confirm") { "pending" } else { "void" }
    }
}

pub fn fault(kind: &'static str, why: impl Into<String>) -> Fault {
    Fault { kind, why: why.into() }
}

fn when(mtime: i64) -> String {
    chrono::DateTime::from_timestamp(mtime, 0).map(|d| d.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

fn told(s: &Seen) -> String {
    format!("{}, {}", crate::format_bytes(s.size.max(0) as u64), when(s.mtime))
}

/// Does the change stand for itself (a routine erasing a file that has no
/// other copy), so that one drive is all it needs?
pub fn alone(source_location: &str, source_rel: &str, target_location: &str, target_rel: &str) -> bool {
    source_location.is_empty() || (source_location == target_location && source_rel.eq_ignore_ascii_case(target_rel))
}

/// An approved change against the files as they are now. `names` are the
/// source and the target drive.
pub fn judge(kind: &str, alone: bool, agreed: &Agreed, source: Option<&Seen>, target: Option<&Seen>, names: (&str, &str)) -> Option<Fault> {
    let (source_name, target_name) = names;
    let changed = |what: &str, was: &Seen, now: &Seen| fault("changed", format!("{what} changed since you approved this ({}; now {})", told(was), told(now)));
    if matches!(kind, "delete" | "release") {
        match (&agreed.target, target) {
            (_, None) => return Some(fault("gone", format!("the file is no longer on {target_name}"))),
            (None, Some(_)) => return Some(fault("confirm", "the file was not on record when this was approved")),
            (Some(was), Some(now)) if !was.same_as(now) => return Some(changed(&format!("the file on {target_name}"), was, now)),
            _ => {}
        }
        if alone {
            return None;
        }
        return match (&agreed.source, source) {
            (_, None) => Some(fault("gone", format!("the copy to keep is no longer on {source_name}"))),
            (None, Some(_)) => Some(fault("confirm", format!("the copy on {source_name} was not on record when this was approved"))),
            (Some(was), Some(now)) if !was.same_as(now) => Some(changed(&format!("the copy on {source_name}"), was, now)),
            _ => None,
        };
    }
    match (&agreed.source, source) {
        (_, None) => return Some(fault("gone", format!("the file is no longer on {source_name}"))),
        (None, Some(_)) => return Some(fault("confirm", "the file was not on record when this was approved")),
        (Some(was), Some(now)) if !was.same_as(now) => return Some(changed(&format!("the file on {source_name}"), was, now)),
        _ => {}
    }
    match (&agreed.target, target) {
        (None, Some(now)) => Some(fault("in_way", format!("a file appeared at the destination since you approved this ({})", told(now)))),
        (Some(was), Some(now)) if !was.same_as(now) => Some(Fault { kind: "in_way", ..changed("the file at the destination", was, now) }),
        _ => None, // the file to replace is gone: the copy just goes in
    }
}

/// The columns, and the trigger that fills them however a change comes to be
/// approved (by hand, in bulk, by a routine).
pub fn migrate(c: &Connection) -> Result<()> {
    let has: Vec<String> = c.prepare("PRAGMA table_info(actions)")?.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<_>>()?;
    if !has.iter().any(|h| h == "proof") {
        c.execute_batch(
            "BEGIN IMMEDIATE;
             ALTER TABLE actions ADD COLUMN proof TEXT NOT NULL DEFAULT '';
             ALTER TABLE actions ADD COLUMN fault TEXT;
             ALTER TABLE actions ADD COLUMN ok_src_size INTEGER;
             ALTER TABLE actions ADD COLUMN ok_src_mtime INTEGER;
             ALTER TABLE actions ADD COLUMN ok_src_hash TEXT;
             ALTER TABLE actions ADD COLUMN ok_dst_size INTEGER;
             ALTER TABLE actions ADD COLUMN ok_dst_mtime INTEGER;
             ALTER TABLE actions ADD COLUMN ok_dst_hash TEXT;
             UPDATE actions SET proof = CASE
                 WHEN reason LIKE 'Same content as%' THEN 'same'
                 WHEN reason LIKE 'Identical copy%' THEN 'likely'
                 WHEN reason LIKE 'Older version%' THEN 'different' ELSE '' END WHERE kind = 'delete';
             UPDATE actions SET status = 'pending', fault = 'confirm', note = 'approved before the app kept what a file looked like; approve it once more'
                 WHERE status = 'approved';
             COMMIT;",
        )?;
    }
    c.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS actions_approved AFTER UPDATE OF status ON actions WHEN NEW.status = 'approved' AND OLD.status <> 'approved'
         BEGIN
             UPDATE actions SET fault = NULL,
                 ok_src_size = (SELECT size FROM files WHERE location_id = NEW.source_location_id AND rel_path = NEW.source_rel),
                 ok_src_mtime = (SELECT mtime FROM files WHERE location_id = NEW.source_location_id AND rel_path = NEW.source_rel),
                 ok_src_hash = (SELECT hash FROM files WHERE location_id = NEW.source_location_id AND rel_path = NEW.source_rel),
                 ok_dst_size = (SELECT size FROM files WHERE location_id = NEW.target_location_id AND rel_path = NEW.target_rel),
                 ok_dst_mtime = (SELECT mtime FROM files WHERE location_id = NEW.target_location_id AND rel_path = NEW.target_rel),
                 ok_dst_hash = (SELECT hash FROM files WHERE location_id = NEW.target_location_id AND rel_path = NEW.target_rel)
             WHERE id = NEW.id;
         END;",
    )?;
    Ok(())
}

fn seen(size: Option<i64>, mtime: Option<i64>, hash: Option<String>) -> Option<Seen> {
    Some(Seen { size: size?, mtime: mtime?, hash })
}

/// What the approval of a change was given for.
pub fn agreed(c: &Connection, id: i64) -> Result<Agreed> {
    Ok(c.prepare_cached("SELECT ok_src_size, ok_src_mtime, ok_src_hash, ok_dst_size, ok_dst_mtime, ok_dst_hash FROM actions WHERE id = ?1")?
        .query_row(params![id], |r| Ok(Agreed { source: seen(r.get(0)?, r.get(1)?, r.get(2)?), target: seen(r.get(3)?, r.get(4)?, r.get(5)?) }))?)
}

/// The same file under another path of the drive: same name, size and date,
/// or the same checksum. Only when there is exactly one.
fn moved_to(c: &Connection, location_id: &str, rel: &str, was: &Seen) -> Result<Option<String>> {
    let name = rel.rsplit('/').next().unwrap_or(rel).to_lowercase();
    let mut st = c.prepare_cached("SELECT rel_path, mtime, hash FROM files WHERE location_id = ?1 AND size = ?2 AND rel_path <> ?3 LIMIT 500")?;
    let found: Vec<String> = st
        .query_map(params![location_id, was.size, rel], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?)))?
        .filter_map(Result::ok)
        .filter(|(p, m, h)| {
            let content = matches!((h, &was.hash), (Some(a), Some(b)) if a == b);
            let differs = matches!((h, &was.hash), (Some(a), Some(b)) if a != b);
            content || (!differs && (m - was.mtime).abs() <= TOLERANCE && p.rsplit('/').next().unwrap_or(p).to_lowercase() == name)
        })
        .map(|(p, _, _)| p)
        .collect();
    Ok(if found.len() == 1 { found.into_iter().next() } else { None })
}

/// Hold every approved change against the catalog as it is now. One that no
/// longer fits waits for a new decision ("pending", when it can still be
/// done) or is put aside ("void"). Returns how many.
pub fn recheck(c: &Connection) -> Result<usize> {
    struct Row {
        a: (i64, String, String, String, String, String, String, String),
        routine: bool,
        agreed: Agreed,
        source: Option<Seen>,
        target: Option<Seen>,
        names: (String, String),
        /// Checksums of both ends, for files not read in full.
        ends: (Option<String>, Option<String>),
    }
    let mut st = c.prepare(
        "SELECT a.id, a.kind, a.source_location_id, a.source_rel, a.target_location_id, a.target_rel, a.proof, a.seen_stamp,
                a.ok_src_size, a.ok_src_mtime, a.ok_src_hash, a.ok_dst_size, a.ok_dst_mtime, a.ok_dst_hash,
                s.size, s.mtime, s.hash, t.size, t.mtime, t.hash,
                COALESCE((SELECT name FROM locations WHERE id = a.source_location_id), 'the other drive'),
                COALESCE((SELECT name FROM locations WHERE id = a.target_location_id), 'the drive'), a.routine_id IS NOT NULL, s.fingerprint, t.fingerprint
         FROM actions a
         LEFT JOIN files s ON s.location_id = a.source_location_id AND s.rel_path = a.source_rel
         LEFT JOIN files t ON t.location_id = a.target_location_id AND t.rel_path = a.target_rel
         WHERE a.status = 'approved'",
    )?;
    let rows: Vec<Row> = st
        .query_map([], |r| {
            Ok(Row {
                a: (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?),
                agreed: Agreed { source: seen(r.get(8)?, r.get(9)?, r.get(10)?), target: seen(r.get(11)?, r.get(12)?, r.get(13)?) },
                source: seen(r.get(14)?, r.get(15)?, r.get(16)?),
                target: seen(r.get(17)?, r.get(18)?, r.get(19)?),
                names: (r.get(20)?, r.get(21)?),
                routine: r.get(22)?,
                ends: (r.get(23)?, r.get(24)?),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    drop(st);
    let twins = db::twin_keys(c)?;
    let is_twin = |loc: &str, rel: &str| !twins.is_empty() && twins.contains(&(loc.to_string(), crate::twins::key(rel)));
    let tx = c.unchecked_transaction()?;
    let mut n = 0;
    for Row { a: (id, kind, src_loc, src_rel, dst_loc, dst_rel, proof, stamp), routine, agreed, source, target, names, ends } in &rows {
        let erase = matches!(kind.as_str(), "delete" | "release");
        let alone = alone(src_loc, src_rel, dst_loc, dst_rel);
        let by_hand = stamp == "user";
        // A copy that is already where it should go has nothing left to do.
        if !erase && kind != "move" && matches!((source, target), (Some(s), Some(t)) if s.same_as(t)) {
            c.execute("DELETE FROM actions WHERE id = ?1", params![id])?;
            continue;
        }
        let mut f = judge(kind, alone, agreed, source.as_ref(), target.as_ref(), (&names.0, &names.1));
        if is_twin(src_loc, src_rel) || is_twin(dst_loc, dst_rel) {
            f = Some(fault("changed", "two files there now have this name, differing only in capitals; rename one first"));
        }
        if f.is_none() && erase && !alone && matches!(proof.as_str(), "same" | "likely") {
            let full = (source.as_ref().and_then(|s| s.hash.as_ref()), target.as_ref().and_then(|t| t.hash.as_ref()));
            let differ = match (full, ends) {
                ((Some(a), Some(b)), _) => a != b,
                (_, (Some(a), Some(b))) => a != b,
                _ => false,
            };
            if differ {
                f = Some(fault("different", format!("the scan has read both: they are not the same, this is another version of the one on {}", names.0)));
            }
        }
        let Some(mut f) = f else { continue };
        n += 1;
        // Gone from its place, but the same file is elsewhere on the drive?
        if f.kind == "gone" {
            let missing_source = if erase { target.is_some() } else { true };
            let (loc, rel, was) = if missing_source { (src_loc, src_rel, &agreed.source) } else { (dst_loc, dst_rel, &agreed.target) };
            if let Some(to) = was.as_ref().map(|w| moved_to(c, loc, rel, w)).transpose()?.flatten() {
                f = fault("moved", format!("moved on {} to {to}", if missing_source { &names.0 } else { &names.1 }));
                // A copy or move planned by hand follows the file, and asks.
                if !erase && by_hand {
                    c.execute("UPDATE actions SET source_rel = ?1 WHERE id = ?2", params![to, id])?;
                    db::return_action(c, *id, "pending", f.kind, &f.why)?;
                    continue;
                }
            }
        }
        let status = f.status();
        // A routine plans anew from what is there; nobody has to be told.
        if *routine && !by_hand && status == "void" {
            c.execute("DELETE FROM actions WHERE id = ?1", params![id])?;
            continue;
        }
        db::return_action(c, *id, status, f.kind, &f.why)?;
    }
    // Nobody looked for a month: enough.
    let old = (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339();
    c.execute("DELETE FROM actions WHERE status = 'void' AND updated_at < ?1", params![old])?;
    tx.commit()?;
    Ok(n)
}

/// The fault of one change as `apply` finds it on the disks.
pub fn check_live(c: &Connection, a: &Action, source: Option<&Seen>, target: Option<&Seen>) -> Result<Option<Fault>> {
    let agreed = agreed(c, a.id)?;
    let alone = alone(&a.source_location_id, &a.source_rel, &a.target_location_id, &a.target_rel);
    Ok(judge(&a.kind, alone, &agreed, source, target, (a.source_name.as_deref().unwrap_or("the other drive"), &a.target_name)))
}

/// Clear what no longer holds on one drive (or everywhere).
pub fn clear_void(c: &Connection, location_id: Option<&str>) -> Result<usize> {
    Ok(c.execute("DELETE FROM actions WHERE status = 'void' AND (?1 IS NULL OR target_location_id = ?1)", params![location_id])?)
}

/// Is there approved work for this drive, at either end? Then it is scanned
/// as soon as it comes.
pub fn has_work(c: &Connection, location_id: &str) -> Result<bool> {
    Ok(c.query_row("SELECT 1 FROM actions WHERE status = 'approved' AND (target_location_id = ?1 OR source_location_id = ?1) LIMIT 1", params![location_id], |_| Ok(())).optional()?.is_some())
}
