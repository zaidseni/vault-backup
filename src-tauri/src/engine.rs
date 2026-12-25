//! The copy engine (docs/DESIGN-v3-draft.md §4.5): one file at a time
//! through Windows' own kernel copy (`CopyFileExW`, unbuffered for large
//! files), the old file moved to the drive's trash before it is replaced,
//! BLAKE3 verification of both sides afterwards, and a small pool so many
//! small files copy in parallel while large ones go one at a time.
//!
//! Also the conflict policy shared by backups, manual jobs and the Files
//! page (§4.1): what to do when a file is already at the destination.

use crate::locations::TRASH_DIR;
use crate::scan::Cancelled;
use crate::twins;
use anyhow::{anyhow, bail, Result};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// FAT and exFAT store timestamps with 2 second granularity.
pub const MTIME_TOLERANCE: i64 = 2;

// ------------------------------------------------------------------ policy

/// What to do when a file is already at the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Ask the user (manual copies).
    Ask,
    /// Replace an older or different copy, leave a newer one and report it
    /// (the backup default).
    NewerWins,
    ReplaceAll,
    SkipExisting,
    /// Keep the existing file and write the new one as "name (2).ext".
    KeepBoth,
}

impl Policy {
    pub fn parse(s: &str) -> Policy {
        match s {
            "ask" => Policy::Ask,
            "replace_all" | "replace" => Policy::ReplaceAll,
            "skip_existing" | "skip" => Policy::SkipExisting,
            "keep_both" => Policy::KeepBoth,
            _ => Policy::NewerWins,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Policy::Ask => "ask",
            Policy::NewerWins => "newer_wins",
            Policy::ReplaceAll => "replace_all",
            Policy::SkipExisting => "skip_existing",
            Policy::KeepBoth => "keep_both",
        }
    }

    pub const ALL: [&'static str; 5] = ["ask", "newer_wins", "replace_all", "skip_existing", "keep_both"];
}

/// How the destination compares with the incoming file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    Missing,
    /// Same size and date (within tolerance): nothing to do.
    Same,
    /// Older, or different size with the same date.
    Older,
    Newer,
}

pub fn compare(src_size: i64, src_mtime: i64, dst: Option<(i64, i64)>) -> Existing {
    match dst {
        None => Existing::Missing,
        Some((size, mtime)) => {
            if mtime > src_mtime + MTIME_TOLERANCE {
                Existing::Newer
            } else if size != src_size || src_mtime > mtime + MTIME_TOLERANCE {
                Existing::Older
            } else {
                Existing::Same
            }
        }
    }
}

/// The decision for one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    Copy,
    Replace,
    Skip,
    /// Skipped because the destination is newer and the policy keeps it.
    Conflict,
    KeepBoth,
    /// The policy is Ask: the caller has to ask.
    Ask,
}

pub fn resolve(policy: Policy, existing: Existing) -> Resolution {
    match existing {
        Existing::Missing => Resolution::Copy,
        Existing::Same => Resolution::Skip,
        Existing::Older => match policy {
            Policy::Ask => Resolution::Ask,
            Policy::NewerWins | Policy::ReplaceAll => Resolution::Replace,
            Policy::SkipExisting => Resolution::Skip,
            Policy::KeepBoth => Resolution::KeepBoth,
        },
        Existing::Newer => match policy {
            Policy::Ask => Resolution::Ask,
            Policy::NewerWins => Resolution::Conflict,
            Policy::ReplaceAll => Resolution::Replace,
            Policy::SkipExisting => Resolution::Skip,
            Policy::KeepBoth => Resolution::KeepBoth,
        },
    }
}

/// "photo.jpg" -> "photo (2).jpg", then "(3)" and so on, whichever is free.
pub fn unique_name(dst: &Path) -> PathBuf {
    let stem = dst.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = dst.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for n in 2..10_000 {
        let candidate = dst.with_file_name(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dst.with_file_name(format!("{stem} ({}){ext}", uuid::Uuid::new_v4()))
}

// -------------------------------------------------------------- one file

/// What happens to a file that is already at the destination.
#[derive(Debug, Clone)]
pub enum OnExisting {
    /// Remove it (manual jobs outside a drive the app manages).
    Remove,
    /// Move it to the trash of `root` first (always undoable).
    Trash { root: PathBuf, stamp: String },
}

/// The last look before a file at the destination is touched, for a copy that
/// was approved for certain files: asked when the copy starts and again when
/// it has been read back. An error leaves the destination as it is.
#[derive(Clone)]
pub struct Check(pub Arc<dyn Fn() -> Result<()> + Send + Sync>);

impl std::fmt::Debug for Check {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Check")
    }
}

#[derive(Debug, Clone)]
pub struct CopyOptions {
    pub verify: bool,
    /// Files at least this large bypass the system cache.
    pub unbuffered_over: u64,
    /// The source's checksum from the catalog, when its size and date have
    /// not changed since the deep scan: saves reading the source twice.
    pub known_src_hash: Option<String>,
    pub on_existing: OnExisting,
    pub check: Option<Check>,
}

impl Default for CopyOptions {
    fn default() -> Self {
        CopyOptions { verify: true, unbuffered_over: 1 << 30, known_src_hash: None, on_existing: OnExisting::Remove, check: None }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Copied {
    pub hash: Option<String>,
    /// A file was at the destination and went to the trash (or away).
    pub replaced: bool,
}

/// Why a file is left alone when its name leads to its twin.
pub const OPENS_ANOTHER: &str = "Windows opens another file under this name, one that differs only in capitals; rename that one first";

/// Move a file under `root` into the dated trash folder on the same drive,
/// keeping its relative path so it can be found again. Nothing already in
/// the trash is ever overwritten: a second version of the same path in the
/// same batch gets a "(2)" name. Refused when Windows would move another
/// file than the one named (see `twins.rs`).
pub fn move_to_trash(root: &Path, rel: &str, stamp: &str) -> std::io::Result<()> {
    trash_file(root, rel, stamp).map(|_| ())
}

/// `move_to_trash` that tells where the file is now, so that a step that
/// fails afterwards can put it back.
pub fn trash_file(root: &Path, rel: &str, stamp: &str) -> std::io::Result<PathBuf> {
    if twins::opens_another(&root.join(rel)) {
        return Err(std::io::Error::other(OPENS_ANOTHER));
    }
    let mut target = root.join(TRASH_DIR).join(stamp).join(rel);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    if target.exists() {
        target = unique_name(&target);
    }
    fs::rename(root.join(rel), &target)?;
    Ok(target)
}

/// Rename that never replaces a file which is there already (`fs::rename`
/// does, without a word).
#[cfg(windows)]
pub fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let (from, to) = (wide_verbatim(from), wide_verbatim(to));
    // SAFETY: both strings are NUL-terminated and live for the call.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

/// Do two paths lead to one file on the disk (a drive registered inside
/// another, capitals that only Windows treats as equal, a trailing dot)?
pub fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// Remove a file even when it is marked read-only (Windows refuses a plain
/// delete of a read-only file).
pub fn remove_file_force(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            if let Ok(md) = fs::metadata(path) {
                if md.permissions().readonly() {
                    let mut p = md.permissions();
                    #[allow(clippy::permissions_set_readonly_false)]
                    p.set_readonly(false);
                    fs::set_permissions(path, p)?;
                    return fs::remove_file(path);
                }
            }
            Err(e)
        }
        Err(e) => Err(e),
    }
}

/// Free bytes on the volume holding `path`, when Windows can tell.
#[cfg(windows)]
pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let mut dir = path.to_path_buf();
    while !dir.is_dir() {
        dir = dir.parent()?.to_path_buf();
    }
    let w: Vec<u16> = dir.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut free: u64 = 0;
    // SAFETY: the string is NUL-terminated and the out-pointers are valid for the call.
    let ok = unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) };
    (ok != 0).then_some(avail)
}

#[cfg(not(windows))]
pub fn free_space(_path: &Path) -> Option<u64> {
    None
}

/// Refuse a batch that cannot fit: the copies would fail one by one and
/// leave the destination half written.
pub fn check_free_space(dest: &Path, needed: u64) -> Result<()> {
    if let Some(free) = free_space(dest) {
        // Keep a small margin for folder entries and the trash.
        let margin = 64u64 << 20;
        if needed + margin > free {
            bail!(
                "Not enough free space on {}: {} needed, {} free",
                crate::files::drive_root(dest).display(),
                human(needed),
                human(free)
            );
        }
    }
    Ok(())
}

fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// Copy `src` to `dst` through a `.vbtmp` file next to it, preserving the
/// modified time, then verify. `on_progress` receives bytes as they move.
pub fn copy_file(
    src: &Path,
    dst: &Path,
    mtime: i64,
    opts: &CopyOptions,
    cancel: &AtomicBool,
    pause: &AtomicBool,
    mut on_progress: impl FnMut(i64),
) -> Result<Copied> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    // A name of its own: two copies to one place never write into each other.
    let tmp = dst.with_file_name(format!("{}.vbtmp", uuid::Uuid::new_v4().simple()));
    if same_file(src, dst) {
        bail!("the source and the destination are the same file");
    }
    let check = || opts.check.as_ref().map_or(Ok(()), |c| (c.0)());
    check()?;
    // A folder in the way is never swept aside: that is the user's call.
    if dst.is_dir() {
        bail!("a folder with this name is in the way at {}", dst.display());
    }
    if twins::opens_another(src) {
        bail!(OPENS_ANOTHER);
    }
    // With the old file gone, the new one could land on its twin.
    if dst.exists() && twins::has_twin(dst) {
        bail!("another file at the destination has this name in other capitals; neither is replaced");
    }
    let src_md = fs::metadata(src)?;
    let size = src_md.len();
    let read_only = src_md.permissions().readonly();
    // Everything below removes the temp file on failure, so a half copy
    // never survives and the destination is untouched until the very end.
    let fail = |e: anyhow::Error| {
        let _ = remove_file_force(&tmp);
        Err(e)
    };
    if let Err(e) = raw_copy(src, &tmp, size >= opts.unbuffered_over, cancel, pause, &mut on_progress) {
        return fail(e);
    }
    // Windows copies the read-only attribute along; clear it on the temp
    // file so the timestamp, flush and rename below work, and put it back
    // on the finished file.
    if read_only {
        if let Err(e) = set_readonly(&tmp, false) {
            return fail(e.into());
        }
    }
    // Guard 1: every byte arrived.
    match fs::metadata(&tmp) {
        Ok(md) if md.len() == size => {}
        Ok(md) => return fail(anyhow!("size mismatch after copy: {} of {} bytes arrived", md.len(), size)),
        Err(e) => return fail(e.into()),
    }
    // Guard 2: the bytes are on the disk, not only in the write cache, before
    // the old file is moved away (matters for drives that get unplugged).
    if let Err(e) = fs::File::options().write(true).open(&tmp).and_then(|f| f.sync_all()) {
        return fail(anyhow!("could not flush the copy to disk: {e}"));
    }
    if let Err(e) = set_mtime(&tmp, mtime) {
        return fail(e.into());
    }
    // Guard 3: the content matches, checked before anything at the
    // destination is touched.
    let hash = if opts.verify {
        let dst_hash = match hash_path_cancellable(&tmp, cancel, pause) {
            Ok(h) => h,
            Err(e) => return fail(e),
        };
        let src_hash = match &opts.known_src_hash {
            Some(h) => h.clone(),
            None => match hash_path_cancellable(src, cancel, pause) {
                Ok(h) => h,
                Err(e) => return fail(e),
            },
        };
        if src_hash != dst_hash {
            return fail(anyhow!("checksum mismatch after copy (the bad copy was removed, the destination is untouched)"));
        }
        Some(dst_hash)
    } else {
        None
    };
    if let Err(e) = check() {
        return fail(e);
    }
    let mut replaced = false;
    let mut aside: Option<PathBuf> = None;
    if dst.exists() {
        let moved = match &opts.on_existing {
            OnExisting::Remove => remove_file_force(dst).map(|_| None).map_err(anyhow::Error::from),
            OnExisting::Trash { root, stamp } => match dst.strip_prefix(root) {
                Ok(rel) => trash_file(root, &rel.to_string_lossy().replace('\\', "/"), stamp).map(Some).map_err(anyhow::Error::from),
                // Never fall back to deleting: refuse instead.
                Err(_) => Err(anyhow!("{} is not under the trash root {}; refusing to replace it", dst.display(), root.display())),
            },
        };
        match moved {
            Ok(to) => aside = to,
            Err(e) => return fail(anyhow!("could not move the existing file out of the way: {e}")),
        }
        replaced = true;
    }
    if let Err(e) = rename_new(&tmp, dst) {
        // The old file goes back where it was.
        if let Some(old) = aside {
            let _ = rename_new(&old, dst);
        }
        return fail(e.into());
    }
    if read_only {
        let _ = set_readonly(dst, true);
    }
    Ok(Copied { hash, replaced })
}

fn set_readonly(path: &Path, on: bool) -> std::io::Result<()> {
    let mut p = fs::metadata(path)?.permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    p.set_readonly(on);
    fs::set_permissions(path, p)
}

/// Set the modified time through an attributes-only handle, which works on
/// read-only files too.
#[cfg(windows)]
fn set_mtime(path: &Path, mtime: i64) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    let modified = std::time::UNIX_EPOCH + Duration::from_secs(mtime.max(0) as u64);
    fs::File::options().access_mode(FILE_WRITE_ATTRIBUTES).open(path)?.set_modified(modified)
}

#[cfg(not(windows))]
fn set_mtime(path: &Path, mtime: i64) -> std::io::Result<()> {
    let modified = std::time::UNIX_EPOCH + Duration::from_secs(mtime.max(0) as u64);
    fs::File::options().write(true).open(path)?.set_modified(modified)
}

/// BLAKE3 of a whole file, read in chunks so Stop and Pause work during the
/// verification of a large file.
pub fn hash_path_cancellable(path: &Path, cancel: &AtomicBool, pause: &AtomicBool) -> Result<String> {
    use std::io::Read;
    let mut f = fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 8 << 20];
    loop {
        while pause.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update_rayon(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// BLAKE3 of a whole file, memory-mapped and hashed on several threads
/// when it is large.
pub fn hash_path(path: &Path) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update_mmap_rayon(path)?;
    Ok(hasher.finalize().to_hex().to_string())
}

#[cfg(windows)]
fn raw_copy(src: &Path, tmp: &Path, unbuffered: bool, cancel: &AtomicBool, pause: &AtomicBool, on_progress: &mut dyn FnMut(i64)) -> Result<()> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_REQUEST_ABORTED};
    use windows_sys::Win32::Storage::FileSystem::CopyFileExW;
    // The flag and callback results live with the legacy declarations.
    const COPY_FILE_NO_BUFFERING: u32 = 0x0000_1000;
    const PROGRESS_CONTINUE: u32 = 0;
    const PROGRESS_CANCEL: u32 = 1;

    struct Ctx<'a> {
        last: i64,
        cancel: &'a AtomicBool,
        pause: &'a AtomicBool,
        on_progress: &'a mut dyn FnMut(i64),
    }

    unsafe extern "system" fn progress(
        _total: i64,
        transferred: i64,
        _stream_size: i64,
        _stream_transferred: i64,
        _stream: u32,
        _reason: u32,
        _hsrc: windows_sys::Win32::Foundation::HANDLE,
        _hdst: windows_sys::Win32::Foundation::HANDLE,
        data: *const c_void,
    ) -> u32 {
        let ctx = unsafe { &mut *(data as *mut Ctx) };
        let delta = transferred - ctx.last;
        ctx.last = transferred;
        if delta > 0 {
            (ctx.on_progress)(delta);
        }
        while ctx.pause.load(Ordering::Relaxed) && !ctx.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if ctx.cancel.load(Ordering::Relaxed) {
            PROGRESS_CANCEL
        } else {
            PROGRESS_CONTINUE
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled.into());
    }
    let src_w = wide_verbatim(src);
    let tmp_w = wide_verbatim(tmp);
    let mut ctx = Ctx { last: 0, cancel, pause, on_progress };
    let mut cancel_flag: windows_sys::Win32::Foundation::BOOL = 0;
    let flags = if unbuffered { COPY_FILE_NO_BUFFERING } else { 0 };
    let ok = unsafe {
        CopyFileExW(src_w.as_ptr(), tmp_w.as_ptr(), Some(progress), &mut ctx as *mut Ctx as *const c_void, &mut cancel_flag, flags)
    };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_REQUEST_ABORTED || cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        return Err(std::io::Error::from_raw_os_error(code as i32).into());
    }
    Ok(())
}

/// `\\?\C:\...` form, so paths longer than 260 characters work in raw calls.
#[cfg(windows)]
fn wide_verbatim(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy().to_string();
    let v = if s.starts_with("\\\\?\\") {
        s
    } else if let Some(rest) = s.strip_prefix("\\\\") {
        format!("\\\\?\\UNC\\{rest}")
    } else {
        format!("\\\\?\\{s}")
    };
    std::ffi::OsStr::new(&v).encode_wide().chain(std::iter::once(0)).collect()
}

#[cfg(not(windows))]
fn raw_copy(src: &Path, tmp: &Path, _unbuffered: bool, cancel: &AtomicBool, pause: &AtomicBool, on_progress: &mut dyn FnMut(i64)) -> Result<()> {
    use std::io::{Read, Write};
    let mut input = fs::File::open(src)?;
    let mut out = fs::File::create(tmp)?;
    let mut buf = vec![0u8; 4 << 20];
    loop {
        while pause.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        on_progress(n as i64);
    }
    out.flush()?;
    Ok(())
}

// ------------------------------------------------------------- many files

#[derive(Debug, Clone)]
pub struct EngineOptions {
    pub verify: bool,
    /// Workers for small files.
    pub parallel: usize,
    pub unbuffered_over: u64,
    /// Files at least this large copy one at a time.
    pub big_file: u64,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions { verify: true, parallel: 4, unbuffered_over: 1 << 30, big_file: 64 << 20 }
    }
}

pub struct CopyTask<T> {
    pub tag: T,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub size: i64,
    pub mtime: i64,
    pub known_hash: Option<String>,
    pub on_existing: OnExisting,
    pub check: Option<Check>,
}

pub struct CopyOutcome<T> {
    pub tag: T,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub size: i64,
    pub mtime: i64,
    pub result: Result<Copied>,
}

/// Copy every task, small files on `parallel` workers and large files one
/// at a time. `on_event` runs on the calling thread: `Some(outcome)` as each
/// file finishes, `None` about three times a second so progress can be
/// shown; `bytes_done` grows as bytes move.
pub fn run_copies<T: Send>(
    tasks: Vec<CopyTask<T>>,
    opts: &EngineOptions,
    cancel: &AtomicBool,
    pause: &AtomicBool,
    bytes_done: &AtomicI64,
    mut on_event: impl FnMut(Option<CopyOutcome<T>>),
) {
    if tasks.is_empty() {
        return;
    }
    let workers = opts.parallel.clamp(1, 16).min(tasks.len());
    let queue: Mutex<VecDeque<CopyTask<T>>> = Mutex::new(tasks.into_iter().collect());
    let big = Mutex::new(());
    let (tx, rx) = mpsc::channel::<CopyOutcome<T>>();
    std::thread::scope(|s| {
        for _ in 0..workers {
            let tx = tx.clone();
            let queue = &queue;
            let big = &big;
            s.spawn(move || loop {
                let Some(task) = queue.lock().ok().and_then(|mut q| q.pop_front()) else { break };
                if cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(CopyOutcome { tag: task.tag, src: task.src, dst: task.dst, size: task.size, mtime: task.mtime, result: Err(Cancelled.into()) });
                    continue;
                }
                let _guard = if task.size as u64 >= opts.big_file { big.lock().ok() } else { None };
                let copy_opts = CopyOptions {
                    verify: opts.verify,
                    unbuffered_over: opts.unbuffered_over,
                    known_src_hash: task.known_hash.clone(),
                    on_existing: task.on_existing.clone(),
                    check: task.check.clone(),
                };
                let result = copy_file(&task.src, &task.dst, task.mtime, &copy_opts, cancel, pause, |n| {
                    bytes_done.fetch_add(n, Ordering::Relaxed);
                });
                if tx.send(CopyOutcome { tag: task.tag, src: task.src, dst: task.dst, size: task.size, mtime: task.mtime, result }).is_err() {
                    break;
                }
            });
        }
        drop(tx);
        loop {
            match rx.recv_timeout(Duration::from_millis(300)) {
                Ok(outcome) => on_event(Some(outcome)),
                Err(mpsc::RecvTimeoutError::Timeout) => on_event(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::mtime_secs;

    fn tmp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vault-backup-engine-{name}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&d).unwrap();
        d
    }
    fn flags() -> (AtomicBool, AtomicBool) {
        (AtomicBool::new(false), AtomicBool::new(false))
    }

    /// Deeply nested folders push paths past Windows' classic 260-character
    /// limit; the engine must copy there all the same (std opens long paths
    /// in their \\?\ form, the raw copy does so explicitly).
    #[test]
    fn copies_to_paths_longer_than_260_characters() {
        let dir = std::env::temp_dir().join(format!("vault-backup-long-{}", uuid::Uuid::new_v4()));
        let src = dir.join("src.bin");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&src, vec![7u8; 70_000]).unwrap();
        let mut deep = dir.join("out");
        for i in 0..12 {
            deep = deep.join(format!("a-rather-long-folder-name-number-{i:02}"));
        }
        let dst = deep.join("the-file-with-a-long-name-at-the-end.bin");
        assert!(dst.to_string_lossy().len() > 300, "{}", dst.display());
        let opts = CopyOptions { verify: true, ..Default::default() };
        let out = copy_file(&src, &dst, 1_700_000_000, &opts, &AtomicBool::new(false), &AtomicBool::new(false), |_| {}).unwrap();
        assert!(out.hash.is_some(), "verified");
        assert_eq!(fs::metadata(&dst).unwrap().len(), 70_000);
        assert!(!deep.join("the-file-with-a-long-name-at-the-end.bin.vbtmp").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn copy_preserves_mtime_verifies_and_trashes_the_old_file() {
        let dir = tmp_dir("copy");
        let root = dir.join("vault");
        let src = dir.join("a.txt");
        fs::write(&src, b"hello vault").unwrap();
        let dst = root.join("Documents").join("a.txt");
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(&dst, b"old version").unwrap();
        let (cancel, pause) = flags();
        let mut streamed = 0i64;
        let opts = CopyOptions { on_existing: OnExisting::Trash { root: root.clone(), stamp: "s1".into() }, ..Default::default() };
        let out = copy_file(&src, &dst, 1_600_000_000, &opts, &cancel, &pause, |n| streamed += n).unwrap();
        assert!(out.replaced);
        assert_eq!(streamed, 11);
        assert_eq!(fs::read(&dst).unwrap(), b"hello vault");
        assert_eq!(mtime_secs(&fs::metadata(&dst).unwrap()), 1_600_000_000);
        assert_eq!(fs::read(root.join(TRASH_DIR).join("s1").join("Documents/a.txt")).unwrap(), b"old version");
        assert!(!root.join("Documents/a.txt.vbtmp").exists());
        assert_eq!(out.hash.as_deref(), Some(hash_path(&src).unwrap().as_str()));
        assert_eq!(out.hash.as_deref(), Some(crate::scan::hash_file(&src).unwrap().as_str()), "same BLAKE3 as the scanner");

        // A wrong known hash is caught and the destination left as it was.
        let opts2 = CopyOptions { known_src_hash: Some("00".repeat(32)), on_existing: OnExisting::Remove, ..Default::default() };
        let err = copy_file(&src, &dst, 1_600_000_000, &opts2, &cancel, &pause, |_| {}).unwrap_err();
        assert!(err.to_string().contains("checksum mismatch"), "{err}");
        assert_eq!(fs::read(&dst).unwrap(), b"hello vault");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn read_only_source_copies_and_nothing_in_the_trash_is_overwritten() {
        let dir = tmp_dir("readonly");
        let root = dir.join("vault");
        let src = dir.join("ro.txt");
        fs::write(&src, b"read only content").unwrap();
        let mut p = fs::metadata(&src).unwrap().permissions();
        p.set_readonly(true);
        fs::set_permissions(&src, p).unwrap();
        let dst = root.join("Documents").join("ro.txt");
        let (cancel, pause) = flags();
        let opts = CopyOptions { on_existing: OnExisting::Trash { root: root.clone(), stamp: "s1".into() }, ..Default::default() };
        let out = copy_file(&src, &dst, 1_600_000_000, &opts, &cancel, &pause, |_| {}).unwrap();
        assert!(!out.replaced);
        assert_eq!(fs::read(&dst).unwrap(), b"read only content");
        assert!(fs::metadata(&dst).unwrap().permissions().readonly(), "the read-only flag travels with the file");
        assert_eq!(mtime_secs(&fs::metadata(&dst).unwrap()), 1_600_000_000);

        // Replacing it twice in the same batch keeps both old versions.
        let src2 = dir.join("v2.txt");
        fs::write(&src2, b"version two").unwrap();
        copy_file(&src2, &dst, 1_600_000_100, &opts, &cancel, &pause, |_| {}).unwrap();
        let src3 = dir.join("v3.txt");
        fs::write(&src3, b"version three").unwrap();
        copy_file(&src3, &dst, 1_600_000_200, &opts, &cancel, &pause, |_| {}).unwrap();
        let trash = root.join(TRASH_DIR).join("s1").join("Documents");
        assert_eq!(fs::read(trash.join("ro.txt")).unwrap(), b"read only content");
        assert_eq!(fs::read(trash.join("ro (2).txt")).unwrap(), b"version two");
        assert_eq!(fs::read(&dst).unwrap(), b"version three");

        // A folder in the way is refused, not swept into the trash.
        let dir_in_way = root.join("Documents").join("folder.txt");
        fs::create_dir_all(&dir_in_way).unwrap();
        let err = copy_file(&src3, &dir_in_way, 0, &opts, &cancel, &pause, |_| {}).unwrap_err();
        assert!(err.to_string().contains("folder"), "{err}");
        assert!(dir_in_way.is_dir());

        // A destination outside the trash root is refused rather than deleted.
        let outside = dir.join("elsewhere").join("x.txt");
        fs::create_dir_all(outside.parent().unwrap()).unwrap();
        fs::write(&outside, b"keep me").unwrap();
        let err = copy_file(&src3, &outside, 0, &opts, &cancel, &pause, |_| {}).unwrap_err();
        assert!(err.to_string().contains("refusing"), "{err}");
        assert_eq!(fs::read(&outside).unwrap(), b"keep me");

        // The read-only original can still be removed by a move.
        remove_file_force(&src).unwrap();
        assert!(!src.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancelled_copy_leaves_no_temp_file() {
        let dir = tmp_dir("cancel");
        let src = dir.join("a.bin");
        fs::write(&src, vec![7u8; 1024]).unwrap();
        let dst = dir.join("out").join("a.bin");
        let cancel = AtomicBool::new(true);
        let err = copy_file(&src, &dst, 0, &CopyOptions::default(), &cancel, &AtomicBool::new(false), |_| {}).unwrap_err();
        assert!(err.is::<Cancelled>(), "{err}");
        assert!(!dst.exists());
        assert!(!dir.join("out").join("a.bin.vbtmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn policy_resolution_and_unique_names() {
        let t = 1_700_000_000;
        assert_eq!(compare(10, t, None), Existing::Missing);
        assert_eq!(compare(10, t, Some((10, t + 1))), Existing::Same);
        assert_eq!(compare(10, t, Some((9, t))), Existing::Older);
        assert_eq!(compare(10, t, Some((10, t - 60))), Existing::Older);
        assert_eq!(compare(10, t, Some((10, t + 60))), Existing::Newer);
        assert_eq!(resolve(Policy::NewerWins, Existing::Newer), Resolution::Conflict);
        assert_eq!(resolve(Policy::NewerWins, Existing::Older), Resolution::Replace);
        assert_eq!(resolve(Policy::ReplaceAll, Existing::Newer), Resolution::Replace);
        assert_eq!(resolve(Policy::ReplaceAll, Existing::Same), Resolution::Skip);
        assert_eq!(resolve(Policy::SkipExisting, Existing::Older), Resolution::Skip);
        assert_eq!(resolve(Policy::KeepBoth, Existing::Newer), Resolution::KeepBoth);
        assert_eq!(resolve(Policy::Ask, Existing::Older), Resolution::Ask);
        assert_eq!(resolve(Policy::Ask, Existing::Missing), Resolution::Copy);
        assert_eq!(Policy::parse("keep_both"), Policy::KeepBoth);
        assert_eq!(Policy::parse("anything"), Policy::NewerWins);

        let dir = tmp_dir("names");
        let p = dir.join("photo.jpg");
        fs::write(&p, b"1").unwrap();
        assert_eq!(unique_name(&p), dir.join("photo (2).jpg"));
        fs::write(dir.join("photo (2).jpg"), b"2").unwrap();
        assert_eq!(unique_name(&p), dir.join("photo (3).jpg"));
        assert_eq!(unique_name(&dir.join("noext")), dir.join("noext (2)"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn many_files_copy_in_parallel_with_one_big_at_a_time() {
        let dir = tmp_dir("many");
        let mut tasks = Vec::new();
        for i in 0..40 {
            let src = dir.join(format!("s{i}.bin"));
            let size = if i % 10 == 0 { 300_000 } else { 1_000 + i };
            fs::write(&src, vec![i as u8; size]).unwrap();
            tasks.push(CopyTask { tag: i, src, dst: dir.join("out").join(format!("d{i}.bin")), size: size as i64, mtime: 1_700_000_000, known_hash: None, on_existing: OnExisting::Remove, check: None });
        }
        let opts = EngineOptions { parallel: 4, big_file: 100_000, ..Default::default() };
        let (cancel, pause) = flags();
        let bytes = AtomicI64::new(0);
        let mut done = 0;
        let mut ticks = 0;
        run_copies(tasks, &opts, &cancel, &pause, &bytes, |ev| match ev {
            Some(o) => {
                o.result.unwrap();
                done += 1;
            }
            None => ticks += 1,
        });
        assert_eq!(done, 40);
        let _ = ticks;
        let expected: i64 = (0..40).map(|i| if i % 10 == 0 { 300_000 } else { 1_000 + i }).sum();
        assert_eq!(bytes.load(Ordering::Relaxed), expected);
        for i in 0..40 {
            assert!(dir.join("out").join(format!("d{i}.bin")).exists());
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
