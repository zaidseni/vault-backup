//! What a scan found new, changed, gone or moved since last time, kept until
//! the drive comes again or the owner has dealt with it
//! (docs/DESIGN-v9-folders.md). A list to read: nothing is copied or erased on
//! the strength of it alone.

use crate::db::IndexedFile;
use crate::models::Location;
use crate::roles;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS news (
    location_id TEXT NOT NULL,
    rel_path TEXT NOT NULL COLLATE NOCASE,
    what TEXT NOT NULL,
    from_rel TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    hash TEXT,
    at TEXT NOT NULL,
    PRIMARY KEY(location_id, rel_path)
);";

pub const NEW: &str = "new";
pub const CHANGED: &str = "changed";
pub const GONE: &str = "gone";
pub const MOVED: &str = "moved";

const TOLERANCE: i64 = 2;
/// A drive that is always connected never comes again.
const KEEP_DAYS: i64 = 14;
/// Smaller ones share size and date by chance.
const TELLING_SIZE: i64 = 1024;

#[derive(Debug, Clone)]
pub struct News {
    pub location_id: String,
    pub rel: String,
    pub what: String,
    /// Moved: where it was.
    pub from: String,
    pub size: i64,
    pub mtime: i64,
    pub hash: Option<String>,
    pub at: String,
}

/// Is there a "last time"? The first complete look at a drive is not news.
pub fn wanted(c: &Connection, loc: &Location) -> Result<bool> {
    Ok(loc.kind != roles::COMPUTER && c.query_row("SELECT EXISTS(SELECT 1 FROM scans WHERE location_id = ?1 AND status = 'done')", params![loc.id], |r| r.get(0))?)
}

/// The drive came again: what was told last time makes room, but for files
/// that are gone and nowhere else.
pub fn start(c: &Connection, loc: &Location, again: bool) -> Result<()> {
    let old = (chrono::Utc::now() - chrono::Duration::days(KEEP_DAYS)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    c.execute("DELETE FROM news WHERE location_id = ?1 AND what <> 'gone' AND (?2 OR at < ?3)", params![loc.id, again, old])?;
    for n in of(c, Some(&loc.id))?.into_iter().filter(|n| n.what == GONE && (again || n.at < old)) {
        if !elsewhere(c, &n)?.is_empty() {
            forget(c, &n)?;
        }
    }
    Ok(())
}

/// A file the record did not have, or had with another size or date.
pub fn found(c: &Connection, loc: &str, rel: &str, size: i64, mtime: i64, known: bool, at: &str) -> Result<()> {
    c.prepare_cached(
        "INSERT INTO news(location_id, rel_path, what, size, mtime, at) VALUES(?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(location_id, rel_path) DO UPDATE SET
            what = CASE WHEN news.what <> 'gone' THEN news.what
                WHEN news.size = excluded.size AND ABS(news.mtime - excluded.mtime) <= ?7 THEN 'back' ELSE 'changed' END,
            size = excluded.size, mtime = excluded.mtime, hash = NULL, at = excluded.at",
    )?
    .execute(params![loc, rel, if known { CHANGED } else { NEW }, size, mtime, at, TOLERANCE])?;
    let back = c.prepare_cached("DELETE FROM news WHERE location_id = ?1 AND rel_path = ?2 AND what = 'back'")?.execute(params![loc, rel])? > 0;
    // Another file where one was missing: the names were those of the other.
    if !known && !back {
        crate::names::forget(c, loc, rel)?;
    }
    Ok(())
}

/// A file on record that a complete scan did not find.
pub fn lost(c: &Connection, loc: &str, f: &IndexedFile, at: &str) -> Result<()> {
    c.prepare_cached("INSERT OR REPLACE INTO news(location_id, rel_path, what, size, mtime, hash, at) VALUES(?1, ?2, 'gone', ?3, ?4, ?5, ?6)")?
        .execute(params![loc, f.rel.replace('\\', "/"), f.size, f.mtime, f.hash, at])?;
    Ok(())
}

fn name(rel: &str) -> String {
    rel.rsplit('/').next().unwrap_or(rel).to_lowercase()
}

fn folder(rel: &str) -> String {
    crate::keep::parent(rel).to_lowercase()
}

/// After a complete scan: gone here and new there is one file that moved.
/// `agreed`: the owner has said already that the rest is their doing.
pub fn settle(c: &Connection, loc: &str, agreed: bool) -> Result<()> {
    let all = of(c, Some(loc))?;
    let mut gone: Vec<&News> = all.iter().filter(|n| n.what == GONE).collect();
    let mut new: Vec<&News> = all.iter().filter(|n| n.what == NEW).collect();
    type Key = (String, i64, i64);
    let by_name = |n: &News| -> Option<Key> { Some((name(&n.rel), n.size, 0)) };
    let by_place = |n: &News| -> Option<Key> { (n.size >= TELLING_SIZE).then(|| (folder(&n.rel), n.size, n.mtime)) };
    for key in [&by_name as &dyn Fn(&News) -> Option<Key>, &by_place] {
        let sorted = |list: &[&News]| {
            let mut m: HashMap<Key, Vec<usize>> = HashMap::new();
            for (i, n) in list.iter().enumerate() {
                if let Some(k) = key(n) {
                    m.entry(k).or_default().push(i);
                }
            }
            m
        };
        let there = sorted(&new);
        let (mut went, mut came): (HashSet<String>, HashSet<String>) = Default::default();
        for (k, g) in sorted(&gone) {
            let (Some(n), [g]) = (there.get(&k), g.as_slice()) else { continue };
            let [n] = n.as_slice() else { continue };
            let (g, n) = (gone[*g], new[*n]);
            if (g.mtime - n.mtime).abs() > TOLERANCE {
                continue;
            }
            c.execute("DELETE FROM news WHERE location_id = ?1 AND rel_path = ?2", params![loc, g.rel])?;
            c.execute("UPDATE news SET what = 'moved', from_rel = ?3, hash = ?4 WHERE location_id = ?1 AND rel_path = ?2", params![loc, n.rel, g.rel, g.hash])?;
            // The same name, size and date in another folder is as good as a
            // copy at the same path; another name is not.
            let sure = g.size >= TELLING_SIZE && name(&g.rel) == name(&n.rel);
            crate::names::renamed(c, loc, &g.rel, &n.rel, sure)?;
            went.insert(g.rel.clone());
            came.insert(n.rel.clone());
        }
        gone.retain(|g| !went.contains(&g.rel));
        new.retain(|n| !came.contains(&n.rel));
    }
    // Another file at a place says nothing about the one that was there.
    for n in &new {
        crate::names::forget(c, loc, &n.rel)?;
    }
    if agreed {
        c.execute("DELETE FROM news WHERE location_id = ?1 AND what = 'gone'", params![loc])?;
    }
    Ok(())
}

/// How much a scan reads to prove renames. The rest waits for a deep scan.
const PROVE_BYTES: i64 = 2 << 30;

/// The files `settle` took for renamed ones on the strength of size and date,
/// against what was read of them under the old name. The same contents: the
/// name is certain. Others: one file is gone and another one is new.
pub fn prove(c: &Connection, loc: &crate::models::Location, cancel: &std::sync::atomic::AtomicBool) -> Result<()> {
    let guessed = c
        .prepare(
            "SELECT w.rel_path, w.from_rel, w.size, w.hash, w.at, f.mtime, f.hash FROM news w
             JOIN names n ON n.location_id = w.location_id AND n.rel_path = w.rel_path AND n.was = w.from_rel AND n.sure = 0
             JOIN files f ON f.location_id = w.location_id AND f.rel_path = w.rel_path AND f.size = w.size
             WHERE w.location_id = ?1 AND w.what = 'moved' AND w.hash IS NOT NULL ORDER BY w.size, w.rel_path",
        )?
        .query_map([&loc.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))?
        .collect::<rusqlite::Result<Vec<(String, String, i64, String, String, i64, Option<String>)>>>()?;
    let mut left = PROVE_BYTES;
    for (rel, from, size, was, at, mtime, read) in guessed {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            break;
        }
        let is = match read {
            Some(h) => h,
            None if size > left => continue,
            None => {
                left -= size;
                // One that cannot be read now stays a guess.
                let Ok(h) = crate::scan::hash_file_cancellable(&std::path::Path::new(&loc.root_path).join(&rel), cancel) else { continue };
                crate::db::save_sums(c, &loc.id, &rel, size, mtime, Some(&h), None)?;
                h
            }
        };
        if is == was {
            c.execute("UPDATE names SET sure = 1 WHERE location_id = ?1 AND rel_path = ?2 AND was = ?3", params![loc.id, rel, from])?;
            continue;
        }
        crate::names::forget(c, &loc.id, &rel)?;
        c.execute("UPDATE news SET what = 'new', from_rel = '', hash = NULL WHERE location_id = ?1 AND rel_path = ?2", params![loc.id, rel])?;
        c.execute("INSERT OR REPLACE INTO news(location_id, rel_path, what, size, mtime, hash, at) VALUES(?1, ?2, 'gone', ?3, ?4, ?5, ?6)", params![loc.id, from, size, mtime, was, at])?;
    }
    Ok(())
}

fn of(c: &Connection, loc: Option<&str>) -> Result<Vec<News>> {
    let mut st = c.prepare("SELECT location_id, rel_path, what, from_rel, size, mtime, hash, at FROM news WHERE ?1 IS NULL OR location_id = ?1 ORDER BY rel_path")?;
    let rows = st.query_map(params![loc], |r| {
        Ok(News { location_id: r.get(0)?, rel: r.get(1)?, what: r.get(2)?, from: r.get(3)?, size: r.get(4)?, mtime: r.get(5)?, hash: r.get(6)?, at: r.get(7)? })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// What still holds: a gone file has not come back, another is still there.
pub fn list(c: &Connection) -> Result<Vec<News>> {
    let mut there = c.prepare(
        "SELECT EXISTS(SELECT 1 FROM files WHERE location_id = ?1 AND rel_path = ?2) OR EXISTS(SELECT 1 FROM twins WHERE location_id = ?1 AND rel_path = ?2 COLLATE NOCASE)",
    )?;
    let mut out = Vec::new();
    for n in of(c, None)? {
        if there.query_row(params![n.location_id, n.rel], |r| r.get::<_, bool>(0))? != (n.what == GONE) {
            out.push(n);
        }
    }
    Ok(out)
}

pub fn forget(c: &Connection, n: &News) -> Result<()> {
    c.prepare_cached("DELETE FROM news WHERE location_id = ?1 AND rel_path = ?2")?.execute(params![n.location_id, n.rel])?;
    Ok(())
}

pub fn forget_drive(c: &Connection, id: &str) -> Result<()> {
    c.execute("DELETE FROM news WHERE location_id = ?1", params![id])?;
    Ok(())
}

/// Where else a file is on record, by content or by name and size: (drive,
/// path there), vaults first. Not on a drive whose record is in doubt, nor a
/// copy that is damaged.
pub fn elsewhere(c: &Connection, n: &News) -> Result<Vec<(String, String)>> {
    let mut st = c.prepare_cached(
        "SELECT f.location_id, f.rel_path, f.hash, l.kind FROM locations l CROSS JOIN files f
         WHERE l.kind IN ('vault', 'staging', 'device', 'cloud') AND f.location_id = l.id AND f.size = ?1
           AND NOT EXISTS (SELECT 1 FROM gone_reports g WHERE g.location_id = l.id)
           AND NOT EXISTS (SELECT 1 FROM mismatches m WHERE m.location_id = f.location_id AND m.rel_path = f.rel_path)",
    )?;
    let me = name(&n.rel);
    let mut was = c.prepare_cached("SELECT was FROM names WHERE location_id = ?1 AND rel_path = ?2 AND sure = 1")?;
    let mut out: Vec<(i32, String, String)> = Vec::new();
    for row in st.query_map(params![n.size], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?)))? {
        let (loc, rel, hash, kind) = row?;
        let same = match (&hash, &n.hash) {
            (Some(a), Some(b)) => a == b,
            _ if name(&rel.replace('\\', "/")) == me => true,
            _ => was.query_map(params![loc, rel], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?.iter().any(|w| name(w) == me),
        };
        if same {
            let first = ["vault", "staging", "device"].iter().position(|k| *k == kind).unwrap_or(3) as i32;
            out.push((first, loc, rel));
        }
    }
    out.sort();
    Ok(out.into_iter().map(|(_, l, r)| (l, r)).collect())
}

/// When the drive was last looked at before the scan that found this (`at`:
/// its stamp, which ends in its number).
pub fn last_time(c: &Connection, loc: &str, at: &str) -> Result<Option<String>> {
    let Some(scan) = at.rsplit_once('#').and_then(|(_, id)| id.parse::<i64>().ok()) else { return Ok(None) };
    Ok(c.query_row("SELECT MAX(finished_at) FROM scans WHERE location_id = ?1 AND status = 'done' AND id < ?2", params![loc, scan], |r| r.get::<_, Option<String>>(0))?)
}
