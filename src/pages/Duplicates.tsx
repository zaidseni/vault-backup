import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent, type ReactNode } from "react";
import { api, errorText, type DedupOptions, type DedupScope, type DupPair, type DupPick, type DupReport, type DriveRoom, type DupSample, type KeepRule, type Location, type VersionPair } from "../api";
import { formatBytes, formatCount, formatMtime } from "../format";
import { locationById, type Store } from "../store";
import { Empty, Help } from "../components/ui";
import { scanWork, workLine } from "../components/Work";
import FindBar, { activeCount, NO_FILTERS, searchFilter, type Filters } from "../components/FindBar";
import KeepSelect, { driveChoice, keptText, shortName, type Choice } from "../components/KeepOn";
import { onControl, pickRows, sortBy, Th, useContextMenu, useSort } from "../components/desk";

/* Find → Duplicates: one short line per pair of folders. A click brings the
   whole paths and the files; ticks (rows, or files inside them) say what the
   bar on top acts on. An erase asked for here only becomes a pending change
   under Back up, and never covers a file the filters hide. */

type View = DedupScope | "versions";
interface Prefs { scope: View; filters: Filters }
const PREFS_KEY = "vb-dedup";
const ROWS = 1000;
const FILES = 200;

function loadPrefs(): Prefs {
  try {
    const p = JSON.parse(localStorage.getItem(PREFS_KEY) ?? "{}");
    const old = Number(p.minSize) > 0 ? { minBytes: Number(p.minSize) } : {}; // before 1.0.8 only a smallest size
    return { scope: p.scope === "vaults" || p.scope === "versions" ? p.scope : "within", filters: { ...NO_FILTERS, ...old, ...p.filters } };
  } catch {
    return { scope: "within", filters: NO_FILTERS };
  }
}
function savePrefs(p: Prefs) {
  localStorage.setItem(PREFS_KEY, JSON.stringify(p));
}
/** What the page shows when it is opened next, from another tab of Find. */
export function openWith(filters: Partial<Filters>, scope?: DedupScope) {
  savePrefs({ scope: scope ?? loadPrefs().scope, filters: { ...NO_FILTERS, ...filters } });
}

const leaf = (p: string) => p.slice(p.lastIndexOf("/") + 1);
const oneFolder = (p: DupPair) => p.keep_location_id === p.other_location_id && p.keep_folder.toLowerCase() === p.other_folder.toLowerCase();
const count = (p: DupPair) => p.files || p.rejected;
const openFiles = (p: DupPair) => p.files - p.proposed;
const plural = (n: number, one: string, many: string) => `${formatCount(n)} ${n === 1 ? one : many}`;

const day = (t: number) => formatMtime(t).split(",")[0];

/** A name cut in the middle when there is no room: its end tells copies apart. */
function Cut({ text }: { text: string }) {
  return text.length > 24 ? <span className="dup-cut"><span>{text.slice(0, -14)}</span><span>{text.slice(-14)}</span></span> : <>{text}</>;
}

/** Ticked: a whole row (null), or some of its files with their sizes. */
type Picked = Map<string, Map<string, number> | null>;

export default function Duplicates({ store }: { store: Store }) {
  const [prefs, setPrefsState] = useState<Prefs>(loadPrefs);
  const [query, setQuery] = useState("");
  const [words, setWords] = useState("");
  const [report, setReport] = useState<DupReport | null>(null);
  const [versions, setVersions] = useState<VersionPair[] | null>(null);
  const [rule, setRule] = useState<KeepRule | null>(null);
  const [rooms, setRooms] = useState<DriveRoom[]>([]);
  const [busy, setBusy] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const [files, setFiles] = useState<{ key: string; list: DupSample[] } | null>(null);
  const [picked, setPicked] = useState<Picked>(new Map());
  const [anchor, setAnchor] = useState<string | null>(null);
  const ctx = useContextMenu();
  const sorter = useSort("dups", { col: "size", dir: -1 });
  const turn = useRef(0);
  const { scope, filters } = prefs;
  const apart = scope === "versions";
  const vaults = store.locations.filter((l) => l.kind === "vault");
  const hashing = store.scans["candidates"];
  const hashingLive = hashing && !hashing.done;
  const setPrefs = (p: Prefs) => { setPrefsState(p); savePrefs(p); };

  useEffect(() => {
    const t = setTimeout(() => setWords(query.trim()), 250);
    return () => clearTimeout(t);
  }, [query]);
  const opts: DedupOptions = useMemo(
    () => ({ scope: scope === "within" ? "within" : "vaults", words, filter: searchFilter(filters), proof: filters.proof ?? "", state: filters.state ?? "" }),
    [scope, words, filters],
  );

  const load = useCallback(async () => {
    const mine = ++turn.current;
    setBusy(true);
    try {
      const [r, v, k, d] = await Promise.all([api.dedupPairs(opts, ROWS), api.versionPairs(opts), api.keepRule(), api.driveRooms()]);
      if (mine !== turn.current) return; // the filters changed meanwhile
      setReport(r);
      setVersions(v);
      setRule(k);
      setRooms(d);
      const here = new Set(r.pairs.map((p) => p.key));
      setPicked((s) => new Map([...s].filter(([key]) => here.has(key))));
    } catch (e) {
      if (mine === turn.current) store.toast(errorText(e), "error");
    } finally {
      if (mine === turn.current) setBusy(false);
    }
  }, [opts, store]);
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [opts, hashing?.done, store.plan]);
  // Ticks belong to what the filters showed when they were made.
  useEffect(() => { setPicked(new Map()); setAnchor(null); }, [opts]);

  // The files of the open row, all of them.
  useEffect(() => {
    if (!open || apart) return;
    let gone = false;
    api.dedupFiles(opts, open).then((list) => { if (!gone) setFiles({ key: open, list }); }).catch((e) => store.toast(errorText(e), "error"));
    return () => { gone = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, opts, report]);

  const pairs = useMemo(() => {
    const list = (report?.pairs ?? []).filter((p) => p.files > 0 || filters.state === "kept");
    return sortBy(list, sorter.sort, {
      goes: (p) => (count(p) === 1 ? leaf(p.sample[0]?.other_rel ?? p.other_folder) : leaf(p.other_folder)),
      stays: (p) => leaf(p.keep_folder),
      files: count,
      size: (p) => p.bytes,
    });
  }, [report, sorter.sort, filters.state]);

  // ---- ticks
  const rows = pairs.filter((p) => picked.has(p.key));
  const filesIn = (p: DupPair) => { const f = picked.get(p.key); return f ? f.size : openFiles(p); };
  const bytesIn = (p: DupPair) => { const f = picked.get(p.key); return f ? [...f.values()].reduce((a, b) => a + b, 0) : p.bytes - p.proposed_bytes; };
  const nFiles = rows.reduce((a, p) => a + filesIn(p), 0);
  const nBytes = rows.reduce((a, p) => a + bytesIn(p), 0);
  const all = pairs.length > 0 && pairs.every((p) => picked.get(p.key) === null);
  const pickKeys = (keys: Set<string>) => setPicked((s) => new Map([...keys].map((k) => [k, s.get(k) ?? null])));
  const tick = (key: string, range: boolean) => {
    if (range && anchor) { pickKeys(pickRows({ shiftKey: true, ctrlKey: true, metaKey: false }, pairs, (p) => p.key, key, new Set(picked.keys()), anchor).selected); return; }
    const n = new Map(picked);
    if (n.get(key) === null) n.delete(key); else n.set(key, null);
    setPicked(n);
    setAnchor(key);
  };
  const tickFile = (p: DupPair, f: DupSample) => {
    const free = files?.key === p.key ? files.list.filter((x) => !x.asked) : [];
    const now = picked.get(p.key);
    const set = new Map(now ?? (now === null ? free.map((x) => [x.other_rel, x.size] as const) : []));
    if (set.has(f.other_rel)) set.delete(f.other_rel); else set.set(f.other_rel, f.size);
    const n = new Map(picked);
    if (set.size === 0) n.delete(p.key); else n.set(p.key, set.size === free.length ? null : set);
    setPicked(n);
  };
  const onRow = (e: ReactMouseEvent, key: string) => {
    if (onControl(e)) return;
    if (e.shiftKey || e.ctrlKey || e.metaKey) {
      const r = pickRows(e, pairs, (p) => p.key, key, new Set(picked.keys()), anchor);
      pickKeys(r.selected);
      setAnchor(r.anchor);
    } else setOpen(open === key ? null : key);
  };

  // ---- what the bar does
  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
      await store.refreshPlan();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
    await load();
  };
  const erase = (list: DupPair[], from: Picked) => run(async () => {
    const picks: DupPick[] = list.map((p) => { const f = from.get(p.key); return { key: p.key, files: f ? [...f.keys()] : null }; });
    const n = await api.dedupErase(opts, picks);
    setPicked(new Map());
    store.toast(n > 0 ? `${plural(n, "erase", "erases")} added to Back up. Approve there; the files go to the drive's trash.` : "Nothing new: already waiting under Back up.", n > 0 ? "success" : "info");
  });
  /** `to`: "other", "recommended" or a drive. */
  const keep = (list: DupPair[], from: Picked, to: string) => run(async () => {
    const picks: DupPick[] = list.map((p) => { const f = from.get(p.key); return { key: p.key, files: f ? [...f.keys()] : null }; });
    const name = to === "other" ? "The other side" : to === "recommended" ? "The recommended side" : rooms.find((r) => r.location_id === to)?.name ?? "The drive";
    const t = keptText(await api.dedupKeep(opts, picks, to), name, "Nothing is erased until you approve it under Back up.");
    setPicked(new Map());
    setOpen(null);
    store.toast(t.text, t.kind);
  });
  /** Bytes a vault still has to get to keep all of these. */
  const need = (list: DupPair[], from: Picked, drive: string) => list.filter((p) => p.keep_location_id !== drive && p.other_location_id !== drive)
    .reduce((a, p) => { const f = from.get(p.key); return a + (f ? [...f.values()].reduce((x, y) => x + y, 0) : p.bytes); }, 0);
  /** The choices for one row: the two sides, then the other vaults. */
  const choices = (p: DupPair): Choice[] => {
    const goes = shortName(p.other_folder, p.keep_folder), stays = shortName(p.keep_folder, p.other_folder);
    const same = p.keep_location_id === p.other_location_id;
    const side = (drive: string, s: { name: string; hint: string }) => (same ? `${s.name}${s.hint ? ` · ${s.hint}` : ""}` : `${drive} · ${s.name}`);
    const from = picked.get(p.key) ? picked : new Map([[p.key, null]]);
    const others = rooms.filter((r) => r.location_id !== p.keep_location_id && r.location_id !== p.other_location_id && r.name !== p.going_to).map((r) => driveChoice(r, need([p], from, r.location_id)));
    if (p.going_to) return [
      { value: "now", label: `${p.going_to} (copied first)` },
      ...(same ? [] : [{ value: p.keep_location_id, label: side(p.keep_name, stays) }, { value: p.other_location_id, label: side(p.other_name, goes) }]),
      { value: "recommended", label: "The recommended side" }, ...others];
    return [
      { value: "now", label: oneFolder(p) ? "the same folder" : side(p.keep_name, stays) },
      { value: "other", label: oneFolder(p) ? "the other name in it" : side(p.other_name, goes) },
      ...others,
      ...(p.chosen ? [{ value: "recommended", label: "Follow the rule again" }] : [])];
  };
  /** For many rows at once. */
  const many: Choice[] = [{ value: "recommended", label: "The recommended side" }, { value: "other", label: "The other side" }, ...rooms.map((r) => driveChoice(r, need(rows, picked, r.location_id)))];
  const saveRule = (r: KeepRule) => { setRule(r); void run(() => api.setKeepRule(r)); };
  const decide = (v: VersionPair, keep: "newer" | "a" | "b" | "both") => run(async () => {
    const n = await api.decideVersions(opts, v.key, keep);
    store.toast(keep === "both" ? "Both stay; not asked again." : n > 0 ? `${plural(n, "erase", "erases")} of the other version added to Back up. Each folder there takes its own click.` : "Same date on both: pick a drive.", n > 0 ? "success" : "info");
  });
  const reveal = (id: string, rel: string) => api.revealIn(id, rel).catch((e) => store.toast(errorText(e), "error"));
  const menu = (e: ReactMouseEvent, p: DupPair) => {
    const inSel = picked.has(p.key);
    const list = inSel ? rows : [p];
    const from: Picked = inSel ? picked : new Map([[p.key, null]]);
    if (!inSel) { setPicked(from); setAnchor(p.key); }
    const n = inSel ? nFiles : openFiles(p);
    ctx.open(e, [
      { label: `Erase ${plural(n, "extra copy", "extra copies")}`, primary: true, disabled: busy || n === 0, onClick: () => void erase(list, from) },
      { label: "Keep the other side", disabled: busy, onClick: () => void keep(list, from, "other") },
      "-",
      { label: "Open the extra copy's folder", disabled: !locationById(store, p.other_location_id)?.online, onClick: () => void reveal(p.other_location_id, p.other_folder) },
      { label: "Open the kept folder", disabled: !locationById(store, p.keep_location_id)?.online, onClick: () => void reveal(p.keep_location_id, p.keep_folder) },
      "-",
      { label: "Select all shown", onClick: () => setPicked(new Map(pairs.map((x) => [x.key, null]))) },
    ]);
  };

  const drives = new Set(pairs.map((p) => p.other_location_id)).size > 1; // else its name on every row says nothing
  const filtering = activeCount(filters) > 0 || words !== "";
  const nVersions = versions?.reduce((n, v) => n + v.files, 0) ?? 0;

  return (
    <div className="find">
      {ctx.menu}
      <div className="dup-top">
        <div className="segmented">
          <button className={scope === "within" ? "active" : ""} onClick={() => setPrefs({ ...prefs, scope: "within" })} title="The same content twice inside one vault: wasted space">Inside one vault</button>
          <button className={scope === "vaults" ? "active" : ""} onClick={() => setPrefs({ ...prefs, scope: "vaults" })} title="The same content on two vaults: a leftover of an old copy">On two vaults</button>
          <button className={apart ? "active" : ""} onClick={() => setPrefs({ scope: "versions", filters: { ...filters, proof: null, state: null } })} title="The same name and folder on two vaults, but not the same file. Never erased as duplicates">Different versions{nVersions > 0 ? ` (${formatCount(nVersions)})` : ""}</button>
        </div>
        <FindBar query={query} setQuery={setQuery} filters={filters} setFilters={(f) => setPrefs({ ...prefs, filters: f })} drives={vaults} total={0} dups={{ types: apart ? [] : report?.types ?? [], versions: apart }} />
      </div>

      <div className={`rv-bar ${rows.length > 0 && !apart ? "on" : ""}`}>
        {apart ? (
          <span className="small muted">{versions ? `${plural(nVersions, "file", "files")} in ${plural(versions.length, "folder", "folders")}` : ""}</span>
        ) : rows.length > 0 ? (
          <>
            <span className="small">{nFiles > 0 ? `${plural(nFiles, "extra copy", "extra copies")} · ${formatBytes(nBytes)}` : "Already in Back up"}</span>
            <span className="rv-bulk">
              <button className="btn btn-sm btn-primary" disabled={busy || nFiles === 0} title="Adds the erases to Back up, where you approve them. The files go to the drive's trash" onClick={() => void erase(rows, picked)}>Erase {formatCount(nFiles)}</button>
              <KeepSelect value="" placeholder="Keep on…" choices={many} disabled={busy} title="Where the ticked files are kept. Nothing is erased here" onPick={(v) => void keep(rows, picked, v)} />
              <button className="btn btn-sm btn-ghost" onClick={() => setPicked(new Map())}>Clear</button>
            </span>
          </>
        ) : (
          <>
            <span className="row small muted">
              {report && <span title={report.truncated ? `The ${formatCount(ROWS)} largest rows are listed` : "Keeping one copy of each"}>{plural(report.total_files, "extra copy", "extra copies")} · {formatBytes(report.total_wasted)}{report.truncated ? " · largest shown" : ""}</span>}
              {hashingLive ? (
                <span className="accent">{workLine(scanWork(store, "candidates", hashing))} <button className="link-btn" onClick={() => void api.cancelOp("hash-candidates")}>Stop</button></span>
              ) : report && report.likely_here > 0 ? (
                <button className="link-btn" title={`${formatCount(report.likely)} files only look the same so far. Reads ${formatCount(report.likely_here)} of them in full (${formatBytes(report.likely_here_bytes)}). Stop and go on any time.`} onClick={() => api.startHashCandidates().catch((e) => store.toast(errorText(e), "error"))}>Confirm {formatCount(report.likely_here)} likely</button>
              ) : null}
            </span>
            {rule && <KeepRuleButton rule={rule} vaults={vaults} busy={busy} save={saveRule} />}
          </>
        )}
        {(apart || rows.length === 0) && <Explain rule={rule} />}
      </div>

      {busy && !report ? (
        <div className="muted">Loading…</div>
      ) : apart ? (
        versions?.length ? <Versions list={versions} open={open} setOpen={setOpen} busy={busy} decide={(v, k) => void decide(v, k)} />
          : filtering ? <Empty title="Nothing matches">Clear a filter to see more.</Empty>
          : <Empty title="No different versions">Every file that shares its name and folder on two vaults is the same file.</Empty>
      ) : report && pairs.length === 0 ? (
        filtering ? <Empty title="Nothing matches">Clear a filter to see more.</Empty>
          : <Empty title="No duplicates found">{scope === "within" ? "No vault holds the same content twice." : "No file sits on two vaults."}</Empty>
      ) : (
        <table className="table compact dup-table">
          <thead>
            <tr>
              <th className="sel-col"><input type="checkbox" checked={all} ref={(el) => { if (el) el.indeterminate = !all && rows.length > 0; }} title="Select everything shown" onChange={() => setPicked(all ? new Map() : new Map(pairs.map((p) => [p.key, null])))} /></th>
              <Th col="goes" s={sorter} title="The extra copy, which an erase would take">Extra copy</Th>
              <Th col="stays" s={sorter} title="The copy that stays; pick another one, or another drive">Keep on</Th>
              <th />
              <Th col="files" s={sorter} className="right">Files</Th>
              <Th col="size" s={sorter} className="right">Size</Th>
            </tr>
          </thead>
          <tbody>
            {pairs.map((p) => {
              const on = picked.get(p.key);
              const isOpen = open === p.key;
              return (
                <Fragment key={p.key}>
                  <PairRow p={p} open={isOpen} on={on} drives={drives} onClick={(e) => onRow(e, p.key)} onMenu={(e) => menu(e, p)} tick={(range) => tick(p.key, range)} keeper={<KeepSelect value="now" placeholder="" choices={choices(p)} disabled={busy || p.files === 0} title={`${p.going_to ? `${p.going_to}: copied there and read back first` : `${p.keep_name}: ${p.keep_folder || "(root)"}`}${p.chosen ? "\nYour choice" : ""}`} onPick={(v) => { const f: Picked = picked.get(p.key) ? picked : new Map([[p.key, null]]); void keep([p], f, v); }} />} />
                  {isOpen && (
                    <tr className="dup-more">
                      <td colSpan={6}>
                        <Details p={p} store={store} busy={busy} files={files?.key === p.key ? files.list : null} on={on} tickFile={(f) => tickFile(p, f)} reveal={reveal} swap={() => void keep([p], new Map([[p.key, null]]), "other")} unchoose={() => void keep([p], new Map([[p.key, null]]), "recommended")} />
                      </td>
                    </tr>
                  )}
                </Fragment>
              );
            })}
          </tbody>
        </table>
      )}
    </div>
  );
}

function PairRow({ p, open, on, drives, onClick, onMenu, tick, keeper }: { p: DupPair; open: boolean; on: Map<string, number> | null | undefined; drives: boolean; onClick: (e: ReactMouseEvent) => void; onMenu: (e: ReactMouseEvent) => void; tick: (range: boolean) => void; keeper: ReactNode }) {
  const goes = shortName(p.other_folder, p.keep_folder);
  const same = p.keep_location_id === p.other_location_id;
  const file = count(p) === 1 && p.sample[0] ? leaf(p.sample[0].other_rel) : null;
  const status = p.files === 0 ? "kept by you" : p.proposed >= p.files ? "in Back up" : p.proposed > 0 ? `${formatCount(p.proposed)} in Back up` : p.likely > 0 ? "likely" : "";
  const why = p.files === 0 ? "You refused the erase earlier; left alone" : p.proposed > 0 ? "An erase waits there for your approval" : p.likely > 0 ? `${p.likely < p.files ? `${formatCount(p.likely)} of them: same` : "Same"} size, start and end. Read in full before anything is erased` : undefined;
  return (
    <tr className={`dup-row ${on !== undefined ? "sel" : ""}`} aria-expanded={open} onClick={onClick} onContextMenu={onMenu}>
      <td className="sel-col"><input type="checkbox" aria-label="Select" checked={on === null} ref={(el) => { if (el) el.indeterminate = !!on; }} onChange={(e) => tick((e.nativeEvent as MouseEvent).shiftKey)} /></td>
      <td title={`${p.other_name}: ${file ? p.sample[0].other_rel : p.other_folder || "(root)"}`}>
        <span className="dup-cell"><span className={`chev ${open ? "open" : ""}`}>▶</span><b><Cut text={file ?? goes.name} /></b><span className="muted">{[file ? goes.name : same ? goes.hint : "", !same || drives ? p.other_name : ""].filter(Boolean).join(" · ")}</span></span>
      </td>
      <td>{keeper}</td>
      <td className="small muted nowrap" title={why}>{status}</td>
      <td className="right nowrap small muted">{formatCount(count(p))}</td>
      <td className="right nowrap">{p.bytes > 0 ? formatBytes(p.bytes) : ""}</td>
    </tr>
  );
}

/** The whole paths, what can be done with them, and the files. */
function Details({ p, store, busy, files, on, tickFile, reveal, swap, unchoose }: { p: DupPair; store: Store; busy: boolean; files: DupSample[] | null; on: Map<string, number> | null | undefined; tickFile: (f: DupSample) => void; reveal: (id: string, rel: string) => void; swap: () => void; unchoose: () => void }) {
  const [shown, setShown] = useState(FILES);
  const [full, setFull] = useState<string | null>(null);
  const list = files ?? p.sample;
  const single = count(p) === 1 && p.sample[0] ? p.sample[0] : null;
  const online = (id: string) => !!locationById(store, id)?.online;
  const openBtn = (id: string, name: string, rel: string) => <button className="btn btn-sm btn-ghost" disabled={!online(id)} title={online(id) ? "Show it in Explorer" : `${name} is not connected`} onClick={() => reveal(id, rel)}>Open</button>;
  return (
    <>
      <div className="dup-paths">
        <span className="muted">Extra</span>
        <span className="dup-path"><b>{p.other_name}</b> › {single ? single.other_rel : p.other_folder || "(root)"}{single && <span className="muted small"> · {formatMtime(single.other_mtime)}</span>}</span>
        <span className="dup-acts">
          {!p.going_to && p.files > 0 && <button className="btn btn-sm btn-ghost" disabled={busy} title="Keep this one and let the other go" onClick={swap}>Keep this</button>}
          {openBtn(p.other_location_id, p.other_name, single ? single.other_rel : p.other_folder)}
        </span>
        <span className="muted">{p.going_to ? "Too" : "Kept"}</span>
        <span className="dup-path"><b>{p.keep_name}</b> › {single ? single.keep_rel : p.keep_folder || "(root)"}{single && <span className="muted small"> · {formatMtime(single.keep_mtime)}</span>}</span>
        <span className="dup-acts">
          {p.chosen && <button className="btn btn-sm btn-ghost" disabled={busy} title="You chose this side. Click to follow the rule again" onClick={unchoose}>Your choice ✕</button>}
          {openBtn(p.keep_location_id, p.keep_name, single ? single.keep_rel : p.keep_folder)}
        </span>
      </div>
      {p.files > 0 && p.rejected > 0 && <div className="small muted">{formatCount(p.rejected)} more kept by you.</div>}
      {!single && (
        <table className="dup-files">
          <tbody>
            {list.slice(0, shown).map((f) => (
              <Fragment key={f.other_rel}>
                <tr className="dup-file" title={full === f.other_rel ? undefined : f.other_rel} onClick={(e) => { if (!onControl(e)) setFull(full === f.other_rel ? null : f.other_rel); }}>
                  <td><input type="checkbox" aria-label="Select file" disabled={!files || f.asked || p.files === 0} checked={!f.asked && p.files > 0 && (on === null || !!on?.has(f.other_rel))} onChange={() => tickFile(f)} /></td>
                  <td className="ellipsis"><Cut text={leaf(f.other_rel)} /></td>
                  <td className="small muted nowrap">{f.asked ? "in Back up" : f.proof === "likely" ? "likely" : ""}</td>
                  <td className="small muted nowrap" title={formatMtime(f.other_mtime)}>{day(f.other_mtime)}</td>
                  <td className="right nowrap">{formatBytes(f.size)}</td>
                </tr>
                {full === f.other_rel && (
                  <tr><td /><td colSpan={4}>
                    <div className="dup-paths">
                      <span className="muted">Extra</span><span className="dup-path"><b>{p.other_name}</b> › {f.other_rel}<span className="muted small"> · {formatMtime(f.other_mtime)}</span></span>{openBtn(p.other_location_id, p.other_name, f.other_rel)}
                      <span className="muted">Kept</span><span className="dup-path"><b>{p.keep_name}</b> › {f.keep_rel}<span className="muted small"> · {formatMtime(f.keep_mtime)}</span></span>{openBtn(p.keep_location_id, p.keep_name, f.keep_rel)}
                    </div>
                  </td></tr>
                )}
              </Fragment>
            ))}
          </tbody>
        </table>
      )}
      {!single && list.length > shown && <button className="link-btn small" onClick={() => setShown(shown + 1000)}>{formatCount(list.length - shown)} more files</button>}
    </>
  );
}

/** Which copy stays, behind one button. */
function KeepRuleButton({ rule, vaults, busy, save }: { rule: KeepRule; vaults: Location[]; busy: boolean; save: (r: KeepRule) => void }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const down = (e: MouseEvent) => { if (!ref.current?.contains(e.target as Node)) setOpen(false); };
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") { e.stopPropagation(); setOpen(false); } };
    document.addEventListener("mousedown", down);
    document.addEventListener("keydown", key, true);
    return () => { document.removeEventListener("mousedown", down); document.removeEventListener("keydown", key, true); };
  }, [open]);
  const order = [...rule.order.flatMap((id) => vaults.filter((v) => v.id === id)), ...vaults.filter((v) => !rule.order.includes(v.id))];
  return (
    <span ref={ref} style={{ position: "relative", marginLeft: "auto" }}>
      <button className="btn btn-sm btn-ghost" aria-expanded={open} title="Which copy stays when you have not chosen for the two folders" onClick={() => setOpen(!open)}>Which copy stays ▾</button>
      {open && (
        <div className="keep-pop" role="dialog" aria-label="Which copy stays">
          {vaults.length > 1 && (
            <div className="row">
              <span className="muted" title="A folder assigned to a vault stays on that one">Keep on</span>
              {order.map((v) => {
                const at = rule.order.indexOf(v.id);
                return <button key={v.id} className={`chip ${at >= 0 ? "chip-active" : ""}`} disabled={busy} title={at === 0 ? "Comes first. Click to take it off" : "Click to put it first"} onClick={() => save({ ...rule, order: at === 0 ? rule.order.slice(1) : [v.id, ...rule.order.filter((x) => x !== v.id)] })}>{at >= 0 ? `${at + 1}. ` : ""}{v.name}</button>;
              })}
            </div>
          )}
          <label className="row"><span className="muted">{vaults.length > 1 ? "If tied, keep" : "Keep"}</span>
            <select value={rule.newest ? "newest" : "oldest"} disabled={busy} onChange={(e) => save({ ...rule, newest: e.target.value === "newest" })}>
              <option value="oldest">the oldest</option>
              <option value="newest">the newest</option>
            </select>
          </label>
        </div>
      )}
    </span>
  );
}

function Explain({ rule }: { rule: KeepRule | null }) {
  return (
    <Help wide>
      <b>Click</b> a row for the whole paths and its files. <b>Tick</b> rows or single files, or Ctrl+click and Shift+click, then use the bar. Only what the filters show is erased.
      <br /><br />
      <b>Nothing is erased here.</b> Each request waits under Back up for your approval; both copies must then match byte for byte, with both drives connected, and the file goes to the drive's trash. <b>Likely</b>: size, start and end match, the rest is not read yet. <b>Different versions</b> share a name but not their content; you decide per folder. Devices and the staging drive are left out.
      <br /><br />
      <b>Which copy stays:</b> what you pick under <b>Keep on</b>. Until then the app recommends: the folder's assigned vault, your order of drives, a copy outside Unprocessed, the fuller folder, the fuller vault that still has 15% free, the shortest path, and the {rule?.newest ? "newest" : "oldest"}. Back up follows the same rule.
      <br /><br />
      <b>A drive without a copy</b> gets one first. It is read back, and only then do the old copies go to their drive's trash.
    </Help>
  );
}

/** Same name and folder, not the same file: the owner decides, folder by folder. */
function Versions({ list, open, setOpen, busy, decide }: { list: VersionPair[]; open: string | null; setOpen: (k: string | null) => void; busy: boolean; decide: (v: VersionPair, keep: "newer" | "a" | "b" | "both") => void }) {
  const cell = (size: number, mtime: number, other: number) => <td className={`nowrap small ${mtime > other ? "" : "muted"}`} title={mtime > other ? "The newer one" : undefined}>{mtime > other ? <b>{formatMtime(mtime)}</b> : formatMtime(mtime)} · {formatBytes(size)}</td>;
  return (
    <table className="table compact dup-table versions">
      <thead><tr><th>Folder</th><th>Newer</th><th className="right">Files</th><th>Keep</th></tr></thead>
      <tbody>
        {list.map((v) => {
          const newer = v.a_newer > 0 && v.b_newer > 0 ? "mixed" : v.a_newer + v.b_newer === 0 ? "same date" : v.a_newer > 0 ? v.a_name : v.b_name;
          const isOpen = open === v.key;
          return (
            <Fragment key={v.key}>
              <tr className="dup-row" aria-expanded={isOpen} onClick={(e) => { if (!onControl(e)) setOpen(isOpen ? null : v.key); }}>
                <td title={v.folder || "(root)"}><span className="dup-cell"><span className={`chev ${isOpen ? "open" : ""}`}>▶</span><b>{leaf(v.folder) || "(root)"}</b>{v.asked > 0 && <span className="muted">{v.asked >= v.files ? "in Back up" : `${formatCount(v.asked)} in Back up`}</span>}</span></td>
                <td className="small muted ellipsis" title={newer === "mixed" ? "Some are newer on one drive, some on the other" : undefined}>{newer}</td>
                <td className="right small muted">{formatCount(v.files)}</td>
                <td>
                  <select value="" disabled={busy} title="The others become erases under Back up; nothing is erased here" onChange={(e) => decide(v, e.target.value as "newer" | "a" | "b" | "both")}>
                    <option value="" disabled>Choose…</option>
                    {v.a_newer + v.b_newer > 0 && <option value="newer">the newer ones</option>}
                    <option value="a">those on {v.a_name}</option>
                    <option value="b">those on {v.b_name}</option>
                    <option value="both">both</option>
                  </select>
                </td>
              </tr>
              {isOpen && (
                <tr className="dup-more">
                  <td colSpan={4}>
                    <div className="dup-path"><b>{v.a_name}</b> and <b>{v.b_name}</b> › {v.folder || "(root)"}</div>
                    <table className="dup-files dup-vfiles">
                      <thead><tr><th>File</th><th>{v.a_name}</th><th>{v.b_name}</th></tr></thead>
                      <tbody>
                        {v.sample.map((f) => <tr key={f.rel}><td className="ellipsis" title={f.rel}>{leaf(f.rel)}</td>{cell(f.a_size, f.a_mtime, f.b_mtime)}{cell(f.b_size, f.b_mtime, f.a_mtime)}</tr>)}
                        {v.files > v.sample.length && <tr><td colSpan={3} className="small muted">and {formatCount(v.files - v.sample.length)} more</td></tr>}
                      </tbody>
                    </table>
                  </td>
                </tr>
              )}
            </Fragment>
          );
        })}
      </tbody>
    </table>
  );
}
