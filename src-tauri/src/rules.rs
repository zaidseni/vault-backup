//! What a device needs after a scan (design v4 §8, v6): the vault the app
//! would suggest for a folder, the report sent to the window, the approvals
//! a "copy now" makes, and the routines that run unattended. The backup
//! rules themselves live in `routines` since v6; `migrate_rules` moved the
//! old `rules` rows there.

use crate::models::*;
use crate::{db, layout, library, ops, roles, routines, AppState};
use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use std::collections::HashMap;
use tauri::{AppHandle, Emitter, Manager};

pub fn like_prefix(folder: &str) -> String {
    format!("{}/%", folder.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
}

pub fn standard_name(folder: &str) -> Option<&'static str> {
    layout::STANDARD_FOLDERS.iter().find(|f| f.eq_ignore_ascii_case(folder)).copied()
}

/// The vault holding the most files of each standard folder: "the vault
/// that already holds that folder's neighbours".
pub fn folder_holders(conn: &Connection) -> Result<HashMap<String, (String, i64)>> {
    let mut st = conn.prepare(
        "SELECT f.location_id, CASE WHEN instr(f.rel_path, '/') > 0 THEN substr(f.rel_path, 1, instr(f.rel_path, '/') - 1) ELSE '' END AS top, COUNT(*)
         FROM files f JOIN locations l ON l.id = f.location_id WHERE l.kind = 'vault' AND l.retired_vault = 0 GROUP BY f.location_id, top",
    )?;
    let mut out: HashMap<String, (String, i64)> = HashMap::new();
    for row in st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))? {
        let (loc, top, n) = row?;
        let folder = library::top_folder(&top);
        if folder == "Other" {
            continue;
        }
        let e = out.entry(folder).or_insert_with(|| (loc.clone(), 0));
        if n > e.1 {
            *e = (loc, n);
        }
    }
    Ok(out)
}

/// Step 3 of the hierarchy: the folder's assigned vault; else the vault
/// that already holds that folder; else the connected vault with the most
/// free space; else the vault with the most free space when last seen.
pub fn suggest_vault(folder: &str, locs: &[Location], assignments: &HashMap<String, String>, holders: &HashMap<String, (String, i64)>) -> (Option<String>, String) {
    let vaults: Vec<&Location> = locs.iter().filter(|l| l.kind == roles::VAULT && !l.retired_vault).collect();
    let name = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone()).unwrap_or_else(|| "a vault".into());
    let cloud_note = if folder.eq_ignore_ascii_case("Documents") && locs.iter().any(|l| l.kind == roles::CLOUD) { "; Documents also go to the cloud folder" } else { "" };
    if let Some(id) = assignments.get(folder) {
        if vaults.iter().any(|v| v.id == *id) {
            return (Some(id.clone()), format!("{folder} is assigned to {}{cloud_note}", name(id)));
        }
    }
    if let Some((id, n)) = holders.get(folder) {
        if vaults.iter().any(|v| v.id == *id) {
            return (Some(id.clone()), format!("{} already holds {} file{} of {folder}{cloud_note}", name(id), n, if *n == 1 { "" } else { "s" }));
        }
    }
    if let Some(v) = vaults.iter().filter(|v| v.online).max_by_key(|v| v.free_bytes.unwrap_or(0)) {
        return (Some(v.id.clone()), format!("{} is connected and has the most free space{cloud_note}", v.name));
    }
    if let Some(v) = vaults.iter().max_by_key(|v| v.free_bytes.unwrap_or(0)) {
        return (Some(v.id.clone()), format!("{} had the most free space when last seen{cloud_note}", v.name));
    }
    (None, "No vault registered yet".to_string())
}

/// The standard folders present on a device, in the standard order.
pub fn device_folders(conn: &Connection, device_id: &str) -> Result<Vec<String>> {
    let mut st = conn.prepare(
        "SELECT DISTINCT CASE WHEN instr(rel_path, '/') > 0 THEN substr(rel_path, 1, instr(rel_path, '/') - 1) ELSE '' END FROM files WHERE location_id = ?1",
    )?;
    let mut out: Vec<String> = Vec::new();
    for row in st.query_map(params![device_id], |r| r.get::<_, String>(0))? {
        if let Some(f) = standard_name(&row?) {
            if !out.iter().any(|x| x == f) {
                out.push(f.to_string());
            }
        }
    }
    out.sort_by_key(|f| layout::STANDARD_FOLDERS.iter().position(|s| *s == f).unwrap_or(99));
    Ok(out)
}

/// Approve the planner's pending copies from one device to one target (all
/// folders, or one). Only copies and updates: this never approves an erase.
pub fn approve_device_actions(conn: &Connection, device_id: &str, target_id: &str, folder: Option<&str>) -> Result<usize> {
    let prefix = folder.map(like_prefix);
    let n = conn.execute(
        "UPDATE actions SET status = 'approved', updated_at = ?4 WHERE status = 'pending' AND kind IN ('copy','replace')
         AND source_location_id = ?1 AND target_location_id = ?2 AND (?3 IS NULL OR source_rel LIKE ?3 ESCAPE '\\')",
        params![device_id, target_id, prefix, db::now()],
    )?;
    Ok(n)
}

/// What a freshly scanned device needs: per folder, what waits and under
/// which routine; per target, the copies the planner has lined up.
pub fn device_report(conn: &Connection, locs: &[Location], device_id: &str) -> Result<DeviceReport> {
    let device = locs.iter().find(|l| l.id == device_id).cloned().ok_or_else(|| anyhow!("Device not found"))?;
    let covering = routines::list_raw(conn)?;
    let mut folders = Vec::new();
    let mut waiting_files = 0;
    let mut waiting_bytes = 0;
    for folder in device_folders(conn, device_id)? {
        let prefix = like_prefix(&folder);
        let (files, bytes): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM files WHERE location_id = ?1 AND rel_path LIKE ?2 ESCAPE '\\'",
            params![device_id, prefix],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let (wf, wb): (i64, i64) = conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(f.size), 0) FROM files f WHERE f.location_id = ?1 AND f.rel_path LIKE ?2 ESCAPE '\\' AND NOT EXISTS (
                SELECT 1 FROM files v JOIN locations lv ON lv.id = v.location_id WHERE lv.kind = 'vault' AND v.rel_path = f.rel_path AND v.size = f.size)",
            params![device_id, prefix],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let r = routines::covering(&covering, device_id, &folder);
        let rule_status = match r {
            None => "none".to_string(),
            Some(r) if r.status == routines::SUGGESTED => "proposed".to_string(),
            Some(r) if r.status == routines::ACTIVE && r.action.kind == "skip" => "dismissed".to_string(),
            Some(r) if r.status == routines::ACTIVE => "active".to_string(),
            Some(r) => r.status.clone(),
        };
        let vault = r.and_then(|r| r.action.target_location_id.clone());
        let v = vault.as_deref().and_then(|id| locs.iter().find(|l| l.id == id));
        waiting_files += wf;
        waiting_bytes += wb;
        folders.push(DeviceFolder {
            folder,
            files,
            bytes,
            waiting_files: wf,
            waiting_bytes: wb,
            rule_status,
            reason: r.map(|r| r.reason.clone()).unwrap_or_default(),
            target_location_id: vault.clone(),
            target_name: v.map(|l| l.name.clone()),
            target_online: v.map(|l| l.online).unwrap_or(false),
        });
    }
    let mut st = conn.prepare(
        "SELECT target_location_id, COUNT(*), COALESCE(SUM(size), 0) FROM actions
         WHERE source_location_id = ?1 AND status IN ('pending','approved') AND kind IN ('copy','replace') GROUP BY target_location_id",
    )?;
    let mut targets = Vec::new();
    for row in st.query_map(params![device_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))? {
        let (id, files, bytes) = row?;
        let Some(l) = locs.iter().find(|l| l.id == id) else { continue };
        targets.push(TargetSummary { location_id: id, name: l.name.clone(), kind: l.kind.clone(), online: l.online, files, bytes });
    }
    targets.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| b.files.cmp(&a.files)));
    let staging = locs.iter().filter(|l| l.kind == roles::STAGING).max_by_key(|l| (l.online, l.free_bytes.unwrap_or(0))).map(|l| TargetSummary {
        location_id: l.id.clone(),
        name: l.name.clone(),
        kind: l.kind.clone(),
        online: l.online,
        files: 0,
        bytes: 0,
    });
    let new_rules = folders.iter().filter(|f| f.rule_status == "proposed" || f.rule_status == "none").count() as i64;
    Ok(DeviceReport { location: device, folders, waiting_files, waiting_bytes, targets, staging, new_rules })
}

pub fn resolved_locations(conn: &Connection) -> Result<Vec<Location>> {
    let mut locs = db::list_locations(conn)?;
    let disks = crate::locations::list_disks();
    for l in locs.iter_mut() {
        if crate::locations::resolve(l, &disks) {
            db::update_location_meta(conn, l)?;
        }
    }
    Ok(locs)
}

/// After a device scan and the plan rebuild that follows it: suggest
/// routines for new folders, start the drives that hold work approved for
/// routines that run without asking, and tell the window what the device
/// needs.
pub fn after_device_scan(app: &AppHandle, device: &Location) {
    let Some(state) = app.try_state::<AppState>() else { return };
    let Ok(conn) = state.db.conn() else { return };
    let Ok(locs) = resolved_locations(&conn) else { return };
    if let Err(e) = routines::sync_suggestions(&conn, &locs) {
        eprintln!("routine suggestions failed: {e}");
    }
    // Routines that act without asking: their copies were approved when
    // the plan was rebuilt; start the drives that hold work for them.
    let mut started: Vec<(Location, usize)> = Vec::new();
    if let Ok(mut st) = conn.prepare(
        "SELECT a.target_location_id, COUNT(*) FROM actions a JOIN routines r ON r.id = a.routine_id
         WHERE a.status = 'approved' AND r.ask_first = 0 AND a.source_location_id = ?1 GROUP BY a.target_location_id",
    ) {
        if let Ok(rows) = st.query_map(params![device.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
            for (tid, n) in rows.flatten() {
                let Some(t) = locs.iter().find(|l| l.id == tid && l.online) else { continue };
                started.push((t.clone(), n as usize));
            }
        }
    }
    for (vault, files) in started {
        let message = match ops::start_apply(app, vault.clone()) {
            Ok(_) => format!("Routine: copying {files} files from {} to {}.", device.name, vault.name),
            Err(e) => format!("Routine: {files} files from {} approved for {}; they will be copied when it is free ({e}).", device.name, vault.name),
        };
        let _ = app.emit("rule-run", &message);
    }
    match device_report(&conn, &locs, &device.id) {
        Ok(report) => {
            let _ = app.emit("device-report", &report);
        }
        Err(e) => eprintln!("device report failed: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn loc(id: &str, kind: &str, free: i64, online: bool) -> Location {
        Location { id: id.into(), name: id.to_uppercase(), kind: kind.into(), root_path: format!("X:\\{id}"), free_bytes: Some(free), online, created_at: db::now(), ..Default::default() }
    }

    fn fresh_db(tag: &str) -> Db {
        let dir = std::env::temp_dir().join(format!("vault-backup-rules-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Db::open(&dir).unwrap()
    }

    #[test]
    fn suggestions_follow_the_hierarchy_and_the_report_reads_routines() {
        let dbh = fresh_db("h");
        let c = dbh.conn().unwrap();
        let locs = vec![loc("ph", "device", 0, true), loc("va", "vault", 100, false), loc("vb", "vault", 500, true), loc("cl", "cloud", 0, true)];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        db::upsert_file(&c, "ph", "Pictures/a.jpg", 10, 1, None, "t").unwrap();
        db::upsert_file(&c, "ph", "Music/s.mp3", 20, 1, None, "t").unwrap();
        db::upsert_file(&c, "ph", "Documents/d.pdf", 5, 1, None, "t").unwrap();
        db::upsert_file(&c, "ph", "loose.txt", 1, 1, None, "t").unwrap();
        db::upsert_file(&c, "va", "Music/old.mp3", 7, 1, None, "t").unwrap(); // va already holds Music
        db::upsert_file(&c, "va", "Music/s.mp3", 20, 1, None, "t").unwrap(); // and this very file
        db::set_folder_vault(&c, "Pictures", Some("va")).unwrap();

        assert_eq!(routines::sync_suggestions(&c, &locs).unwrap(), 3, "one suggestion per standard folder, none for loose files");
        let all = routines::list(&c, &locs).unwrap();
        // The built-in cloud routine also names Documents; the suggestions are the device ones.
        let by = |f: &str| all.iter().find(|r| r.scope.folder == f && r.scope.location_id.is_some()).unwrap().clone();
        assert_eq!(by("Pictures").action.target_location_id.as_deref(), Some("va"), "assignment first");
        assert!(by("Pictures").reason.contains("assigned"));
        assert_eq!(by("Music").action.target_location_id.as_deref(), Some("va"), "neighbours second");
        assert_eq!(by("Documents").action.target_location_id.as_deref(), Some("vb"), "connected vault with the most free space");
        assert!(by("Documents").reason.contains("cloud folder"));
        assert!(all.iter().filter(|r| r.id != "builtin:documents-cloud").all(|r| r.status == routines::SUGGESTED && !r.enabled));
        assert!(by("Pictures").sentence.starts_with("Keep everything in Pictures on PH on VA"), "{}", by("Pictures").sentence);
        assert_eq!(routines::sync_suggestions(&c, &locs).unwrap(), 0, "a second sync adds nothing");

        // Accept Pictures on another vault with an exclusion: active, and the router follows it.
        let p = by("Pictures");
        let saved = routines::save(&c, &locs, &RoutineInput { id: Some(p.id.clone()), name: p.name.clone(), scope: p.scope.clone(), matcher: Match { excludes: vec!["*.tmp".into()], ..Default::default() }, action: RoutineAction { kind: "keep".into(), target: Some("named".into()), target_location_id: Some("vb".into()), ..Default::default() }, trigger: None, ask_first: Some(false), ..Default::default() }).unwrap();
        assert_eq!(saved.status, routines::ACTIVE);
        let router = routines::Router::load(&c).unwrap();
        let facts = |rel: &'static str| routines::FileFacts { location_id: "ph", location_kind: "device", rel, size: 1, mtime: 1, hash: None };
        assert_eq!(router.keep(&c, &facts("Pictures/x.jpg")).and_then(|k| k.routine.action.target_location_id.clone()).as_deref(), Some("vb"));
        assert!(router.keep(&c, &facts("Pictures/x.tmp")).is_none(), "the exclusion holds");

        // Dismissing a suggestion leaves the folder out: a Skip.
        routines::dismiss_suggestion(&c, &by("Music").id).unwrap();
        assert!(routines::Router::load(&c).unwrap().skips(&c, &facts("Music/s.mp3")), "a dismissed suggestion is a skip");
        let report = device_report(&c, &locs, "ph").unwrap();
        assert_eq!(report.folders.len(), 3);
        assert_eq!(report.waiting_files, 2, "a.jpg and d.pdf");
        assert_eq!(report.new_rules, 1, "only Documents is still suggested");
        let st = |f: &str| report.folders.iter().find(|x| x.folder == f).unwrap().rule_status.clone();
        assert_eq!((st("Pictures"), st("Music"), st("Documents")), ("active".into(), "dismissed".into(), "proposed".into()));
    }

    #[test]
    fn old_rules_move_into_routines_once() {
        let dir = std::env::temp_dir().join(format!("vault-backup-rules-migrate-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        {
            let c = rusqlite::Connection::open(dir.join("vault-backup.sqlite")).unwrap();
            c.execute_batch(
                "CREATE TABLE rules (id TEXT PRIMARY KEY, device_location_id TEXT NOT NULL, folder TEXT NOT NULL, vault_location_id TEXT, mode TEXT NOT NULL DEFAULT 'add',
                 excludes TEXT NOT NULL DEFAULT '[]', auto_run INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL DEFAULT 'proposed', reason TEXT NOT NULL DEFAULT '',
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL, UNIQUE(device_location_id, folder));
                 CREATE TABLE locations (id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, root_path TEXT NOT NULL, created_at TEXT NOT NULL);
                 INSERT INTO locations VALUES('ph', 'PHONE', 'device', 'X:\\\\', 't');
                 INSERT INTO rules VALUES('r1', 'ph', 'Pictures', 'va', 'add', '[\"*.tmp\"]', 1, 'active', 'Chosen by you', 't', 't');
                 INSERT INTO rules VALUES('r2', 'ph', 'Music', NULL, 'add', '[]', 0, 'dismissed', '', 't', 't');
                 INSERT INTO rules VALUES('r3', 'ph', 'Documents', 'vb', 'add', '[]', 0, 'proposed', 'VB has the most free space', 't', 't');",
            )
            .unwrap();
        }
        let dbh = Db::open(&dir).unwrap();
        let c = dbh.conn().unwrap();
        let all = routines::list_raw(&c).unwrap();
        let by = |f: &str| all.iter().find(|r| r.scope.folder == f).unwrap().clone();
        assert_eq!(all.len(), 3);
        let p = by("Pictures");
        assert_eq!((p.action.kind.as_str(), p.action.target_location_id.as_deref(), p.status.as_str(), p.ask_first, p.enabled), ("keep", Some("va"), "active", false, true));
        assert_eq!(p.matcher.excludes, vec!["*.tmp".to_string()]);
        assert_eq!(p.name, "Pictures on PHONE");
        let m = by("Music");
        assert_eq!((m.action.kind.as_str(), m.status.as_str()), ("skip", "active"));
        let d = by("Documents");
        assert_eq!((d.action.kind.as_str(), d.status.as_str(), d.enabled), ("keep", "suggested", false));
        assert_eq!(d.reason, "VB has the most free space");
        let left: i64 = c.query_row("SELECT COUNT(*) FROM rules", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "moved rows are gone");
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drive_history_merges_every_source_newest_first() {
        let dbh = fresh_db("hist");
        let c = dbh.conn().unwrap();
        let locs = vec![loc("ph", "device", 0, true), loc("va", "vault", 100, true)];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let scan = db::insert_scan(&c, "va", "2026-12-01T10:00:00Z", true).unwrap();
        db::finish_scan(&c, scan, "done", 12, 300, None).unwrap();
        let sess = db::start_session(&c, "va").unwrap();
        db::finish_session(&c, sess, "done", 3, 0, 1, 0, 0, 0, 99).unwrap();
        db::add_role_change(&c, "va", "staging", "vault").unwrap();
        db::add_user_actions(&c, &[NewAction { kind: "copy".into(), target_location_id: "va".into(), target_rel: "Pictures/a.jpg".into(), source_location_id: "ph".into(), source_rel: "Pictures/a.jpg".into(), size: 1, reason: String::new(), ..Default::default() }]).unwrap();
        let id: i64 = c.query_row("SELECT id FROM actions", [], |r| r.get(0)).unwrap();
        db::set_action_result(&c, id, "done", None).unwrap();

        let va = db::drive_history(&c, "va", 50).unwrap();
        let kinds: Vec<&str> = va.iter().map(|e| e.kind.as_str()).collect();
        assert!(kinds.contains(&"scan") && kinds.contains(&"session") && kinds.contains(&"role") && kinds.contains(&"copy"), "{va:?}");
        assert!(va.iter().any(|e| e.text.starts_with("Deep scan: done, 12 files")), "{va:?}");
        assert!(va.iter().any(|e| e.text == "Received 1 files from PH"), "{va:?}");
        assert!(va.windows(2).all(|w| w[0].at >= w[1].at), "newest first {va:?}");
        let ph = db::drive_history(&c, "ph", 50).unwrap();
        assert!(ph.iter().any(|e| e.text == "Sent 1 files to VA"), "{ph:?}");
    }
}
