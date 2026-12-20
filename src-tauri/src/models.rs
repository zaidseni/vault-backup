use serde::{Deserialize, Serialize};

/// A physical disk or mounted volume as reported by the OS.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskInfo {
    pub mount_point: String,
    pub name: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub removable: bool,
    pub kind: String,
}

/// A registered backup location: a vault drive, a source device or a synced
/// cloud folder (for example a OneDrive / SharePoint library).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Location {
    pub id: String,
    pub name: String,
    /// "vault" | "source" | "cloud"
    pub kind: String,
    pub root_path: String,
    pub volume_label: Option<String>,
    pub total_bytes: Option<i64>,
    pub free_bytes: Option<i64>,
    pub last_seen: Option<String>,
    pub created_at: String,
    // Derived at request time, never stored.
    #[serde(default)]
    pub online: bool,
    #[serde(default)]
    pub file_count: i64,
    #[serde(default)]
    pub byte_count: i64,
    #[serde(default)]
    pub last_scan: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub source_location_id: String,
    #[serde(default)]
    pub source_subpath: String,
    pub dest_location_id: String,
    #[serde(default)]
    pub dest_subpath: String,
    /// "mirror" (destination becomes an exact copy, extras go to trash)
    /// or "add" (only copy new and changed files, never remove).
    pub mode: String,
    #[serde(default)]
    pub verify: bool,
    #[serde(default)]
    pub excludes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub name: String,
    pub source_location_id: String,
    pub source_subpath: String,
    pub dest_location_id: String,
    pub dest_subpath: String,
    pub mode: String,
    pub verify: bool,
    pub excludes: Vec<String>,
    pub created_at: String,
    pub last_run: Option<Run>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Run {
    pub id: i64,
    pub job_id: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    /// "running" | "done" | "done_with_errors" | "failed" | "cancelled"
    pub status: String,
    pub copied: i64,
    pub skipped: i64,
    pub deleted: i64,
    pub failed: i64,
    pub conflicts: i64,
    pub bytes_copied: i64,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartedRun {
    pub run_id: i64,
    pub op_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub id: i64,
    pub location_id: String,
    pub location_name: String,
    pub rel_path: String,
    pub size: i64,
    pub mtime: i64,
    pub hash: Option<String>,
    pub last_seen: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DupGroup {
    pub hash: String,
    pub size: i64,
    pub wasted_bytes: i64,
    pub entries: Vec<FileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DupResult {
    pub groups: Vec<DupGroup>,
    pub unhashed_candidates: i64,
    pub total_wasted: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffItem {
    pub rel_path: String,
    /// "only_source" | "only_dest" | "source_newer" | "dest_newer" | "size_differs"
    pub status: String,
    pub source_size: Option<i64>,
    pub dest_size: Option<i64>,
    pub source_mtime: Option<i64>,
    pub dest_mtime: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompareResult {
    pub only_source: i64,
    pub only_dest: i64,
    pub source_newer: i64,
    pub dest_newer: i64,
    pub size_differs: i64,
    pub same: i64,
    pub items: Vec<DiffItem>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ScanProgress {
    pub op_id: String,
    pub location_id: String,
    pub files: i64,
    pub bytes: i64,
    pub current: String,
    pub done: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct JobProgress {
    pub run_id: i64,
    pub job_id: String,
    /// "scanning" | "copying" | "mirroring"
    pub phase: String,
    pub files_done: i64,
    pub files_total: i64,
    pub bytes_done: i64,
    pub bytes_total: i64,
    pub current: String,
    pub copied: i64,
    pub skipped: i64,
    pub deleted: i64,
    pub failed: i64,
    pub conflicts: i64,
    pub done: bool,
    pub status: String,
}
