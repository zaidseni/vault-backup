//! The planner: cross the catalog of every device, staging drive and vault
//! and decide what has to change so that every file in a "to Backup" folder
//! is on exactly one vault, up to date, and no two vaults hold the same file.
//!
//! Sources are devices, staging drives and retired vaults. A device file
//! that already sits on a staging drive is not proposed again from the
//! device: the staging copy is the one that will travel to the vault.

use crate::db::{self, Db};
use crate::models::*;
use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};

const MTIME_TOLERANCE: i64 = 2;
const MAX_ACTIONS: usize = 50_000;

pub fn rebuild(db: &Db) -> Result<usize> {
    let conn = db.conn()?;
    let locs = db::list_locations(&conn)?;
    let vaults: Vec<&Location> = locs.iter().filter(|l| l.kind == "vault").collect();
    let names: HashMap<&str, &str> = locs.iter().map(|l| (l.id.as_str(), l.name.as_str())).collect();
    let mut out: Vec<NewAction> = Vec::new();
    if !vaults.is_empty() {
        device_to_vault(&conn, &vaults, &names, &mut out)?;
        vault_same_path(&conn, &names, &mut out)?;
        vault_same_content(&conn, &names, &mut out)?;
    }
    // Deduplicate on the same key the table enforces.
    let mut seen = HashSet::new();
    out.retain(|a| seen.insert((a.kind.clone(), a.target_location_id.clone(), a.target_rel.clone(), a.source_location_id.clone())));
    out.truncate(MAX_ACTIONS);
    db::replace_pending_actions(&conn, &out)
}

/// The vault a brand-new file should go to: the connected vault with the
/// most free space, else the vault with the most free space last time it
/// was seen.
fn choose_vault<'a>(vaults: &[&'a Location]) -> Option<&'a Location> {
    vaults
        .iter()
        .copied()
        .max_by_key(|v| (v.online, v.free_bytes.unwrap_or(0)))
}

fn device_to_vault(
    conn: &Connection,
    vaults: &[&Location],
    names: &HashMap<&str, &str>,
    out: &mut Vec<NewAction>,
) -> Result<()> {
    let mut candidates = conn.prepare(
        "SELECT d.location_id, d.rel_path, d.size, d.mtime, ld.kind, ld.retired_vault
         FROM files d JOIN locations ld ON ld.id = d.location_id
         WHERE (ld.kind IN ('device', 'staging') OR ld.retired_vault = 1)
           AND NOT EXISTS (
            SELECT 1 FROM files v JOIN locations lv ON lv.id = v.location_id
            WHERE lv.kind = 'vault' AND v.rel_path = d.rel_path
              AND v.size = d.size AND v.mtime >= d.mtime - ?1)
           AND NOT (ld.kind = 'device' AND EXISTS (
            SELECT 1 FROM files s JOIN locations ls ON ls.id = s.location_id
            WHERE ls.kind = 'staging' AND s.rel_path = d.rel_path
              AND s.size = d.size AND s.mtime >= d.mtime - ?1))
         ORDER BY d.rel_path LIMIT ?2",
    )?;
    let mut holders = conn.prepare(
        "SELECT v.location_id, v.size, v.mtime FROM files v JOIN locations lv ON lv.id = v.location_id
         WHERE lv.kind = 'vault' AND v.rel_path = ?1",
    )?;
    let rows: Vec<(String, String, i64, i64, String, i64)> = candidates
        .query_map(params![MTIME_TOLERANCE, MAX_ACTIONS as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    for (dev_id, rel, size, mtime, src_kind, retired) in rows {
        let dev_name = names.get(dev_id.as_str()).copied().unwrap_or("device");
        let origin = if retired != 0 {
            format!("retired vault {dev_name}")
        } else if src_kind == "staging" {
            format!("staging drive {dev_name}")
        } else {
            dev_name.to_string()
        };
        let existing: Vec<(String, i64, i64)> = holders
            .query_map(params![rel], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        if let Some((vault_id, _vsize, vmtime)) = existing.iter().max_by_key(|e| (e.2, e.1)) {
            if *vmtime > mtime + MTIME_TOLERANCE {
                // The vault holds a newer version than the device: nothing to back up.
                continue;
            }
            out.push(NewAction {
                kind: "replace".into(),
                target_location_id: vault_id.clone(),
                target_rel: rel.clone(),
                source_location_id: dev_id.clone(),
                source_rel: rel.clone(),
                size,
                reason: format!("Newer version on {origin}; the vault copy is outdated"),
            });
        } else if let Some(target) = choose_vault(vaults) {
            out.push(NewAction {
                kind: "copy".into(),
                target_location_id: target.id.clone(),
                target_rel: rel.clone(),
                source_location_id: dev_id.clone(),
                source_rel: rel.clone(),
                size,
                reason: if retired != 0 {
                    format!("Only on {origin}; move it to a vault that stays in service")
                } else {
                    format!("Not on any vault yet (from {origin})")
                },
            });
        }
    }
    Ok(())
}

/// Same path on two or more vaults: keep the most recent, erase the others.
fn vault_same_path(conn: &Connection, names: &HashMap<&str, &str>, out: &mut Vec<NewAction>) -> Result<()> {
    let mut dups = conn.prepare(
        "SELECT f.rel_path FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' GROUP BY f.rel_path HAVING COUNT(DISTINCT f.location_id) > 1 LIMIT ?1",
    )?;
    let mut rows = conn.prepare(
        "SELECT f.location_id, f.size, f.mtime FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' AND f.rel_path = ?1",
    )?;
    let paths: Vec<String> = dups
        .query_map(params![MAX_ACTIONS as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for rel in paths {
        let copies: Vec<(String, i64, i64)> = rows
            .query_map(params![rel], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let Some(keep) = copies.iter().max_by(|a, b| (a.2, a.1).cmp(&(b.2, b.1)).then_with(|| b.0.cmp(&a.0))) else { continue };
        let keep_name = names.get(keep.0.as_str()).copied().unwrap_or("another vault");
        for (loc, size, mtime) in &copies {
            if *loc == keep.0 {
                continue;
            }
            let identical = *size == keep.1 && (*mtime - keep.2).abs() <= MTIME_TOLERANCE;
            out.push(NewAction {
                kind: "delete".into(),
                target_location_id: loc.clone(),
                target_rel: rel.clone(),
                source_location_id: String::new(),
                source_rel: String::new(),
                size: *size,
                reason: if identical {
                    format!("Identical copy also on {keep_name}")
                } else {
                    format!("Older version; {keep_name} has the most recent one")
                },
            });
        }
    }
    Ok(())
}

/// Same content under different names on two or more vaults: keep the copy
/// that is not in Unprocessed and most recent, erase the rest.
fn vault_same_content(conn: &Connection, names: &HashMap<&str, &str>, out: &mut Vec<NewAction>) -> Result<()> {
    let mut dups = conn.prepare(
        "SELECT f.hash FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' AND f.hash IS NOT NULL AND f.size > 0
         GROUP BY f.hash HAVING COUNT(DISTINCT f.location_id) > 1 LIMIT ?1",
    )?;
    let mut rows = conn.prepare(
        "SELECT f.location_id, f.rel_path, f.size, f.mtime FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' AND f.hash = ?1",
    )?;
    let hashes: Vec<String> = dups
        .query_map(params![MAX_ACTIONS as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for hash in hashes {
        let copies: Vec<(String, String, i64, i64)> = rows
            .query_map(params![hash], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let distinct_paths: HashSet<&str> = copies.iter().map(|c| c.1.as_str()).collect();
        if distinct_paths.len() < 2 {
            continue; // same path everywhere: vault_same_path already handled it
        }
        let Some(keep) = copies.iter().max_by_key(|c| (!c.1.starts_with("Unprocessed/"), c.3, std::cmp::Reverse(c.1.len()))) else { continue };
        let keep_name = names.get(keep.0.as_str()).copied().unwrap_or("another vault");
        for (loc, rel, size, _) in &copies {
            if *loc == keep.0 {
                continue; // copies inside the kept vault are a within-drive matter
            }
            out.push(NewAction {
                kind: "delete".into(),
                target_location_id: loc.clone(),
                target_rel: rel.clone(),
                source_location_id: String::new(),
                source_rel: String::new(),
                size: *size,
                reason: format!("Same content as {keep_name}: {}", keep.1),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(id: &str, kind: &str, free: i64, online: bool) -> Location {
        Location {
            id: id.into(),
            name: id.to_uppercase(),
            kind: kind.into(),
            root_path: format!("X:\\{id}"),
            free_bytes: Some(free),
            last_seen: online.then(db::now),
            created_at: db::now(),
            ..Default::default()
        }
    }

    #[test]
    fn planner_covers_backup_and_vault_duplicates() {
        let dir = std::env::temp_dir().join(format!("vault-backup-plan-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        for l in [loc("phone", "device", 0, true), loc("vaulta", "vault", 500, true), loc("vaultb", "vault", 900, false)] {
            db::insert_location(&c, &l).unwrap();
        }
        let t = 1_700_000_000;
        // device files
        db::upsert_file(&c, "phone", "Pictures/new.jpg", 10, t, None, "s").unwrap();          // on no vault -> copy to vaultb (most free)
        db::upsert_file(&c, "phone", "Documents/report.docx", 20, t + 100, None, "s").unwrap(); // vault a older -> replace on a
        db::upsert_file(&c, "phone", "Music/song.mp3", 30, t, None, "s").unwrap();             // vault a same -> nothing
        db::upsert_file(&c, "phone", "Documents/old.txt", 5, t - 100, None, "s").unwrap();     // vault newer -> nothing
        // vault files
        db::upsert_file(&c, "vaulta", "Documents/report.docx", 19, t, None, "s").unwrap();
        db::upsert_file(&c, "vaulta", "Music/song.mp3", 30, t + 1, None, "s").unwrap();
        db::upsert_file(&c, "vaulta", "Documents/old.txt", 5, t, None, "s").unwrap();
        // same path on both vaults, b is newer -> delete on a
        db::upsert_file(&c, "vaulta", "Videos/clip.mp4", 100, t, None, "s").unwrap();
        db::upsert_file(&c, "vaultb", "Videos/clip.mp4", 100, t + 50, None, "s").unwrap();
        // identical content, different names, one in Unprocessed -> delete the Unprocessed one on b
        db::upsert_file(&c, "vaulta", "Pictures/holiday.jpg", 40, t, Some("HH"), "s").unwrap();
        db::upsert_file(&c, "vaultb", "Unprocessed/IMG_1.jpg", 40, t + 10, Some("HH"), "s").unwrap();

        let n = rebuild(&db).unwrap();
        assert_eq!(n, 4);
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        let find = |kind: &str, target: &str, rel: &str| actions.iter().find(|a| a.kind == kind && a.target_location_id == target && a.target_rel == rel);
        assert!(find("copy", "vaultb", "Pictures/new.jpg").is_some(), "{actions:?}");
        assert!(find("replace", "vaulta", "Documents/report.docx").is_some());
        assert!(find("delete", "vaulta", "Videos/clip.mp4").is_some());
        assert!(find("delete", "vaultb", "Unprocessed/IMG_1.jpg").is_some());
        assert!(actions.iter().all(|a| a.status == "pending"));

        // Decisions survive a rebuild; stale proposals disappear.
        let clip = find("delete", "vaulta", "Videos/clip.mp4").unwrap().id;
        db::set_actions_status(&c, &[clip], "approved").unwrap();
        db::delete_file(&c, "phone", "Pictures/new.jpg").unwrap();
        rebuild(&db).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        assert_eq!(actions.len(), 3);
        assert_eq!(actions.iter().find(|a| a.id == clip).unwrap().status, "approved");
        let summary = db::plan_summary(&c, &db::list_locations(&c).unwrap()).unwrap();
        assert_eq!((summary.pending, summary.approved), (2, 1));
        drop(c);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn staging_and_retired_vaults_are_sources() {
        let dir = std::env::temp_dir().join(format!("vault-backup-plan2-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        for l in [loc("usb", "device", 0, true), loc("stage", "staging", 100, true), loc("vaulta", "vault", 500, true)] {
            db::insert_location(&c, &l).unwrap();
        }
        let mut old = loc("oldvault", "ignored", 0, false);
        old.retired_vault = true;
        db::insert_location(&c, &old).unwrap();
        let t = 1_700_000_000;
        db::upsert_file(&c, "usb", "Pictures/a.jpg", 10, t, None, "s").unwrap();   // on staging already -> only staging proposes
        db::upsert_file(&c, "stage", "Pictures/a.jpg", 10, t, None, "s").unwrap();
        db::upsert_file(&c, "usb", "Pictures/b.jpg", 11, t, None, "s").unwrap();   // nowhere else -> copy from usb
        db::upsert_file(&c, "stage", "Music/c.mp3", 12, t, None, "s").unwrap();    // staging only -> copy from staging
        db::upsert_file(&c, "oldvault", "Videos/d.mp4", 13, t, None, "s").unwrap(); // retired vault -> copy to vaulta
        db::upsert_file(&c, "oldvault", "Videos/e.mp4", 14, t, None, "s").unwrap(); // already on vaulta -> nothing
        db::upsert_file(&c, "vaulta", "Videos/e.mp4", 14, t, None, "s").unwrap();

        let n = rebuild(&db).unwrap();
        let actions = db::list_actions(&c, None, None, 100).unwrap();
        let find = |src: &str, rel: &str| actions.iter().find(|a| a.kind == "copy" && a.source_location_id == src && a.target_rel == rel);
        assert_eq!(n, 4, "{actions:?}");
        assert!(find("stage", "Pictures/a.jpg").is_some());
        assert!(find("usb", "Pictures/a.jpg").is_none(), "device copy already staged");
        assert!(find("usb", "Pictures/b.jpg").is_some());
        assert!(find("stage", "Music/c.mp3").is_some());
        let retired = find("oldvault", "Videos/d.mp4").expect("retired vault file is moved on");
        assert_eq!(retired.target_location_id, "vaulta");
        assert!(retired.reason.contains("retired vault"));
        assert!(find("oldvault", "Videos/e.mp4").is_none());
        drop(c);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
