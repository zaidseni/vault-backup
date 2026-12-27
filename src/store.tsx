import type { Filters } from "./components/FindBar";
import { api, errorText, type DriveHealth, type EjectProgress, type FinishAction, type FinishState, type Job, type JobProgress, type Location, type OpState, type PlanSummary, type Reformat, type ScanProgress, type Suggestion } from "./api";
import type { PromptInput } from "./components/Prompts";

export type Page = "home" | "files" | "plan" | "tidy" | "activity" | "sessions" | "changes" | "settings";
/** Names of earlier pages; `go` leads each to where its content is now. */
export type OldPage = "dashboard" | "library" | "locations" | "computer" | "scheduled" | "pending" | "routines";

/** What the one list of files shows. */
export type FileFilter = "all" | "not" | "wait" | "twice" | "gone" | "news" | "ideas";
export const PC = "pc";
export const NEW_DRIVE = "new";
export interface FilesView {
  filter: FileFilter;
  /** A drive's id, PC for this computer, NEW_DRIVE to add one, null for all. */
  place: string | null;
  /** The chosen folder or file. */
  path: string | null;
  query: string;
  /** What the search is narrowed to; null: nothing. */
  filters: Filters | null;
}
export type PlanTab = "map" | "rules" | "changes";

export interface Toast {
  id: number;
  kind: "info" | "error" | "success";
  text: string;
}

export interface Store {
  /** The drives; the places of this computer are apart. */
  locations: Location[];
  computers: Location[];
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
  /** Formats of registered drives that are not over. */
  reformats: Reformat[];
  refreshReformats: () => Promise<void>;
  /** What Claude suggests, then the last answers. */
  suggestions: Suggestion[];
  refreshSuggestions: () => Promise<void>;
  /** Running operations with their pause / waiting flags, refreshed every 2 s. */
  opStates: OpState[];
  /** Pause or resume an operation; the buttons read the state back from `opStates`. */
  setPaused: (opId: string, paused: boolean) => Promise<void>;
  /** Where each eject stands, keyed by location id. */
  ejects: Record<string, EjectProgress>;
  /** Forget the last eject of a drive, before a new one starts. */
  clearEject: (id: string) => void;
  /** What the computer does when everything is done. */
  finish: FinishState | null;
  setFinish: (action: FinishAction, force: boolean) => Promise<void>;
  /** Skip the rest of the countdown. */
  finishNow: () => Promise<void>;
  plan: PlanSummary | null;
  /** Vault the list of every change should open on. */
  focusVault: string | null;
  setFocusVault: (id: string | null) => void;
  /** What Files shows; `show` changes only what is given, and opens the page. */
  view: FilesView;
  show: (v: Partial<FilesView>) => void;
  /** Tab of the plan; `planPage` opens the page on it. */
  planTab: PlanTab;
  planPage: (tab: PlanTab) => void;
  /** Opens the sheet with everything about a drive. */
  details: (id: string) => void;
  /** Card of the map to open in the full editor. */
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
  go: (page: Page | OldPage) => void;
}

/** Something handed to the page that opens next, taken once. */
function handOver<T>() {
  let value: T | null = null;
  return { set(v: T) { value = v; }, take(): T | null { const v = value; value = null; return v; } };
}
/** The folder the change log opens on. */
export const historyOf = handOver<string>();

/** Eject, from any page: starts at once; asks only when a copy is running on it. */
export async function askDisconnect(store: Pick<Store, "prompt" | "toast" | "clearEject">, l: Location, refresh = false) {
  try {
    store.clearEject(l.id);
    const r = await api.prepareDisconnect(l.id, refresh, "ask");
    store.prompt({ kind: "disconnect", locationId: l.id, name: l.name, refresh, drives: r.drives, ask: !r.started });
  } catch (e) {
    store.toast(errorText(e), "error");
  }
}

/** Can this drive be ejected from the app? */
export function canEject(l: Location): boolean {
  return l.online && l.kind !== "cloud" && l.kind !== "ignored" && !l.root_path.toUpperCase().startsWith("C:");
}

export function locationById(store: Store, id: string): Location | undefined {
  return store.locations.find((l) => l.id === id) ?? store.computers.find((l) => l.id === id);
}

export function isPaused(store: Store, opId: string): boolean {
  return store.opStates.some((s) => s.key === opId && s.paused);
}

/** The Pause / Resume button every page shares; its label follows the backend. */
export function PauseButton({ opId, store }: { opId: string; store: Store }) {
  const paused = isPaused(store, opId);
  return <button className="btn btn-sm" onClick={() => void store.setPaused(opId, !paused)}>{paused ? "Resume" : "Pause"}</button>;
}
