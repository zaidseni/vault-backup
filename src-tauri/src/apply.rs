//! Carry out the approved changes for one target drive (a vault, the staging
//! drive or the cloud folder) that is connected right now, as one session.

use crate::db::{self, Db};
use crate::locations;
use crate::models::*;
use crate::scan::{mtime_secs, Cancelled, Sink};
use crate::sync::{copy_file, move_to_trash};
use anyhow::{anyhow, Result};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug)]
struct Waiting(String);
impl std::fmt::Display for Waiting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "waiting for {}", self.0)
    }
}
impl std::error::Error for Waiting {}

const EMIT_EVERY: Duration = Duration::from_millis(300);

pub fn apply(db: &Db, app: &impl Sink, vault: &Location, cancel: Arc<AtomicBool>) {
    let mut prog = JobProgress {
        job_id: vault.id.clone(),
        phase: "applying".into(),
        status: "running".into(),
        ..Default::default()
    };
    let mut counts = Counts::default();
    let session = db.conn().and_then(|c| db::start_session(&c, &vault.id)).ok();
    let result = apply_inner(db, app, vault, &cancel, &mut prog, &mut counts);
    prog.done = true;
    prog.current.clear();
    prog.status = match result {
        Ok(()) if cancel.load(Ordering::Relaxed) => "cancelled".into(),
        Ok(()) if prog.failed > 0 => "done_with_errors".into(),
        Ok(()) => "done".into(),
        Err(e) if e.is::<Cancelled>() => "cancelled".into(),
        Err(_) => "failed".into(),
    };
    if let (Some(id), Ok(c)) = (session, db.conn()) {
        let _ = db::finish_session(&c, id, &prog.status, counts.copied, counts.replaced, counts.erased, counts.released, prog.skipped, prog.failed, prog.bytes_done);
    }
    app.apply(&prog);
}

#[derive(Default)]
struct Counts {
    copied: i64,
    replaced: i64,
    erased: i64,
    released: i64,
}

fn apply_inner(db: &Db, app: &impl Sink, vault: &Location, cancel: &AtomicBool, prog: &mut JobProgress, counts: &mut Counts) -> Result<()> {
    let conn = db.conn()?;
    let actions = db::approved_actions_for(&conn, &vault.id)?;
    let disks = locations::list_disks();
    let mut locs = db::list_locations(&conn)?;
    for l in locs.iter_mut() {
        locations::resolve(l, &disks);
    }
    prog.files_total = actions.len() as i64;
    prog.bytes_total = actions.iter().map(|a| a.size).sum();
    let root = Path::new(&vault.root_path);
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
    let seen = db::now();
    let mut last_emit = Instant::now();
    for a in actions {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        prog.current = a.target_rel.clone();
        let before = prog.bytes_done;
        let outcome: Result<&'static str> = match a.kind.as_str() {
            "delete" | "release" => {
                move_to_trash(root, &a.target_rel, &stamp)?;
                db::delete_file(&conn, &vault.id, &a.target_rel)?;
                prog.deleted += 1;
                if a.kind == "release" {
                    counts.released += 1;
                    Ok("staged copy released to the staging drive's trash folder")
                } else {
                    counts.erased += 1;
                    Ok("moved to the drive's trash folder")
                }
            }
            "copy" | "replace" => {
                match locs.iter().find(|l| l.id == a.source_location_id && l.online) {
                    None => Err(Waiting(a.source_name.clone().unwrap_or_else(|| "the source drive".into())).into()),
                    Some(src) => {
                        let sp = Path::new(&src.root_path).join(&a.source_rel);
                        let dp = root.join(&a.target_rel);
                        (|| -> Result<&'static str> {
                            let md = fs::metadata(&sp).map_err(|e| anyhow!("source file unreadable: {e}"))?;
                            let mtime = mtime_secs(&md);
                            let size = md.len() as i64;
                            let hash = copy_file(&sp, &dp, mtime, true, cancel, |n| {
                                prog.bytes_done += n;
                                if last_emit.elapsed() > EMIT_EVERY {
                                    app.apply(prog);
                                    last_emit = Instant::now();
                                }
                            })?;
                            db::upsert_file(&conn, &vault.id, &a.target_rel, size, mtime, hash.as_deref(), &seen)?;
                            db::upsert_file(&conn, &src.id, &a.source_rel, size, mtime, hash.as_deref(), &seen)?;
                            prog.copied += 1;
                            if a.kind == "replace" { counts.replaced += 1 } else { counts.copied += 1 }
                            Ok("copied and verified")
                        })()
                    }
                }
            }
            other => Err(anyhow!("unknown change type '{other}'")),
        };
        match outcome {
            Ok(note) => db::set_action_result(&conn, a.id, "done", Some(note))?,
            Err(e) if e.is::<Cancelled>() => break,
            Err(e) if e.is::<Waiting>() => {
                prog.skipped += 1;
                db::set_action_result(&conn, a.id, "approved", Some(&e.to_string()))?;
            }
            Err(e) => {
                prog.failed += 1;
                db::set_action_result(&conn, a.id, "failed", Some(&e.to_string()))?;
            }
        }
        prog.bytes_done = before + a.size;
        prog.files_done += 1;
        if last_emit.elapsed() > EMIT_EVERY {
            app.apply(prog);
            last_emit = Instant::now();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::NoSink;

    #[test]
    fn applies_copy_and_delete_and_waits_for_offline_sources() {
        let dir = std::env::temp_dir().join(format!("vault-backup-apply-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let dev = dir.join("usb").join("to Backup");
        let vault = dir.join("vault");
        fs::create_dir_all(dev.join("Pictures")).unwrap();
        fs::create_dir_all(vault.join("Videos")).unwrap();
        fs::write(dev.join("Pictures/new.jpg"), b"picture").unwrap();
        fs::write(vault.join("Videos/dup.mp4"), b"dup").unwrap();
        let mk = |id: &str, kind: &str, root: &Path| Location {
            id: id.into(),
            name: id.into(),
            kind: kind.into(),
            root_path: root.to_string_lossy().into(),
            created_at: db::now(),
            ..Default::default()
        };
        db::insert_location(&c, &mk("usb", "source", &dev)).unwrap();
        db::insert_location(&c, &mk("vault", "vault", &vault)).unwrap();
        db::insert_location(&c, &mk("ghost", "source", &dir.join("missing"))).unwrap();
        db::upsert_file(&c, "vault", "Videos/dup.mp4", 3, 1, None, "s").unwrap();
        let plan = vec![
            NewAction { kind: "copy".into(), target_location_id: "vault".into(), target_rel: "Pictures/new.jpg".into(), source_location_id: "usb".into(), source_rel: "Pictures/new.jpg".into(), size: 7, reason: String::new() },
            NewAction { kind: "delete".into(), target_location_id: "vault".into(), target_rel: "Videos/dup.mp4".into(), source_location_id: String::new(), source_rel: String::new(), size: 3, reason: String::new() },
            NewAction { kind: "copy".into(), target_location_id: "vault".into(), target_rel: "Music/x.mp3".into(), source_location_id: "ghost".into(), source_rel: "Music/x.mp3".into(), size: 1, reason: String::new() },
        ];
        db::replace_pending_actions(&c, &plan).unwrap();
        let ids: Vec<i64> = db::list_actions(&c, None, None, 10).unwrap().iter().map(|a| a.id).collect();
        db::set_actions_status(&c, &ids, "approved").unwrap();

        let mut v = mk("vault", "vault", &vault);
        v.online = true;
        apply(&db, &NoSink, &v, Arc::new(AtomicBool::new(false)));

        assert_eq!(fs::read(vault.join("Pictures/new.jpg")).unwrap(), b"picture");
        assert!(!vault.join("Videos/dup.mp4").exists());
        assert!(vault.join(crate::locations::TRASH_DIR).is_dir());
        let actions = db::list_actions(&c, None, None, 10).unwrap();
        let status = |rel: &str| actions.iter().find(|a| a.target_rel == rel).unwrap().status.clone();
        assert_eq!(status("Pictures/new.jpg"), "done");
        assert_eq!(status("Videos/dup.mp4"), "done");
        assert_eq!(status("Music/x.mp3"), "approved", "source offline: stays approved for later");
        assert!(actions.iter().find(|a| a.target_rel == "Music/x.mp3").unwrap().note.as_deref().unwrap().contains("waiting"));
        let hits = db::search_files(&c, "new.jpg", Some("vault"), 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].hash.is_some());
        let sessions = db::list_sessions(&c, 5).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!((sessions[0].copied, sessions[0].erased, sessions[0].waiting, sessions[0].status.as_str()), (1, 1, 1, "done"));

        // A release on the staging drive moves the staged copy to its trash.
        let stage = dir.join("stage");
        fs::create_dir_all(stage.join("Music")).unwrap();
        fs::write(stage.join("Music/s.mp3"), b"song").unwrap();
        db::insert_location(&c, &mk("stage", "staging", &stage)).unwrap();
        db::upsert_file(&c, "stage", "Music/s.mp3", 4, 1, None, "s").unwrap();
        db::replace_pending_actions(&c, &[NewAction { kind: "release".into(), target_location_id: "stage".into(), target_rel: "Music/s.mp3".into(), source_location_id: String::new(), source_rel: String::new(), size: 4, reason: String::new() }]).unwrap();
        let ids: Vec<i64> = db::list_actions(&c, Some("pending"), None, 10).unwrap().iter().map(|a| a.id).collect();
        db::set_actions_status(&c, &ids, "approved").unwrap();
        let mut s = mk("stage", "staging", &stage);
        s.online = true;
        apply(&db, &NoSink, &s, Arc::new(AtomicBool::new(false)));
        assert!(!stage.join("Music/s.mp3").exists());
        assert!(stage.join(crate::locations::TRASH_DIR).is_dir());
        assert_eq!(db::location_stats(&c, "stage").unwrap().0, 0);
        assert_eq!(db::list_sessions(&c, 5).unwrap()[0].released, 1);
        drop(c);
        drop(db);
        fs::remove_dir_all(&dir).unwrap();
    }
}
