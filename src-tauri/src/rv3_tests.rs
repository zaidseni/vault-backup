//! Review: ways a change taken off, or a name nobody ticked, still goes.

use crate::apply::apply_only;
use crate::engine::EngineOptions;
use crate::models::*;
use crate::offline_tests::{Bench, T};
use crate::scan::{ScanMode, Sink};
use crate::{db, keep_on, library, plan, scheduled};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

struct Hook<F: Fn(&JobProgress) + Sync>(F);
impl<F: Fn(&JobProgress) + Sync> Sink for Hook<F> {
    fn scan(&self, _: &ScanProgress) {}
    fn job(&self, _: &JobProgress) {}
    fn apply(&self, p: &JobProgress) {
        (self.0)(p)
    }
}

fn opts(scope: &str) -> DedupOptions {
    DedupOptions { scope: scope.into(), ..Default::default() }
}
fn rows(b: &Bench, scope: &str) -> Vec<DupPair> {
    library::dedup_pairs(&b.c(), &opts(scope), &b.locs(), 1000).unwrap().pairs
}
fn pick(p: &DupPair, files: Option<Vec<String>>) -> [DupPick; 1] {
    [DupPick { key: p.key.clone(), files, stamp: Some(p.stamp.clone()) }]
}
fn erase(t: (&str, &str), s: (&str, &str), size: i64) -> NewAction {
    NewAction { kind: "delete".into(), target_location_id: t.0.into(), target_rel: t.1.into(), source_location_id: s.0.into(), source_rel: s.1.into(), size, proof: "same".into(), ..Default::default() }
}
fn ask(b: &Bench, a: NewAction) -> Action {
    let rel = a.target_rel.clone();
    db::add_user_actions(&b.c(), &[a]).unwrap();
    b.approve(&b.one(&rel));
    b.one(&rel)
}
fn run(b: &Bench, target: &str, hook: impl Fn(&JobProgress) + Sync) {
    apply_only(&b.db, &Hook(hook), &b.loc(target), None, Arc::default(), Arc::default(), &EngineOptions::default());
}
/// A routine that erases by itself, at once, what vault b has as well.
fn erases_alone(b: &Bench) -> Action {
    crate::routines::save(
        &b.c(),
        &b.locs(),
        &RoutineInput {
            name: "Old shots".into(),
            scope: Scope { location_id: Some("a".into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
            matcher: Match { copies: Some("on_vault".into()), ..Default::default() },
            action: RoutineAction { kind: "erase".into(), ..Default::default() },
            trigger: Some(Trigger { kind: "connected".into(), ..Default::default() }),
            ask_first: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    plan::rebuild(&b.db).unwrap();
    let a = b.one("Shots/x.png");
    assert!(a.status == "approved" && a.routine_id.is_some(), "{a:?}");
    a
}
fn shots(tag: &str) -> Bench {
    let b = Bench::new(tag, &[("a", "vault"), ("b", "vault")]);
    for d in ["a", "b"] {
        b.put(d, "Shots/x.png", b"a shot", T);
        b.put(d, &format!("Own/{d}.txt"), d.as_bytes(), T);
    }
    b.scan_all(ScanMode::Deep);
    b
}
fn off(status: &str) -> bool {
    !matches!(status, "approved" | "scheduled")
}

/// Trouble of a routine that acts alone: taken off, the next plan does it.
#[test]
fn rv3_failed_routine_change_taken_off_stays_off() {
    let mut back = Vec::new();
    for (status, fault) in [("failed", None), ("pending", Some("changed")), ("void", Some("gone"))] {
        let b = shots("rv1");
        let a = erases_alone(&b);
        b.c().execute("UPDATE actions SET status = ?2, fault = ?3, note = 'x' WHERE id = ?1", rusqlite::params![a.id, status, fault]).unwrap();
        assert_eq!(scheduled::cancel(&b.c(), &[a.id]).unwrap().changes, 1);
        plan::rebuild(&b.db).unwrap();
        let now = b.one("Shots/x.png").status;
        b.go("a");
        if !off(&now) || !b.at("a", "Shots/x.png").exists() {
            back.push(format!("{status}: taken off, then {now}, on disk {}", b.at("a", "Shots/x.png").exists()));
        }
    }
    assert!(back.is_empty(), "{back:#?}");
}

/// Taken off while its two copies are compared, and the other drive is pulled.
#[test]
fn rv3_taken_off_during_a_run_that_then_fails_stays_off() {
    let b = shots("rv2");
    let a = erases_alone(&b);
    let once = AtomicBool::new(false);
    run(&b, "a", |p| {
        if p.step == "comparing" && !once.swap(true, Ordering::SeqCst) {
            assert_eq!(scheduled::cancel(&b.c(), &[a.id]).unwrap().changes, 1);
            b.away("b");
        }
    });
    assert!(once.load(Ordering::SeqCst));
    let after_run = b.one("Shots/x.png").status;
    b.back("b");
    b.scan_as("b", ScanMode::Deep);
    let now = b.one("Shots/x.png").status;
    b.go("a");
    assert!(b.at("a", "Shots/x.png").exists(), "after the run {after_run}, after the scan {now}");
}

/// A forgotten change gives its number to the next one.
#[test]
fn rv3_taken_off_during_a_run_and_its_number_used_again() {
    let b = shots("rv3");
    b.put("a", "Own/other.txt", b"other", T);
    b.put("b", "Own/other.txt", b"other", T);
    b.scan_all(ScanMode::Deep);
    let a = ask(&b, erase(("a", "Shots/x.png"), ("b", "Shots/x.png"), 6));
    b.c().execute("DELETE FROM actions WHERE id <> ?1", [a.id]).unwrap();
    b.c().execute("UPDATE actions SET seen_stamp = 'user' WHERE id = ?1", [a.id]).unwrap();
    let new = std::sync::Mutex::new(0);
    run(&b, "a", |p| {
        if p.step == "comparing" && *new.lock().unwrap() == 0 {
            scheduled::cancel(&b.c(), &[a.id]).unwrap();
            *new.lock().unwrap() = ask(&b, erase(("a", "Own/other.txt"), ("b", "Own/other.txt"), 5)).id;
        }
    });
    assert!(b.at("a", "Shots/x.png").exists(), "taken off (id {}), erased all the same: the new change has id {}", a.id, new.lock().unwrap());
}

/// The undo must not push out a decision made since.
#[test]
fn rv3_undo_leaves_a_newer_change_alone() {
    let b = shots("rv4");
    b.put("a", "Own/other.txt", b"other", T);
    b.put("b", "Own/other.txt", b"other", T);
    b.scan_all(ScanMode::Deep);
    b.c().execute("DELETE FROM actions", []).unwrap();
    let a = ask(&b, erase(("a", "Shots/x.png"), ("b", "Shots/x.png"), 6));
    let gone = scheduled::cancel(&b.c(), &[a.id]).unwrap();
    let new = ask(&b, erase(("a", "Own/other.txt"), ("b", "Own/other.txt"), 5));
    scheduled::undo(&b.c(), gone.token).unwrap();
    assert!(b.actions().iter().any(|x| x.target_rel == "Own/other.txt"), "ids {} and {}: {:?}", a.id, new.id, b.actions().iter().map(|x| &x.target_rel).collect::<Vec<_>>());
}

/// Taken off, then "keep both" (Find) or "reject" (Review), then the undo.
#[test]
fn rv3_undo_does_not_overrule_keep_both() {
    let b = Bench::new("rv5", &[("a", "vault")]);
    b.put("a", "Music/s.mp3", b"song", T);
    b.put("a", "Copies/s.mp3", b"song", T);
    b.scan_all(ScanMode::Deep);
    let row = rows(&b, "within").remove(0);
    let todo = library::dedup_clean(&b.c(), &opts("within"), &b.locs(), &pick(&row, None)).unwrap();
    let gone = scheduled::cancel(&b.c(), &[todo[0].id]).unwrap();
    let row = rows(&b, "within").remove(0);
    assert_eq!(library::dedup_both(&b.c(), &opts("within"), &pick(&row, None)).unwrap(), 1);
    scheduled::undo(&b.c(), gone.token).unwrap();
    b.go("a");
    assert!(b.at("a", "Music/s.mp3").exists() && b.at("a", "Copies/s.mp3").exists(), "both were to stay; trash: {:?}", b.trashed("a"));
}
#[test]
fn rv3_undo_does_not_overrule_a_rejection() {
    let b = shots("rv6");
    let a = b.actions().into_iter().find(|a| a.kind == "delete").unwrap();
    b.approve(&a);
    let gone = scheduled::cancel(&b.c(), &[a.id]).unwrap();
    db::set_actions_status(&b.c(), &[a.id], "rejected").unwrap();
    scheduled::undo(&b.c(), gone.token).unwrap();
    b.go("a");
    b.go("b");
    assert!(b.at("a", "Shots/x.png").exists() && b.at("b", "Shots/x.png").exists());
}

/// A copy over a file, taken off; that file then justifies an erase; undo.
#[test]
fn rv3_undo_of_a_copy_over_the_file_that_stays() {
    copy_over_the_file_that_stays("rv7", true);
}
/// The same without the Scheduled page: both simply approved.
#[test]
fn rv3_a_copy_over_the_file_that_stays() {
    copy_over_the_file_that_stays("rv11", false);
}
fn copy_over_the_file_that_stays(tag: &str, undo: bool) {
    let b = Bench::new(tag, &[("a", "vault"), ("b", "vault"), ("c", "vault")]);
    b.put("a", "Docs/x.txt", b"the text", T);
    b.put("b", "Docs/x.txt", b"the text", T);
    b.put("c", "New/x.txt", b"quite another", T + 9);
    b.scan_all(ScanMode::Deep);
    b.plan(&[&crate::planned::virtual_path("c", "New/x.txt")], &crate::planned::virtual_path("b", "Docs"), false);
    let over = b.actions().into_iter().find(|a| a.kind == "copy" && a.target_location_id == "b").unwrap();
    b.approve(&over);
    b.c().execute("DELETE FROM actions WHERE id <> ?1", [over.id]).unwrap();
    let gone = undo.then(|| scheduled::cancel(&b.c(), &[over.id]).unwrap());
    db::add_user_actions(&b.c(), &[erase(("a", "Docs/x.txt"), ("b", "Docs/x.txt"), 8)]).unwrap();
    b.approve(&b.actions().into_iter().find(|a| a.kind == "delete").unwrap());
    if let Some(gone) = gone {
        scheduled::undo(&b.c(), gone.token).unwrap();
    }
    b.go("a");
    b.go("b");
    let left = ["a", "b"].iter().any(|d| std::fs::read(b.at(d, "Docs/x.txt")).is_ok_and(|x| x == b"the text"));
    assert!(left, "the text is only in the trash: a {:?}, b {:?}", b.trashed("a"), b.trashed("b"));
}

/// One of two names ticked, then "keep on" a third drive in the review.
#[test]
fn rv3_keep_on_a_third_drive_never_drops_the_name_that_stays() {
    let b = Bench::new("rv8", &[("a", "vault"), ("c", "vault")]);
    b.put("a", "Work/draft 2.docx", b"a form", T);
    b.put("a", "Work/draft 3.docx", b"a form", T + 60);
    b.put("c", "Own/c.txt", b"c", T);
    b.scan_all(ScanMode::Deep);
    let row = rows(&b, "within").into_iter().find(|p| p.renamed).unwrap();
    let first = row.sample[0].other_rel.clone();
    library::dedup_keep(&b.c(), &opts("within"), &b.locs(), &pick(&row, Some(vec![first.clone()])), "other").unwrap();
    let row = rows(&b, "within").into_iter().find(|p| p.renamed).unwrap();
    let (stays, goes) = (row.sample[0].keep_rel.clone(), row.sample[0].other_rel.clone());
    assert_eq!(stays, first);
    let todo = library::dedup_clean(&b.c(), &opts("within"), &b.locs(), &pick(&row, Some(vec![goes.clone()]))).unwrap();
    let groups = keep_on::groups_of(&b.c(), &[todo[0].id]).unwrap();
    keep_on::keep_on(&b.c(), &b.locs(), &groups, keep_on::To::Drive("c", None)).unwrap();
    plan::rebuild(&b.db).unwrap();
    let copy = b.actions().into_iter().find(|a| a.kind == "copy" && a.target_location_id == "c").unwrap();
    b.approve(&copy);
    b.go("c");
    b.go("a");
    assert!(b.at("a", &stays).exists() || b.at("c", &stays).exists(), "only {goes} was ticked; {stays} is gone too: a {:?}; on c now: {}", b.trashed("a"), copy.target_rel);
}

/// Numbered on purpose, with no file without a number: two names.
#[test]
fn rv3_two_numbers_are_two_names() {
    let b = Bench::new("rv9", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Hours/Timesheet (11).docx", b"an empty form", T);
    b.put("b", "Hours/Timesheet (12).docx", b"an empty form", T);
    b.scan_all(ScanMode::Deep);
    let n: usize = ["a", "b"].iter().map(|d| db::set_actions_status_for_vault(&b.c(), d, "pending", "approved").unwrap()).sum();
    b.go("a");
    b.go("b");
    assert!(b.at("a", "Hours/Timesheet (11).docx").exists() && b.at("b", "Hours/Timesheet (12).docx").exists(), "\"approve all\" took {n}");
}

/// Sound: a copy taken off while its bytes are under way does not land.
#[test]
fn rv3_a_move_taken_off_midway_does_not_land() {
    let b = Bench::new("rv10", &[("a", "vault"), ("b", "vault")]);
    b.put("a", "Films/f.bin", &vec![5u8; 220_000_000], T);
    b.put("b", "Own/b.txt", b"b", T);
    b.scan_all(ScanMode::Quick);
    b.plan(&[&crate::planned::virtual_path("a", "Films/f.bin")], &crate::planned::virtual_path("b", "Films"), true);
    let id = b.one("Films/f.bin").id;
    let hit = AtomicBool::new(false);
    run(&b, "b", |p| {
        if !p.done && b.at("b", "Films").exists() && !b.at("b", "Films/f.bin").exists() && !hit.swap(true, Ordering::SeqCst) {
            scheduled::cancel(&b.c(), &[id]).unwrap();
        }
    });
    eprintln!("caught midway: {}", hit.load(Ordering::SeqCst));
    assert!(!hit.load(Ordering::SeqCst) || (b.at("a", "Films/f.bin").exists() && !b.at("b", "Films/f.bin").exists()));
}
