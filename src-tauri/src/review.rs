//! The changes of one drive as folders, for the review: one row per folder
//! pair, rolled up as far as both sides mirror each other, so a folder that
//! sits on two vaults is one decision instead of one per file.

use crate::db;
use crate::library::family;
use crate::models::*;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};

/// As many rows as the planner ever makes: the review must count them all.
const MAX_ROWS: i64 = 50_000;

/// Changes no bulk approval may include: the vault's copy is newer, a
/// different file is in the way, or the erased file is not a copy of the one
/// kept. `set_actions_status_for_vault`
/// applies the same rule in SQL.
pub fn careful(kind: &str, proof: &str) -> bool {
    kind == "conflict" || matches!(proof, "different" | "in_way") || (kind == "delete" && !matches!(proof, "same" | "likely"))
}

fn dirs(rel: &str) -> Vec<&str> {
    let mut parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    parts.pop();
    parts
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// What is left of `rel` below `folder` (which holds it).
fn below(rel: &str, depth: usize) -> String {
    rel.split('/').filter(|p| !p.is_empty()).skip(depth).collect::<Vec<_>>().join("/")
}

/// How many files each folder of a drive holds, everything below included
/// (twins too: a folder that keeps them does not go completely).
fn folder_totals(c: &Connection, location_id: &str) -> Result<HashMap<String, i64>> {
    let mut st = c.prepare("SELECT rel_path FROM files WHERE location_id = ?1 UNION ALL SELECT rel_path FROM twins WHERE location_id = ?1")?;
    let mut out: HashMap<String, i64> = HashMap::new();
    for row in st.query_map(params![location_id], |r| r.get::<_, String>(0))? {
        let rel = row?.replace('\\', "/").to_lowercase();
        for (i, _) in rel.match_indices('/') {
            match out.get_mut(&rel[..i]) {
                Some(n) => *n += 1,
                None => {
                    out.insert(rel[..i].to_string(), 1);
                }
            }
        }
    }
    Ok(out)
}

/// One change with both paths cut into folders.
struct Item {
    a: Action,
    target: String,
    source: String,
    /// The change, its routine and the other drive: never mixed in one row.
    class: String,
    /// Folders the two sides share, counted from the file upwards.
    mirrored: usize,
}

impl Item {
    fn new(a: Action) -> Item {
        let target = a.target_rel.replace('\\', "/");
        let source = a.source_rel.replace('\\', "/");
        let (t, s) = (dirs(&target), dirs(&source));
        // Never up to the root of either side: a drive is not a folder.
        let most = t.len().min(s.len()).saturating_sub(1);
        let mirrored = (0..most).take_while(|i| same_name(t[t.len() - 1 - i], s[s.len() - 1 - i])).count();
        let class = format!("{}|{}|{}|{}", a.kind, careful(&a.kind, &a.proof), a.routine_id.as_deref().unwrap_or(""), a.source_location_id);
        Item { a, target, source, class, mirrored }
    }

    /// The folder pair `up` levels above the file's own folders.
    fn pair(&self, up: usize) -> (String, String) {
        let cut = |rel: &str| {
            let d = dirs(rel);
            d[..d.len() - up.min(d.len())].join("/")
        };
        (cut(&self.target), cut(&self.source))
    }

    fn key(&self, up: usize) -> String {
        let (t, s) = self.pair(up);
        format!("{}|{}|{}", self.class, t.to_lowercase(), s.to_lowercase())
    }
}

pub fn folders(c: &Connection, location_id: &str, status: Option<&str>) -> Result<Vec<ReviewFolder>> {
    let items: Vec<Item> = db::list_actions(c, status, Some(location_id), MAX_ROWS)?.into_iter().map(Item::new).collect();
    let mut totals: HashMap<String, HashMap<String, i64>> = HashMap::new();
    if items.iter().any(|i| i.a.kind == "delete") {
        let mut drives: HashSet<&str> = HashSet::from([location_id]);
        drives.extend(items.iter().filter(|i| i.a.kind == "delete").map(|i| i.a.source_location_id.as_str()));
        for d in drives {
            totals.insert(d.to_string(), folder_totals(c, d)?);
        }
    }
    let total = |drive: &str, folder: &str| totals.get(drive).and_then(|t| t.get(&folder.to_lowercase())).copied().unwrap_or(0);

    // How many changes fall under every folder pair, at every level.
    let mut under: HashMap<String, i64> = HashMap::new();
    for i in &items {
        for up in 0..=i.mirrored {
            *under.entry(i.key(up)).or_default() += 1;
        }
    }
    let whole = |i: &Item, up: usize| {
        let (t, _) = i.pair(up);
        i.a.kind == "delete" && !t.is_empty() && under.get(&i.key(up)).copied().unwrap_or(0) == total(location_id, &t)
    };

    // A folder that goes completely is a row of its own, as high up as that
    // holds; the rest is gathered where the two sides stop mirroring.
    let mut rows: HashMap<String, (bool, usize, Vec<&Item>)> = HashMap::new();
    for i in &items {
        let is_whole = whole(i, 0);
        let up = if is_whole { (0..=i.mirrored).take_while(|u| whole(i, *u)).last().unwrap_or(0) } else { i.mirrored };
        let depth = dirs(&i.target).len() - up;
        rows.entry(format!("{is_whole}|{}", i.key(up))).or_insert_with(|| (is_whole, depth, Vec::new())).2.push(i);
    }

    let mut out: Vec<ReviewFolder> = Vec::with_capacity(rows.len());
    for (key, (is_whole, mut depth, list)) in rows {
        let first = list[0];
        let up = |depth: usize| dirs(&first.target).len() - depth;
        if !is_whole {
            // Name the deepest folder that still holds every file of the row.
            let head = dirs(&first.target);
            let mut common = head.len();
            for i in &list {
                common = common.min(dirs(&i.target).iter().zip(&head).take_while(|(a, b)| same_name(a, b)).count());
            }
            depth = depth.max(common);
        }
        let (folder, other_folder) = first.pair(up(depth));
        let other_depth = dirs(&other_folder).len() + usize::from(!other_folder.is_empty());
        let common_reason = list.iter().all(|i| i.a.reason == first.a.reason);
        let plain_copy = |a: &Action| a.kind == "delete" && !careful(&a.kind, &a.proof);
        let files: Vec<ReviewFile> = list
            .iter()
            .map(|i| {
                let name = below(&i.target, depth);
                let other = below(&i.source, other_depth);
                ReviewFile {
                    id: i.a.id,
                    family: family(&name).to_string(),
                    other: (!same_name(&name, &other)).then_some(other),
                    name,
                    size: i.a.size,
                    status: i.a.status.clone(),
                    note: i.a.note.clone(),
                    fault: i.a.fault.clone(),
                    reason: (!common_reason && !plain_copy(&i.a)).then(|| i.a.reason.clone()),
                    updated_at: i.a.updated_at.clone(),
                }
            })
            .collect();
        let count = files.len() as i64;
        let same = is_whole && files.iter().all(|f| f.other.is_none()) && total(&first.a.source_location_id, &other_folder) == count;
        out.push(ReviewFolder {
            key,
            kind: first.a.kind.clone(),
            careful: careful(&first.a.kind, &first.a.proof),
            proof: if list.iter().any(|i| i.a.proof == "likely") { "likely".into() } else { first.a.proof.clone() },
            routine_id: first.a.routine_id.clone(),
            folder_files: if first.a.kind == "delete" && !folder.is_empty() { total(location_id, &folder) } else { 0 },
            folder,
            other_location_id: first.a.source_location_id.clone(),
            other_name: first.a.source_name.clone().unwrap_or_default(),
            other_folder,
            whole: is_whole,
            same,
            reason: if common_reason && !plain_copy(&first.a) { first.a.reason.clone() } else { String::new() },
            bytes: files.iter().map(|f| f.size).sum(),
            files,
        });
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.key.cmp(&b.key)));
    Ok(out)
}

/// Keep the copy that was to be erased and erase the one that was to stay:
/// the opposite change is added, approved, on the other drive, and this one
/// is rejected, which also stops the planner from proposing it again. Only
/// for true copies; the erase itself still compares both files in full.
/// Returns how many were turned around.
pub fn swap(c: &Connection, ids: &[i64], locs: &[Location]) -> Result<usize> {
    let mut wanted: Vec<Action> = Vec::new();
    let mut turned: Vec<NewAction> = Vec::new();
    for id in ids {
        let Some(a) = db::get_action(c, *id)? else { continue };
        let itself = a.source_location_id == a.target_location_id && same_name(&a.source_rel, &a.target_rel);
        if a.kind != "delete" || a.status == "done" || a.source_location_id.is_empty() || itself || careful(&a.kind, &a.proof) {
            continue;
        }
        let Some(kept) = locs.iter().find(|l| l.id == a.target_location_id) else { continue };
        turned.push(NewAction {
            kind: "delete".into(),
            target_location_id: a.source_location_id.clone(),
            target_rel: a.source_rel.clone(),
            source_location_id: a.target_location_id.clone(),
            source_rel: a.target_rel.clone(),
            size: a.size,
            reason: format!("Same content as {}: {} (the copy you chose to keep)", kept.name, a.target_rel),
            proof: a.proof.clone(),
            ..Default::default()
        });
        wanted.push(a);
    }
    c.execute_batch("BEGIN")?;
    let done = (|| -> Result<()> {
        // Rejected first: adding an erase withdraws an open opposite one.
        db::mark_actions(c, &wanted.iter().map(|a| a.id).collect::<Vec<_>>(), "rejected")?;
        db::add_user_actions(c, &turned)?;
        let mut approve = c.prepare(
            "UPDATE actions SET status = 'approved', note = NULL, seen_stamp = 'user', updated_at = ?1
             WHERE kind = 'delete' AND target_location_id = ?2 AND target_rel = ?3 AND source_location_id = ?4",
        )?;
        for t in &turned {
            approve.execute(params![db::now(), t.target_location_id, t.target_rel, t.source_location_id])?;
        }
        Ok(())
    })();
    match done {
        Ok(()) => c.execute_batch("COMMIT")?,
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            return Err(e);
        }
    }
    Ok(wanted.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(tag: &str) -> (db::Db, Vec<Location>) {
        let dir = std::env::temp_dir().join(format!("vault-backup-review-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = db::Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        let locs: Vec<Location> = [("a", "vault"), ("b", "vault"), ("phone", "device")]
            .iter()
            .map(|(id, kind)| Location { id: id.to_string(), name: id.to_uppercase(), kind: kind.to_string(), root_path: format!("X:\\{id}"), online: true, last_seen: Some(db::now()), created_at: db::now(), ..Default::default() })
            .collect();
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        (db, locs)
    }

    fn file(c: &Connection, loc: &str, rel: &str, size: i64, hash: Option<&str>) {
        db::upsert_file(c, loc, rel, size, 1_700_000_000, hash, "now").unwrap();
    }

    fn dup(rel: &str, keep: &str, size: i64) -> NewAction {
        NewAction { kind: "delete".into(), target_location_id: "a".into(), target_rel: rel.into(), source_location_id: "b".into(), source_rel: keep.into(), size, reason: format!("Same content as B: {keep}"), proof: "same".into(), ..Default::default() }
    }

    #[test]
    fn an_identical_folder_is_one_row_with_its_subfolders() {
        let (db, _) = setup("same");
        let c = db.conn().unwrap();
        let mut plan = Vec::new();
        for (name, size) in [("one.jpg", 10), ("two.jpg", 20), ("raw/one.cr2", 300)] {
            file(&c, "a", &format!("Back up/old/Trip/{name}"), size, None);
            file(&c, "b", &format!("Pictures/Trip/{name}"), size, None);
            plan.push(dup(&format!("Back up/old/Trip/{name}"), &format!("Pictures/Trip/{name}"), size));
        }
        // Beside it, a folder of which only two files are also on B.
        for name in ["x.txt", "y.txt", "mine.txt"] {
            file(&c, "a", &format!("Back up/old/Notes/deep/{name}"), 5, None);
        }
        for name in ["x.txt", "y.txt"] {
            file(&c, "b", &format!("Else/{name}"), 5, None);
            plan.push(dup(&format!("Back up/old/Notes/deep/{name}"), &format!("Else/{name}"), 5));
        }
        db::replace_pending_actions(&c, &plan).unwrap();
        let rows = folders(&c, "a", Some("pending")).unwrap();
        assert_eq!(rows.len(), 2, "{rows:#?}");
        let trip = &rows[0];
        assert_eq!((trip.folder.as_str(), trip.other_folder.as_str()), ("Back up/old/Trip", "Pictures/Trip"));
        assert!(trip.whole && trip.same && !trip.careful);
        assert_eq!((trip.files.len(), trip.bytes, trip.folder_files), (3, 330, 3));
        assert!(trip.files.iter().any(|f| f.name == "raw/one.cr2" && f.other.is_none()));
        let notes = &rows[1];
        assert_eq!((notes.folder.as_str(), notes.other_folder.as_str()), ("Back up/old/Notes/deep", "Else"));
        assert!(!notes.whole && !notes.same);
        assert_eq!((notes.files.len(), notes.folder_files), (2, 3));

        // One more file on B: everything on A still goes, but the two
        // folders are no longer the same.
        file(&c, "b", "Pictures/Trip/extra.jpg", 1, None);
        let trip = folders(&c, "a", Some("pending")).unwrap().remove(0);
        assert!(trip.whole && !trip.same);
        // One more on A: not the whole folder any more, except for "raw".
        file(&c, "a", "Back up/old/Trip/new.jpg", 1, None);
        let rows = folders(&c, "a", Some("pending")).unwrap();
        assert!(rows.iter().any(|r| r.folder == "Back up/old/Trip/raw" && r.whole));
        assert!(rows.iter().any(|r| r.folder == "Back up/old/Trip" && !r.whole && r.files.len() == 2));
        // Every change is in exactly one row.
        assert_eq!(rows.iter().map(|r| r.files.len()).sum::<usize>(), plan.len());
    }

    /// Counts only, on a copy of a real catalog: VB_CATALOG_DIR=<folder>
    /// cargo test real_review -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_review() {
        let Ok(dir) = std::env::var("VB_CATALOG_DIR") else { return };
        let db = db::Db::open(std::path::Path::new(&dir)).unwrap();
        let c = db.conn().unwrap();
        for l in db::list_locations(&c).unwrap() {
            let t = std::time::Instant::now();
            let rows = folders(&c, &l.id, Some("pending")).unwrap();
            let took = t.elapsed();
            let files: usize = rows.iter().map(|r| r.files.len()).sum();
            assert_eq!(files, db::list_actions(&c, Some("pending"), Some(&l.id), MAX_ROWS).unwrap().len());
            let small = rows.iter().filter(|r| !r.careful && r.bytes < 1 << 20).count();
            println!("{files} files, {} rows ({} whole, {} identical, {small} under 1 MB), {took:?}", rows.len(), rows.iter().filter(|r| r.whole).count(), rows.iter().filter(|r| r.same).count());
        }
    }

    #[test]
    fn copies_gather_and_careful_changes_stand_apart() {
        let (db, _) = setup("mix");
        let c = db.conn().unwrap();
        let new = |kind: &str, rel: &str, reason: &str| NewAction { kind: kind.into(), target_location_id: "a".into(), target_rel: rel.into(), source_location_id: "phone".into(), source_rel: rel.into(), size: 1, reason: reason.into(), ..Default::default() };
        let mut older = dup("Pictures/2026/b.jpg", "Pictures/2026/b.jpg", 1);
        older.proof = "different".into();
        let mut dup_root = dup("loose.txt", "loose.txt", 1);
        dup_root.reason = "Identical copy also on B".into();
        file(&c, "a", "loose.txt", 1, None);
        db::replace_pending_actions(&c, &[
            new("copy", "Pictures/2026/01/a.jpg", "Not on a vault yet"),
            new("copy", "Pictures/2026/02/b.jpg", "Not on a vault yet"),
            new("conflict", "Pictures/2026/02/c.jpg", "newer"),
            older,
            dup_root,
        ]).unwrap();
        let rows = folders(&c, "a", None).unwrap();
        assert_eq!(rows.len(), 4, "{rows:#?}");
        let copy = rows.iter().find(|r| r.kind == "copy").unwrap();
        assert_eq!((copy.folder.as_str(), copy.files.len(), copy.careful), ("Pictures/2026", 2, false));
        assert_eq!(copy.reason, "Not on a vault yet");
        assert!(rows.iter().find(|r| r.kind == "conflict").unwrap().careful);
        assert!(rows.iter().any(|r| r.kind == "delete" && r.careful && !r.whole));
        let loose = rows.iter().find(|r| r.kind == "delete" && !r.careful).unwrap();
        assert_eq!((loose.folder.as_str(), loose.whole, loose.files[0].name.as_str()), ("", false, "loose.txt"));

        // "Approve all" takes the copies and the true duplicates only.
        assert_eq!(db::set_actions_status_for_vault(&c, "a", "pending", "approved").unwrap(), 3);
        let left = folders(&c, "a", Some("pending")).unwrap();
        assert!(left.len() == 2 && left.iter().all(|r| r.careful));
    }

    #[test]
    fn swapping_keeps_the_other_copy_and_survives_a_new_plan() {
        let (db, locs) = setup("swap");
        let c = db.conn().unwrap();
        file(&c, "a", "Pictures/x.jpg", 9, Some("H"));
        file(&c, "b", "Old/x.jpg", 9, Some("H"));
        crate::plan::rebuild_with(&db, locs.clone()).unwrap();
        let before = db::list_actions(&c, None, None, 10).unwrap();
        assert_eq!(before.len(), 1);
        let (target, keeper) = (before[0].target_location_id.clone(), before[0].source_location_id.clone());
        assert_eq!(swap(&c, &[before[0].id], &locs).unwrap(), 1);
        for _ in 0..2 {
            let all = db::list_actions(&c, None, None, 10).unwrap();
            assert_eq!(all.len(), 2, "{all:#?}");
            let now = all.iter().find(|a| a.status == "approved").unwrap();
            assert_eq!((&now.target_location_id, &now.source_location_id), (&keeper, &target));
            assert_eq!(all.iter().find(|a| a.status == "rejected").unwrap().target_location_id, target);
            crate::plan::rebuild_with(&db, locs.clone()).unwrap();
        }
        // Older versions are not copies: nothing to turn around.
        let mut older = dup("Pictures/v.txt", "Pictures/v.txt", 1);
        older.proof = "different".into();
        db::add_user_actions(&c, &[older]).unwrap();
        let id = db::list_actions(&c, Some("pending"), None, 10).unwrap()[0].id;
        assert_eq!(swap(&c, &[id], &locs).unwrap(), 0);
    }
}
