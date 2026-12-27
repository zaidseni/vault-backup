//! The trash folders: every erased or released file goes to
//! `<root>/.vault-backup-trash/<stamp>/<relative path>` on the same drive
//! (mirror jobs trash under their destination folder). Nothing in them is
//! removed until the user restores or purges a batch here. Also the clean-up
//! of `.vbtmp` files left behind by an interrupted copy.

use crate::locations::TRASH_DIR;
use crate::models::*;
use anyhow::{bail, Result};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;
use walkdir::WalkDir;

/// How deep below the root a mirror job's trash folder is looked for.
const MAX_DEPTH: usize = 4;

/// Written into a trash batch that holds files the planner erased (vault
/// duplicates, released staged copies). Such a batch is never purged by the
/// retention setting.
pub const PLANNER_MARKER: &str = ".vault-backup-planner";

/// Mark a trash batch as made by the planner (see `PLANNER_MARKER`).
pub fn mark_planner_batch(root: &Path, stamp: &str) {
    let dir = root.join(TRASH_DIR).join(stamp);
    if fs::create_dir_all(&dir).is_ok() {
        let _ = fs::write(dir.join(PLANNER_MARKER), b"erased by the planner; purge by hand only\n");
    }
}

fn is_safe_segment(s: &str) -> bool {
    !s.is_empty() && Path::new(s).components().all(|c| matches!(c, Component::Normal(_)))
}

/// Every trash folder under `root`, as batches (one per dated folder).
pub fn list(root: &Path) -> Result<Vec<TrashBatch>> {
    list_to(root, MAX_DEPTH)
}

/// The trash of a registered place. The user's folder holds other places
/// with a trash of their own; for this computer only its own one counts.
pub fn of(l: &Location) -> Result<Vec<TrashBatch>> {
    list_to(Path::new(&l.root_path), if l.kind == crate::roles::COMPUTER { 1 } else { MAX_DEPTH })
}

/// Delete a batch, or everything `of` lists, for good.
pub fn purge_of(l: &Location, base: Option<&str>, stamp: Option<&str>) -> Result<TrashReport> {
    let root = Path::new(&l.root_path);
    if l.kind != crate::roles::COMPUTER || (base.is_some() && stamp.is_some()) {
        return purge(root, base, stamp);
    }
    let mut all = TrashReport::default();
    for b in of(l)? {
        let r = purge(root, Some(&b.base), Some(&b.stamp))?;
        all.purged += r.purged;
        all.bytes += r.bytes;
        all.failed += r.failed;
    }
    Ok(all)
}

fn list_to(root: &Path, depth: usize) -> Result<Vec<TrashBatch>> {
    let mut out = Vec::new();
    for entry in WalkDir::new(root).min_depth(0).max_depth(depth).into_iter().filter_entry(|e| {
        // Do not descend into a trash folder (it is listed, not walked).
        // Nor into files that wait for their drive to be formatted.
        e.depth() == 0 || (e.file_name() != crate::reformat::HELD && e.path().parent().and_then(|p| p.file_name()).is_none_or(|n| n != TRASH_DIR))
    }) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_dir() || entry.file_name() != TRASH_DIR {
            continue;
        }
        let base = entry
            .path()
            .parent()
            .and_then(|p| p.strip_prefix(root).ok())
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let Ok(stamps) = fs::read_dir(entry.path()) else { continue };
        for s in stamps.flatten() {
            if !s.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let (files, bytes) = count(&s.path());
            out.push(TrashBatch { base: base.clone(), stamp: s.file_name().to_string_lossy().to_string(), files, bytes });
        }
    }
    out.sort_by(|a, b| b.stamp.cmp(&a.stamp).then_with(|| a.base.cmp(&b.base)));
    Ok(out)
}

fn count(dir: &Path) -> (i64, i64) {
    WalkDir::new(dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .fold((0, 0), |(n, b), e| (n + 1, b + e.metadata().map(|m| m.len() as i64).unwrap_or(0)))
}

fn batch_dir(root: &Path, base: &str, stamp: &str) -> Result<PathBuf> {
    if !is_safe_segment(stamp) || (!base.is_empty() && !is_safe_segment(base)) {
        bail!("invalid trash batch");
    }
    let dir = if base.is_empty() { root.to_path_buf() } else { root.join(base) }.join(TRASH_DIR).join(stamp);
    if !dir.is_dir() {
        bail!("trash batch not found: {}", dir.display());
    }
    Ok(dir)
}

/// Put every file of a batch back where it came from. A file that exists
/// again at its old place is left in the trash and counted as skipped.
pub fn restore(root: &Path, base: &str, stamp: &str) -> Result<TrashReport> {
    let dir = batch_dir(root, base, stamp)?;
    let target_root = if base.is_empty() { root.to_path_buf() } else { root.join(base) };
    let mut report = TrashReport::default();
    for entry in WalkDir::new(&dir).into_iter().filter_map(Result::ok).filter(|e| e.file_type().is_file()) {
        let rel = entry.path().strip_prefix(&dir)?.to_path_buf();
        let target = target_root.join(&rel);
        if target.exists() {
            report.skipped += 1;
            continue;
        }
        if let Some(p) = target.parent() {
            fs::create_dir_all(p)?;
        }
        match fs::rename(entry.path(), &target) {
            Ok(()) => {
                report.restored += 1;
                report.bytes += entry.metadata().map(|m| m.len() as i64).unwrap_or(0);
            }
            Err(e) => {
                report.failed += 1;
                if report.errors.len() < 50 {
                    report.errors.push(format!("{}: {e}", rel.display()));
                }
            }
        }
    }
    remove_empty_dirs(&dir);
    Ok(report)
}

/// Delete a batch for good; with no stamp, every batch under `root`.
pub fn purge(root: &Path, base: Option<&str>, stamp: Option<&str>) -> Result<TrashReport> {
    let mut report = TrashReport::default();
    let batches: Vec<TrashBatch> = match (base, stamp) {
        (Some(b), Some(s)) => vec![TrashBatch { base: b.to_string(), stamp: s.to_string(), files: 0, bytes: 0 }],
        _ => list(root)?,
    };
    for b in batches {
        let dir = batch_dir(root, &b.base, &b.stamp)?;
        let (files, bytes) = count(&dir);
        match fs::remove_dir_all(&dir) {
            Ok(()) => {
                report.purged += files;
                report.bytes += bytes;
            }
            Err(e) => {
                report.failed += 1;
                report.errors.push(format!("{}: {e}", dir.display()));
            }
        }
        if let Some(parent) = dir.parent() {
            let _ = fs::remove_dir(parent); // the trash folder itself, once empty
        }
    }
    Ok(report)
}

/// Purge every batch whose stamp is older than `days` days.
pub fn purge_older_than(root: &Path, days: u32) -> Result<TrashReport> {
    let cutoff = chrono::Local::now() - chrono::Duration::days(days as i64);
    let mut report = TrashReport::default();
    for b in list(root)? {
        let Ok(when) = chrono::NaiveDateTime::parse_from_str(&b.stamp, "%Y-%m-%d_%H-%M-%S") else { continue };
        // Batches made by the planner's own erasures are the last copy of
        // what they hold: only the user purges those, by hand.
        if batch_dir(root, &b.base, &b.stamp).map(|d| d.join(PLANNER_MARKER).exists()).unwrap_or(true) {
            continue;
        }
        if when < cutoff.naive_local() {
            let r = purge(root, Some(&b.base), Some(&b.stamp))?;
            report.purged += r.purged;
            report.bytes += r.bytes;
            report.failed += r.failed;
            report.errors.extend(r.errors);
        }
    }
    Ok(report)
}

fn remove_empty_dirs(dir: &Path) {
    // Deepest first, so parents empty out as their children go.
    let mut dirs: Vec<PathBuf> = WalkDir::new(dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_dir())
        .map(|e| e.into_path())
        .collect();
    dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for d in dirs {
        let _ = fs::remove_dir(&d);
    }
    if let Some(parent) = dir.parent() {
        let _ = fs::remove_dir(parent);
    }
}

/// Remove the `.vbtmp` leftovers of copies that were interrupted (power
/// loss, a drive pulled mid-copy). Returns how many were removed.
pub fn clean_temp(root: &Path, connected: SystemTime) -> usize {
    let mut n = 0;
    for entry in WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| e.file_name() != TRASH_DIR && e.file_name() != crate::reformat::HELD)
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
    {
        if remove_unfinished(entry.path(), connected) {
            n += 1;
        }
    }
    n
}

/// A copy that was not finished: it gets its real name as the last step.
pub fn is_unfinished(path: &Path) -> bool {
    path.extension().is_some_and(|x| x == "vbtmp")
}

/// Removes an unfinished copy left from before the drive connected. One made
/// or written since then belongs to a copy that is running now, and stays.
pub fn remove_unfinished(path: &Path, connected: SystemTime) -> bool {
    let older = |t: std::io::Result<SystemTime>| t.is_ok_and(|t| t < connected);
    is_unfinished(path) && fs::metadata(path).is_ok_and(|m| older(m.created()) && older(m.modified())) && fs::remove_file(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trash_is_listed_restored_and_purged() {
        let dir = std::env::temp_dir().join(format!("vault-backup-trash-{}", uuid::Uuid::new_v4()));
        let root = dir.join("vault");
        let batch = root.join(TRASH_DIR).join("2026-12-20_10-00-00");
        fs::create_dir_all(batch.join("Pictures/2024")).unwrap();
        fs::write(batch.join("Pictures/2024/a.jpg"), b"aaaa").unwrap();
        fs::write(batch.join("Pictures/b.jpg"), b"bb").unwrap();
        let nested = root.join("Phone").join(TRASH_DIR).join("2026-12-01_09-00-00");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("old.txt"), b"o").unwrap();
        // A file already back in place is skipped on restore.
        fs::create_dir_all(root.join("Pictures")).unwrap();
        fs::write(root.join("Pictures/b.jpg"), b"newer").unwrap();
        fs::write(root.join("Pictures/c.jpg.vbtmp"), b"half").unwrap();

        let batches = list(&root).unwrap();
        assert_eq!(batches.len(), 2);
        assert_eq!((batches[0].base.as_str(), batches[0].files, batches[0].bytes), ("", 2, 6));
        assert_eq!((batches[1].base.as_str(), batches[1].stamp.as_str(), batches[1].files), ("Phone", "2026-12-01_09-00-00", 1));

        let r = restore(&root, "", "2026-12-20_10-00-00").unwrap();
        assert_eq!((r.restored, r.skipped, r.failed), (1, 1, 0));
        assert_eq!(fs::read(root.join("Pictures/2024/a.jpg")).unwrap(), b"aaaa");
        assert_eq!(fs::read(root.join("Pictures/b.jpg")).unwrap(), b"newer");
        assert!(batch.join("Pictures/b.jpg").exists(), "skipped file stays in the trash");

        assert!(restore(&root, "..", "x").is_err());
        assert_eq!(clean_temp(&root, SystemTime::now() + std::time::Duration::from_secs(1)), 1);
        assert!(!root.join("Pictures/c.jpg.vbtmp").exists());

        let r = purge(&root, Some("Phone"), Some("2026-12-01_09-00-00")).unwrap();
        assert_eq!((r.purged, r.failed), (1, 0));
        assert!(!root.join("Phone").join(TRASH_DIR).exists(), "empty trash folder removed");
        // Retention: only batches older than the cut-off go.
        let old = root.join(TRASH_DIR).join("2020-01-01_00-00-00");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("ancient.txt"), b"x").unwrap();
        let r = purge_older_than(&root, 30).unwrap();
        assert_eq!(r.purged, 1);
        assert!(!old.exists());
        assert_eq!(list(&root).unwrap().len(), 1, "the recent batch stays");
        let r = purge(&root, None, None).unwrap();
        assert_eq!(r.purged, 1);
        assert!(list(&root).unwrap().is_empty());
        assert!(!root.join(TRASH_DIR).exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
