//! Walking a location, hashing files and keeping the catalog current.

use crate::db::{self, Db};
use crate::locations::{MARKER, TRASH_DIR};
use crate::models::*;
use anyhow::Result;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::HashSet;
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use walkdir::WalkDir;

/// Where progress reports go. The app sends them to the window as events;
/// tests can use `NoSink`.
pub trait Sink: Sync {
    fn scan(&self, p: &ScanProgress);
    fn job(&self, p: &JobProgress);
    fn apply(&self, p: &JobProgress);
    /// Put a conflict to the user and wait for the answer. Headless sinks
    /// skip the file.
    fn ask_conflict(&self, _q: &ConflictQuestion, _cancel: &AtomicBool) -> ConflictAnswer {
        ConflictAnswer { choice: "skip".into(), apply_to_all: true }
    }
    /// Files Windows refused to write; the app offers a retry as administrator.
    fn denied(&self, _d: &DeniedFiles) {}
    /// A scan has written what it found (checksums may still follow): the
    /// plan can be rebuilt from the record as it stands.
    fn catalog_changed(&self, _loc: &Location) {}
}

impl Sink for AppHandle {
    fn scan(&self, p: &ScanProgress) {
        let _ = self.emit("scan-progress", p);
    }
    fn job(&self, p: &JobProgress) {
        let _ = self.emit("job-progress", p);
    }
    fn apply(&self, p: &JobProgress) {
        let _ = self.emit("apply-progress", p);
    }
    fn denied(&self, d: &DeniedFiles) {
        let _ = self.emit("denied-files", d);
    }
    fn catalog_changed(&self, loc: &Location) {
        crate::ops::rebuild_plan(self);
        // A device's report and the routines that act by themselves follow
        // the walk, not the checksums; not while the drive is being
        // disconnected.
        if crate::ops::is_running(self, &format!("disconnect:{}", loc.id)) {
            return;
        }
        if let Err(e) = crate::triggers::after_scan(self, loc) {
            eprintln!("routines after the scan of {}: {e}", loc.name);
        }
        if loc.kind == crate::roles::DEVICE {
            crate::rules::after_device_scan(self, loc);
        }
    }
    fn ask_conflict(&self, q: &ConflictQuestion, cancel: &AtomicBool) -> ConflictAnswer {
        use tauri::Manager;
        let (tx, rx) = std::sync::mpsc::channel::<ConflictAnswer>();
        let state = self.state::<crate::AppState>();
        if let Ok(mut qs) = state.questions.lock() {
            qs.insert(q.id.clone(), (tx, q.clone()));
        }
        let _ = self.emit("conflict-question", q);
        let answer = loop {
            match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(a) => break a,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if cancel.load(Ordering::Relaxed) {
                        break ConflictAnswer { choice: "cancel".into(), apply_to_all: true };
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break ConflictAnswer { choice: "skip".into(), apply_to_all: false },
            }
        };
        if let Ok(mut qs) = state.questions.lock() {
            qs.remove(&q.id);
        }
        let _ = self.emit("conflict-closed", &q.id);
        answer
    }
}

/// Progress sink that discards everything (tests, headless runs).
#[allow(dead_code)]
pub struct NoSink;

impl Sink for NoSink {
    fn scan(&self, _p: &ScanProgress) {}
    fn job(&self, _p: &JobProgress) {}
    fn apply(&self, _p: &JobProgress) {}
}

/// Raised when the user cancels a long operation.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cancelled")
    }
}
impl std::error::Error for Cancelled {}

pub const DEFAULT_EXCLUDES: &[&str] = &[
    "$RECYCLE.BIN",
    "System Volume Information",
    TRASH_DIR,
    MARKER,
    "Thumbs.db",
    "desktop.ini",
    ".DS_Store",
    "*.tmp",
    "*.vbtmp",
    "~$*",
];

const EMIT_EVERY: Duration = Duration::from_millis(400);
/// Files hashed side by side during a deep scan when the drive's kind is unknown.
const HASH_THREADS: usize = 4;

/// Walks run side by side (they read little), checksums one drive at a
/// time: reading several USB drives flat out in parallel is no faster and
/// has been seen to reset the whole bus.
static HASH_SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn wait_for_slot(app: &impl Sink, prog: &mut ScanProgress, cancel: &AtomicBool) -> Result<std::sync::MutexGuard<'static, ()>> {
    let mut announced = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        match HASH_SLOT.try_lock() {
            Ok(guard) => {
                prog.current.clear();
                return Ok(guard);
            }
            Err(std::sync::TryLockError::Poisoned(p)) => {
                prog.current.clear();
                return Ok(p.into_inner());
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                if !announced {
                    prog.phase = "waiting".to_string();
                    prog.current = "Waiting for another drive's checksums to finish…".to_string();
                    app.scan(prog);
                    announced = true;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
}

/// Exclusion rules: plain names match any file or folder with that name,
/// anything with glob characters or a slash is matched as a glob against the
/// path relative to the location root (and against the file name).
pub struct Excluder {
    globs: GlobSet,
    names: HashSet<String>,
}

impl Excluder {
    pub fn new(extra: &[String]) -> Result<Self> {
        let mut builder = GlobSetBuilder::new();
        let mut names = HashSet::new();
        let all = DEFAULT_EXCLUDES
            .iter()
            .map(|s| s.to_string())
            .chain(extra.iter().cloned());
        for pat in all {
            let pat = pat.trim().trim_end_matches(['/', '\\']).to_string();
            if pat.is_empty() {
                continue;
            }
            if pat.contains(['*', '?', '[', '/', '\\']) {
                let g = pat.replace('\\', "/");
                let g = g.trim_start_matches("./").to_string();
                builder.add(Glob::new(&g)?);
                if !g.starts_with("**/") {
                    builder.add(Glob::new(&format!("**/{g}"))?);
                }
            } else {
                names.insert(pat.to_lowercase());
            }
        }
        Ok(Self {
            globs: builder.build()?,
            names,
        })
    }

    pub fn is_excluded(&self, rel: &str, file_name: &str) -> bool {
        if self.names.contains(&file_name.to_lowercase()) {
            return true;
        }
        self.globs.is_match(rel) || self.globs.is_match(file_name)
    }
}

#[derive(Debug, Clone)]
pub struct Walked {
    pub rel: String,
    pub size: i64,
    pub mtime: i64,
    pub path: PathBuf,
}

pub fn rel_of(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn mtime_secs(md: &Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Visit every regular file under `root` that is not excluded. The callback
/// returns `Ok(false)` to stop early. Unreadable entries are skipped and
/// counted: the count comes back so callers know the walk was not complete
/// and never treat the missing files as deleted.
pub fn walk_files<F>(root: &Path, ex: &Excluder, cancel: &AtomicBool, mut f: F) -> Result<usize>
where
    F: FnMut(Walked) -> Result<bool>,
{
    let mut skipped = 0usize;
    let iter = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let rel = rel_of(root, e.path());
            !ex.is_excluded(&rel, &e.file_name().to_string_lossy())
        });
    for entry in iter {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let entry = match entry {
            Ok(e) => e,
            // The root itself could not be read: the drive is not answering.
            Err(e) if e.depth() == 0 => {
                anyhow::bail!("cannot read {}: {}", root.display(), e.io_error().map(|io| io.to_string()).unwrap_or_else(|| e.to_string()))
            }
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(md) = entry.metadata() else {
            skipped += 1;
            continue;
        };
        let walked = Walked {
            rel: rel_of(root, entry.path()),
            size: md.len() as i64,
            mtime: mtime_secs(&md),
            path: entry.into_path(),
        };
        if !f(walked)? {
            break;
        }
    }
    Ok(skipped)
}

#[cfg(test)]
pub fn hash_file(path: &Path) -> Result<String> {
    hash_file_cancellable(path, &AtomicBool::new(false))
}

/// `hash_file` that gives up between chunks of a large file when `cancel`
/// is raised, so a stopped scan lets go of the drive within a second
/// instead of after the whole film.
pub fn hash_file_cancellable(path: &Path, cancel: &AtomicBool) -> Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    // Big files: 8 MB chunks hashed on every core, a cancel check between them.
    if len >= 8 << 20 {
        return crate::engine::hash_path_cancellable(path, cancel, &AtomicBool::new(false));
    }
    let mut hasher = blake3::Hasher::new();
    // A buffer the size of the file (at most 1 MB): a fresh megabyte per
    // small file was most of the cost of hashing many of them.
    let mut buf = vec![0u8; (len as usize).clamp(4096, 1 << 20)];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// `hash_file_cancellable` that adds every chunk read to `counter`, so a
/// progress report can move inside a large file.
fn hash_file_counting(path: &Path, cancel: &AtomicBool, counter: &AtomicI64) -> Result<String> {
    let mut file = File::open(path)?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let big = len >= 8 << 20;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; if big { 8 << 20 } else { (len as usize).clamp(4096, 1 << 20) }];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if big {
            hasher.update_rayon(&buf[..n]);
        } else {
            hasher.update(&buf[..n]);
        }
        counter.fetch_add(n as i64, Ordering::Relaxed);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Hashes `files` on the pool, a few at a time, calling `tick` every
/// `EMIT_EVERY` with the files finished, the bytes read so far (on the
/// shared counter) and the file last started. Stops handing out files
/// once `cancel` is raised; the result then holds what was done.
fn hash_many(pool: &rayon::ThreadPool, files: Arc<[Walked]>, cancel: &Arc<AtomicBool>, bytes: &Arc<AtomicI64>, tick: &mut dyn FnMut(usize, &str)) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = vec![None; files.len()];
    if files.is_empty() {
        return out;
    }
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Option<String>)>();
    let current = Arc::new(std::sync::Mutex::new(String::new()));
    let in_flight_max = pool.current_num_threads() * 2;
    let mut next = 0usize;
    let mut in_flight = 0usize;
    let mut done = 0usize;
    let mut last_emit = Instant::now();
    let submit = |i: usize, in_flight: &mut usize| {
        let files = files.clone();
        let tx = tx.clone();
        let cancel = cancel.clone();
        let bytes = bytes.clone();
        let current = current.clone();
        *in_flight += 1;
        pool.spawn(move || {
            let w = &files[i];
            if let Ok(mut c) = current.lock() {
                *c = w.rel.clone();
            }
            let h = if cancel.load(Ordering::Relaxed) { None } else { hash_file_counting(&w.path, &cancel, &bytes).ok() };
            let _ = tx.send((i, h));
        });
    };
    while next < files.len() && in_flight < in_flight_max {
        submit(next, &mut in_flight);
        next += 1;
    }
    while done < files.len() {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok((i, h)) => {
                out[i] = h;
                done += 1;
                in_flight -= 1;
                if next < files.len() && !cancel.load(Ordering::Relaxed) {
                    submit(next, &mut in_flight);
                    next += 1;
                } else if in_flight == 0 {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if last_emit.elapsed() > EMIT_EVERY {
            let cur = current.lock().map(|c| c.clone()).unwrap_or_default();
            tick(done, &cur);
            last_emit = Instant::now();
        }
    }
    out
}

/// How much of a drive a scan reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanMode {
    /// Names, sizes and dates; only what changed since the last scan.
    Quick,
    /// Quick, plus a checksum for every file that has none or changed.
    Deep,
    /// Deep, plus every unchanged file read back and compared with its
    /// stored checksum: the surface test that finds silent corruption.
    Verify,
}

impl ScanMode {
    pub fn from_flags(deep: bool, verify: bool) -> Self {
        if verify { ScanMode::Verify } else if deep { ScanMode::Deep } else { ScanMode::Quick }
    }
    fn deep(self) -> bool {
        self != ScanMode::Quick
    }
}

/// Threads that hash at once, by what the drive is: a spinning disk is
/// slowed by seeks between parallel reads, flash answers many at once.
fn hash_threads_for(loc: &Location) -> usize {
    let media = loc.disk_media.as_deref().unwrap_or("").to_ascii_uppercase();
    if media.contains("HDD") {
        2
    } else if media.contains("SSD") || media.contains("NVME") {
        6
    } else {
        HASH_THREADS
    }
}

/// Catalog everything under a location. A deep scan also hashes each file
/// (reusing a stored hash when size and mtime are unchanged).
pub fn scan_location(db: &Db, app: &impl Sink, op_id: &str, loc: &Location, deep: bool, cancel: Arc<AtomicBool>) {
    scan_location_mode(db, app, op_id, loc, ScanMode::from_flags(deep, false), cancel)
}

pub fn scan_location_mode(
    db: &Db,
    app: &impl Sink,
    op_id: &str,
    loc: &Location,
    mode: ScanMode,
    cancel: Arc<AtomicBool>,
) {
    let mut prog = ScanProgress {
        op_id: op_id.to_string(),
        location_id: loc.id.clone(),
        ..Default::default()
    };
    let result = scan_inner(db, app, loc, mode, &cancel, &mut prog);
    prog.done = true;
    prog.current.clear();
    if let Err(e) = result {
        prog.error = Some(if e.is::<Cancelled>() {
            "Scan cancelled".to_string()
        } else {
            e.to_string()
        });
    }
    app.scan(&prog);
}

fn scan_inner(
    db: &Db,
    app: &impl Sink,
    loc: &Location,
    mode: ScanMode,
    cancel: &Arc<AtomicBool>,
    prog: &mut ScanProgress,
) -> Result<()> {
    let deep = mode.deep();
    let verify = mode == ScanMode::Verify;
    let conn = db.conn()?;
    let root = Path::new(&loc.root_path);
    let started = db::now();
    let (previous_count, _, _) = db::location_stats(&conn, &loc.id)?;
    prog.expected_files = previous_count;
    // The walk is one scan row, closed as soon as the record is written; a
    // deep scan's checksums are a second row, so the drive counts as scanned
    // while they run (hours, on a first scan).
    let scan_id = db::insert_scan(&conn, &loc.id, &started, false)?;
    // Unique per scan, so two scans in the same second cannot be confused.
    let seen_stamp = format!("{started}#{scan_id}");
    if !root.is_dir() {
        let msg = format!("Folder not reachable: {}", root.display());
        let _ = db::finish_scan(&conn, scan_id, "failed", 0, 0, Some(&msg));
        anyhow::bail!(msg);
    }
    let ex = Excluder::new(&[])?;

    // 1. The record as it stands, in memory: a rescan then costs one walk
    //    and only the rows that changed, instead of a query and a write per
    //    file (and, for deep scans, a disk flush per hashed file).
    let index = db::files_index(&conn, &loc.id)?;
    let mut seen: HashSet<String> = HashSet::with_capacity(index.len());
    let mut changed: Vec<Walked> = Vec::new(); // new, or a different size/date
    let mut unhashed: Vec<Walked> = Vec::new(); // unchanged, deep scan, no checksum yet
    let mut to_verify: Vec<(Walked, String)> = Vec::new(); // unchanged and hashed: read back on a verify
    let mut last_emit = Instant::now();
    let walk = walk_files(root, &ex, cancel, |w| {
        prog.files += 1;
        prog.bytes += w.size;
        let key = w.rel.to_lowercase();
        match index.get(&key) {
            Some(f) if f.size == w.size && f.mtime == w.mtime => {
                if deep && !f.hashed {
                    unhashed.push(w);
                } else if verify {
                    if let Some(h) = &f.hash {
                        to_verify.push((w, h.clone()));
                    }
                }
            }
            _ => changed.push(w),
        }
        seen.insert(key);
        if last_emit.elapsed() > EMIT_EVERY {
            prog.phase = "looking".to_string();
            prog.current = format!("Looking: {} files", prog.files);
            app.scan(prog);
            last_emit = Instant::now();
        }
        Ok(true)
    });

    // Writes everything learned so far in one short transaction. `hashes`
    // holds the checksums computed for `changed` / `unhashed` by position.
    let write = |changed: &[Walked], changed_hashes: &[Option<String>], unhashed: &[Walked], unhashed_hashes: &[Option<String>]| -> Result<()> {
        conn.execute_batch("BEGIN")?;
        let mut n = 0usize;
        for (i, w) in changed.iter().enumerate() {
            let h = changed_hashes.get(i).and_then(|h| h.as_deref());
            db::upsert_file(&conn, &loc.id, &w.rel, w.size, w.mtime, h, &seen_stamp)?;
            // A rewritten file is whatever it is now, no longer a mismatch.
            db::clear_mismatch(&conn, &loc.id, &w.rel)?;
            n += 1;
            if n % 5000 == 0 {
                conn.execute_batch("COMMIT; BEGIN")?;
            }
        }
        for (i, w) in unhashed.iter().enumerate() {
            if let Some(h) = unhashed_hashes.get(i).and_then(|h| h.as_deref()) {
                db::upsert_file(&conn, &loc.id, &w.rel, w.size, w.mtime, Some(h), &seen_stamp)?;
                n += 1;
                if n % 5000 == 0 {
                    conn.execute_batch("COMMIT; BEGIN")?;
                }
            }
        }
        conn.execute_batch("COMMIT")?;
        Ok(())
    };

    let skipped = match walk {
        Ok(skipped) => skipped,
        Err(e) => {
            // Keep what was learned so far, but do not prune.
            let _ = write(&changed, &[], &[], &[]);
            let status = if e.is::<Cancelled>() { "cancelled" } else { "failed" };
            let _ = db::finish_scan(&conn, scan_id, status, prog.files, prog.bytes, Some(&e.to_string()));
            return Err(e);
        }
    };

    // A drive that stops answering mid-scan looks like a drive that lost
    // its files. Never throw the old record away on that basis.
    let suspicious = (prog.files == 0 && previous_count > 0) || (previous_count >= 100 && prog.files < previous_count / 2);
    if suspicious {
        write(&changed, &[], &[], &[])?;
        let msg = format!("{}: found {} files but the record had {}. The old record was kept; check the drive and scan again.", loc.name, prog.files, previous_count);
        db::finish_scan(&conn, scan_id, "incomplete", prog.files, prog.bytes, Some(&msg))?;
        anyhow::bail!(msg);
    }

    // 2. The record first: new and changed files (without checksums yet),
    //    gone files forgotten (only after a complete walk), the rest
    //    stamped as seen. The plan is rebuilt from here; the checksums of a
    //    deep scan follow and are added as they come.
    prog.phase = "writing".to_string();
    prog.current = "Updating the record…".to_string();
    app.scan(prog);
    write(&changed, &[], &[], &[])?;
    if skipped == 0 {
        conn.execute_batch("BEGIN")?;
        let mut gone = 0usize;
        for (key, f) in &index {
            if !seen.contains(key) {
                db::delete_file(&conn, &loc.id, &f.rel)?;
                gone += 1;
                if gone % 5000 == 0 {
                    conn.execute_batch("COMMIT; BEGIN")?;
                }
            }
        }
        db::touch_files(&conn, &loc.id, &seen_stamp)?;
        // Forgotten files are no longer mismatches either.
        conn.execute("DELETE FROM mismatches WHERE location_id=?1 AND rel_path NOT IN (SELECT rel_path FROM files WHERE location_id=?1)", rusqlite::params![loc.id])?;
        conn.execute_batch("COMMIT")?;
    }
    app.catalog_changed(loc);
    if skipped > 0 {
        // Folders that could not be read: what was found is kept, but
        // nothing is forgotten on the strength of an incomplete walk, and
        // no checksums are read for it.
        let msg = format!(
            "{}: {} folder{} or file{} could not be read, so the scan is incomplete. New files were recorded; nothing was removed from the record.",
            loc.name,
            skipped,
            if skipped == 1 { "" } else { "s" },
            if skipped == 1 { "" } else { "s" }
        );
        db::finish_scan(&conn, scan_id, "incomplete", prog.files, prog.bytes, Some(&msg))?;
        anyhow::bail!(msg);
    }
    db::finish_scan(&conn, scan_id, "done", prog.files, prog.bytes, None)?;

    // 3. Checksums (deep scans): only files that are new, changed or never
    //    hashed, one drive at a time, read outside any catalog transaction.
    //    Progress moves per file and inside large files, with the rate and
    //    the time left.
    if deep {
        let verify_files: Arc<[Walked]> = to_verify.iter().map(|(w, _)| w.clone()).collect::<Vec<_>>().into();
        let changed_arc: Arc<[Walked]> = changed.clone().into();
        let unhashed_arc: Arc<[Walked]> = unhashed.clone().into();
        let total = changed.len() + unhashed.len() + verify_files.len();
        let total_bytes: i64 = changed.iter().chain(unhashed.iter()).chain(verify_files.iter()).map(|w| w.size).sum();
        let mut changed_hashes: Vec<Option<String>> = Vec::new();
        let mut unhashed_hashes: Vec<Option<String>> = Vec::new();
        let mut verify_hashes: Vec<Option<String>> = Vec::new();
        if total == 0 {
            return Ok(());
        }
        let hash_id = db::insert_scan(&conn, &loc.id, &db::now(), true)?;
        let hashed = (|| -> Result<()> {
            let _slot = wait_for_slot(app, prog, cancel)?;
            prog.phase = if verify { "verifying" } else { "checksumming" }.to_string();
            prog.hash_total = total as i64;
            prog.hash_bytes_total = total_bytes;
            app.scan(prog);
            // A few files at a time, sized to the drive: flash answers several
            // reads at once, a spinning disk seeks between them.
            let pool = rayon::ThreadPoolBuilder::new().num_threads(hash_threads_for(loc)).build()?;
            let bytes = Arc::new(AtomicI64::new(0));
            let started = Instant::now();
            let mut base = 0usize;
            let mut run = |files: Arc<[Walked]>, prog: &mut ScanProgress| -> Vec<Option<String>> {
                let n = files.len();
                let out = hash_many(&pool, files, cancel, &bytes, &mut |done, cur| {
                    prog.hash_done = (base + done) as i64;
                    prog.hash_bytes_done = bytes.load(Ordering::Relaxed).min(total_bytes);
                    let secs = started.elapsed().as_secs_f64();
                    if secs >= 5.0 && prog.hash_bytes_done > 0 {
                        prog.rate = (prog.hash_bytes_done as f64 / secs) as i64;
                        prog.eta_secs = Some(((total_bytes - prog.hash_bytes_done) as f64 / (prog.rate.max(1) as f64)) as i64);
                    }
                    prog.current = cur.to_string();
                    app.scan(prog);
                });
                base += n;
                out
            };
            changed_hashes = run(changed_arc, prog);
            if !cancel.load(Ordering::Relaxed) {
                unhashed_hashes = run(unhashed_arc, prog);
            }
            if !cancel.load(Ordering::Relaxed) {
                verify_hashes = run(verify_files, prog);
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled.into());
            }
            Ok(())
        })();
        prog.current.clear();
        prog.eta_secs = None;
        if let Err(e) = hashed {
            // Keep the checksums done so far; the next deep scan picks up the rest.
            let _ = write(&changed, &changed_hashes, &unhashed, &unhashed_hashes);
            let status = if e.is::<Cancelled>() { "cancelled" } else { "failed" };
            let _ = db::finish_scan(&conn, hash_id, status, prog.files, prog.bytes, Some(&e.to_string()));
            return Err(e);
        }
        // Compare what was read back with the record; a file that read fine
        // and matches clears any earlier mismatch, a differing one is noted
        // and its stored checksum kept (that is the content to restore to).
        if verify {
            conn.execute_batch("BEGIN")?;
            for (i, (w, expected)) in to_verify.iter().enumerate() {
                match verify_hashes.get(i).and_then(|h| h.as_deref()) {
                    Some(actual) if actual == expected => {
                        prog.verified += 1;
                        db::clear_mismatch(&conn, &loc.id, &w.rel)?;
                    }
                    Some(actual) => {
                        prog.verified += 1;
                        prog.mismatches += 1;
                        db::upsert_mismatch(&conn, &loc.id, &w.rel, expected, actual)?;
                    }
                    None => {} // unreadable or cancelled before its turn
                }
            }
            // Files hashed for the first time count as read back too.
            prog.verified += changed_hashes.iter().flatten().count() as i64 + unhashed_hashes.iter().flatten().count() as i64;
            conn.execute_batch("COMMIT")?;
        }
        prog.phase = "writing".to_string();
        app.scan(prog);
        write(&changed, &changed_hashes, &unhashed, &unhashed_hashes)?;
        db::finish_scan(&conn, hash_id, "done", prog.files, prog.bytes, None)?;
        if verify {
            db::set_scan_verified(&conn, hash_id, prog.verified, prog.mismatches)?;
        }
    }
    Ok(())
}

/// Hash only the files that could be duplicates (same size within a
/// location) and are on a drive that is plugged in right now.
pub fn hash_candidates(db: &Db, app: &impl Sink, op_id: &str, cancel: Arc<AtomicBool>) {
    let mut prog = ScanProgress {
        op_id: op_id.to_string(),
        location_id: "candidates".to_string(),
        ..Default::default()
    };
    let result = (|| -> Result<()> {
        let conn = db.conn()?;
        let disks = crate::locations::list_disks();
        let mut locs = db::list_locations(&conn)?;
        for l in locs.iter_mut() {
            crate::locations::resolve(l, &disks);
        }
        let candidates = db::unhashed_candidates(&conn)?;
        prog.expected_files = candidates.len() as i64;
        let mut last_emit = Instant::now();
        // Checksums are written in batches, not one commit per file.
        let mut in_batch = 0usize;
        conn.execute_batch("BEGIN")?;
        let run = (|| -> Result<()> {
            for (loc_id, rel, size) in candidates {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Cancelled.into());
                }
                let Some(loc) = locs.iter().find(|l| l.id == loc_id && l.online) else {
                    continue;
                };
                let path = Path::new(&loc.root_path).join(&rel);
                if let Ok(h) = hash_file_cancellable(&path, &cancel) {
                    db::set_hash(&conn, &loc_id, &rel, &h)?;
                    prog.files += 1;
                    prog.bytes += size;
                    in_batch += 1;
                    if in_batch >= 200 {
                        conn.execute_batch("COMMIT; BEGIN")?;
                        in_batch = 0;
                    }
                }
                if last_emit.elapsed() > EMIT_EVERY {
                    prog.current = rel.clone();
                    app.scan(&prog);
                    last_emit = Instant::now();
                }
            }
            Ok(())
        })();
        // Keep what was hashed so far, whatever stopped the loop.
        let _ = conn.execute_batch("COMMIT");
        run
    })();
    prog.done = true;
    prog.current.clear();
    if let Err(e) = result {
        prog.error = Some(if e.is::<Cancelled>() {
            "Hashing cancelled".to_string()
        } else {
            e.to_string()
        });
    }
    app.scan(&prog);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluder_matches_names_globs_and_paths() {
        let ex = Excluder::new(&["node_modules".into(), "*.iso".into(), "Photos/Raw".into(), "Cache/".into()]).unwrap();
        assert!(ex.is_excluded("project/node_modules", "node_modules"));
        assert!(ex.is_excluded("a/b/c.iso", "c.iso"));
        assert!(ex.is_excluded("Photos/Raw", "Raw"));
        assert!(ex.is_excluded("app/Cache", "Cache"), "trailing slash means a folder name");
        assert!(ex.is_excluded("$RECYCLE.BIN", "$RECYCLE.BIN"));
        assert!(ex.is_excluded(".vault-backup-trash", ".vault-backup-trash"));
        assert!(ex.is_excluded("docs/~$report.docx", "~$report.docx"));
        assert!(ex.is_excluded("x/y.vbtmp", "y.vbtmp"));
        assert!(!ex.is_excluded("Photos/2020/img.jpg", "img.jpg"));
        assert!(!ex.is_excluded("isotope.txt", "isotope.txt"));
        assert!(!ex.is_excluded("Photos/Rawr/a.jpg", "a.jpg"));
    }


    /// Where does a scan spend its time? Run by hand:
    /// `cargo test scan_bench -- --ignored --nocapture` with VB_BENCH_DIR set.
    #[test]
    #[ignore]
    fn scan_bench() {
        let Some(dir) = std::env::var_os("VB_BENCH_DIR") else { return };
        let root = PathBuf::from(dir);
        let cancel = AtomicBool::new(false);
        let ex = Excluder::new(&[]).unwrap();
        // 1. walk only
        let t = Instant::now();
        let mut n = 0usize;
        let mut bytes = 0i64;
        walk_files(&root, &ex, &cancel, |w| { n += 1; bytes += w.size; Ok(true) }).unwrap();
        eprintln!("walk only: {n} files, {} MB in {:?}", bytes / 1_000_000, t.elapsed());
        // 2. full shallow scan into a fresh catalog, twice (first = inserts, second = unchanged)
        let dbdir = std::env::temp_dir().join(format!("vault-backup-bench-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dbdir).unwrap();
        let db = Db::open(&dbdir).unwrap();
        let loc = Location { id: "bench".into(), name: "BENCH".into(), kind: "vault".into(), root_path: root.to_string_lossy().to_string(), online: true, ..Default::default() };
        {
            let c = db.conn().unwrap();
            db::insert_location(&c, &loc).unwrap();
        }
        struct Quiet;
        impl Sink for Quiet {
            fn scan(&self, _p: &ScanProgress) {}
            fn job(&self, _p: &JobProgress) {}
            fn apply(&self, _p: &JobProgress) {}
        }
        for round in 1..=2 {
            let t = Instant::now();
            scan_location(&db, &Quiet, "bench", &loc, false, Arc::new(AtomicBool::new(false)));
            eprintln!("shallow scan round {round}: {:?}", t.elapsed());
        }
        let t = Instant::now();
        scan_location(&db, &Quiet, "bench", &loc, true, Arc::new(AtomicBool::new(false)));
        eprintln!("deep scan (first, hashes everything): {:?}", t.elapsed());
        let t = Instant::now();
        scan_location(&db, &Quiet, "bench", &loc, true, Arc::new(AtomicBool::new(false)));
        eprintln!("deep scan (second, nothing changed): {:?}", t.elapsed());
        let _ = std::fs::remove_dir_all(&dbdir);
    }

    #[test]
    fn walk_skips_excluded_and_reports_relative_paths() {
        let dir = std::env::temp_dir().join(format!("vault-backup-walk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("keep/sub")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::write(dir.join("keep/sub/a.txt"), b"a").unwrap();
        std::fs::write(dir.join("keep/b.tmp"), b"b").unwrap();
        std::fs::write(dir.join("node_modules/pkg/index.js"), b"x").unwrap();
        std::fs::write(dir.join(MARKER), b"{}").unwrap();
        let ex = Excluder::new(&["node_modules".into()]).unwrap();
        let mut seen = Vec::new();
        walk_files(&dir, &ex, &AtomicBool::new(false), |w| {
            seen.push(w.rel);
            Ok(true)
        })
        .unwrap();
        assert_eq!(seen, vec!["keep/sub/a.txt".to_string()]);
        let err = walk_files(&dir, &ex, &AtomicBool::new(true), |_| Ok(true)).unwrap_err();
        assert!(err.is::<Cancelled>());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn record_is_written_and_announced_before_the_checksums() {
        use std::sync::Mutex;
        struct Recorder(Mutex<Vec<String>>);
        impl Sink for Recorder {
            fn scan(&self, p: &ScanProgress) {
                self.0.lock().unwrap().push(format!("scan:{}:{}:{}", p.phase, p.hash_done, p.done));
            }
            fn job(&self, _p: &JobProgress) {}
            fn apply(&self, _p: &JobProgress) {}
            fn catalog_changed(&self, loc: &Location) {
                self.0.lock().unwrap().push(format!("changed:{}", loc.id));
            }
        }
        let dir = std::env::temp_dir().join(format!("vault-backup-order-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let root = dir.join("drive");
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..40 {
            std::fs::write(root.join(format!("f{i}.bin")), vec![i as u8; 9 << 20]).unwrap(); // 9 MB: the large-file path
        }
        let loc = Location { id: "v".into(), name: "V".into(), kind: "vault".into(), root_path: root.to_string_lossy().into(), created_at: db::now(), online: true, ..Default::default() };
        db::insert_location(&c, &loc).unwrap();
        let sink = Recorder(Mutex::new(Vec::new()));
        scan_location_mode(&db, &sink, "scan:v", &loc, ScanMode::Deep, Arc::new(AtomicBool::new(false)));
        let events = sink.0.lock().unwrap().clone();
        let changed_at = events.iter().position(|e| e == "changed:v").expect("the record was announced");
        let first_hash = events.iter().position(|e| e.starts_with("scan:checksumming")).expect("checksums were reported");
        assert!(changed_at < first_hash, "{events:?}");
        assert_eq!(events.iter().filter(|e| e.starts_with("changed:")).count(), 1);
        let last = events.last().unwrap();
        assert!(last.ends_with(":true"), "{last}");
        let (n, hashed): (i64, i64) = c.query_row("SELECT COUNT(*), SUM(hash IS NOT NULL) FROM files WHERE location_id = 'v'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((n, hashed), (40, 40));
        // Two scan rows: the walk (done at once) and the checksums.
        let rows: Vec<(i64, String)> = c.prepare("SELECT deep, status FROM scans WHERE location_id = 'v' ORDER BY id").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert_eq!(rows, vec![(0, "done".to_string()), (1, "done".to_string())]);
        // A second deep scan: nothing to hash, the record is still announced once.
        let sink = Recorder(Mutex::new(Vec::new()));
        scan_location_mode(&db, &sink, "scan:v", &loc, ScanMode::Deep, Arc::new(AtomicBool::new(false)));
        let events = sink.0.lock().unwrap().clone();
        assert_eq!(events.iter().filter(|e| e.starts_with("changed:")).count(), 1);
        assert!(!events.iter().any(|e| e.starts_with("scan:checksumming")), "{events:?}");
        drop(c);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hash_is_stable() {
        let dir = std::env::temp_dir().join(format!("vault-backup-hash-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("f.bin");
        std::fs::write(&f, b"vault").unwrap();
        assert_eq!(hash_file(&f).unwrap(), blake3::hash(b"vault").to_hex().to_string());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod safety_tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn verify_finds_a_file_changed_underneath() {
        let dir = std::env::temp_dir().join(format!("vault-backup-verify-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let root = dir.join("drive");
        std::fs::create_dir_all(&root).unwrap();
        for i in 0..3 {
            std::fs::write(root.join(format!("f{i}.txt")), format!("file {i}")).unwrap();
        }
        let loc = Location { id: "v".into(), name: "V".into(), kind: "vault".into(), root_path: root.to_string_lossy().into(), created_at: db::now(), online: true, ..Default::default() };
        db::insert_location(&c, &loc).unwrap();
        let go = || Arc::new(AtomicBool::new(false));
        scan_location_mode(&db, &NoSink, "scan:v", &loc, ScanMode::Deep, go());
        // Everything hashed; a verify straight after agrees with the record.
        scan_location_mode(&db, &NoSink, "scan:v", &loc, ScanMode::Verify, go());
        let (verified, mismatches): (i64, i64) = c.query_row("SELECT verified, mismatches FROM scans ORDER BY id DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((verified, mismatches), (3, 0));

        // Bit rot: same size, same date, different bytes.
        let f = root.join("f1.txt");
        let mtime = std::fs::metadata(&f).unwrap().modified().unwrap();
        std::fs::write(&f, "file X").unwrap();
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(mtime).unwrap();
        scan_location_mode(&db, &NoSink, "scan:v", &loc, ScanMode::Verify, go());
        let (verified, mismatches): (i64, i64) = c.query_row("SELECT verified, mismatches FROM scans ORDER BY id DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((verified, mismatches), (3, 1));
        let listed = db::list_mismatches(&c, "v").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].rel_path, "f1.txt");
        assert_eq!(listed[0].expected, blake3::hash(b"file 1").to_hex().to_string());
        // The record keeps the original checksum: that is what to restore to.
        let stored: String = c.query_row("SELECT hash FROM files WHERE location_id='v' AND rel_path='f1.txt'", [], |r| r.get(0)).unwrap();
        assert_eq!(stored, listed[0].expected);
        // A plain deep scan leaves it alone (unchanged size/date, already hashed).
        scan_location_mode(&db, &NoSink, "scan:v", &loc, ScanMode::Deep, go());
        assert_eq!(db::count_mismatches(&c, "v").unwrap(), 1);

        // Restored from another copy (new mtime): the next scan clears it.
        std::fs::write(&f, "file 1").unwrap();
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(mtime + Duration::from_secs(90)).unwrap();
        scan_location_mode(&db, &NoSink, "scan:v", &loc, ScanMode::Quick, go());
        assert_eq!(db::count_mismatches(&c, "v").unwrap(), 0);
        drop(c);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_keeps_record_when_drive_answers_with_nothing() {
        let dir = std::env::temp_dir().join(format!("vault-backup-safety-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let root = dir.join("drive");
        std::fs::create_dir_all(root.join("Documents")).unwrap();
        for i in 0..5 {
            std::fs::write(root.join(format!("Documents/f{i}.txt")), b"x").unwrap();
        }
        let loc = Location { id: "d".into(), name: "D".into(), kind: "vault".into(), root_path: root.to_string_lossy().into(), created_at: db::now(), online: true, ..Default::default() };
        db::insert_location(&c, &loc).unwrap();
        scan_location(&db, &NoSink, "scan:d", &loc, false, Arc::new(AtomicBool::new(false)));
        assert_eq!(db::location_stats(&c, "d").unwrap().0, 5);

        // Drive "goes away": the folder is renamed, the root is unreadable.
        let hidden = dir.join("drive-gone");
        std::fs::rename(&root, &hidden).unwrap();
        scan_location(&db, &NoSink, "scan:d", &loc, false, Arc::new(AtomicBool::new(false)));
        assert_eq!(db::location_stats(&c, "d").unwrap().0, 5, "unreadable root must not prune");
        let status: String = c.query_row("SELECT status FROM scans ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).unwrap();
        assert_eq!(status, "failed");

        // Drive comes back empty (or answers with nothing): record kept, scan marked incomplete.
        std::fs::create_dir_all(&root).unwrap();
        scan_location(&db, &NoSink, "scan:d", &loc, false, Arc::new(AtomicBool::new(false)));
        assert_eq!(db::location_stats(&c, "d").unwrap().0, 5);
        let (status, error): (String, Option<String>) = c.query_row("SELECT status, error FROM scans ORDER BY id DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(status, "incomplete");
        assert!(error.unwrap().contains("old record was kept"));

        // A genuinely emptied small folder is still pruned normally (below the guard threshold needs previous > 0 and files == 0 -> kept), so one real file left prunes the rest.
        std::fs::rename(&hidden, &dir.join("tmp")).unwrap();
        std::fs::create_dir_all(root.join("Documents")).unwrap();
        std::fs::write(root.join("Documents/f0.txt"), b"x").unwrap();
        scan_location(&db, &NoSink, "scan:d", &loc, false, Arc::new(AtomicBool::new(false)));
        assert_eq!(db::location_stats(&c, "d").unwrap().0, 1, "small records are pruned normally");
        drop(c);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
