//! The same content under different names, and the Scheduled page: what is
//! never done without the owner naming the file, and taking back what waits.

use crate::apply::apply_only;
use crate::engine::EngineOptions;
use crate::models::*;
use crate::offline_tests::{Bench, T};
use crate::scan::{NoSink, ScanMode};
use crate::{db, library, plan, scheduled};
use std::sync::Arc;

fn opts(scope: &str) -> DedupOptions {
    DedupOptions { scope: scope.into(), ..Default::default() }
}
fn report(b: &Bench, scope: &str) -> DupReport {
    library::dedup_pairs(&b.c(), &opts(scope), &b.locs(), 1000).unwrap()
}
fn pick(p: &DupPair, files: Option<&[&str]>) -> [DupPick; 1] {
    [DupPick { key: p.key.clone(), files: files.map(|f| f.iter().map(|s| s.to_string()).collect()), stamp: Some(p.stamp.clone()) }]
}
fn clean(b: &Bench, scope: &str, p: &DupPair, files: Option<&[&str]>) -> anyhow::Result<Vec<Action>> {
    library::dedup_clean(&b.c(), &opts(scope), &b.locs(), &pick(p, files))
}
fn run(b: &Bench, target: &str, list: &[Action]) {
    let ids: Vec<i64> = list.iter().map(|a| a.id).collect();
    apply_only(&b.db, &NoSink, &b.loc(target), Some(&ids), Arc::default(), Arc::default(), &EngineOptions::default());
    plan::rebuild(&b.db).unwrap();
}

/// One form under two names, and a true copy of the first.
fn forms(tag: &str) -> Bench {
    let b = Bench::new(tag, &[("a", "vault")]);
    b.put("a", "Work/draft 2.docx", b"a form", T);
    b.put("a", "Work/draft 3.docx", b"a form", T + 60);
    b.put("a", "Old/draft 2 (1).docx", b"a form", T + 120);
    b.put("a", "Work/x.txt", b"company", T);
    b.scan_all(ScanMode::Deep);
    b
}

#[test]
fn another_name_is_listed_apart_and_never_in_bulk() {
    let b = forms("nm1");
    let r = report(&b, "within");
    assert_eq!((r.total_files, r.renamed_files, r.groups), (1, 1, 1), "{:#?}", r.pairs);
    let (other, same): (Vec<_>, Vec<_>) = r.pairs.iter().partition(|p| p.renamed);
    assert_eq!((same[0].sample[0].keep_rel.as_str(), same[0].sample[0].other_rel.as_str()), ("Work/draft 2.docx", "Old/draft 2 (1).docx"));
    assert_eq!(other[0].sample[0].other_rel, "Work/draft 3.docx");
    assert!(clean(&b, "within", other[0], None).is_err(), "not without naming the file");
    assert!(b.actions().is_empty());
    // By name it goes, and says so.
    let todo = clean(&b, "within", other[0], Some(&["Work/draft 3.docx"])).unwrap();
    assert!(todo.len() == 1 && todo[0].reason.contains("another name"));
    run(&b, "a", &todo);
    assert!(b.at("a", "Work/draft 2.docx").exists() && b.at("a", "Old/draft 2 (1).docx").exists() && !b.at("a", "Work/draft 3.docx").exists());
}

#[test]
fn another_name_can_be_left_alone_without_touching_the_rest() {
    let b = forms("nm2");
    b.put("a", "Work/draft 2 - Copy.docx", b"a form", T + 200);
    b.scan_as("a", ScanMode::Deep);
    let r = report(&b, "within");
    let other = r.pairs.iter().find(|p| p.renamed).unwrap();
    assert_eq!(library::dedup_both(&b.c(), &opts("within"), &pick(other, None)).unwrap(), 1);
    let r = report(&b, "within");
    assert_eq!((r.total_files, r.renamed_files), (2, 0));
    let kept = DedupOptions { state: "kept".into(), ..opts("within") };
    let row = library::dedup_pairs(&b.c(), &kept, &b.locs(), 10).unwrap().pairs.remove(0);
    assert!(row.renamed);
    assert_eq!(library::dedup_again(&b.c(), &kept, &pick(&row, None)).unwrap(), 1);
    assert_eq!(report(&b, "within").renamed_files, 1);
}

/// Alike in size, start and end, other names, not read in full: not offered.
#[test]
fn another_name_needs_both_read_in_full() {
    let b = Bench::new("nm3", &[("a", "vault"), ("b", "vault")]);
    let mut big = vec![7u8; 400_000];
    b.put("a", "Scans/contract.pdf", &big, T);
    big[200_000] = 8;
    b.put("a", "Scans/invoice.pdf", &big, T);
    b.put("b", "Scans/letter.pdf", &big, T);
    b.scan_all(ScanMode::Staged);
    for scope in ["within", "vaults"] {
        let r = report(&b, scope);
        assert!(r.pairs.is_empty(), "{scope}: {:#?}", r.pairs);
        assert!(r.renamed_unread > 0, "{scope}: counted");
    }
    b.scan_all(ScanMode::Deep);
    assert!(report(&b, "within").pairs.is_empty());
    assert_eq!(report(&b, "vaults").renamed_files, 1, "invoice and letter are the same");
}

#[test]
fn no_plan_proposes_to_erase_another_name() {
    let b = Bench::new("nm4", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Documents/draft 2.docx", b"a form", T);
    b.put("b", "Documents/draft 3.docx", b"a form", T);
    b.put("a", "Documents/same.docx", b"another", T);
    b.put("b", "Papers/same.docx", b"another", T);
    b.scan_all(ScanMode::Deep);
    let erases: Vec<String> = b.actions().into_iter().filter(|a| a.kind == "delete").map(|a| a.target_rel).collect();
    assert_eq!(erases.len(), 1, "{erases:?}");
    assert!(erases[0].ends_with("same.docx"));
}

#[test]
fn approve_all_leaves_out_another_name() {
    let b = forms("nm5");
    let erase = |rel: &str| NewAction { kind: "delete".into(), target_location_id: "a".into(), target_rel: rel.into(), source_location_id: "a".into(), source_rel: "Work/draft 2.docx".into(), size: 6, proof: "same".into(), ..Default::default() };
    db::add_user_actions(&b.c(), &[erase("Work/draft 3.docx"), erase("Old/draft 2 (1).docx")]).unwrap();
    assert_eq!(db::set_actions_status_for_vault(&b.c(), "a", "pending", "approved").unwrap(), 1);
    assert_eq!(b.one("Work/draft 3.docx").status, "pending");
    assert!(crate::review::folders(&b.c(), Some("pending")).unwrap()[0].careful);
    assert_eq!(db::set_actions_status_for_vault(&b.c(), "a", "pending", "rejected").unwrap(), 1, "refusing it is fine");
}

fn ids(v: &ScheduledView) -> Vec<i64> {
    v.groups.iter().flat_map(|g| &g.folders).flat_map(|f| &f.files).flat_map(|f| [f.id].into_iter().chain(f.more.clone())).collect()
}
fn view(b: &Bench) -> ScheduledView {
    scheduled::view(&b.c(), &b.locs()).unwrap()
}

/// Two vaults with a clean up each, "a" away.
fn waiting(tag: &str) -> Bench {
    let b = Bench::new(tag, &[("a", "vault"), ("b", "vault")]);
    for d in ["a", "b"] {
        b.put(d, &format!("Music/{d}.mp3"), d.as_bytes(), T);
        b.put(d, &format!("Copies/{d}.mp3"), d.as_bytes(), T);
        b.put(d, "Music/more.mp3", b"more", T);
    }
    b.scan_all(ScanMode::Deep);
    b.away("a");
    for p in report(&b, "within").pairs {
        assert_eq!(clean(&b, "within", &p, None).unwrap().len(), 1);
    }
    b
}

#[test]
fn what_waits_is_listed_by_what_it_waits_for() {
    let b = waiting("sc1");
    let v = view(&b);
    let list: Vec<(&str, i64)> = v.groups.iter().map(|g| (g.waits_for.as_str(), g.files)).collect();
    assert_eq!(list, [("", 1), ("A", 1)]);
    assert!(v.trouble.is_empty());
    b.back("a");
    assert!(view(&b).groups.iter().any(|g| g.waits_for == "a scan of A"), "here, not looked at yet");
    b.scan_as("a", ScanMode::Quick);
    let v = view(&b);
    assert_eq!((v.groups.len(), v.groups[0].files), (1, 2));
}

#[test]
fn taken_off_it_is_not_done_and_can_be_put_back_as_it_was() {
    let b = waiting("sc2");
    let all = ids(&view(&b));
    let before = b.actions();
    let gone = scheduled::cancel(&b.c(), &all).unwrap();
    assert_eq!(gone.changes, 2);
    assert!(view(&b).groups.is_empty());
    b.go("b");
    assert!(b.at("b", "Music/b.mp3").exists() && b.at("b", "Copies/b.mp3").exists());
    assert_eq!(scheduled::undo(&b.c(), gone.token).unwrap(), 2);
    let after = b.actions();
    assert_eq!(serde_json::to_string(&before).unwrap(), serde_json::to_string(&after).unwrap());
    assert!(scheduled::undo(&b.c(), gone.token).is_err(), "once");
    b.go("b");
    assert_eq!(b.trashed("b").len(), 1);
}

/// The undo brings back what was agreed to, not what the file is by then.
#[test]
fn put_back_after_a_change_it_asks_again() {
    let b = waiting("sc3");
    b.back("a");
    b.scan_as("a", ScanMode::Deep);
    let gone = scheduled::cancel(&b.c(), &ids(&view(&b))).unwrap();
    b.put("a", "Copies/a.mp3", b"edited since", T + 5000);
    b.scan_as("a", ScanMode::Deep);
    scheduled::undo(&b.c(), gone.token).unwrap();
    let v = view(&b);
    assert_eq!(v.groups.iter().map(|g| g.files).sum::<i64>(), 1, "only the other drive's");
    assert_eq!(v.trouble.len(), 1);
    b.go("a");
    assert!(b.at("a", "Copies/a.mp3").exists());
}

/// Taken off, then decided the other way round: the undo must not leave both
/// copies to be erased.
#[test]
fn putting_back_never_erases_both_copies() {
    let b = waiting("sc4");
    let one = b.actions().into_iter().find(|a| a.target_location_id == "b").unwrap();
    let gone = scheduled::cancel(&b.c(), &[one.id]).unwrap();
    db::add_user_actions(&b.c(), &[NewAction { kind: "delete".into(), target_location_id: "b".into(), target_rel: one.source_rel.clone(), source_location_id: "b".into(), source_rel: one.target_rel.clone(), size: 1, proof: "same".into(), ..Default::default() }]).unwrap();
    b.approve(&b.one(&one.source_rel));
    assert_eq!(scheduled::undo(&b.c(), gone.token).unwrap(), 0);
    b.go("b");
    assert_eq!(b.trashed("b").len(), 1);
}

#[test]
fn a_file_that_changed_while_away_is_shown_as_trouble() {
    let b = waiting("sc5");
    b.back("a");
    b.put("a", "Copies/a.mp3", b"edited since", T + 5000);
    b.scan_as("a", ScanMode::Quick);
    let v = view(&b);
    assert_eq!((v.trouble.len(), v.groups.len()), (1, 1));
    assert!(v.trouble[0].files[0].note.is_some(), "with the reason");
    let id = v.trouble[0].files[0].id;
    assert_eq!(scheduled::cancel(&b.c(), &[id]).unwrap().changes, 1);
    assert!(view(&b).trouble.is_empty());
}

/// A routine that erases what another vault has comes to a file whose erase
/// was approved for the sake of a copy beside it: the approval still stands
/// on that copy, and both are compared.
#[test]
fn an_approved_erase_never_stands_on_something_else() {
    let b = Bench::new("sc6", &[("a", "vault")]);
    b.put("a", "Music/s.mp3", b"song", T);
    b.put("a", "Copies/s.mp3", b"song", T);
    b.scan_all(ScanMode::Deep);
    let p = report(&b, "within").pairs.remove(0);
    let one = clean(&b, "within", &p, None).unwrap().remove(0);
    let alone = NewAction { kind: "delete".into(), target_location_id: "a".into(), target_rel: one.target_rel.clone(), source_location_id: "a".into(), source_rel: one.target_rel.clone(), size: 4, routine_id: Some("r".into()), ..Default::default() };
    db::replace_pending_actions(&b.c(), &[alone]).unwrap();
    let now = b.one(&one.target_rel);
    assert_eq!((now.source_rel, now.proof, now.routine_id, now.status.as_str()), (one.source_rel, one.proof, None, "approved"));
}
