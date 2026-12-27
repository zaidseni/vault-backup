//! Folders first, end to end on temporary drives: the state of a folder, what
//! a scan found changed, and the steps offered for it.

use crate::apply::apply_only;
use crate::engine::EngineOptions;
use crate::models::*;
use crate::offline_tests::{Bench, T};
use crate::scan::{scan_tidying, NoSink, ScanMode};
use crate::{db, folders, news, plan, routines};
use std::fs;
use std::sync::Arc;

impl Bench {
    fn tree(&self, path: &str) -> FolderTree {
        folders::tree(&self.c(), &self.locs(), path).unwrap()
    }
    fn folder(&self, path: &str) -> FolderRow {
        let up = path.rsplit_once('/').map_or("", |p| p.0);
        self.tree(up).rows.into_iter().find(|r| r.path.eq_ignore_ascii_case(path)).unwrap_or_else(|| panic!("{path} is not shown"))
    }
    fn news(&self) -> Vec<NewsRow> {
        folders::news_rows(&self.c(), &self.locs()).unwrap()
    }
    fn told(&self, what: &str, folder: &str) -> NewsRow {
        let all = self.news();
        all.iter().find(|r| r.what == what && r.folder == folder).unwrap_or_else(|| panic!("{what} {folder} not in {all:#?}")).clone()
    }
    /// The drive comes again.
    fn comes(&self, id: &str) {
        scan_tidying(&self.db, &NoSink, "scan", &self.loc(id), ScanMode::Quick, Some(std::time::SystemTime::now()), None, Arc::default(), Arc::default());
        plan::rebuild(&self.db).unwrap();
    }
    fn carry_out(&self, list: &[Action]) {
        let mut targets: Vec<&str> = list.iter().map(|a| a.target_location_id.as_str()).collect();
        targets.sort();
        targets.dedup();
        for t in targets {
            let ids: Vec<i64> = list.iter().filter(|a| a.target_location_id == t).map(|a| a.id).collect();
            apply_only(&self.db, &NoSink, &self.loc(t), Some(&ids), Arc::default(), Arc::default(), &EngineOptions::default());
        }
        plan::rebuild(&self.db).unwrap();
    }
    fn mv(&self, id: &str, from: &str, to: &str) {
        fs::create_dir_all(self.at(id, to).parent().unwrap()).unwrap();
        fs::rename(self.at(id, from), self.at(id, to)).unwrap();
    }
}

/// A phone with three pictures and a letter; the vault has the pictures of
/// 2025 and an older letter.
fn bench(tag: &str) -> Bench {
    let b = Bench::new(tag, &[("v", "vault"), ("p", "device")]);
    for n in ["a", "b"] {
        b.put("p", &format!("Pictures/2025/{n}.jpg"), format!("picture {n}").as_bytes(), T);
        b.put("v", &format!("Pictures/2025/{n}.jpg"), format!("picture {n}").as_bytes(), T);
    }
    b.put("p", "Documents/letter.txt", b"second version", T + 100);
    b.put("v", "Documents/letter.txt", b"first", T);
    b.put("p", "Pictures/2026/c.jpg", b"picture c", T);
    b.scan_all(ScanMode::Quick);
    plan::rebuild(&b.db).unwrap();
    b
}

#[test]
fn a_folder_adds_up_the_states_of_its_files() {
    let b = bench("states");
    let t = b.tree("");
    assert_eq!((t.sum.files, t.sum.safe, t.sum.new, t.sum.changed, t.sum.ready), (4, 2, 1, 1, 2));
    let p = b.folder("Pictures");
    assert_eq!((p.files, p.safe, p.new, p.is_dir), (3, 2, 1, true));
    assert_eq!(p.goes_to.iter().map(|h| (h.location_id.as_str(), h.files)).collect::<Vec<_>>(), [("v", 1)]);
    assert_eq!(b.folder("Documents").changed, 1);
    let f = b.folder("Pictures/2026/c.jpg");
    assert_eq!((f.is_dir, f.new), (false, 1));
    // The vault is away: still to be backed up, and Home can say what for.
    b.away("v");
    assert_eq!(b.folder("Pictures").needs, ["V"]);
}

#[test]
fn back_up_takes_the_files_that_were_counted_and_no_others() {
    let b = bench("backup");
    let todo = folders::back_up(&b.c(), "Pictures", None).unwrap();
    assert_eq!(todo.iter().map(|a| a.target_rel.as_str()).collect::<Vec<_>>(), ["Pictures/2026/c.jpg"]);
    assert_eq!(b.folder("Pictures").going, 1);
    b.carry_out(&todo);
    assert!(b.at("v", "Pictures/2026/c.jpg").exists());
    assert_eq!(fs::read(b.at("v", "Documents/letter.txt")).unwrap(), b"first", "another folder");
    assert_eq!((b.folder("Pictures").safe, b.folder("Pictures").new), (3, 0));
    b.carry_out(&folders::back_up(&b.c(), "", None).unwrap());
    assert_eq!(fs::read(b.at("v", "Documents/letter.txt")).unwrap(), b"second version");
    assert_eq!(b.tree("").sum.safe, 4);
}

/// A vault with the newer version is never written over from a folder.
#[test]
fn a_newer_version_on_the_vault_is_only_shown() {
    let b = bench("older");
    b.put("v", "Documents/letter.txt", b"third, on the vault", T + 900);
    b.scan("v");
    let d = b.folder("Documents");
    assert_eq!((d.older, d.changed, d.ready), (1, 0, 0));
    assert!(folders::back_up(&b.c(), "Documents", None).unwrap().is_empty());
}

#[test]
fn a_scan_tells_what_changed_since_last_time() {
    let b = bench("news");
    assert!(b.news().is_empty(), "the first look at a drive is not news");
    b.put("p", "Pictures/2026/Trip/d.jpg", b"picture d", T);
    b.put("p", "Pictures/2026/Trip/e.jpg", b"picture e!", T);
    b.put("p", "Documents/letter.txt", b"third version", T + 500);
    fs::remove_file(b.at("p", "Pictures/2025/a.jpg")).unwrap();
    fs::remove_file(b.at("p", "Pictures/2026/c.jpg")).unwrap();
    b.comes("p");
    let new = b.told("new", "Pictures/2026/Trip");
    assert_eq!((new.files, new.open, new.ready, new.places), (2, 2, 2, vec!["V".to_string()]));
    assert!(new.since.is_some());
    assert_eq!(b.told("changed", "Documents").files, 1);
    let kept = b.told("gone", "Pictures/2025");
    assert_eq!((kept.files, kept.open, kept.places), (1, 0, vec!["V".to_string()]));
    assert_eq!(b.told("gone", "Pictures/2026").open, 1, "it was nowhere else");
    assert_eq!(b.news()[0].folder, "Pictures/2026", "the worst first");
    assert_eq!(b.folder("Pictures").gone, 1);

    // Only what that row showed.
    b.put("p", "Pictures/2026/old.jpg", b"older picture", T);
    let todo = folders::back_up(&b.c(), "Pictures/2026/Trip", Some(("p", "new"))).unwrap();
    assert_eq!(todo.len(), 2);
    b.carry_out(&todo);
    assert_eq!(b.told("new", "Pictures/2026/Trip").open, 0);

    // Next time: told again are only files nobody has any more.
    b.comes("p");
    let left: Vec<(String, String)> = b.news().into_iter().map(|r| (r.what, r.folder)).collect();
    assert_eq!(left, [("gone".to_string(), "Pictures/2026".to_string()), ("new".to_string(), "Pictures/2026".to_string())]);
    folders::seen_all(&b.c()).unwrap();
    assert_eq!(b.news().len(), 1, "that one takes the owner's word");
    folders::seen(&b.c(), "p", "gone", "Pictures/2026").unwrap();
    assert!(b.news().is_empty());
    assert_eq!(b.folder("Pictures").gone, 0);
}

#[test]
fn a_file_that_comes_back_was_never_gone() {
    let b = bench("back");
    b.mv("p", "Pictures/2026/c.jpg", "../c.jpg");
    b.scan("p");
    assert_eq!(b.told("gone", "Pictures/2026").open, 1);
    b.mv("p", "../c.jpg", "Pictures/2026/c.jpg");
    b.scan("p");
    assert!(b.news().is_empty());
}

#[test]
fn a_folder_moved_on_a_device_moves_on_the_vault() {
    let b = bench("moved");
    b.mv("p", "Pictures/2025", "Pictures/Summer 2025");
    b.scan("p");
    let r = b.told("moved", "Pictures/Summer 2025");
    assert_eq!((r.files, r.follow, r.from.as_str()), (2, 2, "Pictures/2025"));
    assert!(!b.news().iter().any(|r| r.what == "gone" || r.what == "new"));

    // Decided while the vault is away: no second copy is proposed meanwhile.
    b.away("v");
    let todo = folders::follow(&b.c(), &b.locs(), "p", "Pictures/Summer 2025").unwrap();
    plan::rebuild(&b.db).unwrap();
    assert_eq!(todo.len(), 2);
    let asked: Vec<Action> = b.actions().into_iter().filter(|a| a.target_rel.starts_with("Pictures/Summer")).collect();
    assert!(asked.len() == 2 && asked.iter().all(|a| a.kind == "move" && a.status == "approved"), "{asked:#?}");
    assert_eq!(b.folder("Pictures/Summer 2025").going, 2);
    assert_eq!(b.told("moved", "Pictures/Summer 2025").follow, 0);
    b.back("v");
    b.scan("v");
    b.carry_out(&todo);
    assert!(b.at("v", "Pictures/Summer 2025/a.jpg").exists() && !b.at("v", "Pictures/2025/a.jpg").exists());
    assert!(b.trashed("v").is_empty());
    assert_eq!(b.folder("Pictures/Summer 2025").safe, 2);
}

/// Two files fit: nobody can tell which one moved.
#[test]
fn a_move_that_is_not_clear_is_not_claimed() {
    let b = Bench::new("unclear", &[("p", "device")]);
    b.put("p", "Music/one/track.mp3", b"same size", T);
    b.scan("p");
    fs::remove_file(b.at("p", "Music/one/track.mp3")).unwrap();
    b.put("p", "Music/two/track.mp3", b"same size", T);
    b.put("p", "Music/six/track.mp3", b"same size", T);
    b.scan("p");
    assert_eq!(b.told("gone", "Music/one").files, 1);
    assert!(!b.news().iter().any(|r| r.what == "moved"));
}

#[test]
fn files_gone_from_a_device_can_be_put_back() {
    let b = bench("putback");
    fs::remove_dir_all(b.at("p", "Pictures/2025")).unwrap();
    b.scan("p");
    let todo = folders::put_back(&b.c(), &b.locs(), "p", "Pictures/2025").unwrap();
    assert_eq!(todo.len(), 2);
    assert_eq!(b.told("gone", "Pictures/2025").going, 2);
    b.carry_out(&todo);
    assert_eq!(fs::read(b.at("p", "Pictures/2025/a.jpg")).unwrap(), b"picture a");
    assert!(b.at("v", "Pictures/2025/a.jpg").exists());
    assert!(b.news().is_empty());
    assert_eq!(b.folder("Pictures/2025").safe, 2);
    assert!(folders::put_back(&b.c(), &b.locs(), "v", "").is_err(), "not to a vault");
}

#[test]
fn a_folder_can_stay_where_it_is() {
    let b = bench("here");
    b.put("p", "Pictures/2026/.hidden/x.jpg", b"hidden", T);
    b.scan("p");
    b.away("v");
    assert_eq!(folders::back_up(&b.c(), "Pictures/2026", None).unwrap().len(), 2);
    folders::keep_here(&b.c(), &b.locs(), "Pictures/2026", true).unwrap();
    plan::rebuild(&b.db).unwrap();
    let f = b.folder("Pictures/2026");
    assert_eq!((f.here, f.new, f.going, f.kept_here), (2, 0, 0, true));
    assert!(!b.actions().iter().any(|a| a.source_rel.starts_with("Pictures/2026")), "called off");
    assert_eq!(b.folder("Documents").changed, 1, "nothing else");
    assert!(folders::keep_here(&b.c(), &b.locs(), "Pictures/2026/.hidden", false).is_err(), "the folder above decides");
    assert_eq!(b.folder("Pictures/2026").here, 2);
    folders::keep_here(&b.c(), &b.locs(), "Pictures/2026", false).unwrap();
    plan::rebuild(&b.db).unwrap();
    assert_eq!(b.folder("Pictures/2026").new, 2);
    assert!(routines::list_raw(&b.c()).unwrap().iter().all(|r| r.action.kind != "skip"));
    assert!(folders::keep_here(&b.c(), &b.locs(), "", true).is_err());
}

/// What the app does itself is not news, nor what the owner agreed to.
#[test]
fn only_what_happened_behind_the_apps_back_is_told() {
    let b = bench("own");
    b.carry_out(&folders::back_up(&b.c(), "", None).unwrap());
    b.scan("v");
    assert!(b.news().is_empty(), "{:#?}", b.news());
    db::upsert_file(&b.c(), "p", "Pictures/lost.jpg", 9, T, None, "t").unwrap();
    news::lost(&b.c(), "p", &db::files_index(&b.c(), "p").unwrap()["pictures/lost.jpg"], "2026").unwrap();
    db::delete_file(&b.c(), "p", "Pictures/lost.jpg").unwrap();
    assert_eq!(b.news().len(), 1);
    news::settle(&b.c(), "p", true).unwrap();
    assert!(b.news().is_empty());
}

#[test]
fn twice_counts_the_copy_that_would_go() {
    let b = Bench::new("twice-folders", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Pictures/Trip/1.jpg", b"one", T);
    b.put("a", "Second copies/Trip/1.jpg", b"one", T);
    b.put("b", "Music/s.mp3", b"song", T);
    b.put("a", "Music/s.mp3", b"song", T);
    b.scan_all(ScanMode::Staged);
    let all = folders::twice(&b.c()).unwrap();
    assert_eq!(all.iter().map(|f| (f.folder.as_str(), f.scope.as_str(), f.files)).collect::<Vec<_>>(), [("Music", "vaults", 1), ("Second copies/Trip", "within", 1)]);
}

/// "Back up all new" on a drive, and the history of a folder afterwards.
#[test]
fn all_that_is_new_on_a_drive_goes_in_one_step() {
    let b = bench("allnew");
    b.put("p", "Music/x.mp3", b"song", T);
    b.put("p", "Pictures/2026/Trip/d.jpg", b"picture d", T);
    b.put("p", "Documents/letter.txt", b"third version", T + 500);
    b.comes("p");
    let todo = folders::back_up(&b.c(), "", Some(("p", folders::ALL))).unwrap();
    let mut rels: Vec<&str> = todo.iter().map(|a| a.target_rel.as_str()).collect();
    rels.sort();
    assert_eq!(rels, ["Documents/letter.txt", "Music/x.mp3", "Pictures/2026/Trip/d.jpg"], "c.jpg was there before");
    b.carry_out(&todo);
    let of = |f: &str| db::list_changes(&b.c(), None, None, Some(f), 100).unwrap().len();
    assert_eq!((of("Pictures"), of("pictures/2026/trip/D.jpg"), of("Pict"), of("Documents")), (1, 1, 0, 1));
}
