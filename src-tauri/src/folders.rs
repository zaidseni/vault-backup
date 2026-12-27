//! The app from the folder's side (docs/DESIGN-v9-folders.md): for every file
//! one state, over all drives, and for a folder the sum of them. The states
//! follow the planner's own rule of what a vault has, and "Back up" approves
//! the planner's changes for exactly the files that were counted.

use crate::approvals::Seen;
use crate::models::*;
use crate::news::{self, News};
use crate::planned::{self, Wanted};
use crate::routines::{self, FileFacts, Router};
use crate::{db, library, review, roles};
use anyhow::{bail, ensure, Result};
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, HashMap, HashSet};

const TOLERANCE: i64 = 2;
/// Rows of one folder, and of the list of changes.
const ROWS: usize = 1000;
const NEWS_ROWS: usize = 60;
/// Folders of a path that keep changes apart; below that they are one row.
const APART: usize = 2;
/// Instead of one kind of news: all that is new or changed on a drive.
pub const ALL: &str = "all";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stand {
    Safe,
    New,
    Changed,
    Older,
    Going,
    Here,
}

/// One path, over every drive that has it.
#[derive(Debug, Clone)]
pub struct Entry {
    pub rel: String,
    pub size: i64,
    pub stand: Stand,
    pub damaged: bool,
    /// Safe because a vault has it under another path, where it counts.
    pub elsewhere: bool,
    pub on: Vec<(String, i64)>,
    /// The planner's changes that would bring it to safety: (id, from, to).
    pub plan: Vec<(i64, String, String)>,
    /// What is approved for it: (from, to).
    pub going: Vec<(String, String)>,
}

struct Row {
    loc: String,
    kind: String,
    retired: bool,
    size: i64,
    mtime: i64,
    hash: Option<String>,
}

struct Change {
    id: i64,
    kind: String,
    status: String,
    proof: String,
    from: String,
    to: String,
}

fn key(rel: &str) -> String {
    crate::twins::key(rel)
}

/// `rel` is the folder or file itself, or below it.
fn inside(rel: &str, folder: &str) -> bool {
    folder.is_empty() || planned::same_or_below(rel, folder)
}

fn clean(path: &str) -> String {
    path.replace('\\', "/").trim_matches('/').to_string()
}

/// Every file at and below `path`, with its state.
pub fn load(c: &Connection, path: &str) -> Result<Vec<Entry>> {
    let path = clean(path);
    let like = format!("{}/%", path.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"));
    let mut by_path: BTreeMap<String, (String, Vec<Row>)> = BTreeMap::new();
    let mut st = c.prepare(
        "SELECT f.rel_path, f.location_id, l.kind, l.retired_vault, f.size, f.mtime, f.hash FROM files f JOIN locations l ON l.id = f.location_id
         WHERE (l.kind IN ('vault', 'staging', 'device', 'cloud') OR (l.retired_vault = 1 AND l.kind <> 'computer')) AND (?1 = '' OR f.rel_path = ?1 OR f.rel_path LIKE ?2 ESCAPE '\\')",
    )?;
    let mut rows = st.query(params![path, like])?;
    while let Some(r) = rows.next()? {
        let rel = r.get::<_, String>(0)?.replace('\\', "/");
        let row = Row { loc: r.get(1)?, kind: r.get(2)?, retired: r.get(3)?, size: r.get(4)?, mtime: r.get(5)?, hash: r.get(6)? };
        by_path.entry(key(&rel)).or_insert_with(|| (rel, Vec::new())).1.push(row);
    }

    let mut by_source: HashMap<(String, String), Vec<Change>> = HashMap::new();
    let mut coming: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut refused: HashSet<(String, String)> = HashSet::new();
    let mut st = c.prepare("SELECT id, kind, status, proof, source_location_id, source_rel, target_location_id, target_rel FROM actions WHERE status IN ('pending', 'scheduled', 'approved', 'rejected') AND kind IN ('copy', 'replace', 'conflict', 'move')")?;
    let mut rows = st.query([])?;
    while let Some(r) = rows.next()? {
        let (rel, target_rel): (String, String) = (r.get(5)?, r.get(7)?);
        let a = Change { id: r.get(0)?, kind: r.get(1)?, status: r.get(2)?, proof: r.get(3)?, from: r.get(4)?, to: r.get(6)? };
        if a.status == "rejected" {
            refused.insert((a.from, key(&rel)));
            continue;
        }
        if a.kind == "move" && a.status == "approved" {
            coming.entry(key(&target_rel)).or_default().push((a.from.clone(), a.to.clone()));
        }
        by_source.entry((a.from.clone(), key(&rel))).or_default().push(a);
    }
    let vaults: HashSet<String> = c.prepare("SELECT id FROM locations WHERE kind = 'vault'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let stages: HashSet<String> = c.prepare("SELECT id FROM locations WHERE kind = 'staging'")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let damaged: HashSet<String> = c.prepare("SELECT rel_path FROM mismatches WHERE location_id IN (SELECT id FROM locations WHERE kind = 'vault')")?.query_map([], |r| r.get::<_, String>(0))?.map(|r| r.map(|s| key(&s))).collect::<rusqlite::Result<_>>()?;
    let mut on_a_vault = c.prepare("SELECT EXISTS(SELECT 1 FROM files f JOIN locations l ON l.id = f.location_id WHERE f.hash = ?1 AND l.kind = 'vault')")?;
    let mut under_another = c.prepare(&format!("SELECT {} FROM (SELECT ?1 AS rel_path, ?2 AS size, ?3 AS mtime, ?4 AS hash) d", crate::names::VAULT_HAS_IT))?;
    let router = Router::load(c)?;

    let mut out = Vec::with_capacity(by_path.len());
    for (k, (rel, list)) in by_path {
        let on_vaults: Vec<&Row> = list.iter().filter(|r| r.kind == roles::VAULT).collect();
        let newest = on_vaults.iter().map(|r| r.mtime).max();
        let mut e = Entry { rel, size: list.iter().map(|r| r.size).max().unwrap_or(0), stand: Stand::Safe, damaged: false, elsewhere: false, on: Vec::new(), plan: Vec::new(), going: Vec::new() };
        for r in &list {
            e.on.push((r.loc.clone(), r.size));
        }
        e.damaged = !on_vaults.is_empty() && damaged.contains(&k);
        let (mut open, mut older, mut here, mut covered) = (0, 0, 0, 0);
        for s in list.iter().filter(|r| r.kind != roles::VAULT) {
            // The cloud folder is the second copy; only Documents come back
            // from it (compare `plan::route_sources`).
            if s.kind == roles::CLOUD && !s.retired && !k.starts_with("documents/") {
                continue;
            }
            let there = on_vaults.iter().any(|v| v.size == s.size && v.mtime >= s.mtime - TOLERANCE)
                || match &s.hash {
                    Some(h) => on_a_vault.query_row(params![h], |r| r.get(0))?,
                    None => false,
                }
                || under_another.query_row(params![e.rel, s.size, s.mtime, s.hash], |r| r.get(0))?;
            if there {
                covered += 1;
                continue;
            }
            let facts = FileFacts { location_id: &s.loc, location_kind: &s.kind, rel: &e.rel, size: s.size, mtime: s.mtime, hash: s.hash.as_deref() };
            if refused.contains(&(s.loc.clone(), k.clone())) || (s.kind != roles::STAGING && router.skips(c, &facts)) {
                here += 1;
                continue;
            }
            if newest.is_some_and(|m| m > s.mtime + TOLERANCE) {
                older += 1;
                continue;
            }
            open += 1;
            for a in by_source.get(&(s.loc.clone(), k.clone())).map(Vec::as_slice).unwrap_or_default() {
                if !vaults.contains(&a.to) && !stages.contains(&a.to) {
                    continue;
                }
                match a.status.as_str() {
                    "approved" | "scheduled" => e.going.push((a.from.clone(), a.to.clone())),
                    _ if matches!(a.kind.as_str(), "copy" | "replace") && !review::careful(&a.kind, &a.proof) => e.plan.push((a.id, a.from.clone(), a.to.clone())),
                    _ => {}
                }
            }
        }
        if open > 0 {
            e.going.extend(coming.get(&k).cloned().unwrap_or_default());
        }
        e.stand = if open > 0 {
            if !e.going.is_empty() {
                e.plan.clear();
                Stand::Going
            } else if on_vaults.is_empty() {
                Stand::New
            } else {
                Stand::Changed
            }
        } else if older > 0 {
            Stand::Older
        } else if !on_vaults.is_empty() || (covered > 0 && here == 0) {
            Stand::Safe
        } else {
            Stand::Here
        };
        e.elsewhere = e.stand == Stand::Safe && on_vaults.is_empty();
        out.push(e);
    }
    Ok(out)
}

#[derive(Default)]
struct Sum {
    row: FolderRow,
    needs: HashSet<String>,
}

fn add(list: &mut Vec<Holder>, id: &str, bytes: i64) {
    match list.iter_mut().find(|h| h.location_id == id) {
        Some(h) => {
            h.files += 1;
            h.bytes += bytes;
        }
        None => list.push(Holder { location_id: id.to_string(), files: 1, bytes }),
    }
}

impl Sum {
    fn entry(&mut self, e: &Entry) {
        let r = &mut self.row;
        r.files += 1;
        r.bytes += e.size;
        match e.stand {
            Stand::Safe => r.safe += 1,
            Stand::New => r.new += 1,
            Stand::Changed => r.changed += 1,
            Stand::Older => r.older += 1,
            Stand::Going => r.going += 1,
            Stand::Here => r.here += 1,
        }
        if matches!(e.stand, Stand::New | Stand::Changed) {
            r.open_bytes += e.size;
            r.ready += i64::from(!e.plan.is_empty());
        }
        r.damaged += i64::from(e.damaged);
        for (id, size) in &e.on {
            add(&mut r.holders, id, *size);
        }
        for to in e.plan.iter().map(|p| &p.2).collect::<HashSet<_>>() {
            add(&mut r.goes_to, to, e.size);
        }
        for id in e.plan.iter().flat_map(|p| [&p.1, &p.2]).chain(e.going.iter().flat_map(|g| [&g.0, &g.1])) {
            if !self.needs.contains(id) {
                self.needs.insert(id.clone());
            }
        }
    }

    fn done(mut self, away: &HashMap<&str, &str>, marks: &HashSet<String>) -> FolderRow {
        self.row.kept_here = marks.contains(&self.row.path.to_lowercase());
        self.row.needs = self.needs.iter().filter_map(|id| away.get(id.as_str())).map(|n| n.to_string()).collect();
        self.row.needs.sort();
        self.row.holders.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.location_id.cmp(&b.location_id)));
        self.row.goes_to.sort_by(|a, b| b.files.cmp(&a.files).then_with(|| a.location_id.cmp(&b.location_id)));
        self.row
    }
}

/// A folder and what is directly in it.
pub fn tree(c: &Connection, locs: &[Location], path: &str) -> Result<FolderTree> {
    let path = clean(path);
    let away: HashMap<&str, &str> = locs.iter().filter(|l| !l.online).map(|l| (l.id.as_str(), l.name.as_str())).collect();
    let marks: HashSet<String> = kept_here(c)?.into_iter().map(|r| clean(&r.scope.folder).to_lowercase()).collect();
    let top = Sum { row: FolderRow { name: path.rsplit('/').next().unwrap_or("").to_string(), path: path.clone(), is_dir: true, ..Default::default() }, ..Default::default() };
    let mut sum = top;
    let mut rows: HashMap<String, Sum> = HashMap::new();
    let skip = if path.is_empty() { 0 } else { path.len() + 1 };
    // The child of `path` that a file is, or is in.
    let child = |rows: &mut HashMap<String, Sum>, rel: &str| -> Option<String> {
        let rest = rel.get(skip..).filter(|r| !r.is_empty())?;
        let (name, is_dir) = rest.split_once('/').map_or((rest, false), |(n, _)| (n, true));
        let k = format!("{}{}", if is_dir { "d:" } else { "f:" }, name.to_lowercase());
        rows.entry(k.clone()).or_insert_with(|| Sum {
            row: FolderRow { name: name.to_string(), path: if path.is_empty() { name.to_string() } else { format!("{path}/{name}") }, is_dir, ..Default::default() },
            ..Default::default()
        });
        Some(k)
    };
    for e in load(c, &path)? {
        let Some(k) = child(&mut rows, &e.rel) else { continue };
        sum.entry(&e);
        if let Some(r) = rows.get_mut(&k) {
            r.entry(&e);
        }
    }
    for n in news::list(c)?.iter().filter(|n| n.what == news::GONE && inside(&n.rel, &path)) {
        if !news::elsewhere(c, n)?.is_empty() {
            continue;
        }
        let Some(k) = child(&mut rows, &n.rel) else { continue };
        sum.row.gone += 1;
        if let Some(r) = rows.get_mut(&k) {
            r.row.gone += 1;
        }
    }
    let mut rows: Vec<FolderRow> = rows.into_values().map(|r| r.done(&away, &marks)).collect();
    rows.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    let truncated = rows.len() > ROWS;
    rows.truncate(ROWS);
    Ok(FolderTree { path, sum: sum.done(&away, &marks), rows, truncated })
}

/// Files that are there twice, by the folder of the copy that would go: the
/// same rule, and the same files, as the Duplicates page.
pub fn twice(c: &Connection) -> Result<Vec<TwiceRow>> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut out: BTreeMap<(String, &str), TwiceRow> = BTreeMap::new();
    for scope in ["within", "vaults"] {
        let opts = DedupOptions { scope: scope.into(), state: "open".into(), ..Default::default() };
        library::each_duplicate(c, &opts, &[], |_, other| {
            if seen.insert((other.location_id.clone(), key(&other.rel))) {
                let folder = crate::keep::parent(&other.rel).to_string();
                let f = out.entry((folder.to_lowercase(), scope)).or_insert_with(|| TwiceRow { folder, scope: scope.into(), ..Default::default() });
                f.files += 1;
                f.bytes += other.size;
            }
        })?;
    }
    Ok(out.into_values().collect())
}

// ---------------------------------------------------------------- the news

/// The changes that a row of `news_rows` stands for.
fn row_key(n: &News) -> (String, String, String) {
    let folder = crate::keep::parent(&n.rel).to_lowercase();
    let top: Vec<&str> = folder.split('/').take(APART).collect();
    (n.location_id.clone(), n.what.clone(), top.join("/"))
}

/// The deepest folder that holds all of these.
fn common<'a>(mut of: impl Iterator<Item = &'a str>) -> String {
    let Some(first) = of.next() else { return String::new() };
    let first: Vec<&str> = crate::keep::parent(first).split('/').collect();
    let mut same = first.len();
    for rel in of {
        same = same.min(crate::keep::parent(rel).split('/').zip(&first).take_while(|(a, b)| a.to_lowercase() == b.to_lowercase()).count());
    }
    first[..same].join("/")
}

/// Vaults that still have a file where it was before it moved on a device,
/// and nothing where it is now.
fn follows(c: &Connection, vaults: &[&Location], n: &News, asked: &HashSet<(String, String)>) -> Result<Vec<(String, Seen)>> {
    let mut out = Vec::new();
    for v in vaults {
        if v.id == n.location_id || asked.contains(&(v.id.clone(), key(&n.rel))) || planned::file(c, &v.id, &n.rel)?.is_some() {
            continue;
        }
        if let Some((_, was)) = planned::file(c, &v.id, &n.from)? {
            let same = match (&was.hash, &n.hash) {
                (Some(a), Some(b)) => a == b,
                _ => (was.mtime - n.mtime).abs() <= TOLERANCE,
            };
            if was.size == n.size && same {
                out.push((v.id.clone(), was));
            }
        }
    }
    Ok(out)
}

/// Places an approved copy or move is on its way to.
fn asked(c: &Connection) -> Result<HashSet<(String, String)>> {
    let mut st = c.prepare("SELECT target_location_id, target_rel FROM actions WHERE status = 'approved' AND kind IN ('copy', 'move', 'replace')")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, key(&r.get::<_, String>(1)?))))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn in_service(locs: &[Location]) -> Vec<&Location> {
    locs.iter().filter(|l| l.kind == roles::VAULT).collect()
}

/// What changed since last time, one row per folder and drive, the worst
/// first.
pub fn news_rows(c: &Connection, locs: &[Location]) -> Result<Vec<NewsRow>> {
    let all: Vec<News> = news::list(c)?.into_iter().filter(|n| locs.iter().any(|l| l.id == n.location_id && l.kind != roles::IGNORED)).collect();
    if all.is_empty() {
        return Ok(Vec::new());
    }
    let state: HashMap<String, Entry> = if all.iter().any(|n| n.what != news::GONE) { load(c, "")?.into_iter().map(|e| (key(&e.rel), e)).collect() } else { HashMap::new() };
    let name = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone());
    let vaults = in_service(locs);
    let on_its_way = asked(c)?;
    let mut groups: BTreeMap<(String, String, String), Vec<&News>> = BTreeMap::new();
    for n in &all {
        groups.entry(row_key(n)).or_default().push(n);
    }
    let mut out = Vec::with_capacity(groups.len());
    for ((loc, what, _), list) in groups {
        let mut r = NewsRow { folder: common(list.iter().map(|n| n.rel.as_str())), files: list.len() as i64, bytes: list.iter().map(|n| n.size).sum(), ..Default::default() };
        let mut places: Vec<String> = Vec::new();
        let mut place = |id: &str| {
            if let Some(n) = name(id).filter(|n| !places.contains(n)) {
                places.push(n);
            }
        };
        for n in &list {
            match what.as_str() {
                news::GONE => {
                    let other = news::elsewhere(c, n)?;
                    r.open += i64::from(other.is_empty());
                    r.going += i64::from(on_its_way.contains(&(loc.clone(), key(&n.rel))));
                    other.iter().take(3).for_each(|o| place(&o.0));
                }
                news::MOVED => {
                    let device = locs.iter().any(|l| l.id == loc && l.kind == roles::DEVICE);
                    let v = if device { follows(c, &vaults, n, &on_its_way)? } else { Vec::new() };
                    r.follow += i64::from(!v.is_empty());
                    v.iter().for_each(|v| place(&v.0));
                }
                _ => {
                    let Some(e) = state.get(&key(&n.rel)) else { continue };
                    r.going += i64::from(e.stand == Stand::Going);
                    if matches!(e.stand, Stand::New | Stand::Changed) {
                        r.open += 1;
                        r.ready += i64::from(e.plan.iter().any(|p| p.1 == loc));
                        e.plan.iter().filter(|p| p.1 == loc).for_each(|p| place(&p.2));
                    }
                }
            }
        }
        if what == news::MOVED {
            r.from = common(list.iter().map(|n| n.from.as_str()));
        }
        r.names = list.iter().take(6).map(|n| n.rel.get(if r.folder.is_empty() { 0 } else { r.folder.len() + 1 }..).unwrap_or(&n.rel).to_string()).collect();
        r.since = news::last_time(c, &loc, &list[0].at)?;
        r.places = places;
        (r.location_id, r.what) = (loc, what);
        out.push(r);
    }
    let rank = |r: &NewsRow| match r.what.as_str() {
        news::GONE if r.open > 0 => 0,
        news::CHANGED if r.open > 0 => 1,
        news::NEW if r.open > 0 => 2,
        news::MOVED if r.follow > 0 => 3,
        news::GONE => 4,
        _ => 5,
    };
    out.sort_by(|a, b| rank(a).cmp(&rank(b)).then(b.bytes.cmp(&a.bytes)).then_with(|| a.folder.cmp(&b.folder)));
    out.truncate(NEWS_ROWS);
    Ok(out)
}

/// The changes behind one row, as it was shown: the drive, what happened and
/// the folder.
fn behind(c: &Connection, loc: &str, what: &str, folder: &str) -> Result<Vec<News>> {
    let depth = folder.split('/').filter(|p| !p.is_empty()).count();
    Ok(news::list(c)?
        .into_iter()
        .filter(|n| n.location_id == loc && n.what == what && inside(&n.rel, folder))
        // "Pictures" as a row holds the files right in it; those of
        // "Pictures/2026" have a row of their own.
        .filter(|n| depth >= APART || crate::keep::parent(&n.rel).to_lowercase() == folder.to_lowercase())
        .collect())
}

/// The owner has seen it (or did it): off the list. No file is touched.
pub fn seen(c: &Connection, loc: &str, what: &str, folder: &str) -> Result<usize> {
    let list = behind(c, loc, what, &clean(folder))?;
    let tx = c.unchecked_transaction()?;
    for n in &list {
        news::forget(&tx, n)?;
    }
    tx.commit()?;
    Ok(list.len())
}

/// Everything that asks for nothing goes off the list; gone files with no
/// other copy stay until the owner says so themself.
pub fn seen_all(c: &Connection) -> Result<usize> {
    let list = news::list(c)?;
    let tx = c.unchecked_transaction()?;
    let mut done = 0;
    for n in &list {
        if n.what != news::GONE || !news::elsewhere(&tx, n)?.is_empty() {
            news::forget(&tx, n)?;
            done += 1;
        }
    }
    tx.commit()?;
    Ok(done)
}

// ---------------------------------------------------------------- the steps

fn actions(c: &Connection, ids: &[i64]) -> Result<Vec<Action>> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        out.extend(db::get_action(c, *id)?.filter(|a| a.status == "approved"));
    }
    Ok(out)
}

/// Approve the planner's copies for what is new and changed in a folder (or
/// for one file). With `news`, only what a scan found on that drive since
/// last time, as one row showed it.
pub fn back_up(c: &Connection, path: &str, news: Option<(&str, &str)>) -> Result<Vec<Action>> {
    let path = clean(path);
    let mut only: Option<(&str, HashSet<String>)> = None;
    if let Some((loc, what)) = news {
        ensure!(matches!(what, news::NEW | news::CHANGED | ALL), "Only new and changed files can be backed up");
        let found = match what {
            ALL => news::list(c)?.into_iter().filter(|n| n.location_id == loc && (n.what == news::NEW || n.what == news::CHANGED)).collect(),
            _ => behind(c, loc, what, &path)?,
        };
        only = Some((loc, found.iter().map(|n| key(&n.rel)).collect()));
    }
    let mut ids: Vec<i64> = Vec::new();
    for e in load(c, &path)? {
        if !matches!(e.stand, Stand::New | Stand::Changed) || only.as_ref().is_some_and(|o| !o.1.contains(&key(&e.rel))) {
            continue;
        }
        ids.extend(e.plan.iter().filter(|p| only.as_ref().is_none_or(|o| o.0 == p.1)).map(|p| p.0));
    }
    db::set_actions_status(c, &ids, "approved")?;
    actions(c, &ids)
}

fn plan_these(c: &Connection, to: &Location, wanted: Vec<Wanted>, is_move: bool) -> Result<Vec<Action>> {
    let places: Vec<(String, String)> = wanted.iter().map(|w| (w.target_rel.clone(), w.from.id.clone())).collect();
    let mut told = PlannedReport::default();
    planned::plan_files(c, to, wanted, is_move, &mut told)?;
    let mut st = c.prepare("SELECT id FROM actions WHERE kind = ?1 AND target_location_id = ?2 AND target_rel = ?3 COLLATE NOCASE AND source_location_id = ?4 AND status = 'approved'")?;
    let mut ids = Vec::new();
    for (rel, from) in places {
        ids.extend(st.query_map(params![if is_move { "move" } else { "copy" }, to.id, rel, from], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    actions(c, &ids)
}

/// Files that were moved on a device move on the vaults too: a rename there,
/// instead of a second copy.
pub fn follow(c: &Connection, locs: &[Location], loc: &str, folder: &str) -> Result<Vec<Action>> {
    let vaults = in_service(locs);
    let on_its_way = asked(c)?;
    let mut by_vault: BTreeMap<String, Vec<(News, Seen)>> = BTreeMap::new();
    for n in behind(c, loc, news::MOVED, &clean(folder))? {
        for (v, was) in follows(c, &vaults, &n, &on_its_way)? {
            by_vault.entry(v).or_default().push((n.clone(), was));
        }
    }
    let mut out = Vec::new();
    for (id, list) in by_vault {
        let Some(v) = vaults.iter().find(|v| v.id == id) else { continue };
        out.extend(plan_these(c, v, list.into_iter().map(|(n, was)| Wanted { from: v, rel: n.from, seen: was, target_rel: n.rel }).collect(), true)?);
    }
    Ok(out)
}

/// Copies files that are gone from a device back to it, from wherever they
/// still are: a connected drive first, then a vault.
pub fn put_back(c: &Connection, locs: &[Location], loc: &str, folder: &str) -> Result<Vec<Action>> {
    let Some(to) = locs.iter().find(|l| l.id == loc) else { bail!("This drive is no longer registered") };
    ensure!(to.kind == roles::DEVICE, "Only a device gets its files back this way");
    let on_its_way = asked(c)?;
    let mut wanted = Vec::new();
    for n in behind(c, loc, news::GONE, &clean(folder))?.into_iter().filter(|n| !on_its_way.contains(&(n.location_id.clone(), key(&n.rel)))) {
        let others = news::elsewhere(c, &n)?;
        let holders: Vec<(&Location, &String)> = others.iter().filter_map(|(id, rel)| locs.iter().find(|l| l.id == *id).map(|l| (l, rel))).collect();
        let Some((from, rel)) = holders.iter().find(|(l, _)| l.online).or(holders.first()) else { continue };
        let Some((rel, seen)) = planned::file(c, &from.id, rel)? else { continue };
        wanted.push(Wanted { from, rel, seen, target_rel: n.rel });
    }
    plan_these(c, to, wanted, false)
}

/// The Skip routines that say no more than "keep this folder here".
fn kept_here(c: &Connection) -> Result<Vec<Routine>> {
    let plain = Match { include_hidden: true, ..Default::default() };
    Ok(routines::list_raw(c)?
        .into_iter()
        .filter(|r| r.enabled && r.status == routines::ACTIVE && r.action.kind == "skip" && r.scope.recursive && r.scope.location_id.is_none() && r.scope.folder_kind.as_deref() == Some("path") && r.matcher == plain)
        .collect())
}

/// Set a folder to stay where it is, or let it be backed up again. Copies
/// approved for it and not made yet are called off.
pub fn keep_here(c: &Connection, locs: &[Location], path: &str, on: bool) -> Result<()> {
    let path = clean(path);
    ensure!(!path.is_empty(), "Choose a folder, not everything");
    let is_file: bool = c.query_row("SELECT EXISTS(SELECT 1 FROM files WHERE rel_path = ?1)", params![path], |r| r.get(0))?;
    ensure!(!is_file, "Choose the folder the file is in");
    let same = |r: &Routine| clean(&r.scope.folder).to_lowercase() == path.to_lowercase();
    let marks: Vec<Routine> = kept_here(c)?.into_iter().filter(same).collect();
    let below = "status = ?1 AND kind IN ('copy', 'replace', 'conflict') AND seen_stamp <> 'user' AND (source_rel = ?2 COLLATE NOCASE OR substr(source_rel, 1, length(?2) + 1) = ?2 || '/' COLLATE NOCASE)
        AND source_location_id IN (SELECT id FROM locations WHERE kind IN ('device', 'cloud') OR retired_vault = 1)";
    if on {
        if marks.is_empty() {
            routines::save(
                c,
                locs,
                &RoutineInput {
                    name: format!("Only here: {path}"),
                    scope: Scope { location_kind: Some("any".into()), folder_kind: Some("path".into()), folder: path.clone(), recursive: true, ..Default::default() },
                    matcher: Match { include_hidden: true, ..Default::default() },
                    action: RoutineAction { kind: "skip".into(), ..Default::default() },
                    ..Default::default()
                },
            )?;
        }
        for status in ["approved", "scheduled", "pending"] {
            c.execute(&format!("DELETE FROM actions WHERE {below}"), params![status, path])?;
        }
    } else {
        let above = kept_here(c)?.into_iter().find(|r| !same(r) && planned::same_or_below(&path, &clean(&r.scope.folder)));
        if let Some(r) = above {
            bail!("{} is set to stay where it is; change it there", r.scope.folder);
        }
        for r in &marks {
            routines::delete(c, &r.id)?;
        }
        c.execute(&format!("UPDATE actions SET status = 'pending', note = NULL WHERE {below}"), params!["rejected", path])?;
    }
    Ok(())
}
