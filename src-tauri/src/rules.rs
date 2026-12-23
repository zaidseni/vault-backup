//! Backup rules (design v4 §8): "folder X of device D goes to vault V".
//! Proposed from what the catalog shows, accepted or edited by the owner,
//! used by the planner to pick the vault (through the routines router, see
//! `routines::Router::load`), and run as approvals of the planner's own
//! copies: a rule never copies behind the planner's back.

use crate::models::*;
use crate::{db, layout, library, ops, roles, AppState};
use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use tauri::{AppHandle, Emitter, Manager};

pub const PROPOSED: &str = "proposed";
pub const ACTIVE: &str = "active";
pub const DISMISSED: &str = "dismissed";

const RULE_COLS: &str = "r.id, r.device_location_id, r.folder, r.vault_location_id, r.mode, r.excludes, r.auto_run, r.status, r.reason, r.created_at, r.updated_at";

fn row_rule(r: &rusqlite::Row) -> rusqlite::Result<Rule> {
    let excludes: String = r.get(5)?;
    Ok(Rule {
        id: r.get(0)?,
        device_location_id: r.get(1)?,
        folder: r.get(2)?,
        vault_location_id: r.get(3)?,
        mode: r.get(4)?,
        excludes: serde_json::from_str(&excludes).unwrap_or_default(),
        auto_run: r.get::<_, i64>(6)? != 0,
        status: r.get(7)?,
        reason: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
        ..Default::default()
    })
}

fn like_prefix(folder: &str) -> String {
    format!("{}/%", folder.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_"))
}

fn standard_name(folder: &str) -> Option<&'static str> {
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

fn device_folders(conn: &Connection, device_id: &str) -> Result<Vec<String>> {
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

/// Propose a rule for every device folder that has none, and refresh the
/// suggestion of proposals that still have no vault. Returns how many are new.
pub fn sync_proposals(conn: &Connection, locs: &[Location]) -> Result<usize> {
    let assignments = db::folder_vaults(conn)?;
    let holders = folder_holders(conn)?;
    let ts = db::now();
    let mut created = 0;
    for d in locs.iter().filter(|l| l.kind == roles::DEVICE) {
        for folder in device_folders(conn, &d.id)? {
            let existing: Option<(String, String, Option<String>)> = conn
                .query_row("SELECT id, status, vault_location_id FROM rules WHERE device_location_id = ?1 AND folder = ?2", params![d.id, folder], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .optional()?;
            let (vault, reason) = suggest_vault(&folder, locs, &assignments, &holders);
            match existing {
                None => {
                    conn.execute(
                        "INSERT INTO rules(id, device_location_id, folder, vault_location_id, mode, excludes, auto_run, status, reason, created_at, updated_at)
                         VALUES(?1, ?2, ?3, ?4, 'add', '[]', 0, 'proposed', ?5, ?6, ?6)",
                        params![uuid::Uuid::new_v4().to_string(), d.id, folder, vault, reason, ts],
                    )?;
                    created += 1;
                }
                Some((id, status, old_vault)) if status == PROPOSED && (old_vault.is_none() || old_vault != vault) => {
                    conn.execute("UPDATE rules SET vault_location_id = ?2, reason = ?3, updated_at = ?4 WHERE id = ?1", params![id, vault, reason, ts])?;
                }
                _ => {}
            }
        }
    }
    Ok(created)
}

fn fill(conn: &Connection, locs: &[Location], mut r: Rule) -> Result<Rule> {
    if let Some(d) = locs.iter().find(|l| l.id == r.device_location_id) {
        r.device_name = d.name.clone();
        r.device_online = d.online;
    } else {
        r.device_name = "removed device".into();
    }
    if let Some(vid) = &r.vault_location_id {
        if let Some(v) = locs.iter().find(|l| l.id == *vid) {
            r.vault_name = Some(v.name.clone());
            r.vault_online = v.online;
        } else {
            r.vault_name = Some("removed vault".into());
        }
    }
    let prefix = like_prefix(&r.folder);
    let (files, bytes): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM files WHERE location_id = ?1 AND rel_path LIKE ?2 ESCAPE '\\'",
        params![r.device_location_id, prefix],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let (wf, wb): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(f.size), 0) FROM files f WHERE f.location_id = ?1 AND f.rel_path LIKE ?2 ESCAPE '\\' AND NOT EXISTS (
            SELECT 1 FROM files v JOIN locations lv ON lv.id = v.location_id WHERE lv.kind = 'vault' AND v.rel_path = f.rel_path AND v.size = f.size)",
        params![r.device_location_id, prefix],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    r.files = files;
    r.bytes = bytes;
    r.waiting_files = wf;
    r.waiting_bytes = wb;
    r.last_copy = conn
        .query_row(
            "SELECT MAX(updated_at) FROM actions WHERE status = 'done' AND kind IN ('copy','replace') AND source_location_id = ?1 AND source_rel LIKE ?2 ESCAPE '\\'",
            params![r.device_location_id, prefix],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap_or(None);
    Ok(r)
}

/// Every rule with its device, vault and what waits under it.
pub fn list_rules(conn: &Connection, locs: &[Location]) -> Result<Vec<Rule>> {
    let mut st = conn.prepare(&format!(
        "SELECT {RULE_COLS} FROM rules r ORDER BY CASE r.status WHEN 'proposed' THEN 0 WHEN 'active' THEN 1 ELSE 2 END, r.device_location_id, r.folder"
    ))?;
    let rows = st.query_map([], row_rule)?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        out.push(fill(conn, locs, r)?);
    }
    out.sort_by_key(|r| (match r.status.as_str() { PROPOSED => 0, ACTIVE => 1, _ => 2 }, r.device_name.to_lowercase(), layout::STANDARD_FOLDERS.iter().position(|s| *s == r.folder).unwrap_or(99)));
    Ok(out)
}

pub fn get_rule(conn: &Connection, id: &str) -> Result<Option<Rule>> {
    Ok(conn
        .query_row(&format!("SELECT {RULE_COLS} FROM rules r WHERE r.id = ?1"), params![id], row_rule)
        .optional()?)
}

/// Create or change a rule; accepting a proposal is a save with status active.
pub fn save_rule(conn: &Connection, locs: &[Location], input: &RuleInput) -> Result<Rule> {
    let folder = standard_name(&input.folder).ok_or_else(|| anyhow!("'{}' is not one of the standard folders", input.folder))?;
    let device = locs
        .iter()
        .find(|l| l.id == input.device_location_id && l.kind == roles::DEVICE)
        .ok_or_else(|| anyhow!("The device no longer exists"))?;
    if let Some(v) = input.vault_location_id.as_deref().filter(|s| !s.is_empty()) {
        if !locs.iter().any(|l| l.id == v && l.kind == roles::VAULT) {
            anyhow::bail!("That vault no longer exists");
        }
    }
    let vault = input.vault_location_id.clone().filter(|s| !s.is_empty());
    let status = match input.status.as_deref() {
        Some(ACTIVE) | None => ACTIVE,
        Some(PROPOSED) => PROPOSED,
        Some(DISMISSED) => DISMISSED,
        Some(other) => anyhow::bail!("Unknown rule status '{other}'"),
    };
    // Patterns must parse before the planner meets them.
    crate::scan::Excluder::new(&input.excludes).map_err(|e| anyhow!("Exclusion pattern not understood: {e}"))?;
    let excludes = serde_json::to_string(&input.excludes)?;
    let ts = db::now();
    let existing: Option<String> = conn
        .query_row("SELECT id FROM rules WHERE device_location_id = ?1 AND folder = ?2", params![device.id, folder], |r| r.get(0))
        .optional()?;
    let id = input.id.clone().or(existing).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let reason = if vault.is_some() { "Chosen by you".to_string() } else { "No vault chosen".to_string() };
    conn.execute(
        "INSERT INTO rules(id, device_location_id, folder, vault_location_id, mode, excludes, auto_run, status, reason, created_at, updated_at)
         VALUES(?1, ?2, ?3, ?4, 'add', ?5, ?6, ?7, ?8, ?9, ?9)
         ON CONFLICT(device_location_id, folder) DO UPDATE SET
            vault_location_id = excluded.vault_location_id, excludes = excluded.excludes, auto_run = excluded.auto_run,
            status = excluded.status, reason = excluded.reason, updated_at = excluded.updated_at",
        params![id, device.id, folder, vault, excludes, input.auto_run as i64, status, reason, ts],
    )?;
    let rule = get_rule(conn, &id)?.ok_or_else(|| anyhow!("Rule not found after saving"))?;
    fill(conn, locs, rule)
}

pub fn set_status(conn: &Connection, id: &str, status: &str) -> Result<()> {
    if !matches!(status, PROPOSED | ACTIVE | DISMISSED) {
        anyhow::bail!("Unknown rule status '{status}'");
    }
    let n = conn.execute("UPDATE rules SET status = ?2, updated_at = ?3 WHERE id = ?1", params![id, status, db::now()])?;
    if n == 0 {
        anyhow::bail!("Rule not found");
    }
    Ok(())
}

/// Approve the planner's pending copies from one device to one target (all
/// folders, or one). Only copies and updates: a rule never approves an erase.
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
/// which rule; per target, the copies the planner has lined up.
pub fn device_report(conn: &Connection, locs: &[Location], device_id: &str) -> Result<DeviceReport> {
    let device = locs.iter().find(|l| l.id == device_id).cloned().ok_or_else(|| anyhow!("Device not found"))?;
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
        let rule: Option<(String, Option<String>, String)> = conn
            .query_row("SELECT status, vault_location_id, reason FROM rules WHERE device_location_id = ?1 AND folder = ?2", params![device_id, folder], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let (rule_status, vault, reason) = rule.unwrap_or_else(|| ("none".into(), None, String::new()));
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
            reason,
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
    let new_rules = folders.iter().filter(|f| f.rule_status == PROPOSED || f.rule_status == "none").count() as i64;
    Ok(DeviceReport { location: device, folders, waiting_files, waiting_bytes, targets, staging, new_rules })
}

fn resolved_locations(conn: &Connection) -> Result<Vec<Location>> {
    let mut locs = db::list_locations(conn)?;
    let disks = crate::locations::list_disks();
    for l in locs.iter_mut() {
        if crate::locations::resolve(l, &disks) {
            db::update_location_meta(conn, l)?;
        }
    }
    Ok(locs)
}

/// After a device scan and the plan rebuild that follows it: propose rules
/// for new folders, run the rules set to auto-run whose vault is connected
/// (copies only), and tell the window what the device needs.
pub fn after_device_scan(app: &AppHandle, device: &Location) {
    let Some(state) = app.try_state::<AppState>() else { return };
    let Ok(conn) = state.db.conn() else { return };
    let Ok(locs) = resolved_locations(&conn) else { return };
    if let Err(e) = sync_proposals(&conn, &locs) {
        eprintln!("rule proposals failed: {e}");
    }
    // Auto-run (D3: off by default).
    let mut started: Vec<(Location, usize)> = Vec::new();
    if let Ok(rules) = list_rules(&conn, &locs) {
        for r in rules.iter().filter(|r| r.device_location_id == device.id && r.status == ACTIVE && r.auto_run && r.vault_online) {
            let Some(vid) = &r.vault_location_id else { continue };
            let Some(v) = locs.iter().find(|l| l.id == *vid) else { continue };
            match approve_device_actions(&conn, &device.id, vid, Some(&r.folder)) {
                Ok(n) if n > 0 => {
                    if let Some(s) = started.iter_mut().find(|(l, _)| l.id == v.id) {
                        s.1 += n;
                    } else {
                        started.push((v.clone(), n));
                    }
                }
                Ok(_) => {}
                Err(e) => eprintln!("auto-run approval failed: {e}"),
            }
        }
    }
    // Routines that act without asking: their copies were approved when
    // the plan was rebuilt; start the drives that hold work for them.
    if let Ok(mut st) = conn.prepare(
        "SELECT DISTINCT a.target_location_id, COUNT(*) FROM actions a JOIN routines r ON r.id = a.routine_id
         WHERE a.status = 'approved' AND r.ask_first = 0 AND a.source_location_id = ?1 GROUP BY a.target_location_id",
    ) {
        if let Ok(rows) = st.query_map(rusqlite::params![device.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
            for (tid, n) in rows.flatten() {
                let Some(t) = locs.iter().find(|l| l.id == tid && l.online) else { continue };
                if started.iter().any(|(l, _)| l.id == t.id) {
                    continue;
                }
                started.push((t.clone(), n as usize));
            }
        }
    }
    for (vault, files) in started {
        let message = match ops::start_apply(app, vault.clone()) {
            Ok(_) => format!("Rule run: copying {files} files from {} to {}.", device.name, vault.name),
            Err(e) => format!("Rule run: {files} files from {} approved for {}; they will be copied when it is free ({e}).", device.name, vault.name),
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
    fn proposals_follow_the_hierarchy_and_accepting_makes_them_active() {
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

        assert_eq!(sync_proposals(&c, &locs).unwrap(), 3, "one proposal per standard folder, none for loose files");
        let rules = list_rules(&c, &locs).unwrap();
        let by = |f: &str| rules.iter().find(|r| r.folder == f).unwrap().clone();
        assert_eq!(by("Pictures").vault_location_id.as_deref(), Some("va"), "assignment first");
        assert!(by("Pictures").reason.contains("assigned"));
        assert_eq!(by("Music").vault_location_id.as_deref(), Some("va"), "neighbours second");
        assert_eq!(by("Music").waiting_files, 0, "s.mp3 is already on VA");
        assert_eq!(by("Documents").vault_location_id.as_deref(), Some("vb"), "connected vault with the most free space");
        assert!(by("Documents").reason.contains("cloud folder"));
        assert!(rules.iter().all(|r| r.status == PROPOSED));

        // Second sync adds nothing.
        assert_eq!(sync_proposals(&c, &locs).unwrap(), 0);

        // Accept Pictures on another vault with an exclusion.
        let saved = save_rule(&c, &locs, &RuleInput { id: None, device_location_id: "ph".into(), folder: "pictures".into(), vault_location_id: Some("vb".into()), excludes: vec!["*.tmp".into()], auto_run: true, status: None }).unwrap();
        assert_eq!(saved.status, ACTIVE);
        assert_eq!(saved.folder, "Pictures");
        assert_eq!(saved.vault_location_id.as_deref(), Some("vb"));
        assert_eq!(list_rules(&c, &locs).unwrap().len(), 3, "accepting replaces the proposal");
        let router = crate::routines::Router::load(&c).unwrap();
        let facts = |rel: &'static str| crate::routines::FileFacts { location_id: "ph", location_kind: "device", rel, size: 1, mtime: 1, hash: None };
        assert_eq!(router.keep(&c, &facts("Pictures/x.jpg")).and_then(|k| k.routine.action.target_location_id.clone()).as_deref(), Some("vb"));
        assert!(router.keep(&c, &facts("Pictures/x.tmp")).is_none(), "the exclusion holds");
        assert!(save_rule(&c, &locs, &RuleInput { id: None, device_location_id: "ph".into(), folder: "Pictures".into(), vault_location_id: None, excludes: vec!["[".into()], auto_run: false, status: None }).is_err(), "bad pattern refused");

        set_status(&c, &by("Music").id, DISMISSED).unwrap();
        assert!(crate::routines::Router::load(&c).unwrap().skips(&c, &facts("Music/s.mp3")), "a dismissed rule is a skip");
        let report = device_report(&c, &locs, "ph").unwrap();
        assert_eq!(report.folders.len(), 3);
        assert_eq!(report.waiting_files, 2, "a.jpg and d.pdf");
        assert_eq!(report.new_rules, 1, "only Documents is still proposed");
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
