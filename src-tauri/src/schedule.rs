//! The backup calendar: on the chosen Sundays of each month the app works out
//! which drives should meet, and reminds the user (see docs/PROJECT.md §5).
//!
//! The recommendation is computed from the plan: every waiting action pairs
//! a target drive (a vault, the staging drive or the cloud folder) with the
//! source that holds the file. Grouped per target this reads as "connect
//! vault G: together with your phone and the staging drive".

use crate::db;
use crate::models::*;
use anyhow::Result;
use chrono::{Datelike, Duration, Local, NaiveDate, Weekday};
use rusqlite::Connection;
use std::collections::BTreeMap;

pub const DEFAULT_WEEKS: [u8; 2] = [1, 3];

/// Which Sunday of its month `date` is (1-5), or None when it is not a Sunday.
pub fn sunday_index(date: NaiveDate) -> Option<u8> {
    (date.weekday() == Weekday::Sun).then(|| ((date.day() - 1) / 7 + 1) as u8)
}

pub fn is_backup_day(date: NaiveDate, weeks: &[u8]) -> bool {
    sunday_index(date).is_some_and(|n| weeks.contains(&n))
}

/// The first backup day on or after `from`.
pub fn next_backup_day(from: NaiveDate, weeks: &[u8]) -> Option<NaiveDate> {
    if weeks.is_empty() {
        return None;
    }
    (0..70).map(|i| from + Duration::days(i)).find(|d| is_backup_day(*d, weeks))
}

/// The last backup day on or before `from`.
pub fn previous_backup_day(from: NaiveDate, weeks: &[u8]) -> Option<NaiveDate> {
    if weeks.is_empty() {
        return None;
    }
    (0..70).map(|i| from - Duration::days(i)).find(|d| is_backup_day(*d, weeks))
}

pub fn settings(conn: &Connection) -> Result<Settings> {
    let map = db::all_settings(conn)?;
    let flag = |k: &str, default: bool| map.get(k).map(|v| v == "1").unwrap_or(default);
    let weeks: Vec<u8> = match map.get("recommend_weeks") {
        Some(v) => v.split(',').filter_map(|s| s.trim().parse().ok()).filter(|n| (1..=5).contains(n)).collect(),
        None => DEFAULT_WEEKS.to_vec(),
    };
    // A list that cannot be read hides nothing: then the connection is off.
    let hidden = crate::claude::hidden(&map);
    Ok(Settings {
        start_with_windows: flag("start_with_windows", false),
        close_to_tray: flag("close_to_tray", true),
        notifications: flag("notifications", true),
        recommend_weeks: weeks,
        last_recommended: map.get("last_recommended").cloned(),
        verify_copies: flag("verify_copies", true),
        copy_parallel: num(&map, "copy_parallel", 4).clamp(1, 16) as u32,
        unbuffered_over_mb: num(&map, "unbuffered_over_mb", 1024).max(1) as u32,
        default_conflict: map.get("default_conflict").cloned().filter(|v| crate::engine::Policy::ALL.contains(&v.as_str())).unwrap_or_else(|| "ask".to_string()),
        trash_keep_days: num(&map, "trash_keep_days", 0) as u32,
        pause_auto_scans: flag("pause_auto_scans", false),
        keep_awake: flag("keep_awake", true),
        theme: map.get("theme").cloned().filter(|t| matches!(t.as_str(), "system" | "dark" | "light")).unwrap_or_else(|| "system".to_string()),
        ui_scale: num(&map, "ui_scale", 100).clamp(90, 130) as u32,
        verify_months: num(&map, "verify_months", 6).clamp(0, 36) as u32,
        claude: flag("claude", false) && hidden.is_ok(),
        claude_hidden: hidden.unwrap_or_default(),
    })
}

fn num(map: &std::collections::HashMap<String, String>, key: &str, default: i64) -> i64 {
    map.get(key).and_then(|v| v.parse().ok()).unwrap_or(default).max(0)
}

pub fn engine_options(s: &Settings) -> crate::engine::EngineOptions {
    crate::engine::EngineOptions {
        verify: s.verify_copies,
        parallel: s.copy_parallel as usize,
        unbuffered_over: (s.unbuffered_over_mb as u64) << 20,
        ..Default::default()
    }
}

/// The engine options from the catalog's settings, defaults if unreadable.
pub fn engine_options_db(db: &db::Db) -> crate::engine::EngineOptions {
    db.conn().ok().and_then(|c| settings(&c).ok()).map(|s| engine_options(&s)).unwrap_or_default()
}

pub fn save_settings(conn: &Connection, s: &Settings) -> Result<()> {
    db::set_setting(conn, "start_with_windows", if s.start_with_windows { "1" } else { "0" })?;
    db::set_setting(conn, "close_to_tray", if s.close_to_tray { "1" } else { "0" })?;
    db::set_setting(conn, "notifications", if s.notifications { "1" } else { "0" })?;
    let weeks: Vec<String> = s.recommend_weeks.iter().filter(|n| (1..=5).contains(*n)).map(|n| n.to_string()).collect();
    db::set_setting(conn, "recommend_weeks", &weeks.join(","))?;
    db::set_setting(conn, "verify_copies", if s.verify_copies { "1" } else { "0" })?;
    db::set_setting(conn, "copy_parallel", &s.copy_parallel.clamp(1, 16).to_string())?;
    db::set_setting(conn, "unbuffered_over_mb", &s.unbuffered_over_mb.max(1).to_string())?;
    let policy = crate::engine::Policy::parse(&s.default_conflict);
    db::set_setting(conn, "default_conflict", if s.default_conflict == "ask" { "ask" } else { policy.as_str() })?;
    db::set_setting(conn, "trash_keep_days", &s.trash_keep_days.to_string())?;
    db::set_setting(conn, "pause_auto_scans", if s.pause_auto_scans { "1" } else { "0" })?;
    db::set_setting(conn, "keep_awake", if s.keep_awake { "1" } else { "0" })?;
    db::set_setting(conn, "theme", if matches!(s.theme.as_str(), "dark" | "light") { &s.theme } else { "system" })?;
    db::set_setting(conn, "ui_scale", &s.ui_scale.clamp(90, 130).to_string())?;
    db::set_setting(conn, "verify_months", &s.verify_months.clamp(0, 36).to_string())?;
    db::set_setting(conn, crate::claude::HIDDEN, &serde_json::to_string(&s.claude_hidden)?)?;
    db::set_setting(conn, "claude", if s.claude { "1" } else { "0" })?;
    Ok(())
}

/// Back to the defaults. The reminder's last date is kept so the backup-day
/// prompt does not fire again at once, and the folders Claude does not see
/// stay hidden should the connection be switched on again.
pub fn reset_settings(conn: &Connection) -> Result<Settings> {
    let old = db::all_settings(conn)?;
    db::clear_settings(conn)?;
    for key in ["last_recommended", crate::claude::HIDDEN] {
        if let Some(v) = old.get(key) {
            db::set_setting(conn, key, v)?;
        }
    }
    settings(conn)
}

/// What should meet, worked out from the waiting actions.
pub fn recommendation(conn: &Connection, locs: &[Location], today: NaiveDate, weeks: &[u8]) -> Result<Recommendation> {
    let mut st = conn.prepare(
        "SELECT target_location_id, source_location_id, status, COUNT(*), COALESCE(SUM(size), 0)
         FROM actions WHERE status IN ('pending', 'scheduled', 'approved')
         GROUP BY target_location_id, source_location_id, status",
    )?;
    let rows: Vec<(String, String, String, i64, i64)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let find = |id: &str| locs.iter().find(|l| l.id == id);
    let mut per_target: BTreeMap<String, RecommendedTarget> = BTreeMap::new();
    for (target, source, status, count, bytes) in rows {
        let Some(t) = find(&target) else { continue };
        let entry = per_target.entry(target.clone()).or_insert_with(|| RecommendedTarget {
            location_id: t.id.clone(),
            name: t.name.clone(),
            kind: t.kind.clone(),
            online: t.online,
            sources: Vec::new(),
            pending: 0,
            approved: 0,
            bytes: 0,
        });
        if status == "approved" {
            entry.approved += count;
        } else {
            entry.pending += count;
        }
        entry.bytes += bytes;
        if source.is_empty() {
            continue; // erasures and releases need only the target
        }
        let Some(s) = find(&source) else { continue };
        match entry.sources.iter_mut().find(|x| x.location_id == source) {
            Some(x) => {
                x.count += count;
                x.bytes += bytes;
            }
            None => entry.sources.push(RecommendedSource { location_id: s.id.clone(), name: s.name.clone(), kind: s.kind.clone(), online: s.online, count, bytes }),
        }
    }
    let order = |k: &str| match k { "vault" => 0, "staging" => 1, "cloud" => 2, _ => 3 };
    let mut targets: Vec<RecommendedTarget> = per_target.into_values().collect();
    targets.sort_by_key(|t| (order(&t.kind), std::cmp::Reverse(t.pending + t.approved)));
    for t in targets.iter_mut() {
        t.sources.sort_by_key(|s| std::cmp::Reverse(s.count));
    }
    Ok(Recommendation {
        today: today.to_string(),
        backup_day: is_backup_day(today, weeks),
        next_backup_day: next_backup_day(today, weeks).map(|d| d.to_string()),
        targets,
    })
}

/// Has a backup day passed that the user was not reminded of yet?
pub fn reminder_due(today: NaiveDate, weeks: &[u8], last_recommended: Option<&str>) -> bool {
    let Some(day) = previous_backup_day(today, weeks) else { return false };
    if today - day > Duration::days(6) {
        return false; // the next one is closer than the one missed
    }
    match last_recommended.and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()) {
        Some(last) => last < day,
        None => true,
    }
}

/// Mark today as reminded.
pub fn mark_recommended(conn: &Connection) -> Result<()> {
    db::set_setting(conn, "last_recommended", &Local::now().date_naive().to_string())
}

pub fn today() -> NaiveDate {
    Local::now().date_naive()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn first_and_third_sundays() {
        // December 2026: Sundays on 6, 13, 20, 27.
        assert_eq!(sunday_index(d(2026, 12, 6)), Some(1));
        assert_eq!(sunday_index(d(2026, 12, 20)), Some(3));
        assert_eq!(sunday_index(d(2026, 12, 21)), None);
        assert!(is_backup_day(d(2026, 12, 20), &[1, 3]));
        assert!(!is_backup_day(d(2026, 12, 13), &[1, 3]));
        assert_eq!(next_backup_day(d(2026, 12, 21), &[1, 3]), Some(d(2027, 1, 3)));
        assert_eq!(next_backup_day(d(2026, 12, 20), &[1, 3]), Some(d(2026, 12, 20)));
        assert_eq!(previous_backup_day(d(2026, 12, 25), &[1, 3]), Some(d(2026, 12, 20)));
        assert_eq!(next_backup_day(d(2026, 12, 1), &[]), None);
    }

    #[test]
    fn reminder_fires_once_per_backup_day_and_catches_up_within_the_week() {
        assert!(reminder_due(d(2026, 12, 20), &[1, 3], None));
        assert!(reminder_due(d(2026, 12, 20), &[1, 3], Some("2026-12-06")));
        assert!(!reminder_due(d(2026, 12, 20), &[1, 3], Some("2026-12-20")));
        assert!(reminder_due(d(2026, 12, 23), &[1, 3], Some("2026-12-06")), "machine was off on Sunday");
        assert!(!reminder_due(d(2026, 12, 23), &[1, 3], Some("2026-12-21")));
        assert!(!reminder_due(d(2026, 12, 30), &[1, 3], Some("2026-12-06")), "more than six days late: wait for the next one");
        assert!(!reminder_due(d(2026, 12, 20), &[], None));
    }

    #[test]
    fn recommendation_pairs_targets_with_their_sources() {
        let dir = std::env::temp_dir().join(format!("vault-backup-sched-{}", uuid::Uuid::new_v4()));
        let dbh = db::Db::open(&dir).unwrap();
        let c = dbh.conn().unwrap();
        let mk = |id: &str, kind: &str, online: bool| Location { id: id.into(), name: id.to_uppercase(), kind: kind.into(), root_path: format!("X:\\{id}"), online, ..Default::default() };
        let locs = vec![mk("vaulta", "vault", false), mk("stage", "staging", true), mk("phone", "device", false)];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let a = |kind: &str, target: &str, rel: &str, source: &str, size: i64| NewAction { kind: kind.into(), target_location_id: target.into(), target_rel: rel.into(), source_location_id: source.into(), source_rel: rel.into(), size, reason: String::new(), ..Default::default() };
        db::replace_pending_actions(&c, &[
            a("copy", "vaulta", "Pictures/a.jpg", "stage", 10),
            a("copy", "vaulta", "Pictures/b.jpg", "stage", 20),
            a("copy", "stage", "Pictures/c.jpg", "phone", 5),
            a("delete", "vaulta", "Unprocessed/x.jpg", "", 7),
        ]).unwrap();
        let ids: Vec<i64> = db::list_actions(&c, None, None, 10).unwrap().iter().filter(|x| x.target_rel == "Pictures/a.jpg").map(|x| x.id).collect();
        db::set_actions_status(&c, &ids, "approved").unwrap();
        let r = recommendation(&c, &locs, d(2026, 12, 20), &[1, 3]).unwrap();
        assert!(r.backup_day);
        assert_eq!(r.targets.len(), 2);
        let v = &r.targets[0];
        assert_eq!((v.name.as_str(), v.pending, v.approved, v.bytes), ("VAULTA", 2, 1, 37));
        assert_eq!(v.sources.len(), 1);
        assert_eq!((v.sources[0].name.as_str(), v.sources[0].count), ("STAGE", 2));
        let s = &r.targets[1];
        assert_eq!((s.name.as_str(), s.sources[0].name.as_str()), ("STAGE", "PHONE"));
        drop(c);
        drop(dbh);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
