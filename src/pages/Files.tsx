import { useCallback, useEffect, useMemo, useRef, useState, type DragEvent, type MouseEvent } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { api, errorText, type ConflictPolicy, type DirEntry, type DirListing, type JobProgress, type Measure, CONFLICT_POLICIES } from "../api";
import { formatBytes, formatCount, formatMtime } from "../format";
import { type Store } from "../store";
import { Help } from "../components/ui";
import { placeOf } from "../components/Work";
import { useContextMenu, useWindowed, type MenuItem } from "../components/desk";

const DAY = new Intl.DateTimeFormat(undefined, { year: "numeric", month: "short", day: "numeric" });

const TRASH_DIR = ".vault-backup-trash";

type Side = "left" | "right";

/** A place on a drive that is not connected, shown from the record. */
const isAway = (path: string) => path.startsWith("vault://");

/** What is in an opened folder: its entries, or how asking for them went. */
type Inside = DirEntry[] | "loading" | { error: string };

interface PaneState {
  path: string;
  listing: DirListing | null;
  open: Record<string, Inside>;
  selected: Set<string>;
  anchor: string | null;
  showHidden: boolean;
  error: string | null;
}

const empty = (path: string): PaneState => ({ path, listing: null, open: {}, selected: new Set(), anchor: null, showHidden: false, error: null });

/** One line of the tree. */
type Row =
  | { kind: "entry"; key: string; depth: number; e: DirEntry; open: boolean; coming?: string }
  | { kind: "coming"; key: string; depth: number; name: string; isDir: boolean; coming: string }
  | { kind: "note"; key: string; depth: number; text: string; bad: boolean };

const sep = (path: string) => (isAway(path) ? "/" : "\\");
const inside = (path: string, folder: string) => path.toLowerCase().startsWith((folder.endsWith(sep(folder)) ? folder : folder + sep(folder)).toLowerCase());
/** A chosen folder brings what is in it: that is not copied twice. */
const outermost = (paths: string[]) => paths.filter((p) => !paths.some((o) => o !== p && inside(p, o)));

/** One spelling for a path, to compare by. */
const same = (path: string) => path.replace(/\//g, "\\").replace(/(.)\\$/, "$1").toLowerCase();
/** The deepest folder that holds all of these; the drives when there is none. */
function commonFolder(paths: string[]): string {
  const cut = (p: string) => p.slice(0, Math.max(p.lastIndexOf("\\"), p.lastIndexOf("/")));
  let top = cut(paths[0]);
  while (top && !paths.every((p) => same(p).startsWith(same(top) + "\\"))) top = cut(top);
  return /^[A-Za-z]:$/.test(top) ? `${top}\\` : top === "\\" || top === "vault:" || top === "vault:/" ? "" : top;
}

/** How far each thing of a running copy into this folder is. */
function comingInto(ops: JobProgress[], path: string): Map<string, { name: string; isDir: boolean; coming: string }> {
  const out = new Map<string, { name: string; isDir: boolean; coming: string }>();
  for (const p of ops) {
    if (p.done || !path || p.to.replace(/\\$/, "").toLowerCase() !== path.replace(/\\$/, "").toLowerCase()) continue;
    const at = p.phase === "scanning" ? -1 : p.items.findIndex((i) => i.name.toLowerCase() === p.current.split(/[\\/]/)[0].toLowerCase());
    // Only the first 200 are listed: at something else, it is past them.
    const past = at < 0 && p.phase !== "scanning" && !!p.current;
    p.items.forEach((i, n) => out.set(i.name.toLowerCase(), { name: i.name, isDir: i.is_dir, coming: past || (at >= 0 && n < at) ? "arrived" : n === at ? "arriving" : "waiting" }));
  }
  return out;
}

function rowsOf(pane: PaneState, coming: Map<string, { name: string; isDir: boolean; coming: string }>): Row[] {
  const rows: Row[] = [];
  const add = (entries: DirEntry[], depth: number) => {
    for (const e of entries) {
      if (e.hidden && !pane.showHidden) continue;
      const kid = e.is_dir ? pane.open[e.path] : undefined;
      rows.push({ kind: "entry", key: e.path, depth, e, open: kid !== undefined, coming: depth === 0 ? coming.get(e.name.toLowerCase())?.coming : undefined });
      if (kid === undefined) continue;
      if (kid === "loading") rows.push({ kind: "note", key: `${e.path}?`, depth: depth + 1, text: "Looking…", bad: false });
      else if (!Array.isArray(kid)) rows.push({ kind: "note", key: `${e.path}?`, depth: depth + 1, text: kid.error, bad: true });
      else if (!kid.some((k) => !k.hidden || pane.showHidden)) rows.push({ kind: "note", key: `${e.path}?`, depth: depth + 1, text: "Empty", bad: false });
      else add(kid, depth + 1);
    }
  };
  const entries = pane.listing?.entries ?? [];
  const here = new Set(entries.map((e) => e.name.toLowerCase()));
  const ghosts = [...coming].filter(([k]) => !here.has(k)).map(([k, c]): Row => ({ kind: "coming", key: `+${k}`, depth: 0, name: c.name, isDir: c.isDir, coming: c.coming }));
  add(entries, 0);
  if (ghosts.length === 0) return rows;
  // Where they will stand once they are there: folders first, by name.
  const at = (r: Row): [boolean, string] => (r.kind === "entry" ? [r.e.is_dir, r.e.name.toLowerCase()] : r.kind === "coming" ? [r.isDir, r.name.toLowerCase()] : [false, ""]);
  const before = (a: Row, b: Row) => { const [ad, an] = at(a), [bd, bn] = at(b); return ad !== bd ? ad : an < bn; };
  ghosts.sort((a, b) => (before(a, b) ? -1 : 1));
  const out: Row[] = [];
  for (const r of rows) {
    if (r.kind === "entry" && r.depth === 0) while (ghosts.length > 0 && before(ghosts[0], r)) out.push(ghosts.shift()!);
    out.push(r);
  }
  return [...out, ...ghosts];
}

const ICON = {
  folder: "M1.5 3.5h4.2l1.6 1.7h7.2v8h-13z",
  file: "M3.5 1.5h5.6l3.4 3.4v9.6h-9zM9 1.6v3.5h3.4",
  drive: "M2 4.5h12v7H2zM4 9.4h4M11.4 9.4h.6",
};
function Icon({ kind }: { kind: keyof typeof ICON }) {
  return <svg className={`f-icon f-${kind}`} width="15" height="15" viewBox="0 0 16 16" aria-hidden="true"><path d={ICON[kind]} fill={kind === "folder" ? "currentColor" : "none"} stroke="currentColor" strokeWidth="1.1" strokeLinejoin="round" /></svg>;
}

interface PaneActions {
  onSelect: (e: DirEntry, ev: MouseEvent) => void;
  onOpen: (e: DirEntry) => void;
  onToggle: (e: DirEntry) => void;
  onMenu: (e: DirEntry | null, ev: MouseEvent) => void;
  onDragStart: (e: DirEntry, ev: DragEvent) => void;
}

/** The tree of one pane; only the rows in view are drawn. */
function Tree({ rows, selected, atRoot, error, dropOn, act }: { rows: Row[]; selected: Set<string>; atRoot: boolean; error: string | null; dropOn: string | null; act: PaneActions }) {
  const w = useWindowed(rows.length);
  const pad = (depth: number) => ({ paddingLeft: 8 + depth * 18 });
  return (
    <div className="pane-list" ref={w.box} onContextMenu={(ev) => act.onMenu(null, ev)}>
      {error && <div className="callout warn" style={{ margin: 10 }}>{error}</div>}
      <table>
        <thead>
          <tr><th className="f-name">Name</th><th className="right f-files">Files</th><th className="right f-size">Size</th><th className="f-date">Modified</th></tr>
        </thead>
        <tbody>
          {w.before > 0 && <tr className="gap"><td colSpan={4} style={{ height: w.before }} /></tr>}
          {rows.slice(w.from, w.to).map((r) => {
            if (r.kind === "note") return <tr key={r.key} data-row><td colSpan={4} className={r.bad ? "warn" : "muted"} style={pad(r.depth)}><span className="f-twist" />{r.text}</td></tr>;
            if (r.kind === "coming") {
              return <tr key={r.key} data-row className="coming" title={r.coming}><td style={pad(r.depth)}><span className="f-twist" /><Icon kind={r.isDir ? "folder" : "file"} />{r.name}</td><td /><td /><td>{r.coming}</td></tr>;
            }
            const e = r.e;
            return (
              <tr key={r.key} data-row data-dir={e.is_dir ? e.path : undefined} className={`${selected.has(e.path) ? "sel" : ""} ${e.hidden || e.away ? "hid" : ""} ${dropOn === e.path ? "drop" : ""}`} draggable={!atRoot || r.depth > 0} aria-selected={selected.has(e.path)}
                onClick={(ev) => act.onSelect(e, ev)} onDoubleClick={() => act.onOpen(e)} onContextMenu={(ev) => act.onMenu(e, ev)} onDragStart={(ev) => act.onDragStart(e, ev)}>
                <td style={pad(r.depth)} title={e.away ? (atRoot && r.depth === 0 ? "Not connected: what the last scan found" : undefined) : e.path}>
                  {e.is_dir ? <button className="f-twist" aria-label={`${r.open ? "Close" : "Open"} ${e.name}`} aria-expanded={r.open} onClick={(ev) => { ev.stopPropagation(); act.onToggle(e); }} onDoubleClick={(ev) => ev.stopPropagation()}>{r.open ? "▾" : "▸"}</button> : <span className="f-twist" />}
                  <Icon kind={atRoot && r.depth === 0 ? "drive" : e.is_dir ? "folder" : "file"} />{e.name}
                </td>
                <td className="right muted">{e.files != null ? formatCount(e.files) : ""}</td>
                <td className="right">{e.is_dir ? (e.size ? formatBytes(e.size) : "") : formatBytes(e.size)}</td>
                <td className={r.coming ? "coming-tag" : "muted"} title={e.mtime ? formatMtime(e.mtime) : undefined}>{r.coming ?? (e.mtime ? DAY.format(e.mtime * 1000) : "")}</td>
              </tr>
            );
          })}
          {w.after > 0 && <tr className="gap"><td colSpan={4} style={{ height: w.after }} /></tr>}
          {rows.length === 0 && !error && <tr><td colSpan={4} className="muted">Empty</td></tr>}
        </tbody>
      </table>
    </div>
  );
}

/** Where a pane is: every folder on the way is a click; a click beside them types. */
function Crumbs({ store, path, away, go }: { store: Store; path: string; away: string | null; go: (path: string) => void }) {
  const [typing, setTyping] = useState<string | null>(null);
  if (typing !== null) {
    return <input className="crumbs-edit" autoFocus aria-label="Folder" value={typing} onChange={(e) => setTyping(e.target.value)} onBlur={() => setTyping(null)}
      onKeyDown={(e) => { if (e.key === "Enter") { go(typing); setTyping(null); } if (e.key === "Escape") { e.stopPropagation(); setTyping(null); } }} />;
  }
  const crumbs: { name: string; path: string }[] = [];
  if (path) {
    const place = isAway(path) ? undefined : placeOf(store.locations, path);
    const root = isAway(path) ? path.split("/").slice(0, 3).join("/") : place?.root_path ?? /^(\\\\[^\\]+\\[^\\]+\\?|[A-Za-z]:\\?)/.exec(path)?.[0] ?? path;
    crumbs.push({ name: away ?? place?.name ?? root.replace(/\\$/, ""), path: root });
    let at = root.replace(/[\\/]$/, "");
    for (const part of path.slice(root.length).split(/[\\/]/).filter(Boolean)) {
      at += sep(path) + part;
      crumbs.push({ name: part, path: at });
    }
  }
  return (
    <div className="crumbs" title={isAway(path) ? "Not connected: what the last scan found" : path || undefined} onClick={(e) => { if (e.target === e.currentTarget && !isAway(path)) setTyping(path); }}>
      <button onClick={() => go("")}>Drives</button>
      {crumbs.map((c, i) => <span key={c.path} className="crumb"><span className="muted">›</span><button className={i === crumbs.length - 1 ? "here" : ""} onClick={() => go(c.path)}>{c.name}</button></span>)}
    </div>
  );
}

/**
 * The copier: a two-pane file browser as a sheet over Find or Drives. Copy
 * and move go through the backup engine. `sources` are chosen in the left pane,
 * which opens as far as they are; without them it opens on `start`, or on the
 * drives.
 */
export default function Files({ store, sources, start, onClose }: { store: Store; sources: string[]; start?: string; onClose: () => void }) {
  const [panes, setPanes] = useState<Record<Side, PaneState>>({ left: empty(""), right: empty("") });
  const [active, setActive] = useState<Side>("left");
  const [policy, setPolicy] = useState<ConflictPolicy | "">("");
  const [drop, setDrop] = useState<{ side: Side; dir: string | null } | null>(null);
  const ctx = useContextMenu();
  const [busy, setBusy] = useState(false);
  const panesRef = useRef(panes);
  panesRef.current = panes;
  // Read through refs from the drag-drop listener, which is registered once.
  const policyRef = useRef(policy);
  policyRef.current = policy;
  const leftPaneRef = useRef<HTMLElement | null>(null);

  // A slow drive may answer after another folder was opened: only the last
  // question of a pane counts, or a copy could go to the wrong place.
  const asked = useRef<Record<Side, number>>({ left: 0, right: 0 });
  const load = useCallback(async (side: Side, path: string, keepSelection = false) => {
    const mine = ++asked.current[side];
    try {
      // What was open stays open, with what is in it now.
      const was = keepSelection ? Object.keys(panesRef.current[side].open) : [];
      const [listing, ...kids] = await Promise.all([api.listDir(path), ...was.map((p) => api.listDir(p).then((l) => l.entries as Inside).catch(() => null))]);
      if (mine !== asked.current[side]) return;
      setPanes((p) => {
        const open: PaneState["open"] = {};
        was.forEach((k, i) => { const v = kids[i]; if (v && p[side].open[k] !== undefined) open[k] = v; });
        const all = new Set([...listing.entries, ...Object.values(open).flatMap((v) => (Array.isArray(v) ? v : []))].map((e) => e.path));
        const selected = keepSelection ? new Set([...p[side].selected].filter((s) => all.has(s))) : new Set<string>();
        return { ...p, [side]: { ...p[side], path: listing.path, listing, open, selected, anchor: keepSelection ? p[side].anchor : null, error: null } };
      });
      return listing;
    } catch (e) {
      if (mine !== asked.current[side]) return;
      setPanes((p) => ({ ...p, [side]: { ...p[side], error: errorText(e) } }));
    }
  }, []);

  const toggle = useCallback(async (side: Side, e: DirEntry) => {
    if (panesRef.current[side].open[e.path] !== undefined) {
      setPanes((p) => {
        // What is closed is not chosen any more: nobody could see it.
        const open = Object.fromEntries(Object.entries(p[side].open).filter(([k]) => k !== e.path && !inside(k, e.path)));
        return { ...p, [side]: { ...p[side], open, selected: new Set([...p[side].selected].filter((s) => !inside(s, e.path))) } };
      });
      return;
    }
    const set = (v: Inside, first = false) => setPanes((p) => (!first && p[side].open[e.path] === undefined ? p : { ...p, [side]: { ...p[side], open: { ...p[side].open, [e.path]: v } } }));
    set("loading", true);
    try {
      set((await api.listDir(e.path)).entries);
    } catch (err) {
      set({ error: errorText(err) });
    }
  }, []);

  useEffect(() => {
    void load("right", "");
    if (sources.length === 0) {
      void load("left", start ?? "");
      return;
    }
    // Found in several folders: the one that holds them all, opened as far
    // down as each of them. What cannot be shown is said, not left out.
    const want = new Set(sources.map(same));
    const top = commonFolder(sources);
    void (async () => {
      const first = await load("left", top);
      const mine = asked.current.left;
      if (!first) return;
      const open: PaneState["open"] = {};
      const seen: DirEntry[] = [...first.entries];
      const holds = (e: DirEntry) => e.is_dir && !want.has(same(e.path)) && [...want].some((w) => w.startsWith(same(e.path).replace(/\\$/, "") + "\\"));
      for (let i = 0; i < seen.length && Object.keys(open).length < 100; i++) {
        const e = seen[i];
        if (!holds(e)) continue;
        try {
          const kids = (await api.listDir(e.path)).entries;
          open[e.path] = kids;
          seen.push(...kids);
        } catch (err) {
          open[e.path] = { error: errorText(err) };
        }
      }
      if (mine !== asked.current.left) return;
      const found = seen.filter((e) => want.has(same(e.path)));
      const selected = new Set(found.map((e) => e.path));
      setPanes((p) => ({ ...p, left: { ...p.left, open: { ...p.left.open, ...open }, selected, anchor: found[0]?.path ?? null, showHidden: p.left.showHidden || found.some((e) => e.hidden) } }));
      const missing = want.size - selected.size;
      if (missing > 0) store.toast(`${formatCount(missing)} of ${formatCount(want.size)} could not be found and ${missing === 1 ? "is" : "are"} not chosen`, "error");
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [load]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape" && !document.querySelector(".modal")) onClose(); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  // Refresh both panes when a copy finishes.
  const ended = Object.entries(store.fileOps).filter(([, o]) => o.done).map(([id]) => id).join(" ");
  const shown = useRef(ended);
  useEffect(() => {
    // Not on opening: that would put the drives in place of the folder asked for.
    const news = ended.split(" ").some((id) => id && !shown.current.split(" ").includes(id));
    shown.current = ended;
    if (!news) return;
    void load("left", panesRef.current.left.path, true);
    void load("right", panesRef.current.right.path, true);
  }, [ended, load]);

  // Files dropped from Explorer land in the pane under the cursor.
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let disposed = false;
    // The position arrives in physical pixels; the panes are laid out in
    // CSS pixels, so scale it. Over a folder, it goes into that folder.
    const at = (p: { x: number; y: number }): { side: Side; dir: string | null } => {
      const scale = window.devicePixelRatio || 1;
      const x = p.x / scale;
      const left = leftPaneRef.current?.getBoundingClientRect();
      const row = document.elementFromPoint(x, p.y / scale)?.closest<HTMLElement>("[data-dir]");
      return { side: left && x <= left.right ? "left" : "right", dir: row?.dataset.dir ?? null };
    };
    void getCurrentWebview().onDragDropEvent((event) => {
      const payload = event.payload;
      if (payload.type === "over" || payload.type === "enter") {
        const to = at(payload.position);
        setDrop((d) => (d?.side === to.side && d.dir === to.dir ? d : to));
      } else if (payload.type === "leave") {
        setDrop(null);
      } else if (payload.type === "drop") {
        const to = at(payload.position);
        setDrop(null);
        const dest = to.dir ?? panesRef.current[to.side].path;
        if (!dest) {
          store.toast("Open a folder in that pane first", "error");
          return;
        }
        void transfer(payload.paths, dest, false);
      }
    }).then((u) => {
      if (disposed) u(); else unlisten = u;
    });
    return () => { disposed = true; if (unlisten) unlisten(); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const transfer = async (chosen: string[], dest: string, isMove: boolean) => {
    const sources = outermost(chosen);
    if (sources.length === 0) return;
    setBusy(true);
    try {
      if (isAway(dest) || sources.some(isAway)) {
        const r = await api.planTransfer(sources, dest, isMove);
        const parts = [
          r.planned > 0 && `${isMove ? "Move" : "Copy"} of ${formatCount(r.planned)} file${r.planned === 1 ? "" : "s"} (${formatBytes(r.bytes)}) planned${r.needs.length ? `; connect ${r.needs.join(" and ")}` : ""}`,
          r.conflicts > 0 && `${formatCount(r.conflicts)} would replace a different file: decide under Back up`,
          r.already > 0 && `${formatCount(r.already)} already there`,
          r.skipped.length > 0 && `${formatCount(r.skipped.length)} left out (${r.skipped[0]})`,
          r.short && "there may not be enough room",
        ].filter(Boolean);
        store.toast(parts.length ? `${parts.join(". ")}.` : "Nothing to plan.", r.short || r.skipped.length > 0 ? "error" : "success");
        await store.refreshPlan();
        return;
      }
      await api.startTransfer(sources, dest, isMove, policyRef.current || undefined);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  const other = (side: Side): Side => (side === "left" ? "right" : "left");
  const ops = Object.values(store.fileOps);
  const rows: Record<Side, Row[]> = { left: rowsOf(panes.left, comingInto(ops, panes.left.path)), right: rowsOf(panes.right, comingInto(ops, panes.right.path)) };

  const select = (side: Side, entry: DirEntry, ev: { shiftKey: boolean; ctrlKey: boolean }) => {
    setActive(side);
    const entries = rows[side].flatMap((r) => (r.kind === "entry" ? [r.e] : []));
    setPanes((p) => {
      const pane = p[side];
      let selected = new Set(pane.selected);
      let anchor = pane.anchor;
      if (ev.shiftKey && anchor) {
        const a = entries.findIndex((e) => e.path === anchor);
        const b = entries.findIndex((e) => e.path === entry.path);
        if (a >= 0 && b >= 0) {
          const [lo, hi] = a < b ? [a, b] : [b, a];
          if (!ev.ctrlKey) selected = new Set();
          for (let i = lo; i <= hi; i++) selected.add(entries[i].path);
        }
      } else if (ev.ctrlKey) {
        if (selected.has(entry.path)) selected.delete(entry.path); else selected.add(entry.path);
        anchor = entry.path;
      } else {
        selected = new Set([entry.path]);
        anchor = entry.path;
      }
      return { ...p, [side]: { ...pane, selected, anchor } };
    });
  };

  const open = (side: Side, entry: DirEntry) => {
    if (entry.is_dir) void load(side, entry.path);
    else if (!entry.away) void api.revealPath(entry.path).catch((e) => store.toast(errorText(e), "error"));
  };

  const selectedEntries = (side: Side): DirEntry[] => rows[side].flatMap((r) => (r.kind === "entry" && panes[side].selected.has(r.e.path) ? [r.e] : []));

  const newFolder = async (side: Side) => {
    const name = window.prompt("Name of the new folder");
    if (!name) return;
    // Away: the folder comes with the first file planned into it.
    if (isAway(panes[side].path)) return void load(side, `${panes[side].path}/${name}`);
    try {
      await api.makeDir(panes[side].path, name);
      await load(side, panes[side].path, true);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const renameOne = async (side: Side, e: DirEntry) => {
    const name = window.prompt("New name", e.name);
    if (!name || name === e.name) return;
    try {
      await api.renamePath(e.path, name);
      await load(side, panes[side].path, true);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const remove = async (side: Side, sel: DirEntry[]) => {
    if (sel.length === 0) return;
    const ok = await confirm(`Move ${sel.length === 1 ? `"${sel[0].name}"` : `${sel.length} items`} to the trash? On a registered drive the trash is listed under Drives until you empty it; on any other drive it is the ${TRASH_DIR} folder at the drive's root.`, { title: "Move to trash", kind: "warning", okLabel: "Move to trash", cancelLabel: "Keep" });
    if (!ok) return;
    try {
      const r = await api.deleteToTrash(outermost(sel.map((e) => e.path)));
      store.toast(`${formatCount(r.purged)} file${r.purged === 1 ? "" : "s"} moved to the trash${r.failed ? `, ${r.failed} failed: ${r.errors[0] ?? ""}` : ""}`, r.failed ? "error" : "success");
      await load(side, panes[side].path, true);
      await load(other(side), panes[other(side)].path, true);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const checksum = async (e: DirEntry) => {
    setBusy(true);
    try {
      const h = await api.fileChecksum(e.path);
      store.toast(`BLAKE3 of ${e.name}: ${h}`, "info");
    } catch (err) {
      store.toast(errorText(err), "error");
    } finally {
      setBusy(false);
    }
  };

  const onDragStart = (side: Side, entry: DirEntry, ev: DragEvent) => {
    const pane = panes[side];
    const paths = pane.selected.has(entry.path) ? [...pane.selected] : [entry.path];
    ev.dataTransfer.setData("application/x-vb-paths", JSON.stringify({ side, paths }));
    ev.dataTransfer.effectAllowed = "copyMove";
  };
  /** The folder under the pointer, else the pane's own. */
  const dirAt = (ev: DragEvent) => (ev.target as HTMLElement).closest<HTMLElement>("[data-dir]")?.dataset.dir ?? null;
  const onDrop = (side: Side, ev: DragEvent) => {
    ev.preventDefault();
    setDrop(null);
    const raw = ev.dataTransfer.getData("application/x-vb-paths");
    if (!raw) return;
    const { side: from, paths } = JSON.parse(raw) as { side: Side; paths: string[] };
    const dest = dirAt(ev) ?? (from === side ? "" : panes[side].path);
    if (!dest || paths.some((p) => p === dest || inside(dest, p))) return;
    void transfer(paths, dest, ev.shiftKey);
  };

  // --- what goes where
  const from: Side = panes[active].selected.size > 0 || panes[other(active)].selected.size === 0 ? active : other(active);
  const to = other(from);
  const chosen = selectedEntries(from);
  const paths = outermost(chosen.map((e) => e.path));
  const tops = chosen.filter((e) => paths.includes(e.path));
  const dest = panes[to].path;
  const plan = isAway(dest) || chosen.some((e) => e.away);
  const ready = !busy && paths.length > 0 && !!dest && (!!panes[from].path || chosen.every((e) => !(panes[from].listing?.entries ?? []).includes(e)));
  // Counted here when the lists say it, else asked for.
  const known = tops.every((e) => !e.is_dir || e.files != null);
  const [measured, setMeasured] = useState<{ key: string; m: Measure } | null>(null);
  const key = known || !panes[from].path ? "" : paths.join("\n");
  useEffect(() => {
    if (!key) return;
    let live = true;
    const t = window.setTimeout(() => {
      api.measure(key.split("\n")).then((m) => { if (live) setMeasured({ key, m }); }).catch(() => {});
    }, 250);
    return () => { live = false; window.clearTimeout(t); };
  }, [key]);
  const amount: Measure | null = known ? { files: tops.reduce((a, e) => a + (e.is_dir ? e.files ?? 0 : 1), 0), bytes: tops.reduce((a, e) => a + e.size, 0), more: false } : measured?.key === key ? measured.m : null;
  const destName = useMemo(() => {
    if (!dest) return "";
    const rest = dest.replace(/[\\/]+$/, "").split(/[\\/]/).pop() ?? "";
    const place = isAway(dest) ? undefined : placeOf(store.locations, dest);
    if (isAway(dest) && dest.split("/").length <= 3) return panes[to].listing?.away ?? "";
    return place && place.root_path.replace(/\\$/, "").toLowerCase() === dest.replace(/\\$/, "").toLowerCase() ? place.name : rest;
  }, [dest, store.locations, panes, to]);

  const facts = (side: Side) => {
    const pane = panes[side];
    if (!pane.path) return null;
    const media = isAway(pane.path) ? null : placeOf(store.locations, pane.path)?.disk_media?.toUpperCase() ?? "";
    const free = pane.listing?.free;
    const sameDrive = paths[0]?.slice(0, 2).toLowerCase() === pane.path.slice(0, 2).toLowerCase() && !isAway(pane.path);
    const after = side === to && free != null && amount && amount.files > 0 && !sameDrive ? free - amount.bytes : null;
    return (
      <>
        {pane.listing?.away != null && <span>Not connected</span>}
        {media && /SSD|HDD/.test(media) && <span>{media.includes("SSD") ? "SSD" : "Hard disk"}</span>}
        {free != null && <span>{formatBytes(free)} free{after !== null && (after < 0 ? <span className="danger">, not enough room</span> : <>, {formatBytes(after)} after</>)}</span>}
      </>
    );
  };

  const menuItems = (side: Side, chosen: DirEntry[], on: DirEntry | null): MenuItem[] => {
    const pane = panes[side];
    const atRoot = !pane.path;
    const away = pane.listing?.away != null;
    const there = panes[other(side)].path;
    const drives = atRoot && chosen.some((e) => (pane.listing?.entries ?? []).includes(e));
    const none = chosen.length === 0 || drives;
    const theirs = outermost([...panes[other(side)].selected]);
    const one = chosen.length === 1 ? chosen[0] : null;
    const show = one ?? null;
    return [
      ...(on?.is_dir ? [{ label: "Go into this folder", primary: true, onClick: () => open(side, on) } as MenuItem] : []),
      { label: "Copy to the other side", disabled: busy || none || !there, onClick: () => void transfer(chosen.map((e) => e.path), there, false) },
      { label: "Move to the other side", disabled: busy || none || !there, onClick: () => void transfer(chosen.map((e) => e.path), there, true) },
      ...(on?.is_dir && theirs.length > 0 && panes[other(side)].path ? [{ label: `Copy the other side's selection into ${on.name}`, disabled: busy, onClick: () => void transfer(theirs, on.path, false) } as MenuItem] : []),
      "-",
      { label: "New folder", disabled: atRoot, onClick: () => void newFolder(side) },
      { label: "Rename", disabled: !one || drives || one.away, onClick: () => void renameOne(side, one!) },
      { label: "Checksum", disabled: !one || one.is_dir || one.away, onClick: () => void checksum(one!) },
      { label: "Show in Explorer", disabled: away || (show?.away ?? false) || (!show && atRoot), onClick: () => void api.revealPath(show?.path ?? pane.path).catch((e) => store.toast(errorText(e), "error")) },
      "-",
      { label: "Show hidden files", key: pane.showHidden ? "✓" : "", onClick: () => setPanes((p) => ({ ...p, [side]: { ...p[side], showHidden: !p[side].showHidden } })) },
      { label: "Reload", onClick: () => void load(side, pane.path, true) },
      "-",
      { label: "Move to trash", danger: true, disabled: none || chosen.some((e) => e.away), onClick: () => void remove(side, chosen) },
    ];
  };
  const menu = (side: Side, e: DirEntry | null, ev: MouseEvent) => {
    let chosen = selectedEntries(side);
    if (e && !panes[side].selected.has(e.path)) {
      select(side, e, { shiftKey: false, ctrlKey: false });
      chosen = [e];
    }
    ctx.open(ev, menuItems(side, chosen, e));
  };

  const arrow = from === "left" ? "→" : "←";
  const go = (word: string) => (from === "left" ? `${word} ${arrow}` : `${arrow} ${word}`);
  const why = !dest ? "Open the folder it should go to on the other side" : paths.length === 0 ? "Choose files or folders first" : plan ? `Into ${destName}. It waits until its drives are connected` : `Into ${destName}`;

  return (
    <div className="sheet-backdrop">
    <div className="sheet sheet-files" role="dialog" aria-label="Copy files">
      <header className="page-head row-between">
        <div className="row"><h1>Copy files</h1><Help>Open the folder to copy from on one side and the folder to copy to on the other, choose, and press Copy. The arrow in front of a folder opens it in place; a double click goes into it. Drop something on a folder to put it in there, and hold Shift to move it. Everything else is on the right-click menu. Copies are checked, replaced files go to the trash first, and progress is at the bottom of the window. Drives that are not connected are listed too: what you do with them is planned and starts when you say so.</Help></div>
        <div className="row">
          <label className="row small muted" title="What happens when a file with that name is already there">
            <span className="nowrap">Already there</span>
            <select value={policy} onChange={(e) => setPolicy(e.target.value as ConflictPolicy | "")}>
              <option value="">As in Settings</option>
              {CONFLICT_POLICIES.map((p) => <option key={p.value} value={p.value}>{p.label}</option>)}
            </select>
          </label>
          <button className="btn btn-ghost" title="Close (Esc). Running copies carry on" onClick={onClose}>Close</button>
        </div>
      </header>

      <div className="files">
        {(["left", "right"] as Side[]).map((side) => {
          const pane = panes[side];
          const count = selectedEntries(side).length;
          return (
            <section key={side} ref={side === "left" ? leftPaneRef : undefined} className={`pane pane-${side} ${active === side ? "pane-active" : ""} ${drop?.side === side && !drop.dir ? "pane-drop" : ""}`} onMouseDown={() => setActive(side)}
              onDragOver={(ev) => { ev.preventDefault(); const dir = dirAt(ev); setDrop((d) => (d?.side === side && d.dir === dir ? d : { side, dir })); }} onDragLeave={(ev) => { if (!ev.currentTarget.contains(ev.relatedTarget as Node | null)) setDrop(null); }} onDrop={(ev) => onDrop(side, ev)}>
              <div className="pane-head">
                <button className="btn btn-sm btn-ghost" title="Up one level" aria-label="Up one level" disabled={!pane.path} onClick={() => load(side, pane.listing?.parent ?? "")}>↑</button>
                <Crumbs store={store} path={pane.path} away={pane.listing?.away ?? null} go={(p) => void load(side, p)} />
                <button className="btn btn-sm btn-ghost" title="More" aria-label="More" aria-haspopup="menu" onClick={(ev) => ctx.open(ev, menuItems(side, selectedEntries(side), null), ev.currentTarget.getBoundingClientRect())}>⋯</button>
              </div>
              <Tree key={pane.path} rows={rows[side]} selected={pane.selected} atRoot={!pane.path} error={pane.error} dropOn={drop?.side === side ? drop.dir : null}
                act={{ onSelect: (e, ev) => select(side, e, ev), onOpen: (e) => open(side, e), onToggle: (e) => void toggle(side, e), onMenu: (e, ev) => menu(side, e, ev), onDragStart: (e, ev) => onDragStart(side, e, ev) }} />
              <div className="pane-foot">
                <span className="pane-facts">{facts(side)}</span>
                <span>{count > 0 ? `${formatCount(count)} selected` : `${formatCount((pane.listing?.entries ?? []).filter((e) => pane.showHidden || !e.hidden).length)} here`}</span>
              </div>
            </section>
          );
        })}
        <div className="files-mid">
          <button className="btn btn-primary" disabled={!ready} title={why} onClick={() => transfer(paths, dest, false)}>{go(plan ? "Plan copy" : "Copy")}</button>
          <button className="btn" disabled={!ready} title={why} onClick={() => transfer(paths, dest, true)}>{go(plan ? "Plan move" : "Move")}</button>
          {paths.length > 0 && (
            <div className="small muted files-what">
              {amount ? <><div>{amount.more ? "over " : ""}{formatCount(amount.files)} file{amount.files === 1 ? "" : "s"}</div><div>{formatBytes(amount.bytes)}</div></> : <div>counting…</div>}
              {destName && <div className="ellipsis" title={dest}>to <b>{destName}</b></div>}
            </div>
          )}
        </div>
      </div>
      {ctx.menu}
    </div>
    </div>
  );
}
