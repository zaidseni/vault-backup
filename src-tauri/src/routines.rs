//! Routines (design v6): one standing instruction, read as a sentence of
//! four clauses. Where (a drive and a folder, which may be "any folder
//! called X"), which (kind, name, size, age, copies), what (keep on a
//! vault, skip, prefer a vault, also keep in the cloud folder, erase after
//! N days) and when (stored now; acted on as "connected" and "when I run
//! it"). The planner routes every file through the ordered list: a Skip
//! wins over everything, else the first Keep names the vault, Prefer is a
//! hint before free space, Cloud adds a second copy, Erase schedules an
//! erase into the drive's trash with a due date.
//!
//! M18 is additive: the old `rules` rows are compiled into the same router
//! after the routines, so nothing changes for a catalog that has none.

use crate::models::*;
use crate::{db, library, roles, triggers};
use anyhow::{anyhow, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashSet;

pub const SUGGESTED: &str = "suggested";
pub const ACTIVE: &str = "active";
pub const PAUSED: &str = "paused";
pub const DISMISSED: &str = "dismissed";

/// Actions the planner carries out today. The rest of design v6 §3.3 are
/// refused at save time until they are built.
pub const ACTIONS_BUILT: [&str; 5] = ["keep", "skip", "prefer", "cloud", "erase"];
pub const TRIGGERS: [&str; 6] = ["connected", "backup_days", "after_scan", "at_time", "low_space", "manual"];

/// An erase routine never schedules more than this per plan.
pub const ERASE_CAP: usize = 5_000;

// ------------------------------------------------------------------ storage

const COLS: &str = "id, name, enabled, position, scope, match, action, trigger, ask_first, status, reason, last_run, created_at, updated_at, last_fired";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Routine> {
    let scope: String = r.get(4)?;
    let matcher: String = r.get(5)?;
    let action: String = r.get(6)?;
    let trigger: String = r.get(7)?;
    Ok(Routine {
        id: r.get(0)?,
        name: r.get(1)?,
        enabled: r.get::<_, i64>(2)? != 0,
        position: r.get(3)?,
        scope: serde_json::from_str(&scope).unwrap_or_default(),
        matcher: serde_json::from_str(&matcher).unwrap_or_default(),
        action: serde_json::from_str(&action).unwrap_or_default(),
        trigger: serde_json::from_str(&trigger).unwrap_or_else(|_| Trigger { kind: "connected".into(), ..Default::default() }),
        ask_first: r.get::<_, i64>(8)? != 0,
        status: r.get(9)?,
        reason: r.get(10)?,
        last_run: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        last_fired: r.get(14)?,
        ..Default::default()
    })
}

/// The id of the routine the app ships with: Documents get a second copy
/// in the cloud folder. Removing it pauses it as dismissed, so it does not
/// come back.
pub const BUILTIN_DOCUMENTS_CLOUD: &str = "builtin:documents-cloud";
/// How the ids of the cards begin that Claude suggested.
pub const CLAUDES: &str = "claude:";
/// Of those, how many may wait for an answer.
const MAX_PROPOSED: i64 = 10;

/// Write a routine row as given (no validation: for rows the app builds
/// itself). A new row goes to the end of the list.
pub fn insert_raw(conn: &Connection, r: &Routine) -> Result<()> {
    let position = if r.position > 0 { r.position } else { conn.query_row("SELECT COALESCE(MAX(position), 0) + 1 FROM routines", [], |x| x.get::<_, i64>(0))? };
    let ts = if r.created_at.is_empty() { db::now() } else { r.created_at.clone() };
    let up = if r.updated_at.is_empty() { ts.clone() } else { r.updated_at.clone() };
    conn.execute(
        "INSERT INTO routines(id, name, enabled, position, scope, match, action, trigger, ask_first, status, reason, last_run, created_at, updated_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, scope = excluded.scope, match = excluded.match, action = excluded.action,
            trigger = excluded.trigger, ask_first = excluded.ask_first, status = excluded.status, enabled = excluded.enabled, reason = excluded.reason, updated_at = excluded.updated_at",
        params![
            r.id,
            r.name,
            r.enabled as i64,
            position,
            serde_json::to_string(&r.scope)?,
            serde_json::to_string(&r.matcher)?,
            serde_json::to_string(&r.action)?,
            serde_json::to_string(&r.trigger)?,
            r.ask_first as i64,
            r.status,
            r.reason,
            r.last_run,
            ts,
            up
        ],
    )?;
    Ok(())
}

/// The Keep or Skip routine that covers one top-level folder of one device,
/// whatever its status: what the old rule table had one row for.
pub fn covering<'a>(all: &'a [Routine], device_id: &str, folder: &str) -> Option<&'a Routine> {
    all.iter().find(|r| {
        r.scope.location_id.as_deref() == Some(device_id)
            && r.scope.folder_kind.as_deref() == Some("top")
            && r.scope.folder.eq_ignore_ascii_case(folder)
            && matches!(r.action.kind.as_str(), "keep" | "skip")
            // What Claude put forward and nobody took covers nothing.
            && !(r.id.starts_with(CLAUDES) && matches!(r.status.as_str(), SUGGESTED | DISMISSED))
    })
}

/// The routine the app ships with, seeded once a cloud folder is registered
/// (design v6 §8: the Documents mirror that used to be built in).
pub fn ensure_defaults(conn: &Connection) -> Result<()> {
    let has_cloud: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM locations WHERE kind = 'cloud')", [], |r| r.get(0))?;
    if !has_cloud {
        return Ok(());
    }
    let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM routines WHERE id = ?1)", params![BUILTIN_DOCUMENTS_CLOUD], |r| r.get(0))?;
    if exists {
        return Ok(());
    }
    insert_raw(
        conn,
        &Routine {
            id: BUILTIN_DOCUMENTS_CLOUD.into(),
            name: "Documents also in the cloud".into(),
            enabled: true,
            scope: Scope { location_kind: Some(roles::VAULT.into()), folder_kind: Some("top".into()), folder: "Documents".into(), recursive: true, ..Default::default() },
            action: RoutineAction { kind: "cloud".into(), ..Default::default() },
            trigger: Trigger { kind: "connected".into(), ..Default::default() },
            ask_first: false,
            status: ACTIVE.into(),
            reason: "Built in: every Documents file on a vault gets a second copy in the cloud folder".into(),
            ..Default::default()
        },
    )
}

/// Suggest a Keep routine for every standard folder found on a device that
/// no routine covers yet, and refresh the vault of suggestions still
/// waiting. Suggestions are never enabled by the app (design v6 §5).
/// Returns how many are new.
pub fn sync_suggestions(conn: &Connection, locs: &[Location]) -> Result<usize> {
    ensure_defaults(conn)?;
    let assignments = db::folder_vaults(conn)?;
    let holders = crate::rules::folder_holders(conn)?;
    let all = list_raw(conn)?;
    let mut created = 0;
    for d in locs.iter().filter(|l| l.kind == roles::DEVICE) {
        for folder in crate::rules::device_folders(conn, &d.id)? {
            let (vault, reason) = crate::rules::suggest_vault(&folder, locs, &assignments, &holders);
            let action = RoutineAction { kind: "keep".into(), target: Some(if vault.is_some() { "named" } else { "assigned" }.into()), target_location_id: vault.clone(), ..Default::default() };
            match covering(&all, &d.id, &folder) {
                None => {
                    insert_raw(
                        conn,
                        &Routine {
                            id: uuid::Uuid::new_v4().to_string(),
                            name: format!("{folder} on {}", d.name),
                            enabled: false,
                            scope: Scope { location_id: Some(d.id.clone()), location_kind: Some(roles::DEVICE.into()), folder_kind: Some("top".into()), folder: folder.clone(), recursive: true },
                            action,
                            trigger: Trigger { kind: "connected".into(), ..Default::default() },
                            ask_first: true,
                            status: SUGGESTED.into(),
                            reason,
                            ..Default::default()
                        },
                    )?;
                    created += 1;
                }
                Some(r) if r.status == SUGGESTED && r.action.target_location_id != vault => {
                    conn.execute(
                        "UPDATE routines SET action = ?2, reason = ?3, updated_at = ?4 WHERE id = ?1",
                        params![r.id, serde_json::to_string(&action)?, reason, db::now()],
                    )?;
                }
                _ => {}
            }
        }
    }
    Ok(created)
}

/// Yes to a suggested card. One that looks for certain files goes to the top,
/// where a wider one cannot take them first. One about a whole folder goes
/// below the cards that look for certain files, above the first that is as
/// wide: it was accepted to have an effect.
pub fn accept(conn: &Connection, id: &str) -> Result<()> {
    let r = get(conn, id)?.ok_or_else(|| anyhow!("This card is not there any more"))?;
    anyhow::ensure!(r.status == SUGGESTED, "This card was answered already");
    set_status(conn, id, ACTIVE)?;
    let mut above = Vec::new();
    if r.matcher == Match::default() {
        above = list_raw(conn)?.into_iter().filter(|x| x.id != id && x.status != SUGGESTED).take_while(|x| x.action.kind != "keep" || x.matcher != Match::default()).map(|x| x.id).collect();
    }
    above.push(id.to_string());
    reorder(conn, &above)
}

/// Leave a suggested folder out of backups: the suggestion becomes an
/// active Skip, which the list shows under "left out".
pub fn dismiss_suggestion(conn: &Connection, id: &str) -> Result<()> {
    let r = get(conn, id)?.ok_or_else(|| anyhow!("Routine not found"))?;
    if r.status != SUGGESTED {
        return set_status(conn, id, DISMISSED);
    }
    if id.starts_with(CLAUDES) {
        return set_status(conn, id, DISMISSED); // its folder is not left out
    }
    let action = RoutineAction { kind: "skip".into(), ..Default::default() };
    conn.execute(
        "UPDATE routines SET action = ?2, status = 'active', enabled = 1, ask_first = 0, reason = 'Left out by you', updated_at = ?3 WHERE id = ?1",
        params![id, serde_json::to_string(&action)?, db::now()],
    )?;
    Ok(())
}

/// One-time move of the old `rules` rows into routines (design v6 §8): an
/// active rule is a Keep (asking first unless it ran by itself), a
/// dismissed one a Skip, a proposed one a suggestion. Moved rows are deleted.
pub fn migrate_rules(conn: &Connection) -> Result<usize> {
    let has_table: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'rules')", [], |r| r.get(0))?;
    if !has_table {
        return Ok(0);
    }
    let mut st = conn.prepare("SELECT id, device_location_id, folder, vault_location_id, excludes, auto_run, status, reason, created_at, updated_at FROM rules ORDER BY created_at, folder")?;
    let rows = st
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)? != 0,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(st);
    let mut n = 0;
    for (id, device, folder, vault, excludes, auto_run, status, reason, created_at, updated_at) in rows {
        let device_name: String = conn.query_row("SELECT name FROM locations WHERE id = ?1", params![device], |r| r.get(0)).unwrap_or_else(|_| "a removed device".into());
        let dismissed = status == "dismissed";
        let suggested = status == "proposed";
        let r = Routine {
            id: id.clone(),
            name: format!("{folder} on {device_name}"),
            enabled: !suggested,
            scope: Scope { location_id: Some(device), location_kind: Some(roles::DEVICE.into()), folder_kind: Some("top".into()), folder, recursive: true },
            matcher: Match { excludes: serde_json::from_str(&excludes).unwrap_or_default(), ..Default::default() },
            action: if dismissed {
                RoutineAction { kind: "skip".into(), ..Default::default() }
            } else {
                RoutineAction { kind: "keep".into(), target: Some(if vault.is_some() { "named" } else { "assigned" }.into()), target_location_id: vault, ..Default::default() }
            },
            trigger: Trigger { kind: "connected".into(), ..Default::default() },
            ask_first: !auto_run,
            status: if suggested { SUGGESTED.into() } else { ACTIVE.into() },
            reason: if dismissed { "Left out by you".into() } else { reason },
            created_at,
            updated_at,
            ..Default::default()
        };
        insert_raw(conn, &r)?;
        conn.execute("DELETE FROM rules WHERE id = ?1", params![id])?;
        n += 1;
    }
    Ok(n)
}

/// What each routine matches on the last scans, for the list: files and
/// bytes, how many of them have no copy on a vault (what a Keep still has
/// to do), and when it last changed something.
pub fn stats(conn: &Connection) -> Result<Vec<RoutineStats>> {
    let mut out = Vec::new();
    let mut renamed = conn.prepare(&format!("SELECT {} FROM files d WHERE d.location_id = ?1 AND d.rel_path = ?2", crate::names::VAULT_HAS_IT))?;
    for r in list_raw(conn)? {
        if r.status == DISMISSED {
            continue;
        }
        let id = r.id.clone();
        let counts_waiting = matches!(r.action.kind.as_str(), "keep" | "prefer");
        let mut st = RoutineStats { id: id.clone(), ..Default::default() };
        if let Ok(c) = Compiled::compile(r) {
            for (loc, kind, rel, size, mtime) in c.candidates(conn, 500_000)? {
                st.files += 1;
                st.bytes += size;
                if counts_waiting {
                    let f = FileFacts { location_id: &loc, location_kind: &kind, rel: &rel, size, mtime, hash: None };
                    if vault_copies(conn, &f).unwrap_or(0) == 0 && !renamed.query_row(params![loc, rel], |r| r.get(0)).unwrap_or(false) {
                        st.waiting_files += 1;
                        st.waiting_bytes += size;
                    }
                }
            }
        }
        st.last_change = conn
            .query_row("SELECT MAX(updated_at) FROM actions WHERE routine_id = ?1 AND status = 'done'", params![id], |r| r.get::<_, Option<String>>(0))
            .unwrap_or(None);
        out.push(st);
    }
    Ok(out)
}

/// Every routine in list order, without the derived fields.
pub fn list_raw(conn: &Connection) -> Result<Vec<Routine>> {
    let mut st = conn.prepare(&format!("SELECT {COLS} FROM routines ORDER BY position, created_at"))?;
    Ok(st.query_map([], row)?.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get(conn: &Connection, id: &str) -> Result<Option<Routine>> {
    Ok(conn.query_row(&format!("SELECT {COLS} FROM routines WHERE id = ?1"), params![id], row).optional()?)
}

/// Every routine with its names, sentence and pause reason filled in.
pub fn list(conn: &Connection, locs: &[Location]) -> Result<Vec<Routine>> {
    let mut out = list_raw(conn)?;
    let weeks = crate::schedule::settings(conn)?.recommend_weeks;
    let now = chrono::Local::now().naive_local();
    for r in out.iter_mut() {
        describe(r, locs);
        r.next_run = triggers::next_run(r, now, &weeks);
    }
    Ok(out)
}

fn describe(r: &mut Routine, locs: &[Location]) {
    let name_of = |id: &str| locs.iter().find(|l| l.id == id).map(|l| l.name.clone());
    r.scope_name = match &r.scope.location_id {
        Some(id) => name_of(id).unwrap_or_else(|| "a removed drive".into()),
        None => match r.scope.location_kind.as_deref() {
            Some(roles::DEVICE) => "any device".into(),
            Some(roles::VAULT) => "any vault".into(),
            Some(roles::STAGING) => "the staging drive".into(),
            Some(roles::CLOUD) => "the cloud folder".into(),
            _ => "every drive".into(),
        },
    };
    r.target_name = match (r.action.target.as_deref(), r.action.target_location_id.as_deref()) {
        (_, Some(id)) if !id.is_empty() => Some(name_of(id).unwrap_or_else(|| "a removed drive".into())),
        (Some("assigned"), _) => Some("the folder's assigned vault".into()),
        (Some("free_space"), _) => Some("the vault with the most free space".into()),
        _ => None,
    };
    r.maker = if r.id.starts_with(CLAUDES) { "claude" } else if r.status == SUGGESTED || r.id.starts_with("builtin:") { "app" } else { "you" }.into();
    r.paused_reason = pause_reason(r, locs);
    r.sentence = sentence(r);
}

pub fn pause_reason(r: &Routine, locs: &[Location]) -> Option<String> {
    if let Some(id) = &r.scope.location_id {
        if !locs.iter().any(|l| &l.id == id) {
            return Some("its drive was removed".into());
        }
    }
    if let Some(id) = r.action.target_location_id.as_deref().filter(|s| !s.is_empty()) {
        if !locs.iter().any(|l| l.id == id && l.kind == roles::VAULT) {
            return Some("its vault was removed or changed role".into());
        }
    }
    if r.action.kind == "cloud" && !locs.iter().any(|l| l.kind == roles::CLOUD) {
        return Some("no cloud folder is registered".into());
    }
    None
}

fn bytes_words(n: i64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1000.0 && i < U.len() - 1 {
        v /= 1000.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{:.*} {}", if v < 10.0 { 1 } else { 0 }, v, U[i])
    }
}

fn family_label(f: &str) -> &str {
    match f {
        "photos" => "Photos",
        "video" => "Video",
        "audio" => "Audio",
        "documents" => "Documents",
        "archives" => "Archives",
        _ => "Other",
    }
}

fn join_words(parts: &[String]) -> String {
    match parts.len() {
        0 => String::new(),
        1 => parts[0].clone(),
        n => format!("{} and {}", parts[..n - 1].join(", "), parts[n - 1]),
    }
}

/// The routine as one sentence (design v6 §3).
pub fn sentence(r: &Routine) -> String {
    let m = &r.matcher;
    let mut which: Vec<String> = Vec::new();
    if !m.kinds.is_empty() {
        which.push(join_words(&m.kinds.iter().map(|k| family_label(k).to_string()).collect::<Vec<_>>()));
    }
    if !m.sorts.is_empty() {
        which.push(join_words(&m.sorts.iter().filter_map(|k| crate::tidy::sort(k)).map(|s| s.label.to_string()).collect::<Vec<_>>()));
    }
    if !m.extensions.is_empty() {
        which.push(format!(".{} files", m.extensions.join(" .")));
    }
    if which.is_empty() {
        which.push("everything".into());
    }
    let mut conds: Vec<String> = Vec::new();
    if let (Some(op), false) = (m.name_op.as_deref(), m.name.is_empty()) {
        conds.push(match op {
            "starts" => format!("named {}…", m.name),
            "ends" => format!("named …{}", m.name),
            "glob" => format!("matching {}", m.name),
            _ => format!("with {} in the name", m.name),
        });
    }
    if let Some(b) = m.min_bytes {
        conds.push(format!("over {}", bytes_words(b)));
    }
    if let Some(b) = m.max_bytes {
        conds.push(format!("under {}", bytes_words(b)));
    }
    if let Some(d) = m.older_than_days {
        conds.push(format!("older than {}", days_words(d)));
    }
    if let Some(d) = m.newer_than_days {
        conds.push(format!("changed in the last {}", days_words(d)));
    }
    if let Some(d) = &m.modified_before {
        conds.push(format!("last changed before {d}"));
    }
    if let Some(d) = &m.modified_after {
        conds.push(format!("last changed after {d}"));
    }
    match m.copies.as_deref() {
        Some("only_here") => conds.push("with no other copy".into()),
        Some("on_vault") => conds.push("already on a vault".into()),
        Some("two_vaults") => conds.push("on two vaults".into()),
        Some("staged_and_vault") => conds.push("staged and on a vault".into()),
        _ => {}
    }
    match m.checksum.as_deref() {
        Some("verified") => conds.push("with a verified copy".into()),
        Some("none") => conds.push("without a checksum yet".into()),
        _ => {}
    }
    if !m.excludes.is_empty() {
        conds.push(format!("except {}", m.excludes.join(", ")));
    }
    let where_ = match r.scope.folder_kind.as_deref() {
        Some("top") | Some("path") if !r.scope.folder.is_empty() => format!(" in {}", r.scope.folder),
        Some("named") if !r.scope.folder.is_empty() => format!(" in any folder called {}", r.scope.folder),
        _ => String::new(),
    };
    let depth = if r.scope.recursive { "" } else { " (that folder only)" };
    let on = format!(" on {}", if r.scope_name.is_empty() { "every drive" } else { r.scope_name.as_str() });
    let target = r.target_name.clone().unwrap_or_else(|| "a vault".into());
    let what = match r.action.kind.as_str() {
        "keep" => format!("Keep {}{}{}{} on {}", join_words(&which), where_, depth, on, target),
        "skip" => format!("Skip {}{}{}{}", join_words(&which), where_, depth, on),
        "prefer" => format!("Prefer {} for {}{}{}{}", target, join_words(&which), where_, depth, on),
        "cloud" => format!("Also keep {}{}{}{} in the cloud folder", join_words(&which), where_, depth, on),
        "erase" => match r.action.after_days {
            Some(d) => format!("Erase {}{}{}{} {} after the last change", join_words(&which), where_, depth, on, days_words(d)),
            None => format!("Erase {}{}{}{}", join_words(&which), where_, depth, on),
        },
        other => format!("{other} {}{}{}{}", join_words(&which), where_, depth, on),
    };
    let when = match r.trigger.kind.as_str() {
        "connected" => "when connected".to_string(),
        "backup_days" => "on backup days".to_string(),
        "after_scan" => "after every scan".to_string(),
        "at_time" => format!("daily from {}", r.trigger.time.as_deref().unwrap_or("a set time")),
        "low_space" => format!("when under {} GB is free", r.trigger.under_gb.unwrap_or(0)),
        _ => "when you run it".to_string(),
    };
    let ask = if r.ask_first { "asking first" } else { "without asking" };
    let conds = if conds.is_empty() { String::new() } else { format!(", {}", conds.join(", ")) };
    if r.action.kind == "skip" {
        return format!("{what}{conds}."); // leaving out has no moment
    }
    format!("{what}{conds}, {when}, {ask}.")
}

fn days_words(d: i64) -> String {
    if d % 365 == 0 && d >= 365 {
        let y = d / 365;
        return if y == 1 { "a year".into() } else { format!("{y} years") };
    }
    if d % 30 == 0 && d >= 60 {
        return format!("{} months", d / 30);
    }
    if d == 7 {
        return "a week".into();
    }
    if d == 1 { "a day".into() } else { format!("{d} days") }
}

/// A card for the map from Claude: checked like any other, stored as a
/// suggestion, and without effect until the owner says yes. Only an INSERT:
/// Claude's connection may do nothing else here (`claude::guarded`).
pub fn propose(conn: &Connection, locs: &[Location], input: &RoutineInput, why: &str) -> Result<Routine> {
    if !matches!(input.action.kind.as_str(), "keep" | "cloud" | "skip") {
        anyhow::bail!("A card can keep files on a vault, keep a second copy in the cloud folder, or leave them out");
    }
    let r = dry_save(locs, input)?;
    let like = format!("{CLAUDES}%");
    let open: i64 = conn.query_row("SELECT COUNT(*) FROM routines WHERE id LIKE ?1 AND status = 'suggested'", params![like], |x| x.get(0))?;
    if open >= MAX_PROPOSED {
        anyhow::bail!("{open} cards wait for the owner already. Let them decide first.");
    }
    let (scope, matcher, action) = (serde_json::to_string(&r.scope)?, serde_json::to_string(&r.matcher)?, serde_json::to_string(&r.action)?);
    let same: Option<String> = conn.query_row("SELECT status FROM routines WHERE scope = ?1 AND match = ?2 AND action = ?3", params![scope, matcher, action], |x| x.get(0)).optional()?;
    match same.as_deref() {
        Some(DISMISSED) => anyhow::bail!("The owner said no to this card already."),
        Some(_) => anyhow::bail!("This card is on the map already."),
        None => {}
    }
    let id = format!("{CLAUDES}{}", uuid::Uuid::new_v4());
    conn.execute(
        "INSERT INTO routines(id, name, enabled, position, scope, match, action, trigger, ask_first, status, reason, created_at, updated_at)
         VALUES(?1, ?2, 0, (SELECT COALESCE(MAX(position), 0) + 1 FROM routines), ?3, ?4, ?5, ?6, 1, 'suggested', ?7, ?8, ?8)",
        params![id, r.name, scope, matcher, action, serde_json::to_string(&r.trigger)?, why, db::now()],
    )?;
    let mut r = get(conn, &id)?.ok_or_else(|| anyhow!("Routine not found after saving"))?;
    describe(&mut r, locs);
    Ok(r)
}

/// Create or change a routine. Everything is checked before it is stored,
/// so the planner never meets a routine it cannot compile.
pub fn save(conn: &Connection, locs: &[Location], input: &RoutineInput) -> Result<Routine> {
    let name = input.name.trim();
    if name.is_empty() {
        anyhow::bail!("Give the routine a name");
    }
    if !ACTIONS_BUILT.contains(&input.action.kind.as_str()) {
        anyhow::bail!("'{}' is not built yet; this version does keep, skip, prefer, cloud and erase", input.action.kind);
    }
    let mut scope = input.scope.clone();
    if let Some(id) = scope.location_id.as_deref().filter(|s| !s.is_empty()) {
        let l = locs.iter().find(|l| l.id == id).ok_or_else(|| anyhow!("That drive is no longer registered"))?;
        scope.location_kind = Some(l.kind.clone());
    } else {
        scope.location_id = None;
        let k = scope.location_kind.clone().unwrap_or_else(|| "any".into());
        if !matches!(k.as_str(), "any" | roles::DEVICE | roles::VAULT | roles::STAGING | roles::CLOUD) {
            anyhow::bail!("Unknown drive kind '{k}'");
        }
        scope.location_kind = Some(k);
    }
    scope.folder = scope.folder.trim().trim_matches(['/', '\\']).replace('\\', "/");
    let fk = scope.folder_kind.clone().unwrap_or_else(|| if scope.folder.is_empty() { "any".into() } else { "top".into() });
    if !matches!(fk.as_str(), "any" | "top" | "named" | "path") {
        anyhow::bail!("Unknown folder kind '{fk}'");
    }
    if fk != "any" && scope.folder.is_empty() {
        anyhow::bail!("Name the folder, or choose every folder");
    }
    scope.folder_kind = Some(fk);
    let mut action = input.action.clone();
    match action.kind.as_str() {
        "keep" | "prefer" => {
            let t = action.target.clone().unwrap_or_else(|| if action.target_location_id.is_some() { "named".into() } else { "assigned".into() });
            if t == "named" {
                let id = action.target_location_id.as_deref().filter(|s| !s.is_empty()).ok_or_else(|| anyhow!("Choose the vault"))?;
                if !locs.iter().any(|l| l.id == id && l.kind == roles::VAULT && !l.retired_vault) {
                    anyhow::bail!("That vault is no longer in service");
                }
            } else {
                action.target_location_id = None;
                if !matches!(t.as_str(), "assigned" | "free_space") {
                    anyhow::bail!("Unknown target '{t}'");
                }
            }
            action.target = Some(t);
        }
        "cloud" => {
            if !locs.iter().any(|l| l.kind == roles::CLOUD) {
                anyhow::bail!("Add the cloud folder first (+ next to Places)");
            }
            action.target = None;
            action.target_location_id = None;
        }
        "erase" => {
            let kind = scope.location_kind.as_deref().unwrap_or("any");
            if kind == roles::DEVICE || kind == "any" {
                anyhow::bail!("Erasing on a device comes with the Move action; point this routine at a vault, the staging drive or the cloud folder");
            }
            if action.after_days.is_some_and(|d| d < 0) {
                anyhow::bail!("Days cannot be negative");
            }
            action.target = None;
            action.target_location_id = None;
        }
        _ => {
            action.target = None;
            action.target_location_id = None;
        }
    }
    let trigger = input.trigger.clone().unwrap_or_else(|| Trigger { kind: "connected".into(), ..Default::default() });
    if !TRIGGERS.contains(&trigger.kind.as_str()) {
        anyhow::bail!("Unknown trigger '{}'", trigger.kind);
    }
    let trigger = if action.kind == "skip" { Trigger { kind: "connected".into(), ..Default::default() } } else { triggers::check(&trigger, &action.kind, scope.location_kind.as_deref().unwrap_or("any"))? };
    let matcher = normalize_match(&input.matcher)?;
    // An erase that may take the only copy always asks (design v6 §5).
    let safe = action.kind != "erase" || matches!(matcher.copies.as_deref(), Some("on_vault" | "two_vaults" | "staged_and_vault"));
    let ask_first = !safe || input.ask_first.unwrap_or(action.kind == "erase");
    // Compile once so a bad glob is refused here, not in the planner.
    let probe = Routine { scope: scope.clone(), matcher: matcher.clone(), action: action.clone(), ..Default::default() };
    Compiled::compile(probe)?;
    let ts = db::now();
    let id = input.id.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let existing = get(conn, &id)?;
    let position = match &existing {
        Some(r) => r.position,
        None => conn.query_row("SELECT COALESCE(MAX(position), 0) + 1 FROM routines", [], |r| r.get::<_, i64>(0))?,
    };
    let status = existing.as_ref().map(|r| r.status.clone()).filter(|s| s != SUGGESTED).unwrap_or_else(|| ACTIVE.into());
    conn.execute(
        "INSERT INTO routines(id, name, enabled, position, scope, match, action, trigger, ask_first, status, reason, created_at, updated_at)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, '', ?11, ?11)
         ON CONFLICT(id) DO UPDATE SET name = excluded.name, enabled = excluded.enabled, scope = excluded.scope, match = excluded.match,
            action = excluded.action, trigger = excluded.trigger, ask_first = excluded.ask_first, status = excluded.status, updated_at = excluded.updated_at",
        params![
            id,
            name,
            input.enabled as i64,
            position,
            serde_json::to_string(&scope)?,
            serde_json::to_string(&matcher)?,
            serde_json::to_string(&action)?,
            serde_json::to_string(&trigger)?,
            ask_first as i64,
            status,
            ts
        ],
    )?;
    if existing.as_ref().map_or(true, |e| e.trigger != trigger || e.ask_first != ask_first) {
        // The new moment counts from now, and what the old one released
        // waits again.
        let fired = (trigger.kind != "low_space").then(|| ts.clone());
        conn.execute("UPDATE routines SET last_fired = ?2 WHERE id = ?1", params![id, fired])?;
        if existing.is_some() {
            conn.execute("UPDATE actions SET status = 'pending', updated_at = ?2 WHERE routine_id = ?1 AND status IN ('approved', 'scheduled')", params![id, ts])?;
        }
    }
    let mut r = get(conn, &id)?.ok_or_else(|| anyhow!("Routine not found after saving"))?;
    describe(&mut r, locs);
    Ok(r)
}

fn normalize_match(m: &Match) -> Result<Match> {
    let mut out = m.clone();
    out.kinds = m.kinds.iter().map(|k| k.trim().to_lowercase()).filter(|k| !k.is_empty()).collect();
    for k in &out.kinds {
        if !library::FAMILIES.contains(&k.as_str()) {
            anyhow::bail!("Unknown kind '{k}'");
        }
    }
    out.extensions = m
        .extensions
        .iter()
        .flat_map(|e| e.split([' ', ',', ';']).map(|s| s.to_string()).collect::<Vec<_>>())
        .map(|e| e.trim().trim_start_matches('.').to_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    if let Some(k) = m.sorts.iter().find(|k| crate::tidy::sort(k).is_none()) {
        anyhow::bail!("Unknown subfolder '{k}'");
    }
    out.name = m.name.trim().to_string();
    if out.name.is_empty() {
        out.name_op = None;
    } else if let Some(op) = out.name_op.as_deref() {
        if !matches!(op, "starts" | "ends" | "contains" | "glob") {
            anyhow::bail!("Unknown name test '{op}'");
        }
    } else {
        out.name_op = Some("contains".into());
    }
    if let Some(c) = out.copies.as_deref() {
        if !matches!(c, "only_here" | "on_vault" | "two_vaults" | "staged_and_vault") {
            anyhow::bail!("Unknown copies test '{c}'");
        }
    }
    if let Some(c) = out.checksum.as_deref() {
        if !matches!(c, "verified" | "none") {
            anyhow::bail!("Unknown checksum test '{c}'");
        }
    }
    for d in [out.older_than_days, out.newer_than_days] {
        if d.is_some_and(|d| d < 0) {
            anyhow::bail!("Days cannot be negative");
        }
    }
    for d in [&out.modified_before, &out.modified_after] {
        if let Some(d) = d {
            parse_day(d).ok_or_else(|| anyhow!("'{d}' is not a date (use YYYY-MM-DD)"))?;
        }
    }
    out.excludes = m.excludes.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    Ok(out)
}

fn parse_day(s: &str) -> Option<i64> {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(t.timestamp());
    }
    chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|t| t.and_utc().timestamp())
}

pub fn delete(conn: &Connection, id: &str) -> Result<()> {
    if id.starts_with("builtin:") {
        set_status(conn, id, DISMISSED)?;
        conn.execute("DELETE FROM actions WHERE routine_id = ?1 AND status IN ('pending', 'scheduled', 'approved')", params![id])?;
        return Ok(());
    }
    conn.execute("DELETE FROM routines WHERE id = ?1", params![id])?;
    conn.execute("DELETE FROM actions WHERE routine_id = ?1 AND status IN ('pending', 'scheduled', 'approved')", params![id])?;
    Ok(())
}

pub fn set_status(conn: &Connection, id: &str, status: &str) -> Result<()> {
    if !matches!(status, SUGGESTED | ACTIVE | PAUSED | DISMISSED) {
        anyhow::bail!("Unknown routine status '{status}'");
    }
    let n = conn.execute("UPDATE routines SET status = ?2, enabled = ?3, updated_at = ?4 WHERE id = ?1", params![id, status, (status == ACTIVE) as i64, db::now()])?;
    if n == 0 {
        anyhow::bail!("Routine not found");
    }
    Ok(())
}

/// New list order: the ids given, first to last; any other keeps its place after them.
pub fn reorder(conn: &Connection, ids: &[String]) -> Result<()> {
    let ts = db::now();
    for (i, id) in ids.iter().enumerate() {
        conn.execute("UPDATE routines SET position = ?2, updated_at = ?3 WHERE id = ?1", params![id, i as i64 + 1, ts])?;
    }
    let mut rest = conn.prepare("SELECT id FROM routines ORDER BY position, created_at")?;
    let all: Vec<String> = rest.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    let mut pos = ids.len() as i64;
    for id in all.iter().filter(|a| !ids.contains(a)) {
        pos += 1;
        conn.execute("UPDATE routines SET position = ?2 WHERE id = ?1", params![id, pos])?;
    }
    Ok(())
}

pub fn touch_run(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("UPDATE routines SET last_run = ?2 WHERE id = ?1", params![id, db::now()])?;
    Ok(())
}

// ----------------------------------------------------------------- matching

/// What the matcher needs to know about one file.
pub struct FileFacts<'a> {
    pub location_id: &'a str,
    pub location_kind: &'a str,
    pub rel: &'a str,
    pub size: i64,
    pub mtime: i64,
    pub hash: Option<&'a str>,
}

impl FileFacts<'_> {
    fn name(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or(self.rel)
    }
}

/// A routine compiled for matching.
pub struct Compiled {
    pub routine: Routine,
    folder_lower: String,
    folder_glob: Option<GlobSet>,
    name_glob: Option<GlobSet>,
    name_lower: String,
    extensions: HashSet<String>,
    excluder: Option<crate::scan::Excluder>,
    before: Option<i64>,
    after: Option<i64>,
}

fn glob_set(pat: &str) -> Result<GlobSet> {
    let mut b = GlobSetBuilder::new();
    b.add(Glob::new(pat).map_err(|e| anyhow!("'{pat}' is not a pattern the app understands: {e}"))?);
    Ok(b.build()?)
}

impl Compiled {
    pub fn compile(routine: Routine) -> Result<Self> {
        let folder = routine.scope.folder.trim_matches('/').to_string();
        let folder_glob = if routine.scope.folder_kind.as_deref() == Some("named") && folder.contains(['*', '?', '[', '{']) {
            Some(glob_set(&folder.to_lowercase())?)
        } else {
            None
        };
        let m = &routine.matcher;
        let name_glob = if m.name_op.as_deref() == Some("glob") && !m.name.is_empty() { Some(glob_set(&m.name.to_lowercase())?) } else { None };
        let excluder = if m.excludes.is_empty() {
            None
        } else {
            Some(crate::scan::Excluder::new(&m.excludes).map_err(|e| anyhow!("Exclusion pattern not understood: {e}"))?)
        };
        let now = chrono::Utc::now().timestamp();
        let mut before: Option<i64> = m.older_than_days.map(|d| now - d * 86_400);
        let mut after: Option<i64> = m.newer_than_days.map(|d| now - d * 86_400);
        if let Some(t) = m.modified_before.as_deref().and_then(parse_day) {
            before = Some(before.map_or(t, |b| b.min(t)));
        }
        if let Some(t) = m.modified_after.as_deref().and_then(parse_day) {
            after = Some(after.map_or(t, |a| a.max(t)));
        }
        let name_lower = m.name.to_lowercase();
        let extensions: HashSet<String> = m.extensions.iter().cloned().collect();
        Ok(Self { folder_lower: folder.to_lowercase(), folder_glob, name_glob, name_lower, extensions, excluder, before, after, routine })
    }

    pub fn id(&self) -> &str {
        &self.routine.id
    }

    pub fn kind(&self) -> &str {
        &self.routine.action.kind
    }

    /// The Where clause.
    pub fn in_scope(&self, f: &FileFacts) -> bool {
        let s = &self.routine.scope;
        if let Some(id) = &s.location_id {
            if id != f.location_id {
                return false;
            }
        } else if let Some(k) = s.location_kind.as_deref() {
            if k != "any" && k != f.location_kind {
                return false;
            }
        }
        let rel = f.rel;
        let (dir, _) = rel.rsplit_once('/').unwrap_or(("", rel));
        match s.folder_kind.as_deref().unwrap_or("any") {
            "any" => true,
            "top" => {
                let first = rel.split('/').next().unwrap_or("");
                if !first.eq_ignore_ascii_case(&self.folder_lower) || !rel.contains('/') {
                    return false;
                }
                s.recursive || dir.eq_ignore_ascii_case(&self.folder_lower)
            }
            "path" => {
                let d = dir.to_lowercase();
                if s.recursive {
                    d == self.folder_lower || d.starts_with(&format!("{}/", self.folder_lower))
                } else {
                    d == self.folder_lower
                }
            }
            "named" => {
                let segs: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
                let hit = |seg: &str| match &self.folder_glob {
                    Some(g) => g.is_match(seg.to_lowercase()),
                    None => seg.eq_ignore_ascii_case(&self.folder_lower),
                };
                if s.recursive {
                    segs.iter().any(|p| hit(p))
                } else {
                    segs.last().is_some_and(|p| hit(p))
                }
            }
            _ => false,
        }
    }

    /// The Which clause without the catalog lookups.
    fn matches_static(&self, f: &FileFacts) -> bool {
        let m = &self.routine.matcher;
        let name = f.name();
        if !m.include_hidden && (name.starts_with('.') || name.starts_with("~$")) {
            return false;
        }
        if !m.kinds.is_empty() && !m.kinds.iter().any(|k| k == library::family(name)) {
            return false;
        }
        if !self.extensions.is_empty() {
            let ext = name.rsplit_once('.').map(|(_, e)| e.to_lowercase()).unwrap_or_default();
            if !self.extensions.contains(&ext) {
                return false;
            }
        }
        if !m.sorts.is_empty() && !crate::tidy::sort_of(f.rel, f.size).is_some_and(|k| m.sorts.iter().any(|s| s == k)) {
            return false;
        }
        if !self.name_lower.is_empty() {
            let n = name.to_lowercase();
            let ok = match m.name_op.as_deref().unwrap_or("contains") {
                "starts" => n.starts_with(&self.name_lower),
                "ends" => n.ends_with(&self.name_lower),
                "glob" => self.name_glob.as_ref().is_some_and(|g| g.is_match(&n)),
                _ => n.contains(&self.name_lower),
            };
            if !ok {
                return false;
            }
        }
        if m.min_bytes.is_some_and(|b| f.size < b) || m.max_bytes.is_some_and(|b| f.size > b) {
            return false;
        }
        if self.before.is_some_and(|t| f.mtime > t) || self.after.is_some_and(|t| f.mtime < t) {
            return false;
        }
        if let Some(x) = &self.excluder {
            // Folder names count too, as they do for the scanner.
            if f.rel.split('/').any(|seg| x.is_excluded(f.rel, seg)) {
                return false;
            }
        }
        if m.checksum.as_deref() == Some("none") && f.hash.is_some() {
            return false;
        }
        true
    }

    /// Where and Which together; the copies and checksum tests read the catalog.
    pub fn matches(&self, conn: &Connection, f: &FileFacts) -> bool {
        if !self.in_scope(f) || !self.matches_static(f) {
            return false;
        }
        let m = &self.routine.matcher;
        if m.copies.is_none() && m.checksum.as_deref() != Some("verified") {
            return true;
        }
        let others = vault_copies(conn, f).unwrap_or(0);
        let self_vault = f.location_kind == roles::VAULT;
        let ok_copies = match m.copies.as_deref() {
            Some("only_here") => others == 0 && !staged_elsewhere(conn, f).unwrap_or(false),
            Some("on_vault") => others >= 1,
            Some("two_vaults") => others + self_vault as i64 >= 2,
            Some("staged_and_vault") => others >= 1 && staged_elsewhere(conn, f).unwrap_or(false),
            _ => true,
        };
        if !ok_copies {
            return false;
        }
        if m.checksum.as_deref() == Some("verified") {
            return f.hash.is_some_and(|h| verified_copy(conn, f, h).unwrap_or(false));
        }
        true
    }

    /// When a scheduled erase of a file falls due.
    pub fn due_at(&self, mtime: i64) -> Option<String> {
        let d = self.routine.action.after_days?;
        let t = chrono::DateTime::from_timestamp(mtime + d * 86_400, 0)?;
        Some(t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    }

    /// The SQL narrowing for a scan of the catalog: the drive and, for a
    /// top-level or full-path folder, the path prefix.
    pub(crate) fn scope_sql(&self) -> (String, Vec<String>) {
        let s = &self.routine.scope;
        let mut sql = String::new();
        let mut args = Vec::new();
        if let Some(id) = &s.location_id {
            sql.push_str(" AND f.location_id = ?");
            args.push(id.clone());
        } else if let Some(k) = s.location_kind.as_deref().filter(|k| *k != "any") {
            sql.push_str(" AND l.kind = ?");
            args.push(k.to_string());
        }
        if matches!(s.folder_kind.as_deref(), Some("top") | Some("path")) && !s.folder.is_empty() {
            sql.push_str(" AND f.rel_path LIKE ? ESCAPE '\\'");
            args.push(format!("{}/%", s.folder.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")));
        }
        (sql, args)
    }

    /// Every catalog file the routine matches, up to `cap`, in catalog order.
    pub fn candidates(&self, conn: &Connection, cap: usize) -> Result<Vec<(String, String, String, i64, i64)>> {
        let (extra, args) = self.scope_sql();
        let mut st = conn.prepare(&format!(
            "SELECT f.location_id, l.kind, f.rel_path, f.size, f.mtime, f.hash FROM files f JOIN locations l ON l.id = f.location_id
             WHERE l.kind IN ('device', 'vault', 'staging', 'cloud') AND l.retired_vault = 0{extra} ORDER BY f.rel_path"
        ))?;
        let rows = st.query_map(rusqlite::params_from_iter(args.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, Option<String>>(5)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (loc, kind, rel, size, mtime, hash) = row?;
            let f = FileFacts { location_id: &loc, location_kind: &kind, rel: &rel, size, mtime, hash: hash.as_deref() };
            if self.matches(conn, &f) {
                out.push((loc, kind, rel, size, mtime));
                if out.len() >= cap {
                    break;
                }
            }
        }
        Ok(out)
    }
}

/// Vaults other than the file's own drive holding the same path and size.
pub fn vault_copies(conn: &Connection, f: &FileFacts) -> Result<i64> {
    let mut st = conn.prepare_cached(
        "SELECT COUNT(DISTINCT f.location_id) FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' AND l.retired_vault = 0 AND f.rel_path = ?1 AND f.size = ?2 AND f.location_id <> ?3",
    )?;
    Ok(st.query_row(params![f.rel, f.size, f.location_id], |r| r.get(0))?)
}

fn staged_elsewhere(conn: &Connection, f: &FileFacts) -> Result<bool> {
    let mut st = conn.prepare_cached(
        "SELECT 1 FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'staging' AND f.rel_path = ?1 AND f.size = ?2 AND f.location_id <> ?3 LIMIT 1",
    )?;
    Ok(st.query_row(params![f.rel, f.size, f.location_id], |_| Ok(())).optional()?.is_some())
}

fn verified_copy(conn: &Connection, f: &FileFacts, hash: &str) -> Result<bool> {
    let mut st = conn.prepare_cached(
        "SELECT 1 FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' AND l.retired_vault = 0 AND f.hash = ?1 AND f.location_id <> ?2 LIMIT 1",
    )?;
    Ok(st.query_row(params![hash, f.location_id], |_| Ok(())).optional()?.is_some())
}

/// The vault (other than the file's drive) whose copy justifies an erase:
/// same path and size, the most recently changed first.
pub fn keeper_for(conn: &Connection, f: &FileFacts) -> Result<Option<String>> {
    let mut st = conn.prepare_cached(
        "SELECT f.location_id FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' AND l.retired_vault = 0 AND f.rel_path = ?1 AND f.size = ?2 AND f.location_id <> ?3
         ORDER BY f.mtime DESC LIMIT 1",
    )?;
    Ok(st.query_row(params![f.rel, f.size, f.location_id], |r| r.get(0)).optional()?)
}

// ------------------------------------------------------------------- router

/// The ordered list the planner consults.
pub struct Router {
    pub routines: Vec<Compiled>,
}

impl Router {
    /// Enabled, active routines in list order (the built-in one seeded
    /// first when a cloud folder exists).
    pub fn load(conn: &Connection) -> Result<Router> {
        ensure_defaults(conn)?;
        let mut routines = Vec::new();
        for r in list_raw(conn)? {
            if !r.enabled || r.status != ACTIVE {
                continue;
            }
            match Compiled::compile(r) {
                Ok(c) => routines.push(c),
                Err(e) => eprintln!("routine skipped: {e}"),
            }
        }
        Ok(Router { routines })
    }

    fn first(&self, conn: &Connection, kind: &str, f: &FileFacts) -> Option<&Compiled> {
        self.routines.iter().find(|c| c.kind() == kind && c.matches(conn, f))
    }

    /// A Skip wins over everything else.
    pub fn skips(&self, conn: &Connection, f: &FileFacts) -> bool {
        self.first(conn, "skip", f).is_some()
    }

    /// The first Keep that names a vault for this file.
    pub fn keep(&self, conn: &Connection, f: &FileFacts) -> Option<&Compiled> {
        self.first(conn, "keep", f)
    }

    pub fn prefer(&self, conn: &Connection, f: &FileFacts) -> Option<&Compiled> {
        self.first(conn, "prefer", f)
    }

    pub fn of_kind(&self, kind: &str) -> impl Iterator<Item = &Compiled> {
        self.routines.iter().filter(move |c| c.kind() == kind)
    }

}

// ------------------------------------------------------------------ preview

/// What a routine would match on the last scans (design v6 §4), before it
/// is saved: the counts, the files without another copy, and the heaviest
/// `limit` matches.
pub fn preview(conn: &Connection, locs: &[Location], input: &RoutineInput, limit: usize) -> Result<RoutinePreview> {
    let mut warnings = Vec::new();
    // Validate as save would, without storing.
    let probe = RoutineInput { id: Some("preview".into()), ..input.clone() };
    let checked = dry_save(locs, &probe);
    let routine = match checked {
        Ok(r) => r,
        Err(e) => {
            return Ok(RoutinePreview { warnings: vec![e.to_string()], ..Default::default() });
        }
    };
    let sentence = {
        let mut r = routine.clone();
        describe(&mut r, locs);
        r.sentence
    };
    let c = Compiled::compile(routine)?;
    let (extra, args) = c.scope_sql();
    let mut st = conn.prepare(&format!(
        "SELECT f.location_id, l.kind, l.name, f.rel_path, f.size, f.mtime, f.hash FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind IN ('device', 'vault', 'staging', 'cloud') AND l.retired_vault = 0{extra}"
    ))?;
    let rows = st.query_map(rusqlite::params_from_iter(args.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?, r.get::<_, Option<String>>(6)?))
    })?;
    let mut out = RoutinePreview { sentence, ..Default::default() };
    let mut sample: Vec<RoutineMatch> = Vec::new();
    let erases = c.kind() == "erase";
    for row in rows {
        let (loc, kind, name, rel, size, mtime, hash) = row?;
        let f = FileFacts { location_id: &loc, location_kind: &kind, rel: &rel, size, mtime, hash: hash.as_deref() };
        if !c.matches(conn, &f) {
            continue;
        }
        out.files += 1;
        out.bytes += size;
        let copies = vault_copies(conn, &f).unwrap_or(0);
        if copies == 0 {
            out.no_other_copy += 1;
        }
        // Keep the heaviest `limit`: insert sorted, drop the lightest.
        if sample.len() < limit || sample.last().is_some_and(|l| l.size < size) {
            let m = RoutineMatch { location_id: loc, location_name: name, rel_path: rel, size, mtime, vault_copies: copies, due_at: if erases { c.due_at(mtime) } else { None } };
            let at = sample.partition_point(|x| x.size >= size);
            sample.insert(at, m);
            if sample.len() > limit {
                sample.pop();
            }
        }
    }
    if erases && out.no_other_copy > 0 && c.routine.matcher.copies.as_deref() != Some("on_vault") {
        warnings.push(if out.no_other_copy == 1 {
            "1 file has no copy on any vault; erasing it loses it (the trash keeps it for the retention window)".to_string()
        } else {
            format!("{} files have no copy on any vault; erasing them loses them (the trash keeps them for the retention window)", out.no_other_copy)
        });
    }
    if erases && out.files as usize > ERASE_CAP {
        warnings.push(format!("More than {ERASE_CAP} matches; each plan schedules the first {ERASE_CAP}, the rest follow"));
    }
    if c.kind() == "keep" && matches!(c.routine.scope.location_kind.as_deref(), Some(roles::VAULT) | Some(roles::STAGING) | Some(roles::CLOUD)) && c.routine.scope.location_id.is_none() {
        warnings.push("Keep routes files from devices; for files already on a vault it changes nothing".into());
    }
    out.sample = sample;
    out.warnings = warnings;
    Ok(out)
}

/// `save` without the database: the normalized routine or the first problem.
fn dry_save(locs: &[Location], input: &RoutineInput) -> Result<Routine> {
    let mem = Connection::open_in_memory()?;
    mem.execute_batch(
        "CREATE TABLE routines (id TEXT PRIMARY KEY, name TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, position INTEGER NOT NULL DEFAULT 0,
         scope TEXT NOT NULL DEFAULT '{}', match TEXT NOT NULL DEFAULT '{}', action TEXT NOT NULL DEFAULT '{}', trigger TEXT NOT NULL DEFAULT '{}',
         ask_first INTEGER NOT NULL DEFAULT 1, status TEXT NOT NULL DEFAULT 'active', reason TEXT NOT NULL DEFAULT '', last_run TEXT,
         created_at TEXT NOT NULL, updated_at TEXT NOT NULL, last_fired TEXT)",
    )?;
    save(&mem, locs, input)
}

// ---------------------------------------------------------------- templates

/// Starter routines (design v6 §6) for the actions built so far. Targets
/// and devices are left for the owner to pick where the catalog has more
/// than one candidate.
pub fn templates(locs: &[Location]) -> Vec<RoutineTemplate> {
    let devices: Vec<&Location> = locs.iter().filter(|l| l.kind == roles::DEVICE).collect();
    let vaults: Vec<&Location> = locs.iter().filter(|l| l.kind == roles::VAULT && !l.retired_vault).collect();
    let one_device = (devices.len() == 1).then(|| devices[0].id.clone());
    let biggest = vaults.iter().max_by_key(|v| v.total_bytes.unwrap_or(0)).map(|v| v.id.clone());
    let connected = Trigger { kind: "connected".into(), ..Default::default() };
    let t = |key: &str, name: &str, why: &str, input: RoutineInput| RoutineTemplate { key: key.into(), name: name.into(), why: why.into(), input };
    vec![
        t(
            "phone-photos",
            "Phone photos to the vault",
            "Camera folders are the files that exist nowhere else.",
            RoutineInput {
                name: "Phone photos to the vault".into(),
                scope: Scope { location_id: one_device.clone(), location_kind: Some(roles::DEVICE.into()), folder_kind: Some("named".into()), folder: "DCIM".into(), recursive: true },
                matcher: Match { kinds: vec!["photos".into(), "video".into()], ..Default::default() },
                action: RoutineAction { kind: "keep".into(), target: Some("assigned".into()), ..Default::default() },
                trigger: Some(connected.clone()),
                ask_first: Some(false),
                ..Default::default()
            },
        ),
        t(
            "skip-noise",
            "Skip the noise",
            "Screenshots, caches and build folders are never worth a vault.",
            RoutineInput {
                name: "Skip the noise".into(),
                scope: Scope { location_kind: Some("any".into()), folder_kind: Some("named".into()), folder: "Screenshots".into(), recursive: true, ..Default::default() },
                matcher: Match { excludes: vec![], ..Default::default() },
                action: RoutineAction { kind: "skip".into(), ..Default::default() },
                trigger: Some(connected.clone()),
                ask_first: Some(false),
                ..Default::default()
            },
        ),
        t(
            "skip-caches",
            "Skip caches and build folders",
            "node_modules, .cache and .thumbnails rebuild themselves.",
            RoutineInput {
                name: "Skip caches and build folders".into(),
                scope: Scope { location_kind: Some("any".into()), folder_kind: Some("named".into()), folder: "{node_modules,.cache,.thumbnails,__pycache__}".into(), recursive: true, ..Default::default() },
                action: RoutineAction { kind: "skip".into(), ..Default::default() },
                trigger: Some(connected.clone()),
                ask_first: Some(false),
                ..Default::default()
            },
        ),
        t(
            "screenshots-expire",
            "Old screenshots clean themselves",
            "A screenshot older than three months has done its job.",
            RoutineInput {
                name: "Old screenshots clean themselves".into(),
                scope: Scope { location_kind: Some(roles::VAULT.into()), folder_kind: Some("named".into()), folder: "Screenshots".into(), recursive: true, ..Default::default() },
                matcher: Match { kinds: vec!["photos".into()], ..Default::default() },
                action: RoutineAction { kind: "erase".into(), after_days: Some(90), ..Default::default() },
                trigger: Some(connected.clone()),
                ask_first: Some(true),
                ..Default::default()
            },
        ),
        t(
            "staging-leftovers",
            "Staged copies that are safe on a vault",
            "Anything on the staging drive that a vault already holds, untouched for a month, can go.",
            RoutineInput {
                name: "Staged copies that are safe on a vault".into(),
                scope: Scope { location_kind: Some(roles::STAGING.into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
                matcher: Match { copies: Some("on_vault".into()), older_than_days: Some(30), ..Default::default() },
                action: RoutineAction { kind: "erase".into(), ..Default::default() },
                trigger: Some(connected.clone()),
                ask_first: Some(true),
                ..Default::default()
            },
        ),
        t(
            "documents-cloud",
            "Pictures of the family also in the cloud",
            "Documents already get a cloud copy; add the folder you would miss most.",
            RoutineInput {
                name: "Family pictures also in the cloud".into(),
                scope: Scope { location_kind: Some(roles::VAULT.into()), folder_kind: Some("path".into()), folder: "Pictures/Family".into(), recursive: true, ..Default::default() },
                action: RoutineAction { kind: "cloud".into(), ..Default::default() },
                trigger: Some(connected.clone()),
                ask_first: Some(false),
                ..Default::default()
            },
        ),
        t(
            "big-files",
            "Big files to the big drive",
            "Video and disk images fill a small vault in a month.",
            RoutineInput {
                name: "Big files to the big drive".into(),
                scope: Scope { location_kind: Some(roles::DEVICE.into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
                matcher: Match { min_bytes: Some(1_000_000_000), ..Default::default() },
                action: RoutineAction { kind: "prefer".into(), target: Some(if biggest.is_some() { "named" } else { "free_space" }.into()), target_location_id: biggest, ..Default::default() },
                trigger: Some(connected),
                ask_first: Some(false),
                ..Default::default()
            },
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn loc(id: &str, kind: &str) -> Location {
        Location { id: id.into(), name: id.to_uppercase(), kind: kind.into(), root_path: format!("X:\\{id}"), free_bytes: Some(100), total_bytes: Some(1000), online: true, created_at: db::now(), ..Default::default() }
    }

    fn fresh(tag: &str) -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("vault-backup-routines-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        (Db::open(&dir).unwrap(), dir)
    }

    fn facts<'a>(loc: &'a str, kind: &'a str, rel: &'a str, size: i64, mtime: i64) -> FileFacts<'a> {
        FileFacts { location_id: loc, location_kind: kind, rel, size, mtime, hash: None }
    }

    fn input(name: &str, scope: Scope, matcher: Match, action: RoutineAction) -> RoutineInput {
        RoutineInput { name: name.into(), scope, matcher, action, ..Default::default() }
    }

    #[test]
    fn scope_matches_top_named_and_path_folders() {
        let now = chrono::Utc::now().timestamp();
        let named = Compiled::compile(Routine {
            scope: Scope { location_kind: Some("any".into()), folder_kind: Some("named".into()), folder: "Screenshots".into(), recursive: true, ..Default::default() },
            action: RoutineAction { kind: "skip".into(), ..Default::default() },
            ..Default::default()
        })
        .unwrap();
        assert!(named.in_scope(&facts("ph", "device", "Pictures/Screenshots/a.png", 1, now)));
        assert!(named.in_scope(&facts("ph", "device", "Pictures/2026/screenshots/deep/a.png", 1, now)), "any depth, any case");
        assert!(!named.in_scope(&facts("ph", "device", "Pictures/Screenshots.png", 1, now)), "a file is not a folder");
        assert!(!named.in_scope(&facts("ph", "device", "Pictures/Other/a.png", 1, now)));

        let flat = Compiled::compile(Routine {
            scope: Scope { location_kind: Some("any".into()), folder_kind: Some("named".into()), folder: "Screenshots".into(), recursive: false, ..Default::default() },
            action: RoutineAction { kind: "skip".into(), ..Default::default() },
            ..Default::default()
        })
        .unwrap();
        assert!(flat.in_scope(&facts("ph", "device", "Pictures/Screenshots/a.png", 1, now)));
        assert!(!flat.in_scope(&facts("ph", "device", "Pictures/Screenshots/deep/a.png", 1, now)), "that folder only");

        let glob = Compiled::compile(Routine {
            scope: Scope { location_kind: Some("any".into()), folder_kind: Some("named".into()), folder: "*.photoslibrary".into(), recursive: true, ..Default::default() },
            action: RoutineAction { kind: "skip".into(), ..Default::default() },
            ..Default::default()
        })
        .unwrap();
        assert!(glob.in_scope(&facts("ph", "device", "Pictures/Family.photoslibrary/Masters/x.jpg", 1, now)));

        let top = Compiled::compile(Routine {
            scope: Scope { location_id: Some("ph".into()), location_kind: Some("device".into()), folder_kind: Some("top".into()), folder: "Pictures".into(), recursive: true, ..Default::default() },
            action: RoutineAction { kind: "keep".into(), ..Default::default() },
            ..Default::default()
        })
        .unwrap();
        assert!(top.in_scope(&facts("ph", "device", "pictures/x/y.jpg", 1, now)));
        assert!(!top.in_scope(&facts("usb", "device", "Pictures/x/y.jpg", 1, now)), "another drive");
        assert!(!top.in_scope(&facts("ph", "device", "Pictures", 1, now)), "the folder itself is no file under it");

        let path = Compiled::compile(Routine {
            scope: Scope { location_kind: Some("vault".into()), folder_kind: Some("path".into()), folder: "Pictures/Family".into(), recursive: true, ..Default::default() },
            action: RoutineAction { kind: "cloud".into(), ..Default::default() },
            ..Default::default()
        })
        .unwrap();
        assert!(path.in_scope(&facts("va", "vault", "Pictures/Family/2020/a.jpg", 1, now)));
        assert!(!path.in_scope(&facts("va", "vault", "Pictures/Familyx/a.jpg", 1, now)));
        assert!(!path.in_scope(&facts("ph", "device", "Pictures/Family/a.jpg", 1, now)), "vaults only");
    }

    #[test]
    fn which_clause_filters_kind_name_size_age_and_exclusions() {
        let (dbh, dir) = fresh("which");
        let c = dbh.conn().unwrap();
        let now = chrono::Utc::now().timestamp();
        let day = 86_400;
        let r = Compiled::compile(Routine {
            scope: Scope { location_kind: Some("any".into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
            matcher: normalize_match(&Match {
                kinds: vec!["photos".into()],
                name_op: Some("starts".into()),
                name: "IMG_".into(),
                min_bytes: Some(100),
                older_than_days: Some(30),
                excludes: vec!["*.tmp.jpg".into(), "Keep".into()],
                ..Default::default()
            })
            .unwrap(),
            action: RoutineAction { kind: "skip".into(), ..Default::default() },
            ..Default::default()
        })
        .unwrap();
        let old = now - 40 * day;
        assert!(r.matches(&c, &facts("ph", "device", "DCIM/IMG_1.jpg", 200, old)));
        assert!(r.matches(&c, &facts("ph", "device", "DCIM/img_2.HEIC", 200, old)), "case does not matter");
        assert!(!r.matches(&c, &facts("ph", "device", "DCIM/IMG_3.mp4", 200, old)), "video is not photos");
        assert!(!r.matches(&c, &facts("ph", "device", "DCIM/VID_1.jpg", 200, old)), "name");
        assert!(!r.matches(&c, &facts("ph", "device", "DCIM/IMG_4.jpg", 50, old)), "too small");
        assert!(!r.matches(&c, &facts("ph", "device", "DCIM/IMG_5.jpg", 200, now - day)), "too recent");
        assert!(!r.matches(&c, &facts("ph", "device", "DCIM/IMG_6.tmp.jpg", 200, old)), "excluded glob");
        assert!(!r.matches(&c, &facts("ph", "device", "DCIM/Keep/IMG_7.jpg", 200, old)), "excluded folder name");
        assert!(!r.matches(&c, &facts("ph", "device", "DCIM/.IMG_8.jpg", 200, old)), "hidden by default");

        let ext = Compiled::compile(Routine {
            scope: Scope { location_kind: Some("any".into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
            matcher: normalize_match(&Match { extensions: vec!["CR2, dng .nef".into()], ..Default::default() }).unwrap(),
            action: RoutineAction { kind: "skip".into(), ..Default::default() },
            ..Default::default()
        })
        .unwrap();
        assert!(ext.matches(&c, &facts("ph", "device", "a/b.cr2", 1, now)));
        assert!(ext.matches(&c, &facts("ph", "device", "a/b.NEF", 1, now)));
        assert!(!ext.matches(&c, &facts("ph", "device", "a/b.jpg", 1, now)));
        drop(c);
        drop(dbh);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn copies_tests_read_the_catalog() {
        let (dbh, dir) = fresh("copies");
        let c = dbh.conn().unwrap();
        for l in [loc("ph", "device"), loc("st", "staging"), loc("va", "vault"), loc("vb", "vault")] {
            db::insert_location(&c, &l).unwrap();
        }
        let t = 1_700_000_000;
        db::upsert_file(&c, "ph", "Pictures/a.jpg", 10, t, None, "s").unwrap();
        db::upsert_file(&c, "va", "Pictures/a.jpg", 10, t, None, "s").unwrap();
        db::upsert_file(&c, "vb", "Pictures/a.jpg", 10, t, None, "s").unwrap();
        db::upsert_file(&c, "ph", "Pictures/b.jpg", 11, t, None, "s").unwrap();
        db::upsert_file(&c, "st", "Pictures/b.jpg", 11, t, None, "s").unwrap();
        db::upsert_file(&c, "ph", "Pictures/c.jpg", 12, t, None, "s").unwrap();
        db::upsert_file(&c, "va", "Pictures/c.jpg", 12, t, None, "s").unwrap();
        db::upsert_file(&c, "ph", "Pictures/d.jpg", 13, t, None, "s").unwrap();
        let with = |copies: &str| {
            Compiled::compile(Routine {
                scope: Scope { location_kind: Some("any".into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() },
                matcher: Match { copies: Some(copies.into()), ..Default::default() },
                action: RoutineAction { kind: "skip".into(), ..Default::default() },
                ..Default::default()
            })
            .unwrap()
        };
        let a = facts("ph", "device", "Pictures/a.jpg", 10, t);
        let b = facts("ph", "device", "Pictures/b.jpg", 11, t);
        let c_ = facts("ph", "device", "Pictures/c.jpg", 12, t);
        let d = facts("ph", "device", "Pictures/d.jpg", 13, t);
        let on_va = facts("va", "vault", "Pictures/a.jpg", 10, t);
        let on_vc = facts("va", "vault", "Pictures/c.jpg", 12, t);
        assert!(with("only_here").matches(&c, &d));
        assert!(!with("only_here").matches(&c, &a));
        assert!(!with("only_here").matches(&c, &b), "staged counts as a copy");
        assert!(with("on_vault").matches(&c, &a) && with("on_vault").matches(&c, &c_) && !with("on_vault").matches(&c, &d));
        assert!(with("on_vault").matches(&c, &on_va), "for a vault file: another vault");
        assert!(!with("on_vault").matches(&c, &on_vc), "the only vault copy is not 'on a vault' elsewhere");
        assert!(with("two_vaults").matches(&c, &a) && with("two_vaults").matches(&c, &on_va) && !with("two_vaults").matches(&c, &c_));
        assert!(!with("staged_and_vault").matches(&c, &b), "staged but on no vault");
        drop(c);
        drop(dbh);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn save_checks_everything_and_the_router_orders_skip_first() {
        let (dbh, dir) = fresh("save");
        let c = dbh.conn().unwrap();
        let locs = vec![loc("ph", "device"), loc("va", "vault"), loc("vb", "vault"), loc("cl", "cloud")];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let any = || Scope { location_kind: Some("any".into()), folder_kind: Some("any".into()), recursive: true, ..Default::default() };
        assert!(save(&c, &locs, &input("", any(), Match::default(), RoutineAction { kind: "skip".into(), ..Default::default() })).is_err(), "a name is needed");
        assert!(save(&c, &locs, &input("x", any(), Match::default(), RoutineAction { kind: "move".into(), ..Default::default() })).is_err(), "not built yet");
        assert!(save(&c, &locs, &input("x", any(), Match::default(), RoutineAction { kind: "keep".into(), target: Some("named".into()), target_location_id: Some("nope".into()), ..Default::default() })).is_err(), "unknown vault");
        assert!(save(&c, &locs, &input("x", any(), Match::default(), RoutineAction { kind: "erase".into(), ..Default::default() })).is_err(), "erase needs a vault/staging/cloud scope");
        assert!(save(&c, &locs, &input("x", any(), Match { excludes: vec!["[".into()], ..Default::default() }, RoutineAction { kind: "skip".into(), ..Default::default() })).is_err(), "bad glob");
        assert!(save(&c, &locs, &input("x", Scope { folder_kind: Some("named".into()), folder: "".into(), ..any() }, Match::default(), RoutineAction { kind: "skip".into(), ..Default::default() })).is_err(), "named needs a name");

        let keep = save(&c, &locs, &input("Pictures to VA", Scope { location_id: Some("ph".into()), folder_kind: Some("top".into()), folder: "Pictures".into(), recursive: true, ..Default::default() }, Match::default(), RoutineAction { kind: "keep".into(), target_location_id: Some("va".into()), ..Default::default() })).unwrap();
        assert_eq!(keep.action.target.as_deref(), Some("named"));
        assert_eq!(keep.scope.location_kind.as_deref(), Some("device"), "kind follows the drive");
        assert!(!keep.ask_first, "keep runs without asking by default");
        assert_eq!(keep.trigger.kind, "connected");
        assert_eq!(keep.scope_name, "PH");
        assert_eq!(keep.target_name.as_deref(), Some("VA"));
        assert!(keep.sentence.starts_with("Keep everything in Pictures on PH on VA, when connected, without asking."), "{}", keep.sentence);
        let skip = save(&c, &locs, &input("Skip screenshots", Scope { folder_kind: Some("named".into()), folder: "Screenshots".into(), ..any() }, Match::default(), RoutineAction { kind: "skip".into(), ..Default::default() })).unwrap();
        let erase = save(&c, &locs, &input("Old screenshots", Scope { location_kind: Some("vault".into()), folder_kind: Some("named".into()), folder: "Screenshots".into(), recursive: true, ..Default::default() }, Match { older_than_days: Some(90), ..Default::default() }, RoutineAction { kind: "erase".into(), after_days: Some(7), ..Default::default() })).unwrap();
        assert!(erase.ask_first, "erase asks first by default");
        assert!(erase.sentence.contains("a week after the last change") && erase.sentence.contains("older than 3 months"), "{}", erase.sentence);
        assert_eq!(list(&c, &locs).unwrap().iter().map(|r| r.position).collect::<Vec<_>>(), vec![1, 2, 3]);

        // Editing keeps the position; reorder moves the skip first.
        let again = save(&c, &locs, &RoutineInput { id: Some(keep.id.clone()), name: "Pictures to VB".into(), scope: keep.scope.clone(), matcher: keep.matcher.clone(), action: RoutineAction { kind: "keep".into(), target_location_id: Some("vb".into()), ..Default::default() }, ..Default::default() }).unwrap();
        assert_eq!((again.position, again.target_name.as_deref()), (1, Some("VB")));
        reorder(&c, &[skip.id.clone()]).unwrap();
        let ids: Vec<String> = list_raw(&c).unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![skip.id.clone(), keep.id.clone(), erase.id.clone()]);

        // The router: the skip wins wherever it sits; a paused routine is out.
        let now = chrono::Utc::now().timestamp();
        let router = Router::load(&c).unwrap();
        // Three of this test's, plus the built-in cloud routine a cloud folder brings.
        assert_eq!(router.routines.iter().filter(|r| !r.id().starts_with("builtin:")).count(), 3);
        assert!(router.skips(&c, &facts("ph", "device", "Pictures/Screenshots/a.png", 1, now)));
        assert!(!router.skips(&c, &facts("ph", "device", "Pictures/a.png", 1, now)));
        assert_eq!(router.keep(&c, &facts("ph", "device", "Pictures/a.png", 1, now)).map(|k| k.routine.action.target_location_id.clone()).flatten().as_deref(), Some("vb"));
        assert_eq!(router.routines.iter().filter(|r| !r.routine.ask_first && !r.id().starts_with("builtin:")).map(|r| r.id().to_string()).collect::<Vec<_>>(), vec![skip.id.clone(), keep.id.clone()], "erase asks first");
        set_status(&c, &keep.id, PAUSED).unwrap();
        let router = Router::load(&c).unwrap();
        assert!(router.keep(&c, &facts("ph", "device", "Pictures/a.png", 1, now)).is_none());

        delete(&c, &erase.id).unwrap();
        assert_eq!(list_raw(&c).unwrap().iter().filter(|r| !r.id.starts_with("builtin:")).count(), 2);
        drop(c);
        drop(dbh);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn preview_counts_sorts_by_size_and_warns_about_lone_copies() {
        let (dbh, dir) = fresh("preview");
        let c = dbh.conn().unwrap();
        let locs = vec![loc("va", "vault"), loc("vb", "vault")];
        for l in &locs {
            db::insert_location(&c, l).unwrap();
        }
        let now = chrono::Utc::now().timestamp();
        let old = now - 200 * 86_400;
        db::upsert_file(&c, "va", "Pictures/Screenshots/a.png", 10, old, None, "s").unwrap();
        db::upsert_file(&c, "va", "Pictures/Screenshots/b.png", 30, old, None, "s").unwrap();
        db::upsert_file(&c, "vb", "Pictures/Screenshots/b.png", 30, old, None, "s").unwrap();
        db::upsert_file(&c, "va", "Pictures/Screenshots/new.png", 20, now, None, "s").unwrap();
        db::upsert_file(&c, "va", "Pictures/holiday.jpg", 99, old, None, "s").unwrap();
        let p = preview(
            &c,
            &locs,
            &input(
                "Old screenshots",
                Scope { location_kind: Some("vault".into()), folder_kind: Some("named".into()), folder: "Screenshots".into(), recursive: true, ..Default::default() },
                Match { older_than_days: Some(90), ..Default::default() },
                RoutineAction { kind: "erase".into(), after_days: Some(100), ..Default::default() },
            ),
            10,
        )
        .unwrap();
        assert_eq!((p.files, p.bytes, p.no_other_copy), (3, 70, 1), "{p:?}");
        assert_eq!(p.sample.iter().map(|m| m.size).collect::<Vec<_>>(), vec![30, 30, 10], "heaviest first");
        assert!(p.sample[0].due_at.is_some(), "due 100 days after the change");
        assert!(p.warnings.iter().any(|w| w.starts_with("1 file has no copy")), "{:?}", p.warnings);
        assert!(p.sentence.starts_with("Erase everything in any folder called Screenshots on any vault"), "{}", p.sentence);
        assert_eq!(list_raw(&c).unwrap().len(), 0, "a preview stores nothing");
        let bad = preview(&c, &locs, &input("x", Scope::default(), Match::default(), RoutineAction { kind: "erase".into(), ..Default::default() }), 10).unwrap();
        assert!(!bad.warnings.is_empty() && bad.files == 0);
        drop(c);
        drop(dbh);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn templates_compile_as_given() {
        let locs = vec![loc("ph", "device"), loc("va", "vault"), loc("cl", "cloud")];
        for t in templates(&locs) {
            let r = dry_save(&locs, &t.input).unwrap_or_else(|e| panic!("{}: {e}", t.key));
            assert!(!r.sentence.is_empty() || r.name == t.input.name);
        }
    }
}
