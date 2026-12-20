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
    /// "device" | "staging" | "vault" | "cloud" | "ignored" (see `roles`)
    pub kind: String,
    pub root_path: String,
    /// A vault that was retired (role changed to ignored) keeps its file
    /// records so its files can be moved to another vault.
    #[serde(default)]
    pub retired_vault: bool,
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

/// A change the planner proposes for one vault. `kind` is "copy" (file is
/// missing from every vault), "replace" (vault copy is outdated) or
/// "delete" (duplicate of a newer or identical copy on another vault).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Action {
    pub id: i64,
    pub kind: String,
    pub target_location_id: String,
    pub target_name: String,
    pub target_rel: String,
    pub source_location_id: String,
    pub source_name: Option<String>,
    pub source_rel: String,
    pub size: i64,
    pub reason: String,
    /// "pending" | "approved" | "rejected" | "done" | "failed"
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewAction {
    pub kind: String,
    pub target_location_id: String,
    pub target_rel: String,
    pub source_location_id: String,
    pub source_rel: String,
    pub size: i64,
    pub reason: String,
}

/// Pending work for one target drive (a vault, the staging drive or the
/// cloud folder).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetPlan {
    pub location_id: String,
    pub name: String,
    pub kind: String,
    pub online: bool,
    pub pending: i64,
    pub approved: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlanSummary {
    pub targets: Vec<TargetPlan>,
    pub pending: i64,
    pub approved: i64,
    pub done: i64,
}

/// Which vault a standard folder's files go to (None: suggested by free space).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderVault {
    pub folder: String,
    pub location_id: Option<String>,
}

/// User preferences (stored in the settings table).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub start_with_windows: bool,
    pub close_to_tray: bool,
    pub notifications: bool,
    /// Which Sundays of the month are backup days (1-5).
    pub recommend_weeks: Vec<u8>,
    pub last_recommended: Option<String>,
}

/// A source drive that holds files waiting for a target.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecommendedSource {
    pub location_id: String,
    pub name: String,
    pub kind: String,
    pub online: bool,
    pub count: i64,
    pub bytes: i64,
}

/// A target drive with waiting changes and the drives that must be
/// connected with it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecommendedTarget {
    pub location_id: String,
    pub name: String,
    pub kind: String,
    pub online: bool,
    pub sources: Vec<RecommendedSource>,
    pub pending: i64,
    pub approved: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recommendation {
    pub today: String,
    pub backup_day: bool,
    pub next_backup_day: Option<String>,
    pub targets: Vec<RecommendedTarget>,
}

/// One backup session: approved changes applied on a connected drive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: i64,
    pub location_id: String,
    pub location_name: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: String,
    pub copied: i64,
    pub replaced: i64,
    pub erased: i64,
    pub released: i64,
    pub waiting: i64,
    pub failed: i64,
    pub bytes: i64,
}

/// Sent to the window when a drive appears, disappears or was ejected.
/// `kind`: "unknown" (drive with no registration), "attached", "detached",
/// "ejected", "eject_failed".
#[derive(Debug, Clone, Serialize)]
pub struct DriveEvent {
    pub kind: String,
    pub mount_point: String,
    pub disk: Option<DiskInfo>,
    pub location: Option<Location>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LayoutReport {
    pub root: String,
    pub created: Vec<String>,
    pub moved: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoleChange {
    pub id: i64,
    pub location_id: String,
    pub old_kind: String,
    pub new_kind: String,
    pub changed_at: String,
}
