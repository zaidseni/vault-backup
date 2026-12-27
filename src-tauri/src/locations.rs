//! Drive discovery and recognising a vault again after its drive letter
//! changed. Every registered location gets a small marker file at its root
//! so the app can find it on whatever letter Windows assigns next time.

use crate::models::*;
use anyhow::Result;
use std::path::{Path, PathBuf};
use sysinfo::Disks;

pub const MARKER: &str = ".vault-backup.json";
pub const TRASH_DIR: &str = ".vault-backup-trash";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Marker {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: Option<String>,
    pub created_at: String,
}

/// The last disk list, answered while a drive is being ejected: asking
/// Windows opens every volume for a moment, and that can block the eject.
static LAST: std::sync::Mutex<Vec<DiskInfo>> = std::sync::Mutex::new(Vec::new());

/// The connected vault that `root` lies inside, or that lies inside `root`:
/// two vaults over the same files would take each file for its own copy.
pub fn overlapping<'a>(root: &Path, vaults: impl Iterator<Item = &'a Location>) -> Option<&'a Location> {
    let whole = |p: &Path| std::fs::canonicalize(p).ok();
    let new = whole(root)?;
    vaults.filter(|l| l.kind == "vault" && l.online).find(|l| whole(Path::new(&l.root_path)).is_some_and(|r| new.starts_with(&r) || r.starts_with(&new)))
}

pub fn list_disks() -> Vec<DiskInfo> {
    if crate::eject::active() {
        if let Some(last) = LAST.lock().ok().filter(|l| !l.is_empty()) {
            return last.clone();
        }
    }
    let list = read_disks();
    if let Ok(mut l) = LAST.lock() {
        l.clone_from(&list);
    }
    list
}

fn read_disks() -> Vec<DiskInfo> {
    let disks = Disks::new_with_refreshed_list();
    let phys = crate::health::physical_disks();
    disks
        .iter()
        .map(|d| {
            let mount = d.mount_point().to_string_lossy().to_string();
            let p = crate::health::disk_at(&phys, &mount);
            DiskInfo {
                volume_serial: crate::health::volume_serial(&mount),
                hardware_id: p.and_then(|p| p.serial.clone()),
                model: p.and_then(|p| p.model.clone()),
                bus: p.map(|p| p.bus.clone()),
                windows_health: p.map(|p| p.windows_health.clone()),
                mount_point: mount,
                name: d.name().to_string_lossy().to_string(),
                total_bytes: d.total_space(),
                free_bytes: d.available_space(),
                removable: d.is_removable(),
                kind: format!("{:?}", d.kind()),
            }
        })
        .collect()
}

/// An offline location whose physical disk just showed up under `mount`
/// without its marker: the drive was formatted (or the marker deleted).
/// The owner may re-adopt it under the old record.
pub fn formatted_match<'a>(locs: &'a [Location], mount: &str, disks: &[DiskInfo]) -> Option<&'a Location> {
    let disk = disks.iter().find(|d| d.mount_point.eq_ignore_ascii_case(mount))?;
    let hw = disk.hardware_id.as_deref()?;
    if read_marker(Path::new(mount)).is_some() || read_marker(&Path::new(mount).join(crate::layout::TO_BACKUP)).is_some() {
        return None;
    }
    locs.iter().find(|l| !l.online && l.kind != "cloud" && l.hardware_id.as_deref() == Some(hw))
}

pub fn read_marker_full(root: &Path) -> Option<Marker> {
    let text = std::fs::read_to_string(root.join(MARKER)).ok()?;
    serde_json::from_str::<Marker>(&text).ok()
}

pub fn read_marker(root: &Path) -> Option<String> {
    read_marker_full(root).map(|m| m.id)
}

/// Rewrite the marker when the catalog knows a newer name or role for the
/// drive (a role changed while it was away, or an old marker without a role).
pub fn refresh_marker(root: &Path, loc: &crate::models::Location) {
    match read_marker_full(root) {
        Some(m) if m.id == loc.id && m.name == loc.name && m.kind.as_deref() == Some(loc.kind.as_str()) => {}
        Some(m) if m.id != loc.id => {}
        _ => {
            let _ = write_marker(root, &loc.id, &loc.name, &loc.kind);
        }
    }
}

pub fn write_marker(root: &Path, id: &str, name: &str, kind: &str) -> Result<()> {
    let marker = Marker {
        id: id.to_string(),
        name: name.to_string(),
        kind: Some(kind.to_string()),
        created_at: crate::db::now(),
    };
    std::fs::write(root.join(MARKER), serde_json::to_string_pretty(&marker)?)?;
    Ok(())
}

/// The disk whose mount point is the longest prefix of `path`.
pub fn disk_for<'a>(path: &Path, disks: &'a [DiskInfo]) -> Option<&'a DiskInfo> {
    let mut best: Option<&DiskInfo> = None;
    for d in disks {
        if path.starts_with(&d.mount_point)
            && best.is_none_or(|b| d.mount_point.len() > b.mount_point.len())
        {
            best = Some(d);
        }
    }
    best
}

/// The path below its drive. The letter it had may belong to no drive now:
/// that is just when it has to be looked for on the others.
fn strip_mount(path: &Path, disks: &[DiskInfo]) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    if let Some(d) = disk_for(path, disks) {
        return path.strip_prefix(&d.mount_point).ok().map(Path::to_path_buf);
    }
    let mut parts = path.components();
    match (parts.next(), parts.next()) {
        (Some(Component::Prefix(p)), Some(Component::RootDir)) if matches!(p.kind(), Prefix::Disk(_)) => Some(parts.as_path().to_path_buf()),
        _ => None,
    }
}

/// Decide whether a location is reachable right now, following it to a new
/// drive letter if needed, and refresh its volume figures.
/// Returns true when the stored root path had to change.
pub fn resolve(loc: &mut Location, disks: &[DiskInfo]) -> bool {
    let root = PathBuf::from(&loc.root_path);
    let mut changed = false;
    // Windows' number for the volume there now: another one is another drive,
    // whatever its letter.
    let stranger = match (loc.volume_serial.as_deref(), disk_for(&root, disks).and_then(|d| d.volume_serial.as_deref())) {
        (Some(was), Some(is)) => was != is,
        _ => false,
    };
    let mut online = match read_marker(&root) {
        Some(id) => id == loc.id,
        // No marker: trust the bare path only for a location that was
        // registered without one (read-only media, network share). A vault
        // registered with a marker is never confused with a stranger's drive
        // that happens to get its letter.
        None => !loc.has_marker && !stranger && root.is_dir(),
    };
    if !online {
        if let Some(rel) = strip_mount(&root, disks) {
            for d in disks {
                let candidate = Path::new(&d.mount_point).join(&rel);
                if read_marker(&candidate).as_deref() == Some(loc.id.as_str()) {
                    loc.root_path = candidate.to_string_lossy().to_string();
                    online = true;
                    changed = true;
                    break;
                }
            }
            // No marker anywhere, but the same volume (Windows' serial from
            // the last format): the marker was deleted, or the drive never
            // took one. Take it back and put the marker where it was.
            if let Some(vs) = loc.volume_serial.as_deref().filter(|_| !online) {
                let mut same = disks.iter().filter(|d| d.volume_serial.as_deref() == Some(vs));
                // Two with one serial are clones: which is it?
                if let (Some(d), None) = (same.next(), same.next()) {
                    let candidate = Path::new(&d.mount_point).join(&rel);
                    // A device whose "to Backup" was erased is still that device.
                    let own_folder = loc.kind == crate::roles::DEVICE && candidate.file_name().is_some_and(|n| n.eq_ignore_ascii_case(crate::layout::TO_BACKUP));
                    // On the computer's own disk a folder that was erased was meant to go.
                    let own_folder = own_folder && !is_system_drive(&d.mount_point);
                    if own_folder && candidate.parent().is_some_and(Path::is_dir) && !candidate.exists() {
                        let _ = std::fs::create_dir(&candidate);
                    }
                    if candidate.is_dir() && read_marker(&candidate).is_none() && (loc.kind == crate::roles::COMPUTER || write_marker(&candidate, &loc.id, &loc.name, &loc.kind).is_ok() || !loc.has_marker) {
                        eprintln!("{}: recognised by its volume at {}", loc.name, candidate.display());
                        loc.root_path = candidate.to_string_lossy().to_string();
                        online = true;
                        changed = true;
                    }
                }
            }
        }
    }
    loc.online = online;
    loc.checked = online && crate::fresh::is_checked(loc);
    if online {
        if let Some(d) = disk_for(Path::new(&loc.root_path), disks) {
            loc.total_bytes = Some(d.total_bytes as i64);
            loc.free_bytes = Some(d.free_bytes as i64);
            if !d.name.is_empty() {
                loc.volume_label = Some(d.name.clone());
            }
            for (slot, seen) in [(&mut loc.volume_serial, &d.volume_serial), (&mut loc.hardware_id, &d.hardware_id), (&mut loc.disk_model, &d.model)] {
                if seen.is_some() && *slot != *seen {
                    *slot = seen.clone();
                    changed = true;
                }
            }
        }
        loc.last_seen = Some(crate::db::now());
    }
    changed
}

fn is_system_drive(mount: &str) -> bool {
    let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    mount.trim_end_matches(['\\', '/']).eq_ignore_ascii_case(&system)
}

/// Ask the shell to eject the medium at `mount_point`: the fallback for a
/// card in a built-in reader, which has no device of its own to remove
/// (everything else goes through `eject`).
pub fn eject(mount_point: &str) -> Result<()> {
    let letter = mount_point.trim_end_matches(['\\', '/']);
    if letter.len() != 2 || !letter.ends_with(':') {
        anyhow::bail!("{mount_point} is not a drive letter");
    }
    let script = format!(
        "$d = (New-Object -ComObject Shell.Application).Namespace(17).ParseName('{letter}'); if ($d) {{ $d.InvokeVerb('Eject'); Start-Sleep -Seconds 2; if (Test-Path '{letter}\\') {{ exit 3 }} }} else {{ exit 2 }}"
    );
    let mut cmd = std::process::Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", &script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let out = cmd.output()?;
    match out.status.code() {
        Some(0) => Ok(()),
        Some(2) => anyhow::bail!("drive not found"),
        Some(3) => anyhow::bail!("the drive is still in use"),
        _ => anyhow::bail!("{}", String::from_utf8_lossy(&out.stderr).trim()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(mount: &Path, serial: &str) -> DiskInfo {
        DiskInfo { mount_point: mount.to_string_lossy().into(), volume_serial: Some(serial.into()), ..Default::default() }
    }

    /// The letter a device had last time belongs to nothing now.
    #[test]
    fn a_device_is_known_again_on_another_letter() {
        let dir = std::env::temp_dir().join(format!("vault-backup-letter-{}", uuid::Uuid::new_v4()));
        let here = dir.join("card");
        let root = here.join("to Backup");
        std::fs::create_dir_all(&root).unwrap();
        let was = |has_marker: bool| Location { id: "cam".into(), name: "Camera".into(), kind: "device".into(), root_path: r"Q:\to Backup".into(), has_marker, volume_serial: Some("1234-ABCD".into()), ..Default::default() };
        let known = |l: &Location| l.online && Path::new(&l.root_path) == root;

        write_marker(&root, "cam", "Camera", "device").unwrap();
        let mut l = was(true);
        assert!(resolve(&mut l, &[disk(&here, "OTHER")]) && known(&l), "by its marker: {}", l.root_path);
        // Without the marker, by the volume it is.
        std::fs::remove_file(root.join(MARKER)).unwrap();
        let mut l = was(true);
        resolve(&mut l, &[disk(&here, "OTHER")]);
        assert!(!l.online, "another drive is not taken for it");
        resolve(&mut l, &[disk(&here, "1234-ABCD")]);
        assert!(known(&l) && read_marker(&root).as_deref() == Some("cam"));
        // Without the whole folder.
        std::fs::remove_dir_all(&root).unwrap();
        let mut l = was(false);
        resolve(&mut l, &[disk(&here, "1234-ABCD")]);
        assert!(known(&l) && read_marker(&root).as_deref() == Some("cam"));
        // Clones, and a folder of another registration, are left alone.
        std::fs::remove_dir_all(&root).unwrap();
        let mut l = was(true);
        resolve(&mut l, &[disk(&here, "1234-ABCD"), disk(&dir, "1234-ABCD")]);
        assert!(!l.online && !root.exists());
        std::fs::create_dir_all(&root).unwrap();
        write_marker(&root, "someone else", "Other", "device").unwrap();
        resolve(&mut l, &[disk(&here, "1234-ABCD")]);
        assert!(!l.online && read_marker(&root).as_deref() == Some("someone else"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_computers_own_disk_is_told_from_the_others() {
        let system = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        assert!(is_system_drive(&format!("{system}\\")) && !is_system_drive(r"Q:\") && !is_system_drive(&format!("{system}\\card")));
    }

    #[test]
    fn a_vault_at_the_root_of_a_drive_is_looked_for_everywhere() {
        assert_eq!(strip_mount(Path::new(r"Q:\"), &[]), Some(PathBuf::new()));
        assert_eq!(strip_mount(Path::new(r"Q:\to Backup"), &[]), Some(PathBuf::from("to Backup")));
        assert_eq!(strip_mount(Path::new(r"\\server\share\x"), &[]), None);
    }
}
