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

pub fn list_disks() -> Vec<DiskInfo> {
    let disks = Disks::new_with_refreshed_list();
    disks
        .iter()
        .map(|d| DiskInfo {
            mount_point: d.mount_point().to_string_lossy().to_string(),
            name: d.name().to_string_lossy().to_string(),
            total_bytes: d.total_space(),
            free_bytes: d.available_space(),
            removable: d.is_removable(),
            kind: format!("{:?}", d.kind()),
        })
        .collect()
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

fn strip_mount(path: &Path, disks: &[DiskInfo]) -> Option<PathBuf> {
    let d = disk_for(path, disks)?;
    path.strip_prefix(&d.mount_point).ok().map(Path::to_path_buf)
}

/// Decide whether a location is reachable right now, following it to a new
/// drive letter if needed, and refresh its volume figures.
/// Returns true when the stored root path had to change.
pub fn resolve(loc: &mut Location, disks: &[DiskInfo]) -> bool {
    let root = PathBuf::from(&loc.root_path);
    let mut changed = false;
    let mut online = match read_marker(&root) {
        Some(id) => id == loc.id,
        // No marker: trust the bare path only for a location that was
        // registered without one (read-only media, network share). A vault
        // registered with a marker is never confused with a stranger's drive
        // that happens to get its letter.
        None => !loc.has_marker && root.is_dir(),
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
        }
    }
    loc.online = online;
    if online {
        if let Some(d) = disk_for(Path::new(&loc.root_path), disks) {
            loc.total_bytes = Some(d.total_bytes as i64);
            loc.free_bytes = Some(d.free_bytes as i64);
            if !d.name.is_empty() {
                loc.volume_label = Some(d.name.clone());
            }
        }
        loc.last_seen = Some(crate::db::now());
    }
    changed
}

/// Ask Windows to eject the volume at `mount_point` (works for removable
/// drives; fixed disks are refused by the shell).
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
