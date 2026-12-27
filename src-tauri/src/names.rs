//! The names a file had before (docs/DESIGN-v10-map.md, 5). Files are matched
//! by their path all over the app; this keeps a renamed file from being taken
//! for another one: it is not backed up again, and its copies under the old
//! name are still known as copies. An old name never lets anything be
//! replaced, and nothing is erased on its strength alone: the contents are
//! compared in full before any erase.

use crate::keep;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS names (
    location_id TEXT NOT NULL,
    rel_path TEXT NOT NULL COLLATE NOCASE,
    was TEXT NOT NULL COLLATE NOCASE,
    at TEXT NOT NULL,
    sure INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY(location_id, rel_path, was)
);
CREATE INDEX IF NOT EXISTS idx_names_was ON names(was);";

/// A vault has the file `d` under another name now: the contents are known to
/// be the same, or the app itself did the renaming and size and date fit as
/// they have to for a copy at the same path. A name that was only worked out
/// after a scan is no proof: a file left out of the backup because of it
/// might be on no vault at all. For the planner's queries over `files d`.
pub const VAULT_HAS_IT: &str = "EXISTS (
    SELECT 1 FROM names n JOIN locations ln ON ln.id = n.location_id AND ln.kind = 'vault'
    JOIN files vn ON vn.location_id = n.location_id AND vn.rel_path = n.rel_path
    WHERE n.was = d.rel_path AND vn.size = d.size
      AND (vn.hash = d.hash OR (n.sure = 1 AND (vn.hash IS NULL OR d.hash IS NULL) AND vn.mtime >= d.mtime - 2)))";

/// The file at `from` is at `to` now, on the same drive. `sure`: the app
/// moved it, or was told; not when a scan only makes it likely.
pub fn renamed(c: &Connection, loc: &str, from: &str, to: &str, sure: bool) -> Result<()> {
    if from.to_lowercase() == to.to_lowercase() {
        return Ok(());
    }
    let had = known(c, loc, from)?;
    forget(c, loc, to)?;
    forget(c, loc, from)?;
    put(c, loc, to, had.iter().map(|(w, s)| (w.as_str(), *s && sure)).chain([(from, sure)]))
}

/// The record follows a rename on the disk: the same row, with all that was
/// read of the file, under the new path. So does what was found wrong with
/// it, and what the owner said no to.
pub fn record(c: &Connection, loc: &str, from: &str, to: &str) -> Result<()> {
    if from.to_lowercase() != to.to_lowercase() {
        crate::db::delete_file(c, loc, to)?;
        c.prepare_cached("DELETE FROM mismatches WHERE location_id = ?1 AND rel_path = ?2")?.execute(params![loc, to])?;
    }
    for sql in [
        "UPDATE files SET rel_path = ?3 WHERE location_id = ?1 AND rel_path = ?2",
        "UPDATE mismatches SET rel_path = ?3 WHERE location_id = ?1 AND rel_path = ?2",
        "UPDATE OR REPLACE actions SET target_rel = ?3 WHERE status = 'rejected' AND kind IN ('delete', 'release') AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE",
        "UPDATE actions SET source_rel = ?3 WHERE status = 'rejected' AND kind IN ('delete', 'release', 'copy', 'replace', 'conflict') AND source_location_id = ?1 AND source_rel = ?2",
    ] {
        c.prepare_cached(sql)?.execute(params![loc, from, to])?;
    }
    renamed(c, loc, from, to, true)
}

/// Files or folders were renamed or moved with the file list, in this order.
/// What they are on record as follows, on every registered drive that holds
/// both places.
pub fn on_disk<P: AsRef<Path>>(c: &mut Connection, moves: &[(P, P)]) -> Result<()> {
    let tx = c.transaction()?;
    let locs = crate::rules::resolved_locations(&tx)?;
    for (from, to) in moves.iter().map(|(a, b)| (a.as_ref(), b.as_ref())) {
        for l in locs.iter().filter(|l| l.online) {
            let below = |p: &Path| -> Option<String> {
                let root = Path::new(&l.root_path);
                let rel: std::path::PathBuf = crate::files::starts_with_ci(p, root).then(|| p.components().skip(root.components().count()).collect())?;
                Some(rel.to_string_lossy().replace('\\', "/")).filter(|r| !r.is_empty())
            };
            let (Some(a), Some(b)) = (below(from), below(to)) else { continue };
            let rows: Vec<String> = match crate::planned::file(&tx, &l.id, &a)? {
                Some((r, _)) => vec![r],
                None if to.is_file() => continue, // not on record
                None => crate::planned::under(&tx, &l.id, &a)?.into_iter().map(|(r, _)| r).collect(),
            };
            for r in rows {
                let Some(rest) = r.get(a.len()..) else { continue };
                record(&tx, &l.id, &r, &format!("{b}{rest}"))?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// A copy of a file knows its names too.
pub fn copied(c: &Connection, from: (&str, &str), to: (&str, &str)) -> Result<()> {
    let had = known(c, from.0, from.1)?;
    forget(c, to.0, to.1)?;
    // Copied under another name than the one it has there.
    let other = (from.1.to_lowercase() != to.1.to_lowercase()).then_some((from.1, true));
    put(c, to.0, to.1, had.iter().map(|(w, s)| (w.as_str(), *s)).chain(other))
}

fn put<'a>(c: &Connection, loc: &str, rel: &str, was: impl Iterator<Item = (&'a str, bool)>) -> Result<()> {
    let mut st = c.prepare_cached("INSERT OR IGNORE INTO names(location_id, rel_path, was, at, sure) VALUES(?1, ?2, ?3, ?4, ?5)")?;
    for (w, sure) in was.filter(|(w, _)| w.to_lowercase() != rel.to_lowercase()) {
        st.execute(params![loc, rel, w, crate::db::now(), sure])?;
    }
    Ok(())
}

fn known(c: &Connection, loc: &str, rel: &str) -> Result<Vec<(String, bool)>> {
    let mut st = c.prepare_cached("SELECT was, sure FROM names WHERE location_id = ?1 AND rel_path = ?2 ORDER BY rowid")?;
    let rows = st.query_map(params![loc, rel], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The paths this file had, the last one last.
#[cfg(test)]
pub fn of(c: &Connection, loc: &str, rel: &str) -> Result<Vec<String>> {
    Ok(known(c, loc, rel)?.into_iter().map(|(w, _)| w).collect())
}

/// Another file is, or will be, at this place.
pub fn forget(c: &Connection, loc: &str, rel: &str) -> Result<()> {
    c.prepare_cached("DELETE FROM names WHERE location_id = ?1 AND rel_path = ?2")?.execute(params![loc, rel])?;
    Ok(())
}

pub fn forget_drive(c: &Connection, loc: &str) -> Result<()> {
    c.execute("DELETE FROM names WHERE location_id = ?1", params![loc])?;
    Ok(())
}

/// All former names, for questions about many files.
#[derive(Debug, Clone, Default)]
pub struct Was(HashMap<(String, String), Vec<String>>, HashSet<(String, String, String)>);

impl Was {
    pub fn load(c: &Connection) -> Result<Was> {
        let mut out: HashMap<(String, String), Vec<String>> = HashMap::new();
        let mut guessed = HashSet::new();
        let mut st = c.prepare("SELECT location_id, rel_path, was, sure FROM names ORDER BY rowid")?;
        for row in st.query_map([], |r| Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?.to_lowercase()), r.get::<_, String>(2)?, r.get::<_, bool>(3)?)))? {
            let (at, was, sure) = row?;
            if !sure {
                guessed.insert((at.0.clone(), at.1.clone(), was.clone()));
            }
            out.entry(at).or_default().push(was);
        }
        Ok(Was(out, guessed))
    }

    pub fn of(&self, loc: &str, rel: &str) -> &[String] {
        if self.0.is_empty() {
            return &[];
        }
        self.0.get(&(loc.to_string(), rel.to_lowercase())).map(Vec::as_slice).unwrap_or_default()
    }

    /// Only worked out after a scan: no proof that a file is backed up.
    pub fn guessed(&self, loc: &str, rel: &str, was: &str) -> bool {
        !self.1.is_empty() && self.1.contains(&(loc.to_string(), rel.to_lowercase(), was.to_string()))
    }

    /// The name of `other` is one the file at (`loc`, `rel`) had, not the one
    /// it has: with this one kept, no name is lost that is not on record.
    pub fn called(&self, loc: &str, rel: &str, other: &str) -> Option<&str> {
        if keep::same_name(rel, other) {
            return None;
        }
        self.of(loc, rel).iter().find(|w| keep::same_name(w, other)).map(String::as_str)
    }

    /// May the file `goes` go for the sake of the one at (`loc`, `stays`), as
    /// far as names are concerned? They have one name, or the one that stays
    /// was called like the other. Not the other way round: then the name the
    /// owner gave last would be lost.
    pub fn same_name(&self, loc: &str, stays: &str, goes: &str) -> bool {
        keep::same_name(stays, goes) || self.called(loc, stays, goes).is_some()
    }
}
