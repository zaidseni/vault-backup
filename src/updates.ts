// Click-to-update: the app asks GitHub for the latest release, compares the
// version, and installs the signed installer on the owner's say-so. The state
// is a tiny external store so the sidebar and Settings show the same thing.
import { useSyncExternalStore } from "react";
import { check, type Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";
import { getVersion } from "@tauri-apps/api/app";

export type UpdateState =
  | { phase: "idle"; checked: string | null }
  | { phase: "checking"; checked: string | null }
  | { phase: "none"; checked: string }
  | { phase: "available"; checked: string; version: string; notes: string; date: string | null }
  | { phase: "downloading"; version: string; downloaded: number; total: number | null }
  | { phase: "installing"; version: string }
  | { phase: "error"; checked: string | null; message: string };

let state: UpdateState = { phase: "idle", checked: null };
let current = "";
let pending: Update | null = null;
const listeners = new Set<() => void>();

function set(next: UpdateState) {
  state = next;
  listeners.forEach((l) => l());
}

/** The running version, read once. */
export async function currentVersion(): Promise<string> {
  if (!current) current = await getVersion().catch(() => "");
  return current;
}

/** Ask GitHub. Quiet: a failure only records itself (startup checks). */
export async function checkForUpdate(): Promise<UpdateState> {
  if (state.phase === "checking" || state.phase === "downloading" || state.phase === "installing") return state;
  const checked = "checked" in state ? state.checked : null;
  set({ phase: "checking", checked });
  const now = new Date().toISOString();
  try {
    const u = await check({ timeout: 20_000 });
    if (!u) {
      pending = null;
      set({ phase: "none", checked: now });
    } else {
      pending = u;
      set({ phase: "available", checked: now, version: u.version, notes: (u.body ?? "").trim(), date: u.date ?? null });
    }
  } catch (e) {
    pending = null;
    set({ phase: "error", checked: now, message: describe(e) });
  }
  return state;
}

/** Download, install and restart. Windows closes the app for the installer. */
export async function installUpdate(): Promise<void> {
  const u = pending;
  if (!u || state.phase !== "available") return;
  const version = u.version;
  set({ phase: "downloading", version, downloaded: 0, total: null });
  let downloaded = 0;
  let total: number | null = null;
  try {
    await u.downloadAndInstall((ev) => {
      if (ev.event === "Started") {
        total = ev.data.contentLength ?? null;
        set({ phase: "downloading", version, downloaded, total });
      } else if (ev.event === "Progress") {
        downloaded += ev.data.chunkLength;
        set({ phase: "downloading", version, downloaded, total });
      } else if (ev.event === "Finished") {
        set({ phase: "installing", version });
      }
    });
    await relaunch();
  } catch (e) {
    set({ phase: "error", checked: new Date().toISOString(), message: describe(e) });
  }
}

function describe(e: unknown): string {
  const text = typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e);
  if (/Could not fetch a valid release JSON|404/.test(text)) return "No release is published yet.";
  if (/dns|resolve|connect|network|timed? ?out|offline/i.test(text)) return "GitHub could not be reached. Try again when you are online.";
  if (/signature/i.test(text)) return "The download did not match the app's signing key, so it was not installed.";
  return text;
}

export function useUpdateState(): UpdateState {
  return useSyncExternalStore((l) => {
    listeners.add(l);
    return () => listeners.delete(l);
  }, () => state);
}
