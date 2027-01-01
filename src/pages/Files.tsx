import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type FolderRow, type FolderView, type NewsRow } from "../api";
import { formatBytes, formatCount, formatMtime, timeAgo } from "../format";
import { mayStay } from "../components/folders";
import { askDisconnect, canEject, historyOf, locationById, NEW_DRIVE, PC, type FileFilter, type Store } from "../store";
import Copier from "../components/Copier";
import FindBar, { activeCount, FAMILY_LABEL, NO_FILTERS, STANDARD, type Filters } from "../components/FindBar";
import { nFiles, States, told, useFolders, useFolderSteps, useTwice, type FolderSteps, type Twice } from "../components/folders";
import { FormatJob } from "../components/FormatDrive";
import GoneNotice from "../components/GoneNotice";
import Icon, { kindIcon } from "../components/icons";
import News, { useNews } from "../components/News";
import { Dots, ShareBar, Sheet, Top, usedShare, type Part } from "../components/parts";
import Results, { sourcePath } from "../components/Results";
import Space from "../components/Space";
import Suggestions from "../components/Suggestions";
import { Empty, HealthLight, Safe } from "../components/ui";
import { scanWork, WorkBar } from "../components/Work";
import Computer from "./Computer";
import Duplicates, { openWith } from "./Duplicates";
import AddDrive from "./Locations";
import Scheduled from "./Scheduled";

/* Files: the one list of every file the app knows, whichever drive it is on.
   A place is the same list, narrowed; the chips narrow it by what is the
   matter. One panel says how the chosen thing stands and what can be done. */

const parentOf = (p: string) => p.slice(0, Math.max(0, p.lastIndexOf("/")));
const open = (r: FolderRow) => r.new + r.changed + r.older + r.damaged;

export function parts(r: FolderRow): Part[] {
  return [
    { n: r.safe, color: "safe", label: "safe" },
    { n: r.going, color: "wait", label: "on the way" },
    { n: r.new + r.changed + r.older, color: "not", label: "not safe" },
    { n: r.gone + r.damaged, color: "gone", label: "gone or damaged" },
    { n: r.here, color: "line", label: "only here, your choice" },
  ];
}
const inWords = (r: FolderRow) => parts(r).filter((p) => p.n > 0).map((p) => `${formatCount(p.n)} ${p.label}`).join("\n");

interface Line { r: FolderRow | null; depth: number; key: string; text?: string }

/** The folders as one tree. Opened ones are remembered while the app runs. */
function useTree(store: Store, roots: FolderRow[] | undefined, reloadKey: string, path: string | null, only: (r: FolderRow) => boolean) {
  const [opened, setOpened] = useState<string[]>(() => { try { const v = JSON.parse(sessionStorage.getItem("vb-home-open") ?? "[]"); return Array.isArray(v) ? v : []; } catch { return []; } });
  const [kids, setKids] = useState<Record<string, { rows: FolderRow[]; truncated: boolean }>>({});
  const turn = useRef(0);
  const read = useCallback(async (p: string, mine: number) => {
    try {
      const t = await api.folderTree(p);
      if (turn.current === mine) setKids((k) => ({ ...k, [p]: { rows: t.rows, truncated: t.truncated } }));
    } catch (e) {
      if (turn.current === mine) store.toast(errorText(e), "error");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const keep = (l: string[]) => { sessionStorage.setItem("vb-home-open", JSON.stringify(l)); return l; };
  // What is open is read again; the old rows stay until the new ones are there.
  useEffect(() => {
    const mine = ++turn.current;
    for (const p of opened) void read(p, mine);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reloadKey, read]);
  // Something chosen on another page: open the way to it.
  useEffect(() => {
    if (!path) return;
    const up: string[] = [];
    for (let p = parentOf(path); p; p = parentOf(p)) up.push(p);
    setOpened((o) => keep([...new Set([...o, ...up])]));
    for (const p of up) if (!kids[p]) void read(p, turn.current);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path]);
  const toggle = (p: string) => {
    const on = !opened.includes(p);
    setOpened(keep(on ? [...opened, p] : opened.filter((x) => x !== p)));
    if (on) void read(p, turn.current);
  };
  const lines: Line[] = [];
  const walk = (rows: FolderRow[], depth: number) => {
    for (const r of rows) {
      if (!only(r)) continue;
      lines.push({ r, depth, key: `${r.is_dir ? "d" : "f"}:${r.path}` });
      if (!r.is_dir || !opened.includes(r.path)) continue;
      const k = kids[r.path];
      if (!k) lines.push({ r: null, depth: depth + 1, key: `w:${r.path}`, text: "Reading…" });
      else {
        walk(k.rows, depth + 1);
        if (k.truncated) lines.push({ r: null, depth: depth + 1, key: `t:${r.path}`, text: "Only the first 1,000 are shown." });
      }
    }
  };
  walk(roots ?? [], 0);
  const low = path?.toLowerCase();
  const chosen = low ? [roots ?? [], ...Object.values(kids).map((k) => k.rows)].flat().find((r) => r.path.toLowerCase() === low) ?? null : null;
  return { lines, opened, toggle, chosen };
}

export default function Files({ store }: { store: Store }) {
  const { filter, place, path, query } = store.view;
  const filters = store.view.filters ?? NO_FILTERS;
  const setFilters = (f: Filters) => store.show({ filters: f });
  const [again, setAgain] = useState(0);
  const { tree, failed, key } = useFolders(store, again);
  const twice = useTwice(store);
  const steps = useFolderSteps(store, () => setAgain((n) => n + 1));
  const news = useNews(store, key);
  const [ticks, setTicks] = useState<Map<string, FolderRow>>(new Map());
  /** The copier: null closed, else what it opens with (nothing: any folder). */
  const [copy, setCopy] = useState<string[] | null>(null);
  const [space, setSpace] = useState(false);
  const drive = place && place !== PC && place !== NEW_DRIVE ? locationById(store, place) : undefined;
  // A drive that was removed meanwhile.
  useEffect(() => { if (place && place !== PC && place !== NEW_DRIVE && !store.loading && !drive) store.show({ place: null }); }, [place, drive, store]);

  const only = (r: FolderRow) => (!drive || r.holders.some((h) => h.location_id === drive.id) || r.goes_to.some((h) => h.location_id === drive.id)) && (filter !== "not" || open(r) > 0);
  const { lines, opened, toggle, chosen } = useTree(store, tree?.rows, key, path, only);
  useEffect(() => setTicks(new Map()), [filter, place]);
  // The figures of what is ticked are those of now.
  const now = useMemo(() => new Map(lines.flatMap((l) => (l.r ? [[l.r.path, l.r] as const] : []))), [lines]);
  // One that does not show any more (its folder was closed) does not count.
  const ticked = [...ticks.keys()].flatMap((p) => now.get(p) ?? []).filter((r) => ![...ticks.keys()].some((p) => p !== r.path && now.has(p) && r.path.toLowerCase().startsWith(`${p.toLowerCase()}/`)));
  const tick = (r: FolderRow) => setTicks((t) => { const n = new Map(t); if (!n.delete(r.path)) n.set(r.path, r); return n; });

  const searching = query.trim() !== "" || activeCount(filters) > 0;
  const setQuery = (q: string) => store.show({ query: q });
  const sum = tree?.sum;
  const gone = news.filter((r) => r.what === "gone");
  const lost = store.locations.filter((l) => l.kind !== "ignored" && l.gone);
  const nGone = gone.reduce((n, r) => n + r.open, 0) + lost.reduce((n, l) => n + l.gone!.files, 0);
  const plan = store.plan;
  const nWait = plan ? plan.approved + plan.scheduled + plan.void : 0;
  const ideas = store.suggestions.filter((s) => s.status === "open").length;
  const total = [...store.locations, ...store.computers].reduce((a, l) => a + l.file_count, 0);
  const known = store.locations.filter((l) => l.kind !== "ignored");

  const chips: { k: FileFilter; label: string; n?: number; title?: string; always?: boolean }[] = [
    { k: "all", label: "All", always: true },
    { k: "not", label: "Not safe", n: sum && !drive ? open(sum) : undefined, title: "On no vault yet, or a vault has an older version", always: true },
    { k: "wait", label: "Waiting", n: nWait, title: "What you decided and is not done yet. It can be taken off again", always: true },
    { k: "twice", label: "Twice", n: twice("").files, title: "Files with a second copy that could go", always: true },
    { k: "gone", label: "Gone", n: nGone, title: "On record, and not on their drive any more", always: true },
    { k: "news", label: "Changed", n: news.filter((r) => r.what !== "gone").reduce((n, r) => n + r.files, 0), title: "What the last scans found new, changed or moved" },
    { k: "ideas", label: "Suggested", n: ideas, title: "Files somebody suggests to erase, copy, move or rename. You decide" },
  ];
  const title = searching && !drive ? "Files" : place === PC ? "This computer" : place === NEW_DRIVE ? "Add a drive" : drive?.name ?? "Files";
  const pick = (k: FileFilter) => { if (k === "twice" && filter !== "twice") openWith({}, twice("").scope); store.show({ filter: k, query: "", path: null, ...(k === "all" || k === "not" ? {} : { place: null }) }); };

  let body;
  if (searching) body = <Results store={store} query={query} filters={drive && filters.drives.length === 0 ? { ...filters, drives: [drive.id] } : filters} onQuery={setQuery} onOpen={(p) => store.show({ filter: "all", place: null, query: "", path: p || null })} onCopy={setCopy} />;
  else if (place === PC) body = <Computer store={store} />;
  else if (place === NEW_DRIVE) body = <AddDrive store={store} />;
  else if (filter === "wait") body = <Scheduled store={store} />;
  else if (filter === "twice") body = <Duplicates store={store} />;
  else if (filter === "ideas") body = <div className="v-stack">{store.suggestions.length === 0 && <Empty title="No suggestions" />}<Suggestions store={store} /></div>;
  else if (filter === "news") body = <News store={store} steps={steps} rows={news.filter((r) => r.what !== "gone")} clear />;
  else if (filter === "gone") {
    body = nGone + gone.length === 0 ? <Empty title="Nothing is gone">Every file on record was on its drive at the last scan.</Empty> : (
      <div className="v-stack">
        {lost.map((l) => <div key={l.id}><div className="group-head"><b>{l.name}</b></div><GoneNotice store={store} l={l} gone={l.gone!} /></div>)}
        <News store={store} steps={steps} rows={gone} />
      </div>
    );
  } else {
    const mine = drive ? news.filter((r) => r.location_id === drive.id) : [];
    body = (
      <div className="v-split">
        <div className="v-stack">
          {drive && <FormatJob store={store} l={drive} />}
          {drive?.gone && !(store.scans[drive.id] && !store.scans[drive.id].done) && <GoneNotice store={store} l={drive} gone={drive.gone} />}
          {mine.length > 0 && filter === "all" && <News store={store} steps={steps} rows={mine} plain />}
          {failed ? <div className="small warn">{failed}</div> : !tree ? <div className="small muted">Reading…</div>
            : known.length === 0 && !store.loading ? <Empty title="No drives yet"><button className="btn btn-primary" onClick={() => store.show({ place: NEW_DRIVE })}>Add a drive</button></Empty>
            : lines.length === 0 ? <Empty title={filter === "not" ? "Everything here is safe" : drive ? "Nothing on record" : "Nothing on record yet"}>{filter === "not" ? "No file waits for a vault." : "A drive is scanned by itself when it is connected."}</Empty>
            : (
              <div className="v-card v-list" role="table" aria-label="Files">
                <div className="v-row h" role="row"><span /><span>Name</span><span>Safe?</span><span>Where</span><span className="r">Size</span></div>
                {lines.map(({ r, depth, key: k, text }) => {
                  if (!r) return <div key={k} className="v-note" style={{ paddingLeft: 60 + depth * 20 }}>{text}</div>;
                  const isOpen = opened.includes(r.path);
                  const at = drive && r.holders.find((h) => h.location_id === drive.id);
                  const choose = () => { setTicks(new Map()); store.show({ path: r.path }); };
                  return (
                    <div
                      key={k} role="row" tabIndex={0} aria-selected={path === r.path} className={`v-row ${path === r.path || ticks.has(r.path) ? "on" : ""}`}
                      onClick={choose} onDoubleClick={() => r.is_dir && toggle(r.path)}
                      onContextMenu={(e) => { choose(); steps.openMenu(e, r, twice(r.path, r.is_dir), more(store, r, setCopy)); }}
                      onKeyDown={(e) => {
                        if (e.target !== e.currentTarget) return;
                        if (e.key === "Enter") choose();
                        else if (e.key === " ") tick(r);
                        else if (r.is_dir && ((e.key === "ArrowRight" && !isOpen) || (e.key === "ArrowLeft" && isOpen))) toggle(r.path);
                        else if (e.key === "ArrowDown") (e.currentTarget.nextElementSibling as HTMLElement | null)?.focus();
                        else if (e.key === "ArrowUp") (e.currentTarget.previousElementSibling as HTMLElement | null)?.focus();
                        else return;
                        e.preventDefault();
                      }}
                    >
                      <input type="checkbox" aria-label={`Tick ${r.name}`} checked={ticks.has(r.path)} onClick={(e) => e.stopPropagation()} onChange={() => tick(r)} />
                      <div className="nm" style={{ paddingLeft: depth * 20 }}>
                        {r.is_dir ? <button className="v-plain fold" aria-expanded={isOpen} aria-label={`${isOpen ? "Close" : "Open"} ${r.name}`} onClick={(e) => { e.stopPropagation(); toggle(r.path); }}><span className={`chev ${isOpen ? "open" : ""}`}>▶</span></button> : <span className="fold" />}
                        <Icon n={r.is_dir ? "files" : "file"} /><span title={r.name}>{r.name}</span>
                      </div>
                      <ShareBar parts={parts(r)} title={inWords(r)} />
                      <Dots store={store} ids={r.holders.map((h) => h.location_id)} />
                      <span className="r" title={nFiles(at?.files ?? r.files)}>{formatBytes(at?.bytes ?? r.bytes)}</span>
                    </div>
                  );
                })}
              </div>
            )}
        </div>
        <aside className="v-card v-panel">
          {ticked.length > 1 ? <Many store={store} rows={ticked} steps={steps} done={() => setTicks(new Map())} />
            : ticked[0] ?? chosen ? <One key={(ticked[0] ?? chosen)!.path} store={store} r={(ticked[0] ?? chosen)!} two={twice((ticked[0] ?? chosen)!.path, (ticked[0] ?? chosen)!.is_dir)} steps={steps} copy={setCopy} />
            : drive ? <Drive key={drive.id} store={store} id={drive.id} news={mine} steps={steps} copy={setCopy} />
            : <All store={store} sum={sum} steps={steps} copy={() => setCopy([])} space={() => setSpace(true)} />}
        </aside>
      </div>
    );
  }

  const listed = place !== PC && place !== NEW_DRIVE;
  return (
    <>
      {steps.menu}
      <Top title={title}>
        <FindBar query={query} setQuery={setQuery} filters={filters} setFilters={setFilters} drives={known} computers={drive ? undefined : store.computers} total={drive ? drive.file_count : total} focus={query !== ""} />
      </Top>
      <div className="v-body">
        {listed && !searching && (
          <div className="v-chips">
            {chips.filter((c) => c.always || c.n || filter === c.k || (c.k === "ideas" && store.suggestions.length > 0)).map((c) => (
              <button key={c.k} className={`v-chip ${filter === c.k ? "on" : ""}`} aria-pressed={filter === c.k} title={c.title} onClick={() => pick(c.k)}>{c.label}{!!c.n && <span>{formatCount(c.n)}</span>}</button>
            ))}
          </div>
        )}
        <Safe key={`${filter}|${place}|${searching}`}>{body}</Safe>
      </div>
      {copy !== null && <Safe onClose={() => setCopy(null)}><Copier store={store} sources={copy} start={copy.length === 0 && drive?.online ? drive.root_path : undefined} onClose={() => setCopy(null)} /></Safe>}
      {space && <Safe onClose={() => setSpace(false)}><Sheet title="What fills the vaults" onClose={() => setSpace(false)}><Space store={store} onTrash={(id) => { setSpace(false); store.details(id); }} onDups={(id) => { setSpace(false); openWith({ drives: [id] }, "within"); store.show({ filter: "twice", place: null }); }} onBrowse={(p) => { setSpace(false); store.show({ filter: "all", place: null, path: p || null }); }} /></Sheet></Safe>}
    </>
  );
}

const reveal = (store: Store, id: string, rel: string) => void api.revealIn(id, rel).catch((e) => store.toast(errorText(e), "error"));

/** What only this page can do with a row, on top of its menu. */
function more(store: Store, r: FolderRow, copy: (p: string[]) => void) {
  const from = sourcePath(store, r);
  return [
    ...r.holders.filter((h) => locationById(store, h.location_id)?.online).slice(0, 4).map((h) => ({ label: `Open on ${locationById(store, h.location_id)!.name}`, title: "In Explorer", onClick: () => reveal(store, h.location_id, r.path) })),
    { label: "Copy to…", disabled: !from, onClick: () => from && copy([from]) },
  ];
}

function One({ store, r, two, steps, copy }: { store: Store; r: FolderRow; two: Twice; steps: FolderSteps; copy: (p: string[]) => void }) {
  const [view, setView] = useState<FolderView | null>(null);
  const [vault, setVault] = useState<string | null>(null);
  const standard = r.is_dir ? STANDARD.find((f) => f.toLowerCase() === r.path.toLowerCase()) : undefined;
  const vaults = store.locations.filter((l) => l.kind === "vault" && !l.retired_vault);
  useEffect(() => {
    let old = false;
    api.libraryFolder(r.is_dir ? r.path : parentOf(r.path)).then((v) => { if (!old) setView(v); }).catch(() => {});
    if (standard) api.folderVaults().then((fv) => { if (!old) setVault(fv.find((f) => f.folder === standard)?.location_id ?? ""); }).catch(() => {});
    return () => { old = true; };
  }, [r.path, r.is_dir, standard]);
  const file = r.is_dir ? null : view?.children.find((n) => !n.is_dir && n.path.toLowerCase() === r.path.toLowerCase());
  const next = steps.next(r, two);
  const goes = r.goes_to.map((h) => locationById(store, h.location_id)).filter((l) => l && !r.holders.some((h) => h.location_id === l.id));
  const from = sourcePath(store, r);
  const canStay = mayStay(store, r);
  const assign = (id: string) => void steps.step(async () => {
    await api.setFolderVault(standard!, id || null);
    setVault(id);
    return id ? `New files in ${standard} go to ${locationById(store, id)?.name ?? "that vault"}.` : `The app chooses the vault for ${standard} by free space.`;
  });
  return (
    <>
      <h2>{r.name}</h2>
      <p>{r.is_dir ? `${nFiles(r.files)}, ` : ""}{formatBytes(r.bytes)}{file && `, ${formatMtime(file.mtime).split(",")[0]}`}</p>
      <States row={r} twice={two} />
      {next && <button className="v-btn go" disabled={steps.busy} title={next.title} onClick={next.run}>{next.label}{next.label === "Back up" ? (r.goes_to.length === 1 ? ` to ${locationById(store, r.goes_to[0].location_id)?.name ?? "a vault"}` : ` ${formatCount(r.ready)}`) : next.label === "Clean up" ? ` ${formatBytes(two.bytes)}…` : ""}</button>}
      {next?.label !== "Clean up" && two.files > 0 && <button className="v-btn" onClick={() => steps.cleanUp(r.path, two)}>Clean up {formatBytes(two.bytes)}…</button>}
      {r.going > 0 && <button className="v-btn" title="See what waits, or take it off" onClick={() => store.show({ filter: "wait", place: null })}>See what waits</button>}
      <h4>Copies</h4>
      {r.holders.map((h) => {
        const l = locationById(store, h.location_id);
        return (
          <div key={h.location_id} className="v-copy" title={`${nFiles(h.files)}, ${formatBytes(h.bytes)}`}>
            <Icon n={kindIcon(l?.kind)} /><span className="ellipsis">{l?.name ?? "Removed drive"}</span>
            <span className="st">{h.files < r.files ? `${formatCount(h.files)} of ${formatCount(r.files)}` : ""}{l && !l.online ? " away" : ""}</span>
            {l?.online && <button className="v-plain" title={`Open on ${l.name}`} aria-label={`Open on ${l.name}`} onClick={() => reveal(store, l.id, r.path)}><Icon n="open" size={16} /></button>}
          </div>
        );
      })}
      {goes.map((l) => <div key={l!.id} className="v-copy muted" title="New files go there"><Icon n={kindIcon(l!.kind)} /><span className="ellipsis">{l!.name}</span><span className="st">{r.going > 0 ? "waiting" : "next"}</span></div>)}
      {standard && vaults.length > 1 && vault !== null && (
        <>
          <h4 title="Files that are on another vault already are not moved">New files go to</h4>
          <select value={vault} disabled={steps.busy} onChange={(e) => assign(e.target.value)}>
            <option value="">The vault with the most room</option>
            {vaults.map((v) => <option key={v.id} value={v.id}>{v.name}</option>)}
          </select>
        </>
      )}
      {r.is_dir && view && view.families.length > 1 && <div className="v-key" style={{ marginTop: 14 }}>{view.families.slice(0, 5).map((f) => <span key={f.family} title={nFiles(f.files)}>{FAMILY_LABEL[f.family]} {formatBytes(f.bytes)}</span>)}</div>}
      {file && <div className="v-key" style={{ marginTop: 14 }}><span title="A checksum lets a later check find damage">{file.hashed > 0 ? "Checksum on record" : "No checksum yet"}</span></div>}
      <div className="v-acts">
        <button disabled={!from} title={from ? undefined : "No copy of it is on a drive the app knows"} onClick={() => from && copy([from])}><Icon n="files" />Copy to…</button>
        {(canStay || r.kept_here) && <button disabled={steps.busy} title={r.kept_here ? "It counts as not backed up again" : "Never back it up. Copies already on a vault stay there"} onClick={() => steps.keepHere(r.path, !r.kept_here)}><Icon n="skip" />{r.kept_here ? "Back it up again" : "Leave out of backup"}</button>}
        <button title={`What the app did in ${r.path}`} onClick={() => { historyOf.set(r.path); store.go("changes"); }}><Icon n="log" />History</button>
      </div>
    </>
  );
}

function Many({ store, rows, steps, done }: { store: Store; rows: FolderRow[]; steps: FolderSteps; done: () => void }) {
  const ready = rows.reduce((n, r) => n + r.ready, 0);
  const dirs = rows.filter((r) => mayStay(store, r) && !r.kept_here);
  const names = dirs.length === 1 ? dirs[0].name : `${dirs.length} folders`;
  const backUp = () => void steps.step(async () => {
    const all = { files: 0, bytes: 0, started: [] as string[], missing: [] as string[] };
    for (const r of rows.filter((x) => x.ready > 0)) {
      const c = await api.folderBackUp(r.path);
      all.files += c.files; all.bytes += c.bytes;
      all.started = [...new Set([...all.started, ...c.started])];
      all.missing = [...new Set([...all.missing, ...c.missing])];
    }
    done();
    return told(all, "Backing up");
  });
  const leave = async () => {
    if (!(await confirm(`Never back up ${names}?\n\n${dirs.map((r) => r.path).slice(0, 12).join("\n")}${dirs.length > 12 ? "\n…" : ""}\n\nCopies already on a vault stay there. What waits to be copied from them is taken off.`, { title: "Leave out of backup", kind: "warning", okLabel: "Leave out", cancelLabel: "Cancel" }))) return;
    void steps.step(async () => {
      for (const r of dirs) await api.folderKeepHere(r.path, true);
      done();
      return `Not backed up any more: ${names}.`;
    });
  };
  return (
    <>
      <h2>{formatCount(rows.length)} ticked</h2>
      <p>{nFiles(rows.reduce((n, r) => n + r.files, 0))}, {formatBytes(rows.reduce((n, r) => n + r.bytes, 0))}</p>
      <button className="v-btn go" disabled={steps.busy || ready === 0} title={ready === 0 ? "Nothing new in them to copy" : undefined} onClick={backUp}>{ready > 0 ? `Back up ${nFiles(ready)}` : "Nothing to back up"}</button>
      <div className="v-acts">
        {dirs.length > 0 && <button disabled={steps.busy} title={`Never back up:\n${dirs.map((r) => r.path).join("\n")}`} onClick={() => void leave()}><Icon n="skip" />Leave {names} out</button>}
        <button onClick={done}><Icon n="ok" />Clear the ticks</button>
      </div>
    </>
  );
}

function Drive({ store, id, news, steps, copy }: { store: Store; id: string; news: NewsRow[]; steps: FolderSteps; copy: (p: string[]) => void }) {
  const l = locationById(store, id)!;
  const live = store.scans[id];
  const running = !!live && !live.done;
  const h = store.health[id];
  const used = usedShare(l);
  const ready = news.filter((r) => r.what === "new" || r.what === "changed").reduce((n, r) => n + r.ready, 0);
  const waits = store.plan?.targets.find((t) => t.location_id === id);
  const scan = (deep: boolean, verify = false) => void api.startScan(id, deep, verify).catch((e) => store.toast(errorText(e), "error"));
  const kind = { vault: "Vault", staging: "Staging drive", device: "Device", cloud: "Cloud folder", ignored: "", computer: "" }[l.kind];
  return (
    <>
      <h2>{l.name}</h2>
      <p>{kind}{l.online ? "" : `, away. Seen ${timeAgo(l.last_seen)}`}</p>
      {used !== null && <><ShareBar height={10} parts={[{ n: used, color: "accent", label: "" }, { n: 100 - used, color: "line", label: "" }]} /><div className="v-axis"><span>{formatBytes(l.free_bytes)} free</span><span>{formatBytes(l.total_bytes)}</span></div></>}
      {h && l.online && (h.light === "red" || h.light === "amber") && <div className="callout warn" style={{ marginTop: 10 }}><HealthLight health={h} online /> {h.reasons[0] ?? "This drive needs a look"}</div>}
      {running && <div style={{ marginTop: 12 }}><WorkBar w={scanWork(store, id, live)} compact /><button className="link-btn small" onClick={() => void api.cancelOp(`scan:${id}`).catch((e) => store.toast(errorText(e), "error"))}>Stop the scan</button></div>}
      {ready > 0 && <button className="v-btn go" disabled={steps.busy} onClick={() => void steps.step(async () => told(await api.folderBackUp("", id, "all"), "Backing up"))}>Back up {nFiles(ready)}</button>}
      {waits && waits.approved + waits.scheduled > 0 && <button className={`v-btn ${ready === 0 && l.online ? "go" : ""}`} onClick={() => store.show({ filter: "wait", place: null })}>{l.online ? `See the ${formatCount(waits.approved + waits.scheduled)} that wait` : `${formatCount(waits.approved + waits.scheduled)} wait for it`}</button>}
      {l.online ? canEject(l) && <button className="v-btn" title="Make it safe to unplug" disabled={store.opStates.some((o) => o.key === `disconnect:${id}`)} onClick={() => void askDisconnect(store, l)}><Icon n="eject" />Eject</button>
        : <button className="v-btn" disabled><Icon n="plug" />Plug it in</button>}
      <div className="v-acts">
        <button disabled={!l.online || running} title={`${l.last_scan ? `Last ${timeAgo(l.last_scan)}` : "Never scanned"}. F5`} onClick={() => scan(false)}><Icon n="find" />Scan again</button>
        <button disabled={!l.online || running} title={`Reads every file back and compares it with its checksum. Slow${h?.last_verify ? `. Last ${timeAgo(h.last_verify)}` : ""}`} onClick={() => scan(true, true)}><Icon n="shield" />Check for damage</button>
        <button disabled={!l.online} title="Copy, move, rename or make folders on it" onClick={() => copy([])}><Icon n="files" />Browse and copy…</button>
        <button title="Name, role, trash, health, history, format" onClick={() => store.details(id)}><Icon n="gear" />Details and tools…</button>
      </div>
    </>
  );
}

function All({ store, sum, steps, copy, space }: { store: Store; sum: FolderRow | undefined; steps: FolderSteps; copy: () => void; space: () => void }) {
  return (
    <>
      <h2>{sum ? nFiles(sum.files) : "…"}</h2>
      <p>{sum ? `${formatBytes(sum.bytes)}. Pick a folder to see its copies.` : ""}</p>
      {sum && <ShareBar height={10} parts={parts(sum)} title={inWords(sum)} />}
      {sum && sum.ready > 0 && <button className="v-btn go" style={{ marginTop: 14 }} disabled={steps.busy} title={`${nFiles(sum.ready)}, new and changed`} onClick={() => void steps.step(async () => told(await api.folderBackUp(""), "Backing up"))}>Back up all {formatCount(sum.ready)}</button>}
      <div className="v-acts">
        <button title="Sort loose files into folders, with clear names" onClick={() => store.go("tidy")}><Icon n="tidy" />Tidy…</button>
        <button title="What fills each vault, and what would free room" onClick={space}><Icon n="space" />Space…</button>
        <button title="Two folders side by side, on any drive" onClick={copy}><Icon n="files" />Browse and copy…</button>
      </div>
    </>
  );
}
