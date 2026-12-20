import type { Job, JobProgress, Location, PlanSummary, ScanProgress } from "./api";

export type Page = "dashboard" | "locations" | "pending" | "jobs" | "catalog" | "duplicates" | "sessions" | "settings" | "files" | "activity";

export interface Toast {
  id: number;
  kind: "info" | "error" | "success";
  text: string;
}

export interface Store {
  locations: Location[];
  jobs: Job[];
  /** Live scan progress keyed by location id ("candidates" for duplicate hashing). */
  scans: Record<string, ScanProgress>;
  /** Live backup progress keyed by job id. */
  runs: Record<string, JobProgress>;
  /** Live apply progress keyed by vault id. */
  applies: Record<string, JobProgress>;
  /** Live copy / move progress from the Files page, keyed by op id. */
  fileOps: Record<string, JobProgress>;
  /** Errors reported by finished file operations, keyed by op id. */
  fileErrors: Record<string, string[]>;
  dismissFileOp: (opId: string) => void;
  plan: PlanSummary | null;
  /** Vault the Pending page should open on. */
  focusVault: string | null;
  setFocusVault: (id: string | null) => void;
  refreshPlan: () => Promise<void>;
  loading: boolean;
  refresh: () => Promise<void>;
  toast: (text: string, kind?: Toast["kind"]) => void;
  go: (page: Page) => void;
}

export function locationById(store: Store, id: string): Location | undefined {
  return store.locations.find((l) => l.id === id);
}
