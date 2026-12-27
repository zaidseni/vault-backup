//! Planning with drives away and acting when they are back, end to end on
//! temporary folders: a "drive" is a folder that is renamed to take it away.

use crate::apply::apply;
use crate::db::{self, Db};
use crate::engine::EngineOptions;
use crate::locations::TRASH_DIR;
use crate::models::*;
use crate::scan::{scan_location_mode, NoSink, ScanMode};
use crate::{approvals, fresh, keep, keep_on, library, plan, planned, ready};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

pub const T: i64 = 1_700_000_000;

pub struct Bench {
    pub dir: PathBuf,
    pub db: Db,
    ids: Vec<String>,
}

impl Bench {
    pub fn new(tag: &str, drives: &[(&str, &str)]) -> Bench {
        let dir = std::env::temp_dir().join(format!("vault-backup-offline-{tag}-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        for (id, kind) in drives {
            let root = dir.join(id);
            fs::create_dir_all(&root).unwrap();
            db::insert_location(&c, &Location { id: id.to_string(), name: id.to_uppercase(), kind: kind.to_string(), root_path: root.to_string_lossy().into(), created_at: db::now(), ..Default::default() }).unwrap();
        }
        Bench { dir, db, ids: drives.iter().map(|d| d.0.to_string()).collect() }
    }
    pub fn c(&self) -> rusqlite::Connection {
        self.db.conn().unwrap()
    }
    pub fn at(&self, id: &str, rel: &str) -> PathBuf {
        self.dir.join(id).join(rel)
    }
    pub fn put(&self, id: &str, rel: &str, bytes: &[u8], mtime: i64) {
        let p = self.at(id, rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, bytes).unwrap();
        fs::File::options().write(true).open(&p).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(mtime as u64)).unwrap();
    }
    /// The drives as they are right now.
    pub fn locs(&self) -> Vec<Location> {
        crate::rules::resolved_locations(&self.c()).unwrap()
    }
    pub fn loc(&self, id: &str) -> Location {
        self.locs().into_iter().find(|l| l.id == id).unwrap()
    }
    /// Pull a drive. `edit` gets the folder it hides in, to change things.
    pub fn away(&self, id: &str) {
        fresh::unmark(&self.loc(id));
        fs::rename(self.dir.join(id), self.dir.join(format!("{id}-away"))).unwrap();
    }
    /// Plug it in again, not scanned yet.
    pub fn back(&self, id: &str) {
        fs::rename(self.dir.join(format!("{id}-away")), self.dir.join(id)).unwrap();
        fresh::unmark(&self.loc(id));
    }
    pub fn scan(&self, id: &str) {
        self.scan_as(id, ScanMode::Quick);
    }
    pub fn scan_as(&self, id: &str, mode: ScanMode) {
        scan_location_mode(&self.db, &NoSink, "scan", &self.loc(id), mode, Arc::default());
        plan::rebuild(&self.db).unwrap();
    }
    pub fn scan_all(&self, mode: ScanMode) {
        self.ids.iter().for_each(|id| self.scan_as(id, mode));
    }
    pub fn plan(&self, sources: &[&str], dest: &str, is_move: bool) -> PlannedReport {
        let s: Vec<String> = sources.iter().map(|s| s.to_string()).collect();
        let r = planned::plan(&self.c(), &self.locs(), &s, dest, is_move).unwrap();
        plan::rebuild(&self.db).unwrap();
        r
    }
    pub fn go(&self, target: &str) {
        apply(&self.db, &NoSink, &self.loc(target), Arc::default(), Arc::default(), &EngineOptions::default());
        plan::rebuild(&self.db).unwrap();
    }
    pub fn actions(&self) -> Vec<Action> {
        db::list_actions(&self.c(), None, None, 1000).unwrap()
    }
    pub fn one(&self, target_rel: &str) -> Action {
        let all = self.actions();
        all.iter().find(|a| a.target_rel == target_rel).unwrap_or_else(|| panic!("{target_rel} not in {all:#?}")).clone()
    }
    pub fn state(&self, target_rel: &str) -> (String, String) {
        let a = self.one(target_rel);
        (a.status, a.fault.unwrap_or_default())
    }
    pub fn approve(&self, a: &Action) {
        db::set_actions_status(&self.c(), &[a.id], "approved").unwrap();
    }
    pub fn trashed(&self, id: &str) -> Vec<String> {
        let mut v: Vec<String> = walkdir::WalkDir::new(self.at(id, TRASH_DIR)).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file()).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| !n.starts_with('.')).collect();
        v.sort();
        v
    }
    pub fn report(&self, came: &[&str]) -> ReadyReport {
        ready::report(&self.c(), &self.locs(), &came.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap()
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn v(id: &str, rel: &str) -> String {
    planned::virtual_path(id, rel)
}

/// The whole of part one: a plan made with both drives away survives a
/// restart, and each file is judged by what the scan finds.
#[test]
fn a_plan_made_offline_is_checked_file_by_file_when_the_drives_come() {
    let b = Bench::new("whole", &[("a", "vault"), ("b", "vault")]);
    for n in ["same", "edited", "gone", "moved"] {
        b.put("a", &format!("Music/Set/{n}.mp3"), n.as_bytes(), T);
    }
    b.put("b", "Pictures/x.jpg", b"x", T);
    b.scan_all(ScanMode::Quick);
    b.away("a");
    b.away("b");

    // The copier shows a drive that is away from the catalog.
    let root = crate::files::list_dir(&b.c(), "").unwrap();
    assert!(root.entries.iter().any(|e| e.away && e.path == v("a", "") && e.name.starts_with("A")));
    let set = planned::list_dir(&b.c(), &v("a", "Music/Set")).unwrap();
    assert_eq!(set.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["edited.mp3", "gone.mp3", "moved.mp3", "same.mp3"]);
    assert_eq!((set.away.as_deref(), set.parent.as_deref()), (Some("A"), Some(v("a", "Music").as_str())));

    let r = b.plan(&[&v("a", "Music/Set")], &v("b", "Copies"), false);
    assert_eq!((r.planned, r.conflicts, r.needs.len()), (4, 0, 2), "{r:?}");
    let restarted = Db::open(&b.dir.join("data")).unwrap();
    assert_eq!(db::list_actions(&restarted.conn().unwrap(), Some("approved"), Some("b"), 10).unwrap().len(), 4, "kept across a restart");

    // While away: one file edited, one deleted, one moved elsewhere.
    let hidden = b.dir.join("a-away");
    fs::write(hidden.join("Music/Set/edited.mp3"), b"edited, and longer").unwrap();
    fs::remove_file(hidden.join("Music/Set/gone.mp3")).unwrap();
    fs::create_dir_all(hidden.join("Music/Other")).unwrap();
    fs::rename(hidden.join("Music/Set/moved.mp3"), hidden.join("Music/Other/moved.mp3")).unwrap();

    // One of two drives: nothing can start, and it says what is missing.
    b.back("a");
    b.go("b");
    b.scan("a");
    let r = b.report(&["a"]);
    assert_eq!((r.ready, r.waiting.clone()), (0, vec![WaitingFor { what: "B".into(), files: 1 }]));
    assert_eq!(b.state("Copies/Set/edited.mp3"), ("pending".into(), "changed".into()));
    assert_eq!(b.state("Copies/Set/gone.mp3"), ("void".into(), "gone".into()));
    let moved = b.one("Copies/Set/moved.mp3");
    assert_eq!((moved.status.as_str(), moved.fault.as_deref(), moved.source_rel.as_str()), ("pending", Some("moved"), "Music/Other/moved.mp3"), "followed, and asks");
    let mut kinds: Vec<(String, i64)> = r.faults.iter().map(|f| (f.kind.clone(), f.files)).collect();
    kinds.sort();
    assert_eq!(kinds, [("changed".into(), 1), ("gone".into(), 1), ("moved".into(), 1)]);

    // Here, but not looked at since it came.
    b.back("b");
    b.go("b");
    assert!(!b.at("b", "Copies").exists(), "nothing is written before the scan");
    assert_eq!(b.report(&["b"]).waiting[0].what, "a scan of B");
    b.scan("b");
    let r = b.report(&["a", "b"]);
    assert_eq!((r.ready, r.copies, r.targets.clone()), (1, 1, vec!["b".to_string()]));
    assert!(!b.at("b", "Copies").exists(), "and nothing before the owner says go");
    b.go("b");
    assert_eq!(fs::read(b.at("b", "Copies/Set/same.mp3")).unwrap(), b"same");
    assert_eq!(fs::read_dir(b.at("b", "Copies/Set")).unwrap().count(), 1, "only the file that was approved as it is");
    // A new look at the changed one is a new approval, for the new file.
    b.approve(&b.one("Copies/Set/edited.mp3"));
    b.go("b");
    assert_eq!(fs::read(b.at("b", "Copies/Set/edited.mp3")).unwrap(), b"edited, and longer");
}

/// The disk has the last word: a change after the scan stops the copy too.
#[test]
fn a_file_changed_after_the_scan_is_not_copied_on_the_old_approval() {
    let b = Bench::new("late", &[("a", "device"), ("b", "vault")]);
    b.put("a", "Pictures/x.jpg", b"first", T);
    b.scan_all(ScanMode::Quick);
    b.approve(&b.one("Pictures/x.jpg"));
    b.put("a", "Pictures/x.jpg", b"other", T + 500);
    b.go("b");
    assert!(!b.at("b", "Pictures/x.jpg").exists());
    assert_eq!(b.state("Pictures/x.jpg"), ("pending".into(), "changed".into()));
    // Something appeared at the destination since.
    b.approve(&b.one("Pictures/x.jpg"));
    b.put("b", "Pictures/x.jpg", b"mine!", T - 900);
    b.go("b");
    assert_eq!(fs::read(b.at("b", "Pictures/x.jpg")).unwrap(), b"mine!");
}

/// Erasing needs both drives, connected and scanned, and both files as they
/// were approved.
#[test]
fn a_duplicate_is_erased_only_with_both_drives_here_and_scanned() {
    let b = Bench::new("erase", &[("a", "vault"), ("b", "vault")]);
    for id in ["a", "b"] {
        b.put(id, "Music/one.mp3", b"one one one", T);
        b.put(id, "Music/two.mp3", b"two two two", T);
    }
    b.scan_all(ScanMode::Deep);
    let (goes, stays) = (b.one("Music/one.mp3").target_location_id, b.one("Music/one.mp3").source_location_id);
    assert_eq!(db::set_actions_status_for_vault(&b.c(), &goes, "pending", "approved").unwrap(), 2);
    b.away(&stays);
    b.go(&goes);
    assert!(b.at(&goes, "Music/one.mp3").exists(), "the kept copy is away");
    assert!(b.one("Music/one.mp3").note.unwrap().contains(&format!("waiting for {}", stays.to_uppercase())));
    // The copy that was to stay is replaced by something else of its size.
    let hidden = b.dir.join(format!("{stays}-away")).join("Music/two.mp3");
    fs::write(&hidden, b"TWO TWO TWO").unwrap();
    b.back(&stays);
    b.go(&goes);
    assert!(b.at(&goes, "Music/one.mp3").exists(), "here, but not scanned");
    b.scan(&stays);
    b.go(&goes);
    assert!(!b.at(&goes, "Music/one.mp3").exists());
    assert_eq!(b.trashed(&goes), ["one.mp3"], "in the trash, not gone");
    assert_eq!(fs::read(b.at(&goes, "Music/two.mp3")).unwrap(), b"two two two", "the only one left of its kind");
}

/// Two drives worked on at once, each told to erase its copy for the sake of
/// the other's: one of the two always stays.
#[test]
fn opposite_erases_never_take_both_copies() {
    let b = Bench::new("race", &[("a", "vault"), ("b", "vault")]);
    let name = |i: usize| format!("Music/{i:03}.mp3");
    for i in 0..60 {
        b.put("a", &name(i), format!("song {i}").as_bytes(), T);
        b.put("b", &name(i), format!("song {i}").as_bytes(), T);
    }
    b.scan_all(ScanMode::Deep);
    // No screen can produce this any more; the last guard is tested anyway.
    let c = b.c();
    let erase = |t: &str, s: &str, i: usize| NewAction { kind: "delete".into(), target_location_id: t.into(), target_rel: name(i), source_location_id: s.into(), source_rel: name(i), size: 1, proof: "same".into(), ..Default::default() };
    let both: Vec<NewAction> = (0..60).flat_map(|i| [erase("a", "b", i), erase("b", "a", i)]).collect();
    db::replace_pending_actions(&c, &both).unwrap();
    let ids: Vec<i64> = b.actions().iter().map(|a| a.id).collect();
    db::set_actions_status(&c, &ids, "approved").unwrap();
    let (la, lb) = (b.loc("a"), b.loc("b"));
    std::thread::scope(|s| {
        for l in [&la, &lb] {
            s.spawn(|| apply(&b.db, &NoSink, l, Arc::default(), Arc::default(), &EngineOptions::default()));
        }
    });
    for i in 0..60 {
        assert!(b.at("a", &name(i)).exists() ^ b.at("b", &name(i)).exists(), "{} must be on exactly one drive", name(i));
    }
}

/// Both sides follow the same choice, whichever way it is made, and the
/// planner never asks for the copy the Library keeps.
#[test]
fn the_planner_and_the_library_keep_the_same_copy() {
    let b = Bench::new("rule", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Music/x.mp3", b"same song", T + 100);
    b.put("b", "Music/x.mp3", b"same song", T);
    b.put("a", "Old/y.mp3", b"another song", T);
    b.put("b", "Music/y.mp3", b"another song", T);
    b.scan_all(ScanMode::Deep);
    let opts = DedupOptions { scope: "vaults".into(), ..Default::default() };
    let kept = |rel: &str| {
        plan::rebuild(&b.db).unwrap();
        let rep = library::dedup_pairs(&b.c(), &opts, &b.locs(), 100).unwrap();
        let lib: Vec<String> = rep.pairs.iter().filter(|p| p.sample.iter().any(|s| s.keep_rel.ends_with(rel) || s.other_rel.ends_with(rel))).map(|p| p.keep_location_id.clone()).collect();
        let planned: Vec<String> = b.actions().into_iter().filter(|a| a.kind == "delete" && a.target_rel.ends_with(rel)).map(|a| a.source_location_id).collect();
        assert_eq!((lib.len(), &lib), (1, &planned), "one answer for {rel}");
        lib[0].clone()
    };
    assert_eq!(kept("x.mp3"), "b", "the oldest");
    keep::set_order(&b.c(), &["a".into(), "b".into()], false).unwrap();
    assert_eq!((kept("x.mp3"), kept("y.mp3")), ("a".into(), "a".into()), "the first drive of the order");
    db::set_folder_vault(&b.c(), "Music", Some("b")).unwrap();
    assert_eq!((kept("x.mp3"), kept("y.mp3")), ("b".into(), "b".into()), "the folder's vault comes first");
    // A choice for two folders; erases the other way round are withdrawn.
    let asked = library::dedup_pairs(&b.c(), &opts, &b.locs(), 100).unwrap().pairs.into_iter().find(|p| p.other_folder == "Music").unwrap();
    library::dedup_erase(&b.c(), &opts, &b.locs(), &[DupPick { key: asked.key, files: None, stamp: None }]).unwrap();
    b.approve(&b.one("Music/x.mp3"));
    keep::set_pair(&b.c(), ("a", "Music"), ("b", "Music")).unwrap();
    assert_eq!((kept("x.mp3"), kept("y.mp3")), ("a".into(), "b".into()), "only for those two folders");
    let x = b.one("Music/x.mp3");
    assert_eq!((x.target_location_id.as_str(), x.status.as_str()), ("b", "pending"), "the approval was for the opposite");
    keep::forget_pair(&b.c(), ("b", "Music"), ("a", "Music")).unwrap();
    assert_eq!(kept("x.mp3"), "b");
}

/// Identical, likely the same, or different versions: only the first two are
/// duplicates, and the third takes a decision per folder.
#[test]
fn copies_are_told_apart_from_versions() {
    let b = Bench::new("proof", &[("a", "vault"), ("b", "vault")]);
    let mut big = vec![7u8; 400_000];
    b.put("a", "Videos/same.mp4", &big, T);
    b.put("b", "Videos/same.mp4", &big, T);
    b.put("a", "Videos/middle.mp4", &big[..399_000], T);
    big[200_000] = 8;
    b.put("b", "Videos/middle.mp4", &big[..399_000], T);
    b.put("a", "Documents/plan.docx", b"version 1", T);
    b.put("b", "Documents/plan.docx", b"version 2, longer", T + 86_400);
    b.scan_all(ScanMode::Staged);
    let opts = DedupOptions { scope: "vaults".into(), ..Default::default() };
    let pairs = || library::dedup_pairs(&b.c(), &opts, &b.locs(), 100).unwrap().pairs;
    let p = pairs();
    assert_eq!((p.len(), p[0].files, p[0].likely), (1, 2, 2), "size, start and end agree; not read in full: {p:#?}");
    assert!(b.actions().iter().filter(|a| a.kind == "delete").all(|a| a.proof == "likely"));

    // Reading both tells the look-alike from the copy.
    b.scan_all(ScanMode::Deep);
    let p = pairs();
    assert_eq!((p.len(), p[0].files, p[0].likely, p[0].sample[0].proof.as_str()), (1, 1, 0, "same"), "{p:#?}");
    let versions = || library::versions(&b.c(), &opts, &b.locs(), 100).unwrap();
    let ver = versions();
    assert_eq!(ver.iter().map(|x| (x.folder.as_str(), x.files)).collect::<Vec<_>>(), [("Documents", 1), ("Videos", 1)]);
    assert_eq!((ver[0].a_newer, ver[0].b_newer), (0, 1));
    assert!(b.actions().iter().all(|a| a.kind != "delete" || a.target_rel == "Videos/same.mp4"), "a version is never proposed for erasing");

    // The owner decides: the newer one stays, and the erase takes its own click.
    assert_eq!(library::decide_versions(&b.c(), &opts, &b.locs(), &ver[0].key, "newer").unwrap(), 1);
    let doc = b.one("Documents/plan.docx");
    assert_eq!((doc.target_location_id.as_str(), doc.proof.as_str(), doc.status.as_str()), ("a", "different", "pending"));
    db::set_actions_status_for_vault(&b.c(), "a", "pending", "approved").unwrap();
    assert_eq!(b.one("Documents/plan.docx").status, "pending", "never part of a bulk approval");
    b.approve(&doc);
    b.go("a");
    assert!(!b.at("a", "Documents/plan.docx").exists());
    assert_eq!(fs::read(b.at("b", "Documents/plan.docx")).unwrap(), b"version 2, longer");
    // Keeping both settles it for good.
    library::decide_versions(&b.c(), &opts, &b.locs(), &ver[1].key, "both").unwrap();
    b.scan_all(ScanMode::Quick);
    assert!(versions().is_empty());
}

/// A likely copy that turns out to be another file loses its approval.
#[test]
fn an_approved_likely_copy_that_differs_is_not_erased() {
    let b = Bench::new("likely", &[("a", "vault"), ("b", "vault")]);
    let mut big = vec![7u8; 400_000];
    b.put("a", "Videos/m.mp4", &big, T);
    big[200_000] = 8;
    b.put("b", "Videos/m.mp4", &big, T);
    b.scan_all(ScanMode::Staged);
    let a = b.one("Videos/m.mp4");
    b.approve(&a);
    b.go(&a.target_location_id);
    assert!(b.at("a", "Videos/m.mp4").exists() && b.at("b", "Videos/m.mp4").exists());
    assert_eq!(b.state("Videos/m.mp4"), ("void".into(), "different".into()));
    assert_eq!(approvals::clear_void(&b.c(), Some(&a.target_location_id)).unwrap(), 1);
}

#[test]
fn a_planned_move_copies_first_and_keeps_the_original_in_the_trash() {
    let b = Bench::new("move", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Videos/Trip/1.mp4", b"one", T);
    b.put("a", "Videos/Trip/2.mp4", b"two", T);
    b.put("b", "Videos/2.mp4", b"another two", T + 5);
    b.scan_all(ScanMode::Quick);
    b.away("a");
    let r = b.plan(&[&v("a", "Videos/Trip/1.mp4"), &v("a", "Videos/Trip/2.mp4")], b.at("b", "Videos").to_str().unwrap(), true);
    assert_eq!((r.planned, r.conflicts, r.needs), (1, 1, vec!["A".to_string()]), "a different file is in the way of the second");
    assert_eq!(db::set_actions_status_for_vault(&b.c(), "b", "pending", "approved").unwrap(), 0, "which takes its own click");
    b.back("a");
    b.scan("a");
    b.go("b");
    assert_eq!(fs::read(b.at("b", "Videos/1.mp4")).unwrap(), b"one");
    assert!(!b.at("a", "Videos/Trip/1.mp4").exists());
    assert_eq!(b.trashed("a"), ["1.mp4"]);
    assert_eq!(fs::read(b.at("b", "Videos/2.mp4")).unwrap(), b"another two");
    b.approve(&b.one("Videos/2.mp4"));
    b.go("b");
    assert_eq!(fs::read(b.at("b", "Videos/2.mp4")).unwrap(), b"two");
    assert_eq!((b.trashed("a"), b.trashed("b")), (vec!["1.mp4".to_string(), "2.mp4".to_string()], vec!["2.mp4".to_string()]));
    assert!(!b.at("a", "Videos/Trip").exists() && b.at("a", "Videos").exists(), "the emptied folder goes, the standard one stays");

    // Within one drive a move is a rename, and can be undone.
    b.put("a", "Music/s.mp3", b"song", T);
    b.scan("a");
    b.away("a");
    b.plan(&[&v("a", "Music/s.mp3")], &v("a", "Music/New"), true);
    b.back("a");
    b.scan("a");
    b.go("a");
    assert_eq!(fs::read(b.at("a", "Music/New/s.mp3")).unwrap(), b"song");
    assert!(!b.at("a", "Music/s.mp3").exists());
    let c = b.c();
    let mut change = db::list_changes(&c, Some("a"), None, None, 1).unwrap().remove(0);
    assert_eq!(change.kind, "move");
    crate::undo::undo_one(&c, &b.locs(), &mut change, "undo").unwrap();
    assert_eq!(fs::read(b.at("a", "Music/s.mp3")).unwrap(), b"song");
}

#[test]
fn a_plan_by_hand_refuses_what_it_cannot_do() {
    let b = Bench::new("refuse", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Music/One/s.mp3", b"song", T);
    b.put("a", "Music/Two/s.mp3", b"song two", T);
    b.put("b", "Music/s.mp3", b"song", T);
    b.scan_all(ScanMode::Quick);
    let c = b.c();
    let locs = b.locs();
    let plan = |s: &[&str], d: &str| planned::plan(&c, &locs, &s.iter().map(|s| s.to_string()).collect::<Vec<_>>(), d, false);
    assert!(plan(&[&v("a", "Music")], &v("a", "Music/One")).unwrap_err().to_string().contains("into itself"));
    assert!(plan(&[&v("a", "")], &v("b", "")).unwrap_err().to_string().contains("whole drive"));
    assert!(plan(&["Q:\\elsewhere\\x"], &v("b", "")).unwrap_err().to_string().contains("not on a registered drive"));
    assert!(plan(&[&v("a", "Music/../../x")], &v("b", "")).is_err());
    assert_eq!(plan(&[&v("a", "Music/One/s.mp3")], &v("b", "Music")).unwrap().already, 1);
    let r = plan(&[&v("a", "Music/One/s.mp3"), &v("a", "Music/Two/s.mp3")], &v("b", "Both")).unwrap();
    assert_eq!((r.planned, r.skipped.len()), (1, 1), "one name, two files: {r:?}");
}

/// Connecting another drive must not swap an approved step for a new
/// question.
#[test]
fn an_approved_copy_stays_when_another_way_opens() {
    let b = Bench::new("route", &[("d", "device"), ("s", "staging"), ("v", "vault")]);
    b.put("d", "Pictures/x.jpg", b"photo", T);
    b.scan_all(ScanMode::Quick);
    b.away("v");
    plan::rebuild(&b.db).unwrap();
    let staged = b.one("Pictures/x.jpg");
    assert_eq!(staged.target_location_id, "s");
    b.approve(&staged);
    b.back("v");
    b.scan("v");
    let all = b.actions();
    assert_eq!(all.iter().map(|a| (a.target_location_id.as_str(), a.status.as_str())).collect::<Vec<_>>(), [("s", "approved")], "{all:#?}");
    // With only the vault here, the direct way is offered beside it.
    b.away("s");
    plan::rebuild(&b.db).unwrap();
    let mut all: Vec<(String, String)> = b.actions().into_iter().map(|a| (a.target_location_id, a.status)).collect();
    all.sort();
    assert_eq!(all, [("s".into(), "approved".into()), ("v".into(), "pending".into())]);
    // Once it is on the vault the staged step has nothing left to do.
    let direct = b.actions().into_iter().find(|a| a.target_location_id == "v").unwrap();
    b.approve(&direct);
    b.go("v");
    assert!(b.at("v", "Pictures/x.jpg").exists());
    assert!(b.actions().iter().all(|a| a.status == "done"), "{:#?}", b.actions());
}

/// Approvals from an older version say nothing about the file they were
/// given for: they are asked once more.
#[test]
fn approvals_from_an_older_catalog_are_confirmed_once() {
    let b = Bench::new("old", &[("a", "device"), ("b", "vault")]);
    b.put("a", "Pictures/x.jpg", b"photo", T);
    b.scan_all(ScanMode::Quick);
    b.approve(&b.one("Pictures/x.jpg"));
    let c = b.c();
    c.execute_batch("DROP TRIGGER actions_approved").unwrap();
    for col in ["proof", "fault", "ok_src_size", "ok_src_mtime", "ok_src_hash", "ok_dst_size", "ok_dst_mtime", "ok_dst_hash"] {
        c.execute_batch(&format!("ALTER TABLE actions DROP COLUMN {col}")).unwrap();
    }
    approvals::migrate(&c).unwrap();
    plan::rebuild(&b.db).unwrap();
    assert_eq!(b.state("Pictures/x.jpg"), ("pending".into(), "confirm".into()));
    b.approve(&b.one("Pictures/x.jpg"));
    b.go("b");
    assert!(b.at("b", "Pictures/x.jpg").exists());
}

/// Runs one apply with `during` called once, on the first progress report
/// after the plan was looked at (from then on the total is known).
struct During<F: Fn()>(std::sync::Once, F);
impl<F: Fn() + Send + Sync + 'static> crate::scan::Sink for During<F> {
    fn scan(&self, _: &crate::models::ScanProgress) {}
    fn job(&self, _: &JobProgress) {}
    fn apply(&self, p: &JobProgress) {
        if p.files_total > 0 {
            self.0.call_once(|| (self.1)());
        }
    }
}

/// Two phones with a photo of the same name: one gets the place, the other
/// is asked about, and never is one recorded as copied that is not there.
#[test]
fn two_files_for_one_place_never_run_together() {
    let b = Bench::new("place", &[("p", "device"), ("q", "device"), ("v", "vault")]);
    let name = |i: usize| format!("Pictures/{i:03}.jpg");
    for i in 0..60 {
        b.put("p", &name(i), format!("photo P {i:03}").as_bytes(), T);
        b.put("q", &name(i), format!("photo Q {i:03}").as_bytes(), T + 60);
    }
    b.scan_all(ScanMode::Quick);
    db::set_actions_status_for_vault(&b.c(), "v", "pending", "approved").unwrap();
    assert_eq!(db::list_actions(&b.c(), Some("approved"), Some("v"), 500).unwrap().len(), 120);
    apply(&b.db, &NoSink, &b.loc("v"), Arc::default(), Arc::default(), &EngineOptions::default());
    for i in 0..60 {
        let rows: Vec<Action> = b.actions().into_iter().filter(|a| a.target_rel == name(i)).collect();
        let done: Vec<&Action> = rows.iter().filter(|a| a.status == "done").collect();
        assert_eq!(done.len(), 1, "{rows:#?}");
        let there = fs::read(b.at("v", &name(i))).unwrap();
        assert_eq!(there, fs::read(b.at(&done[0].source_location_id, &name(i))).unwrap(), "what is recorded is what is there");
        let other = rows.iter().find(|a| a.status != "done").unwrap();
        assert_eq!((other.status.as_str(), other.fault.as_deref(), other.proof.as_str()), ("pending", Some("in_way"), "in_way"));
    }
    assert_eq!(db::set_actions_status_for_vault(&b.c(), "v", "pending", "approved").unwrap(), 0, "replacing another file takes its own click");
}

/// A run can take hours. What the owner does meanwhile counts: a rejected
/// copy is not made, and a file they put there is not replaced.
#[test]
fn each_copy_is_checked_again_when_its_turn_comes() {
    let b = Bench::new("turn", &[("a", "device"), ("v", "vault")]);
    b.put("a", "Pictures/0-first.jpg", &vec![1u8; 2 << 20], T);
    for n in ["1-rejected", "2-taken", "3-edited", "4-fine"] {
        b.put("a", &format!("Pictures/{n}.jpg"), n.as_bytes(), T);
    }
    b.scan_all(ScanMode::Quick);
    db::set_actions_status_for_vault(&b.c(), "v", "pending", "approved").unwrap();
    let (db, id) = (b.db.clone(), b.one("Pictures/1-rejected.jpg").id);
    let (taken, edited) = (b.at("v", "Pictures/2-taken.jpg"), b.at("a", "Pictures/3-edited.jpg"));
    // Held before the first file until the owner has done all that.
    let pause = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let go_on = pause.clone();
    let sink = During(std::sync::Once::new(), move || {
        db::set_actions_status(&db.conn().unwrap(), &[id], "rejected").unwrap();
        fs::create_dir_all(taken.parent().unwrap()).unwrap();
        fs::write(&taken, b"mine").unwrap();
        fs::write(&edited, b"edited meanwhile").unwrap();
        go_on.store(false, std::sync::atomic::Ordering::Relaxed);
    });
    apply(&b.db, &sink, &b.loc("v"), Arc::default(), pause, &EngineOptions { parallel: 1, ..Default::default() });
    let v = |n: &str| b.at("v", &format!("Pictures/{n}.jpg"));
    assert!(v("0-first").exists() && v("4-fine").exists());
    assert!(!v("1-rejected").exists() && !v("3-edited").exists());
    assert_eq!(fs::read(v("2-taken")).unwrap(), b"mine");
    assert_eq!(b.state("Pictures/1-rejected.jpg").0, "rejected");
    assert_eq!(b.state("Pictures/2-taken.jpg"), ("pending".into(), "in_way".into()));
    assert_eq!(b.state("Pictures/3-edited.jpg"), ("pending".into(), "changed".into()));
    assert!(walkdir::WalkDir::new(b.at("v", "")).into_iter().flatten().all(|e| !crate::trash::is_unfinished(e.path())), "no half copies left");
}

/// A vault registered inside another names every file there twice.
#[test]
fn a_file_is_never_erased_as_its_own_duplicate() {
    let b = Bench::new("nested", &[("a", "vault"), ("a/Inner", "vault")]);
    b.put("a/Inner", "Music/x.mp3", b"the only one", T);
    b.scan_all(ScanMode::Deep);
    let mut tried = 0;
    for a in b.actions().into_iter().filter(|a| a.kind == "delete") {
        b.approve(&a);
        apply(&b.db, &NoSink, &b.loc(&a.target_location_id), Arc::default(), Arc::default(), &EngineOptions::default());
        tried += 1;
    }
    assert!(tried > 0, "the planner does propose it");
    assert!(b.at("a/Inner", "Music/x.mp3").exists());
    // Such a vault is not registered any more.
    let outer = [b.loc("a")];
    let found = |rel: &str| crate::locations::overlapping(&b.dir.join(rel), outer.iter()).is_some();
    assert!(found("a") && found("a/Inner") && found(""));
    fs::create_dir_all(b.dir.join("ab")).unwrap();
    assert!(!found("ab"), "next to it is fine");
}

/// A file that turns up where a planned copy should go is not swept aside
/// by "approve all".
#[test]
fn a_file_that_appears_in_the_way_takes_its_own_click() {
    let b = Bench::new("appears", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Music/x.mp3", b"song", T);
    b.scan_all(ScanMode::Quick);
    b.away("b");
    b.plan(&[&v("a", "Music/x.mp3")], &v("b", "New"), false);
    b.back("b");
    b.put("b", "New/x.mp3", b"newer, another song", T + 500);
    b.scan("b");
    assert_eq!(b.state("New/x.mp3"), ("pending".into(), "in_way".into()));
    db::set_actions_status_for_vault(&b.c(), "b", "pending", "approved").unwrap();
    assert_eq!(b.state("New/x.mp3").0, "pending");
    plan::rebuild(&b.db).unwrap();
    assert_eq!(b.one("New/x.mp3").proof, "in_way", "also after the next plan");
    b.approve(&b.one("New/x.mp3"));
    b.go("b");
    assert_eq!((fs::read(b.at("b", "New/x.mp3")).unwrap(), b.trashed("b")), (b"song".to_vec(), vec!["x.mp3".to_string()]));
}

/// Capitals SQLite does not know as equal, but Windows does.
#[test]
fn a_move_onto_itself_does_nothing() {
    let b = Bench::new("accents", &[("a", "vault")]);
    b.put("a", "Pictures/\u{e9}t\u{e9}/x.jpg", b"summer", T);
    b.scan("a");
    b.away("a");
    let r = b.plan(&[&v("a", "Pictures/\u{e9}t\u{e9}/x.jpg")], &v("a", "Pictures/\u{c9}t\u{e9}"), true);
    assert_eq!((r.planned, r.conflicts, r.already), (0, 0, 1));
    // A trailing dot gets past every comparison of names.
    let r = b.plan(&[&v("a", "Pictures/\u{e9}t\u{e9}/x.jpg")], &v("a", "Pictures/\u{e9}t\u{e9}."), true);
    b.back("a");
    b.scan("a");
    for _ in 0..2 {
        for a in b.actions().into_iter().filter(|a| a.kind == "move" && a.status == "pending") {
            b.approve(&a);
        }
        b.go("a");
    }
    assert_eq!(r.planned, 1);
    assert_eq!(fs::read(b.at("a", "Pictures/\u{e9}t\u{e9}/x.jpg")).unwrap(), b"summer");
    assert!(b.trashed("a").is_empty());
}

/// A move that cannot finish puts back the file it was to replace; one that
/// did can be undone, both files included.
#[test]
fn a_move_over_a_file_can_fail_and_be_undone_without_loss() {
    use std::os::windows::fs::OpenOptionsExt;
    let b = Bench::new("over", &[("a", "vault")]);
    b.put("a", "Music/x.mp3", b"mine", T);
    b.put("a", "Music/New/x.mp3", b"the other", T + 900);
    b.scan("a");
    b.plan(&[&v("a", "Music/x.mp3")], &v("a", "Music/New"), true);
    b.approve(&b.one("Music/New/x.mp3"));
    // Open in another program that does not share it.
    let held = fs::File::options().read(true).share_mode(1).open(b.at("a", "Music/x.mp3")).unwrap();
    b.go("a");
    drop(held);
    assert_eq!(fs::read(b.at("a", "Music/New/x.mp3")).unwrap(), b"the other");
    assert_eq!(fs::read(b.at("a", "Music/x.mp3")).unwrap(), b"mine");
    assert_eq!(b.one("Music/New/x.mp3").status, "failed");
    b.approve(&b.one("Music/New/x.mp3"));
    b.go("a");
    assert_eq!(fs::read(b.at("a", "Music/New/x.mp3")).unwrap(), b"mine");
    let c = b.c();
    assert_eq!(db::count_changes_in_trash(&c, "a", None).unwrap(), 1, "emptying the trash warns about it");
    let mut change = db::list_changes(&c, Some("a"), None, None, 1).unwrap().remove(0);
    crate::undo::undo_one(&c, &b.locs(), &mut change, "undo").unwrap();
    assert_eq!(fs::read(b.at("a", "Music/x.mp3")).unwrap(), b"mine");
    assert_eq!(fs::read(b.at("a", "Music/New/x.mp3")).unwrap(), b"the other");
}

/// Approved as a likely copy, then the scan reads both ends and they differ.
#[test]
fn an_approved_erase_never_vanishes_without_a_word() {
    let b = Bench::new("silent", &[("a", "vault"), ("b", "vault")]);
    let mut big = vec![7u8; 400_000];
    b.put("a", "Videos/m.mp4", &big, T);
    big[0] = 8;
    b.put("b", "Videos/m.mp4", &big, T);
    b.scan_all(ScanMode::Quick);
    b.approve(&b.one("Videos/m.mp4"));
    b.scan_all(ScanMode::Staged);
    assert_eq!(b.state("Videos/m.mp4"), ("void".into(), "different".into()));
}

#[test]
fn work_for_a_removed_drive_goes_with_it() {
    let b = Bench::new("removed", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Music/x.mp3", b"song", T);
    b.scan_all(ScanMode::Quick);
    b.plan(&[&v("a", "Music/x.mp3")], &v("b", "New"), false);
    assert!(approvals::has_work(&b.c(), "a").unwrap());
    db::delete_location(&b.c(), "b").unwrap();
    assert!(!approvals::has_work(&b.c(), "a").unwrap());
    let out = format!("{}\\..\\elsewhere", b.dir.join("a").display());
    assert!(planned::plan(&b.c(), &b.locs(), &[v("a", "Music/x.mp3")], &out, false).is_err(), "never out of the drive");
}

/// Kept on a drive that has no copy yet: copied and read back first, and
/// only then do the old ones go, on the one approval.
#[test]
fn keeping_on_a_third_drive_copies_first_and_then_lets_the_old_ones_go() {
    use keep_on::{arrived, groups_of, keep_on, To};
    let b = Bench::new("third", &[("a", "vault"), ("b", "vault"), ("c", "vault")]);
    for n in ["one", "two", "three"] {
        b.put("a", &format!("Music/Set/{n}.mp3"), n.as_bytes(), T);
        b.put("b", &format!("Music/Set/{n}.mp3"), n.as_bytes(), T);
    }
    b.put("c", "Music/Set/three.mp3", b"another song", T);
    b.scan_all(ScanMode::Deep);
    let choose = |ids: &[i64], to: To| {
        let r = keep_on(&b.c(), &b.locs(), &groups_of(&b.c(), ids).unwrap(), to);
        plan::rebuild(&b.db).unwrap();
        r
    };
    let ids = |status: &str| db::list_actions(&b.c(), Some(status), None, 100).unwrap().iter().map(|a| a.id).collect::<Vec<_>>();
    let r = choose(&ids("pending"), To::Drive("c", None)).unwrap();
    assert_eq!((r.files, r.copies, r.bytes, r.blocked), (0, 2, 6, 1), "another file has the place of the third: {r:?}");
    let rows = review_rows(&b);
    let row = rows.iter().find(|r| r.places.len() == 3).unwrap();
    assert_eq!((row.files.len(), row.places[2].name.as_str(), row.places[2].coming, row.stays), (2, "C", true, 2));
    assert_eq!(b.actions().iter().filter(|a| a.kind == "delete").count(), 1, "none is proposed for those on their way");

    // Find says the same, and asks for no erase of them.
    let opts = DedupOptions { scope: "vaults".into(), ..Default::default() };
    let pair = library::dedup_pairs(&b.c(), &opts, &b.locs(), 10).unwrap().pairs.remove(0);
    assert_eq!((pair.going_to.as_deref(), pair.files, pair.proposed), (Some("C"), 3, 3));
    assert_eq!(library::dedup_erase(&b.c(), &opts, &b.locs(), &[DupPick { key: pair.key.clone(), files: None, stamp: None }]).unwrap(), 0);
    assert_eq!(b.actions().iter().filter(|a| a.kind == "delete").count(), 1);

    // Back to a drive that has them, and to the third again.
    let copies = || db::list_actions(&b.c(), None, Some("c"), 100).unwrap().iter().map(|a| a.id).collect::<Vec<_>>();
    b.approve(&b.actions().into_iter().find(|a| a.kind == "copy").unwrap());
    choose(&copies(), To::Drive("b", None)).unwrap();
    assert!(copies().is_empty(), "the approved copy went with the choice");
    assert!(b.actions().iter().filter(|a| a.target_rel != "Music/Set/three.mp3").all(|a| a.kind == "delete" && a.target_location_id == "a" && a.status == "pending"));
    let two: Vec<i64> = b.actions().iter().filter(|a| a.target_rel != "Music/Set/three.mp3").map(|a| a.id).collect();
    choose(&two, To::Drive("c", None)).unwrap();
    db::set_actions_status(&b.c(), &copies(), "approved").unwrap();

    // The copy lands; B is away and keeps its files until it is back.
    b.away("b");
    apply(&b.db, &NoSink, &b.loc("c"), Arc::default(), Arc::default(), &EngineOptions { verify: false, ..Default::default() });
    assert!(b.at("a", "Music/Set/one.mp3").exists(), "the copy alone erases nothing");
    let follow = arrived(&b.c()).unwrap();
    assert_eq!(follow.len(), 4, "two files on two drives, approved with the copy");
    plan::rebuild(&b.db).unwrap();
    assert!(db::get_file(&b.c(), "c", "Music/Set/one.mp3").unwrap().unwrap().2.is_some(), "read back, whatever the setting");
    b.go("a");
    assert!(!b.at("a", "Music/Set/one.mp3").exists() && !b.at("a", "Music/Set/two.mp3").exists());
    assert_eq!(b.trashed("a").len(), 2);
    b.back("b");
    b.go("b");
    assert!(b.at("b", "Music/Set/one.mp3").exists(), "here, but not scanned");
    b.scan("b");
    b.go("b");
    assert_eq!(b.trashed("b").len(), 2);
    assert_eq!(fs::read(b.at("c", "Music/Set/one.mp3")).unwrap(), b"one");
    assert_eq!(fs::read(b.at("c", "Music/Set/three.mp3")).unwrap(), b"another song", "never touched");
    assert!(b.at("a", "Music/Set/three.mp3").exists() && b.at("b", "Music/Set/three.mp3").exists());
}

fn review_rows(b: &Bench) -> Vec<ReviewFolder> {
    crate::review::folders(&b.c(), Some("pending")).unwrap()
}

/// What can go wrong on the way: no room, a copy that spoils, a file that
/// came some other way, a different one in its place.
#[test]
fn a_third_drive_never_costs_a_file() {
    use keep_on::{arrived, groups_of, keep_on, To};
    let b = Bench::new("third2", &[("a", "vault"), ("b", "vault"), ("c", "vault"), ("p", "device")]);
    for n in ["one", "two", "six"] {
        b.put("a", &format!("Music/{n}.mp3"), n.as_bytes(), T);
        b.put("b", &format!("Music/{n}.mp3"), n.as_bytes(), T);
    }
    b.scan_all(ScanMode::Deep);
    let groups = |b: &Bench| groups_of(&b.c(), &b.actions().iter().map(|a| a.id).collect::<Vec<_>>()).unwrap();
    let mut full = b.locs();
    full.iter_mut().for_each(|l| l.free_bytes = Some(8));
    let e = keep_on(&b.c(), &full, &groups(&b), To::Drive("c", None)).unwrap_err().to_string();
    assert!(e.contains("does not have the room"), "{e}");
    assert!(keep_on(&b.c(), &b.locs(), &groups(&b), To::Drive("p", None)).unwrap_err().to_string().contains("vaults only"));
    assert!(b.c().query_row("SELECT COUNT(*) FROM keep_files", [], |r| r.get::<_, i64>(0)).unwrap() == 0, "all or nothing");

    keep_on(&b.c(), &b.locs(), &groups(&b), To::Drive("c", None)).unwrap();
    plan::rebuild(&b.db).unwrap();
    // The owner puts one there by hand, and a different file under another name.
    b.put("c", "Music/one.mp3", b"one", T);
    b.put("c", "Music/two.mp3", b"TWO", T + 50);
    b.scan_as("c", ScanMode::Deep);
    assert!(b.actions().iter().filter(|a| a.kind == "delete").all(|a| a.status == "pending"), "no copy of ours was approved: asked");
    let erases = |rel: &str| b.actions().into_iter().filter(|a| a.kind == "delete" && a.target_rel == rel).map(|a| (a.target_location_id, a.source_location_id)).collect::<Vec<_>>();
    let mut one = erases("Music/one.mp3");
    one.sort();
    assert_eq!(one, [("a".into(), "c".into()), ("b".into(), "c".into())]);
    assert!(erases("Music/two.mp3").iter().all(|(_, keeps)| keeps != "c"), "not a copy of these");

    // The copy arrives and is damaged before the old ones go.
    let six = b.actions().into_iter().find(|a| a.kind == "copy").unwrap();
    assert_eq!(six.target_rel, "Music/six.mp3");
    b.approve(&six);
    apply(&b.db, &NoSink, &b.loc("c"), Arc::default(), Arc::default(), &EngineOptions::default());
    b.put("c", "Music/six.mp3", b"SIX", T + 7);
    assert_eq!(arrived(&b.c()).unwrap().len(), 2);
    b.go("a");
    b.go("b");
    assert!(b.at("a", "Music/six.mp3").exists() && b.at("b", "Music/six.mp3").exists());
    assert!(b.trashed("a").is_empty() && b.trashed("b").is_empty());
}

/// Find's menu: the same choice, for the rows and files the filters show.
#[test]
fn find_chooses_the_drive_too() {
    let b = Bench::new("find", &[("a", "vault"), ("b", "vault"), ("c", "vault")]);
    for n in ["x.jpg", "y.jpg", "z.txt"] {
        b.put("a", &format!("Pictures/{n}"), n.as_bytes(), T);
        b.put("b", &format!("Pictures/{n}"), n.as_bytes(), T);
    }
    b.scan_all(ScanMode::Deep);
    let opts = DedupOptions { scope: "vaults".into(), ..Default::default() };
    let jpg = DedupOptions { filter: SearchFilter { extensions: vec!["jpg".into()], ..Default::default() }, ..opts.clone() };
    let pairs = |o: &DedupOptions| library::dedup_pairs(&b.c(), o, &b.locs(), 10).unwrap().pairs;
    let keep = |o: &DedupOptions, to: &str| {
        let picks: Vec<DupPick> = pairs(o).into_iter().map(|p| DupPick { key: p.key, files: None, stamp: None }).collect();
        let r = library::dedup_keep(&b.c(), o, &b.locs(), &picks, to).unwrap();
        plan::rebuild(&b.db).unwrap();
        r
    };
    let kept = |rel: &str| pairs(&opts).into_iter().find(|p| p.sample.iter().any(|s| s.other_rel.ends_with(rel))).map(|p| (p.keep_location_id, p.chosen)).unwrap();
    let first = kept("x.jpg").0;
    let other = if first == "a" { "b" } else { "a" };
    keep(&jpg, "other");
    assert_eq!((kept("x.jpg"), kept("z.txt")), ((other.to_string(), true), (first.clone(), false)), "what the filter hides is left as it was");
    assert_eq!(keep(&jpg, "c").copies, 2);
    assert_eq!(b.actions().iter().filter(|a| a.kind == "copy" && a.target_location_id == "c").count(), 2);
    keep(&opts, "recommended");
    assert_eq!((kept("x.jpg"), kept("z.txt")), ((first.clone(), false), (first.clone(), false)));
    // The whole row: the choice holds for a file that comes later.
    keep(&opts, "other");
    b.put("a", "Pictures/new.txt", b"later", T);
    b.put("b", "Pictures/new.txt", b"later", T);
    b.scan_all(ScanMode::Deep);
    assert_eq!(kept("new.txt"), (other.to_string(), true));
    assert_eq!(b.actions().iter().filter(|a| a.source_location_id == other).count(), 4, "and the planner follows");
}
