import { useCallback, useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";
import { api, errorText, type Cleaning, type DedupScope, type FolderRow, type Holder, type TwiceRow } from "../api";
import { formatBytes, formatCount, formatDate, timeAgo } from "../format";
import { openWith } from "../pages/Duplicates";
import { askDisconnect, canEject, everyChange, findOn, historyOf, locationById, type Store } from "../store";
import { useContextMenu, type MenuItem } from "./desk";
import { HealthLight, whereNow } from "./ui";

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
  if (r.started.length === 0 && r.missing.length > 0) return `${nFiles(r.files)} noted. Connect ${list(r.missing)}, then press Do it now.`;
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
    ...(inside ? [] : [{ label: "Find in it", title: path, onClick: () => { store.setFocusPath(path); store.go("library"); } }]),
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
  const cleanUp = (path: string, twice?: Twice) => { openWith({ folder: path }, twice?.scope); findOn.set({ tab: "dups" }); store.go("library"); window.dispatchEvent(new Event("vb:find-on")); };
  const look = (path: string) => { store.setFocusPath(path); store.go("library"); };
  const review = () => { everyChange.set(true); store.go("pending"); window.dispatchEvent(new Event("vb:every")); };

  /** The one next step, if there is one. */
  const next = (r: FolderRow, twice?: Twice): { label: string; title: string; run: () => void } | null => {
    if (r.ready > 0) return { label: "Back up", title: `Copy ${nFiles(r.ready)}${r.goes_to.length > 0 ? ` to ${list(r.goes_to.map((h) => locationById(store, h.location_id)?.name ?? "a vault"))}` : ""}`, run: () => void backUp(r.path) };
    if (r.new + r.changed > 0) return { label: "Look", title: "It has no place on a vault yet: see Back up", run: review };
    if (twice && twice.files > 0) return { label: "Clean up", title: "See the copies and choose which stays", run: () => cleanUp(r.path, twice) };
    if (r.damaged > 0) return { label: "Look", title: "Find the copies of these files", run: () => look(r.path) };
    if (r.older > 0) return { label: "Look", title: "Choose which version stays", run: review };
    return null;
  };

  const items = (r: FolderRow, twice?: Twice, more: MenuItem[] = []): MenuItem[] => {
    const canStay = r.is_dir && r.path !== "" && r.holders.some((h) => { const l = locationById(store, h.location_id); return l?.kind === "device" || l?.kind === "cloud" || l?.retired_vault; });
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
  return { busy, step, backUp, next, openMenu, menu: ctx.menu };
}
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

/** The folders of all drives as one tree; opened folders are remembered. */
export function FolderTable({ store, roots, only, reloadKey, steps, twice }: {
  store: Store; roots: FolderRow[]; only?: (r: FolderRow, twice: Twice) => boolean; reloadKey: string; steps: FolderSteps; twice: (path: string, isDir?: boolean) => Twice;
}) {
  const [open, setOpen] = useState<string[]>(() => { try { const v = JSON.parse(sessionStorage.getItem("vb-home-open") ?? "[]"); return Array.isArray(v) ? v : []; } catch { return []; } });
  const [kids, setKids] = useState<Record<string, { rows: FolderRow[]; truncated: boolean }>>({});
  const turn = useRef(0);
  const read = useCallback(async (path: string, mine: number) => {
    try {
      const t = await api.folderTree(path);
      if (turn.current === mine) setKids((k) => ({ ...k, [path]: { rows: t.rows, truncated: t.truncated } }));
    } catch (e) {
      if (turn.current === mine) store.toast(errorText(e), "error");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  // What is open is read again; the old rows stay until the new ones are there.
  useEffect(() => {
    const mine = ++turn.current;
    for (const p of open) void read(p, mine);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reloadKey, read]);
  const toggle = (path: string) => {
    const now = open.includes(path) ? open.filter((p) => p !== path) : [...open, path];
    setOpen(now);
    sessionStorage.setItem("vb-home-open", JSON.stringify(now));
    if (now.includes(path)) void read(path, turn.current);
  };

  const lines: { r: FolderRow | null; depth: number; key: string; text?: string }[] = [];
  const walk = (rows: FolderRow[], depth: number) => {
    for (const r of rows) {
      if (only && !only(r, twice(r.path, r.is_dir))) continue;
      lines.push({ r, depth, key: `${r.is_dir ? "d" : "f"}:${r.path}` });
      if (!r.is_dir || !open.includes(r.path)) continue;
      const k = kids[r.path];
      if (!k) lines.push({ r: null, depth: depth + 1, key: `w:${r.path}`, text: "Reading…" });
      else {
        walk(k.rows, depth + 1);
        if (k.truncated) lines.push({ r: null, depth: depth + 1, key: `t:${r.path}`, text: "Only the first 1,000 are shown." });
      }
    }
  };
  walk(roots, 0);
  if (lines.length === 0) return <div className="small muted">Nothing needs you.</div>;
  return (
    <table className="table compact fo-table">
      <thead><tr><th>Folder</th><th>State</th><th>Kept on</th><th /></tr></thead>
      <tbody>
        {lines.map(({ r, depth, key, text }) => {
          if (!r) return <tr key={key}><td colSpan={4} className="small muted" style={{ paddingLeft: 30 + depth * 18 }}>{text}</td></tr>;
          const two = twice(r.path, r.is_dir);
          const next = steps.next(r, two);
          return (
            <tr key={key} onContextMenu={(e) => steps.openMenu(e, r, two)}>
              <td className="fo-name" style={{ paddingLeft: 8 + depth * 18 }}>
                {r.is_dir ? (
                  <button className="link-btn" aria-expanded={open.includes(r.path)} title={`${nFiles(r.files)}, ${formatBytes(r.bytes)}`} onClick={() => toggle(r.path)}>
                    <span className={`chev ${open.includes(r.path) ? "open" : ""}`}>▶</span>{r.name}
                  </button>
                ) : <span className="fo-file" title={formatBytes(r.bytes)}>{r.name}</span>}
              </td>
              <td><States row={r} twice={two} /></td>
              <td><Holders store={store} holders={r.holders} files={r.files} /></td>
              <td className="fo-acts">
                {next && <button className="btn btn-sm" disabled={steps.busy} title={next.title} onClick={next.run}>{next.label}</button>}
                <button className="btn btn-sm btn-ghost fo-more" aria-label={`More for ${r.name}`} title="More" onClick={(e) => steps.openMenu(e, r, two, undefined, e.currentTarget.getBoundingClientRect())}>⋯</button>
              </td>
            </tr>
          );
        })}
      </tbody>
    </table>
  );
}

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

/** The drives the files are on, small: health, whether they are here, eject. */
export function KeptOn({ store }: { store: Store }) {
  const drives = store.locations.filter((l) => l.kind !== "ignored");
  if (drives.length === 0) return null;
  return (
    <div className="home-kept">
      <span className="small muted">Kept on</span>
      {drives.map((l) => (
        <span key={l.id} className={`chip chip-drive ${l.online ? "" : "off"}`}>
          <button className="link-btn" title={l.online ? `${whereNow(l)}${l.total_bytes ? ` · ${formatBytes(l.free_bytes)} free of ${formatBytes(l.total_bytes)}` : ""}` : `Last seen ${formatDate(l.last_seen)}`} onClick={() => { store.setFocusDrive(l.id); store.go("locations"); }}>
            <HealthLight health={store.health[l.id]} online={l.online} /> <b>{l.name}</b> <span className="muted">{l.online ? "connected" : `away, seen ${timeAgo(l.last_seen)}`}</span>
          </button>
          {canEject(l) && <button className="link-btn small chip-eject" disabled={store.opStates.some((o) => o.key === `disconnect:${l.id}`)} title={`Make ${l.name} safe to unplug`} onClick={() => void askDisconnect(store, l)}>Eject</button>}
        </span>
      ))}
    </div>
  );
}
