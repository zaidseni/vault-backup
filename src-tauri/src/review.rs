//! The changes on all drives as folders, for the review: one row per folder
//! with every place it is in, rolled up as far as the places mirror each
//! other. A folder that sits on two vaults is one decision, and the row is
//! the same whichever of them is to keep it.

use crate::db;
use crate::library::family;
use crate::models::*;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};

/// As many rows as the planner ever makes: the review must count them all.
const MAX_ROWS: i64 = 300_000;

/// Changes no bulk approval may include: the vault's copy is newer, a
/// different file is in the way, or the erased file is not a copy of the one
/// kept. `set_actions_status_for_vault`
/// applies the same rule in SQL.
pub fn careful(kind: &str, proof: &str) -> bool {
    kind == "conflict" || matches!(proof, "different" | "in_way") || (kind == "delete" && !matches!(proof, "same" | "likely"))
}

/// Duplicates under different names.
const RENAMED: &str = "duplicate|names";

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

/// One file of the list, with every place it is in (or comes from, or goes
/// to), all cut into folders.
struct Item {
    /// The change, or the first of them: a duplicate on three drives takes
    /// two erases, and they are one decision.
    a: Action,
    more: Vec<i64>,
    /// (drive, path). Of duplicates every copy, in the order of the drives'
    /// names, whichever is to stay; else the target, then the other side.
    paths: Vec<(String, String)>,
    duplicate: bool,
    /// By place in `paths`; none when all stay for now.
    stays: Option<usize>,
    recommended: Option<usize>,
    /// The place that has no copy yet.
    coming: Option<usize>,
    /// Never mixed in one row: the change, its routine, the drives.
    class: String,
    /// Folders all places share, counted from the file upwards.
    mirrored: usize,
}

impl Item {
    fn new(a: Action) -> Item {
        let mut paths = vec![(a.target_location_id.clone(), a.target_rel.replace('\\', "/"))];
        if !a.source_location_id.is_empty() {
            paths.push((a.source_location_id.clone(), a.source_rel.replace('\\', "/")));
        }
        let class = format!("{}|{}|{}", a.kind, careful(&a.kind, &a.proof), a.routine_id.as_deref().unwrap_or(""));
        Item { a, more: Vec::new(), paths, duplicate: false, stays: None, recommended: None, coming: None, class, mirrored: 0 }.measured()
    }

    /// Every erase asked for the sake of one file, as one.
    fn duplicate(mut list: Vec<Action>, names: &HashMap<String, String>, was: &crate::names::Was) -> Item {
        list.sort_by_key(|a| a.id);
        let a = list[0].clone();
        // With another name it takes its own click.
        let class = if list.iter().all(|a| was.same_name(&a.source_location_id, &a.source_rel, &a.target_rel)) { "duplicate" } else { RENAMED }.to_string();
        let keeper = (a.source_location_id.clone(), a.source_rel.replace('\\', "/"));
        let mut paths: Vec<(String, String)> = list.iter().map(|a| (a.target_location_id.clone(), a.target_rel.replace('\\', "/"))).chain([keeper.clone()]).collect();
        order(&mut paths, names);
        let stays = paths.iter().position(|p| *p == keeper);
        Item { more: list[1..].iter().map(|a| a.id).collect(), a, paths, duplicate: true, stays, recommended: None, coming: None, class, mirrored: 0 }.measured()
    }

    /// Duplicates that wait for a copy on the drive chosen for them.
    fn fetch(a: Action, copies: Vec<(String, String)>, names: &HashMap<String, String>) -> Item {
        let new = (a.target_location_id.clone(), a.target_rel.replace('\\', "/"));
        let mut paths = copies;
        paths.push(new.clone());
        order(&mut paths, names);
        let at = paths.iter().position(|p| *p == new);
        Item { a, more: Vec::new(), paths, duplicate: true, stays: at, recommended: None, coming: at, class: "duplicate".into(), mirrored: 0 }.measured()
    }

    fn measured(mut self) -> Item {
        let cut: Vec<Vec<&str>> = self.paths.iter().map(|(_, r)| dirs(r)).collect();
        // Never up to the root of any side: a drive is not a folder.
        let most = cut.iter().map(|d| d.len()).min().unwrap_or(0).saturating_sub(1);
        let level = |d: &Vec<&str>, i: usize| d[d.len() - 1 - i].to_lowercase();
        let mirrored = (0..most).take_while(|i| cut.iter().all(|d| level(d, *i) == level(&cut[0], *i))).count();
        self.mirrored = mirrored;
        self
    }

    /// The folders `up` levels above the file's own, one per place.
    fn folders(&self, up: usize) -> Vec<String> {
        self.paths
            .iter()
            .map(|(_, rel)| {
                let d = dirs(rel);
                d[..d.len() - up.min(d.len())].join("/")
            })
            .collect()
    }

    fn key(&self, up: usize) -> String {
        let mut k = self.class.clone();
        for ((loc, _), folder) in self.paths.iter().zip(self.folders(up)) {
            k.push('|');
            k.push_str(loc);
            k.push('|');
            k.push_str(&folder.to_lowercase());
        }
        k
    }

    /// Can a folder go completely here?
    fn may_go(&self, at: usize) -> bool {
        if self.duplicate { self.coming != Some(at) } else { at == 0 && self.a.kind == "delete" }
    }
}

fn order(paths: &mut [(String, String)], names: &HashMap<String, String>) {
    paths.sort_by_cached_key(|(loc, rel)| (names.get(loc).map(|n| n.to_lowercase()), loc.clone(), rel.to_lowercase()));
}

fn items(c: &Connection, status: Option<&str>, names: &HashMap<String, String>) -> Result<Vec<Item>> {
    let mut out: Vec<Item> = Vec::new();
    let mut groups: HashMap<(String, String, String), Vec<Action>> = HashMap::new();
    let mut coming = c.prepare("SELECT other_location_id, other_rel FROM keep_files WHERE fetch = 1 AND keep_location_id = ?1 AND keep_rel = ?2")?;
    for a in db::list_actions(c, status, None, MAX_ROWS)? {
        if crate::keep_on::is_duplicate(&a) {
            groups.entry((a.source_location_id.clone(), a.source_rel.to_lowercase(), a.status.clone())).or_default().push(a);
            continue;
        }
        if a.kind == "copy" {
            let copies: Vec<(String, String)> = coming.query_map(params![a.target_location_id, a.target_rel], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            if !copies.is_empty() {
                out.push(Item::fetch(a, copies, names));
                continue;
            }
        }
        out.push(Item::new(a));
    }
    let rule = crate::keep::Keep::load(c)?;
    out.extend(groups.into_values().map(|l| Item::duplicate(l, names, &rule.was)));
    for i in out.iter_mut().filter(|i| i.duplicate) {
        let mut at = Vec::new();
        let mut copies = Vec::new();
        for (n, (loc, rel)) in i.paths.iter().enumerate().filter(|(n, _)| i.coming != Some(*n)) {
            if let Some(f) = crate::keep_on::load(c, loc, rel)? {
                at.push(n);
                copies.push(f);
            }
        }
        if copies.len() > 1 {
            i.recommended = rule.recommend(&copies).map(|r| at[r]);
        }
    }
    Ok(out)
}

/// The place all of them name, or -1.
fn common(mut of: impl Iterator<Item = Option<usize>>) -> i64 {
    let Some(Some(first)) = of.next() else { return -1 };
    if of.all(|x| x == Some(first)) { first as i64 } else { -1 }
}

/// What waits (or whatever has this status), on every drive, as folders.
pub fn folders(c: &Connection, status: Option<&str>) -> Result<Vec<ReviewFolder>> {
    let names: HashMap<String, String> = c.prepare("SELECT id, name FROM locations")?.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let items = items(c, status, &names)?;
    let mut totals: HashMap<String, HashMap<String, i64>> = HashMap::new();
    let drives: HashSet<&str> = items.iter().filter(|i| i.duplicate || i.a.kind == "delete").flat_map(|i| i.paths.iter().map(|p| p.0.as_str())).collect();
    for d in drives {
        totals.insert(d.to_string(), folder_totals(c, d)?);
    }
    let total = |drive: &str, folder: &str| totals.get(drive).and_then(|t| t.get(&folder.to_lowercase())).copied().unwrap_or(0);

    // How many changes fall under every set of folders, at every level.
    let mut under: HashMap<String, i64> = HashMap::new();
    for i in &items {
        for up in 0..=i.mirrored {
            *under.entry(i.key(up)).or_default() += 1;
        }
    }
    let whole = |i: &Item, up: usize| {
        let n = under.get(&i.key(up)).copied().unwrap_or(0);
        i.folders(up).iter().enumerate().any(|(at, f)| i.may_go(at) && !f.is_empty() && n == total(&i.paths[at].0, f))
    };

    // A folder that is here in full is a row of its own, as high up as that
    // holds; the rest is gathered where the places stop mirroring.
    let mut rows: HashMap<String, (bool, usize, Vec<&Item>)> = HashMap::new();
    for i in &items {
        let is_whole = whole(i, 0);
        let up = if is_whole { (0..=i.mirrored).take_while(|u| whole(i, *u)).last().unwrap_or(0) } else { i.mirrored };
        let depth = dirs(&i.paths[0].1).len() - up;
        rows.entry(format!("{is_whole}|{}", i.key(up))).or_insert_with(|| (is_whole, depth, Vec::new())).2.push(i);
    }

    let mut out: Vec<ReviewFolder> = Vec::with_capacity(rows.len());
    for (key, (is_whole, mut depth, list)) in rows {
        let first = list[0];
        let head = dirs(&first.paths[0].1);
        // Name the deepest folder that still holds every file of the row.
        let mut same = head.len();
        for i in &list {
            same = same.min(dirs(&i.paths[0].1).iter().zip(&head).take_while(|(a, b)| same_name(a, b)).count());
        }
        depth = depth.max(same);
        let folders = first.folders(head.len() - depth);
        let depths: Vec<usize> = folders.iter().map(|f| dirs(f).len() + usize::from(!f.is_empty())).collect();
        let common_reason = list.iter().all(|i| i.a.reason == first.a.reason);
        let files: Vec<ReviewFile> = list
            .iter()
            .map(|i| {
                let all: Vec<String> = i.paths.iter().zip(&depths).map(|((_, rel), d)| below(rel, *d)).collect();
                ReviewFile {
                    id: i.a.id,
                    more: i.more.clone(),
                    family: family(&all[0]).to_string(),
                    name: all[0].clone(),
                    names: if all.iter().all(|n| same_name(n, &all[0])) { Vec::new() } else { all },
                    size: i.a.size,
                    status: i.a.status.clone(),
                    note: i.a.note.clone(),
                    fault: i.a.fault.clone(),
                    reason: (!common_reason && !i.duplicate).then(|| i.a.reason.clone()),
                    updated_at: i.a.updated_at.clone(),
                    stays: common([i.stays].into_iter()),
                }
            })
            .collect();
        let count = files.len() as i64;
        let places: Vec<ReviewPlace> = first
            .paths
            .iter()
            .zip(folders)
            .enumerate()
            .map(|(n, ((loc, _), folder))| {
                let coming = list.iter().all(|i| i.coming == Some(n));
                ReviewPlace { location_id: loc.clone(), name: names.get(loc).cloned().unwrap_or_default(), files: if folder.is_empty() || coming { 0 } else { total(loc, &folder) }, folder, coming }
            })
            .collect();
        out.push(ReviewFolder {
            key,
            kind: if first.duplicate { "duplicate".into() } else { first.a.kind.clone() },
            careful: if first.duplicate { first.class == RENAMED } else { careful(&first.a.kind, &first.a.proof) },
            proof: if list.iter().any(|i| i.a.proof == "likely") { "likely".into() } else { first.a.proof.clone() },
            routine_id: first.a.routine_id.clone(),
            whole: is_whole,
            same: is_whole && files.iter().all(|f| f.names.is_empty()) && places.iter().all(|p| p.coming || p.files == count),
            reason: if common_reason && !first.duplicate { first.a.reason.clone() } else { String::new() },
            bytes: files.iter().map(|f| f.size).sum(),
            stays: common(list.iter().map(|i| i.stays)),
            recommended: common(list.iter().map(|i| i.recommended)),
            places,
            files,
        });
    }
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.key.cmp(&b.key)));
    Ok(out)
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
        let rows = folders(&c, Some("pending")).unwrap();
        assert_eq!(rows.len(), 2, "{rows:#?}");
        let trip = &rows[0];
        assert_eq!((trip.places[0].folder.as_str(), trip.places[1].folder.as_str()), ("Back up/old/Trip", "Pictures/Trip"));
        assert!(trip.whole && trip.same && !trip.careful);
        assert_eq!((trip.files.len(), trip.bytes, trip.places[0].files), (3, 330, 3));
        assert!(trip.files.iter().any(|f| f.name == "raw/one.cr2" && f.names.is_empty()));
        let notes = &rows[1];
        assert_eq!((notes.places[0].folder.as_str(), notes.places[1].folder.as_str()), ("Back up/old/Notes/deep", "Else"));
        assert!(notes.whole && !notes.same, "B has nothing else in there");
        assert_eq!((notes.files.len(), notes.places[0].files), (2, 3));

        // One more file on B: everything on A still goes, but the two
        // folders are no longer the same.
        file(&c, "b", "Pictures/Trip/extra.jpg", 1, None);
        let trip = folders(&c, Some("pending")).unwrap().remove(0);
        assert!(trip.whole && !trip.same);
        // One more on A: not the whole folder any more, except for "raw".
        file(&c, "a", "Back up/old/Trip/new.jpg", 1, None);
        let rows = folders(&c, Some("pending")).unwrap();
        assert!(rows.iter().any(|r| r.places[0].folder == "Back up/old/Trip/raw" && r.whole));
        assert!(rows.iter().any(|r| r.places[0].folder == "Back up/old/Trip" && !r.whole && r.files.len() == 2));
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
        let t = std::time::Instant::now();
        crate::plan::rebuild_with(&db, db::list_locations(&c).unwrap()).unwrap();
        println!("plan in {:?}", t.elapsed());
        let t = std::time::Instant::now();
        let rows = folders(&c, Some("pending")).unwrap();
        let took = t.elapsed();
        let files: usize = rows.iter().map(|r| r.files.len()).sum();
        let changes: usize = rows.iter().flat_map(|r| &r.files).map(|f| 1 + f.more.len()).sum();
        assert_eq!(changes, db::list_actions(&c, Some("pending"), None, MAX_ROWS).unwrap().len());
        let small = rows.iter().filter(|r| !r.careful && r.bytes < 1 << 20).count();
        println!("{files} files, {changes} changes, {} rows ({} whole, {} identical, {} mixed, {small} under 1 MB), {took:?}", rows.len(), rows.iter().filter(|r| r.whole).count(), rows.iter().filter(|r| r.same).count(), rows.iter().filter(|r| r.stays < 0).count());
        let mut by: HashMap<(String, String), (usize, i64)> = HashMap::new();
        for r in rows.iter().filter(|r| r.kind == "duplicate" && r.stays >= 0) {
            let stays = &r.places[r.stays as usize];
            for p in r.places.iter().filter(|p| p.location_id != stays.location_id) {
                let e = by.entry((stays.location_id.clone(), p.location_id.clone())).or_default();
                *e = (e.0 + r.files.len(), e.1 + r.bytes);
            }
        }
        for ((k, o), (n, b)) in by {
            println!("keep {} over {}: {n} files, {}", &k[..4], &o[..4], crate::format_bytes(b as u64));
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
        let rows = folders(&c, None).unwrap();
        assert_eq!(rows.len(), 4, "{rows:#?}");
        let copy = rows.iter().find(|r| r.kind == "copy").unwrap();
        assert_eq!((copy.places[0].folder.as_str(), copy.files.len(), copy.careful), ("Pictures/2026", 2, false));
        assert_eq!(copy.reason, "Not on a vault yet");
        assert!(rows.iter().find(|r| r.kind == "conflict").unwrap().careful);
        assert!(rows.iter().any(|r| r.kind == "delete" && r.careful && !r.whole));
        let loose = rows.iter().find(|r| r.kind == "duplicate" && !r.careful).unwrap();
        assert_eq!((loose.places[0].folder.as_str(), loose.whole, loose.files[0].name.as_str()), ("", false, "loose.txt"));

        // "Approve all" takes the copies and the true duplicates only.
        assert_eq!(db::set_actions_status_for_vault(&c, "a", "pending", "approved").unwrap(), 3);
        let left = folders(&c, Some("pending")).unwrap();
        assert!(left.len() == 2 && left.iter().all(|r| r.careful));
    }

    /// The row stays where it is, whichever drive is to keep the files.
    #[test]
    fn choosing_the_other_drive_turns_the_erase_around_and_survives_a_new_plan() {
        use crate::keep_on::{groups_of, keep_on, To};
        let (db, locs) = setup("turn");
        let c = db.conn().unwrap();
        for n in 1..4 {
            file(&c, "a", &format!("Pictures/Trip/{n}.jpg"), 9, Some(&format!("H{n}")));
            file(&c, "b", &format!("Old/Trip/{n}.jpg"), 9, Some(&format!("H{n}")));
        }
        file(&c, "a", "Pictures/Trip/more.jpg", 9, None);
        let plan = || crate::plan::rebuild_with(&db, locs.clone()).unwrap();
        let row = |status| folders(&c, Some(status)).unwrap().remove(0);
        plan();
        let before = row("pending");
        assert_eq!(before.places.iter().map(|p| (p.name.as_str(), p.folder.as_str(), p.files)).collect::<Vec<_>>(), [("A", "Pictures/Trip", 4), ("B", "Old/Trip", 3)]);
        assert_eq!((before.kind.as_str(), before.stays, before.recommended, before.whole, before.same), ("duplicate", 0, 0, true, false), "the fuller folder; B's would go completely");
        let ids = |f: &ReviewFolder| f.files.iter().map(|f| f.id).collect::<Vec<_>>();
        db::set_actions_status(&c, &ids(&before), "approved").unwrap();
        let done = keep_on(&c, &locs, &groups_of(&c, &ids(&before)).unwrap(), To::Drive("b", None)).unwrap();
        assert_eq!((done.files, done.copies, done.blocked), (3, 0, 0));
        for _ in 0..2 {
            plan();
            assert!(folders(&c, Some("approved")).unwrap().is_empty(), "the approval was for the opposite");
            let now = row("pending");
            assert_eq!((now.key.as_str(), now.stays, now.recommended), (before.key.as_str(), 1, 0));
            assert!(db::list_actions(&c, None, None, 10).unwrap().iter().all(|a| a.target_location_id == "a" && a.source_location_id == "b"));
        }
        // One file of the row the other way: the row says they differ.
        let one = row("pending").files[0].id;
        keep_on(&c, &locs, &groups_of(&c, &[one]).unwrap(), To::Recommended).unwrap();
        plan();
        let mixed = row("pending");
        assert_eq!((mixed.files.len(), mixed.stays, mixed.files.iter().filter(|f| f.stays == 0).count()), (3, -1, 1));

        // Refused, then chosen after all.
        db::set_actions_status(&c, &ids(&mixed), "rejected").unwrap();
        plan();
        assert_eq!(row("rejected").files.len(), 3);
        keep_on(&c, &locs, &groups_of(&c, &ids(&mixed)).unwrap(), To::Drive("a", None)).unwrap();
        plan();
        assert!(folders(&c, Some("rejected")).unwrap().is_empty());
        assert_eq!((row("pending").files.len(), row("pending").stays), (3, 0));
        // Older versions are not copies: no choice of drive for them.
        let mut older = dup("Pictures/v.txt", "Pictures/v.txt", 1);
        older.proof = "different".into();
        db::add_user_actions(&c, &[older]).unwrap();
        let id = db::list_actions(&c, None, None, 10).unwrap().iter().find(|a| a.proof == "different").unwrap().id;
        assert!(groups_of(&c, &[id]).unwrap().is_empty());
    }

    /// Two folders of one drive: the choice is the folder.
    #[test]
    fn inside_one_drive_the_other_folder_can_be_kept() {
        use crate::keep_on::{groups_of, keep_on, To};
        let (db, locs) = setup("inside");
        let c = db.conn().unwrap();
        file(&c, "a", "Music/x.mp3", 9, Some("H"));
        file(&c, "a", "Old/x.mp3", 9, Some("H"));
        let erase = NewAction { source_location_id: "a".into(), ..dup("Old/x.mp3", "Music/x.mp3", 9) };
        db::add_user_actions(&c, &[erase]).unwrap();
        for folder in ["Old", "Music", "Old"] {
            let row = folders(&c, Some("pending")).unwrap().remove(0);
            assert_eq!((row.places.len(), row.places[0].folder.as_str()), (2, "Music"));
            keep_on(&c, &locs, &groups_of(&c, &[row.files[0].id]).unwrap(), To::Drive("a", Some(folder))).unwrap();
            crate::plan::rebuild_with(&db, locs.clone()).unwrap();
            let all = db::list_actions(&c, None, None, 10).unwrap();
            assert_eq!((all.len(), all[0].source_rel.as_str()), (1, format!("{folder}/x.mp3").as_str()));
        }
    }
}
