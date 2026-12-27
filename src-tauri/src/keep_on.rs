//! "Keep on": for files that sit in two places or more, the owner says which
//! drive keeps them. One that has a copy simply keeps it, and the others are
//! proposed for the trash. One that has none yet gets a copy first: until
//! that copy has arrived and was read back, every copy there is stays where
//! it is. Only then do the old ones become erases, approved with the copy,
//! which like all erases compare both files once more.

use crate::db;
use crate::keep::{self, compare, parent, Copy, Keep, Proof, Spot};
use crate::models::*;
use crate::roles;
use anyhow::{bail, Result};
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};

/// The copies of one file, and the one that stays as things are now (none
/// while a new one is on its way to another drive).
#[derive(Debug, Clone)]
pub struct Group {
    pub copies: Vec<Copy>,
    pub stays: Option<usize>,
}

#[derive(Debug, Clone, Copy)]
pub enum To<'a> {
    /// What the app would keep.
    Recommended,
    /// The copy that would go now.
    Other,
    /// The copy on this drive (in this folder, when it has several); a new
    /// one when it has none.
    Drive(&'a str, Option<&'a str>),
}

/// Bytes on their way to a drive from another one: decided or not, the room
/// is spoken for.
pub fn incoming(c: &Connection) -> Result<HashMap<String, i64>> {
    let mut st = c.prepare(
        "SELECT target_location_id, SUM(size) FROM actions WHERE kind IN ('copy', 'move', 'replace') AND status IN ('pending', 'scheduled', 'approved')
         AND source_location_id <> target_location_id GROUP BY target_location_id",
    )?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Space on the vaults as last seen, and what is on its way. What goes to a
/// trash frees nothing until the trash is emptied, so it is not counted.
pub fn rooms(c: &Connection, locs: &[Location]) -> Result<Vec<DriveRoom>> {
    let coming = incoming(c)?;
    let mut out: Vec<DriveRoom> = locs
        .iter()
        .filter(|l| l.kind == roles::VAULT)
        .map(|l| DriveRoom { location_id: l.id.clone(), name: l.name.clone(), online: l.online, total_bytes: l.total_bytes, free_bytes: l.free_bytes, incoming: coming.get(&l.id).copied().unwrap_or(0) })
        .collect();
    out.sort_by_key(|r| r.name.to_lowercase());
    Ok(out)
}

pub fn load(c: &Connection, location_id: &str, rel: &str) -> Result<Option<Copy>> {
    use rusqlite::OptionalExtension;
    Ok(c.prepare_cached("SELECT location_id, rel_path, size, mtime, hash, fingerprint FROM files WHERE location_id = ?1 AND rel_path = ?2")?
        .query_row(params![location_id, rel], |r| Ok(Copy { location_id: r.get(0)?, rel: r.get(1)?, size: r.get(2)?, mtime: r.get(3)?, hash: r.get(4)?, ends: r.get(5)? }))
        .optional()?)
}

/// The files behind these changes: erases of duplicates, with every other
/// copy that would go for the same one, and copies on their way to the drive
/// chosen for them. Anything else is left out.
pub fn groups_of(c: &Connection, ids: &[i64]) -> Result<Vec<Group>> {
    let mut out: Vec<Group> = Vec::new();
    let mut seen: HashSet<Spot> = HashSet::new();
    let mut others = c.prepare(
        "SELECT target_location_id, target_rel FROM actions WHERE kind = 'delete' AND source_location_id = ?1 AND source_rel = ?2 COLLATE NOCASE
         AND routine_id IS NULL AND proof IN ('same', 'likely') AND status NOT IN ('done', 'void')",
    )?;
    let mut waiting = c.prepare("SELECT other_location_id, other_rel FROM keep_files WHERE fetch = 1 AND keep_location_id = ?1 AND keep_rel = ?2")?;
    let two = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?));
    for id in ids {
        let Some(a) = db::get_action(c, *id)? else { continue };
        if a.status == "done" {
            continue;
        }
        let (keeper, list): (Option<Copy>, Vec<(String, String)>) = if is_duplicate(&a) {
            if !seen.insert((a.source_location_id.clone(), a.source_rel.to_lowercase())) {
                continue;
            }
            let Some(k) = load(c, &a.source_location_id, &a.source_rel)? else { continue };
            (Some(k), others.query_map(params![a.source_location_id, a.source_rel], two)?.collect::<rusqlite::Result<_>>()?)
        } else if a.kind == "copy" {
            if !seen.insert((a.target_location_id.clone(), a.target_rel.to_lowercase())) {
                continue;
            }
            (None, waiting.query_map(params![a.target_location_id, a.target_rel], two)?.collect::<rusqlite::Result<_>>()?)
        } else {
            continue;
        };
        let stays = keeper.is_some().then_some(0);
        let mut copies: Vec<Copy> = keeper.into_iter().collect();
        for (loc, rel) in list {
            if let Some(f) = load(c, &loc, &rel)? {
                copies.push(f);
            }
        }
        if !copies.is_empty() && (stays.is_none() || copies.len() > 1) {
            out.push(Group { copies, stays });
        }
    }
    Ok(out)
}

/// An erase of a true copy, as the planner and Find ask for them: not one of
/// another version, nor what a routine erases.
pub fn is_duplicate(a: &Action) -> bool {
    a.kind == "delete"
        && a.routine_id.is_none()
        && matches!(a.proof.as_str(), "same" | "likely")
        && !crate::approvals::alone(&a.source_location_id, &a.source_rel, &a.target_location_id, &a.target_rel)
}

/// Would the planner itself propose to erase `other` for `keep`? (Compare
/// `plan::vault_duplicates`.) What it does not see is asked for by name.
fn planned(rule: &Keep, keep: &Copy, other: &Copy) -> bool {
    keep.location_id != other.location_id && rule.same_name(keep, other) && (matches!((&keep.hash, &other.hash), (Some(a), Some(b)) if a == b) || keep.rel.to_lowercase() == other.rel.to_lowercase())
}

fn erase_for(keep: &Copy, other: &Copy, proof: Proof, keep_name: &str) -> NewAction {
    NewAction {
        kind: "delete".into(),
        target_location_id: other.location_id.clone(),
        target_rel: other.rel.clone(),
        source_location_id: keep.location_id.clone(),
        source_rel: keep.rel.clone(),
        size: other.size,
        reason: match proof {
            Proof::Likely => format!("Likely the same as {} on {keep_name}; both are read in full before this one is erased", keep.rel),
            _ => format!("Same content as {keep_name}: {} (the copy you chose to keep)", keep.rel),
        },
        proof: proof.as_str().into(),
        ..Default::default()
    }
}

enum Step {
    Stay(usize),
    /// A new copy at this path of the drive.
    Fetch(String),
}

/// Keep these files where the owner says. All of it or, when it does not
/// fit, nothing. The plan has to be made anew afterwards.
pub fn keep_on(c: &Connection, locs: &[Location], groups: &[Group], to: To) -> Result<KeptOn> {
    let rule = Keep::load(c)?;
    let name = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.as_str()).unwrap_or("the other drive");
    let twins = db::twin_keys(c)?;
    let mut spoken_for = c.prepare("SELECT 1 FROM keep_files WHERE keep_location_id = ?1 AND keep_rel = ?2 AND fetch = 1")?;
    let mut taken: HashSet<String> = HashSet::new();
    let mut out = KeptOn::default();
    let mut steps: Vec<(&Group, Step)> = Vec::new();
    for g in groups {
        let step = match to {
            To::Recommended => rule.recommend(&g.copies).map(Step::Stay),
            To::Other => (0..g.copies.len()).find(|i| Some(*i) != g.stays).map(Step::Stay),
            To::Drive(id, folder) => {
                let on: Vec<usize> = (0..g.copies.len()).filter(|i| g.copies[*i].location_id == id).collect();
                let inside = |i: &&usize| folder.is_some_and(|f| f.is_empty() || crate::planned::same_or_below(&g.copies[**i].rel, f));
                match on.iter().filter(inside).max_by_key(|i| Some(**i) != g.stays).or(on.iter().find(|i| Some(**i) == g.stays)).or(on.first()) {
                    Some(i) => Some(Step::Stay(*i)),
                    None => {
                        let mut from = &g.copies[rule.recommend(&g.copies).unwrap_or(0)];
                        // Under several names, the one the owner let stay goes there.
                        if let Some(i) = g.stays.filter(|_| g.copies.iter().any(|o| !keep::same_name(&o.rel, &from.rel))) {
                            from = &g.copies[i];
                        }
                        if rule.held(from) == Some(id) {
                            None // on its way there already
                        } else {
                            let free = load(c, id, &from.rel)?.is_none()
                                && !twins.contains(&(id.to_string(), crate::twins::key(&from.rel)))
                                && !spoken_for.exists(params![id, from.rel])?
                                && taken.insert(from.rel.to_lowercase());
                            if !free {
                                out.blocked += 1; // another file is there: never touched
                            }
                            free.then(|| Step::Fetch(from.rel.clone()))
                        }
                    }
                }
            }
        };
        steps.extend(step.map(|s| (g, s)));
    }
    out.bytes = steps.iter().filter(|(_, s)| matches!(s, Step::Fetch(_))).map(|(g, _)| g.copies[0].size).sum();
    if let (To::Drive(id, _), true) = (to, out.bytes > 0) {
        let Some(l) = locs.iter().find(|l| l.id == id && l.kind == roles::VAULT) else { bail!("Files are kept on vaults only.") };
        if let Some(free) = l.free_bytes {
            let left = free - incoming(c)?.get(id).copied().unwrap_or(0);
            if out.bytes > left {
                bail!("{} does not have the room: {} needed, {} left.", l.name, crate::format_bytes(out.bytes as u64), crate::format_bytes(left.max(0) as u64));
            }
        }
    }

    let tx = c.unchecked_transaction()?;
    let mut ask: Vec<NewAction> = Vec::new();
    for (g, step) in &steps {
        let asked = clear(&tx, &g.copies)?;
        match step {
            Step::Stay(i) => {
                let k = &g.copies[*i];
                out.files += 1;
                for o in g.copies.iter().enumerate().filter(|(n, _)| n != i).map(|(_, o)| o) {
                    let proof = compare(k, o);
                    if proof == Proof::Different {
                        continue;
                    }
                    if matches!(to, To::Recommended) {
                        keep::forget_pair(&tx, (&k.location_id, parent(&k.rel)), (&o.location_id, parent(&o.rel)))?;
                    } else {
                        choose(&tx, (&k.location_id, &k.rel), o, false)?;
                    }
                    if asked && !planned(&rule, k, o) {
                        ask.push(erase_for(k, o, proof, name(&k.location_id)));
                    }
                }
            }
            Step::Fetch(rel) => {
                let To::Drive(id, _) = to else { continue };
                out.copies += 1;
                // Whatever was planned for this place before starts over.
                tx.execute("DELETE FROM actions WHERE kind = 'copy' AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE", params![id, rel])?;
                // One with another name does not go for the sake of this copy.
                for o in g.copies.iter().filter(|o| keep::same_name(&o.rel, rel)) {
                    choose(&tx, (id, rel), o, true)?;
                }
            }
        }
    }
    db::add_user_actions(&tx, &ask)?;
    tx.commit()?;
    Ok(out)
}

fn choose(c: &Connection, keep: (&str, &str), other: &Copy, fetch: bool) -> Result<()> {
    c.prepare_cached("INSERT OR REPLACE INTO keep_files(keep_location_id, keep_rel, other_location_id, other_rel, fetch) VALUES(?1, ?2, ?3, ?4, ?5)")?
        .execute(params![keep.0, keep.1, other.location_id, other.rel, fetch])?;
    Ok(())
}

/// Forget what was chosen, asked for or refused among these copies. Was
/// there an erase, or a copy that leads to one?
fn clear(c: &Connection, copies: &[Copy]) -> Result<bool> {
    let mut asked = false;
    let mut coming = c.prepare_cached("SELECT keep_location_id, keep_rel FROM keep_files WHERE other_location_id = ?1 AND other_rel = ?2 AND fetch = 1")?;
    let mut copy = c.prepare_cached("DELETE FROM actions WHERE kind = 'copy' AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE AND status <> 'done'")?;
    let mut choice = c.prepare_cached("DELETE FROM keep_files WHERE other_location_id = ?1 AND other_rel = ?2")?;
    let mut erase = c.prepare_cached(
        "DELETE FROM actions WHERE kind = 'delete' AND routine_id IS NULL AND status <> 'done' AND proof IN ('same', 'likely')
         AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE AND source_location_id = ?3 AND source_rel = ?4 COLLATE NOCASE",
    )?;
    for a in copies {
        let to: Vec<(String, String)> = coming.query_map(params![a.location_id, a.rel], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        for (loc, rel) in to {
            copy.execute(params![loc, rel])?;
            asked = true;
        }
        choice.execute(params![a.location_id, a.rel])?;
        for b in copies {
            asked |= erase.execute(params![a.location_id, a.rel, b.location_id, b.rel])? > 0;
        }
    }
    Ok(asked)
}

/// Copies on their way for files the owner now leaves alone are not made, and
/// none of the files that waited for them goes.
pub fn forget_fetches(c: &Connection, there: impl Fn(&str, &str) -> bool) -> Result<()> {
    let rows: Vec<(String, String, String, String)> = c
        .prepare("SELECT keep_location_id, keep_rel, other_location_id, other_rel FROM keep_files WHERE fetch = 1")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (keep, rel, other, other_rel) in &rows {
        if !there(other, other_rel) {
            continue;
        }
        c.execute("DELETE FROM keep_files WHERE fetch = 1 AND keep_location_id = ?1 AND keep_rel = ?2 AND other_location_id = ?3 AND other_rel = ?4", params![keep, rel, other, other_rel])?;
        // Others may still wait for the same copy.
        if !is_fetch(c, keep, rel)? {
            c.execute("DELETE FROM actions WHERE kind = 'copy' AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE AND status NOT IN ('done', 'rejected')", params![keep, rel])?;
        }
    }
    Ok(())
}

/// Both of these stay, whichever the rule would keep; or ask again.
pub fn set_both_files(c: &Connection, a: &Copy, b: &Copy, on: bool) -> Result<()> {
    for (x, y) in [(a, b), (b, a)] {
        c.prepare_cached("DELETE FROM keep_files WHERE keep_location_id = ?1 AND keep_rel = ?2 AND other_location_id = ?3 AND other_rel = ?4 AND fetch <> 1")?
            .execute(params![x.location_id, x.rel, y.location_id, y.rel])?;
    }
    if on {
        c.prepare_cached("INSERT OR REPLACE INTO keep_files(keep_location_id, keep_rel, other_location_id, other_rel, fetch) VALUES(?1, ?2, ?3, ?4, 2)")?
            .execute(params![a.location_id, a.rel, b.location_id, b.rel])?;
    }
    Ok(())
}

/// Choices about files that are gone, or for a drive that is no vault any
/// more, are dropped.
pub fn tidy(c: &Connection) -> Result<()> {
    c.execute(
        "DELETE FROM keep_files WHERE NOT EXISTS (SELECT 1 FROM files f WHERE f.location_id = other_location_id AND f.rel_path = other_rel)
         OR NOT EXISTS (SELECT 1 FROM locations l WHERE l.id = keep_location_id AND l.kind = 'vault')
         OR (fetch <> 1 AND NOT EXISTS (SELECT 1 FROM files f WHERE f.location_id = keep_location_id AND f.rel_path = keep_rel))",
        [],
    )?;
    Ok(())
}

fn waiting(c: &Connection, arrived: bool) -> Result<Vec<(Spot, Vec<Copy>)>> {
    let mut st = c.prepare(&format!(
        "SELECT k.keep_location_id, k.keep_rel, f.location_id, f.rel_path, f.size, f.mtime, f.hash, f.fingerprint
         FROM keep_files k JOIN files f ON f.location_id = k.other_location_id AND f.rel_path = k.other_rel
         WHERE k.fetch = 1 AND {} EXISTS (SELECT 1 FROM files h WHERE h.location_id = k.keep_location_id AND h.rel_path = k.keep_rel)
         ORDER BY k.keep_location_id, k.keep_rel, f.location_id, f.rel_path",
        if arrived { "" } else { "NOT" }
    ))?;
    let mut out: Vec<(Spot, Vec<Copy>)> = Vec::new();
    for row in st.query_map([], |r| Ok(((r.get::<_, String>(0)?, r.get::<_, String>(1)?), Copy { location_id: r.get(2)?, rel: r.get(3)?, size: r.get(4)?, mtime: r.get(5)?, hash: r.get(6)?, ends: r.get(7)? })))? {
        let (at, copy) = row?;
        match out.last_mut() {
            Some((last, list)) if *last == at => list.push(copy),
            _ => out.push((at, vec![copy])),
        }
    }
    Ok(out)
}

/// The copies still to be made, for the planner.
pub fn to_fetch(c: &Connection, rule: &Keep, name: impl Fn(&str) -> String) -> Result<Vec<NewAction>> {
    let mut out = Vec::new();
    for ((loc, rel), copies) in waiting(c, false)? {
        let Some(from) = rule.recommend(&copies).map(|i| &copies[i]) else { continue };
        out.push(NewAction {
            kind: "copy".into(),
            reason: format!("You keep this on {}. Once the new copy is there and checked, the old {} to the trash", name(&loc), if copies.len() == 1 { "one goes" } else { "ones go" }),
            target_location_id: loc,
            target_rel: rel,
            source_location_id: from.location_id.clone(),
            source_rel: from.rel.clone(),
            size: from.size,
            ..Default::default()
        });
    }
    Ok(out)
}

/// New copies that have arrived: the old ones may go now. Where the app made
/// the copy, approving it was approving this too; where the file came some
/// other way, the erase is a new question. Returns the approved erases.
pub fn arrived(c: &Connection) -> Result<Vec<i64>> {
    let list = waiting(c, true)?;
    if list.is_empty() {
        return Ok(Vec::new());
    }
    let rule = Keep::load(c)?;
    let tx = c.unchecked_transaction()?;
    let mut out = Vec::new();
    for ((loc, rel), copies) in list {
        let Some(new) = load(&tx, &loc, &rel)? else { continue };
        let ours: bool = tx
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM actions WHERE kind = 'copy' AND status = 'done' AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE)")?
            .query_row(params![loc, rel], |r| r.get(0))?;
        let name: String = tx.prepare_cached("SELECT name FROM locations WHERE id = ?1")?.query_row(params![loc], |r| r.get(0))?;
        for old in copies {
            let proof = compare(&new, &old);
            if proof == Proof::Different || rule.left(&old) || rule.both(&new, &old) {
                // Another file took the place, or the old one stays after all:
                // the choice falls, nothing goes.
                tx.execute("DELETE FROM keep_files WHERE keep_location_id = ?1 AND keep_rel = ?2 AND other_location_id = ?3 AND other_rel = ?4", params![loc, rel, old.location_id, old.rel])?;
                continue;
            }
            choose(&tx, (&loc, &rel), &old, false)?;
            db::add_user_actions(&tx, &[erase_for(&new, &old, proof, &name)])?;
            if !ours || !rule.same_name(&new, &old) {
                continue;
            }
            let id: i64 = tx
                .prepare_cached("SELECT id FROM actions WHERE kind = 'delete' AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE AND source_location_id = ?3")?
                .query_row(params![old.location_id, old.rel, loc], |r| r.get(0))?;
            if tx.execute("UPDATE actions SET status = 'approved', updated_at = ?2 WHERE id = ?1 AND status = 'pending'", params![id, db::now()])? > 0 {
                out.push(id);
            }
        }
    }
    tx.commit()?;
    Ok(out)
}

/// Is this the place of a new copy the old ones wait for?
pub fn is_fetch(c: &Connection, location_id: &str, rel: &str) -> Result<bool> {
    Ok(c.prepare_cached("SELECT 1 FROM keep_files WHERE fetch = 1 AND keep_location_id = ?1 AND keep_rel = ?2")?.exists(params![location_id, rel])?)
}
