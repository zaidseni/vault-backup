//! Drive roles (device, staging, vault, cloud, ignored) and what changing a
//! role means for a location's folder, marker and records.

use crate::db;
use crate::layout;
use crate::locations;
use crate::models::*;
use anyhow::{bail, Result};
use rusqlite::Connection;
use std::path::{Path, PathBuf};

pub const DEVICE: &str = "device";
pub const STAGING: &str = "staging";
pub const VAULT: &str = "vault";
pub const CLOUD: &str = "cloud";
pub const IGNORED: &str = "ignored";
/// The computer the app runs on (see `computer`). Not one of the roles a
/// drive can be given, so it is not in `ALL`.
pub const COMPUTER: &str = "computer";
pub const ALL: [&str; 5] = [DEVICE, STAGING, VAULT, CLOUD, IGNORED];

pub fn is_valid(kind: &str) -> bool {
    ALL.contains(&kind)
}

/// Older catalogs and markers called devices "source".
pub fn normalise(kind: &str) -> &str {
    if kind == "source" { DEVICE } else { kind }
}

/// Roles the app scans by itself when the drive connects, never with full
/// checksums: those take hours and are asked for or scheduled. Ignored drives
/// never.
pub fn auto_scan(kind: &str) -> bool {
    matches!(kind, DEVICE | VAULT | STAGING | CLOUD)
}

/// Roles whose folder is watched for changes while connected.
pub fn is_watched(kind: &str) -> bool {
    matches!(kind, DEVICE | CLOUD)
}

/// The folders a role gets and what happens to anything else next to them.
/// Devices: inside `to Backup` only. Vaults and staging drives: the seven
/// folders at the root, everything else left alone. Cloud: `Documents` only.
/// Ignored: nothing is touched.
pub fn layout_for(kind: &str, root: &Path) -> Result<LayoutReport> {
    match kind {
        DEVICE => layout::ensure_device(root),
        VAULT | STAGING => layout::ensure_root_folders(root),
        CLOUD => layout::ensure_cloud(root),
        _ => Ok(LayoutReport { root: root.to_string_lossy().into(), created: Vec::new(), moved: Vec::new() }),
    }
}

/// The drive (or chosen folder) a location was registered on, without the
/// `to Backup` level that devices add.
pub fn base_of(loc: &Location) -> PathBuf {
    let root = Path::new(&loc.root_path);
    if loc.kind == DEVICE {
        let is_to_backup = root
            .file_name()
            .map(|n| n.to_string_lossy().eq_ignore_ascii_case(layout::TO_BACKUP))
            .unwrap_or(false);
        if is_to_backup {
            if let Some(parent) = root.parent() {
                return parent.to_path_buf();
            }
        }
    }
    root.to_path_buf()
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    norm(a) == norm(b)
}

pub struct RoleChanged {
    pub location: Location,
    /// The file records were dropped because the folder moved.
    pub records_reset: bool,
}

/// Change a location's role.
///
/// - The records are kept when the root stays the same (vault, staging,
///   cloud and ignored all live at the chosen folder).
/// - A vault that becomes ignored is a *retired vault*: its records stay,
///   flagged, so the planner can propose moving its files to another vault.
/// - A change to or from the device role moves the root to or from
///   `to Backup`, so it needs the drive connected, drops the records and
///   rewrites the marker.
pub fn change_role(conn: &Connection, loc: &Location, new_kind: &str) -> Result<RoleChanged> {
    let new_kind = normalise(new_kind);
    if !is_valid(new_kind) {
        bail!("Unknown role '{new_kind}'");
    }
    if loc.kind == new_kind {
        return Ok(RoleChanged { location: loc.clone(), records_reset: false });
    }
    if loc.kind == COMPUTER {
        bail!("The folders of this computer have no other role.");
    }
    let old_root = PathBuf::from(&loc.root_path);
    let new_root = layout::location_root_for(new_kind, &base_of(loc));
    let moves_root = !same_path(&new_root, &old_root);
    if moves_root && !loc.online {
        bail!(
            "Connect '{}' first: changing it between a device and another role moves its folder to {}.",
            loc.name,
            new_root.display()
        );
    }
    if moves_root {
        std::fs::create_dir_all(&new_root)?;
        if locations::read_marker(&old_root).as_deref() == Some(loc.id.as_str()) {
            let _ = std::fs::remove_file(old_root.join(locations::MARKER));
        }
        db::reset_records(conn, &loc.id)?;
    }
    if loc.online {
        let _ = locations::write_marker(&new_root, &loc.id, &loc.name, new_kind);
    }
    let retired = if new_kind == VAULT || moves_root {
        false
    } else {
        loc.retired_vault || loc.kind == VAULT
    };
    let root_str = new_root.to_string_lossy().to_string();
    db::set_role(conn, &loc.id, new_kind, &root_str, retired)?;
    db::add_role_change(conn, &loc.id, &loc.kind, new_kind)?;
    let mut updated = loc.clone();
    updated.kind = new_kind.to_string();
    updated.root_path = root_str;
    updated.retired_vault = retired;
    Ok(RoleChanged { location: updated, records_reset: moves_root })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn location(id: &str, kind: &str, root: &Path) -> Location {
        Location {
            id: id.into(),
            name: id.to_uppercase(),
            kind: kind.into(),
            root_path: root.to_string_lossy().into(),
            created_at: db::now(),
            online: true,
            ..Default::default()
        }
    }

    #[test]
    fn role_changes_move_roots_keep_or_reset_records_and_retire_vaults() {
        let dir = std::env::temp_dir().join(format!("vault-backup-roles-{}", uuid::Uuid::new_v4()));
        let db = Db::open(&dir.join("data")).unwrap();
        let c = db.conn().unwrap();
        let drive = dir.join("drive");
        std::fs::create_dir_all(&drive).unwrap();

        // Registered as a device: root is the "to Backup" folder.
        let root = layout::location_root_for(DEVICE, &drive);
        assert_eq!(root, drive.join(layout::TO_BACKUP));
        std::fs::create_dir_all(&root).unwrap();
        locations::write_marker(&root, "d1", "D1", DEVICE).unwrap();
        let dev = location("d1", DEVICE, &root);
        db::insert_location(&c, &dev).unwrap();
        db::upsert_file(&c, "d1", "Pictures/a.jpg", 1, 1, None, "s").unwrap();

        // Device -> vault: root moves up, records reset, marker rewritten.
        let out = change_role(&c, &dev, VAULT).unwrap();
        assert!(out.records_reset);
        assert_eq!(Path::new(&out.location.root_path), drive.as_path());
        assert!(!root.join(locations::MARKER).exists(), "old marker removed");
        let m = locations::read_marker_full(&drive).unwrap();
        assert_eq!((m.id.as_str(), m.kind.as_deref()), ("d1", Some(VAULT)));
        assert_eq!(db::location_stats(&c, "d1").unwrap().0, 0);
        assert_eq!(db::get_location(&c, "d1").unwrap().unwrap().kind, VAULT);

        // Vault -> ignored: retired, records kept. Allowed offline: the root does not move.
        let mut vault = db::get_location(&c, "d1").unwrap().unwrap();
        db::upsert_file(&c, "d1", "Music/x.mp3", 2, 2, None, "s").unwrap();
        vault.online = false;
        let out = change_role(&c, &vault, IGNORED).unwrap();
        assert!(!out.records_reset);
        assert!(out.location.retired_vault);
        assert_eq!(db::location_stats(&c, "d1").unwrap().0, 1);
        let stored = db::get_location(&c, "d1").unwrap().unwrap();
        assert!(stored.retired_vault && stored.kind == IGNORED);

        // Ignored (retired) -> staging keeps the flag; -> vault clears it.
        let out = change_role(&c, &stored, STAGING).unwrap();
        assert!(out.location.retired_vault);
        let out = change_role(&c, &out.location, VAULT).unwrap();
        assert!(!out.location.retired_vault);

        // Vault -> device offline is refused (the root would move).
        let mut v = out.location.clone();
        v.online = false;
        assert!(change_role(&c, &v, DEVICE).is_err());

        let history = db::list_role_changes(&c, "d1").unwrap();
        let kinds: Vec<(String, String)> = history.iter().map(|h| (h.old_kind.clone(), h.new_kind.clone())).collect();
        assert_eq!(kinds.len(), 4);
        assert_eq!(kinds[0], (DEVICE.to_string(), VAULT.to_string()));
        assert_eq!(kinds[3], (STAGING.to_string(), VAULT.to_string()));

        drop(c);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
