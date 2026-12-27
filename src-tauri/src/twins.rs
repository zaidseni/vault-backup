//! Twins: files in one folder whose names differ only in capitals. NTFS can
//! hold them (case-sensitive folders, drives written by other systems), but
//! the catalog compares paths without case on purpose: a file renamed only
//! in its capitals must stay the same file, or its copy is trashed and
//! rewritten at every session. One record cannot stand for two files, so
//! twins get none. They are listed apart (table `twins`), nothing is planned
//! for or against them, and the app never erases or replaces one.
//!
//! In an ordinary folder it is worse than ambiguous: Windows opens the same
//! file for both names. `opens_another` finds that out before a file is
//! moved, replaced or copied under a name that is not its own.

use crate::db;
use crate::models::Location;
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// The catalog's idea of "the same path".
pub fn key(rel: &str) -> String {
    rel.replace('\\', "/").to_lowercase()
}

fn names_in(dir: &Path) -> Vec<String> {
    fs::read_dir(dir).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()).unwrap_or_default()
}

/// Is there an entry with exactly these capitals?
pub fn listed(path: &Path) -> bool {
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => holds(dir, name),
        _ => false,
    }
}

fn holds(dir: &Path, name: &OsStr) -> bool {
    fs::read_dir(dir).is_ok_and(|d| d.flatten().any(|e| e.file_name() == name))
}

/// Does the folder hold two entries under this name?
pub fn has_twin(path: &Path) -> bool {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return false };
    let want = name.to_string_lossy().to_lowercase();
    names_in(dir).iter().filter(|n| n.to_lowercase() == want).count() > 1
}

/// Does Windows open a different file than the one this path names? A name
/// that is only written with other capitals than on the disk is fine, as
/// long as no second entry has exactly the capitals asked for.
pub fn opens_another(path: &Path) -> bool {
    fs::canonicalize(path).is_ok_and(|real| differs(path, &real, holds))
}

fn differs(asked: &Path, real: &Path, holds: impl Fn(&Path, &OsStr) -> bool) -> bool {
    let mut dir = real.parent();
    for (a, r) in asked.components().rev().zip(real.components().rev()) {
        let (Component::Normal(a), Component::Normal(r)) = (a, r) else { break };
        if a != r {
            if a.to_string_lossy().to_lowercase() != r.to_string_lossy().to_lowercase() {
                break; // a link or a short name: another matter
            }
            if dir.is_some_and(|d| holds(d, a)) {
                return true;
            }
        }
        dir = dir.and_then(Path::parent);
    }
    false
}

/// Answers, for a run of changes, whether a path may be touched: twins on
/// record, and twins on the disk that no scan has seen yet. Each folder is
/// listed once.
pub struct Guard {
    known: HashSet<(String, String)>,
    folders: HashMap<PathBuf, HashMap<String, Vec<String>>>,
}

impl Guard {
    pub fn load(c: &rusqlite::Connection) -> Result<Self> {
        Ok(Guard { known: db::twin_keys(c)?, folders: HashMap::new() })
    }

    /// The reason to leave `rel` alone, if there is one.
    pub fn refuse(&mut self, loc: &Location, rel: &str) -> Option<String> {
        let clash = self.known.contains(&(loc.id.clone(), key(rel))) || (loc.online && self.on_disk(&Path::new(&loc.root_path).join(rel)));
        clash.then(|| format!("{rel}: {} has another file with this name in other capitals; both are left alone. Rename one, then scan", loc.name))
    }

    fn on_disk(&mut self, path: &Path) -> bool {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else { return false };
        let names = self.folders.entry(dir.to_path_buf()).or_insert_with(|| {
            let mut m: HashMap<String, Vec<String>> = HashMap::new();
            for n in names_in(dir) {
                m.entry(n.to_lowercase()).or_default().push(n);
            }
            m
        });
        let name = name.to_string_lossy();
        match names.get(&name.to_lowercase()).map(|v| v.as_slice()) {
            None | Some([]) => false,
            // The other capitals only, in a folder that tells them apart:
            // writing here would make twins.
            Some([one]) => *one != name && !path.exists(),
            Some(_) => true,
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::db::Db;
    use crate::engine::EngineOptions;
    use crate::models::*;
    use crate::scan::{scan_location_mode, NoSink, ScanMode};
    use std::sync::{atomic::AtomicBool, Arc};
    use std::time::{Duration, UNIX_EPOCH};

    const A: &str = "Pictures/Photo_SET_X.png";
    const B: &str = "Pictures/Photo_Set_X.png";
    const T: u64 = 1_700_000_000;

    struct Bench {
        dir: PathBuf,
        db: Db,
        locs: Vec<Location>,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    /// Lets a folder hold twins, as other systems and tools do.
    fn case_sensitive(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        let out = std::process::Command::new("fsutil").args(["file", "setCaseSensitiveInfo"]).arg(dir).arg("enable").output().unwrap();
        assert!(out.status.success(), "fsutil could not make {} case-sensitive", dir.display());
    }

    impl Bench {
        fn new(tag: &str, drives: &[(&str, &str)]) -> Bench {
            let dir = std::env::temp_dir().join(format!("vault-backup-twins-{tag}-{}", uuid::Uuid::new_v4()));
            let db = Db::open(&dir.join("data")).unwrap();
            let c = db.conn().unwrap();
            let locs: Vec<Location> = drives
                .iter()
                .map(|(id, kind)| {
                    let root = dir.join(id);
                    fs::create_dir_all(&root).unwrap();
                    Location { id: id.to_string(), name: id.to_uppercase(), kind: kind.to_string(), root_path: root.to_string_lossy().into(), online: true, last_seen: Some(db::now()), created_at: db::now(), ..Default::default() }
                })
                .collect();
            for l in &locs {
                db::insert_location(&c, l).unwrap();
            }
            Bench { dir, db, locs }
        }
        fn at(&self, id: &str, rel: &str) -> PathBuf {
            self.dir.join(id).join(rel.replace('/', "\\"))
        }
        fn put(&self, id: &str, rel: &str, bytes: &[u8], mtime: u64) {
            let p = self.at(id, rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, bytes).unwrap();
            fs::File::options().write(true).open(&p).unwrap().set_modified(UNIX_EPOCH + Duration::from_secs(mtime)).unwrap();
        }
        fn twins(&self, id: &str) {
            case_sensitive(&self.dir.join(id).join("Pictures"));
            self.put(id, A, b"first", T);
            self.put(id, B, b"second one", T + 500);
        }
        fn twins_whole(&self, id: &str) {
            assert_eq!(fs::read(self.at(id, A)).unwrap(), b"first");
            assert_eq!(fs::read(self.at(id, B)).unwrap(), b"second one");
        }
        fn loc(&self, id: &str) -> &Location {
            self.locs.iter().find(|l| l.id == id).unwrap()
        }
        fn scan(&self, id: &str, mode: ScanMode) {
            scan_location_mode(&self.db, &NoSink, "scan", self.loc(id), mode, Arc::default());
        }
        fn rels(&self, id: &str) -> Vec<String> {
            let c = self.db.conn().unwrap();
            let mut st = c.prepare("SELECT rel_path FROM files WHERE location_id = ?1 ORDER BY rel_path").unwrap();
            let rows = st.query_map([id], |r| r.get(0)).unwrap();
            rows.map(Result::unwrap).collect()
        }
        fn listed(&self, id: &str) -> Vec<(String, i64)> {
            db::list_twins(&self.db.conn().unwrap(), id).unwrap().into_iter().map(|t| (t.rel_path, t.size)).collect()
        }
        fn plan(&self) -> Vec<Action> {
            crate::plan::rebuild_with(&self.db, self.locs.clone()).unwrap();
            db::list_actions(&self.db.conn().unwrap(), Some("pending"), None, 100).unwrap()
        }
        /// Approves `actions` as they are and carries them out on `id`.
        fn force(&self, id: &str, actions: &[NewAction]) -> Vec<Action> {
            let c = self.db.conn().unwrap();
            db::replace_pending_actions(&c, actions).unwrap();
            let ids: Vec<i64> = db::list_actions(&c, Some("pending"), None, 100).unwrap().iter().map(|a| a.id).collect();
            db::set_actions_status(&c, &ids, "approved").unwrap();
            // As if every drive had been scanned since it came.
            self.locs.iter().for_each(crate::fresh::mark);
            crate::apply::apply(&self.db, &NoSink, self.loc(id), Arc::default(), Arc::default(), &EngineOptions::default());
            db::list_actions(&c, None, None, 100).unwrap()
        }
    }

    fn act(kind: &str, target: &str, target_rel: &str, source: &str, source_rel: &str, reason: &str) -> NewAction {
        NewAction { kind: kind.into(), target_location_id: target.into(), target_rel: target_rel.into(), source_location_id: source.into(), source_rel: source_rel.into(), size: 5, reason: reason.into(), ..Default::default() }
    }

    #[test]
    fn a_scan_lists_twins_and_tracks_them_again_once_renamed() {
        let b = Bench::new("scan", &[("v", "vault")]);
        b.twins("v");
        b.put("v", "Pictures/other.png", b"other", T);
        // What an older version left: one record for the two files.
        let c = b.db.conn().unwrap();
        db::upsert_file(&c, "v", A, 10, 1, Some("stale"), "s").unwrap();
        for mode in [ScanMode::Quick, ScanMode::Staged, ScanMode::Deep, ScanMode::Verify] {
            b.scan("v", mode);
            assert_eq!(b.listed("v"), [(A.to_string(), 5), (B.to_string(), 10)], "{mode:?}");
            assert_eq!(b.rels("v"), ["Pictures/other.png"], "{mode:?}");
        }
        let (files, bytes, _) = db::location_stats(&c, "v").unwrap();
        assert_eq!((files, bytes), (3, 20), "the drive's count is what a scan counts");
        // No other way into the record either.
        db::upsert_file(&c, "v", B, 1, 1, None, "s").unwrap();
        assert_eq!(b.rels("v").len(), 1);

        fs::rename(b.at("v", B), b.at("v", "Pictures/Photo 2.png")).unwrap();
        b.scan("v", ScanMode::Deep);
        assert!(b.listed("v").is_empty());
        assert_eq!(b.rels("v"), ["Pictures/other.png", "Pictures/Photo 2.png", A]);
        let (size, _, hash) = db::get_file(&c, "v", A).unwrap().unwrap();
        assert_eq!((size, hash.as_deref()), (5, Some(blake3::hash(b"first").to_hex().as_str())));
    }

    /// The other vault has a newer file under one of the two names, which
    /// used to erase whichever twin the record was named after.
    #[test]
    fn nothing_is_planned_or_erased_on_the_strength_of_a_twin() {
        let b = Bench::new("erase", &[("v", "vault"), ("w", "vault")]);
        b.twins("v");
        b.put("w", B, b"edited later", T + 9000);
        b.put("w", "Pictures/copy.png", b"first", T);
        b.scan("v", ScanMode::Deep);
        b.scan("w", ScanMode::Deep);
        assert!(b.plan().is_empty(), "{:?}", b.plan());

        // Approved before the pair was known, or asked for by hand.
        let done = b.force("v", &[act("delete", "v", A, "w", B, "Older version; W has the most recent one"), act("delete", "v", B, "w", "Pictures/copy.png", "Same content as W")]);
        assert!(done.iter().all(|a| a.status == "failed" && a.note.as_deref().unwrap_or("").contains("other capitals")), "{done:?}");
        // Every other file of the folder may go, but not "the whole folder".
        let c = b.db.conn().unwrap();
        db::upsert_file(&c, "v", "Pictures/extra.png", 5, 1, None, "s").unwrap();
        db::replace_pending_actions(&c, &[act("delete", "v", "Pictures/extra.png", "w", "Pictures/copy.png", "Same content as W")]).unwrap();
        let rows = crate::review::folders(&c, Some("pending")).unwrap();
        assert_eq!((rows[0].whole, rows[0].places[0].files), (false, 3));
        // Nor is a twin good enough as the copy that stays.
        let done = b.force("w", &[act("delete", "w", "Pictures/copy.png", "v", A, "Same content as V")]);
        assert!(done.iter().all(|a| a.status == "failed"), "{done:?}");
        assert!(b.at("w", "Pictures/copy.png").exists());
        b.twins_whole("v");
    }

    /// No scan has seen the pair: the folder itself is asked.
    #[test]
    fn twins_made_since_the_last_scan_are_left_alone() {
        let b = Bench::new("unseen", &[("v", "vault"), ("p", "device")]);
        b.twins("v");
        b.put("p", A, b"newer", T + 9000);
        let c = b.db.conn().unwrap();
        db::upsert_file(&c, "v", A, 5, T as i64, None, "s").unwrap();
        let done = b.force("v", &[act("replace", "v", A, "p", A, "Newer version")]);
        assert_eq!(done[0].status, "failed", "{done:?}");
        b.twins_whole("v");
        // One of them only: a copy would make the pair.
        fs::remove_file(b.at("v", B)).unwrap();
        let done = b.force("v", &[act("copy", "v", B, "p", A, "")]);
        assert_eq!(done[0].status, "failed", "{done:?}");
        assert!(!b.at("v", B).exists());
    }

    /// Twins on a device used to be reported as backed up after one of them
    /// was copied. Now neither is, and the drive says so.
    #[test]
    fn twins_on_a_device_are_not_copied_by_halves() {
        let b = Bench::new("copy", &[("p", "device"), ("v", "vault")]);
        b.twins("p");
        b.put("p", "Pictures/other.png", b"other", T);
        b.scan("p", ScanMode::Quick);
        let plan = b.plan();
        assert_eq!(plan.iter().map(|a| a.source_rel.as_str()).collect::<Vec<_>>(), ["Pictures/other.png"]);
        let done = b.force("v", &[act("copy", "v", A, "p", A, ""), act("copy", "v", "Pictures/other.png", "p", "Pictures/other.png", "")]);
        let status = |rel: &str| done.iter().find(|a| a.source_rel == rel).unwrap().status.clone();
        assert_eq!((status(A), status("Pictures/other.png")), ("failed".into(), "done".into()));
        assert!(!b.at("v", A).exists());
        assert_eq!(b.listed("p").len(), 2);
        b.twins_whole("p");
        // Neither the report nor Home calls the device backed up.
        let c = b.db.conn().unwrap();
        assert_eq!(crate::rules::device_report(&c, &b.locs, "p").unwrap().location.twins, 2);
        let home = crate::commands::protection_inner(&c).unwrap();
        let pictures = home.iter().find(|f| f.folder == "Pictures").unwrap();
        assert_eq!((pictures.on_vault, pictures.unprotected), (1, 2));
    }

    /// A device file that shares its name with twins on the vault looks
    /// missing there; copying it could only go wrong, so it is not planned.
    #[test]
    fn no_copy_is_planned_onto_twins() {
        let b = Bench::new("onto", &[("p", "device"), ("v", "vault")]);
        b.twins("v");
        b.put("p", A, b"third", T);
        b.put("p", "Pictures/other.png", b"other", T);
        b.scan("p", ScanMode::Quick);
        b.scan("v", ScanMode::Quick);
        assert_eq!(b.plan().iter().map(|a| a.source_rel.as_str()).collect::<Vec<_>>(), ["Pictures/other.png"]);
    }

    /// A replace from before the twin appeared: putting the old file back
    /// would have to move past it.
    #[test]
    fn undo_leaves_twins_alone() {
        let b = Bench::new("undo", &[("v", "vault")]);
        b.twins("v");
        let old = format!("{}/stamp/{A}", crate::locations::TRASH_DIR);
        b.put("v", &old, b"before", T);
        let c = b.db.conn().unwrap();
        let id = db::insert_change(&c, None, "v", "replace", A, "p", A, 5, "", Some("stamp"), None).unwrap();
        let mut ch = db::get_change(&c, id).unwrap().unwrap();
        assert!(crate::undo::undo_one(&c, std::slice::from_ref(b.loc("v")), &mut ch, "undo").is_err());
        b.twins_whole("v");
        assert_eq!(fs::read(b.at("v", &old)).unwrap(), b"before");
    }

    #[test]
    fn a_job_reports_twins_on_either_side() {
        let b = Bench::new("job", &[("p", "device"), ("v", "vault")]);
        b.twins("p");
        b.put("p", "Pictures/other.png", b"other", T);
        let c = b.db.conn().unwrap();
        let input = JobInput { id: None, name: "j".into(), source_location_id: "p".into(), source_subpath: String::new(), dest_location_id: "v".into(), dest_subpath: String::new(), mode: "mirror".into(), verify: true, excludes: vec![], on_conflict: "replace_all".into() };
        let run = |input: &JobInput| {
            let job = db::save_job(&c, input).unwrap();
            let (src, dst) = (b.loc(&job.source_location_id), b.loc(&job.dest_location_id));
            let id = db::insert_run(&c, &job.id, &db::now()).unwrap();
            crate::sync::run_job(&b.db, &NoSink, &job, src, dst, id, Arc::default(), Arc::default(), &EngineOptions::default());
            db::last_run(&c, &job.id).unwrap().unwrap()
        };
        let r = run(&input);
        assert_eq!((r.copied, r.failed), (1, 2), "{:?}", r.errors);
        assert!(!b.at("v", A).exists());
        // The other way round: the device's twins are neither replaced nor
        // cleared away by the mirror.
        b.put("v", "Pictures/new.png", b"new", T);
        let back = JobInput { source_location_id: "v".into(), dest_location_id: "p".into(), ..input };
        let r = run(&back);
        assert_eq!((r.copied, r.deleted, r.failed), (1, 0, 2), "{:?}", r.errors);
        b.put("v", A, b"replacement", T + 9000);
        let r = run(&back);
        assert_eq!((r.copied, r.deleted, r.failed), (0, 0, 1), "{:?}", r.errors);
        b.twins_whole("p");
    }

    #[test]
    fn a_rename_never_lands_on_the_twin() {
        let b = Bench::new("rename", &[("v", "vault")]);
        b.twins("v");
        let at = b.at("v", A).to_string_lossy().to_string();
        assert!(crate::files::rename(&at, "Photo_Set_X.png").is_err());
        b.twins_whole("v");
        // Another name, or other capitals nobody has, are fine.
        let moved = crate::files::rename(&at, "photo_set_x.png").unwrap();
        assert_eq!(fs::read(&moved).unwrap(), b"first");
        let moved = crate::files::rename(&moved, "Photo 2.png").unwrap();
        assert_eq!(fs::read(&moved).unwrap(), b"first");
        assert_eq!(fs::read(b.at("v", B)).unwrap(), b"second one");
        // In an ordinary folder a change of capitals is still a rename.
        b.put("v", "Music/song.mp3", b"song", T);
        crate::files::rename(&b.at("v", "Music/song.mp3").to_string_lossy(), "Song.mp3").unwrap();
        assert!(listed(&b.at("v", "Music/Song.mp3")) && !listed(&b.at("v", "Music/song.mp3")));
    }

    /// The engine under everything else refuses to replace a twin.
    #[test]
    fn the_engine_does_not_replace_a_twin() {
        let b = Bench::new("engine", &[("v", "vault")]);
        b.twins("v");
        b.put("v", "Music/new.png", b"replacement", T);
        let opts = crate::engine::CopyOptions::default();
        let r = crate::engine::copy_file(&b.at("v", "Music/new.png"), &b.at("v", A), 0, &opts, &AtomicBool::new(false), &AtomicBool::new(false), |_| {});
        assert!(r.is_err());
        b.twins_whole("v");
        // By hand, exactly the file that was picked goes to the trash.
        crate::engine::move_to_trash(&b.dir.join("v"), A, "stamp").unwrap();
        assert!(!b.at("v", A).exists());
        assert_eq!(fs::read(b.at("v", B)).unwrap(), b"second one");
        assert_eq!(fs::read(b.at("v", crate::locations::TRASH_DIR).join("stamp").join("Pictures").join("Photo_SET_X.png")).unwrap(), b"first");
    }

    /// An ordinary folder with twins cannot be made with Windows' own tools,
    /// so what it answers is played here.
    #[test]
    fn a_name_that_opens_another_file_is_noticed() {
        let on_disk = |names: &'static [&'static str]| move |_: &Path, n: &OsStr| names.iter().any(|x| OsStr::new(x) == n);
        let real = Path::new(r"\\?\E:\Pictures\Photo_Set.png");
        assert!(differs(Path::new(r"E:\Pictures\Photo_SET.png"), real, on_disk(&["Photo_SET.png", "Photo_Set.png"])));
        assert!(!differs(Path::new(r"E:\Pictures\Photo_Set.png"), real, on_disk(&["Photo_SET.png", "Photo_Set.png"])));
        assert!(!differs(Path::new(r"E:\Pictures\PHOTO_SET.png"), real, on_disk(&["Photo_Set.png"])), "only written differently");
        assert!(differs(Path::new(r"E:\pictures\Photo_Set.png"), real, on_disk(&["Pictures", "pictures"])), "the folder can be the twin");
        assert!(!differs(Path::new(r"E:\Pictures\link.png"), real, on_disk(&["link.png"])), "a link leads elsewhere by design");
        // And on a real, ordinary folder.
        let b = Bench::new("ordinary", &[("v", "vault")]);
        b.put("v", "Music/Song.mp3", b"song", T);
        assert!(!opens_another(&b.at("v", "music/SONG.mp3")));
        assert!(!has_twin(&b.at("v", "music/SONG.mp3")));
        assert!(crate::engine::move_to_trash(&b.dir.join("v"), "music/SONG.mp3", "stamp").is_ok());
    }
}
