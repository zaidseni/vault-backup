//! The Files page (docs/DESIGN-v3-draft.md §4.4): browse any drive or
//! folder, copy or move selections through the engine with the conflict
//! policy, rename, make folders, and delete to the drive's trash. Copies
//! into or out of a registered location end with a quick rescan so the
//! catalog follows.

use crate::db;
use crate::engine::{self, CopyTask, EngineOptions, Existing, OnExisting, Policy, Resolution};
use crate::locations::{self, TRASH_DIR};
use crate::models::*;
use crate::scan::{mtime_secs, Cancelled, Sink};
use crate::{ops, schedule, twins, AppState};
use anyhow::{anyhow, bail, Result};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use walkdir::WalkDir;

const EMIT_EVERY: Duration = Duration::from_millis(300);

/// The drive root of a path ("E:\" or "\\server\share\").
pub fn drive_root(path: &Path) -> PathBuf {
    let mut root = PathBuf::new();
    for c in path.components() {
        match c {
            Component::Prefix(p) => root.push(p.as_os_str()),
            Component::RootDir => {
                root.push(std::path::MAIN_SEPARATOR_STR);
                break;
            }
            _ => break,
        }
    }
    if root.as_os_str().is_empty() {
        path.ancestors().last().map(|p| p.to_path_buf()).unwrap_or_default()
    } else {
        root
    }
}

/// `child` is `ancestor` or inside it, compared without regard to case.
pub fn starts_with_ci(child: &Path, ancestor: &Path) -> bool {
    let a: Vec<String> = ancestor.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect();
    let c: Vec<String> = child.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect();
    !a.is_empty() && c.len() >= a.len() && c[..a.len()] == a[..]
}

/// Roots of the registered, connected locations (ignored ones excluded).
pub fn registered_roots(conn: &rusqlite::Connection) -> Vec<PathBuf> {
    let Ok(mut locs) = db::list_locations(conn) else { return Vec::new() };
    let disks = locations::list_disks();
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    locs.iter().filter(|l| l.online && l.kind != crate::roles::IGNORED).map(|l| PathBuf::from(&l.root_path)).collect()
}

/// Where a file's trash lives: the deepest registered root that holds it,
/// so the trash browser on Drives shows it; else the drive root.
pub fn trash_root_for(path: &Path, roots: &[PathBuf]) -> PathBuf {
    roots
        .iter()
        .filter(|r| starts_with_ci(path, r))
        .max_by_key(|r| r.components().count())
        .cloned()
        .unwrap_or_else(|| drive_root(path))
}

/// `path` relative to `root`, by component count (the two may differ in case).
fn rel_under(path: &Path, root: &Path) -> PathBuf {
    path.components().skip(root.components().count()).collect()
}

fn checked(path: &str) -> Result<PathBuf> {
    let p = PathBuf::from(path.trim());
    if !p.is_absolute() {
        bail!("Only full paths are allowed (for example E:\\Pictures)");
    }
    Ok(p)
}

/// Contents of a folder; an empty path lists the drives and registered
/// locations.
pub fn list_dir(conn: &rusqlite::Connection, path: &str) -> Result<DirListing> {
    if path.trim().is_empty() {
        let mut entries = Vec::new();
        let disks = locations::list_disks();
        let mut locs = db::list_locations(conn)?;
        for l in locs.iter_mut() {
            locations::resolve(l, &disks);
        }
        // A registered drive is listed once, under its own name.
        let known = |mount: &str| locs.iter().any(|l| l.online && l.root_path.eq_ignore_ascii_case(mount));
        for d in disks.iter().filter(|d| !known(&d.mount_point)) {
            entries.push(DirEntry {
                name: if d.name.is_empty() { d.mount_point.clone() } else { format!("{} ({})", d.name, d.mount_point.trim_end_matches('\\')) },
                path: d.mount_point.clone(),
                is_dir: true,
                size: d.total_bytes as i64 - d.free_bytes as i64,
                mtime: 0,
                hidden: false,
                location_id: None,
                away: false,
                files: None,
            });
        }
        for l in &locs {
            if !l.online && l.kind == crate::roles::IGNORED && !l.retired_vault {
                continue;
            }
            let role = match l.kind.as_str() {
                "vault" => "vault",
                "staging" => "staging drive",
                "cloud" => "cloud folder",
                "device" => "device",
                "computer" => "this computer",
                _ => "ignored",
            };
            entries.push(DirEntry { name: format!("{} · {role}", l.name), path: if l.online { l.root_path.clone() } else { crate::planned::virtual_path(&l.id, "") }, is_dir: true, size: disks.iter().find(|d| d.mount_point.eq_ignore_ascii_case(&l.root_path)).map_or(0, |d| d.total_bytes as i64 - d.free_bytes as i64), mtime: 0, hidden: false, location_id: Some(l.id.clone()), away: !l.online, files: None });
        }
        return Ok(DirListing { path: String::new(), parent: None, entries, away: None, free: None });
    }
    if crate::planned::is_virtual(path) {
        return crate::planned::list_dir(conn, path);
    }
    let dir = checked(path)?;
    if !dir.is_dir() {
        bail!("Folder not found: {}", dir.display());
    }
    let mut entries = Vec::new();
    for e in fs::read_dir(&dir)?.flatten() {
        let md = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let name = e.file_name().to_string_lossy().to_string();
        let hidden = name.starts_with('.') || is_hidden(&md);
        entries.push(DirEntry {
            name,
            path: e.path().to_string_lossy().to_string(),
            is_dir: md.is_dir(),
            size: if md.is_dir() { 0 } else { md.len() as i64 },
            mtime: mtime_secs(&md),
            hidden,
            location_id: None,
            away: false,
            files: None,
        });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    // On a registered drive the last scan knows what is in the folders.
    if entries.iter().any(|e| e.is_dir) {
        if let Ok((l, rel)) = crate::planned::place(&online(conn), &dir.to_string_lossy()) {
            let sums = crate::planned::sums(conn, &l.id, &rel)?;
            for e in entries.iter_mut().filter(|e| e.is_dir) {
                if let Some((files, bytes)) = sums.get(&e.name.to_lowercase()) {
                    (e.files, e.size) = (Some(*files), *bytes);
                }
            }
        }
    }
    let parent = dir.parent().map(|p| p.to_string_lossy().to_string()).or(Some(String::new()));
    let free = engine::free_space(&dir).map(|b| b as i64);
    Ok(DirListing { path: dir.to_string_lossy().to_string(), parent, entries, away: None, free })
}

/// The registered drives, as they are connected now.
fn online(conn: &rusqlite::Connection) -> Vec<Location> {
    let disks = locations::list_disks();
    let mut locs = db::list_locations(conn).unwrap_or_default();
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    locs
}

/// How much a selection holds: from the record where it has it, else by
/// looking, for two seconds at most.
pub fn measure(conn: &rusqlite::Connection, paths: &[String]) -> Result<Measure> {
    let locs = online(conn);
    let limit = Instant::now() + Duration::from_secs(2);
    let mut m = Measure::default();
    for p in paths {
        let path = Path::new(p);
        if !crate::planned::is_virtual(p) {
            if let Ok(md) = fs::metadata(path) {
                if md.is_file() {
                    m.files += 1;
                    m.bytes += md.len() as i64;
                    continue;
                }
            }
        }
        if let Ok((l, rel)) = crate::planned::place(&locs, p) {
            let (files, bytes) = crate::planned::below(conn, &l.id, &rel)?;
            if files > 0 || crate::planned::is_virtual(p) {
                m.files += files;
                m.bytes += bytes;
                continue;
            }
        }
        for e in WalkDir::new(path).follow_links(false).into_iter().filter_map(Result::ok) {
            if Instant::now() > limit {
                m.more = true;
                return Ok(m);
            }
            if e.file_type().is_file() {
                m.files += 1;
                m.bytes += e.metadata().map(|x| x.len() as i64).unwrap_or(0);
            }
        }
    }
    Ok(m)
}

#[cfg(windows)]
fn is_hidden(md: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    md.file_attributes() & (HIDDEN | SYSTEM) != 0
}

#[cfg(not(windows))]
fn is_hidden(_md: &fs::Metadata) -> bool {
    false
}

pub fn make_dir(parent: &str, name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\']) {
        bail!("Give the folder a plain name");
    }
    let p = checked(parent)?.join(name);
    if p.exists() {
        bail!("Something called '{name}' is already there");
    }
    fs::create_dir(&p)?;
    Ok(p.to_string_lossy().to_string())
}

pub fn rename(path: &str, new_name: &str) -> Result<String> {
    let new_name = new_name.trim();
    if new_name.is_empty() || new_name.contains(['/', '\\']) {
        bail!("Give it a plain name");
    }
    let p = checked(path)?;
    let target = p.with_file_name(new_name);
    if twins::opens_another(&p) {
        bail!(engine::OPENS_ANOTHER);
    }
    // A change of capitals finds the file itself at the new name, unless
    // another file already has exactly those capitals.
    if target.exists() && (!same_file_case_change(&p, &target) || (p != target && twins::listed(&target))) {
        bail!("Something called '{new_name}' is already there");
    }
    fs::rename(&p, &target)?;
    Ok(target.to_string_lossy().to_string())
}

fn same_file_case_change(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

/// Move files and folders to the trash of their drive, keeping their
/// relative path.
pub fn delete_to_trash(paths: &[String], roots: &[PathBuf]) -> Result<TrashReport> {
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let mut report = TrashReport::default();
    for p in paths {
        let path = checked(p)?;
        let root = trash_root_for(&path, roots);
        if !starts_with_ci(&path, &root) {
            report.failed += 1;
            report.errors.push(format!("{}: outside its drive?", path.display()));
            continue;
        }
        let rel = rel_under(&path, &root);
        if rel.as_os_str().is_empty() || rel.components().any(|c| c.as_os_str() == TRASH_DIR) {
            report.failed += 1;
            report.errors.push(format!("{}: cannot trash a drive root or the trash itself", path.display()));
            continue;
        }
        let (files, bytes) = if path.is_dir() {
            WalkDir::new(&path).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file()).fold((0, 0), |(n, b), e| (n + 1, b + e.metadata().map(|m| m.len() as i64).unwrap_or(0)))
        } else {
            (1, fs::metadata(&path).map(|m| m.len() as i64).unwrap_or(0))
        };
        match engine::move_to_trash(&root, &rel.to_string_lossy().replace('\\', "/"), &stamp) {
            Ok(()) => {
                report.purged += files; // "purged" doubles as "moved" here
                report.bytes += bytes;
            }
            Err(e) => {
                report.failed += 1;
                if report.errors.len() < 50 {
                    report.errors.push(format!("{}: {e}", path.display()));
                }
            }
        }
    }
    Ok(report)
}

pub fn checksum(path: &str) -> Result<String> {
    engine::hash_path(&checked(path)?)
}

// ------------------------------------------------------------ copy / move

pub struct Transfer {
    pub sources: Vec<String>,
    pub dest_dir: String,
    pub is_move: bool,
    pub policy: Policy,
}

/// Start a copy or move as a background operation. Returns the op key.
pub fn start_transfer(app: &AppHandle, t: Transfer) -> Result<String, String> {
    let dest = checked(&t.dest_dir).map_err(|e| e.to_string())?;
    if !dest.is_dir() {
        return Err(format!("Destination folder not found: {}", dest.display()));
    }
    for s in &t.sources {
        let sp = checked(s).map_err(|e| e.to_string())?;
        if !sp.exists() {
            return Err(format!("Not found: {}", sp.display()));
        }
        if sp.is_dir() && starts_with_ci(&dest, &sp) {
            return Err(format!("Cannot {} a folder into itself ({})", if t.is_move { "move" } else { "copy" }, sp.display()));
        }
    }
    if t.is_move {
        for s in &t.sources {
            ops::may_change(app, Path::new(s.trim()))?;
        }
    }
    ops::may_change(app, &dest)?;
    let key = format!("files:{}", uuid::Uuid::new_v4());
    let mut touched = t.sources.clone();
    touched.push(t.dest_dir.clone());
    let flags = ops::register_with(app, &key, touched)?;
    let app2 = app.clone();
    let key2 = key.clone();
    std::thread::spawn(move || {
        let state = app2.state::<AppState>();
        let opts = schedule::engine_options_db(&state.db);
        // What the window shows as arriving; a long selection is cut short.
        let items = t.sources.iter().take(200).map(|s| Path::new(s)).filter_map(|p| Some(ProgressItem { name: p.file_name()?.to_string_lossy().into(), is_dir: p.is_dir() })).collect();
        let mut prog = JobProgress { job_id: key2.clone(), phase: "scanning".into(), status: "running".into(), to: t.dest_dir.clone(), moving: t.is_move, items, ..Default::default() };
        let mut errors: Vec<String> = Vec::new();
        let result = run_transfer(&app2, &key2, &t, &opts, &flags.cancel, &flags.pause, &mut prog, &mut errors);
        prog.done = true;
        prog.current.clear();
        prog.status = match result {
            Ok(()) if flags.cancel.load(Ordering::Relaxed) => "cancelled".into(),
            Ok(()) if prog.failed > 0 => "done_with_errors".into(),
            Ok(()) => "done".into(),
            Err(e) if e.is::<Cancelled>() => "cancelled".into(),
            Err(e) => {
                errors.push(e.to_string());
                "failed".into()
            }
        };
        crate::finish::copy_ended(&app2, "files", &prog);
        let _ = app2.emit("files-progress", &prog);
        if !errors.is_empty() {
            let _ = app2.emit("files-errors", &FilesErrors { op_id: key2.clone(), errors: errors.clone() });
        }
        ops::unregister(&app2, &key2);
        // The catalog follows: registered locations touched by the transfer are rescanned.
        rescan_touched(&app2, &t);
    });
    Ok(key)
}

#[allow(clippy::too_many_arguments)]
fn run_transfer(app: &AppHandle, key: &str, t: &Transfer, opts: &EngineOptions, cancel: &AtomicBool, pause: &AtomicBool, prog: &mut JobProgress, errors: &mut Vec<String>) -> Result<()> {
    let dest = PathBuf::from(&t.dest_dir);
    let dest_root = drive_root(&dest);
    // Replaced files go to the trash of the registered location that holds
    // the destination (visible on Drives), else of the drive.
    let roots = app.try_state::<AppState>().and_then(|s| s.db.conn().ok()).map(|c| registered_roots(&c)).unwrap_or_default();
    let trash_root = trash_root_for(&dest, &roots);
    // The drives this was asked for, whatever has their letters later.
    let places = engine::Places::of(t.sources.iter().map(Path::new).chain([dest.as_path()]));
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let mut last_emit = Instant::now();
    let emit = |prog: &JobProgress| {
        let _ = app.emit("files-progress", prog);
    };

    // Phase 1: enumerate. A folder goes in whole, under its own name.
    struct Item {
        src: PathBuf,
        dst: PathBuf,
        size: i64,
        mtime: i64,
    }
    let mut items: Vec<Item> = Vec::new();
    let mut source_dirs: Vec<PathBuf> = Vec::new();
    // Every folder of a selected folder is created at the destination, so
    // empty ones survive a copy or a cross-drive move.
    let mut dirs_to_make: Vec<PathBuf> = Vec::new();
    let mut moved = Moved { app, list: Vec::new(), since: std::time::Instant::now() };
    for s in &t.sources {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let sp = PathBuf::from(s);
        let name = sp.file_name().ok_or_else(|| anyhow!("{} has no name", sp.display()))?;
        if twins::opens_another(&sp) {
            prog.failed += 1;
            errors.push(format!("{}: {}", sp.display(), engine::OPENS_ANOTHER));
            continue;
        }
        if sp.is_dir() {
            // Same drive and moving: one rename does it all.
            if t.is_move && same_file_case_change(&drive_root(&sp), &dest_root) && !dest.join(name).exists() {
                match fs::rename(&sp, dest.join(name)) {
                    Ok(()) => {
                        moved.push(&sp, &dest.join(name));
                        prog.copied += 1;
                        continue;
                    }
                    Err(_) => {} // fall through to copy + delete
                }
            }
            source_dirs.push(sp.clone());
            for e in WalkDir::new(&sp).follow_links(false).into_iter().filter_map(Result::ok) {
                let rel = e.path().strip_prefix(&sp)?.to_path_buf();
                if e.file_type().is_dir() {
                    dirs_to_make.push(dest.join(name).join(&rel));
                    continue;
                }
                if !e.file_type().is_file() {
                    continue;
                }
                let md = e.metadata()?;
                items.push(Item { src: e.path().to_path_buf(), dst: dest.join(name).join(rel), size: md.len() as i64, mtime: mtime_secs(&md) });
                prog.files_total += 1;
                prog.bytes_total += md.len() as i64;
            }
        } else {
            let md = fs::metadata(&sp)?;
            items.push(Item { src: sp.clone(), dst: dest.join(name), size: md.len() as i64, mtime: mtime_secs(&md) });
            prog.files_total += 1;
            prog.bytes_total += md.len() as i64;
        }
        if last_emit.elapsed() > EMIT_EVERY {
            emit(prog);
            last_emit = Instant::now();
        }
    }
    emit(prog);
    if !cancel.load(Ordering::Relaxed) {
        for d in &dirs_to_make {
            if d.exists() && !d.is_dir() {
                if errors.len() < 2000 {
                    errors.push(format!("{}: a file is in the way of this folder", d.display()));
                }
                prog.failed += 1;
                continue;
            }
            if let Err(e) = fs::create_dir_all(d) {
                if errors.len() < 2000 {
                    errors.push(format!("{}: folder could not be created: {e}", d.display()));
                }
                prog.failed += 1;
            }
        }
    }

    // Phase 2: decisions, then the copies.
    prog.phase = "copying".into();
    let mut sticky: Option<Resolution> = None;
    let total = items.len();
    struct Tag {
        src: PathBuf,
        rel: String,
    }
    let mut tasks: Vec<CopyTask<Tag>> = Vec::new();
    let mut seen_dst: std::collections::HashSet<String> = std::collections::HashSet::new();
    let lower = |p: &Path| p.to_string_lossy().to_lowercase();
    let mut names: std::collections::HashSet<String> = items.iter().map(|it| lower(&it.dst)).collect();
    for (i, it) in items.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let rel = it.dst.strip_prefix(&dest).map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| it.dst.display().to_string());
        // Two selected items with the same name would land on one file and
        // the second would silently replace the first: refuse the second.
        if !seen_dst.insert(lower(&it.dst)) {
            prog.skipped += 1;
            prog.files_done += 1;
            prog.bytes_done += it.size;
            if errors.len() < 2000 {
                errors.push(format!("{}: another selected item has the same name and was copied first; this one was skipped", it.src.display()));
            }
            continue;
        }
        // Onto itself (same path, whatever the case): nothing to do.
        if same_file_case_change(&it.src, &it.dst) {
            prog.skipped += 1;
            prog.files_done += 1;
            prog.bytes_done += it.size;
            continue;
        }
        // Same drive and moving a single file: rename when the way is clear.
        if t.is_move && same_file_case_change(&drive_root(&it.src), &dest_root) && !it.dst.exists() && !twins::opens_another(&it.src) && places.gone([&it.src, &it.dst]).is_none() {
            if let Some(parent) = it.dst.parent() {
                let _ = fs::create_dir_all(parent);
            }
            if fs::rename(&it.src, &it.dst).is_ok() {
                moved.push(&it.src, &it.dst);
                prog.copied += 1;
                prog.files_done += 1;
                prog.bytes_done += it.size;
                continue;
            }
        }
        let dst_md = fs::metadata(&it.dst).ok();
        let existing = engine::compare(it.size, it.mtime, dst_md.as_ref().map(|m| (m.len() as i64, mtime_secs(m))));
        let mut res = engine::resolve(t.policy, existing);
        if res == Resolution::Ask {
            res = match sticky {
                Some(r) => r,
                None => {
                    let md = dst_md.as_ref().expect("a conflict has a destination file");
                    let q = ConflictQuestion {
                        id: uuid::Uuid::new_v4().to_string(),
                        op_id: key.to_string(),
                        rel: rel.clone(),
                        incoming: FileFacts { path: it.src.display().to_string(), size: it.size, mtime: it.mtime },
                        existing: FileFacts { path: it.dst.display().to_string(), size: md.len() as i64, mtime: mtime_secs(md) },
                        existing_newer: existing == Existing::Newer,
                        remaining: (total - i - 1) as i64,
                    };
                    let answer = app.ask_conflict(&q, cancel);
                    let r = match answer.choice.as_str() {
                        "replace" => Resolution::Replace,
                        "keep_both" => Resolution::KeepBoth,
                        "cancel" => {
                            cancel.store(true, Ordering::Relaxed);
                            return Err(Cancelled.into());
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
                // A second name is free on the disk and among the selected.
                let (dst, was) = if res == Resolution::KeepBoth {
                    let free = engine::unique_name(&it.dst, &|p| names.contains(&lower(p)));
                    names.insert(lower(&free));
                    (free, None)
                } else {
                    (it.dst.clone(), dst_md.as_ref().map(|m| (m.len() as i64, mtime_secs(m))))
                };
                tasks.push(CopyTask {
                    name: rel.clone(),
                    // The original goes for good: its copy is always read back.
                    sure: t.is_move,
                    tag: Tag { src: it.src.clone(), rel },
                    src: it.src,
                    check: Some(engine::as_decided(dst.clone(), was)),
                    dst,
                    size: it.size,
                    mtime: it.mtime,
                    known_hash: None,
                    on_existing: OnExisting::Trash { root: trash_root.clone(), stamp: stamp.clone() },
                });
            }
            Resolution::Skip | Resolution::Conflict => {
                if res == Resolution::Conflict {
                    prog.conflicts += 1;
                    if errors.len() < 2000 {
                        errors.push(format!("{rel}: the copy at the destination is newer and was left untouched"));
                    }
                } else {
                    prog.skipped += 1;
                }
                prog.files_done += 1;
                prog.bytes_done += it.size;
            }
            Resolution::Ask => unreachable!(),
        }
        if last_emit.elapsed() > EMIT_EVERY {
            emit(prog);
            last_emit = Instant::now();
        }
    }

    // The whole batch must fit before the first byte moves.
    let needed: u64 = tasks.iter().map(|t| t.size.max(0) as u64).sum();
    engine::check_free_space(&dest, needed)?;

    let base = prog.bytes_done;
    let moved = crate::meter::Meter::default();
    let mut moved_sources: Vec<(PathBuf, PathBuf, i64, i64)> = Vec::new();
    let mut denied: Vec<CopyItem> = Vec::new();
    engine::run_copies(tasks, &places, opts, cancel, pause, &moved, |event| {
        if let Some(o) = event {
            match o.result {
                Ok(_) => {
                    prog.copied += 1;
                    if t.is_move {
                        moved_sources.push((o.tag.src, o.dst, o.size, o.mtime));
                    }
                }
                Err(e) if e.is::<Cancelled>() => {}
                Err(e) => {
                    prog.failed += 1;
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
            moved.fill(prog, base, pause.load(Ordering::Relaxed));
            emit(prog);
            last_emit = Instant::now();
        }
    });
    moved.fill(prog, base, true);
    if !denied.is_empty() {
        app.denied(&DeniedFiles { op_id: key.to_string(), items: denied, is_move: t.is_move, verify: opts.verify, trash_root: trash_root.display().to_string() });
    }

    // Phase 3: a move removes what was copied, then the emptied folders.
    if t.is_move && !cancel.load(Ordering::Relaxed) && !moved_sources.is_empty() {
        prog.phase = "removing".into();
        for (s, dst, size, mtime) in moved_sources {
            while pause.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
            }
            // Stopped: what is copied stays copied, the other originals too.
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled.into());
            }
            if last_emit.elapsed() > EMIT_EVERY {
                prog.current = s.display().to_string();
                emit(prog);
                last_emit = Instant::now();
            }
            if let Err(e) = engine::remove_moved(&s, &dst, size, mtime, &places) {
                prog.failed += 1;
                if errors.len() < 2000 {
                    errors.push(format!("{}: copied, but the original could not be removed: {e}", s.display()));
                }
            }
        }
        // Only folders emptied by this move go; a move that copied nothing
        // leaves the source tree alone.
        for d in source_dirs {
            let mut dirs: Vec<PathBuf> = WalkDir::new(&d).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_dir()).map(|e| e.into_path()).collect();
            dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
            for dir in dirs {
                let _ = fs::remove_dir(&dir); // only when empty
            }
        }
    }
    Ok(())
}

/// Quick-scan every registered location a transfer touched.
/// The record follows what was moved; the scan afterwards would not always
/// know which file it was. Many at a time: each write asks for all drives.
struct Moved<'a> {
    app: &'a AppHandle,
    list: Vec<(PathBuf, PathBuf)>,
    since: std::time::Instant,
}

impl Moved<'_> {
    fn push(&mut self, from: &Path, to: &Path) {
        self.list.push((from.into(), to.into()));
        if self.list.len() >= 500 || self.since.elapsed().as_secs() >= 2 {
            self.write();
        }
    }

    fn write(&mut self) {
        self.since = std::time::Instant::now();
        let list = std::mem::take(&mut self.list);
        if list.is_empty() {
            return;
        }
        if let Err(e) = self.app.state::<crate::AppState>().db.conn().and_then(|mut c| crate::names::on_disk(&mut c, &list)) {
            eprintln!("{} moves are not on record yet: {e}", list.len());
        }
    }
}

impl Drop for Moved<'_> {
    fn drop(&mut self) {
        self.write();
    }
}

fn rescan_touched(app: &AppHandle, t: &Transfer) {
    let mut touched: Vec<String> = vec![t.dest_dir.clone()];
    touched.extend(t.sources.iter().cloned());
    rescan_paths(app, &touched);
}

/// Quick-scan every online registered location that holds one of `touched`.
pub fn rescan_paths(app: &AppHandle, touched: &[String]) {
    let Some(state) = app.try_state::<AppState>() else { return };
    let Ok(conn) = state.db.conn() else { return };
    let Ok(mut locs) = db::list_locations(&conn) else { return };
    drop(conn);
    let disks = locations::list_disks();
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
        if !l.online || l.kind == crate::roles::IGNORED {
            continue;
        }
        let root = Path::new(&l.root_path);
        if touched.iter().any(|p| Path::new(p).starts_with(root)) {
            let _ = ops::start_scan(app, l.clone(), false);
        }
    }
}

/// `rel` under `root`, or the closest folder above it that exists. None when
/// the root itself is away or `rel` would leave it.
pub fn nearest(root: &Path, rel: &str) -> Option<PathBuf> {
    let rel = PathBuf::from(rel.replace('/', "\\"));
    if !rel.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    let full = if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rel) };
    full.ancestors().take_while(|p| p.starts_with(root)).find(|p| p.exists()).map(|p| p.to_path_buf())
}

/// Reveal a path in Explorer.
pub fn reveal(app: &AppHandle, path: &str) -> Result<()> {
    use tauri_plugin_opener::OpenerExt;
    let p = checked(path)?;
    if p.is_dir() {
        app.opener().open_path(p.to_string_lossy().to_string(), None::<&str>).map_err(|e| anyhow!(e.to_string()))
    } else {
        app.opener().reveal_item_in_dir(&p).map_err(|e| anyhow!(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearest_stays_inside_the_drive() {
        let dir = std::env::temp_dir().join(format!("vault-backup-near-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("a\\b")).unwrap();
        assert_eq!(nearest(&dir, "a/b/new/x.txt"), Some(dir.join("a\\b")));
        assert_eq!(nearest(&dir, ""), Some(dir.clone()));
        assert_eq!(nearest(&dir, "../other"), None);
        assert_eq!(nearest(&dir, "C:/Windows"), None);
        assert_eq!(nearest(&dir.join("gone"), "a"), None);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn drive_roots_and_trash_delete() {
        assert_eq!(drive_root(Path::new("E:\\Pictures\\a.jpg")), PathBuf::from("E:\\"));
        assert_eq!(drive_root(Path::new("\\\\nas\\share\\x\\y")), PathBuf::from("\\\\nas\\share\\"));
        let dir = std::env::temp_dir().join(format!("vault-backup-files-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("a/b/f.txt"), b"hello").unwrap();
        fs::write(dir.join("g.txt"), b"hi").unwrap();
        let made = make_dir(&dir.to_string_lossy(), "new folder").unwrap();
        assert!(Path::new(&made).is_dir());
        assert!(make_dir(&dir.to_string_lossy(), "new folder").is_err());
        let renamed = rename(&dir.join("g.txt").to_string_lossy(), "h.txt").unwrap();
        assert!(Path::new(&renamed).exists());
        // Inside a registered root the trash is that root's (where the
        // trash browser looks), compared without regard to case.
        let reg = dir.join("Reg");
        fs::create_dir_all(&reg).unwrap();
        fs::write(reg.join("x.txt"), b"x").unwrap();
        let lower = PathBuf::from(reg.to_string_lossy().to_lowercase()).join("x.txt");
        assert!(starts_with_ci(&lower, &reg) && !starts_with_ci(&reg, &lower));
        assert_eq!(trash_root_for(&lower, &[reg.clone(), drive_root(&dir)]), reg);
        let r = delete_to_trash(&[lower.to_string_lossy().to_string()], &[reg.clone()]).unwrap();
        assert_eq!((r.purged, r.failed), (1, 0));
        assert_eq!(crate::trash::list(&reg).unwrap().len(), 1, "trash lives under the registered root");
        let r = delete_to_trash(&[dir.join("a").to_string_lossy().to_string(), renamed.clone()], &[]).unwrap();
        assert_eq!((r.purged, r.failed, r.bytes), (2, 0, 7));
        assert!(!dir.join("a").exists());
        assert!(!Path::new(&renamed).exists());
        let root = drive_root(&dir);
        let rel = dir.strip_prefix(&root).unwrap();
        let batches = crate::trash::list(&root).unwrap();
        let mine: Vec<_> = batches.iter().filter(|b| b.base.is_empty()).collect();
        assert!(!mine.is_empty());
        // Put it back and clean up.
        let newest = mine.iter().max_by_key(|b| b.stamp.clone()).unwrap();
        let restored = crate::trash::restore(&root, "", &newest.stamp).unwrap();
        assert!(restored.restored >= 2, "{restored:?}");
        assert_eq!(fs::read(dir.join("a/b/f.txt")).unwrap(), b"hello");
        let _ = rel;
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A folder on a registered drive says what is in it, by the record; the
    /// drive is listed once; and a selection is counted either way.
    #[test]
    fn folders_say_how_much_they_hold() {
        let dir = std::env::temp_dir().join(format!("vault-backup-sums-{}", uuid::Uuid::new_v4()));
        let root = dir.join("v");
        for f in ["Trip", "Trip 2", "New"] {
            fs::create_dir_all(root.join(f)).unwrap();
        }
        fs::write(root.join("New/a.txt"), b"12345").unwrap();
        let db = db::Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        db::insert_location(&c, &Location { id: "v".into(), name: "V".into(), kind: "vault".into(), root_path: root.to_string_lossy().into(), ..Default::default() }).unwrap();
        for (rel, size) in [("trip/raw/a.cr2", 10), ("Trip/b.jpg", 5), ("Trip 2/c.jpg", 7), ("Trip0.jpg", 9)] {
            db::upsert_file(&c, "v", rel, size, 1, None, "s").unwrap();
        }
        let l = list_dir(&c, &root.to_string_lossy()).unwrap();
        let got: Vec<_> = l.entries.iter().map(|e| (e.name.as_str(), e.files, e.size)).collect();
        assert_eq!(got, [("New", None, 0), ("Trip", Some(2), 15), ("Trip 2", Some(1), 7)]);
        assert!(l.free.is_some());
        let at = |n: &str| root.join(n).to_string_lossy().to_string();
        assert_eq!(measure(&c, &[at("Trip"), at("New"), at("New/a.txt")]).unwrap(), Measure { files: 4, bytes: 25, more: false });
        let away = list_dir(&c, "vault://v").unwrap();
        assert_eq!(away.entries.iter().map(|e| (e.name.to_lowercase(), e.files, e.size)).next(), Some(("trip".into(), Some(2), 15)));
        drop(c);
        let _ = fs::remove_dir_all(&dir);
    }
}
