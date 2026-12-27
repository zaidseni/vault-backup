import { useCallback, useEffect, useMemo, useState, type MouseEvent as ReactMouseEvent } from "react";
import { api, errorText, type Cleaning, type DedupScope, type FolderRow, type Holder, type TwiceRow } from "../api";
import { formatBytes, formatCount } from "../format";
import { openWith } from "../pages/Duplicates";
import { historyOf, locationById, type Store } from "../store";
import { useContextMenu, type MenuItem } from "./desk";

/* What every page says about a folder and offers for it: one state, one
   button, one menu (docs/DESIGN-v9-folders.md). */

export const nFiles = (n: number) => `${formatCount(n)} file${n === 1 ? "" : "s"}`;
export function list(names: string[]): string {
  if (names.length <= 1) return names.join("");
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}
const under = (path: string, top: string) => path.toLowerCase() === top.toLowerCase() || path.toLowerCase().startsWith(`${top.toLowerCase()}/`);

/** What to say when some work was approved: under way, or waiting for a drive. */
export function told(r: Cleaning, doing: string): string {
  if (r.files === 0) return "Nothing to do here any more.";
  if (r.started.length === 0 && r.missing.length > 0) return `${nFiles(r.files)} noted. Connect ${list(r.missing)}: it starts from Files, Waiting.`;
  return `${doing} ${nFiles(r.files)} (${formatBytes(r.bytes)})${r.missing.length > 0 ? `; the rest needs ${list(r.missing)}` : ""}.`;
}

export interface Twice { files: number; bytes: number; scope: DedupScope }
export type Tone = "ok" | "warn" | "danger" | "busy" | "muted";
export interface Said { tone: Tone; text: string; title: string }

/** The state of a folder in words, the most urgent first. */
export function states(r: FolderRow, twice?: Twice): Said[] {
  const out: Said[] = [];
  const all = (n: number) => (r.is_dir ? `${formatCount(n)} ` : "");
  if (r.gone > 0) out.push({ tone: "danger", text: `${all(r.gone)}gone`, title: "On record, not on the drive any more, and no other copy is known" });
  if (r.damaged > 0) out.push({ tone: "danger", text: `${all(r.damaged)}damaged`, title: "The copy on a vault no longer reads as it was written. Compare it with another copy before replacing it" });
  if (r.new > 0) out.push({ tone: "warn", text: r.is_dir ? `${formatCount(r.new)} not backed up` : "Not backed up", title: `${nFiles(r.new)} on no vault yet` });
  if (r.changed > 0) out.push({ tone: "warn", text: `${all(r.changed)}changed`, title: "A vault has an older version" });
  // The drives named may also be for the ones not decided yet.
  const waits = r.new + r.changed === 0 && r.needs.length > 0;
  if (r.going > 0) out.push({ tone: "busy", text: waits ? `${r.is_dir ? formatCount(r.going) : ""} ${r.is_dir && r.going > 1 ? "wait" : "waits"} for ${list(r.needs)}`.trim() : `${all(r.going)}on the way`, title: r.needs.length > 0 ? `Goes on when ${list(r.needs)} ${r.needs.length === 1 ? "is" : "are"} connected` : "Decided, being copied or next in line" });
  if (r.older > 0) out.push({ tone: "muted", text: `${all(r.older)}newer on the vault`, title: "The vault's version is the newer one, so nothing is copied over it" });
  if (twice && twice.files > 0) out.push({ tone: "warn", text: `There twice, ${formatBytes(twice.bytes)}`, title: `${nFiles(twice.files)} with a second copy that could go` });
  if (r.here > 0) out.push({ tone: "muted", text: `${r.here === r.files ? "" : `${formatCount(r.here)} `}only here, your choice`, title: "Not backed up because you said so" });
  if (out.length === 0) out.push({ tone: "ok", text: "Safe", title: `${nFiles(r.safe)} on a vault` });
  return out;
}

/** The part of the menu that only shows: every page has it for its folders. */
export function folderLinks(store: Store, path: string, inside = false): MenuItem[] {
  return [
    ...(inside ? [] : [{ label: "Show in Files", title: path, onClick: () => { store.show({ filter: "all", place: null, query: "", path }); } }]),
    { label: "History", title: `What the app did in ${path || "all folders"}`, onClick: () => { historyOf.set(path); store.go("changes"); } },
  ];
}

/** The steps for a folder, shared by every page that shows folders. */
export function useFolderSteps(store: Store, again: () => void) {
  const [busy, setBusy] = useState(false);
  const ctx = useContextMenu();

  const step = async (fn: () => Promise<string>) => {
    setBusy(true);
    try {
      store.toast(await fn(), "success");
      await store.refreshPlan();
      again();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const backUp = (path: string) => step(async () => told(await api.folderBackUp(path), "Backing up"));
  const keepHere = (path: string, on: boolean) =>
    step(async () => {
      await api.folderKeepHere(path, on);
      return on ? "It stays where it is and is not backed up." : "It is backed up again when you say so.";
    });
  const cleanUp = (path: string, twice?: Twice) => { openWith({ folder: path || null }, twice?.scope); store.show({ filter: "twice", place: null, query: "" }); };
  /** The drive that read back something else has the list. */
  const damaged = (r: FolderRow) => { const ids = r.holders.map((h) => h.location_id); store.details(ids.find((id) => (store.health[id]?.mismatches ?? 0) > 0) ?? ids[0]); };
  const review = () => { store.planPage("changes"); };

  /** The one next step, if there is one. */
  const next = (r: FolderRow, twice?: Twice): { label: string; title: string; run: () => void } | null => {
    if (r.ready > 0) return { label: "Back up", title: `Copy ${nFiles(r.ready)}${r.goes_to.length > 0 ? ` to ${list(r.goes_to.map((h) => locationById(store, h.location_id)?.name ?? "a vault"))}` : ""}`, run: () => void backUp(r.path) };
    if (r.new + r.changed > 0) return { label: "Look", title: "It has no place on a vault yet: see it under Plan", run: review };
    if (twice && twice.files > 0) return { label: "Clean up", title: "See the copies and choose which stays", run: () => cleanUp(r.path, twice) };
    if (r.damaged > 0) return { label: "Look", title: "See which files did not read back as they were", run: () => damaged(r) };
    if (r.older > 0) return { label: "Look", title: "Choose which version stays", run: review };
    return null;
  };

  const items = (r: FolderRow, twice?: Twice, more: MenuItem[] = []): MenuItem[] => {
    const canStay = mayStay(store, r);
    return [
      ...more,
      ...(more.length > 0 ? ["-" as const] : []),
      { label: r.ready > 0 ? `Back up ${nFiles(r.ready)}` : "Back up", primary: more.length === 0, disabled: busy || r.ready === 0, title: r.ready === 0 ? "Nothing new here to copy" : undefined, onClick: () => void backUp(r.path) },
      { label: twice && twice.files > 0 ? `Clean up ${formatBytes(twice.bytes)}…` : "Clean up…", disabled: !r.is_dir, title: "Files that are there twice", onClick: () => cleanUp(r.path, twice) },
      ...(canStay || r.kept_here
        ? [{ label: r.kept_here ? "Back it up again" : "Keep only here", disabled: busy, title: r.kept_here ? "It counts as not backed up again" : "Never back it up. Copies already on a vault stay there", onClick: () => void keepHere(r.path, !r.kept_here) }]
        : []),
      "-",
      ...folderLinks(store, r.path, more.length > 0),
    ];
  };
  const openMenu = (e: ReactMouseEvent, r: FolderRow, twice?: Twice, more?: MenuItem[], under?: DOMRect) => ctx.open(e, items(r, twice, more), under);
  return { busy, step, backUp, keepHere, cleanUp, next, openMenu, menu: ctx.menu };
}
/** Only what is on a device or in the cloud can be left out of the backup. */
export const mayStay = (store: Store, r: FolderRow) => r.is_dir && r.path !== "" && r.holders.some((h) => { const l = locationById(store, h.location_id); return l?.kind === "device" || l?.kind === "cloud" || l?.retired_vault; });

export type FolderSteps = ReturnType<typeof useFolderSteps>;

export function States({ row, twice }: { row: FolderRow; twice?: Twice }) {
  return <span className="fo-states">{states(row, twice).map((s) => <span key={s.text} className={`fo-state ${s.tone}`} title={s.title}>{s.text}</span>)}</span>;
}

export function Holders({ store, holders, files }: { store: Store; holders: Holder[]; files: number }) {
  return (
    <span className="lib-where">
      {holders.map((h) => {
        const l = locationById(store, h.location_id);
        return (
          <span key={h.location_id} className={`holder holder-${l?.kind ?? "unknown"} ${l && !l.online ? "off" : ""}`} title={`${nFiles(h.files)}${h.files < files ? ` of ${formatCount(files)}` : ""}, ${formatBytes(h.bytes)}${l && !l.online ? " (not connected)" : ""}`}>
            {l?.name ?? "removed drive"}
          </span>
        );
      })}
    </span>
  );
}

/** Reads again what is on screen whenever a scan or a copy changed something. */
export function useCatalogKey(store: Store): string {
  return `${store.plan?.done ?? 0}/${store.plan?.pending ?? 0}/${store.plan?.approved ?? 0}/${store.locations.map((l) => `${l.id}:${l.online ? 1 : 0}:${l.file_count}:${l.last_scan ?? ""}`).join(",")}`;
}

/** Files that are there twice, added up for any folder. */
export function useTwice(store: Store): (path: string, isDir?: boolean) => Twice {
  const [rows, setRows] = useState<TwiceRow[]>([]);
  const key = useCatalogKey(store);
  useEffect(() => {
    let old = false;
    api.folderTwice().then((r) => { if (!old) setRows(r); }).catch(() => {});
    return () => { old = true; };
  }, [key]);
  return useCallback((path, isDir = true) => {
    const t: Twice = { files: 0, bytes: 0, scope: "vaults" };
    if (isDir) for (const r of rows) if (path === "" || under(r.folder, path)) { t.files += r.files; t.bytes += r.bytes; if (r.scope === "within") t.scope = r.scope; }
    return t;
  }, [rows]);
}

/** Something to do in it, or under way. */
export const needsYou = (r: FolderRow, two?: Twice) => r.new + r.changed + r.gone + r.damaged + r.older + r.going > 0 || (!!two && two.files > 0);

/** The folders on top and the sum of everything. */
export function useFolders(store: Store, extra = 0) {
  const [tree, setTree] = useState<{ rows: FolderRow[]; sum: FolderRow } | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const key = `${useCatalogKey(store)}/${extra}`;
  useEffect(() => {
    let old = false;
    api.folderTree("").then((t) => { if (!old) { setTree(t); setFailed(null); } }).catch((e) => { if (!old) setFailed(errorText(e)); });
    return () => { old = true; };
  }, [key]);
  return useMemo(() => ({ tree, failed, key }), [tree, failed, key]);
}
