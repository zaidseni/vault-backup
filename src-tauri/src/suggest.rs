//! What Claude (`claude.rs`) or the app's own rules (`tidy.rs`) suggest, and
//! what the owner answers to it.
//!
//! A suggestion is a list of files as they were when it was made: extra
//! copies to erase, each with the copy that stays, or files to copy or move
//! into a folder. It lives in tables of its own. The changes (`actions`) hear
//! of it only when the owner agrees: a copy planned there counts as approved
//! at once, and the planner clears what is not its own.
//!
//! Every file is checked when the suggestion is made and again when the owner
//! agrees. What does not hold is left out and counted; what then happens to
//! the rest goes through the same guards as every approved change.

use crate::approvals::Seen;
use crate::db;
use crate::keep::{compare, Copy, Keep, Proof, Spot};
use crate::models::*;
use crate::planned;
use crate::roles;
use anyhow::{anyhow, bail, ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS suggestions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    title TEXT NOT NULL,
    why TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'open',
    created_at TEXT NOT NULL,
    decided_at TEXT,
    left_out INTEGER NOT NULL DEFAULT 0,
    maker TEXT NOT NULL DEFAULT 'claude'
);
CREATE TABLE IF NOT EXISTS suggestion_files (
    suggestion_id INTEGER NOT NULL,
    location_id TEXT NOT NULL,
    rel TEXT NOT NULL COLLATE NOCASE,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    hash TEXT,
    other_location_id TEXT NOT NULL,
    other_rel TEXT NOT NULL COLLATE NOCASE,
    other_size INTEGER,
    other_mtime INTEGER,
    other_hash TEXT,
    proof TEXT NOT NULL DEFAULT '',
    PRIMARY KEY(suggestion_id, location_id, rel)
);";

/// Open suggestions at one time, and files in one.
const MAX_OPEN: i64 = 20;
const MAX_FILES: usize = 100_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Erase,
    Copy,
    Move,
}

impl Kind {
    pub fn parse(s: &str) -> Result<Kind> {
        Ok(match s {
            "erase" => Kind::Erase,
            "copy" => Kind::Copy,
            "move" => Kind::Move,
            _ => bail!("kind must be erase, copy or move"),
        })
    }
    fn as_str(self) -> &'static str {
        match self {
            Kind::Erase => "erase",
            Kind::Copy => "copy",
            Kind::Move => "move",
        }
    }
}

/// One file of a suggestion. `other` is the copy that stays (erase), or where
/// the file goes (copy, move), where nothing is yet.
#[derive(Debug, Clone)]
pub struct Item {
    pub at: (String, String),
    pub seen: Seen,
    pub other: (String, String),
    pub other_seen: Option<Seen>,
    pub proof: String,
}

/// What was taken, and why the rest was not.
#[derive(Debug, Clone, Default)]
pub struct Taken {
    pub id: i64,
    pub files: i64,
    pub bytes: i64,
    pub left_out: BTreeMap<&'static str, i64>,
}

impl Taken {
    pub fn left(&self) -> i64 {
        self.left_out.values().sum()
    }
}

fn spot(id: &str, rel: &str) -> Spot {
    (id.to_string(), rel.to_lowercase())
}

fn copy_of(id: &str, rel: &str, s: &Seen) -> Copy {
    Copy { location_id: id.into(), rel: rel.into(), size: s.size, mtime: s.mtime, hash: s.hash.clone(), ends: None }
}

/// Why this drive's record cannot be relied on, if so.
pub fn doubt(c: &Connection, l: &Location) -> Result<Option<String>> {
    if crate::reformat::tied(c, &l.id)?.is_some() {
        return Ok(Some(format!("{} is part of a format that is not finished", l.name)));
    }
    if crate::gone::kept(c, &l.id)?.is_some() {
        return Ok(Some(format!("the owner has to answer in the app whether they moved or erased the files that are missing on {}", l.name)));
    }
    let last: Option<String> = c.query_row("SELECT status FROM scans WHERE location_id = ?1 AND status <> 'running' ORDER BY id DESC LIMIT 1", params![l.id], |r| r.get(0)).optional()?;
    Ok(match last.as_deref() {
        Some("done") => None,
        Some(_) => Some(format!("the last scan of {} did not finish; scan it again in the app", l.name)),
        None => Some(format!("{} was never scanned", l.name)),
    })
}

/// Everything a file of a suggestion is held against.
struct Ground {
    rule: Keep,
    twins: HashSet<(String, String)>,
    /// Files an approved change takes away, and files one needs.
    going: HashSet<Spot>,
    needed: HashSet<Spot>,
    /// Where an approved copy arrives.
    arriving: HashSet<Spot>,
    /// Files that another one may take the place of, also when that waits for
    /// an answer.
    replaced: HashSet<Spot>,
    /// Erases the owner refused, and copies (where to, and from which drive).
    refused: HashSet<Spot>,
    refused_copies: HashSet<(Spot, String)>,
    /// The same three for the other open suggestions.
    s_going: HashSet<Spot>,
    s_needed: HashSet<Spot>,
    s_arriving: HashSet<Spot>,
    /// What the owner said no to: files to erase, and copies (file, where to).
    declined: HashSet<Spot>,
    declined_copies: HashSet<(Spot, Spot)>,
}

fn spots(c: &Connection, sql: &str) -> Result<HashSet<Spot>> {
    let mut st = c.prepare(sql)?;
    let rows = st.query_map([], |r| Ok(spot(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Ground {
    /// `but` is the suggestion that is looked at.
    fn load(c: &Connection, but: i64) -> Result<Ground> {
        const AGREED: &str = "status IN ('approved', 'scheduled')";
        let mut g = Ground {
            rule: Keep::load(c)?,
            twins: db::twin_keys(c)?,
            going: spots(
                c,
                &format!(
                    "SELECT target_location_id, target_rel FROM actions WHERE kind IN ('delete', 'release', 'replace', 'conflict') AND {AGREED}
                     UNION SELECT source_location_id, source_rel FROM actions WHERE kind = 'move' AND {AGREED}"
                ),
            )?,
            needed: spots(c, &format!("SELECT source_location_id, source_rel FROM actions WHERE {AGREED} AND source_location_id <> ''"))?,
            arriving: spots(c, &format!("SELECT target_location_id, target_rel FROM actions WHERE kind IN ('copy', 'move', 'replace', 'conflict') AND {AGREED}"))?,
            replaced: spots(
                c,
                "SELECT target_location_id, target_rel FROM actions WHERE status IN ('pending', 'approved', 'scheduled')
                 AND (kind IN ('replace', 'conflict') OR (kind IN ('copy', 'move') AND (proof = 'in_way' OR status <> 'pending')))",
            )?,
            refused: spots(c, "SELECT target_location_id, target_rel FROM actions WHERE kind = 'delete' AND status = 'rejected'")?,
            refused_copies: c
                .prepare("SELECT target_location_id, target_rel, source_location_id FROM actions WHERE kind IN ('copy', 'move') AND status = 'rejected'")?
                .query_map([], |r| Ok((spot(&r.get::<_, String>(0)?, &r.get::<_, String>(1)?), r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?,
            s_going: HashSet::new(),
            s_needed: HashSet::new(),
            s_arriving: HashSet::new(),
            declined: HashSet::new(),
            declined_copies: HashSet::new(),
        };
        let mut st = c.prepare(
            "SELECT s.status, s.kind, f.location_id, f.rel, f.other_location_id, f.other_rel FROM suggestion_files f JOIN suggestions s ON s.id = f.suggestion_id
             WHERE s.status IN ('open', 'declined') AND s.id <> ?1",
        )?;
        let mut rows = st.query(params![but])?;
        while let Some(r) = rows.next()? {
            let erase = r.get_ref(1)?.as_str()? == "erase";
            let (at, other) = (spot(&r.get::<_, String>(2)?, &r.get::<_, String>(3)?), spot(&r.get::<_, String>(4)?, &r.get::<_, String>(5)?));
            if r.get_ref(0)?.as_str()? == "declined" {
                if erase {
                    g.declined.insert(at);
                } else {
                    g.declined_copies.insert((at, other));
                }
                continue;
            }
            match r.get_ref(1)?.as_str()? {
                "erase" => {
                    g.s_going.insert(at);
                    g.s_needed.insert(other);
                }
                k => {
                    if k == "move" {
                        g.s_going.insert(at);
                    } else {
                        g.s_needed.insert(at);
                    }
                    g.s_arriving.insert(other);
                }
            }
        }
        Ok(g)
    }

    /// Why this file cannot be part of it, if so. `mine` holds what the files
    /// taken so far use, so that a suggestion never contradicts itself.
    fn why_not(&self, c: &Connection, kind: Kind, i: &Item, mine: &Mine) -> Result<Option<&'static str>> {
        let (at, other) = (spot(&i.at.0, &i.at.1), spot(&i.other.0, &i.other.1));
        if at == other {
            return Ok(Some("it is one and the same file"));
        }
        match planned::file(c, &i.at.0, &i.at.1)? {
            None => return Ok(Some("not on record any more")),
            Some((_, now)) if !now.same_as(&i.seen) => return Ok(Some("changed since")),
            _ => {}
        }
        if self.twins.contains(&(i.at.0.clone(), crate::twins::key(&i.at.1))) || self.twins.contains(&(i.other.0.clone(), crate::twins::key(&i.other.1))) {
            return Ok(Some("another file has this name in other capitals"));
        }
        if mine.used.contains(&at) || mine.used.contains(&other) || mine.stays.contains(&at) {
            return Ok(Some("another file of this suggestion depends on it"));
        }
        if self.going.contains(&at) {
            return Ok(Some("an approved change takes it away already"));
        }
        if kind != Kind::Copy && self.needed.contains(&at) {
            return Ok(Some("an approved change needs it"));
        }
        if self.s_going.contains(&at) || (kind != Kind::Copy && self.s_needed.contains(&at)) {
            return Ok(Some("it is in another open suggestion"));
        }
        if if kind == Kind::Erase { self.declined.contains(&at) } else { self.declined_copies.contains(&(at.clone(), other.clone())) } {
            return Ok(Some("the owner said no to it"));
        }
        let there = planned::file(c, &i.other.0, &i.other.1)?;
        if kind != Kind::Erase {
            return Ok(if there.is_some() {
                Some("a file with this name is there already")
            } else if self.arriving.contains(&other) || self.s_arriving.contains(&other) {
                Some("another copy goes to the same place")
            } else if self.refused_copies.contains(&(other, i.at.0.clone())) {
                Some("the owner said no to it")
            } else {
                None
            });
        }
        let (Some((_, there)), Some(was)) = (there, &i.other_seen) else { return Ok(Some("the copy that stays is not on record any more")) };
        if !there.same_as(was) {
            return Ok(Some("the copy that stays changed since"));
        }
        if self.replaced.contains(&other) || self.s_arriving.contains(&other) {
            return Ok(Some("the copy that stays is about to be replaced"));
        }
        // With what is known of their beginnings and ends: two files not read
        // in full can be known to be different.
        let (goes, stays) = (with_ends(c, &i.at.0, &i.at.1, &i.seen)?, with_ends(c, &i.other.0, &i.other.1, &there)?);
        if i.seen.size == 0 || compare(&goes, &stays) == Proof::Different {
            return Ok(Some("the two are not the same file"));
        }
        if !self.rule.same_name(&stays, &goes) {
            return Ok(Some("the copy that stays has another name; the owner decides that in Files, Twice"));
        }
        if self.refused.contains(&at) || self.rule.chosen(&goes, &stays) {
            return Ok(Some("the owner chose to keep it"));
        }
        if self.rule.held(&goes).is_some() || self.rule.held(&stays).is_some() {
            return Ok(Some("it waits for a copy on another drive"));
        }
        if self.going.contains(&other) || self.s_going.contains(&other) {
            return Ok(Some("the copy that stays is going away itself"));
        }
        Ok(None)
    }
}

/// What the files taken so far use.
#[derive(Default)]
struct Mine {
    /// Goes away, or is a place something arrives at.
    used: HashSet<Spot>,
    /// Has to stay.
    stays: HashSet<Spot>,
}

impl Mine {
    fn add(&mut self, kind: Kind, i: &Item) {
        let (at, other) = (spot(&i.at.0, &i.at.1), spot(&i.other.0, &i.other.1));
        self.used.insert(at);
        if kind == Kind::Erase { self.stays.insert(other) } else { self.used.insert(other) };
    }
}

/// The files that hold, and why the others do not.
fn sift(c: &Connection, locs: &[Location], kind: Kind, items: Vec<Item>, but: i64) -> Result<(Vec<Item>, Taken)> {
    let on: HashSet<&str> = items.iter().flat_map(|i| [i.at.0.as_str(), i.other.0.as_str()]).collect();
    for id in on {
        let l = locs.iter().find(|l| l.id == id).ok_or_else(|| anyhow!("One of the drives is no longer registered"))?;
        if let Some(why) = doubt(c, l)? {
            bail!("The record of {} cannot be relied on now: {why}.", l.name);
        }
        let fits = |k: &str| locs.iter().any(|l| l.id == id && l.kind == k);
        if kind == Kind::Erase && !fits(roles::VAULT) {
            bail!("Extra copies are erased on vaults only; {} is not a vault.", l.name);
        }
        // Another place or name within the cloud folder is no copy to it.
        let within = kind == Kind::Move && fits(roles::CLOUD) && items.iter().filter(|i| i.at.0 == id || i.other.0 == id).all(|i| i.at.0 == i.other.0);
        if within {
            continue;
        }
        if kind != Kind::Erase && items.iter().any(|i| i.other.0 == id) && !fits(roles::VAULT) && !fits(roles::STAGING) {
            bail!("Files go to a vault or the staging drive; {} is neither.", l.name);
        }
        if kind == Kind::Move && items.iter().any(|i| i.at.0 == id) && !fits(roles::VAULT) && !fits(roles::STAGING) {
            bail!("{} keeps its files: suggest a copy instead of a move.", l.name);
        }
    }
    let ground = Ground::load(c, but)?;
    let (mut mine, mut taken, mut out) = (Mine::default(), Taken::default(), Vec::new());
    for mut i in items {
        match ground.why_not(c, kind, &i, &mine)? {
            Some(why) => *taken.left_out.entry(why).or_default() += 1,
            None => {
                if kind == Kind::Erase {
                    // As it is known now, not as it was when suggested.
                    i.proof = proof(c, &i)?.as_str().into();
                }
                mine.add(kind, &i);
                taken.files += 1;
                taken.bytes += i.seen.size;
                out.push(i);
            }
        }
    }
    if kind != Kind::Erase {
        room(c, locs, &out)?;
    }
    Ok((out, taken))
}

/// Do the files fit where they go, by the space on record?
fn room(c: &Connection, locs: &[Location], items: &[Item]) -> Result<()> {
    let mut need: HashMap<&str, i64> = HashMap::new();
    for i in items.iter().filter(|i| i.at.0 != i.other.0) {
        *need.entry(&i.other.0).or_default() += i.seen.size;
    }
    let coming = crate::keep_on::incoming(c)?;
    for (id, bytes) in need {
        let Some(l) = locs.iter().find(|l| l.id == id) else { continue };
        let free = l.free_bytes.unwrap_or(i64::MAX).saturating_sub(coming.get(id).copied().unwrap_or(0)).max(0);
        ensure!(bytes <= free, "{} does not have the room: {} are needed, {} are free and not spoken for.", l.name, crate::format_bytes(bytes as u64), crate::format_bytes(free as u64));
    }
    Ok(())
}

/// One line of plain text, cut to a length.
fn line(s: &str, max: usize) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).filter(|c| !matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}')).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max { s } else { s.chars().take(max - 1).chain(['\u{2026}']).collect() }
}

/// Put a suggestion of Claude's before the owner. Nothing else changes.
pub fn make(c: &Connection, locs: &[Location], kind: Kind, title: &str, why: &str, items: Vec<Item>) -> Result<Taken> {
    let open: i64 = c.query_row("SELECT COUNT(*) FROM suggestions WHERE status = 'open'", [], |r| r.get(0))?;
    ensure!(open < MAX_OPEN, "{open} suggestions wait for the owner already. Let them decide, or take some back first.");
    put(c, locs, kind, title, why, items, "claude")
}

/// What the app itself proposed and the owner has answered on the spot.
pub fn decide(c: &Connection, locs: &[Location], kind: Kind, title: &str, why: &str, items: Vec<Item>, yes: bool) -> Result<Taken> {
    let made = put(c, locs, kind, title, why, items, "app")?;
    let done = if yes { agree(c, locs, made.id) } else { decline(c, made.id).map(|_| made.clone()) };
    if done.is_err() {
        take_back(c, made.id)?;
    }
    done
}

fn put(c: &Connection, locs: &[Location], kind: Kind, title: &str, why: &str, items: Vec<Item>, maker: &str) -> Result<Taken> {
    let title = line(title, 80);
    ensure!(!title.is_empty(), "A suggestion needs a title.");
    ensure!(!items.is_empty(), "No file fits this.");
    ensure!(items.len() <= MAX_FILES, "{} files are too many for one suggestion; make several of at most {MAX_FILES}.", items.len());
    let tx = c.unchecked_transaction()?;
    let (items, mut taken) = sift(&tx, locs, kind, items, 0)?;
    if items.is_empty() {
        bail!("Nothing was suggested: {}.", told(&taken));
    }
    tx.execute(
        "INSERT INTO suggestions(kind, title, why, status, created_at, left_out, maker) VALUES(?1, ?2, ?3, 'open', ?4, 0, ?5)",
        params![kind.as_str(), title, line(why, 240), db::now(), maker],
    )?;
    taken.id = tx.last_insert_rowid();
    {
        let mut st = tx.prepare(
            "INSERT INTO suggestion_files(suggestion_id, location_id, rel, size, mtime, hash, other_location_id, other_rel, other_size, other_mtime, other_hash, proof)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?;
        for i in &items {
            let o = i.other_seen.as_ref();
            st.execute(params![taken.id, i.at.0, i.at.1, i.seen.size, i.seen.mtime, i.seen.hash, i.other.0, i.other.1, o.map(|s| s.size), o.map(|s| s.mtime), o.and_then(|s| s.hash.clone()), i.proof])?;
        }
    }
    tx.commit()?;
    Ok(taken)
}

/// "3: changed since, 1: not on record any more".
pub fn told(t: &Taken) -> String {
    t.left_out.iter().map(|(why, n)| format!("{n}: {why}")).collect::<Vec<_>>().join(", ")
}

/// The extra copy and the one that stays, as the record has them now.
pub fn erase_item(c: &Connection, goes: (&str, &str), stays: (&str, &str)) -> Result<Option<Item>> {
    let (Some((rel, seen)), Some((other_rel, other))) = (planned::file(c, goes.0, goes.1)?, planned::file(c, stays.0, stays.1)?) else { return Ok(None) };
    Ok(Some(Item { at: (goes.0.into(), rel), seen, other: (stays.0.into(), other_rel), other_seen: Some(other), proof: String::new() }))
}

/// What is known of the two files of an erase, on the record as it is now.
fn proof(c: &Connection, i: &Item) -> Result<Proof> {
    let (Some((rel, seen)), Some((other_rel, other))) = (planned::file(c, &i.at.0, &i.at.1)?, planned::file(c, &i.other.0, &i.other.1)?) else { return Ok(Proof::Different) };
    Ok(compare(&with_ends(c, &i.at.0, &rel, &seen)?, &with_ends(c, &i.other.0, &other_rel, &other)?))
}

fn with_ends(c: &Connection, id: &str, rel: &str, s: &Seen) -> Result<Copy> {
    let ends = c.prepare_cached("SELECT fingerprint FROM files WHERE location_id = ?1 AND rel_path = ?2")?.query_row(params![id, rel], |r| r.get(0)).optional()?.flatten();
    Ok(Copy { ends, ..copy_of(id, rel, s) })
}

pub fn no_folder(folder: &str) -> String {
    format!("\"{folder}\" is not a folder files can go to.")
}

/// A path files can go to, as the app writes them.
pub fn clean_path(path: &str) -> Result<String> {
    let path = path.replace('\\', "/").trim_matches('/').to_string();
    let bad = |p: &str| p.is_empty() || p == "." || p == ".." || p.to_lowercase().starts_with(".vault-backup") || p.ends_with(['.', ' ']) || p.starts_with(' ') || p.contains(['<', '>', ':', '"', '|', '?', '*']) || p.chars().any(char::is_control);
    // Nor one that a scan passes over: files there would drop off the record.
    let skips = crate::scan::Excluder::new(&[])?;
    let skipped = |p: &str| p.split('/').scan(String::new(), |at, d| { *at = if at.is_empty() { d.into() } else { format!("{at}/{d}") }; Some(skips.is_excluded(at, d)) }).any(|x| x);
    ensure!(!path.is_empty() && path.len() <= 220 && !path.split('/').any(bad) && !skipped(&path), "{}", no_folder(&path));
    Ok(path)
}

/// Files and whole folders, each into `folder` of a drive under its own name.
pub fn copy_items(c: &Connection, sources: &[(String, String)], to: &str, folder: &str) -> Result<Vec<Item>> {
    let folder = clean_path(folder)?;
    let mut out = Vec::new();
    for (id, rel) in sources {
        let rel = rel.replace('\\', "/").trim_matches('/').to_string();
        ensure!(!rel.is_empty(), "Name the files or folders, not a whole drive.");
        let name = |r: &str| r.rsplit('/').next().unwrap_or(r).to_string();
        let files = match planned::file(c, id, &rel)? {
            Some((r, seen)) => vec![(name(&r), r, seen)],
            None => {
                ensure!(id != to || !planned::same_or_below(&folder, &rel), "A folder cannot go into itself ({rel}).");
                let top = name(&rel);
                planned::under(c, id, &rel)?.into_iter().map(|(r, seen)| (format!("{top}{}", r.get(rel.len()..).unwrap_or("")), r, seen)).collect()
            }
        };
        ensure!(!files.is_empty(), "{rel} is not on record.");
        out.extend(files.into_iter().map(|(below, r, seen)| Item { at: (id.clone(), r), seen, other: (to.to_string(), format!("{folder}/{below}")), other_seen: None, proof: String::new() }));
        ensure!(out.len() <= MAX_FILES, "These are too many files for one suggestion.");
    }
    Ok(out)
}

fn status(c: &Connection, id: i64) -> Result<(Kind, String)> {
    let (kind, status): (String, String) =
        c.query_row("SELECT kind, status FROM suggestions WHERE id = ?1", params![id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?.ok_or_else(|| anyhow!("This suggestion is not there any more"))?;
    Ok((Kind::parse(&kind)?, status))
}

fn set_status(c: &Connection, id: i64, from: &str, to: &str) -> Result<()> {
    let at = if to == "open" { None } else { Some(db::now()) };
    let n = c.execute("UPDATE suggestions SET status = ?3, decided_at = ?4 WHERE id = ?1 AND status = ?2", params![id, from, to, at])?;
    ensure!(n == 1, "This suggestion was decided already");
    Ok(())
}

/// The owner says no: these files are not suggested again.
pub fn decline(c: &Connection, id: i64) -> Result<()> {
    set_status(c, id, "open", "declined")
}

/// The owner wants to think again.
pub fn reopen(c: &Connection, id: i64) -> Result<()> {
    set_status(c, id, "declined", "open")
}

/// Claude takes its own suggestion back.
pub fn take_back(c: &Connection, id: i64) -> Result<()> {
    set_status(c, id, "open", "taken_back")
}

fn items(c: &Connection, id: i64) -> Result<Vec<Item>> {
    let mut st = c.prepare(
        "SELECT location_id, rel, size, mtime, hash, other_location_id, other_rel, other_size, other_mtime, other_hash, proof FROM suggestion_files
         WHERE suggestion_id = ?1 ORDER BY size DESC, rel",
    )?;
    let rows = st.query_map(params![id], |r| {
        let (size, mtime): (Option<i64>, Option<i64>) = (r.get(7)?, r.get(8)?);
        let hash = r.get(9)?;
        Ok(Item {
            at: (r.get(0)?, r.get(1)?),
            seen: Seen { size: r.get(2)?, mtime: r.get(3)?, hash: r.get(4)? },
            other: (r.get(5)?, r.get(6)?),
            other_seen: size.zip(mtime).map(|(size, mtime)| Seen { size, mtime, hash }),
            proof: r.get(10)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The owner agrees: the files that still are what they were become approved
/// changes. Only the window calls this.
pub fn agree(c: &Connection, locs: &[Location], id: i64) -> Result<Taken> {
    let tx = c.unchecked_transaction()?;
    let (kind, now) = status(&tx, id)?;
    ensure!(now == "open", "This suggestion was decided already");
    let title: String = tx.query_row("SELECT title FROM suggestions WHERE id = ?1", params![id], |r| r.get(0))?;
    let (items, mut taken) = sift(&tx, locs, kind, items(&tx, id)?, id)?;
    if items.is_empty() {
        bail!("Nothing was approved: {}.", told(&taken));
    }
    // "different" would be taken for the owner choosing between two versions,
    // and then nothing is read before the erase.
    ensure!(kind != Kind::Erase || items.iter().all(|i| matches!(i.proof.as_str(), "same" | "likely")), "Some of these files are not the same; nothing was approved");
    let name = |id: &str| locs.iter().find(|l| l.id == id).map_or("a drive", |l| l.name.as_str());
    let planned: Vec<NewAction> = items
        .iter()
        .map(|i| {
            // An erase is a change of the file that goes, a copy one of the place it goes to.
            let (target, source) = if kind == Kind::Erase { (&i.at, &i.other) } else { (&i.other, &i.at) };
            NewAction {
                kind: if kind == Kind::Erase { "delete" } else { kind.as_str() }.into(),
                target_location_id: target.0.clone(),
                target_rel: target.1.clone(),
                source_location_id: source.0.clone(),
                source_rel: source.1.clone(),
                size: i.seen.size,
                reason: match kind {
                    Kind::Erase if i.proof == "likely" => format!("You agreed to \"{title}\". Likely the same as {} on {}; both are read in full before this one is erased", i.other.1, name(&i.other.0)),
                    Kind::Erase => format!("You agreed to \"{title}\". Same content as {} on {}", i.other.1, name(&i.other.0)),
                    _ => format!("You agreed to \"{title}\""),
                },
                proof: i.proof.clone(),
                ..Default::default()
            }
        })
        .collect();
    {
        // What the app proposed for these files and is not decided gives way,
        // also an erase of the copy that now has to stay.
        let mut erases = tx.prepare("DELETE FROM actions WHERE kind = 'delete' AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE AND status IN ('pending', 'failed', 'void')")?;
        let mut copies = tx.prepare("DELETE FROM actions WHERE kind IN ('copy', 'move', 'replace', 'conflict') AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE AND status IN ('pending', 'failed', 'void')")?;
        for a in &planned {
            if kind == Kind::Erase {
                erases.execute(params![a.target_location_id, a.target_rel])?;
                erases.execute(params![a.source_location_id, a.source_rel])?;
            } else {
                copies.execute(params![a.target_location_id, a.target_rel])?;
            }
        }
        db::add_user_actions(&tx, &planned)?;
        let mut approve = tx.prepare(
            "UPDATE actions SET status = 'approved', seen_stamp = 'user', source_rel = ?1, note = NULL, updated_at = ?2
             WHERE kind = ?3 AND target_location_id = ?4 AND target_rel = ?5 AND source_location_id = ?6 AND status = 'pending'",
        )?;
        for a in &planned {
            let n = approve.execute(params![a.source_rel, db::now(), a.kind, a.target_location_id, a.target_rel, a.source_location_id])?;
            ensure!(n == 1, "{} could not be approved; nothing was changed", a.target_rel);
        }
    }
    set_status(&tx, id, "open", "agreed")?;
    tx.execute("UPDATE suggestions SET left_out = ?2 WHERE id = ?1", params![id, taken.left()])?;
    tx.commit()?;
    taken.id = id;
    Ok(taken)
}

/// Suggestions with their totals: the open ones, those refused (each can be
/// asked again), and the last ones agreed to, the newest first.
pub fn list(c: &Connection, locs: &[Location], agreed: i64) -> Result<Vec<Suggestion>> {
    let name = |id: &str| locs.iter().find(|l| l.id == id).map_or_else(|| "a removed drive".to_string(), |l| l.name.clone());
    let mut out: Vec<Suggestion> = c
        .prepare(
            "SELECT id, kind, title, why, status, created_at, decided_at, left_out, maker FROM suggestions WHERE status = 'open'
             UNION ALL SELECT * FROM (SELECT id, kind, title, why, status, created_at, decided_at, left_out, maker FROM suggestions WHERE status = 'declined' AND maker = 'claude' ORDER BY decided_at DESC)
             UNION ALL SELECT * FROM (SELECT id, kind, title, why, status, created_at, decided_at, left_out, maker FROM suggestions WHERE status = 'agreed' AND maker = 'claude' ORDER BY decided_at DESC LIMIT ?1)",
        )?
        .query_map(params![agreed], |r| {
            Ok(Suggestion { id: r.get(0)?, kind: r.get(1)?, title: r.get(2)?, why: r.get(3)?, status: r.get(4)?, created_at: r.get(5)?, decided_at: r.get(6)?, left_out: r.get(7)?, maker: r.get(8)?, ..Default::default() })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut st = c.prepare(
        "SELECT location_id, other_location_id, COUNT(*), COALESCE(SUM(size), 0), SUM(proof = 'likely') FROM suggestion_files WHERE suggestion_id = ?1
         GROUP BY location_id, other_location_id ORDER BY 4 DESC",
    )?;
    let mut ends = c.prepare("SELECT MIN(other_rel), MAX(other_rel) FROM suggestion_files WHERE suggestion_id = ?1")?;
    for s in &mut out {
        if s.kind != "erase" {
            // What the first and the last in order share, all share.
            let (a, b): (Option<String>, Option<String>) = ends.query_row(params![s.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let (a, b) = (a.unwrap_or_default(), b.unwrap_or_default());
            let dirs = crate::keep::parent(&a).split('/').zip(crate::keep::parent(&b).split('/'));
            s.folder = dirs.take_while(|(x, y)| x.eq_ignore_ascii_case(y)).map(|(x, _)| x).collect::<Vec<_>>().join("/");
        }
        let mut rows = st.query(params![s.id])?;
        while let Some(r) = rows.next()? {
            let (from, to) = (name(&r.get::<_, String>(0)?), name(&r.get::<_, String>(1)?));
            s.files += r.get::<_, i64>(2)?;
            s.bytes += r.get::<_, i64>(3)?;
            s.likely += r.get::<_, i64>(4)?;
            for (list, n) in [(&mut s.on, from), (&mut s.other, to)] {
                if !list.contains(&n) {
                    list.push(n);
                }
            }
        }
    }
    Ok(out)
}

/// The files of one, the largest first.
pub fn files(c: &Connection, locs: &[Location], id: i64, limit: usize) -> Result<Vec<SuggestedFile>> {
    let name = |id: &str| locs.iter().find(|l| l.id == id).map_or_else(|| "a removed drive".to_string(), |l| l.name.clone());
    Ok(items(c, id)?.into_iter().take(limit).map(|i| SuggestedFile { drive: name(&i.at.0), rel: i.at.1, size: i.seen.size, other_drive: name(&i.other.0), other_rel: i.other.1, likely: i.proof == "likely" }).collect())
}

/// A drive leaves the app, or its record starts over.
pub fn forget_drive(c: &Connection, id: &str) -> Result<()> {
    c.execute("DELETE FROM suggestion_files WHERE location_id = ?1 OR other_location_id = ?1", params![id])?;
    c.execute("DELETE FROM suggestions WHERE NOT EXISTS (SELECT 1 FROM suggestion_files f WHERE f.suggestion_id = suggestions.id)", [])?;
    Ok(())
}
