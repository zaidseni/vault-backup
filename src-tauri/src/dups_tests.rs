//! Duplicates, end to end on temporary folders: "Clean up", "Keep both" and
//! the folders whose copies are there on purpose.

use crate::apply::apply_only;
use crate::engine::EngineOptions;
use crate::models::*;
use crate::offline_tests::{Bench, T};
use crate::scan::{NoSink, ScanMode};
use crate::{db, keep, library, plan};
use std::sync::Arc;

fn within() -> DedupOptions {
    DedupOptions { scope: "within".into(), ..Default::default() }
}

fn vaults() -> DedupOptions {
    DedupOptions { scope: "vaults".into(), ..Default::default() }
}

impl Bench {
    fn pairs(&self, o: &DedupOptions) -> Vec<DupPair> {
        library::dedup_pairs(&self.c(), o, &self.locs(), 100).unwrap().pairs
    }
    fn row(&self, o: &DedupOptions, other: &str) -> DupPair {
        let all = self.pairs(o);
        all.iter().find(|p| p.other_folder == other).unwrap_or_else(|| panic!("{other} not in {all:#?}")).clone()
    }
    fn clean(&self, o: &DedupOptions, key: &str, files: Option<Vec<String>>) -> Vec<Action> {
        library::dedup_clean(&self.c(), o, &self.locs(), &[DupPick { key: key.into(), files, stamp: None }]).unwrap()
    }
    fn run_only(&self, target: &str, list: &[Action]) {
        let ids: Vec<i64> = list.iter().map(|a| a.id).collect();
        apply_only(&self.db, &NoSink, &self.loc(target), Some(&ids), Arc::default(), Arc::default(), &EngineOptions::default());
        plan::rebuild(&self.db).unwrap();
    }
}

fn pick(key: &str) -> [DupPick; 1] {
    [DupPick { key: key.into(), files: None, stamp: None }]
}

/// One vault: "Pictures/Trip" twice, "Music" twice.
fn twice(tag: &str) -> Bench {
    let b = Bench::new(tag, &[("a", "vault")]);
    for n in ["1.jpg", "2.jpg", "3.jpg"] {
        b.put("a", &format!("Pictures/Trip/{n}"), n.as_bytes(), T);
        b.put("a", &format!("Second copies/Trip/{n}"), n.as_bytes(), T);
    }
    b.put("a", "Pictures/Trip/own.jpg", b"only here", T);
    b.put("a", "Music/s.mp3", b"song", T);
    b.put("a", "Music/x.mp3", b"other song", T);
    b.put("a", "Second copies/s.mp3", b"song", T);
    b.scan_all(ScanMode::Staged);
    b
}

#[test]
fn clean_up_carries_out_its_own_row_and_nothing_else() {
    let b = twice("clean");
    // Another erase is approved already, for later.
    let music = b.row(&within(), "Second copies");
    let other = b.clean(&within(), &music.key, None);
    assert_eq!(other.len(), 1);
    let trip = b.row(&within(), "Second copies/Trip");
    assert_eq!((trip.files, trip.approved, trip.keep_folder.as_str()), (3, 0, "Pictures/Trip"));
    let todo = b.clean(&within(), &trip.key, None);
    assert_eq!(todo.len(), 3);
    assert!(todo.iter().all(|a| a.status == "approved" && a.target_rel.starts_with("Second copies/Trip/") && a.source_rel.starts_with("Pictures/Trip/")));
    assert_eq!(b.row(&within(), "Second copies/Trip").approved, 3);
    b.run_only("a", &todo);
    assert_eq!(b.trashed("a"), ["1.jpg", "2.jpg", "3.jpg"]);
    for n in ["1.jpg", "2.jpg", "3.jpg", "own.jpg"] {
        assert!(b.at("a", &format!("Pictures/Trip/{n}")).exists(), "{n} stays");
    }
    assert!(b.at("a", "Second copies/s.mp3").exists(), "approved, but not this row");
    assert_eq!(b.pairs(&within()).len(), 1);
}

#[test]
fn clean_up_takes_some_of_the_files_and_only_what_is_shown() {
    let b = twice("some");
    let trip = b.row(&within(), "Second copies/Trip");
    assert_eq!(b.clean(&within(), &trip.key, Some(vec!["Second copies/Trip/2.jpg".into()])).len(), 1);
    let named = DedupOptions { words: "3.jpg".into(), ..within() };
    let todo = b.clean(&named, &trip.key, None);
    assert_eq!(todo.iter().map(|a| a.target_rel.as_str()).collect::<Vec<_>>(), ["Second copies/Trip/3.jpg"]);
}

/// Same size, start and end, but not the same inside.
#[test]
fn a_file_that_only_looks_the_same_is_not_cleaned_up() {
    let b = Bench::new("looks", &[("a", "vault")]);
    let mut big = vec![7u8; 400_000];
    b.put("a", "Videos/v.mp4", &big, T);
    b.put("a", "Videos/w.mp4", b"company", T);
    big[200_000] = 8;
    b.put("a", "Other/v.mp4", &big, T);
    b.scan_all(ScanMode::Staged);
    let p = b.pairs(&within()).remove(0);
    assert_eq!(p.likely, 1);
    let todo = b.clean(&within(), &p.key, None);
    b.run_only("a", &todo);
    assert!(b.at("a", "Videos/v.mp4").exists() && b.at("a", "Other/v.mp4").exists());
    assert!(b.trashed("a").is_empty());
    assert!(b.pairs(&within()).is_empty(), "known to differ now");
}

/// An older proposal names a third copy; the owner is shown another one.
#[test]
fn clean_up_keeps_the_copy_that_was_shown() {
    let b = Bench::new("shown", &[("a", "vault")]);
    for f in ["Music/One", "Two", "Three"] {
        b.put("a", &format!("{f}/s.mp3"), b"song", T);
    }
    b.put("a", "Music/One/t.mp3", b"company", T);
    b.scan_all(ScanMode::Deep);
    db::add_user_actions(&b.c(), &[NewAction { kind: "delete".into(), target_location_id: "a".into(), target_rel: "Two/s.mp3".into(), source_location_id: "a".into(), source_rel: "Three/s.mp3".into(), size: 4, proof: "same".into(), ..Default::default() }]).unwrap();
    let todo = b.clean(&within(), &b.row(&within(), "Two").key, None);
    assert_eq!((todo.len(), todo[0].source_rel.as_str()), (1, "Music/One/s.mp3"));
    // Both rows at once: one copy is left, the one that was to stay.
    let more = b.clean(&within(), &b.row(&within(), "Three").key, None);
    b.run_only("a", &[todo, more].concat());
    assert!(b.at("a", "Music/One/s.mp3").exists());
    assert!(!b.at("a", "Two/s.mp3").exists() && !b.at("a", "Three/s.mp3").exists());
}

#[test]
fn a_clean_up_with_the_drive_away_waits_for_it() {
    let b = twice("away");
    let trip = b.row(&within(), "Second copies/Trip");
    b.away("a");
    assert_eq!(b.clean(&within(), &trip.key, None).len(), 3);
    b.back("a");
    b.scan_as("a", ScanMode::Staged);
    assert_eq!(b.report(&["a"]).erases, 3, "the notice says it can be done now");
}

#[test]
fn keep_both_holds_for_later_files_and_can_be_taken_back() {
    let b = twice("both");
    let trip = b.row(&within(), "Second copies/Trip");
    b.clean(&within(), &trip.key, None);
    assert_eq!(library::dedup_both(&b.c(), &within(), &pick(&trip.key)).unwrap(), 3);
    assert!(b.actions().is_empty(), "what was approved is withdrawn");
    b.put("a", "Pictures/Trip/4.jpg", b"later", T);
    b.put("a", "Second copies/Trip/4.jpg", b"later", T);
    // The other side becomes the fuller one: still both.
    for i in 0..5 {
        b.put("a", &format!("Second copies/Trip/more{i}.jpg"), format!("m{i}").as_bytes(), T);
    }
    b.scan_as("a", ScanMode::Staged);
    assert_eq!(b.pairs(&within()).iter().filter(|p| p.files > 0).count(), 1, "only the song");
    let kept = DedupOptions { state: "kept".into(), ..within() };
    let row = b.pairs(&kept).remove(0);
    assert_eq!((row.files, row.rejected), (0, 4));
    assert_eq!(library::dedup_again(&b.c(), &kept, &pick(&row.key)).unwrap(), 4);
    assert_eq!(b.pairs(&within()).iter().map(|p| p.files).sum::<i64>(), 5);
}

/// With a filter on, or for two names in one folder, it is about the files.
#[test]
fn keep_both_never_reaches_further_than_what_is_shown() {
    let b = twice("bothfew");
    let trip = b.row(&within(), "Second copies/Trip");
    let named = DedupOptions { words: "1.jpg".into(), ..within() };
    assert_eq!(library::dedup_both(&b.c(), &named, &pick(&trip.key)).unwrap(), 1);
    assert_eq!(b.row(&within(), "Second copies/Trip").files, 2);
    let kept = DedupOptions { state: "kept".into(), ..within() };
    assert_eq!(library::dedup_again(&b.c(), &kept, &pick(&trip.key)).unwrap(), 1);
    assert_eq!(b.row(&within(), "Second copies/Trip").files, 3);

    b.put("a", "Notes/n.txt", b"note", T);
    b.put("a", "Notes/n - Copy.txt", b"note", T);
    b.put("a", "Notes/m.txt", b"mote", T);
    b.put("a", "Notes/m - Copy.txt", b"mote", T);
    b.scan_as("a", ScanMode::Staged);
    let row = b.row(&within(), "Notes");
    let one = [DupPick { key: row.key.clone(), files: Some(vec![row.sample[0].other_rel.clone()]), stamp: None }];
    assert_eq!(library::dedup_both(&b.c(), &within(), &one).unwrap(), 1);
    assert_eq!(b.row(&within(), "Notes").files, 1);
    library::dedup_both(&b.c(), &within(), &pick(&row.key)).unwrap();
    assert!(b.pairs(&within()).iter().all(|p| p.other_folder != "Notes" || p.files == 0));
}

#[test]
fn a_folder_of_copies_on_purpose_is_left_alone_everywhere() {
    let b = Bench::new("left", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Music/s.mp3", b"song", T);
    b.put("a", "Second copies/Music/s.mp3", b"song", T);
    b.put("a", "Second copies 2/s.mp3", b"song", T);
    b.put("b", "Second copies/Music/s.mp3", b"song", T);
    b.scan_all(ScanMode::Deep);
    let gone = |o: &DedupOptions| b.pairs(o).iter().map(|p| format!("{}:{}", p.other_location_id, p.other_folder)).collect::<Vec<_>>();
    assert_eq!(gone(&within()).len(), 2);
    let row = b.row(&within(), "Second copies/Music");
    b.clean(&within(), &row.key, None);
    keep::leave_folder(&b.c(), "a", "second copies\\", true).unwrap();
    plan::rebuild(&b.db).unwrap();
    assert_eq!(gone(&within()), ["a:Second copies 2"], "a folder with a longer name is another one");
    assert!(b.actions().iter().all(|a| !(a.target_location_id == "a" && a.target_rel.starts_with("Second copies/"))), "withdrawn");
    keep::leave_folder(&b.c(), "b", "Second copies", true).unwrap();
    plan::rebuild(&b.db).unwrap();
    assert!(gone(&vaults()).is_empty());
    assert!(b.actions().is_empty(), "nor does the planner ask");
    assert_eq!(keep::left_folders(&b.c()).unwrap().len(), 2);
    assert!(keep::leave_folder(&b.c(), "a", "/", true).is_err());
    keep::leave_folder(&b.c(), "a", "Second copies", false).unwrap();
    assert_eq!(gone(&within()).len(), 2, "asked about again");
}
