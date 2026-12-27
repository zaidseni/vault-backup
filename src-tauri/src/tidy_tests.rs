//! Sorting by name, and the record of names: a renamed file is still the
//! same file to every part of the app. All names are invented.

use super::*;
use crate::apply::apply_only;
use crate::engine::EngineOptions;
use crate::offline_tests::{Bench, T};
use crate::scan::{NoSink, ScanMode};
use crate::{folders, names, news, plan, scheduled};
use std::sync::Arc;

fn new_name(rel: &str, size: i64) -> Option<String> {
    target(rel, &by_name(rel, size)?, T, true)
}

#[test]
fn a_name_tells_the_folder_and_the_new_name() {
    let year = chrono::DateTime::from_timestamp(T, 0).unwrap().with_timezone(&chrono::Local).year();
    for (from, to) in [
        ("DCIM/IMG_20260514_183205.jpg", Some("Pictures/Photos/2026/2026-05-14 18.32.05.jpg".to_string())),
        ("PXL_20260514_183205123.MP.jpg", Some("Pictures/Photos/2026/2026-05-14 18.32.05 MP.jpg".into())),
        ("IMG_1234.HEIC", Some(format!("Pictures/Photos/{year}/IMG_1234.HEIC"))),
        ("Screenshot_20260514-183205_App.png", Some("Pictures/Screenshots/2026/2026-05-14 18.32.05 App.png".into())),
        ("Screenshot 2026-05-14 183205.png", Some("Pictures/Screenshots/2026/2026-05-14 18.32.05.png".into())),
        ("IMG-20260514-WA0003.jpg", Some("Pictures/Received/2026/2026-05-14 WA0003.jpg".into())),
        ("WhatsApp Image 2026-05-14 at 18.32.05.jpeg", Some("Pictures/Received/2026/2026-05-14 18.32.05.jpeg".into())),
        ("holiday.jpg", None),
        ("logo.svg", Some("Pictures/Graphics/logo.svg".into())),
        ("VID_20260514_183205.mp4", Some("Videos/Clips/2026/2026-05-14 18.32.05.mp4".into())),
        ("Some.Film.2019.1080p.BluRay.x264.mkv", Some("Movies/Films/Some Film (2019)/Some Film (2019).mkv".into())),
        ("Year 2049 (2017) 1080p.mkv", Some("Movies/Films/Year 2049 (2017)/Year 2049 (2017).mkv".into())),
        ("Party 2019.mp4", None),
        ("some.show.s01e02.720p.mkv", Some("Movies/Series/some show/Season 01/some show S01E02.mkv".into())),
        ("Some Show 1x02.avi", Some("Movies/Series/Some Show/Season 01/Some Show S01E02.avi".into())),
        ("[Group] Some Show - 02 [1080p].mkv", Some("Movies/Anime/Some Show/Season 01/Some Show S01E02.mkv".into())),
        ("clip 1920x1080.mp4", None),
        ("Artist - Title.mp3", Some("Music/Songs/Artist - Title.mp3".into())),
        ("01 - Title.mp3", None),
        ("PTT-20260514-WA0001.opus", Some("Music/Voice notes/2026-05-14 WA0001.opus".into())),
        ("Fatura Mar\u{e7}o 14-05-2026.pdf", Some("Documents/Finance/2026-05-14 Fatura Mar\u{e7}o.pdf".into())),
        ("invoice 03-04-2026.pdf", Some("Documents/Finance/invoice 03-04-2026.pdf".into())),
        ("contract invoice.pdf", None),
        ("notes.txt", None),
        ("setup.exe", Some("Software/Installers/setup.exe".into())),
        ("old.zip", Some("Others/Archives/old.zip".into())),
        ("\u{c9}t\u{e9} s02e03.mkv", Some("Movies/Series/\u{c9}t\u{e9}/Season 02/\u{c9}t\u{e9} S02E03.mkv".into())),
        // Nothing here may stumble over letters of several bytes.
        ("\u{130}\u{df}\u{1e9e} 2019 1080p \u{1f600}.mkv", Some("Movies/Films/\u{130}\u{df}\u{1e9e} (2019)/\u{130}\u{df}\u{1e9e} (2019).mkv".into())),
    ] {
        assert_eq!(new_name(from, 1000), to, "{from}");
    }
    assert_eq!(dated("20261345_1"), None);
    assert_eq!(dated("call 5511987654321"), None);
    assert_eq!(sort_of("Pictures/Screenshots/any.jpg", 1), Some("screenshots"));
    // Sorted once, it stays.
    for s in SORTS.iter().filter(|s| !s.to.is_empty()) {
        let there = format!("{}/{}", s.folder, s.to);
        assert!(!loose(&there), "{there}");
        assert_eq!(sort_of(&there, 1), Some(s.key));
    }
}

#[test]
fn only_loose_files_are_proposed() {
    for yes in ["a.jpg", "Pictures/a.jpg", "Pictures/DCIM/100APPLE/a.jpg", "Unprocessed/New folder (2)/a.jpg", "Pictures/2026/05/a.jpg", "Pictures/Photos/a.jpg"] {
        assert!(loose(yes), "{yes}");
    }
    for no in ["Pictures/Trip/a.jpg", "Projects/a.jpg", "Pictures/2026 summer/a.jpg", "Pictures/Photos/2026/a.jpg", "Documents/Finance/a.pdf", "Pictures/2026/Trip/a.jpg"] {
        assert!(!loose(no), "{no}");
    }
}

fn on(b: &Bench) {
    set(&b.c(), &TidySettings { on: true, ..Default::default() }).unwrap();
}
fn list(b: &Bench, key: &str) -> Vec<(String, String)> {
    files(&b.c(), &b.locs(), key, 100).unwrap().into_iter().map(|f| (f.rel, f.to)).collect()
}
fn picks(l: &[(String, String)]) -> Vec<TidyPick> {
    l.iter().map(|(rel, to)| TidyPick { rel: rel.clone(), to: to.clone() }).collect()
}
fn run(b: &Bench, id: &str) {
    let ids: Vec<i64> = b.actions().iter().filter(|a| a.status == "approved" && a.target_location_id == id).map(|a| a.id).collect();
    apply_only(&b.db, &NoSink, &b.loc(id), Some(&ids), Arc::default(), Arc::default(), &EngineOptions::default());
    plan::rebuild(&b.db).unwrap();
}
fn copies(b: &Bench) -> Vec<String> {
    b.actions().into_iter().filter(|a| matches!(a.kind.as_str(), "copy" | "replace" | "conflict") && a.status != "done").map(|a| a.target_rel).collect()
}
fn stand(b: &Bench, rel: &str) -> folders::Stand {
    folders::load(&b.c(), "").unwrap().into_iter().find(|e| e.rel == rel).unwrap().stand
}

const OLD: &str = "Pictures/IMG_20260514_183205.jpg";
const NEW: &str = "Pictures/Photos/2026/2026-05-14 18.32.05.jpg";

/// A phone and a vault with the same photo, tidied on the vault.
fn tidied(tag: &str) -> Bench {
    let b = Bench::new(tag, &[("v", "vault"), ("d", "device")]);
    b.put("v", OLD, b"a photo", T);
    b.put("d", OLD, b"a photo", T);
    b.scan_all(ScanMode::Deep);
    on(&b);
    assert_eq!(list(&b, "photos"), [(OLD.to_string(), NEW.to_string())]);
    let (t, todo) = answer(&b.c(), &b.locs(), "photos", &picks(&list(&b, "photos")), true).unwrap();
    assert_eq!((t.files, todo.len()), (1, 1));
    run(&b, "v");
    assert!(b.at("v", NEW).exists() && !b.at("v", OLD).exists(), "{:#?}", b.actions());
    b
}

#[test]
fn off_until_switched_on_and_no_is_remembered() {
    let b = Bench::new("tidy1", &[("v", "vault")]);
    b.put("v", OLD, b"a photo", T);
    b.put("v", "Unprocessed/holiday.jpg", b"x", T);
    b.scan_all(ScanMode::Deep);
    assert!(view(&b.c(), &b.locs()).unwrap().groups.is_empty());
    on(&b);
    let v = view(&b.c(), &b.locs()).unwrap();
    assert_eq!((v.groups.len(), v.groups[0].files, v.groups[0].renamed, v.unknown), (1, 1, 1, 1));
    set(&b.c(), &TidySettings { on: true, names_off: vec!["photos".into()], ..Default::default() }).unwrap();
    assert_eq!(list(&b, "photos")[0].1, "Pictures/Photos/2026/IMG_20260514_183205.jpg");
    on(&b);
    // Seen with another name than it would get now: nothing happens.
    assert!(answer(&b.c(), &b.locs(), "photos", &[TidyPick { rel: OLD.into(), to: "Pictures/Photos/2026/other.jpg".into() }], true).is_err());
    answer(&b.c(), &b.locs(), "photos", &picks(&list(&b, "photos")), false).unwrap();
    assert!(list(&b, "photos").is_empty() && b.actions().is_empty());
}

#[test]
fn what_belongs_together_goes_together_and_no_name_is_taken_twice() {
    let b = Bench::new("tidy2", &[("v", "vault"), ("w", "vault")]);
    for id in ["v", "w"] {
        b.put(id, "Movies/Some.Film.2019.1080p.mkv", b"film", T);
        b.put(id, "Movies/Some.Film.2019.1080p.en.srt", b"text", T);
    }
    b.put("v", "Unprocessed/Some.Film.2019.720p.mkv", b"smaller", T);
    b.put("v", "Unprocessed/lone.srt", b"text 2", T);
    b.scan_all(ScanMode::Deep);
    on(&b);
    b.away("w");
    let l = list(&b, "films");
    let to = |rel: &str| l.iter().find(|x| x.0 == rel).unwrap_or_else(|| panic!("{rel} in {l:#?}")).1.clone();
    assert_eq!(to("Movies/Some.Film.2019.1080p.mkv"), "Movies/Films/Some Film (2019)/Some Film (2019).mkv");
    assert_eq!(to("Movies/Some.Film.2019.1080p.en.srt"), "Movies/Films/Some Film (2019)/Some Film (2019).en.srt");
    assert_eq!(to("Unprocessed/Some.Film.2019.720p.mkv"), "Movies/Films/Some Film (2019)/Some Film (2019)-2.mkv");
    assert_eq!(l.len(), 3);
    assert_eq!(view(&b.c(), &b.locs()).unwrap().groups[0].needs, ["W"]);
    let (_, todo) = answer(&b.c(), &b.locs(), "films", &picks(&l), true).unwrap();
    assert_eq!(todo.len(), 5);
    run(&b, "v");
    b.back("w");
    b.scan("w");
    run(&b, "w");
    for id in ["v", "w"] {
        assert!(b.at(id, "Movies/Films/Some Film (2019)/Some Film (2019).en.srt").exists(), "{id} {:#?}", b.actions());
    }
    assert!(list(&b, "films").is_empty());
}

#[test]
fn a_renamed_file_is_not_backed_up_again() {
    let b = tidied("tidy3");
    assert!(copies(&b).is_empty(), "{:#?}", b.actions());
    assert_eq!(stand(&b, OLD), folders::Stand::Safe);
    // Also after both are read again.
    b.scan_all(ScanMode::Deep);
    assert!(copies(&b).is_empty());
    // A changed one is a file of its own, and replaces nothing.
    b.put("d", OLD, b"a photo, edited", T + 500);
    b.scan("d");
    assert_eq!(copies(&b), [OLD]);
    assert!(b.actions().iter().filter(|a| a.status != "done").all(|a| a.kind == "copy"));
    assert_eq!(stand(&b, OLD), folders::Stand::New);
}

#[test]
fn the_name_goes_back_with_undo() {
    let b = tidied("tidy4");
    let c = b.c();
    let ch = db::list_changes(&c, None, None, None, 10).unwrap();
    let mut ch = ch.into_iter().find(|x| x.kind == "move").unwrap();
    crate::undo::undo_one(&c, &b.locs(), &mut ch, "stamp").unwrap();
    assert!(b.at("v", OLD).exists());
    b.scan_all(ScanMode::Deep);
    assert!(copies(&b).is_empty());
    assert_eq!(stand(&b, OLD), folders::Stand::Safe);
}

#[test]
fn an_old_copy_elsewhere_is_a_duplicate_and_the_new_name_stays() {
    let b = Bench::new("tidy5", &[("v", "vault"), ("w", "vault")]);
    b.put("v", OLD, b"a photo", T);
    b.put("w", "Copies/IMG_20260514_183205.jpg", b"a photo", T);
    b.scan_all(ScanMode::Deep);
    on(&b);
    answer(&b.c(), &b.locs(), "photos", &picks(&list(&b, "photos")), true).unwrap();
    run(&b, "v");
    let r = library::dedup_pairs(&b.c(), &DedupOptions { scope: "vaults".into(), ..Default::default() }, &b.locs(), 100).unwrap();
    assert_eq!((r.total_files, r.renamed_files), (1, 0), "{:#?}", r.pairs);
    assert_eq!(r.pairs[0].sample[0].keep_rel, NEW);
    let was = names::Was::load(&b.c()).unwrap();
    assert!(was.same_name("v", NEW, "Copies/IMG_20260514_183205.jpg"));
    assert!(!was.same_name("w", "Copies/IMG_20260514_183205.jpg", NEW), "the new name would be lost");
}

#[test]
fn a_rename_outside_the_app_is_recognised() {
    let b = Bench::new("tidy6", &[("v", "vault"), ("d", "device")]);
    let letter = vec![7u8; 300_000];
    b.put("v", "Documents/draft.docx", &letter, T);
    b.put("d", "Documents/draft.docx", &letter, T);
    b.scan_all(ScanMode::Deep);
    std::fs::rename(b.at("v", "Documents/draft.docx"), b.at("v", "Documents/letter.docx")).unwrap();
    b.scan("v");
    let was = names::Was::load(&b.c()).unwrap();
    assert_eq!(was.of("v", "Documents/letter.docx"), ["Documents/draft.docx"], "{:#?}", news::list(&b.c()).unwrap());
    assert!(copies(&b).is_empty(), "{:#?}", b.actions());
    assert_eq!(stand(&b, "Documents/draft.docx"), folders::Stand::Safe);
}

#[test]
fn a_rename_that_was_none_is_two_files() {
    let b = Bench::new("tidynot", &[("v", "vault"), ("d", "device")]);
    let (one, two) = (vec![1u8; 4096], vec![2u8; 4096]);
    b.put("v", "Pictures/Trip/DSC1.ARW", &one, T);
    b.put("d", "Pictures/Trip/DSC1.ARW", &one, T);
    b.scan_all(ScanMode::Deep);
    std::fs::remove_file(b.at("v", "Pictures/Trip/DSC1.ARW")).unwrap();
    b.put("v", "Pictures/Trip/DSC2.ARW", &two, T);
    b.put("v", "Pictures/Trip/other.jpg", b"stays", T);
    b.scan("v");
    assert!(names::of(&b.c(), "v", "Pictures/Trip/DSC2.ARW").unwrap().is_empty());
    assert_eq!(copies(&b), ["Pictures/Trip/DSC1.ARW"]);
    let mut n: Vec<(String, String)> = news::list(&b.c()).unwrap().into_iter().filter(|n| n.location_id == "v" && n.rel.contains("DSC")).map(|n| (n.rel, n.what)).collect();
    n.sort();
    assert_eq!(n, [("Pictures/Trip/DSC1.ARW".to_string(), "gone".to_string()), ("Pictures/Trip/DSC2.ARW".to_string(), "new".to_string())]);
}

#[test]
fn a_rename_in_the_file_list_is_on_record_at_once() {
    let b = Bench::new("tidy7", &[("v", "vault"), ("d", "device")]);
    for id in ["v", "d"] {
        b.put(id, "Music/Set/a.mp3", b"one", T);
        b.put(id, "Music/Set/b.mp3", b"two", T);
    }
    b.scan_all(ScanMode::Deep);
    std::fs::rename(b.at("v", "Music/Set"), b.at("v", "Music/Best")).unwrap();
    names::on_disk(&mut b.c(), &[(&b.at("v", "Music/Set"), &b.at("v", "Music/Best"))]).unwrap();
    plan::rebuild(&b.db).unwrap();
    assert!(copies(&b).is_empty(), "{:#?}", b.actions());
    b.scan("v");
    assert!(copies(&b).is_empty());
    assert_eq!(stand(&b, "Music/Set/a.mp3"), folders::Stand::Safe);
    // And back: the old name is its own again.
    std::fs::rename(b.at("v", "Music/Best"), b.at("v", "Music/Set")).unwrap();
    names::on_disk(&mut b.c(), &[(&b.at("v", "Music/Best"), &b.at("v", "Music/Set"))]).unwrap();
    b.scan("v");
    assert!(copies(&b).is_empty());
}

#[test]
fn another_file_at_the_new_place_does_not_have_the_old_name() {
    let b = tidied("tidy8");
    b.put("v", NEW, b"quite another photo", T + 9000);
    b.scan("v");
    assert_eq!(copies(&b), [OLD], "the photo is on no vault any more");
}

#[test]
fn a_sort_that_waits_can_be_taken_off() {
    let b = Bench::new("tidy9", &[("v", "vault")]);
    b.put("v", OLD, b"a photo", T);
    b.scan_all(ScanMode::Deep);
    on(&b);
    b.away("v");
    let (_, todo) = answer(&b.c(), &b.locs(), "photos", &picks(&list(&b, "photos")), true).unwrap();
    assert!(list(&b, "photos").is_empty(), "asked once");
    scheduled::cancel(&b.c(), &[todo[0].id]).unwrap();
    b.back("v");
    b.scan("v");
    assert!(b.at("v", OLD).exists() && b.actions().iter().all(|a| a.status != "approved"));
}

#[test]
fn a_card_can_ask_for_a_subfolder() {
    let b = Bench::new("tidy10", &[("v", "vault"), ("w", "vault"), ("d", "device")]);
    b.put("d", "Pictures/Screenshot_20260514-183205.png", b"screen", T);
    b.put("d", "Pictures/IMG_20260514_183205.jpg", b"photo", T);
    b.scan_all(ScanMode::Quick);
    let card = |sorts: &[&str], to: &str| RoutineInput {
        id: None,
        name: "Card".into(),
        enabled: true,
        scope: Scope { location_kind: Some("device".into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
        matcher: Match { sorts: sorts.iter().map(|s| s.to_string()).collect(), ..Default::default() },
        action: RoutineAction { kind: "keep".into(), target_location_id: Some(to.into()), ..Default::default() },
        trigger: None,
        ask_first: Some(true),
    };
    let (c, locs) = (b.c(), b.locs());
    let r = crate::routines::save(&c, &locs, &card(&["screenshots"], "w")).unwrap();
    assert!(r.sentence.starts_with("Keep Screenshots"), "{}", r.sentence);
    crate::routines::save(&c, &locs, &card(&[], "v")).unwrap();
    assert!(crate::routines::save(&c, &locs, &card(&["nonsense"], "v")).is_err());
    plan::rebuild(&b.db).unwrap();
    assert_eq!(b.one("Pictures/Screenshot_20260514-183205.png").target_location_id, "w");
    assert_eq!(b.one("Pictures/IMG_20260514_183205.jpg").target_location_id, "v");
    let board = crate::board::view(&c).unwrap();
    assert_eq!(board.flows.len(), 2);
    assert_eq!((board.kinds[0].key.as_str(), board.kinds[0].open.files, board.weeks.len()), ("photos", 2, 12));
}

fn moves(b: &Bench) -> Vec<(String, String)> {
    let set = settings(&b.c()).unwrap();
    let mut m: Vec<_> = find(&b.c(), &b.locs(), &set).unwrap().moves.into_iter().map(|m| (m.rel, m.to)).collect();
    m.sort();
    m
}

#[test]
fn a_photo_goes_with_its_film_and_parts_stay_together() {
    let b = Bench::new("tidyset", &[("v", "vault")]);
    let year = chrono::DateTime::from_timestamp(T, 0).unwrap().with_timezone(&chrono::Local).year();
    for (i, rel) in [
        "Pictures/IMG_0001.HEIC", "Pictures/IMG_0001.MOV", "Pictures/IMG_0001.AAE",
        "Pictures/PXL_20260514_183205123.jpg", "Pictures/PXL_20260514_183205456.jpg", "Pictures/PXL_20260514_183205456.dng",
        "Others/x.zip", "Others/x.z01", "Others/disk.img", "Others/disk.ccd", "Software/setup.msi", "Software/data1.cab",
        "Music/Artist - Album.flac", "Music/Artist - Album.cue", "bin/core.dll", "setup.exe",
        "Movies/Film.2019.1080p.CD1.avi", "Movies/Film.2019.1080p.CD2.avi", "Movies/show.s01e01e02.mkv", "Movies/show.s01e03.mkv",
    ].iter().enumerate() {
        // No two of one size: size and date alone would make them one file.
        b.put("v", rel, "x".repeat(i + 1).as_bytes(), T);
    }
    b.scan_all(ScanMode::Quick);
    on(&b);
    let m = moves(&b);
    let to = |rel: &str| m.iter().find(|x| x.0 == rel).map(|x| x.1.as_str());
    let photo = format!("Pictures/Photos/{year}/IMG_0001");
    for ext in ["HEIC", "MOV", "AAE"] {
        assert_eq!(to(&format!("Pictures/IMG_0001.{ext}")), Some(format!("{photo}.{ext}").as_str()));
    }
    assert_eq!(to("Pictures/PXL_20260514_183205123.jpg"), Some("Pictures/Photos/2026/2026-05-14 18.32.05.jpg"));
    assert_eq!(to("Pictures/PXL_20260514_183205456.jpg"), Some("Pictures/Photos/2026/2026-05-14 18.32.05-2.jpg"));
    assert_eq!(to("Pictures/PXL_20260514_183205456.dng"), Some("Pictures/Photos/2026/2026-05-14 18.32.05-2.dng"));
    for stays in ["Others/x.zip", "Others/x.z01", "Others/disk.img", "Others/disk.ccd", "Software/setup.msi", "Music/Artist - Album.flac", "setup.exe"] {
        assert_eq!(to(stays), None, "{stays}");
    }
    assert_eq!(to("Movies/Film.2019.1080p.CD1.avi"), Some("Movies/Films/Film (2019)/Film.2019.1080p.CD1.avi"));
    assert_eq!(to("Movies/show.s01e01e02.mkv"), Some("Movies/Series/show/Season 01/show.s01e01e02.mkv"));
    assert_eq!(to("Movies/show.s01e03.mkv"), Some("Movies/Series/show/Season 01/show S01E03.mkv"));
}

#[test]
fn one_photo_in_two_places_keeps_one_name() {
    let b = Bench::new("tidytwice", &[("v", "vault"), ("w", "vault")]);
    b.put("v", OLD, b"a photo", T);
    b.put("w", "Unprocessed/IMG_20260514_183205.jpg", b"a photo", T);
    // On one drive twice: a duplicate, which has its own page.
    b.put("w", "Pictures/Camera/IMG_20260514_183205.jpg", b"a photo", T);
    b.scan_all(ScanMode::Deep);
    on(&b);
    let m = moves(&b);
    assert_eq!(m.len(), 2, "{m:#?}");
    assert!(m.iter().all(|x| x.1 == NEW), "{m:#?}");
}

#[test]
fn a_guess_after_a_scan_does_not_stop_a_backup() {
    let b = Bench::new("nameguess", &[("v", "vault"), ("d", "device")]);
    let (one, two) = (vec![1u8; 4096], vec![2u8; 4096]);
    b.put("v", "Pictures/Trip/DSC1.ARW", &one, T);
    b.put("d", "Pictures/Trip/DSC1.ARW", &one, T);
    b.scan_all(ScanMode::Quick);
    std::fs::remove_file(b.at("v", "Pictures/Trip/DSC1.ARW")).unwrap();
    b.put("v", "Pictures/Trip/DSC2.ARW", &two, T);
    b.put("v", "Pictures/Trip/other.jpg", b"stays", T);
    b.scan_all(ScanMode::Quick);
    assert_eq!(names::of(&b.c(), "v", "Pictures/Trip/DSC2.ARW").unwrap(), ["Pictures/Trip/DSC1.ARW"]);
    assert_eq!(stand(&b, "Pictures/Trip/DSC1.ARW"), folders::Stand::New);
    assert_eq!(copies(&b), ["Pictures/Trip/DSC1.ARW"]);
    b.scan_all(ScanMode::Deep);
    assert_eq!(stand(&b, "Pictures/Trip/DSC1.ARW"), folders::Stand::New);
    assert_eq!(copies(&b), ["Pictures/Trip/DSC1.ARW"]);
}

#[test]
fn what_was_wrong_and_refused_follows_the_file() {
    let b = Bench::new("namefollow", &[("v", "vault"), ("w", "vault")]);
    b.put("v", "Pictures/a.jpg", b"a photo", T);
    b.scan_all(ScanMode::Deep);
    let c = b.c();
    c.execute("INSERT INTO mismatches(location_id, rel_path, found_at, expected, actual) VALUES('v', 'Pictures/a.jpg', 't', 'x', 'y')", []).unwrap();
    c.execute("INSERT INTO actions(kind, status, target_location_id, target_rel, source_location_id, source_rel, created_at, updated_at) VALUES('delete', 'rejected', 'v', 'Pictures/a.jpg', 'w', 'Pictures/a.jpg', 't', 't')", []).unwrap();
    names::record(&c, "v", "Pictures/a.jpg", "Pictures/b.jpg").unwrap();
    let at: String = c.query_row("SELECT rel_path FROM mismatches", [], |r| r.get(0)).unwrap();
    let refused: String = c.query_row("SELECT target_rel FROM actions WHERE status = 'rejected'", [], |r| r.get(0)).unwrap();
    assert_eq!((at.as_str(), refused.as_str()), ("Pictures/b.jpg", "Pictures/b.jpg"));
}

#[test]
fn a_later_date_on_the_vault_still_covers_after_tidying() {
    let b = Bench::new("namelater", &[("v", "vault"), ("d", "device")]);
    b.put("v", OLD, b"a photo", T + 5000);
    b.put("d", OLD, b"a photo", T);
    b.scan_all(ScanMode::Quick);
    assert!(copies(&b).is_empty());
    on(&b);
    answer(&b.c(), &b.locs(), "photos", &picks(&list(&b, "photos")), true).unwrap();
    run(&b, "v");
    assert!(b.at("v", NEW).exists());
    assert!(copies(&b).is_empty(), "{:?}", copies(&b));
    assert_eq!(stand(&b, OLD), folders::Stand::Safe);
}

#[test]
fn a_guessed_name_is_no_backup_of_a_file_on_this_computer() {
    let b = Bench::new("namepc", &[("v", "vault"), ("pc", "computer")]);
    b.put("pc", "Pictures/DSC1.ARW", &[1u8; 4096], T);
    crate::computer::add_folder(&b.c(), &b.locs(), &b.at("pc", "Pictures").to_string_lossy()).unwrap();
    b.put("v", "Pictures/Trip/DSC2.ARW", &[2u8; 4096], T);
    b.scan_all(ScanMode::Quick);
    let stand = || crate::computer::list(&b.c(), &b.locs(), "pc", "Pictures").unwrap()[0].stand.clone();
    names::renamed(&b.c(), "v", "Pictures/Trip/DSC1.ARW", "Pictures/Trip/DSC2.ARW", false).unwrap();
    assert_eq!(stand(), "maybe");
    names::renamed(&b.c(), "v", "Pictures/Trip/DSC1.ARW", "Pictures/Trip/DSC2.ARW", true).unwrap();
    assert_eq!(stand(), "vault");
}

#[test]
fn a_file_put_where_one_was_missing_has_no_old_name() {
    let b = tidied("namegone");
    std::fs::rename(b.at("v", NEW), b.at("v", "Pictures/aside.tmp2")).unwrap();
    std::fs::remove_file(b.at("v", "Pictures/aside.tmp2")).unwrap();
    b.put("v", "Pictures/Trip/other.jpg", b"stays", T);
    b.scan("v");
    b.put("v", NEW, b"b photo", T + 9);
    b.scan("v");
    assert!(names::of(&b.c(), "v", NEW).unwrap().is_empty());
}

#[test]
fn a_wide_card_goes_below_the_narrow_ones() {
    let b = Bench::new("cardplace", &[("v", "vault"), ("w", "vault"), ("d", "device")]);
    let (c, locs) = (b.c(), b.locs());
    let card = |name: &str, sorts: &[&str]| RoutineInput {
        id: None,
        name: name.into(),
        enabled: true,
        scope: Scope { location_kind: Some("device".into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
        matcher: Match { sorts: sorts.iter().map(|s| s.to_string()).collect(), ..Default::default() },
        action: RoutineAction { kind: "keep".into(), target_location_id: Some("w".into()), ..Default::default() },
        trigger: None,
        ask_first: Some(true),
    };
    let ids: Vec<String> = [card("narrow", &["films"]), card("wide", &[]), card("new wide", &[]), card("new narrow", &["songs"])].iter().map(|i| crate::routines::save(&c, &locs, i).unwrap().id).collect();
    c.execute("UPDATE routines SET status = 'suggested' WHERE id IN (?1, ?2)", rusqlite::params![ids[2], ids[3]]).unwrap();
    crate::routines::accept(&c, &ids[2]).unwrap();
    crate::routines::accept(&c, &ids[3]).unwrap();
    let mut st = c.prepare("SELECT name FROM routines WHERE status = 'active' AND id NOT LIKE 'builtin%' ORDER BY position").unwrap();
    let now: Vec<String> = st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(now, ["new narrow", "narrow", "new wide", "wide"]);
}
