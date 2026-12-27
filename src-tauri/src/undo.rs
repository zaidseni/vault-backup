//! Undo for the change log (design v5 §7b). Every change the app makes is
//! undoable until the trash holding what it displaced is emptied: a copy
//! is undone by moving the new file to the trash, a replace by swapping
//! the old file back, an erase or release by restoring from the trash.
//! Undoing is itself a change in the log, so it can be undone too.

use crate::db::{self, Db};
use crate::engine::move_to_trash;
use crate::locations::TRASH_DIR;
use crate::models::*;
use crate::scan::mtime_secs;
use anyhow::{anyhow, bail, Result};
use rusqlite::OptionalExtension;
use std::fs;
use std::path::{Path, PathBuf};

/// Where the file a change displaced sits in the trash.
fn trashed_path(root: &Path, ch: &Change) -> Option<PathBuf> {
    ch.trash_stamp.as_deref().map(|s| root.join(TRASH_DIR).join(s).join(&ch.rel_path))
}

/// Work out, for a drive that is here or not, whether a change can be undone.
pub fn annotate(ch: &mut Change, loc: Option<&Location>) {
    if ch.undone_at.is_some() {
        ch.undo = "undone".into();
        ch.undo_why = ch.undo_note.clone().unwrap_or_default();
        return;
    }
    let Some(loc) = loc else {
        ch.undo = "none".into();
        ch.undo_why = "the drive is no longer registered".into();
        return;
    };
    if ch.kind == "mismatch" {
        ch.undo = "none".into();
        ch.undo_why = "restore the file from another copy, then scan".into();
        return;
    }
    if !loc.online {
        ch.undo = "offline".into();
        ch.undo_why = format!("Connect {} to undo", loc.name);
        return;
    }
    let root = Path::new(&loc.root_path);
    let live = root.join(&ch.rel_path);
    match ch.kind.as_str() {
        "copy" => {
            if !live.is_file() {
                ch.undo = "gone".into();
                ch.undo_why = "the copied file is no longer there".into();
            } else if fs::metadata(&live).map(|m| m.len() as i64 != ch.size).unwrap_or(true) {
                ch.undo = "gone".into();
                ch.undo_why = "the file changed since it was copied".into();
            } else {
                ch.undo = "ready".into();
                ch.undo_why = "moves the copied file to the drive's trash".into();
            }
        }
        "move" if ch.source_location_id != ch.location_id => {
            ch.undo = "none".into();
            ch.undo_why = "undo the erase of the original on its own drive; this copy stays".into();
        }
        "move" => {
            if !fs::metadata(&live).is_ok_and(|m| m.is_file() && m.len() as i64 == ch.size) {
                ch.undo = "gone".into();
                ch.undo_why = "the moved file is no longer there, or it changed".into();
            } else if root.join(&ch.source_rel).exists() {
                ch.undo = "gone".into();
                ch.undo_why = "a file is already back at that path".into();
            } else {
                ch.undo = "ready".into();
                ch.undo_why = if trashed_path(root, ch).is_some_and(|t| t.is_file()) { "moves the file back, and the one it replaced" } else { "moves the file back" }.into();
            }
        }
        "replace" | "delete" | "release" => match trashed_path(root, ch) {
            Some(t) if t.is_file() => {
                if ch.kind != "replace" && live.exists() {
                    ch.undo = "gone".into();
                    ch.undo_why = "a file is already back at that path".into();
                } else {
                    ch.undo = "ready".into();
                    ch.undo_why = if ch.kind == "replace" { "puts the old file back; the new one goes to the trash" } else { "puts the file back from the trash" }.into();
                }
            }
            Some(_) => {
                ch.undo = "gone".into();
                ch.undo_why = "trash emptied".into();
            }
            None => {
                ch.undo = "none".into();
                ch.undo_why = "made before the change log existed".into();
            }
        },
        _ => {
            ch.undo = "none".into();
        }
    }
}

/// Undoing a copy or a replace sends the file that came to the trash. It
/// came from somewhere: where it is still there, or the same file is on
/// record elsewhere, nothing is lost. Else it is the only one left.
fn keep_the_last(conn: &rusqlite::Connection, locs: &[Location], ch: &mut Change) -> Result<()> {
    if ch.undo != "ready" || !matches!(ch.kind.as_str(), "copy" | "replace") {
        return Ok(());
    }
    let Some(own) = locs.iter().find(|l| l.id == ch.location_id) else { return Ok(()) };
    let live = Path::new(&own.root_path).join(&ch.rel_path);
    let Ok(md) = fs::metadata(&live) else { return Ok(()) };
    let (size, mtime) = (md.len() as i64, mtime_secs(&md));
    let near = |a: i64, b: i64| (a - b).abs() <= crate::engine::MTIME_TOLERANCE;
    let own_hash = db::get_file(conn, &ch.location_id, &ch.rel_path)?.filter(|(s, m, _)| *s == size && near(*m, mtime)).and_then(|r| r.2);
    // The same size alone is not the same file: the checksum says so, or the
    // date a copy keeps. One known to be damaged does not count.
    let there = |id: &str, rel: &str| -> Result<bool> {
        let Some(l) = locs.iter().find(|l| l.id == id) else { return Ok(false) };
        if db::has_mismatch(conn, id, rel)? {
            return Ok(false);
        }
        let record = db::get_file(conn, id, rel)?;
        let (s, m) = if l.online {
            let path = Path::new(&l.root_path).join(rel);
            match fs::metadata(&path) {
                Ok(md) if md.is_file() && !crate::engine::same_file(&path, &live) => (md.len() as i64, mtime_secs(&md)),
                _ => return Ok(false),
            }
        } else {
            match &record {
                Some((s, m, _)) => (*s, *m),
                None => return Ok(false),
            }
        };
        let hash = record.filter(|r| r.0 == s && near(r.1, m)).and_then(|r| r.2);
        Ok(s == size
            && match (&own_hash, &hash) {
                (Some(a), Some(b)) => a == b,
                _ => near(m, mtime),
            })
    };
    if !ch.source_location_id.is_empty() && there(&ch.source_location_id, &ch.source_rel)? {
        return Ok(());
    }
    if let Some(hash) = &own_hash {
        let mut st = conn.prepare_cached("SELECT location_id, rel_path FROM files WHERE hash = ?1")?;
        let same: Vec<(String, String)> = st.query_map([hash], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        for (id, rel) in same {
            if (id != ch.location_id || !rel.eq_ignore_ascii_case(&ch.rel_path)) && there(&id, &rel)? {
                return Ok(());
            }
        }
    }
    ch.undo = "none".into();
    ch.undo_why = "this is the only copy left, so it stays".into();
    Ok(())
}

/// `annotate`, with a look at what else there is of the file.
pub fn judge(conn: &rusqlite::Connection, locs: &[Location], ch: &mut Change) -> Result<()> {
    annotate(ch, locs.iter().find(|l| l.id == ch.location_id));
    keep_the_last(conn, locs, ch)
}

fn record_present(conn: &rusqlite::Connection, loc: &Location, rel: &str, path: &Path) -> Result<()> {
    let md = fs::metadata(path)?;
    db::upsert_file(conn, &loc.id, rel, md.len() as i64, mtime_secs(&md), None, &db::now())?;
    Ok(())
}

/// Undo one change on a connected drive. Returns what was done, in words.
pub fn undo_one(conn: &rusqlite::Connection, locs: &[Location], ch: &mut Change, undo_stamp: &str) -> Result<String> {
    judge(conn, locs, ch)?;
    let loc = locs.iter().find(|l| l.id == ch.location_id).ok_or_else(|| anyhow!("the drive is no longer registered"))?;
    if ch.undo != "ready" {
        bail!("{}", if ch.undo_why.is_empty() { "cannot be undone" } else { ch.undo_why.as_str() });
    }
    let root = Path::new(&loc.root_path);
    let live = root.join(&ch.rel_path);
    let note = match ch.kind.as_str() {
        "copy" => {
            move_to_trash(root, &ch.rel_path, undo_stamp)?;
            db::delete_file(conn, &loc.id, &ch.rel_path)?;
            db::insert_change(conn, None, &loc.id, "delete", &ch.rel_path, &ch.source_location_id, &ch.source_rel, ch.size, "Undo of a copy", Some(undo_stamp), Some("moved to the drive's trash folder by undo"))?;
            format!("{} moved to the trash", ch.rel_path)
        }
        "replace" => {
            let old = trashed_path(root, ch).ok_or_else(|| anyhow!("no trash copy recorded"))?;
            if crate::twins::has_twin(&live) {
                bail!("another file has this name in other capitals; rename it first");
            }
            move_to_trash(root, &ch.rel_path, undo_stamp)?;
            if let Some(p) = live.parent() {
                fs::create_dir_all(p)?;
            }
            fs::rename(&old, &live)?;
            record_present(conn, loc, &ch.rel_path, &live)?;
            db::insert_change(conn, None, &loc.id, "replace", &ch.rel_path, &ch.source_location_id, &ch.source_rel, ch.size, "Undo of a replace", Some(undo_stamp), Some("the old file was put back; the replacement went to the drive's trash folder"))?;
            format!("{}: the old file is back", ch.rel_path)
        }
        "delete" | "release" => {
            let t = trashed_path(root, ch).ok_or_else(|| anyhow!("no trash copy recorded"))?;
            if let Some(p) = live.parent() {
                fs::create_dir_all(p)?;
            }
            fs::rename(&t, &live)?;
            record_present(conn, loc, &ch.rel_path, &live)?;
            db::insert_change(conn, None, &loc.id, "copy", &ch.rel_path, &ch.source_location_id, &ch.source_rel, ch.size, if ch.kind == "release" { "Undo of a release" } else { "Undo of an erase" }, None, Some("put back from the drive's trash folder by undo"))?;
            format!("{} is back", ch.rel_path)
        }
        "move" => {
            let back = root.join(&ch.source_rel);
            if let Some(p) = back.parent() {
                fs::create_dir_all(p)?;
            }
            crate::engine::rename_new(&live, &back)?;
            crate::names::record(conn, &loc.id, &ch.rel_path, &ch.source_rel)?;
            record_present(conn, loc, &ch.source_rel, &back)?;
            db::insert_change(conn, None, &loc.id, "move", &ch.source_rel, &loc.id, &ch.rel_path, ch.size, "Undo of a move", None, Some("moved back by undo"))?;
            // The file the move had replaced returns to its place.
            if let Some(old) = trashed_path(root, ch).filter(|t| t.is_file()) {
                crate::engine::rename_new(&old, &live)?;
                record_present(conn, loc, &ch.rel_path, &live)?;
                db::insert_change(conn, None, &loc.id, "copy", &ch.rel_path, "", "", fs::metadata(&live)?.len() as i64, "Undo of a move", None, Some("put back from the drive's trash folder by undo"))?;
            }
            format!("{} is back", ch.source_rel)
        }
        other => bail!("'{other}' cannot be undone"),
    };
    db::mark_change_undone(conn, ch.id, &note)?;
    ch.undone_at = Some(db::now());
    ch.undo_note = Some(note.clone());
    ch.undo = "undone".into();
    Ok(note)
}

/// Files erased as copies whose trash copy is still there, while no file on
/// record is known to be the same: by the checksum noted when it was erased,
/// or, where one of the two has none, by name, size and date.
pub fn last_in_trash(conn: &rusqlite::Connection, locs: &[Location], location_id: &str, stamp: Option<&str>) -> Result<i64> {
    const WHOLE: &str = "NOT EXISTS (SELECT 1 FROM mismatches m WHERE m.location_id = f.location_id AND m.rel_path = f.rel_path)";
    let Some(loc) = locs.iter().find(|l| l.id == location_id) else { return Ok(0) };
    let mut n = 0;
    let mut noted = conn.prepare("SELECT hash FROM trashed_sums WHERE location_id = ?1 AND stamp = ?2 AND rel_path = ?3")?;
    let mut by_hash = conn.prepare(&format!("SELECT EXISTS(SELECT 1 FROM files f WHERE f.hash = ?1 AND {WHOLE})"))?;
    let name = |rel: &str| rel.rsplit(['/', '\\']).next().unwrap_or(rel).to_lowercase();
    let mut names: Option<std::collections::HashMap<(String, i64), Vec<(i64, bool)>>> = None;
    for ch in db::list_changes(conn, Some(location_id), None, None, 1_000_000)? {
        if ch.undone_at.is_some() || !matches!(ch.kind.as_str(), "delete" | "release") || stamp.is_some_and(|s| ch.trash_stamp.as_deref() != Some(s)) {
            continue;
        }
        let Some(md) = trashed_path(Path::new(&loc.root_path), &ch).and_then(|t| fs::metadata(t).ok()).filter(|m| m.is_file()) else { continue };
        let hash: Option<String> = noted.query_row(rusqlite::params![location_id, ch.trash_stamp, ch.rel_path], |r| r.get(0)).optional()?;
        if let Some(h) = &hash {
            if by_hash.query_row([h], |r| r.get::<_, bool>(0))? {
                continue;
            }
        }
        // One that was moved since keeps its name, size and date.
        if names.is_none() {
            let mut all: std::collections::HashMap<(String, i64), Vec<(i64, bool)>> = Default::default();
            let mut st = conn.prepare(&format!("SELECT f.rel_path, f.size, f.mtime, f.hash IS NOT NULL FROM files f WHERE {WHOLE}"))?;
            let mut rows = st.query([])?;
            while let Some(r) = rows.next()? {
                all.entry((name(&r.get::<_, String>(0)?), r.get(1)?)).or_default().push((r.get(2)?, r.get(3)?));
            }
            names = Some(all);
        }
        let known = names.as_ref().is_some_and(|all| {
            [&ch.rel_path, &ch.source_rel].iter().any(|r| all.get(&(name(r), md.len() as i64)).is_some_and(|l| l.iter().any(|(m, read)| !(*read && hash.is_some()) && (m - mtime_secs(&md)).abs() <= crate::engine::MTIME_TOLERANCE)))
        });
        n += i64::from(!known);
    }
    Ok(n)
}

/// A session's changes with their undo state, oldest first.
fn session_changes(conn: &rusqlite::Connection, locs: &[Location], session_id: i64) -> Result<Vec<Change>> {
    let mut rows = db::list_changes(conn, None, Some(session_id), None, 1_000_000)?;
    rows.reverse();
    for ch in rows.iter_mut() {
        judge(conn, locs, ch)?;
    }
    Ok(rows)
}

/// What undoing a session would do.
pub fn plan_session(conn: &rusqlite::Connection, locs: &[Location], session_id: i64) -> Result<UndoPlan> {
    let s = db::get_session(conn, session_id)?.ok_or_else(|| anyhow!("no such session"))?;
    let loc = locs.iter().find(|l| l.id == s.location_id);
    let mut plan = UndoPlan { session_id, location_name: s.location_name.clone(), online: loc.is_some_and(|l| l.online), ..Default::default() };
    for ch in session_changes(conn, locs, session_id)? {
        match ch.undo.as_str() {
            "ready" => {
                if ch.kind == "copy" {
                    plan.remove += 1
                } else {
                    plan.put_back += 1
                }
            }
            "undone" => plan.undone += 1,
            _ => {
                plan.gone += 1;
                if plan.gone_why.len() < 5 && !plan.gone_why.contains(&ch.undo_why) {
                    plan.gone_why.push(ch.undo_why.clone());
                }
            }
        }
    }
    Ok(plan)
}

/// Undo every change of a session that still can be, newest first.
pub fn undo_session(db: &Db, locs: &[Location], session_id: i64) -> Result<UndoReport> {
    let conn = db.conn()?;
    let s = db::get_session(&conn, session_id)?.ok_or_else(|| anyhow!("no such session"))?;
    let loc = locs.iter().find(|l| l.id == s.location_id).ok_or_else(|| anyhow!("the drive is no longer registered"))?;
    if !loc.online {
        bail!("Connect {} to undo this session", loc.name);
    }
    let stamp = format!("{}_undo", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"));
    let mut report = UndoReport::default();
    let mut changes = session_changes(&conn, locs, session_id)?;
    changes.reverse();
    for ch in changes.iter_mut() {
        if ch.undo != "ready" {
            report.skipped += 1;
            continue;
        }
        match undo_one(&conn, locs, ch, &stamp) {
            Ok(_) => report.undone += 1,
            Err(e) => {
                report.failed += 1;
                if report.errors.len() < 50 {
                    report.errors.push(format!("{}: {e}", ch.rel_path));
                }
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_copy_replace_and_erase() {
        let dir = std::env::temp_dir().join(format!("vault-backup-undo-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let root = dir.join("vault");
        fs::create_dir_all(root.join("Docs")).unwrap();
        let loc = Location { id: "v".into(), name: "V".into(), kind: "vault".into(), root_path: root.to_string_lossy().into(), created_at: db::now(), online: true, ..Default::default() };
        db::insert_location(&c, &loc).unwrap();
        // The phone is away; by its record it still has what was copied from it.
        let phone = Location { id: "phone".into(), name: "Phone".into(), kind: "device".into(), root_path: dir.join("phone").to_string_lossy().into(), created_at: db::now(), ..Default::default() };
        db::insert_location(&c, &phone).unwrap();
        db::upsert_file(&c, "phone", "Docs/new.txt", 3, 1, None, "s").unwrap();
        db::upsert_file(&c, "phone", "Docs/edited.txt", 12, 2, None, "s").unwrap();
        let session = db::start_session(&c, "v").unwrap();
        let stamp = "2026-12-23_10-00-00";

        // A copy landed, a replace trashed the old version, an erase trashed a file.
        // A copy keeps the date of its source.
        let dated = |rel: &str, t: u64| fs::File::options().write(true).open(root.join(rel)).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(t)).unwrap();
        fs::write(root.join("Docs/new.txt"), b"new").unwrap();
        dated("Docs/new.txt", 1);
        db::upsert_file(&c, "v", "Docs/new.txt", 3, 1, None, "s").unwrap();
        db::insert_change(&c, Some(session), "v", "copy", "Docs/new.txt", "phone", "Docs/new.txt", 3, "", None, None).unwrap();
        fs::write(root.join("Docs/edited.txt"), b"old version").unwrap();
        move_to_trash(&root, "Docs/edited.txt", stamp).unwrap();
        fs::write(root.join("Docs/edited.txt"), b"new version!").unwrap();
        dated("Docs/edited.txt", 2);
        db::upsert_file(&c, "v", "Docs/edited.txt", 12, 2, None, "s").unwrap();
        db::insert_change(&c, Some(session), "v", "replace", "Docs/edited.txt", "phone", "Docs/edited.txt", 12, "", Some(stamp), None).unwrap();
        fs::write(root.join("Docs/dup.txt"), b"dup").unwrap();
        move_to_trash(&root, "Docs/dup.txt", stamp).unwrap();
        db::insert_change(&c, Some(session), "v", "delete", "Docs/dup.txt", "v", "Docs/keeper.txt", 3, "Identical copy", Some(stamp), None).unwrap();
        // One whose trash copy was emptied by hand.
        db::insert_change(&c, Some(session), "v", "delete", "Docs/lost.txt", "v", "Docs/k.txt", 1, "", Some("2026-01-01_00-00-00"), None).unwrap();

        let plan = plan_session(&c, &[loc.clone(), phone.clone()], session).unwrap();
        assert_eq!((plan.put_back, plan.remove, plan.gone, plan.undone), (2, 1, 1, 0));
        assert_eq!(plan.gone_why, vec!["trash emptied".to_string()]);

        let r = undo_session(&db, &[loc.clone(), phone.clone()], session).unwrap();
        assert_eq!((r.undone, r.skipped, r.failed), (3, 1, 0), "{:?}", r.errors);
        assert!(!root.join("Docs/new.txt").exists(), "undone copy is gone from the drive");
        assert_eq!(fs::read(root.join("Docs/edited.txt")).unwrap(), b"old version");
        assert_eq!(fs::read(root.join("Docs/dup.txt")).unwrap(), b"dup");
        assert!(db::get_file(&c, "v", "Docs/new.txt").unwrap().is_none());
        assert!(db::get_file(&c, "v", "Docs/dup.txt").unwrap().is_some());
        // Undo wrote its own changes, undoable in turn; the originals are marked.
        let log = db::list_changes(&c, Some("v"), None, None, 100).unwrap();
        assert_eq!(log.len(), 7);
        assert_eq!(log.iter().filter(|ch| ch.undone_at.is_some()).count(), 3);
        let mut again = plan_session(&c, &[loc.clone(), phone.clone()], session).unwrap();
        assert_eq!((again.put_back + again.remove, again.undone, again.gone), (0, 3, 1));
        again.gone_why.clear();
        // Offline drive: nothing is ready, the state says to connect it.
        let off = Location { online: false, ..loc.clone() };
        let mut ch = log[0].clone();
        annotate(&mut ch, Some(&off));
        assert_eq!(ch.undo, "offline");
        assert!(ch.undo_why.contains("Connect V"));
        drop(c);
        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }
}
