import { useCallback, useEffect, useMemo, useState } from "react";
import { api, errorText, type DedupOptions, type DedupScope, type DriveSpace, type DupPair, type DupReport, type FolderView, type KeepRule, type LibNode, type LocationKind, type RoutineInput, type SearchFilter, type SpaceReport, type VersionPair } from "../api";
import { formatBytes, formatCount, formatMtime, scanPhaseText } from "../format";
import { locationById, type Store } from "../store";
import { Empty, Help, KindBadge, OnlineDot, PageHead, Stat } from "../components/ui";
import Files from "./Files";
import FindBar, { activeCount, FAMILY_LABEL, NO_FILTERS, STANDARD, type Filters } from "../components/FindBar";
import { onControl, pickRows, sortBy, Th, useContextMenu, useSort } from "../components/desk";
import { DRAFT_KEY } from "./Routines";

type Tab = "search" | "browse" | "space" | "dups";

/** Where the copier can take a library path from: a connected drive that holds it, else its place on one that is away (the copy is then planned). */
function sourcePath(store: Store, n: LibNode): string | null {
  for (const h of n.holders) {
    const l = locationById(store, h.location_id);
    if (l?.online) return `${l.root_path.replace(/[\\/]+$/, "")}\\${n.path.replace(/\//g, "\\")}`;
  }
  const away = n.holders.find((h) => locationById(store, h.location_id));
  return away ? `vault://${away.location_id}/${n.path}` : null;
}

interface DupFilter {
  prefix?: string;
  locationId?: string;
}

/** Find: a search across every drive first, then the tree, what fills each vault, and duplicates. The copier opens as a sheet. */
export default function Library({ store }: { store: Store }) {
  const [tab, setTab] = useState<Tab>("search");
  const [path, setPath] = useState("");
  const [dupFilter, setDupFilter] = useState<DupFilter>({});
  /** The copier sheet: null closed, else the paths it opens with (empty: browse freely). */
  const [copy, setCopy] = useState<string[] | null>(null);

  // Ctrl+F from anywhere: the search box.
  useEffect(() => {
    const onFind = () => setTab("search");
    window.addEventListener("vb:find", onFind);
    return () => window.removeEventListener("vb:find", onFind);
  }, []);

  // Opened from Home's protection bars.
  useEffect(() => {
    if (store.focusPath !== null) {
      setPath(store.focusPath);
      setTab("browse");
      store.setFocusPath(null);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [store.focusPath]);

  const total = store.locations.reduce((a, l) => a + l.file_count, 0);

  return (
    <div className="page">
      <PageHead
        title="Find"
        help={<>Every file the app has scanned, whatever drive holds it, including drives that are unplugged right now. <b>Search</b> looks across all of them at once; <b>Browse</b> is the same files as one tree with where each folder lives and how well it is protected; <b>Space</b> shows what fills each vault and what would free room; <b>Duplicates</b> finds the same content twice and asks for the extra copies to be erased through Back up. <b>Copy to…</b> on a selection opens the copier with it. {formatCount(total)} files on record.</>}
      >
        <div className="segmented">
          <button className={tab === "search" ? "active" : ""} onClick={() => setTab("search")}>Search</button>
          <button className={tab === "browse" ? "active" : ""} onClick={() => setTab("browse")}>Browse</button>
          <button className={tab === "space" ? "active" : ""} onClick={() => setTab("space")}>Space</button>
          <button className={tab === "dups" ? "active" : ""} onClick={() => setTab("dups")}>Duplicates</button>
        </div>
        <button className="btn" title="The two-pane copier, on any folder of any drive" onClick={() => setCopy([])}>Copy files…</button>
      </PageHead>

      {copy !== null && <Files store={store} sources={copy} onClose={() => setCopy(null)} />}

      {total === 0 ? (
        <Empty title="Nothing on record yet">Run a scan on a drive under <b>Drives</b> and its files will show up here.</Empty>
      ) : tab === "search" ? (
        <Search store={store} onOpen={(p) => { setPath(p); setTab("browse"); }} onCopy={(paths) => setCopy(paths)} />
      ) : tab === "browse" ? (
        <Browse store={store} path={path} setPath={setPath} onDups={(prefix) => { setDupFilter({ prefix }); setTab("dups"); }} onCopy={(paths) => setCopy(paths)} />
      ) : tab === "space" ? (
        <Space store={store} onDups={(locationId) => { setDupFilter({ locationId }); setTab("dups"); }} onBrowse={(p) => { setPath(p); setTab("browse"); }} />
      ) : (
        <Dups store={store} filter={dupFilter} setFilter={setDupFilter} />
      )}
    </div>
  );
}

// ------------------------------------------------------------------ search

/** The first thing Find shows: one box across every drive, drive chips to narrow, results with where each file is and a Copy to… on the selection. */
function Search({ store, onOpen, onCopy }: { store: Store; onOpen: (folder: string) => void; onCopy: (paths: string[]) => void }) {
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<LibNode[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [filters, setFilters] = useState<Filters>(NO_FILTERS);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [anchor, setAnchor] = useState<string | null>(null);
  const ctx = useContextMenu();
  const sorter = useSort("find", { col: "name", dir: 1 });
  const { drives, kinds, days, minBytes, folder } = filters;
  const filter: SearchFilter = { families: kinds, modified_days: days, min_bytes: minBytes, folder, location_ids: drives };
  const filtering = activeCount(filters) > 0;
  const filterKey = JSON.stringify(filter);
  const catalogKey = store.locations.map((l) => `${l.id}:${l.file_count}:${l.last_scan ?? ""}`).join("|");
  const known = store.locations.filter((l) => l.kind !== "ignored");

  useEffect(() => {
    const q = query.trim();
    if (!q && !filtering) {
      setResults(null);
      setSelected(new Set());
      return;
    }
    const t = setTimeout(async () => {
      setSearching(true);
      try {
        setResults(await api.librarySearch(q, filter, 1000));
        setSelected(new Set());
      } catch (e) {
        store.toast(errorText(e), "error");
      } finally {
        setSearching(false);
      }
    }, 250);
    return () => clearTimeout(t);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query, filterKey, catalogKey]);

  const shown = sortBy(results ?? [], sorter.sort, { name: (n) => n.name.toLowerCase(), folder: (n) => parentOf(n.path).toLowerCase(), size: (n) => n.bytes, mtime: (n) => n.mtime, where: (n) => n.holders.map((h) => locationById(store, h.location_id)?.name ?? "").join(","), prot: (n) => n.on_vault + n.in_cloud * 2 });
  // The search as a routine draft: the filters become the Where and Which clauses.
  const saveAsRoutine = () => {
    const oneDrive = drives.length === 1 ? drives[0] : null;
    const draft: RoutineInput = {
      name: [folder, kinds.map((k) => FAMILY_LABEL[k]).join("/"), query.trim()].filter(Boolean).join(" ") || "From a search",
      scope: { location_id: oneDrive, location_kind: oneDrive ? null : "device", folder_kind: folder ? "top" : "any", folder: folder ?? "", recursive: true },
      match: { kinds, newer_than_days: days, min_bytes: minBytes, name_op: query.trim() ? "contains" : null, name: query.trim() || undefined },
      action: { kind: "keep", target: "assigned" },
      trigger: { kind: "connected" },
      ask_first: true,
    };
    sessionStorage.setItem(DRAFT_KEY, JSON.stringify(draft));
    store.go("routines");
  };
  const toggleRow = (p: string) => setSelected((s) => { const n = new Set(s); if (n.has(p)) n.delete(p); else n.add(p); return n; });
  const allShown = shown.length > 0 && shown.every((n) => selected.has(n.path));
  const picked = shown.filter((n) => selected.has(n.path));
  const readable = picked.map((n) => sourcePath(store, n)).filter((p): p is string => !!p);
  const bytes = picked.reduce((a, n) => a + n.bytes, 0);

  return (
    <div className="find">
      {ctx.menu}
      <FindBar query={query} setQuery={setQuery} filters={filters} setFilters={setFilters} drives={known} total={known.reduce((a, l) => a + l.file_count, 0)} />
      {results === null ? (
        <div className="small muted" title="Several words narrow it down. Files on unplugged drives are found too, the drive shown dashed.">Part of a name or folder is enough. Type a filter like photos, week or &gt;500mb and press Tab to use it.</div>
      ) : (
        <>
          <div className="row-between">
            <span className="row">
              <span className="small muted">{searching ? "Searching…" : shown.length === 0 ? "No matches." : `${formatCount(shown.length)} match${shown.length === 1 ? "" : "es"}${results.length >= 1000 ? " (first 1,000; narrow the search to see more)" : ""}`}</span>
              {filtering && !searching && <button className="btn btn-sm btn-ghost" title="Turn this search into a routine: the same drive, folder and kinds, kept on a vault from now on" onClick={saveAsRoutine}>Save as routine</button>}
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

// ------------------------------------------------------------------ browse

function Browse({ store, path, setPath, onDups, onCopy }: { store: Store; path: string; setPath: (p: string) => void; onDups: (prefix: string) => void; onCopy: (paths: string[]) => void }) {
  const [views, setViews] = useState<Record<string, FolderView>>({});
  const [open, setOpen] = useState<Set<string>>(() => new Set([""]));
  const [error, setError] = useState<string | null>(null);
  // Reload when the catalog changes (a scan finished, a drive was removed).
  const catalogKey = store.locations.map((l) => `${l.id}:${l.file_count}:${l.last_scan ?? ""}`).join("|");

  const ensure = useCallback(async (p: string, force = false) => {
    if (!force && views[p]) return views[p];
    try {
      const v = await api.libraryFolder(p);
      setViews((old) => ({ ...old, [p]: v }));
      setError(null);
      return v;
    } catch (e) {
      setError(errorText(e));
      return null;
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [views]);

  useEffect(() => {
    setViews({});
    void (async () => {
      await ensure("", true);
      if (path) await ensure(path, true);
    })();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [catalogKey]);

  useEffect(() => {
    void ensure(path);
    // Open every ancestor in the tree.
    setOpen((o) => {
      const n = new Set(o);
      const parts = path.split("/").filter(Boolean);
      for (let i = 0; i <= parts.length; i++) n.add(parts.slice(0, i).join("/"));
      return n;
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path]);

  const view = views[path];
  const toggle = (p: string) => {
    setOpen((o) => {
      const n = new Set(o);
      if (n.has(p)) n.delete(p);
      else {
        n.add(p);
        void ensure(p);
      }
      return n;
    });
  };
  const crumbs = path.split("/").filter(Boolean);
  const rows = view?.children ?? [];

  return (
    <div className="lib">
      <aside className="tree">
        <TreeNode name="Everything" path="" views={views} open={open} toggle={toggle} current={path} select={setPath} />
      </aside>
      <div className="lib-main">
        <div className="lib-bar">
          <div className="crumbs">
            <button className="crumb" onClick={() => setPath("")}>Everything</button>
            {crumbs.map((c, i) => (
              <span key={i} className="row" style={{ gap: 4 }}>
                <span className="muted">›</span>
                <button className="crumb" onClick={() => setPath(crumbs.slice(0, i + 1).join("/"))}>{c}</button>
              </span>
            ))}
          </div>
        </div>

        {error && <div className="small warn">{error}</div>}

        {view && <FolderHead store={store} view={view} onDups={onDups} onCopy={onCopy} />}

        {view && rows.length > 0 && (
          <table className="table compact lib-table">
            <thead>
              <tr>
                <th>Name</th>
                <th className="right">Size</th>
                <th className="right">Files</th>
                <th>Where</th>
                <th>Protected</th>
                <th>Checksum</th>
                <th>Modified</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((n) => (
                <Row key={`${n.is_dir ? "d" : "f"}:${n.path}`} n={n} store={store} open={() => setPath(n.is_dir ? n.path : parentOf(n.path))} onCopy={onCopy} onDups={onDups} />
              ))}
            </tbody>
          </table>
        )}
        {view?.truncated && <div className="small muted">Showing the first {formatCount(view.children.length)} entries of this folder.</div>}
        {view && view.children.length === 0 && <div className="small muted">Nothing here.</div>}
        {!view && !error && <div className="muted">Loading…</div>}
      </div>
    </div>
  );
}

function parentOf(p: string): string {
  const i = p.lastIndexOf("/");
  return i < 0 ? "" : p.slice(0, i);
}

function TreeNode({ name, path, views, open, toggle, current, select, depth = 0 }: {
  name: string; path: string; views: Record<string, FolderView>; open: Set<string>; toggle: (p: string) => void; current: string; select: (p: string) => void; depth?: number;
}) {
  const v = views[path];
  const folders = v?.children.filter((c) => c.is_dir) ?? [];
  const isOpen = open.has(path);
  const hasKids = v ? folders.length > 0 : true;
  return (
    <div className="tree-node">
      <div className={`tree-row ${current === path ? "active" : ""}`} style={{ paddingLeft: 6 + depth * 14 }}>
        <button className="tree-tog" onClick={() => toggle(path)} disabled={!hasKids} aria-label={isOpen ? "Collapse" : "Expand"}>{hasKids ? <span className={`chev ${isOpen ? "open" : ""}`}>▶</span> : <span className="chev" style={{ opacity: 0 }}>▶</span>}</button>
        <button className="tree-name" onClick={() => select(path)} title={v ? `${formatCount(v.summary.files)} files · ${formatBytes(v.summary.bytes)}` : undefined}>
          <span className="tree-label">{name}</span>
          {v && <span className="tree-count muted">{formatCount(v.summary.files)}</span>}
        </button>
      </div>
      {isOpen && folders.map((f) => (
        <TreeNode key={f.path} name={f.name} path={f.path} views={views} open={open} toggle={toggle} current={current} select={select} depth={depth + 1} />
      ))}
      {isOpen && !v && <div className="small muted" style={{ paddingLeft: 26 + depth * 14 }}>…</div>}
    </div>
  );
}

/** Totals, protection and families of the folder on screen, plus its actions. */
function FolderHead({ store, view, onDups, onCopy }: { store: Store; view: FolderView; onDups: (prefix: string) => void; onCopy: (paths: string[]) => void }) {
  const s = view.summary;
  const isTop = view.path !== "" && !view.path.includes("/");
  const standard = isTop && STANDARD.some((f) => f.toLowerCase() === view.path.toLowerCase());
  const [assigned, setAssigned] = useState<string>("");
  const vaults = store.locations.filter((l) => l.kind === "vault");
  useEffect(() => {
    if (!standard) return;
    api.folderVaults().then((fv) => setAssigned(fv.find((f) => f.folder.toLowerCase() === view.path.toLowerCase())?.location_id ?? "")).catch(() => setAssigned(""));
  }, [standard, view.path, store.plan]);
  const assign = async (id: string) => {
    try {
      await api.setFolderVault(STANDARD.find((f) => f.toLowerCase() === view.path.toLowerCase()) ?? view.path, id || null);
      setAssigned(id);
      await store.refreshPlan();
      store.toast(id ? `${view.path} will go to ${locationById(store, id)?.name ?? "that vault"}.` : `${view.path} is no longer assigned; the planner picks by free space.`, "success");
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };
  const awayHolder = s.holders.map((h) => locationById(store, h.location_id)).find((l) => l && !l.online);
  const onlineHolders = s.holders.map((h) => locationById(store, h.location_id)).filter((l) => l && l.online);
  const pct = (n: number) => (s.files ? (100 * n) / s.files : 0);
  const safeOnly = s.on_vault - s.in_cloud;
  return (
    <div className="lib-head">
      <div className="lib-metrics">
        <div className="lib-total">
          <b>{formatCount(s.files)}</b> files · <b>{formatBytes(s.bytes)}</b>
          {s.files > 0 && <span className="muted"> · {Math.round(pct(s.on_vault))}% on a vault</span>}
        </div>
        {s.files > 0 && (
          <div className="prot-bar" title={`${formatCount(s.in_cloud)} on a vault and in the cloud · ${formatCount(safeOnly)} on a vault · ${formatCount(s.only_source)} only on a device or the staging drive`}>
            <span className="prot-safer" style={{ width: `${pct(s.in_cloud)}%` }} />
            <span className="prot-safe" style={{ width: `${pct(safeOnly)}%` }} />
            <span className="prot-open" style={{ width: `${pct(s.only_source)}%` }} />
          </div>
        )}
        <div className="fam-chips">
          {view.families.map((f) => (
            <span key={f.family} className="chip chip-static" title={`${formatCount(f.files)} files`}>{FAMILY_LABEL[f.family]} <b>{formatBytes(f.bytes)}</b></span>
          ))}
        </div>
      </div>
      <div className="lib-actions">
        {standard && (
          <label className="row small">
            <span className="muted">Vault</span>
            <select value={assigned} onChange={(e) => void assign(e.target.value)}>
              <option value="">by free space</option>
              {vaults.map((v) => <option key={v.id} value={v.id}>{v.name}</option>)}
            </select>
            <Help>Where new files from this folder are copied. Files already on another vault are not moved; the planner erases a copy only once the same file sits on the chosen vault.</Help>
          </label>
        )}
        {view.path !== "" && <button className="btn btn-sm" onClick={() => onDups(view.path)}>Duplicates here</button>}
        {view.path !== "" && onlineHolders.length > 0 && (
          <button className="btn btn-sm" title={`Open the copier with this folder as it is on ${onlineHolders[0]!.name}`} onClick={() => onCopy([`${onlineHolders[0]!.root_path.replace(/[\\/]+$/, "")}\\${view.path.replace(/\//g, "\\")}`])}>Copy to…</button>
        )}
        {view.path !== "" && onlineHolders.length === 0 && awayHolder && (
          <button className="btn btn-sm" title={`${awayHolder.name} is not connected: the copy is planned for when it is`} onClick={() => onCopy([`vault://${awayHolder.id}/${view.path}`])}>Copy to…</button>
        )}
        {onlineHolders.length > 0 && (
          <select className="btn btn-sm" value="" onChange={(e) => { const l = locationById(store, e.target.value); if (l) void api.revealPath(`${l.root_path}\\${view.path.replace(/\//g, "\\")}`).catch((err) => store.toast(errorText(err), "error")); }}>
            <option value="">Open in Explorer…</option>
            {onlineHolders.map((l) => <option key={l!.id} value={l!.id}>{l!.name}</option>)}
          </select>
        )}
      </div>
    </div>
  );
}

function Row({ n, store, open, onCopy, onDups }: { n: LibNode; store: Store; open: () => void; onCopy: (paths: string[]) => void; onDups: (prefix: string) => void }) {
  const ctx = useContextMenu();
  const prot = n.on_vault === 0 ? "no" : n.in_cloud === n.files ? "vault + cloud" : n.on_vault === n.files ? (n.in_cloud > 0 ? "vault, some in cloud" : "vault") : "partly";
  const protClass = n.on_vault === 0 ? "warn" : n.on_vault === n.files ? "ok" : "";
  const sum = n.hashed === 0 ? "–" : n.hashed === n.files ? "✓" : `${Math.round((100 * n.hashed) / n.files)}%`;
  return (
    <tr className={`pick ${n.is_dir ? "lib-dir" : ""}`} onDoubleClick={open} onContextMenu={(e) => ctx.open(e, [
      { label: n.is_dir ? "Open" : "Show in its folder", primary: true, onClick: open },
      { label: "Copy to…", onClick: () => { const p = sourcePath(store, n); if (p) onCopy([p]); } },
      ...(n.is_dir ? ["-" as const, { label: "Duplicates in here", onClick: () => onDups(n.path) }] : []),
    ])}>
      <td className="lib-name">
        {ctx.menu}
        <button className="link-btn" onClick={open} title={n.is_dir ? "Open folder" : "Show in its folder"}>
          <span className="muted">{n.is_dir ? "▸ " : ""}</span>{n.name}
        </button>
        {n.extra_copies > 0 && <span className="x-badge" title={`${n.extra_copies} extra ${n.extra_copies === 1 ? "copy" : "copies"} on the same drive or another vault`}>×{n.extra_copies + 1}</span>}
      </td>
      <td className="right nowrap">{formatBytes(n.bytes)}</td>
      <td className="right nowrap muted">{n.is_dir ? formatCount(n.files) : ""}</td>
      <td className="lib-where">
        {n.holders.map((h) => {
          const l = locationById(store, h.location_id);
          const kind: LocationKind | "unknown" = l?.kind ?? "unknown";
          return (
            <span key={h.location_id} className={`holder holder-${kind} ${l && !l.online ? "off" : ""}`} title={`${l?.name ?? "removed drive"}: ${formatCount(h.files)} files, ${formatBytes(h.bytes)}${l && !l.online ? " (not connected)" : ""}`}>
              {l?.name ?? "?"}{n.is_dir && h.files < n.files ? <span className="muted"> {Math.round((100 * h.files) / n.files)}%</span> : null}
            </span>
          );
        })}
      </td>
      <td className={`nowrap small ${protClass}`}>{prot}</td>
      <td className="nowrap small muted">{sum}</td>
      <td className="nowrap small muted">{formatMtime(n.mtime)}</td>
    </tr>
  );
}

// ------------------------------------------------------------------- space

function Space({ store, onDups, onBrowse }: { store: Store; onDups: (locationId: string) => void; onBrowse: (p: string) => void }) {
  const [report, setReport] = useState<SpaceReport | null>(null);
  const [trash, setTrash] = useState<Record<string, number>>({});
  const [error, setError] = useState<string | null>(null);
  const catalogKey = store.locations.map((l) => `${l.id}:${l.file_count}:${l.online}`).join("|");
  useEffect(() => {
    api.spaceReport().then((r) => { setReport(r); setError(null); }).catch((e) => setError(errorText(e)));
  }, [catalogKey, store.plan]);
  useEffect(() => {
    if (!report) return;
    for (const d of report.drives.filter((d) => d.online)) {
      api.listTrash(d.location_id).then((b) => setTrash((t) => ({ ...t, [d.location_id]: b.reduce((a, x) => a + x.bytes, 0) }))).catch(() => {});
    }
  }, [report]);
  if (error) return <div className="warn small">{error}</div>;
  if (!report) return <div className="muted">Loading…</div>;
  if (report.drives.length === 0) return <Empty title="No vault yet">Give a drive the vault role under <b>Drives</b>.</Empty>;
  return (
    <div className="list">
      {report.drives.map((d) => (
        <DriveSpaceCard key={d.location_id} d={d} store={store} trashBytes={trash[d.location_id]} onDups={onDups} onBrowse={onBrowse} />
      ))}
    </div>
  );
}

function DriveSpaceCard({ d, store, trashBytes, onDups, onBrowse }: { d: DriveSpace; store: Store; trashBytes?: number; onDups: (id: string) => void; onBrowse: (p: string) => void }) {
  const total = d.total_bytes ?? 0;
  const free = d.free_bytes ?? 0;
  const base = total > 0 ? total : d.used_bytes || 1;
  const other = total > 0 ? Math.max(0, total - free - d.used_bytes) : 0;
  const frees: { key: string; text: string; bytes: number; go?: () => void; label?: string }[] = [];
  if (d.dup_wasted > 0) frees.push({ key: "dup", text: `${formatCount(d.dup_files)} extra copies inside this drive`, bytes: d.dup_wasted, go: () => onDups(d.location_id), label: "See" });
  if (d.pending_bytes > 0) frees.push({ key: "pend", text: `${formatCount(d.pending_files)} erases waiting under Back up`, bytes: d.pending_bytes, go: () => { store.setFocusVault(d.location_id); store.go("pending"); }, label: "Decide" });
  for (const m of d.misplaced) frees.push({ key: `m-${m.folder}`, text: `${m.folder} is assigned to ${m.assigned_name}; ${formatCount(m.files)} files here`, bytes: m.bytes, go: () => onBrowse(m.folder), label: "Browse" });
  if (trashBytes && trashBytes > 0) frees.push({ key: "trash", text: "in the drive's trash folder", bytes: trashBytes, go: () => { store.setFocusDrive(d.location_id); store.go("locations"); }, label: "Trash" });
  return (
    <div className="card">
      <div className="card-head">
        <OnlineDot online={d.online} />
        <span className="card-title">{d.name}</span>
        <KindBadge kind={d.kind} />
        <span className="small muted">{formatCount(d.used_files)} files on record · {formatBytes(d.used_bytes)}{total > 0 && <> · {formatBytes(free)} free of {formatBytes(total)}</>}</span>
      </div>
      <div className="space-bar" title={total > 0 ? `${formatBytes(total - free)} used of ${formatBytes(total)}` : undefined}>
        {d.by_folder.map((f) => (
          <span key={f.folder} className={`seg seg-${segIndex(f.folder)}`} style={{ width: `${(100 * f.bytes) / base}%` }} title={`${f.folder}: ${formatCount(f.files)} files, ${formatBytes(f.bytes)}`} />
        ))}
        {other > 0 && <span className="seg seg-other" style={{ width: `${(100 * other) / base}%` }} title={`${formatBytes(other)} not in the catalog (other folders, trash, system)`} />}
      </div>
      <div className="space-legend small">
        {d.by_folder.map((f) => (
          <button key={f.folder} className="legend-item" onClick={() => onBrowse(f.folder === "Other" ? "" : f.folder)} title={`${formatCount(f.files)} files`}>
            <span className={`seg-dot seg-${segIndex(f.folder)}`} />{f.folder} <b>{formatBytes(f.bytes)}</b>
          </button>
        ))}
        {other > 0 && <span className="legend-item muted"><span className="seg-dot seg-other" />not in the catalog <b>{formatBytes(other)}</b></span>}
      </div>
      {frees.length > 0 && (
        <div className="frees">
          <div className="small muted">Would free space</div>
          <ul className="plain small">
            {frees.map((f) => (
              <li key={f.key} className="row-between">
                <span><b>{formatBytes(f.bytes)}</b> · {f.text}</span>
                {f.go && <button className="btn btn-sm btn-ghost" onClick={f.go}>{f.label}</button>}
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}

function segIndex(folder: string): number {
  const i = STANDARD.indexOf(folder);
  return i < 0 ? 7 : i;
}

// -------------------------------------------------------------- duplicates

interface DedupPrefs {
  /** "versions": different files under one name, never erased as duplicates. */
  scope: DedupScope | "versions";
  minSize: number;
}

const PREFS_KEY = "vb-dedup";
const MIN_SIZES: { value: number; label: string }[] = [
  { value: 0, label: "any size" },
  { value: 1_000_000, label: "over 1 MB" },
  { value: 10_000_000, label: "over 10 MB" },
  { value: 100_000_000, label: "over 100 MB" },
];

function loadPrefs(): DedupPrefs {
  try {
    const p = JSON.parse(localStorage.getItem(PREFS_KEY) ?? "{}");
    return { scope: p.scope === "vaults" || p.scope === "versions" ? p.scope : "within", minSize: Number(p.minSize) || 0 };
  } catch {
    return { scope: "within", minSize: 0 };
  }
}

function Dups({ store, filter, setFilter }: { store: Store; filter: DupFilter; setFilter: (f: DupFilter) => void }) {
  const [prefs, setPrefs] = useState<DedupPrefs>(loadPrefs);
  const [report, setReport] = useState<DupReport | null>(null);
  const [busy, setBusy] = useState(false);
  const [openKey, setOpenKey] = useState<string | null>(null);
  const [rule, setRule] = useState<KeepRule | null>(null);
  const [versions, setVersions] = useState<VersionPair[] | null>(null);
  const vaults = store.locations.filter((l) => l.kind === "vault");
  const apart = prefs.scope === "versions";
  const hashing = store.scans["candidates"];
  const hashingLive = hashing && !hashing.done;
  const opts: DedupOptions = useMemo(() => ({ scope: prefs.scope === "within" ? "within" : "vaults", min_size: prefs.minSize, prefix: filter.prefix ?? null, location_id: filter.locationId ?? null }), [prefs, filter]);
  const setPref = <K extends keyof DedupPrefs>(k: K, v: DedupPrefs[K]) => {
    const n = { ...prefs, [k]: v };
    setPrefs(n);
    localStorage.setItem(PREFS_KEY, JSON.stringify(n));
  };

  const load = useCallback(async () => {
    setBusy(true);
    try {
      const [r, v, k] = await Promise.all([api.dedupPairs(opts), api.versionPairs(opts), api.keepRule()]);
      setReport(r);
      setVersions(v);
      setRule(k);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  }, [opts, store]);

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [opts, hashing?.done, store.plan]);

  /** A choice of what stays, then the lists again: the planner follows it too. */
  const choose = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
      await store.refreshPlan();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
    await load();
  };
  const saveRule = (r: KeepRule) => { setRule(r); void choose(() => api.setKeepRule(r)); };
  const decide = (v: VersionPair, keep: "newer" | "a" | "b" | "both") => choose(async () => {
    const n = await api.decideVersions(opts, v.key, keep);
    store.toast(keep === "both" ? "Both stay; not asked again." : n > 0 ? `${formatCount(n)} erase${n === 1 ? "" : "s"} of the other version added to Back up. Each folder there takes its own click.` : "Same date on both: pick a drive.", n > 0 ? "success" : "info");
  });

  const confirmLikely = () => api.startHashCandidates().catch((e) => store.toast(errorText(e), "error"));

  const erase = async (p: DupPair) => {
    try {
      const n = await api.dedupErase(opts, p.key);
      store.toast(n > 0 ? `${formatCount(n)} erases added to Back up for ${p.other_name}. Approve them there; the files go to the drive's trash.` : "Nothing new to add: these erases are already waiting under Back up.", n > 0 ? "success" : "info");
      await store.refreshPlan();
      await load();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const filterLoc = filter.locationId ? locationById(store, filter.locationId) : undefined;

  return (
    <>
      <div className="row-between dedup-opts" style={{ flexWrap: "wrap", gap: 10 }}>
        <div className="row" style={{ flexWrap: "wrap" }}>
          <div className="segmented">
            <button className={prefs.scope === "within" ? "active" : ""} onClick={() => setPref("scope", "within")} title="The same content twice inside one vault: wasted space">Inside one vault</button>
            <button className={prefs.scope === "vaults" ? "active" : ""} onClick={() => setPref("scope", "vaults")} title="The same content on two vaults: a leftover of an old copy">On two vaults</button>
            <button className={apart ? "active" : ""} onClick={() => setPref("scope", "versions")} title="The same name and folder on two vaults, but not the same file. Never erased as duplicates">Different versions{versions && versions.length > 0 ? ` (${formatCount(versions.reduce((n, v) => n + v.files, 0))})` : ""}</button>
          </div>
          <select value={prefs.minSize} onChange={(e) => setPref("minSize", Number(e.target.value))}>
            {MIN_SIZES.map((m) => <option key={m.value} value={m.value}>{m.label}</option>)}
          </select>
          {filter.prefix && <button className="chip chip-active" onClick={() => setFilter({})} title="Remove this filter">under {filter.prefix} ✕</button>}
          {filterLoc && <button className="chip chip-active" onClick={() => setFilter({})} title="Remove this filter">on {filterLoc.name} ✕</button>}
        </div>
        <Help wide>
          <b>Identical</b>: both were read in full and match. <b>Likely the same</b>: size, start and end match; Confirm reads the rest. Before anything is erased, both copies must match byte for byte, with both drives connected. <b>Different versions</b> share a name but not their content; nothing is proposed for them, you decide per folder. Devices and the staging drive are left out: their copies are the sources of what the vaults hold.
          <br /><br />
          <b>Keep rule.</b> What you chose for two folders comes first, then the folder's assigned vault, then your <b>Keep on</b> order; else the copy outside Unprocessed, the shortest path, and the {rule?.newest ? "newest" : "oldest"}. Back up follows the same rule. Identical folders are shown as one row. Nothing is erased here: each request becomes pending changes with the kept copy recorded, which you approve under Back up, and the files land in the drive's trash folder.
        </Help>
      </div>

      {report && !apart && (
        <div className="stats">
          <Stat label="Folder pairs" value={formatCount(report.pairs.length)} sub={`${formatCount(report.groups)} duplicate groups${report.truncated ? ", largest pairs shown" : ""}`} />
          <Stat label="Space you could free" value={formatBytes(report.total_wasted)} sub="keeping one copy of each" />
          <Stat
            label="Likely duplicates"
            value={formatCount(report.likely)}
            sub={
              hashingLive ? (
                <span className="accent">{scanPhaseText(hashing, true)} <button className="btn btn-sm btn-ghost" onClick={() => api.cancelOp("hash-candidates")}>Stop</button></span>
              ) : report.likely_here > 0 ? (
                <button className="btn btn-sm" title={`Reads ${formatCount(report.likely_here)} files in full (${formatBytes(report.likely_here_bytes)}). Stop and go on any time.`} onClick={confirmLikely}>Confirm {formatBytes(report.likely_here_bytes)}</button>
              ) : report.likely > 0 ? (
                "connect their vaults to confirm"
              ) : (
                "none left to confirm"
              )
            }
          />
        </div>
      )}

      {rule && !apart && (
        <div className="row small muted dedup-tie">
          {prefs.scope === "vaults" && vaults.length > 1 && (
            <>
              <span title="Which vault keeps its copy. A folder assigned to a vault stays on that one">Keep on:</span>
              {[...rule.order.map((id) => vaults.find((v) => v.id === id)), ...vaults.filter((v) => !rule.order.includes(v.id))].map((v) => {
                if (!v) return null;
                const at = rule.order.indexOf(v.id);
                return <button key={v.id} className={`chip ${at >= 0 ? "chip-active" : ""}`} disabled={busy} title={at === 0 ? "Comes first. Click to take it off" : "Click to put it first"} onClick={() => saveRule({ ...rule, order: at === 0 ? rule.order.slice(1) : [v.id, ...rule.order.filter((x) => x !== v.id)] })}>{at >= 0 ? `${at + 1}. ` : ""}{v.name}</button>;
              })}
            </>
          )}
          <label className="row" style={{ gap: 6 }}><span>{prefs.scope === "vaults" && vaults.length > 1 ? "if tied" : "Keep"}</span>
            <select value={rule.newest ? "newest" : "oldest"} disabled={busy} onChange={(e) => saveRule({ ...rule, newest: e.target.value === "newest" })}>
              <option value="oldest">the oldest</option>
              <option value="newest">the newest</option>
            </select>
          </label>
        </div>
      )}

      {busy && !report ? (
        <div className="muted">Loading…</div>
      ) : apart ? (
        versions?.length ? (
          <div className="list">
            {versions.map((v) => <VersionCard key={v.key} v={v} busy={busy} open={openKey === v.key} toggle={() => setOpenKey(openKey === v.key ? null : v.key)} decide={(k) => void decide(v, k)} />)}
          </div>
        ) : <Empty title="No different versions">Every file that shares its name and folder on two vaults is the same file.</Empty>
      ) : report && report.pairs.length === 0 ? (
        <Empty title="No duplicates found">
          {report.likely > 0
            ? `${formatCount(report.likely)} likely duplicates are waiting to be confirmed.`
            : prefs.scope === "within" ? "No vault holds the same content twice." : "No file sits on two vaults."}
        </Empty>
      ) : (
        report && (
          <div className="list">
            {report.pairs.map((p) => (
              <PairCard key={p.key} p={p} open={openKey === p.key} toggle={() => setOpenKey(openKey === p.key ? null : p.key)} erase={() => void erase(p)} busy={busy}
                keep={(side) => void choose(() => side === "other" ? api.keepFolder(p.other_location_id, p.other_folder, p.keep_location_id, p.keep_folder) : api.keepFolder(p.keep_location_id, p.keep_folder, p.other_location_id, p.other_folder, true))} />
            ))}
          </div>
        )
      )}
    </>
  );
}

/** Same name and folder, not the same file: the owner decides, folder by folder. */
function VersionCard({ v, open, toggle, busy, decide }: { v: VersionPair; open: boolean; toggle: () => void; busy: boolean; decide: (keep: "newer" | "a" | "b" | "both") => void }) {
  const newer = v.a_newer > 0 && v.b_newer > 0 ? "newer on both sides" : v.a_newer + v.b_newer === 0 ? "same date" : `newer on ${v.a_newer > 0 ? v.a_name : v.b_name}`;
  const cell = (size: number, mtime: number, other: number) => <td className={`nowrap small ${mtime > other ? "" : "muted"}`} title={mtime > other ? "The newer one" : undefined}>{mtime > other ? <b>{formatMtime(mtime)}</b> : formatMtime(mtime)} · {formatBytes(size)}</td>;
  return (
    <div className="card pair">
      <div className="card-head">
        <button className="group-head" style={{ width: "auto", padding: 0 }} onClick={toggle} aria-expanded={open}><span className={`chev ${open ? "open" : ""}`}>▶</span></button>
        <div className="pair-text" onClick={toggle} role="button" style={{ cursor: "pointer" }}>
          <span className="path-cell">{v.folder || "(root)"}</span> <span className="muted">on</span> <b>{v.a_name}</b> <span className="muted">and</span> <b>{v.b_name}</b>
        </div>
        <span className="small muted nowrap">{formatCount(v.files)} {v.files === 1 ? "file" : "files"} · {newer}</span>
        <span style={{ marginLeft: "auto" }} className="row">
          {v.asked > 0 && <span className="badge">{v.asked >= v.files ? "under Back up" : `${formatCount(v.asked)} under Back up`}</span>}
          <select value="" disabled={busy} title="The others become erases under Back up; nothing is erased here" onChange={(e) => decide(e.target.value as "newer" | "a" | "b" | "both")}>
            <option value="" disabled>Keep…</option>
            {v.a_newer + v.b_newer > 0 && <option value="newer">the newer ones</option>}
            <option value="a">those on {v.a_name}</option>
            <option value="b">those on {v.b_name}</option>
            <option value="both">both</option>
          </select>
        </span>
      </div>
      {open && (
        <table className="table compact">
          <thead><tr><th>File</th><th>{v.a_name}</th><th>{v.b_name}</th></tr></thead>
          <tbody>
            {v.sample.map((f) => <tr key={f.rel}><td className="path-cell">{f.rel}</td>{cell(f.a_size, f.a_mtime, f.b_mtime)}{cell(f.b_size, f.b_mtime, f.a_mtime)}</tr>)}
            {v.files > v.sample.length && <tr><td colSpan={3} className="small muted">and {formatCount(v.files - v.sample.length)} more</td></tr>}
          </tbody>
        </table>
      )}
    </div>
  );
}

function PairCard({ p, open, toggle, erase, busy, keep }: { p: DupPair; open: boolean; toggle: () => void; erase: () => void; busy: boolean; keep: (side: "other" | "rule") => void }) {
  const same = p.keep_location_id === p.other_location_id;
  const oneFolder = same && p.keep_folder.toLowerCase() === p.other_folder.toLowerCase();
  const allProposed = p.files > 0 && p.proposed >= p.files;
  return (
    <div className="card pair">
      <div className="card-head">
        <button className="group-head" style={{ width: "auto", padding: 0 }} onClick={toggle} aria-expanded={open}><span className={`chev ${open ? "open" : ""}`}>▶</span></button>
        <div className="pair-text" onClick={toggle} role="button" style={{ cursor: "pointer" }}>
          <span className="muted">Keep </span><span className="path-cell">{p.keep_folder || "(root)"}</span> <span className="muted">on</span> <b>{p.keep_name}</b>
          {oneFolder ? (
            <span className="muted"> · the same content twice in this folder</span>
          ) : (
            <><span className="muted"> · erase </span><span className="path-cell">{p.other_folder || "(root)"}</span>{!same && <> <span className="muted">on</span> <b>{p.other_name}</b></>}</>
          )}
        </div>
        <span className={`small nowrap ${p.likely > 0 ? "muted" : "ok"}`} title={p.likely > 0 ? "Same size, start and end. Both are read in full before anything is erased" : "Both were read in full and match"}>{p.likely === 0 ? "Identical" : p.likely >= p.files ? "Likely the same" : `${formatCount(p.likely)} only likely`}</span>
        <span className="badge badge-warn">{formatBytes(p.bytes)}</span>
        <span className="small muted nowrap">{formatCount(p.files)} {p.files === 1 ? "file" : "files"}</span>
        <span style={{ marginLeft: "auto" }} className="row">
          {!oneFolder && <button className="btn btn-sm btn-ghost" disabled={busy} title={`Keep ${p.other_folder || "(root)"} on ${p.other_name} instead`} onClick={() => keep("other")}>Swap</button>}
          {p.chosen && <button className="btn btn-sm btn-ghost" disabled={busy} title="You chose this side for these two folders. Click to follow the general rule again" onClick={() => keep("rule")}>Your choice ✕</button>}
          {p.rejected > 0 && <span className="small muted" title="You chose to keep these earlier; they are left alone.">{formatCount(p.rejected)} kept by you</span>}
          {allProposed ? (
            <span className="badge">under Back up</span>
          ) : p.files > 0 ? (
            <button className="btn btn-sm" onClick={erase}>{p.proposed > 0 ? `Erase the other ${formatCount(p.files - p.proposed)}` : `Erase ${formatCount(p.files)} extra ${p.files === 1 ? "copy" : "copies"}`}</button>
          ) : null}
        </span>
      </div>
      {open && (
        <table className="table compact">
          <thead><tr><th>Kept</th><th>Modified</th><th>Erased</th><th>Modified</th><th className="right">Size</th></tr></thead>
          <tbody>
            {p.sample.map((s, i) => (
              <tr key={i}>
                <td className="path-cell">{s.keep_rel}</td>
                <td className="nowrap small muted">{formatMtime(s.keep_mtime)}</td>
                <td className="path-cell">{s.other_rel}{s.proof === "likely" && p.likely < p.files && <span className="small muted"> · likely</span>}</td>
                <td className="nowrap small muted">{formatMtime(s.other_mtime)}</td>
                <td className="right nowrap">{formatBytes(s.size)}</td>
              </tr>
            ))}
            {p.files > p.sample.length && <tr><td colSpan={5} className="small muted">and {formatCount(p.files - p.sample.length)} more</td></tr>}
          </tbody>
        </table>
      )}
    </div>
  );
}
