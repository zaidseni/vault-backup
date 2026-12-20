import type { Job, JobProgress, Location, ScanProgress } from "./api";

export type Page = "dashboard" | "locations" | "jobs" | "catalog" | "duplicates";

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
  loading: boolean;
  refresh: () => Promise<void>;
  toast: (text: string, kind?: Toast["kind"]) => void;
  go: (page: Page) => void;
}

export function locationById(store: Store, id: string): Location | undefined {
  return store.locations.find((l) => l.id === id);
}
