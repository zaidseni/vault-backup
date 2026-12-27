//! What an independent review of the erase paths asked for: each test states
//! what must hold when files are cleaned up, undone, kept twice or left alone.
use crate::apply::apply_only;
use crate::engine::EngineOptions;
use crate::models::*;
use crate::offline_tests::{Bench, T};
use crate::scan::{NoSink, ScanMode};
use crate::{db, keep, library, locations, plan, undo};
use std::fs;
use std::path::Path;
use std::sync::Arc;

fn within() -> DedupOptions { DedupOptions { scope: "within".into(), ..Default::default() } }
fn vaults() -> DedupOptions { DedupOptions { scope: "vaults".into(), ..Default::default() } }
fn pick(key: &str) -> [DupPick; 1] { [DupPick { key: key.into(), files: None, stamp: None }] }
fn pairs(b: &Bench, o: &DedupOptions) -> Vec<DupPair> { library::dedup_pairs(&b.c(), o, &b.locs(), 1000).unwrap().pairs }
fn shown(b: &Bench, o: &DedupOptions) -> Vec<String> { pairs(b, o).iter().filter(|p| p.files > 0).map(|p| format!("{}:{} -> {}:{}", p.other_location_id, p.other_folder, p.keep_location_id, p.keep_folder)).collect() }
fn clean(b: &Bench, o: &DedupOptions, key: &str) -> Vec<Action> { library::dedup_clean(&b.c(), o, &b.locs(), &pick(key)).unwrap() }
fn run(b: &Bench, target: &str, list: &[Action]) {
    let ids: Vec<i64> = list.iter().map(|a| a.id).collect();
    apply_only(&b.db, &NoSink, &b.loc(target), Some(&ids), Arc::default(), Arc::default(), &EngineOptions::default());
    plan::rebuild(&b.db).unwrap();
}

#[test]
fn rv_stale_row_takes_a_file_that_was_not_listed() {
    let b = Bench::new("rv1", &[("a", "vault")]);
    for d in ["Pictures/Trip", "Copies/Trip"] { b.put("a", &format!("{d}/1.jpg"), b"one", T); }
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.scan_all(ScanMode::Deep);
    let seen = pairs(&b, &within()).remove(0);
    assert_eq!(seen.files, 1);
    for d in ["Pictures/Trip", "Copies/Trip"] { b.put("a", &format!("{d}/2.jpg"), b"two", T); }
    b.scan_as("a", ScanMode::Deep);
    let shown = [DupPick { key: seen.key.clone(), files: None, stamp: Some(seen.stamp.clone()) }];
    assert!(library::dedup_clean(&b.c(), &within(), &b.locs(), &shown).is_err(), "only what the card showed");
    let now = pairs(&b, &within()).remove(0);
    let shown = [DupPick { key: now.key, files: None, stamp: Some(now.stamp) }];
    assert_eq!(library::dedup_clean(&b.c(), &within(), &b.locs(), &shown).unwrap().len(), 2);
}

#[test]
fn rv_one_folder_row_can_turn_round_under_the_same_key() {
    let b = Bench::new("rv1b", &[("a", "vault")]);
    b.put("a", "Notes/n1.txt", b"note", T);
    b.put("a", "Notes/n2.txt", b"note", T + 500);
    b.scan_all(ScanMode::Deep);
    let seen = pairs(&b, &within()).remove(0);
    keep::set_order(&b.c(), &[], true).unwrap();
    let shown = [DupPick { key: seen.key.clone(), files: None, stamp: Some(seen.stamp.clone()) }];
    let todo = library::dedup_clean(&b.c(), &within(), &b.locs(), &shown).unwrap_or_default();
    assert!(todo.is_empty() || todo[0].target_rel == seen.sample[0].other_rel, "shown {} goes, took {}", seen.sample[0].other_rel, todo[0].target_rel);
}

#[test]
fn rv_copy_that_goes_is_read_in_full_too() {
    let b = Bench::new("rv2", &[("a", "vault")]);
    b.put("a", "Pictures/Trip/box.hc", b"content one", T);
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.put("a", "Copies/box.hc", b"content one", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    assert_eq!(p.other_folder, "Copies");
    // Written to since, size and date kept (an encrypted container does that).
    b.put("a", "Copies/box.hc", b"content TWO", T);
    b.scan_as("a", ScanMode::Staged);
    let p = pairs(&b, &within()).remove(0);
    let todo = clean(&b, &within(), &p.key);
    run(&b, "a", &todo);
    assert!(b.at("a", "Copies/box.hc").exists(), "a copy that differs went to the trash");
}

#[test]
fn rv_undo_of_a_copy_keeps_a_file_whose_source_changed() {
    let b = Bench::new("rv3", &[("p", "device"), ("a", "vault")]);
    b.put("p", "Documents/db.bin", b"version 1", T);
    b.scan_all(ScanMode::Deep);
    let src = b.at("p", "Documents/db.bin");
    let r = b.plan(&[&src.to_string_lossy()], &b.at("a", "Documents").to_string_lossy(), false);
    assert_eq!(r.planned, 1, "{r:?}");
    b.go("a");
    assert!(b.at("a", "Documents/db.bin").exists());
    b.put("p", "Documents/db.bin", b"version 2", T + 9000);
    b.scan_as("p", ScanMode::Deep);
    let c = b.c();
    let mut ch = db::list_changes(&c, Some("a"), None, None, 10).unwrap().into_iter().find(|c| c.kind == "copy").unwrap();
    let _ = undo::undo_one(&c, &b.locs(), &mut ch, "2026-12-27_10-00-00_undo");
    assert!(b.at("a", "Documents/db.bin").exists(), "version 1 was only here");
}

#[test]
fn rv_undo_counts_a_damaged_copy_as_a_copy() {
    let b = Bench::new("rv3b", &[("p", "device"), ("a", "vault")]);
    b.put("p", "Documents/db.bin", b"version 1", T);
    b.scan_all(ScanMode::Deep);
    let src = b.at("p", "Documents/db.bin");
    b.plan(&[&src.to_string_lossy()], &b.at("a", "Documents").to_string_lossy(), false);
    b.go("a");
    db::upsert_mismatch(&b.c(), "p", "Documents/db.bin", "x", "y").unwrap();
    let c = b.c();
    let mut ch = db::list_changes(&c, Some("a"), None, None, 10).unwrap().into_iter().find(|c| c.kind == "copy").unwrap();
    let _ = undo::undo_one(&c, &b.locs(), &mut ch, "2026-12-27_10-00-00_undo");
    assert!(b.at("a", "Documents/db.bin").exists(), "the other one is known to be damaged");
}

#[test]
fn rv_keep_both_of_some_files_holds_when_the_other_side_leads() {
    let b = Bench::new("rv4", &[("a", "vault")]);
    for n in ["1.jpg", "2.jpg"] { for d in ["Pictures/Trip", "Copies/Trip"] { b.put("a", &format!("{d}/{n}"), n.as_bytes(), T); } }
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    let named = DedupOptions { words: "1.jpg".into(), ..within() };
    assert_eq!(library::dedup_both(&b.c(), &named, &pick(&p.key)).unwrap(), 1);
    assert!(shown(&b, &named).is_empty());
    for i in 0..5 { b.put("a", &format!("Copies/Trip/more{i}.jpg"), format!("m{i}").as_bytes(), T); }
    b.scan_as("a", ScanMode::Deep);
    assert!(shown(&b, &named).is_empty(), "asked again, the other way round: {:?}", shown(&b, &named));
}

#[test]
fn rv_undo_of_keep_both_leaves_earlier_choices() {
    let b = Bench::new("rv5", &[("a", "vault")]);
    for n in ["1.jpg", "2.jpg"] { for d in ["Pictures/Trip", "Copies/Trip"] { b.put("a", &format!("{d}/{n}"), n.as_bytes(), T); } }
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    let named = DedupOptions { words: "1.jpg".into(), ..within() };
    library::dedup_both(&b.c(), &named, &pick(&p.key)).unwrap();
    library::dedup_both(&b.c(), &within(), &pick(&p.key)).unwrap();
    library::dedup_again(&b.c(), &DedupOptions { state: "kept".into(), ..within() }, &pick(&p.key)).unwrap();
    assert_eq!(pairs(&b, &within()).remove(0).files, 1, "1.jpg was to stay twice before");
}

#[test]
fn rv_ask_again_with_a_filter_is_about_those_files() {
    let b = Bench::new("rv5b", &[("a", "vault")]);
    for n in ["1.jpg", "2.jpg"] { for d in ["Pictures/Trip", "Copies/Trip"] { b.put("a", &format!("{d}/{n}"), n.as_bytes(), T); } }
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    library::dedup_both(&b.c(), &within(), &pick(&p.key)).unwrap();
    let n = library::dedup_again(&b.c(), &DedupOptions { state: "kept".into(), words: "1.jpg".into(), ..within() }, &pick(&p.key)).unwrap();
    assert_eq!(n as i64, pairs(&b, &within()).remove(0).files, "says {n}, asks about more");
}

#[test]
fn rv_folders_kept_both_do_not_go_for_a_third() {
    let b = Bench::new("rv6", &[("a", "vault")]);
    b.put("a", "Pictures/Trip/1.jpg", b"one", T);
    b.put("a", "Copies/Trip/1.jpg", b"one", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    library::dedup_both(&b.c(), &within(), &pick(&p.key)).unwrap();
    b.put("a", "Videos/Full/1.jpg", b"one", T);
    for i in 0..5 { b.put("a", &format!("Videos/Full/m{i}.jpg"), format!("m{i}").as_bytes(), T); }
    b.scan_as("a", ScanMode::Deep);
    assert!(shown(&b, &within()).len() < 2, "both of the two kept folders go: {:?}", shown(&b, &within()));
}

#[test]
fn rv_ask_again_after_the_folder_changed_capitals() {
    let b = Bench::new("rv7", &[("a", "vault")]);
    b.put("a", "Pictures/Trip/1.jpg", b"one", T);
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.put("a", "ÄLBUM/1.jpg", b"one", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    library::dedup_both(&b.c(), &within(), &pick(&p.key)).unwrap();
    fs::rename(b.at("a", "ÄLBUM"), b.at("a", "x")).unwrap();
    fs::rename(b.at("a", "x"), b.at("a", "älbum")).unwrap();
    b.scan_as("a", ScanMode::Deep);
    let kept = DedupOptions { state: "kept".into(), ..within() };
    let row = pairs(&b, &kept);
    println!("ROW {row:?} {:?}", b.c().prepare("SELECT a_folder,b_folder FROM keep_both").unwrap().query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).unwrap().collect::<Vec<_>>());
    assert_eq!(row.len(), 1, "still both");
    library::dedup_again(&b.c(), &kept, &pick(&row[0].key)).unwrap();
    assert_eq!(shown(&b, &within()).len(), 1, "Ask again did nothing");
}

#[test]
fn rv_emptying_the_trash_warns_when_the_kept_copy_is_damaged() {
    let b = Bench::new("rv8", &[("a", "vault")]);
    b.put("a", "Pictures/Trip/1.jpg", b"one", T);
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.put("a", "Copies/1.jpg", b"one", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    let todo = clean(&b, &within(), &p.key);
    run(&b, "a", &todo);
    assert_eq!(b.trashed("a").len(), 1);
    // The kept copy rots; a verification says so.
    b.put("a", "Pictures/Trip/1.jpg", b"onX", T);
    db::upsert_mismatch(&b.c(), "a", "Pictures/Trip/1.jpg", "x", "y").unwrap();
    assert_eq!(undo::last_in_trash(&b.c(), &b.locs(), "a", None).unwrap(), 1);
}

#[test]
fn rv_emptying_the_trash_warns_when_the_kept_copy_was_overwritten() {
    let b = Bench::new("rv8b", &[("a", "vault")]);
    b.put("a", "Pictures/Trip/1.jpg", b"one", T);
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.put("a", "Copies/1.jpg", b"one", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    let todo = clean(&b, &within(), &p.key);
    run(&b, "a", &todo);
    b.put("a", "Pictures/Trip/1.jpg", b"new", T + 5000);
    b.scan_as("a", ScanMode::Deep);
    assert_eq!(undo::last_in_trash(&b.c(), &b.locs(), "a", None).unwrap(), 1);
}

fn disk(mount: &Path, serial: &str) -> DiskInfo { DiskInfo { mount_point: mount.to_string_lossy().into(), volume_serial: Some(serial.into()), ..Default::default() } }

#[test]
fn rv_a_stranger_on_the_old_letter_is_not_the_drive_without_a_marker() {
    let dir = std::env::temp_dir().join(format!("vault-backup-rv-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let mut l = Location { id: "v".into(), name: "V".into(), kind: "vault".into(), root_path: dir.to_string_lossy().into(), has_marker: false, volume_serial: Some("AAAA-0001".into()), ..Default::default() };
    locations::resolve(&mut l, &[disk(&dir, "BBBB-0002")]);
    let (online, serial) = (l.online, l.volume_serial.clone());
    locations::refresh_marker(&dir, &l);
    let marked = locations::read_marker(&dir);
    let _ = fs::remove_dir_all(&dir);
    assert!(!online, "taken for V; serial on record is now {serial:?}, marker written: {marked:?}");
}

#[test]
fn rv_nothing_is_written_into_a_folder_of_this_computer() {
    let dir = std::env::temp_dir().join(format!("vault-backup-rv-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(dir.join("Downloads")).unwrap();
    let mut l = Location { id: "c".into(), name: "D".into(), kind: "computer".into(), root_path: r"Q:\Downloads".into(), has_marker: false, volume_serial: Some("AAAA-0001".into()), ..Default::default() };
    locations::resolve(&mut l, &[disk(&dir, "AAAA-0001")]);
    let marked = locations::read_marker(&dir.join("Downloads"));
    let _ = fs::remove_dir_all(&dir);
    assert!(marked.is_none(), "a marker was written into the owner's folder");
}

/// Random copies in random folders of three vaults, random rows cleaned in
/// both scopes and any order: every content survives, everything else is in a trash.
fn no_content_is_lost(seed: u64) {
    let mut s = seed;
    let mut rnd = |n: u64| { s ^= s << 13; s ^= s >> 7; s ^= s << 17; s % n };
    for round in 0..3 {
        let b = Bench::new(&format!("rvf{seed:x}-{round}"), &[("a", "vault"), ("b", "vault"), ("c", "vault")]);
        for f in 0..5 {
            for _ in 0..(1 + rnd(5)) {
                let (l, d) = (["a", "b", "c"][rnd(3) as usize], ["Music", "Pictures/X", "Unprocessed", "Copies/Y"][rnd(4) as usize]);
                b.put(l, &format!("{d}/f{f}-{}.bin", rnd(2)), format!("content {f}").as_bytes(), T + rnd(3) as i64 * 100);
            }
        }
        b.scan_all(if round % 2 == 0 { ScanMode::Deep } else { ScanMode::Staged });
        let named = |leaf: &str| ["a", "b", "c"].iter().any(|l| walkdir::WalkDir::new(b.dir.join(l)).into_iter().filter_map(Result::ok).any(|e| e.file_name().to_string_lossy() == leaf && !e.path().to_string_lossy().contains(".vault-backup-trash")));
        let leaves: Vec<String> = (0..5).flat_map(|f| [format!("f{f}-0.bin"), format!("f{f}-1.bin")]).filter(|n| named(n)).collect();
        let mut ticked = std::collections::HashSet::new();
        let count = |f: i32| ["a", "b", "c"].iter().flat_map(|l| walkdir::WalkDir::new(b.dir.join(l)).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file() && !e.path().to_string_lossy().contains(".vault-backup-trash") && e.file_name().to_string_lossy().starts_with(&format!("f{f}-"))).collect::<Vec<_>>()).count();
        for _ in 0..4 {
            let (w, v) = (within(), vaults());
            let mut todo = Vec::new();
            for o in [&w, &v, &w] {
                let rows = pairs(&b, o);
                if rnd(3) == 0 { let _ = keep::set_order(&b.c(), &[["a", "b", "c"][rnd(3) as usize].to_string()], rnd(2) == 0); }
                for p in rows {
                    if rnd(2) == 0 { continue; }
                    if !p.renamed { todo.extend(clean(&b, o, &p.key)); continue; }
                    // Under another name only what is ticked goes.
                    assert!(library::dedup_clean(&b.c(), o, &b.locs(), &pick(&p.key)).map_or(true, |l| l.is_empty()));
                    if rnd(3) > 0 { continue; }
                    let files: Vec<String> = library::dedup_files(&b.c(), o, &p.key, 100).unwrap().into_iter().map(|f| f.other_rel).collect();
                    ticked.extend(files.iter().map(|r| r.rsplit('/').next().unwrap().to_string()));
                    todo.extend(library::dedup_clean(&b.c(), o, &b.locs(), &[DupPick { key: p.key.clone(), files: Some(files), stamp: None }]).unwrap());
                }
            }
            for l in ["b", "c", "a"] { if rnd(4) > 0 { let mine: Vec<Action> = todo.iter().filter(|a| a.target_location_id == l).cloned().collect(); run(&b, l, &mine); } }
            for f in 0..5 { assert!(count(f) >= 1, "round {round}: content {f} is gone"); }
            for n in &leaves { assert!(ticked.contains(n) || named(n), "round {round}: the name {n} is gone, and nobody ticked it"); }
        }
    }
}

#[test]
fn rv_random_clean_ups_lose_nothing_1() {
    no_content_is_lost(0x9E37_79B9_7F4A_7C15);
}
#[test]
fn rv_random_clean_ups_lose_nothing_2() {
    no_content_is_lost(0xD1B5_4A32_D192_ED03);
}
#[test]
fn rv_random_clean_ups_lose_nothing_3() {
    no_content_is_lost(0x94D0_49BB_1331_11EB);
}
#[test]
fn rv_random_clean_ups_lose_nothing_4() {
    no_content_is_lost(0xBF58_476D_1CE4_E5B9);
}

/// "Keep on C" was approved; then the owner says the folder is left alone.
#[test]
fn rv2_a_folder_left_alone_is_not_erased_when_the_copy_lands() {
    let b = Bench::new("rv9", &[("a", "vault"), ("b", "vault"), ("c", "vault")]);
    b.put("a", "Second copies/s.mp3", b"song", T);
    b.put("b", "Music/s.mp3", b"song", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &vaults()).remove(0);
    let r = library::dedup_keep(&b.c(), &vaults(), &b.locs(), &pick(&p.key), "c").unwrap();
    assert_eq!(r.copies, 1);
    plan::rebuild(&b.db).unwrap();
    keep::leave_folder(&b.c(), "a", "Second copies", true).unwrap();
    plan::rebuild(&b.db).unwrap();
    if let Some(copy) = b.actions().iter().find(|a| a.kind == "copy") { b.approve(copy); }
    b.go("c");
    let _ = crate::keep_on::arrived(&b.c()).unwrap();
    let hit: Vec<_> = b.actions().into_iter().filter(|a| a.kind == "delete" && a.target_location_id == "a").map(|a| (a.target_rel, a.status)).collect();
    b.go("a");
    assert!(b.at("a", "Second copies/s.mp3").exists(), "left alone, and yet {hit:?}");
}

fn erase_routine(b: &Bench) {
    use crate::routines;
    let input = RoutineInput {
        name: "Old ones".into(),
        scope: Scope { location_kind: Some("vault".into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
        matcher: Match { older_than_days: Some(90), copies: Some("on_vault".into()), ..Default::default() },
        action: RoutineAction { kind: "erase".into(), ..Default::default() },
        ask_first: Some(false),
        ..Default::default()
    };
    routines::save(&b.c(), &b.locs(), &input).unwrap();
    plan::rebuild(&b.db).unwrap();
}

/// A refusal of one file holds against a routine; a folder's must too.
#[test]
fn rv2_keep_both_of_two_folders_holds_against_a_routine() {
    for by_folder in [true, false] {
        let b = Bench::new("rv10", &[("a", "vault"), ("b", "vault")]);
        for id in ["a", "b"] { b.put(id, "Music/s.mp3", b"song", 1_600_000_000); }
        b.scan_all(ScanMode::Deep);
        let p = pairs(&b, &vaults()).remove(0);
        let o = if by_folder { vaults() } else { DedupOptions { words: "s.mp3".into(), ..vaults() } };
        library::dedup_both(&b.c(), &o, &pick(&p.key)).unwrap();
        erase_routine(&b);
        let hit: Vec<_> = b.actions().into_iter().filter(|a| a.kind == "delete" && a.status != "rejected").map(|a| (a.target_location_id, a.target_rel, a.status)).collect();
        assert!(hit.is_empty(), "by_folder={by_folder}: {hit:?}");
    }
}

#[test]
fn rv2_a_folder_left_alone_holds_against_a_routine() {
    let b = Bench::new("rv11", &[("a", "vault"), ("b", "vault")]);
    for id in ["a", "b"] { b.put(id, "Second copies/s.mp3", b"song", 1_600_000_000); }
    b.scan_all(ScanMode::Deep);
    for id in ["a", "b"] { keep::leave_folder(&b.c(), id, "Second copies", true).unwrap(); }
    erase_routine(&b);
    let hit: Vec<_> = b.actions().into_iter().filter(|a| a.kind == "delete").map(|a| (a.target_location_id, a.target_rel, a.status)).collect();
    assert!(hit.is_empty(), "{hit:?}");
}

/// Everyday undos still work: the source is there, unchanged.
#[test]
fn rv2_undo_of_a_clean_up_and_again() {
    let b = Bench::new("rv12", &[("a", "vault")]);
    b.put("a", "Pictures/Trip/1.jpg", b"one", T);
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.put("a", "Copies/1.jpg", b"one", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    let todo = clean(&b, &within(), &p.key);
    run(&b, "a", &todo);
    assert!(!b.at("a", "Copies/1.jpg").exists());
    let s = db::list_sessions(&b.c(), 1).unwrap()[0].id;
    assert_eq!(undo::undo_session(&b.db, &b.locs(), s).unwrap().undone, 1);
    assert!(b.at("a", "Copies/1.jpg").exists());
    let c = b.c();
    let mut back = db::list_changes(&c, Some("a"), None, None, 10).unwrap().into_iter().find(|c| c.kind == "copy").unwrap();
    undo::undo_one(&c, &b.locs(), &mut back, "2026-12-27_10-00-00_undo").unwrap();
    assert!(!b.at("a", "Copies/1.jpg").exists() && b.at("a", "Pictures/Trip/1.jpg").exists());
}

/// What the trash holds is judged by its checksum, wherever the other copy is.
#[test]
fn a_kept_copy_that_was_moved_and_renamed_still_counts() {
    let b = Bench::new("rv13", &[("a", "vault")]);
    b.put("a", "Pictures/Trip/1.jpg", b"one", T);
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.put("a", "Copies/1.jpg", b"one", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    run(&b, "a", &clean(&b, &within(), &p.key));
    fs::rename(b.at("a", "Pictures/Trip/1.jpg"), b.at("a", "Pictures/Trip/first.jpg")).unwrap();
    b.scan_as("a", ScanMode::Deep);
    assert_eq!(undo::last_in_trash(&b.c(), &b.locs(), "a", None).unwrap(), 0);
    fs::remove_file(b.at("a", "Pictures/Trip/first.jpg")).unwrap();
    b.scan_as("a", ScanMode::Deep);
    assert_eq!(undo::last_in_trash(&b.c(), &b.locs(), "a", None).unwrap(), 1);
}

/// "Ask again" about one file of two folders that both stay: the others stay
/// kept, by name.
#[test]
fn asking_again_about_one_file_keeps_the_rest() {
    let b = Bench::new("rv14", &[("a", "vault")]);
    for n in ["1.jpg", "2.jpg", "3.jpg"] {
        for d in ["Pictures/Trip", "Copies/Trip"] {
            b.put("a", &format!("{d}/{n}"), n.as_bytes(), T);
        }
    }
    b.put("a", "Pictures/Trip/own.jpg", b"own", T);
    b.scan_all(ScanMode::Deep);
    let p = pairs(&b, &within()).remove(0);
    library::dedup_both(&b.c(), &within(), &pick(&p.key)).unwrap();
    library::dedup_again(&b.c(), &DedupOptions { state: "kept".into(), words: "1.jpg".into(), ..within() }, &pick(&p.key)).unwrap();
    let now = pairs(&b, &within()).remove(0);
    assert_eq!((now.files, now.rejected, now.sample[0].other_rel.as_str()), (1, 2, "Copies/Trip/1.jpg"));
}
