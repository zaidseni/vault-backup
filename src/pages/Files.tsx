import { useCallback, useEffect, useRef, useState, type DragEvent } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { api, errorText, type ConflictPolicy, type DirEntry, type DirListing, CONFLICT_POLICIES } from "../api";
import { formatBytes, formatCount, formatMtime } from "../format";
import { PauseButton, type Store } from "../store";
import { Help, Progress } from "../components/ui";
import { useWindowed } from "../components/desk";

const TRASH_DIR = ".vault-backup-trash";

type Side = "left" | "right";

/** A place on a drive that is not connected, shown from the record. */
const isAway = (path: string) => path.startsWith("vault://");

interface PaneState {
  path: string;
  listing: DirListing | null;
  selected: Set<string>;
  anchor: string | null;
  showHidden: boolean;
  error: string | null;
}

const empty = (path: string): PaneState => ({ path, listing: null, selected: new Set(), anchor: null, showHidden: false, error: null });

/** The rows of one pane; only those in view are drawn. */
function PaneList({ entries, selected, atRoot, error, onSelect, onOpen, onDragStart }: { entries: DirEntry[]; selected: Set<string>; atRoot: boolean; error: string | null; onSelect: (e: DirEntry, ev: React.MouseEvent) => void; onOpen: (e: DirEntry) => void; onDragStart: (e: DirEntry, ev: DragEvent) => void }) {
  const w = useWindowed(entries.length);
  return (
    <div className="pane-list" ref={w.box}>
      {error && <div className="callout warn" style={{ margin: 10 }}>{error}</div>}
      <table>
        <thead>
          <tr><th style={{ width: "55%" }}>Name</th><th className="right">Size</th><th>Modified</th></tr>
        </thead>
        <tbody>
          {w.before > 0 && <tr className="gap"><td colSpan={3} style={{ height: w.before }} /></tr>}
          {entries.slice(w.from, w.to).map((e) => (
            <tr key={e.path} data-row className={`${selected.has(e.path) ? "sel" : ""} ${e.hidden || e.away ? "hid" : ""}`} draggable={!atRoot}
              onClick={(ev) => onSelect(e, ev)} onDoubleClick={() => onOpen(e)} onDragStart={(ev) => onDragStart(e, ev)}>
              <td title={e.away ? (atRoot ? "Not connected: what the last scan found" : undefined) : e.path}>{e.is_dir ? "▸ " : ""}{e.name}</td>
              <td className="right">{e.is_dir ? (atRoot && e.size ? formatBytes(e.size) + " used" : "") : formatBytes(e.size)}</td>
              <td className="muted">{e.mtime ? formatMtime(e.mtime) : ""}</td>
            </tr>
          ))}
          {w.after > 0 && <tr className="gap"><td colSpan={3} style={{ height: w.after }} /></tr>}
          {entries.length === 0 && !error && <tr><td colSpan={3} className="muted">Empty</td></tr>}
        </tbody>
      </table>
    </div>
  );
}

/**
 * The copier: a two-pane file browser as a sheet over Find or Drives. Copy
 * and move go through the backup engine. `sources` pre-selects files in the
 * left pane (their folder opens there); empty opens both panes on the drives.
 */
export default function Files({ store, sources, onClose }: { store: Store; sources: string[]; onClose: () => void }) {
  const [panes, setPanes] = useState<Record<Side, PaneState>>({ left: empty(""), right: empty("") });
  const [active, setActive] = useState<Side>("left");
  const [policy, setPolicy] = useState<ConflictPolicy | "">("");
  const [dropSide, setDropSide] = useState<Side | null>(null);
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
      const listing = await api.listDir(path);
      if (mine !== asked.current[side]) return;
      setPanes((p) => ({ ...p, [side]: { ...p[side], path: listing.path, listing, selected: keepSelection ? new Set([...p[side].selected].filter((s) => listing.entries.some((e) => e.path === s))) : new Set(), anchor: keepSelection ? p[side].anchor : null, error: null } }));
    } catch (e) {
      if (mine !== asked.current[side]) return;
      setPanes((p) => ({ ...p, [side]: { ...p[side], error: errorText(e) } }));
    }
  }, []);

  useEffect(() => {
    if (sources.length > 0) {
      const first = sources[0];
      const i = Math.max(first.lastIndexOf("\\"), first.lastIndexOf("/"));
      const folder = i > 0 ? first.slice(0, i) : first;
      void load("left", folder).then(() => {
        setPanes((p) => ({ ...p, left: { ...p.left, selected: new Set(sources), anchor: sources[0] } }));
      });
    } else {
      void load("left", "");
    }
    void load("right", "");
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [load]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  // Refresh both panes when a copy finishes.
  const doneCount = Object.values(store.fileOps).filter((o) => o.done).length;
  const shown = useRef(doneCount);
  useEffect(() => {
    // Not on opening: that would put the drives in place of the folder asked for.
    if (shown.current === doneCount) return;
    shown.current = doneCount;
    void load("left", panesRef.current.left.path, true);
    void load("right", panesRef.current.right.path, true);
  }, [doneCount, load]);

  // Files dropped from Explorer land in the pane under the cursor.
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let disposed = false;
    // The position arrives in physical pixels; the panes are laid out in
    // CSS pixels, so scale it and test against the left pane's real edge.
    const sideAt = (physicalX: number): Side => {
      const x = physicalX / (window.devicePixelRatio || 1);
      const left = leftPaneRef.current?.getBoundingClientRect();
      return left && x <= left.right ? "left" : "right";
    };
    void getCurrentWebview().onDragDropEvent((event) => {
      const payload = event.payload;
      if (payload.type === "over" || payload.type === "enter") {
        setDropSide(sideAt(payload.position.x));
      } else if (payload.type === "leave") {
        setDropSide(null);
      } else if (payload.type === "drop") {
        const side = sideAt(payload.position.x);
        setDropSide(null);
        const dest = panesRef.current[side].path;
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

  const transfer = async (sources: string[], dest: string, isMove: boolean) => {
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
      store.toast(`${isMove ? "Moving" : "Copying"} ${formatCount(sources.length)} item${sources.length === 1 ? "" : "s"}…`);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  const other = (side: Side): Side => (side === "left" ? "right" : "left");

  const select = (side: Side, entry: DirEntry, ev: React.MouseEvent) => {
    setActive(side);
    setPanes((p) => {
      const pane = p[side];
      const entries = (pane.listing?.entries ?? []).filter((e) => pane.showHidden || !e.hidden);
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

  const selectedEntries = (side: Side): DirEntry[] => {
    const pane = panes[side];
    return (pane.listing?.entries ?? []).filter((e) => pane.selected.has(e.path));
  };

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

  const renameOne = async (side: Side) => {
    const sel = selectedEntries(side);
    if (sel.length !== 1) return;
    const name = window.prompt("New name", sel[0].name);
    if (!name || name === sel[0].name) return;
    try {
      await api.renamePath(sel[0].path, name);
      await load(side, panes[side].path);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const remove = async (side: Side) => {
    const sel = selectedEntries(side);
    if (sel.length === 0) return;
    const ok = await confirm(`Move ${sel.length === 1 ? `"${sel[0].name}"` : `${sel.length} items`} to the trash? On a registered drive the trash is listed under Drives until you empty it; on any other drive it is the ${TRASH_DIR} folder at the drive's root.`, { title: "Move to trash", kind: "warning", okLabel: "Move to trash", cancelLabel: "Keep" });
    if (!ok) return;
    try {
      const r = await api.deleteToTrash(sel.map((e) => e.path));
      store.toast(`${formatCount(r.purged)} file${r.purged === 1 ? "" : "s"} moved to the trash${r.failed ? `, ${r.failed} failed: ${r.errors[0] ?? ""}` : ""}`, r.failed ? "error" : "success");
      await load(side, panes[side].path);
      await load(other(side), panes[other(side)].path, true);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const checksum = async (side: Side) => {
    const sel = selectedEntries(side).filter((e) => !e.is_dir);
    if (sel.length !== 1) return;
    setBusy(true);
    try {
      const h = await api.fileChecksum(sel[0].path);
      store.toast(`BLAKE3 of ${sel[0].name}: ${h}`, "info");
    } catch (e) {
      store.toast(errorText(e), "error");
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
  const onDrop = (side: Side, ev: DragEvent) => {
    ev.preventDefault();
    setDropSide(null);
    const raw = ev.dataTransfer.getData("application/x-vb-paths");
    if (!raw) return;
    const { side: from, paths } = JSON.parse(raw) as { side: Side; paths: string[] };
    if (from === side || !panes[side].path) return;
    void transfer(paths, panes[side].path, ev.shiftKey);
  };

  const ops = Object.entries(store.fileOps).sort((a, b) => Number(a[1].done) - Number(b[1].done));

  return (
    <div className="sheet-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) onClose(); }}>
    <div className="sheet" role="dialog" aria-label="Copy to">
      <header className="page-head row-between">
        <div>
          <div className="row"><h1>Copy to…</h1><Help>{sources.length > 0 ? "Your selection is in the left pane. Open the destination folder in the right pane and press Copy → (or Move →)." : "Browse any drive, select, and copy or move to the other pane."} Copies run through the same engine as backups: verified, replaced files go to the trash first, and the catalog follows. Drag from Explorer onto a pane to copy into it; hold Shift while dropping between panes to move. Drives that are not connected are listed too: copies and moves with them are planned, checked when the drives are here, and start when you say so.</Help></div>
        </div>
        <div className="row">
          <label className="field" style={{ minWidth: 220 }}>
            <span>When a file is already there</span>
            <select value={policy} onChange={(e) => setPolicy(e.target.value as ConflictPolicy | "")}>
              <option value="">Use the setting</option>
              {CONFLICT_POLICIES.map((p) => <option key={p.value} value={p.value}>{p.label}</option>)}
            </select>
          </label>
          <button className="btn btn-ghost" title="Close (Esc). A running copy carries on and shows under History." onClick={onClose}>Close</button>
        </div>
      </header>

      <div className="files">
        {(["left", "right"] as Side[]).map((side) => {
          const pane = panes[side];
          const entries = (pane.listing?.entries ?? []).filter((e) => pane.showHidden || !e.hidden);
          const sel = selectedEntries(side);
          const selBytes = sel.reduce((a, e) => a + (e.is_dir ? 0 : e.size), 0);
          const atRoot = !pane.path;
          const away = pane.listing?.away ?? null;
          const plan = away !== null || isAway(panes[other(side)].path) || sel.some((e) => e.away);
          const planned = plan ? ". It waits until its drives are connected" : "";
          return (
            <section key={side} ref={side === "left" ? leftPaneRef : undefined} className={`pane ${active === side ? "pane-active" : ""} ${dropSide === side ? "pane-drop" : ""}`} onMouseDown={() => setActive(side)}
              onDragOver={(ev) => { ev.preventDefault(); setDropSide(side); }} onDragLeave={() => setDropSide(null)} onDrop={(ev) => onDrop(side, ev)}>
              <div className="pane-head">
                <button className="btn btn-sm" title="Up one level" disabled={atRoot} onClick={() => load(side, pane.listing?.parent ?? "")}>↑</button>
                <button className="btn btn-sm" title="Drives and registered locations" onClick={() => load(side, "")}>⌂</button>
                <input value={away !== null ? `${away}: ${pane.path.replace(/^vault:\/\/[^/]+\/?/, "") || "top of the drive"}` : pane.path} readOnly={away !== null} title={away !== null ? "Not connected: what the last scan found" : undefined} placeholder="Drives" onChange={(e) => setPanes((p) => ({ ...p, [side]: { ...p[side], path: e.target.value } }))} onKeyDown={(e) => { if (e.key === "Enter") void load(side, pane.path); }} />
                <button className="btn btn-sm" title="Reload" onClick={() => load(side, pane.path, true)}>↻</button>
              </div>
              <div className="pane-tools">
                <button className="btn btn-sm" disabled={busy || sel.length === 0 || !panes[other(side)].path} title={`Copy the selection to the ${other(side)} pane${planned}`} onClick={() => transfer(sel.map((e) => e.path), panes[other(side)].path, false)}>{plan ? "Plan copy →" : "Copy →"}</button>
                <button className="btn btn-sm" disabled={busy || sel.length === 0 || !panes[other(side)].path} title={`Move the selection to the ${other(side)} pane${planned}`} onClick={() => transfer(sel.map((e) => e.path), panes[other(side)].path, true)}>{plan ? "Plan move →" : "Move →"}</button>
                <button className="btn btn-sm btn-ghost" disabled={atRoot} onClick={() => newFolder(side)}>New folder</button>
                <button className="btn btn-sm btn-ghost" disabled={sel.length !== 1 || atRoot || away !== null} onClick={() => renameOne(side)}>Rename</button>
                <button className="btn btn-sm btn-ghost danger" disabled={sel.length === 0 || atRoot || away !== null} onClick={() => remove(side)}>To trash</button>
                <button className="btn btn-sm btn-ghost" disabled={sel.length !== 1 || sel[0]?.is_dir || away !== null} onClick={() => checksum(side)}>Checksum</button>
                <button className="btn btn-sm btn-ghost" disabled={atRoot || away !== null} onClick={() => api.revealPath(pane.path).catch((e) => store.toast(errorText(e), "error"))}>Explorer</button>
                <span className="grow" />
                <label className="check small"><input type="checkbox" checked={pane.showHidden} onChange={(e) => setPanes((p) => ({ ...p, [side]: { ...p[side], showHidden: e.target.checked } }))} /><span>hidden</span></label>
              </div>
              <PaneList key={pane.path} entries={entries} selected={pane.selected} atRoot={atRoot} error={pane.error} onSelect={(e, ev) => select(side, e, ev)} onOpen={(e) => open(side, e)} onDragStart={(e, ev) => onDragStart(side, e, ev)} />
              <div className="pane-foot">
                <span>{formatCount(entries.length)} item{entries.length === 1 ? "" : "s"}</span>
                <span>{sel.length > 0 ? `${formatCount(sel.length)} selected · ${formatBytes(selBytes)}` : "Click, Ctrl-click, Shift-click to select · double-click to open"}</span>
              </div>
            </section>
          );
        })}
      </div>

      {ops.length > 0 && (
        <div className="ops-bar">
          {ops.map(([id, o]) => (
            <div key={id} className="op-row">
              <div>
                <div className="row-between small">
                  <span className={o.done ? "muted" : "accent"}>
                    {o.phase === "scanning" && !o.done && `Looking through the selection… ${formatCount(o.files_total)} files`}
                    {o.phase === "copying" && !o.done && `${formatCount(o.files_done)} / ${formatCount(o.files_total)} files`}
                    {o.phase === "removing" && !o.done && "Removing the originals…"}
                    {o.done && `${o.status.replace(/_/g, " ")}: ${formatCount(o.copied)} copied${o.skipped ? `, ${formatCount(o.skipped)} skipped` : ""}${o.conflicts ? `, ${formatCount(o.conflicts)} newer at the destination` : ""}${o.failed ? `, ${formatCount(o.failed)} failed` : ""}`}
                  </span>
                  <span className="muted">{formatBytes(o.bytes_done)} / {formatBytes(o.bytes_total)}</span>
                </div>
                {!o.done && <Progress value={o.bytes_done} total={o.bytes_total} />}
                {!o.done && <div className="small muted ellipsis">{o.current}</div>}
                {o.done && store.fileErrors[id] && (
                  <details className="small"><summary>{store.fileErrors[id].length} message{store.fileErrors[id].length === 1 ? "" : "s"}</summary><ul className="role-history muted">{store.fileErrors[id].slice(0, 50).map((m, i) => <li key={i}>{m}</li>)}</ul></details>
                )}
              </div>
              <div className="row">
                {!o.done && <PauseButton opId={id} store={store} />}
                {!o.done && <button className="btn btn-sm btn-danger" onClick={() => api.cancelOp(id)}>Stop</button>}
                {o.done && <button className="btn btn-sm btn-ghost" onClick={() => store.dismissFileOp(id)}>Dismiss</button>}
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
    </div>
  );
}
