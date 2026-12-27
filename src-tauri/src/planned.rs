//! Copies and moves planned by hand while a drive is away. The copier shows
//! such a drive from the catalog, under a path of its own
//! (`vault://<id>/<folder>`); what is dragged there becomes approved changes
//! that wait for the drives. Planning is the approval, except where another
//! file would be replaced: that one takes a click of its own.

use crate::approvals::Seen;
use crate::db;
use crate::keep::parent;
use crate::models::*;
use anyhow::{anyhow, bail, ensure, Result};
use rusqlite::{params, Connection};
use std::collections::{BTreeMap, HashSet};
use std::path::{Component, Path};

const SCHEME: &str = "vault://";

pub fn is_virtual(path: &str) -> bool {
    path.trim().starts_with(SCHEME)
}

pub fn virtual_path(id: &str, rel: &str) -> String {
    if rel.is_empty() { format!("{SCHEME}{id}") } else { format!("{SCHEME}{id}/{rel}") }
}

/// (drive id, path on it) of a virtual path, with nothing in it that could
/// lead out of the drive.
fn parse(path: &str) -> Result<(String, String)> {
    let rest = path.trim().strip_prefix(SCHEME).ok_or_else(|| anyhow!("not a path on a registered drive: {path}"))?.replace('\\', "/");
    let (id, rel) = rest.split_once('/').unwrap_or((&rest, ""));
    let rel = rel.trim_matches('/').to_string();
    if !rel.is_empty() && !Path::new(&rel).components().all(|c| matches!(c, Component::Normal(_))) {
        bail!("not a plain path: {rel}");
    }
    Ok((id.to_string(), rel))
}

/// A folder of a drive that is away, as the last scan left it. One that is
/// not in the record is empty: files can be planned into a new folder.
pub fn list_dir(conn: &Connection, path: &str) -> Result<DirListing> {
    let (id, rel) = parse(path)?;
    let loc = db::get_location(conn, &id)?.ok_or_else(|| anyhow!("This drive is no longer registered"))?;
    let depth = if rel.is_empty() { 0 } else { rel.len() + 1 };
    let mut folders: BTreeMap<String, (String, i64, i64)> = BTreeMap::new();
    let mut files: Vec<DirEntry> = Vec::new();
    for f in under(conn, &id, &rel)? {
        let below = f.0.get(depth..).unwrap_or("");
        match below.split_once('/') {
            Some((dir, _)) => {
                let sum = folders.entry(dir.to_lowercase()).or_insert_with(|| (dir.to_string(), 0, 0));
                sum.1 += 1;
                sum.2 += f.1.size;
            }
            None => files.push(DirEntry { name: below.to_string(), path: virtual_path(&id, &f.0), is_dir: false, size: f.1.size, mtime: f.1.mtime, hidden: below.starts_with('.'), location_id: None, away: true, files: None }),
        }
    }
    files.sort_by_key(|f| f.name.to_lowercase());
    let at = |name: &str| virtual_path(&id, &if rel.is_empty() { name.to_string() } else { format!("{rel}/{name}") });
    let entries = folders.into_values().map(|(name, files, size)| DirEntry { path: at(&name), hidden: name.starts_with('.'), name, is_dir: true, size, mtime: 0, location_id: None, away: true, files: Some(files) }).chain(files).collect();
    let up = if rel.is_empty() { String::new() } else { virtual_path(&id, parent(&rel)) };
    Ok(DirListing { path: virtual_path(&id, &rel), parent: Some(up), entries, away: Some(loc.name), free: loc.free_bytes })
}

/// What the record has below each folder in `rel`: its name in lower case,
/// the files and their bytes.
pub fn sums(conn: &Connection, id: &str, rel: &str) -> Result<std::collections::HashMap<String, (i64, i64)>> {
    let from = if rel.is_empty() { String::new() } else { format!("{rel}/") };
    // '0' is what comes after '/': everything that starts with the folder.
    let to = if rel.is_empty() { "\u{10FFFF}".to_string() } else { format!("{rel}0") };
    let mut st = conn.prepare_cached("SELECT rel_path, size FROM files WHERE location_id = ?1 AND rel_path >= ?2 AND rel_path < ?3")?;
    let mut rows = st.query(params![id, from, to])?;
    let mut out = std::collections::HashMap::new();
    while let Some(r) = rows.next()? {
        let path = r.get_ref(0)?.as_str()?;
        if let Some((dir, _)) = path.get(from.len()..).and_then(|p| p.split_once('/')) {
            let sum: &mut (i64, i64) = out.entry(dir.to_lowercase()).or_default();
            sum.0 += 1;
            sum.1 += r.get::<_, i64>(1)?;
        }
    }
    Ok(out)
}

/// Files and bytes at or below a path, by the record.
pub fn below(conn: &Connection, id: &str, rel: &str) -> Result<(i64, i64)> {
    Ok(conn
        .prepare_cached("SELECT COUNT(*), COALESCE(SUM(size), 0) FROM files WHERE location_id = ?1 AND (rel_path = ?2 OR (rel_path >= ?2 || '/' AND rel_path < ?2 || '0'))")?
        .query_row(params![id, rel], |r| Ok((r.get(0)?, r.get(1)?)))?)
}

/// The files in a folder and below it.
pub fn under(conn: &Connection, id: &str, rel: &str) -> Result<Vec<(String, Seen)>> {
    let mut st = conn.prepare_cached(
        "SELECT rel_path, size, mtime, hash FROM files WHERE location_id = ?1
         AND (?2 = '' OR (substr(rel_path, 1, length(?2) + 1) = ?2 || '/' COLLATE NOCASE)) ORDER BY rel_path",
    )?;
    let rows = st.query_map(params![id, rel], |r| Ok((r.get::<_, String>(0)?, Seen { size: r.get(1)?, mtime: r.get(2)?, hash: r.get(3)? })))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn file(conn: &Connection, id: &str, rel: &str) -> Result<Option<(String, Seen)>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .prepare_cached("SELECT rel_path, size, mtime, hash FROM files WHERE location_id = ?1 AND rel_path = ?2")?
        .query_row(params![id, rel], |r| Ok((r.get::<_, String>(0)?, Seen { size: r.get(1)?, mtime: r.get(2)?, hash: r.get(3)? })))
        .optional()?)
}

/// The registered drive a path is on, and the path there.
pub fn place<'a>(locs: &'a [Location], path: &str) -> Result<(&'a Location, String)> {
    if is_virtual(path) {
        let (id, rel) = parse(path)?;
        let l = locs.iter().find(|l| l.id == id).ok_or_else(|| anyhow!("This drive is no longer registered"))?;
        return Ok((l, rel));
    }
    let p = Path::new(path.trim());
    let l = locs
        .iter()
        .filter(|l| l.online && crate::files::starts_with_ci(p, Path::new(&l.root_path)))
        .max_by_key(|l| Path::new(&l.root_path).components().count())
        .ok_or_else(|| anyhow!("{path} is not on a registered drive. Add the drive first, so the app can recognise it later."))?;
    let below = || p.components().skip(Path::new(&l.root_path).components().count());
    if !below().all(|c| matches!(c, Component::Normal(_))) {
        bail!("not a plain path: {path}");
    }
    let rel = below().map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/");
    Ok((l, rel))
}

pub fn same_or_below(rel: &str, folder: &str) -> bool {
    let (rel, folder) = (rel.to_lowercase(), folder.to_lowercase());
    rel == folder || rel.starts_with(&format!("{folder}/"))
}

/// Plan the copy (or move) of files and folders into a folder. A folder goes
/// in whole, under its own name.
pub fn plan(conn: &Connection, locs: &[Location], sources: &[String], dest: &str, is_move: bool) -> Result<PlannedReport> {
    let (to, dest_rel) = place(locs, dest)?;
    if to.kind == crate::roles::IGNORED {
        bail!("{} is set to be ignored; give it a role first.", to.name);
    }
    ensure!(to.kind != crate::roles::COMPUTER, "A copy to this computer cannot wait for a drive; connect the drive and copy then.");
    let mut out = PlannedReport::default();
    let mut wanted: Vec<Wanted> = Vec::new();
    for s in sources {
        let (from, rel) = place(locs, s)?;
        let computer = from.kind == crate::roles::COMPUTER;
        ensure!(!(computer && is_move), "Plan a copy instead; once it is on the vault, free the space under This computer.");
        if rel.is_empty() {
            bail!("Open {} and choose what to {}, not the whole drive.", from.name, if is_move { "move" } else { "copy" });
        }
        let into = |name: &str| if dest_rel.is_empty() { name.to_string() } else { format!("{dest_rel}/{name}") };
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        let files: Vec<(String, Seen, String)> = match file(conn, &from.id, &rel)? {
            Some((r, seen)) => {
                let to = into(r.rsplit('/').next().unwrap_or(&r));
                vec![(r, seen, to)]
            }
            None => {
                if from.id == to.id && same_or_below(&dest_rel, &rel) {
                    bail!("Cannot {} a folder into itself ({rel})", if is_move { "move" } else { "copy" });
                }
                under(conn, &from.id, &rel)?.into_iter().map(|(r, seen)| (into(&format!("{name}{}", &r[rel.len()..])), seen, r)).map(|(to, seen, r)| (r, seen, to)).collect()
            }
        };
        if files.is_empty() {
            out.skipped.push(if computer { format!("{name}: not in a folder that is looked at under This computer") } else { format!("{name}: not in the catalog; scan {} first", from.name) });
        }
        wanted.extend(files.into_iter().map(|(rel, seen, target_rel)| Wanted { from, rel, seen, target_rel }));
    }
    plan_files(conn, to, wanted, is_move, &mut out)?;
    Ok(out)
}

/// One file and the place it is to go to.
pub struct Wanted<'a> {
    pub from: &'a Location,
    pub rel: String,
    pub seen: Seen,
    pub target_rel: String,
}

/// Turn the files into changes: approved, but for those another file is in
/// the way of. `out` gets the counts and what was left out.
pub fn plan_files(conn: &Connection, to: &Location, wanted: Vec<Wanted>, is_move: bool, out: &mut PlannedReport) -> Result<()> {
    let twins = db::twin_keys(conn)?;
    let is_twin = |id: &str, rel: &str| twins.contains(&(id.to_string(), crate::twins::key(rel)));
    let mut taken: HashSet<String> = HashSet::new();
    let mut plan: Vec<NewAction> = Vec::new();
    for Wanted { from, rel: source_rel, seen, target_rel } in wanted {
        if is_twin(&from.id, &source_rel) || is_twin(&to.id, &target_rel) {
            out.skipped.push(format!("{source_rel}: another file has this name in other capitals; rename one first"));
            continue;
        }
        if from.id == to.id && source_rel.to_lowercase() == target_rel.to_lowercase() {
            out.already += 1;
            continue;
        }
        if !taken.insert(target_rel.to_lowercase()) {
            out.skipped.push(format!("{source_rel}: another file of the selection has the same name"));
            continue;
        }
        let there = file(conn, &to.id, &target_rel)?.map(|(_, t)| t);
        let same = there.as_ref().is_some_and(|t| t.same_as(&seen));
        if same && !is_move {
            out.already += 1;
            continue;
        }
        let in_way = there.filter(|_| !same);
        let what = if is_move { "move" } else { "copy" };
        plan.push(NewAction {
            kind: what.into(),
            target_location_id: to.id.clone(),
            target_rel,
            source_location_id: from.id.clone(),
            source_rel,
            size: seen.size,
            reason: match &in_way {
                Some(t) => format!("Another file is there ({}); it goes to the trash if you approve this {what}", crate::format_bytes(t.size.max(0) as u64)),
                None => format!("You planned this {what}"),
            },
            proof: if in_way.is_some() { "in_way".into() } else { String::new() },
            ..Default::default()
        });
        if in_way.is_some() {
            out.conflicts += 1;
        } else {
            out.planned += 1;
        }
        out.bytes += seen.size;
        for l in [from, to] {
            if !l.online && !out.needs.contains(&l.name) {
                out.needs.push(l.name.clone());
            }
        }
    }
    if from_other_drive(&plan) {
        out.short = to.free_bytes.is_some_and(|f| f < out.bytes);
    }
    out.target_location_id = to.id.clone();
    let tx = conn.unchecked_transaction()?;
    {
        // The last plan for a place wins.
        let mut old = tx.prepare("DELETE FROM actions WHERE target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE AND kind IN ('copy', 'move', 'replace', 'conflict') AND status NOT IN ('done', 'rejected')")?;
        for a in &plan {
            old.execute(params![a.target_location_id, a.target_rel])?;
        }
        db::add_user_actions(&tx, &plan)?;
        let mut approve = tx.prepare(
            "UPDATE actions SET status = CASE WHEN ?1 = 'in_way' THEN 'pending' ELSE 'approved' END, seen_stamp = 'user', source_rel = ?2, note = NULL, fault = NULL, updated_at = ?3
             WHERE kind = ?4 AND target_location_id = ?5 AND target_rel = ?6 AND source_location_id = ?7",
        )?;
        for a in &plan {
            approve.execute(params![a.proof, a.source_rel, db::now(), a.kind, a.target_location_id, a.target_rel, a.source_location_id])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn from_other_drive(plan: &[NewAction]) -> bool {
    plan.iter().any(|a| a.source_location_id != a.target_location_id)
}
