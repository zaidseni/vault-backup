use serde::{Deserialize, Serialize};

/// A physical disk or mounted volume as reported by the OS.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DiskInfo {
    pub mount_point: String,
    pub name: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub removable: bool,
    pub kind: String,
    /// Windows' volume serial (`XXXX-XXXX`), new at every format.
    #[serde(default)]
    pub volume_serial: Option<String>,
    /// The physical disk's serial number, when Windows knows it.
    #[serde(default)]
    pub hardware_id: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub bus: Option<String>,
    /// Windows' Healthy / Warning / Unhealthy flag for the disk.
    #[serde(default)]
    pub windows_health: Option<String>,
}

/// A physical disk behind a drive letter, from Windows' storage provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PhysicalDisk {
    pub mount_point: String,
    pub number: i64,
    pub serial: Option<String>,
    pub model: Option<String>,
    pub bus: String,
    pub windows_health: String,
    pub operational: String,
    pub media: String,
    pub size: i64,
}

/// What smartctl reported, reduced to the numbers that predict failure.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SmartInfo {
    pub passed: Option<bool>,
    pub temperature_c: Option<i64>,
    pub power_on_hours: Option<i64>,
    pub reallocated: Option<i64>,
    pub pending: Option<i64>,
    pub offline_uncorrectable: Option<i64>,
    pub uncorrectable: Option<i64>,
    pub command_timeouts: Option<i64>,
    pub wear_percent: Option<i64>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub device_type: Option<String>,
    pub self_test: Option<String>,
    /// The disk was asleep and left alone.
    pub standby: bool,
    pub messages: Vec<String>,
}

/// One drive's health light with its reasons and sources.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DriveHealth {
    /// green | amber | red | grey (offline) | basic (only Windows' flag, fine)
    pub light: String,
    pub reasons: Vec<String>,
    pub checked_at: String,
    pub disk: Option<PhysicalDisk>,
    pub smart: Option<SmartInfo>,
    pub smart_error: Option<String>,
    pub smartctl_available: bool,
    pub last_scan_status: Option<String>,
    pub recent_failed: i64,
    /// Windows' "needs a disk check" flag (the volume's dirty bit, set when
    /// the drive was pulled without a safe eject). Copies wait while it is on.
    pub needs_check: bool,
    /// Drive care (design v5 §7a): the last full verification, what it
    /// found, whether another is due, and how long the drive sat unplugged.
    #[serde(default)]
    pub last_verify: Option<String>,
    #[serde(default)]
    pub verified_files: i64,
    #[serde(default)]
    pub mismatches: i64,
    #[serde(default)]
    pub verify_due: bool,
    #[serde(default)]
    pub shelf_days: Option<i64>,
}

/// One SMART read, kept so the five failure predictors show as a trend.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SmartReading {
    pub at: String,
    pub temperature_c: Option<i64>,
    pub reallocated: Option<i64>,
    pub pending: Option<i64>,
    pub offline_uncorrectable: Option<i64>,
    pub uncorrectable: Option<i64>,
    pub command_timeouts: Option<i64>,
    pub power_on_hours: Option<i64>,
    pub wear_percent: Option<i64>,
    pub passed: Option<bool>,
}

/// One change the app made to a file, as the change log keeps it: what
/// happened, where, why, and whether it can still be undone (design v5 §7b).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Change {
    pub id: i64,
    pub session_id: Option<i64>,
    pub location_id: String,
    pub location_name: String,
    /// "copy" | "replace" | "delete" | "release" | "mismatch"
    pub kind: String,
    pub rel_path: String,
    pub source_location_id: String,
    pub source_name: Option<String>,
    pub source_rel: String,
    pub size: i64,
    pub reason: String,
    pub at: String,
    /// The dated trash folder that holds what this change displaced.
    pub trash_stamp: Option<String>,
    pub note: Option<String>,
    pub undone_at: Option<String>,
    pub undo_note: Option<String>,
    /// Worked out at request time: "ready" (the button), "offline"
    /// (connect the drive), "gone" (trash emptied), "undone", "none".
    #[serde(default)]
    pub undo: String,
    #[serde(default)]
    pub undo_why: String,
}

/// What undoing a session would do, before it is done.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UndoPlan {
    pub session_id: i64,
    pub location_name: String,
    pub online: bool,
    /// Changes that can be undone now, by what undoing does.
    pub put_back: i64,
    pub remove: i64,
    /// Already undone, trash emptied, or the file changed since.
    pub undone: i64,
    pub gone: i64,
    pub gone_why: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UndoReport {
    pub undone: i64,
    pub skipped: i64,
    pub failed: i64,
    pub errors: Vec<String>,
}

/// A file whose content no longer matches the checksum on record although
/// its size and date did not change: silent corruption, found by a verify.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mismatch {
    pub rel_path: String,
    pub found_at: String,
    pub expected: String,
    pub actual: String,
}

/// How well one standard folder is protected across every drive.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderProtection {
    pub folder: String,
    pub files: i64,
    pub bytes: i64,
    /// On a vault (one copy).
    pub on_vault: i64,
    pub on_vault_bytes: i64,
    /// On a vault and also in the cloud folder.
    pub second_copy: i64,
    pub second_copy_bytes: i64,
    /// Only on a device or the staging drive.
    pub unprotected: i64,
    pub unprotected_bytes: i64,
}

/// A registered backup location: a vault drive, a source device or a synced
/// cloud folder (for example a OneDrive / SharePoint library).
fn default_true() -> bool {
    true
}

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
    /// The root carries this app's marker file. Without one the bare path
    /// is trusted (read-only media, network shares); with one, only the
    /// marker identifies the drive.
    #[serde(default = "default_true")]
    pub has_marker: bool,
    pub volume_label: Option<String>,
    /// Identity beyond the marker: the volume serial (changes at format)
    /// and the disk's hardware serial (survives a format).
    #[serde(default)]
    pub volume_serial: Option<String>,
    #[serde(default)]
    pub hardware_id: Option<String>,
    #[serde(default)]
    pub disk_model: Option<String>,
    /// "HDD" | "SSD" | "NVMe" | … as Windows reports the physical disk;
    /// remembered so shelf-time advice works while the drive is away.
    #[serde(default)]
    pub disk_media: Option<String>,
    pub total_bytes: Option<i64>,
    pub free_bytes: Option<i64>,
    pub last_seen: Option<String>,
    pub created_at: String,
    // Derived at request time, never stored.
    #[serde(default)]
    pub online: bool,
    /// Listed by a scan since it was connected (see `fresh`).
    #[serde(default)]
    pub checked: bool,
    #[serde(default)]
    pub file_count: i64,
    #[serde(default)]
    pub byte_count: i64,
    #[serde(default)]
    pub last_scan: Option<String>,
    /// Files left out because their names differ only in capitals.
    #[serde(default)]
    pub twins: i64,
    /// The last scan stopped because most of the record is gone (`gone.rs`).
    #[serde(default)]
    pub gone: Option<GoneReport>,
}

/// Files on record that a scan did not find any more, for the owner to say
/// whether that was their doing (`gone.rs`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GoneReport {
    /// Which files these are; what is agreed to is this and nothing else.
    pub stamp: String,
    pub at: String,
    /// Files the scan did find.
    pub found: i64,
    pub files: i64,
    pub bytes: i64,
    /// Same name, size and date in another folder of this drive.
    pub moved: i64,
    /// Same checksum, or name and size, on record on another drive.
    pub elsewhere: i64,
    pub nowhere: i64,
    pub nowhere_bytes: i64,
    /// By top folder ("" for the drive itself).
    pub folders: Vec<GoneFolder>,
    /// The largest files with no other copy on record.
    pub examples: Vec<GoneFile>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GoneFolder {
    pub folder: String,
    pub files: i64,
    pub bytes: i64,
    pub nowhere: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GoneFile {
    pub rel_path: String,
    pub size: i64,
}

/// A file with a namesake in other capitals (`twins.rs`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Twin {
    pub rel_path: String,
    pub size: i64,
    pub mtime: i64,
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
    /// What to do when the destination already has the file: ask,
    /// newer_wins (default), replace_all, skip_existing, keep_both.
    #[serde(default = "default_conflict")]
    pub on_conflict: String,
}

pub fn default_conflict() -> String {
    "newer_wins".to_string()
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
    pub on_conflict: String,
    pub created_at: String,
    pub last_run: Option<Run>,
}

/// One side of a conflict, for the question put to the user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFacts {
    pub path: String,
    pub size: i64,
    pub mtime: i64,
}

/// "This file is already there: replace, skip or keep both?"
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictQuestion {
    pub id: String,
    pub op_id: String,
    pub rel: String,
    pub incoming: FileFacts,
    pub existing: FileFacts,
    pub existing_newer: bool,
    /// Files still to decide after this one.
    pub remaining: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictAnswer {
    /// replace | skip | keep_both | cancel
    pub choice: String,
    #[serde(default)]
    pub apply_to_all: bool,
}

/// A running or paused operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpState {
    pub key: String,
    pub paused: bool,
    /// A conflict question of this operation is waiting for the user.
    #[serde(default)]
    pub waiting: bool,
    /// Not begun: it follows the scans of these drives (ids).
    #[serde(default)]
    pub after: Vec<String>,
}

/// What the computer does when everything is done (`finish.rs`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FinishState {
    /// "none" | "sleep" | "hibernate" | "shutdown"
    pub action: String,
    /// Shut down even when another program has unsaved work.
    pub force: bool,
    /// "off" | "idle" (nothing has run yet) | "working" | "settling" | "countdown"
    pub phase: String,
    /// Seconds left of the countdown.
    pub seconds: u64,
    /// The actions this computer can do.
    pub options: Vec<String>,
    /// What has finished since the choice was made.
    pub lines: Vec<FinishLine>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FinishLine {
    pub key: String,
    pub text: String,
    pub bad: bool,
}

/// What ran before the computer turned itself off, shown the next time.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FinishReport {
    pub action: String,
    pub at: String,
    pub lines: Vec<FinishLine>,
    pub error: Option<String>,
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

// ------------------------------------------------------------- the Library

/// One drive's share of a Library row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Holder {
    pub location_id: String,
    pub files: i64,
    pub bytes: i64,
}

/// One row of the Library: a folder or a file, merged across every drive.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LibNode {
    pub name: String,
    /// Path inside the standard layout, with `/`.
    pub path: String,
    pub is_dir: bool,
    /// Distinct paths underneath (1 for a file).
    pub files: i64,
    pub bytes: i64,
    /// Newest modification time underneath (seconds).
    pub mtime: i64,
    /// Extension family; empty for folders.
    pub family: String,
    /// Paths with a copy on a vault.
    pub on_vault: i64,
    /// Of those, paths also in the cloud folder.
    pub in_cloud: i64,
    /// Paths only on a device or the staging drive.
    pub only_source: i64,
    /// Paths whose vault copy has a checksum.
    pub hashed: i64,
    /// Files only: extra copies inside one of its drives or on another vault.
    pub extra_copies: i64,
    pub holders: Vec<Holder>,
}

/// How the files found are ordered: by a column, or (none) the best fit first.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchSort {
    /// "" | name | folder | size | mtime | where | prot
    #[serde(default)]
    pub col: String,
    #[serde(default)]
    pub down: bool,
}

/// One file a search found.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchRow {
    #[serde(flatten)]
    pub node: LibNode,
    /// The letters of `path` that were searched for: from, up to (UTF-16).
    pub marks: Vec<(u32, u32)>,
    /// It is a file on this computer, not on a drive.
    pub computer: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchResult {
    /// The first of them, in the order asked for.
    pub rows: Vec<SearchRow>,
    pub total: usize,
    /// Nothing was found, and a near spelling finds something.
    pub instead: Option<Instead>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Instead {
    pub query: String,
    pub files: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FamilyStat {
    pub family: String,
    pub files: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderView {
    pub path: String,
    /// The folder itself: totals and protection.
    pub summary: LibNode,
    pub families: Vec<FamilyStat>,
    pub children: Vec<LibNode>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderBytes {
    pub folder: String,
    pub files: i64,
    pub bytes: i64,
}

/// Files on a vault under a folder that is assigned to another vault.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Misplaced {
    pub folder: String,
    pub files: i64,
    pub bytes: i64,
    pub assigned_to: String,
    pub assigned_name: String,
}

/// Space on one vault (or the staging drive) and what would free some.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DriveSpace {
    pub location_id: String,
    pub name: String,
    pub kind: String,
    pub online: bool,
    pub total_bytes: Option<i64>,
    pub free_bytes: Option<i64>,
    pub used_files: i64,
    pub used_bytes: i64,
    pub by_folder: Vec<FolderBytes>,
    /// Extra copies inside this drive (by checksum).
    pub dup_files: i64,
    pub dup_wasted: i64,
    /// Erases and releases waiting in Pending for this drive.
    pub pending_files: i64,
    pub pending_bytes: i64,
    pub misplaced: Vec<Misplaced>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SpaceReport {
    pub drives: Vec<DriveSpace>,
}

/// How duplicates are grouped and which copy is kept (design v4 §7).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DedupOptions {
    /// "within": extra copies inside one vault; "vaults": the same file on two vaults.
    #[serde(default)]
    pub scope: String,
    /// Words that must all be in the path of one copy or the other.
    #[serde(default)]
    pub words: String,
    /// Of duplicates: the kind, type and date of the copy that would go and
    /// the drive it is on; the folder may be either copy's.
    #[serde(default)]
    pub filter: SearchFilter,
    /// "same" | "likely"; empty for both.
    #[serde(default)]
    pub proof: String,
    /// "new" (no erase asked for) | "asked" | "kept" (refused earlier) |
    /// "open" (the owner has not decided, also when an erase is proposed).
    #[serde(default)]
    pub state: String,
}

/// Duplicates to erase: a folder pair, or some of its files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DupPick {
    pub key: String,
    /// Paths of the copies that go; all that the filters show when missing.
    #[serde(default)]
    pub files: Option<Vec<String>>,
    /// `DupPair::stamp` as it was shown: another row now is refused.
    #[serde(default)]
    pub stamp: Option<String>,
}

/// What a "clean up" of duplicates set going.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cleaning {
    pub files: i64,
    pub bytes: i64,
    /// Drives it is under way on.
    pub started: Vec<String>,
    /// Names of drives that have to be connected first.
    pub missing: Vec<String>,
}

/// A folder (or file) as Home shows it: one state per file, added up
/// (docs/DESIGN-v9-folders.md).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderRow {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub files: i64,
    pub bytes: i64,
    pub safe: i64,
    /// On a device or the staging drive, on no vault.
    pub new: i64,
    /// A vault has an older version.
    pub changed: i64,
    /// Bytes of the new and the changed ones.
    pub open_bytes: i64,
    /// The vault's version is the newer one.
    pub older: i64,
    /// Approved: under way, or waiting for a drive.
    pub going: i64,
    /// Not backed up because the owner said so.
    pub here: i64,
    /// Missing since the last scan, with no other copy on record.
    pub gone: i64,
    /// A vault's copy no longer matches its checksum.
    pub damaged: i64,
    /// Of the new and changed ones, those "Back up" can start.
    pub ready: i64,
    /// This very folder was set to stay where it is.
    pub kept_here: bool,
    pub holders: Vec<Holder>,
    /// Where the new and changed ones go.
    pub goes_to: Vec<Holder>,
    /// Drives to connect for them, and for those under way.
    pub needs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FolderTree {
    pub path: String,
    pub sum: FolderRow,
    pub rows: Vec<FolderRow>,
    pub truncated: bool,
}

/// Files with a second copy that could go, by the folder of that copy.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TwiceRow {
    pub folder: String,
    /// "within" one vault | on two "vaults": where Clean up shows them.
    pub scope: String,
    pub files: i64,
    pub bytes: i64,
}

/// What a scan found in one folder of one drive since last time.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewsRow {
    pub location_id: String,
    pub folder: String,
    /// "new" | "changed" | "gone" | "moved"
    pub what: String,
    pub files: i64,
    pub bytes: i64,
    /// Gone: with no other copy on record. New and changed: on no vault yet.
    pub open: i64,
    /// New and changed: those "Back up" can start.
    pub ready: i64,
    /// Approved already: under way, or waiting for a drive.
    pub going: i64,
    /// Moved: the folder they were in, when it is one.
    pub from: String,
    /// Moved: files a vault still has in the old folder.
    pub follow: i64,
    /// Drives that have them, or that they go to.
    pub places: Vec<String>,
    pub names: Vec<String>,
    /// The scan before the one that found it.
    pub since: Option<String>,
}

/// A folder whose copies are there on purpose.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LeftFolder {
    pub location_id: String,
    pub name: String,
    pub folder: String,
}

/// What a "keep on" choice did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KeptOn {
    /// Files that stay on a drive that has them.
    pub files: i64,
    /// Files that are copied to the chosen drive first.
    pub copies: i64,
    pub bytes: i64,
    /// Left as they were: another file has their place on that drive.
    pub blocked: i64,
}

/// Space on one vault, as last seen.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DriveRoom {
    pub location_id: String,
    pub name: String,
    pub online: bool,
    pub total_bytes: Option<i64>,
    pub free_bytes: Option<i64>,
    /// Planned copies on their way there.
    pub incoming: i64,
}

/// Duplicates of one file type.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DupType {
    /// Without the dot, lower case.
    pub ext: String,
    pub files: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DupSample {
    pub keep_rel: String,
    pub other_rel: String,
    pub size: i64,
    pub keep_mtime: i64,
    pub other_mtime: i64,
    /// "same" (checksums match) | "likely" (not both read in full yet)
    pub proof: String,
    /// An erase is waiting or approved.
    pub asked: bool,
}

/// Which copy of a duplicate stays, after the choices made for two folders
/// and the vaults folders are assigned to (see `keep`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct KeepRule {
    /// Vault ids, the first one is kept before the others.
    pub order: Vec<String>,
    /// What is still tied: the newest copy instead of the oldest.
    pub newest: bool,
}

/// A folder that holds different files under the same names on two vaults.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VersionPair {
    pub key: String,
    pub folder: String,
    pub a_location_id: String,
    pub a_name: String,
    pub b_location_id: String,
    pub b_name: String,
    pub files: i64,
    pub a_newer: i64,
    pub b_newer: i64,
    /// Of those, files with an erase already asked for.
    pub asked: i64,
    pub sample: Vec<VersionFile>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VersionFile {
    pub rel: String,
    pub a_size: i64,
    pub a_mtime: i64,
    pub b_size: i64,
    pub b_mtime: i64,
}

/// Every duplicate between one keeper folder and one other folder, as one row.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DupPair {
    pub key: String,
    pub keep_location_id: String,
    pub keep_name: String,
    pub keep_folder: String,
    pub other_location_id: String,
    pub other_name: String,
    pub other_folder: String,
    /// Extra copies that would be erased.
    pub files: i64,
    pub bytes: i64,
    /// Of those, copies only likely to be the same.
    pub likely: i64,
    /// The owner chose this side for these two folders.
    pub chosen: bool,
    /// The same content under different names: goes only file by file.
    pub renamed: bool,
    /// The drive these files are copied to first; none of the two stays.
    pub going_to: Option<String>,
    /// Of those, erases already waiting or approved in Pending.
    pub proposed: i64,
    pub proposed_bytes: i64,
    /// Of those, the ones approved: under way, or waiting for a drive.
    pub approved: i64,
    /// Copies the owner refused to erase earlier (left alone).
    pub rejected: i64,
    /// Stands for exactly these files.
    pub stamp: String,
    pub sample: Vec<DupSample>,
}

// ------------------------------------------------------------ backup rules

/// One folder of a freshly scanned device.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceFolder {
    pub folder: String,
    pub files: i64,
    pub bytes: i64,
    pub waiting_files: i64,
    pub waiting_bytes: i64,
    /// "none" | "proposed" | "active" | "dismissed"
    pub rule_status: String,
    pub reason: String,
    pub target_location_id: Option<String>,
    pub target_name: Option<String>,
    pub target_online: bool,
}

/// Copies the planner has lined up from a device to one target.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TargetSummary {
    pub location_id: String,
    pub name: String,
    pub kind: String,
    pub online: bool,
    pub files: i64,
    pub bytes: i64,
}

/// What a device needs after its scan: the hierarchy prompt's facts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeviceReport {
    pub location: Location,
    pub folders: Vec<DeviceFolder>,
    pub waiting_files: i64,
    pub waiting_bytes: i64,
    pub targets: Vec<TargetSummary>,
    /// The staging (transit) drive, when one is registered.
    pub staging: Option<TargetSummary>,
    /// Folders without an accepted rule.
    pub new_rules: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuleRun {
    pub approved: i64,
    pub target_location_id: Option<String>,
    pub target_name: Option<String>,
    pub op_id: Option<String>,
    pub message: String,
}

/// One line of a drive's history (scans, sessions, rule runs, jobs, roles).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DriveEventRow {
    pub at: String,
    pub kind: String,
    pub text: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DupReport {
    pub pairs: Vec<DupPair>,
    /// Duplicate groups behind the pairs.
    pub groups: i64,
    /// Extra copies in all pairs, listed or not.
    pub total_files: i64,
    /// The file types among them, most space first (the type filter itself
    /// left out, so that another type can be added to it).
    pub types: Vec<DupType>,
    pub total_wasted: i64,
    /// Files whose size, start and end match another vault file, not read in
    /// full yet: all of them, and those on vaults connected now.
    pub likely: i64,
    pub likely_here: i64,
    pub likely_here_bytes: i64,
    pub truncated: bool,
    /// Extra copies with another name than the one that stays: in the pairs,
    /// not in the totals above.
    pub renamed_files: i64,
    pub renamed_bytes: i64,
    /// Files with different names that look alike and were not read in full:
    /// not listed.
    pub renamed_unread: i64,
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
    /// How many files the scan expects (the previous scan's count, or the
    /// number of candidates); 0 when there is nothing to go by.
    pub expected_files: i64,
    pub current: String,
    pub done: bool,
    pub error: Option<String>,
    /// Verify scans: files read back and compared, and how many differed.
    #[serde(default)]
    pub verified: i64,
    #[serde(default)]
    pub mismatches: i64,
    /// "looking" | "writing" | "comparing" | "waiting" | "checksumming" | "verifying"; empty until the first report.
    #[serde(default)]
    pub phase: String,
    /// The checksum phase: files and bytes done of those to read.
    #[serde(default)]
    pub hash_done: i64,
    #[serde(default)]
    pub hash_total: i64,
    #[serde(default)]
    pub hash_bytes_done: i64,
    #[serde(default)]
    pub hash_bytes_total: i64,
    /// The letter of the drive other work has, while waiting for it.
    #[serde(default)]
    pub drive: String,
    /// Bytes per second over the last seconds; 0 until known.
    #[serde(default)]
    pub rate: i64,
    /// Seconds the checksum phase still needs at that rate.
    #[serde(default)]
    pub eta_secs: Option<i64>,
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
    /// Approved changes given back because a file is not what was approved.
    pub returned: i64,
    pub done: bool,
    pub status: String,
    /// Bytes per second over the last seconds; 0 until known.
    pub rate: i64,
    pub eta_secs: Option<i64>,
    /// All there is to do: bytes to copy and bytes to read back.
    pub work_done: i64,
    pub work_total: i64,
    /// The file it is at.
    pub current_size: i64,
    pub current_done: i64,
    /// What it is doing, or why nothing moves: "" (copying) | "checking" |
    /// "busy" (other work has `drive`) | "gone" (`drive` went away) | "quiet"
    /// (the drive does not answer).
    pub step: String,
    /// A drive letter, `E:\`.
    pub drive: String,
    /// Copies started by hand: the folder they go to, whether the originals
    /// go, and what was chosen (the first ones).
    pub to: String,
    pub moving: bool,
    pub items: Vec<ProgressItem>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProgressItem {
    pub name: String,
    pub is_dir: bool,
}

/// How much was chosen to copy.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Measure {
    pub files: i64,
    pub bytes: i64,
    /// Looking further would take too long: at least this much.
    pub more: bool,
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
    /// "pending" | "scheduled" | "approved" | "rejected" | "done" | "failed"
    /// | "void" (approved once, no longer holds)
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub note: Option<String>,
    /// The routine that planned it, if one did.
    #[serde(default)]
    pub routine_id: Option<String>,
    /// For a scheduled erase: not carried out before this time.
    #[serde(default)]
    pub due_at: Option<String>,
    /// For an erase, what is known of the two files: "same" (checksums
    /// match), "likely" (not read in full yet), "different" (another version)
    /// or "". "in_way": a planned copy that would replace a different file.
    #[serde(default)]
    pub proof: String,
    /// Why an approval was taken back: "changed" | "in_way" | "gone" | "moved" |
    /// "different" | "confirm" (see `approvals`).
    #[serde(default)]
    pub fault: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct NewAction {
    pub kind: String,
    pub target_location_id: String,
    pub target_rel: String,
    pub source_location_id: String,
    pub source_rel: String,
    pub size: i64,
    pub reason: String,
    pub routine_id: Option<String>,
    pub due_at: Option<String>,
    pub proof: String,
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
    /// Pending and approved changes by kind, for the one-line sentence on
    /// the Back up page ("312 to copy, 2 to update, 7 to erase").
    pub copies: i64,
    pub copy_bytes: i64,
    pub replaces: i64,
    pub erases: i64,
    pub releases: i64,
    pub conflicts: i64,
    /// Changes of routines that act without asking, waiting for their trigger.
    pub scheduled: i64,
    pub scheduled_bytes: i64,
    /// Approved changes whose drives are all here and scanned.
    pub ready: i64,
    pub ready_bytes: i64,
    /// What the other approved ones wait for.
    pub waiting_for: Vec<WaitingFor>,
    /// Approved once, no longer valid.
    pub void: i64,
}

/// Approved changes that wait for the same thing: drives, or a day.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WaitingFor {
    pub what: String,
    pub files: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DriveRef {
    pub location_id: String,
    pub name: String,
    pub kind: String,
}

/// Approvals that no longer hold, for one reason.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FaultCount {
    /// "changed" | "in_way" | "gone" | "moved" | "different" | "confirm"
    pub kind: String,
    pub files: i64,
    /// A few of them, with the reason in words.
    pub sample: Vec<String>,
}

/// What approved work the drives that just came allow (see `ready`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReadyReport {
    pub drives: Vec<DriveRef>,
    pub ready: i64,
    pub copies: i64,
    pub copy_bytes: i64,
    pub moves: i64,
    pub erases: i64,
    /// Drives the ready changes are written to.
    pub targets: Vec<String>,
    pub waiting: Vec<WaitingFor>,
    pub faults: Vec<FaultCount>,
    /// Proposals on the drives that came, not decided yet.
    pub to_decide: i64,
    /// The drive whose list to open for a look.
    pub review: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlanSummary {
    pub targets: Vec<TargetPlan>,
    pub pending: i64,
    pub approved: i64,
    pub scheduled: i64,
    pub done: i64,
    pub void: i64,
}

/// The review: what is asked, and the room on the vaults for another answer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewList {
    pub folders: Vec<ReviewFolder>,
    pub rooms: Vec<DriveRoom>,
}

/// What the owner has decided and is not done yet (see `scheduled`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduledView {
    pub groups: Vec<ScheduledGroup>,
    /// Decided once; a file changed, moved or went, or it failed.
    pub trouble: Vec<ReviewFolder>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScheduledGroup {
    /// Drives (or scans, or a day), as text; empty when it can start.
    pub waits_for: String,
    /// Of a routine that acts without asking.
    pub by_itself: bool,
    pub files: i64,
    pub bytes: i64,
    pub folders: Vec<ReviewFolder>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Cancelled {
    pub changes: i64,
    /// Of those, proposals of the app that are open again under Back up.
    pub proposed: i64,
    /// For the undo.
    pub token: i64,
}

/// One row of the review: the changes of one folder, with every place it is
/// in (docs/PROJECT.md, section 7).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewFolder {
    pub key: String,
    /// The kind of the change; "duplicate" for true copies of which one stays.
    pub kind: String,
    /// Takes its own click: never part of a bulk approval.
    pub careful: bool,
    /// As in `Action`; "likely" when one of the files is only that.
    pub proof: String,
    pub routine_id: Option<String>,
    /// Of duplicates every place; else the target, then the other side.
    pub places: Vec<ReviewPlace>,
    /// The place in `places` that keeps the files; -1 when they differ.
    pub stays: i64,
    pub recommended: i64,
    /// One of the places holds nothing but these files.
    pub whole: bool,
    /// All places hold exactly the same files under the same names.
    pub same: bool,
    /// Why, when it is the same for every file.
    pub reason: String,
    pub bytes: i64,
    pub files: Vec<ReviewFile>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewPlace {
    pub location_id: String,
    pub name: String,
    /// Empty for files at the top of the drive.
    pub folder: String,
    /// For erases, how many files that folder holds in all (else 0).
    pub files: i64,
    /// Nothing there yet: the files are copied to it first.
    pub coming: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReviewFile {
    pub id: i64,
    /// The other changes this decision is made of.
    pub more: Vec<i64>,
    /// Path below the row's folder in the first place.
    pub name: String,
    /// The same in every place, when they differ.
    pub names: Vec<String>,
    pub size: i64,
    pub family: String,
    pub status: String,
    pub note: Option<String>,
    /// Why its approval was taken back, if it was.
    pub fault: Option<String>,
    pub reason: Option<String>,
    pub updated_at: String,
    pub stays: i64,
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
    /// Copy engine (docs/DESIGN-v3-draft.md §4.5).
    pub verify_copies: bool,
    pub copy_parallel: u32,
    pub unbuffered_over_mb: u32,
    /// Default conflict policy for manual copies and new jobs.
    pub default_conflict: String,
    /// Days a trash batch is kept before automatic purge; 0 = only by hand.
    pub trash_keep_days: u32,
    pub pause_auto_scans: bool,
    /// Hold a system-required power request while something runs, so a
    /// laptop does not sleep mid-backup.
    #[serde(default = "default_true")]
    pub keep_awake: bool,
    /// "system" | "dark" | "light".
    #[serde(default = "default_theme")]
    pub theme: String,
    /// Text size in percent (90-130).
    #[serde(default = "default_scale")]
    pub ui_scale: u32,
    /// Months between full verifications of a vault (every file read back
    /// against its checksum); 0 = only by hand.
    #[serde(default = "default_verify_months")]
    pub verify_months: u32,
    /// Claude may look at the record and suggest changes (`claude.rs`).
    #[serde(default)]
    pub claude: bool,
    /// Folders it does not see.
    #[serde(default)]
    pub claude_hidden: Vec<HiddenFolder>,
}

/// A folder of a drive, with everything below; the whole drive when empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HiddenFolder {
    pub location_id: String,
    pub folder: String,
}

/// Something Claude suggests, and what the owner said to it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Suggestion {
    pub id: i64,
    /// "erase" (extra copies) | "copy" | "move"
    pub kind: String,
    pub title: String,
    pub why: String,
    /// "open" | "agreed" | "declined"
    pub status: String,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub files: i64,
    pub bytes: i64,
    /// Not both read in full yet.
    pub likely: i64,
    /// Files that did not hold any more when the owner agreed.
    pub left_out: i64,
    /// The drives the files are on, and those of the copies that stay or of
    /// the place they go to.
    pub on: Vec<String>,
    pub other: Vec<String>,
    /// Copy, move: the folder there that all of them go below.
    pub folder: String,
    /// "claude", or "app" for the program's own rules.
    pub maker: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BoardPart {
    pub files: i64,
    pub bytes: i64,
}

/// A kind of files over all drives, by how it stands.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BoardKind {
    pub key: String,
    pub safe: BoardPart,
    /// Approved, not done.
    pub waiting: BoardPart,
    pub open: BoardPart,
    /// Left where it is on purpose.
    pub here: BoardPart,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BoardWeek {
    pub from: String,
    pub files: i64,
    pub bytes: i64,
}

/// Files that wait, on their way over a card of the map.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BoardFlow {
    pub from: String,
    pub routine_id: Option<String>,
    pub to: String,
    pub files: i64,
    pub bytes: i64,
    pub approved: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Board {
    pub kinds: Vec<BoardKind>,
    pub weeks: Vec<BoardWeek>,
    pub flows: Vec<BoardFlow>,
}

/// Tidy: switched on at all, sorts left out, sorts whose files keep their names.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TidySettings {
    pub on: bool,
    pub off: Vec<String>,
    pub names_off: Vec<String>,
}

/// A subfolder of the system, with an example of a name before and after.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TidySort {
    pub key: String,
    pub folder: String,
    pub label: String,
    pub from: String,
    pub to: String,
}

/// What would go into one subfolder.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TidyGroup {
    pub key: String,
    pub files: i64,
    pub bytes: i64,
    pub renamed: i64,
    /// Drives that are away: it is done when they are back.
    pub needs: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TidyFile {
    pub rel: String,
    pub to: String,
    pub size: i64,
    pub on: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TidyPick {
    pub rel: String,
    pub to: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TidyView {
    pub settings: TidySettings,
    pub sorts: Vec<TidySort>,
    pub groups: Vec<TidyGroup>,
    /// Loose files the rules have no answer for.
    pub unknown: i64,
    /// Drives that take no changes now, and why.
    pub left_out: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SuggestedFile {
    pub drive: String,
    pub rel: String,
    pub size: i64,
    pub other_drive: String,
    pub other_rel: String,
    pub likely: bool,
}

/// What *Agree* did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SuggestionTaken {
    pub files: i64,
    pub bytes: i64,
    pub left_out: i64,
    pub why: String,
}

/// The connection for Claude, for Settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClaudeState {
    /// The program Claude starts.
    pub program: String,
    pub listening: bool,
    pub error: Option<String>,
    /// Claude's last request.
    pub last: Option<String>,
}

fn default_verify_months() -> u32 {
    6
}

fn default_theme() -> String {
    "system".to_string()
}

fn default_scale() -> u32 {
    100
}

/// Facts about the catalog and the app's data folder, for Settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogInfo {
    pub data_dir: String,
    pub catalog_path: String,
    pub catalog_bytes: i64,
    pub files: i64,
    pub locations: i64,
    pub actions_pending: i64,
    pub actions_approved: i64,
    pub actions_done: i64,
    pub scans: i64,
    pub sessions: i64,
    pub runs: i64,
    pub worker_temp_files: i64,
    pub worker_temp_bytes: i64,
    pub quarantined_catalogs: i64,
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

/// One exact copy pair, for the administrator worker.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CopyItem {
    pub src: String,
    pub dst: String,
    pub size: i64,
    pub mtime: i64,
    /// Size and date of what stood at the destination, if anything did, and
    /// the serial numbers of both volumes: the answer to the question can be
    /// hours away.
    #[serde(default)]
    pub was: Option<(i64, i64)>,
    #[serde(default)]
    pub volumes: (Option<String>, Option<String>),
}

/// Files an operation could not write because Windows refused access; the
/// user may retry just these as administrator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeniedFiles {
    pub op_id: String,
    pub items: Vec<CopyItem>,
    pub is_move: bool,
    pub verify: bool,
    pub trash_root: String,
}

/// What the drive tools panel shows for one drive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveToolsInfo {
    pub letter: String,
    pub root: String,
    pub name: String,
    pub label: String,
    pub file_system: String,
    pub total_bytes: i64,
    pub free_bytes: i64,
    pub removable: bool,
    pub can_convert: bool,
    /// Reasons the tools are refused; empty means allowed.
    pub blockers: Vec<String>,
    /// What the app uses it for. Such a drive is formatted by a job that
    /// brings its files to safety first.
    #[serde(default)]
    pub registered: Vec<String>,
}

/// A registered drive that is being formatted (see `reformat.rs`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Reformat {
    pub id: String,
    pub location_id: String,
    pub name: String,
    /// Where it is, `E:\`.
    pub root: String,
    pub serial: String,
    pub new_serial: Option<String>,
    pub hardware_id: Option<String>,
    /// Windows' name for the partition, which a format does not change.
    pub volume: String,
    pub total_bytes: i64,
    /// The drive the files wait on.
    pub holder_id: Option<String>,
    pub fs: String,
    pub old_fs: String,
    pub label: String,
    pub quick: bool,
    /// The files come back afterwards.
    pub keep: bool,
    /// "saving" (files go to the other drive) | "short" (files are only here
    /// and have nowhere to go yet) | "ready" (waits for the name to be typed)
    /// | "formatting" | "back" (files return) | "done" | "left" (over, but the
    /// drive with the copies was away).
    pub state: String,
    pub files: i64,
    pub bytes: i64,
    /// Files still to go the way of this state.
    pub left_files: i64,
    pub left_bytes: i64,
    /// Why it stopped.
    pub note: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReformatAsk {
    pub location_id: String,
    pub fs: String,
    pub label: String,
    pub quick: bool,
    pub keep: bool,
    pub holder_id: Option<String>,
}

/// One row of the Files page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: i64,
    pub mtime: i64,
    pub hidden: bool,
    /// Set when the entry is a registered location (root listing).
    pub location_id: Option<String>,
    /// On a drive that is not connected: shown from the catalog.
    #[serde(default)]
    pub away: bool,
    /// Files in a folder and below it, by the last scan (`size` is theirs);
    /// `None` when that is not known.
    #[serde(default)]
    pub files: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirListing {
    pub path: String,
    pub parent: Option<String>,
    pub entries: Vec<DirEntry>,
    /// The name of the drive, when it is not connected.
    #[serde(default)]
    pub away: Option<String>,
    /// Free on the drive this folder is on.
    #[serde(default)]
    pub free: Option<i64>,
}

/// What became of a copy or move planned by hand (see `planned`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlannedReport {
    pub planned: i64,
    /// Another file is at the destination: these wait for a decision.
    pub conflicts: i64,
    pub already: i64,
    pub bytes: i64,
    /// Drives to connect.
    pub needs: Vec<String>,
    pub skipped: Vec<String>,
    /// More than was free on the destination when it was last here.
    pub short: bool,
    pub target_location_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilesErrors {
    pub op_id: String,
    pub errors: Vec<String>,
}

/// One dated folder in a drive's trash.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrashBatch {
    /// Folder (relative to the drive root) whose trash this is; "" at the root.
    pub base: String,
    pub stamp: String,
    pub files: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TrashReport {
    pub restored: i64,
    pub skipped: i64,
    pub purged: i64,
    pub failed: i64,
    pub bytes: i64,
    pub errors: Vec<String>,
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

/// Answer to a safe disconnect: started, or a copy is running and the owner
/// has to say what happens to it.
#[derive(Debug, Clone, Default, Serialize)]
pub struct DisconnectStart {
    pub started: bool,
    /// Everything that leaves with the drive (a dock carries several).
    pub drives: Vec<String>,
    /// Copies running on them.
    pub writing: usize,
}

/// `phase`: "stopping", "waiting", "refreshing", "ejecting", "blocked", then
/// one of "ejected", "failed", "cancelled".
#[derive(Debug, Clone, Default, Serialize)]
pub struct EjectProgress {
    pub location_id: String,
    pub phase: String,
    pub message: String,
    pub drives: Vec<String>,
    pub blockers: Vec<crate::eject::Blocker>,
}

/// Sent to the window when a drive appears, disappears or was ejected.
/// `kind`: "unknown" (drive with no registration), "attached", "detached",
/// "ejected".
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

// ---------------------------------------------------------------- routines

/// Where a routine looks (design v6 §3.1).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Scope {
    /// One registered drive, or None for every drive of `location_kind`.
    #[serde(default)]
    pub location_id: Option<String>,
    /// "device" | "vault" | "staging" | "cloud" | "any" (when no id).
    #[serde(default)]
    pub location_kind: Option<String>,
    /// "any" | "top" (first folder, standard or not) | "named" (a folder by
    /// name anywhere in the tree, glob allowed) | "path" (a full path).
    #[serde(default)]
    pub folder_kind: Option<String>,
    #[serde(default)]
    pub folder: String,
    /// Everything under the folder (default) or only its direct files.
    #[serde(default = "default_true")]
    pub recursive: bool,
}

/// Which files, all conditions together (design v6 §3.2).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Match {
    /// Families from `library::FAMILIES`: photos, video, audio, documents, archives, other.
    #[serde(default)]
    pub kinds: Vec<String>,
    /// Extensions without the dot, lower case; any of them.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Subfolders of the sorting system (`tidy::SORTS`); any of them.
    #[serde(default)]
    pub sorts: Vec<String>,
    /// "starts" | "ends" | "contains" | "glob", against the file name.
    #[serde(default)]
    pub name_op: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub min_bytes: Option<i64>,
    #[serde(default)]
    pub max_bytes: Option<i64>,
    /// Last modified more than / less than this many days ago.
    #[serde(default)]
    pub older_than_days: Option<i64>,
    #[serde(default)]
    pub newer_than_days: Option<i64>,
    /// RFC 3339 or YYYY-MM-DD bounds on the modified time.
    #[serde(default)]
    pub modified_before: Option<String>,
    #[serde(default)]
    pub modified_after: Option<String>,
    /// "only_here" | "on_vault" | "two_vaults" | "staged_and_vault".
    #[serde(default)]
    pub copies: Option<String>,
    /// "verified" (a copy on a vault with the same checksum) | "none" (no checksum yet).
    #[serde(default)]
    pub checksum: Option<String>,
    #[serde(default)]
    pub include_hidden: bool,
    /// Names or globs left out (the old rule's exclusions).
    #[serde(default)]
    pub excludes: Vec<String>,
}

/// What the routine does (design v6 §3.3). Built in M18: keep, skip,
/// prefer, cloud, erase. Later: mirror, move, release, verify, flag.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RoutineAction {
    pub kind: String,
    /// "named" (target_location_id) | "assigned" | "free_space".
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub target_location_id: Option<String>,
    /// Erase: days after a file's last change before it is due.
    #[serde(default)]
    pub after_days: Option<i64>,
    #[serde(default)]
    pub every_months: Option<i64>,
}

/// When it runs (design v6 §3.4); `triggers` carries it out.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Trigger {
    /// "connected" | "backup_days" | "after_scan" | "at_time" | "low_space" | "manual".
    pub kind: String,
    #[serde(default)]
    pub time: Option<String>,
    #[serde(default)]
    pub under_gb: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Routine {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub position: i64,
    pub scope: Scope,
    #[serde(rename = "match")]
    pub matcher: Match,
    pub action: RoutineAction,
    pub trigger: Trigger,
    pub ask_first: bool,
    /// "suggested" | "active" | "paused" | "dismissed"
    pub status: String,
    pub reason: String,
    pub last_run: Option<String>,
    /// When its trigger last opened (or was set).
    #[serde(default)]
    pub last_fired: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    // Derived at request time.
    /// Who thought of it: "you" | "app" | "claude".
    #[serde(default)]
    pub maker: String,
    #[serde(default)]
    pub scope_name: String,
    #[serde(default)]
    pub target_name: Option<String>,
    #[serde(default)]
    pub sentence: String,
    /// Another routine earlier in the list that takes every file this one matches.
    #[serde(default)]
    pub shadowed_by: Option<String>,
    /// Why the routine cannot run: a drive removed, a target missing.
    #[serde(default)]
    pub paused_reason: Option<String>,
    /// The next day a clock trigger opens (YYYY-MM-DD).
    #[serde(default)]
    pub next_run: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutineInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub scope: Scope,
    #[serde(rename = "match", default)]
    pub matcher: Match,
    pub action: RoutineAction,
    #[serde(default)]
    pub trigger: Option<Trigger>,
    #[serde(default)]
    pub ask_first: Option<bool>,
}

impl Default for RoutineInput {
    /// Enabled unless said otherwise, like the serde default.
    fn default() -> Self {
        Self { id: None, name: String::new(), enabled: true, scope: Scope::default(), matcher: Match::default(), action: RoutineAction::default(), trigger: None, ask_first: None }
    }
}

/// Find → Search narrowing (design v6 §9): every field optional.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchFilter {
    /// photos | video | audio | documents | archives | other
    #[serde(default)]
    pub families: Vec<String>,
    /// File types without the dot, lower case; any of them.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// A standard top-level folder (Pictures, Documents…), or any other.
    #[serde(default)]
    pub folder: Option<String>,
    #[serde(default)]
    pub location_ids: Vec<String>,
    /// Changed within this many days.
    #[serde(default)]
    pub modified_days: Option<i64>,
    /// Not changed for this many days.
    #[serde(default)]
    pub older_days: Option<i64>,
    #[serde(default)]
    pub min_bytes: Option<i64>,
    #[serde(default)]
    pub max_bytes: Option<i64>,
    /// Leave out the files on this computer.
    #[serde(default)]
    pub skip_computer: bool,
}

impl SearchFilter {
    pub fn is_empty(&self) -> bool {
        self.families.is_empty() && self.extensions.is_empty() && self.older_days.is_none() && self.folder.as_deref().map_or(true, str::is_empty) && self.location_ids.is_empty() && self.modified_days.is_none() && self.min_bytes.is_none() && self.max_bytes.is_none()
    }
}

/// What a routine matches right now, for the list.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoutineStats {
    pub id: String,
    pub files: i64,
    pub bytes: i64,
    /// Of those, files with no copy on any vault.
    pub waiting_files: i64,
    pub waiting_bytes: i64,
    /// When the routine last changed something (its newest finished action).
    pub last_change: Option<String>,
}

/// One row of a routine's preview.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoutineMatch {
    pub location_id: String,
    pub location_name: String,
    pub rel_path: String,
    pub size: i64,
    pub mtime: i64,
    /// Vaults holding a copy of this file (same path and size).
    pub vault_copies: i64,
    pub due_at: Option<String>,
}

/// What a routine matches on the last scans (design v6 §4).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoutinePreview {
    pub files: i64,
    pub bytes: i64,
    /// Matches with no copy on any vault (what an erase would lose).
    pub no_other_copy: i64,
    pub sample: Vec<RoutineMatch>,
    pub sentence: String,
    /// Problems with the routine as given.
    pub warnings: Vec<String>,
}

/// A starter routine (design v6 §6).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoutineTemplate {
    pub key: String,
    pub name: String,
    pub why: String,
    pub input: RoutineInput,
}

// ------------------------------------------------------------ this computer

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FileSum {
    pub files: i64,
    pub bytes: i64,
}

/// Files by where they stand (see `computer::Stand`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComputerSums {
    pub all: FileSum,
    pub new: FileSum,
    pub maybe: FileSum,
    pub planned: FileSum,
    pub left: FileSum,
    pub vault: FileSum,
    /// Only in the cloud, whatever they are besides.
    pub cloud: FileSum,
    /// On a vault and taking room here.
    pub can_free: FileSum,
}

/// A folder of this computer that is looked at.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComputerFolder {
    pub location_id: String,
    pub rel: String,
    pub name: String,
    pub path: String,
    pub missing: bool,
    /// Claude may see it.
    pub claude: bool,
    pub left: bool,
    /// The other chosen folder it is in.
    pub inside: Option<String>,
    /// The standard folder its files usually belong in.
    pub goes_to: String,
    pub sums: ComputerSums,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComputerView {
    pub folders: Vec<ComputerFolder>,
    pub location_ids: Vec<String>,
    /// Every file once, however many of the folders it is in.
    pub sums: ComputerSums,
    pub looked_at: Option<String>,
    /// Some of it was never looked at.
    pub never: bool,
    pub trouble: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComputerRow {
    pub rel: String,
    pub name: String,
    pub is_dir: bool,
    pub mtime: i64,
    /// Of a file: "new" | "maybe" | "planned" | "left" | "vault".
    pub stand: String,
    /// Where the copies are, or what may be one.
    pub on: Vec<String>,
    /// Said to stay here, itself or with a folder above it.
    pub left: bool,
    pub sums: ComputerSums,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComputerPick {
    pub location_id: String,
    pub rel: String,
}
