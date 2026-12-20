//! Compare a job's source with its destination without copying anything:
//! what is missing on either side, what changed, and above all which vault
//! copies were altered after the source (the ones a sync must not clobber).

use crate::models::*;
use crate::scan::{walk_files, Excluder};
use crate::sync::join_sub;
use anyhow::{bail, Result};
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;

const MAX_ITEMS: usize = 5000;
const MTIME_TOLERANCE: i64 = 2;

fn rank(status: &str) -> u8 {
    match status {
        "dest_newer" => 0,
        "size_differs" => 1,
        "source_newer" => 2,
        "only_source" => 3,
        "only_dest" => 4,
        _ => 5,
    }
}

pub fn compare(job: &Job, src: &Location, dst: &Location, cancel: &AtomicBool) -> Result<CompareResult> {
    let src_root = join_sub(&src.root_path, &job.source_subpath);
    let dst_root = join_sub(&dst.root_path, &job.dest_subpath);
    if !src_root.is_dir() {
        bail!("Source folder not found: {}", src_root.display());
    }
    let ex = Excluder::new(&job.excludes)?;

    let mut s: HashMap<String, (i64, i64)> = HashMap::new();
    walk_files(&src_root, &ex, cancel, |w| {
        s.insert(w.rel, (w.size, w.mtime));
        Ok(true)
    })?;
    let mut d: HashMap<String, (i64, i64)> = HashMap::new();
    if dst_root.is_dir() {
        walk_files(&dst_root, &ex, cancel, |w| {
            d.insert(w.rel, (w.size, w.mtime));
            Ok(true)
        })?;
    }

    let mut res = CompareResult::default();
    let mut items: Vec<DiffItem> = Vec::new();
    for (rel, &(ss, sm)) in &s {
        let (status, dest) = match d.get(rel) {
            None => ("only_source", None),
            Some(&(ds, dm)) => {
                let st = if dm > sm + MTIME_TOLERANCE {
                    "dest_newer"
                } else if sm > dm + MTIME_TOLERANCE {
                    "source_newer"
                } else if ss != ds {
                    "size_differs"
                } else {
                    "same"
                };
                (st, Some((ds, dm)))
            }
        };
        match status {
            "only_source" => res.only_source += 1,
            "dest_newer" => res.dest_newer += 1,
            "source_newer" => res.source_newer += 1,
            "size_differs" => res.size_differs += 1,
            _ => res.same += 1,
        }
        if status != "same" {
            items.push(DiffItem {
                rel_path: rel.clone(),
                status: status.to_string(),
                source_size: Some(ss),
                dest_size: dest.map(|x| x.0),
                source_mtime: Some(sm),
                dest_mtime: dest.map(|x| x.1),
            });
        }
    }
    for (rel, &(ds, dm)) in &d {
        if !s.contains_key(rel) {
            res.only_dest += 1;
            items.push(DiffItem {
                rel_path: rel.clone(),
                status: "only_dest".to_string(),
                source_size: None,
                dest_size: Some(ds),
                source_mtime: None,
                dest_mtime: Some(dm),
            });
        }
    }
    items.sort_by(|a, b| {
        rank(&a.status)
            .cmp(&rank(&b.status))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    if items.len() > MAX_ITEMS {
        items.truncate(MAX_ITEMS);
        res.truncated = true;
    }
    res.items = items;
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::path::Path;
    use std::time::{Duration, UNIX_EPOCH};

    fn write(path: &Path, content: &[u8], mtime: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(mtime))
            .unwrap();
    }

    #[test]
    fn classifies_every_kind_of_difference() {
        let dir = std::env::temp_dir().join(format!("vault-backup-compare-{}", uuid::Uuid::new_v4()));
        let s = dir.join("source");
        let d = dir.join("vault");
        let t = 1_700_000_000u64;
        write(&s.join("same.txt"), b"same", t);
        write(&d.join("same.txt"), b"same", t);
        write(&s.join("new.txt"), b"new", t);
        write(&d.join("old.txt"), b"old", t);
        write(&s.join("changed.txt"), b"v2", t + 100);
        write(&d.join("changed.txt"), b"v1", t);
        write(&s.join("vault-edited.txt"), b"v1", t);
        write(&d.join("vault-edited.txt"), b"v2 edited on vault", t + 100);
        write(&s.join("size.txt"), b"abc", t);
        write(&d.join("size.txt"), b"abcdef", t);
        write(&s.join("skip.tmp"), b"tmp", t);

        let job = Job {
            id: "j".into(),
            name: "test".into(),
            source_location_id: "s".into(),
            source_subpath: String::new(),
            dest_location_id: "d".into(),
            dest_subpath: String::new(),
            mode: "add".into(),
            verify: false,
            excludes: vec![],
            created_at: String::new(),
            last_run: None,
            on_conflict: "newer_wins".into(),
        };
        let src = Location { id: "s".into(), root_path: s.to_string_lossy().into(), ..Default::default() };
        let dst = Location { id: "d".into(), root_path: d.to_string_lossy().into(), ..Default::default() };
        let r = compare(&job, &src, &dst, &AtomicBool::new(false)).unwrap();
        assert_eq!((r.same, r.only_source, r.only_dest), (1, 1, 1));
        assert_eq!((r.source_newer, r.dest_newer, r.size_differs), (1, 1, 1));
        assert_eq!(r.items.len(), 5, "identical files are not listed");
        assert_eq!(r.items[0].status, "dest_newer", "vault edits sort first");
        assert_eq!(r.items[0].rel_path, "vault-edited.txt");
        assert!(!r.truncated);
        fs::remove_dir_all(&dir).unwrap();
    }
}
