import type { DriveHealth, Job, JobProgress, Location, OpState, PlanSummary, ScanProgress } from "./api";
import type { PromptInput } from "./components/Prompts";

export type Page = "dashboard" | "locations" | "pending" | "routines" | "library" | "sessions" | "changes" | "settings" | "activity";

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
  /** Running operations with their pause / waiting flags, refreshed every 2 s. */
  opStates: OpState[];
  /** Pause or resume an operation; the buttons read the state back from `opStates`. */
  setPaused: (opId: string, paused: boolean) => Promise<void>;
  plan: PlanSummary | null;
  /** Vault the Pending page should open on. */
  focusVault: string | null;
  setFocusVault: (id: string | null) => void;
  /** Drive whose panel the Drives page should open. */
  focusDrive: string | null;
  setFocusDrive: (id: string | null) => void;
  /** Folder the Library should open on (empty string for everything). */
  focusPath: string | null;
  setFocusPath: (path: string | null) => void;
  /** Routine the Routines page should open in its editor. */
  focusRoutine: string | null;
  setFocusRoutine: (id: string | null) => void;
  /** Last health reading per location (Windows' flag and the app's own evidence; SMART when read). */
  health: Record<string, DriveHealth>;
  /** Re-read a drive's health; `smart` also runs smartctl as administrator. */
  checkHealth: (id: string, smart?: boolean, deviceType?: string) => Promise<DriveHealth | null>;
  refreshPlan: () => Promise<void>;
  loading: boolean;
  refresh: () => Promise<void>;
  toast: (text: string, kind?: Toast["kind"]) => void;
  /** Queue a question or notice in the prompt dialog. */
  prompt: (p: PromptInput) => void;
  go: (page: Page) => void;
}

/** Safe disconnect, from any page: asks whether to refresh the record first. */
export function askDisconnect(store: Store, l: Location) {
  const scanning = !!store.scans[l.id] && !store.scans[l.id].done;
  store.prompt({ kind: "disconnect", location: l, scanning });
}

export function locationById(store: Store, id: string): Location | undefined {
  return store.locations.find((l) => l.id === id);
}

export function isPaused(store: Store, opId: string): boolean {
  return store.opStates.some((s) => s.key === opId && s.paused);
}

/** The Pause / Resume button every page shares; its label follows the backend. */
export function PauseButton({ opId, store }: { opId: string; store: Store }) {
  const paused = isPaused(store, opId);
  return <button className="btn btn-sm" onClick={() => void store.setPaused(opId, !paused)}>{paused ? "Resume" : "Pause"}</button>;
}
