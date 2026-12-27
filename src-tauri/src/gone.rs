//! Files on record that a scan did not find any more, when they are so many
//! that the scan stopped (`scan::scan_inner`: more than half). The record is
//! kept then, because a failing drive looks the same. The owner who moved or
//! erased the files says so on the drive's page.
//!
//! What they agree to is this list and nothing else: the scan that follows
//! has to miss exactly the same files, on the drive that carries this
//! drive's marker, with every folder read and none of the files answering
//! when asked for by name. Otherwise the record is kept again.

use crate::db::IndexedFile;
use crate::models::{GoneFile, GoneFolder, GoneReport, Location, Twin};
use crate::scan::{Cancelled, Excluder};
use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Files listed by name, and folders, in a report.
const SHOWN: usize = 40;

/// What is gone, or `None` when it cannot be told from a drive that does not
/// answer: then there is nothing to agree to. `seen` is what a walk without
/// unreadable folders found.
pub fn look(c: &Connection, loc: &Location, ex: &Excluder, index: &HashMap<String, IndexedFile>, seen: &HashMap<String, Twin>, cancel: &AtomicBool) -> Result<Option<GoneReport>> {
    let root = Path::new(&loc.root_path);
    // The marker says that this is the drive, and that it answers.
    if crate::locations::read_marker(root).as_deref() != Some(loc.id.as_str()) {
        return Ok(None);
    }
    let mut gone: Vec<(&String, &IndexedFile)> = index.iter().filter(|(k, _)| !seen.contains_key(*k)).collect();
    for (_, f) in &gone {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        if answers(root, &f.rel) && !excluded(ex, &f.rel) {
            return Ok(None);
        }
    }
    gone.sort_by(|a, b| a.0.cmp(b.0));

    let here: HashSet<(String, i64, i64)> = seen.values().map(|t| (name(&t.rel_path), t.size, t.mtime)).collect();
    let mut hashes: HashSet<String> = HashSet::new();
    let mut names: HashSet<(String, i64)> = HashSet::new();
    let mut st = c.prepare("SELECT rel_path, size, hash FROM files WHERE location_id<>?1 AND location_id NOT IN (SELECT id FROM locations WHERE kind = 'computer')")?;
    let rows = st.query_map(params![loc.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?)))?;
    for row in rows {
        let (rel, size, hash) = row?;
        names.insert((name(&rel), size));
        hashes.extend(hash);
    }

    let mut stamp = blake3::Hasher::new();
    let mut r = GoneReport { at: crate::db::now(), found: seen.len() as i64, ..Default::default() };
    let mut folders: HashMap<String, GoneFolder> = HashMap::new();
    for (key, f) in gone {
        stamp.update(key.as_bytes());
        stamp.update(&[0]);
        let n = name(&f.rel);
        let top = f.rel.split(['/', '\\']).next().filter(|t| t.len() < f.rel.len()).unwrap_or("").to_string();
        let folder = folders.entry(top.to_lowercase()).or_insert_with(|| GoneFolder { folder: top, ..Default::default() });
        folder.files += 1;
        folder.bytes += f.size;
        r.files += 1;
        r.bytes += f.size;
        if here.contains(&(n.clone(), f.size, f.mtime)) {
            r.moved += 1;
        } else if f.hash.as_ref().is_some_and(|h| hashes.contains(h)) || names.contains(&(n, f.size)) {
            r.elsewhere += 1;
        } else {
            r.nowhere += 1;
            r.nowhere_bytes += f.size;
            folder.nowhere += 1;
            r.examples.push(GoneFile { rel_path: f.rel.clone(), size: f.size });
        }
    }
    r.stamp = stamp.finalize().to_hex().to_string();
    r.examples.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.rel_path.cmp(&b.rel_path)));
    r.examples.truncate(SHOWN);
    r.folders = folders.into_values().collect();
    r.folders.sort_by(|a, b| b.nowhere.cmp(&a.nowhere).then(b.files.cmp(&a.files)).then_with(|| a.folder.cmp(&b.folder)));
    r.folders.truncate(SHOWN);
    Ok(Some(r))
}

/// Is there a file, or no clear answer? Only "not found" counts as gone.
fn answers(root: &Path, rel: &str) -> bool {
    match std::fs::symlink_metadata(root.join(rel)) {
        Ok(m) => m.is_file(),
        Err(e) => !matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory),
    }
}

/// On record from before its folder or name was left out of scans.
fn excluded(ex: &Excluder, rel: &str) -> bool {
    let rel = rel.replace('\\', "/");
    let ends = rel.match_indices('/').map(|(i, _)| i).chain([rel.len()]);
    ends.into_iter().any(|end| ex.is_excluded(&rel[..end], rel[..end].rsplit('/').next().unwrap_or_default()))
}

fn name(rel: &str) -> String {
    rel.rsplit(['/', '\\']).next().unwrap_or_default().to_lowercase()
}

/// Keeps the report for the drive's page; `None` takes it away.
pub fn keep(c: &Connection, location_id: &str, report: Option<&GoneReport>) -> Result<()> {
    match report {
        Some(r) => c.execute("INSERT OR REPLACE INTO gone_reports(location_id, report) VALUES(?1, ?2)", params![location_id, serde_json::to_string(r)?])?,
        None => c.execute("DELETE FROM gone_reports WHERE location_id=?1", params![location_id])?,
    };
    Ok(())
}

pub fn kept(c: &Connection, location_id: &str) -> Result<Option<GoneReport>> {
    let text: Option<String> = c.query_row("SELECT report FROM gone_reports WHERE location_id=?1", params![location_id], |r| r.get(0)).optional()?;
    Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{self, Db};
    use crate::locations;
    use crate::scan::{scan_tidying, NoSink, ScanMode};
    use std::path::PathBuf;

    struct Rig {
        dir: PathBuf,
        db: Db,
        loc: Location,
    }

    impl Rig {
        fn new() -> Rig {
            let dir = std::env::temp_dir().join(format!("vault-backup-gone-{}", uuid::Uuid::new_v4()));
            let root = dir.join("drive");
            std::fs::create_dir_all(&root).unwrap();
            let db = Db::open(&dir.join("data")).unwrap();
            let c = db.conn().unwrap();
            let at = |id: &str, root: &Path| Location { id: id.into(), name: id.into(), kind: "vault".into(), root_path: root.to_string_lossy().into(), created_at: db::now(), online: true, has_marker: true, ..Default::default() };
            let loc = at("v", &root);
            db::insert_location(&c, &loc).unwrap();
            db::insert_location(&c, &at("other", &dir.join("other"))).unwrap();
            locations::write_marker(&root, "v", "v", "vault").unwrap();
            Rig { dir, db, loc }
        }
        fn root(&self) -> PathBuf {
            PathBuf::from(&self.loc.root_path)
        }
        fn fill(&self, folder: &str, n: usize) {
            std::fs::create_dir_all(self.root().join(folder)).unwrap();
            for i in 0..n {
                std::fs::write(self.root().join(folder).join(format!("{} {i}.bin", folder.replace(' ', "-"))), vec![b'x'; 10 + i]).unwrap();
            }
        }
        fn scan(&self, agreed: Option<&str>) {
            scan_tidying(&self.db, &NoSink, "scan", &self.loc, ScanMode::Quick, None, agreed, Default::default(), Default::default());
        }
        fn on_record(&self) -> i64 {
            db::location_stats(&self.db.conn().unwrap(), "v").unwrap().0
        }
        fn report(&self) -> Option<GoneReport> {
            kept(&self.db.conn().unwrap(), "v").unwrap()
        }
        fn last(&self) -> (String, String) {
            self.db.conn().unwrap().query_row("SELECT status, COALESCE(error, '') FROM scans ORDER BY id DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// 100 films moved into another folder, 200 second copies erased, 150 of
    /// them with their original on another drive.
    fn cleaned_up() -> Rig {
        let r = Rig::new();
        r.fill("Films", 100);
        r.fill("Second copies", 200);
        r.scan(None);
        assert_eq!(r.on_record(), 300);
        let c = r.db.conn().unwrap();
        for i in 0..150 {
            db::upsert_file(&c, "other", &format!("Elsewhere/Second-copies {i}.bin"), 10 + i, 1, None, "s").unwrap();
        }
        std::fs::create_dir_all(r.root().join("Movies")).unwrap();
        std::fs::rename(r.root().join("Films"), r.root().join("Movies/Films")).unwrap();
        std::fs::remove_dir_all(r.root().join("Second copies")).unwrap();
        r
    }

    #[test]
    fn the_owner_can_say_it_was_them() {
        let r = cleaned_up();
        r.scan(None);
        assert_eq!(r.on_record(), 400, "the record is kept, with what is new");
        let g = r.report().unwrap();
        assert_eq!((g.found, g.files, g.moved, g.elsewhere, g.nowhere), (100, 300, 100, 150, 50));
        assert_eq!(g.nowhere_bytes, (150..200).map(|i| 10 + i).sum::<i64>());
        assert_eq!(g.folders.iter().map(|f| (f.folder.as_str(), f.files, f.nowhere)).collect::<Vec<_>>(), [("Second copies", 200, 50), ("Films", 100, 0)]);
        assert_eq!((g.examples.len(), g.examples[0].size), (SHOWN, 209), "the largest first");
        assert!(r.last().1.contains("say so in the app: click the drive"));

        // Another plain scan changes nothing, and it is still the same list.
        r.scan(None);
        assert_eq!((r.on_record(), r.report().unwrap().stamp), (400, g.stamp.clone()));

        // A file that came meanwhile is no reason to ask again.
        std::fs::write(r.root().join("Movies/new.bin"), b"new").unwrap();
        r.scan(Some(&g.stamp));
        assert_eq!((r.on_record(), r.report(), r.last().0.as_str()), (101, None, "done"));
        r.scan(None);
        assert_eq!((r.on_record(), r.last().0.as_str()), (101, "done"));
    }

    #[test]
    fn only_what_was_shown_is_agreed_to() {
        let r = cleaned_up();
        r.scan(None);
        let shown = r.report().unwrap().stamp;
        r.scan(Some("something else"));
        assert_eq!(r.on_record(), 400);
        // One more file is lost after the owner looked.
        std::fs::remove_file(r.root().join("Movies/Films/Films 7.bin")).unwrap();
        r.scan(Some(&shown));
        assert_eq!(r.on_record(), 400);
        assert!(r.last().1.contains("look again"));
        let now = r.report().unwrap();
        assert!(now.stamp != shown && now.files == 301);
        r.scan(Some(&now.stamp));
        assert_eq!(r.on_record(), 99);
    }

    #[test]
    fn a_drive_that_does_not_answer_offers_nothing() {
        let r = cleaned_up();
        r.scan(None);
        let shown = r.report().unwrap().stamp;
        // Without its marker it may be another drive, or one that answers with nothing.
        let marker = r.root().join(locations::MARKER);
        let text = std::fs::read(&marker).unwrap();
        std::fs::remove_file(&marker).unwrap();
        r.scan(Some(&shown));
        assert_eq!((r.on_record(), r.report()), (400, None));
        assert!(r.last().1.contains("Check the drive"));
        locations::write_marker(&r.root(), "other", "other", "vault").unwrap();
        r.scan(Some(&shown));
        assert_eq!((r.on_record(), r.report()), (400, None));
        std::fs::write(&marker, text).unwrap();
        r.scan(None);
        assert_eq!(r.report().unwrap().stamp, shown);

        // The walk missed a file that is there when asked for by name.
        let c = r.db.conn().unwrap();
        let index = db::files_index(&c, "v").unwrap();
        let ex = Excluder::new(&[]).unwrap();
        assert_eq!(look(&c, &r.loc, &ex, &index, &HashMap::new(), &AtomicBool::new(false)).unwrap(), None);
    }

    #[test]
    fn an_emptied_drive_can_be_agreed_to() {
        let r = Rig::new();
        r.fill("Films", 5);
        r.scan(None);
        std::fs::remove_dir_all(r.root().join("Films")).unwrap();
        r.scan(None);
        let g = r.report().unwrap();
        assert_eq!((r.on_record(), g.found, g.files, g.nowhere), (5, 0, 5, 5));
        r.scan(Some(&g.stamp));
        assert_eq!((r.on_record(), r.report()), (0, None));
    }

    /// Records of things scans leave out now do not stand in the way.
    #[test]
    fn what_scans_leave_out_does_not_block() {
        let r = Rig::new();
        r.fill("Films", 5);
        r.scan(None);
        let c = r.db.conn().unwrap();
        std::fs::create_dir_all(r.root().join("$RECYCLE.BIN/a")).unwrap();
        std::fs::write(r.root().join("$RECYCLE.BIN/a/old.bin"), b"old").unwrap();
        db::upsert_file(&c, "v", "$RECYCLE.BIN/a/old.bin", 3, 1, None, "s").unwrap();
        std::fs::remove_dir_all(r.root().join("Films")).unwrap();
        r.scan(None);
        assert_eq!(r.report().unwrap().files, 6);
    }

    #[test]
    fn removing_the_drive_takes_its_report() {
        let r = cleaned_up();
        r.scan(None);
        assert!(r.report().is_some());
        db::delete_location(&r.db.conn().unwrap(), "v").unwrap();
        assert_eq!(r.report(), None);
    }
}
