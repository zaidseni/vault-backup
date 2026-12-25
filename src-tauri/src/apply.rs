//! Carry out the approved changes for one target drive (a vault, the staging
//! drive or the cloud folder) that is connected right now, as one session.
//! Erasures and releases go first, then every copy runs through the engine
//! (small files in parallel); a replaced file goes to the drive's trash.

use crate::db::{self, Db};
use crate::engine::{self, move_to_trash, CopyTask, EngineOptions, OnExisting};
use crate::locations;
use crate::models::*;
use crate::scan::{mtime_secs, Cancelled, Sink};
use anyhow::{anyhow, Result};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug)]
struct Waiting(String);
impl std::fmt::Display for Waiting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "waiting for {}", self.0)
    }
}
impl std::error::Error for Waiting {}

const EMIT_EVERY: Duration = Duration::from_millis(300);

pub fn apply(db: &Db, app: &impl Sink, vault: &Location, cancel: Arc<AtomicBool>, pause: Arc<AtomicBool>, opts: &EngineOptions) {
    let mut prog = JobProgress {
        job_id: vault.id.clone(),
        phase: "applying".into(),
        status: "running".into(),
        ..Default::default()
    };
    let mut counts = Counts::default();
    let session = db.conn().and_then(|c| db::start_session(&c, &vault.id)).ok();
    let result = apply_inner(db, app, vault, session, &cancel, &pause, opts, &mut prog, &mut counts);
    prog.done = true;
    prog.current.clear();
    prog.status = match result {
        Ok(()) if cancel.load(Ordering::Relaxed) => "cancelled".into(),
        Ok(()) if prog.failed > 0 => "done_with_errors".into(),
        Ok(()) => "done".into(),
        Err(e) if e.is::<Cancelled>() => "cancelled".into(),
        Err(_) => "failed".into(),
    };
    if let (Some(id), Ok(c)) = (session, db.conn()) {
        let _ = db::finish_session(&c, id, &prog.status, counts.copied, counts.replaced, counts.erased, counts.released, prog.skipped, prog.failed, prog.bytes_done);
    }
    app.apply(&prog);
}

#[derive(Default)]
struct Counts {
    copied: i64,
    replaced: i64,
    erased: i64,
    released: i64,
}

struct Tagged {
    action: Action,
    source_id: String,
    size: i64,
    mtime: i64,
}

/// The destination as it is now against the catalog record the plan was
/// made from. A file edited on the vault since (or one that appeared there)
/// must not be replaced on the strength of a stale plan.
fn destination_changed(live: Option<(i64, i64)>, known: Option<(i64, i64)>) -> Option<String> {
    match (live, known) {
        (Some((ls, lm)), Some((ks, km))) if ls != ks || (lm - km).abs() > engine::MTIME_TOLERANCE => Some(format!(
            "the file on the vault changed since this was planned ({ls} bytes now, {ks} then); scan the drive and decide again"
        )),
        (Some(_), None) => Some("a file appeared at the destination since this was planned; scan the drive and decide again".to_string()),
        _ => None,
    }
}

/// Before a `delete` or `release` is carried out, make sure the copy that
/// justifies it is really there. The planner records that copy's drive in
/// `source_location_id` and its path in `source_rel`.
fn check_keeper(a: &Action, locs: &[Location]) -> Result<()> {
    if a.source_location_id.is_empty() {
        anyhow::bail!("this erase was planned by an older version and names no copy to check; rebuild the plan (scan a drive) and approve it again");
    }
    let Some(keeper) = locs.iter().find(|l| l.id == a.source_location_id) else {
        anyhow::bail!("the drive that holds the other copy is no longer registered; nothing erased");
    };
    if keeper.online {
        let path = Path::new(&keeper.root_path).join(&a.source_rel);
        match fs::metadata(&path) {
            Ok(md) if md.is_file() => {
                // An "identical" erase must still see an identical size.
                if a.reason.starts_with("Identical copy") && md.len() as i64 != a.size {
                    anyhow::bail!("the copy on {} has changed since this was planned ({} bytes now, {} then); nothing erased", keeper.name, md.len(), a.size);
                }
                Ok(())
            }
            _ => anyhow::bail!("the copy on {} that justified this erase is not there ({}); nothing erased", keeper.name, a.source_rel),
        }
    } else if crate::plan::record_is_fresh(keeper) {
        Ok(())
    } else {
        anyhow::bail!("{} has not been seen for more than {} days; connect it so the copy can be checked before anything is erased", keeper.name, crate::plan::FRESH_DAYS)
    }
}

/// The checksum of a file as it is now: the one on record while size and
/// date still match and no verify has disputed it, else a full read (which
/// then goes into the record).
fn checksum_now(conn: &rusqlite::Connection, loc: &Location, rel: &str, cancel: &AtomicBool, pause: &AtomicBool) -> Result<String> {
    let path = Path::new(&loc.root_path).join(rel);
    let md = fs::metadata(&path)?;
    let (size, mtime) = (md.len() as i64, mtime_secs(&md));
    let record = db::get_file(conn, &loc.id, rel)?.filter(|(s, m, _)| *s == size && (m - mtime).abs() <= engine::MTIME_TOLERANCE);
    let disputed = db::has_mismatch(conn, &loc.id, rel)?;
    if let Some((_, _, Some(hash))) = &record {
        if !disputed {
            return Ok(hash.clone());
        }
    }
    let hash = engine::hash_path_cancellable(&path, cancel, pause)?;
    if let Some((s, m, None)) = record {
        db::save_sums(conn, &loc.id, rel, s, m, Some(&hash), None)?;
    }
    Ok(hash)
}

/// The last question before a duplicate is erased: is the copy that stays
/// really the same, byte for byte? Same name, size and date (or the same
/// start and end) are how it was found, not proof.
fn check_same_content(conn: &rusqlite::Connection, a: &Action, target: &Location, locs: &[Location], cancel: &AtomicBool, pause: &AtomicBool) -> Result<()> {
    // An older version is meant to differ, and a routine may erase a file
    // that has no other copy: neither claims to be a duplicate.
    let itself = a.source_location_id == a.target_location_id && a.source_rel.eq_ignore_ascii_case(&a.target_rel);
    if itself || a.reason.starts_with("Older version") {
        return Ok(());
    }
    let Some(keeper) = locs.iter().find(|l| l.id == a.source_location_id) else {
        anyhow::bail!("the drive that holds the other copy is no longer registered; nothing erased");
    };
    let kept = if keeper.online {
        let len = |l: &Location, rel: &str| fs::metadata(Path::new(&l.root_path).join(rel)).map(|m| m.len());
        if len(keeper, &a.source_rel)? != len(target, &a.target_rel)? {
            anyhow::bail!("the copy on {} is not the same size any more; nothing erased", keeper.name);
        }
        checksum_now(conn, keeper, &a.source_rel, cancel, pause)?
    } else {
        let on_record = db::get_file(conn, &keeper.id, &a.source_rel)?.and_then(|(_, _, h)| h);
        match on_record {
            Some(h) if !db::has_mismatch(conn, &keeper.id, &a.source_rel)? => h,
            _ => return Err(Waiting(format!("{}, to compare the two copies in full", keeper.name)).into()),
        }
    };
    if checksum_now(conn, target, &a.target_rel, cancel, pause)? != kept {
        anyhow::bail!("not a duplicate: the copy on {} has different content; nothing erased", keeper.name);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_inner(
    db: &Db,
    app: &impl Sink,
    vault: &Location,
    session: Option<i64>,
    cancel: &AtomicBool,
    pause: &AtomicBool,
    opts: &EngineOptions,
    prog: &mut JobProgress,
    counts: &mut Counts,
) -> Result<()> {
    let conn = db.conn()?;
    let actions = db::approved_actions_for(&conn, &vault.id)?;
    let disks = locations::list_disks();
    let mut locs = db::list_locations(&conn)?;
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    prog.files_total = actions.len() as i64;
    prog.bytes_total = actions.iter().map(|a| a.size).sum();
    let root = Path::new(&vault.root_path);
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let seen = db::now();
    let mut last_emit = Instant::now();

    // A drive Windows has flagged for a disk check (pulled without a safe
    // eject) is not written to: every change to it waits, with the reason
    // on the change, until chkdsk has cleared the flag. Reads go on.
    let flagged = locations::disk_for(root, &disks).map(|d| d.mount_point.clone()).filter(|m| !m.is_empty()).is_some_and(|m| crate::health::volume_dirty(&m) == Some(true));
    if flagged {
        let actions = db::approved_actions_for(&conn, &vault.id)?;
        prog.files_total = actions.len() as i64;
        for a in &actions {
            prog.skipped += 1;
            db::set_action_result(&conn, a.id, "approved", Some(&format!("waiting: {} needs a disk check first (Drives → Drive tools → Scan and repair)", vault.name)))?;
        }
        return Ok(());
    }

    // Pass 1: erasures and releases now; copies are checked and queued.
    let mut tasks: Vec<CopyTask<Tagged>> = Vec::new();
    let mut planner_batch_marked = false;
    let mut twins = crate::twins::Guard::load(&conn)?;
    for a in actions {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        prog.current = a.target_rel.clone();
        // Neither end may be one of two files that differ only in capitals.
        let twin = twins.refuse(vault, &a.target_rel).or_else(|| locs.iter().find(|l| l.id == a.source_location_id).and_then(|l| twins.refuse(l, &a.source_rel)));
        let outcome: Result<Option<&'static str>> = match a.kind.as_str() {
            _ if twin.is_some() => Err(anyhow!("{}", twin.unwrap_or_default())),
            "delete" | "release" => (|| {
                // A scheduled erase waits for its day.
                if let Some(due) = a.due_at.as_deref() {
                    if due > db::now().as_str() {
                        return Err(Waiting(format!("its due date, {}", &due[..10])).into());
                    }
                }
                // Guard: an erase is only as good as the copy it relies on.
                // Re-check that copy on disk when its drive is here; when it
                // is away, its record must be recent.
                check_keeper(&a, &locs)?;
                app.apply(prog);
                check_same_content(&conn, &a, vault, &locs, cancel, pause)?;
                if !planner_batch_marked {
                    crate::trash::mark_planner_batch(root, &stamp);
                    planner_batch_marked = true;
                }
                move_to_trash(root, &a.target_rel, &stamp)?;
                db::delete_file(&conn, &vault.id, &a.target_rel)?;
                prog.deleted += 1;
                let note = if a.kind == "release" {
                    counts.released += 1;
                    "staged copy released to the staging drive's trash folder"
                } else {
                    counts.erased += 1;
                    "moved to the drive's trash folder"
                };
                db::insert_change(&conn, session, &vault.id, &a.kind, &a.target_rel, &a.source_location_id, &a.source_rel, a.size, &a.reason, Some(&stamp), Some(note))?;
                Ok(Some(note))
            })(),
            "copy" | "replace" | "conflict" => match locs.iter().find(|l| l.id == a.source_location_id && l.online) {
                None => Err(Waiting(a.source_name.clone().unwrap_or_else(|| "the source drive".into())).into()),
                Some(src) => {
                    let sp = Path::new(&src.root_path).join(&a.source_rel);
                    let dst = root.join(&a.target_rel);
                    let live = fs::metadata(&dst).ok().map(|m| (m.len() as i64, mtime_secs(&m)));
                    let recorded = db::get_file(&conn, &vault.id, &a.target_rel)?.map(|(s, m, _)| (s, m));
                    match fs::metadata(&sp) {
                        Err(e) => Err(anyhow!("source file unreadable: {e}")),
                        Ok(_) if destination_changed(live, recorded).is_some() => Err(anyhow!("{}", destination_changed(live, recorded).unwrap_or_default())),
                        Ok(md) => {
                            let size = md.len() as i64;
                            let mtime = mtime_secs(&md);
                            let known = db::file_hash(&conn, &src.id, &a.source_rel, size, mtime)?;
                            tasks.push(CopyTask {
                                src: sp,
                                dst: root.join(&a.target_rel),
                                size,
                                mtime,
                                known_hash: known,
                                on_existing: OnExisting::Trash { root: root.to_path_buf(), stamp: stamp.clone() },
                                tag: Tagged { source_id: src.id.clone(), size, mtime, action: a.clone() },
                            });
                            Ok(None) // decided when the copy finishes
                        }
                    }
                }
            },
            other => Err(anyhow!("unknown change type '{other}'")),
        };
        match outcome {
            Ok(None) => continue,
            Ok(Some(note)) => db::set_action_result(&conn, a.id, "done", Some(note))?,
            // Stopped while comparing: the change stays approved.
            Err(e) if e.is::<Cancelled>() => break,
            Err(e) if e.is::<Waiting>() => {
                prog.skipped += 1;
                db::set_action_result(&conn, a.id, "approved", Some(&e.to_string()))?;
            }
            Err(e) => {
                prog.failed += 1;
                db::set_action_result(&conn, a.id, "failed", Some(&e.to_string()))?;
            }
        }
        prog.bytes_done += a.size;
        prog.files_done += 1;
        if last_emit.elapsed() > EMIT_EVERY {
            app.apply(prog);
            last_emit = Instant::now();
        }
    }

    // Pass 2: the copies, through the engine. The whole batch must fit first.
    if !cancel.load(Ordering::Relaxed) {
        let needed: u64 = tasks.iter().map(|t| t.size.max(0) as u64).sum();
        engine::check_free_space(root, needed)?;
    }
    let base_bytes = prog.bytes_done;
    let moved = AtomicI64::new(0);
    let mut db_error: Option<anyhow::Error> = None;
    let mut denied: Vec<CopyItem> = Vec::new();
    engine::run_copies(tasks, opts, cancel, pause, &moved, |event| {
        if let Some(o) = event {
            let a = &o.tag.action;
            prog.current = a.target_rel.clone();
            let result: Result<()> = match o.result {
                Ok(c) => {
                    let hash = c.hash.as_deref();
                    db::upsert_file(&conn, &vault.id, &a.target_rel, o.tag.size, o.tag.mtime, hash, &seen)
                        .and_then(|_| db::upsert_file(&conn, &o.tag.source_id, &a.source_rel, o.tag.size, o.tag.mtime, hash, &seen))
                        .and_then(|_| {
                            prog.copied += 1;
                            if a.kind == "copy" && !c.replaced {
                                counts.copied += 1;
                            } else {
                                counts.replaced += 1;
                            }
                            let note = match (c.hash.is_some(), c.replaced) {
                                (true, true) => "copied and verified; the old copy went to the drive's trash folder",
                                (true, false) => "copied and verified",
                                (false, true) => "copied; the old copy went to the drive's trash folder",
                                (false, false) => "copied",
                            };
                            let kind = if c.replaced { "replace" } else { "copy" };
                            db::insert_change(&conn, session, &vault.id, kind, &a.target_rel, &o.tag.source_id, &a.source_rel, o.tag.size, &a.reason, if c.replaced { Some(&stamp) } else { None }, Some(note))?;
                            db::set_action_result(&conn, a.id, "done", Some(note))
                        })
                }
                Err(e) if e.is::<Cancelled>() => Ok(()),
                Err(e) => {
                    prog.failed += 1;
                    if crate::worker::is_access_denied(&e) {
                        denied.push(CopyItem { src: o.src.display().to_string(), dst: o.dst.display().to_string(), size: o.size, mtime: o.mtime });
                    }
                    db::set_action_result(&conn, a.id, "failed", Some(&e.to_string()))
                }
            };
            if let Err(e) = result {
                db_error.get_or_insert(e);
            }
            prog.files_done += 1;
        }
        prog.bytes_done = base_bytes + moved.load(Ordering::Relaxed);
        if last_emit.elapsed() > EMIT_EVERY {
            app.apply(prog);
            last_emit = Instant::now();
        }
    });
    if !denied.is_empty() {
        app.denied(&DeniedFiles { op_id: format!("apply:{}", vault.id), items: denied, is_move: false, verify: opts.verify, trash_root: vault.root_path.clone() });
    }
    prog.bytes_done = base_bytes + moved.load(Ordering::Relaxed);
    if let Some(e) = db_error {
        return Err(e);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::NoSink;

    fn mk(id: &str, kind: &str, root: &Path) -> Location {
        Location {
            id: id.into(),
            name: id.to_uppercase(),
            kind: kind.into(),
            root_path: root.to_string_lossy().into(),
            created_at: db::now(),
            ..Default::default()
        }
    }

    fn act(kind: &str, target: &str, rel: &str, source: &str, size: i64) -> NewAction {
        NewAction {
            kind: kind.into(),
            target_location_id: target.into(),
            target_rel: rel.into(),
            source_location_id: source.into(),
            source_rel: rel.into(),
            size,
            reason: String::new(),
            ..Default::default()
        }
    }

    fn no_flags() -> (Arc<AtomicBool>, Arc<AtomicBool>) {
        (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)))
    }

    /// Same name, size and date is not enough: an erase reads both copies.
    #[test]
    fn a_duplicate_is_erased_only_when_every_byte_matches() {
        let dir = std::env::temp_dir().join(format!("vault-backup-same-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let (vault, keeper) = (dir.join("vault"), dir.join("keeper"));
        let away = dir.join("away");
        let when = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let put = |root: &Path, id: &str, rel: &str, bytes: &[u8], hash: Option<&str>| {
            fs::create_dir_all(root).unwrap();
            fs::write(root.join(rel), bytes).unwrap();
            fs::File::options().write(true).open(root.join(rel)).unwrap().set_modified(when).unwrap();
            db::upsert_file(&c, id, rel, bytes.len() as i64, 1_700_000_000, hash, "s").unwrap();
        };
        // The middle byte differs: size, date, start and end all agree.
        let mut other = vec![7u8; 400_000];
        let same = other.clone();
        other[200_000] = 8;
        put(&vault, "vault", "same.bin", &same, None);
        put(&keeper, "keeper", "same.bin", &same, None);
        put(&vault, "vault", "middle.bin", &same, None);
        put(&keeper, "keeper", "middle.bin", &other, None);
        put(&vault, "vault", "older.bin", &same, None);
        put(&keeper, "keeper", "older.bin", &other[..300_000], None);
        put(&vault, "vault", "rotten.bin", &same, None);
        put(&keeper, "keeper", "rotten.bin", &other, Some(blake3::hash(&same).to_hex().as_str()));
        put(&vault, "vault", "unread.bin", &same, None);
        put(&vault, "vault", "known.bin", &same, None);
        for (id, root) in [("vault", &vault), ("keeper", &keeper), ("away", &away)] {
            let mut l = mk(id, "vault", root);
            l.last_seen = Some(db::now());
            db::insert_location(&c, &l).unwrap();
        }
        // A drive that is away: one copy has a checksum on record, one not.
        db::upsert_file(&c, "away", "unread.bin", 400_000, 1_700_000_000, None, "s").unwrap();
        db::upsert_file(&c, "away", "known.bin", 400_000, 1_700_000_000, Some(blake3::hash(&same).to_hex().as_str()), "s").unwrap();
        // A verify has read the kept copy back and found it changed.
        db::upsert_mismatch(&c, "keeper", "rotten.bin", "a", "b").unwrap();
        let erase = |rel: &str, from: &str, reason: &str| {
            let mut a = act("delete", "vault", rel, from, 400_000);
            a.reason = reason.into();
            a
        };
        db::replace_pending_actions(
            &c,
            &[
                erase("same.bin", "keeper", "Identical copy also on KEEPER"),
                erase("middle.bin", "keeper", "Identical copy also on KEEPER"),
                erase("older.bin", "keeper", "Older version; KEEPER has the most recent one"),
                erase("rotten.bin", "keeper", "Same content as KEEPER: rotten.bin"),
                erase("unread.bin", "away", "Identical copy also on AWAY"),
                erase("known.bin", "away", "Identical copy also on AWAY"),
            ],
        )
        .unwrap();
        let ids: Vec<i64> = db::list_actions(&c, Some("pending"), None, 10).unwrap().iter().map(|a| a.id).collect();
        db::set_actions_status(&c, &ids, "approved").unwrap();
        let mut v = mk("vault", "vault", &vault);
        v.online = true;
        let (cancel, pause) = no_flags();
        apply(&db, &NoSink, &v, cancel, pause, &EngineOptions::default());
        let actions = db::list_actions(&c, None, Some("vault"), 10).unwrap();
        let result = |rel: &str| actions.iter().find(|a| a.target_rel == rel).map(|a| (a.status.clone(), a.note.clone().unwrap_or_default())).unwrap();
        for (rel, erased) in [("same.bin", true), ("older.bin", true), ("known.bin", true), ("middle.bin", false), ("rotten.bin", false), ("unread.bin", false)] {
            assert_eq!(!vault.join(rel).exists(), erased, "{rel}: {:?}", result(rel));
        }
        assert!(result("middle.bin").1.contains("different content"), "{:?}", result("middle.bin"));
        assert_eq!(result("rotten.bin").0, "failed");
        assert_eq!(result("unread.bin").0, "approved", "waits for the other drive");
        assert!(result("unread.bin").1.contains("waiting for AWAY"));
        drop(c);
        drop(db);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn applies_copy_and_delete_and_waits_for_offline_sources() {
        let dir = std::env::temp_dir().join(format!("vault-backup-apply-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let vault = dir.join("vault");
        let phone = dir.join("phone");
        fs::create_dir_all(vault.join("Pictures")).unwrap();
        fs::create_dir_all(phone.join("Pictures")).unwrap();
        fs::write(phone.join("Pictures/new.jpg"), b"new photo").unwrap();
        fs::write(vault.join("Pictures/dup.jpg"), b"dup").unwrap();
        fs::write(phone.join("Documents.txt"), b"x").unwrap();
        // A second vault holds the copy that justifies the erase; for
        // "gone.jpg" it does not, and that erase must be refused.
        let keeper = dir.join("keeper");
        fs::create_dir_all(keeper.join("Pictures")).unwrap();
        fs::write(keeper.join("Pictures/dup.jpg"), b"dup").unwrap();
        fs::write(vault.join("Pictures/gone.jpg"), b"only copy").unwrap();
        // Edited on the vault after the plan was made: must not be replaced.
        fs::write(phone.join("Pictures/edited.jpg"), b"staged").unwrap();
        fs::write(vault.join("Pictures/edited.jpg"), b"edited on the vault").unwrap();
        db::upsert_file(&c, "vault", "Pictures/edited.jpg", 3, 1, None, "s").unwrap();
        db::insert_location(&c, &mk("vault", "vault", &vault)).unwrap();
        db::insert_location(&c, &mk("keeper", "vault", &keeper)).unwrap();
        db::insert_location(&c, &mk("phone", "device", &phone)).unwrap();
        db::insert_location(&c, &mk("usb", "device", &dir.join("missing"))).unwrap();
        db::upsert_file(&c, "vault", "Pictures/dup.jpg", 3, 1, None, "s").unwrap();
        db::upsert_file(&c, "vault", "Pictures/gone.jpg", 9, 1, None, "s").unwrap();
        let mut dup = act("delete", "vault", "Pictures/dup.jpg", "keeper", 3);
        dup.reason = "Identical copy also on KEEPER".into();
        let mut gone = act("delete", "vault", "Pictures/gone.jpg", "keeper", 9);
        gone.reason = "Identical copy also on KEEPER".into();
        db::replace_pending_actions(
            &c,
            &[
                act("copy", "vault", "Pictures/new.jpg", "phone", 9),
                dup,
                gone,
                act("replace", "vault", "Pictures/edited.jpg", "phone", 6),
                act("copy", "vault", "Videos/far.mp4", "usb", 100),
            ],
        )
        .unwrap();
        let ids: Vec<i64> = db::list_actions(&c, Some("pending"), None, 10).unwrap().iter().map(|a| a.id).collect();
        db::set_actions_status(&c, &ids, "approved").unwrap();
        let mut v = mk("vault", "vault", &vault);
        v.online = true;
        let (cancel, pause) = no_flags();
        apply(&db, &NoSink, &v, cancel, pause, &EngineOptions::default());

        assert_eq!(fs::read(vault.join("Pictures/new.jpg")).unwrap(), b"new photo");
        assert!(!vault.join("Pictures/dup.jpg").exists());
        assert!(vault.join(crate::locations::TRASH_DIR).is_dir(), "deleted file went to the trash");
        assert!(vault.join("Pictures/gone.jpg").exists(), "no copy on the keeper: nothing erased");
        let actions = db::list_actions(&c, None, Some("vault"), 10).unwrap();
        let status = |rel: &str| actions.iter().find(|a| a.target_rel == rel).unwrap().clone();
        assert_eq!(status("Pictures/new.jpg").status, "done");
        assert_eq!(status("Pictures/dup.jpg").status, "done");
        let refused = status("Pictures/gone.jpg");
        assert_eq!(refused.status, "failed");
        assert!(refused.note.as_deref().unwrap_or("").contains("not there"), "{:?}", refused.note);
        let edited = status("Pictures/edited.jpg");
        assert_eq!(edited.status, "failed");
        assert!(edited.note.as_deref().unwrap_or("").contains("changed since"), "{:?}", edited.note);
        assert_eq!(fs::read(vault.join("Pictures/edited.jpg")).unwrap(), b"edited on the vault");
        // The batch the planner made is never auto-purged.
        let batches = crate::trash::list(&vault).unwrap();
        assert!(!batches.is_empty());
        let r = crate::trash::purge_older_than(&vault, 0).unwrap();
        assert_eq!(r.purged, 0, "planner batches survive the retention purge");
        assert!(!vault.join("Pictures/dup.jpg").exists());
        let far = status("Videos/far.mp4");
        assert_eq!(far.status, "approved", "offline source keeps the approval");
        assert!(far.note.as_deref().unwrap_or("").contains("waiting for USB"));
        let hits = db::search_files(&c, "new.jpg", Some("vault"), 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].hash.is_some());
        let sessions = db::list_sessions(&c, 5).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!((sessions[0].copied, sessions[0].erased, sessions[0].waiting, sessions[0].failed), (1, 1, 1, 2));

        // A conflict approved by hand replaces the newer vault copy, which goes to the trash.
        fs::write(vault.join("Pictures/new.jpg"), b"edited on the vault").unwrap();
        // The scan has seen the edit: the catalog matches the disk, so the
        // approved conflict goes ahead (an unseen edit would be refused).
        let md = fs::metadata(vault.join("Pictures/new.jpg")).unwrap();
        db::upsert_file(&c, "vault", "Pictures/new.jpg", md.len() as i64, mtime_secs(&md), None, "s").unwrap();
        db::replace_pending_actions(&c, &[act("conflict", "vault", "Pictures/new.jpg", "phone", 9)]).unwrap();
        assert_eq!(db::set_actions_status_for_vault(&c, "vault", "pending", "approved").unwrap(), 0, "approve-all never approves a conflict");
        let ids: Vec<i64> = db::list_actions(&c, Some("pending"), None, 10).unwrap().iter().map(|a| a.id).collect();
        db::set_actions_status(&c, &ids, "approved").unwrap();
        let (cancel, pause) = no_flags();
        apply(&db, &NoSink, &v, cancel, pause, &EngineOptions::default());
        assert_eq!(fs::read(vault.join("Pictures/new.jpg")).unwrap(), b"new photo");
        let trashed: Vec<_> = walkdir::WalkDir::new(vault.join(crate::locations::TRASH_DIR))
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(trashed.contains(&"new.jpg".to_string()), "{trashed:?}");
        assert_eq!(db::list_sessions(&c, 5).unwrap()[0].replaced, 1);

        // A release on the staging drive moves the staged copy to its trash.
        let stage = dir.join("stage");
        fs::create_dir_all(stage.join("Music")).unwrap();
        fs::write(stage.join("Music/s.mp3"), b"song").unwrap();
        db::insert_location(&c, &mk("stage", "staging", &stage)).unwrap();
        db::upsert_file(&c, "stage", "Music/s.mp3", 4, 1, None, "s").unwrap();
        // The vault copy the release relies on is really there.
        fs::create_dir_all(vault.join("Music")).unwrap();
        fs::write(vault.join("Music/s.mp3"), b"song").unwrap();
        db::replace_pending_actions(&c, &[NewAction { kind: "release".into(), target_location_id: "stage".into(), target_rel: "Music/s.mp3".into(), source_location_id: "vault".into(), source_rel: "Music/s.mp3".into(), size: 4, reason: String::new(), ..Default::default() }]).unwrap();
        let ids: Vec<i64> = db::list_actions(&c, Some("pending"), None, 10).unwrap().iter().map(|a| a.id).collect();
        db::set_actions_status(&c, &ids, "approved").unwrap();
        let mut s = mk("stage", "staging", &stage);
        s.online = true;
        let (cancel, pause) = no_flags();
        apply(&db, &NoSink, &s, cancel, pause, &EngineOptions::default());
        assert!(!stage.join("Music/s.mp3").exists());
        assert!(stage.join(crate::locations::TRASH_DIR).is_dir());
        assert_eq!(db::location_stats(&c, "stage").unwrap().0, 0);
        assert_eq!(db::list_sessions(&c, 5).unwrap()[0].released, 1);
        drop(c);
        drop(db);
        fs::remove_dir_all(&dir).unwrap();
    }
}
