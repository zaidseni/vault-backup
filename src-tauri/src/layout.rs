//! The folder layout every vault and every "to Backup" folder must have.

use crate::locations::{MARKER, TRASH_DIR};
use crate::models::LayoutReport;
use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};

pub const STANDARD_FOLDERS: [&str; 8] = [
    "Music",
    "Documents",
    "Pictures",
    "Movies",
    "Videos",
    "Software",
    "Others",
    "Unprocessed",
];
pub const UNPROCESSED: &str = "Unprocessed";
pub const TO_BACKUP: &str = "to Backup";

/// Where a location of the given kind really lives. Vaults use the chosen
/// folder itself; devices and synced folders are backed up only through a
/// `to Backup` folder inside the chosen folder (created on demand).
pub fn location_root_for(kind: &str, chosen: &Path) -> PathBuf {
    if crate::roles::normalise(kind) != crate::roles::DEVICE {
        return chosen.to_path_buf();
    }
    let already = chosen
        .file_name()
        .map(|n| n.to_string_lossy().eq_ignore_ascii_case(TO_BACKUP))
        .unwrap_or(false);
    if already {
        chosen.to_path_buf()
    } else {
        chosen.join(TO_BACKUP)
    }
}

pub fn is_standard(name: &str) -> bool {
    STANDARD_FOLDERS.iter().any(|s| s.eq_ignore_ascii_case(name))
}

fn is_untouchable(path: &Path, name: &str) -> bool {
    if name == MARKER
        || name == TRASH_DIR
        || name == crate::reformat::HELD
        || name.eq_ignore_ascii_case("$RECYCLE.BIN")
        || name.eq_ignore_ascii_case("System Volume Information")
        || name.eq_ignore_ascii_case("desktop.ini")
        || name.eq_ignore_ascii_case("Thumbs.db")
        || name.ends_with(".vbtmp")
    {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if let Ok(md) = fs::symlink_metadata(path) {
            const SYSTEM: u32 = 0x4;
            if md.file_attributes() & SYSTEM != 0 {
                return true;
            }
        }
    }
    let _ = path;
    false
}

/// Create the standard folders that are missing under `root`.
pub fn ensure_folders(root: &Path) -> Result<Vec<String>> {
    let mut created = Vec::new();
    fs::create_dir_all(root)?;
    for name in STANDARD_FOLDERS {
        let p = root.join(name);
        if !p.is_dir() {
            fs::create_dir_all(&p)?;
            created.push(name.to_string());
        }
    }
    Ok(created)
}

/// Move everything directly under `root` that is not a standard folder into
/// `Unprocessed`. Returns the names that were moved.
pub fn sweep_to_unprocessed(root: &Path) -> Result<Vec<String>> {
    let unprocessed = root.join(UNPROCESSED);
    fs::create_dir_all(&unprocessed)?;
    let mut moved = Vec::new();
    for entry in fs::read_dir(root)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name().to_string_lossy().to_string();
        let path = entry.path();
        if is_standard(&name) || is_untouchable(&path, &name) {
            continue;
        }
        let target = unique_target(&unprocessed, &name);
        if fs::rename(&path, &target).is_ok() {
            moved.push(name);
        }
    }
    Ok(moved)
}

fn unique_target(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    for n in 2..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} ({}){ext}", uuid::Uuid::new_v4()))
}

/// Vaults: make sure the standard folders exist. Nothing is moved.
pub fn ensure_root_folders(root: &Path) -> Result<LayoutReport> {
    Ok(LayoutReport {
        root: root.to_string_lossy().into(),
        created: ensure_folders(root)?,
        moved: Vec::new(),
    })
}

/// Cloud folders (OneDrive / SharePoint) only ever carry `Documents`.
pub fn ensure_cloud(root: &Path) -> Result<LayoutReport> {
    let docs = root.join("Documents");
    let mut created = Vec::new();
    if !docs.is_dir() {
        fs::create_dir_all(&docs)?;
        created.push("Documents".to_string());
    }
    Ok(LayoutReport { root: root.to_string_lossy().into(), created, moved: Vec::new() })
}

/// Devices: make sure the standard folders exist and that nothing else sits
/// next to them.
pub fn ensure_device(root: &Path) -> Result<LayoutReport> {
    let created = ensure_folders(root)?;
    let moved = sweep_to_unprocessed(root)?;
    Ok(LayoutReport {
        root: root.to_string_lossy().into(),
        created,
        moved,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_layout_creates_and_sweeps() {
        let dir = std::env::temp_dir().join(format!("vault-backup-layout-{}", uuid::Uuid::new_v4()));
        let root = location_root_for("device", &dir);
        assert_eq!(root, dir.join(TO_BACKUP));
        assert_eq!(location_root_for("device", &root), root, "already a to Backup folder");
        assert_eq!(location_root_for("source", &dir), root, "old name for device");
        assert_eq!(location_root_for("vault", &dir), dir);
        assert_eq!(location_root_for("staging", &dir), dir);
        assert_eq!(location_root_for("cloud", &dir), dir);
        assert_eq!(location_root_for("ignored", &dir), dir);
        // Things next to "to Backup" on the drive are never touched.
        fs::create_dir_all(dir.join("My Private Folder")).unwrap();
        fs::write(dir.join("My Private Folder/secret.txt"), b"s").unwrap();
        fs::write(dir.join("loose-on-drive.txt"), b"d").unwrap();
        fs::create_dir_all(root.join("Random Stuff")).unwrap();
        fs::write(root.join("Random Stuff/a.txt"), b"a").unwrap();
        fs::write(root.join("loose.pdf"), b"p").unwrap();
        fs::create_dir_all(root.join("documents")).unwrap();
        fs::write(root.join("Unprocessed-placeholder"), b"").unwrap();
        let report = ensure_device(&root).unwrap();
        assert_eq!(report.created.len(), 7, "documents already existed (case-insensitive)");
        let mut moved = report.moved.clone();
        moved.sort();
        assert_eq!(moved, vec!["Random Stuff", "Unprocessed-placeholder", "loose.pdf"]);
        assert!(root.join("Unprocessed/Random Stuff/a.txt").exists());
        assert!(root.join("Unprocessed/loose.pdf").exists());
        assert!(!root.join("loose.pdf").exists());
        assert!(dir.join("My Private Folder/secret.txt").exists(), "outside to Backup: untouched");
        assert!(dir.join("loose-on-drive.txt").exists(), "outside to Backup: untouched");
        assert!(!root.join("Unprocessed/My Private Folder").exists());
        // Vaults and staging drives get the folders only; nothing is swept.
        let vault = dir.join("vault");
        fs::create_dir_all(vault.join("Old Backup 2019")).unwrap();
        let r = ensure_root_folders(&vault).unwrap();
        assert_eq!(r.created.len(), 8);
        assert!(r.moved.is_empty() && vault.join("Old Backup 2019").exists());
        // Cloud folders only get Documents.
        let cloud = dir.join("cloud");
        let r = ensure_cloud(&cloud).unwrap();
        assert_eq!(r.created, vec!["Documents"]);
        assert!(!cloud.join("Music").exists());
        // Second sweep moves nothing, and a name clash gets a suffix.
        fs::write(root.join("loose.pdf"), b"again").unwrap();
        let again = ensure_device(&root).unwrap();
        assert_eq!(again.moved, vec!["loose.pdf"]);
        assert!(root.join("Unprocessed/loose (2).pdf").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
