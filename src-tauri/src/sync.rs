//! Running a backup job: enumerate the source, copy what is new or changed
//! to the destination (verifying checksums when asked), and in mirror mode
//! move files that vanished from the source into a dated trash folder on
//! the destination instead of deleting them outright.

use crate::db::{self, Db};
use crate::locations::TRASH_DIR;
use crate::models::*;
use crate::scan::{hash_file, mtime_secs, walk_files, Cancelled, Excluder, Sink, Walked};
use anyhow::{bail, Result};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const EMIT_EVERY: Duration = Duration::from_millis(300);
/// FAT and exFAT store timestamps with 2 second granularity.
const MTIME_TOLERANCE: i64 = 2;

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

enum Decision {
    Copy,
    Skip,
    /// The destination copy is newer than the source: never overwrite it
    /// silently, report it instead.
    Conflict,
}

fn decide(src: &Walked, dst_path: &Path) -> Decision {
    match fs::metadata(dst_path) {
        Err(_) => Decision::Copy,
        Ok(md) => {
            let dst_mtime = mtime_secs(&md);
            let dst_size = md.len() as i64;
            if dst_mtime > src.mtime + MTIME_TOLERANCE {
                Decision::Conflict
            } else if dst_size != src.size || src.mtime > dst_mtime + MTIME_TOLERANCE {
                Decision::Copy
            } else {
                Decision::Skip
            }
        }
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
) {
    let mut prog = JobProgress {
        run_id,
        job_id: job.id.clone(),
        phase: "scanning".to_string(),
        status: "running".to_string(),
        ..Default::default()
    };
    let mut errors: Vec<String> = Vec::new();
    let result = execute(db, app, job, src, dst, &cancel, &mut prog, &mut errors);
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
    fs::create_dir_all(&dst_root)?;
    let ex = Excluder::new(&job.excludes)?;
    let conn = db.conn()?;
    let seen = db::now();

    // Phase 1: enumerate the source.
    let mut list: Vec<Walked> = Vec::new();
    let mut last_emit = Instant::now();
    walk_files(&src_root, &ex, cancel, |w| {
        prog.files_total += 1;
        prog.bytes_total += w.size;
        list.push(w);
        if last_emit.elapsed() > EMIT_EVERY {
            emit(app, prog);
            last_emit = Instant::now();
        }
        Ok(true)
    })?;
    emit(app, prog);

    // Phase 2: copy new and changed files.
    prog.phase = "copying".to_string();
    let mut src_set: HashSet<String> = HashSet::with_capacity(list.len());
    let mut in_batch = 0usize;
    conn.execute_batch("BEGIN")?;
    for w in &list {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        src_set.insert(w.rel.clone());
        let dst_path = dst_root.join(&w.rel);
        prog.current = w.rel.clone();
        let bytes_before = prog.bytes_done;
        let src_rel = join_rel(&job.source_subpath, &w.rel);
        let dst_rel = join_rel(&job.dest_subpath, &w.rel);
        match decide(w, &dst_path) {
            Decision::Copy => {
                let copied = copy_file(&w.path, &dst_path, w.mtime, job.verify, cancel, |n| {
                    prog.bytes_done += n;
                    if last_emit.elapsed() > EMIT_EVERY {
                        emit(app, prog);
                        last_emit = Instant::now();
                    }
                });
                match copied {
                    Ok(hash) => {
                        prog.copied += 1;
                        db::upsert_file(&conn, &src.id, &src_rel, w.size, w.mtime, hash.as_deref(), &seen)?;
                        db::upsert_file(&conn, &dst.id, &dst_rel, w.size, w.mtime, hash.as_deref(), &seen)?;
                    }
                    Err(e) if e.is::<Cancelled>() => break,
                    Err(e) => {
                        prog.failed += 1;
                        if errors.len() < 2000 {
                            errors.push(format!("{}: {e}", w.rel));
                        }
                    }
                }
            }
            Decision::Skip => {
                prog.skipped += 1;
                db::upsert_file(&conn, &src.id, &src_rel, w.size, w.mtime, None, &seen)?;
                db::upsert_file(&conn, &dst.id, &dst_rel, w.size, w.mtime, None, &seen)?;
            }
            Decision::Conflict => {
                prog.conflicts += 1;
                if errors.len() < 2000 {
                    errors.push(format!(
                        "{}: the copy on '{}' is newer than the source and was left untouched",
                        w.rel, dst.name
                    ));
                }
            }
        }
        prog.bytes_done = bytes_before + w.size;
        prog.files_done += 1;
        in_batch += 1;
        if in_batch >= 200 {
            conn.execute_batch("COMMIT; BEGIN")?;
            in_batch = 0;
        }
        if last_emit.elapsed() > EMIT_EVERY {
            emit(app, prog);
            last_emit = Instant::now();
        }
    }
    conn.execute_batch("COMMIT")?;

    // Phase 3: mirror mode moves files that no longer exist at the source
    // into a dated trash folder on the destination.
    if job.mode == "mirror" && !cancel.load(Ordering::Relaxed) {
        prog.phase = "mirroring".to_string();
        emit(app, prog);
        let mut extras: Vec<Walked> = Vec::new();
        walk_files(&dst_root, &ex, cancel, |w| {
            if !src_set.contains(&w.rel) {
                extras.push(w);
            }
            Ok(true)
        })?;
        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
        conn.execute_batch("BEGIN")?;
        for w in extras {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            prog.current = w.rel.clone();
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

/// Move a file under `root` into the dated trash folder on the same drive,
/// keeping its relative path so it can be found again.
pub(crate) fn move_to_trash(root: &Path, rel: &str, stamp: &str) -> std::io::Result<()> {
    let target = root.join(TRASH_DIR).join(stamp).join(rel);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::rename(root.join(rel), &target)
}

/// Copy `src` to `dst` through a temporary file, preserving the modified
/// time. With `verify` the source is hashed while it streams and the written
/// copy is hashed afterwards; a mismatch removes the copy and fails.
pub(crate) fn copy_file(
    src: &Path,
    dst: &Path,
    mtime: i64,
    verify: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(i64),
) -> Result<Option<String>> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = dst
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let tmp = dst.with_file_name(format!("{file_name}.vbtmp"));
    let src_hash = match copy_inner(src, &tmp, mtime, verify, cancel, &mut on_progress) {
        Ok(h) => h,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    if dst.exists() {
        if let Err(e) = fs::remove_file(dst) {
            let _ = fs::remove_file(&tmp);
            return Err(e.into());
        }
    }
    if let Err(e) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Some(h) = src_hash {
        let dst_hash = hash_file(dst)?;
        if h != dst_hash {
            let _ = fs::remove_file(dst);
            bail!("checksum mismatch after copy (the bad copy was removed)");
        }
        return Ok(Some(h));
    }
    Ok(None)
}

fn copy_inner(
    src: &Path,
    tmp: &Path,
    mtime: i64,
    verify: bool,
    cancel: &AtomicBool,
    on_progress: &mut impl FnMut(i64),
) -> Result<Option<String>> {
    let mut input = File::open(src)?;
    let mut out = File::create(tmp)?;
    let mut hasher = if verify { Some(blake3::Hasher::new()) } else { None };
    let mut buf = vec![0u8; 4 << 20];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        if let Some(h) = hasher.as_mut() {
            h.update(&buf[..n]);
        }
        on_progress(n as i64);
    }
    out.flush()?;
    let modified = std::time::UNIX_EPOCH + Duration::from_secs(mtime.max(0) as u64);
    out.set_modified(modified)?;
    drop(out);
    Ok(hasher.map(|h| h.finalize().to_hex().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vault-backup-test-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copy_preserves_mtime_and_verifies() {
        let dir = tmp_dir("copy");
        let src = dir.join("a.txt");
        fs::write(&src, b"hello vault").unwrap();
        let dst = dir.join("out").join("a.txt");
        let mut streamed = 0i64;
        let hash = copy_file(&src, &dst, 1_600_000_000, true, &AtomicBool::new(false), |n| streamed += n).unwrap();
        assert!(hash.is_some(), "verify mode returns the checksum");
        assert_eq!(streamed, 11);
        assert_eq!(fs::read(&dst).unwrap(), b"hello vault");
        assert_eq!(mtime_secs(&fs::metadata(&dst).unwrap()), 1_600_000_000);
        assert!(!dir.join("out").join("a.txt.vbtmp").exists(), "temp file is renamed away");
        assert_eq!(hash.unwrap(), hash_file(&dst).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn copy_overwrites_existing_destination() {
        let dir = tmp_dir("overwrite");
        let src = dir.join("a.txt");
        let dst = dir.join("b.txt");
        fs::write(&src, b"new content").unwrap();
        fs::write(&dst, b"old").unwrap();
        copy_file(&src, &dst, 1_700_000_000, false, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"new content");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cancelled_copy_leaves_no_temp_file() {
        let dir = tmp_dir("cancel");
        let src = dir.join("a.bin");
        fs::write(&src, vec![7u8; 1024]).unwrap();
        let dst = dir.join("out").join("a.bin");
        let cancel = AtomicBool::new(true);
        let err = copy_file(&src, &dst, 0, false, &cancel, |_| {}).unwrap_err();
        assert!(err.is::<Cancelled>());
        assert!(!dst.exists());
        assert!(!dir.join("out").join("a.bin.vbtmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn decide_detects_copies_skips_and_conflicts() {
        let dir = tmp_dir("decide");
        let src = dir.join("s.bin");
        fs::write(&src, b"1234").unwrap();
        let dst = dir.join("d.bin");
        fs::write(&dst, b"1234").unwrap();
        let dst_mtime = mtime_secs(&fs::metadata(&dst).unwrap());
        let walked = |mtime: i64, size: i64| Walked { rel: "s.bin".into(), size, mtime, path: src.clone() };
        assert!(matches!(decide(&walked(dst_mtime, 4), &dst), Decision::Skip));
        assert!(matches!(decide(&walked(dst_mtime + 1, 4), &dst), Decision::Skip), "within FAT tolerance");
        assert!(matches!(decide(&walked(dst_mtime + 60, 4), &dst), Decision::Copy), "source newer");
        assert!(matches!(decide(&walked(dst_mtime, 9), &dst), Decision::Copy), "size differs");
        assert!(matches!(decide(&walked(dst_mtime - 60, 4), &dst), Decision::Conflict), "vault copy newer");
        assert!(matches!(decide(&walked(dst_mtime, 4), &dir.join("missing.bin")), Decision::Copy));
        fs::remove_dir_all(&dir).unwrap();
    }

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
    use crate::scan::NoSink;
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
            },
        )
        .unwrap();

        // First run: everything new is copied, the vault-edited file is a
        // conflict, nothing is trashed because the destination sub folder is new.
        let run_id = db::insert_run(&conn, &job.id, &db::now()).unwrap();
        run_job(&db, &NoSink, &job, &src, &dst, run_id, Arc::new(AtomicBool::new(false)));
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
        run_job(&db, &NoSink, &job, &src, &dst, run_id, Arc::new(AtomicBool::new(false)));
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
        run_job(&db, &NoSink, &job, &src, &dst, run_id, Arc::new(AtomicBool::new(true)));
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
