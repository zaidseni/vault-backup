import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, errorText, type LibNode, type LocationKind, type RoutineInput, type SearchResult, type SearchRow, type SearchSort } from "../api";
import { formatBytes, formatCount, formatMtime } from "../format";
import { locationById, type Store } from "../store";
import { activeCount, FAMILY_LABEL, searchFilter, type Filters } from "./FindBar";
import { nFiles } from "./folders";
import { onControl, pickRows, Th, useContextMenu, type Sorter } from "./desk";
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

/** `text` with the letters that were searched for marked; `at` is where it starts in the path the marks count in. */
export function Marked({ text, marks, at = 0 }: { text: string; marks: [number, number][]; at?: number }) {
  const out: ReactNode[] = [];
  let done = 0;
  for (const [a, b] of marks) {
    const from = Math.max(a - at, done), to = Math.min(b - at, text.length);
    if (to <= from) continue;
    if (from > done) out.push(text.slice(done, from));
    out.push(<mark key={from} className="hit">{text.slice(from, to)}</mark>);
    done = to;
  }
  return <>{out}{text.slice(done)}</>;
}

/** Letters of a folder that fit its column. */
const FITS = 42;
/** Where a long folder is shown from, so that its first mark is in sight. */
export function shownFrom(folder: string, marks: [number, number][]): number {
  const first = marks.find(([a]) => a < folder.length);
  if (!first || folder.length <= FITS || Math.min(first[1], folder.length) <= FITS) return 0;
  return folder.lastIndexOf("/", first[0] - 1) + 1;
}

const BEST: SearchSort = { col: "", down: false };
/** A computer's file and a drive's may have the same path. */
const keyOf = (n: SearchRow) => (n.computer ? `${n.holders[0]?.location_id}:${n.path}` : n.path);

/** What a search finds over all drives, with where each file is and "Copy to…" on what is ticked. */
export default function Results({ store, query, filters, onQuery, onOpen, onCopy }: { store: Store; query: string; filters: Filters; onQuery: (q: string) => void; onOpen: (folder: string) => void; onCopy: (paths: string[]) => void }) {
  const [results, setResults] = useState<(SearchResult & { of: string }) | null>(null);
  const [searching, setSearching] = useState(false);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [anchor, setAnchor] = useState<string | null>(null);
  const ctx = useContextMenu();
  // Best first until a column is clicked; its third click goes back to that.
  const [sort, setSort] = useState<SearchSort>(BEST);
  const sorter: Sorter = { sort: { col: sort.col, dir: sort.down ? -1 : 1 }, toggle: (col) => setSort((s) => (s.col !== col ? { col, down: false } : s.down ? BEST : { col, down: true })) };
  const asked = useRef("");
  const { drives, kinds, folder } = filters;
  const filter = searchFilter(filters);
  const filtering = activeCount(filters) > 0;
  const filterKey = JSON.stringify(filter);
  const catalogKey = [...store.locations, ...store.computers].map((l) => `${l.id}:${l.file_count}:${l.last_scan ?? ""}`).join("|");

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
        const found = await api.librarySearch(q, filter, sort, 1000);
        if (old) return;
        setResults({ ...found, of: q });
        // Another order keeps what is ticked.
        const now = `${q}|${filterKey}|${catalogKey}`;
        if (asked.current !== now) setSelected(new Set());
        asked.current = now;
      } catch (e) {
        if (!old) store.toast(errorText(e), "error");
      } finally {
        if (!old) setSearching(false);
      }
    }, 250);
    return () => { old = true; clearTimeout(t); };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query, filterKey, catalogKey, sort]);

  const shown = results?.rows ?? [];
  const total = results?.total ?? 0;
  // What can be copied: files on drives. Those of this computer have their own page.
  const copiable = shown.filter((n) => !n.computer);
  // The search as a routine draft: the filters become the Where and Which clauses.
  const saveAsRoutine = () => {
    // A routine knows no quotes, and no words to leave out.
    const words = query.replace(/(^|\s)-("[^"]*"?|\S+)/g, " ").replace(/"/g, "").replace(/\s+/g, " ").trim();
    const oneDrive = drives.length === 1 ? drives[0] : null;
    const draft: RoutineInput = {
      name: [folder, kinds.map((k) => FAMILY_LABEL[k]).join("/"), words].filter(Boolean).join(" ") || "From a search",
      scope: { location_id: oneDrive, location_kind: oneDrive ? null : "device", folder_kind: folder ? "top" : "any", folder: folder ?? "", recursive: true },
      match: { kinds, extensions: filters.exts, newer_than_days: filters.days, older_than_days: filters.older, min_bytes: filters.minBytes, max_bytes: filters.maxBytes, name_op: words ? "contains" : null, name: words || undefined },
      action: { kind: "keep", target: "assigned" },
      trigger: { kind: "connected" },
      ask_first: true,
    };
    sessionStorage.setItem(DRAFT_KEY, JSON.stringify(draft));
    store.planPage("map");
  };
  const toggleRow = (p: string) => setSelected((s) => { const n = new Set(s); if (n.has(p)) n.delete(p); else n.add(p); return n; });
  const allShown = copiable.length > 0 && copiable.every((n) => selected.has(keyOf(n)));
  const picked = copiable.filter((n) => selected.has(keyOf(n)));
  const readable = picked.map((n) => sourcePath(store, n)).filter((p): p is string => !!p);
  const bytes = picked.reduce((a, n) => a + n.bytes, 0);

  return (
    <div className="find">
      {ctx.menu}
      {results === null ? <div className="small muted">Searching…</div> : (
        <>
          <div className="row-between">
            <span className="row">
              <span className="small muted">{searching ? "Searching…" : total === 0 ? (results.instead ? "" : "No matches.") : `${formatCount(total)} match${total === 1 ? "" : "es"}${total > shown.length ? ` (the first ${formatCount(shown.length)} are shown)` : ""}`}</span>
              {sort.col && !searching && total > 0 && <button className="btn btn-sm btn-ghost" onClick={() => setSort(BEST)}>Best match first</button>}
              {filtering && !searching && !drives.some((id) => store.computers.some((c) => c.id === id)) && <button className="btn btn-sm btn-ghost" title="The same drive, folder and kinds go to a vault from now on" onClick={saveAsRoutine}>Add to the plan</button>}
            </span>
            {picked.length > 0 && (
              <span className="row">
                <span className="small muted">{formatCount(picked.length)} selected · {formatBytes(bytes)}</span>
                <button className="btn btn-sm btn-primary" disabled={readable.length === 0} title="Open the copier with these files. From a drive that is not connected, the copy is planned for later" onClick={() => onCopy(readable)}>Copy to…</button>
              </span>
            )}
          </div>
          {total === 0 && results.instead && !searching && (
            <div className="instead">
              Nothing for <b>{results.of}</b>. Did you mean <button className="link-btn" onClick={() => onQuery(results.instead!.query)}>{results.instead.query}</button>? <span className="muted">({nFiles(results.instead.files)})</span>
            </div>
          )}
          {shown.length > 0 && (
            <table className="table compact lib-table">
              <thead>
                <tr>
                  <th className="sel-col"><input type="checkbox" checked={allShown} onChange={() => setSelected(allShown ? new Set() : new Set(copiable.map(keyOf)))} disabled={copiable.length === 0} title="Select everything shown that is on a drive" /></th>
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
                  const key = keyOf(n);
                  const prot = n.computer ? "–" : n.on_vault === 0 ? "no" : n.in_cloud > 0 ? "vault + cloud" : "vault";
                  const protClass = n.computer ? "muted" : n.on_vault === 0 ? "warn" : "ok";
                  const folder = parentOf(n.path);
                  const from = shownFrom(folder, n.marks);
                  const open = () => (n.computer ? void api.revealIn(n.holders[0].location_id, n.path).catch((e) => store.toast(errorText(e), "error")) : onOpen(folder));
                  return (
                    <tr
                      key={key}
                      className={`pick ${!n.computer && selected.has(key) ? "sel" : ""}`}
                      onClick={(e) => { if (onControl(e)) return; const r = pickRows(e, shown, keyOf, key, selected, anchor); setSelected(r.selected); setAnchor(r.anchor); }}
                      onDoubleClick={open}
                      onContextMenu={(e) => {
                        if (n.computer) return ctx.open(e, [{ label: "Open folder", primary: true, title: "In Explorer", onClick: open }]);
                        const inSel = selected.has(key);
                        const paths = (inSel ? picked : [n]).map((x) => sourcePath(store, x)).filter((p): p is string => !!p);
                        if (!inSel) { setSelected(new Set([key])); setAnchor(key); }
                        ctx.open(e, [
                          { label: paths.length > 1 ? `Copy ${formatCount(paths.length)} files to…` : "Copy to…", primary: true, onClick: () => onCopy(paths) },
                          { label: "Open folder", onClick: open },
                          "-",
                          { label: "Select all shown", onClick: () => setSelected(new Set(copiable.map(keyOf))) },
                        ]);
                      }}
                    >
                      <td className="sel-col">{!n.computer && <input type="checkbox" aria-label={`Tick ${n.name}`} checked={selected.has(key)} onChange={() => toggleRow(key)} />}</td>
                      <td className="lib-name">
                        <span><Marked text={n.name} marks={n.marks} at={n.path.length - n.name.length} /></span>
                        {n.extra_copies > 0 && <span className="x-badge" title={`${n.extra_copies} extra ${n.extra_copies === 1 ? "copy" : "copies"} on the same drive or another vault`}>×{n.extra_copies + 1}</span>}
                      </td>
                      <td className="small"><button className="link-btn muted ellipsis" style={{ maxWidth: 320 }} title={`${folder || "(root)"}${n.computer ? "\nOpens in Explorer" : ""}`} onClick={open}>{from > 0 && "…/"}{folder ? <Marked text={folder.slice(from)} marks={n.marks} at={from} /> : "(root)"}</button></td>
                      <td className="right nowrap">{formatBytes(n.bytes)}</td>
                      <td className="nowrap small muted">{formatMtime(n.mtime)}</td>
                      <td className="lib-where">
                        {n.holders.map((h) => {
                          const l = locationById(store, h.location_id);
                          const kind: LocationKind | "unknown" = l?.kind ?? "unknown";
                          return <span key={h.location_id} className={`holder holder-${kind} ${l && !l.online ? "off" : ""}`} title={`${l?.name ?? "removed drive"}${l && !l.online ? " (not connected)" : ""}`}>{l?.name ?? "?"}</span>;
                        })}
                      </td>
                      <td className={`nowrap small ${protClass}`} title={n.computer ? "The page This computer says which of its files are on a vault" : undefined}>{prot}</td>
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
