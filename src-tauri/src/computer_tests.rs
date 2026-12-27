//! This computer's folders, from the look to the copy and the freed space.

use crate::computer::{self, HOME};
use crate::db;
use crate::models::*;
use crate::offline_tests::Bench;
use crate::scan::ScanMode;
use std::fs;

const T: i64 = 1_700_000_000;

/// A user folder with two chosen folders, and a vault.
fn bench(tag: &str) -> Bench {
    let b = Bench::new(tag, &[("pc", "computer"), ("v", "vault")]);
    for f in ["Downloads", "Pictures"] {
        fs::create_dir_all(b.at("pc", f)).unwrap();
        choose(&b, f);
    }
    b
}

fn choose(b: &Bench, folder: &str) {
    computer::add_folder(&b.c(), &b.locs(), &b.at("pc", folder).to_string_lossy()).unwrap();
}

fn pick(rel: &str) -> Vec<ComputerPick> {
    vec![ComputerPick { location_id: "pc".into(), rel: rel.into() }]
}

fn view(b: &Bench) -> ComputerView {
    computer::view(&b.c(), &b.locs()).unwrap()
}

fn row(b: &Bench, folder: &str, name: &str) -> ComputerRow {
    computer::list(&b.c(), &b.locs(), "pc", folder).unwrap().into_iter().find(|r| r.name == name).unwrap_or_else(|| panic!("{name} is not in {folder}"))
}

fn stand(b: &Bench, folder: &str, name: &str) -> String {
    row(b, folder, name).stand
}

fn back_up(b: &Bench, rel: &str, folder: &str) -> PlannedReport {
    let r = computer::back_up(&b.c(), &b.locs(), &pick(rel), "v", folder).unwrap();
    crate::plan::rebuild(&b.db).unwrap();
    r
}

fn free(b: &Bench, rel: &str) -> PlannedReport {
    let r = computer::free(&b.c(), &b.locs(), &pick(rel)).unwrap();
    crate::plan::rebuild(&b.db).unwrap();
    r
}

fn on_record(b: &Bench) -> Vec<String> {
    let c = b.c();
    let mut st = c.prepare("SELECT rel_path FROM files WHERE location_id = 'pc' ORDER BY rel_path").unwrap();
    st.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
}

/// OFFLINE is one of the attributes of a cloud-only file, and one that can be
/// put on any file.
#[cfg(windows)]
fn to_the_cloud(b: &Bench, rel: &str) {
    let w = crate::engine::wide_verbatim(&b.at("pc", rel));
    assert_ne!(unsafe { windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(w.as_ptr(), 0x1000) }, 0);
}

#[test]
fn nothing_is_planned_moved_or_written_by_itself() {
    let b = bench("pc-quiet");
    for (i, f) in ["Downloads/a.pdf", "Downloads/Trip/b.jpg", "Pictures/c.jpg", "Documents/d.txt", "Pictures/same.jpg"].iter().enumerate() {
        b.put("pc", f, format!("file {i}").as_bytes(), T);
    }
    b.put("v", "Pictures/same.jpg", b"file 4", T);
    b.put("v", "Pictures/newer.jpg", b"newer", T + 500);
    b.put("pc", "Pictures/newer.jpg", b"older", T);
    b.scan_all(ScanMode::Quick);
    b.scan_all(ScanMode::Deep);
    assert!(b.actions().is_empty(), "{:#?}", b.actions());
    let mut top: Vec<String> = fs::read_dir(b.dir.join("pc")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    top.sort();
    assert_eq!(top, ["Documents", "Downloads", "Pictures"], "no marker, no standard folders, nothing sorted");
    // Its copy never counts as a second one.
    let dups = crate::library::dedup_pairs(&b.c(), &DedupOptions { scope: "within".into(), ..Default::default() }, &b.locs(), 100).unwrap();
    assert!(dups.pairs.is_empty());
}

#[test]
fn a_look_takes_names_only_and_only_in_the_chosen_folders() {
    let b = bench("pc-scope");
    for f in ["loose.txt", "Documents/private.txt", "AppData/x.dat", "Downloads/a.pdf", "Downloads/film.mkv.crdownload", "Downloads/x.tmp", "Pictures/Trip/c.jpg", "Downloads2/no.txt"] {
        b.put("pc", f, b"content", T);
    }
    // A device inside has a record of its own.
    b.put("pc", "Downloads/to Backup/Music/s.mp3", b"song", T);
    let c = b.c();
    db::insert_location(&c, &Location { id: "dev".into(), name: "Dev".into(), kind: "device".into(), root_path: b.at("pc", "Downloads/to Backup").to_string_lossy().into(), created_at: db::now(), ..Default::default() }).unwrap();
    // Whatever kind of scan is asked for, no content is read.
    b.scan_as("pc", ScanMode::Verify);
    assert_eq!(on_record(&b), ["Downloads/a.pdf", "Pictures/Trip/c.jpg"]);
    let read: i64 = c.query_row("SELECT COUNT(*) FROM files WHERE location_id = 'pc' AND (hash IS NOT NULL OR fingerprint IS NOT NULL)", [], |r| r.get(0)).unwrap();
    assert_eq!(read, 0);
}

#[test]
fn picked_files_go_to_the_vault_and_then_make_room() {
    let b = bench("pc-whole-way");
    b.put("pc", "Downloads/Trip/a.jpg", b"picture a", T);
    b.put("pc", "Downloads/Trip/day 2/b.jpg", b"picture b", T);
    b.put("pc", "Downloads/setup.exe", b"program", T);
    b.scan_all(ScanMode::Quick);
    assert_eq!(view(&b).folders[0].sums.new.files, 3);

    // Planned while the vault is away.
    b.away("v");
    let r = back_up(&b, "Downloads/Trip", "Pictures");
    assert_eq!((r.planned, r.needs.as_slice()), (2, &["V".to_string()][..]));
    assert_eq!(stand(&b, "Downloads/Trip", "a.jpg"), "planned");
    assert_eq!(view(&b).sums.new.files, 1);
    b.back("v");
    b.scan("v");
    b.go("v");
    assert_eq!(fs::read(b.at("v", "Pictures/Trip/day 2/b.jpg")).unwrap(), b"picture b");
    assert!(b.at("pc", "Downloads/Trip/a.jpg").exists(), "a copy, not a move");
    assert_eq!(stand(&b, "Downloads/Trip", "a.jpg"), "vault");
    let f = view(&b).folders.remove(0);
    assert_eq!((f.sums.vault.files, f.sums.can_free.files, f.sums.new.files), (2, 2, 1));

    // Only what is on the vault goes, although the whole folder is picked.
    let r = free(&b, "Downloads");
    assert_eq!((r.planned, r.already), (2, 1));
    assert!(b.at("pc", "Downloads/Trip/a.jpg").exists(), "nothing before it is started");
    b.go("pc");
    assert!(!b.at("pc", "Downloads/Trip/a.jpg").exists());
    assert!(b.at("pc", "Downloads/setup.exe").exists());
    assert_eq!(fs::read(b.at("v", "Pictures/Trip/a.jpg")).unwrap(), b"picture a");
    // In the trash, not gone, and the way back works.
    let batch = crate::trash::list(&b.dir.join("pc")).unwrap().remove(0);
    let there = b.dir.join("pc").join(crate::locations::TRASH_DIR).join(&batch.stamp);
    assert_eq!(fs::read(there.join("Downloads/Trip/a.jpg")).unwrap(), b"picture a");
    crate::trash::restore(&b.dir.join("pc"), "", &batch.stamp).unwrap();
    b.scan("pc");
    assert_eq!(stand(&b, "Downloads/Trip/day 2", "b.jpg"), "vault");
}

#[test]
fn a_file_that_only_looks_the_same_is_never_taken_off_the_computer() {
    let b = bench("pc-not-same");
    // Same name, size and date.
    b.put("pc", "Downloads/report.pdf", b"content ONE", T);
    b.put("v", "Documents/report.pdf", b"content TWO", T);
    b.scan_all(ScanMode::Quick);
    assert_eq!(stand(&b, "Downloads", "report.pdf"), "vault", "by the record they are alike");
    assert_eq!(free(&b, "Downloads").planned, 1);
    b.go("pc");
    assert_eq!(fs::read(b.at("pc", "Downloads/report.pdf")).unwrap(), b"content ONE");
    assert_ne!(b.one("Downloads/report.pdf").status, "done");
    // Both were read by then, and now the page knows better.
    assert_eq!(stand(&b, "Downloads", "report.pdf"), "new");
}

#[test]
fn the_copy_that_stays_must_stay() {
    let b = bench("pc-keeper");
    b.put("pc", "Downloads/a.pdf", b"the only two", T);
    b.put("v", "Documents/a.pdf", b"the only two", T);
    b.scan_all(ScanMode::Quick);
    // The vault's copy went meanwhile.
    free(&b, "Downloads/a.pdf");
    fs::remove_file(b.at("v", "Documents/a.pdf")).unwrap();
    b.go("pc");
    assert!(b.at("pc", "Downloads/a.pdf").exists());
    // A copy that is about to be erased or moved is not relied on either.
    b.put("v", "Documents/a.pdf", b"the only two", T);
    b.scan_all(ScanMode::Quick);
    b.c().execute("DELETE FROM actions", []).unwrap();
    b.c()
        .execute(
            "INSERT INTO actions(kind, target_location_id, target_rel, source_location_id, source_rel, status, created_at, updated_at) VALUES('move', 'v', 'Others/a.pdf', 'v', 'Documents/a.pdf', 'approved', '', '')",
            [],
        )
        .unwrap();
    let r = computer::free(&b.c(), &b.locs(), &pick("Downloads")).unwrap();
    assert_eq!((r.planned, r.skipped.len()), (0, 1));
}

#[test]
fn where_a_file_stands() {
    let b = bench("pc-stands");
    let big = vec![7u8; 2 << 20];
    b.put("pc", "Downloads/new.pdf", b"nowhere else", T);
    b.put("pc", "Downloads/dated.pdf", b"other date", T);
    b.put("v", "Others/Dated.PDF", b"other date", T + 90_000);
    b.put("pc", "Downloads/renamed.mkv", &big, T);
    b.put("v", "Movies/A film (2001).mkv", &big, T);
    b.put("pc", "Downloads/small.txt", b"same date, other name", T);
    b.put("v", "Others/tiny.txt", b"same date, other name", T);
    b.put("pc", "Downloads/there.pdf", b"on the vault", T);
    b.put("v", "Documents/deep/there.pdf", b"on the vault", T + 1);
    b.scan_all(ScanMode::Quick);
    let at = |n: &str| stand(&b, "Downloads", n);
    assert_eq!([at("new.pdf"), at("dated.pdf"), at("renamed.mkv"), at("small.txt"), at("there.pdf")], ["new", "maybe", "maybe", "new", "vault"]);
    assert_eq!(row(&b, "Downloads", "renamed.mkv").on, ["V: Movies/A film (2001).mkv"]);
    // A copy found damaged does not count.
    db::upsert_mismatch(&b.c(), "v", "Documents/deep/there.pdf", "x", "y").unwrap();
    assert_eq!(at("there.pdf"), "new");
    // Nor does one on a vault that this folder is a part of.
    b.c().execute("DELETE FROM mismatches", []).unwrap();
    b.c().execute("UPDATE locations SET root_path = ?1 WHERE id = 'v'", [b.dir.to_string_lossy().to_string()]).unwrap();
    assert_eq!(at("there.pdf"), "new");
}

#[test]
fn a_vault_whose_files_may_be_gone_is_no_proof() {
    let b = bench("pc-doubt");
    b.put("pc", "Downloads/a.pdf", b"same", T);
    b.put("v", "Documents/a.pdf", b"same", T);
    b.scan_all(ScanMode::Quick);
    assert_eq!(stand(&b, "Downloads", "a.pdf"), "vault");
    crate::gone::keep(&b.c(), "v", Some(&GoneReport::default())).unwrap();
    assert_eq!(stand(&b, "Downloads", "a.pdf"), "maybe");
    assert_eq!(free(&b, "Downloads").planned, 0);
}

#[test]
fn left_here_holds_for_the_folder_and_what_comes_into_it() {
    let b = bench("pc-left");
    b.put("pc", "Downloads/Work/a.doc", b"work a", T);
    b.put("pc", "Downloads/b.pdf", b"b", T);
    b.scan_all(ScanMode::Quick);
    back_up(&b, "Downloads", "Unprocessed");
    assert_eq!(b.actions().len(), 2);
    let leave = |rel: &str, on: bool| computer::leave(&mut b.c(), &b.locs(), &pick(rel), on);
    // The copy planned from it is off.
    leave("Downloads/Work", true).unwrap();
    assert_eq!(b.actions().iter().map(|a| a.source_rel.as_str()).collect::<Vec<_>>(), ["Downloads/b.pdf"]);
    b.put("pc", "Downloads/Work/sub/new.doc", b"work new", T);
    b.scan("pc");
    assert_eq!(stand(&b, "Downloads/Work/sub", "new.doc"), "left");
    // Backing up what is around it leaves it out.
    b.c().execute("DELETE FROM actions", []).unwrap();
    assert_eq!(back_up(&b, "Downloads", "Unprocessed").planned, 1);
    // Not said for this file but for the folder over it.
    assert!(leave("Downloads/Work/a.doc", false).unwrap_err().to_string().contains("Work"));
    // Pointed at itself, it goes.
    assert_eq!(back_up(&b, "Downloads/Work/a.doc", "Documents").planned, 1);
    leave("Downloads/Work", false).unwrap();
    assert_eq!(stand(&b, "Downloads/Work/sub", "new.doc"), "new");
}

#[test]
fn names_of_folders_and_places_taken() {
    let b = bench("pc-names");
    b.put("pc", "Pictures/Trip/a.jpg", b"a", T);
    b.put("pc", "Downloads/x.pdf", b"first", T);
    b.put("pc", "Pictures/x.pdf", b"second one", T);
    b.put("v", "Unprocessed/Downloads/x.pdf", b"another file", T);
    b.scan_all(ScanMode::Quick);
    back_up(&b, "Pictures", "Pictures");
    assert_eq!(b.one("Pictures/Trip/a.jpg").status, "approved", "not Pictures/Pictures");
    // A different file is there already: that takes a click of its own.
    let r = back_up(&b, "Downloads", "Unprocessed");
    assert_eq!((r.planned, r.conflicts, b.one("Unprocessed/Downloads/x.pdf").status.as_str()), (0, 1, "pending"));
    // Planned already: it does not go twice.
    assert_eq!(back_up(&b, "Downloads/x.pdf", "Others").planned, 0);
    b.c().execute("DELETE FROM actions WHERE source_rel LIKE '%x.pdf'", []).unwrap();
    // Two files with one name, picked one after the other: the first plan stands.
    assert_eq!(back_up(&b, "Downloads/x.pdf", "Others").planned, 1);
    let r = back_up(&b, "Pictures/x.pdf", "Others");
    assert_eq!((r.planned, r.skipped.len()), (0, 1));
    assert_eq!(b.one("Others/x.pdf").source_rel, "Downloads/x.pdf");
    assert!(computer::back_up(&b.c(), &b.locs(), &pick("Downloads"), "pc", "Others").is_err(), "only to a vault");
    assert!(computer::back_up(&b.c(), &b.locs(), &pick("Downloads"), "v", "../x").is_err());
}

#[test]
fn an_emptied_folder_is_forgotten_and_a_missing_one_is_not() {
    let b = bench("pc-gone");
    for i in 0..150 {
        b.put("pc", &format!("Downloads/{i}.pdf"), b"x", T);
    }
    b.put("pc", "Pictures/a.jpg", b"a", T);
    b.scan("pc");
    fs::remove_dir_all(b.at("pc", "Downloads")).unwrap();
    b.scan("pc");
    assert_eq!(on_record(&b).len(), 151, "the folder itself is away: nothing is forgotten");
    assert!(view(&b).trouble.is_some() && view(&b).folders[0].missing);
    fs::create_dir_all(b.at("pc", "Downloads")).unwrap();
    b.scan("pc");
    assert_eq!(on_record(&b), ["Pictures/a.jpg"], "emptied by the owner: no question asked");
    assert!(view(&b).trouble.is_none());
}

#[test]
fn folders_are_added_and_removed_without_touching_files() {
    let b = bench("pc-folders");
    b.put("pc", "Downloads/In/a.pdf", b"a", T);
    b.put("pc", "Other/b.pdf", b"b", T);
    b.scan_all(ScanMode::Quick);
    let add = |p: std::path::PathBuf| computer::add_folder(&b.c(), &b.locs(), &p.to_string_lossy()).map_err(|e| e.to_string());
    assert!(add(b.at("pc", "Downloads/In")).unwrap_err().contains("already"));
    assert!(add(b.at("v", "")).unwrap_err().contains("record of its own"));
    assert!(add(b.at("pc", "nowhere")).is_err());
    assert!(add("C:\\".into()).is_err());
    assert!(add(b.dir.clone()).is_err(), "around the others");
    add(b.at("pc", "Other")).unwrap();
    b.scan("pc");
    back_up(&b, "Downloads", "Unprocessed");
    back_up(&b, "Other", "Unprocessed");
    computer::remove_folder(&mut b.c(), "pc", "Other").unwrap();
    let gone = computer::view(&b.c(), &b.locs()).unwrap();
    assert_eq!(gone.folders.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), Vec::<&str>::new(), "a location of its own goes whole");
    assert!(b.at("pc", "Other/b.pdf").exists() && b.at("pc", "Downloads/In/a.pdf").exists());
}

#[test]
fn the_user_folder_is_set_up_once() {
    let b = Bench::new("pc-setup", &[("v", "vault")]);
    let (home, away) = (b.dir.join("home"), b.dir.join("elsewhere/Music"));
    for d in ["Downloads", "OneDrive/Documents", "Videos"] {
        fs::create_dir_all(home.join(d)).unwrap();
    }
    fs::create_dir_all(&away).unwrap();
    fs::write(away.join("s.mp3"), b"song").unwrap();
    fs::write(home.join("OneDrive/Documents/d.txt"), b"doc").unwrap();
    let place = |n: &str, p: std::path::PathBuf| (n.to_string(), p);
    let standard = [place("Downloads", home.join("Downloads")), place("Documents", home.join("OneDrive/Documents")), place("OneDrive", home.join("OneDrive")), place("Again", home.join("downloads")), place("Home", home.clone()), place("Desktop", home.join("Desktop")), place("Music", away.clone())];
    computer::set_up(&mut b.c(), &b.locs(), &home, &standard).unwrap();
    let names = || computer::view(&b.c(), &b.locs()).unwrap().folders.into_iter().map(|f| f.name).collect::<Vec<_>>();
    let mut n = names();
    n.sort();
    assert_eq!(n, ["Documents", "Downloads", "Music", "OneDrive"]);
    for l in b.locs().iter().filter(|l| l.kind == "computer") {
        assert!(l.online && !l.has_marker);
        b.scan(&l.id);
    }
    let v = computer::view(&b.c(), &b.locs()).unwrap();
    assert_eq!(v.sums.new.files, 2, "a file in two of the folders counts once");
    assert_eq!(v.folders.iter().find(|f| f.name == "Documents").unwrap().inside.as_deref(), Some("OneDrive"));
    // Inside another folder that stays: its files stay on record.
    computer::remove_folder(&mut b.c(), HOME, "OneDrive/Documents").unwrap();
    assert_eq!(computer::view(&b.c(), &b.locs()).unwrap().sums.new.files, 2);
    computer::set_up(&mut b.c(), &b.locs(), &home, &standard).unwrap();
    assert!(!names().contains(&"Documents".to_string()), "what the owner removed stays removed");
    let add = |p: std::path::PathBuf| computer::add_folder(&b.c(), &b.locs(), &p.to_string_lossy());
    fs::create_dir_all(home.join("AppData/Local")).unwrap();
    assert!(add(home.clone()).is_err() && add(home.join("AppData/Local")).is_err());
    assert!(!home.join(crate::locations::MARKER).exists());
    assert!(crate::roles::change_role(&b.c(), &b.loc(HOME), "vault").is_err());
}

#[cfg(windows)]
#[test]
fn cloud_only_files_are_marked_and_not_offered_to_make_room() {
    let b = bench("pc-cloud");
    b.put("pc", "Pictures/here.jpg", b"here", T);
    b.put("pc", "Pictures/cloud.jpg", b"cloud", T);
    b.put("v", "Pictures/cloud.jpg", b"cloud", T);
    b.put("v", "Pictures/here.jpg", b"here", T);
    b.put("pc", "Pictures/later.jpg", b"later", T);
    b.put("v", "Pictures/later.jpg", b"later", T);
    to_the_cloud(&b, "Pictures/cloud.jpg");
    b.scan_all(ScanMode::Quick);
    let s = view(&b).folders.remove(1).sums;
    assert_eq!((s.vault.files, s.cloud.files, s.can_free.files), (3, 1, 2));
    assert_eq!(free(&b, "Pictures").planned, 2);
    // One goes to the cloud after it was planned.
    to_the_cloud(&b, "Pictures/later.jpg");
    b.go("pc");
    assert!(!b.at("pc", "Pictures/here.jpg").exists());
    assert!(b.at("pc", "Pictures/later.jpg").exists() && b.at("pc", "Pictures/cloud.jpg").exists());
    // Copying one works, and it is handed back.
    b.put("pc", "Downloads/film.mkv", b"a film in the cloud", T);
    to_the_cloud(&b, "Downloads/film.mkv");
    b.scan("pc");
    assert_eq!(back_up(&b, "Downloads/film.mkv", "Movies").planned, 1);
    b.go("v");
    assert_eq!(fs::read(b.at("v", "Movies/film.mkv")).unwrap(), b"a film in the cloud");
    use std::os::windows::fs::MetadataExt;
    let md = fs::metadata(b.at("pc", "Downloads/film.mkv")).unwrap();
    assert_ne!(md.file_attributes() & 0x0010_0000, 0, "need not stay on this disk");
    assert_eq!(crate::scan::mtime_secs(&md), T);
    assert!(computer::room_for(Some(11 << 30), 1 << 29) && !computer::room_for(Some(11 << 30), 2 << 30) && computer::room_for(None, 1));
}

#[test]
fn emptying_its_trash_leaves_the_trash_of_places_inside() {
    let b = bench("pc-trash");
    let bin = crate::locations::TRASH_DIR;
    b.put("pc", &format!("{bin}/2026-01-01_10-00-00/Downloads/a.pdf"), b"a", T);
    b.put("pc", &format!("to Backup/{bin}/2026-01-01_10-00-00/b.pdf"), b"b", T);
    assert_eq!(crate::trash::of(&b.loc("pc")).unwrap().len(), 1);
    assert_eq!(crate::trash::purge_of(&b.loc("pc"), None, None).unwrap().purged, 1);
    assert!(b.at("pc", &format!("to Backup/{bin}/2026-01-01_10-00-00/b.pdf")).exists());
}

#[test]
fn two_names_of_one_file_are_not_two_copies() {
    let b = bench("pc-one-file");
    b.put("pc", "Pictures/a.jpg", b"the only one", T);
    // The vault turns out to be the same folder.
    b.c().execute("UPDATE locations SET root_path = ?1 WHERE id = 'v'", [b.at("pc", "Pictures").to_string_lossy().to_string()]).unwrap();
    b.scan("pc");
    db::upsert_file(&b.c(), "v", "a.jpg", 12, T, None, &db::now()).unwrap();
    // A record from before the vault was there still has the file.
    db::upsert_file(&b.c(), "pc", "Pictures/a.jpg", 12, T, None, &db::now()).unwrap();
    let r = free(&b, "Pictures");
    assert_eq!((r.planned, r.skipped.len()), (0, 1), "{r:?}");
    b.go("pc");
    assert_eq!(fs::read(b.at("pc", "Pictures/a.jpg")).unwrap(), b"the only one");
}

/// Both checksums are on record from the copy; the vault's file has lost
/// bytes since and kept its size and date.
#[test]
fn a_damaged_copy_does_not_cost_the_good_one() {
    let b = bench("pc-rot");
    b.put("pc", "Downloads/a.jpg", b"picture a", T);
    b.scan_all(ScanMode::Quick);
    back_up(&b, "Downloads/a.jpg", "Pictures");
    b.go("v");
    b.put("v", "Pictures/a.jpg", b"picture X", T);
    b.scan_all(ScanMode::Quick);
    assert_eq!(free(&b, "Downloads/a.jpg").planned, 1);
    b.go("pc");
    assert!(b.at("pc", "Downloads/a.jpg").exists());
    assert_eq!(db::list_mismatches(&b.c(), "v").unwrap().len(), 1, "and the owner hears of it");
    assert_eq!(view(&b).sums.vault.files, 0, "it does not count as backed up");
}

#[test]
fn undoing_a_backup_leaves_the_last_copy_alone() {
    let b = bench("pc-undo");
    for n in ["a", "b"] {
        b.put("pc", &format!("Downloads/{n}.jpg"), n.as_bytes(), T);
    }
    b.scan_all(ScanMode::Quick);
    back_up(&b, "Downloads", "Pictures");
    b.go("v");
    let s: i64 = b.c().query_row("SELECT MAX(id) FROM sessions WHERE location_id = 'v'", [], |r| r.get(0)).unwrap();
    b.scan_all(ScanMode::Quick);
    free(&b, "Downloads/a.jpg");
    b.go("pc");
    let copy = "Pictures/Downloads/a.jpg".to_string();
    assert!(b.at("v", &copy).exists());
    let last = || crate::undo::last_in_trash(&b.c(), &b.locs(), "pc", None).unwrap();
    assert_eq!(last(), 0);
    // While the vault's copy is off the record, the trash holds the last one.
    b.c().execute("DELETE FROM files WHERE location_id = 'v' AND rel_path = ?1", [&copy]).unwrap();
    assert_eq!(last(), 1);
    b.scan("v");
    assert_eq!(last(), 0);
    let p = crate::undo::plan_session(&b.c(), &b.locs(), s).unwrap();
    assert_eq!((p.remove, p.gone), (1, 1), "{p:?}");
    crate::undo::undo_session(&b.db, &b.locs(), s).unwrap();
    assert!(b.at("v", &copy).exists(), "the only copy left");
    assert_eq!(b.trashed("v"), ["b.jpg"]);
}

#[cfg(windows)]
#[test]
fn a_folder_that_is_a_link_is_looked_at_where_it_leads() {
    let b = Bench::new("pc-link", &[("pc", "computer"), ("v", "vault")]);
    let (home, real) = (b.dir.join("home"), b.dir.join("elsewhere"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(b.at("pc", "Downloads")).unwrap();
    fs::create_dir_all(&real).unwrap();
    fs::write(real.join("a.pdf"), b"only here").unwrap();
    let link = |at: &std::path::Path| assert!(std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(at).arg(&real).output().unwrap().status.success());
    // One that turns into a link later is not taken for empty.
    choose(&b, "Downloads");
    fs::remove_dir(b.at("pc", "Downloads")).unwrap();
    link(&b.at("pc", "Downloads"));
    b.scan("pc");
    let v = view(&b);
    assert!(v.folders[0].missing && v.trouble.is_some(), "{v:?}");
    fs::remove_dir(b.at("pc", "Downloads")).unwrap();
    // One that is a link from the start.
    link(&home.join("Downloads"));
    computer::set_up(&mut b.c(), &b.locs(), &home, &[("Downloads".to_string(), home.join("Downloads"))]).unwrap();
    let own = b.locs().into_iter().find(|l| l.kind == "computer" && l.id != HOME && l.id != "pc").unwrap();
    assert!(own.root_path.ends_with("elsewhere"), "{}", own.root_path);
    b.scan(&own.id);
    assert_eq!(view(&b).folders.iter().find(|f| f.location_id == own.id).unwrap().sums.all.files, 1);
    fs::remove_dir(home.join("Downloads")).unwrap();
}

#[test]
fn a_standard_folder_on_a_vault_is_the_vaults() {
    let b = Bench::new("pc-onvault", &[("v", "vault"), ("w", "vault")]);
    let home = b.dir.join("home");
    fs::create_dir_all(&home).unwrap();
    b.put("v", "Documents/d.txt", b"document", T);
    b.put("w", "Documents/d.txt", b"document", T);
    computer::set_up(&mut b.c(), &b.locs(), &home, &[("Documents".to_string(), b.at("v", "Documents"))]).unwrap();
    assert!(b.locs().iter().all(|l| l.kind != "computer" || l.id == HOME));
}

#[test]
fn leaving_a_folder_knows_other_capitals_and_can_be_taken_back() {
    let b = bench("pc-umlaut");
    b.put("pc", "Downloads/\u{dc}bung/a.txt", b"aaa", T);
    b.scan_all(ScanMode::Quick);
    let name = "\u{dc}bung";
    let at = format!("Downloads/{name}");
    computer::leave(&mut b.c(), &b.locs(), &pick(&at), true).unwrap();
    assert!(row(&b, "Downloads", name).left);
    assert_eq!(back_up(&b, &at, "Documents").planned, 1, "picked itself, it goes along");
    computer::leave(&mut b.c(), &b.locs(), &pick(&at), false).unwrap();
    assert!(!row(&b, "Downloads", name).left);
}

/// "On its way" is on its way to a vault, not to a device or the cloud.
#[test]
fn only_a_copy_towards_a_vault_counts_as_planned() {
    let b = Bench::new("pc-way", &[("pc", "computer"), ("v", "vault"), ("s", "staging"), ("d", "device"), ("o", "cloud")]);
    for n in ["v", "s", "d", "o"] {
        b.put("pc", &format!("Downloads/{n}.txt"), format!("for {n}").as_bytes(), T);
    }
    choose(&b, "Downloads");
    b.scan_all(ScanMode::Quick);
    let copies: Vec<NewAction> = ["v", "s", "d", "o"].iter().map(|n| NewAction { kind: "copy".into(), target_location_id: n.to_string(), target_rel: format!("Documents/{n}.txt"), source_location_id: "pc".into(), source_rel: format!("Downloads/{n}.txt"), size: 5, reason: "test".into(), ..Default::default() }).collect();
    db::add_user_actions(&b.c(), &copies).unwrap();
    let on: Vec<String> = ["v", "s", "d", "o"].iter().map(|n| stand(&b, "Downloads", &format!("{n}.txt"))).collect();
    assert_eq!(on, ["planned", "planned", "new", "new"]);
}

/// Many ticks at once: each place is looked up once, not once per tick.
#[test]
fn many_ticks_do_what_one_does() {
    let b = bench("pc-many");
    for i in 0..30 {
        b.put("pc", &format!("Downloads/f{i}.txt"), format!("file {i}").as_bytes(), T);
        if i % 2 == 0 {
            b.put("v", &format!("Documents/f{i}.txt"), format!("file {i}").as_bytes(), T);
        }
    }
    b.scan_all(ScanMode::Quick);
    let picks: Vec<ComputerPick> = (0..30).map(|i| pick(&format!("Downloads/f{i}.txt")).remove(0)).collect();
    assert_eq!(computer::back_up(&b.c(), &b.locs(), &picks, "v", "Documents").unwrap().planned, 15);
    computer::leave(&mut b.c(), &b.locs(), &picks, true).unwrap();
    assert!(b.actions().is_empty(), "their copies are off");
    assert_eq!(computer::free(&b.c(), &b.locs(), &picks).unwrap().planned, 15);
}

#[test]
fn a_folder_taken_off_the_page_takes_its_record_along() {
    let b = Bench::new("pc-off", &[("v", "vault")]);
    let home = b.dir.join("home");
    fs::create_dir_all(home.join("Downloads")).unwrap();
    fs::write(home.join("Downloads/a.txt"), b"a").unwrap();
    computer::set_up(&mut b.c(), &b.locs(), &home, &[("Downloads".to_string(), home.join("Downloads"))]).unwrap();
    b.scan(HOME);
    b.scan("v");
    computer::back_up(&b.c(), &b.locs(), &[ComputerPick { location_id: HOME.into(), rel: "Downloads".into() }], "v", "Documents").unwrap();
    computer::remove_folder(&mut b.c(), HOME, "Downloads").unwrap();
    assert!(b.actions().is_empty() && view(&b).folders.is_empty());
    assert!(home.join("Downloads/a.txt").exists());
}

#[test]
fn the_copier_plans_from_here_but_never_into_it_or_a_move() {
    let b = bench("pc-copier");
    b.put("pc", "Downloads/a.pdf", b"a", T);
    b.put("v", "Documents/b.pdf", b"b", T);
    b.scan_all(ScanMode::Quick);
    let p = |id: &str, rel: &str| b.at(id, rel).to_string_lossy().to_string();
    let plan = |from: String, to: String, mv: bool| crate::planned::plan(&b.c(), &b.locs(), &[from], &to, mv);
    assert!(plan(p("v", "Documents/b.pdf"), p("pc", "Downloads"), false).is_err());
    assert!(plan(p("pc", "Downloads/a.pdf"), p("v", "Documents"), true).is_err());
    assert_eq!(plan(p("pc", "Downloads/a.pdf"), p("v", "Documents"), false).unwrap().planned, 1);
}

/// The real folders of whoever runs it: names only, into a throwaway catalog.
/// `cargo test --lib looks_at_real_folders -- --ignored --nocapture`
#[test]
#[ignore]
fn looks_at_real_folders() {
    let b = Bench::new("pc-real", &[("v", "vault")]);
    let home = std::path::PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
    let mut places: Vec<(String, std::path::PathBuf)> = ["Downloads", "Desktop", "Documents", "Pictures", "Music", "Videos"].iter().map(|n| (n.to_string(), home.join(n))).collect();
    places.extend(std::env::var_os("OneDrive").map(|p| ("OneDrive".to_string(), p.into())));
    computer::set_up(&mut b.c(), &b.locs(), &home, &places).unwrap();
    let room = || crate::engine::free_space(&home).unwrap_or(0) as i64;
    let before = room();
    let mut cloud = Vec::new();
    for mode in [ScanMode::Quick, ScanMode::Verify] {
        let t = std::time::Instant::now();
        b.scan_as(HOME, mode);
        let looked = t.elapsed();
        let t = std::time::Instant::now();
        let v = computer::view(&b.c(), &b.locs()).unwrap();
        println!("look {looked:?}, page {:?}: {} folders, all {:?}, new {:?}, cloud {:?}, trouble {:?}", t.elapsed(), v.folders.len(), v.sums.all, v.sums.new, v.sums.cloud, v.trouble);
        cloud.push(v.sums.cloud.files);
    }
    println!("room changed by {} MB", (room() - before) >> 20);
    assert_eq!(cloud[0], cloud[1], "a look fetched something");
}
