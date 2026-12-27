//! Walking a location, hashing files and keeping the catalog current.

use crate::db::{self, Db};
use crate::lanes::{self, Lane, Turn};
use crate::locations::{MARKER, TRASH_DIR};
use crate::models::*;
use anyhow::Result;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::{HashMap, HashSet};
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH, SystemTime};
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
        crate::finish::scan_ended(self, p);
        let _ = self.emit("scan-progress", p);
    }
    fn job(&self, p: &JobProgress) {
        crate::finish::copy_ended(self, "job", p);
        let _ = self.emit("job-progress", p);
    }
    fn apply(&self, p: &JobProgress) {
        crate::finish::copy_ended(self, "apply", p);
        let _ = self.emit("apply-progress", p);
    }
    fn denied(&self, d: &DeniedFiles) {
        let _ = self.emit("denied-files", d);
    }
    fn catalog_changed(&self, loc: &Location) {
        // Nothing of this computer is in the plan but what the owner put
        // there: without that, a look changes nothing in it.
        if loc.kind == crate::roles::COMPUTER {
            use tauri::Manager;
            let work = self.try_state::<crate::AppState>().and_then(|s| s.db.conn().ok()).and_then(|c| crate::approvals::has_work(&c, &loc.id).ok()).unwrap_or(true);
            if work {
                crate::ops::rebuild_plan(self);
            }
            return crate::ready::listed(self, &loc.id);
        }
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
        crate::ready::listed(self, &loc.id);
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
    crate::reformat::HELD,
    MARKER,
    "Thumbs.db",
    "desktop.ini",
    ".DS_Store",
    "*.tmp",
    "*.vbtmp",
    "~$*",
];

const EMIT_EVERY: Duration = Duration::from_millis(400);

/// Wait until it is this work's turn on its disks, saying what is busy.
fn wait_turn(app: &impl Sink, prog: &mut ScanProgress, turn: &Turn, cancel: &AtomicBool, pause: &AtomicBool) -> Result<()> {
    if !pause.load(Ordering::Relaxed) && turn.take().is_ok() {
        return Ok(());
    }
    let before = std::mem::replace(&mut prog.phase, "waiting".to_string());
    let went = turn.wait(cancel, &|| pause.load(Ordering::Relaxed), &mut |busy| {
        prog.drive = busy.unwrap_or_default().to_string();
        app.scan(prog);
    });
    prog.phase = before;
    prog.drive.clear();
    if went { Ok(()) } else { Err(Cancelled.into()) }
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
    /// Its content is not on this disk: reading it would fetch it.
    pub cloud: bool,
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
pub fn walk_files<F>(root: &Path, ex: &Excluder, cancel: &AtomicBool, f: F) -> Result<usize>
where
    F: FnMut(Walked) -> Result<bool>,
{
    walk_noting(root, ex, None, cancel, &mut Vec::new(), f)
}

/// `walk_files` that also notes the unfinished copies (`.vbtmp`) it passes.
fn walk_noting<F>(root: &Path, ex: &Excluder, scope: Option<&crate::computer::Scope>, cancel: &AtomicBool, unfinished: &mut Vec<PathBuf>, mut f: F) -> Result<usize>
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
            if scope.is_some_and(|s| !s.takes(&rel, e.file_type().is_dir())) {
                return false;
            }
            if e.file_type().is_file() && crate::trash::is_unfinished(e.path()) {
                unfinished.push(e.path().to_path_buf());
            }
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
            cloud: crate::computer::is_cloud_only(&md),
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

/// What the staged scan reads at each end of a file. A file no longer than
/// both ends together is read whole, and gets its checksum straight away.
pub const EDGE: usize = 64 << 10;
pub const WHOLE: i64 = 2 * EDGE as i64;
/// From here on a full read takes long enough to be worth its own turn on a
/// spinning disk.
const BIG: i64 = 8 << 20;

/// What was learned from reading a file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sums {
    /// Length, first and last 64 KB. Two files that differ here are
    /// different; two that agree are only likely to be the same.
    pub fingerprint: Option<String>,
    /// BLAKE3 of every byte.
    pub hash: Option<String>,
}

fn fingerprint(file: &mut File, len: u64) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&len.to_le_bytes());
    let mut buf = vec![0u8; EDGE];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut buf)?;
    hasher.update(&buf);
    file.seek(SeekFrom::End(-(EDGE as i64)))?;
    file.read_exact(&mut buf)?;
    hasher.update(&buf);
    Ok(hasher.finalize().to_hex().to_string())
}

/// Paused, or another piece of work goes first.
fn stand_still(cancel: &AtomicBool, closed: &AtomicBool) -> Result<()> {
    while closed.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }
    Ok(())
}

/// Reads one file, in full or only its ends, adding the bytes read to
/// `counter` so a report can move inside a large file. A file that is being
/// written gives an error rather than a sum of half of each version.
fn read_sums(w: &Walked, full: bool, cancel: &AtomicBool, closed: &AtomicBool, counter: &AtomicI64) -> Result<Sums> {
    let mut file = File::open(&w.path)?;
    let before = file.metadata()?;
    let len = before.len();
    anyhow::ensure!(len as i64 == w.size, "changed since it was listed");
    let mut sums = Sums::default();
    if full || len as i64 <= WHOLE {
        let mut hasher = blake3::Hasher::new();
        let mut buf = vec![0u8; if len as i64 >= BIG { 8 << 20 } else { (len as usize).clamp(4096, 1 << 20) }];
        let mut read = 0u64;
        loop {
            stand_still(cancel, closed)?;
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            // On this thread: it outruns the drive many times over, and a
            // pool thread waiting inside rayon may pick up another file.
            hasher.update(&buf[..n]);
            read += n as u64;
            counter.fetch_add(n as i64, Ordering::Relaxed);
        }
        anyhow::ensure!(read == len, "changed while it was read");
        sums.hash = Some(hasher.finalize().to_hex().to_string());
    }
    if len as i64 > WHOLE {
        sums.fingerprint = Some(fingerprint(&mut file, len)?);
        if !full {
            counter.fetch_add(WHOLE, Ordering::Relaxed);
        }
    }
    let after = file.metadata()?;
    anyhow::ensure!(after.len() == len && after.modified().ok() == before.modified().ok(), "changed while it was read");
    Ok(sums)
}

/// Reads `files` on the pool, a few at a time, in the order given. `event`
/// gets every file as it finishes and, about every 100 ms, a chance to
/// report (with the file last started). With `turns`, big files are read
/// one after the other. Stands still while `closed`, which `event` may set,
/// and stops handing out files once `cancel` is raised or `event` fails.
fn read_many(
    pool: &rayon::ThreadPool,
    files: &Arc<[Walked]>,
    full: bool,
    turns: bool,
    cancel: &Arc<AtomicBool>,
    closed: &Arc<AtomicBool>,
    bytes: &Arc<AtomicI64>,
    event: &mut dyn FnMut(Option<(usize, Option<Sums>)>, &str) -> Result<()>,
) -> Result<()> {
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Option<Sums>)>();
    let current = Arc::new(std::sync::Mutex::new(String::new()));
    let turn = Arc::new(std::sync::Mutex::new(()));
    let in_flight_max = pool.current_num_threads() * 2;
    let mut next = 0usize;
    let mut in_flight = 0usize;
    loop {
        while next < files.len() && in_flight < in_flight_max && !cancel.load(Ordering::Relaxed) && !closed.load(Ordering::Relaxed) {
            let (i, files, tx, cancel, closed, bytes, current, turn) = (next, files.clone(), tx.clone(), cancel.clone(), closed.clone(), bytes.clone(), current.clone(), turn.clone());
            pool.spawn_fifo(move || {
                let w = &files[i];
                let _turn = (turns && full && w.size >= BIG).then(|| turn.lock().unwrap_or_else(|p| p.into_inner()));
                if let Ok(mut c) = current.lock() {
                    c.clone_from(&w.rel);
                }
                let sums = stand_still(&cancel, &closed).and_then(|_| read_sums(w, full, &cancel, &closed, &bytes)).ok();
                let _ = tx.send((i, sums));
            });
            next += 1;
            in_flight += 1;
        }
        if in_flight == 0 && (next >= files.len() || cancel.load(Ordering::Relaxed)) {
            return Ok(());
        }
        let done = rx.recv_timeout(Duration::from_millis(100)).ok();
        in_flight -= done.is_some() as usize;
        let cur = current.lock().map(|c| c.clone()).unwrap_or_default();
        event(done, &cur)?;
    }
}

/// Where a file starts on its disk, for reading in that order: a spinning
/// disk spends most of its time on small files moving the head back and
/// forth. `None` when the file system does not say.
#[cfg(windows)]
fn disk_position(path: &Path) -> Option<i64> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_MORE_DATA};
    use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;
    use windows_sys::Win32::System::Ioctl::{FSCTL_GET_RETRIEVAL_POINTERS, RETRIEVAL_POINTERS_BUFFER, STARTING_VCN_INPUT_BUFFER};
    use windows_sys::Win32::System::IO::DeviceIoControl;
    let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).open(path).ok()?;
    let from = STARTING_VCN_INPUT_BUFFER { StartingVcn: 0 };
    // SAFETY: plain C structs of integers; the call writes at most the size
    // passed, and the handle outlives it.
    unsafe {
        let mut out: RETRIEVAL_POINTERS_BUFFER = std::mem::zeroed();
        let mut got = 0u32;
        let ok = DeviceIoControl(
            file.as_raw_handle() as _,
            FSCTL_GET_RETRIEVAL_POINTERS,
            &from as *const _ as _,
            std::mem::size_of_val(&from) as u32,
            &mut out as *mut _ as _,
            std::mem::size_of_val(&out) as u32,
            &mut got,
            std::ptr::null_mut(),
        );
        // One extent is all that was asked for, so "more data" is success.
        ((ok != 0 || GetLastError() == ERROR_MORE_DATA) && out.ExtentCount > 0).then(|| out.Extents[0].Lcn)
    }
}
#[cfg(not(windows))]
fn disk_position(_path: &Path) -> Option<i64> {
    None
}

/// Flash answers from anywhere at the same speed; anything else, and a
/// drive whose kind is not known, is treated as a spinning disk.
fn is_flash(loc: &Location) -> bool {
    let media = loc.disk_media.as_deref().unwrap_or("").to_ascii_uppercase();
    media.contains("SSD") || media.contains("NVME")
}

/// Rows kept in memory before they are written, and for how long: what an
/// interrupted pass can lose at most.
const SAVE_ROWS: usize = 500;
const SAVE_EVERY: Duration = Duration::from_secs(2);

/// How many files are put in disk order and read at a time. Asking where a
/// file lies costs a visit to the disk too: done for a whole drive up front
/// it was nearly two minutes in which nothing seemed to happen.
const BATCH: usize = 1000;

fn in_disk_order(pool: &rayon::ThreadPool, files: Vec<Walked>, cancel: &AtomicBool) -> Vec<Walked> {
    use rayon::prelude::*;
    let mut at: Vec<(i64, Walked)> = pool.install(|| {
        files
            .into_par_iter()
            .map(|w| (if cancel.load(Ordering::Relaxed) { 0 } else { disk_position(&w.path).unwrap_or(0) }, w))
            .collect()
    });
    at.sort_by_key(|(p, _)| *p);
    at.into_iter().map(|(_, w)| w).collect()
}

/// Reads files of one drive and keeps the results in the record as it goes,
/// so a pass that is stopped, or cut off with the app or the drive, leaves
/// only the rest to do. `prog.hash_total` and `hash_bytes_total` are set by
/// the caller; the counts done carry over from an earlier pass. `keep` sees
/// each result first and says whether it goes into the record.
#[allow(clippy::too_many_arguments)]
fn read_pass(
    conn: &rusqlite::Connection,
    app: &impl Sink,
    loc: &Location,
    mut files: Vec<Walked>,
    full: bool,
    lanes: Vec<Lane>,
    cancel: &Arc<AtomicBool>,
    pause: &AtomicBool,
    prog: &mut ScanProgress,
    keep: &mut dyn FnMut(&mut ScanProgress, &Walked, &Sums) -> Result<bool>,
) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let turn = Turn::ask(lanes::Kind::Read, lanes);
    wait_turn(app, prog, &turn, cancel, pause)?;
    let phase = prog.phase.clone();
    let closed = Arc::new(AtomicBool::new(false));
    let mut speed = crate::meter::Speed::default();
    app.scan(prog);
    let flash = is_flash(loc);
    // On a spinning disk a few at a time: opening a file waits about 10 ms on
    // the virus scanner, and the files in flight are neighbours on the disk.
    let threads = if flash { 6 } else { 4 };
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build()?;
    // Folder by folder, so what one batch asks of the disk lies together.
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    let bytes = Arc::new(AtomicI64::new(0));
    let (done_before, bytes_before) = (prog.hash_done, prog.hash_bytes_done);
    let (mut last_emit, mut last_save) = (Instant::now(), Instant::now());
    let mut rows: Vec<(usize, Sums)> = Vec::new();
    let mut done = 0i64;
    let save = |files: &[Walked], rows: &mut Vec<(usize, Sums)>| -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let tx = conn.unchecked_transaction()?;
        for (i, s) in rows.iter() {
            let w = &files[*i];
            db::save_sums(&tx, &loc.id, &w.rel, w.size, w.mtime, s.hash.as_deref(), s.fingerprint.as_deref())?;
        }
        tx.commit()?;
        rows.clear();
        Ok(())
    };
    let root = Path::new(&loc.root_path);
    let waiting = "waiting".to_string();
    let mut files = files.into_iter();
    loop {
        // Flash needs no order, so it takes everything as one batch.
        let mut batch: Vec<Walked> = files.by_ref().take(if flash { usize::MAX } else { BATCH }).collect();
        if batch.is_empty() || cancel.load(Ordering::Relaxed) {
            break;
        }
        if !flash {
            batch = in_disk_order(&pool, batch, cancel);
        }
        let batch: Arc<[Walked]> = batch.into();
        let result = read_many(&pool, &batch, full, !flash, cancel, &closed, &bytes, &mut |event, current| {
            // Copies go first; so does whoever comes while this is paused.
            let paused = pause.load(Ordering::Relaxed);
            if paused || turn.wanted() {
                turn.rest();
            }
            let busy = if paused { Some(String::new()) } else { turn.take().err() };
            closed.store(busy.is_some(), Ordering::Relaxed);
            prog.phase.clone_from(if busy.is_some() && !paused { &waiting } else { &phase });
            prog.drive = busy.unwrap_or_default();
            if let Some((i, sums)) = event {
                done += 1;
                match sums {
                    Some(s) => {
                        if keep(prog, &batch[i], &s)? {
                            rows.push((i, s));
                        }
                    }
                    // One unreadable file is skipped; a drive that is gone is not.
                    None if !cancel.load(Ordering::Relaxed) && !root.is_dir() => {
                        anyhow::bail!("{} went away while it was being read. What was done is kept; the next scan does the rest.", loc.name)
                    }
                    None => {}
                }
            }
            if rows.len() >= SAVE_ROWS || last_save.elapsed() >= SAVE_EVERY {
                save(&batch, &mut rows)?;
                last_save = Instant::now();
            }
            if last_emit.elapsed() > EMIT_EVERY {
                let read = bytes.load(Ordering::Relaxed);
                prog.hash_done = done_before + done;
                prog.hash_bytes_done = (bytes_before + read).min(prog.hash_bytes_total);
                if closed.load(Ordering::Relaxed) {
                    speed.reset();
                } else {
                    speed.note(read);
                }
                prog.rate = speed.rate();
                prog.eta_secs = speed.eta(prog.hash_bytes_total - prog.hash_bytes_done);
                prog.current = current.to_string();
                app.scan(prog);
                last_emit = Instant::now();
            }
            Ok(())
        });
        save(&batch, &mut rows)?;
        result?;
    }
    prog.hash_done = done_before + done;
    prog.hash_bytes_done = (bytes_before + bytes.load(Ordering::Relaxed)).min(prog.hash_bytes_total);
    prog.current.clear();
    prog.eta_secs = None;
    prog.rate = 0;
    prog.phase = phase;
    prog.drive.clear();
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }
    Ok(())
}

fn walked(loc: &Location, rel: String, size: i64, mtime: i64) -> Walked {
    Walked { path: Path::new(&loc.root_path).join(&rel), rel, size, mtime, cloud: false }
}

/// The staged part of a vault scan: files whose size another vault file
/// shares get their start and end read. Everything else is unique by its
/// size and is not opened at all.
fn compare_ends(conn: &rusqlite::Connection, app: &impl Sink, loc: &Location, cancel: &Arc<AtomicBool>, pause: &AtomicBool, prog: &mut ScanProgress) -> Result<()> {
    let files: Vec<Walked> = db::fingerprint_candidates(conn, &loc.id, WHOLE)?.into_iter().map(|(rel, size, mtime)| walked(loc, rel, size, mtime)).collect();
    prog.phase = "comparing".to_string();
    prog.hash_done = 0;
    prog.hash_bytes_done = 0;
    prog.hash_total = files.len() as i64;
    prog.hash_bytes_total = files.iter().map(|w| w.size.min(WHOLE)).sum();
    read_pass(conn, app, loc, files, false, lanes::of([Path::new(&loc.root_path)]), cancel, pause, prog, &mut |_, _, _| Ok(true))
}

/// How much of a drive a scan reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanMode {
    /// Names, sizes and dates; only what changed since the last scan.
    Quick,
    /// Quick, plus the start and end of files that share a size: finds
    /// likely duplicates in minutes. What a vault gets when it connects.
    Staged,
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
    /// The mode for a scan of this kind of drive: duplicates are only
    /// looked for on vaults, so the others stay with names and dates.
    pub fn for_kind(kind: &str, deep: bool, verify: bool) -> Self {
        match Self::from_flags(deep, verify) {
            ScanMode::Quick if kind == crate::roles::VAULT => ScanMode::Staged,
            m => m,
        }
    }
    fn deep(self) -> bool {
        matches!(self, ScanMode::Deep | ScanMode::Verify)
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
    scan_tidying(db, app, op_id, loc, mode, None, None, cancel, Arc::default())
}

/// The disks of a full read: this one, and the one place there is for
/// reading a drive flat out.
fn to_read(loc: &Location) -> Vec<Lane> {
    let mut l = lanes::of([Path::new(&loc.root_path)]);
    l.push(lanes::reading());
    l
}

/// `scan_location_mode` for a drive that connected at `connected`: the same
/// walk also finds, and removes, the unfinished copies left from before.
/// `agreed` is the stamp of the missing files the owner said are gone on
/// purpose (`gone.rs`).
#[allow(clippy::too_many_arguments)]
pub fn scan_tidying(
    db: &Db,
    app: &impl Sink,
    op_id: &str,
    loc: &Location,
    mode: ScanMode,
    connected: Option<SystemTime>,
    agreed: Option<&str>,
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
) {
    let mut prog = ScanProgress {
        op_id: op_id.to_string(),
        location_id: loc.id.clone(),
        ..Default::default()
    };
    let result = scan_inner(db, app, loc, mode, connected, agreed, &cancel, &pause, &mut prog);
    prog.done = true;
    prog.current.clear();
    if let Err(e) = result {
        if let Ok(c) = db.conn() {
            let _ = db::close_open_scans(&c, &loc.id, &e.to_string());
        }
        prog.error = Some(if e.is::<Cancelled>() {
            "Scan cancelled".to_string()
        } else {
            e.to_string()
        });
    }
    app.scan(&prog);
}

#[allow(clippy::too_many_arguments)]
fn scan_inner(
    db: &Db,
    app: &impl Sink,
    loc: &Location,
    mode: ScanMode,
    connected: Option<SystemTime>,
    agreed: Option<&str>,
    cancel: &Arc<AtomicBool>,
    pause: &AtomicBool,
    prog: &mut ScanProgress,
) -> Result<()> {
    let conn = db.conn()?;
    // This computer: only the chosen folders, and never any content. Reading
    // a file that is only in the cloud would fetch it.
    let computer = loc.kind == crate::roles::COMPUTER;
    let mode = if computer { ScanMode::Quick } else { mode };
    let scope = if computer { Some(crate::computer::Scope::of(&conn, loc)?) } else { None };
    let deep = mode.deep();
    let verify = mode == ScanMode::Verify;
    let root = Path::new(&loc.root_path);
    // Listing goes after the copies on this disk, and is then not disturbed.
    let turn = Turn::ask(lanes::Kind::Look, lanes::of([root]));
    wait_turn(app, prog, &turn, cancel, pause)?;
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
    let ex = Excluder::new(&if computer { crate::computer::UNFINISHED.map(String::from).to_vec() } else { vec![] })?;

    // 1. The record as it stands, in memory: a rescan then costs one walk
    //    and only the rows that changed, instead of a query and a write per
    //    file (and, for deep scans, a disk flush per hashed file).
    let index = db::files_index(&conn, &loc.id)?;
    // By key, with the name, size and date found: a second file under the
    // same key is a twin of the first.
    let mut seen: HashMap<String, Twin> = HashMap::with_capacity(index.len());
    let mut twins: Vec<Twin> = Vec::new();
    let mut changed: Vec<Walked> = Vec::new(); // new, or a different size/date
    let mut unhashed: Vec<Walked> = Vec::new(); // unchanged, deep scan, no checksum yet
    let mut to_verify: Vec<(Walked, String)> = Vec::new(); // unchanged and hashed: read back on a verify
    let mut last_emit = Instant::now();
    let mut unfinished: Vec<PathBuf> = Vec::new();
    let mut cloud: Vec<String> = Vec::new();
    let walk = lanes::while_going(&turn, pause, |closed| walk_noting(root, &ex, scope.as_ref(), cancel, &mut unfinished, |w| {
        stand_still(cancel, closed)?;
        prog.files += 1;
        prog.bytes += w.size;
        if computer && w.cloud {
            cloud.push(w.rel.clone());
        }
        let key = w.rel.to_lowercase();
        let found = Twin { rel_path: w.rel.clone(), size: w.size, mtime: w.mtime };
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
        twins.extend(seen.insert(key, found.clone()).map(|first| [first, found]).into_iter().flatten());
        if last_emit.elapsed() > EMIT_EVERY {
            prog.phase = "looking".to_string();
            prog.current = format!("Looking: {} files", prog.files);
            app.scan(prog);
            last_emit = Instant::now();
        }
        Ok(true)
    }));

    // Twins get no record, and nothing is read of them (see twins.rs).
    if !twins.is_empty() {
        let keys: HashSet<String> = twins.iter().map(|t| t.rel_path.to_lowercase()).collect();
        let single = |w: &Walked| !keys.contains(&w.rel.to_lowercase());
        changed.retain(single);
        unhashed.retain(single);
        to_verify.retain(|(w, _)| single(w));
    }
    // Told on Home as what changed since last time.
    let news = crate::news::wanted(&conn, loc)?;
    if news {
        crate::news::start(&conn, loc, connected.is_some())?;
    }
    // New and changed files go into the record; their old checksums go.
    let write = |changed: &[Walked], complete: bool| -> Result<()> {
        db::record_twins(&conn, &loc.id, &twins, complete)?;
        conn.execute_batch("BEGIN IMMEDIATE")?;
        for (i, w) in changed.iter().enumerate() {
            if !db::untouched(&conn, &loc.id, &w.rel, index.get(&w.rel.to_lowercase()).map(|f| &*f.seen))? {
                continue;
            }
            db::upsert_file(&conn, &loc.id, &w.rel, w.size, w.mtime, None, &seen_stamp)?;
            // A rewritten file is whatever it is now, no longer a mismatch.
            db::clear_mismatch(&conn, &loc.id, &w.rel)?;
            if news {
                crate::news::found(&conn, &loc.id, &w.rel, w.size, w.mtime, index.contains_key(&w.rel.to_lowercase()), &seen_stamp)?;
            }
            if (i + 1) % 5000 == 0 {
                conn.execute_batch("COMMIT; BEGIN IMMEDIATE")?;
            }
        }
        conn.execute_batch("COMMIT")?;
        Ok(())
    };

    let skipped = match walk {
        Ok(skipped) => skipped + scope.as_ref().map_or(Ok(0), |s| s.missing(&conn, loc))?,
        Err(e) => {
            // Keep what was learned so far, but do not prune.
            let _ = write(&changed, false);
            let status = if e.is::<Cancelled>() { "cancelled" } else { "failed" };
            let _ = db::finish_scan(&conn, scan_id, status, prog.files, prog.bytes, Some(&e.to_string()));
            return Err(e);
        }
    };

    if let Some(connected) = connected {
        let n = unfinished.iter().filter(|p| crate::trash::remove_unfinished(p, connected)).count();
        if n > 0 {
            eprintln!("{}: removed {n} interrupted copies (.vbtmp)", loc.name);
        }
    }

    drop(turn);

    // A drive that stops answering mid-scan looks like a drive that lost
    // its files. Never throw the old record away on that basis, unless the
    // owner agreed to exactly the files that are missing now.
    // Nothing relies on the record of this computer, and Downloads are
    // emptied all the time.
    let suspicious = !computer && ((prog.files == 0 && previous_count > 0) || (previous_count >= 100 && prog.files < previous_count / 2));
    let gone = if suspicious && skipped == 0 { crate::gone::look(&conn, loc, &ex, &index, &seen, cancel)? } else { None };
    if suspicious && !gone.as_ref().is_some_and(|g| agreed == Some(g.stamp.as_str())) {
        write(&changed, false)?;
        crate::fresh::unmark(loc);
        crate::gone::keep(&conn, &loc.id, gone.as_ref())?;
        let next = match (&gone, agreed) {
            (Some(_), Some(_)) => "Other files are missing than the ones you agreed to: click the drive to look again.",
            (Some(_), None) => "If you moved or erased them yourself, say so in the app: click the drive.",
            (None, _) => "Check the drive and scan again.",
        };
        let msg = format!("{}: found {} files but the record had {}. The old record was kept. {next}", loc.name, prog.files, previous_count);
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
    write(&changed, skipped == 0)?;
    if skipped == 0 {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let mut gone = 0usize;
        for (key, f) in &index {
            if !seen.contains_key(key) && db::untouched(&conn, &loc.id, &f.rel, Some(&f.seen))? {
                db::delete_file(&conn, &loc.id, &f.rel)?;
                if news {
                    crate::news::lost(&conn, &loc.id, f, &seen_stamp)?;
                }
                gone += 1;
                if gone % 5000 == 0 {
                    conn.execute_batch("COMMIT; BEGIN IMMEDIATE")?;
                }
            }
        }
        db::touch_files(&conn, &loc.id, &seen_stamp)?;
        crate::gone::keep(&conn, &loc.id, None)?;
        if news {
            crate::news::settle(&conn, &loc.id, suspicious)?;
        }
        // Forgotten files are no longer mismatches either.
        conn.execute("DELETE FROM mismatches WHERE location_id=?1 AND rel_path NOT IN (SELECT rel_path FROM files WHERE location_id=?1)", rusqlite::params![loc.id])?;
        conn.execute_batch("COMMIT")?;
    }
    if computer {
        crate::computer::record_cloud(&conn, &loc.id, &cloud, skipped == 0)?;
    }
    crate::fresh::mark(loc);
    prog.phase = "planning".to_string();
    app.scan(prog);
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

    // 3. Checksums (deep scans): files that are new, changed or never
    //    hashed, one drive at a time; a verify also reads the others back.
    //    Each result is kept as it comes, so a deep scan that is cut off
    //    goes on from there the next time.
    if deep && !(changed.is_empty() && unhashed.is_empty() && to_verify.is_empty()) {
        let expected: std::collections::HashMap<String, String> = to_verify.iter().map(|(w, h)| (w.rel.clone(), h.clone())).collect();
        let files: Vec<Walked> = changed.into_iter().chain(unhashed).chain(to_verify.into_iter().map(|(w, _)| w)).collect();
        let known: HashSet<String> = db::list_mismatches(&conn, &loc.id)?.into_iter().map(|m| m.rel_path).collect();
        let hash_id = db::insert_scan(&conn, &loc.id, &db::now(), true)?;
        let read = (|| -> Result<()> {
            prog.phase = if verify { "verifying" } else { "checksumming" }.to_string();
            prog.hash_total = files.len() as i64;
            prog.hash_bytes_total = files.iter().map(|w| w.size).sum();
            read_pass(&conn, app, loc, files, true, to_read(loc), cancel, pause, prog, &mut |prog, w, sums| {
                prog.verified += verify as i64;
                // Compare what was read back with the record; a file that
                // matches clears any earlier mismatch, a differing one is
                // noted and its stored checksum kept (that is the content
                // to restore to).
                match (expected.get(&w.rel), &sums.hash) {
                    (Some(want), Some(got)) if want == got => {
                        if known.contains(&w.rel) {
                            db::clear_mismatch(&conn, &loc.id, &w.rel)?;
                        }
                    }
                    (Some(want), Some(got)) => {
                        prog.mismatches += 1;
                        db::upsert_mismatch(&conn, &loc.id, &w.rel, want, got)?;
                        return Ok(false);
                    }
                    _ => {}
                }
                Ok(true)
            })
        })();
        if let Err(e) = read {
            let status = if e.is::<Cancelled>() { "cancelled" } else { "failed" };
            let _ = db::finish_scan(&conn, hash_id, status, prog.files, prog.bytes, Some(&e.to_string()));
            return Err(e);
        }
        db::finish_scan(&conn, hash_id, "done", prog.files, prog.bytes, None)?;
        if verify {
            db::set_scan_verified(&conn, hash_id, prog.verified, prog.mismatches)?;
        }
    }

    // A file that seems to have a new name is read once: only then is it known
    // to be the one that was backed up under the old name.
    if news && loc.kind == crate::roles::VAULT {
        crate::news::prove(&conn, loc, cancel)?;
    }

    // 4. Likely duplicates, from the start and end of files sharing a size.
    //    Light enough to run beside another drive's checksums.
    if mode != ScanMode::Quick && loc.kind == crate::roles::VAULT {
        crate::fresh::set_reading(&loc.id, mode == ScanMode::Staged);
        let read = compare_ends(&conn, app, loc, cancel, pause, prog);
        crate::fresh::set_reading(&loc.id, false);
        read?;
    }
    Ok(())
}

/// Settles the likely duplicates of the connected vaults: the ends of files
/// not looked at yet, then a full read of the files that still match. Kept
/// as it goes; one drive at a time.
pub fn hash_candidates(db: &Db, app: &impl Sink, op_id: &str, cancel: Arc<AtomicBool>, pause: Arc<AtomicBool>) {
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
        locs.retain(|l| l.online && l.kind == crate::roles::VAULT);
        read_candidates(&conn, app, &locs, &cancel, &pause, &mut prog)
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

fn read_candidates(conn: &rusqlite::Connection, app: &impl Sink, vaults: &[Location], cancel: &Arc<AtomicBool>, pause: &AtomicBool, prog: &mut ScanProgress) -> Result<()> {
    for l in vaults {
        compare_ends(conn, app, l, cancel, pause, prog)?;
    }
    let mut likely = db::likely_duplicates(conn)?;
    likely.retain(|(id, ..)| vaults.iter().any(|l| l.id == *id));
    if likely.is_empty() {
        return Ok(());
    }
    prog.phase = "checksumming".to_string();
    prog.hash_done = 0;
    prog.hash_bytes_done = 0;
    prog.hash_total = likely.len() as i64;
    prog.hash_bytes_total = likely.iter().map(|(_, _, size, _)| *size).sum();
    for l in vaults {
        let files = likely.iter().filter(|(id, ..)| *id == l.id).map(|(_, rel, size, mtime)| walked(l, rel.clone(), *size, *mtime)).collect();
        read_pass(conn, app, l, files, true, to_read(l), cancel, pause, prog, &mut |prog, w, _| {
            prog.files += 1;
            prog.bytes += w.size;
            Ok(true)
        })?;
    }
    Ok(())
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


    /// What a copy records between the walk and the writing of its result
    /// stands: the walk passed there before it.
    #[test]
    fn a_scan_does_not_undo_what_a_copy_recorded_meanwhile() {
        let dir = std::env::temp_dir().join(format!("vault-backup-meanwhile-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("v")).unwrap();
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let v = Location { id: "v".into(), name: "V".into(), kind: "vault".into(), root_path: dir.join("v").to_string_lossy().into(), online: true, ..Default::default() };
        db::insert_location(&c, &v).unwrap();
        for (rel, size) in [("back.txt", 5), ("gone.txt", 5), ("grown.txt", 3), ("erased.txt", 1)] {
            db::upsert_file(&c, "v", rel, size, 1, None, "old").unwrap();
        }
        for n in ["grown.txt", "new.txt", "erased.txt"] {
            std::fs::write(dir.join("v").join(n), b"as walked").unwrap();
        }
        struct Copies(rusqlite::Connection, std::sync::atomic::AtomicBool);
        // SAFETY: only the thread of the scan calls it.
        unsafe impl Sync for Copies {}
        impl Sink for Copies {
            fn scan(&self, p: &ScanProgress) {
                if p.phase == "writing" && !self.1.swap(true, Ordering::Relaxed) {
                    db::upsert_file(&self.0, "v", "back.txt", 5, 1, Some("h"), "run").unwrap();
                    db::upsert_file(&self.0, "v", "grown.txt", 99, 2, Some("h"), "run").unwrap();
                    db::delete_file(&self.0, "v", "erased.txt").unwrap();
                }
            }
            fn job(&self, _p: &JobProgress) {}
            fn apply(&self, _p: &JobProgress) {}
        }
        let sink = Copies(db.conn().unwrap(), Default::default());
        scan_location(&db, &sink, "scan", &v, false, Arc::default());
        let size = |rel: &str| db::get_file(&c, "v", rel).unwrap().map(|f| f.0);
        assert_eq!((size("back.txt"), size("gone.txt")), (Some(5), None), "copied back, and really gone");
        assert_eq!((size("grown.txt"), size("new.txt"), size("erased.txt")), (Some(99), Some(9), None));
        drop((c, sink));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A copy that comes while checksums are read gets the disk, and the
    /// checksums go on where they were.
    #[test]
    fn checksums_step_aside_for_a_copy() {
        let dir = std::env::temp_dir().join(format!("vault-backup-aside-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("v")).unwrap();
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let v = Location { id: "v".into(), name: "V".into(), kind: "vault".into(), root_path: dir.join("v").to_string_lossy().into(), online: true, ..Default::default() };
        db::insert_location(&c, &v).unwrap();
        for i in 0..40 {
            std::fs::write(dir.join(format!("v/{i:02}.bin")), vec![i as u8; 5000]).unwrap();
        }
        let files: Vec<Walked> = (0..40).map(|i| walked(&v, format!("{i:02}.bin"), 5000, 1)).collect();
        struct Seen(std::sync::Mutex<Vec<String>>);
        impl Sink for Seen {
            fn scan(&self, p: &ScanProgress) {
                self.0.lock().unwrap().push(p.phase.clone());
            }
            fn job(&self, _p: &JobProgress) {}
            fn apply(&self, _p: &JobProgress) {}
        }
        let seen = Seen(Default::default());
        let lane = || vec![lanes::named("aside", 1)];
        let mut prog = ScanProgress { phase: "checksumming".into(), hash_total: 40, hash_bytes_total: 200_000, ..Default::default() };
        let mut n = 0;
        read_pass(&c, &seen, &v, files, true, lane(), &Arc::default(), &AtomicBool::new(false), &mut prog, &mut |_, _, _| {
            n += 1;
            if n == 5 {
                let t = Turn::ask(lanes::Kind::Copy, lane());
                assert!(t.take().is_err(), "the checksums still have it");
                std::thread::spawn(move || {
                    assert!(t.wait(&AtomicBool::new(false), &|| false, &mut |_| {}));
                    std::thread::sleep(Duration::from_millis(900));
                });
            }
            Ok(true)
        })
        .unwrap();
        assert!(n == 40 && prog.hash_done == 40 && prog.phase == "checksumming");
        let seen = seen.0.into_inner().unwrap();
        assert!(seen.iter().any(|p| p == "waiting"), "{seen:?}");
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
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
        let modes = [("quick, first", ScanMode::Quick), ("quick, nothing changed", ScanMode::Quick), ("staged, first", ScanMode::Staged), ("staged, nothing changed", ScanMode::Staged), ("deep, first", ScanMode::Deep), ("deep, nothing changed", ScanMode::Deep)];
        for (name, mode) in modes {
            let t = Instant::now();
            scan_location_mode(&db, &Quiet, "bench", &loc, mode, Arc::new(AtomicBool::new(false)));
            let c = db.conn().unwrap();
            let (sums, ends): (i64, i64) = c.query_row("SELECT COUNT(hash), COUNT(fingerprint) FROM files", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
            let likely = db::likely_duplicates(&c).unwrap();
            eprintln!("{name}: {:?}; {sums} checksums, {ends} ends, {} likely duplicates ({} MB)", t.elapsed(), likely.len(), likely.iter().map(|l| l.2).sum::<i64>() / 1_000_000);
        }
        // 3. the lookups on a record of 80,000 files over three vaults
        let c = db.conn().unwrap();
        c.execute_batch("DELETE FROM files; BEGIN").unwrap();
        for id in ["b1", "b2"] {
            db::insert_location(&c, &Location { id: id.into(), name: id.into(), kind: "vault".into(), root_path: id.into(), ..Default::default() }).unwrap();
        }
        for i in 0..80_000i64 {
            let id = ["bench", "b1", "b2"][(i % 3) as usize];
            let (rel, size) = (format!("f/{i}.bin"), 200_000 + i % 40_000);
            db::upsert_file(&c, id, &rel, size, 1, None, "s").unwrap();
            if i % 2 == 0 {
                db::save_sums(&c, id, &rel, size, 1, None, Some(&format!("{}", i % 30_000))).unwrap();
            }
        }
        c.execute_batch("COMMIT").unwrap();
        let t = Instant::now();
        let n = db::fingerprint_candidates(&c, "bench", WHOLE).unwrap().len();
        eprintln!("which files to look at, of 80,000: {n} in {:?}", t.elapsed());
        let t = Instant::now();
        let n = db::likely_duplicates(&c).unwrap().len();
        eprintln!("likely duplicates, of 80,000: {n} in {:?}", t.elapsed());
        drop(c);
        let _ = std::fs::remove_dir_all(&dbdir);
    }

    /// What one file costs the staged scan, part by part, on a sample of
    /// the files that share a size: `cargo test ends_bench -- --ignored
    /// --nocapture` with VB_BENCH_DIR set. Reads only.
    #[test]
    #[ignore]
    fn ends_bench() {
        let Some(dir) = std::env::var_os("VB_BENCH_DIR") else { return };
        let mut by_size: std::collections::HashMap<i64, Vec<Walked>> = Default::default();
        walk_files(&PathBuf::from(dir), &Excluder::new(&[]).unwrap(), &AtomicBool::new(false), |w| { by_size.entry(w.size).or_default().push(w); Ok(true) }).unwrap();
        let files: Vec<Walked> = by_size.into_values().filter(|g| g.len() > 1 && g[0].size > 0).flatten().collect();
        eprintln!("{} files share a size, {} of them over 128 KB", files.len(), files.iter().filter(|w| w.size > WHOLE).count());
        let n = 600.min(files.len() / 4);
        let step = (files.len() / (n * 4).max(1)).max(1);
        // Four samples that share no file, so none is warmed up by another.
        let sample = |k: usize| -> Arc<[Walked]> { files.iter().skip(k).step_by(step * 4).take(n).cloned().collect::<Vec<_>>().into() };
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0 / n as f64;
        let s = sample(0);
        let t = Instant::now();
        let placed = s.iter().filter(|w| disk_position(&w.path).is_some()).count();
        eprintln!("place on the disk: {:.2} ms a file ({placed} of {n} have one)", ms(t));
        let t = Instant::now();
        let open = s.iter().filter_map(|w| File::open(&w.path).ok()).count();
        eprintln!("open: {:.2} ms a file ({open} opened)", ms(t));
        for (k, threads) in [(1, 1), (2, 2), (3, 6)] {
            let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build().unwrap();
            let mut good = 0;
            let t = Instant::now();
            read_many(&pool, &sample(k), false, false, &Arc::default(), &Arc::default(), &Arc::new(AtomicI64::new(0)), &mut |e, _| { good += matches!(e, Some((_, Some(_)))) as i32; Ok(()) }).unwrap();
            eprintln!("open and read the ends, {threads} at a time: {:.2} ms a file ({good} read)", ms(t));
        }
    }

    /// Everything placed first and then read, against batches, on files
    /// that share no size (a staged scan has not opened those): VB_BENCH_DIR
    /// as above. Reads only.
    #[test]
    #[ignore]
    fn batch_bench() {
        let Some(dir) = std::env::var_os("VB_BENCH_DIR") else { return };
        let mut by_size: std::collections::HashMap<i64, Vec<Walked>> = Default::default();
        walk_files(&PathBuf::from(&dir), &Excluder::new(&[]).unwrap(), &AtomicBool::new(false), |w| { by_size.entry(w.size).or_default().push(w); Ok(true) }).unwrap();
        let mut files: Vec<Walked> = by_size.into_values().filter(|g| g.len() == 1 && g[0].size > 0).flatten().collect();
        files.sort_by(|a, b| a.rel.cmp(&b.rel));
        // Turn by turn, so neither way gets the easier part of the drive.
        let part = |k: usize| -> Vec<Walked> { files.chunks(BATCH).skip(k).step_by(2).take(3).flatten().cloned().collect() };
        let (old, new) = (part(0), part(1));
        eprintln!("{} files not opened before; {} the old way, {} the new way", files.len(), old.len(), new.len());
        let cancel = Arc::new(AtomicBool::new(false));
        let pool = rayon::ThreadPoolBuilder::new().num_threads(4).build().unwrap();
        let read = |files: Vec<Walked>| { read_many(&pool, &files.into(), false, true, &cancel, &Arc::default(), &Arc::new(AtomicI64::new(0)), &mut |_, _| Ok(())).unwrap() };
        let (n, t) = (old.len(), Instant::now());
        let mut at: Vec<(i64, Walked)> = old.into_iter().map(|w| (disk_position(&w.path).unwrap_or(0), w)).collect();
        at.sort_by_key(|(p, _)| *p);
        let silent = t.elapsed();
        read(at.into_iter().map(|(_, w)| w).collect());
        eprintln!("old: {:.2} ms a file; nothing to see for {:.1} s here", t.elapsed().as_secs_f64() * 1000.0 / n as f64, silent.as_secs_f64());
        let (n, t) = (new.len(), Instant::now());
        let mut silent = Duration::ZERO;
        for batch in new.chunks(BATCH) {
            let t = Instant::now();
            let batch = in_disk_order(&pool, batch.to_vec(), &cancel);
            silent = silent.max(t.elapsed());
            read(batch);
        }
        eprintln!("new: {:.2} ms a file; nothing to see for {:.1} s at most", t.elapsed().as_secs_f64() * 1000.0 / n as f64, silent.as_secs_f64());
    }

    /// More files than one batch: each result still lands on its own file.
    #[test]
    fn batches_keep_every_result_with_its_file() {
        let dir = std::env::temp_dir().join(format!("vault-backup-batch-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let v = vault("v", &dir.join("drive"));
        db::insert_location(&c, &v).unwrap();
        let n = 2 * BATCH + 50;
        for i in 0..n {
            std::fs::write(Path::new(&v.root_path).join(format!("{i}.txt")), format!("{i:08}")).unwrap();
        }
        scan_location_mode(&db, &NoSink, "scan", &v, ScanMode::Staged, Arc::new(AtomicBool::new(false)));
        for i in 0..n {
            let hash: Option<String> = c.query_row("SELECT hash FROM files WHERE rel_path = ?1", [format!("{i}.txt")], |r| r.get(0)).unwrap();
            assert_eq!(hash.as_deref(), Some(blake3::hash(format!("{i:08}").as_bytes()).to_hex().as_str()), "{i}.txt");
        }
        drop(c);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The scan of a drive that just connected removes the unfinished copies
    /// it finds, never one that is being written now.
    #[test]
    fn a_connected_drive_is_tidied_by_its_first_walk() {
        let dir = std::env::temp_dir().join(format!("vault-backup-tidy-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let v = vault("v", &dir.join("drive"));
        db::insert_location(&db.conn().unwrap(), &v).unwrap();
        let at = |rel: &str| Path::new(&v.root_path).join(rel);
        std::fs::create_dir_all(at("sub")).unwrap();
        for f in ["sub/old.jpg.vbtmp", "again.jpg.vbtmp", "kept.jpg"] {
            std::fs::write(at(f), b"x").unwrap();
        }
        let go = |connected| scan_tidying(&db, &NoSink, "scan", &v, ScanMode::Quick, connected, None, Arc::default(), Arc::default());
        go(None);
        assert!(at("sub/old.jpg.vbtmp").exists(), "an ordinary scan touches nothing");
        std::thread::sleep(Duration::from_millis(50));
        let connected = SystemTime::now();
        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(at("new.jpg.vbtmp"), b"half").unwrap(); // a copy started since
        std::fs::write(at("again.jpg.vbtmp"), b"half").unwrap(); // one writing over a leftover
        go(Some(connected));
        assert!(!at("sub/old.jpg.vbtmp").exists());
        assert!(at("new.jpg.vbtmp").exists() && at("again.jpg.vbtmp").exists() && at("kept.jpg").exists());
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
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

    fn vault(id: &str, root: &Path) -> Location {
        std::fs::create_dir_all(root).unwrap();
        Location { id: id.into(), name: id.to_uppercase(), kind: "vault".into(), root_path: root.to_string_lossy().into(), created_at: db::now(), online: true, ..Default::default() }
    }

    /// The staged scan opens only files that share a size, across vaults,
    /// and leaves one full read to do per likely duplicate.
    #[test]
    fn staged_scan_reads_only_what_sizes_cannot_settle() {
        let dir = std::env::temp_dir().join(format!("vault-backup-staged-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let (a, b) = (vault("a", &dir.join("a")), vault("b", &dir.join("b")));
        let mut big = vec![1u8; 300_000];
        let put = |l: &Location, rel: &str, bytes: &[u8]| std::fs::write(Path::new(&l.root_path).join(rel), bytes).unwrap();
        put(&a, "alone.bin", &vec![9u8; 250_000]);
        put(&a, "film.bin", &big);
        put(&b, "film copy.bin", &big);
        big[150_000] = 2; // only the middle differs
        put(&b, "film cut.bin", &big);
        big[0] = 3; // differs at the start
        put(&b, "film other.bin", &big);
        put(&a, "small.txt", b"same");
        put(&b, "small.txt", b"same");
        for l in [&a, &b] {
            db::insert_location(&c, l).unwrap();
        }
        let go = |l: &Location, mode| scan_location_mode(&db, &NoSink, "scan", l, mode, Arc::new(AtomicBool::new(false)));
        let row = |l: &str, rel: &str| c.query_row("SELECT hash IS NOT NULL, fingerprint IS NOT NULL FROM files WHERE location_id=?1 AND rel_path=?2", rusqlite::params![l, rel], |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?))).unwrap();
        // A first: nothing shares a size yet, so nothing is opened.
        go(&a, ScanMode::Staged);
        assert_eq!(row("a", "film.bin"), (false, false));
        go(&b, ScanMode::Staged);
        go(&a, ScanMode::Staged);
        assert_eq!(row("a", "alone.bin"), (false, false), "unique by size: never opened");
        assert_eq!(row("a", "film.bin"), (false, true));
        assert_eq!(row("b", "film other.bin"), (false, true));
        assert_eq!((row("a", "small.txt"), row("b", "small.txt")), ((true, false), (true, false)), "read whole: a checksum at once");
        let mut likely: Vec<String> = db::likely_duplicates(&c).unwrap().into_iter().map(|r| r.1).collect();
        likely.sort();
        assert_eq!(likely, ["film copy.bin", "film cut.bin", "film.bin"], "a match at both ends is only likely");
        // The full read tells the cut from the copy.
        let mut prog = ScanProgress::default();
        read_candidates(&c, &NoSink, &[a.clone(), b.clone()], &Arc::default(), &AtomicBool::new(false), &mut prog).unwrap();
        assert_eq!((prog.files, prog.bytes), (3, 900_000));
        assert!(db::likely_duplicates(&c).unwrap().is_empty());
        let hash = |l: &str, rel: &str| db::get_file(&c, l, rel).unwrap().unwrap().2.unwrap();
        assert_eq!(hash("a", "film.bin"), hash("b", "film copy.bin"));
        assert_ne!(hash("a", "film.bin"), hash("b", "film cut.bin"));
        // A quick scan opens nothing, whatever shares a size.
        put(&a, "film cut 2.bin", &big);
        go(&a, ScanMode::Quick);
        assert_eq!(row("a", "film cut 2.bin"), (false, false));
        drop(c);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What was read before a stop stays, and the next pass does the rest.
    #[test]
    fn an_interrupted_deep_scan_goes_on_where_it_stopped() {
        let dir = std::env::temp_dir().join(format!("vault-backup-resume-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let v = vault("v", &dir.join("v"));
        for i in 0..60u8 {
            std::fs::write(Path::new(&v.root_path).join(format!("f{i}.bin")), vec![i; 200_000]).unwrap();
        }
        db::insert_location(&c, &v).unwrap();
        let hashed = || c.query_row("SELECT COUNT(hash) FROM files", [], |r| r.get::<_, i64>(0)).unwrap();
        scan_location_mode(&db, &NoSink, "scan", &v, ScanMode::Quick, Arc::new(AtomicBool::new(false)));
        // Stopped (and, the second time, failing) after the tenth file.
        for fail in [false, true] {
            let before = hashed();
            let files: Vec<Walked> = db::files_index(&c, "v").unwrap().into_values().filter(|f| !f.hashed).map(|f| walked(&v, f.rel, f.size, f.mtime)).collect();
            let stop = Arc::new(AtomicBool::new(false));
            let mut n = 0;
            let r = read_pass(&c, &NoSink, &v, files, true, Vec::new(), &stop, &AtomicBool::new(false), &mut ScanProgress::default(), &mut |_, _, _| {
                n += 1;
                if n == 10 {
                    anyhow::ensure!(!fail, "the drive went away");
                    stop.store(true, Ordering::Relaxed);
                }
                Ok(true)
            });
            assert_eq!(r.unwrap_err().is::<Cancelled>(), !fail);
            let kept = hashed() - before;
            assert!((9..20).contains(&kept), "what was read is kept: {kept}");
        }
        let left = 60 - hashed();
        struct Total(std::sync::Mutex<i64>);
        impl Sink for Total {
            fn scan(&self, p: &ScanProgress) {
                if p.phase == "checksumming" {
                    *self.0.lock().unwrap() = p.hash_total;
                }
            }
            fn job(&self, _p: &JobProgress) {}
            fn apply(&self, _p: &JobProgress) {}
        }
        let total = Total(Default::default());
        scan_location_mode(&db, &total, "scan", &v, ScanMode::Deep, Arc::new(AtomicBool::new(false)));
        assert_eq!(*total.0.lock().unwrap(), left, "only the rest is read");
        assert_eq!(hashed(), 60);
        drop(c);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_knows_its_place_on_the_disk() {
        let f = std::env::temp_dir().join(format!("vault-backup-place-{}", uuid::Uuid::new_v4()));
        std::fs::write(&f, vec![5u8; 1 << 20]).unwrap();
        assert!(disk_position(&f).is_some_and(|p| p > 0), "no administrator rights needed");
        assert_eq!(disk_position(&f.with_extension("gone")), None);
        std::fs::remove_file(&f).unwrap();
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

    /// Several drives come at once, and each scan writes its list while the
    /// others write theirs: they wait for each other, none is turned away.
    #[test]
    fn a_scan_is_not_cut_off_by_another_writer() {
        let dir = std::env::temp_dir().join(format!("vault-backup-writers-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let locs: Vec<Location> = (0..4)
            .map(|k| {
                let root = dir.join(format!("drive{k}"));
                std::fs::create_dir_all(&root).unwrap();
                for i in 0..600 {
                    std::fs::write(root.join(format!("f{i}.txt")), b"x").unwrap();
                }
                let loc = Location { id: format!("v{k}"), name: format!("V{k}"), kind: "vault".into(), root_path: root.to_string_lossy().into(), created_at: db::now(), online: true, ..Default::default() };
                db::insert_location(&c, &loc).unwrap();
                loc
            })
            .collect();
        let over = AtomicBool::new(false);
        std::thread::scope(|s| {
            // The plan, the notices and the other lists.
            s.spawn(|| {
                let c = db.conn().unwrap();
                while !over.load(Ordering::Relaxed) {
                    c.execute("INSERT INTO settings(key, value) VALUES('test', '1') ON CONFLICT(key) DO UPDATE SET value = value + 1", []).unwrap();
                }
            });
            let scans: Vec<_> = locs.iter().map(|l| s.spawn(|| scan_location(&db, &NoSink, &l.id, l, false, Arc::new(AtomicBool::new(false))))).collect();
            for t in scans {
                t.join().unwrap();
            }
            over.store(true, Ordering::Relaxed);
        });
        let ended: Vec<(String, String, i64)> = c
            .prepare("SELECT s.location_id, s.status, (SELECT COUNT(*) FROM files f WHERE f.location_id = s.location_id) FROM scans s ORDER BY 1")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let want: Vec<(String, String, i64)> = locs.iter().map(|l| (l.id.clone(), "done".to_string(), 600)).collect();
        assert_eq!(ended, want);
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
