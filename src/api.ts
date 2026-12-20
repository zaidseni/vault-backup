import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

export type LocationKind = "device" | "staging" | "vault" | "cloud" | "ignored";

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
}

export interface Location {
  id: string;
  name: string;
  kind: LocationKind;
  root_path: string;
  volume_label: string | null;
  total_bytes: number | null;
  free_bytes: number | null;
  last_seen: string | null;
  created_at: string;
  /** A retired vault keeps its record so its files can be moved to another vault. */
  retired_vault: boolean;
  online: boolean;
  file_count: number;
  byte_count: number;
  last_scan: string | null;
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
}

export type ActionKind = "copy" | "replace" | "delete" | "release";
export type ActionStatus = "pending" | "approved" | "rejected" | "done" | "failed";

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
}

export interface TargetPlan {
  location_id: string;
  name: string;
  kind: LocationKind;
  online: boolean;
  pending: number;
  approved: number;
  bytes: number;
}

export interface PlanSummary {
  targets: TargetPlan[];
  pending: number;
  approved: number;
  done: number;
}

export interface Settings {
  start_with_windows: boolean;
  close_to_tray: boolean;
  notifications: boolean;
  recommend_weeks: number[];
  last_recommended: string | null;
}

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
  kind: "unknown" | "attached" | "detached" | "ejected" | "eject_failed" | "catalog_corrupt";
  mount_point: string;
  disk: DiskInfo | null;
  location: Location | null;
  message: string | null;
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

export interface DupGroup {
  hash: string;
  size: number;
  wasted_bytes: number;
  entries: FileEntry[];
}

export interface DupResult {
  groups: DupGroup[];
  unhashed_candidates: number;
  total_wasted: number;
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
  current: string;
  done: boolean;
  error: string | null;
}

export interface JobProgress {
  run_id: number;
  job_id: string;
  phase: "scanning" | "copying" | "mirroring";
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
  done: boolean;
  status: string;
}

export const api = {
  listDisks: () => invoke<DiskInfo[]>("list_disks"),
  listLocations: () => invoke<Location[]>("list_locations"),
  addLocation: (name: string, kind: LocationKind, rootPath: string) =>
    invoke<Location>("add_location", { name, kind, rootPath }),
  updateLocation: (id: string, name: string, kind: LocationKind) =>
    invoke<Location>("update_location", { id, name, kind }),
  roleHistory: (locationId: string) => invoke<RoleChange[]>("role_history", { locationId }),
  removeLocation: (id: string) => invoke<void>("remove_location", { id }),
  startScan: (locationId: string, deep: boolean) =>
    invoke<string>("start_scan", { locationId, deep }),
  cancelOp: (opId: string) => invoke<void>("cancel_op", { opId }),
  activeOps: () => invoke<string[]>("active_ops"),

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
  listDuplicates: (scope: "within" | "all", limit = 200) =>
    invoke<DupResult>("list_duplicates", { scope, limit }),
  startHashCandidates: () => invoke<string>("start_hash_candidates"),

  standardFolders: () => invoke<string[]>("standard_folders"),
  resetCatalog: () => invoke<string>("reset_catalog"),
  catalogHealth: () => invoke<string>("catalog_health"),
  checkLayout: (locationId: string) => invoke<LayoutReport>("check_layout", { locationId }),
  prepareDisconnect: (locationId: string) => invoke<string>("prepare_disconnect", { locationId }),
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
  recommendation: () => invoke<Recommendation>("recommendation"),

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
  onRecommendation: (cb: (r: Recommendation) => void): Promise<UnlistenFn> =>
    listen<Recommendation>("recommendation", (e) => cb(e.payload)),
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
