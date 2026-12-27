//! The computer the app runs on (docs/DESIGN-v8-computer.md): its standard
//! folders are looked at where they are, and the owner picks from them what
//! goes to a vault. Nothing here is planned by the app itself. That holds
//! because every query of the planner, the duplicates and the routines names
//! the roles it is about, and `computer` is in none of them.

use crate::approvals::Seen;
use crate::db;
use crate::files::starts_with_ci;
use crate::models::*;
use crate::planned::{self, same_or_below};
use crate::roles;
use anyhow::{anyhow, bail, ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The location that stands for the user's own folder.
pub const HOME: &str = "this-computer";

pub const SCHEMA: &str = r#"
-- The folders of a `computer` location that are looked at ('' is all of it).
CREATE TABLE IF NOT EXISTS computer_folders (
    location_id TEXT NOT NULL,
    rel TEXT NOT NULL COLLATE NOCASE,
    name TEXT NOT NULL,
    claude INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(location_id, rel)
);
-- What the owner said stays on the computer; everything below it too.
CREATE TABLE IF NOT EXISTS computer_left (
    location_id TEXT NOT NULL,
    rel TEXT NOT NULL COLLATE NOCASE,
    at TEXT NOT NULL,
    PRIMARY KEY(location_id, rel)
);
-- Files whose content is only in the cloud, by the last look.
CREATE TABLE IF NOT EXISTS cloud_only (
    location_id TEXT NOT NULL,
    rel_path TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY(location_id, rel_path)
);
"#;

/// FAT stores times in steps of two seconds.
const TOLERANCE: i64 = 2;
/// From this size on, a file with another name but the same size and date is
/// worth a "maybe".
const TELLING: i64 = 1 << 20;
/// What a download still running looks like.
pub const UNFINISHED: [&str; 4] = ["*.crdownload", "*.partial", "*.part", "*.download"];
/// Room the computer's disk keeps while a cloud-only file is fetched.
const KEEP_FREE: u64 = 10 << 30;

fn plain(rel: &str) -> String {
    rel.replace('\\', "/").trim_matches('/').to_string()
}

fn name_of(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// `rel` and every folder above it, in lower case, up to the location itself.
fn upwards(rel: &str) -> Vec<String> {
    let rel = rel.to_lowercase();
    let mut out: Vec<String> = rel.match_indices('/').map(|(i, _)| rel[..i].to_string()).collect();
    out.push(rel);
    out.push(String::new());
    out
}

fn below(rel: &str, folder: &str) -> bool {
    folder.is_empty() || same_or_below(rel, folder)
}

// ------------------------------------------------------------- the folders

struct Folder {
    rel: String,
    name: String,
    claude: bool,
}

fn folders(c: &Connection, id: &str) -> Result<Vec<Folder>> {
    let mut st = c.prepare_cached("SELECT rel, name, claude FROM computer_folders WHERE location_id = ?1 ORDER BY rowid")?;
    let rows = st.query_map(params![id], |r| Ok(Folder { rel: r.get(0)?, name: r.get(1)?, claude: r.get(2)? }))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `path` as seen from `root`, with `/`.
fn from_root(path: &Path, root: &Path) -> Option<String> {
    starts_with_ci(path, root).then(|| path.components().skip(root.components().count()).map(|p| p.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/"))
}

fn new_location(c: &Connection, id: &str, name: &str, root: &Path) -> Result<()> {
    // No marker file: nothing is written into the owner's folders.
    db::insert_location(c, &Location { id: id.into(), name: name.into(), kind: roles::COMPUTER.into(), root_path: root.to_string_lossy().into(), has_marker: false, created_at: db::now(), ..Default::default() })
}

fn add(c: &Connection, id: &str, rel: &str, name: &str) -> Result<()> {
    c.execute("INSERT OR IGNORE INTO computer_folders(location_id, rel, name) VALUES(?1, ?2, ?3)", params![id, rel, name])?;
    Ok(())
}

/// The first time: the user's folder and the standard folders in it. One that
/// Windows keeps elsewhere becomes a location of its own. What the owner
/// removes later stays removed.
pub fn set_up(c: &mut Connection, locs: &[Location], home: &Path, standard: &[(String, PathBuf)]) -> Result<()> {
    if db::get_location(c, HOME)?.is_some() {
        return Ok(());
    }
    ensure!(home.is_dir(), "Your user folder was not found.");
    let tx = c.transaction()?;
    new_location(&tx, HOME, "This computer", home)?;
    let mut have: Vec<PathBuf> = Vec::new();
    for (name, path) in standard {
        // Where a link leads is looked at itself: a look follows no links.
        let path = &real(home, path);
        if on_a_drive(locs, path).is_some() || !path.is_dir() || path.components().count() < 2 || have.iter().any(|h| starts_with_ci(h, path) && starts_with_ci(path, h)) {
            continue;
        }
        have.push(path.clone());
        match from_root(path, home) {
            Some(rel) if rel.is_empty() => {} // the whole user folder is never one of them
            Some(rel) => add(&tx, HOME, &rel, name)?,
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                new_location(&tx, &id, name, path)?;
                add(&tx, &id, "", name)?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

fn canonical(p: &Path) -> PathBuf {
    let Ok(full) = std::fs::canonicalize(p) else { return p.to_path_buf() };
    let s = full.to_string_lossy();
    match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => PathBuf::from(format!(r"\\{rest}")),
        None => PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s)),
    }
}

/// The folder itself, or where it leads when it or one above it is a link.
/// A path that only reads differently (capitals, a link above the whole
/// user folder) stays as it was given.
fn real(home: &Path, p: &Path) -> PathBuf {
    let full = canonical(p);
    match from_root(p, home) {
        Some(rel) if starts_with_ci(&full, &canonical(home).join(&rel)) => p.to_path_buf(),
        None if starts_with_ci(&full, p) => p.to_path_buf(),
        _ => full,
    }
}

/// The drive with a record of its own that this folder is on.
fn on_a_drive<'a>(locs: &'a [Location], p: &Path) -> Option<&'a Location> {
    let at = canonical(p);
    locs.iter().filter(|l| l.kind != roles::COMPUTER && l.kind != roles::CLOUD && l.kind != roles::IGNORED && l.online).find(|l| {
        let root = Path::new(&l.root_path);
        starts_with_ci(p, root) || starts_with_ci(&at, &canonical(root))
    })
}

/// Is the folder there, and not a link by now? A look goes into no link, so
/// it would find such a folder empty.
fn is_there(root: &Path, rel: &str) -> bool {
    let mut at = root.to_path_buf();
    for part in rel.split('/').filter(|p| !p.is_empty()) {
        at.push(part);
        if std::fs::symlink_metadata(&at).map_or(true, |m| m.file_type().is_symlink()) {
            return false;
        }
    }
    at.is_dir()
}

/// Look at one more folder.
pub fn add_folder(c: &Connection, locs: &[Location], path: &str) -> Result<()> {
    let p = PathBuf::from(path.trim());
    ensure!(p.is_absolute() && p.is_dir(), "Folder not found: {path}");
    ensure!(p.components().all(|x| !matches!(x, std::path::Component::ParentDir)), "Folder not found: {path}");
    // `C:\` is a prefix and a root, nothing more.
    ensure!(p.components().count() > 2, "Choose a folder, not a whole drive.");
    // A link can lead to a vault under another name.
    if let Some(l) = on_a_drive(locs, &p) {
        bail!("This folder is on {}, which has a record of its own.", l.name);
    }
    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let home = locs.iter().find(|l| l.id == HOME).map(|l| PathBuf::from(&l.root_path)).unwrap_or_default();
    let p = real(&home, &p);
    ensure!(p.components().count() > 2, "Choose a folder, not a whole drive.");
    for l in locs.iter().filter(|l| l.kind == roles::COMPUTER) {
        let root = Path::new(&l.root_path);
        if let Some(rel) = from_root(&p, root) {
            if l.id == HOME {
                ensure!(!rel.is_empty(), "Choose folders inside it: your user folder also holds the files of your programs.");
                ensure!(!same_or_below(&rel, "AppData"), "That folder holds the files of your programs.");
            }
            if let Some(f) = folders(c, &l.id)?.iter().find(|f| below(&rel, &f.rel)) {
                bail!("It is there already, in {}.", f.name);
            }
            return add(c, &l.id, &rel, &name);
        }
        ensure!(!starts_with_ci(root, &p), "Choose a smaller folder: {} is inside this one.", l.name);
    }
    let id = uuid::Uuid::new_v4().to_string();
    new_location(c, &id, &name, &p)?;
    add(c, &id, "", &name)
}

/// Stop looking at a folder. Its files stay where they are; only the record
/// of them goes, with the copies planned from it that did not start.
pub fn remove_folder(c: &mut Connection, id: &str, rel: &str) -> Result<()> {
    let loc = db::get_location(c, id)?.filter(|l| l.kind == roles::COMPUTER).ok_or_else(|| anyhow!("This folder is not shown any more"))?;
    // Off the page, its trash could be neither put back nor emptied.
    ensure!(loc.id == HOME || !Path::new(&loc.root_path).join(crate::locations::TRASH_DIR).is_dir() || crate::trash::of(&loc)?.is_empty(), "Empty this computer's trash first; it still holds files from {}.", loc.name);
    let tx = c.transaction()?;
    ensure!(tx.execute("DELETE FROM computer_folders WHERE location_id = ?1 AND rel = ?2", params![id, rel])? == 1, "This folder is not shown any more");
    if loc.id != HOME {
        db::delete_location(&tx, id)?;
    } else {
        let rest = folders(&tx, id)?;
        let mut off: HashSet<String> = HashSet::new();
        for (r, _) in planned::under(&tx, id, rel)? {
            if !rest.iter().any(|f| below(&r, &f.rel)) {
                db::delete_file(&tx, id, &r)?;
                tx.execute("DELETE FROM cloud_only WHERE location_id = ?1 AND rel_path = ?2", params![id, r])?;
                off.insert(r.to_lowercase());
            }
        }
        call_off(&tx, id, &off, "status <> 'done'")?;
    }
    tx.commit()?;
    Ok(())
}

/// Drop the changes about these files (lower case) that fit `which`.
fn call_off(c: &Connection, id: &str, files: &HashSet<String>, which: &str) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let list: Vec<(i64, bool, String, String)> = c
        .prepare(&format!("SELECT id, source_location_id = ?1, source_rel, target_rel FROM actions WHERE {which} AND (source_location_id = ?1 OR target_location_id = ?1)"))?
        .query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut st = c.prepare("DELETE FROM actions WHERE id = ?1")?;
    for (action, from_here, source, target) in list {
        // Nothing goes from one place on this computer to another.
        if files.contains(&if from_here { source } else { target }.to_lowercase()) {
            st.execute(params![action])?;
        }
    }
    Ok(())
}

pub fn forget(c: &Connection, id: &str) -> Result<()> {
    for t in ["computer_folders", "computer_left", "cloud_only"] {
        c.execute(&format!("DELETE FROM {t} WHERE location_id = ?1"), params![id])?;
    }
    Ok(())
}

pub fn let_claude(c: &Connection, id: &str, rel: &str, on: bool) -> Result<()> {
    ensure!(c.execute("UPDATE computer_folders SET claude = ?3 WHERE location_id = ?1 AND rel = ?2", params![id, rel, on])? == 1, "This folder is not shown any more");
    Ok(())
}

/// Every location of this role, with its folders (lower case) and whether
/// Claude may see them.
pub fn claude_may_see(c: &Connection) -> Result<HashMap<String, Vec<(String, bool)>>> {
    let mut out = HashMap::new();
    for l in db::list_locations(c)?.into_iter().filter(|l| l.kind == roles::COMPUTER) {
        let seen = folders(c, &l.id)?.into_iter().map(|f| (f.rel.to_lowercase(), f.claude)).collect();
        out.insert(l.id, seen);
    }
    Ok(out)
}

// ----------------------------------------------------------------- looking

/// What a look walks through: the chosen folders, without places that have a
/// record of their own.
pub struct Scope {
    folders: Vec<String>,
    skip: HashSet<String>,
}

impl Scope {
    pub fn of(c: &Connection, loc: &Location) -> Result<Scope> {
        let root = Path::new(&loc.root_path);
        let skip = db::list_locations(c)?
            .iter()
            .filter(|l| l.id != loc.id && matches!(l.kind.as_str(), roles::VAULT | roles::STAGING | roles::DEVICE | roles::COMPUTER))
            .filter_map(|l| from_root(Path::new(&l.root_path), root))
            .filter(|r| !r.is_empty())
            .map(|r| r.to_lowercase())
            .collect();
        Ok(Scope { folders: folders(c, &loc.id)?.into_iter().map(|f| f.rel.to_lowercase()).collect(), skip })
    }

    /// Go into this folder, or take this file?
    pub fn takes(&self, rel: &str, is_dir: bool) -> bool {
        let rel = rel.to_lowercase();
        if self.skip.contains(&rel) {
            return false;
        }
        self.folders.iter().any(|f| below(&rel, f) || (is_dir && f.strip_prefix(rel.as_str()).is_some_and(|rest| rest.starts_with('/'))))
    }

    /// Chosen folders that are not there now although the record has files in
    /// them: then the look is not complete, and nothing may be forgotten.
    pub fn missing(&self, c: &Connection, loc: &Location) -> Result<usize> {
        let mut n = 0;
        for f in &self.folders {
            let root = Path::new(&loc.root_path);
            n += (!is_there(root, f) && (root.join(f).is_dir() || planned::below(c, &loc.id, f)?.0 > 0)) as usize;
        }
        Ok(n)
    }
}

/// Is the content of this file somewhere else, so that reading it fetches it?
#[cfg(windows)]
pub fn is_cloud_only(md: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN};
    md.file_attributes() & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS | FILE_ATTRIBUTE_RECALL_ON_OPEN) != 0
}

#[cfg(not(windows))]
pub fn is_cloud_only(_md: &std::fs::Metadata) -> bool {
    false
}

/// Keep which files are only in the cloud. A look that was not complete only
/// adds to the list.
pub fn record_cloud(c: &Connection, id: &str, found: &[String], complete: bool) -> Result<()> {
    let tx = c.unchecked_transaction()?;
    if complete {
        tx.execute("DELETE FROM cloud_only WHERE location_id = ?1", params![id])?;
    }
    {
        let mut st = tx.prepare("INSERT OR IGNORE INTO cloud_only(location_id, rel_path) VALUES(?1, ?2)")?;
        for r in found {
            st.execute(params![id, r])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Is there room to fetch this file and still leave the computer some?
pub fn room_for(free: Option<u64>, size: i64) -> bool {
    free.is_none_or(|f| f >= KEEP_FREE.saturating_add(size.max(0) as u64))
}

/// Tell OneDrive that a file it fetched for the copy need not stay here.
#[cfg(windows)]
pub fn hand_back(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_UNPINNED};
    // What SetFileAttributes may be given, of what the file has.
    const SETTABLE: u32 = 0x1 | 0x2 | 0x4 | 0x20 | 0x2000;
    let now = std::fs::metadata(path)?.file_attributes();
    let w = crate::engine::wide_verbatim(path);
    // SAFETY: the string is NUL-terminated and lives for the call.
    if unsafe { SetFileAttributesW(w.as_ptr(), (now & SETTABLE & !FILE_ATTRIBUTE_PINNED) | FILE_ATTRIBUTE_UNPINNED) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn hand_back(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

// ------------------------------------------------------- where a file stands

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stand {
    New,
    Maybe,
    Planned,
    Left,
    Vault,
}

impl Stand {
    fn as_str(self) -> &'static str {
        match self {
            Stand::New => "new",
            Stand::Maybe => "maybe",
            Stand::Planned => "planned",
            Stand::Left => "left",
            Stand::Vault => "vault",
        }
    }
}

#[derive(Clone)]
struct Here {
    rel: String,
    seen: Seen,
    stand: Stand,
    cloud: bool,
    /// Copies on vaults (drive, path there), or the ones that may be it.
    on: Vec<(String, String)>,
}

/// Files of the same size elsewhere.
struct Other {
    location_id: String,
    vault: bool,
    rel: String,
    /// The name it has, and those it had.
    names: Vec<String>,
    /// Names it may have had.
    guessed: Vec<String>,
    seen: Seen,
}

/// The files at and below `rel`, and where each stands. By the record alone.
fn stands(c: &Connection, loc: &Location, rel: &str) -> Result<Vec<Here>> {
    let files = match planned::file(c, &loc.id, rel)? {
        Some(f) => vec![f],
        None => planned::under(c, &loc.id, rel)?,
    };
    // A vault this folder is part of has these same files, not copies.
    let around: HashSet<String> = db::list_locations(c)?.into_iter().filter(|l| l.kind != roles::COMPUTER && starts_with_ci(Path::new(&loc.root_path), Path::new(&l.root_path))).map(|l| l.id).collect();
    // Most of the record of such a drive is not on it any more, and the owner
    // has not said what became of it: what it lists may be there, no more.
    let in_doubt: HashSet<String> = c.prepare_cached("SELECT location_id FROM gone_reports")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let was = crate::names::Was::load(c)?;
    let mut by_size: HashMap<i64, Vec<Other>> = HashMap::new();
    let mut st = c.prepare_cached(
        "SELECT f.location_id, l.kind, f.rel_path, f.size, f.mtime, f.hash FROM locations l CROSS JOIN files f
         WHERE l.kind IN ('vault', 'staging') AND f.location_id = l.id AND f.size IN (SELECT size FROM files WHERE location_id = ?1)
           AND NOT EXISTS (SELECT 1 FROM mismatches m WHERE m.location_id = f.location_id AND m.rel_path = f.rel_path)",
    )?;
    let mut rows = st.query(params![loc.id])?;
    while let Some(r) = rows.next()? {
        let (location_id, rel): (String, String) = (r.get(0)?, r.get(2)?);
        if around.contains(&location_id) {
            continue;
        }
        let seen = Seen { size: r.get(3)?, mtime: r.get(4)?, hash: r.get(5)? };
        let (guessed, had): (Vec<&String>, Vec<&String>) = was.of(&location_id, &rel).iter().partition(|w| was.guessed(&location_id, &rel, w));
        let named = |l: Vec<&String>| l.into_iter().map(|r| name_of(r).to_lowercase()).collect::<Vec<_>>();
        let (mut names, guessed) = (named(had), named(guessed));
        names.push(name_of(&rel).to_lowercase());
        by_size.entry(seen.size).or_default().push(Other { vault: r.get::<_, String>(1)? == roles::VAULT, names, guessed, location_id, rel, seen });
    }
    let set = |sql: &str| -> Result<HashSet<String>> {
        let mut st = c.prepare_cached(sql)?;
        let rows = st.query_map(params![loc.id], |r| Ok(r.get::<_, String>(0)?.to_lowercase()))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    let planned = set(
        "SELECT a.source_rel FROM actions a JOIN locations t ON t.id = a.target_location_id WHERE a.source_location_id = ?1 AND t.kind IN ('vault', 'staging')
           AND a.kind IN ('copy', 'move', 'replace', 'conflict') AND a.status IN ('pending', 'approved', 'scheduled')",
    )?;
    let left = set("SELECT rel FROM computer_left WHERE location_id = ?1")?;
    let cloud = set("SELECT rel_path FROM cloud_only WHERE location_id = ?1")?;
    let none: Vec<Other> = Vec::new();
    Ok(files
        .into_iter()
        .map(|(rel, seen)| {
            let name = name_of(&rel).to_lowercase();
            let same = by_size.get(&seen.size).unwrap_or(&none);
            let alike = |o: &&Other| match (&seen.hash, &o.seen.hash) {
                (Some(a), Some(b)) => a == b,
                _ => o.names.contains(&name) && (o.seen.mtime - seen.mtime).abs() <= TOLERANCE,
            };
            let is_it = |o: &&Other| alike(o) && !in_doubt.contains(&o.location_id);
            let could_be = |o: &&Other| alike(o) || !matches!((&seen.hash, &o.seen.hash), (Some(_), Some(_))) && (o.names.contains(&name) || o.guessed.contains(&name) || (seen.size >= TELLING && (o.seen.mtime - seen.mtime).abs() <= TOLERANCE));
            let places = |pick: &dyn Fn(&&Other) -> bool| same.iter().filter(|o| o.vault).filter(|o| pick(o)).map(|o| (o.location_id.clone(), o.rel.clone())).collect::<Vec<_>>();
            let key = rel.to_lowercase();
            let (sure, maybe) = (places(&is_it), places(&could_be));
            let (stand, on) = if !sure.is_empty() {
                (Stand::Vault, sure)
            } else if planned.contains(&key) || same.iter().filter(|o| !o.vault).any(|o| is_it(&o)) {
                (Stand::Planned, vec![])
            } else if !left.is_empty() && upwards(&rel).iter().any(|u| left.contains(u)) {
                (Stand::Left, vec![])
            } else if !maybe.is_empty() {
                (Stand::Maybe, maybe)
            } else {
                (Stand::New, vec![])
            };
            Here { cloud: cloud.contains(&key), rel, seen, stand, on }
        })
        .collect())
}

/// `stands` for several picks: each place is looked up once.
#[derive(Default)]
struct Found(HashMap<String, Vec<Here>>);

impl Found {
    fn at(&mut self, c: &Connection, loc: &Location, rel: &str, picks: usize) -> Result<Vec<Here>> {
        if picks == 1 {
            return stands(c, loc, rel);
        }
        if !self.0.contains_key(&loc.id) {
            self.0.insert(loc.id.clone(), stands(c, loc, "")?);
        }
        let rel = rel.to_lowercase();
        Ok(self.0[&loc.id].iter().filter(|h| below(&h.rel.to_lowercase(), &rel)).cloned().collect())
    }
}

fn count(s: &mut ComputerSums, h: &Here) {
    let n = match h.stand {
        Stand::New => &mut s.new,
        Stand::Maybe => &mut s.maybe,
        Stand::Planned => &mut s.planned,
        Stand::Left => &mut s.left,
        Stand::Vault => &mut s.vault,
    };
    for n in [n, &mut s.all] {
        n.files += 1;
        n.bytes += h.seen.size;
    }
    if h.cloud {
        s.cloud.files += 1;
        s.cloud.bytes += h.seen.size;
    }
    if h.stand == Stand::Vault && !h.cloud {
        s.can_free.files += 1;
        s.can_free.bytes += h.seen.size;
    }
}

fn computers(locs: &[Location]) -> impl Iterator<Item = &Location> {
    locs.iter().filter(|l| l.kind == roles::COMPUTER)
}

/// The page: every chosen folder with what is in it.
pub fn view(c: &Connection, locs: &[Location]) -> Result<ComputerView> {
    let mut out = ComputerView::default();
    for l in computers(locs) {
        let last: Option<(String, Option<String>, Option<String>)> =
            c.query_row("SELECT status, finished_at, error FROM scans WHERE location_id = ?1 AND status <> 'running' ORDER BY id DESC LIMIT 1", params![l.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        match last {
            Some((status, at, error)) => {
                // The oldest look counts for the page.
                if out.looked_at.is_none() || at < out.looked_at {
                    out.looked_at = at;
                }
                if status != "done" {
                    out.trouble = error.or(out.trouble);
                }
            }
            None => out.never = true,
        }
        out.location_ids.push(l.id.clone());
        let list = folders(c, &l.id)?;
        let mut sums: Vec<ComputerSums> = list.iter().map(|_| ComputerSums::default()).collect();
        for h in stands(c, l, "")? {
            count(&mut out.sums, &h);
            for (f, s) in list.iter().zip(sums.iter_mut()) {
                if below(&h.rel, &f.rel) {
                    count(s, &h);
                }
            }
        }
        for (f, sums) in list.iter().zip(sums) {
            let path = Path::new(&l.root_path).join(&f.rel);
            out.folders.push(ComputerFolder {
                location_id: l.id.clone(),
                rel: f.rel.clone(),
                name: f.name.clone(),
                missing: !is_there(Path::new(&l.root_path), &f.rel),
                path: path.to_string_lossy().replace('/', "\\"),
                claude: f.claude,
                left: is_left(c, &l.id, &f.rel)?,
                inside: list.iter().find(|o| o.rel != f.rel && below(&f.rel, &o.rel)).map(|o| o.name.clone()),
                goes_to: goes_to(&f.name).into(),
                sums,
            });
        }
    }
    Ok(out)
}

/// Marked itself, or with a folder above it.
fn is_left(c: &Connection, id: &str, rel: &str) -> Result<bool> {
    Ok(mark_over(c, id, rel)?.is_some())
}

fn mark_over(c: &Connection, id: &str, rel: &str) -> Result<Option<String>> {
    // In lower case by Rust: SQLite only knows that of plain letters.
    let marks: Vec<String> = c.prepare_cached("SELECT rel FROM computer_left WHERE location_id = ?1")?.query_map(params![id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let up = upwards(rel);
    Ok(marks.into_iter().filter(|m| up.contains(&m.to_lowercase())).max_by_key(|m| m.len()))
}

/// The standard folder things from here usually belong in.
fn goes_to(name: &str) -> &'static str {
    let n = name.to_lowercase();
    ["Documents", "Pictures", "Music", "Videos"].into_iter().find(|f| n.starts_with(&f.to_lowercase())).unwrap_or(crate::layout::UNPROCESSED)
}

/// What is directly in a folder.
pub fn list(c: &Connection, locs: &[Location], id: &str, rel: &str) -> Result<Vec<ComputerRow>> {
    let l = computers(locs).find(|l| l.id == id).ok_or_else(|| anyhow!("This folder is not shown any more"))?;
    let rel = plain(rel);
    let depth = if rel.is_empty() { 0 } else { rel.len() + 1 };
    let name_of_drive = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_default();
    let mut dirs: BTreeMap<String, ComputerRow> = BTreeMap::new();
    let mut files = Vec::new();
    for h in stands(c, l, &rel)? {
        let rest = h.rel.get(depth..).unwrap_or("");
        match rest.split_once('/') {
            Some((dir, _)) => {
                let row = dirs.entry(dir.to_lowercase()).or_insert_with(|| ComputerRow { rel: h.rel[..depth + dir.len()].to_string(), name: dir.to_string(), is_dir: true, ..Default::default() });
                row.mtime = row.mtime.max(h.seen.mtime);
                count(&mut row.sums, &h);
            }
            None if rest.is_empty() => {}
            None => {
                let mut row = ComputerRow { rel: h.rel.clone(), name: rest.to_string(), mtime: h.seen.mtime, stand: h.stand.as_str().into(), on: h.on.iter().take(4).map(|(id, rel)| format!("{}: {rel}", name_of_drive(id))).collect(), ..Default::default() };
                count(&mut row.sums, &h);
                files.push(row);
            }
        }
    }
    files.sort_by_key(|f| f.name.to_lowercase());
    let mut out: Vec<ComputerRow> = dirs.into_values().chain(files).collect();
    for r in &mut out {
        r.left = is_left(c, id, &r.rel)?;
    }
    Ok(out)
}

// --------------------------------------------------------- what is decided

/// The picks without those inside another one, with their location.
fn tidy<'a>(locs: &'a [Location], picks: &[ComputerPick]) -> Result<Vec<(&'a Location, String)>> {
    ensure!(!picks.is_empty(), "Tick something first.");
    let mut out: Vec<(&Location, String)> = Vec::new();
    for p in picks {
        let l = computers(locs).find(|l| l.id == p.location_id).ok_or_else(|| anyhow!("This folder is not shown any more"))?;
        out.push((l, plain(&p.rel)));
    }
    let all: Vec<(String, String)> = out.iter().map(|(l, r)| (l.id.clone(), r.to_lowercase())).collect();
    let mut taken = HashSet::new();
    out.retain(|(l, r)| {
        let r = r.to_lowercase();
        !all.iter().any(|(i, o)| *i == l.id && *o != r && below(&r, o)) && taken.insert((l.id.clone(), r))
    });
    Ok(out)
}

/// Leave these on the computer, or take that back.
pub fn leave(c: &mut Connection, locs: &[Location], picks: &[ComputerPick], on: bool) -> Result<()> {
    let picks = tidy(locs, picks)?;
    let mut found = Found::default();
    // Copies planned from here and not made yet are off.
    let mut off: HashMap<String, HashSet<String>> = HashMap::new();
    if on {
        for (l, rel) in &picks {
            off.entry(l.id.clone()).or_default().extend(found.at(c, l, rel, picks.len())?.into_iter().filter(|h| h.stand == Stand::Planned).map(|h| h.rel.to_lowercase()));
        }
    }
    let tx = c.transaction()?;
    for (l, rel) in &picks {
        if let Some(over) = mark_over(&tx, &l.id, rel)?.filter(|o| o.to_lowercase() != rel.to_lowercase()) {
            if on {
                continue;
            }
            bail!("It stays here with the folder {}; take that one back first.", if over.is_empty() { &l.name } else { name_of(&over) });
        }
        // One mark says it for everything below.
        let marks: Vec<String> = tx.prepare("SELECT rel FROM computer_left WHERE location_id = ?1")?.query_map(params![l.id], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        for m in marks.iter().filter(|m| below(&m.to_lowercase(), &rel.to_lowercase())) {
            tx.execute("DELETE FROM computer_left WHERE location_id = ?1 AND rel = ?2", params![l.id, m])?;
        }
        if on {
            tx.execute("INSERT INTO computer_left(location_id, rel, at) VALUES(?1, ?2, ?3)", params![l.id, rel, db::now()])?;
        }
    }
    for (id, files) in &off {
        call_off(&tx, id, files, "kind = 'copy' AND status IN ('pending', 'approved', 'failed')")?;
    }
    tx.commit()?;
    Ok(())
}

/// The vault a standard folder goes to when the owner has not said: the one
/// assigned to it, the one that has most of it, the one with most room.
pub fn usual_vault(c: &Connection, locs: &[Location], folder: &str) -> Result<Option<String>> {
    let vaults: Vec<&Location> = locs.iter().filter(|l| l.kind == roles::VAULT && !l.retired_vault).collect();
    let is_one = |id: &String| vaults.iter().any(|v| v.id == *id);
    if let Some(id) = db::folder_vaults(c)?.remove(folder).filter(is_one) {
        return Ok(Some(id));
    }
    if let Some((id, _)) = crate::rules::folder_holders(c)?.remove(folder).filter(|(id, _)| is_one(id)) {
        return Ok(Some(id));
    }
    Ok(vaults.iter().max_by_key(|v| v.free_bytes.unwrap_or(0)).map(|v| v.id.clone()))
}

/// Plan the copies. Files that are on a vault, on their way or left here do
/// not go along; one the owner points at itself does, although left before.
pub fn back_up(c: &Connection, locs: &[Location], picks: &[ComputerPick], to: &str, folder: &str) -> Result<PlannedReport> {
    let to = locs.iter().find(|l| l.id == to && matches!(l.kind.as_str(), roles::VAULT | roles::STAGING)).ok_or_else(|| anyhow!("Choose a vault."))?;
    let folder = crate::layout::STANDARD_FOLDERS.iter().find(|f| f.eq_ignore_ascii_case(folder)).ok_or_else(|| anyhow!("Choose one of the standard folders."))?;
    let mut wanted = Vec::new();
    let picks = tidy(locs, picks)?;
    let (mut found, n) = (Found::default(), picks.len());
    for (l, rel) in picks {
        let own = if rel.is_empty() { l.name.clone() } else { name_of(&rel).to_string() };
        let meant = is_left(c, &l.id, &rel)?;
        for h in found.at(c, l, &rel, n)? {
            if !(matches!(h.stand, Stand::New | Stand::Maybe) || (h.stand == Stand::Left && meant)) {
                continue;
            }
            let rest = if rel.is_empty() { h.rel.as_str() } else { h.rel.get(rel.len()..).unwrap_or("").trim_start_matches('/') };
            let place = if rest.is_empty() {
                name_of(&h.rel).to_string() // the pick is a file
            } else if own.eq_ignore_ascii_case(folder) {
                rest.to_string()
            } else {
                format!("{own}/{rest}")
            };
            wanted.push(planned::Wanted { from: l, rel: h.rel.clone(), seen: h.seen.clone(), target_rel: format!("{folder}/{place}") });
        }
    }
    let mut out = PlannedReport::default();
    // A plan for the same place would push out one made before, for another
    // file; the owner would not notice.
    let mut st = c.prepare("SELECT target_rel, source_location_id, source_rel FROM actions WHERE target_location_id = ?1 AND kind IN ('copy', 'move', 'replace', 'conflict') AND status IN ('pending', 'approved', 'scheduled')")?;
    let coming: HashMap<String, (String, String)> = st
        .query_map(params![to.id], |r| Ok((r.get::<_, String>(0)?.to_lowercase(), (r.get(1)?, r.get::<_, String>(2)?.to_lowercase()))))?
        .collect::<rusqlite::Result<_>>()?;
    wanted.retain(|w| {
        let free = coming.get(&w.target_rel.to_lowercase()).is_none_or(|(id, rel)| *id == w.from.id && *rel == w.rel.to_lowercase());
        if !free {
            out.skipped.push(format!("{}: another file with this name is on its way there; choose another folder for it", w.rel));
        }
        free
    });
    planned::plan_files(c, to, wanted, false, &mut out)?;
    Ok(out)
}

/// Plan to take files that are on a vault off the computer. Whether the two
/// are the same is settled when it is done, by their whole content
/// (`apply::erase`), like for any duplicate.
pub fn free(c: &Connection, locs: &[Location], picks: &[ComputerPick]) -> Result<PlannedReport> {
    let spots = |sql: &str| -> Result<HashSet<(String, String)>> {
        let mut st = c.prepare(sql)?;
        let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?.to_lowercase())))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    // Copies on vaults that are going away or being replaced themselves.
    let going = spots(
        "SELECT target_location_id, target_rel FROM actions WHERE (kind IN ('delete', 'release') AND status IN ('approved', 'scheduled'))
           OR (kind IN ('replace', 'conflict') AND status IN ('pending', 'approved', 'scheduled')) OR (kind IN ('copy', 'move') AND proof = 'in_way' AND status IN ('pending', 'approved', 'scheduled'))
         UNION SELECT source_location_id, source_rel FROM actions WHERE kind = 'move' AND status IN ('pending', 'approved', 'scheduled')",
    )?;
    // Files something still has to be copied from.
    let needed = spots("SELECT source_location_id, source_rel FROM actions WHERE status IN ('pending', 'approved', 'scheduled') AND source_location_id <> ''")?;
    let twins = db::twin_keys(c)?;
    let is_twin = |id: &str, rel: &str| twins.contains(&(id.to_string(), crate::twins::key(rel)));
    let was = crate::names::Was::load(c)?;
    let mut out = PlannedReport { target_location_id: HOME.into(), ..Default::default() };
    let mut plan: Vec<NewAction> = Vec::new();
    let drives: Vec<&Location> = locs.iter().filter(|d| !matches!(d.kind.as_str(), roles::COMPUTER | roles::CLOUD | roles::IGNORED | roles::DEVICE)).collect();
    let picks = tidy(locs, picks)?;
    let (mut found, n) = (Found::default(), picks.len());
    for (l, rel) in picks {
        for h in found.at(c, l, &rel, n)? {
            // On a drive that was added around or in this folder since: that
            // drive's own file, not one of this computer's.
            if let Some(d) = drives.iter().find(|d| starts_with_ci(&Path::new(&l.root_path).join(&h.rel), Path::new(&d.root_path))) {
                out.skipped.push(format!("{}: it is on {}", h.rel, d.name));
                continue;
            }
            if h.stand != Stand::Vault || h.cloud || h.seen.size == 0 || is_twin(&l.id, &h.rel) || needed.contains(&(l.id.clone(), h.rel.to_lowercase())) {
                out.already += 1; // stays as it is
                continue;
            }
            // Under another name there the file would lose the one it has here.
            if let Some((_, there)) = h.on.first().filter(|_| !h.on.iter().any(|(id, r)| was.same_name(id, r, &h.rel))) {
                out.skipped.push(format!("{}: the copy on the vault has another name ({})", h.rel, there.rsplit('/').next().unwrap_or(there)));
                continue;
            }
            let stays = h
                .on
                .iter()
                .filter(|(id, rel)| was.same_name(id, rel, &h.rel))
                .filter(|(id, rel)| !going.contains(&(id.clone(), rel.to_lowercase())) && !is_twin(id, rel))
                .filter_map(|(id, rel)| locs.iter().find(|v| v.id == *id).map(|v| (v, rel)))
                .max_by_key(|(v, _)| v.online);
            let Some((v, there)) = stays else {
                out.skipped.push(format!("{}: its copy on the vault is about to change", h.rel));
                continue;
            };
            let hash = planned::file(c, &v.id, there)?.and_then(|(_, s)| s.hash);
            plan.push(NewAction {
                kind: "delete".into(),
                target_location_id: l.id.clone(),
                target_rel: h.rel.clone(),
                source_location_id: v.id.clone(),
                source_rel: there.clone(),
                size: h.seen.size,
                reason: format!("To free space on this computer; the copy on {} stays", v.name),
                proof: if h.seen.hash.is_some() && h.seen.hash == hash { "same" } else { "likely" }.into(),
                ..Default::default()
            });
            out.planned += 1;
            out.bytes += h.seen.size;
            if !v.online && !out.needs.contains(&v.name) {
                out.needs.push(v.name.clone());
            }
        }
    }
    let tx = c.unchecked_transaction()?;
    for a in &plan {
        tx.execute("DELETE FROM actions WHERE kind = 'delete' AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE AND status <> 'done'", params![a.target_location_id, a.target_rel])?;
    }
    db::add_user_actions(&tx, &plan)?;
    for a in &plan {
        tx.execute(
            "UPDATE actions SET status = 'approved', seen_stamp = 'user', source_rel = ?1, note = NULL, fault = NULL, updated_at = ?2
             WHERE kind = 'delete' AND target_location_id = ?3 AND target_rel = ?4 AND source_location_id = ?5",
            params![a.source_rel, db::now(), a.target_location_id, a.target_rel, a.source_location_id],
        )?;
    }
    tx.commit()?;
    Ok(out)
}
