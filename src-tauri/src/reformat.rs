//! Formatting a registered drive without losing a file. Two ways:
//!
//! - *keep*: every file goes to another drive, is read back there, the drive
//!   is formatted, and the files come back and are read back again;
//! - *not keep*: only files that are surely on another connected vault may
//!   go; the ones that are not are copied to a vault first.
//!
//! Until the format everything is still on the drive; after it, everything is
//! in `HELD` on the other one. The catalog knows of every file where it is, so
//! a crash, a pulled cable or a refused prompt leaves a job that goes on where
//! it was. Nothing is formatted before a last look at both sides.

use crate::engine::{self, CopyTask, EngineOptions, OnExisting, Places};
use crate::locations::{MARKER, TRASH_DIR};
use crate::models::*;
use crate::scan::{mtime_secs, Cancelled};
use crate::{db, health, locations, ops, roles, twins, AppState};
use anyhow::{anyhow, bail, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};
use walkdir::WalkDir;

/// Files of a drive that is being formatted wait here, one folder per job.
/// No scan, layout check, trash list or erase looks into it.
pub const HELD: &str = ".vault-backup-held";
const NOTE: &str = "READ ME.txt";
/// Beside the files: the name of their drive, and the computer whose job it is.
const TAG: &str = "drive.txt";
const EMIT_EVERY: Duration = Duration::from_millis(300);
/// Left free on the drive that takes the files in.
const SPARE: i64 = 1 << 30;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS reformats (
    id TEXT PRIMARY KEY,
    location_id TEXT NOT NULL,
    name TEXT NOT NULL,
    root TEXT NOT NULL,
    serial TEXT NOT NULL,
    new_serial TEXT,
    hardware_id TEXT,
    volume TEXT NOT NULL DEFAULT '',
    total_bytes INTEGER NOT NULL DEFAULT 0,
    holder_id TEXT,
    fs TEXT NOT NULL,
    old_fs TEXT NOT NULL DEFAULT '',
    label TEXT NOT NULL,
    quick INTEGER NOT NULL DEFAULT 1,
    keep INTEGER NOT NULL DEFAULT 1,
    state TEXT NOT NULL,
    files INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0,
    left_files INTEGER NOT NULL DEFAULT 0,
    left_bytes INTEGER NOT NULL DEFAULT 0,
    note TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS reformat_files (
    job_id TEXT NOT NULL,
    rel TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    hash TEXT NOT NULL,
    state TEXT NOT NULL,
    other_id TEXT NOT NULL DEFAULT '',
    other_rel TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(job_id, rel)
);
";

const COLS: &str = "id, location_id, name, root, serial, new_serial, hardware_id, volume, total_bytes, holder_id, fs, old_fs, label, quick, keep, state, files, bytes, left_files, left_bytes, note, created_at, updated_at";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Reformat> {
    Ok(Reformat {
        id: r.get(0)?, location_id: r.get(1)?, name: r.get(2)?, root: r.get(3)?, serial: r.get(4)?, new_serial: r.get(5)?, hardware_id: r.get(6)?, volume: r.get(7)?,
        total_bytes: r.get(8)?, holder_id: r.get(9)?, fs: r.get(10)?, old_fs: r.get(11)?, label: r.get(12)?, quick: r.get(13)?, keep: r.get(14)?, state: r.get(15)?,
        files: r.get(16)?, bytes: r.get(17)?, left_files: r.get(18)?, left_bytes: r.get(19)?, note: r.get(20)?, created_at: r.get(21)?, updated_at: r.get(22)?,
    })
}

/// On the disk when it returns, with every file noted before it: after a
/// power cut the catalog must not be behind the drives.
pub fn save(c: &Connection, j: &mut Reformat) -> Result<()> {
    j.updated_at = db::now();
    c.pragma_update(None, "synchronous", "FULL")?;
    let r = write(c, j);
    c.pragma_update(None, "synchronous", "NORMAL")?;
    know(c);
    r
}

fn write(c: &Connection, j: &Reformat) -> Result<()> {
    c.execute(
        &format!("INSERT OR REPLACE INTO reformats({COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)"),
        params![j.id, j.location_id, j.name, j.root, j.serial, j.new_serial, j.hardware_id, j.volume, j.total_bytes, j.holder_id, j.fs, j.old_fs, j.label, j.quick, j.keep, j.state, j.files, j.bytes, j.left_files, j.left_bytes, j.note, j.created_at, j.updated_at],
    )?;
    Ok(())
}

pub fn get(c: &Connection, id: &str) -> Result<Option<Reformat>> {
    Ok(c.query_row(&format!("SELECT {COLS} FROM reformats WHERE id=?1"), params![id], row).optional()?)
}

/// Jobs that are not over, the oldest first.
pub fn open_jobs(c: &Connection) -> Result<Vec<Reformat>> {
    let mut st = c.prepare(&format!("SELECT {COLS} FROM reformats WHERE state NOT IN ('done', 'left') ORDER BY created_at"))?;
    let rows = st.query_map([], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

/// The open job this place takes part in, as the drive or as the one that
/// holds the files.
pub fn tied(c: &Connection, location_id: &str) -> Result<Option<Reformat>> {
    Ok(open_jobs(c)?.into_iter().find(|j| j.location_id == location_id || j.holder_id.as_deref() == Some(location_id)))
}

// -------------------------------------------------------- hands off, others

/// Volumes whose files are on their way: a scan would take them for lost.
/// Known without the catalog, because every operation asks.
static AWAY: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The places that hold files of a job.
static WAITS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Read the list again, at the start and after every change of a job.
pub fn know(c: &Connection) {
    let jobs = open_jobs(c).unwrap_or_default();
    let waits = db::list_locations(c).unwrap_or_default().into_iter().filter(|l| jobs.iter().any(|j| j.holder_id.as_deref() == Some(l.id.as_str()))).map(|l| PathBuf::from(l.root_path)).collect();
    *WAITS.lock().unwrap_or_else(|e| e.into_inner()) = waits;
    let list = jobs.into_iter().filter(|j| matches!(j.state.as_str(), "formatting" | "back")).flat_map(|j| [Some(j.serial), j.new_serial]).flatten().collect();
    *AWAY.lock().unwrap_or_else(|e| e.into_inner()) = list;
}

/// Is this a drive whose files wait on another one?
pub fn files_are_away(path: &Path) -> bool {
    let list = AWAY.lock().unwrap_or_else(|e| e.into_inner()).clone();
    !list.is_empty() && health::volume_serial(&crate::files::drive_root(path).to_string_lossy()).is_some_and(|s| list.contains(&s))
}

// ------------------------------------------------------------- real drives

/// What touches the drive itself; tests use folders.
pub trait Hands {
    /// The volume this path is on.
    fn serial(&self, path: &Path) -> Option<String>;
    /// Is the volume at `job.root`, with another serial number, the one the
    /// job is about after its format?
    fn after(&self, job: &Reformat) -> Is;
    /// Did a format of it begin and break off, so that no file system is left?
    fn broke_off(&self, job: &Reformat) -> bool;
    fn format(&self, job: &Reformat, typed: &str) -> Result<()>;
}

#[derive(Clone, Copy, PartialEq)]
pub enum Is {
    Another,
    /// The same disk, or the same size where a stick tells no number: it has
    /// to be empty as well.
    Likely,
    /// The same partition.
    Same,
}

pub struct Windows;

impl Hands for Windows {
    fn serial(&self, path: &Path) -> Option<String> {
        health::volume_serial(&crate::files::drive_root(path).to_string_lossy())
    }
    fn after(&self, job: &Reformat) -> Is {
        health::invalidate();
        let disks = locations::list_disks();
        // The drive it was still is one: this is another.
        if disks.iter().any(|d| d.volume_serial.as_deref() == Some(job.serial.as_str())) {
            return Is::Another;
        }
        if !job.volume.is_empty() && health::volume_name(&job.root).as_ref() == Some(&job.volume) {
            return Is::Same;
        }
        let size = disks.iter().find(|d| d.mount_point.eq_ignore_ascii_case(&job.root)).is_some_and(|d| (d.total_bytes as i64 - job.total_bytes).abs() <= job.total_bytes / 20);
        let disk = job.hardware_id.is_none() || health::disk_at(&health::physical_disks(), &job.root).is_some_and(|p| p.serial == job.hardware_id);
        if size && disk { Is::Likely } else { Is::Another }
    }
    fn broke_off(&self, job: &Reformat) -> bool {
        // A locked or damaged drive tells no serial number either.
        began(&job.id) && !job.volume.is_empty() && health::volume_name(&job.root).as_ref() == Some(&job.volume) && health::has_no_file_system(&job.root)
    }
    fn format(&self, job: &Reformat, typed: &str) -> Result<()> {
        let op = crate::drives::DriveOp::Format { letter: job.root.chars().take(1).collect(), fs: job.fs.clone(), label: job.label.clone(), quick: job.quick, job: Some(job.id.clone()) };
        let r = crate::worker::run_elevated(&crate::worker::WorkerJob::Drive { op, typed: Some(typed.to_string()) })?;
        if !r.ok {
            bail!("{}", r.message);
        }
        Ok(())
    }
}

/// Asked again by the administrator worker, from the catalog, right before
/// it formats: this job, this volume, every file accounted for.
pub fn may_format(c: &Connection, id: &str, letter: char, fs: &str, typed: Option<&str>) -> Result<()> {
    let mut locs = db::list_locations(c)?;
    let disks = locations::list_disks();
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    allowed(&Look { conn: c, locs: &locs, hands: &Windows }, id, letter, fs, typed)?;
    // What still is on its way to the drives with the copies.
    #[cfg(windows)]
    for l in locs.iter().filter(|l| l.online && !l.root_path.starts_with(letter)) {
        let drive = format!("\\\\.\\{}:", l.root_path.chars().next().unwrap_or('?'));
        let _ = fs::File::options().read(true).write(true).open(drive).and_then(|f| f.sync_all());
    }
    Ok(())
}

/// Written by the worker right before it formats, so that a drive without a
/// file system is known to be one a format left behind.
fn began_file(id: &str) -> Result<PathBuf> {
    Ok(crate::worker::jobs_dir()?.join(format!("{id}.began")))
}

pub fn begin(id: &str) -> Result<()> {
    fs::File::create(began_file(id)?)?.sync_all()?;
    Ok(())
}

fn began(id: &str) -> bool {
    began_file(id).is_ok_and(|p| p.is_file())
}

fn forget_begin(id: &str) {
    if let Ok(p) = began_file(id) {
        let _ = fs::remove_file(p);
    }
}

fn allowed(look: &Look, id: &str, letter: char, fs: &str, typed: Option<&str>) -> Result<()> {
    let c = look.conn;
    let j = get(c, id)?.ok_or_else(|| anyhow!("there is no such job"))?;
    if j.state != "formatting" {
        bail!("the files on it are not safe elsewhere yet");
    }
    if !j.root.starts_with(letter) || !j.fs.eq_ignore_ascii_case(fs) {
        bail!("this is not the drive or the type that was agreed on");
    }
    if !typed.is_some_and(|t| same_name(t, &j.name)) {
        bail!("type the drive's name ({}) to confirm the format", j.name);
    }
    let is_it = |j: &Reformat| match look.hands.serial(Path::new(&j.root)) {
        Some(s) if s == j.serial => Ok(true),
        Some(_) => bail!("another drive has this letter now"),
        None if look.hands.broke_off(j) => Ok(false),
        None => bail!("Windows cannot read this drive; unlock or repair it first"),
    };
    let list = if is_it(&j)? { still_as_listed(c, &j)? } else { kept(c, id)?.into_values().collect() };
    if list.len() as i64 != j.files {
        bail!("not every file on it is accounted for");
    }
    look.copies_are_there(&j, list)?;
    // All that took a while: the job may have been called off meanwhile.
    is_it(&j)?;
    if get(c, id)?.is_none_or(|j| j.state != "formatting") {
        bail!("it was called off");
    }
    Ok(())
}

/// Every file that is on the drive now was on it when its copy was made, and
/// is the same. Seconds pass while Windows asks for permission.
fn still_as_listed(c: &Connection, j: &Reformat) -> Result<Vec<Kept>> {
    let root = Path::new(&j.root);
    let kind: String = c.query_row("SELECT kind FROM locations WHERE id=?1", params![j.location_id], |r| r.get(0))?;
    let (files, _) = walk(root, &crate::layout::location_root_for(&kind, root), &j.fs, &AtomicBool::new(false))?;
    let mut known = kept(c, &j.id)?;
    if files.len() != known.len() {
        bail!("files came or went on {} meanwhile", j.name);
    }
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let k = known.remove(&f.rel).ok_or_else(|| anyhow!("{} is new on {}", f.rel, j.name))?;
        if k.item != f && k.item != as_it_is(root, &f)? {
            bail!("{} changed on {} meanwhile", f.rel, j.name);
        }
        out.push(k);
    }
    Ok(out)
}

pub fn same_name(typed: &str, name: &str) -> bool {
    !name.trim().is_empty() && typed.trim().to_lowercase() == name.trim().to_lowercase()
}

// --------------------------------------------------------------- the files

#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    rel: String,
    size: i64,
    mtime: i64,
}

struct Kept {
    item: Item,
    hash: String,
    state: String,
    other_id: String,
    other_rel: String,
}

fn kept(c: &Connection, id: &str) -> Result<HashMap<String, Kept>> {
    let mut st = c.prepare("SELECT rel, size, mtime, hash, state, other_id, other_rel FROM reformat_files WHERE job_id=?1")?;
    let rows = st.query_map(params![id], |r| Ok(Kept { item: Item { rel: r.get(0)?, size: r.get(1)?, mtime: r.get(2)? }, hash: r.get(3)?, state: r.get(4)?, other_id: r.get(5)?, other_rel: r.get(6)? }))?;
    let mut map = HashMap::new();
    for k in rows {
        let k = k?;
        map.insert(k.item.rel.clone(), k);
    }
    Ok(map)
}

fn note_file(c: &Connection, id: &str, it: &Item, hash: &str, state: &str, other: Option<(&str, &str)>) -> Result<()> {
    let (other_id, other_rel) = other.unwrap_or_default();
    c.execute("INSERT OR REPLACE INTO reformat_files(job_id, rel, size, mtime, hash, state, other_id, other_rel) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)", params![id, it.rel, it.size, it.mtime, hash, state, other_id, other_rel])?;
    Ok(())
}

fn at(root: &Path, rel: &str) -> PathBuf {
    root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR))
}

/// Windows' own, made anew on every volume.
fn is_windows_own(name: &str) -> bool {
    name.eq_ignore_ascii_case("$RECYCLE.BIN") || name.eq_ignore_ascii_case("System Volume Information")
}

/// Everything on the drive, the app's trash too. Anything that could not be
/// read, or that a copy would not carry over, ends it: a format forgives
/// nothing.
fn walk(root: &Path, loc_root: &Path, fs: &str, cancel: &AtomicBool) -> Result<(Vec<Item>, Vec<String>)> {
    let marker = loc_root.join(MARKER);
    let (mut files, mut dirs, mut names) = (Vec::new(), Vec::new(), HashSet::new());
    let own = |e: &walkdir::DirEntry| e.depth() == 1 && is_windows_own(&e.file_name().to_string_lossy());
    for e in WalkDir::new(root).min_depth(1).follow_links(false).into_iter().filter_entry(|e| !own(e)) {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let e = e.map_err(|e| anyhow!("{} cannot be read, so nothing is formatted: {}", e.path().unwrap_or(root).display(), e.io_error().map_or_else(|| e.to_string(), |i| i.to_string())))?;
        let path = e.path();
        let rel = path.strip_prefix(root)?.to_str().ok_or_else(|| anyhow!("{}: this name cannot be copied; rename it first", path.display()))?.replace('\\', "/");
        let is_file = e.file_type().is_file();
        if is_file && (is_same_path(path, &marker) || is_half_a_copy(&e.file_name().to_string_lossy())) {
            continue;
        }
        if !is_file && !e.file_type().is_dir() {
            bail!("{} is a link; a copy would not keep it. Remove it first", path.display());
        }
        let name = e.file_name().to_string_lossy();
        if name.ends_with(['.', ' ']) {
            bail!("{}: Windows cannot copy a name that ends with a dot or a space; rename it first", path.display());
        }
        if !names.insert(rel.to_lowercase()) {
            bail!("{}: another name here differs only in capitals; rename one first", path.display());
        }
        if is_file {
            let md = e.metadata()?;
            if !fs.eq_ignore_ascii_case("NTFS") && is_encrypted(&md) {
                bail!("{} is encrypted by Windows, which only NTFS can hold", path.display());
            }
            files.push(Item { rel, size: md.len() as i64, mtime: mtime_secs(&md) });
        } else {
            dirs.push(rel);
        }
    }
    Ok((files, dirs))
}

/// The name the engine gives a copy until it is whole; anything else that ends
/// like it is the owner's.
fn is_half_a_copy(name: &str) -> bool {
    name.strip_suffix(".vbtmp").is_some_and(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_same_path(a: &Path, b: &Path) -> bool {
    crate::files::starts_with_ci(a, b) && crate::files::starts_with_ci(b, a)
}

/// `rel` as seen from a folder of the drive; the drive itself is "".
fn inside<'a>(below: &str, rel: &'a str) -> Option<&'a str> {
    if below.is_empty() {
        return Some(rel);
    }
    rel.get(..below.len()).filter(|h| h.eq_ignore_ascii_case(below)).and_then(|_| rel[below.len()..].strip_prefix('/'))
}

/// What FAT32 and exFAT cannot hold, found before anything is copied.
fn fits_type(files: &[Item], dirs: &[String], fs: &str) -> Result<()> {
    if fs.eq_ignore_ascii_case("NTFS") {
        return Ok(());
    }
    // 1980, and a day for the time zones.
    if let Some(old) = files.iter().find(|f| f.mtime < 315_619_200) {
        bail!("{} is dated before 1980, which {fs} cannot hold; choose NTFS", old.rel);
    }
    if fs.eq_ignore_ascii_case("FAT32") {
        if let Some(big) = files.iter().find(|f| f.size > u32::MAX as i64) {
            bail!("{} is larger than 4 GB, which FAT32 cannot hold; choose exFAT or NTFS", big.rel);
        }
        let mut places: HashMap<&str, usize> = HashMap::new();
        for rel in files.iter().map(|f| f.rel.as_str()).chain(dirs.iter().map(String::as_str)) {
            let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
            let n = places.entry(dir).or_default();
            *n += 1 + name.encode_utf16().count().div_ceil(13);
            if *n > 65_000 {
                bail!("{dir} holds more names than FAT32 allows in one folder; choose exFAT or NTFS");
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn is_encrypted(md: &fs::Metadata) -> bool {
    std::os::windows::fs::MetadataExt::file_attributes(md) & 0x4000 != 0
}

#[cfg(not(windows))]
fn is_encrypted(_md: &fs::Metadata) -> bool {
    false
}

/// What the folder says about a file can be behind (hard links, files that
/// are open): the file itself has the last word.
fn as_it_is(root: &Path, it: &Item) -> Result<Item> {
    let md = fs::metadata(at(root, &it.rel)).map_err(|e| anyhow!("{}: {e}", it.rel))?;
    Ok(Item { rel: it.rel.clone(), size: md.len() as i64, mtime: mtime_secs(&md) })
}

fn is_whole(path: &Path, size: i64, mtime: i64) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() as i64 == size && (mtime_secs(&m) - mtime).abs() <= engine::MTIME_TOLERANCE)
}

/// What a cluster of this type holds on a drive this large: small files take
/// one each.
fn cluster(fs: &str, total: i64) -> i64 {
    match fs.to_uppercase().as_str() {
        "EXFAT" if total > 32 << 30 => 128 << 10,
        "EXFAT" | "FAT32" => 32 << 10,
        _ if total > 16 << 40 => 64 << 10,
        _ => 4 << 10,
    }
}

fn takes(sizes: impl Iterator<Item = i64>, cluster: i64) -> i64 {
    // And its place in the folder.
    sizes.map(|s| (s.max(0) + cluster - 1) / cluster * cluster + 1024).sum()
}

// ----------------------------------------------------------------- the job

/// Everything one step needs.
pub struct Run<'a> {
    pub conn: &'a Connection,
    pub locs: &'a [Location],
    pub hands: &'a dyn Hands,
    pub opts: &'a EngineOptions,
    pub cancel: &'a AtomicBool,
    pub pause: &'a AtomicBool,
    pub prog: &'a mut JobProgress,
    pub errors: &'a mut Vec<String>,
    pub tell: &'a mut dyn FnMut(&JobProgress),
}

/// What is where, asked by the app and once more by the administrator worker.
struct Look<'a> {
    conn: &'a Connection,
    locs: &'a [Location],
    hands: &'a dyn Hands,
}

impl<'a> Look<'a> {
    fn loc(&self, id: &str) -> Result<&'a Location> {
        let l = self.locs.iter().find(|l| l.id == id).ok_or_else(|| anyhow!("a drive of this job is not registered any more"))?;
        if !l.online {
            bail!("connect {} first", l.name);
        }
        Ok(l)
    }

    /// Where the files wait.
    fn held(&self, j: &Reformat) -> Result<PathBuf> {
        let h = self.loc(j.holder_id.as_deref().ok_or_else(|| anyhow!("choose a drive for the files first"))?)?;
        Ok(held_dir(Path::new(&h.root_path), &j.id).join("files"))
    }

    /// Not a folder on the volume that is formatted.
    fn is_another(&self, j: &Reformat, l: &Location) -> bool {
        let s = self.hands.serial(Path::new(&l.root_path));
        l.id != j.location_id && s.is_some_and(|s| s != j.serial)
    }

    /// Is the copy of this file where the job says?
    fn is_safe(&self, j: &Reformat, k: &Kept, held: Option<&Path>) -> bool {
        match k.state.as_str() {
            "held" => held.is_some_and(|h| is_whole(&at(h, &k.item.rel), k.item.size, k.item.mtime)),
            "elsewhere" => {
                // Its date is its own; the record has to agree with the disk,
                // and nobody may have found it damaged.
                self.loc(&k.other_id).ok().filter(|l| self.is_another(j, l)).is_some_and(|l| {
                    let recorded: Option<(i64, i64)> = self.conn.query_row("SELECT size, mtime FROM files WHERE location_id=?1 AND rel_path=?2", params![l.id, k.other_rel], |r| Ok((r.get(0)?, r.get(1)?))).optional().ok().flatten();
                    recorded.is_some_and(|(s, m)| s == k.item.size && is_whole(&at(Path::new(&l.root_path), &k.other_rel), s, m)) && !db::has_mismatch(self.conn, &l.id, &k.other_rel).unwrap_or(true)
                })
            }
            _ => false,
        }
    }

    fn copies_are_there(&self, j: &Reformat, list: Vec<Kept>) -> Result<()> {
        let held = if j.holder_id.is_some() { Some(self.held(j)?) } else { None };
        if let Some(h) = &j.holder_id {
            if !self.is_another(j, self.loc(h)?) {
                bail!("the files need another drive to wait on");
            }
        }
        for k in list {
            if !self.is_safe(j, &k, held.as_deref()) {
                bail!("the copy of {} is not where it was put", k.item.rel);
            }
        }
        Ok(())
    }
}

impl<'a> Run<'a> {
    fn look(&self) -> Look<'a> {
        Look { conn: self.conn, locs: self.locs, hands: self.hands }
    }

    fn loc(&self, id: &str) -> Result<&'a Location> {
        self.look().loc(id)
    }

    /// The drive still is the one the job started with, not formatted.
    fn is_old(&self, j: &Reformat) -> Result<()> {
        match self.hands.serial(Path::new(&j.root)) {
            Some(s) if s == j.serial => Ok(()),
            _ => bail!("{} is not connected as {} any more", j.name, j.root),
        }
    }

    fn say(&mut self, phase: &str) {
        self.prog.phase = phase.into();
        self.prog.current.clear();
        self.prog.step.clear();
        (self.prog.files_done, self.prog.files_total, self.prog.bytes_done, self.prog.bytes_total) = (0, 0, 0, 0);
        (self.prog.work_done, self.prog.work_total, self.prog.rate, self.prog.eta_secs) = (0, 0, 0, None);
        (self.prog.current_size, self.prog.current_done) = (0, 0);
        (self.tell)(self.prog);
    }

    /// Bring every file of the drive to safety. Ends with the job "ready", or
    /// "short" when files need a drive to go to that was not chosen yet.
    pub fn save_files(&mut self, j: &mut Reformat) -> Result<()> {
        self.is_old(j)?;
        self.say("scanning");
        let root = PathBuf::from(&j.root);
        let loc = self.loc(&j.location_id)?.clone();
        let (files, dirs) = walk(&root, Path::new(&loc.root_path), &j.fs, self.cancel)?;
        if j.keep {
            fits_type(&files, &dirs, &j.fs)?;
        }
        if j.keep && takes(files.iter().map(|f| f.size), cluster(&j.fs, j.total_bytes)) + dirs.len() as i64 * cluster(&j.fs, j.total_bytes) > j.total_bytes / 100 * 99 {
            bail!("the files would not all fit back on it as {}: many small ones take more room there", j.fs);
        }
        (j.files, j.bytes) = (files.len() as i64, files.iter().map(|f| f.size).sum());
        save(self.conn, j)?;

        // What an earlier round saved counts while the file is still the same.
        let mut known = kept(self.conn, &j.id)?;
        let held = if j.holder_id.is_some() { Some(self.look().held(j)?) } else { None };
        let mut todo: Vec<Item> = Vec::new();
        for f in files {
            match known.remove(&f.rel) {
                Some(k) if k.item == f && self.look().is_safe(j, &k, held.as_deref()) => {}
                _ => todo.push(f),
            }
        }
        // Gone from the drive since. Their copies are not thrown away: they go
        // to the other drive's trash with the rest, and it is said.
        let gone = known.values().filter(|k| k.state == "held").count();
        for rel in known.keys() {
            self.conn.execute("DELETE FROM reformat_files WHERE job_id=?1 AND rel=?2", params![j.id, rel])?;
        }
        if !j.keep {
            todo = self.find_elsewhere(j, &loc, todo)?;
        }
        (j.left_files, j.left_bytes) = (todo.len() as i64, todo.iter().map(|f| f.size).sum());
        if !todo.is_empty() {
            let Some(held) = held else {
                j.state = "short".into();
                return save(self.conn, j);
            };
            j.state = "saving".into();
            save(self.conn, j)?;
            self.copy_out(j, &root, &held, todo)?;
        }
        if let (true, Some(id)) = (j.keep, j.holder_id.clone()) {
            // Empty folders come back too.
            let held = held_dir(Path::new(&self.loc(&id)?.root_path), &j.id).join("files");
            for d in &dirs {
                fs::create_dir_all(at(&held, d))?;
            }
        }
        self.say("checking");
        self.all_safe(j)?;
        (j.left_files, j.left_bytes) = (0, 0);
        j.state = "ready".into();
        j.note = if gone > 0 { format!("{gone} file{} copied earlier {} not on the drive any more; what was copied will be in the other drive's trash", if gone == 1 { "" } else { "s" }, if gone == 1 { "is" } else { "are" }) } else { String::new() };
        save(self.conn, j)
    }

    /// Files that a connected vault has as well, by their checksums. The rest
    /// comes back.
    fn find_elsewhere(&mut self, j: &Reformat, loc: &Location, files: Vec<Item>) -> Result<Vec<Item>> {
        self.say("comparing");
        let others: Vec<Location> = self.locs.iter().filter(|l| l.online && l.checked && matches!(l.kind.as_str(), "vault" | "staging") && self.look().is_another(j, l)).cloned().collect();
        let below = Path::new(&loc.root_path).strip_prefix(&j.root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        let turn = crate::lanes::Turn::ask(crate::lanes::Kind::Copy, crate::lanes::of(others.iter().map(|l| Path::new(&l.root_path)).chain([Path::new(&j.root)])));
        let (cancel, pause) = (self.cancel, self.pause);
        while turn.take().is_err() {
            if !turn.wait(cancel, &|| pause.load(Ordering::Relaxed), &mut |_| {}) {
                return Err(Cancelled.into());
            }
        }
        (self.prog.files_total, self.prog.bytes_total, self.prog.work_total) = (files.len() as i64, files.iter().map(|f| f.size).sum(), 0);
        let mut last = Instant::now();
        let mut left = Vec::new();
        crate::lanes::while_going(&turn, pause, |closed| -> Result<()> {
            for f in files {
                if cancel.load(Ordering::Relaxed) {
                    return Err(Cancelled.into());
                }
                self.prog.files_done += 1;
                self.prog.bytes_done += f.size;
                if last.elapsed() > EMIT_EVERY {
                    self.prog.current.clone_from(&f.rel);
                    (self.tell)(self.prog);
                    last = Instant::now();
                }
                match self.twin_of(j, &others, &below, &f, cancel, closed)? {
                    Some((hash, id, rel)) => note_file(self.conn, &j.id, &f, &hash, "elsewhere", Some((&id, &rel)))?,
                    None => left.push(f),
                }
            }
            Ok(())
        })?;
        Ok(left)
    }

    /// The same content on another drive: checksum, place and path.
    fn twin_of(&self, j: &Reformat, others: &[Location], below: &str, f: &Item, cancel: &AtomicBool, pause: &AtomicBool) -> Result<Option<(String, String, String)>> {
        let mut st = self.conn.prepare_cached("SELECT location_id, rel_path, mtime FROM files WHERE size=?1")?;
        let same_size: Vec<(String, String, i64)> = st.query_map(params![f.size], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        let mut mine: Option<String> = None;
        for (id, rel, mtime) in same_size {
            let Some(l) = others.iter().find(|l| l.id == id) else { continue };
            let path = at(Path::new(&l.root_path), &rel);
            if !is_whole(&path, f.size, mtime) || twins::opens_another(&path) || db::has_mismatch(self.conn, &id, &rel)? {
                continue;
            }
            let read = |p: &Path| crate::stream::hash_from_disk(p, cancel, pause, &mut |_| {});
            if mine.is_none() {
                let rel = inside(below, &f.rel);
                let recorded: Option<Option<String>> = match rel {
                    Some(rel) => self.conn.query_row("SELECT hash FROM files WHERE location_id=?1 AND rel_path=?2 AND size=?3 AND mtime=?4", params![j.location_id, rel, f.size, f.mtime], |r| r.get(0)).optional()?,
                    None => None,
                };
                mine = Some(match recorded.flatten() {
                    Some(h) => h,
                    None => read(&at(Path::new(&j.root), &f.rel))?,
                });
            }
            // Read now, whatever the record says: it may have gone bad since,
            // and it is about to be the only one. A file that cannot be read
            // does not end the search.
            let theirs = match read(&path) {
                Ok(h) => h,
                Err(e) if e.is::<Cancelled>() => return Err(e),
                Err(_) => continue,
            };
            if Some(&theirs) == mine.as_ref() {
                return Ok(Some((theirs, id, rel)));
            }
        }
        Ok(None)
    }

    fn copy_out(&mut self, j: &mut Reformat, root: &Path, held: &Path, files: Vec<Item>) -> Result<()> {
        let holder = self.loc(j.holder_id.as_deref().unwrap_or_default())?.clone();
        if !self.look().is_another(j, &holder) {
            bail!("the files need another drive to wait on");
        }
        let top = PathBuf::from(&holder.root_path);
        let need = takes(files.iter().map(|f| f.size), 4 << 10) + SPARE;
        if engine::free_space(&top).is_some_and(|free| (free as i64) < need) {
            bail!("{} has too little room for the files", holder.name);
        }
        fs::create_dir_all(held)?;
        fs::write(held_dir(&top, &j.id).join(NOTE), format!("Vault Backup is formatting \"{}\". Its files wait here until they are back on it.\r\nDo not delete this folder: it may hold the only copies.\r\n", j.name))?;
        fs::write(held_dir(&top, &j.id).join(TAG), format!("{}\n{}\n", j.name, computer()))?;
        let places = Places::of([root, held]);
        let stamp = stamp();
        let mut tasks = Vec::new();
        for f in files {
            let f = as_it_is(root, &f)?;
            let dst = at(held, &f.rel);
            // An older state of the same file, from a round before.
            let was = fs::metadata(&dst).ok().map(|m| (m.len() as i64, mtime_secs(&m)));
            if was.is_some() {
                crate::trash::mark_planner_batch(&top, &stamp);
            }
            tasks.push(CopyTask {
                name: f.rel.clone(), src: at(root, &f.rel), size: f.size, mtime: f.mtime, known_hash: None, sure: true, tag: f,
                check: Some(engine::as_decided(dst.clone(), was)),
                on_existing: OnExisting::Trash { root: top.clone(), stamp: stamp.clone() },
                dst,
            });
        }
        let failed = self.copy(j, tasks, &places, "saving", "held")?;
        if failed > 0 {
            bail!("{failed} file{} could not be copied, so nothing is formatted", if failed == 1 { "" } else { "s" });
        }
        Ok(())
    }

    fn copy(&mut self, j: &mut Reformat, tasks: Vec<CopyTask<Item>>, places: &Places, phase: &str, state: &str) -> Result<i64> {
        self.prog.phase = phase.into();
        (self.prog.files_done, self.prog.bytes_done) = (0, 0);
        (self.prog.files_total, self.prog.bytes_total) = (tasks.len() as i64, tasks.iter().map(|t| t.size).sum());
        (self.tell)(self.prog);
        let meter = crate::meter::Meter::default();
        let (conn, cancel, pause) = (self.conn, self.cancel, self.pause);
        let mut last = Instant::now();
        let (mut failed, mut broke) = (0, None);
        // One look at the disk's own opinion per file is enough.
        engine::run_copies(tasks, places, self.opts, cancel, pause, &meter, |event| {
            if let Some(o) = event {
                let noted = o.result.and_then(|c| {
                    let hash = c.hash.ok_or_else(|| anyhow!("it was not read back"))?;
                    note_file(conn, &j.id, &o.tag, &hash, state, None)?;
                    j.left_files -= 1;
                    j.left_bytes -= o.size;
                    Ok(())
                });
                match noted {
                    Ok(()) => self.prog.copied += 1,
                    Err(e) if e.is::<Cancelled>() => {}
                    Err(e) => {
                        failed += 1;
                        self.prog.failed += 1;
                        if e.is::<engine::DriveGone>() {
                            broke = Some(e.to_string());
                        }
                        if self.errors.len() < 2000 {
                            self.errors.push(format!("{}: {e}", o.tag.rel));
                        }
                    }
                }
                self.prog.files_done += 1;
            }
            if last.elapsed() > EMIT_EVERY {
                meter.fill(self.prog, 0, pause.load(Ordering::Relaxed));
                (self.tell)(self.prog);
                last = Instant::now();
            }
        });
        meter.fill(self.prog, 0, true);
        save(conn, j)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        if let Some(why) = broke {
            bail!("{why}");
        }
        Ok(failed)
    }

    /// The last look before the drive is wiped: every file on it, as it is
    /// now, has its copy, whole, where the job says.
    fn all_safe(&self, j: &Reformat) -> Result<()> {
        self.is_old(j)?;
        self.look().copies_are_there(j, still_as_listed(self.conn, j)?)
    }

    /// Wipe the drive. The job stands on "formatting" from before the first
    /// byte is touched until the new volume was seen.
    pub fn format(&mut self, j: &mut Reformat, typed: &str) -> Result<()> {
        if !same_name(typed, &j.name) {
            bail!("Type the drive's name ({}) to confirm the format", j.name);
        }
        self.say("checking");
        let serial = self.hands.serial(Path::new(&j.root));
        if serial.is_none() {
            // An earlier format broke off: nothing to look at but the copies.
            if j.state != "formatting" || !self.hands.broke_off(j) {
                bail!("Windows cannot read {}; connect, unlock or repair it first", j.name);
            }
            self.look().copies_are_there(j, kept(self.conn, &j.id)?.into_values().collect())?;
        } else if serial.as_ref() != Some(&j.serial) {
            bail!("{} is not connected as {} any more", j.name, j.root);
        } else {
            forget_begin(&j.id);
            if let Err(e) = self.all_safe(j) {
                if !e.is::<Cancelled>() {
                    // The next round copies what is missing.
                    j.state = "saving".into();
                    j.note = e.to_string();
                    save(self.conn, j)?;
                }
                return Err(e);
            }
            j.files = self.conn.query_row("SELECT COUNT(*) FROM reformat_files WHERE job_id=?1", params![j.id], |r| r.get(0))?;
        }
        j.state = "formatting".into();
        save(self.conn, j)?;
        self.say("formatting");
        let done = self.hands.format(j, typed);
        self.after_format(j, done.err())
    }

    /// What the drive is now, whatever the tool said about it.
    pub fn after_format(&mut self, j: &mut Reformat, failed: Option<anyhow::Error>) -> Result<()> {
        let root = PathBuf::from(&j.root);
        match self.hands.serial(&root) {
            // Untouched: the prompt was refused, or it never came that far.
            Some(s) if s == j.serial => {
                j.state = "ready".into();
                save(self.conn, j)?;
                Err(failed.unwrap_or_else(|| anyhow!("Windows says it formatted {}, but it did not", j.name)))
            }
            // Never the drive it was: that one is handled above.
            Some(s) if self.is_new(j, &root) => {
                j.new_serial = Some(s);
                j.state = "back".into();
                j.note.clear();
                (j.left_files, j.left_bytes) = if j.keep { (j.files, j.bytes) } else { (0, 0) };
                save(self.conn, j)?;
                self.own(j)
            }
            _ => {
                let why = failed.map_or_else(|| format!("{} is not there as a new drive yet", j.name), |e| e.to_string());
                j.note = why.clone();
                save(self.conn, j)?;
                bail!("{why}")
            }
        }
    }

    fn is_new(&self, j: &Reformat, root: &Path) -> bool {
        match self.hands.after(j) {
            Is::Same => true,
            Is::Likely => is_empty(root),
            Is::Another => false,
        }
    }

    /// The new volume is the same registered drive.
    fn own(&self, j: &Reformat) -> Result<()> {
        let mut loc = db::get_location(self.conn, &j.location_id)?.ok_or_else(|| anyhow!("{} is not registered any more", j.name))?;
        let root = crate::layout::location_root_for(&loc.kind, Path::new(&j.root));
        fs::create_dir_all(&root)?;
        locations::write_marker(&root, &loc.id, &loc.name, &loc.kind)?;
        db::set_has_marker(self.conn, &loc.id, true)?;
        loc.root_path = root.to_string_lossy().to_string();
        loc.volume_serial.clone_from(&j.new_serial);
        loc.volume_label = Some(j.label.clone());
        db::update_location_meta(self.conn, &loc)
    }

    /// The files go back, are read back, and only then leave the other drive,
    /// for its trash.
    pub fn bring_back(&mut self, j: &mut Reformat) -> Result<()> {
        let root = PathBuf::from(&j.root);
        if j.new_serial.is_none() || self.hands.serial(&root) != j.new_serial {
            bail!("connect {} first", j.name);
        }
        // Again, in case the app ended right after the format.
        self.own(j)?;
        if !j.keep {
            db::reset_records(self.conn, &j.location_id)?;
            if j.holder_id.is_some() {
                self.settle(j)?;
            }
            return self.finish(j);
        }
        let held = self.look().held(j)?;
        // Not there: every file was back, and only the end was cut short.
        if held.is_dir() {
            for e in WalkDir::new(&held).min_depth(1).follow_links(false) {
                let e = e?;
                if e.file_type().is_dir() {
                    fs::create_dir_all(root.join(e.path().strip_prefix(&held)?))?;
                }
            }
        }
        let places = Places::of([root.as_path(), held.as_path()]);
        let batch = stamp();
        let mut tasks = Vec::new();
        for (_, k) in kept(self.conn, &j.id)? {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Cancelled.into());
            }
            let dst = at(&root, &k.item.rel);
            if k.state == "back" && is_whole(&dst, k.item.size, k.item.mtime) {
                continue;
            }
            // Written, but the app ended before it was noted.
            if is_whole(&dst, k.item.size, k.item.mtime) && self.is_same_content(&dst, &k.hash)? {
                note_file(self.conn, &j.id, &k.item, &k.hash, "back", None)?;
                continue;
            }
            // Something else has its name since the format (a folder's
            // desktop.ini): that goes to the trash.
            let was = fs::metadata(&dst).ok().map(|m| (m.len() as i64, mtime_secs(&m)));
            if was.is_some() {
                crate::trash::mark_planner_batch(&root, &batch);
            }
            tasks.push(CopyTask {
                name: k.item.rel.clone(), src: at(&held, &k.item.rel), size: k.item.size, mtime: k.item.mtime, known_hash: Some(k.hash), sure: true, tag: k.item,
                check: Some(engine::as_decided(dst.clone(), was)),
                on_existing: OnExisting::Trash { root: root.clone(), stamp: batch.clone() },
                dst,
            });
        }
        (j.left_files, j.left_bytes) = (tasks.len() as i64, tasks.iter().map(|t| t.size).sum());
        tasks.sort_by(|a, b| a.name.cmp(&b.name));
        let failed = self.copy(j, tasks, &places, "back", "back")?;
        if failed > 0 {
            bail!("{failed} file{} did not get back; the other drive still has {}", if failed == 1 { "" } else { "s" }, if failed == 1 { "it" } else { "them" });
        }
        self.say("checking");
        let rows = kept(self.conn, &j.id)?;
        if let Some(k) = rows.values().find(|k| k.state != "back" || !is_whole(&at(&root, &k.item.rel), k.item.size, k.item.mtime)) {
            bail!("{} is not back on {}; the other drive still has it", k.item.rel, j.name);
        }
        if places.gone([&root, &held]).is_some() {
            bail!("a drive went away");
        }
        // The record keeps its checksums, and every file has one now.
        let loc = db::get_location(self.conn, &j.location_id)?.ok_or_else(|| anyhow!("{} is not registered any more", j.name))?;
        let below = Path::new(&loc.root_path).strip_prefix(&root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
        for k in rows.values() {
            let rel = inside(&below, &k.item.rel);
            if let (Some(rel), Ok(md)) = (rel, fs::metadata(at(&root, &k.item.rel))) {
                self.conn.execute("UPDATE files SET size=?3, mtime=?4, hash=?5 WHERE location_id=?1 AND rel_path=?2", params![j.location_id, rel, k.item.size, mtime_secs(&md), k.hash])?;
            }
        }
        let top = PathBuf::from(&self.loc(j.holder_id.as_deref().unwrap_or_default())?.root_path);
        to_trash(&top, &j.id)?;
        self.finish(j)
    }

    /// A file that cannot be read is not: it is written again.
    fn is_same_content(&self, path: &Path, hash: &str) -> Result<bool> {
        match crate::stream::hash_from_disk(path, self.cancel, self.pause, &mut |_| {}) {
            Ok(h) => Ok(h == hash),
            Err(e) if e.is::<Cancelled>() => Err(e),
            Err(_) => Ok(false),
        }
    }

    /// The files stay on the other drive, in a folder the owner sees. What is
    /// back on the drive already goes to the trash there.
    pub fn settle(&mut self, j: &mut Reformat) -> Result<Option<PathBuf>> {
        let holder = self.loc(j.holder_id.as_deref().unwrap_or_default())?.clone();
        let top = PathBuf::from(&holder.root_path);
        let held = held_dir(&top, &j.id).join("files");
        if !held.is_dir() {
            return Ok(None);
        }
        let batch = stamp();
        let rows = kept(self.conn, &j.id)?;
        let root = Path::new(&j.root);
        let is_here = j.new_serial.is_some() && self.hands.serial(root) == j.new_serial;
        for k in rows.values().filter(|k| is_here && k.state == "back" && is_whole(&at(root, &k.item.rel), k.item.size, k.item.mtime) && at(&held, &k.item.rel).is_file()) {
            crate::trash::mark_planner_batch(&top, &batch);
            let target = at(&top.join(TRASH_DIR).join(&batch), &k.item.rel);
            if let Some(p) = target.parent() {
                fs::create_dir_all(p)?;
            }
            engine::rename_new(&at(&held, &k.item.rel), &target)?;
        }
        show(&top, &j.id, &j.name).map(Some)
    }

    pub fn finish(&mut self, j: &mut Reformat) -> Result<()> {
        self.end(j, "done", "")
    }

    /// "left": over, but the other drive has yet to be tidied. `note` says
    /// how (see `tidy_held`).
    fn end(&mut self, j: &mut Reformat, state: &str, note: &str) -> Result<()> {
        j.state = state.into();
        j.note = note.into();
        forget_begin(&j.id);
        (j.left_files, j.left_bytes) = (0, 0);
        save(self.conn, j)?;
        self.conn.execute("DELETE FROM reformat_files WHERE job_id=?1", params![j.id])?;
        Ok(())
    }

    /// Call it off. Before the format everything still is on the drive, so
    /// the copies go to the trash of the drive they are on. After it they are
    /// the only ones, and stay there as a normal folder. `leave`: also when
    /// the drive with the copies is away, perhaps for good; it is tidied when
    /// it comes back.
    pub fn call_off(&mut self, j: &mut Reformat, leave: bool) -> Result<()> {
        if let Some(Err(e)) = j.holder_id.clone().map(|id| self.loc(&id)) {
            if !leave {
                return Err(e);
            }
            let how = if self.is_old(j).is_ok() { TO_TRASH } else { TO_SHOW };
            return self.end(j, "left", how);
        }
        if self.is_old(j).is_ok() {
            if let Some(id) = j.holder_id.clone() {
                let top = PathBuf::from(&self.loc(&id)?.root_path);
                if held_dir(&top, &j.id).is_dir() {
                    to_trash(&top, &j.id)?;
                }
            }
        } else if j.holder_id.is_some() {
            // Formatted, or not to be seen: these may be the only copies.
            self.settle(j)?;
        }
        self.finish(j)
    }
}

/// What to do with the files of a job that ended without their drive.
const TO_TRASH: &str = "trash";
const TO_SHOW: &str = "show";

/// Files that wait on this drive for a job that is over, or that a lost
/// catalog no longer knows of, come out of hiding. A folder made by another
/// computer is left alone: its job is there. Returns whose files are where.
pub fn tidy_held(c: &Connection, top: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let Ok(dirs) = fs::read_dir(top.join(HELD)) else { return out };
    for d in dirs.flatten() {
        let id = d.file_name().to_string_lossy().to_string();
        let tag = fs::read_to_string(d.path().join(TAG)).unwrap_or_default();
        let mut tag = tag.lines();
        let (name, made_by) = (tag.next().unwrap_or("another drive"), tag.next().unwrap_or_default());
        let known = match get(c, &id) {
            Ok(k) => k,
            Err(_) => continue,
        };
        let how = match &known {
            Some(j) if j.state == "left" && j.note == TO_TRASH => TO_TRASH,
            Some(j) if matches!(j.state.as_str(), "left" | "done") => TO_SHOW,
            Some(_) => continue,
            None if made_by == computer() => TO_SHOW,
            None => continue,
        };
        let done = if !d.path().join("files").is_dir() {
            clear_away(top, &id);
            Ok(())
        } else if how == TO_TRASH {
            to_trash(top, &id)
        } else {
            show(top, &id, name).map(|to| out.push((name.to_string(), to)))
        };
        if let (Ok(()), Some(mut j)) = (done, known) {
            j.state = "done".into();
            j.note.clear();
            let _ = save(c, &mut j);
        }
    }
    out
}

fn computer() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// The waiting files become a folder the owner sees.
fn show(top: &Path, id: &str, name: &str) -> Result<PathBuf> {
    let safe: String = name.chars().map(|c| if "\\/:*?\"<>|".contains(c) || c.is_control() { '_' } else { c }).collect();
    let base = format!("From {}", safe.trim().trim_end_matches('.'));
    let to = (1..1000).map(|n| top.join(if n == 1 { base.clone() } else { format!("{base} ({n})") })).find(|p| !p.exists()).ok_or_else(|| anyhow!("no free name for the folder"))?;
    engine::rename_new(&held_dir(top, id).join("files"), &to)?;
    clear_away(top, id);
    Ok(to)
}

pub fn held_dir(top: &Path, id: &str) -> PathBuf {
    top.join(HELD).join(id)
}

fn stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string()
}

/// No file on it but what Windows, or the app, puts there.
fn is_empty(root: &Path) -> bool {
    root.is_dir()
        && WalkDir::new(root)
            .min_depth(1)
            .into_iter()
            .filter_entry(|e| !(e.depth() == 1 && is_windows_own(&e.file_name().to_string_lossy())))
            .all(|e| e.is_ok_and(|e| e.file_type().is_dir() || e.file_name() == MARKER))
}

/// The waiting copies as a batch of the drive's trash, purged by hand only.
fn to_trash(top: &Path, id: &str) -> Result<()> {
    let held = held_dir(top, id).join("files");
    if held.is_dir() {
        let trash = top.join(TRASH_DIR);
        fs::create_dir_all(&trash)?;
        let base = stamp();
        let batch = (1..1000).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|s| !trash.join(s).exists()).ok_or_else(|| anyhow!("no free name in the trash"))?;
        engine::rename_new(&held, &trash.join(&batch))?;
        crate::trash::mark_planner_batch(top, &batch);
    }
    clear_away(top, id);
    Ok(())
}

/// The emptied folder of the job, and the one above it when it was the last.
fn clear_away(top: &Path, id: &str) {
    let dir = held_dir(top, id);
    if !dir.join("files").exists() {
        let _ = fs::remove_file(dir.join(NOTE));
        let _ = fs::remove_file(dir.join(TAG));
        let _ = fs::remove_dir(&dir);
        let _ = fs::remove_dir(top.join(HELD));
    }
}

// ----------------------------------------------------------- before it starts

/// A new job for a registered drive, or why it cannot be.
pub fn new_job(c: &Connection, locs: &[Location], ask: &ReformatAsk) -> Result<Reformat> {
    let loc = locs.iter().find(|l| l.id == ask.location_id).ok_or_else(|| anyhow!("This drive is not registered"))?;
    if !loc.online {
        bail!("Connect {} first", loc.name);
    }
    let root = roles::base_of(loc);
    if crate::files::drive_root(&root) != root {
        bail!("{} is a folder, not a whole drive", loc.name);
    }
    if let Some(j) = tied(c, &loc.id)? {
        bail!("{} is still part of the format of {}", loc.name, j.name);
    }
    let info = crate::drives::info(Some(c), &root.to_string_lossy())?;
    if !info.blockers.is_empty() {
        bail!("{}", info.blockers.join(". "));
    }
    if let Some(l) = locs.iter().find(|l| l.id != loc.id && l.online && crate::files::starts_with_ci(Path::new(&l.root_path), &root)) {
        bail!("{} is on this drive too; remove it from the app first", l.name);
    }
    crate::drives::type_fits(&ask.fs, info.total_bytes)?;
    if let Some(id) = &ask.holder_id {
        fit_holder(c, locs, loc, id)?;
    } else if ask.keep {
        bail!("Choose a drive for the files to wait on");
    }
    let serial = health::volume_serial(&root.to_string_lossy()).ok_or_else(|| anyhow!("Windows does not say which drive this is"))?;
    Ok(Reformat {
        id: uuid::Uuid::new_v4().to_string(),
        location_id: loc.id.clone(),
        name: loc.name.clone(),
        root: root.to_string_lossy().to_uppercase(),
        serial,
        hardware_id: loc.hardware_id.clone(),
        volume: health::volume_name(&root.to_string_lossy()).unwrap_or_default(),
        total_bytes: info.total_bytes,
        holder_id: ask.holder_id.clone(),
        fs: ask.fs.clone(),
        old_fs: info.file_system,
        label: crate::drives::label_for(&ask.label, &ask.fs),
        quick: ask.quick,
        keep: ask.keep,
        state: "saving".into(),
        created_at: db::now(),
        ..Default::default()
    })
}

/// May the files of `loc` wait on this one?
pub fn fit_holder(c: &Connection, locs: &[Location], loc: &Location, id: &str) -> Result<()> {
    let h = locs.iter().find(|l| l.id == id && l.online).ok_or_else(|| anyhow!("Connect the drive the files should go to"))?;
    if !matches!(h.kind.as_str(), "vault" | "staging") {
        bail!("The files can only wait on a vault");
    }
    let of = |l: &Location| health::volume_serial(&crate::files::drive_root(Path::new(&l.root_path)).to_string_lossy());
    if of(h).is_none() || of(h) == of(loc) {
        bail!("{} is on the same drive", h.name);
    }
    if let Some(j) = tied(c, id)? {
        if j.location_id != loc.id {
            bail!("{} is still part of the format of {}", h.name, j.name);
        }
    }
    Ok(())
}

/// Follow a drive that came back under another letter.
pub fn locate(c: &Connection, j: &mut Reformat) -> Result<()> {
    let is_it = |s: &Option<String>| s.is_some() && (*s == j.new_serial || (j.new_serial.is_none() && s.as_deref() == Some(j.serial.as_str())));
    if is_it(&health::volume_serial(&j.root)) {
        return Ok(());
    }
    if let Some(d) = locations::list_disks().iter().find(|d| is_it(&d.volume_serial)) {
        j.root = d.mount_point.to_uppercase();
        save(c, j)?;
    } else if j.state == "formatting" && !j.volume.is_empty() && health::volume_name(&j.root).as_ref() != Some(&j.volume) {
        // Formatted, or half: the partition is still the same one.
        if let Some(root) = ('A'..='Z').map(|l| format!("{l}:\\")).find(|r| health::volume_name(r).as_ref() == Some(&j.volume)) {
            j.root = root;
            save(c, j)?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------- in the app

/// Is this in, or does it hold, the folder where files wait?
pub fn is_held(path: &Path) -> bool {
    let waits = WAITS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    path.components().any(|c| c.as_os_str().eq_ignore_ascii_case(HELD)) || (path.parent().is_some() && path.join(HELD).is_dir()) || waits.iter().any(|w| crate::files::starts_with_ci(w, path))
}

pub enum Go {
    /// With the typed name, for the format itself.
    On(Option<String>),
    /// True: also when the drive with the copies is not here.
    Off(bool),
}

/// One round of the job in the background, as far as it can go: to where the
/// name has to be typed, or to the end.
pub fn start(app: &AppHandle, id: &str, go: Go) -> Result<String, String> {
    let state = app.state::<AppState>();
    let conn = state.db.conn().map_err(|e| e.to_string())?;
    let mut job = get(&conn, id).map_err(|e| e.to_string())?.filter(|j| !matches!(j.state.as_str(), "done" | "left")).ok_or("This format is over")?;
    locate(&conn, &mut job).map_err(|e| e.to_string())?;
    let mut paths = vec![job.root.clone()];
    let locs = crate::rules::resolved_locations(&conn).map_err(|e| e.to_string())?;
    paths.extend(locs.iter().filter(|l| l.online && job.holder_id.as_deref() == Some(l.id.as_str())).map(|l| l.root_path.clone()));
    drop(conn);
    let key = format!("format:{id}");
    let flags = ops::register_with(app, &key, paths)?;
    let (app2, key2) = (app.clone(), key.clone());
    std::thread::spawn(move || {
        let mut prog = JobProgress { job_id: key2.clone(), phase: "scanning".into(), status: "running".into(), ..Default::default() };
        let mut errors = Vec::new();
        let touched = round(&app2, &mut job, go, &flags, &mut prog, &mut errors);
        prog.done = true;
        prog.current.clear();
        let mut over = false;
        prog.status = match touched {
            Ok(o) => {
                over = o;
                "done".into()
            }
            Err(e) if e.is::<Cancelled>() => "cancelled".into(),
            Err(e) => {
                // The first file that failed says more than how many did.
                let why = errors.first().map_or_else(|| e.to_string(), |f| format!("{e} ({f})"));
                errors.push(why.clone());
                if let Ok(c) = app2.state::<AppState>().db.conn() {
                    if let Ok(Some(mut j)) = get(&c, &job.id) {
                        j.note = why;
                        let _ = save(&c, &mut j);
                    }
                }
                "failed".into()
            }
        };
        crate::finish::copy_ended(&app2, "format", &prog);
        ops::unregister(&app2, &key2);
        let _ = app2.emit("files-progress", &prog);
        if !errors.is_empty() {
            let _ = app2.emit("files-errors", &FilesErrors { op_id: key2.clone(), errors });
        }
        let _ = app2.emit("reformats-changed", ());
        let (title, body) = match (prog.status.as_str(), over, job.state.as_str()) {
            ("done", true, _) => (Some("Format finished"), format!("{} is ready to use.", job.name)),
            ("done", _, "ready") => (Some("Ready to format"), format!("The files of {} are safe. Type its name to go on.", job.name)),
            ("done", _, "short") => (Some("Files are only on this drive"), format!("{} holds files found nowhere else.", job.name)),
            ("failed", ..) => (Some("The format stopped"), format!("{}: every file is still there.", job.name)),
            _ => (None, String::new()),
        };
        if let Some(t) = title {
            ops::notify_unseen(&app2, t, &body);
        }
        if over {
            // The record of both drives, now that nothing is on its way.
            if let Ok(locs) = app2.state::<AppState>().db.conn().and_then(|c| crate::rules::resolved_locations(&c)) {
                for l in locs.into_iter().filter(|l| l.online && (l.id == job.location_id || job.holder_id.as_deref() == Some(l.id.as_str()))) {
                    if l.id == job.location_id {
                        let _ = crate::roles::layout_for(&l.kind, Path::new(&l.root_path));
                    }
                    let _ = ops::start_scan(&app2, l, false);
                }
            }
            ops::rebuild_plan(&app2);
        }
    });
    Ok(key)
}

/// True when the job is over.
fn round(app: &AppHandle, job: &mut Reformat, go: Go, flags: &ops::OpFlags, prog: &mut JobProgress, errors: &mut Vec<String>) -> Result<bool> {
    let db = app.state::<AppState>().db.clone();
    let conn = db.conn()?;
    let mut opts = crate::schedule::engine_options_db(&db);
    opts.verify = true;
    let locs = crate::rules::resolved_locations(&conn)?;
    let mut tell = |p: &JobProgress| {
        let _ = app.emit("files-progress", p);
    };
    let mut run = Run { conn: &conn, locs: &locs, hands: &Windows, opts: &opts, cancel: &flags.cancel, pause: &flags.pause, prog, errors, tell: &mut tell };
    let typed = match go {
        Go::Off(leave) => {
            run.call_off(job, leave)?;
            return Ok(true);
        }
        Go::On(typed) => typed,
    };
    if job.state == "formatting" {
        // The app or the computer ended in the middle: look what became of it.
        if let Err(e) = run.after_format(job, None) {
            if job.state == "formatting" && typed.is_none() {
                return Err(e);
            }
        }
    }
    if matches!(job.state.as_str(), "saving" | "short") {
        run.save_files(job)?;
    }
    if matches!(job.state.as_str(), "ready" | "formatting") {
        let Some(typed) = typed else { return Ok(false) };
        if !same_name(&typed, &job.name) {
            bail!("Type the drive's name ({}) to confirm the format", job.name);
        }
        // Copies on any vault may be what makes this safe: none of them is
        // touched until the drive is formatted.
        let mut paths = vec![job.root.clone()];
        paths.extend(locs.iter().filter(|l| l.online && (!job.keep || job.holder_id.as_deref() == Some(l.id.as_str()))).map(|l| l.root_path.clone()));
        run.prog.step = "busy".into();
        let tell = &mut *run.tell;
        let shown = run.prog.clone();
        let Some(_alone) = ops::alone(app, &job.id, paths, &flags.cancel, &mut || tell(&shown)).map_err(|e| anyhow!("{e}"))? else { return Err(Cancelled.into()) };
        run.prog.step.clear();
        crate::watch::release(&job.location_id);
        let done = run.format(job, &typed);
        crate::watch::rewatch(&job.location_id);
        done?;
        let _ = app.emit("reformats-changed", ());
    }
    if job.state == "back" {
        run.bring_back(job)?;
    }
    Ok(job.state == "done")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::scan::{scan_location_mode, NoSink, ScanMode};
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;

    /// What the made-up Windows does when asked to format.
    #[derive(Clone, Copy, PartialEq)]
    enum Does {
        Formats,
        /// The administrator prompt was refused.
        Refuses,
        /// Done, but the answer never came.
        FormatsAndFails,
        /// It broke off in the middle: no volume there any more.
        Breaks,
    }

    /// Drives are folders with a serial of their own.
    struct Made {
        serials: RefCell<HashMap<PathBuf, String>>,
        does: Cell<Does>,
        times: Cell<i32>,
        is: Cell<Is>,
        broke: Cell<bool>,
    }

    impl Hands for Made {
        fn serial(&self, path: &Path) -> Option<String> {
            self.serials.borrow().iter().find(|(root, _)| path.starts_with(root) && root.is_dir()).map(|(_, s)| s.clone())
        }
        fn after(&self, _job: &Reformat) -> Is {
            self.is.get()
        }
        fn broke_off(&self, _job: &Reformat) -> bool {
            self.broke.get()
        }
        fn format(&self, job: &Reformat, typed: &str) -> Result<()> {
            assert!(same_name(typed, &job.name));
            let root = PathBuf::from(&job.root);
            if self.does.get() == Does::Refuses {
                bail!("the prompt was refused");
            }
            self.times.set(self.times.get() + 1);
            fs::remove_dir_all(&root).unwrap();
            fs::create_dir_all(root.join("System Volume Information")).unwrap();
            if self.does.get() == Does::Breaks {
                self.serials.borrow_mut().remove(&root);
                self.broke.set(true);
                bail!("it broke off");
            }
            self.serials.borrow_mut().insert(root, format!("NEW-{}", self.times.get()));
            if self.does.get() == Does::FormatsAndFails {
                bail!("no answer");
            }
            Ok(())
        }
    }

    struct Bench {
        dir: PathBuf,
        db: Db,
        hands: Made,
        cancel: AtomicBool,
    }

    const T: i64 = 1_700_000_000;

    impl Bench {
        fn new(kind: &str) -> Bench {
            let dir = std::env::temp_dir().join(format!("vault-backup-reformat-{}", uuid::Uuid::new_v4()));
            let db = Db::open(&dir.join("data")).unwrap();
            let c = db.conn().unwrap();
            let mut serials = HashMap::new();
            for (id, kind) in [("a", kind), ("b", "vault")] {
                let drive = dir.join(id);
                let root = crate::layout::location_root_for(kind, &drive);
                fs::create_dir_all(&root).unwrap();
                db::insert_location(&c, &Location { id: id.into(), name: format!("Drive {id}"), kind: kind.into(), root_path: root.to_string_lossy().into(), created_at: db::now(), ..Default::default() }).unwrap();
                locations::write_marker(&root, id, &format!("Drive {id}"), kind).unwrap();
                db::set_has_marker(&c, id, true).unwrap();
                serials.insert(drive, format!("OLD-{id}"));
            }
            Bench { dir, db, hands: Made { serials: RefCell::new(serials), does: Cell::new(Does::Formats), times: Cell::new(0), is: Cell::new(Is::Likely), broke: Cell::new(false) }, cancel: AtomicBool::new(false) }
        }
        fn at(&self, rel: &str) -> PathBuf {
            self.dir.join(rel)
        }
        fn put(&self, rel: &str, bytes: &[u8]) {
            let p = self.at(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, bytes).unwrap();
            let t = std::time::UNIX_EPOCH + Duration::from_secs(T as u64);
            fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
        fn read(&self, rel: &str) -> Vec<u8> {
            fs::read(self.at(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
        }
        fn c(&self) -> Connection {
            self.db.conn().unwrap()
        }
        fn scan(&self, id: &str) {
            let l = crate::rules::resolved_locations(&self.c()).unwrap().into_iter().find(|l| l.id == id).unwrap();
            scan_location_mode(&self.db, &NoSink, "scan", &l, ScanMode::Quick, Arc::default());
        }
        fn job(&self, keep: bool, holder: Option<&str>) -> Reformat {
            let mut j = Reformat {
                id: "job".into(), location_id: "a".into(), name: "Drive a".into(), root: self.at("a").to_string_lossy().into(), serial: "OLD-a".into(), total_bytes: 1 << 40,
                holder_id: holder.map(Into::into), fs: "exFAT".into(), label: "Drive a".into(), quick: true, keep, state: "saving".into(), created_at: db::now(), ..Default::default()
            };
            save(&self.c(), &mut j).unwrap();
            j
        }
        /// As after a restart: the job comes from the catalog.
        fn stored(&self) -> Reformat {
            get(&self.c(), "job").unwrap().unwrap()
        }
        fn run<R>(&self, f: impl FnOnce(&mut Run, &mut Reformat) -> Result<R>) -> Result<R> {
            let c = self.c();
            let locs = crate::rules::resolved_locations(&c).unwrap();
            let (mut prog, mut errors) = (JobProgress::default(), Vec::new());
            let pause = AtomicBool::new(false);
            let mut run = Run { conn: &c, locs: &locs, hands: &self.hands, opts: &EngineOptions::default(), cancel: &self.cancel, pause: &pause, prog: &mut prog, errors: &mut errors, tell: &mut |_| {} };
            let r = f(&mut run, &mut self.stored());
            r.map_err(|e| if errors.is_empty() { e } else { anyhow!("{e}: {errors:?}") })
        }
        /// What the administrator worker answers.
        fn ask(&self, fs: &str, typed: Option<&str>) -> Result<()> {
            let c = self.c();
            let locs = crate::rules::resolved_locations(&c).unwrap();
            let letter = self.stored().root.chars().next().unwrap();
            allowed(&Look { conn: &c, locs: &locs, hands: &self.hands }, "job", letter, fs, typed)
        }
        fn set(&self, state: &str) {
            let mut j = self.stored();
            j.state = state.into();
            save(&self.c(), &mut j).unwrap();
        }
        fn save_files(&self) -> Result<()> {
            self.run(|r, j| r.save_files(j))
        }
        fn format(&self) -> Result<()> {
            self.run(|r, j| r.format(j, "drive A"))
        }
        fn bring_back(&self) -> Result<()> {
            self.run(|r, j| r.bring_back(j))
        }
        /// Every file under this folder of `b`, the marker left out.
        fn on_b(&self) -> Vec<String> {
            let root = self.at("b");
            let mut v: Vec<String> = WalkDir::new(&root).into_iter().map(|e| e.unwrap()).filter(|e| e.file_type().is_file()).map(|e| e.path().strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/")).filter(|r| r != MARKER).collect();
            v.sort();
            v
        }
        fn fill(&self) {
            self.put("a/Pictures/one.jpg", b"first");
            self.put("a/Pictures/two.jpg", b"second");
            self.put("a/loose.txt", b"loose");
            self.put(&format!("a/{TRASH_DIR}/2026-01-01_10-00-00/old.txt"), b"thrown away");
            fs::create_dir_all(self.at("a/Empty/Inside")).unwrap();
        }
        fn is_whole(&self) {
            assert_eq!(self.read("a/Pictures/one.jpg"), b"first");
            assert_eq!(self.read("a/Pictures/two.jpg"), b"second");
            assert_eq!(self.read("a/loose.txt"), b"loose");
            assert_eq!(self.read(&format!("a/{TRASH_DIR}/2026-01-01_10-00-00/old.txt")), b"thrown away");
            assert_eq!(mtime_secs(&fs::metadata(self.at("a/loose.txt")).unwrap()), T);
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn why<T>(r: Result<T>) -> String {
        match r {
            Ok(_) => panic!("it went through"),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn every_file_goes_out_and_comes_back() {
        let b = Bench::new("vault");
        b.fill();
        b.scan("a");
        b.job(true, Some("b"));
        b.save_files().unwrap();
        let j = b.stored();
        assert_eq!((j.state.as_str(), j.files, j.left_files), ("ready", 4, 0));
        b.is_whole();
        assert!(why(b.run(|r, j| r.format(j, "Drive b"))).contains("Type the drive's name"));
        assert_eq!(b.hands.times.get(), 0);
        b.format().unwrap();
        assert_eq!((b.stored().state.as_str(), b.hands.times.get()), ("back", 1));
        assert!(!b.at("a/loose.txt").exists());
        // The record of the drive is kept meanwhile, and it is still itself.
        let n: i64 = b.c().query_row("SELECT COUNT(*) FROM files WHERE location_id='a'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 3);
        assert_eq!(locations::read_marker(&b.at("a")).as_deref(), Some("a"));
        b.bring_back().unwrap();
        b.is_whole();
        assert!(b.at("a/Empty/Inside").is_dir());
        assert_eq!(b.stored().state, "done");
        // The copies are in the other drive's trash, for the owner to purge.
        assert!(!b.at("b").join(HELD).exists());
        let left = b.on_b();
        assert!(left.len() == 5 && left.iter().all(|r| r.starts_with(TRASH_DIR)), "{left:?}");
        assert_eq!(crate::trash::purge_older_than(&b.at("b"), 0).unwrap().purged, 0);
        let hashed: i64 = b.c().query_row("SELECT COUNT(*) FROM files WHERE location_id='a' AND hash IS NOT NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(hashed, 3);
        assert!(open_jobs(&b.c()).unwrap().is_empty());
    }

    #[test]
    fn a_device_keeps_what_is_beside_its_folder() {
        let b = Bench::new("device");
        b.put("a/DCIM/x.jpg", b"camera");
        b.put("a/to Backup/y.jpg", b"to back up");
        b.scan("a");
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.format().unwrap();
        b.bring_back().unwrap();
        assert_eq!((b.read("a/DCIM/x.jpg"), b.read("a/to Backup/y.jpg")), (b"camera".to_vec(), b"to back up".to_vec()));
        assert_eq!(locations::read_marker(&b.at("a/to Backup")).as_deref(), Some("a"));
        let hash: Option<String> = b.c().query_row("SELECT hash FROM files WHERE location_id='a' AND rel_path='y.jpg'", [], |r| r.get(0)).unwrap();
        assert!(hash.is_some());
    }

    #[test]
    fn nothing_is_formatted_after_a_change_on_either_side() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        // A new file, a changed one, and a copy that is gone.
        b.put("a/new.txt", b"new");
        assert!(why(b.format()).contains("came or went"));
        assert_eq!(b.stored().state, "saving");
        b.save_files().unwrap();
        b.put("a/loose.txt", b"longer than it was");
        assert!(why(b.format()).contains("changed"));
        b.save_files().unwrap();
        fs::remove_file(b.at("b").join(HELD).join("job/files/new.txt")).unwrap();
        assert!(why(b.format()).contains("not where it was put"));
        b.save_files().unwrap();
        assert_eq!(b.hands.times.get(), 0);
        b.format().unwrap();
        b.bring_back().unwrap();
        assert_eq!((b.read("a/new.txt"), b.read("a/loose.txt")), (b"new".to_vec(), b"longer than it was".to_vec()));
    }

    #[test]
    fn a_refused_prompt_and_a_lost_answer() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.hands.does.set(Does::Refuses);
        assert!(why(b.format()).contains("refused"));
        assert_eq!(b.stored().state, "ready");
        b.is_whole();
        // The drive says what happened, not the tool.
        b.hands.does.set(Does::FormatsAndFails);
        b.format().unwrap();
        assert_eq!(b.stored().state, "back");
        b.bring_back().unwrap();
        b.is_whole();
    }

    #[test]
    fn a_format_that_broke_off_is_done_again() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.hands.does.set(Does::Breaks);
        assert!(why(b.format()).contains("broke off"));
        assert_eq!(b.stored().state, "formatting");
        assert!(b.run(|r, j| r.after_format(j, None)).is_err());
        assert!(b.bring_back().is_err());
        b.hands.does.set(Does::Formats);
        // Not without the copies, though.
        let copy = b.at("b").join(HELD).join("job/files/loose.txt");
        fs::rename(&copy, b.at("aside")).unwrap();
        assert!(why(b.format()).contains("not where it was put"));
        assert_eq!((b.stored().state.as_str(), b.hands.times.get()), ("formatting", 1));
        fs::rename(b.at("aside"), &copy).unwrap();
        b.format().unwrap();
        b.bring_back().unwrap();
        b.is_whole();
    }

    #[test]
    fn the_app_ends_at_any_moment() {
        // Before the format was done, after it, and on the way back.
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.cancel.store(true, Ordering::Relaxed);
        assert!(b.save_files().unwrap_err().is::<Cancelled>());
        b.cancel.store(false, Ordering::Relaxed);
        b.save_files().unwrap();
        let mut j = b.stored();
        j.state = "formatting".into();
        save(&b.c(), &mut j).unwrap();
        assert!(b.run(|r, j| r.after_format(j, None)).is_err());
        assert_eq!(b.stored().state, "ready");
        j.state = "formatting".into();
        save(&b.c(), &mut j).unwrap();
        b.hands.format(&j, "Drive a").unwrap();
        b.run(|r, j| r.after_format(j, None)).unwrap();
        assert_eq!(b.stored().state, "back");
        // Some files were back already, one of them only half, and one has
        // the right size and date but not the content.
        b.put("a/loose.txt", b"loose");
        b.put("a/Pictures/one.jpg", b"fir");
        b.put("a/Pictures/two.jpg", b"sEcond");
        b.bring_back().unwrap();
        b.is_whole();
        // Everything was back, but the end was not written.
        let mut j = b.stored();
        j.state = "back".into();
        save(&b.c(), &mut j).unwrap();
        b.bring_back().unwrap();
        b.is_whole();
    }

    #[test]
    fn a_file_that_cannot_come_back_stays_on_the_other_drive() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.format().unwrap();
        let copy = b.at("b").join(HELD).join("job/files/Pictures/one.jpg");
        // Damaged on the way: same size and date, other content.
        b.put(&format!("b/{HELD}/job/files/Pictures/one.jpg"), b"f1rst");
        assert!(b.bring_back().is_err());
        assert_eq!(b.stored().state, "back");
        assert!(copy.exists());
        b.put(&format!("b/{HELD}/job/files/Pictures/one.jpg"), b"first");
        b.bring_back().unwrap();
        b.is_whole();
    }

    #[test]
    fn called_off_before_and_after_the_format() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.run(|r, j| r.call_off(j, false)).unwrap();
        b.is_whole();
        assert!(b.on_b().iter().all(|r| r.starts_with(TRASH_DIR)));
        // After it the copies are all there is: a folder in plain sight.
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.format().unwrap();
        b.run(|r, j| r.call_off(j, false)).unwrap();
        assert_eq!(b.read("b/From Drive a/Pictures/one.jpg"), b"first");
        assert_eq!(b.read(&format!("b/From Drive a/{TRASH_DIR}/2026-01-01_10-00-00/old.txt")), b"thrown away");
        assert!(!b.at("b").join(HELD).exists());
        assert_eq!(b.stored().state, "done");
    }

    #[test]
    fn a_drive_that_never_came_back_leaves_its_files() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.hands.serials.borrow_mut().remove(&b.at("a"));
        assert!(b.save_files().is_err());
        b.run(|r, j| r.call_off(j, false)).unwrap();
        assert_eq!(b.read("b/From Drive a/loose.txt"), b"loose");
    }

    #[test]
    fn without_keeping_only_files_found_elsewhere_may_go() {
        let b = Bench::new("vault");
        b.put("a/Pictures/one.jpg", b"first");
        b.put("a/Pictures/two.jpg", b"second");
        b.put("a/alike.jpg", b"abcdef");
        b.put("b/Other/copy.jpg", b"first");
        b.put("b/Other/fake.jpg", b"ghijkl"); // the size of `alike`, and no more
        b.scan("a");
        b.scan("b");
        b.job(false, None);
        b.save_files().unwrap();
        let j = b.stored();
        assert_eq!((j.state.as_str(), j.files, j.left_files, j.left_bytes), ("short", 3, 2, 12));
        // Nothing gets past that.
        assert!(b.ask("exFAT", Some("Drive a")).is_err());
        let mut j = b.stored();
        j.holder_id = Some("b".into());
        save(&b.c(), &mut j).unwrap();
        b.save_files().unwrap();
        assert_eq!(b.stored().state, "ready");
        // The copy that was counted on goes away: not formatted.
        fs::rename(b.at("b/Other/copy.jpg"), b.at("aside")).unwrap();
        assert!(why(b.format()).contains("not where it was put"));
        fs::rename(b.at("aside"), b.at("b/Other/copy.jpg")).unwrap();
        b.save_files().unwrap();
        b.format().unwrap();
        b.bring_back().unwrap();
        assert_eq!((b.read("b/From Drive a/Pictures/two.jpg"), b.read("b/From Drive a/alike.jpg")), (b"second".to_vec(), b"abcdef".to_vec()));
        assert!(!b.at("a/Pictures").exists());
        let n: i64 = b.c().query_row("SELECT COUNT(*) FROM files WHERE location_id='a'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn a_copy_on_the_drive_itself_or_one_not_scanned_does_not_count() {
        let b = Bench::new("vault");
        b.put("a/one.jpg", b"first");
        b.put("b/one.jpg", b"first");
        b.scan("a");
        b.scan("b");
        // `b` turns out to be a folder on the same volume.
        b.hands.serials.borrow_mut().insert(b.at("b"), "OLD-a".into());
        b.job(false, None);
        b.save_files().unwrap();
        assert_eq!(b.stored().state, "short");
        b.hands.serials.borrow_mut().insert(b.at("b"), "OLD-b".into());
        crate::fresh::unmark(&crate::rules::resolved_locations(&b.c()).unwrap().into_iter().find(|l| l.id == "b").unwrap());
        b.save_files().unwrap();
        assert_eq!(b.stored().state, "short");
        b.scan("b");
        b.save_files().unwrap();
        assert_eq!(b.stored().state, "ready");
    }

    #[test]
    fn the_administrator_side_looks_for_itself() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        assert!(why(b.ask("exFAT", Some("Drive a"))).contains("not safe elsewhere yet"));
        b.set("formatting");
        b.ask("exFAT", Some("Drive a")).unwrap();
        assert!(why(b.ask("NTFS", Some("Drive a"))).contains("agreed"));
        assert!(why(b.ask("exFAT", None)).contains("type the drive's name"));
        // Written, or a copy taken away, while Windows was asking.
        b.put("a/late.txt", b"late");
        assert!(why(b.ask("exFAT", Some("Drive a"))).contains("came or went"));
        fs::remove_file(b.at("a/late.txt")).unwrap();
        let copy = b.at("b").join(HELD).join("job/files/loose.txt");
        fs::rename(&copy, b.at("aside")).unwrap();
        assert!(why(b.ask("exFAT", Some("Drive a"))).contains("not where it was put"));
        fs::rename(b.at("aside"), &copy).unwrap();
        // Another volume; and one that does not tell, locked or never touched.
        let serials = b.hands.serials.borrow().clone();
        b.hands.serials.borrow_mut().insert(b.at("a"), "NEW-1".into());
        assert!(why(b.ask("exFAT", Some("Drive a"))).contains("another drive"));
        b.hands.serials.borrow_mut().remove(&b.at("a"));
        assert!(why(b.ask("exFAT", Some("Drive a"))).contains("unlock"));
        assert!(why(b.format()).contains("unlock"));
        assert_eq!((b.stored().state.as_str(), b.hands.times.get()), ("formatting", 0));
        b.hands.broke.set(true);
        b.ask("exFAT", Some("Drive a")).unwrap();
        *b.hands.serials.borrow_mut() = serials;
        b.run(|r, j| r.call_off(j, false)).unwrap();
        assert!(b.ask("exFAT", Some("Drive a")).is_err());
    }

    #[test]
    fn a_copy_that_went_bad_does_not_count() {
        let b = Bench::new("vault");
        b.put("a/one.jpg", b"first");
        b.put("b/one.jpg", b"first");
        b.scan("a");
        b.scan("b");
        let hash = blake3::hash(b"first").to_hex().to_string();
        b.c().execute("UPDATE files SET hash=?1", params![hash]).unwrap();
        // Same size and date, and the record still has the good checksum.
        b.put("b/one.jpg", b"f1rst");
        b.job(false, None);
        b.save_files().unwrap();
        assert_eq!((b.stored().state.as_str(), b.stored().left_files), ("short", 1));
        // Whole again: it counts, until somebody finds it damaged.
        b.put("b/one.jpg", b"first");
        b.save_files().unwrap();
        assert_eq!(b.stored().state, "ready");
        b.c().execute("INSERT INTO mismatches(location_id, rel_path, expected, actual, found_at) VALUES('b', 'one.jpg', 'x', 'y', 'z')", []).unwrap();
        assert!(b.format().is_err());
        b.save_files().unwrap();
        assert_eq!((b.stored().state.as_str(), b.hands.times.get()), ("short", 0));
    }

    #[test]
    fn the_other_drive_is_away_for_good_or_comes_back_later() {
        for formatted in [false, true] {
            let b = Bench::new("vault");
            b.fill();
            b.job(true, Some("b"));
            b.save_files().unwrap();
            if formatted {
                b.format().unwrap();
            }
            fs::rename(b.at("b"), b.at("b-away")).unwrap();
            assert!(why(b.run(|r, j| r.call_off(j, false))).contains("connect Drive b"));
            b.run(|r, j| r.call_off(j, true)).unwrap();
            assert!(open_jobs(&b.c()).unwrap().is_empty());
            fs::rename(b.at("b-away"), b.at("b")).unwrap();
            let shown = tidy_held(&b.c(), &b.at("b"));
            assert!(!b.at("b").join(HELD).exists());
            if formatted {
                assert_eq!(shown.len(), 1);
                assert_eq!(b.read("b/From Drive a/loose.txt"), b"loose");
            } else {
                assert!(shown.is_empty() && b.on_b().iter().all(|r| r.starts_with(TRASH_DIR)));
            }
            assert_eq!(b.stored().state, "done");
        }
    }

    #[test]
    fn a_lost_catalog_does_not_hide_the_files() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.format().unwrap();
        assert!(tidy_held(&b.c(), &b.at("b")).is_empty(), "the job goes on");
        b.c().execute("DELETE FROM reformats", []).unwrap();
        // Another computer's job is not ours to end.
        let tag = b.at("b").join(HELD).join("job").join(TAG);
        let mine = fs::read_to_string(&tag).unwrap();
        fs::write(&tag, "Drive a\nsome-other-computer\n").unwrap();
        assert!(tidy_held(&b.c(), &b.at("b")).is_empty());
        fs::write(&tag, mine).unwrap();
        assert_eq!(tidy_held(&b.c(), &b.at("b")).len(), 1);
        assert_eq!(b.read("b/From Drive a/Pictures/one.jpg"), b"first");
    }

    #[test]
    fn a_format_nobody_saw_the_end_of_goes_on() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.set("formatting");
        b.hands.format(&b.stored(), "Drive a").unwrap();
        // Something was put on it since. By size alone it is not taken for ours,
        // and the job stays where it is.
        b.put("a/stray.txt", b"stray");
        assert!(b.run(|r, j| r.after_format(j, None)).is_err());
        assert!(b.format().is_err());
        assert_eq!((b.stored().state.as_str(), b.hands.times.get()), ("formatting", 1));
        b.hands.is.set(Is::Same);
        b.run(|r, j| r.after_format(j, None)).unwrap();
        b.bring_back().unwrap();
        b.is_whole();
        assert_eq!(b.read("a/stray.txt"), b"stray");
    }

    #[test]
    fn names_and_dates_that_would_be_missed() {
        let b = Bench::new("vault");
        b.put("a/mine.vbtmp", b"not the app's");
        b.put(&format!("a/{}.vbtmp", "0a".repeat(16)), b"half a copy");
        b.job(true, Some("b"));
        b.save_files().unwrap();
        assert_eq!(b.stored().files, 1);
        b.format().unwrap();
        b.bring_back().unwrap();
        assert_eq!(b.read("a/mine.vbtmp"), b"not the app's");
        // exFAT begins in 1980.
        let old = |t| Item { rel: "old.txt".into(), size: 1, mtime: t };
        assert!(why(fits_type(&[old(0)], &[], "exFAT")).contains("1980"));
        assert!(fits_type(&[old(0)], &[], "NTFS").is_ok() && fits_type(&[old(T)], &[], "exFAT").is_ok());
        let many: Vec<Item> = (0..40_000).map(|i| Item { rel: format!("Photos/{i}.jpg"), size: 1, mtime: T }).collect();
        assert!(why(fits_type(&many, &[], "FAT32")).contains("one folder") && fits_type(&many, &[], "exFAT").is_ok());
    }

    #[test]
    fn capitals_in_the_folder_of_a_device() {
        let b = Bench::new("device");
        fs::rename(b.at("a/to Backup"), b.at("a/x")).unwrap();
        fs::rename(b.at("a/x"), b.at("a/To Backup")).unwrap();
        b.c().execute("UPDATE locations SET root_path=?1 WHERE id='a'", params![b.at("a/To Backup").to_string_lossy()]).unwrap();
        b.put("a/To Backup/y.jpg", b"to back up");
        b.scan("a");
        b.job(true, Some("b"));
        b.save_files().unwrap();
        b.format().unwrap();
        b.bring_back().unwrap();
        assert_eq!(b.read("a/to Backup/y.jpg"), b"to back up");
        let hash: Option<String> = b.c().query_row("SELECT hash FROM files WHERE location_id='a' AND rel_path='y.jpg'", [], |r| r.get(0)).unwrap();
        assert!(hash.is_some());
    }

    #[cfg(windows)]
    #[test]
    fn windows_names_the_partition() {
        let c = format!("{}\\", std::env::var("SystemDrive").unwrap());
        assert!(health::volume_name(&c).is_some_and(|n| n.starts_with("\\\\?\\Volume{")));
        assert_eq!(health::volume_name(&c), health::volume_name(&c[..2]));
        assert!(!health::has_no_file_system(&c) && !health::has_no_file_system("?:\\"));
    }

    #[test]
    fn what_cannot_be_copied_ends_it_at_once() {
        let b = Bench::new("vault");
        b.fill();
        let mut j = b.job(true, Some("b"));
        let huge = fs::File::create(b.at("a/film.mkv")).unwrap();
        // Set apart, not written: a file of five gigabytes that takes no room.
        let sparse = std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(b.at("a/film.mkv")).status().is_ok_and(|s| s.success());
        if sparse {
            huge.set_len(5 << 30).unwrap();
            drop(huge);
            j.fs = "FAT32".into();
            save(&b.c(), &mut j).unwrap();
            assert!(why(b.save_files()).contains("4 GB"));
        }
        fs::remove_file(b.at("a/film.mkv")).unwrap();
        // Many small files on a drive that was nearly full.
        j.fs = "exFAT".into();
        j.total_bytes = 100_000;
        save(&b.c(), &mut j).unwrap();
        assert!(why(b.save_files()).contains("fit back"));
        assert!(!b.at("b").join(HELD).exists());
    }

    #[test]
    fn waiting_files_are_left_alone() {
        let b = Bench::new("vault");
        b.fill();
        b.job(true, Some("b"));
        b.save_files().unwrap();
        let held = b.at("b").join(HELD);
        b.scan("b");
        let n: i64 = b.c().query_row("SELECT COUNT(*) FROM files WHERE location_id='b'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0);
        assert!(crate::trash::list(&b.at("b")).unwrap().is_empty());
        crate::layout::ensure_root_folders(&b.at("b")).unwrap();
        assert!(held.join("job/files/loose.txt").exists());
        assert!(is_held(&held.join("job")) && is_held(&b.at("b")) && !is_held(&b.at("a/loose.txt")));
    }

    #[test]
    fn labels_and_types_fit_the_drive() {
        use crate::drives::{label_for, type_fits};
        assert_eq!(label_for("  Films: old & new? ", "NTFS"), "Films old & new");
        assert_eq!(label_for("Films and series", "exFAT"), "Films and s");
        assert_eq!(label_for("it\u{2019}s; x", "NTFS"), "its x");
        assert!(type_fits("ext4", 1).is_err() && type_fits("FAT32", 64 << 30).is_err() && type_fits("exFAT", 64 << 40).is_ok());
    }
}
