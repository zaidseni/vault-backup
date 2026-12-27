//! SQLite catalog: locations, scanned files, backup jobs and run history.

use crate::models::*;
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use rusqlite::{params, Connection, OptionalExtension, Row};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS locations (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    root_path TEXT NOT NULL,
    volume_label TEXT,
    total_bytes INTEGER,
    free_bytes INTEGER,
    last_seen TEXT,
    created_at TEXT NOT NULL,
    retired_vault INTEGER NOT NULL DEFAULT 0,
    has_marker INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS role_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    location_id TEXT NOT NULL,
    old_kind TEXT NOT NULL,
    new_kind TEXT NOT NULL,
    changed_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS scans (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    location_id TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    files INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0,
    deep INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    error TEXT
);
CREATE TABLE IF NOT EXISTS smart_readings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    location_id TEXT NOT NULL,
    at TEXT NOT NULL,
    temperature_c INTEGER,
    reallocated INTEGER,
    pending INTEGER,
    offline_uncorrectable INTEGER,
    uncorrectable INTEGER,
    command_timeouts INTEGER,
    power_on_hours INTEGER,
    wear_percent INTEGER,
    passed INTEGER
);
CREATE TABLE IF NOT EXISTS changes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id INTEGER,
    location_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    rel_path TEXT NOT NULL COLLATE NOCASE,
    source_location_id TEXT NOT NULL DEFAULT '',
    source_rel TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0,
    reason TEXT NOT NULL DEFAULT '',
    at TEXT NOT NULL,
    trash_stamp TEXT,
    note TEXT,
    undone_at TEXT,
    undo_note TEXT
);
CREATE INDEX IF NOT EXISTS changes_session ON changes(session_id);
CREATE INDEX IF NOT EXISTS changes_location ON changes(location_id, id);
CREATE TABLE IF NOT EXISTS mismatches (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    location_id TEXT NOT NULL,
    rel_path TEXT NOT NULL COLLATE NOCASE,
    found_at TEXT NOT NULL,
    expected TEXT NOT NULL,
    actual TEXT NOT NULL,
    UNIQUE(location_id, rel_path)
);
-- Files whose names differ only in capitals (twins.rs). `files` compares paths
-- without case and has no record for them; here the capitals count.
CREATE TABLE IF NOT EXISTS twins (
    location_id TEXT NOT NULL,
    rel_path TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    PRIMARY KEY(location_id, rel_path)
);
-- What a scan found missing when it stopped because of it (gone.rs), as JSON.
CREATE TABLE IF NOT EXISTS gone_reports (
    location_id TEXT PRIMARY KEY,
    report TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    location_id TEXT NOT NULL,
    rel_path TEXT NOT NULL COLLATE NOCASE,
    size INTEGER NOT NULL,
    mtime INTEGER NOT NULL,
    hash TEXT,
    last_seen TEXT NOT NULL,
    UNIQUE(location_id, rel_path)
);
CREATE INDEX IF NOT EXISTS idx_files_hash ON files(hash);
CREATE INDEX IF NOT EXISTS idx_files_loc_size ON files(location_id, size);
CREATE INDEX IF NOT EXISTS idx_files_rel ON files(rel_path);
CREATE TABLE IF NOT EXISTS actions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    target_location_id TEXT NOT NULL,
    target_rel TEXT NOT NULL,
    source_location_id TEXT NOT NULL DEFAULT '',
    source_rel TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0,
    reason TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    seen_stamp TEXT NOT NULL DEFAULT '',
    note TEXT,
    routine_id TEXT,
    due_at TEXT,
    UNIQUE(kind, target_location_id, target_rel, source_location_id)
);
CREATE TABLE IF NOT EXISTS keep_pairs (
    keep_location_id TEXT NOT NULL,
    keep_folder TEXT NOT NULL COLLATE NOCASE,
    other_location_id TEXT NOT NULL,
    other_folder TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY(keep_location_id, keep_folder, other_location_id, other_folder)
);
CREATE TABLE IF NOT EXISTS keep_files (
    keep_location_id TEXT NOT NULL,
    keep_rel TEXT NOT NULL COLLATE NOCASE,
    other_location_id TEXT NOT NULL,
    other_rel TEXT NOT NULL COLLATE NOCASE,
    fetch INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(keep_location_id, keep_rel, other_location_id, other_rel)
);
CREATE TABLE IF NOT EXISTS keep_both (
    a_location_id TEXT NOT NULL,
    a_folder TEXT NOT NULL COLLATE NOCASE,
    b_location_id TEXT NOT NULL DEFAULT '',
    b_folder TEXT NOT NULL DEFAULT '' COLLATE NOCASE,
    PRIMARY KEY(a_location_id, a_folder, b_location_id, b_folder)
);
-- The checksum of what went to a trash, to tell what emptying it would lose.
CREATE TABLE IF NOT EXISTS trashed_sums (
    location_id TEXT NOT NULL,
    stamp TEXT NOT NULL,
    rel_path TEXT NOT NULL COLLATE NOCASE,
    hash TEXT NOT NULL,
    PRIMARY KEY(location_id, stamp, rel_path)
);
CREATE INDEX IF NOT EXISTS idx_keep_files_other ON keep_files(other_location_id, other_rel);
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS routines (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    position INTEGER NOT NULL DEFAULT 0,
    scope TEXT NOT NULL DEFAULT '{}',
    match TEXT NOT NULL DEFAULT '{}',
    action TEXT NOT NULL DEFAULT '{}',
    trigger TEXT NOT NULL DEFAULT '{}',
    ask_first INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'active',
    reason TEXT NOT NULL DEFAULT '',
    last_run TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    last_fired TEXT
);
CREATE TABLE IF NOT EXISTS folder_vaults (
    folder TEXT PRIMARY KEY,
    location_id TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    location_id TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    status TEXT NOT NULL,
    copied INTEGER NOT NULL DEFAULT 0,
    replaced INTEGER NOT NULL DEFAULT 0,
    erased INTEGER NOT NULL DEFAULT 0,
    released INTEGER NOT NULL DEFAULT 0,
    waiting INTEGER NOT NULL DEFAULT 0,
    failed INTEGER NOT NULL DEFAULT 0,
    bytes INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    source_location_id TEXT NOT NULL,
    source_subpath TEXT NOT NULL DEFAULT '',
    dest_location_id TEXT NOT NULL,
    dest_subpath TEXT NOT NULL DEFAULT '',
    mode TEXT NOT NULL,
    verify INTEGER NOT NULL DEFAULT 0,
    excludes TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    on_conflict TEXT NOT NULL DEFAULT 'newer_wins'
);
CREATE TABLE IF NOT EXISTS rules (
    id TEXT PRIMARY KEY,
    device_location_id TEXT NOT NULL,
    folder TEXT NOT NULL,
    vault_location_id TEXT,
    mode TEXT NOT NULL DEFAULT 'add',
    excludes TEXT NOT NULL DEFAULT '[]',
    auto_run INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'proposed',
    reason TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(device_location_id, folder)
);
CREATE TABLE IF NOT EXISTS runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT NOT NULL,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    status TEXT NOT NULL,
    copied INTEGER NOT NULL DEFAULT 0,
    skipped INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    failed INTEGER NOT NULL DEFAULT 0,
    conflicts INTEGER NOT NULL DEFAULT 0,
    bytes_copied INTEGER NOT NULL DEFAULT 0,
    errors TEXT NOT NULL DEFAULT '[]'
);
"#;

#[derive(Clone)]
pub struct Db {
    path: PathBuf,
}

/// Why a catalog failed its health check.
#[derive(Debug)]
pub enum Health {
    /// SQLite says the file is damaged: it is moved aside.
    Corrupt(String),
    /// The file could not be checked right now (locked, I/O error): kept.
    Unavailable(String),
}

impl Db {
    pub fn open(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let db = Db {
            path: dir.join("vault-backup.sqlite"),
        };
        match db.health() {
            Ok(()) => eprintln!("catalog: {}", db.path.display()),
            // Only real corruption moves the catalog aside. A locked file or
            // an I/O hiccup is reported and the open below decides.
            Err(Health::Corrupt(detail)) => db.quarantine_corrupt(&detail),
            Err(Health::Unavailable(detail)) => eprintln!("catalog: could not check {}: {detail}", db.path.display()),
        }
        let conn = db.conn()?;
        conn.execute_batch(SCHEMA)?;
        conn.execute_batch(crate::reformat::SCHEMA)?;
        conn.execute_batch(crate::suggest::SCHEMA)?;
        conn.execute_batch(crate::computer::SCHEMA)?;
        conn.execute_batch(crate::news::SCHEMA)?;
        conn.execute_batch(crate::names::SCHEMA)?;
        migrate(&conn)?;
        Ok(db)
    }

    /// Runs SQLite's quick check; `Ok(())` when the catalog is sound.
    pub fn health(&self) -> std::result::Result<(), Health> {
        if !self.path.exists() {
            return Ok(());
        }
        let rows = Connection::open(&self.path).and_then(|c| {
            c.busy_timeout(std::time::Duration::from_secs(10))?;
            let mut st = c.prepare("PRAGMA quick_check")?;
            let rows: Vec<String> = st.query_map([], |r| r.get::<_, String>(0))?.filter_map(Result::ok).collect();
            Ok(rows)
        });
        match rows {
            Ok(rows) if rows.len() == 1 && rows[0] == "ok" => Ok(()),
            Ok(rows) => Err(Health::Corrupt(rows.join("; "))),
            Err(e) => {
                let corrupt = matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseCorrupt) | Some(rusqlite::ErrorCode::NotADatabase)
                );
                if corrupt {
                    Err(Health::Corrupt(e.to_string()))
                } else {
                    Err(Health::Unavailable(e.to_string()))
                }
            }
        }
    }

    /// Move the catalog files aside and start from an empty catalog. Drives
    /// are re-adopted from their marker files and rescanned.
    pub fn quarantine(&self) -> Result<String> {
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        for suffix in ["", "-wal", "-shm"] {
            let from = PathBuf::from(format!("{}{suffix}", self.path.display()));
            if from.exists() {
                let to = PathBuf::from(format!("{}.corrupt-{stamp}{suffix}", self.path.display()));
                std::fs::rename(&from, &to)?;
            }
        }
        let conn = self.conn()?;
        conn.execute_batch(SCHEMA)?;
        conn.execute_batch(crate::reformat::SCHEMA)?;
        conn.execute_batch(crate::suggest::SCHEMA)?;
        conn.execute_batch(crate::computer::SCHEMA)?;
        conn.execute_batch(crate::news::SCHEMA)?;
        conn.execute_batch(crate::names::SCHEMA)?;
        migrate(&conn)?;
        eprintln!("catalog was moved aside (.corrupt-{stamp}) and recreated");
        Ok(stamp)
    }

    /// A damaged catalog is moved aside instead of taking the app down: the
    /// catalog is a cache, drives are re-adopted from their marker files and
    /// rescanned.
    fn quarantine_corrupt(&self, detail: &str) {
        eprintln!("catalog {} failed its integrity check: {detail}", self.path.display());
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        for suffix in ["", "-wal", "-shm"] {
            let from = PathBuf::from(format!("{}{suffix}", self.path.display()));
            if from.exists() {
                let to = PathBuf::from(format!("{}.corrupt-{stamp}{suffix}", self.path.display()));
                let _ = std::fs::rename(&from, &to);
            }
        }
        eprintln!("catalog was corrupt and has been moved aside (.corrupt-{stamp})");
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A consistent copy of the catalog at `dest`, made by SQLite itself
    /// (`VACUUM INTO`), safe while the app is running.
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        if dest.exists() {
            anyhow::bail!("{} already exists", dest.display());
        }
        let conn = self.conn()?;
        conn.execute("VACUUM INTO ?1", params![dest.to_string_lossy().to_string()])?;
        Ok(())
    }

    /// Open a fresh connection. Each long-running operation uses its own so
    /// scans, backup runs and UI queries never block each other.
    pub fn conn(&self) -> Result<Connection> {
        let mut conn = Connection::open(&self.path)?;
        conn.busy_timeout(std::time::Duration::from_secs(30))?;
        // Writers wait for each other at the start of a transaction. One that
        // begins by reading and writes later is not made to wait but turned
        // away ("database is locked") when somebody wrote in between. For the
        // same reason every BEGIN written out says IMMEDIATE.
        conn.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
        conn.pragma_update(None, "journal_mode", "WAL")?;
        // WAL + NORMAL: a commit no longer waits for the disk, which made
        // every catalog write a 10 ms fsync. The catalog stays consistent
        // through a crash; at worst the last moments of a scan are redone.
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Ok(conn)
    }
}

/// Additive schema changes for catalogs created by older versions.
fn has_column(c: &Connection, table: &str, column: &str) -> Result<bool> {
    Ok(c.prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(Result::ok)
        .any(|col| col == column))
}

fn migrate(c: &Connection) -> Result<()> {
    if !has_column(c, "scans", "error")? {
        c.execute_batch("ALTER TABLE scans ADD COLUMN error TEXT")?;
    }
    if !has_column(c, "locations", "retired_vault")? {
        c.execute_batch("ALTER TABLE locations ADD COLUMN retired_vault INTEGER NOT NULL DEFAULT 0")?;
    }
    // Devices used to be called "source".
    c.execute("UPDATE locations SET kind='device' WHERE kind='source'", [])?;
    if !has_column(c, "jobs", "on_conflict")? {
        c.execute("ALTER TABLE jobs ADD COLUMN on_conflict TEXT NOT NULL DEFAULT 'newer_wins'", [])?;
    }
    if !has_column(c, "locations", "has_marker")? {
        // Every location registered so far got a marker written at its root.
        c.execute_batch("ALTER TABLE locations ADD COLUMN has_marker INTEGER NOT NULL DEFAULT 1")?;
    }
    for col in ["volume_serial", "hardware_id", "disk_model", "disk_media"] {
        if !has_column(c, "locations", col)? {
            c.execute_batch(&format!("ALTER TABLE locations ADD COLUMN {col} TEXT"))?;
        }
    }
    for col in ["verified", "mismatches"] {
        if !has_column(c, "scans", col)? {
            c.execute_batch(&format!("ALTER TABLE scans ADD COLUMN {col} INTEGER NOT NULL DEFAULT 0"))?;
        }
    }
    // Routines (design v6): which routine planned a change, and when a
    // scheduled erase falls due.
    for col in ["routine_id", "due_at"] {
        if !has_column(c, "actions", col)? {
            c.execute_batch(&format!("ALTER TABLE actions ADD COLUMN {col} TEXT"))?;
        }
    }
    // When a routine's trigger last opened (v6, M20).
    if !has_column(c, "routines", "last_fired")? {
        c.execute_batch("ALTER TABLE routines ADD COLUMN last_fired TEXT")?;
    }
    // The old backup rules become routines (v6, M19).
    match crate::routines::migrate_rules(c) {
        Ok(n) if n > 0 => eprintln!("catalog: {n} backup rules moved into routines"),
        Ok(_) => {}
        Err(e) => eprintln!("catalog: rules could not be moved into routines: {e}"),
    }
    // Windows paths are case-insensitive; the catalog must agree, or a file
    // renamed only in case is copied again and the vault copy trashed every
    // session. Older catalogs are rebuilt with a NOCASE path column.
    let files_sql: Option<String> = c
        .query_row("SELECT sql FROM sqlite_master WHERE type='table' AND name='files'", [], |r| r.get(0))
        .optional()?;
    if files_sql.is_some_and(|s| !s.to_uppercase().contains("COLLATE NOCASE")) {
        // It reads `files`, which is replaced here; made again further down.
        c.execute_batch("DROP TRIGGER IF EXISTS actions_approved")?;
        c.execute_batch(
            "BEGIN IMMEDIATE;
             CREATE TABLE files_nocase (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 location_id TEXT NOT NULL,
                 rel_path TEXT NOT NULL COLLATE NOCASE,
                 size INTEGER NOT NULL,
                 mtime INTEGER NOT NULL,
                 hash TEXT,
                 last_seen TEXT NOT NULL,
                 UNIQUE(location_id, rel_path)
             );
             INSERT OR IGNORE INTO files_nocase(id, location_id, rel_path, size, mtime, hash, last_seen)
                 SELECT id, location_id, rel_path, size, mtime, hash, last_seen FROM files ORDER BY last_seen DESC, id DESC;
             DROP TABLE files;
             ALTER TABLE files_nocase RENAME TO files;
             CREATE INDEX IF NOT EXISTS idx_files_hash ON files(hash);
             CREATE INDEX IF NOT EXISTS idx_files_loc_size ON files(location_id, size);
             CREATE INDEX IF NOT EXISTS idx_files_rel ON files(rel_path);
             COMMIT;",
        )?;
        eprintln!("catalog: file paths are now compared without regard to case");
    }
    crate::approvals::migrate(c)?;
    // Who suggested it: until 1.0.18 only Claude did.
    if !has_column(c, "suggestions", "maker")? {
        c.execute_batch("ALTER TABLE suggestions ADD COLUMN maker TEXT NOT NULL DEFAULT 'claude'")?;
    }
    // The start and end of a file, read by the staged scan (see scan.rs).
    if !has_column(c, "files", "fingerprint")? {
        c.execute_batch("ALTER TABLE files ADD COLUMN fingerprint TEXT")?;
    }
    c.execute_batch("CREATE INDEX IF NOT EXISTS idx_files_fingerprint ON files(fingerprint)")?;
    // The planner asks about every file on a device whether its change was
    // refused; without these each question reads the whole list.
    c.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_actions_source ON actions(source_location_id, source_rel, status);
         CREATE INDEX IF NOT EXISTS idx_actions_target ON actions(target_location_id, target_rel COLLATE NOCASE);
         CREATE INDEX IF NOT EXISTS idx_actions_refused ON actions(target_location_id, target_rel) WHERE status = 'rejected';",
    )?;
    Ok(())
}

pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// ---------------------------------------------------------------- locations

const LOC_COLS: &str =
    "id, name, kind, root_path, volume_label, total_bytes, free_bytes, last_seen, created_at, retired_vault, has_marker, volume_serial, hardware_id, disk_model, disk_media";

fn row_location(r: &Row) -> rusqlite::Result<Location> {
    Ok(Location {
        id: r.get(0)?,
        name: r.get(1)?,
        kind: r.get(2)?,
        root_path: r.get(3)?,
        volume_label: r.get(4)?,
        total_bytes: r.get(5)?,
        free_bytes: r.get(6)?,
        last_seen: r.get(7)?,
        created_at: r.get(8)?,
        retired_vault: r.get::<_, i64>(9)? != 0,
        has_marker: r.get::<_, i64>(10)? != 0,
        volume_serial: r.get(11)?,
        hardware_id: r.get(12)?,
        disk_model: r.get(13)?,
        disk_media: r.get(14)?,
        ..Default::default()
    })
}

pub fn set_has_marker(c: &Connection, id: &str, has_marker: bool) -> Result<()> {
    c.execute("UPDATE locations SET has_marker=?1 WHERE id=?2", params![has_marker as i64, id])?;
    Ok(())
}

pub fn list_locations(c: &Connection) -> Result<Vec<Location>> {
    let mut st = c.prepare(&format!(
        "SELECT {LOC_COLS} FROM locations ORDER BY kind, name"
    ))?;
    let rows = st.query_map([], row_location)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get_location(c: &Connection, id: &str) -> Result<Option<Location>> {
    Ok(c.query_row(
        &format!("SELECT {LOC_COLS} FROM locations WHERE id = ?1"),
        params![id],
        row_location,
    )
    .optional()?)
}

pub fn insert_location(c: &Connection, l: &Location) -> Result<()> {
    c.execute(
        &format!("INSERT INTO locations({LOC_COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)"),
        params![
            l.id,
            l.name,
            l.kind,
            l.root_path,
            l.volume_label,
            l.total_bytes,
            l.free_bytes,
            l.last_seen,
            l.created_at,
            l.retired_vault as i64,
            l.has_marker as i64,
            l.volume_serial,
            l.hardware_id,
            l.disk_model,
            l.disk_media
        ],
    )?;
    Ok(())
}

pub fn update_location_meta(c: &Connection, l: &Location) -> Result<()> {
    c.execute(
        "UPDATE locations SET root_path=?1, volume_label=?2, total_bytes=?3, free_bytes=?4, last_seen=?5, volume_serial=COALESCE(?7, volume_serial), hardware_id=COALESCE(?8, hardware_id), disk_model=COALESCE(?9, disk_model), disk_media=COALESCE(?10, disk_media) WHERE id=?6",
        params![l.root_path, l.volume_label, l.total_bytes, l.free_bytes, l.last_seen, l.id, l.volume_serial, l.hardware_id, l.disk_model, l.disk_media],
    )?;
    Ok(())
}

pub fn rename_location(c: &Connection, id: &str, name: &str) -> Result<()> {
    c.execute("UPDATE locations SET name=?1 WHERE id=?2", params![name, id])?;
    Ok(())
}

pub fn set_role(c: &Connection, id: &str, kind: &str, root_path: &str, retired_vault: bool) -> Result<()> {
    c.execute(
        "UPDATE locations SET kind=?1, root_path=?2, retired_vault=?3 WHERE id=?4",
        params![kind, root_path, retired_vault as i64, id],
    )?;
    Ok(())
}

pub fn add_role_change(c: &Connection, id: &str, old_kind: &str, new_kind: &str) -> Result<()> {
    c.execute(
        "INSERT INTO role_history(location_id, old_kind, new_kind, changed_at) VALUES(?1,?2,?3,?4)",
        params![id, old_kind, new_kind, now()],
    )?;
    Ok(())
}

pub fn list_role_changes(c: &Connection, id: &str) -> Result<Vec<RoleChange>> {
    let mut st = c.prepare("SELECT id, location_id, old_kind, new_kind, changed_at FROM role_history WHERE location_id=?1 ORDER BY id")?;
    let rows = st.query_map(params![id], |r| {
        Ok(RoleChange { id: r.get(0)?, location_id: r.get(1)?, old_kind: r.get(2)?, new_kind: r.get(3)?, changed_at: r.get(4)? })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

// ----------------------------------------------------------------- settings

pub fn all_settings(c: &Connection) -> Result<std::collections::HashMap<String, String>> {
    let mut st = c.prepare("SELECT key, value FROM settings")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn clear_settings(c: &Connection) -> Result<()> {
    c.execute("DELETE FROM settings", [])?;
    Ok(())
}

pub fn count(c: &Connection, sql: &str) -> Result<i64> {
    Ok(c.query_row(sql, [], |r| r.get(0))?)
}

pub fn set_setting(c: &Connection, key: &str, value: &str) -> Result<()> {
    c.execute(
        "INSERT INTO settings(key, value) VALUES(?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

// ------------------------------------------------------------ folder vaults

/// folder -> vault id, for the folders the user assigned.
pub fn folder_vaults(c: &Connection) -> Result<std::collections::HashMap<String, String>> {
    let mut st = c.prepare("SELECT folder, location_id FROM folder_vaults")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn set_folder_vault(c: &Connection, folder: &str, location_id: Option<&str>) -> Result<()> {
    match location_id {
        Some(id) => {
            c.execute(
                "INSERT INTO folder_vaults(folder, location_id) VALUES(?1, ?2) ON CONFLICT(folder) DO UPDATE SET location_id = excluded.location_id",
                params![folder, id],
            )?;
        }
        None => {
            c.execute("DELETE FROM folder_vaults WHERE folder = ?1", params![folder])?;
        }
    }
    Ok(())
}

// ----------------------------------------------------------------- sessions

pub fn start_session(c: &Connection, location_id: &str) -> Result<i64> {
    c.execute(
        "INSERT INTO sessions(location_id, started_at, status) VALUES(?1, ?2, 'running')",
        params![location_id, now()],
    )?;
    Ok(c.last_insert_rowid())
}

#[allow(clippy::too_many_arguments)]
pub fn finish_session(c: &Connection, id: i64, status: &str, copied: i64, replaced: i64, erased: i64, released: i64, waiting: i64, failed: i64, bytes: i64) -> Result<()> {
    c.execute(
        "UPDATE sessions SET finished_at=?1, status=?2, copied=?3, replaced=?4, erased=?5, released=?6, waiting=?7, failed=?8, bytes=?9 WHERE id=?10",
        params![now(), status, copied, replaced, erased, released, waiting, failed, bytes, id],
    )?;
    Ok(())
}

pub fn list_sessions(c: &Connection, limit: i64) -> Result<Vec<Session>> {
    let mut st = c.prepare(
        "SELECT s.id, s.location_id, COALESCE(l.name, '?'), s.started_at, s.finished_at, s.status, s.copied, s.replaced, s.erased, s.released, s.waiting, s.failed, s.bytes
         FROM sessions s LEFT JOIN locations l ON l.id = s.location_id ORDER BY s.id DESC LIMIT ?1",
    )?;
    let rows = st.query_map(params![limit], |r| {
        Ok(Session {
            id: r.get(0)?, location_id: r.get(1)?, location_name: r.get(2)?, started_at: r.get(3)?, finished_at: r.get(4)?, status: r.get(5)?,
            copied: r.get(6)?, replaced: r.get(7)?, erased: r.get(8)?, released: r.get(9)?, waiting: r.get(10)?, failed: r.get(11)?, bytes: r.get(12)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The last finished session per location: location id -> finished_at.
/// Used by the schedule (milestone 3).
#[allow(dead_code)]
pub fn last_sessions(c: &Connection) -> Result<std::collections::HashMap<String, String>> {
    let mut st = c.prepare("SELECT location_id, MAX(finished_at) FROM sessions WHERE finished_at IS NOT NULL GROUP BY location_id")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Drop a location's file records and scan history (the location stays).
pub fn reset_records(c: &Connection, id: &str) -> Result<()> {
    c.execute("DELETE FROM files WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM twins WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM gone_reports WHERE location_id=?1", params![id])?;
    crate::suggest::forget_drive(c, id)?;
    crate::computer::forget(c, id)?;
    crate::news::forget_drive(c, id)?;
    c.execute("DELETE FROM trashed_sums WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM scans WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM smart_readings WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM mismatches WHERE location_id=?1", params![id])?;
    // The change log keeps its rows: they say what happened, the drive name becomes "a removed drive".
    c.execute(
        "DELETE FROM actions WHERE (target_location_id=?1 OR source_location_id=?1) AND status IN ('pending','scheduled','approved')",
        params![id],
    )?;
    Ok(())
}

pub fn delete_location(c: &Connection, id: &str) -> Result<()> {
    c.execute("DELETE FROM files WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM twins WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM gone_reports WHERE location_id=?1", params![id])?;
    crate::suggest::forget_drive(c, id)?;
    crate::computer::forget(c, id)?;
    crate::news::forget_drive(c, id)?;
    crate::names::forget_drive(c, id)?;
    c.execute("DELETE FROM trashed_sums WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM scans WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM smart_readings WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM mismatches WHERE location_id=?1", params![id])?;
    // The change log keeps its rows: they say what happened, the drive name becomes "a removed drive".
    c.execute("DELETE FROM role_history WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM reformats WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM folder_vaults WHERE location_id=?1", params![id])?;
    c.execute("DELETE FROM keep_pairs WHERE keep_location_id=?1 OR other_location_id=?1", params![id])?;
    c.execute("DELETE FROM keep_files WHERE keep_location_id=?1 OR other_location_id=?1", params![id])?;
    c.execute("DELETE FROM keep_both WHERE a_location_id=?1 OR b_location_id=?1", params![id])?;
    c.execute("DELETE FROM rules WHERE device_location_id=?1", params![id])?;
    c.execute("UPDATE rules SET vault_location_id=NULL, reason='The vault was removed' WHERE vault_location_id=?1", params![id])?;
    // Work nobody can do any more; what was done stays as history.
    c.execute("DELETE FROM actions WHERE (target_location_id=?1 OR source_location_id=?1) AND status <> 'done'", params![id])?;
    c.execute("DELETE FROM locations WHERE id=?1", params![id])?;
    Ok(())
}

/// (file count with twins, total bytes, time of the last completed scan)
pub fn location_stats(c: &Connection, id: &str) -> Result<(i64, i64, Option<String>)> {
    let (count, bytes): (i64, i64) = c.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size), 0) FROM (SELECT size FROM files WHERE location_id=?1 UNION ALL SELECT size FROM twins WHERE location_id=?1)",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let last: Option<String> = c
        .query_row(
            "SELECT finished_at FROM scans WHERE location_id=?1 AND status='done' ORDER BY id DESC LIMIT 1",
            params![id],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten();
    Ok((count, bytes, last))
}

// -------------------------------------------------------------------- files

/// Record a file as it is now. Twins are left out: the row would stand for
/// two files.
pub fn upsert_file(
    c: &Connection,
    location_id: &str,
    rel_path: &str,
    size: i64,
    mtime: i64,
    hash: Option<&str>,
    seen: &str,
) -> Result<()> {
    c.execute(
        "INSERT INTO files(location_id, rel_path, size, mtime, hash, last_seen)
         SELECT ?1, ?2, ?3, ?4, ?5, ?6
         WHERE NOT EXISTS (SELECT 1 FROM twins t WHERE t.location_id = ?1 AND t.rel_path = ?2 COLLATE NOCASE)
         ON CONFLICT(location_id, rel_path) DO UPDATE SET
            hash = CASE
                WHEN excluded.hash IS NOT NULL THEN excluded.hash
                WHEN files.size = excluded.size AND files.mtime = excluded.mtime THEN files.hash
                ELSE NULL END,
            fingerprint = CASE
                WHEN files.size = excluded.size AND files.mtime = excluded.mtime THEN files.fingerprint
                ELSE NULL END,
            size = excluded.size,
            mtime = excluded.mtime,
            last_seen = excluded.last_seen",
        params![location_id, rel_path, size, mtime, hash, seen],
    )?;
    Ok(())
}

/// (size, mtime, hash) of a cataloged file, if known.
pub fn get_file(
    c: &Connection,
    location_id: &str,
    rel_path: &str,
) -> Result<Option<(i64, i64, Option<String>)>> {
    Ok(c.query_row(
        "SELECT size, mtime, hash FROM files WHERE location_id=?1 AND rel_path=?2",
        params![location_id, rel_path],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()?)
}

/// Keep what was read of a file. Only while the record still describes the
/// same file (size and date): a row rewritten meanwhile is left alone.
pub fn save_sums(c: &Connection, location_id: &str, rel_path: &str, size: i64, mtime: i64, hash: Option<&str>, fingerprint: Option<&str>) -> Result<()> {
    c.prepare_cached(
        "UPDATE files SET hash=COALESCE(?1, hash), fingerprint=COALESCE(?2, fingerprint)
         WHERE location_id=?3 AND rel_path=?4 AND size=?5 AND mtime=?6",
    )?
    .execute(params![hash, fingerprint, location_id, rel_path, size, mtime])?;
    Ok(())
}

/// One row of the record as the scanner needs it.
#[derive(Debug, Clone)]
pub struct IndexedFile {
    pub rel: String,
    pub size: i64,
    pub mtime: i64,
    pub hashed: bool,
    /// The checksum on record, for a verify to compare against.
    pub hash: Option<String>,
    /// Its stamp: another one later means that a copy wrote it since.
    pub seen: Arc<str>,
}

/// Everything on record for a location, keyed by the lower-cased relative
/// path (the table compares paths without case, like Windows). One query,
/// so a rescan can compare in memory instead of asking per file.
pub fn files_index(c: &Connection, location_id: &str) -> Result<HashMap<String, IndexedFile>> {
    let mut st = c.prepare("SELECT rel_path, size, mtime, hash, last_seen FROM files WHERE location_id=?1")?;
    let rows = st.query_map(params![location_id], |r| {
        let hash: Option<String> = r.get(3)?;
        Ok((IndexedFile { rel: r.get(0)?, size: r.get(1)?, mtime: r.get(2)?, hashed: hash.is_some(), hash, seen: Arc::from("") }, r.get::<_, String>(4)?))
    })?;
    let mut map = HashMap::new();
    // One stamp per scan or run, shared by all its rows.
    let mut stamps: HashSet<Arc<str>> = HashSet::new();
    for row in rows {
        let (mut f, seen) = row?;
        f.seen = stamps.get(seen.as_str()).cloned().unwrap_or_else(|| Arc::from(seen));
        stamps.insert(f.seen.clone());
        map.insert(f.rel.to_lowercase(), f);
    }
    Ok(map)
}

/// Is this record still the one an index read (`seen`: its stamp, `None`
/// when there was none)? A copy that ran meanwhile knows better than a walk
/// that passed there before it.
pub fn untouched(c: &Connection, location_id: &str, rel: &str, seen: Option<&str>) -> Result<bool> {
    let now: Option<String> = c.prepare_cached("SELECT last_seen FROM files WHERE location_id=?1 AND rel_path=?2")?.query_row(params![location_id, rel], |r| r.get(0)).optional()?;
    Ok(now.as_deref() == seen)
}

/// Stamp every row of a location as seen now (one statement).
pub fn touch_files(c: &Connection, location_id: &str, seen: &str) -> Result<()> {
    c.execute("UPDATE files SET last_seen=?2 WHERE location_id=?1", params![location_id, seen])?;
    Ok(())
}

/// Rows of a location not stamped by the given scan (test helper; the
/// scanner itself forgets files by comparing its index with what it saw).
#[cfg(test)]
pub fn prune_files(c: &Connection, location_id: &str, seen: &str) -> Result<usize> {
    Ok(c.execute("DELETE FROM files WHERE location_id=?1 AND last_seen <> ?2", params![location_id, seen])?)
}

pub fn delete_file(c: &Connection, location_id: &str, rel_path: &str) -> Result<()> {
    c.execute(
        "DELETE FROM files WHERE location_id=?1 AND rel_path=?2",
        params![location_id, rel_path],
    )?;
    Ok(())
}

/// What a walk found of files whose names differ only in capitals. They
/// leave `files`, where the pair had one row. A complete walk replaces the
/// list, any other only adds to it.
pub fn record_twins(c: &Connection, location_id: &str, found: &[Twin], complete: bool) -> Result<()> {
    let tx = c.unchecked_transaction()?;
    if complete {
        tx.execute("DELETE FROM twins WHERE location_id=?1", params![location_id])?;
    }
    for t in found {
        tx.execute("INSERT OR REPLACE INTO twins(location_id, rel_path, size, mtime) VALUES(?1, ?2, ?3, ?4)", params![location_id, t.rel_path, t.size, t.mtime])?;
        delete_file(&tx, location_id, &t.rel_path)?;
        clear_mismatch(&tx, location_id, &t.rel_path)?;
    }
    tx.commit()?;
    Ok(())
}

pub fn list_twins(c: &Connection, location_id: &str) -> Result<Vec<Twin>> {
    let mut st = c.prepare("SELECT rel_path, size, mtime FROM twins WHERE location_id=?1 ORDER BY rel_path COLLATE NOCASE, rel_path")?;
    let rows = st.query_map(params![location_id], |r| Ok(Twin { rel_path: r.get(0)?, size: r.get(1)?, mtime: r.get(2)? }))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn count_twins(c: &Connection, location_id: &str) -> Result<i64> {
    Ok(c.query_row("SELECT COUNT(*) FROM twins WHERE location_id=?1", params![location_id], |r| r.get(0))?)
}

/// (location, `twins::key` of the path) of every twin on record.
pub fn twin_keys(c: &Connection) -> Result<std::collections::HashSet<(String, String)>> {
    let mut st = c.prepare("SELECT location_id, rel_path FROM twins")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, crate::twins::key(&r.get::<_, String>(1)?))))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn insert_scan(c: &Connection, location_id: &str, started: &str, deep: bool) -> Result<i64> {
    c.execute(
        "INSERT INTO scans(location_id, started_at, deep, status) VALUES(?1, ?2, ?3, 'running')",
        params![location_id, started, deep as i64],
    )?;
    Ok(c.last_insert_rowid())
}

pub fn finish_scan(c: &Connection, id: i64, status: &str, files: i64, bytes: i64, error: Option<&str>) -> Result<()> {
    c.execute(
        "UPDATE scans SET finished_at=?1, status=?2, files=?3, bytes=?4, error=?5 WHERE id=?6",
        params![now(), status, files, bytes, error, id],
    )?;
    Ok(())
}

/// A scan that ended with an error before it could close its row, or was
/// ended with the app.
pub fn close_open_scans(c: &Connection, location_id: &str, error: &str) -> Result<()> {
    c.execute("UPDATE scans SET finished_at=?2, status='failed', error=?3 WHERE location_id=?1 AND status='running'", params![location_id, now(), error])?;
    Ok(())
}

/// What a verify scan read back and how many files differed.
pub fn set_scan_verified(c: &Connection, id: i64, verified: i64, mismatches: i64) -> Result<()> {
    c.execute("UPDATE scans SET verified=?1, mismatches=?2 WHERE id=?3", params![verified, mismatches, id])?;
    Ok(())
}

/// The last completed verify of a location: (finished_at, files verified, mismatches then).
pub fn last_verify(c: &Connection, location_id: &str) -> Result<Option<(String, i64, i64)>> {
    Ok(c.query_row(
        "SELECT finished_at, verified, mismatches FROM scans WHERE location_id=?1 AND status='done' AND verified > 0 ORDER BY id DESC LIMIT 1",
        params![location_id],
        |r| Ok((r.get::<_, Option<String>>(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()?
    .and_then(|(at, v, m)| at.map(|a| (a, v, m))))
}

// ---------------------------------------------------------------- drive care

pub fn insert_smart_reading(c: &Connection, location_id: &str, s: &SmartInfo) -> Result<()> {
    c.execute(
        "INSERT INTO smart_readings(location_id, at, temperature_c, reallocated, pending, offline_uncorrectable, uncorrectable, command_timeouts, power_on_hours, wear_percent, passed)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![location_id, now(), s.temperature_c, s.reallocated, s.pending, s.offline_uncorrectable, s.uncorrectable, s.command_timeouts, s.power_on_hours, s.wear_percent, s.passed.map(|p| p as i64)],
    )?;
    Ok(())
}

/// SMART reads of a location, oldest first.
pub fn smart_readings(c: &Connection, location_id: &str, limit: i64) -> Result<Vec<SmartReading>> {
    let mut st = c.prepare(
        "SELECT at, temperature_c, reallocated, pending, offline_uncorrectable, uncorrectable, command_timeouts, power_on_hours, wear_percent, passed
         FROM (SELECT * FROM smart_readings WHERE location_id=?1 ORDER BY id DESC LIMIT ?2) ORDER BY id ASC",
    )?;
    let rows = st.query_map(params![location_id, limit], |r| {
        Ok(SmartReading {
            at: r.get(0)?,
            temperature_c: r.get(1)?,
            reallocated: r.get(2)?,
            pending: r.get(3)?,
            offline_uncorrectable: r.get(4)?,
            uncorrectable: r.get(5)?,
            command_timeouts: r.get(6)?,
            power_on_hours: r.get(7)?,
            wear_percent: r.get(8)?,
            passed: r.get::<_, Option<i64>>(9)?.map(|p| p != 0),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn upsert_mismatch(c: &Connection, location_id: &str, rel_path: &str, expected: &str, actual: &str) -> Result<()> {
    c.execute(
        "INSERT INTO mismatches(location_id, rel_path, found_at, expected, actual) VALUES(?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(location_id, rel_path) DO UPDATE SET found_at=excluded.found_at, expected=excluded.expected, actual=excluded.actual",
        params![location_id, rel_path, now(), expected, actual],
    )?;
    Ok(())
}

/// A file was rewritten, replaced or removed: it is no longer a mismatch.
pub fn clear_mismatch(c: &Connection, location_id: &str, rel_path: &str) -> Result<()> {
    c.execute("DELETE FROM mismatches WHERE location_id=?1 AND rel_path=?2", params![location_id, rel_path])?;
    Ok(())
}

pub fn list_mismatches(c: &Connection, location_id: &str) -> Result<Vec<Mismatch>> {
    let mut st = c.prepare("SELECT rel_path, found_at, expected, actual FROM mismatches WHERE location_id=?1 ORDER BY rel_path")?;
    let rows = st.query_map(params![location_id], |r| Ok(Mismatch { rel_path: r.get(0)?, found_at: r.get(1)?, expected: r.get(2)?, actual: r.get(3)? }))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Whether a verify found this file different from its checksum on record.
pub fn note_trashed(c: &Connection, location_id: &str, stamp: &str, rel: &str, hash: &str) -> Result<()> {
    c.execute("INSERT OR REPLACE INTO trashed_sums(location_id, stamp, rel_path, hash) VALUES(?1, ?2, ?3, ?4)", params![location_id, stamp, rel, hash])?;
    Ok(())
}

pub fn has_mismatch(c: &Connection, location_id: &str, rel_path: &str) -> Result<bool> {
    Ok(c.prepare_cached("SELECT 1 FROM mismatches WHERE location_id=?1 AND rel_path=?2")?.exists(params![location_id, rel_path])?)
}

pub fn count_mismatches(c: &Connection, location_id: &str) -> Result<i64> {
    Ok(c.query_row("SELECT COUNT(*) FROM mismatches WHERE location_id=?1", params![location_id], |r| r.get(0))?)
}

// ---------------------------------------------------------------- change log

/// Record a change the app just made (append-only; undo marks, never deletes).
#[allow(clippy::too_many_arguments)]
pub fn insert_change(
    c: &Connection,
    session_id: Option<i64>,
    location_id: &str,
    kind: &str,
    rel_path: &str,
    source_location_id: &str,
    source_rel: &str,
    size: i64,
    reason: &str,
    trash_stamp: Option<&str>,
    note: Option<&str>,
) -> Result<i64> {
    c.execute(
        "INSERT INTO changes(session_id, location_id, kind, rel_path, source_location_id, source_rel, size, reason, at, trash_stamp, note)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![session_id, location_id, kind, rel_path, source_location_id, source_rel, size, reason, now(), trash_stamp, note],
    )?;
    Ok(c.last_insert_rowid())
}

const CHANGE_COLS: &str = "ch.id, ch.session_id, ch.location_id, COALESCE(lt.name, 'a removed drive'), ch.kind, ch.rel_path, ch.source_location_id, ls.name, ch.source_rel, ch.size, ch.reason, ch.at, ch.trash_stamp, ch.note, ch.undone_at, ch.undo_note";
const CHANGE_FROM: &str = "FROM changes ch LEFT JOIN locations lt ON lt.id = ch.location_id LEFT JOIN locations ls ON ls.id = ch.source_location_id";

fn row_change(r: &Row) -> rusqlite::Result<Change> {
    Ok(Change {
        id: r.get(0)?,
        session_id: r.get(1)?,
        location_id: r.get(2)?,
        location_name: r.get(3)?,
        kind: r.get(4)?,
        rel_path: r.get(5)?,
        source_location_id: r.get(6)?,
        source_name: r.get(7)?,
        source_rel: r.get(8)?,
        size: r.get(9)?,
        reason: r.get(10)?,
        at: r.get(11)?,
        trash_stamp: r.get(12)?,
        note: r.get(13)?,
        undone_at: r.get(14)?,
        undo_note: r.get(15)?,
        ..Default::default()
    })
}

/// The change log, newest first, optionally for one drive or one session.
pub fn list_changes(c: &Connection, location_id: Option<&str>, session_id: Option<i64>, folder: Option<&str>, limit: i64) -> Result<Vec<Change>> {
    let mut sql = format!("SELECT {CHANGE_COLS} {CHANGE_FROM} WHERE 1=1");
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(l) = location_id {
        sql.push_str(" AND ch.location_id = ?");
        args.push(Box::new(l.to_string()));
    }
    if let Some(s) = session_id {
        sql.push_str(" AND ch.session_id = ?");
        args.push(Box::new(s));
    }
    if let Some(f) = folder {
        // The file itself, or anything below the folder.
        sql.push_str(" AND (ch.rel_path = ? COLLATE NOCASE OR substr(ch.rel_path, 1, length(?) + 1) = ? || '/' COLLATE NOCASE)");
        (0..3).for_each(|_| args.push(Box::new(f.to_string())));
    }
    sql.push_str(" ORDER BY ch.id DESC LIMIT ?");
    args.push(Box::new(limit));
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())), row_change)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get_change(c: &Connection, id: i64) -> Result<Option<Change>> {
    Ok(c.query_row(&format!("SELECT {CHANGE_COLS} {CHANGE_FROM} WHERE ch.id = ?1"), params![id], row_change).optional()?)
}

pub fn mark_change_undone(c: &Connection, id: i64, note: &str) -> Result<()> {
    c.execute("UPDATE changes SET undone_at=?1, undo_note=?2 WHERE id=?3", params![now(), note, id])?;
    Ok(())
}

/// Changes not yet undone whose displaced file sits in the given trash
/// batch (or any batch of the drive): what emptying it would make final.
pub fn count_changes_in_trash(c: &Connection, location_id: &str, stamp: Option<&str>) -> Result<i64> {
    Ok(match stamp {
        Some(s) => c.query_row(
            "SELECT COUNT(*) FROM changes WHERE location_id=?1 AND trash_stamp=?2 AND undone_at IS NULL AND kind IN ('replace','delete','release','move')",
            params![location_id, s],
            |r| r.get(0),
        )?,
        None => c.query_row(
            "SELECT COUNT(*) FROM changes WHERE location_id=?1 AND trash_stamp IS NOT NULL AND undone_at IS NULL AND kind IN ('replace','delete','release','move')",
            params![location_id],
            |r| r.get(0),
        )?,
    })
}

pub fn get_session(c: &Connection, id: i64) -> Result<Option<Session>> {
    Ok(c.query_row(
        "SELECT s.id, s.location_id, COALESCE(l.name, '?'), s.started_at, s.finished_at, s.status, s.copied, s.replaced, s.erased, s.released, s.waiting, s.failed, s.bytes
         FROM sessions s LEFT JOIN locations l ON l.id = s.location_id WHERE s.id = ?1",
        params![id],
        |r| {
            Ok(Session {
                id: r.get(0)?, location_id: r.get(1)?, location_name: r.get(2)?, started_at: r.get(3)?, finished_at: r.get(4)?, status: r.get(5)?,
                copied: r.get(6)?, replaced: r.get(7)?, erased: r.get(8)?, released: r.get(9)?, waiting: r.get(10)?, failed: r.get(11)?, bytes: r.get(12)?,
            })
        },
    )
    .optional()?)
}

const FILE_COLS: &str =
    "f.id, f.location_id, l.name, f.rel_path, f.size, f.mtime, f.hash, f.last_seen";

fn row_file(r: &Row) -> rusqlite::Result<FileEntry> {
    Ok(FileEntry {
        id: r.get(0)?,
        location_id: r.get(1)?,
        location_name: r.get(2)?,
        rel_path: r.get(3)?,
        size: r.get(4)?,
        mtime: r.get(5)?,
        hash: r.get(6)?,
        last_seen: r.get(7)?,
    })
}

pub fn search_files(
    c: &Connection,
    query: &str,
    location_id: Option<&str>,
    limit: i64,
) -> Result<Vec<FileEntry>> {
    let mut sql = format!(
        "SELECT {FILE_COLS} FROM files f JOIN locations l ON l.id = f.location_id WHERE 1=1"
    );
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    for term in query.split_whitespace() {
        let escaped = term
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        sql.push_str(" AND f.rel_path LIKE ? ESCAPE '\\'");
        args.push(Box::new(format!("%{escaped}%")));
    }
    if let Some(loc) = location_id {
        sql.push_str(" AND f.location_id = ?");
        args.push(Box::new(loc.to_string()));
    }
    sql.push_str(" ORDER BY f.rel_path LIMIT ?");
    args.push(Box::new(limit));
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map(
        rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())),
        row_file,
    )?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Files of a vault worth a look at their start and end: another vault file
/// has the same size, and at least one of that size has no checksum yet.
/// Files up to `whole` bytes are read entirely, so those need a checksum;
/// larger ones need a fingerprint. Returns (path, size, date).
pub fn fingerprint_candidates(c: &Connection, location_id: &str, whole: i64) -> Result<Vec<(String, i64, i64)>> {
    let mut st = c.prepare(
        "SELECT f.rel_path, f.size, f.mtime FROM files f
         WHERE f.location_id = ?1 AND f.size > 0
           AND ((f.size <= ?2 AND f.hash IS NULL) OR (f.size > ?2 AND f.fingerprint IS NULL))
           AND f.size IN (
            SELECT g.size FROM files g JOIN locations l ON l.id = g.location_id
            WHERE l.kind = 'vault' AND g.size > 0
            GROUP BY g.size HAVING COUNT(*) > 1 AND SUM(g.hash IS NULL) > 0)",
    )?;
    let rows = st.query_map(params![location_id, whole], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Vault files without a checksum whose size, start and end match another
/// vault file: likely duplicates, the only ones worth reading in full.
/// Returns (location, path, size, date).
pub fn likely_duplicates(c: &Connection) -> Result<Vec<(String, String, i64, i64)>> {
    let mut st = c.prepare(
        "SELECT f.location_id, f.rel_path, f.size, f.mtime FROM files f JOIN locations l ON l.id = f.location_id
         WHERE l.kind = 'vault' AND f.hash IS NULL AND f.fingerprint IN (
            SELECT g.fingerprint FROM files g JOIN locations k ON k.id = g.location_id
            WHERE k.kind = 'vault' AND g.fingerprint IS NOT NULL
            GROUP BY g.fingerprint HAVING COUNT(*) > 1)",
    )?;
    let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

// ------------------------------------------------------------------ actions

const ACTION_COLS: &str = "a.id, a.kind, a.target_location_id, lt.name, a.target_rel, a.source_location_id, ls.name, a.source_rel, a.size, a.reason, a.status, a.created_at, a.updated_at, a.note, a.routine_id, a.due_at, a.proof, a.fault";
const ACTION_FROM: &str = "FROM actions a JOIN locations lt ON lt.id = a.target_location_id LEFT JOIN locations ls ON ls.id = a.source_location_id";

fn row_action(r: &Row) -> rusqlite::Result<Action> {
    Ok(Action {
        id: r.get(0)?,
        kind: r.get(1)?,
        target_location_id: r.get(2)?,
        target_name: r.get(3)?,
        target_rel: r.get(4)?,
        source_location_id: r.get(5)?,
        source_name: r.get(6)?,
        source_rel: r.get(7)?,
        size: r.get(8)?,
        reason: r.get(9)?,
        status: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
        note: r.get(13)?,
        routine_id: r.get(14)?,
        due_at: r.get(15)?,
        proof: r.get(16)?,
        fault: r.get(17)?,
    })
}

/// Make the stored plan match `desired`. Rows the user already approved or
/// rejected keep that decision; everything else becomes pending; proposals
/// that no longer apply are dropped. Finished rows stay as history unless the
/// same change is needed again.
pub fn replace_pending_actions(c: &Connection, desired: &[NewAction]) -> Result<usize> {
    let stamp = uuid::Uuid::new_v4().to_string();
    let ts = now();
    c.execute_batch("BEGIN IMMEDIATE")?;
    let result = (|| -> Result<()> {
        // An erase was approved for the sake of one copy: it never comes to
        // stand on another one, or (a routine's) on none.
        let held = "(actions.kind = 'delete' AND actions.status = 'approved' AND actions.source_rel <> excluded.source_rel COLLATE NOCASE)";
        let mut st = c.prepare(&format!(
            "INSERT INTO actions(kind, target_location_id, target_rel, source_location_id, source_rel, size, reason, status, created_at, updated_at, seen_stamp, routine_id, due_at, proof)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(kind, target_location_id, target_rel, source_location_id) DO UPDATE SET
                source_rel = CASE WHEN {held} THEN actions.source_rel ELSE excluded.source_rel END,
                size = excluded.size,
                reason = CASE WHEN {held} THEN actions.reason ELSE excluded.reason END,
                seen_stamp = CASE WHEN actions.seen_stamp = 'user' AND actions.status IN ('approved', 'pending') THEN 'user' ELSE excluded.seen_stamp END,
                proof = CASE WHEN {held} THEN actions.proof WHEN actions.fault = 'in_way' AND actions.status = 'pending' THEN 'in_way' ELSE excluded.proof END,
                fault = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.fault ELSE NULL END,
                routine_id = CASE WHEN {held} THEN actions.routine_id ELSE excluded.routine_id END,
                due_at = CASE WHEN {held} THEN actions.due_at ELSE excluded.due_at END,
                status = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.status ELSE 'pending' END,
                note = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.note ELSE NULL END,
                updated_at = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.updated_at ELSE excluded.updated_at END",
        ))?;
        for a in desired {
            st.execute(params![a.kind, a.target_location_id, a.target_rel, a.source_location_id, a.source_rel, a.size, a.reason, ts, stamp, a.routine_id, a.due_at, a.proof])?;
        }
        // A rejection is remembered as long as the file it concerns is in
        // the catalog (the planner leaves rejected files out of its queries);
        // so is an erase the owner asked for from the Library.
        // An approved change that no longer holds stays on the list, with the
        // reason, until the owner clears it.
        c.execute(
            "UPDATE actions SET status = 'void' WHERE seen_stamp NOT IN (?1, 'user') AND status = 'pending' AND fault IS NOT NULL",
            params![stamp],
        )?;
        // Nor does an approved erase vanish without a word, unless the plan
        // now asks about the same file in another way.
        c.execute(
            "UPDATE actions SET status = 'void', fault = 'changed', note = 'the plan has changed: this erase is no longer proposed'
             WHERE seen_stamp NOT IN (?1, 'user') AND status = 'approved' AND kind = 'delete' AND routine_id IS NULL
             AND NOT EXISTS (SELECT 1 FROM actions b WHERE b.seen_stamp = ?1 AND b.kind = 'delete'
                 AND ((b.target_location_id = actions.target_location_id AND b.target_rel = actions.target_rel)
                   OR (b.target_location_id = actions.source_location_id AND b.target_rel = actions.source_rel)))",
            params![stamp],
        )?;
        c.execute(
            "DELETE FROM actions WHERE seen_stamp <> ?1 AND seen_stamp <> 'user' AND status NOT IN ('done', 'rejected', 'void')",
            params![stamp],
        )?;
        c.execute(
            "DELETE FROM actions WHERE status <> 'void' AND (status = 'rejected' OR seen_stamp = 'user') AND seen_stamp <> ?1 AND NOT EXISTS (
                SELECT 1 FROM files f WHERE
                    (actions.kind IN ('delete', 'release') AND f.location_id = actions.target_location_id AND f.rel_path = actions.target_rel)
                 OR (actions.kind NOT IN ('delete', 'release') AND f.location_id = actions.source_location_id AND f.rel_path = actions.source_rel))",
            params![stamp],
        )?;
        Ok(())
    })();
    match result {
        Ok(()) => {
            c.execute_batch("COMMIT")?;
            Ok(desired.len())
        }
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// `name` at the top of a device went into `Unprocessed`: what was planned
/// for it under the old path is dropped, approved or not, and the next plan
/// asks about the new one. Changes the owner planned by hand stay; they
/// follow the file (see `approvals::recheck`).
pub fn forget_moved(c: &Connection, location_id: &str, name: &str) -> Result<usize> {
    Ok(c.execute(
        "DELETE FROM actions WHERE source_location_id = ?1 AND seen_stamp <> 'user' AND status IN ('pending', 'scheduled', 'approved', 'failed')
         AND kind IN ('copy', 'replace', 'move', 'conflict')
         AND (source_rel = ?2 COLLATE NOCASE OR substr(source_rel, 1, length(?2) + 1) = ?2 || '/' COLLATE NOCASE)",
        params![location_id, name],
    )?)
}

/// What the record of a location has at its top: names of files and folders.
pub fn top_names(c: &Connection, location_id: &str) -> Result<Vec<String>> {
    let mut st = c.prepare("SELECT DISTINCT CASE WHEN instr(rel_path, '/') > 0 THEN substr(rel_path, 1, instr(rel_path, '/') - 1) ELSE rel_path END FROM files WHERE location_id = ?1")?;
    let rows = st.query_map(params![location_id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Changes the owner asked for directly (Library erases): pending rows the
/// planner keeps across rebuilds until the file they concern leaves the
/// catalog. A row the planner already proposes keeps its decision.
pub fn add_user_actions(c: &Connection, desired: &[NewAction]) -> Result<usize> {
    let ts = now();
    // The two copies of a file never stand to be erased for each other's sake.
    let mut opposite = c.prepare(
        "DELETE FROM actions WHERE kind = 'delete' AND status IN ('pending', 'scheduled', 'approved', 'failed') AND routine_id IS NULL
         AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE AND source_location_id = ?3 AND source_rel = ?4 COLLATE NOCASE",
    )?;
    let mut st = c.prepare(
        "INSERT INTO actions(kind, target_location_id, target_rel, source_location_id, source_rel, size, reason, status, created_at, updated_at, seen_stamp, proof)
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', ?8, ?8, 'user', ?9)
         ON CONFLICT(kind, target_location_id, target_rel, source_location_id) DO UPDATE SET
            source_rel = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.source_rel ELSE excluded.source_rel END,
            size = excluded.size,
            proof = excluded.proof,
            fault = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.fault ELSE NULL END,
            seen_stamp = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.seen_stamp ELSE 'user' END,
            status = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.status ELSE 'pending' END,
            note = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.note ELSE NULL END,
            reason = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.reason ELSE excluded.reason END,
            updated_at = CASE WHEN actions.status IN ('approved', 'rejected', 'pending') THEN actions.updated_at ELSE excluded.updated_at END",
    )?;
    let mut n = 0;
    for a in desired {
        let itself = a.source_location_id == a.target_location_id && a.source_rel.eq_ignore_ascii_case(&a.target_rel);
        if a.kind == "delete" && !itself {
            opposite.execute(params![a.source_location_id, a.source_rel, a.target_location_id, a.target_rel])?;
        }
        n += st.execute(params![a.kind, a.target_location_id, a.target_rel, a.source_location_id, a.source_rel, a.size, a.reason, ts, a.proof])?;
    }
    Ok(n)
}

/// As a status for `list_actions`: decided once, then taken back or failed.
pub const TROUBLE: &str = "trouble";

pub fn list_actions(
    c: &Connection,
    status: Option<&str>,
    location_id: Option<&str>,
    limit: i64,
) -> Result<Vec<Action>> {
    let mut sql = format!("SELECT {ACTION_COLS} {ACTION_FROM} WHERE 1=1");
    let mut args: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if status == Some(TROUBLE) {
        sql.push_str(" AND ((a.status IN ('pending', 'void') AND a.fault IS NOT NULL) OR a.status IN ('void', 'failed'))");
    } else if let Some(s) = status {
        sql.push_str(" AND a.status = ?");
        args.push(Box::new(s.to_string()));
    }
    if let Some(l) = location_id {
        sql.push_str(" AND a.target_location_id = ?");
        args.push(Box::new(l.to_string()));
    }
    sql.push_str(" ORDER BY lt.name, CASE a.kind WHEN 'replace' THEN 0 WHEN 'copy' THEN 1 ELSE 2 END, a.target_rel LIMIT ?");
    args.push(Box::new(limit));
    let mut st = c.prepare(&sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(args.iter().map(|a| a.as_ref())), row_action)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn approved_actions_for(c: &Connection, vault_id: &str) -> Result<Vec<Action>> {
    let mut st = c.prepare(&format!(
        "SELECT {ACTION_COLS} {ACTION_FROM} WHERE a.status = 'approved' AND a.target_location_id = ?1
         ORDER BY CASE a.kind WHEN 'replace' THEN 0 WHEN 'conflict' THEN 0 WHEN 'copy' THEN 1 WHEN 'delete' THEN 2 ELSE 3 END, a.target_rel"
    ))?;
    let rows = st.query_map(params![vault_id], row_action)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get_action(c: &Connection, id: i64) -> Result<Option<Action>> {
    let mut st = c.prepare_cached(&format!("SELECT {ACTION_COLS} {ACTION_FROM} WHERE a.id = ?1"))?;
    Ok(st.query_row(params![id], row_action).optional()?)
}

/// One decision for many changes: all of them or none.
pub fn set_actions_status(c: &Connection, ids: &[i64], status: &str) -> Result<usize> {
    c.execute_batch("BEGIN IMMEDIATE")?;
    match mark_actions(c, ids, status) {
        Ok(n) => {
            c.execute_batch("COMMIT")?;
            Ok(n)
        }
        Err(e) => {
            let _ = c.execute_batch("ROLLBACK");
            Err(e)
        }
    }
}

/// `set_actions_status` for a caller that holds the transaction.
pub fn mark_actions(c: &Connection, ids: &[i64], status: &str) -> Result<usize> {
    let mut n = 0;
    let mut st = c.prepare("UPDATE actions SET status = ?1, updated_at = ?2, note = NULL WHERE id = ?3 AND status <> 'done'")?;
    let ts = now();
    for id in ids {
        n += st.execute(params![status, ts, id])?;
    }
    Ok(n)
}

/// Bulk decision for one drive. Approving everything never approves a
/// conflict (the vault's copy is newer), a file in the way of a planned copy,
/// an erase of a file with another name than the one kept, nor of anything but a copy of it (`review::careful`):
/// those take an explicit choice.
pub fn set_actions_status_for_vault(c: &Connection, vault_id: &str, from: &str, to: &str) -> Result<usize> {
    let was = crate::names::Was::load(c)?;
    let other_names: Vec<i64> = c
        .prepare("SELECT id, target_rel, source_rel, source_location_id FROM actions WHERE target_location_id = ?1 AND status = ?2 AND kind = 'delete'")?
        .query_map(params![vault_id, from], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .filter(|(_, goes, stays, on)| to == "approved" && !was.same_name(on, stays, goes))
        .map(|(id, ..)| id)
        .collect();
    Ok(c.execute(
        "UPDATE actions SET status = ?1, updated_at = ?2, note = NULL WHERE target_location_id = ?3 AND status = ?4
         AND id NOT IN (SELECT value FROM json_each(?5))
         AND NOT (?1 = 'approved' AND (kind = 'conflict' OR proof IN ('different', 'in_way') OR (kind = 'delete' AND proof NOT IN ('same', 'likely'))))",
        params![to, now(), vault_id, from, serde_json::to_string(&other_names)?],
    )?)
}

/// Hand an approved change back to the owner, with the reason.
pub fn return_action(c: &Connection, id: i64, status: &str, fault: &str, note: &str) -> Result<()> {
    // Another file in the way takes its own click from here on.
    c.execute("UPDATE actions SET status = ?1, fault = ?2, note = ?3, updated_at = ?4, proof = CASE WHEN ?2 = 'in_way' THEN 'in_way' ELSE proof END WHERE id = ?5", params![status, fault, note, now(), id])?;
    Ok(())
}

/// The catalog's checksum of a file, if the file still has the recorded
/// size and date (so the checksum is still true).
pub fn file_hash(c: &Connection, location_id: &str, rel: &str, size: i64, mtime: i64) -> Result<Option<String>> {
    let hash: Option<String> = c
        .query_row(
            "SELECT hash FROM files WHERE location_id = ?1 AND rel_path = ?2 AND size = ?3 AND mtime = ?4",
            params![location_id, rel, size, mtime],
            |r| r.get(0),
        )
        .unwrap_or(None);
    Ok(hash)
}

/// What became of an approved change that was not carried out. One the owner
/// took off, or decided otherwise about, during the run stays as it is.
pub fn settle_action(c: &Connection, id: i64, status: &str, fault: Option<&str>, note: &str) -> Result<()> {
    c.execute(
        "UPDATE actions SET status = ?1, fault = ?2, note = ?3, updated_at = ?4, proof = CASE WHEN ?2 = 'in_way' THEN 'in_way' ELSE proof END WHERE id = ?5 AND status = 'approved'",
        params![status, fault, note, now(), id],
    )?;
    Ok(())
}

/// Is an approved change about to put another file in this place?
pub fn to_be_replaced(c: &Connection, location_id: &str, rel: &str) -> Result<bool> {
    Ok(c.prepare_cached("SELECT 1 FROM actions WHERE status IN ('approved', 'scheduled') AND kind IN ('copy', 'move', 'replace', 'conflict') AND target_location_id = ?1 AND target_rel = ?2 COLLATE NOCASE")?
        .exists(params![location_id, rel])?)
}

pub fn set_action_result(c: &Connection, id: i64, status: &str, note: Option<&str>) -> Result<()> {
    c.execute(
        "UPDATE actions SET status = ?1, note = ?2, updated_at = ?3 WHERE id = ?4",
        params![status, note, now(), id],
    )?;
    Ok(())
}

pub fn plan_summary(c: &Connection, locs: &[Location]) -> Result<PlanSummary> {
    let mut summary = PlanSummary::default();
    let mut readiness = crate::ready::by_target(c, locs)?;
    let mut st = c.prepare(
        "SELECT target_location_id, status, kind, COUNT(*), COALESCE(SUM(size), 0) FROM actions GROUP BY target_location_id, status, kind",
    )?;
    let rows: Vec<(String, String, String, i64, i64)> = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let order = |k: &str| match k { "vault" => 0, "staging" => 1, "cloud" => 2, _ => 3 };
    let mut targets: Vec<&Location> = locs
        .iter()
        .filter(|l| matches!(l.kind.as_str(), "vault" | "staging" | "cloud") || rows.iter().any(|r| r.0 == l.id && r.1 != "done"))
        .collect();
    targets.sort_by_key(|l| (order(&l.kind), l.name.to_lowercase()));
    for l in targets {
        let mut vp = TargetPlan { location_id: l.id.clone(), name: l.name.clone(), kind: l.kind.clone(), online: l.online, pending: 0, approved: 0, bytes: 0, copies: 0, copy_bytes: 0, replaces: 0, erases: 0, releases: 0, conflicts: 0, scheduled: 0, scheduled_bytes: 0, ready: 0, ready_bytes: 0, waiting_for: Vec::new(), void: 0 };
        for (_, status, kind, n, bytes) in rows.iter().filter(|r| r.0 == l.id) {
            match status.as_str() {
                "pending" => { vp.pending += n; vp.bytes += bytes; }
                "approved" => { vp.approved += n; vp.bytes += bytes; }
                "scheduled" => {
                    vp.scheduled += n;
                    vp.scheduled_bytes += bytes;
                    continue;
                }
                "void" => {
                    vp.void += n;
                    continue;
                }
                _ => continue,
            }
            match kind.as_str() {
                "copy" | "move" => { vp.copies += n; vp.copy_bytes += bytes; }
                "replace" => vp.replaces += n,
                "delete" => vp.erases += n,
                "release" => vp.releases += n,
                "conflict" => vp.conflicts += n,
                _ => {}
            }
        }
        if let Some(r) = readiness.remove(&l.id) {
            vp.ready = r.ready;
            vp.ready_bytes = r.bytes;
            vp.waiting_for = r.waiting;
        }
        summary.void += vp.void;
        summary.pending += vp.pending;
        summary.approved += vp.approved;
        summary.scheduled += vp.scheduled;
        summary.targets.push(vp);
    }
    summary.done = rows.iter().filter(|r| r.1 == "done").map(|r| r.3).sum();
    Ok(summary)
}

// --------------------------------------------------------------------- jobs

const JOB_COLS: &str = "id, name, source_location_id, source_subpath, dest_location_id, dest_subpath, mode, verify, excludes, created_at, on_conflict";

fn row_job(r: &Row) -> rusqlite::Result<Job> {
    let excludes: String = r.get(8)?;
    Ok(Job {
        id: r.get(0)?,
        name: r.get(1)?,
        source_location_id: r.get(2)?,
        source_subpath: r.get(3)?,
        dest_location_id: r.get(4)?,
        dest_subpath: r.get(5)?,
        mode: r.get(6)?,
        verify: r.get::<_, i64>(7)? != 0,
        excludes: serde_json::from_str(&excludes).unwrap_or_default(),
        on_conflict: r.get(10)?,
        created_at: r.get(9)?,
        last_run: None,
    })
}

/// A drive's history, newest first: scans, applied sessions, copies that
/// landed on it per source, manual jobs touching it and role changes.
pub fn drive_history(c: &Connection, location_id: &str, limit: i64) -> Result<Vec<DriveEventRow>> {
    let mut st = c.prepare(
        "SELECT at, kind, text FROM (
            SELECT started_at AS at, 'scan' AS kind,
                   (CASE WHEN verified > 0 THEN 'Verify' WHEN deep = 1 THEN 'Deep scan' ELSE 'Scan' END) || ': ' || status || ', ' || files || ' files' || (CASE WHEN verified > 0 THEN ', ' || verified || ' read back, ' || mismatches || ' mismatches' ELSE '' END) || COALESCE(' (' || error || ')', '') AS text
              FROM scans WHERE location_id = ?1
            UNION ALL
            SELECT started_at, 'session',
                   'Changes applied: ' || status || ', ' || copied || ' copied, ' || replaced || ' replaced, ' || erased || ' erased, ' || released || ' released, ' || failed || ' failed'
              FROM sessions WHERE location_id = ?1
            UNION ALL
            SELECT MAX(a.updated_at), 'copy', 'Received ' || COUNT(*) || ' files from ' || COALESCE(ls.name, 'a removed drive')
              FROM actions a LEFT JOIN locations ls ON ls.id = a.source_location_id
             WHERE a.target_location_id = ?1 AND a.status = 'done' AND a.kind IN ('copy', 'replace')
             GROUP BY a.source_location_id, substr(a.updated_at, 1, 13)
            UNION ALL
            SELECT MAX(a.updated_at), 'copy', 'Sent ' || COUNT(*) || ' files to ' || COALESCE(lt.name, 'a removed drive')
              FROM actions a LEFT JOIN locations lt ON lt.id = a.target_location_id
             WHERE a.source_location_id = ?1 AND a.status = 'done' AND a.kind IN ('copy', 'replace')
             GROUP BY a.target_location_id, substr(a.updated_at, 1, 13)
            UNION ALL
            SELECT r.started_at, 'job', 'Manual job ' || j.name || ': ' || r.status || ', ' || r.copied || ' copied'
              FROM runs r JOIN jobs j ON j.id = r.job_id WHERE j.source_location_id = ?1 OR j.dest_location_id = ?1
            UNION ALL
            SELECT updated_at, 'format', 'Formatted as ' || fs || ' (was ' || old_fs || ')' || (CASE WHEN keep = 1 THEN ', ' || files || ' files kept' ELSE '' END)
              FROM reformats WHERE location_id = ?1 AND state IN ('done', 'left') AND new_serial IS NOT NULL
            UNION ALL
            SELECT changed_at, 'role', 'Role changed: ' || old_kind || ' to ' || new_kind FROM role_history WHERE location_id = ?1
         ) ORDER BY at DESC LIMIT ?2",
    )?;
    let rows = st.query_map(params![location_id, limit], |r| Ok(DriveEventRow { at: r.get(0)?, kind: r.get(1)?, text: r.get(2)? }))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn list_jobs(c: &Connection) -> Result<Vec<Job>> {
    let mut st = c.prepare(&format!("SELECT {JOB_COLS} FROM jobs ORDER BY name"))?;
    let mut jobs = st
        .query_map([], row_job)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for job in jobs.iter_mut() {
        job.last_run = last_run(c, &job.id)?;
    }
    Ok(jobs)
}

pub fn get_job(c: &Connection, id: &str) -> Result<Option<Job>> {
    let job = c
        .query_row(
            &format!("SELECT {JOB_COLS} FROM jobs WHERE id = ?1"),
            params![id],
            row_job,
        )
        .optional()?;
    Ok(match job {
        Some(mut j) => {
            j.last_run = last_run(c, &j.id)?;
            Some(j)
        }
        None => None,
    })
}

pub fn save_job(c: &Connection, input: &JobInput) -> Result<Job> {
    let excludes = serde_json::to_string(&input.excludes)?;
    let id = match &input.id {
        Some(id) if !id.is_empty() => {
            c.execute(
                "UPDATE jobs SET name=?1, source_location_id=?2, source_subpath=?3, dest_location_id=?4,
                 dest_subpath=?5, mode=?6, verify=?7, excludes=?8, on_conflict=?9 WHERE id=?10",
                params![
                    input.name,
                    input.source_location_id,
                    input.source_subpath,
                    input.dest_location_id,
                    input.dest_subpath,
                    input.mode,
                    input.verify as i64,
                    excludes,
                    input.on_conflict,
                    id
                ],
            )?;
            id.clone()
        }
        _ => {
            let id = uuid::Uuid::new_v4().to_string();
            c.execute(
                &format!("INSERT INTO jobs({JOB_COLS}) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)"),
                params![
                    id,
                    input.name,
                    input.source_location_id,
                    input.source_subpath,
                    input.dest_location_id,
                    input.dest_subpath,
                    input.mode,
                    input.verify as i64,
                    excludes,
                    now(),
                    input.on_conflict
                ],
            )?;
            id
        }
    };
    get_job(c, &id)?.ok_or_else(|| anyhow::anyhow!("job vanished after save"))
}

pub fn delete_job(c: &Connection, id: &str) -> Result<()> {
    c.execute("DELETE FROM runs WHERE job_id=?1", params![id])?;
    c.execute("DELETE FROM jobs WHERE id=?1", params![id])?;
    Ok(())
}

// --------------------------------------------------------------------- runs

const RUN_COLS: &str = "id, job_id, started_at, finished_at, status, copied, skipped, deleted, failed, conflicts, bytes_copied, errors";

fn row_run(r: &Row) -> rusqlite::Result<Run> {
    let errors: String = r.get(11)?;
    Ok(Run {
        id: r.get(0)?,
        job_id: r.get(1)?,
        started_at: r.get(2)?,
        finished_at: r.get(3)?,
        status: r.get(4)?,
        copied: r.get(5)?,
        skipped: r.get(6)?,
        deleted: r.get(7)?,
        failed: r.get(8)?,
        conflicts: r.get(9)?,
        bytes_copied: r.get(10)?,
        errors: serde_json::from_str(&errors).unwrap_or_default(),
    })
}

pub fn insert_run(c: &Connection, job_id: &str, started: &str) -> Result<i64> {
    c.execute(
        "INSERT INTO runs(job_id, started_at, status) VALUES(?1, ?2, 'running')",
        params![job_id, started],
    )?;
    Ok(c.last_insert_rowid())
}

pub fn finish_run(
    c: &Connection,
    id: i64,
    status: &str,
    p: &JobProgress,
    errors: &[String],
) -> Result<()> {
    let bytes_copied = p.bytes_done.min(p.bytes_total).max(0);
    c.execute(
        "UPDATE runs SET finished_at=?1, status=?2, copied=?3, skipped=?4, deleted=?5, failed=?6,
         conflicts=?7, bytes_copied=?8, errors=?9 WHERE id=?10",
        params![
            now(),
            status,
            p.copied,
            p.skipped,
            p.deleted,
            p.failed,
            p.conflicts,
            bytes_copied,
            serde_json::to_string(errors)?,
            id
        ],
    )?;
    Ok(())
}

pub fn list_runs(c: &Connection, job_id: &str, limit: i64) -> Result<Vec<Run>> {
    let mut st = c.prepare(&format!(
        "SELECT {RUN_COLS} FROM runs WHERE job_id=?1 ORDER BY id DESC LIMIT ?2"
    ))?;
    let rows = st.query_map(params![job_id, limit], row_run)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn last_run(c: &Connection, job_id: &str) -> Result<Option<Run>> {
    Ok(c.query_row(
        &format!("SELECT {RUN_COLS} FROM runs WHERE job_id=?1 ORDER BY id DESC LIMIT 1"),
        params![job_id],
        row_run,
    )
    .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> (Db, Connection, PathBuf) {
        let dir = std::env::temp_dir().join(format!("vault-backup-db-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir).unwrap();
        let conn = db.conn().unwrap();
        (db, conn, dir)
    }

    fn loc(id: &str) -> Location {
        Location { id: id.into(), name: id.to_uppercase(), kind: "vault".into(), root_path: format!("X:\\{id}"), created_at: now(), ..Default::default() }
    }

    #[test]
    fn paths_compare_without_regard_to_case_and_old_catalogs_are_rebuilt() {
        let dir = std::env::temp_dir().join(format!("vault-backup-db-case-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // An older catalog: a files table without the NOCASE collation and two
        // rows that differ only in case.
        {
            let c = Connection::open(dir.join("vault-backup.sqlite")).unwrap();
            c.execute_batch(
                "CREATE TABLE files (id INTEGER PRIMARY KEY AUTOINCREMENT, location_id TEXT NOT NULL, rel_path TEXT NOT NULL,
                 size INTEGER NOT NULL, mtime INTEGER NOT NULL, hash TEXT, last_seen TEXT NOT NULL, UNIQUE(location_id, rel_path));
                 INSERT INTO files(location_id, rel_path, size, mtime, hash, last_seen) VALUES('v', 'Pictures/IMG_1.JPG', 1, 1, NULL, '2026-01-01');
                 INSERT INTO files(location_id, rel_path, size, mtime, hash, last_seen) VALUES('v', 'Pictures/img_1.jpg', 2, 2, NULL, '2026-02-01');",
            )
            .unwrap();
        }
        let db = Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "the two case variants collapse into one row");
        let (size, _, _) = get_file(&c, "v", "pictures/img_1.jpg").unwrap().expect("found whatever the case");
        assert_eq!(size, 2, "the most recently seen row wins");
        upsert_file(&c, "v", "PICTURES/IMG_1.JPG", 3, 3, None, "s").unwrap();
        let n: i64 = c.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "an upsert in another case updates the same row");
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The twins table is new; an existing catalog gets it and keeps the rest.
    #[test]
    fn a_catalog_from_before_twins_keeps_everything() {
        let (db, c, dir) = fresh();
        for l in ["v", "w"] {
            insert_location(&c, &loc(l)).unwrap();
        }
        upsert_file(&c, "v", "Pictures/a.jpg", 5, 1, Some("abc"), "s").unwrap();
        upsert_file(&c, "w", "Pictures/A.jpg", 5, 1, None, "s").unwrap();
        let change = NewAction { kind: "delete".into(), target_location_id: "v".into(), target_rel: "Pictures/a.jpg".into(), source_location_id: "w".into(), source_rel: "Pictures/A.jpg".into(), size: 5, reason: "Identical copy also on W".into(), ..Default::default() };
        replace_pending_actions(&c, &[change]).unwrap();
        c.execute_batch("DROP TABLE twins").unwrap();
        let dump = |c: &Connection| -> Vec<String> {
            ["SELECT id || rel_path || size || mtime || COALESCE(hash, '-') || last_seen FROM files", "SELECT id || kind || target_rel || source_rel || status || seen_stamp FROM actions"]
                .iter()
                .flat_map(|q| c.prepare(q).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect::<Vec<String>>())
                .collect()
        };
        let before = dump(&c);
        assert_eq!(before.len(), 3);
        drop((c, db));
        let c = Db::open(&dir).unwrap().conn().unwrap();
        assert_eq!(dump(&c), before);
        assert_eq!(count_twins(&c, "v").unwrap(), 0);
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_actions_table_gains_the_routine_columns() {
        let dir = std::env::temp_dir().join(format!("vault-backup-db-routines-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        {
            let c = Connection::open(dir.join("vault-backup.sqlite")).unwrap();
            c.execute_batch(
                "CREATE TABLE actions (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, target_location_id TEXT NOT NULL, target_rel TEXT NOT NULL,
                 source_location_id TEXT NOT NULL DEFAULT '', source_rel TEXT NOT NULL DEFAULT '', size INTEGER NOT NULL DEFAULT 0, reason TEXT NOT NULL DEFAULT '',
                 status TEXT NOT NULL DEFAULT 'pending', created_at TEXT NOT NULL, updated_at TEXT NOT NULL, seen_stamp TEXT NOT NULL DEFAULT '', note TEXT,
                 UNIQUE(kind, target_location_id, target_rel, source_location_id));
                 INSERT INTO actions(kind, target_location_id, target_rel, source_location_id, created_at, updated_at) VALUES('copy', 'v', 'a.txt', 's', 't', 't');",
            )
            .unwrap();
        }
        let db = Db::open(&dir).unwrap();
        let c = db.conn().unwrap();
        insert_location(&c, &Location { id: "v".into(), name: "V".into(), kind: "vault".into(), root_path: "X:\\v".into(), created_at: now(), ..Default::default() }).unwrap();
        let a = &list_actions(&c, None, None, 10).unwrap()[0];
        assert_eq!((a.routine_id.as_deref(), a.due_at.as_deref()), (None, None), "old rows read back");
        replace_pending_actions(&c, &[NewAction { kind: "delete".into(), target_location_id: "v".into(), target_rel: "b.txt".into(), source_location_id: "v".into(), source_rel: "b.txt".into(), size: 1, reason: String::new(), routine_id: Some("r".into()), due_at: Some("2030-01-01T00:00:00Z".into()), ..Default::default() }]).unwrap();
        let b = list_actions(&c, None, None, 10).unwrap().into_iter().find(|a| a.target_rel == "b.txt").unwrap();
        assert_eq!((b.routine_id.as_deref(), b.due_at.as_deref()), (Some("r"), Some("2030-01-01T00:00:00Z")));
        let n: i64 = c.query_row("SELECT COUNT(*) FROM routines", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "the routines table exists");
        drop(c);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catalog_search_candidates_and_prune() {
        let (db, c, dir) = fresh();
        db_insert(&c);
        // search
        assert_eq!(search_files(&c, "x.bin", None, 50).unwrap().len(), 2);
        assert_eq!(search_files(&c, "x.bin", Some("one"), 50).unwrap().len(), 1);
        assert_eq!(search_files(&c, "x copy", None, 50).unwrap().len(), 1);
        assert_eq!(search_files(&c, "100%", None, 50).unwrap().len(), 1, "LIKE wildcards are escaped");
        assert_eq!(search_files(&c, "", Some("two"), 50).unwrap().len(), 1);
        // stats
        let (count, bytes, last) = location_stats(&c, "one").unwrap();
        assert_eq!((count, bytes), (5, 31));
        assert!(last.is_none());
        // upsert keeps a hash when unchanged, drops it when the file changed
        upsert_file(&c, "one", "a/x.bin", 10, 1000, None, "t2").unwrap();
        assert_eq!(get_file(&c, "one", "a/x.bin").unwrap().unwrap().2.as_deref(), Some("H"));
        upsert_file(&c, "one", "a/x.bin", 11, 1000, None, "t2").unwrap();
        assert_eq!(get_file(&c, "one", "a/x.bin").unwrap().unwrap().2, None);
        // the fingerprint follows the same rule, and is only kept for the file that was read
        save_sums(&c, "one", "a/x.bin", 11, 1000, None, Some("F")).unwrap();
        save_sums(&c, "one", "a/x.bin", 10, 1000, Some("stale"), Some("stale")).unwrap();
        let fp = |c: &Connection| c.query_row("SELECT fingerprint FROM files WHERE location_id='one' AND rel_path='a/x.bin'", [], |r| r.get::<_, Option<String>>(0)).unwrap();
        assert_eq!(fp(&c).as_deref(), Some("F"));
        assert_eq!(get_file(&c, "one", "a/x.bin").unwrap().unwrap().2, None);
        upsert_file(&c, "one", "a/x.bin", 11, 1000, None, "t2").unwrap();
        assert_eq!(fp(&c).as_deref(), Some("F"));
        upsert_file(&c, "one", "a/x.bin", 11, 2000, None, "t2").unwrap();
        assert_eq!(fp(&c), None);
        // prune removes what the last scan did not see
        assert_eq!(prune_files(&c, "one", "t2").unwrap(), 4);
        assert_eq!(location_stats(&c, "one").unwrap().0, 1);
        // scans
        let id = insert_scan(&c, "one", &now(), true).unwrap();
        finish_scan(&c, id, "done", 1, 11, None).unwrap();
        assert!(location_stats(&c, "one").unwrap().2.is_some());
        delete_location(&c, "one").unwrap();
        assert_eq!(list_locations(&c).unwrap().len(), 1);
        drop(c);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn db_insert(c: &Connection) {
        insert_location(c, &loc("one")).unwrap();
        insert_location(c, &loc("two")).unwrap();
        upsert_file(c, "one", "a/x.bin", 10, 1000, Some("H"), "t1").unwrap();
        upsert_file(c, "one", "b/x copy.bin", 10, 1000, Some("H"), "t1").unwrap();
        upsert_file(c, "two", "a/x.bin", 10, 1000, Some("H"), "t1").unwrap();
        upsert_file(c, "one", "c.txt", 5, 1000, None, "t1").unwrap();
        upsert_file(c, "one", "d.txt", 5, 1000, None, "t1").unwrap();
        upsert_file(c, "one", "report 100%.pdf", 1, 1000, None, "t1").unwrap();
    }

    #[test]
    fn jobs_and_runs_roundtrip() {
        let (db, c, dir) = fresh();
        insert_location(&c, &loc("src")).unwrap();
        insert_location(&c, &loc("dst")).unwrap();
        let input = JobInput {
            id: None,
            name: "Photos".into(),
            source_location_id: "src".into(),
            source_subpath: "DCIM".into(),
            dest_location_id: "dst".into(),
            dest_subpath: "Phone".into(),
            mode: "add".into(),
            verify: true,
            excludes: vec!["*.iso".into()],
            on_conflict: "newer_wins".into(),
        };
        let job = save_job(&c, &input).unwrap();
        assert_eq!(job.excludes, vec!["*.iso".to_string()]);
        assert!(job.verify);
        assert!(job.last_run.is_none());
        let updated = save_job(&c, &JobInput { id: Some(job.id.clone()), name: "Photos 2".into(), mode: "mirror".into(), ..input }).unwrap();
        assert_eq!((updated.name.as_str(), updated.mode.as_str()), ("Photos 2", "mirror"));
        assert_eq!(list_jobs(&c).unwrap().len(), 1);

        let run_id = insert_run(&c, &job.id, &now()).unwrap();
        let prog = JobProgress { copied: 3, skipped: 4, conflicts: 1, bytes_done: 999, bytes_total: 500, ..Default::default() };
        finish_run(&c, run_id, "done", &prog, &["note".into()]).unwrap();
        let last = last_run(&c, &job.id).unwrap().unwrap();
        assert_eq!((last.copied, last.skipped, last.conflicts, last.bytes_copied), (3, 4, 1, 500));
        assert_eq!(last.errors, vec!["note".to_string()]);
        assert_eq!(get_job(&c, &job.id).unwrap().unwrap().last_run.unwrap().id, run_id);
        assert_eq!(list_runs(&c, &job.id, 10).unwrap().len(), 1);
        delete_job(&c, &job.id).unwrap();
        assert!(get_job(&c, &job.id).unwrap().is_none());
        assert!(list_runs(&c, &job.id, 10).unwrap().is_empty());
        drop(c);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod diagnostics {
    use super::*;

    /// Manual diagnostic: `VB_DB_COPY=<folder with vault-backup.sqlite> cargo test -- --ignored diag_open`
    /// opens a copy of a real catalog the way the app does and reports what happened.
    #[test]
    #[ignore]
    fn diag_open_real_copy() {
        if let Ok(live) = std::env::var("VB_DB_HEALTH") {
            let db = Db { path: PathBuf::from(live).join("vault-backup.sqlite") };
            eprintln!("health() on {}: {:?}", db.path.display(), db.health());
            return;
        }
        let Ok(dir) = std::env::var("VB_DB_COPY") else { return };
        let dir = PathBuf::from(dir);
        let path = dir.join("vault-backup.sqlite");
        let check = Connection::open(&path).and_then(|c| {
            let mut st = c.prepare("PRAGMA quick_check")?;
            let rows: Vec<String> = st.query_map([], |r| r.get::<_, String>(0))?.filter_map(Result::ok).collect();
            Ok(rows)
        });
        eprintln!("quick_check via rusqlite: {check:?}");
        let db = Db::open(&dir);
        eprintln!("Db::open -> {:?}", db.as_ref().map(|_| "ok").map_err(|e| e.to_string()));
        if let Ok(db) = db {
            let c = db.conn().unwrap();
            let cols: Vec<String> = c.prepare("PRAGMA table_info(scans)").unwrap().query_map([], |r| r.get::<_, String>(1)).unwrap().filter_map(Result::ok).collect();
            eprintln!("scans columns after open: {cols:?}");
            let n: i64 = c.query_row("SELECT COUNT(*) FROM locations", [], |r| r.get(0)).unwrap_or(-1);
            eprintln!("locations rows: {n}");
        }
        for f in std::fs::read_dir(&dir).unwrap().flatten() {
            eprintln!("file: {} ({} bytes)", f.file_name().to_string_lossy(), f.metadata().map(|m| m.len()).unwrap_or(0));
        }
    }
}
