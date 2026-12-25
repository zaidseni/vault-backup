//! The elevated worker (docs/DESIGN-v3-draft.md §4.2). The app runs as the
//! user; when Windows refuses something, only that one job is handed to a
//! copy of this same executable started with `--worker <job file>` through
//! the "Run as administrator" verb, one UAC prompt per operation. The worker
//! has no window and no database: it reads the job file, does the work,
//! writes a result file next to it and exits. The app waits for it.

use crate::engine::{self, CopyTask, EngineOptions, OnExisting};
pub use crate::models::CopyItem;
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerJob {
    /// Copy (or move) exact pairs; a file already at `dst` goes to the
    /// trash of `trash_root` first.
    Copy { items: Vec<CopyItem>, is_move: bool, verify: bool, trash_root: String },
    /// Move paths to the trash of their drive.
    Trash { paths: Vec<String> },
    /// A drive tool. `typed` is the user's typed confirmation for a format,
    /// re-checked by the worker along with every other guard.
    Drive {
        op: crate::drives::DriveOp,
        #[serde(default)]
        typed: Option<String>,
    },
    /// Read SMART data from physical disk `number` with smartctl; the
    /// result's message is smartctl's JSON.
    Smart {
        number: i64,
        #[serde(default)]
        device_type: Option<String>,
    },
    /// Start the drive's own self-test (long = whole surface).
    SelfTest {
        number: i64,
        #[serde(default)]
        device_type: Option<String>,
        long: bool,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkerResult {
    pub ok: bool,
    pub copied: i64,
    pub failed: i64,
    pub message: String,
    pub errors: Vec<String>,
}

const WORKER_FLAG: &str = "--worker";
const HASH_FLAG: &str = "--job-hash";

/// Called first thing at start-up: when this process is a worker, do the
/// job and exit; otherwise return and let the app start.
pub fn maybe_run_as_worker() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(i) = args.iter().position(|a| a == WORKER_FLAG) else { return };
    let path = args.get(i + 1).cloned();
    let hash = args.iter().position(|a| a == HASH_FLAG).and_then(|j| args.get(j + 1)).cloned();
    let code = match (path, hash) {
        (Some(path), Some(hash)) => match worker_main(Path::new(&path), &hash) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("worker: {e}");
                2
            }
        },
        _ => {
            eprintln!("worker: usage: {WORKER_FLAG} <job file> {HASH_FLAG} <blake3 of the job file>");
            2
        }
    };
    std::process::exit(code);
}

/// The worker runs with administrator rights, so it trusts nothing it is
/// handed: the job file must hash to what the app put on the command line
/// (so it cannot be swapped between the prompt and the work), and a drive
/// job passes the same guards again here.
fn worker_main(job_path: &Path, expected_hash: &str) -> Result<()> {
    let bytes = fs::read(job_path)?;
    let actual = blake3::hash(&bytes).to_hex().to_string();
    if !actual.eq_ignore_ascii_case(expected_hash.trim()) {
        bail!("the job file does not match what the app asked for; nothing was done");
    }
    let job: WorkerJob = serde_json::from_slice(&bytes)?;
    let result = run_job(job);
    fs::write(result_path(job_path), serde_json::to_vec(&result)?)?;
    Ok(())
}

/// The catalog as the app stores it, for the guards that need it. The
/// worker opens it read-only and only if it is there.
fn catalog_read_only() -> Option<rusqlite::Connection> {
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from)?;
    let identifier = include_str!("../tauri.conf.json")
        .lines()
        .find(|l| l.contains("\"identifier\""))
        .and_then(|l| l.split('"').nth(3))
        .unwrap_or("com.zaidseni.vaultbackup")
        .to_string();
    let path = appdata.join(identifier).join("vault-backup.sqlite");
    if !path.is_file() {
        return None;
    }
    rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()
}

fn result_path(job_path: &Path) -> PathBuf {
    job_path.with_extension("result.json")
}

/// A copy Windows refused, with all it takes to make it later: the drives it
/// was for and what stood at the destination.
pub fn again(src: &Path, dst: &Path, size: i64, mtime: i64, places: &engine::Places) -> CopyItem {
    CopyItem {
        src: src.display().to_string(),
        dst: dst.display().to_string(),
        size,
        mtime,
        was: std::fs::metadata(dst).ok().map(|m| (m.len() as i64, crate::scan::mtime_secs(&m))),
        volumes: (places.serial(src), places.serial(dst)),
    }
}

/// Do a job in this process (the worker calls this; tests do too).
pub fn run_job(job: WorkerJob) -> WorkerResult {
    match job {
        WorkerJob::Copy { items, is_move, verify, trash_root } => {
            let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
            let root = PathBuf::from(trash_root);
            let places = items.iter().fold(engine::Places::default(), |p, it| p.expect(Path::new(&it.src), it.volumes.0.clone()).expect(Path::new(&it.dst), it.volumes.1.clone()));
            // Nobody sees this wait: another drive, or none, is said at once.
            if let Some(gone) = items.iter().find_map(|it| places.gone([Path::new(&it.src), Path::new(&it.dst)])) {
                return WorkerResult { message: format!("nothing copied: the drive that was {} is not connected there any more", gone.display()), ..Default::default() };
            }
            let tasks: Vec<CopyTask<usize>> = items
                .iter()
                .enumerate()
                .map(|(i, it)| CopyTask {
                    tag: i,
                    src: PathBuf::from(&it.src),
                    dst: PathBuf::from(&it.dst),
                    size: it.size,
                    mtime: it.mtime,
                    name: it.src.clone(),
                    check: Some(engine::as_decided(PathBuf::from(&it.dst), it.was)),
                    sure: is_move,
                    known_hash: None,
                    on_existing: OnExisting::Trash { root: root.clone(), stamp: stamp.clone() },
                })
                .collect();
            // Whether a plan or a job asked for it is not known here: what is
            // displaced is then purged by hand only.
            if items.iter().any(|it| it.was.is_some()) {
                crate::trash::mark_planner_batch(&root, &stamp);
            }
            let opts = EngineOptions { verify, ..EngineOptions::default() };
            let cancel = AtomicBool::new(false);
            let pause = AtomicBool::new(false);
            let bytes = crate::meter::Meter::default();
            let mut r = WorkerResult::default();
            engine::run_copies(tasks, &places, &opts, &cancel, &pause, &bytes, |event| {
                if let Some(o) = event {
                    match o.result {
                        Ok(_) => {
                            r.copied += 1;
                            if is_move {
                                if let Err(e) = engine::remove_moved(&o.src, &o.dst, o.size, o.mtime, &places) {
                                    r.errors.push(format!("{}: copied, but the original could not be removed: {e}", items[o.tag].src));
                                }
                            }
                        }
                        Err(e) => {
                            r.failed += 1;
                            r.errors.push(format!("{}: {e}", items[o.tag].src));
                        }
                    }
                }
            });
            r.ok = r.failed == 0;
            r.message = format!("{} copied, {} failed", r.copied, r.failed);
            r
        }
        WorkerJob::Trash { paths } => match crate::files::delete_to_trash(&paths, &catalog_read_only().map(|c| crate::files::registered_roots(&c)).unwrap_or_default()) {
            Ok(t) => WorkerResult { ok: t.failed == 0, copied: t.purged, failed: t.failed, message: format!("{} moved to the trash, {} failed", t.purged, t.failed), errors: t.errors },
            Err(e) => WorkerResult { message: e.to_string(), ..Default::default() },
        },
        WorkerJob::Drive { op, typed } => {
            // The same guards as in the app, with the catalog when it can be
            // read (registered drives) and without it otherwise (the Windows
            // drive, this program's drive, the file system rules).
            let conn = catalog_read_only();
            if let Err(e) = crate::drives::guard(conn.as_ref(), &op, typed.as_deref()) {
                return WorkerResult { ok: false, message: format!("refused: {e}"), ..Default::default() };
            }
            if let crate::drives::DriveOp::Format { job: Some(id), .. } = &op {
                if let Err(e) = crate::reformat::begin(id) {
                    return WorkerResult { ok: false, message: e.to_string(), ..Default::default() };
                }
            }
            match crate::drives::run(&op) {
                Ok(msg) => WorkerResult { ok: true, message: msg, ..Default::default() },
                Err(e) => WorkerResult { ok: false, message: e.to_string(), ..Default::default() },
            }
        }
        WorkerJob::Smart { number, device_type } => match crate::health::run_smartctl(number, device_type.as_deref()) {
            Ok(json) => WorkerResult { ok: true, message: json, ..Default::default() },
            Err(e) => WorkerResult { ok: false, message: e.to_string(), ..Default::default() },
        },
        WorkerJob::SelfTest { number, device_type, long } => match crate::health::run_self_test(number, device_type.as_deref(), long) {
            Ok(text) => WorkerResult { ok: true, message: text, ..Default::default() },
            Err(e) => WorkerResult { ok: false, message: e.to_string(), ..Default::default() },
        },
    }
}

pub fn jobs_dir() -> Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join("vault-backup").join("worker");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Run a job as administrator and wait for it. One UAC prompt. Returns the
/// worker's result, or an error when the prompt was refused or the worker
/// never reported.
pub fn run_elevated(job: &WorkerJob) -> Result<WorkerResult> {
    let dir = jobs_dir()?;
    let job_path = dir.join(format!("{}.json", uuid::Uuid::new_v4()));
    let bytes = serde_json::to_vec_pretty(job)?;
    let hash = blake3::hash(&bytes).to_hex().to_string();
    fs::write(&job_path, &bytes)?;
    let result_path = result_path(&job_path);
    let _ = fs::remove_file(&result_path);
    let exe = std::env::current_exe()?;
    let params = format!("{WORKER_FLAG} \"{}\" {HASH_FLAG} {hash}", job_path.display());
    let exit = run_as_admin(&exe, &params)?;
    let out = match fs::read(&result_path) {
        Ok(bytes) => serde_json::from_slice::<WorkerResult>(&bytes).map_err(|e| anyhow!("the administrator worker wrote an unreadable result: {e}"))?,
        Err(_) => bail!("the administrator worker ended (code {exit}) without reporting a result"),
    };
    let _ = fs::remove_file(&job_path);
    let _ = fs::remove_file(&result_path);
    Ok(out)
}

#[cfg(windows)]
fn run_as_admin(exe: &Path, params: &str) -> Result<u32> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED};
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SEE_MASK_NO_CONSOLE, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }
    let verb = wide(std::ffi::OsStr::new("runas"));
    let file = wide(exe.as_os_str());
    let params_w = wide(std::ffi::OsStr::new(params));
    let dir = wide(exe.parent().map(|p| p.as_os_str()).unwrap_or_default());
    // SAFETY: a zeroed SHELLEXECUTEINFOW is a valid "nothing set" value; every
    // pointer handed to Windows outlives the call.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NO_CONSOLE;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params_w.as_ptr();
    info.lpDirectory = dir.as_ptr();
    info.nShow = SW_HIDE;
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_CANCELLED {
            bail!("The administrator prompt was cancelled");
        }
        bail!("Could not start the administrator worker: {}", std::io::Error::from_raw_os_error(code as i32));
    }
    if info.hProcess.is_null() {
        bail!("The administrator worker started but gave no process to wait for");
    }
    let mut exit: u32 = 0;
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        GetExitCodeProcess(info.hProcess, &mut exit);
        CloseHandle(info.hProcess);
    }
    Ok(exit)
}

#[cfg(not(windows))]
fn run_as_admin(_exe: &Path, _params: &str) -> Result<u32> {
    bail!("Running as administrator is only available on Windows")
}

/// True when an error is Windows refusing access (the case the worker fixes).
pub fn is_access_denied(e: &anyhow::Error) -> bool {
    for cause in e.chain() {
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            if io.kind() == std::io::ErrorKind::PermissionDenied || io.raw_os_error() == Some(5) {
                return true;
            }
        }
    }
    let text = e.to_string().to_lowercase();
    text.contains("access is denied") || text.contains("os error 5)") || text.contains("permission denied")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_copies_pairs_and_reports() {
        let dir = std::env::temp_dir().join(format!("vault-backup-worker-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("dst")).unwrap();
        fs::write(dir.join("a.txt"), b"alpha").unwrap();
        fs::write(dir.join("dst/a.txt"), b"old").unwrap();
        let known = again(&dir.join("a.txt"), &dir.join("dst/a.txt"), 5, 1_700_000_000, &engine::Places::of([dir.as_path()]));
        assert_eq!(known.was.map(|w| w.0), Some(3), "what stands there goes along");

        // Asked for while nothing was there, or for another drive: refused.
        let one = |item: CopyItem| run_job(WorkerJob::Copy { items: vec![item], is_move: true, verify: true, trash_root: dir.to_string_lossy().into() });
        let r = one(CopyItem { was: None, ..known.clone() });
        assert!(r.failed == 1 && r.errors[0].contains("appeared"), "{r:?}");
        let r = one(CopyItem { volumes: (None, Some("0000-0001".into())), ..known.clone() });
        assert!(!r.ok && r.copied == 0 && r.message.contains("not connected"), "{r:?}");
        assert_eq!(fs::read(dir.join("dst/a.txt")).unwrap(), b"old");
        assert!(dir.join("a.txt").exists());

        let job = WorkerJob::Copy {
            items: vec![
                known,
                CopyItem { src: dir.join("missing.txt").to_string_lossy().into(), dst: dir.join("dst/missing.txt").to_string_lossy().into(), size: 1, mtime: 1, was: None, volumes: Default::default() },
            ],
            is_move: false,
            verify: true,
            trash_root: dir.to_string_lossy().into(),
        };
        let text = serde_json::to_string(&job).unwrap();
        let back: WorkerJob = serde_json::from_str(&text).unwrap();
        let r = run_job(back);
        assert_eq!((r.copied, r.failed, r.ok), (1, 1, false), "{r:?}");
        assert_eq!(fs::read(dir.join("dst/a.txt")).unwrap(), b"alpha");
        assert!(dir.join(crate::locations::TRASH_DIR).exists(), "the old copy went to the trash");
        let batch = fs::read_dir(dir.join(crate::locations::TRASH_DIR)).unwrap().flatten().find(|e| e.path().is_dir()).unwrap().path();
        assert!(batch.join(crate::trash::PLANNER_MARKER).exists(), "and is purged by hand only");
        assert!(is_access_denied(&anyhow::Error::from(std::io::Error::from_raw_os_error(5))));
        assert!(!is_access_denied(&anyhow!("checksum mismatch")));
        fs::remove_dir_all(&dir).unwrap();
    }
}
