//! Which copy of a file stays: one rule for the planner (Back up) and the
//! Library (Find), so the two never ask for opposite erases. In this order:
//! what the owner chose for these files (see `keep_on`), then for two
//! folders; an erase already approved; the vault the folder is assigned to;
//! the owner's order of drives; a copy outside Unprocessed; the fuller folder,
//! so that folders stay together; the fuller vault that still has its
//! headroom, so that one is filled before the next; the shortest path; the
//! oldest (or newest) copy.

use crate::db;
use crate::layout;
use crate::library::top_folder;
use crate::names::Was;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

const ORDER: &str = "keep_order";
const NEWEST: &str = "keep_newest";
/// Percent of a vault that stays free: one with less is not recommended for
/// keeping a file that another one has too.
pub const HEADROOM: i64 = 15;

/// One copy of a file, as the catalog has it.
#[derive(Debug, Clone, Default)]
pub struct Copy {
    pub location_id: String,
    pub rel: String,
    pub size: i64,
    pub mtime: i64,
    pub hash: Option<String>,
    pub ends: Option<String>,
}

/// What the catalog can say about two files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proof {
    /// Both were read in full and match.
    Same,
    /// Nothing tells them apart so far; not both read in full.
    Likely,
    /// Another size, other ends or another checksum: not the same file.
    Different,
}

impl Proof {
    pub fn as_str(self) -> &'static str {
        match self {
            Proof::Same => "same",
            Proof::Likely => "likely",
            Proof::Different => "different",
        }
    }
}

pub fn compare(a: &Copy, b: &Copy) -> Proof {
    if a.size != b.size {
        return Proof::Different;
    }
    match (&a.hash, &b.hash) {
        (Some(x), Some(y)) if x == y => Proof::Same,
        (Some(_), Some(_)) => Proof::Different,
        _ if matches!((&a.ends, &b.ends), (Some(x), Some(y)) if x != y) => Proof::Different,
        _ => Proof::Likely,
    }
}

pub fn parent(rel: &str) -> &str {
    rel.rfind('/').map(|i| &rel[..i]).unwrap_or("")
}

/// The name a copy was made of, for one that Windows made: " (1)", " - Copy",
/// " - Copy (2)" (also in Portuguese and Spanish). A longer number, or any
/// other ending, is part of the name.
fn copy_of(stem: &str) -> Option<&str> {
    let numbered = stem.strip_suffix(')').and_then(|x| x.rsplit_once(" (")).filter(|(_, n)| n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9')).map(|(a, _)| a);
    let named = [" - copy", " - copia", " - c\u{f3}pia"].iter().find_map(|m| stem.strip_suffix(m));
    numbered.or(named).map(str::trim_end).filter(|s| !s.is_empty())
}

/// The name of a file, lower case, then what it is a copy of, and so on.
fn names_of(rel: &str) -> Vec<String> {
    let leaf = rel.rsplit(['/', '\\']).next().unwrap_or(rel).to_lowercase();
    let (stem, ext) = leaf.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map_or((leaf.as_str(), None), |(s, e)| (s, Some(e)));
    std::iter::successors(Some(stem), |s| copy_of(s)).map(|s| ext.map_or(s.to_string(), |e| format!("{s}.{e}"))).collect()
}

/// Has this name the mark of a copy?
pub fn is_marked(rel: &str) -> bool {
    names_of(rel).len() > 1
}

/// Do these two have one name, but for the mark of a copy? ("x (1)" is a copy
/// of "x"; "x (1)" and "x (2)" alone may be two numbers.) The same content
/// under another name may be on purpose (a form saved for the next one, a scan
/// that was given its title), and with the file the name is lost: such a file
/// goes only when the owner ticks it, never in bulk, by a plan or a routine.
pub fn same_name(a: &str, b: &str) -> bool {
    let (a, b) = (names_of(a), names_of(b));
    a.contains(&b[0]) || b.contains(&a[0])
}

/// The copies of one content, by name: each with the one it is a copy of, or
/// was called like. Two in a group may still have two names; only one of them
/// has the plain one.
pub fn by_name(copies: &[Copy], was: &Was) -> Vec<Vec<Copy>> {
    let mut list: Vec<(Vec<String>, &Copy)> =
        copies.iter().map(|c| (names_of(&c.rel).into_iter().chain(was.of(&c.location_id, &c.rel).iter().rev().map(|w| names_of(w).swap_remove(0))).collect(), c)).collect();
    list.sort_by_key(|(n, _)| n.len());
    let mut out: Vec<(String, Vec<Copy>)> = Vec::new();
    for (names, c) in list {
        // The name it has comes before those it had.
        match names.iter().find_map(|n| out.iter().position(|(o, _)| o == n)) {
            Some(i) => out[i].1.push(c.clone()),
            None => out.push((names[0].clone(), vec![c.clone()])),
        }
    }
    out.into_iter().map(|(_, l)| l).collect()
}

/// A file, or a folder, on a drive; the path in lower case.
pub type Spot = (String, String);

pub fn spot(c: &Copy) -> Spot {
    (c.location_id.clone(), c.rel.to_lowercase())
}

type Pair = (String, String, String, String);

fn pair(keep: (&str, &str), other: (&str, &str)) -> Pair {
    (keep.0.to_string(), keep.1.to_lowercase(), other.0.to_string(), other.1.to_lowercase())
}

#[derive(Debug, Clone, Default)]
pub struct Keep {
    assigned: HashMap<String, String>,
    pub order: Vec<String>,
    pub newest: bool,
    pairs: HashSet<Pair>,
    /// (the copy that stays, the one that goes), file by file.
    files: HashSet<(Spot, Spot)>,
    /// The same, for erases the owner has approved: a plan made anew, with
    /// other counts and other free space, does not turn them around.
    approved: HashSet<(Spot, Spot)>,
    /// Copies that wait for the one the owner wants on another drive, and
    /// that drive. Nothing is proposed for them until it has arrived.
    held: HashMap<Spot, String>,
    /// How many files each folder of a vault holds.
    counts: HashMap<Spot, i64>,
    /// See `room_score`.
    room: HashMap<String, i64>,
    /// Two folders the owner keeps both of, either way round.
    both: HashSet<Pair>,
    /// The same for two files.
    both_files: HashSet<(Spot, Spot)>,
    /// Folders whose copies are there on purpose, with all that is in them.
    left: Vec<Spot>,
    /// The names files had before.
    pub was: Was,
}

/// The fullest vault that still has its headroom comes first, then those
/// without, the least full first. An unknown size counts as an empty drive.
fn room_score(total: Option<i64>, free: Option<i64>) -> i64 {
    let (Some(total), Some(free)) = (total.filter(|t| *t > 0), free) else { return 0 };
    let used = 1000 - (free.clamp(0, total) as i128 * 1000 / total as i128) as i64;
    if used <= 1000 - HEADROOM * 10 { used } else { -used }
}

fn spots(c: &Connection, sql: &str) -> Result<HashSet<(Spot, Spot)>> {
    let mut st = c.prepare(sql)?;
    let rows = st.query_map([], |r| Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?.to_lowercase()), (r.get::<_, String>(2)?, r.get::<_, String>(3)?.to_lowercase()))))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Keep {
    pub fn load(c: &Connection) -> Result<Keep> {
        let settings = db::all_settings(c)?;
        let pairs = c
            .prepare("SELECT keep_location_id, keep_folder, other_location_id, other_folder FROM keep_pairs")?
            .query_map([], |r| Ok(pair((&r.get::<_, String>(0)?, &r.get::<_, String>(1)?), (&r.get::<_, String>(2)?, &r.get::<_, String>(3)?))))?
            .collect::<rusqlite::Result<_>>()?;
        let mut counts: HashMap<Spot, i64> = HashMap::new();
        let mut st = c.prepare("SELECT f.location_id, f.rel_path FROM files f JOIN locations l ON l.id = f.location_id WHERE l.kind = 'vault'")?;
        for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (id, rel) = row?;
            *counts.entry((id, parent(&rel).to_lowercase())).or_default() += 1;
        }
        let room = c
            .prepare("SELECT id, total_bytes, free_bytes FROM locations")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, room_score(r.get(1)?, r.get(2)?))))?
            .collect::<rusqlite::Result<_>>()?;
        let held = c
            .prepare("SELECT other_location_id, other_rel, keep_location_id FROM keep_files WHERE fetch = 1")?
            .query_map([], |r| Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?.to_lowercase()), r.get::<_, String>(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let (left, both): (Vec<Pair>, Vec<Pair>) = c
            .prepare("SELECT a_location_id, a_folder, b_location_id, b_folder FROM keep_both")?
            .query_map([], |r| Ok(pair((&r.get::<_, String>(0)?, &r.get::<_, String>(1)?), (&r.get::<_, String>(2)?, &r.get::<_, String>(3)?))))?
            .collect::<rusqlite::Result<Vec<Pair>>>()?
            .into_iter()
            .partition(|p| p.2.is_empty());
        Ok(Keep {
            assigned: db::folder_vaults(c)?,
            order: settings.get(ORDER).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default(),
            newest: settings.get(NEWEST).is_some_and(|s| s == "1"),
            pairs,
            files: spots(c, "SELECT keep_location_id, keep_rel, other_location_id, other_rel FROM keep_files WHERE fetch = 0")?,
            approved: spots(c, "SELECT source_location_id, source_rel, target_location_id, target_rel FROM actions WHERE kind = 'delete' AND status = 'approved' AND routine_id IS NULL")?,
            held,
            counts,
            room,
            both: both.into_iter().flat_map(|(a, x, b, y)| [(b.clone(), y.clone(), a.clone(), x.clone()), (a, x, b, y)]).collect(),
            both_files: spots(c, "SELECT keep_location_id, keep_rel, other_location_id, other_rel FROM keep_files WHERE fetch = 2")?.into_iter().flat_map(|(a, b)| [(b.clone(), a.clone()), (a, b)]).collect(),
            left: left.into_iter().map(|p| (p.0, p.1)).collect(),
            was: Was::load(c)?,
        })
    }

    /// The owner said `a`, or its folder, is kept over `b`.
    pub fn chosen(&self, a: &Copy, b: &Copy) -> bool {
        if !self.files.is_empty() {
            let two = (spot(a), spot(b));
            if self.files.contains(&two) {
                return true;
            }
            if self.files.contains(&(two.1, two.0)) {
                return false; // file by file beats folder by folder
            }
        }
        !self.pairs.is_empty() && self.pairs.contains(&pair((&a.location_id, parent(&a.rel)), (&b.location_id, parent(&b.rel))))
    }

    fn stands(&self, a: &Copy, b: &Copy) -> bool {
        self.chosen(a, b) || (!self.approved.is_empty() && !self.chosen(b, a) && self.approved.contains(&(spot(a), spot(b))))
    }

    /// The drive this copy's successor is on its way to.
    pub fn held(&self, c: &Copy) -> Option<&str> {
        if self.held.is_empty() { None } else { self.held.get(&spot(c)).map(String::as_str) }
    }

    /// The owner keeps the copies in both folders, or these two.
    pub fn both(&self, a: &Copy, b: &Copy) -> bool {
        self.both_files(a, b) || self.both_folders(a, b)
    }

    pub fn both_files(&self, a: &Copy, b: &Copy) -> bool {
        !self.both_files.is_empty() && self.both_files.contains(&(spot(a), spot(b)))
    }

    pub fn both_folders(&self, a: &Copy, b: &Copy) -> bool {
        !self.both.is_empty() && self.both.contains(&pair((&a.location_id, parent(&a.rel)), (&b.location_id, parent(&b.rel))))
    }

    /// Is this one of two that both stay? Then it does not go for a third,
    /// unless the owner chose just that.
    pub fn stays_beside(&self, c: &Copy, keep: &Copy, copies: &[Copy]) -> bool {
        !self.chosen(keep, c) && copies.iter().any(|o| spot(o) != spot(c) && self.both(o, c))
    }

    /// Is it kept beside another copy, by name or with its folder? (A routine
    /// asks this of one file, without looking for the other.)
    pub fn has_partner(&self, c: &Copy) -> bool {
        let folder = (c.location_id.clone(), parent(&c.rel).to_lowercase());
        self.both.iter().any(|p| p.0 == folder.0 && p.1 == folder.1) || self.both_files.iter().any(|p| p.0 == spot(c))
    }

    /// In a folder of copies made on purpose: neither goes, nor lets another
    /// copy go for its sake.
    pub fn left(&self, c: &Copy) -> bool {
        !self.left.is_empty() && self.left.iter().any(|(id, folder)| *id == c.location_id && under(&c.rel.to_lowercase(), folder))
    }

    #[allow(clippy::type_complexity)]
    fn rank<'a>(&self, c: &'a Copy) -> (bool, Reverse<usize>, bool, i64, i64, Reverse<usize>, i64, Reverse<(&'a str, &'a str)>) {
        let assigned = self.assigned.get(&top_folder(&c.rel)).is_some_and(|id| *id == c.location_id);
        let place = self.order.iter().position(|id| *id == c.location_id).unwrap_or(usize::MAX);
        let unprocessed = c.rel.split('/').next().is_some_and(|f| f.eq_ignore_ascii_case(layout::UNPROCESSED)) && c.rel.contains('/');
        let count = self.counts.get(&(c.location_id.clone(), parent(&c.rel).to_lowercase())).copied().unwrap_or(0);
        let room = self.room.get(&c.location_id).copied().unwrap_or(0);
        (assigned, Reverse(place), !unprocessed, count, room, Reverse(c.rel.len()), if self.newest { c.mtime } else { -c.mtime }, Reverse((&c.location_id, &c.rel)))
    }

    /// Two copies of one content: as far as names go, may `goes` go for `stays`?
    pub fn same_name(&self, stays: &Copy, goes: &Copy) -> bool {
        self.was.same_name(&stays.location_id, &stays.rel, &goes.rel)
    }

    /// The copy the app recommends, whatever the owner has chosen. One that
    /// was renamed stays before those that still have the old name.
    pub fn recommend(&self, copies: &[Copy]) -> Option<usize> {
        let mut best = (0..copies.len()).max_by(|a, b| self.rank(&copies[*a]).cmp(&self.rank(&copies[*b])))?;
        for _ in 0..copies.len() {
            let newer = (0..copies.len())
                .filter(|i| self.was.called(&copies[*i].location_id, &copies[*i].rel, &copies[best].rel).is_some() && self.was.called(&copies[best].location_id, &copies[best].rel, &copies[*i].rel).is_none())
                .max_by(|a, b| self.rank(&copies[*a]).cmp(&self.rank(&copies[*b])));
            match newer {
                Some(i) => best = i,
                None => break,
            }
        }
        Some(best)
    }

    /// The copy that stays, by its place in `copies`.
    pub fn choose(&self, copies: &[Copy]) -> Option<usize> {
        let mut best = self.recommend(copies)?;
        // Of two that both stay, one is what a third copy is a copy of.
        let pair: Vec<usize> = (0..copies.len()).filter(|i| (0..copies.len()).any(|j| i != &j && self.both(&copies[*i], &copies[j]))).collect();
        if !pair.is_empty() && !pair.contains(&best) {
            best = pair.into_iter().max_by(|a, b| self.rank(&copies[*a]).cmp(&self.rank(&copies[*b])))?;
        }
        // A choice beats the rest; following choices from copy to copy ends
        // at the latest after one round.
        for _ in 0..copies.len() {
            match (0..copies.len()).find(|i| *i != best && self.stands(&copies[*i], &copies[best])) {
                Some(i) => best = i,
                None => break,
            }
        }
        Some(best)
    }
}

/// Is this path in the folder? Both in the same case.
fn under(rel: &str, folder: &str) -> bool {
    rel.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'))
}

/// Keep the copies in both folders from now on, or ask about them again.
pub fn set_both(c: &Connection, a: (&str, &str), b: (&str, &str), on: bool) -> Result<()> {
    for (x, y) in [(a, b), (b, a)] {
        c.execute("DELETE FROM keep_both WHERE a_location_id = ?1 AND a_folder = ?2 AND b_location_id = ?3 AND b_folder = ?4", params![x.0, x.1, y.0, y.1])?;
    }
    if on {
        c.execute("INSERT INTO keep_both(a_location_id, a_folder, b_location_id, b_folder) VALUES(?1, ?2, ?3, ?4)", params![a.0, a.1, b.0, b.1])?;
    }
    Ok(())
}

/// Leave a folder's copies alone, or ask about them again. Erases that were
/// asked for or proposed there, or for the sake of a copy there, are withdrawn.
pub fn leave_folder(c: &Connection, location_id: &str, folder: &str, on: bool) -> Result<()> {
    let folder = folder.replace('\\', "/");
    let folder = folder.trim_matches('/');
    anyhow::ensure!(!folder.is_empty(), "Choose a folder, not the whole drive.");
    let tx = c.unchecked_transaction()?;
    tx.execute("DELETE FROM keep_both WHERE a_location_id = ?1 AND a_folder = ?2 AND b_location_id = ''", params![location_id, folder])?;
    if on {
        tx.execute("INSERT INTO keep_both(a_location_id, a_folder) VALUES(?1, ?2)", params![location_id, folder])?;
        let low = folder.to_lowercase();
        let rows: Vec<(i64, String, String, String, String)> = tx
            .prepare("SELECT id, target_location_id, target_rel, source_location_id, source_rel FROM actions WHERE kind = 'delete' AND routine_id IS NULL AND proof <> 'different' AND status IN ('pending', 'scheduled', 'approved', 'failed') AND (target_location_id = ?1 OR source_location_id = ?1)")?
            .query_map(params![location_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, target, target_rel, source, source_rel) in rows {
            let there = |at: &str, rel: &str| at == location_id && under(&rel.replace('\\', "/").to_lowercase(), &low);
            if there(&target, &target_rel) || there(&source, &source_rel) {
                tx.execute("DELETE FROM actions WHERE id = ?1", params![id])?;
            }
        }
        crate::keep_on::forget_fetches(&tx, |at, rel| at == location_id && under(&rel.replace('\\', "/").to_lowercase(), &low))?;
    }
    tx.commit()?;
    Ok(())
}

/// The folders that are left alone: drive and path.
pub fn left_folders(c: &Connection) -> Result<Vec<(String, String)>> {
    let mut st = c.prepare("SELECT a_location_id, a_folder FROM keep_both WHERE b_location_id = '' ORDER BY a_folder")?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The drives in the order they are kept, and which copy wins a tie.
pub fn set_order(c: &Connection, order: &[String], newest: bool) -> Result<()> {
    db::set_setting(c, ORDER, &serde_json::to_string(order)?)?;
    db::set_setting(c, NEWEST, if newest { "1" } else { "0" })
}

/// Keep the copies in one folder over those in another, from now on. Erases
/// the other way round, asked for or proposed, are withdrawn.
pub fn set_pair(c: &Connection, keep: (&str, &str), other: (&str, &str)) -> Result<()> {
    anyhow::ensure!(!(keep.0 == other.0 && keep.1.eq_ignore_ascii_case(other.1)), "Both copies are in the same folder; the app keeps one of them.");
    let tx = c.unchecked_transaction()?;
    tx.execute("DELETE FROM keep_pairs WHERE keep_location_id = ?1 AND keep_folder = ?2 AND other_location_id = ?3 AND other_folder = ?4", params![other.0, other.1, keep.0, keep.1])?;
    tx.execute("INSERT OR IGNORE INTO keep_pairs(keep_location_id, keep_folder, other_location_id, other_folder) VALUES(?1, ?2, ?3, ?4)", params![keep.0, keep.1, other.0, other.1])?;
    let rows: Vec<(i64, String, String)> = tx
        .prepare(
            "SELECT id, target_rel, source_rel FROM actions WHERE kind = 'delete' AND routine_id IS NULL AND status IN ('pending', 'scheduled', 'approved', 'failed')
             AND target_location_id = ?1 AND source_location_id = ?2",
        )?
        .query_map(params![keep.0, other.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    // What was chosen file by file between the two gives way to this.
    let chosen: Vec<(i64, String, String)> = tx
        .prepare("SELECT rowid, keep_rel, other_rel FROM keep_files WHERE fetch = 0 AND keep_location_id = ?1 AND other_location_id = ?2")?
        .query_map(params![other.0, keep.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, stays, goes) in chosen {
        if parent(&stays).eq_ignore_ascii_case(other.1) && parent(&goes).eq_ignore_ascii_case(keep.1) {
            tx.execute("DELETE FROM keep_files WHERE rowid = ?1", params![id])?;
        }
    }
    for (id, target, source) in rows {
        if parent(&target).eq_ignore_ascii_case(keep.1) && parent(&source).eq_ignore_ascii_case(other.1) {
            tx.execute("DELETE FROM actions WHERE id = ?1", params![id])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Forget the choice made for two folders, whichever side it kept.
pub fn forget_pair(c: &Connection, a: (&str, &str), b: (&str, &str)) -> Result<()> {
    for (k, o) in [(a, b), (b, a)] {
        c.execute("DELETE FROM keep_pairs WHERE keep_location_id = ?1 AND keep_folder = ?2 AND other_location_id = ?3 AND other_folder = ?4", params![k.0, k.1, o.0, o.1])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(loc: &str, rel: &str, mtime: i64) -> Copy {
        Copy { location_id: loc.into(), rel: rel.into(), size: 10, mtime, ..Default::default() }
    }

    #[test]
    fn the_choices_apply_in_their_order() {
        let mut k = Keep::default();
        let two = [copy("a", "Music/x.mp3", 5), copy("b", "Music/x.mp3", 1)];
        assert_eq!(k.choose(&two), Some(1), "the oldest");
        k.newest = true;
        assert_eq!(k.choose(&two), Some(0), "the newest");
        k.order = vec!["b".into(), "a".into()];
        assert_eq!(k.choose(&two), Some(1), "the drive comes before the date");
        k.assigned.insert("Music".into(), "a".into());
        assert_eq!(k.choose(&two), Some(0), "the folder's vault comes before the order of drives");
        k.pairs.insert(pair(("b", "Music"), ("a", "Music")));
        assert_eq!(k.choose(&two), Some(1), "a choice for the two folders beats everything");
        let other = [copy("a", "Music/Live/x.mp3", 5), copy("b", "Music/Live/x.mp3", 1)];
        assert_eq!(k.choose(&other), Some(0), "only for those two folders");
        // Choices that go round in a circle still give one answer.
        k.pairs.insert(pair(("a", "Music"), ("b", "Music")));
        assert!(k.choose(&two).is_some());
        assert_eq!(k.choose(&[copy("a", "Unprocessed/x", 1), copy("a", "Videos/2026/x", 9)]), Some(1));
    }

    #[test]
    fn the_fuller_folder_then_the_fuller_vault_with_headroom() {
        let mut k = Keep::default();
        let two = [copy("a", "Pictures/Old/Trip/x.jpg", 1), copy("b", "Pictures/x.jpg", 1)];
        assert_eq!(k.choose(&two), Some(1), "nothing else to go by: the shortest path");
        k.counts.insert(("a".into(), "pictures/old/trip".into()), 40);
        k.counts.insert(("b".into(), "pictures".into()), 3);
        assert_eq!(k.choose(&two), Some(0), "the folder that holds more");
        k.counts.clear();
        // 80 % used beats 30 %, as long as 15 % stay free.
        k.room.insert("a".into(), room_score(Some(1000), Some(200)));
        k.room.insert("b".into(), room_score(Some(1000), Some(700)));
        assert_eq!(k.choose(&two), Some(0), "one vault is filled before the next");
        k.room.insert("a".into(), room_score(Some(1000), Some(149)));
        assert_eq!(k.choose(&two), Some(1), "but not into its headroom");
        k.room.insert("b".into(), room_score(Some(1000), Some(100)));
        assert_eq!(k.choose(&two), Some(0), "both are too full: the one with more left");
        assert!(room_score(Some(1000), Some(150)) > 0 && room_score(None, Some(1)) == 0 && room_score(Some(0), Some(0)) == 0);

        // An approved erase is not turned around by new numbers; a choice is.
        k.approved.insert((spot(&two[1]), spot(&two[0])));
        assert_eq!((k.choose(&two), k.recommend(&two)), (Some(1), Some(0)));
        k.files.insert((spot(&two[0]), spot(&two[1])));
        assert_eq!(k.choose(&two), Some(0));
        // File by file beats folder by folder.
        k.pairs.insert(pair(("b", "Pictures"), ("a", "Pictures/Old/Trip")));
        assert_eq!(k.choose(&two), Some(0));
    }

    #[test]
    fn a_copy_mark_is_no_other_name() {
        for (a, b) in [("A/Form.docx", "b/form (1).DOCX"), ("x.pdf", "x - Copy.pdf"), ("x.pdf", "x - Copy (2).pdf"), ("x.pdf", "x - C\u{f3}pia.pdf"), ("x - Copy.pdf", "x - Copy (2).pdf"), ("n (1).txt", "n (1) (2).txt"), ("README", "old/readme"), (".env", "b/.env")] {
            assert!(same_name(a, b), "{a} and {b}");
        }
        for (a, b) in [("draft 2.docx", "draft 3.docx"), ("scan001.pdf", "Contract.pdf"), ("a.jpg", "a.png"), ("Film (2010).mkv", "Film (2012).mkv"), ("Form_1.pdf", "Form_2.pdf"), ("chapter 1.txt", "chapter 2.txt"), ("(1).txt", "(2).txt"), ("copy.txt", "photocopy.txt"), ("Hours (11).txt", "Hours (12).txt"), ("n (1).txt", "n (2).txt"), ("n (12).txt", "n.txt"), ("Sample copy.pdf", "Sample.pdf")] {
            assert!(!same_name(a, b), "{a} and {b}");
        }
    }

    #[test]
    fn what_two_records_prove() {
        let mk = |size: i64, hash: Option<&str>, ends: Option<&str>| Copy { size, hash: hash.map(Into::into), ends: ends.map(Into::into), ..Default::default() };
        assert_eq!(compare(&mk(1, Some("h"), None), &mk(1, Some("h"), None)), Proof::Same);
        assert_eq!(compare(&mk(1, Some("h"), None), &mk(1, Some("i"), None)), Proof::Different);
        assert_eq!(compare(&mk(1, Some("h"), Some("e")), &mk(1, None, Some("e"))), Proof::Likely);
        assert_eq!(compare(&mk(1, None, Some("e")), &mk(1, None, Some("f"))), Proof::Different);
        assert_eq!(compare(&mk(1, None, None), &mk(2, None, None)), Proof::Different);
        assert_eq!(compare(&mk(1, None, None), &mk(1, None, None)), Proof::Likely);
    }
}
