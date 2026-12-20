//! Walking a location, hashing files and keeping the catalog current.

use crate::db::{self, Db};
use crate::locations::{MARKER, TRASH_DIR};
use crate::models::*;
use anyhow::Result;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::HashSet;
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use walkdir::WalkDir;

/// Where progress reports go. The app sends them to the window as events;
/// tests can use `NoSink`.
pub trait Sink: Sync {
    fn scan(&self, p: &ScanProgress);
    fn job(&self, p: &JobProgress);
}

impl Sink for AppHandle {
    fn scan(&self, p: &ScanProgress) {
        let _ = self.emit("scan-progress", p);
    }
    fn job(&self, p: &JobProgress) {
        let _ = self.emit("job-progress", p);
    }
}

pub struct NoSink;

impl Sink for NoSink {
    fn scan(&self, _p: &ScanProgress) {}
    fn job(&self, _p: &JobProgress) {}
}

/// Raised when the user cancels a long operation.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cancelled")
    }
}
impl std::error::Error for Cancelled {}

pub const DEFAULT_EXCLUDES: &[&str] = &[
    "$RECYCLE.BIN",
    "System Volume Information",
    TRASH_DIR,
    MARKER,
    "Thumbs.db",
    "desktop.ini",
    ".DS_Store",
    "*.tmp",
    "*.vbtmp",
    "~$*",
];

const EMIT_EVERY: Duration = Duration::from_millis(400);

/// Exclusion rules: plain names match any file or folder with that name,
/// anything with glob characters or a slash is matched as a glob against the
/// path relative to the location root (and against the file name).
pub struct Excluder {
    globs: GlobSet,
    names: HashSet<String>,
}

impl Excluder {
    pub fn new(extra: &[String]) -> Result<Self> {
        let mut builder = GlobSetBuilder::new();
        let mut names = HashSet::new();
        let all = DEFAULT_EXCLUDES
            .iter()
            .map(|s| s.to_string())
            .chain(extra.iter().cloned());
        for pat in all {
            let pat = pat.trim().trim_end_matches(['/', '\\']).to_string();
            if pat.is_empty() {
                continue;
            }
            if pat.contains(['*', '?', '[', '/', '\\']) {
                let g = pat.replace('\\', "/");
                let g = g.trim_start_matches("./").to_string();
                builder.add(Glob::new(&g)?);
                if !g.starts_with("**/") {
                    builder.add(Glob::new(&format!("**/{g}"))?);
                }
            } else {
                names.insert(pat.to_lowercase());
            }
        }
        Ok(Self {
            globs: builder.build()?,
            names,
        })
    }

    pub fn is_excluded(&self, rel: &str, file_name: &str) -> bool {
        if self.names.contains(&file_name.to_lowercase()) {
            return true;
        }
        self.globs.is_match(rel) || self.globs.is_match(file_name)
    }
}

pub struct Walked {
    pub rel: String,
    pub size: i64,
    pub mtime: i64,
    pub path: PathBuf,
}

pub fn rel_of(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

pub fn mtime_secs(md: &Metadata) -> i64 {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Visit every regular file under `root` that is not excluded. The callback
/// returns `Ok(false)` to stop early. Unreadable entries are skipped.
pub fn walk_files<F>(root: &Path, ex: &Excluder, cancel: &AtomicBool, mut f: F) -> Result<()>
where
    F: FnMut(Walked) -> Result<bool>,
{
    let iter = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            if e.depth() == 0 {
                return true;
            }
            let rel = rel_of(root, e.path());
            !ex.is_excluded(&rel, &e.file_name().to_string_lossy())
        });
    for entry in iter {
        if cancel.load(Ordering::Relaxed) {
            return Err(Cancelled.into());
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(md) = entry.metadata() else { continue };
        let walked = Walked {
            rel: rel_of(root, entry.path()),
            size: md.len() as i64,
            mtime: mtime_secs(&md),
            path: entry.into_path(),
        };
        if !f(walked)? {
            break;
        }
    }
    Ok(())
}

pub fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Catalog everything under a location. A deep scan also hashes each file
/// (reusing a stored hash when size and mtime are unchanged).
pub fn scan_location(
    db: &Db,
    app: &impl Sink,
    op_id: &str,
    loc: &Location,
    deep: bool,
    cancel: Arc<AtomicBool>,
) {
    let mut prog = ScanProgress {
        op_id: op_id.to_string(),
        location_id: loc.id.clone(),
        ..Default::default()
    };
    let result = scan_inner(db, app, loc, deep, &cancel, &mut prog);
    prog.done = true;
    prog.current.clear();
    if let Err(e) = result {
        prog.error = Some(if e.is::<Cancelled>() {
            "Scan cancelled".to_string()
        } else {
            e.to_string()
        });
    }
    app.scan(&prog);
}

fn scan_inner(
    db: &Db,
    app: &impl Sink,
    loc: &Location,
    deep: bool,
    cancel: &AtomicBool,
    prog: &mut ScanProgress,
) -> Result<()> {
    let conn = db.conn()?;
    let root = Path::new(&loc.root_path);
    if !root.is_dir() {
        anyhow::bail!("Folder not reachable: {}", root.display());
    }
    let seen = db::now();
    let scan_id = db::insert_scan(&conn, &loc.id, &seen, deep)?;
    let ex = Excluder::new(&[])?;
    let mut last_emit = Instant::now();
    let mut in_batch = 0usize;
    conn.execute_batch("BEGIN")?;
    let walk = walk_files(root, &ex, cancel, |w| {
        let mut hash: Option<String> = None;
        if deep {
            hash = match db::get_file(&conn, &loc.id, &w.rel)? {
                Some((size, mtime, Some(h))) if size == w.size && mtime == w.mtime => Some(h),
                _ => hash_file(&w.path).ok(),
            };
        }
        db::upsert_file(&conn, &loc.id, &w.rel, w.size, w.mtime, hash.as_deref(), &seen)?;
        prog.files += 1;
        prog.bytes += w.size;
        in_batch += 1;
        if in_batch >= 500 {
            conn.execute_batch("COMMIT; BEGIN")?;
            in_batch = 0;
        }
        if last_emit.elapsed() > EMIT_EVERY {
            prog.current = w.rel.clone();
            app.scan(prog);
            last_emit = Instant::now();
        }
        Ok(true)
    });
    match walk {
        Ok(()) => {
            conn.execute_batch("COMMIT")?;
            db::prune_files(&conn, &loc.id, &seen)?;
            db::finish_scan(&conn, scan_id, "done", prog.files, prog.bytes)?;
            Ok(())
        }
        Err(e) => {
            // Keep what was cataloged so far, but do not prune.
            let _ = conn.execute_batch("COMMIT");
            let status = if e.is::<Cancelled>() { "cancelled" } else { "failed" };
            let _ = db::finish_scan(&conn, scan_id, status, prog.files, prog.bytes);
            Err(e)
        }
    }
}

/// Hash only the files that could be duplicates (same size within a
/// location) and are on a drive that is plugged in right now.
pub fn hash_candidates(db: &Db, app: &impl Sink, op_id: &str, cancel: Arc<AtomicBool>) {
    let mut prog = ScanProgress {
        op_id: op_id.to_string(),
        location_id: "candidates".to_string(),
        ..Default::default()
    };
    let result = (|| -> Result<()> {
        let conn = db.conn()?;
        let disks = crate::locations::list_disks();
        let mut locs = db::list_locations(&conn)?;
        for l in locs.iter_mut() {
            crate::locations::resolve(l, &disks);
        }
        let candidates = db::unhashed_candidates(&conn)?;
        let mut last_emit = Instant::now();
        for (loc_id, rel, size) in candidates {
            if cancel.load(Ordering::Relaxed) {
                return Err(Cancelled.into());
            }
            let Some(loc) = locs.iter().find(|l| l.id == loc_id && l.online) else {
                continue;
            };
            let path = Path::new(&loc.root_path).join(&rel);
            if let Ok(h) = hash_file(&path) {
                db::set_hash(&conn, &loc_id, &rel, &h)?;
                prog.files += 1;
                prog.bytes += size;
            }
            if last_emit.elapsed() > EMIT_EVERY {
                prog.current = rel.clone();
                app.scan(&prog);
                last_emit = Instant::now();
            }
        }
        Ok(())
    })();
    prog.done = true;
    prog.current.clear();
    if let Err(e) = result {
        prog.error = Some(if e.is::<Cancelled>() {
            "Hashing cancelled".to_string()
        } else {
            e.to_string()
        });
    }
    app.scan(&prog);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluder_matches_names_globs_and_paths() {
        let ex = Excluder::new(&["node_modules".into(), "*.iso".into(), "Photos/Raw".into(), "Cache/".into()]).unwrap();
        assert!(ex.is_excluded("project/node_modules", "node_modules"));
        assert!(ex.is_excluded("a/b/c.iso", "c.iso"));
        assert!(ex.is_excluded("Photos/Raw", "Raw"));
        assert!(ex.is_excluded("app/Cache", "Cache"), "trailing slash means a folder name");
        assert!(ex.is_excluded("$RECYCLE.BIN", "$RECYCLE.BIN"));
        assert!(ex.is_excluded(".vault-backup-trash", ".vault-backup-trash"));
        assert!(ex.is_excluded("docs/~$report.docx", "~$report.docx"));
        assert!(ex.is_excluded("x/y.vbtmp", "y.vbtmp"));
        assert!(!ex.is_excluded("Photos/2020/img.jpg", "img.jpg"));
        assert!(!ex.is_excluded("isotope.txt", "isotope.txt"));
        assert!(!ex.is_excluded("Photos/Rawr/a.jpg", "a.jpg"));
    }

    #[test]
    fn walk_skips_excluded_and_reports_relative_paths() {
        let dir = std::env::temp_dir().join(format!("vault-backup-walk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("keep/sub")).unwrap();
        std::fs::create_dir_all(dir.join("node_modules/pkg")).unwrap();
        std::fs::write(dir.join("keep/sub/a.txt"), b"a").unwrap();
        std::fs::write(dir.join("keep/b.tmp"), b"b").unwrap();
        std::fs::write(dir.join("node_modules/pkg/index.js"), b"x").unwrap();
        std::fs::write(dir.join(MARKER), b"{}").unwrap();
        let ex = Excluder::new(&["node_modules".into()]).unwrap();
        let mut seen = Vec::new();
        walk_files(&dir, &ex, &AtomicBool::new(false), |w| {
            seen.push(w.rel);
            Ok(true)
        })
        .unwrap();
        assert_eq!(seen, vec!["keep/sub/a.txt".to_string()]);
        let err = walk_files(&dir, &ex, &AtomicBool::new(true), |_| Ok(true)).unwrap_err();
        assert!(err.is::<Cancelled>());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn hash_is_stable() {
        let dir = std::env::temp_dir().join(format!("vault-backup-hash-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("f.bin");
        std::fs::write(&f, b"vault").unwrap();
        assert_eq!(hash_file(&f).unwrap(), blake3::hash(b"vault").to_hex().to_string());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
