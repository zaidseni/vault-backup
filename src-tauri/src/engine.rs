//! The copy engine (docs/DESIGN-v3-draft.md §4.5): one file at a time
//! through Windows' own kernel copy (`CopyFileExW`, unbuffered for large
//! files), the old file moved to the drive's trash before it is replaced,
//! BLAKE3 verification of both sides afterwards, and a small pool so many
//! small files copy in parallel while large ones go one at a time.
//!
//! Also the conflict policy shared by backups, manual jobs and the Files
//! page (§4.1): what to do when a file is already at the destination.

use crate::lanes::{self, Turn};
use crate::locations::TRASH_DIR;
use crate::meter::{Hold, Meter};
use crate::scan::Cancelled;
use crate::twins;
use anyhow::{anyhow, bail, Result};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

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

/// "photo.jpg" -> "photo (2).jpg", then "(3)" and so on, whichever is free
/// on the disk and not `taken` by a file that is still to be copied.
pub fn unique_name(dst: &Path, taken: &dyn Fn(&Path) -> bool) -> PathBuf {
    let stem = dst.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let ext = dst.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for n in 2..10_000 {
        let candidate = dst.with_file_name(format!("{stem} ({n}){ext}"));
        if !candidate.exists() && !taken(&candidate) {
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

/// The destination is still what it was when the copy was decided on: `was`
/// (size and date), or nothing. Copies wait in line, and what another one
/// has put there meanwhile is not swept aside.
pub fn as_decided(dst: PathBuf, was: Option<(i64, i64)>) -> Check {
    Check(Arc::new(move || match fs::metadata(&dst) {
        Ok(md) if was == Some((md.len() as i64, crate::scan::mtime_secs(&md))) => Ok(()),
        Ok(_) => bail!("a file appeared or changed at the destination while the copy was waiting; it was left as it is"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }))
}

/// Is the copy in its place, whole, and written out to the disk? Asked right
/// before an original goes: a rename may still be on its way when a drive is
/// pulled.
pub fn landed(dst: &Path, size: i64, mtime: i64) -> Result<()> {
    let md = fs::metadata(dst)?;
    if !md.is_file() || md.len() as i64 != size || (crate::scan::mtime_secs(&md) - mtime).abs() > MTIME_TOLERANCE {
        bail!("the copy is not there as it was made");
    }
    let read_only = md.permissions().readonly();
    if read_only {
        set_readonly(dst, false)?;
    }
    let flushed = fs::File::options().write(true).open(dst).and_then(|f| f.sync_all());
    if read_only {
        set_readonly(dst, true)?;
    }
    flushed.map_err(|e| anyhow!("the copy could not be written out to the disk: {e}"))
}

/// The end of a move: the original goes for good, once its copy is surely
/// there, on the drives it was made on, and only as the file that was copied.
pub fn remove_moved(src: &Path, dst: &Path, size: i64, mtime: i64, places: &Places) -> Result<()> {
    let here = || places.gone([src, dst]).map_or(Ok(()), |r| Err(DriveGone(r.display().to_string())));
    here()?;
    landed(dst, size, mtime)?;
    let md = fs::metadata(src)?;
    if md.len() as i64 != size || crate::scan::mtime_secs(&md) != mtime {
        bail!("it changed after it was copied");
    }
    here()?;
    Ok(remove_file_force(src)?)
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
    /// The unfinished copy's name, when it may be tried again.
    pub tmp: Option<PathBuf>,
}

/// From here on a verified copy is read once, past the cache.
const READ_ONCE: u64 = 64 << 20;

impl Default for CopyOptions {
    fn default() -> Self {
        CopyOptions { verify: true, unbuffered_over: 1 << 30, known_src_hash: None, on_existing: OnExisting::Remove, check: None, tmp: None }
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
        target = unique_name(&target, &|_| false);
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

fn tmp_for(dst: &Path) -> PathBuf {
    dst.with_file_name(format!("{}.vbtmp", uuid::Uuid::new_v4().simple()))
}

/// Bytes that went by: written to the copy, or read back from it.
#[derive(Debug, Clone, Copy)]
pub enum Moved {
    Copied(i64),
    Checked(i64),
}

#[cfg(test)]
pub fn copy_file(src: &Path, dst: &Path, mtime: i64, opts: &CopyOptions, cancel: &AtomicBool, pause: &AtomicBool, mut on_progress: impl FnMut(i64)) -> Result<Copied> {
    copy_telling(src, dst, mtime, opts, cancel, pause, &mut |m| {
        if let Moved::Copied(n) = m {
            on_progress(n)
        }
    })
}

/// Copy `src` to `dst` through a `.vbtmp` file next to it, preserving the
/// modified time, then verify. `tell` receives bytes as they move.
fn copy_telling(
    src: &Path,
    dst: &Path,
    mtime: i64,
    opts: &CopyOptions,
    cancel: &AtomicBool,
    pause: &AtomicBool,
    tell: &mut dyn FnMut(Moved),
) -> Result<Copied> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    // A name of its own: two copies to one place never write into each other.
    let tmp = opts.tmp.clone().unwrap_or_else(|| tmp_for(dst));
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
    // Large files are read once: their checksum is taken on the way. Small
    // ones go through Windows, and reading them again comes from memory.
    let mut on_the_way = None;
    let copied = if opts.verify && size >= opts.unbuffered_over.min(READ_ONCE) && crate::stream::is_plain(src, &src_md) {
        crate::stream::copy(src, &tmp, &src_md, cancel, pause, &mut |n| tell(Moved::Copied(n))).map(|h| on_the_way = h)
    } else {
        raw_copy(src, &tmp, size >= opts.unbuffered_over, cancel, pause, &mut |n| tell(Moved::Copied(n)))
    };
    if let Err(e) = copied {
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
        // From the disk itself, not from what Windows still has in memory.
        let dst_hash = match crate::stream::hash_from_disk(&tmp, cancel, pause, &mut |n| tell(Moved::Checked(n))) {
            Ok(h) => h,
            Err(e) => return fail(e),
        };
        let read = on_the_way.is_some();
        let src_hash = match on_the_way.or_else(|| opts.known_src_hash.clone()) {
            Some(h) => h,
            None => match hash_path_cancellable(src, cancel, pause) {
                Ok(h) => h,
                Err(e) => return fail(e),
            },
        };
        // What was just read has to agree with the record as well.
        let as_recorded = !read || opts.known_src_hash.as_ref().is_none_or(|h| *h == src_hash);
        if src_hash != dst_hash || !as_recorded {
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
    hash_path_telling(path, cancel, pause, &mut |_| {})
}

/// `hash_path_cancellable` that also says how many bytes went by.
pub fn hash_path_telling(path: &Path, cancel: &AtomicBool, pause: &AtomicBool, tell: &mut dyn FnMut(i64)) -> Result<String> {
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
        tell(n as i64);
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
pub fn wide_verbatim(path: &Path) -> Vec<u16> {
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
    /// What the owner sees while it is copied.
    pub name: String,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub size: i64,
    pub mtime: i64,
    pub known_hash: Option<String>,
    pub on_existing: OnExisting,
    pub check: Option<Check>,
    /// Read back whatever the settings say: something is erased for it.
    pub sure: bool,
}

pub struct CopyOutcome<T> {
    pub tag: T,
    pub src: PathBuf,
    pub dst: PathBuf,
    pub size: i64,
    pub mtime: i64,
    pub result: Result<Copied>,
}

/// A drive was pulled, or stopped answering, and did not come back in time.
#[derive(Debug)]
pub struct DriveGone(pub String);
impl std::fmt::Display for DriveGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} went away", self.0)
    }
}
impl std::error::Error for DriveGone {}

/// A spinning disk reads files from here on one at a time: long enough to be
/// worth its own turn (the scanner uses the same measure).
const BIG_ON_SPINNING: u64 = 8 << 20;
/// How long a copy waits for a drive that went away. Not for ever: work left
/// running overnight has to come to an end.
const COMES_BACK: Duration = Duration::from_secs(30 * 60);
/// Nothing moved for this long: worth telling.
const QUIET: Duration = Duration::from_secs(20);

#[cfg(not(test))]
fn drive_of(p: &Path) -> PathBuf {
    crate::files::drive_root(p)
}
/// In tests a folder called `pulled-…` plays a drive that can go away.
#[cfg(test)]
fn drive_of(p: &Path) -> PathBuf {
    p.ancestors().find(|a| a.file_name().is_some_and(|n| n.to_string_lossy().starts_with("pulled-"))).map_or_else(|| crate::files::drive_root(p), Path::to_path_buf)
}

/// The volumes some work is about, by the serial number each had when it was
/// decided on. Work waits in line, for an answer or for a drive, and a letter
/// can belong to another drive by then.
#[derive(Debug, Clone, Default)]
pub struct Places(Arc<Vec<(PathBuf, Option<String>)>>);

impl Places {
    /// As the drives are now.
    pub fn of<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Places {
        Places::default().and(paths)
    }

    /// The drives of these places: to be asked right after the app has
    /// recognised them. A volume mounted in a folder counts as the drive it
    /// is mounted on.
    pub fn located<'a>(locs: impl IntoIterator<Item = &'a crate::models::Location>) -> Places {
        Places::of(locs.into_iter().filter(|l| l.online).map(|l| Path::new(&l.root_path)))
    }

    /// The drive of `path` had this serial number.
    pub fn expect(self, path: &Path, serial: Option<String>) -> Places {
        let root = drive_of(path);
        if serial.is_none() || self.find(&root).is_some() {
            return self;
        }
        let mut all = (*self.0).clone();
        all.push((root, serial));
        Places(Arc::new(all))
    }

    /// With the drives of these paths too, as they are now.
    fn and<'a>(self, paths: impl IntoIterator<Item = &'a Path>) -> Places {
        let mut all = (*self.0).clone();
        for p in paths {
            let root = drive_of(p);
            if !all.iter().any(|(r, _)| same_root(r, &root)) {
                let serial = crate::health::volume_serial(&root.to_string_lossy());
                all.push((root, serial));
            }
        }
        Places(Arc::new(all))
    }

    fn find(&self, root: &Path) -> Option<&(PathBuf, Option<String>)> {
        self.0.iter().find(|(r, _)| same_root(r, root))
    }

    /// The serial number the drive of `path` had.
    pub fn serial(&self, path: &Path) -> Option<String> {
        self.find(&drive_of(path)).and_then(|(_, s)| s.clone())
    }

    /// The same volume, not another drive that got its letter.
    fn there(&self, root: &Path) -> bool {
        self.find(root).is_none_or(|(r, was)| r.is_dir() && crate::health::volume_serial(&r.to_string_lossy()) == *was)
    }

    /// The first of the two drives that is not there any more.
    pub fn gone(&self, paths: [&Path; 2]) -> Option<PathBuf> {
        paths.into_iter().map(drive_of).find(|r| !self.there(r))
    }
}

fn same_root(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// A file during which the drive goes away this often is not tried again:
/// reading it may be what makes the drive drop out.
const TIMES_AWAY: u8 = 3;

/// Errors that come from the drive or its cable, not from the file.
fn is_drive_error(e: &anyhow::Error) -> bool {
    if e.is::<DriveGone>() {
        return true;
    }
    // Not ready, bad unit, general failure, no such device, timeout, volume
    // changed, device I/O error, not connected, device gone.
    const CODES: [i32; 10] = [20, 21, 31, 55, 121, 433, 1006, 1117, 1167, 1617];
    e.chain().filter_map(|c| c.downcast_ref::<std::io::Error>()).filter_map(|io| io.raw_os_error()).any(|c| CODES.contains(&c))
}

/// Copy every task, small files on `parallel` workers and large files one
/// at a time, when it is this batch's turn on the disks it needs (see
/// `lanes`). A drive that goes away stops the batch where it is; when the
/// same drive is back, the file it was at starts over and the rest follows.
/// `places` are the drives the copies were decided for: another one with the
/// same letter is never written to.
///
/// `on_event` runs on the calling thread: `Some(outcome)` as each file
/// finishes, `None` several times a second so progress can be shown; `meter`
/// knows how far it is.
pub fn run_copies<T: Send>(
    tasks: Vec<CopyTask<T>>,
    places: &Places,
    opts: &EngineOptions,
    cancel: &AtomicBool,
    pause: &AtomicBool,
    meter: &Meter,
    mut on_event: impl FnMut(Option<CopyOutcome<T>>),
) {
    if tasks.is_empty() {
        return;
    }
    let verify = |t: &CopyTask<T>| opts.verify || t.sure;
    meter.to_check.fetch_add(tasks.iter().filter(|t| verify(t)).map(|t| t.size).sum(), Ordering::Relaxed);
    let lanes = lanes::of(tasks.iter().flat_map(|t| [t.src.as_path(), t.dst.as_path()]));
    let big_file = if lanes::spins(&lanes) { opts.big_file.min(BIG_ON_SPINNING) } else { opts.big_file };
    let places = places.clone().and(tasks.iter().flat_map(|t| [t.src.as_path(), t.dst.as_path()]));
    let turn = Turn::ask(lanes::Kind::Copy, lanes);
    // Closed while it is paused, not its turn, or a drive is away: the
    // threads stand still wherever they are, also inside a file.
    let closed = AtomicBool::new(pause.load(Ordering::Relaxed) || turn.take().is_err());
    let gone: Mutex<Option<PathBuf>> = Mutex::new(None);
    let given_up = AtomicBool::new(false);
    let ids = AtomicU64::new(0);
    let workers = opts.parallel.clamp(1, 16).min(tasks.len());
    // With the tries so far and what an earlier one may have left behind.
    let queue: Mutex<VecDeque<(CopyTask<T>, u8, Option<PathBuf>)>> = Mutex::new(tasks.into_iter().map(|t| (t, 0, None)).collect());
    // How often a drive went away: a file that was on the way at such a
    // moment starts over, whatever its error says.
    let losses = AtomicU64::new(0);
    let missing = |root: PathBuf| {
        losses.fetch_add(1, Ordering::Relaxed);
        *gone.lock().unwrap_or_else(|e| e.into_inner()) = Some(root);
        closed.store(true, Ordering::Relaxed);
    };
    let big = Mutex::new(());
    // A file that is tried again is alone: were it the one that takes the
    // drive down, the others would be blamed for it too.
    let alone = RwLock::new(());
    let (tx, rx) = mpsc::channel::<CopyOutcome<T>>();
    std::thread::scope(|s| {
        for _ in 0..workers {
            let tx = tx.clone();
            let (queue, big, alone, closed, missing, given_up, places, ids, losses) = (&queue, &big, &alone, &closed, &missing, &given_up, &places, &ids, &losses);
            s.spawn(move || loop {
                let _guard;
                while closed.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                let Some((task, tries, left)) = queue.lock().unwrap_or_else(|e| e.into_inner()).pop_front() else { break };
                // Its drive may have gone, or changed, while it was waiting.
                if !cancel.load(Ordering::Relaxed) && !given_up.load(Ordering::Relaxed) {
                    if let Some(root) = places.gone([&task.src, &task.dst]) {
                        queue.lock().unwrap_or_else(|e| e.into_inner()).push_front((task, tries, left));
                        missing(root);
                        continue;
                    }
                }
                // A new name for every try: Windows gives a name used again
                // within seconds its old age, and a scan clears old ones.
                let tmp = tmp_for(&task.dst);
                let _with = (tries == 0).then(|| alone.read().unwrap_or_else(|e| e.into_inner()));
                let _without = (tries > 0).then(|| alone.write().unwrap_or_else(|e| e.into_inner()));
                let id = ids.fetch_add(1, Ordering::Relaxed);
                let lost = losses.load(Ordering::Relaxed);
                let work = task.size + if verify(&task) { task.size } else { 0 };
                let (mut copied, mut checked) = (0i64, 0i64);
                let mut result = if cancel.load(Ordering::Relaxed) {
                    Err(Cancelled.into())
                } else if given_up.load(Ordering::Relaxed) {
                    Err(DriveGone(places.gone([&task.src, &task.dst]).map_or("A drive".into(), |p| p.display().to_string())).into())
                } else {
                    _guard = (task.size as u64 >= big_file).then(|| big.lock().unwrap_or_else(|e| e.into_inner()));
                    // Asked before the file and again before anything at the
                    // destination is touched: the same drives, then the rest.
                    let check = {
                        let (places, src, dst, then) = (places.clone(), task.src.clone(), task.dst.clone(), task.check.clone());
                        Check(Arc::new(move || match places.gone([&src, &dst]) {
                            Some(r) => Err(DriveGone(r.display().to_string()).into()),
                            None => then.as_ref().map_or(Ok(()), |c| (c.0)()),
                        }))
                    };
                    let copy_opts = CopyOptions {
                        verify: verify(&task),
                        unbuffered_over: opts.unbuffered_over,
                        known_src_hash: task.known_hash.clone(),
                        on_existing: task.on_existing.clone(),
                        check: Some(check),
                        tmp: Some(tmp.clone()),
                    };
                    meter.start(id, &task.name, task.size);
                    // Left behind when the drive went away in the middle.
                    if let Some(old) = &left {
                        let _ = remove_file_force(old);
                    }
                    copy_telling(&task.src, &task.dst, task.mtime, &copy_opts, cancel, closed, &mut |m| match m {
                        Moved::Copied(n) => {
                            copied += n;
                            meter.moved(id, n);
                        }
                        Moved::Checked(n) => {
                            checked += n;
                            meter.read_back(id, n);
                        }
                    })
                };
                if let Err(e) = &mut result {
                    let away = if e.is::<Cancelled>() { None } else { places.gone([&task.src, &task.dst]) };
                    if given_up.load(Ordering::Relaxed) && (away.is_some() || is_drive_error(e)) {
                        // Caught in the middle of a file when the wait ended.
                        *e = DriveGone(away.map_or("A drive".into(), |r| r.display().to_string())).into();
                    } else if !e.is::<Cancelled>() && !given_up.load(Ordering::Relaxed) {
                        // A drive that resets is back before anyone looks:
                        // the same file gets another try, but not for ever.
                        let dropped = away.is_some() || lost != losses.load(Ordering::Relaxed);
                        let again = if dropped { tries < TIMES_AWAY } else { tries < 2 && is_drive_error(e) };
                        if again {
                            meter.copied.fetch_sub(copied, Ordering::Relaxed);
                            meter.checked.fetch_sub(checked, Ordering::Relaxed);
                            queue.lock().unwrap_or_else(|e| e.into_inner()).push_front((task, tries + 1, Some(tmp)));
                            match away {
                                Some(root) => missing(root),
                                None => std::thread::sleep(Duration::from_secs(2)),
                            }
                            continue;
                        }
                        if dropped {
                            *e = anyhow!("a drive went away each of the {} times this file was tried: {e}", tries + 1);
                        }
                    }
                    if !e.is::<Cancelled>() {
                        meter.dropped.fetch_add((work - copied - checked).max(0), Ordering::Relaxed);
                    }
                }
                if tx.send(CopyOutcome { tag: task.tag, src: task.src, dst: task.dst, size: task.size, mtime: task.mtime, result }).is_err() {
                    break;
                }
            });
        }
        drop(tx);
        let mut away_since: Option<Instant> = None;
        let mut looked = Instant::now();
        let mut last = (meter.work(), Instant::now());
        loop {
            // Under the lock, so that a drive that goes at this moment is
            // not overlooked.
            {
                let mut g = gone.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(root) = g.clone() {
                    let since = *away_since.get_or_insert_with(Instant::now);
                    if looked.elapsed() >= Duration::from_secs(1) {
                        looked = Instant::now();
                        if since.elapsed() > COMES_BACK {
                            given_up.store(true, Ordering::Relaxed);
                        }
                        if given_up.load(Ordering::Relaxed) || places.there(&root) {
                            *g = None;
                            away_since = None;
                        }
                    }
                }
                let hold = if let Some(root) = &*g {
                    turn.rest();
                    Some(Hold::Gone(root.display().to_string()))
                } else if pause.load(Ordering::Relaxed) {
                    turn.rest();
                    Some(Hold::No)
                } else {
                    turn.take().err().map(Hold::Busy)
                };
                closed.store(hold.is_some(), Ordering::Relaxed);
                let work = meter.work();
                if hold.is_some() || work != last.0 {
                    last = (work, Instant::now());
                }
                meter.hold(hold.unwrap_or(if last.1.elapsed() > QUIET { Hold::Quiet } else { Hold::No }));
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(outcome) => on_event(Some(outcome)),
                Err(mpsc::RecvTimeoutError::Timeout) => on_event(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    meter.hold(Hold::No);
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
        assert_eq!(unique_name(&p, &|_| false), dir.join("photo (2).jpg"));
        fs::write(dir.join("photo (2).jpg"), b"2").unwrap();
        assert_eq!(unique_name(&p, &|_| false), dir.join("photo (3).jpg"));
        assert_eq!(unique_name(&dir.join("noext"), &|_| false), dir.join("noext (2)"));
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
            tasks.push(CopyTask { tag: i, src, dst: dir.join("out").join(format!("d{i}.bin")), size: size as i64, mtime: 1_700_000_000, known_hash: None, on_existing: OnExisting::Remove, check: None, name: String::new(), sure: false });
        }
        let opts = EngineOptions { parallel: 4, big_file: 100_000, ..Default::default() };
        let (cancel, pause) = flags();
        let bytes = Meter::default();
        let mut done = 0;
        let mut ticks = 0;
        run_copies(tasks, &Places::default(), &opts, &cancel, &pause, &bytes, |ev| match ev {
            Some(o) => {
                o.result.unwrap();
                done += 1;
            }
            None => ticks += 1,
        });
        assert_eq!(done, 40);
        let _ = ticks;
        let expected: i64 = (0..40).map(|i| if i % 10 == 0 { 300_000 } else { 1_000 + i }).sum();
        assert_eq!((bytes.copied.load(Ordering::Relaxed), bytes.checked.load(Ordering::Relaxed)), (expected, expected));
        for i in 0..40 {
            assert!(dir.join("out").join(format!("d{i}.bin")).exists());
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    fn task(tag: usize, src: PathBuf, dst: PathBuf, size: usize) -> CopyTask<usize> {
        CopyTask { tag, name: format!("{tag}"), src, dst, size: size as i64, mtime: 1_700_000_000, known_hash: None, on_existing: OnExisting::Remove, check: None, sure: false }
    }

    /// The drive goes in the middle of the third file and comes back: every
    /// file arrives, nothing fails, and nothing half done stays behind.
    fn move_task(src: PathBuf, dst: PathBuf, root: &Path, check: Option<Check>) -> CopyTask<usize> {
        let md = fs::metadata(&src).unwrap();
        CopyTask {
            tag: 0,
            name: "a file".into(),
            size: md.len() as i64,
            mtime: mtime_secs(&md),
            src,
            dst,
            known_hash: None,
            on_existing: OnExisting::Trash { root: root.to_path_buf(), stamp: "s".into() },
            check,
            sure: true,
        }
    }

    /// The copy was decided for a drive whose letter another one has now.
    #[test]
    fn another_drive_with_the_same_letter_is_not_written_to() {
        let dir = tmp_dir("stranger");
        let drive = dir.join("pulled-s");
        fs::create_dir_all(&drive).unwrap();
        let src = dir.join("a.txt");
        fs::write(&src, b"mine").unwrap();
        fs::write(drive.join("a.txt"), b"someone else's").unwrap();
        let places = Places::default().expect(&drive, Some("0000-0001".into()));
        let (cancel, pause) = flags();
        let (meter, mut p, mut events) = (Meter::default(), crate::models::JobProgress::default(), 0);
        run_copies(vec![move_task(src.clone(), drive.join("a.txt"), &drive, None)], &places, &EngineOptions::default(), &cancel, &pause, &meter, |ev| {
            if let Some(o) = ev {
                assert!(o.result.unwrap_err().is::<Cancelled>());
                return;
            }
            events += 1;
            meter.fill(&mut p, 0, false);
            if events == 15 {
                assert_eq!(p.step, "gone");
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(fs::read(drive.join("a.txt")).unwrap(), b"someone else's");
        assert_eq!(fs::read_dir(&drive).unwrap().count(), 1, "nothing was left there");
        assert!(remove_moved(&src, &drive.join("a.txt"), 4, 0, &places).unwrap_err().is::<DriveGone>());
        assert!(src.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Two copies to one place, both decided while nothing was there.
    #[test]
    fn a_file_that_came_while_waiting_is_not_replaced() {
        let dir = tmp_dir("came");
        fs::write(dir.join("one.txt"), b"one").unwrap();
        fs::write(dir.join("two.txt"), b"two").unwrap();
        let dst = dir.join("out").join("a.txt");
        let tasks = ["one.txt", "two.txt"].map(|n| move_task(dir.join(n), dst.clone(), &dir, Some(as_decided(dst.clone(), None)))).into();
        let (cancel, pause) = flags();
        let mut said = Vec::new();
        run_copies(tasks, &Places::default(), &EngineOptions { parallel: 1, ..Default::default() }, &cancel, &pause, &Meter::default(), |ev| said.extend(ev.map(|o| o.result.map(|_| ()).map_err(|e| e.to_string()))));
        assert_eq!(said.len(), 2);
        assert!(said[0].is_ok(), "{said:?}");
        assert!(said[1].as_ref().is_err_and(|e| e.contains("appeared")), "{said:?}");
        assert_eq!(fs::read(&dst).unwrap(), b"one");
        assert!(dir.join("two.txt").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// One bad file that takes the drive down does not hold up the rest.
    #[test]
    fn a_file_that_always_loses_the_drive_is_given_up() {
        let dir = tmp_dir("bad");
        let (drive, aside) = (dir.join("pulled-b"), dir.join("aside"));
        fs::create_dir_all(&drive).unwrap();
        for n in ["bad.txt", "good.txt"] {
            fs::write(dir.join(n), n).unwrap();
        }
        let pull = {
            let (drive, aside) = (drive.clone(), aside.clone());
            Check(Arc::new(move || {
                fs::rename(&drive, &aside)?;
                bail!("the read failed")
            }))
        };
        let tasks = vec![move_task(dir.join("bad.txt"), drive.join("bad.txt"), &drive, Some(pull)), move_task(dir.join("good.txt"), drive.join("good.txt"), &drive, None)];
        let (cancel, pause) = flags();
        let mut said = Vec::new();
        run_copies(tasks, &Places::default(), &EngineOptions { parallel: 1, ..Default::default() }, &cancel, &pause, &Meter::default(), |ev| {
            said.extend(ev.map(|o| o.result.map(|_| ()).map_err(|e| e.to_string())));
            if aside.exists() {
                fs::rename(&aside, &drive).unwrap();
            }
        });
        assert!(said[0].as_ref().is_err_and(|e| e.contains("each of the 4 times")), "{said:?}");
        assert!(said[1].is_ok(), "{said:?}");
        assert!(drive.join("good.txt").exists() && !drive.join("bad.txt").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The original of a move goes only for a copy that is whole and there.
    #[test]
    fn an_original_stays_unless_its_copy_is_there() {
        let dir = tmp_dir("landed");
        let (src, dst) = (dir.join("a.txt"), dir.join("b.txt"));
        fs::write(&src, b"content").unwrap();
        let mtime = mtime_secs(&fs::metadata(&src).unwrap());
        let places = Places::of([dir.as_path()]);
        assert!(remove_moved(&src, &dst, 7, mtime, &places).is_err(), "no copy");
        fs::write(&dst, b"cont").unwrap();
        assert!(remove_moved(&src, &dst, 7, mtime, &places).is_err(), "half a copy");
        fs::write(&dst, b"content").unwrap();
        set_readonly(&dst, true).unwrap();
        assert!(remove_moved(&src, &dst, 7, mtime - 10, &places).is_err(), "another date");
        assert!(src.exists());
        remove_moved(&src, &dst, 7, mtime, &places).unwrap();
        assert!(!src.exists());
        assert!(fs::metadata(&dst).unwrap().permissions().readonly());
        set_readonly(&dst, false).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_drive_that_goes_away_is_waited_for() {
        let dir = tmp_dir("away");
        let (drive, aside) = (dir.join("pulled-a"), dir.join("aside"));
        fs::create_dir_all(&drive).unwrap();
        let mut tasks = Vec::new();
        for i in 0..6 {
            let src = dir.join(format!("{i}.bin"));
            fs::write(&src, vec![i as u8; 50_000]).unwrap();
            tasks.push(task(i, src, drive.join(format!("{i}.bin")), 50_000));
        }
        let (from, to, once) = (drive.clone(), aside.clone(), AtomicBool::new(false));
        tasks[2].check = Some(Check(Arc::new(move || {
            if !once.swap(true, Ordering::Relaxed) {
                fs::rename(&from, &to)?;
                bail!("nothing there");
            }
            Ok(())
        })));
        let (cancel, pause) = flags();
        let meter = Meter::default();
        let (mut done, mut told, mut back) = (0, false, None);
        run_copies(tasks, &Places::default(), &EngineOptions { parallel: 1, ..Default::default() }, &cancel, &pause, &meter, |ev| match ev {
            Some(o) => {
                o.result.unwrap();
                done += 1;
            }
            None => {
                let mut p = crate::models::JobProgress { bytes_total: 300_000, ..Default::default() };
                meter.fill(&mut p, 0, false);
                if p.step == "gone" && back.is_none() {
                    told = p.drive.contains("pulled-a");
                    fs::rename(&aside, &drive).unwrap();
                    back = Some(());
                }
            }
        });
        assert!(told && done == 6);
        assert_eq!((meter.copied.load(Ordering::Relaxed), meter.checked.load(Ordering::Relaxed)), (300_000, 300_000), "counted once");
        assert_eq!(fs::read_dir(&drive).unwrap().count(), 6);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A drive that resets gets the file again, twice; a file that really
    /// cannot be read fails, and the others go on.
    #[test]
    fn an_error_of_the_drive_gets_another_try() {
        let dir = tmp_dir("again");
        let failing = |times: u64| {
            let left = AtomicU64::new(times);
            Some(Check(Arc::new(move || {
                if left.load(Ordering::Relaxed) == 0 {
                    return Ok(());
                }
                left.fetch_sub(1, Ordering::Relaxed);
                Err(std::io::Error::from_raw_os_error(1117).into())
            })))
        };
        let mut tasks = Vec::new();
        for i in 0..3 {
            fs::write(dir.join(format!("{i}")), b"abc").unwrap();
            tasks.push(task(i, dir.join(format!("{i}")), dir.join(format!("out/{i}")), 3));
        }
        tasks[0].check = failing(1);
        tasks[1].check = failing(99);
        let (cancel, pause) = flags();
        let meter = Meter::default();
        let mut ok = [false; 3];
        run_copies(tasks, &Places::default(), &EngineOptions::default(), &cancel, &pause, &meter, |ev| {
            if let Some(o) = ev {
                ok[o.tag] = o.result.is_ok();
            }
        });
        assert_eq!(ok, [true, false, true]);
        assert_eq!(meter.dropped.load(Ordering::Relaxed), 6, "copy and check of the one that failed");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Read once, and still compared with what the record says.
    #[test]
    fn a_large_file_must_match_its_record() {
        let dir = tmp_dir("record");
        let (src, dst) = (dir.join("a.bin"), dir.join("b.bin"));
        let data: Vec<u8> = (0..9_000_001u32).map(|i| (i % 251) as u8).collect();
        fs::write(&src, &data).unwrap();
        let (cancel, pause) = flags();
        let opts = |h: &str| CopyOptions { unbuffered_over: 1, known_src_hash: Some(h.into()), ..Default::default() };
        let real = blake3::hash(&data).to_hex().to_string();
        assert!(copy_file(&src, &dst, 1_700_000_000, &opts("other"), &cancel, &pause, |_| {}).unwrap_err().to_string().contains("checksum mismatch"));
        assert!(!dst.exists() && fs::read_dir(&dir).unwrap().count() == 1);
        assert_eq!(copy_file(&src, &dst, 1_700_000_000, &opts(&real), &cancel, &pause, |_| {}).unwrap().hash, Some(real));
        assert!(fs::read(&dst).unwrap() == data && mtime_secs(&fs::metadata(&dst).unwrap()) == 1_700_000_000);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The old way against the new one, on one large file: `cargo test
    /// --release copy_bench -- --ignored --nocapture`, with VB_BENCH_DIR.
    #[test]
    #[ignore]
    fn copy_bench() {
        let Some(dir) = std::env::var_os("VB_BENCH_DIR").map(PathBuf::from) else { return };
        let src = dir.join("bench.bin");
        let size = 2u64 << 30;
        if !src.exists() {
            use std::io::Write;
            let mut f = fs::File::create(&src).unwrap();
            let mut block = vec![0u8; 16 << 20];
            for n in 0..(size >> 24) {
                blake3::Hasher::new().update(&n.to_le_bytes()).finalize_xof().fill(&mut block);
                f.write_all(&block).unwrap();
            }
            f.sync_all().unwrap();
        }
        let no = AtomicBool::new(false);
        let mb = |t: Instant| (size >> 20) as f64 / t.elapsed().as_secs_f64();
        let old = dir.join("old.bin");
        let t = Instant::now();
        raw_copy(&src, &old, true, &no, &no, &mut |_| {}).unwrap();
        fs::File::options().write(true).open(&old).unwrap().sync_all().unwrap();
        let copied = mb(t);
        assert_eq!(hash_path_cancellable(&old, &no, &no).unwrap(), hash_path_cancellable(&src, &no, &no).unwrap());
        eprintln!("before: {copied:.0} MB/s copying, {:.0} MB/s with the check", mb(t));
        fs::remove_file(&old).unwrap();
        let t = Instant::now();
        let md = fs::metadata(&src).unwrap();
        let hash = crate::stream::copy(&src, &old, &md, &no, &no, &mut |_| {}).unwrap().unwrap();
        fs::File::options().write(true).open(&old).unwrap().sync_all().unwrap();
        let copied = mb(t);
        assert_eq!(crate::stream::hash_from_disk(&old, &no, &no, &mut |_| {}).unwrap(), hash);
        eprintln!("now: {copied:.0} MB/s copying, {:.0} MB/s with the check", mb(t));
        fs::remove_file(&old).unwrap();
        fs::remove_file(&src).unwrap();
    }
}
