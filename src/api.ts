import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

export type LocationKind = "device" | "staging" | "vault" | "cloud" | "ignored" | "computer";
/** The roles a drive can be given; the computer itself has its own page. */
export type DriveRole = Exclude<LocationKind, "computer">;

export interface FileSum { files: number; bytes: number }
export type ComputerStand = "new" | "maybe" | "planned" | "left" | "vault";
/** Files of a folder by where they stand; `cloud` and `can_free` count some of them again. */
export type ComputerSums = Record<ComputerStand | "all" | "cloud" | "can_free", FileSum>;
export interface ComputerPick { location_id: string; rel: string }
/** A folder of this computer that is looked at. */
export interface ComputerFolder extends ComputerPick {
  name: string;
  path: string;
  missing: boolean;
  /** Claude may see it. */
  claude: boolean;
  left: boolean;
  /** The other chosen folder it is in. */
  inside: string | null;
  /** The standard folder its files usually belong in. */
  goes_to: string;
  sums: ComputerSums;
}
export interface ComputerView {
  folders: ComputerFolder[];
  location_ids: string[];
  /** Every file once, however many of the folders it is in. */
  sums: ComputerSums;
  looked_at: string | null;
  never: boolean;
  trouble: string | null;
}
export interface ComputerRow {
  rel: string;
  name: string;
  is_dir: boolean;
  mtime: number;
  /** Of a file; empty for a folder. */
  stand: ComputerStand;
  /** Where the copies are, or what may be one. */
  on: string[];
  left: boolean;
  sums: ComputerSums;
}

export interface RoleChange {
  id: number;
  location_id: string;
  old_kind: LocationKind;
  new_kind: LocationKind;
  changed_at: string;
}
export type JobMode = "mirror" | "add";

export interface DiskInfo {
  mount_point: string;
  name: string;
  total_bytes: number;
  free_bytes: number;
  removable: boolean;
  kind: string;
  /** Windows' volume serial (XXXX-XXXX), new at every format. */
  volume_serial: string | null;
  /** The physical disk's serial number, when Windows knows it. */
  hardware_id: string | null;
  model: string | null;
  bus: string | null;
  windows_health: string | null;
}

export interface PhysicalDisk {
  mount_point: string;
  number: number;
  serial: string | null;
  model: string | null;
  bus: string;
  windows_health: string;
  operational: string;
  media: string;
  size: number;
}

export interface SmartInfo {
  passed: boolean | null;
  temperature_c: number | null;
  power_on_hours: number | null;
  reallocated: number | null;
  pending: number | null;
  offline_uncorrectable: number | null;
  uncorrectable: number | null;
  command_timeouts: number | null;
  wear_percent: number | null;
  model: string | null;
  serial: string | null;
  device_type: string | null;
  self_test: string | null;
  standby: boolean;
  messages: string[];
}

export type HealthLightKind = "green" | "amber" | "red" | "grey" | "basic";

export interface DriveHealth {
  light: HealthLightKind;
  reasons: string[];
  checked_at: string;
  disk: PhysicalDisk | null;
  smart: SmartInfo | null;
  smart_error: string | null;
  smartctl_available: boolean;
  last_scan_status: string | null;
  recent_failed: number;
  /** Windows' "needs a disk check" flag; copies to the drive wait while it is set. */
  needs_check: boolean;
  /** Drive care: last full verification, what it found, whether one is due, days unplugged. */
  last_verify: string | null;
  verified_files: number;
  mismatches: number;
  verify_due: boolean;
  shelf_days: number | null;
}

/** One SMART read, for the trend of the five failure predictors. */
export interface SmartReading {
  at: string;
  temperature_c: number | null;
  reallocated: number | null;
  pending: number | null;
  offline_uncorrectable: number | null;
  uncorrectable: number | null;
  command_timeouts: number | null;
  power_on_hours: number | null;
  wear_percent: number | null;
  passed: boolean | null;
}

/** One change the app made, as the change log keeps it. */
export interface Change {
  id: number;
  session_id: number | null;
  location_id: string;
  location_name: string;
  /** "copy" | "replace" | "delete" | "release" | "mismatch" */
  kind: string;
  rel_path: string;
  source_location_id: string;
  source_name: string | null;
  source_rel: string;
  size: number;
  reason: string;
  at: string;
  trash_stamp: string | null;
  note: string | null;
  undone_at: string | null;
  undo_note: string | null;
  /** "ready" | "offline" | "gone" | "undone" | "none" */
  undo: string;
  undo_why: string;
}

export interface UndoPlan {
  session_id: number;
  location_name: string;
  online: boolean;
  put_back: number;
  remove: number;
  undone: number;
  gone: number;
  gone_why: string[];
}

export interface UndoReport {
  undone: number;
  skipped: number;
  failed: number;
  errors: string[];
}

/** A file whose content no longer matches its checksum on record. */
export interface Mismatch {
  rel_path: string;
  found_at: string;
  expected: string;
  actual: string;
}

export interface FolderProtection {
  folder: string;
  files: number;
  bytes: number;
  on_vault: number;
  on_vault_bytes: number;
  second_copy: number;
  second_copy_bytes: number;
  unprotected: number;
  unprotected_bytes: number;
}

export interface Location {
  id: string;
  name: string;
  kind: LocationKind;
  root_path: string;
  volume_label: string | null;
  volume_serial: string | null;
  hardware_id: string | null;
  disk_model: string | null;
  /** "HDD" | "SSD" | "NVMe" | … as Windows last reported it. */
  disk_media: string | null;
  total_bytes: number | null;
  free_bytes: number | null;
  /** Scanned since it was connected. */
  checked: boolean;
  last_seen: string | null;
  created_at: string;
  /** A retired vault keeps its record so its files can be moved to another vault. */
  retired_vault: boolean;
  /** The root carries the app's marker file (false: tracked by path only). */
  has_marker: boolean;
  online: boolean;
  file_count: number;
  byte_count: number;
  last_scan: string | null;
  /** Files left out because their names differ only in capitals. */
  twins: number;
  /** The last scan stopped because most of the record is gone. */
  gone: GoneReport | null;
}

/** Files on record that a scan did not find any more. */
export interface GoneReport {
  /** Which files these are; agreeing covers exactly these. */
  stamp: string;
  at: string;
  found: number;
  files: number;
  bytes: number;
  /** In another folder of this drive (same name, size and date). */
  moved: number;
  /** On record on another drive (same checksum, or name and size). */
  elsewhere: number;
  nowhere: number;
  nowhere_bytes: number;
  folders: { folder: string; files: number; bytes: number; nowhere: number }[];
  examples: { rel_path: string; size: number }[];
}

/** A file with a namesake in other capitals: not tracked, copied, replaced or erased. */
export interface Twin {
  rel_path: string;
  size: number;
  mtime: number;
}

export interface Run {
  id: number;
  job_id: string;
  started_at: string;
  finished_at: string | null;
  status: string;
  copied: number;
  skipped: number;
  deleted: number;
  failed: number;
  conflicts: number;
  bytes_copied: number;
  errors: string[];
}

export interface Job {
  id: string;
  name: string;
  source_location_id: string;
  source_subpath: string;
  dest_location_id: string;
  dest_subpath: string;
  mode: JobMode;
  verify: boolean;
  excludes: string[];
  on_conflict: ConflictPolicy;
  created_at: string;
  last_run: Run | null;
}

export interface JobInput {
  id?: string | null;
  name: string;
  source_location_id: string;
  source_subpath: string;
  dest_location_id: string;
  dest_subpath: string;
  mode: JobMode;
  verify: boolean;
  excludes: string[];
  on_conflict: ConflictPolicy;
}

/** What to do when the destination already has the file. */
export type ConflictPolicy = "ask" | "newer_wins" | "replace_all" | "skip_existing" | "keep_both";
export const CONFLICT_POLICIES: { value: ConflictPolicy; label: string; help: string }[] = [
  { value: "ask", label: "Ask me", help: "A dialog for each file already there: replace, skip or keep both, with 'apply to all'." },
  { value: "newer_wins", label: "Newer wins", help: "Replace an older copy, leave a newer one and report it (the backup rule)." },
  { value: "replace_all", label: "Replace all", help: "Always replace what is there. The old file goes to the trash first." },
  { value: "skip_existing", label: "Skip existing", help: "Never touch a file that is already there." },
  { value: "keep_both", label: "Keep both", help: "Write the new one as 'name (2).ext'." },
];

export interface FileFacts {
  path: string;
  size: number;
  mtime: number;
}

export interface ConflictQuestion {
  id: string;
  op_id: string;
  rel: string;
  incoming: FileFacts;
  existing: FileFacts;
  existing_newer: boolean;
  remaining: number;
}

export interface ConflictAnswer {
  choice: "replace" | "skip" | "keep_both" | "cancel";
  apply_to_all: boolean;
}

export interface OpState {
  key: string;
  paused: boolean;
  /** A conflict question of this operation waits for an answer. */
  waiting: boolean;
  /** Not begun: it follows the scans of these drives (ids). */
  after: string[];
}

export type FinishAction = "none" | "sleep" | "hibernate" | "shutdown";

export interface FinishLine {
  key: string;
  text: string;
  bad: boolean;
}

/** What the computer does when everything is done; holds for one time. */
export interface FinishState {
  action: FinishAction;
  /** Shut down even when another program has unsaved work. */
  force: boolean;
  phase: "off" | "idle" | "working" | "settling" | "countdown";
  seconds: number;
  options: FinishAction[];
  lines: FinishLine[];
}

export interface FinishReport {
  action: FinishAction;
  at: string;
  lines: FinishLine[];
  error: string | null;
}

export type ActionKind = "copy" | "move" | "replace" | "delete" | "release" | "conflict";
/** `scheduled`: from a routine that acts without asking, waiting for its trigger. `void`: approved once, no longer valid. */
export type ActionStatus = "pending" | "scheduled" | "approved" | "rejected" | "done" | "failed" | "void";
/** What is known of two files: checksums match, not read in full yet, another version, or a planned copy with a different file in its way. */
export type Proof = "same" | "likely" | "different" | "in_way" | "";
/** Why an approval was taken back. */
export type Fault = "changed" | "in_way" | "gone" | "moved" | "different" | "confirm";

export interface Action {
  id: number;
  kind: ActionKind;
  target_location_id: string;
  target_name: string;
  target_rel: string;
  source_location_id: string;
  source_name: string | null;
  source_rel: string;
  size: number;
  reason: string;
  status: ActionStatus;
  created_at: string;
  updated_at: string;
  note: string | null;
  routine_id?: string | null;
  due_at?: string | null;
}

export interface TargetPlan {
  location_id: string;
  name: string;
  kind: LocationKind;
  online: boolean;
  pending: number;
  approved: number;
  bytes: number;
  /** Pending and approved changes by kind. */
  copies: number;
  copy_bytes: number;
  replaces: number;
  erases: number;
  releases: number;
  conflicts: number;
  /** Changes of routines that act without asking, waiting for their trigger. */
  scheduled: number;
  scheduled_bytes: number;
  /** Approved changes whose drives are all connected and scanned. */
  ready: number;
  ready_bytes: number;
  /** What the other approved ones wait for. */
  waiting_for: WaitingFor[];
  /** Approved once, no longer valid. */
  void: number;
}

export interface WaitingFor {
  /** A drive, a scan of one, or a day; joined with "and". */
  what: string;
  files: number;
}

/** The one notice after drives came and were scanned. */
export interface ReadyReport {
  drives: { location_id: string; name: string; kind: LocationKind }[];
  ready: number;
  copies: number;
  copy_bytes: number;
  moves: number;
  erases: number;
  /** Drives the ready changes are written to. */
  targets: string[];
  waiting: WaitingFor[];
  faults: { kind: Fault; files: number; sample: string[] }[];
  to_decide: number;
  /** The drive whose list to open. */
  review: string | null;
}

export interface ReviewFile {
  id: number;
  /** The other changes this decision is made of. */
  more: number[];
  /** Path below the row's folder in the first place. */
  name: string;
  /** The same in every place, when they differ. */
  names: string[];
  size: number;
  family: Family;
  status: ActionStatus;
  note: string | null;
  fault: Fault | null;
  reason: string | null;
  updated_at: string;
  stays: number;
}

export interface ReviewPlace {
  location_id: string;
  name: string;
  folder: string;
  /** For erases, how many files that folder holds in all (else 0). */
  files: number;
  /** Nothing there yet: the files are copied to it first. */
  coming: boolean;
}

export interface ReviewFolder {
  key: string;
  /** The change; "duplicate" for true copies of which one stays. */
  kind: string;
  /** Takes its own click: never part of a bulk approval. */
  careful: boolean;
  proof: Proof;
  routine_id: string | null;
  /** Of duplicates every place; else the target, then the other side. */
  places: ReviewPlace[];
  /** The place that keeps the files; -1 when they differ. */
  stays: number;
  recommended: number;
  /** One of the places holds nothing but these files. */
  whole: boolean;
  /** All places hold exactly the same files under the same names. */
  same: boolean;
  reason: string;
  bytes: number;
  files: ReviewFile[];
}

/** Space on one vault as last seen; `incoming` is planned to go there. */
export interface DriveRoom {
  location_id: string;
  name: string;
  online: boolean;
  total_bytes: number | null;
  free_bytes: number | null;
  incoming: number;
}

export interface ReviewList { folders: ReviewFolder[]; rooms: DriveRoom[] }

/** Decided changes that wait for the same thing. */
export interface ScheduledGroup {
  /** Drives, scans or a day in words; empty when it can start. */
  waits_for: string;
  /** From a routine that acts without asking. */
  by_itself: boolean;
  files: number;
  bytes: number;
  folders: ReviewFolder[];
}
export interface ScheduledView {
  groups: ScheduledGroup[];
  /** Decided once; a file changed, moved or went since, or it failed. */
  trouble: ReviewFolder[];
}
export interface Cancelled {
  changes: number;
  /** Of those, suggestions of the app that are open again. */
  proposed: number;
  /** For the undo. */
  token: number;
}

/** What a "keep on" choice did. */
export interface KeptOn {
  files: number;
  /** Copied to the chosen drive first. */
  copies: number;
  bytes: number;
  /** Left as they were: another file has their place there. */
  blocked: number;
}

export interface PlanSummary {
  targets: TargetPlan[];
  pending: number;
  approved: number;
  scheduled: number;
  done: number;
  void: number;
}

export interface Settings {
  start_with_windows: boolean;
  close_to_tray: boolean;
  notifications: boolean;
  recommend_weeks: number[];
  last_recommended: string | null;
  verify_copies: boolean;
  copy_parallel: number;
  unbuffered_over_mb: number;
  default_conflict: ConflictPolicy;
  trash_keep_days: number;
  pause_auto_scans: boolean;
  keep_awake: boolean;
  theme: "system" | "dark" | "light";
  ui_scale: number;
  /** Months between full verifications of a vault; 0 = only by hand. */
  verify_months: number;
  /** Claude may look at the record and suggest changes. */
  claude: boolean;
  claude_hidden: HiddenFolder[];
}

/** A folder Claude does not see; the whole drive when empty. */
export interface HiddenFolder {
  location_id: string;
  folder: string;
}

/** Something Claude suggests; the numbers are the app's own. */
export interface Suggestion {
  id: number;
  kind: "erase" | "copy" | "move";
  title: string;
  why: string;
  status: "open" | "agreed" | "declined";
  created_at: string;
  decided_at: string | null;
  files: number;
  bytes: number;
  likely: number;
  left_out: number;
  on: string[];
  /** Drives of the copies that stay, or where the files go. */
  other: string[];
  /** Copy, move: the folder there that all of them go below. */
  folder: string;
  /** The program's own rules, or Claude. */
  maker: "app" | "claude";
}

export interface SuggestedFile {
  drive: string;
  rel: string;
  size: number;
  other_drive: string;
  other_rel: string;
  likely: boolean;
}

export interface SuggestionTaken {
  files: number;
  bytes: number;
  left_out: number;
  why: string;
}

export interface ClaudeState {
  program: string;
  listening: boolean;
  error: string | null;
  last: string | null;
}

export interface CatalogInfo {
  data_dir: string;
  catalog_path: string;
  catalog_bytes: number;
  files: number;
  locations: number;
  actions_pending: number;
  actions_approved: number;
  actions_done: number;
  scans: number;
  sessions: number;
  runs: number;
  worker_temp_files: number;
  worker_temp_bytes: number;
  quarantined_catalogs: number;
}

export type MaintenanceKind = "plan" | "history" | "worker_temp" | "compact" | "quarantined";

export interface RecommendedSource {
  location_id: string;
  name: string;
  kind: LocationKind;
  online: boolean;
  count: number;
  bytes: number;
}

export interface RecommendedTarget {
  location_id: string;
  name: string;
  kind: LocationKind;
  online: boolean;
  sources: RecommendedSource[];
  pending: number;
  approved: number;
  bytes: number;
}

export interface Recommendation {
  today: string;
  backup_day: boolean;
  next_backup_day: string | null;
  targets: RecommendedTarget[];
}

export interface CopyItem {
  src: string;
  dst: string;
  size: number;
  mtime: number;
  /** What stood there, and the serial numbers of both volumes: handed back as they came. */
  was: [number, number] | null;
  volumes: [string | null, string | null];
}

export interface DeniedFiles {
  op_id: string;
  items: CopyItem[];
  is_move: boolean;
  verify: boolean;
  trash_root: string;
}

export interface WorkerResult {
  ok: boolean;
  copied: number;
  failed: number;
  message: string;
  errors: string[];
}

export interface DriveToolsInfo {
  letter: string;
  root: string;
  name: string;
  label: string;
  file_system: string;
  total_bytes: number;
  free_bytes: number;
  removable: boolean;
  can_convert: boolean;
  blockers: string[];
  /** What the app uses it for: such a drive is formatted by a `Reformat`. */
  registered: string[];
}

export type FileSystem = "NTFS" | "exFAT" | "FAT32";

/** A registered drive that is being formatted; its files are safe first. */
export interface Reformat {
  id: string;
  location_id: string;
  name: string;
  root: string;
  holder_id: string | null;
  fs: FileSystem;
  old_fs: string;
  keep: boolean;
  /** "short": files are only here and have nowhere to go yet. "ready": waits for the typed name. */
  state: "saving" | "short" | "ready" | "formatting" | "back";
  files: number;
  bytes: number;
  left_files: number;
  left_bytes: number;
  note: string;
}

export interface ReformatAsk {
  location_id: string;
  fs: FileSystem;
  label: string;
  quick: boolean;
  keep: boolean;
  holder_id: string | null;
}

export type DriveOp =
  | { op: "label"; letter: string; label: string }
  | { op: "check"; letter: string; fix: boolean }
  | { op: "convert"; letter: string }
  | { op: "format"; letter: string; fs: FileSystem; label: string; quick: boolean };

export interface DirEntry {
  name: string;
  path: string;
  is_dir: boolean;
  size: number;
  mtime: number;
  hidden: boolean;
  location_id: string | null;
  /** On a drive that is not connected: from the record. */
  away: boolean;
  /** Files in a folder and below it by the last scan (`size` is theirs); null when not known. */
  files: number | null;
}

export interface DirListing {
  path: string;
  parent: string | null;
  entries: DirEntry[];
  /** The drive's name when it is not connected. */
  away: string | null;
  /** Free on the drive this folder is on. */
  free: number | null;
}

/** How much a selection holds; `more`: at least this much. */
export interface Measure {
  files: number;
  bytes: number;
  more: boolean;
}

export interface PlannedReport {
  planned: number;
  /** Another file is at the destination: these wait for a decision. */
  conflicts: number;
  already: number;
  bytes: number;
  /** Drives to connect. */
  needs: string[];
  skipped: string[];
  short: boolean;
  target_location_id: string;
}

export interface FilesErrors {
  op_id: string;
  errors: string[];
}

export interface TrashBatch {
  base: string;
  stamp: string;
  files: number;
  bytes: number;
}

export interface TrashReport {
  restored: number;
  skipped: number;
  purged: number;
  failed: number;
  bytes: number;
  errors: string[];
}

export interface FolderVault {
  folder: string;
  location_id: string | null;
}

export interface Session {
  id: number;
  location_id: string;
  location_name: string;
  started_at: string;
  finished_at: string | null;
  status: string;
  copied: number;
  replaced: number;
  erased: number;
  released: number;
  waiting: number;
  failed: number;
  bytes: number;
}

export interface DriveEvent {
  kind: "unknown" | "formatted" | "attached" | "detached" | "ejected" | "catalog_corrupt";
  mount_point: string;
  disk: DiskInfo | null;
  location: Location | null;
  message: string | null;
}

/** A program that keeps a drive from being ejected. */
export interface EjectBlocker {
  pid: number;
  name: string;
  path: string;
  passing: boolean;
  can_end: boolean;
}

export interface EjectProgress {
  location_id: string;
  phase: "stopping" | "waiting" | "refreshing" | "ejecting" | "blocked" | "ejected" | "failed" | "cancelled";
  message: string;
  /** Everything that leaves together: a dock carries several drives. */
  drives: string[];
  blockers: EjectBlocker[];
}

export interface DisconnectStart {
  started: boolean;
  drives: string[];
  /** Copies running on them; the owner says what happens to those first. */
  writing: number;
}

export interface LayoutReport {
  root: string;
  created: string[];
  moved: string[];
}

export interface StartedRun {
  run_id: number;
  op_id: string;
}

export interface FileEntry {
  id: number;
  location_id: string;
  location_name: string;
  rel_path: string;
  size: number;
  mtime: number;
  hash: string | null;
  last_seen: string;
}

export interface Holder {
  location_id: string;
  files: number;
  bytes: number;
}

export type Family = "photos" | "video" | "audio" | "documents" | "archives" | "other";

/** One row of the Library: a folder or a file, merged across every drive. */
export interface LibNode {
  name: string;
  path: string;
  is_dir: boolean;
  files: number;
  bytes: number;
  mtime: number;
  family: Family | "";
  on_vault: number;
  in_cloud: number;
  only_source: number;
  hashed: number;
  extra_copies: number;
  holders: Holder[];
}

export interface FamilyStat {
  family: Family;
  files: number;
  bytes: number;
}

export interface FolderView {
  path: string;
  summary: LibNode;
  families: FamilyStat[];
  children: LibNode[];
  truncated: boolean;
}

export interface FolderBytes {
  folder: string;
  files: number;
  bytes: number;
}

/** A folder (or file) with one state per file, over all drives. */
export interface FolderRow {
  name: string;
  path: string;
  is_dir: boolean;
  files: number;
  bytes: number;
  safe: number;
  new: number;
  changed: number;
  open_bytes: number;
  older: number;
  going: number;
  /** Not backed up because the owner said so. */
  here: number;
  gone: number;
  damaged: number;
  /** Of the new and changed ones, those "Back up" can start. */
  ready: number;
  /** This very folder was set to stay where it is. */
  kept_here: boolean;
  holders: Holder[];
  goes_to: Holder[];
  /** Drives to connect first. */
  needs: string[];
}

export interface FolderTree {
  path: string;
  sum: FolderRow;
  rows: FolderRow[];
  truncated: boolean;
}

/** Files with a second copy that could go, by the folder of that copy. */
export interface TwiceRow {
  folder: string;
  scope: DedupScope;
  files: number;
  bytes: number;
}

/** What a scan found in one folder of one drive since last time. */
export interface NewsRow {
  location_id: string;
  folder: string;
  what: "new" | "changed" | "gone" | "moved";
  files: number;
  bytes: number;
  /** Gone: with no other copy on record. New and changed: on no vault yet. */
  open: number;
  ready: number;
  going: number;
  from: string;
  /** Moved: files a vault still has in the old folder. */
  follow: number;
  places: string[];
  names: string[];
  since: string | null;
}

export interface Misplaced {
  folder: string;
  files: number;
  bytes: number;
  assigned_to: string;
  assigned_name: string;
}

export interface DriveSpace {
  location_id: string;
  name: string;
  kind: LocationKind;
  online: boolean;
  total_bytes: number | null;
  free_bytes: number | null;
  used_files: number;
  used_bytes: number;
  by_folder: FolderBytes[];
  dup_files: number;
  dup_wasted: number;
  pending_files: number;
  pending_bytes: number;
  misplaced: Misplaced[];
}

export interface SpaceReport {
  drives: DriveSpace[];
}

// ------------------------------------------------------------- routines

/** Where a routine looks (design v6 §3.1). */
export interface Scope {
  location_id?: string | null;
  /** "device" | "vault" | "staging" | "cloud" | "any" when no id. */
  location_kind?: string | null;
  /** "any" | "top" | "named" (a folder by name, anywhere) | "path". */
  folder_kind?: string | null;
  folder: string;
  recursive: boolean;
}

/** Which files (design v6 §3.2); every field is optional. */
export interface Match {
  kinds?: string[];
  extensions?: string[];
  name_op?: "starts" | "ends" | "contains" | "glob" | null;
  name?: string;
  min_bytes?: number | null;
  max_bytes?: number | null;
  older_than_days?: number | null;
  newer_than_days?: number | null;
  modified_before?: string | null;
  modified_after?: string | null;
  copies?: "only_here" | "on_vault" | "two_vaults" | "staged_and_vault" | null;
  checksum?: "verified" | "none" | null;
  include_hidden?: boolean;
  excludes?: string[];
  /** Subfolders the app tells apart by itself: "screenshots", "series". */
  sorts?: string[];
}

export type RoutineActionKind = "keep" | "skip" | "prefer" | "cloud" | "erase";

export interface RoutineAction {
  kind: RoutineActionKind;
  target?: "named" | "assigned" | "free_space" | null;
  target_location_id?: string | null;
  after_days?: number | null;
  every_months?: number | null;
}

export type TriggerKind = "connected" | "backup_days" | "after_scan" | "at_time" | "low_space" | "manual";

export interface Trigger {
  kind: TriggerKind;
  time?: string | null;
  under_gb?: number | null;
}

export type RoutineStatus = "suggested" | "active" | "paused" | "dismissed";

export interface Routine {
  id: string;
  name: string;
  enabled: boolean;
  position: number;
  scope: Scope;
  match: Match;
  action: RoutineAction;
  trigger: Trigger;
  ask_first: boolean;
  status: RoutineStatus;
  reason: string;
  last_run: string | null;
  created_at: string;
  updated_at: string;
  scope_name: string;
  target_name: string | null;
  sentence: string;
  paused_reason: string | null;
  /** The next day a clock trigger opens (YYYY-MM-DD). */
  next_run: string | null;
  maker: "you" | "app" | "claude";
}

export interface RoutineInput {
  id?: string | null;
  name: string;
  enabled?: boolean;
  scope: Scope;
  match?: Match;
  action: RoutineAction;
  trigger?: Trigger | null;
  ask_first?: boolean | null;
}

export interface RoutineMatch {
  location_id: string;
  location_name: string;
  rel_path: string;
  size: number;
  mtime: number;
  vault_copies: number;
  due_at: string | null;
}

export interface RoutinePreview {
  files: number;
  bytes: number;
  no_other_copy: number;
  sample: RoutineMatch[];
  sentence: string;
  warnings: string[];
}

/** What a routine matches right now (asked for apart from the list: it reads the catalog). */
export interface RoutineStats {
  id: string;
  files: number;
  bytes: number;
  waiting_files: number;
  waiting_bytes: number;
  last_change: string | null;
}

/** Find → Search narrowing; every field optional. */
export interface SearchFilter {
  families?: Family[];
  /** File types without the dot. */
  extensions?: string[];
  folder?: string | null;
  location_ids?: string[];
  modified_days?: number | null;
  /** Not changed for this many days. */
  older_days?: number | null;
  min_bytes?: number | null;
  max_bytes?: number | null;
  /** Leave out the files on this computer. */
  skip_computer?: boolean;
}

/** The column files found are ordered by; "" is the best fit first. */
export interface SearchSort { col: string; down: boolean }

/** One file a search found. */
export interface SearchRow extends LibNode {
  /** The letters of `path` that were searched for: from, up to. */
  marks: [number, number][];
  /** A file on this computer, not on a drive. */
  computer: boolean;
}

export interface SearchResult {
  rows: SearchRow[];
  total: number;
  /** Nothing was found, and a near spelling finds something. */
  instead: { query: string; files: number } | null;
}

export interface RoutineTemplate {
  key: string;
  name: string;
  why: string;
  input: RoutineInput;
}

export interface DeviceFolder {
  folder: string;
  files: number;
  bytes: number;
  waiting_files: number;
  waiting_bytes: number;
  /** proposed (a suggested routine), active, dismissed (a Skip) or none. */
  rule_status: "proposed" | "active" | "dismissed" | "none";
  reason: string;
  target_location_id: string | null;
  target_name: string | null;
  target_online: boolean;
}

export interface TargetSummary {
  location_id: string;
  name: string;
  kind: LocationKind;
  online: boolean;
  files: number;
  bytes: number;
}

/** What a device needs after its scan. */
export interface DeviceReport {
  location: Location;
  folders: DeviceFolder[];
  waiting_files: number;
  waiting_bytes: number;
  targets: TargetSummary[];
  staging: TargetSummary | null;
  new_rules: number;
}

export interface RuleRun {
  approved: number;
  target_location_id: string | null;
  target_name: string | null;
  op_id: string | null;
  message: string;
}

export interface DriveEventRow {
  at: string;
  kind: "scan" | "session" | "copy" | "job" | "role";
  text: string;
}

export type DedupScope = "within" | "vaults";

export interface DedupOptions {
  scope: DedupScope;
  words?: string;
  filter?: SearchFilter;
  proof?: "" | "same" | "likely";
  /** No erase asked for yet, one is waiting, or you kept the copy earlier. */
  state?: "" | "new" | "asked" | "kept";
}

/** A row of duplicates, or some of its files (paths of the copies that go). */
export interface DupPick {
  key: string;
  files?: string[] | null;
  /** `DupPair.stamp` as shown: refused when the row is another one by now. */
  stamp?: string | null;
}

export interface DupType {
  ext: string;
  files: number;
  bytes: number;
}

export interface DupSample {
  keep_rel: string;
  other_rel: string;
  size: number;
  keep_mtime: number;
  other_mtime: number;
  proof: Proof;
  /** An erase is waiting under Back up. */
  asked: boolean;
}

/** Which copy stays, after folders' own vaults and choices for two folders. */
export interface KeepRule {
  /** Vault ids, the first is kept before the others. */
  order: string[];
  /** What is still tied: the newest instead of the oldest. */
  newest: boolean;
}

/** Different files under the same names on two vaults. */
export interface VersionPair {
  key: string;
  folder: string;
  a_location_id: string;
  a_name: string;
  b_location_id: string;
  b_name: string;
  files: number;
  a_newer: number;
  b_newer: number;
  /** Erases already asked for. */
  asked: number;
  sample: { rel: string; a_size: number; a_mtime: number; b_size: number; b_mtime: number }[];
}

export interface DupPair {
  key: string;
  keep_location_id: string;
  keep_name: string;
  keep_folder: string;
  other_location_id: string;
  other_name: string;
  other_folder: string;
  files: number;
  bytes: number;
  /** Of those, only likely the same: not read in full yet. */
  likely: number;
  /** The same content under different names: goes only file by file. */
  renamed: boolean;
  /** You chose this side for these two folders. */
  chosen: boolean;
  /** The drive these are copied to first; then neither side stays. */
  going_to: string | null;
  proposed: number;
  proposed_bytes: number;
  /** Of those, approved: under way, or waiting for a drive. */
  approved: number;
  rejected: number;
  /** Stands for exactly these files. */
  stamp: string;
  sample: DupSample[];
}

/** What a "clean up" set going. */
export interface Cleaning {
  files: number;
  bytes: number;
  /** Drives it is under way on. */
  started: string[];
  /** Names of drives that have to be connected first. */
  missing: string[];
}

/** A folder whose copies are there on purpose. */
export interface LeftFolder {
  location_id: string;
  name: string;
  folder: string;
}

export interface DupReport {
  pairs: DupPair[];
  groups: number;
  total_files: number;
  types: DupType[];
  total_wasted: number;
  /** Files whose size, start and end match another vault file, not read in full yet: all, and those on vaults connected now. */
  likely: number;
  likely_here: number;
  likely_here_bytes: number;
  truncated: boolean;
  /** Extra copies with another name than the one that stays; not in the totals. */
  renamed_files: number;
  renamed_bytes: number;
  /** Files with other names that look alike and were not read in full: not listed. */
  renamed_unread: number;
}

export type DiffStatus =
  | "only_source"
  | "only_dest"
  | "source_newer"
  | "dest_newer"
  | "size_differs";

export interface DiffItem {
  rel_path: string;
  status: DiffStatus;
  source_size: number | null;
  dest_size: number | null;
  source_mtime: number | null;
  dest_mtime: number | null;
}

export interface CompareResult {
  only_source: number;
  only_dest: number;
  source_newer: number;
  dest_newer: number;
  size_differs: number;
  same: number;
  items: DiffItem[];
  truncated: boolean;
}

export interface ScanProgress {
  op_id: string;
  location_id: string;
  files: number;
  bytes: number;
  /** Files the scan expects (last scan's count or the number of candidates); 0 when unknown. */
  expected_files: number;
  current: string;
  done: boolean;
  error: string | null;
  /** Verify scans: files read back against their checksum, and how many differed. */
  verified: number;
  mismatches: number;
  /** "looking" | "writing" | "planning" | "comparing" | "waiting" | "checksumming" | "verifying"; empty until the first report. */
  phase: string;
  /** The checksum phase: files and bytes done of those to read, the rate and the time left. */
  hash_done: number;
  hash_total: number;
  hash_bytes_done: number;
  hash_bytes_total: number;
  rate: number;
  eta_secs: number | null;
  /** The letter of the drive other work has, while it waits; empty for the one place there is for full reads. */
  drive: string;
}

export interface JobProgress {
  run_id: number;
  job_id: string;
  phase: "scanning" | "copying" | "mirroring" | "removing" | "comparing" | "saving" | "checking" | "formatting" | "back";
  files_done: number;
  files_total: number;
  bytes_done: number;
  bytes_total: number;
  current: string;
  copied: number;
  skipped: number;
  deleted: number;
  failed: number;
  conflicts: number;
  /** Approved changes handed back: a file is not what was approved. */
  returned: number;
  done: boolean;
  status: string;
  rate: number;
  eta_secs: number | null;
  /** Bytes to copy and to read back; 0 until the copies start. */
  work_done: number;
  work_total: number;
  current_size: number;
  current_done: number;
  /** What it does, or why nothing moves; `drive` is the letter it is about. */
  step: "" | "checking" | "comparing" | "busy" | "gone" | "quiet";
  drive: string;
  /** Copies started by hand: the folder they go to and what was chosen. */
  to: string;
  moving: boolean;
  items: { name: string; is_dir: boolean }[];
}

// ------------------------------------------------- Home, the map, Tidy

export interface BoardPart { files: number; bytes: number }
/** One family of files: safe, on its way, not safe yet, only here by choice. */
export interface BoardKind { key: Family; safe: BoardPart; waiting: BoardPart; open: BoardPart; here: BoardPart }
export interface BoardWeek { from: string; files: number; bytes: number }
/** What waits now to go from one place to another; `routine_id` null: no card matched. */
export interface BoardFlow { from: string; routine_id: string | null; to: string; files: number; bytes: number; approved: number }
export interface Board { kinds: BoardKind[]; weeks: BoardWeek[]; flows: BoardFlow[] }

export interface TidySettings { on: boolean; off: string[]; names_off: string[] }
/** A subfolder: where it is, and an example of a name before and after. */
export interface TidySort { key: string; folder: string; label: string; from: string; to: string }
export interface TidyGroup { key: string; files: number; bytes: number; renamed: number; needs: string[] }
export interface TidyFile { rel: string; to: string; size: number; on: string[] }
export interface TidyPick { rel: string; to: string }
export interface TidyView { settings: TidySettings; sorts: TidySort[]; groups: TidyGroup[]; unknown: number; left_out: string[] }

export const api = {
  board: () => invoke<Board>("board"),
  tidyView: () => invoke<TidyView>("tidy_view"),
  tidyFiles: (key: string) => invoke<TidyFile[]>("tidy_files", { key }),
  tidySet: (settings: TidySettings) => invoke<TidyView>("tidy_set", { settings }),
  tidyAnswer: (key: string, picks: TidyPick[], yes: boolean) => invoke<Cleaning>("tidy_answer", { key, picks, yes }),
  acceptCard: (id: string) => invoke<void>("accept_card", { id }),
  listDisks: () => invoke<DiskInfo[]>("list_disks"),
  listLocations: () => invoke<Location[]>("list_locations"),
  addLocation: (name: string, kind: LocationKind, rootPath: string) =>
    invoke<Location>("add_location", { name, kind, rootPath }),
  updateLocation: (id: string, name: string, kind: LocationKind) =>
    invoke<Location>("update_location", { id, name, kind }),
  roleHistory: (locationId: string) => invoke<RoleChange[]>("role_history", { locationId }),
  removeLocation: (id: string) => invoke<void>("remove_location", { id }),
  /** `verify` reads every unchanged file back against its checksum (implies deep). */
  startScan: (locationId: string, deep: boolean, verify = false) =>
    invoke<string>("start_scan", { locationId, deep, verify }),
  /** The missing files of this report are gone on purpose: scan again and forget them. */
  acceptGone: (locationId: string, stamp: string) => invoke<string>("accept_gone", { locationId, stamp }),
  listChanges: (locationId?: string | null, sessionId?: number | null, limit = 500, folder: string | null = null) =>
    invoke<Change[]>("list_changes", { locationId: locationId ?? null, sessionId: sessionId ?? null, folder, limit }),
  undoChange: (changeId: number) => invoke<string>("undo_change", { changeId }),
  undoSessionPlan: (sessionId: number) => invoke<UndoPlan>("undo_session_plan", { sessionId }),
  undoSession: (sessionId: number) => invoke<UndoReport>("undo_session", { sessionId }),
  changesInTrash: (locationId: string, stamp?: string) => invoke<number>("changes_in_trash", { locationId, stamp: stamp ?? null }),
  /** Files in a drive's trash that no drive has another copy of, by the record. */
  lastInTrash: (locationId: string, stamp?: string) => invoke<number>("last_in_trash", { locationId, stamp: stamp ?? null }),
  smartHistory: (locationId: string, limit = 120) => invoke<SmartReading[]>("smart_history", { locationId, limit }),
  listMismatches: (locationId: string) => invoke<Mismatch[]>("list_mismatches", { locationId }),
  listTwins: (locationId: string) => invoke<Twin[]>("list_twins", { locationId }),
  startSelfTest: (locationId: string, long: boolean, deviceType?: string) =>
    invoke<string>("start_self_test", { locationId, long, deviceType: deviceType ?? null }),
  cancelOp: (opId: string) => invoke<void>("cancel_op", { opId }),
  activeOps: () => invoke<string[]>("active_ops"),
  opStates: () => invoke<OpState[]>("op_states"),
  finishState: () => invoke<FinishState>("finish_state"),
  setFinish: (action: FinishAction, force: boolean) => invoke<FinishState>("set_finish", { action, force }),
  finishNow: () => invoke<void>("finish_now"),
  /** What ran before the computer turned itself off; answered once. */
  takeFinishReport: () => invoke<FinishReport | null>("take_finish_report"),
  pauseOp: (opId: string, paused: boolean) => invoke<void>("pause_op", { opId, paused }),
  answerConflict: (id: string, answer: ConflictAnswer) => invoke<void>("answer_conflict", { id, answer }),
  pendingQuestions: () => invoke<ConflictQuestion[]>("pending_questions"),

  listJobs: () => invoke<Job[]>("list_jobs"),
  saveJob: (job: JobInput) => invoke<Job>("save_job", { job }),
  deleteJob: (id: string) => invoke<void>("delete_job", { id }),
  startJob: (jobId: string) => invoke<StartedRun>("start_job", { jobId }),
  listRuns: (jobId: string, limit = 20) =>
    invoke<Run[]>("list_runs", { jobId, limit }),
  compareJob: (jobId: string) => invoke<CompareResult>("compare_job", { jobId }),

  searchFiles: (query: string, locationId?: string | null, limit = 500) =>
    invoke<FileEntry[]>("search_files", {
      query,
      locationId: locationId ?? null,
      limit,
    }),
  libraryFolder: (path: string, limit = 2000) => invoke<FolderView>("library_folder", { path, limit }),
  librarySearch: (query: string, filter: SearchFilter = {}, sort: SearchSort = { col: "", down: false }, limit = 500) => invoke<SearchResult>("library_search", { query, filter, sort, limit }),
  spaceReport: () => invoke<SpaceReport>("space_report"),
  dedupPairs: (opts: DedupOptions, limit = 300) => invoke<DupReport>("dedup_pairs", { opts, limit }),
  dedupFiles: (opts: DedupOptions, key: string, limit = 100_000) => invoke<DupSample[]>("dedup_files", { opts, key, limit }),
  dedupErase: (opts: DedupOptions, picks: DupPick[]) => invoke<number>("dedup_erase", { opts, picks }),
  /** Compare in full, then move the copies that go to their drive's trash, now or when the drive is back. */
  dedupClean: (opts: DedupOptions, picks: DupPick[]) => invoke<Cleaning>("dedup_clean", { opts, picks }),
  dedupBoth: (opts: DedupOptions, picks: DupPick[]) => invoke<number>("dedup_both", { opts, picks }),
  dedupAgain: (opts: DedupOptions, picks: DupPick[]) => invoke<number>("dedup_again", { opts, picks }),
  folderTree: (path: string) => invoke<FolderTree>("folder_tree", { path }),
  folderTwice: () => invoke<TwiceRow[]>("folder_twice"),
  folderNews: () => invoke<NewsRow[]>("folder_news"),
  /** Off the list of changes; without a drive all that ask for nothing. */
  newsSeen: (locationId: string | null, what: string, folder: string) => invoke<number>("news_seen", { locationId, what, folder }),
  /** With a drive: only what the list of changes showed there ("all": new and changed). */
  folderBackUp: (path: string, locationId: string | null = null, what: string | null = null) => invoke<Cleaning>("folder_back_up", { path, locationId, what }),
  folderFollow: (locationId: string, folder: string) => invoke<Cleaning>("folder_follow", { locationId, folder }),
  folderPutBack: (locationId: string, folder: string) => invoke<Cleaning>("folder_put_back", { locationId, folder }),
  folderKeepHere: (path: string, on: boolean) => invoke<void>("folder_keep_here", { path, on }),
  leftFolders: () => invoke<LeftFolder[]>("left_folders"),
  leaveFolder: (locationId: string, folder: string, on: boolean) => invoke<void>("leave_folder", { locationId, folder, on }),
  versionPairs: (opts: DedupOptions) => invoke<VersionPair[]>("version_pairs", { opts }),
  decideVersions: (opts: DedupOptions, key: string, keep: "newer" | "a" | "b" | "both") => invoke<number>("decide_versions", { opts, key, keep }),
  keepRule: () => invoke<KeepRule>("keep_rule"),
  setKeepRule: (rule: KeepRule) => invoke<void>("set_keep_rule", { rule }),
  /** Where these are kept: "other" side, "recommended", or a drive's id (copied there first when it has none). */
  dedupKeep: (opts: DedupOptions, picks: DupPick[], to: string) => invoke<KeptOn>("dedup_keep", { opts, picks, to }),
  driveRooms: () => invoke<DriveRoom[]>("drive_rooms"),
  /** Take approvals that no longer hold off the list. */
  clearVoid: () => invoke<number>("clear_void", { locationId: null }),


  listRoutines: () => invoke<Routine[]>("list_routines"),
  saveRoutine: (routine: RoutineInput) => invoke<Routine>("save_routine", { routine }),
  deleteRoutine: (id: string) => invoke<void>("delete_routine", { id }),
  setRoutineStatus: (id: string, status: RoutineStatus) => invoke<void>("set_routine_status", { id, status }),
  reorderRoutines: (ids: string[]) => invoke<void>("reorder_routines", { ids }),
  previewRoutine: (routine: RoutineInput, limit = 200) => invoke<RoutinePreview>("preview_routine", { routine, limit }),
  routineTemplates: () => invoke<RoutineTemplate[]>("routine_templates"),
  routineStats: () => invoke<RoutineStats[]>("routine_stats"),
  dismissSuggestion: (id: string) => invoke<void>("dismiss_suggestion", { id }),
  runRoutine: (id: string) => invoke<RuleRun>("run_routine", { id }),
  deviceReport: (deviceId: string) => invoke<DeviceReport>("device_report", { deviceId }),
  driveHistory: (locationId: string, limit = 100) => invoke<DriveEventRow[]>("drive_history", { locationId, limit }),
  startHashCandidates: () => invoke<string>("start_hash_candidates"),

  standardFolders: () => invoke<string[]>("standard_folders"),
  resetCatalog: () => invoke<string>("reset_catalog"),
  catalogHealth: () => invoke<string>("catalog_health"),
  driveHealth: (locationId: string, smart = false, deviceType?: string) =>
    invoke<DriveHealth>("drive_health", { locationId, smart, deviceType: deviceType ?? null }),
  readoptLocation: (id: string, mountPoint: string) => invoke<Location>("readopt_location", { id, mountPoint }),
  protection: () => invoke<FolderProtection[]>("protection"),
  checkLayout: (locationId: string) => invoke<LayoutReport>("check_layout", { locationId }),
  /** Stop the app's own work on the drive, refresh its record if asked, then eject it. */
  prepareDisconnect: (locationId: string, refresh: boolean, writing: "ask" | "stop" | "wait") =>
    invoke<DisconnectStart>("prepare_disconnect", { locationId, refresh, writing }),
  /** End a program the app just named as blocking an eject. */
  endBlocker: (pid: number) => invoke<string>("end_blocker", { pid }),
  /** The changes on all drives as folders, and the room on the vaults. */
  reviewFolders: (status?: ActionStatus | "") => invoke<ReviewList>("review_folders", { status: status || null }),
  scheduledView: () => invoke<ScheduledView>("scheduled_view"),
  /** Take decided changes back; no file is touched. */
  scheduledCancel: (ids: number[]) => invoke<Cancelled>("scheduled_cancel", { ids }),
  scheduledUndo: (token: number) => invoke<number>("scheduled_undo", { token }),
  scheduledStart: (ids: number[]) => invoke<Cleaning>("scheduled_start", { ids }),
  /** Which drive keeps these files; none = the recommended one. `folder` when a drive has them twice. */
  keepOn: (ids: number[], locationId: string | null, folder: string | null = null) => invoke<KeptOn>("keep_on", { ids, locationId, folder }),
  listActions: (status?: ActionStatus | "", locationId?: string | null, limit = 2000) =>
    invoke<Action[]>("list_actions", { status: status || null, locationId: locationId ?? null, limit }),
  setActionsStatus: (ids: number[], status: "pending" | "approved" | "rejected") =>
    invoke<number>("set_actions_status", { ids, status }),
  decideAll: (locationId: string, status: "approved" | "rejected") =>
    invoke<number>("decide_all", { locationId, status }),
  applyActions: (locationId: string) => invoke<string>("apply_actions", { locationId }),
  rebuildPlan: () => invoke<PlanSummary>("rebuild_plan"),
  planSummary: () => invoke<PlanSummary>("plan_summary"),
  folderVaults: () => invoke<FolderVault[]>("folder_vaults"),
  setFolderVault: (folder: string, locationId: string | null) =>
    invoke<void>("set_folder_vault", { folder, locationId }),
  listSessions: (limit = 20) => invoke<Session[]>("list_sessions", { limit }),
  getSettings: () => invoke<Settings>("get_settings"),
  setSettings: (settings: Settings) => invoke<Settings>("set_settings", { settings }),
  resetSettings: () => invoke<Settings>("reset_settings"),
  catalogInfo: () => invoke<CatalogInfo>("catalog_info"),
  maintain: (kind: MaintenanceKind) => invoke<string>("maintain", { kind }),
  backupCatalog: (destDir: string) => invoke<string>("backup_catalog", { destDir }),
  openDataFolder: () => invoke<void>("open_data_folder"),
  recommendation: () => invoke<Recommendation>("recommendation"),
  listTrash: (locationId: string) => invoke<TrashBatch[]>("list_trash", { locationId }),
  listDir: (path: string) => invoke<DirListing>("list_dir", { path }),
  measure: (paths: string[]) => invoke<Measure>("measure", { paths }),
  makeDir: (parent: string, name: string) => invoke<string>("make_dir", { parent, name }),
  renamePath: (path: string, newName: string) => invoke<string>("rename_path", { path, newName }),
  deleteToTrash: (paths: string[]) => invoke<TrashReport>("delete_to_trash", { paths }),
  fileChecksum: (path: string) => invoke<string>("file_checksum", { path }),
  startTransfer: (sources: string[], destDir: string, isMove: boolean, policy?: ConflictPolicy) =>
    invoke<string>("start_transfer", { sources, destDir, isMove, policy: policy ?? null }),
  /** Plan a copy or move for when its drives are connected. */
  planTransfer: (sources: string[], destDir: string, isMove: boolean) => invoke<PlannedReport>("plan_transfer", { sources, destDir, isMove }),
  revealPath: (path: string) => invoke<void>("reveal_path", { path }),
  /** A path on a registered drive, in Explorer; one not there yet opens the nearest folder above it. */
  revealIn: (locationId: string, rel: string) => invoke<void>("reveal_in", { locationId, rel }),
  retryElevated: (d: DeniedFiles) => invoke<WorkerResult>("retry_elevated", { items: d.items, isMove: d.is_move, verify: d.verify, trashRoot: d.trash_root }),
  driveInfo: (drive: string) => invoke<DriveToolsInfo>("drive_info", { drive }),
  driveTool: (op: DriveOp, typed?: string) => invoke<string>("drive_tool", { op, typed: typed ?? null }),
  /** Give the drive in Windows the name it has here. */
  matchLabel: (locationId: string) => invoke<string>("match_label", { locationId }),
  listReformats: () => invoke<Reformat[]>("list_reformats"),
  startReformat: (ask: ReformatAsk) => invoke<string>("start_reformat", { ask }),
  resumeReformat: (id: string, holderId?: string, typed?: string) => invoke<string>("resume_reformat", { id, holderId: holderId ?? null, typed: typed ?? null }),
  dropReformat: (id: string, leave: boolean) => invoke<string>("drop_reformat", { id, leave }),
  restoreTrash: (locationId: string, base: string, stamp: string) =>
    invoke<TrashReport>("restore_trash", { locationId, base, stamp }),
  purgeTrash: (locationId: string, base?: string, stamp?: string) =>
    invoke<TrashReport>("purge_trash", { locationId, base: base ?? null, stamp: stamp ?? null }),

  pickFolder: async (title?: string): Promise<string | null> => {
    const picked = await open({ directory: true, multiple: false, title });
    return typeof picked === "string" ? picked : null;
  },

  onScanProgress: (cb: (p: ScanProgress) => void): Promise<UnlistenFn> =>
    listen<ScanProgress>("scan-progress", (e) => cb(e.payload)),
  onJobProgress: (cb: (p: JobProgress) => void): Promise<UnlistenFn> =>
    listen<JobProgress>("job-progress", (e) => cb(e.payload)),
  onApplyProgress: (cb: (p: JobProgress) => void): Promise<UnlistenFn> =>
    listen<JobProgress>("apply-progress", (e) => cb(e.payload)),
  onDriveEvent: (cb: (e: DriveEvent) => void): Promise<UnlistenFn> =>
    listen<DriveEvent>("drive-event", (e) => cb(e.payload)),
  onDeniedFiles: (cb: (d: DeniedFiles) => void): Promise<UnlistenFn> =>
    listen<DeniedFiles>("denied-files", (e) => cb(e.payload)),
  onFilesProgress: (cb: (p: JobProgress) => void): Promise<UnlistenFn> =>
    listen<JobProgress>("files-progress", (e) => cb(e.payload)),
  listSuggestions: () => invoke<Suggestion[]>("list_suggestions"),
  suggestedFiles: (id: number, limit: number) => invoke<SuggestedFile[]>("suggested_files", { id, limit }),
  answerSuggestion: (id: number, answer: "agree" | "no" | "again") => invoke<SuggestionTaken>("answer_suggestion", { id, answer }),
  claudeState: () => invoke<ClaudeState>("claude_state"),
  computerView: () => invoke<ComputerView>("computer_view"),
  computerList: (locationId: string, rel: string) => invoke<ComputerRow[]>("computer_list", { locationId, rel }),
  /** Names, sizes and dates again; the scans report as any other. */
  computerLook: () => invoke<void>("computer_look"),
  computerAddFolder: (path: string) => invoke<void>("computer_add_folder", { path }),
  computerRemoveFolder: (locationId: string, rel: string) => invoke<void>("computer_remove_folder", { locationId, rel }),
  computerLetClaude: (locationId: string, rel: string, on: boolean) => invoke<void>("computer_let_claude", { locationId, rel, on }),
  computerLeave: (picks: ComputerPick[], on: boolean) => invoke<void>("computer_leave", { picks, on }),
  computerUsualVault: (folder: string) => invoke<string | null>("computer_usual_vault", { folder }),
  computerBackUp: (picks: ComputerPick[], vaultId: string, folder: string) => invoke<PlannedReport>("computer_back_up", { picks, vaultId, folder }),
  computerFree: (picks: ComputerPick[]) => invoke<PlannedReport>("computer_free", { picks }),
  onSuggestionsChanged: (cb: () => void): Promise<UnlistenFn> => listen("suggestions-changed", () => cb()),
  onReformatsChanged: (cb: () => void): Promise<UnlistenFn> => listen("reformats-changed", () => cb()),
  onFilesErrors: (cb: (e: FilesErrors) => void): Promise<UnlistenFn> =>
    listen<FilesErrors>("files-errors", (e) => cb(e.payload)),
  onConflictQuestion: (cb: (q: ConflictQuestion) => void): Promise<UnlistenFn> =>
    listen<ConflictQuestion>("conflict-question", (e) => cb(e.payload)),
  onConflictClosed: (cb: (id: string) => void): Promise<UnlistenFn> =>
    listen<string>("conflict-closed", (e) => cb(e.payload)),
  onRecommendation: (cb: (r: Recommendation) => void): Promise<UnlistenFn> =>
    listen<Recommendation>("recommendation", (e) => cb(e.payload)),
  onDeviceReport: (cb: (r: DeviceReport) => void): Promise<UnlistenFn> =>
    listen<DeviceReport>("device-report", (e) => cb(e.payload)),
  onWorkReady: (cb: (r: ReadyReport) => void): Promise<UnlistenFn> =>
    listen<ReadyReport>("work-ready", (e) => cb(e.payload)),
  onRuleRun: (cb: (message: string) => void): Promise<UnlistenFn> =>
    listen<string>("rule-run", (e) => cb(e.payload)),
  onEjectProgress: (cb: (p: EjectProgress) => void): Promise<UnlistenFn> =>
    listen<EjectProgress>("eject-progress", (e) => cb(e.payload)),
  /** Eject chosen from the tray menu; carries the location's id. */
  onEjectRequest: (cb: (locationId: string) => void): Promise<UnlistenFn> =>
    listen<string>("eject-request", (e) => cb(e.payload)),
  onFinishState: (cb: (s: FinishState) => void): Promise<UnlistenFn> =>
    listen<FinishState>("finish-state", (e) => cb(e.payload)),
  onFinishReport: (cb: () => void): Promise<UnlistenFn> =>
    listen<null>("finish-report", () => cb()),
  onNavigate: (cb: (page: string) => void): Promise<UnlistenFn> =>
    listen<string>("navigate", (e) => cb(e.payload)),
  onPlanUpdated: (cb: (p: PlanSummary) => void): Promise<UnlistenFn> =>
    listen<PlanSummary>("plan-updated", (e) => cb(e.payload)),
};

export function errorText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e && typeof e === "object" && "message" in e) return String((e as Error).message);
  return String(e);
}
