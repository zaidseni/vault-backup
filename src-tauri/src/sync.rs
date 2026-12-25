//! Running a backup job: enumerate the source, copy what is new or changed
//! to the destination (verifying checksums when asked), and in mirror mode
//! move files that vanished from the source into a dated trash folder on
//! the destination instead of deleting them outright.

use crate::db::{self, Db};
use crate::engine::{self, move_to_trash, CopyTask, EngineOptions, Existing, OnExisting, Policy, Resolution};
use crate::models::*;
use crate::scan::{mtime_secs, walk_files, Cancelled, Excluder, Sink, Walked};
use anyhow::{bail, Result};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const EMIT_EVERY: Duration = Duration::from_millis(300);

pub fn join_sub(root: &str, sub: &str) -> PathBuf {
    let sub = sub.trim().trim_matches(['/', '\\']);
    if sub.is_empty() {
        PathBuf::from(root)
    } else {
        Path::new(root).join(sub)
    }
}

/// Catalog path of a file relative to the location root, given the job's
/// sub folder and the path relative to that sub folder.
pub fn join_rel(sub: &str, rel: &str) -> String {
    let sub = sub.trim().trim_matches(['/', '\\']).replace('\\', "/");
    if sub.is_empty() {
        rel.to_string()
    } else {
        format!("{sub}/{rel}")
    }
}

fn emit(app: &impl Sink, prog: &JobProgress) {
    app.job(prog);
}

#[allow(clippy::too_many_arguments)]
pub fn run_job(
    db: &Db,
    app: &impl Sink,
    job: &Job,
    src: &Location,
    dst: &Location,
    run_id: i64,
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
    opts: &EngineOptions,
) {
    let mut prog = JobProgress {
        run_id,
        job_id: job.id.clone(),
        phase: "scanning".to_string(),
        status: "running".to_string(),
        ..Default::default()
    };
    let mut errors: Vec<String> = Vec::new();
    let result = execute(db, app, job, src, dst, &cancel, &pause, opts, &mut prog, &mut errors);
    let status = match result {
        Ok(()) if cancel.load(Ordering::Relaxed) => "cancelled",
        Ok(()) if prog.failed > 0 => "done_with_errors",
        Ok(()) => "done",
        Err(e) if e.is::<Cancelled>() => "cancelled",
        Err(e) => {
            errors.push(e.to_string());
            "failed"
        }
    };
    if let Ok(conn) = db.conn() {
        let _ = db::finish_run(&conn, run_id, status, &prog, &errors);
    }
    prog.done = true;
    prog.status = status.to_string();
    prog.current.clear();
    emit(app, &prog);
}

#[allow(clippy::too_many_arguments)]
fn execute(
    db: &Db,
    app: &impl Sink,
    job: &Job,
    src: &Location,
    dst: &Location,
    cancel: &AtomicBool,
    pause: &AtomicBool,
    opts: &EngineOptions,
    prog: &mut JobProgress,
    errors: &mut Vec<String>,
) -> Result<()> {
    let src_root = join_sub(&src.root_path, &job.source_subpath);
    let dst_root = join_sub(&dst.root_path, &job.dest_subpath);
    if !src_root.is_dir() {
        bail!("Source folder not found: {}", src_root.display());
    }
    if src_root == dst_root || dst_root.starts_with(&src_root) {
        bail!("Destination must not be inside the source folder");
    }
    // The drives this job is about, whatever has their letters later.
    let places = engine::Places::located([src, dst]);
    if let Some(gone) = places.gone([&src_root, &dst_root]) {
        bail!("another drive is at {} now", gone.display());
    }
    fs::create_dir_all(&dst_root)?;
    let ex = Excluder::new(&job.excludes)?;
    let conn = db.conn()?;
    let seen = db::now();

    // Phase 1: enumerate the source.
    let mut list: Vec<Walked> = Vec::new();
    let mut last_emit = Instant::now();
    let src_skipped = walk_files(&src_root, &ex, cancel, |w| {
        prog.files_total += 1;
        prog.bytes_total += w.size;
        list.push(w);
        if last_emit.elapsed() > EMIT_EVERY {
            emit(app, prog);
            last_emit = Instant::now();
        }
        Ok(true)
    })?;
    if src_skipped > 0 && errors.len() < 2000 {
        errors.push(format!("{src_skipped} item(s) under the source could not be read and were left out"));
    }
    emit(app, prog);

    // Catalog rows are written in short bursts, never while a copy or a
    // question to the user is in flight, so scans and the UI keep working.
    let mut rows: Vec<(String, String, i64, i64, Option<String>)> = Vec::new();
    let flush = |conn: &rusqlite::Connection, rows: &mut Vec<(String, String, i64, i64, Option<String>)>| -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        conn.execute_batch("BEGIN IMMEDIATE")?;
        for (loc_id, rel, size, mtime, hash) in rows.drain(..) {
            db::upsert_file(conn, &loc_id, &rel, size, mtime, hash.as_deref(), &seen)?;
        }
        conn.execute_batch("COMMIT")?;
        Ok(())
    };

    // Phase 2: decide what happens to every file (fast), then run the copies
    // through the engine, small files in parallel. A file already at the
    // destination follows the job's conflict policy; a replaced file goes to
    // the destination folder's trash first.
    prog.phase = "copying".to_string();
    let policy = Policy::parse(&job.on_conflict);
    let mut sticky: Option<Resolution> = None;
    let mut src_set: HashSet<String> = HashSet::with_capacity(list.len());
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    struct Planned {
        rel: String,
        src_rel: String,
        dst_rel: String,
        size: i64,
        mtime: i64,
    }
    let mut tasks: Vec<CopyTask<Planned>> = Vec::new();
    let total = list.len();
    let mut names: HashSet<String> = list.iter().map(|w| w.rel.to_lowercase()).collect();
    let mut twins = crate::twins::Guard::load(&conn)?;
    for (i, w) in list.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        // Windows paths are case-insensitive: the mirror pass must not trash
        // a destination file that differs from its source only in case.
        src_set.insert(w.rel.to_lowercase());
        let dst_path = dst_root.join(&w.rel);
        let src_rel = join_rel(&job.source_subpath, &w.rel);
        let dst_rel = join_rel(&job.dest_subpath, &w.rel);
        if let Some(why) = twins.refuse(src, &src_rel).or_else(|| twins.refuse(dst, &dst_rel)) {
            prog.failed += 1;
            prog.files_done += 1;
            prog.bytes_done += w.size;
            if errors.len() < 2000 {
                errors.push(why);
            }
            continue;
        }
        let dst_md = fs::metadata(&dst_path).ok();
        let existing = engine::compare(w.size, w.mtime, dst_md.as_ref().map(|m| (m.len() as i64, mtime_secs(m))));
        let mut res = engine::resolve(policy, existing);
        if res == Resolution::Ask {
            res = match sticky {
                Some(r) => r,
                None => {
                    let md = dst_md.as_ref().expect("a conflict has a destination file");
                    let q = ConflictQuestion {
                        id: uuid::Uuid::new_v4().to_string(),
                        op_id: format!("job:{}", job.id),
                        rel: w.rel.clone(),
                        incoming: FileFacts { path: w.path.display().to_string(), size: w.size, mtime: w.mtime },
                        existing: FileFacts { path: dst_path.display().to_string(), size: md.len() as i64, mtime: mtime_secs(md) },
                        existing_newer: existing == Existing::Newer,
                        remaining: (total - i - 1) as i64,
                    };
                    let answer = app.ask_conflict(&q, cancel);
                    let r = match answer.choice.as_str() {
                        "replace" => Resolution::Replace,
                        "keep_both" => Resolution::KeepBoth,
                        "cancel" => {
                            cancel.store(true, Ordering::Relaxed);
                            break;
                        }
                        _ => Resolution::Skip,
                    };
                    if answer.apply_to_all {
                        sticky = Some(r);
                    }
                    r
                }
            };
        }
        match res {
            Resolution::Copy | Resolution::Replace | Resolution::KeepBoth => {
                let (dst_file, dst_rel) = if res == Resolution::KeepBoth {
                    let rel = |p: &Path| p.strip_prefix(&dst_root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| w.rel.clone());
                    let unique = engine::unique_name(&dst_path, &|p| names.contains(&rel(p).to_lowercase()));
                    let rel = rel(&unique);
                    names.insert(rel.to_lowercase());
                    (unique, join_rel(&job.dest_subpath, &rel))
                } else {
                    (dst_path, dst_rel)
                };
                let was = dst_md.as_ref().filter(|_| res != Resolution::KeepBoth).map(|m| (m.len() as i64, mtime_secs(m)));
                tasks.push(CopyTask {
                    name: w.rel.clone(),
                    sure: false,
                    tag: Planned { rel: w.rel.clone(), src_rel, dst_rel, size: w.size, mtime: w.mtime },
                    src: w.path.clone(),
                    check: Some(engine::as_decided(dst_file.clone(), was)),
                    dst: dst_file,
                    size: w.size,
                    mtime: w.mtime,
                    known_hash: None,
                    on_existing: OnExisting::Trash { root: dst_root.clone(), stamp: stamp.clone() },
                });
            }
            Resolution::Skip => {
                prog.skipped += 1;
                if existing == Existing::Same {
                    rows.push((src.id.clone(), src_rel, w.size, w.mtime, None));
                    rows.push((dst.id.clone(), dst_rel, w.size, w.mtime, None));
                    if rows.len() >= 1000 {
                        flush(&conn, &mut rows)?;
                    }
                }
                prog.files_done += 1;
                prog.bytes_done += w.size;
            }
            Resolution::Conflict => {
                prog.conflicts += 1;
                if errors.len() < 2000 {
                    errors.push(format!(
                        "{}: the copy on '{}' is newer than the source and was left untouched",
                        w.rel, dst.name
                    ));
                }
                prog.files_done += 1;
                prog.bytes_done += w.size;
            }
            Resolution::Ask => unreachable!("asked above"),
        }
        if last_emit.elapsed() > EMIT_EVERY {
            emit(app, prog);
            last_emit = Instant::now();
        }
    }
    flush(&conn, &mut rows)?;

    // Guard: the whole batch must fit before the first byte moves.
    if !cancel.load(Ordering::Relaxed) {
        let needed: u64 = tasks.iter().map(|t| t.size.max(0) as u64).sum();
        engine::check_free_space(&dst_root, needed)?;
    }

    let base_bytes = prog.bytes_done;
    let moved = crate::meter::Meter::default();
    let mut db_error: Option<anyhow::Error> = None;
    let mut denied: Vec<CopyItem> = Vec::new();
    let mut last_flush = Instant::now();
    let mut lost = false;
    engine::run_copies(tasks, &places, opts, cancel, pause, &moved, |event| {
        if let Some(o) = event {
            match o.result {
                Ok(c) => {
                    prog.copied += 1;
                    rows.push((src.id.clone(), o.tag.src_rel, o.tag.size, o.tag.mtime, c.hash.clone()));
                    rows.push((dst.id.clone(), o.tag.dst_rel, o.tag.size, o.tag.mtime, c.hash));
                    if rows.len() >= 400 || last_flush.elapsed() > Duration::from_secs(5) {
                        if let Err(e) = flush(&conn, &mut rows) {
                            db_error.get_or_insert(e);
                        }
                        last_flush = Instant::now();
                    }
                }
                Err(e) if e.is::<Cancelled>() => {}
                Err(e) => {
                    prog.failed += 1;
                    lost |= e.is::<engine::DriveGone>();
                    if crate::worker::is_access_denied(&e) {
                        denied.push(crate::worker::again(&o.src, &o.dst, o.size, o.mtime, &places));
                    }
                    if errors.len() < 2000 {
                        errors.push(format!("{}: {e}", o.tag.rel));
                    }
                }
            }
            prog.files_done += 1;
        }
        if last_emit.elapsed() > EMIT_EVERY {
            moved.fill(prog, base_bytes, pause.load(Ordering::Relaxed));
            emit(app, prog);
            last_emit = Instant::now();
        }
    });
    flush(&conn, &mut rows)?;
    if !denied.is_empty() {
        app.denied(&DeniedFiles { op_id: format!("job:{}", job.id), items: denied, is_move: false, verify: opts.verify, trash_root: dst_root.display().to_string() });
    }
    if let Some(e) = db_error {
        return Err(e);
    }
    moved.fill(prog, base_bytes, true);
    prog.current.clear();

    // Phase 3: mirror mode moves files that no longer exist at the source
    // into a dated trash folder on the destination.
    if job.mode == "mirror" && src_skipped > 0 && !cancel.load(Ordering::Relaxed) {
        // An incomplete view of the source must never decide what the
        // destination loses.
        errors.push("mirroring skipped: part of the source could not be read, so nothing was moved to the trash".to_string());
        prog.failed += 1;
    } else if job.mode == "mirror" && (lost || places.gone([&src_root, &dst_root]).is_some()) && !cancel.load(Ordering::Relaxed) {
        errors.push("mirroring skipped: a drive went away, so nothing was moved to the trash".to_string());
        prog.failed += 1;
    } else if job.mode == "mirror" && !cancel.load(Ordering::Relaxed) {
        prog.phase = "mirroring".to_string();
        emit(app, prog);
        let mut extras: Vec<Walked> = Vec::new();
        let dst_skipped = walk_files(&dst_root, &ex, cancel, |w| {
            if !src_set.contains(&w.rel.to_lowercase()) {
                extras.push(w);
            }
            Ok(true)
        })?;
        if dst_skipped > 0 && errors.len() < 2000 {
            errors.push(format!("{dst_skipped} item(s) under the destination could not be read"));
        }
        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
        conn.execute_batch("BEGIN IMMEDIATE")?;
        for w in extras {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            // Not on a drive that took the letter during the walk.
            if let Some(gone) = places.gone([&src_root, &dst_root]) {
                prog.failed += 1;
                errors.push(format!("mirroring stopped: the drive at {} went away", gone.display()));
                break;
            }
            prog.current = w.rel.clone();
            if let Some(why) = twins.refuse(dst, &join_rel(&job.dest_subpath, &w.rel)) {
                prog.failed += 1;
                if errors.len() < 2000 {
                    errors.push(why);
                }
                continue;
            }
            match move_to_trash(&dst_root, &w.rel, &stamp) {
                Ok(()) => {
                    prog.deleted += 1;
                    db::delete_file(&conn, &dst.id, &join_rel(&job.dest_subpath, &w.rel))?;
                }
                Err(e) => {
                    prog.failed += 1;
                    if errors.len() < 2000 {
                        errors.push(format!("{}: could not move to trash: {e}", w.rel));
                    }
                }
            }
            if last_emit.elapsed() > EMIT_EVERY {
                emit(app, prog);
                last_emit = Instant::now();
            }
        }
        conn.execute_batch("COMMIT")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_rel_and_join_sub_normalise() {
        assert_eq!(join_rel("", "a/b.txt"), "a/b.txt");
        assert_eq!(join_rel("\\Photos\\", "a/b.txt"), "Photos/a/b.txt");
        assert_eq!(join_rel("Phone/Photos", "x.jpg"), "Phone/Photos/x.jpg");
        assert_eq!(join_sub("E:\\", ""), PathBuf::from("E:\\"));
        assert_eq!(join_sub("E:\\", "/Backups/"), Path::new("E:\\").join("Backups"));
    }
}

#[cfg(test)]
mod end_to_end {
    use super::*;
    use crate::locations::TRASH_DIR;
    use crate::scan::NoSink;
    use std::fs::File;
    use std::time::{Duration, UNIX_EPOCH};

    fn write(path: &Path, content: &[u8], mtime: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(mtime))
            .unwrap();
    }

    fn location(id: &str, kind: &str, root: &Path) -> Location {
        Location {
            id: id.into(),
            name: id.into(),
            kind: kind.into(),
            root_path: root.to_string_lossy().into(),
            created_at: db::now(),
            online: true,
            ..Default::default()
        }
    }

    #[test]
    fn mirror_run_copies_trashes_and_flags_conflicts() {
        let dir = std::env::temp_dir().join(format!("vault-backup-e2e-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let conn = db.conn().unwrap();
        let s = dir.join("phone");
        let d = dir.join("vault");
        let t = 1_700_000_000u64;
        write(&s.join("a.txt"), b"alpha", t);
        write(&s.join("DCIM/b.jpg"), b"bravo-bytes", t);
        write(&s.join("junk.tmp"), b"tmp", t);
        write(&s.join("edited.txt"), b"source version", t);
        write(&d.join("edited.txt"), b"edited later on the vault", t + 500);
        write(&d.join("stale.txt"), b"gone from source", t);

        let src = location("phone", "source", &s);
        let dst = location("vault", "vault", &d);
        db::insert_location(&conn, &src).unwrap();
        db::insert_location(&conn, &dst).unwrap();
        let job = db::save_job(
            &conn,
            &JobInput {
                id: None,
                name: "phone to vault".into(),
                source_location_id: "phone".into(),
                source_subpath: String::new(),
                dest_location_id: "vault".into(),
                dest_subpath: "Phone".into(),
                mode: "mirror".into(),
                verify: true,
                excludes: vec![],
                on_conflict: "newer_wins".into(),
            },
        )
        .unwrap();

        // First run: everything new is copied, the vault-edited file is a
        // conflict, nothing is trashed because the destination sub folder is new.
        let run_id = db::insert_run(&conn, &job.id, &db::now()).unwrap();
        run_job(&db, &NoSink, &job, &src, &dst, run_id, Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), &EngineOptions::default());
        let run = db::last_run(&conn, &job.id).unwrap().unwrap();
        assert_eq!(run.status, "done", "{:?}", run.errors);
        assert_eq!((run.copied, run.skipped, run.conflicts, run.deleted, run.failed), (3, 0, 0, 0, 0));
        assert_eq!(fs::read(d.join("Phone/a.txt")).unwrap(), b"alpha");
        assert_eq!(fs::read(d.join("Phone/DCIM/b.jpg")).unwrap(), b"bravo-bytes");
        assert!(!d.join("Phone/junk.tmp").exists(), "excluded files are not copied");
        assert_eq!(mtime_secs(&fs::metadata(d.join("Phone/a.txt")).unwrap()), t as i64);

        // Both sides are now in the catalog with checksums.
        let hits = db::search_files(&conn, "b.jpg", None, 50).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|h| h.hash.is_some()));
        assert!(hits.iter().any(|h| h.location_id == "vault" && h.rel_path == "Phone/DCIM/b.jpg"));

        // Simulate a vault-side edit and a stale file inside the job folder,
        // then run again.
        write(&d.join("Phone/edited.txt"), b"edited later on the vault", t + 500);
        write(&d.join("Phone/stale.txt"), b"gone from source", t);
        let run_id = db::insert_run(&conn, &job.id, &db::now()).unwrap();
        run_job(&db, &NoSink, &job, &src, &dst, run_id, Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), &EngineOptions::default());
        let run = db::last_run(&conn, &job.id).unwrap().unwrap();
        assert_eq!(run.status, "done", "{:?}", run.errors);
        assert_eq!((run.copied, run.skipped, run.conflicts, run.deleted, run.failed), (0, 2, 1, 1, 0));
        assert_eq!(fs::read(d.join("Phone/edited.txt")).unwrap(), b"edited later on the vault", "conflict left untouched");
        assert!(!d.join("Phone/stale.txt").exists());
        let trash = d.join("Phone").join(TRASH_DIR);
        let trashed: Vec<_> = walkdir::WalkDir::new(&trash)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_file())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(trashed, vec!["stale.txt".to_string()]);
        assert!(run.errors[0].contains("newer than the source"));
        assert!(db::search_files(&conn, "stale", Some("vault"), 10).unwrap().is_empty(), "trashed file leaves the catalog");

        // Cancelled before it starts: nothing copied, status recorded.
        let run_id = db::insert_run(&conn, &job.id, &db::now()).unwrap();
        run_job(&db, &NoSink, &job, &src, &dst, run_id, Arc::new(AtomicBool::new(true)), Arc::new(AtomicBool::new(false)), &EngineOptions::default());
        assert_eq!(db::last_run(&conn, &job.id).unwrap().unwrap().status, "cancelled");

        // A scan of the vault catalogs the files and prunes nothing it saw.
        crate::scan::scan_location(&db, &NoSink, "scan:vault", &dst, true, Arc::new(AtomicBool::new(false)));
        let (count, _bytes, last) = db::location_stats(&conn, "vault").unwrap();
        assert_eq!(count, 5, "root edited.txt + stale.txt, Phone/a.txt, Phone/DCIM/b.jpg, Phone/edited.txt; trash is excluded");
        assert!(last.is_some());
        drop(conn);
        drop(db);
        fs::remove_dir_all(&dir).unwrap();
    }
}
