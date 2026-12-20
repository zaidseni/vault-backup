import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";

export type LocationKind = "source" | "vault" | "cloud";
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
    invoke<void>("update_location", { id, name, kind }),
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

  pickFolder: async (title?: string): Promise<string | null> => {
    const picked = await open({ directory: true, multiple: false, title });
    return typeof picked === "string" ? picked : null;
  },

  onScanProgress: (cb: (p: ScanProgress) => void): Promise<UnlistenFn> =>
    listen<ScanProgress>("scan-progress", (e) => cb(e.payload)),
  onJobProgress: (cb: (p: JobProgress) => void): Promise<UnlistenFn> =>
    listen<JobProgress>("job-progress", (e) => cb(e.payload)),
};

export function errorText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e && typeof e === "object" && "message" in e) return String((e as Error).message);
  return String(e);
}
