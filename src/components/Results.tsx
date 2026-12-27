import { useEffect, useState } from "react";
import { api, errorText, type LibNode, type LocationKind, type RoutineInput } from "../api";
import { formatBytes, formatCount, formatMtime } from "../format";
import { locationById, type Store } from "../store";
import { activeCount, FAMILY_LABEL, searchFilter, type Filters } from "./FindBar";
import { onControl, pickRows, sortBy, Th, useContextMenu, useSort } from "./desk";
import { DRAFT_KEY } from "../pages/Routines";

/** Where the copier can take a library path from: a connected drive that holds it, else its place on one that is away (the copy is then planned). */
export function sourcePath(store: Store, n: Pick<LibNode, "path" | "holders">): string | null {
  for (const h of n.holders) {
    const l = locationById(store, h.location_id);
    if (l?.online) return `${l.root_path.replace(/[\\/]+$/, "")}\\${n.path.replace(/\//g, "\\")}`;
  }
  const away = n.holders.find((h) => locationById(store, h.location_id));
  return away ? `vault://${away.location_id}/${n.path}` : null;
}

function parentOf(p: string): string {
  const i = p.lastIndexOf("/");
  return i < 0 ? "" : p.slice(0, i);
}

/** What a search finds over all drives, with where each file is and "Copy to…" on what is ticked. */
export default function Results({ store, query, filters, onOpen, onCopy }: { store: Store; query: string; filters: Filters; onOpen: (folder: string) => void; onCopy: (paths: string[]) => void }) {
  const [results, setResults] = useState<LibNode[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [anchor, setAnchor] = useState<string | null>(null);
  const ctx = useContextMenu();
  const sorter = useSort("find", { col: "name", dir: 1 });
  const { drives, kinds, folder } = filters;
  const filter = searchFilter(filters);
  const filtering = activeCount(filters) > 0;
  const filterKey = JSON.stringify(filter);
  const catalogKey = store.locations.map((l) => `${l.id}:${l.file_count}:${l.last_scan ?? ""}`).join("|");

  useEffect(() => {
    const q = query.trim();
    if (!q && !filtering) {
      setResults(null);
      setSelected(new Set());
      return;
    }
    let old = false;
    const t = setTimeout(async () => {
      setSearching(true);
      try {
        const found = await api.librarySearch(q, filter, 1000);
        if (old) return;
        setResults(found);
        setSelected(new Set());
      } catch (e) {
        if (!old) store.toast(errorText(e), "error");
      } finally {
        if (!old) setSearching(false);
      }
    }, 250);
    return () => { old = true; clearTimeout(t); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query, filterKey, catalogKey]);

  const shown = sortBy(results ?? [], sorter.sort, { name: (n) => n.name.toLowerCase(), folder: (n) => parentOf(n.path).toLowerCase(), size: (n) => n.bytes, mtime: (n) => n.mtime, where: (n) => n.holders.map((h) => locationById(store, h.location_id)?.name ?? "").join(","), prot: (n) => n.on_vault + n.in_cloud * 2 });
  // The search as a routine draft: the filters become the Where and Which clauses.
  const saveAsRoutine = () => {
    const oneDrive = drives.length === 1 ? drives[0] : null;
    const draft: RoutineInput = {
      name: [folder, kinds.map((k) => FAMILY_LABEL[k]).join("/"), query.trim()].filter(Boolean).join(" ") || "From a search",
      scope: { location_id: oneDrive, location_kind: oneDrive ? null : "device", folder_kind: folder ? "top" : "any", folder: folder ?? "", recursive: true },
      match: { kinds, extensions: filters.exts, newer_than_days: filters.days, older_than_days: filters.older, min_bytes: filters.minBytes, max_bytes: filters.maxBytes, name_op: query.trim() ? "contains" : null, name: query.trim() || undefined },
      action: { kind: "keep", target: "assigned" },
      trigger: { kind: "connected" },
      ask_first: true,
    };
    sessionStorage.setItem(DRAFT_KEY, JSON.stringify(draft));
    store.planPage("map");
  };
  const toggleRow = (p: string) => setSelected((s) => { const n = new Set(s); if (n.has(p)) n.delete(p); else n.add(p); return n; });
  const allShown = shown.length > 0 && shown.every((n) => selected.has(n.path));
  const picked = shown.filter((n) => selected.has(n.path));
  const readable = picked.map((n) => sourcePath(store, n)).filter((p): p is string => !!p);
  const bytes = picked.reduce((a, n) => a + n.bytes, 0);

  return (
    <div className="find">
      {ctx.menu}
      {results === null ? <div className="small muted">Searching…</div> : (
        <>
          <div className="row-between">
            <span className="row">
              <span className="small muted">{searching ? "Searching…" : shown.length === 0 ? "No matches." : `${formatCount(shown.length)} match${shown.length === 1 ? "" : "es"}${results.length >= 1000 ? " (first 1,000; narrow the search to see more)" : ""}`}</span>
              {filtering && !searching && <button className="btn btn-sm btn-ghost" title="The same drive, folder and kinds go to a vault from now on" onClick={saveAsRoutine}>Add to the plan</button>}
            </span>
            {picked.length > 0 && (
              <span className="row">
                <span className="small muted">{formatCount(picked.length)} selected · {formatBytes(bytes)}</span>
                <button className="btn btn-sm btn-primary" disabled={readable.length === 0} title="Open the copier with these files. From a drive that is not connected, the copy is planned for later" onClick={() => onCopy(readable)}>Copy to…</button>
              </span>
            )}
          </div>
          {shown.length > 0 && (
            <table className="table compact lib-table">
              <thead>
                <tr>
                  <th className="sel-col"><input type="checkbox" checked={allShown} onChange={() => setSelected(allShown ? new Set() : new Set(shown.map((n) => n.path)))} title="Select everything shown" /></th>
                  <Th col="name" s={sorter}>Name</Th>
                  <Th col="folder" s={sorter}>Folder</Th>
                  <Th col="size" s={sorter} className="right">Size</Th>
                  <Th col="mtime" s={sorter}>Modified</Th>
                  <Th col="where" s={sorter}>Where</Th>
                  <Th col="prot" s={sorter}>Protected</Th>
                </tr>
              </thead>
              <tbody>
                {shown.map((n) => {
                  const prot = n.on_vault === 0 ? "no" : n.in_cloud > 0 ? "vault + cloud" : "vault";
                  const protClass = n.on_vault === 0 ? "warn" : "ok";
                  const folder = parentOf(n.path);
                  return (
                    <tr
                      key={n.path}
                      className={`pick ${selected.has(n.path) ? "sel" : ""}`}
                      onClick={(e) => { if (onControl(e)) return; const r = pickRows(e, shown, (x) => x.path, n.path, selected, anchor); setSelected(r.selected); setAnchor(r.anchor); }}
                      onDoubleClick={() => onOpen(folder)}
                      onContextMenu={(e) => {
                        const inSel = selected.has(n.path);
                        const paths = (inSel ? picked : [n]).map((x) => sourcePath(store, x)).filter((p): p is string => !!p);
                        if (!inSel) { setSelected(new Set([n.path])); setAnchor(n.path); }
                        ctx.open(e, [
                          { label: paths.length > 1 ? `Copy ${formatCount(paths.length)} files to…` : "Copy to…", primary: true, onClick: () => onCopy(paths) },
                          { label: "Open folder", onClick: () => onOpen(folder) },
                          "-",
                          { label: "Select all shown", onClick: () => setSelected(new Set(shown.map((x) => x.path))) },
                        ]);
                      }}
                    >
                      <td className="sel-col"><input type="checkbox" checked={selected.has(n.path)} onChange={() => toggleRow(n.path)} /></td>
                      <td className="lib-name">
                        <span>{n.name}</span>
                        {n.extra_copies > 0 && <span className="x-badge" title={`${n.extra_copies} extra ${n.extra_copies === 1 ? "copy" : "copies"} on the same drive or another vault`}>×{n.extra_copies + 1}</span>}
                      </td>
                      <td className="small"><button className="link-btn muted ellipsis" style={{ maxWidth: 320 }} title={folder || "(root)"} onClick={() => onOpen(folder)}>{folder || "(root)"}</button></td>
                      <td className="right nowrap">{formatBytes(n.bytes)}</td>
                      <td className="nowrap small muted">{formatMtime(n.mtime)}</td>
                      <td className="lib-where">
                        {n.holders.map((h) => {
                          const l = locationById(store, h.location_id);
                          const kind: LocationKind | "unknown" = l?.kind ?? "unknown";
                          return <span key={h.location_id} className={`holder holder-${kind} ${l && !l.online ? "off" : ""}`} title={`${l?.name ?? "removed drive"}${l && !l.online ? " (not connected)" : ""}`}>{l?.name ?? "?"}</span>;
                        })}
                      </td>
                      <td className={`nowrap small ${protClass}`}>{prot}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </>
      )}
    </div>
  );
}
