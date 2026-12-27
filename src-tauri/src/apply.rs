//! Carry out the approved changes for one target drive (a vault, the staging
//! drive or the cloud folder) that is connected right now, as one session.
//! Erasures and releases go first, then every copy runs through the engine
//! (small files in parallel); a replaced file goes to the drive's trash.

use crate::approvals::{self, fault, Fault, Seen};
use crate::db::{self, Db};
use crate::engine::{self, move_to_trash, CopyTask, EngineOptions, OnExisting};
use crate::lanes::{self, Turn};
use crate::locations;
use crate::models::*;
use crate::scan::{mtime_secs, Cancelled, Sink};
use anyhow::{anyhow, Result};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug)]
struct Waiting(String);
impl std::fmt::Display for Waiting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "waiting for {}", self.0)
    }
}
impl std::error::Error for Waiting {}

/// The owner (or a new plan) took the approval back while the run was on:
/// the change is left as they put it.
#[derive(Debug)]
struct Withdrawn;
impl std::fmt::Display for Withdrawn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no longer approved")
    }
}
impl std::error::Error for Withdrawn {}

const EMIT_EVERY: Duration = Duration::from_millis(300);

#[cfg(test)]
pub fn apply(db: &Db, app: &impl Sink, vault: &Location, cancel: Arc<AtomicBool>, pause: Arc<AtomicBool>, opts: &EngineOptions) {
    apply_only(db, app, vault, None, cancel, pause, opts)
}

/// `only` keeps it to these changes: a routine that acts by itself carries
/// out its own, never what else the owner has approved for later.
pub fn apply_only(db: &Db, app: &impl Sink, vault: &Location, only: Option<&[i64]>, cancel: Arc<AtomicBool>, pause: Arc<AtomicBool>, opts: &EngineOptions) {
    let mut prog = JobProgress {
        job_id: vault.id.clone(),
        phase: "applying".into(),
        status: "running".into(),
        ..Default::default()
    };
    let mut counts = Counts::default();
    let session = db.conn().and_then(|c| db::start_session(&c, &vault.id)).ok();
    let result = apply_inner(db, app, vault, only, session, &cancel, &pause, opts, &mut prog, &mut counts);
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
        let _ = db::finish_session(&c, id, &prog.status, counts.copied, counts.replaced, counts.erased, counts.released, prog.skipped, prog.failed + prog.returned, prog.bytes_done);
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
    source: Seen,
    /// Its content was only in the cloud before the copy.
    cloud: bool,
}

/// Held from the last look at a kept copy until the other one is in the
/// trash: two drives being worked on at once can never erase a file and the
/// copy that justified it.
static ERASING: Mutex<()> = Mutex::new(());

/// A file as it is on the disk now, with its checksum when the record still
/// describes it. `None` when it is not there.
fn on_disk(conn: &rusqlite::Connection, loc: &Location, rel: &str) -> Result<Option<Seen>> {
    let root = Path::new(&loc.root_path);
    match fs::metadata(root.join(rel)) {
        Ok(md) if md.is_file() => {
            let (size, mtime) = (md.len() as i64, mtime_secs(&md));
            Ok(Some(Seen { size, mtime, hash: db::file_hash(conn, &loc.id, rel, size, mtime)? }))
        }
        Ok(_) => Ok(None),
        // Pulled while working: the change waits, nothing is gone.
        Err(_) if !root.is_dir() => Err(Waiting(loc.name.clone()).into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("{rel} on {} cannot be read: {e}", loc.name)),
    }
}

fn in_cloud(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|md| crate::computer::is_cloud_only(&md))
}

/// Nothing moved between the check and the act?
fn still(conn: &rusqlite::Connection, loc: &Location, rel: &str, was: &Seen) -> Result<()> {
    match on_disk(conn, loc, rel)? {
        Some(now) if now.size == was.size && now.mtime == was.mtime => Ok(()),
        _ => Err(fault("changed", format!("{rel} on {} changed while it was being checked; nothing erased", loc.name)).into()),
    }
}

/// Is the change still approved? Asked right before each file: a run can take
/// hours, and a decision taken meanwhile counts.
fn approved(conn: &rusqlite::Connection, id: i64) -> Result<()> {
    match db::get_action(conn, id)? {
        Some(a) if a.status == "approved" => Ok(()),
        _ => Err(Withdrawn.into()),
    }
}

/// Two drives, one of them registered inside the other, can name one file
/// twice: there is no second copy then.
fn two_files(a: &Path, b: &Path) -> Result<()> {
    if engine::same_file(a, b) {
        return Err(fault("different", "both names lead to the same file on the disk; there is no second copy").into());
    }
    Ok(())
}

/// The last look of a copy: approved, and both ends as they were.
fn unchanged(conn: &rusqlite::Connection, a: &Action, src: &Location, target: &Location, source: &Seen, there: Option<&Seen>) -> Result<()> {
    approved(conn, a.id)?;
    match on_disk(conn, src, &a.source_rel)? {
        Some(now) if now.size == source.size && now.mtime == source.mtime => {}
        Some(_) => return Err(fault("changed", format!("the file on {} changed while it was waiting to be copied", src.name)).into()),
        None => return Err(fault("gone", format!("the file is no longer on {}", src.name)).into()),
    }
    match (on_disk(conn, target, &a.target_rel)?, there) {
        (None, _) => Ok(()),
        (Some(now), Some(was)) if now.size == was.size && now.mtime == was.mtime => Ok(()),
        _ => Err(fault("in_way", "a file appeared or changed at the destination while the copy was waiting").into()),
    }
}

/// Record why a change was not carried out; not over what the owner decided
/// about it meanwhile.
fn settle(conn: &rusqlite::Connection, prog: &mut JobProgress, id: i64, e: &anyhow::Error) -> Result<()> {
    if e.is::<Withdrawn>() {
        prog.skipped += 1;
        return Ok(());
    }
    if e.is::<Waiting>() {
        prog.skipped += 1;
        return db::settle_action(conn, id, "approved", None, &e.to_string());
    }
    // Pulled during the copy: it goes on when the drive is back.
    if e.is::<engine::DriveGone>() {
        prog.skipped += 1;
        return db::settle_action(conn, id, "approved", None, &Waiting(format!("a drive that went away during the copy ({e})")).to_string());
    }
    // Not what was approved: the owner decides again.
    if let Some(f) = e.downcast_ref::<Fault>() {
        prog.returned += 1;
        return db::settle_action(conn, id, f.status(), Some(f.kind), &f.why);
    }
    prog.failed += 1;
    db::settle_action(conn, id, "failed", None, &e.to_string())
}

/// Both drives are still the ones this run started with. A letter that went
/// to another drive meanwhile, even to a copy of the first, is not touched.
fn here(places: &engine::Places, a: &Location, b: &Location) -> Result<()> {
    match places.gone([Path::new(&a.root_path), Path::new(&b.root_path)]) {
        None => Ok(()),
        Some(root) => {
            let l = if a.root_path.to_lowercase().starts_with(&root.to_string_lossy().to_lowercase()) { a } else { b };
            Err(Waiting(l.name.clone()).into())
        }
    }
}

/// The checksum of a copy, read from the disk now. The one on record says
/// what the file was; a disk can lose bytes and keep the date, and so can a
/// program that writes into it (an encrypted container does).
fn checksum_read(conn: &rusqlite::Connection, loc: &Location, rel: &str, cancel: &AtomicBool, pause: &AtomicBool, tell: &mut dyn FnMut(i64)) -> Result<String> {
    let path = Path::new(&loc.root_path).join(rel);
    let md = fs::metadata(&path)?;
    let (size, mtime) = (md.len() as i64, mtime_secs(&md));
    let hash = engine::hash_path_telling(&path, cancel, pause, tell)?;
    if let Some((_, _, known)) = db::get_file(conn, &loc.id, rel)?.filter(|(s, m, _)| *s == size && (m - mtime).abs() <= engine::MTIME_TOLERANCE) {
        match known {
            None => db::save_sums(conn, &loc.id, rel, size, mtime, Some(&hash), None)?,
            Some(was) if was != hash => {
                db::upsert_mismatch(conn, &loc.id, rel, &was, &hash)?;
                return Err(fault("different", format!("the copy on {} does not read as it did when it was written; it may be damaged, or was changed with its date kept. Nothing erased", loc.name)).into());
            }
            Some(_) => {}
        }
    }
    Ok(hash)
}

/// The last question before a duplicate is erased: is the copy that stays
/// really the same, byte for byte? Same name, size and date (or the same
/// start and end) are how it was found, not proof.
fn check_same_content(conn: &rusqlite::Connection, a: &Action, target: &Location, keeper: &Location, cancel: &AtomicBool, pause: &AtomicBool, tell: &mut dyn FnMut(i64)) -> Result<()> {
    let len = |l: &Location, rel: &str| fs::metadata(Path::new(&l.root_path).join(rel)).map(|m| m.len());
    let same = len(keeper, &a.source_rel)? == len(target, &a.target_rel)?
        && checksum_read(conn, keeper, &a.source_rel, cancel, pause, tell)? == checksum_read(conn, target, &a.target_rel, cancel, pause, tell)?;
    if !same {
        return Err(fault("different", format!("not a duplicate: the copy on {} has different content; nothing erased", keeper.name)).into());
    }
    Ok(())
}

/// One erase or release, from the checks to the trash.
#[allow(clippy::too_many_arguments)]
fn erase(conn: &rusqlite::Connection, places: &engine::Places, a: &Action, target: &Location, keeper: Option<&Location>, gone: &Seen, kept: Option<&Seen>, stamp: &str, cancel: &AtomicBool, pause: &AtomicBool, tell: &mut dyn FnMut(i64)) -> Result<()> {
    if let Some(keeper) = keeper {
        two_files(&Path::new(&target.root_path).join(&a.target_rel), &Path::new(&keeper.root_path).join(&a.source_rel))?;
    }
    // Another version is meant to differ, and the owner chose which one
    // stays; everything else claims to be a copy, and has to prove it.
    if let Some(keeper) = keeper.filter(|_| a.proof != "different") {
        check_same_content(conn, a, target, keeper, cancel, pause, tell)?;
    }
    let _one_at_a_time = ERASING.lock().unwrap_or_else(|e| e.into_inner());
    approved(conn, a.id)?;
    still(conn, target, &a.target_rel, gone)?;
    if let (Some(keeper), Some(kept)) = (keeper, kept) {
        still(conn, keeper, &a.source_rel, kept)?;
    }
    here(places, target, keeper.unwrap_or(target))?;
    let hash = db::get_file(conn, &target.id, &a.target_rel)?.and_then(|r| r.2);
    move_to_trash(Path::new(&target.root_path), &a.target_rel, stamp)?;
    if let Some(h) = hash {
        db::note_trashed(conn, &target.id, stamp, &a.target_rel, &h)?;
    }
    db::delete_file(conn, &target.id, &a.target_rel)
}

/// Once the copy of a move has landed and been read back, the original goes
/// to the trash of its own drive.
fn retire_original(conn: &rusqlite::Connection, places: &engine::Places, a: &Action, src: &Location, target: &Location, was: &Seen, stamp: &str) -> Result<()> {
    let root = Path::new(&src.root_path);
    two_files(&root.join(&a.source_rel), &Path::new(&target.root_path).join(&a.target_rel))?;
    let _one_at_a_time = ERASING.lock().unwrap_or_else(|e| e.into_inner());
    still(conn, src, &a.source_rel, was)?;
    match on_disk(conn, target, &a.target_rel)? {
        Some(now) if now.size == was.size => {}
        _ => return Err(anyhow!("the copy on {} is not there any more", target.name)),
    }
    engine::landed(&Path::new(&target.root_path).join(&a.target_rel), was.size, was.mtime)?;
    here(places, src, target)?;
    crate::trash::mark_planner_batch(root, stamp);
    move_to_trash(root, &a.source_rel, stamp)?;
    db::delete_file(conn, &src.id, &a.source_rel)?;
    // The target's session is about that drive only; this side stands alone.
    db::insert_change(conn, None, &src.id, "delete", &a.source_rel, &target.id, &a.target_rel, a.size, &format!("Moved to {}", target.name), Some(stamp), Some("moved to the drive's trash folder"))?;
    drop_empty_folders(root, &a.source_rel);
    Ok(())
}

/// Folders a move has emptied, up to the drive's own top-level ones.
fn drop_empty_folders(root: &Path, rel: &str) {
    let mut dir = crate::keep::parent(rel);
    while dir.contains('/') && fs::remove_dir(root.join(dir)).is_ok() {
        dir = crate::keep::parent(dir);
    }
}

/// A move within one drive is a rename; a file in the way goes to the trash.
fn move_within(conn: &rusqlite::Connection, a: &Action, loc: &Location, was: &Seen, in_way: Option<&Seen>, stamp: &str) -> Result<bool> {
    let root = Path::new(&loc.root_path);
    let (from, to) = (root.join(&a.source_rel), root.join(&a.target_rel));
    let _one_at_a_time = ERASING.lock().unwrap_or_else(|e| e.into_inner());
    anyhow::ensure!(!engine::same_file(&from, &to), "it is already there: both names lead to the same file");
    approved(conn, a.id)?;
    still(conn, loc, &a.source_rel, was)?;
    let mut aside = None;
    if let Some(old) = in_way {
        still(conn, loc, &a.target_rel, old)?;
        crate::trash::mark_planner_batch(root, stamp);
        aside = Some(engine::trash_file(root, &a.target_rel, stamp)?);
    }
    if let Some(p) = to.parent() {
        fs::create_dir_all(p)?;
    }
    if let Err(e) = engine::rename_new(&from, &to) {
        // The file that was in the way goes back.
        if let Some(old) = aside {
            engine::rename_new(&old, &to).map_err(|b| anyhow!("not moved ({e}), and the file it was to replace is still in the trash: {b}"))?;
        }
        return Err(e.into());
    }
    crate::names::record(conn, &loc.id, &a.source_rel, &a.target_rel)?;
    db::upsert_file(conn, &loc.id, &a.target_rel, was.size, was.mtime, was.hash.as_deref(), &db::now())?;
    drop_empty_folders(root, &a.source_rel);
    Ok(in_way.is_some())
}

#[allow(clippy::too_many_arguments)]
fn apply_inner(
    db: &Db,
    app: &impl Sink,
    vault: &Location,
    only: Option<&[i64]>,
    session: Option<i64>,
    cancel: &AtomicBool,
    pause: &AtomicBool,
    opts: &EngineOptions,
    prog: &mut JobProgress,
    counts: &mut Counts,
) -> Result<()> {
    let conn = db.conn()?;
    let actions: Vec<Action> = db::approved_actions_for(&conn, &vault.id)?.into_iter().filter(|a| only.is_none_or(|ids| ids.contains(&a.id))).collect();
    let disks = locations::list_disks();
    let mut locs = db::list_locations(&conn)?;
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    let places = engine::Places::located(&locs);
    prog.files_total = actions.len() as i64;
    prog.bytes_total = actions.iter().map(|a| a.size).sum();
    let root = Path::new(&vault.root_path);
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let seen = db::now();
    let mut last_emit = Instant::now();

    // A drive Windows has flagged for a disk check (pulled without a safe
    // eject) is not written to: every change to it waits, with the reason
    // on the change, until chkdsk has cleared the flag. Reads go on.
    let flagged = |l: &Location| locations::disk_for(Path::new(&l.root_path), &disks).map(|d| d.mount_point.clone()).filter(|m| !m.is_empty()).is_some_and(|m| crate::health::volume_dirty(&m) == Some(true));
    let checkup = |l: &Location| format!("a disk check of {} (Drives → Drive tools → Scan and repair)", l.name);
    if flagged(vault) {
        for a in &actions {
            prog.skipped += 1;
            db::settle_action(&conn, a.id, "approved", None, &Waiting(checkup(vault)).to_string())?;
        }
        return Ok(());
    }
    let mut moves_from: HashMap<String, bool> = HashMap::new();
    // One file per place and run; a second one for it is a new question.
    let mut taken: HashSet<String> = HashSet::new();
    // For the last look at each copy, which happens on the copy threads.
    let looks = Arc::new(Mutex::new(db.conn()?));

    // Pass 1: erasures and releases now; copies are checked and queued.
    let mut tasks: Vec<CopyTask<Tagged>> = Vec::new();
    let mut planner_batch_marked = false;
    let mut twins = crate::twins::Guard::load(&conn)?;
    // Comparing reads whole files: that waits for its turn on the disks too.
    let turn = {
        let roots = actions.iter().filter_map(|a| locs.iter().find(|l| l.id == a.source_location_id)).map(|l| Path::new(&l.root_path));
        Turn::ask(lanes::Kind::Copy, lanes::of(roots.chain([root])))
    };
    let (mut read, mut speed) = (0i64, crate::meter::Speed::default());
    for a in actions {
        let erases = matches!(a.kind.as_str(), "delete" | "release");
        if erases && (pause.load(Ordering::Relaxed) || turn.take().is_err()) {
            speed.reset();
            prog.rate = 0;
            let went = turn.wait(cancel, &|| pause.load(Ordering::Relaxed), &mut |busy| {
                (prog.step, prog.drive) = busy.map_or_else(Default::default, |d| ("busy".to_string(), d.to_string()));
                app.apply(prog);
            });
            if !went {
                break;
            }
        }
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        (prog.step, prog.drive) = Default::default();
        prog.current = a.target_rel.clone();
        // Neither end may be one of two files that differ only in capitals.
        let twin = twins.refuse(vault, &a.target_rel).or_else(|| locs.iter().find(|l| l.id == a.source_location_id).and_then(|l| twins.refuse(l, &a.source_rel)));
        let outcome: Result<Option<&'static str>> = (|| {
            if let Some(why) = twin {
                return Err(anyhow!("{why}"));
            }
            approved(&conn, a.id)?;
            // A scheduled erase waits for its day.
            if let Some(due) = a.due_at.as_deref().filter(|d| *d > db::now().as_str()) {
                return Err(Waiting(format!("its due date, {}", &due[..10])).into());
            }
            // Every drive it needs is here and was scanned since it came.
            let missing = crate::ready::missing(&locs, &[&a.target_location_id, &a.source_location_id]);
            if !missing.is_empty() {
                return Err(Waiting(missing.join(" and ")).into());
            }
            let alone = approvals::alone(&a.source_location_id, &a.source_rel, &a.target_location_id, &a.target_rel);
            if a.source_location_id.is_empty() {
                anyhow::bail!("this change was planned by an older version and names no other file; scan a drive and approve it again");
            }
            let src = locs.iter().find(|l| l.id == a.source_location_id).ok_or_else(|| anyhow!("the other drive is no longer registered"))?;
            here(&places, vault, src)?;
            // Both files must still be the ones the approval was given for.
            let source = on_disk(&conn, src, &a.source_rel)?;
            let target = on_disk(&conn, vault, &a.target_rel)?;
            if let Some(f) = approvals::check_live(&conn, &a, source.as_ref(), target.as_ref())? {
                // The record learns what the disk has, so that a new decision
                // is about the file as it is.
                for (l, rel, now) in [(src, &a.source_rel, &source), (vault, &a.target_rel, &target)] {
                    if let Some(n) = now {
                        db::upsert_file(&conn, &l.id, rel, n.size, n.mtime, None, &seen)?;
                    }
                }
                return Err(f.into());
            }
            if erases {
                // Comparing would fetch it, and it takes no room as it is.
                if vault.kind == crate::roles::COMPUTER && in_cloud(&root.join(&a.target_rel)) {
                    return Err(fault("gone", "the file is only in the cloud now and takes no room on this computer").into());
                }
                // Nor for the sake of a copy that is to be written over itself.
                if !alone && db::to_be_replaced(&conn, &a.source_location_id, &a.source_rel)? {
                    return Err(fault("confirm", format!("another file is to replace the copy on {}; decide about that first", src.name)).into());
                }
                prog.step = "comparing".to_string();
                let gone = target.ok_or_else(|| anyhow!("the file is no longer there"))?;
                app.apply(prog);
                if !planner_batch_marked {
                    crate::trash::mark_planner_batch(root, &stamp);
                    planner_batch_marked = true;
                }
                let mut tell = |n| {
                    read += n;
                    if last_emit.elapsed() > EMIT_EVERY {
                        speed.note(read);
                        prog.rate = speed.rate();
                        app.apply(prog);
                        last_emit = Instant::now();
                    }
                };
                // Paused in the middle of comparing, others may use the disks.
                lanes::while_going(&turn, pause, |closed| erase(&conn, &places, &a, vault, (!alone).then_some(src), &gone, source.as_ref(), &stamp, cancel, closed, &mut tell))?;
                prog.deleted += 1;
                let note = if a.kind == "release" {
                    counts.released += 1;
                    "staged copy released to the staging drive's trash folder"
                } else {
                    counts.erased += 1;
                    "moved to the drive's trash folder"
                };
                db::insert_change(&conn, session, &vault.id, &a.kind, &a.target_rel, &a.source_location_id, &a.source_rel, a.size, &a.reason, Some(&stamp), Some(note))?;
                return Ok(Some(note));
            }
            if !matches!(a.kind.as_str(), "copy" | "replace" | "conflict" | "move") {
                anyhow::bail!("unknown change type '{}'", a.kind);
            }
            let source = source.ok_or_else(|| anyhow!("the file is no longer there"))?;
            if taken.contains(&a.target_rel.to_lowercase()) {
                return Err(fault("in_way", "another file was copied to this place in the same run").into());
            }
            let is_move = a.kind == "move";
            if is_move && src.id == vault.id {
                let replaced = move_within(&conn, &a, vault, &source, target.as_ref(), &stamp)?;
                counts.copied += 1;
                prog.copied += 1;
                let note = if replaced { "moved; the file that was there went to the drive's trash folder" } else { "moved" };
                db::insert_change(&conn, session, &vault.id, "move", &a.target_rel, &src.id, &a.source_rel, a.size, &a.reason, replaced.then_some(stamp.as_str()), Some(note))?;
                return Ok(Some(note));
            }
            if is_move && *moves_from.entry(src.id.clone()).or_insert_with(|| flagged(src)) {
                return Err(Waiting(checkup(src)).into());
            }
            taken.insert(a.target_rel.to_lowercase());
            // What a plan displaces is purged by hand only: said before it
            // is moved, so that a drive pulled right then does not matter.
            if target.is_some() && !planner_batch_marked {
                crate::trash::mark_planner_batch(root, &stamp);
                planner_batch_marked = true;
            }
            let cloud = src.kind == crate::roles::COMPUTER && in_cloud(&Path::new(&src.root_path).join(&a.source_rel));
            let check = {
                let (looks, a, src, vault, source) = (looks.clone(), a.clone(), src.clone(), vault.clone(), source.clone());
                engine::Check(Arc::new(move || {
                    {
                        let conn = looks.lock().unwrap_or_else(|e| e.into_inner());
                        unchanged(&conn, &a, &src, &vault, &source, target.as_ref())?;
                    }
                    let root = Path::new(&src.root_path);
                    if cloud && in_cloud(&root.join(&a.source_rel)) && !crate::computer::room_for(engine::free_space(root), source.size) {
                        return Err(Waiting("more free space on this computer, to fetch it from the cloud".into()).into());
                    }
                    Ok(())
                }))
            };
            // Old copies go for the sake of this one: it is read back too.
            let sure = is_move || crate::keep_on::is_fetch(&conn, &vault.id, &a.target_rel)?;
            tasks.push(CopyTask {
                name: a.target_rel.clone(),
                sure,
                check: Some(check),
                src: Path::new(&src.root_path).join(&a.source_rel),
                dst: root.join(&a.target_rel),
                size: source.size,
                mtime: source.mtime,
                known_hash: source.hash.clone(),
                on_existing: OnExisting::Trash { root: root.to_path_buf(), stamp: stamp.clone() },
                tag: Tagged { source_id: src.id.clone(), size: source.size, mtime: source.mtime, source, cloud, action: a.clone() },
            });
            Ok(None) // decided when the copy finishes
        })();
        match outcome {
            Ok(None) => continue,
            Ok(Some(note)) => db::set_action_result(&conn, a.id, "done", Some(note))?,
            // Stopped while comparing: the change stays approved.
            Err(e) if e.is::<Cancelled>() => break,
            Err(e) => settle(&conn, prog, a.id, &e)?,
        }
        prog.bytes_done += a.size;
        prog.files_done += 1;
        if last_emit.elapsed() > EMIT_EVERY {
            app.apply(prog);
            last_emit = Instant::now();
        }
    }

    // The copies ask for the disks themselves.
    drop(turn);
    prog.step.clear();
    prog.rate = 0;

    // Pass 2: the copies, through the engine. The whole batch must fit first.
    if !cancel.load(Ordering::Relaxed) {
        let needed: u64 = tasks.iter().map(|t| t.size.max(0) as u64).sum();
        engine::check_free_space(root, needed)?;
        // What is higher on the map goes first; the rest keeps its order.
        let place: HashMap<String, i64> = conn.prepare("SELECT id, position FROM routines")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        tasks.sort_by_key(|t| t.tag.action.routine_id.as_ref().and_then(|id| place.get(id)).copied().unwrap_or(i64::MAX));
    }
    let base_bytes = prog.bytes_done;
    let moved = crate::meter::Meter::default();
    let mut db_error: Option<anyhow::Error> = None;
    let mut denied: Vec<CopyItem> = Vec::new();
    let mut on_event = |event: Option<engine::CopyOutcome<Tagged>>| {
        if let Some(o) = event {
            let a = &o.tag.action;
            let result: Result<()> = match o.result {
                Ok(c) => {
                    if c.replaced {
                        // What a plan displaced is purged by hand only.
                        crate::trash::mark_planner_batch(root, &stamp);
                    }
                    if o.tag.cloud {
                        // As it was: OneDrive may let go of the content again.
                        if let Err(e) = crate::computer::hand_back(&o.src) {
                            eprintln!("{}: stays downloaded: {e}", o.src.display());
                        }
                    }
                    let hash = c.hash.as_deref();
                    db::upsert_file(&conn, &vault.id, &a.target_rel, o.tag.size, o.tag.mtime, hash, &seen)
                        .and_then(|_| db::upsert_file(&conn, &o.tag.source_id, &a.source_rel, o.tag.size, o.tag.mtime, hash, &seen))
                        .and_then(|_| crate::names::copied(&conn, (&o.tag.source_id, &a.source_rel), (&vault.id, &a.target_rel)))
                        .and_then(|_| {
                            // A twin that appeared during the copy is caught
                            // by the trash step, like any other change.
                            let original = locs.iter().find(|l| a.kind == "move" && l.id == o.tag.source_id).map(|src| retire_original(&conn, &places, a, src, vault, &o.tag.source, &stamp));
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
                            let (kind, note) = match original {
                                // The way back is the one of a replace: the old file is on this drive.
                                Some(Ok(())) if c.replaced => ("replace", "moved and verified; the original and the file that was here went to the trash of their own drives".to_string()),
                                Some(Err(e)) if c.replaced => ("replace", format!("copied and verified, the old file went to the trash; the original stays: {e}")),
                                Some(Ok(())) => ("move", "moved and verified; the original went to its own drive's trash folder".to_string()),
                                Some(Err(e)) => ("copy", format!("copied and verified; the original stays: {e}")),
                                None => (if c.replaced { "replace" } else { "copy" }, note.to_string()),
                            };
                            let note = note.as_str();
                            db::insert_change(&conn, session, &vault.id, kind, &a.target_rel, &o.tag.source_id, &a.source_rel, o.tag.size, &a.reason, if c.replaced { Some(&stamp) } else { None }, Some(note))?;
                            db::set_action_result(&conn, a.id, "done", Some(note))
                        })
                }
                Err(e) if e.is::<Cancelled>() => Ok(()),
                Err(e) => {
                    if crate::worker::is_access_denied(&e) {
                        denied.push(crate::worker::again(&o.src, &o.dst, o.size, o.mtime, &places));
                    }
                    settle(&conn, prog, a.id, &e)
                }
            };
            if let Err(e) = result {
                db_error.get_or_insert(e);
            }
            prog.files_done += 1;
        }
        if last_emit.elapsed() > EMIT_EVERY {
            moved.fill(prog, base_bytes, pause.load(Ordering::Relaxed));
            app.apply(prog);
            last_emit = Instant::now();
        }
    };
    engine::run_copies(tasks, &places, opts, cancel, pause, &moved, &mut on_event);
    if !denied.is_empty() {
        app.denied(&DeniedFiles { op_id: format!("apply:{}", vault.id), items: denied, is_move: false, verify: opts.verify, trash_root: vault.root_path.clone() });
    }
    moved.fill(prog, base_bytes, true);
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
        crate::fresh::mark(&mk("vault", "vault", &vault));
        crate::fresh::mark(&mk("keeper", "vault", &keeper));
        // A drive that is away: one copy has a checksum on record, one not.
        db::upsert_file(&c, "away", "unread.bin", 400_000, 1_700_000_000, None, "s").unwrap();
        db::upsert_file(&c, "away", "known.bin", 400_000, 1_700_000_000, Some(blake3::hash(&same).to_hex().as_str()), "s").unwrap();
        // A verify has read the kept copy back and found it changed.
        db::upsert_mismatch(&c, "keeper", "rotten.bin", "a", "b").unwrap();
        let erase = |rel: &str, from: &str, proof: &str| NewAction { proof: proof.into(), ..act("delete", "vault", rel, from, 400_000) };
        db::replace_pending_actions(
            &c,
            &[
                erase("same.bin", "keeper", "likely"),
                erase("middle.bin", "keeper", "likely"),
                erase("older.bin", "keeper", "different"),
                erase("rotten.bin", "keeper", "same"),
                erase("unread.bin", "away", "likely"),
                erase("known.bin", "away", "same"),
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
        for (rel, erased) in [("same.bin", true), ("older.bin", true), ("known.bin", false), ("middle.bin", false), ("rotten.bin", false), ("unread.bin", false)] {
            assert_eq!(!vault.join(rel).exists(), erased, "{rel}: {:?}", result(rel));
        }
        assert!(result("middle.bin").1.contains("different content"), "{:?}", result("middle.bin"));
        assert_eq!((result("rotten.bin").0.as_str(), result("middle.bin").0.as_str()), ("void", "void"), "not duplicates: off the list, with the reason");
        assert_eq!(result("known.bin").0, "approved", "a checksum on record is no reason to erase while the other drive is away");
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
        // The record as a scan of the drives here has it.
        let see = |id: &str, root: &Path, rel: &str| {
            let md = fs::metadata(root.join(rel)).unwrap();
            db::upsert_file(&c, id, rel, md.len() as i64, mtime_secs(&md), None, "s").unwrap();
        };
        db::upsert_file(&c, "vault", "Pictures/edited.jpg", 3, 1, None, "s").unwrap();
        db::insert_location(&c, &mk("vault", "vault", &vault)).unwrap();
        db::insert_location(&c, &mk("keeper", "vault", &keeper)).unwrap();
        db::insert_location(&c, &mk("phone", "device", &phone)).unwrap();
        db::insert_location(&c, &mk("usb", "device", &dir.join("missing"))).unwrap();
        for (id, kind, root) in [("vault", "vault", &vault), ("keeper", "vault", &keeper), ("phone", "device", &phone)] {
            crate::fresh::mark(&mk(id, kind, root));
        }
        see("vault", &vault, "Pictures/dup.jpg");
        see("vault", &vault, "Pictures/gone.jpg");
        see("keeper", &keeper, "Pictures/dup.jpg");
        see("phone", &phone, "Pictures/new.jpg");
        see("phone", &phone, "Pictures/edited.jpg");
        db::upsert_file(&c, "keeper", "Pictures/gone.jpg", 9, 1, None, "s").unwrap();
        db::upsert_file(&c, "usb", "Videos/far.mp4", 100, 1, None, "s").unwrap();
        let mut dup = act("delete", "vault", "Pictures/dup.jpg", "keeper", 3);
        dup.proof = "likely".into();
        let mut gone = act("delete", "vault", "Pictures/gone.jpg", "keeper", 9);
        gone.proof = "likely".into();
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
        assert_eq!((refused.status.as_str(), refused.fault.as_deref()), ("void", Some("gone")));
        assert!(refused.note.as_deref().unwrap_or("").contains("no longer on KEEPER"), "{:?}", refused.note);
        let edited = status("Pictures/edited.jpg");
        assert_eq!((edited.status.as_str(), edited.fault.as_deref()), ("pending", Some("in_way")), "back to the owner");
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
        see("stage", &stage, "Music/s.mp3");
        crate::fresh::mark(&mk("stage", "staging", &stage));
        // The vault copy the release relies on is really there.
        fs::create_dir_all(vault.join("Music")).unwrap();
        fs::write(vault.join("Music/s.mp3"), b"song").unwrap();
        see("vault", &vault, "Music/s.mp3");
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
