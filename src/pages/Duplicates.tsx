import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type DedupOptions, type DedupScope, type DriveRoom, type DupPair, type DupPick, type DupReport, type DupSample, type KeepRule, type LeftFolder, type Location, type VersionPair } from "../api";
import { formatBytes, formatCount, formatMtime } from "../format";
import { historyOf, locationById, type Store } from "../store";
import { Empty, Help } from "../components/ui";
import { copyWork, scanWork, WorkBar, workLine } from "../components/Work";
import FindBar, { activeCount, NO_FILTERS, searchFilter, STANDARD, type Filters } from "../components/FindBar";
import { driveChoice, keptText } from "../components/KeepOn";
import { onControl, useContextMenu, type MenuItem } from "../components/desk";
import { askEmpty } from "../components/trash";

/* Find → Duplicates: a card for each two folders that hold the same files,
   with what stays and what goes. "Clean up" does it on the spot: both copies
   are read in full, and the one that goes lands in the drive's trash.
   Everything else is behind "More options". */

type View = DedupScope | "versions";
interface Prefs { scope: View; filters: Filters }
const PREFS_KEY = "vb-dedup";
const ROWS = 1000;
const CARDS = 30;
const FILES = 200;
/** Cards below this size are drawn together in one line, from so many on. */
const SMALL = 10_000_000;
const SMALL_FROM = 5;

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
const plural = (n: number, one: string, many: string) => `${formatCount(n)} ${n === 1 ? one : many}`;
const nFiles = (n: number) => plural(n, "file", "files");
const day = (t: number) => formatMtime(t).split(",")[0];
const low = (s: string) => s.toLowerCase();
const sameDrive = (p: DupPair) => p.keep_location_id === p.other_location_id;
const oneFolder = (p: DupPair) => sameDrive(p) && low(p.keep_folder) === low(p.other_folder);
const count = (p: DupPair) => p.files || p.rejected;
const within = (folder: string, top: string) => low(folder) === low(top) || low(folder).startsWith(`${low(top)}/`);

interface Top { location_id: string; folder: string; rows: number; files: number }
/** Folders above a row that set its two sides apart ("Second copies"), with what else lies in them. */
function tops(p: DupPair, pairs: DupPair[]): Top[] {
  const x = p.keep_folder.split("/"), y = p.other_folder.split("/");
  let i = 0;
  while (i < x.length && i < y.length && low(x[i]) === low(y[i])) i++;
  const out: Top[] = [];
  for (const [location_id, path] of [[p.other_location_id, y], [p.keep_location_id, x]] as const) {
    if (i >= path.length || !path[i] || (i === 0 && STANDARD.some((s) => low(s) === low(path[0])))) continue;
    const folder = path.slice(0, i + 1).join("/");
    const all = pairs.filter((q) => q.key !== p.key && ((q.keep_location_id === location_id && within(q.keep_folder, folder)) || (q.other_location_id === location_id && within(q.other_folder, folder))));
    if (all.length > 0) out.push({ location_id, folder, rows: all.length, files: all.reduce((n, q) => n + q.files, 0) });
  }
  return out.sort((a, b) => b.files - a.files);
}

const NONE: Set<string> = new Set();

/** Drives a clean up from this page runs on, and the last session before it.
    Kept while another page is open. */
const cleaning = new Map<string, number>();

/** What was just done, above the cards, with a way back. */
interface Said { text: string; undo?: () => void; more?: { label: string; title: string; run: () => void } }

export default function Duplicates({ store }: { store: Store }) {
  const [prefs, setPrefsState] = useState<Prefs>(loadPrefs);
  const [query, setQuery] = useState("");
  const [words, setWords] = useState("");
  const [report, setReport] = useState<DupReport | null>(null);
  const [versions, setVersions] = useState<VersionPair[] | null>(null);
  const [rule, setRule] = useState<KeepRule | null>(null);
  const [rooms, setRooms] = useState<DriveRoom[]>([]);
  const [left, setLeft] = useState<LeftFolder[]>([]);
  const [trash, setTrash] = useState<Record<string, { files: number; bytes: number }>>({});
  const [more, setMore] = useState(() => activeCount(loadPrefs().filters) > 0);
  const [busy, setBusy] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const [files, setFiles] = useState<{ key: string; list: DupSample[] } | null>(null);
  /** Per card, the files that were unticked, and all it had then: they stay
      out of every clean up, with the card closed too. */
  const [offs, setOffs] = useState<Record<string, { off: Set<string>; list: DupSample[] }>>({});
  const [shown, setShown] = useState(CARDS);
  const [small, setSmall] = useState(false);
  const [said, setSaid] = useState<Said | null>(null);
  const ctx = useContextMenu();
  const turn = useRef(0);
  const { scope, filters } = prefs;
  const apart = scope === "versions";
  const kept = filters.state === "kept";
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

  const optsRef = useRef(opts);
  optsRef.current = opts;
  const load = useCallback(async () => {
    const mine = ++turn.current;
    const opts = optsRef.current; // those of now, also after a wait
    setBusy(true);
    try {
      const [r, v, k, d, l] = await Promise.all([api.dedupPairs(opts, ROWS), api.versionPairs(opts), api.keepRule(), api.driveRooms(), api.leftFolders()]);
      if (mine !== turn.current) return; // the filters changed meanwhile
      setReport(r);
      setVersions(v);
      setRule(k);
      setRooms(d);
      setLeft(l);
    } catch (e) {
      if (mine === turn.current) store.toast(errorText(e), "error");
    } finally {
      if (mine === turn.current) setBusy(false);
    }
  }, [store]);
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [opts, hashing?.done, store.plan]);
  useEffect(() => { setOpen(null); setShown(CARDS); setSmall(false); setOffs({}); }, [opts]);

  const online = vaults.filter((v) => v.online).map((v) => v.id).join("|");
  const loadTrash = useCallback(async () => {
    const ids = online.split("|").filter(Boolean);
    const got = await Promise.all(ids.map(async (id) => [id, await api.listTrash(id).catch(() => [])] as const));
    setTrash(Object.fromEntries(got.map(([id, b]) => [id, { files: b.reduce((n, x) => n + x.files, 0), bytes: b.reduce((n, x) => n + x.bytes, 0) }])));
  }, [online]);
  useEffect(() => { void loadTrash(); }, [loadTrash]);

  // The files of the open card, all of them.
  useEffect(() => {
    if (!open || apart) return;
    let gone = false;
    api.dedupFiles(opts, open).then((list) => {
      if (gone) return;
      setFiles({ key: open, list });
      setOffs((o) => (o[open] ? { ...o, [open]: { ...o[open], list } } : o));
    }).catch((e) => store.toast(errorText(e), "error"));
    return () => { gone = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, opts, report]);

  // Ctrl+F: the search box is behind "More options".
  const moreRef = useRef(more);
  moreRef.current = more;
  useEffect(() => {
    const onFind = () => {
      if (moreRef.current) return; // it takes the focus itself
      setMore(true);
      setTimeout(() => window.dispatchEvent(new CustomEvent("vb:find")), 50);
    };
    window.addEventListener("vb:find", onFind);
    return () => window.removeEventListener("vb:find", onFind);
  }, []);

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

  // ---- a clean up, and what became of it
  const active = (id: string) => store.opStates.some((o) => o.key === `apply:${id}`) || (!!store.applies[id] && !store.applies[id].done);
  const undo = (id: number) => run(async () => {
    const r = await api.undoSession(id);
    setSaid(null);
    store.toast(`${nFiles(r.undone)} put back${r.skipped ? `, ${formatCount(r.skipped)} could not be` : ""}${r.failed ? `, ${formatCount(r.failed)} failed` : ""}.`, r.failed ? "error" : "success");
    if (r.errors.length) store.toast(r.errors.slice(0, 3).join("\n"), "error");
    await loadTrash();
  });
  const running = [...cleaning.keys()].filter(active).join("|");
  const flags = Object.entries(store.applies).map(([id, p]) => `${id}${p.done}`).join("|");
  useEffect(() => {
    const over = [...cleaning.keys()].filter((id) => !active(id));
    if (over.length === 0) return;
    void api.listSessions(20).then((list) => {
      for (const id of over) {
        // By the record, not by the progress: that of the run before is still shown for a moment.
        const s = list.find((x) => x.location_id === id && x.id > (cleaning.get(id) ?? Infinity) && x.finished_at);
        if (!s) continue;
        cleaning.delete(id);
        const rest = s.waiting + s.failed;
        const tail = rest > 0 ? ` ${nFiles(rest)} stayed: see them under Plan.` : "";
        const alone = s.copied + s.replaced + s.released === 0; // else the undo would take back more than this
        if (s.erased === 0) setSaid({ text: `Nothing was moved to the trash.${tail}`, more: rest > 0 ? { label: "See them", title: "What is left there says why", run: () => store.planPage("changes") } : undefined });
        else setSaid({ text: `${nFiles(s.erased)}${alone && rest === 0 ? ` (${formatBytes(s.bytes)})` : ""} moved to the trash of ${s.location_name}.${tail}`, undo: alone ? () => void undo(s.id) : undefined });
        void loadTrash();
        void load();
      }
    }).catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [running, flags, store.plan]);

  /** The files of a card that are ticked; null when nothing was unticked. */
  const ticked = (p: DupPair): DupSample[] | null => {
    const o = offs[p.key];
    return o && o.off.size > 0 ? o.list.filter((f) => !o.off.has(f.other_rel)) : null;
  };
  const clean = (list: DupPair[]) => run(async () => {
    const last = (await api.listSessions(1))[0]?.id ?? 0;
    const picks: DupPick[] = list.map((p) => ({ key: p.key, files: ticked(p)?.map((f) => f.other_rel) ?? null, stamp: p.stamp }));
    const c = await api.dedupClean(opts, picks);
    for (const id of c.started) if (!cleaning.has(id)) cleaning.set(id, last);
    setSaid(null);
    setOpen(null);
    const names = c.missing.join(" and ");
    if (c.files === 0) store.toast("Nothing to clean up here any more.", "info");
    else if (c.missing.length) store.toast(`${names} ${c.missing.length === 1 ? "is" : "are"} not connected. It waits: when ${c.missing.length === 1 ? "it is" : "they are"} plugged in, the app shows it and you start it.`, "info");
  });
  const cleanAll = async (list: DupPair[], what: string) => {
    const of = (p: DupPair) => ticked(p)?.reduce((a, f) => ({ n: a.n + 1, b: a.b + f.size }), { n: 0, b: 0 }) ?? { n: p.files, b: p.bytes };
    const n = list.reduce((a, p) => a + of(p).n, 0), b = list.reduce((a, p) => a + of(p).b, 0);
    const ok = await confirm(`${nFiles(n)} (${formatBytes(b)}) ${what} go to the trash of their drive. One copy of each stays, on the side marked "Stays".\n\nBoth copies are read in full first; one that differs stays where it is.`, { title: "Clean up", kind: "warning", okLabel: `Clean up ${nFiles(n)}`, cancelLabel: "Cancel" });
    if (ok) await clean(list);
  };

  // ---- the other choices
  const leave = (t: Top, on: boolean) => run(async () => {
    await api.leaveFolder(t.location_id, t.folder, on);
    setSaid(on ? { text: `Copies in “${leaf(t.folder)}” are left alone.`, undo: () => void leave(t, false) } : null);
  });
  const both = (p: DupPair) => {
    const t = tops(p, all)[0];
    return run(async () => {
      await api.dedupBoth(opts, [{ key: p.key, files: null }]);
      setOpen(null);
      setSaid({
        text: `Both stay: ${nFiles(p.files)}.`,
        undo: () => void run(async () => { await api.dedupAgain({ ...opts, state: "kept" }, [{ key: p.key, files: null }]); setSaid(null); }),
        more: t && { label: `The same for all of “${leaf(t.folder)}”`, title: `${t.folder}: ${plural(t.rows, "more row", "more rows")}, ${nFiles(t.files)}. The app stops asking about copies in it`, run: () => void leave(t, true) },
      });
    });
  };
  const cleanNamed = (p: DupPair, files: string[]) => run(async () => {
    const last = (await api.listSessions(1))[0]?.id ?? 0;
    const c = await api.dedupClean(opts, [{ key: p.key, files, stamp: p.stamp }]);
    for (const id of c.started) if (!cleaning.has(id)) cleaning.set(id, last);
    setSaid(null);
    if (c.missing.length) store.toast(`Scheduled: it waits for ${c.missing.join(" and ")}.`, "info");
  });
  const leaveNames = (l: DupPair[]) => run(async () => {
    const picks = l.map((p) => ({ key: p.key, files: null }));
    await api.dedupBoth(opts, picks);
    setSaid({ text: `${nFiles(l.reduce((n, p) => n + p.files, 0))} with another name left alone.`, undo: () => void run(async () => { await api.dedupAgain({ ...opts, state: "kept" }, picks); setSaid(null); }) });
  });
  const again = (p: DupPair) => run(() => api.dedupAgain(opts, [{ key: p.key, files: null }]));
  /** `to`: "other", "recommended" or a drive. */
  const keep = (p: DupPair, to: string) => run(async () => {
    const r = await api.dedupKeep(opts, [{ key: p.key, files: null }], to);
    if (to === "other") return; // the card shows it
    const t = keptText(r, to === "recommended" ? "The recommended side" : rooms.find((x) => x.location_id === to)?.name ?? "The drive", r.copies > 0 ? "Start it in Files, Waiting." : "");
    store.toast(t.text, t.kind);
  });
  const saveRule = (r: KeepRule) => { setRule(r); void run(() => api.setKeepRule(r)); };
  const decide = (v: VersionPair, k: "newer" | "a" | "b" | "both") => run(async () => {
    const n = await api.decideVersions(opts, v.key, k);
    store.toast(k === "both" ? "Both stay; not asked again." : n > 0 ? `${plural(n, "erase", "erases")} of the other version added to Back up. Each folder there takes its own click.` : "Same date on both: pick a drive.", n > 0 ? "success" : "info");
  });
  const reveal = (id: string, rel: string) => void api.revealIn(id, rel).catch((e) => store.toast(errorText(e), "error"));
  const empty = async (v: Location) => {
    const t = trash[v.id];
    if (!t || !(await askEmpty([v.id], `${nFiles(t.files)} (${formatBytes(t.bytes)}) in the trash of ${v.name}`))) return;
    setBusy(true);
    try {
      const r = await api.purgeTrash(v.id);
      setSaid(null);
      store.toast(`${v.name}: ${formatBytes(r.bytes)} free again${r.failed ? `; ${nFiles(r.failed)} could not be deleted` : ""}.`, r.failed ? "error" : "success");
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
      void loadTrash();
    }
  };

  // ---- what is shown
  const all = useMemo(() => (report?.pairs ?? []).filter((p) => (kept ? p.rejected > 0 : p.files > 0 && !p.renamed)).sort((a, b) => b.bytes - a.bytes), [report, kept]);
  // The same content under other names: apart, and only what is ticked goes.
  const names = useMemo(() => (kept ? [] : (report?.pairs ?? []).filter((p) => p.renamed && p.files > 0)), [report, kept]);
  const can = (p: DupPair) => p.files > 0 && !p.going_to && !(p.approved >= p.files && active(p.other_location_id));
  const tiny = all.filter((p) => p.bytes < SMALL && can(p) && p.approved === 0);
  const bundle = !small && !kept && tiny.length >= SMALL_FROM ? tiny : [];
  const cards = bundle.length ? all.filter((p) => !bundle.includes(p)) : all;
  const drives = vaults.length > 1; // else its name on every card says nothing
  const filtering = activeCount(filters) > 0 || words !== "";
  const nVersions = versions?.reduce((n, v) => n + v.files, 0) ?? 0;
  const free = all.filter(can);
  const full = vaults.filter((v) => (trash[v.id]?.files ?? 0) > 0);

  const menu = (e: ReactMouseEvent, p: DupPair, under?: DOMRect) => {
    const here = (id: string) => !!locationById(store, id)?.online;
    const others = p.going_to || kept ? [] : rooms.filter((r) => r.location_id !== p.keep_location_id && r.location_id !== p.other_location_id).map((r) => driveChoice(r, p.bytes));
    const items: MenuItem[] = [
      ...others.map((c) => ({ label: `Keep on ${c.label}`, title: "Copied there and read back first; then both of these go to the trash", disabled: busy || c.disabled, onClick: () => void keep(p, c.value) })),
      ...(p.chosen || p.going_to ? [{ label: "Let the app choose again", title: "Follow “Which copy stays”", disabled: busy, onClick: () => void keep(p, "recommended") }] : []),
      ...(kept ? [] : tops(p, all).map((t) => ({ label: `Leave all of “${leaf(t.folder)}” alone`, title: `${t.folder}: the app stops asking about copies in it`, disabled: busy, onClick: () => void leave(t, true) }))),
    ];
    if (items.length) items.push("-");
    items.push(
      { label: "Show what stays in Explorer", disabled: !here(p.keep_location_id), onClick: () => reveal(p.keep_location_id, p.files === 1 && p.sample[0] ? p.sample[0].keep_rel : p.keep_folder) },
      { label: "Show what goes in Explorer", disabled: !here(p.other_location_id), onClick: () => reveal(p.other_location_id, p.files === 1 && p.sample[0] ? p.sample[0].other_rel : p.other_folder) },
      "-",
      { label: "History", title: `What the app did in ${p.other_folder}`, onClick: () => { historyOf.set(p.other_folder); store.go("changes"); } },
    );
    ctx.open(e, items, under);
  };

  /** One card's buttons, or what it waits for. */
  const acts = (p: DupPair) => {
    const some = ticked(p);
    const dots = <button className="btn btn-sm btn-ghost" aria-label="More" title="More" onClick={(e) => menu(e, p, e.currentTarget.getBoundingClientRect())}>⋯</button>;
    const see = !oneFile(p) && <button className="btn btn-sm btn-ghost" aria-expanded={open === p.key} onClick={() => setOpen(open === p.key ? null : p.key)}>{open === p.key ? "Hide the files" : "See the files"}</button>;
    if (kept) return <>{see}{dots}<button className="btn btn-sm" disabled={busy} title="Show it with the other duplicates again" onClick={() => void again(p)}>Ask again</button></>;
    if (p.going_to) return <>{see}{dots}<button className="btn btn-sm" title="The copy waits there for your approval" onClick={() => store.show({ filter: "wait", place: null })}>Start it →</button></>;
    if (p.approved > 0 && active(p.other_location_id)) {
      const w = store.applies[p.other_location_id];
      return <>
        {w && !w.done ? <WorkBar w={copyWork(store, `apply:${p.other_location_id}`, "", w)} compact className="dc-work" /> : <span className="small accent">Starting…</span>}
        <button className="btn btn-sm btn-ghost" title="What was not done yet stays where it is, and waits in Files, Waiting" onClick={() => void api.cancelOp(`apply:${p.other_location_id}`).catch((e) => store.toast(errorText(e), "error"))}>Stop</button>
      </>;
    }
    const away = [...new Set([p.other_location_id, p.keep_location_id])].filter((id) => !locationById(store, id)?.online).map((id) => locationById(store, id)?.name ?? "a drive");
    const waits = p.approved >= p.files && away.length > 0;
    return <>
      {see}{dots}
      <span className="dc-gap" />
      <button className="btn btn-sm" disabled={busy} title="Keep the other one instead" onClick={() => void keep(p, "other")}>⇅ Swap</button>
      <button className="btn btn-sm" disabled={busy} title="They are there on purpose; the app does not ask again" onClick={() => void both(p)}>Keep both</button>
      {waits ? <button className="btn btn-sm btn-ghost" title="See it, or take it off" onClick={() => store.show({ filter: "wait", place: null })}>Waits for {away.join(" and ")} →</button>
        : <button className="btn btn-sm btn-primary" disabled={busy || some?.length === 0} title={`Both copies are read in full, then the red one goes to the trash${away.length ? `. ${away.join(" and ")} ${away.length === 1 ? "is" : "are"} not connected: it waits until you start it then` : ""}`} onClick={() => void clean([p])}>{some ? `Clean up ${nFiles(some.length)}` : "Clean up"}</button>}
    </>;
  };

  return (
    <div className="find">
      {ctx.menu}
      <div className="dup-top">
        <div className="segmented">
          <button className={scope === "within" ? "active" : ""} onClick={() => setPrefs({ ...prefs, scope: "within" })} title="The same file twice inside one vault">Inside one vault</button>
          <button className={scope === "vaults" ? "active" : ""} onClick={() => setPrefs({ ...prefs, scope: "vaults" })} title="The same file on two vaults">On two vaults</button>
          <button className={apart ? "active" : ""} onClick={() => setPrefs({ scope: "versions", filters: { ...filters, proof: null, state: null } })} title="The same name and folder on two vaults, but not the same file. Never cleaned up as duplicates">Different versions{nVersions > 0 ? ` (${formatCount(nVersions)})` : ""}</button>
        </div>
        <Explain rule={rule} />
        <button className={`btn btn-sm btn-ghost dc-more ${more ? "on" : ""}`} aria-expanded={more} onClick={() => setMore(!more)}>More options {more ? "▴" : "▾"}</button>
      </div>

      {more && (
        <div className="dc-options">
          <FindBar query={query} setQuery={setQuery} filters={filters} setFilters={(f) => setPrefs({ ...prefs, filters: f })} drives={vaults} total={0} dups={{ types: apart ? [] : report?.types ?? [], versions: apart }} />
          {!apart && (
            <>
              {rule && <RuleLine rule={rule} vaults={vaults} busy={busy} save={saveRule} />}
              {left.length > 0 && (
                <div className="row"><span className="muted">Left alone</span>
                  {left.map((f) => <button key={`${f.location_id}|${f.folder}`} className="chip" disabled={busy} title={`${f.name}: ${f.folder}\nClick to ask about copies in it again`} onClick={() => void leave({ location_id: f.location_id, folder: f.folder, rows: 0, files: 0 }, false)}>{leaf(f.folder)} ✕</button>)}
                </div>
              )}
              <div className="row">
                <button className="btn btn-sm" disabled={busy || kept || free.length === 0} onClick={() => void cleanAll(free, filtering ? "that the filters show" : scope === "within" ? "in the list" : "on two vaults")}>Clean up everything shown…</button>
                <button className="btn btn-sm btn-ghost" onClick={() => setPrefs({ ...prefs, filters: { ...filters, state: kept ? null : "kept" } })}>{kept ? "Back to the duplicates" : "Show where both stay"}</button>
                {report && report.likely_here > 0 && !hashingLive && <button className="btn btn-sm btn-ghost" title={`${formatCount(report.likely)} files only look the same so far. This reads ${formatCount(report.likely_here)} of them in full (${formatBytes(report.likely_here_bytes)}). Clean up does it anyway for what it takes`} onClick={() => api.startHashCandidates().catch((e) => store.toast(errorText(e), "error"))}>Read all in full now</button>}
              </div>
            </>
          )}
        </div>
      )}
      {hashingLive && <div className="small accent">{workLine(scanWork(store, "candidates", hashing))} <button className="link-btn" onClick={() => void api.cancelOp("hash-candidates")}>Stop</button></div>}

      {!apart && said && (
        <div className="callout dc-said">
          <span>{said.text}</span>
          {said.undo && <button className="btn btn-sm" disabled={busy} onClick={said.undo}>Undo</button>}
          {said.more && <button className="btn btn-sm btn-ghost" disabled={busy} title={said.more.title} onClick={said.more.run}>{said.more.label}</button>}
          <button className="btn btn-sm btn-ghost dc-close" aria-label="Close" title="Close" onClick={() => setSaid(null)}>✕</button>
        </div>
      )}

      <div className="dc-line">
        {apart ? <span className="muted small">{versions ? `${nFiles(nVersions)} in ${plural(versions.length, "folder", "folders")}` : ""}</span>
          : report && all.length > 0 && !kept ? <span title="Keeping one copy of each">{nFiles(report.total_files)} {report.total_files === 1 ? "is" : "are"} there twice · <b>{formatBytes(report.total_wasted)}</b> to gain</span>
          : kept ? <span>Here both copies stay.</span> : <span />}
        {!apart && full.map((v) => <button key={v.id} className="btn btn-sm btn-ghost" disabled={busy || active(v.id)} title={`${nFiles(trash[v.id].files)} wait there and can still be put back. Emptying gives the room back`} onClick={() => void empty(v)}>Trash of {v.name}: {formatBytes(trash[v.id].bytes)} · Empty…</button>)}
      </div>

      {busy && !report ? (
        <div className="muted">Loading…</div>
      ) : apart ? (
        versions?.length ? <Versions list={versions} open={open} setOpen={setOpen} busy={busy} decide={(v, k) => void decide(v, k)} />
          : filtering ? <Empty title="Nothing matches">Clear a filter to see more.</Empty>
          : <Empty title="No different versions">Every file that shares its name and folder on two vaults is the same file.</Empty>
      ) : report && all.length === 0 && names.length + report.renamed_unread === 0 ? (
        filtering ? <Empty title="Nothing matches">Clear a filter to see more.</Empty>
          : <Empty title="No duplicates">{scope === "within" ? "No vault holds the same file twice." : "No file is on two vaults."}</Empty>
      ) : (
        <div className="dc-list">
          {cards.slice(0, shown).map((p) => (
            <article key={p.key} className="card dc" onContextMenu={(e) => menu(e, p)}>
              <div className="dc-title"><b>{title(p)}</b>{p.bytes > 0 && <span className="muted"> · {formatBytes(p.bytes)}</span>}{!kept && p.likely > 0 && <span className="muted small" title="Same name, size, beginning and end. Clean up reads both in full first, and leaves what differs"> · {p.likely >= p.files ? "" : `${formatCount(p.likely)} `}not compared in full yet</span>}</div>
              {p.going_to && <Side kind="stays" drive={p.going_to} path="copied there first" />}
              <Side kind={kept ? "both" : p.going_to ? "goes" : "stays"} drive={drives ? p.keep_name : null} path={oneFile(p)?.keep_rel ?? p.keep_folder} why={p.chosen ? "Your choice" : undefined} />
              {oneFolder(p) && !oneFile(p) ? (kept ? null : <Side kind="goes" drive={null} path="the second name of each, in the same folder" />) : <Side kind={kept ? "both" : "goes"} drive={drives ? p.other_name : null} path={oneFile(p)?.other_rel ?? p.other_folder} />}
              {open === p.key && <FileList p={p} drives={drives} list={files?.key === p.key ? files.list : null} off={offs[p.key]?.off ?? NONE} setOff={kept || p.going_to ? null : (s) => setOffs((o) => ({ ...o, [p.key]: { off: s, list: files?.key === p.key ? files.list : [] } }))} reveal={reveal} />}
              <div className="dc-acts">{acts(p)}</div>
            </article>
          ))}
          {cards.length > shown && <button className="btn btn-ghost" onClick={() => setShown(shown + 100)}>Show more ({formatCount(cards.length - shown)})</button>}
          {bundle.length > 0 && cards.length <= shown && (
            <div className="card dc dc-small">
              <span><b>{formatCount(bundle.length)} small ones</b><span className="muted"> · {nFiles(bundle.reduce((n, p) => n + p.files, 0))} · {formatBytes(bundle.reduce((n, p) => n + p.bytes, 0))}</span></span>
              <span className="dc-gap" />
              <button className="btn btn-sm btn-ghost" onClick={() => { setSmall(true); setShown(cards.length + CARDS); }}>Show them</button>
              <button className="btn btn-sm" disabled={busy} onClick={() => void cleanAll(bundle, `in ${formatCount(bundle.length)} small ones`)}>Clean up all…</button>
            </div>
          )}
          {!kept && report && names.length + report.renamed_unread > 0 && cards.length <= shown && (
            <Names pairs={names} unread={report.renamed_unread} reading={!!hashingLive} canRead={report.likely_here > 0} drives={drives} busy={busy} opts={opts}
              waits={(p) => p.approved >= p.files} go={() => store.show({ filter: "wait", place: null })} read={() => void api.startHashCandidates().catch((e) => store.toast(errorText(e), "error"))}
              clean={cleanNamed} leave={leaveNames} swap={(p) => void keep(p, "other")} reveal={reveal} fail={(e) => store.toast(errorText(e), "error")} />
          )}
          {report?.truncated && cards.length <= shown && <div className="small muted">The {formatCount(ROWS)} largest are listed. More come up as these are cleaned up.</div>}
        </div>
      )}
    </div>
  );
}

/** The file of a card that is about one only. */
function oneFile(p: DupPair): DupSample | null {
  return count(p) === 1 ? p.sample[0] ?? null : null;
}

function title(p: DupPair): string {
  const f = oneFile(p), n = count(p);
  if (f && p.renamed) return `${leaf(f.other_rel)} is also there as ${leaf(f.keep_rel)}`;
  if (f) return `${leaf(f.other_rel)} is there twice`;
  if (p.renamed) return `${nFiles(n)} ${n === 1 ? "is" : "are"} there under two names`;
  if (oneFolder(p)) return `${nFiles(n)} ${n === 1 ? "is" : "are"} in one folder twice`;
  return `${nFiles(n)} ${n === 1 ? "is" : "are"} ${sameDrive(p) ? "in two folders" : "on two vaults"}`;
}

const SIDE = { stays: "Stays", goes: "Goes to the trash", both: "Stays" };
function Side({ kind, drive, path, why }: { kind: "stays" | "goes" | "both"; drive: string | null; path: string; why?: string }) {
  return <div className={`dc-side ${kind === "goes" ? "goes" : "stays"}`}><span className="dc-tag">{SIDE[kind]}</span><span className="dup-path">{drive && <><b>{drive}</b> › </>}{path || "(root)"}{why && <span className="muted small"> · {why}</span>}</span></div>;
}

/** The same content under different names. The app never suggests one of these:
    nothing is ticked, and the name goes with the file. */
function Names({ pairs, unread, reading, canRead, drives, busy, opts, waits, go, read, clean, leave, swap, reveal, fail }: {
  pairs: DupPair[]; unread: number; reading: boolean; canRead: boolean; drives: boolean; busy: boolean; opts: DedupOptions;
  waits: (p: DupPair) => boolean; go: () => void; read: () => void; clean: (p: DupPair, files: string[]) => Promise<void>; leave: (l: DupPair[]) => Promise<void>;
  swap: (p: DupPair) => void; reveal: (id: string, rel: string) => void; fail: (e: unknown) => void;
}) {
  const [open, setOpen] = useState(false);
  const [shown, setShown] = useState(CARDS);
  const files = pairs.reduce((n, p) => n + p.files, 0);
  return (
    <section className="dc-names">
      <div className="card dc dc-small">
        <span title="Every byte is the same, the names are not: a form saved for the next one, a scan that got its title. The app does not clean these up by itself"><b>Same content, other name</b><span className="muted"> · {nFiles(files)}</span></span>
        <span className="dc-gap" />
        {pairs.length > 0 && <button className="btn btn-sm" disabled={busy} title="Every file stays; the app does not list them again" onClick={() => void leave(pairs)}>Leave all alone</button>}
        {pairs.length > 0 && <button className="btn btn-sm btn-ghost" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? "Hide them" : "Look at them"}</button>}
      </div>
      {unread > 0 && <div className="small muted">{formatCount(unread)} more {unread === 1 ? "file has another name and only looks" : "files have other names and only look"} alike. Not listed until compared in full.{canRead && !reading && <> <button className="link-btn" onClick={read}>Compare them now</button></>}</div>}
      {open && pairs.slice(0, shown).map((p) => <NamesCard key={`${p.key}|${p.stamp}`} p={p} drives={drives} busy={busy} opts={opts} waits={waits(p)} go={go} clean={clean} leave={leave} swap={swap} reveal={reveal} fail={fail} />)}
      {open && pairs.length > shown && <button className="btn btn-ghost" onClick={() => setShown(shown + 100)}>Show more ({formatCount(pairs.length - shown)})</button>}
    </section>
  );
}

function NamesCard({ p, drives, busy, opts, waits, go, clean, leave, swap, reveal, fail }: {
  p: DupPair; drives: boolean; busy: boolean; opts: DedupOptions; waits: boolean; go: () => void; clean: (p: DupPair, files: string[]) => Promise<void>; leave: (l: DupPair[]) => Promise<void>;
  swap: (p: DupPair) => void; reveal: (id: string, rel: string) => void; fail: (e: unknown) => void;
}) {
  const [list, setList] = useState<DupSample[] | null>(null);
  const [on, setOn] = useState<Set<string>>(new Set());
  const [shown, setShown] = useState(FILES);
  useEffect(() => {
    let gone = false;
    api.dedupFiles(opts, p.key).then((l) => { if (!gone) setList(l); }).catch(fail);
    return () => { gone = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const flip = (rel: string) => { const n = new Set(on); if (!n.delete(rel)) n.add(rel); setOn(n); };
  const place = (drive: string, folder: string) => <>{drives && <><b>{drive}</b> › </>}{folder || "(root)"}</>;
  const name = (id: string, rel: string) => <button className="link-btn" title={`${rel}\nShow it in Explorer`} onClick={() => reveal(id, rel)}>{leaf(rel)}</button>;
  return (
    <article className="card dc">
      <div className="dc-files">
        <table className="dup-files dc-two">
          <thead><tr><th /><th title={p.other_folder}>May go: {place(p.other_name, p.other_folder)}</th><th title={p.keep_folder}>Stays: {place(p.keep_name, p.keep_folder)}</th><th /></tr></thead>
          <tbody>
            {!list ? <tr><td /><td colSpan={3} className="muted">Loading…</td></tr> : list.slice(0, shown).map((f) => (
              <tr key={f.other_rel} className="dup-file">
                <td><input type="checkbox" aria-label={`Clean up ${leaf(f.other_rel)}`} disabled={waits} checked={on.has(f.other_rel)} onChange={() => flip(f.other_rel)} /></td>
                <td className="dup-path">{name(p.other_location_id, f.other_rel)} <span className="muted small nowrap">{day(f.other_mtime)}</span></td>
                <td className="dup-path">{name(p.keep_location_id, f.keep_rel)} <span className="muted small nowrap">{day(f.keep_mtime)}</span></td>
                <td className="right nowrap">{formatBytes(f.size)}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {list && list.length > shown && <button className="link-btn small" onClick={() => setShown(shown + 1000)}>{formatCount(list.length - shown)} more files</button>}
      </div>
      <div className="dc-acts">
        <span className="dc-gap" />
        <button className="btn btn-sm" disabled={busy} title="Let the other side go instead" onClick={() => swap(p)}>⇅ Swap</button>
        <button className="btn btn-sm" disabled={busy} title="All of these stay; the app does not list them again" onClick={() => void leave([p])}>Keep both</button>
        {waits ? <button className="btn btn-sm btn-ghost" title="See it, or take it off" onClick={go}>Scheduled →</button>
          : <button className="btn btn-sm btn-primary" disabled={busy || on.size === 0} title={on.size === 0 ? "Tick the files whose name you do not need" : "Both are read in full, then the ticked ones go to the trash with their name"} onClick={() => void clean(p, [...on])}>{on.size ? `Clean up ${nFiles(on.size)}` : "Clean up"}</button>}
      </div>
    </article>
  );
}

/** The files of a card; what is not ticked is left out of the clean up. */
function FileList({ p, drives, list, off, setOff, reveal }: { p: DupPair; drives: boolean; list: DupSample[] | null; off: Set<string>; setOff: ((s: Set<string>) => void) | null; reveal: (id: string, rel: string) => void }) {
  const [shown, setShown] = useState(FILES);
  const [full, setFull] = useState<string | null>(null);
  if (!list) return <div className="small muted">Loading…</div>;
  const flip = (rel: string) => { const n = new Set(off); if (!n.delete(rel)) n.add(rel); setOff?.(n); };
  const line = (what: string, name: string, id: string, rel: string, t: number) => <><span className="muted">{what}</span><span className="dup-path">{drives && <><b>{name}</b> › </>}{rel}<span className="muted small"> · {formatMtime(t)}</span></span><button className="btn btn-sm btn-ghost" title="Show it in Explorer" onClick={() => reveal(id, rel)}>Open</button></>;
  return (
    <div className="dc-files">
      <table className="dup-files">
        <thead>
          <tr>
            <th>{setOff && <input type="checkbox" aria-label="All files" checked={off.size === 0} ref={(el) => { if (el) el.indeterminate = off.size > 0 && off.size < list.length; }} onChange={() => setOff(off.size === 0 ? new Set(list.map((f) => f.other_rel)) : new Set())} />}</th>
            <th>{setOff ? "Ticked files are cleaned up" : ""}</th><th /><th />
          </tr>
        </thead>
        <tbody>
          {list.slice(0, shown).map((f) => (
            <Fragment key={f.other_rel}>
              <tr className="dup-file" title={full === f.other_rel ? undefined : f.other_rel} onClick={(e) => { if (!onControl(e)) setFull(full === f.other_rel ? null : f.other_rel); }}>
                <td>{setOff && <input type="checkbox" aria-label={leaf(f.other_rel)} checked={!off.has(f.other_rel)} onChange={() => flip(f.other_rel)} />}</td>
                <td className="ellipsis">{leaf(f.other_rel)}</td>
                <td className="small muted nowrap" title={formatMtime(f.other_mtime)}>{day(f.other_mtime)}</td>
                <td className="right nowrap">{formatBytes(f.size)}</td>
              </tr>
              {full === f.other_rel && (
                <tr><td /><td colSpan={3}>
                  <div className="dup-paths">
                    {line(p.going_to || !setOff ? "One" : "Stays", p.keep_name, p.keep_location_id, f.keep_rel, f.keep_mtime)}
                    {line(p.going_to || !setOff ? "Other" : "Goes", p.other_name, p.other_location_id, f.other_rel, f.other_mtime)}
                  </div>
                </td></tr>
              )}
            </Fragment>
          ))}
        </tbody>
      </table>
      {list.length > shown && <button className="link-btn small" onClick={() => setShown(shown + 1000)}>{formatCount(list.length - shown)} more files</button>}
    </div>
  );
}

/** Which copy stays, for all that was not chosen on a card. */
function RuleLine({ rule, vaults, busy, save }: { rule: KeepRule; vaults: Location[]; busy: boolean; save: (r: KeepRule) => void }) {
  const order = [...rule.order.flatMap((id) => vaults.filter((v) => v.id === id)), ...vaults.filter((v) => !rule.order.includes(v.id))];
  return (
    <div className="row">
      <span className="muted">Which copy stays</span>
      {vaults.length > 1 && order.map((v) => {
        const at = rule.order.indexOf(v.id);
        return <button key={v.id} className={`chip ${at >= 0 ? "chip-active" : ""}`} disabled={busy} title={at === 0 ? "Comes first. Click to take it off" : "Click to put it first. A folder assigned to a vault stays on that one"} onClick={() => save({ ...rule, order: at === 0 ? rule.order.slice(1) : [v.id, ...rule.order.filter((x) => x !== v.id)] })}>{at >= 0 ? `${at + 1}. ` : ""}{v.name}</button>;
      })}
      <select value={rule.newest ? "newest" : "oldest"} disabled={busy} title="When nothing else decides" onChange={(e) => save({ ...rule, newest: e.target.value === "newest" })}>
        <option value="oldest">else the oldest</option>
        <option value="newest">else the newest</option>
      </select>
    </div>
  );
}

function Explain({ rule }: { rule: KeepRule | null }) {
  return (
    <Help wide>
      Each card is one set of files that is there twice: the same name, or a "(1)" or "- Copy" of it, and the same content. Files with the same content but <b>another name</b> are listed apart, at the end; of those only what you tick goes. <b>Clean up</b> reads both copies in full and moves the red one to the trash of its drive; one that turns out different stays. Until you empty that trash, <b>Undo</b> or the change log brings it back.
      <br /><br />
      <b>Swap</b> keeps the other one. <b>Keep both</b> is for copies made on purpose: the app does not ask again. The ⋯ menu does that for a whole folder, or keeps the files on another vault.
      <br /><br />
      The app suggests which copy stays: the folder's own vault, your order of vaults, a copy outside Unprocessed, the fuller folder, the fuller vault that still has 15% free, the shortest path, and the {rule?.newest ? "newest" : "oldest"}. Devices, the staging drive and this computer are left out.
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
                <td title={v.folder || "(root)"}><span className="dup-cell"><span className={`chev ${isOpen ? "open" : ""}`}>▶</span><b>{leaf(v.folder) || "(root)"}</b>{v.asked > 0 && <span className="muted">{v.asked >= v.files ? "waiting" : `${formatCount(v.asked)} waiting`}</span>}</span></td>
                <td className="small muted ellipsis" title={newer === "mixed" ? "Some are newer on one drive, some on the other" : undefined}>{newer}</td>
                <td className="right small muted">{formatCount(v.files)}</td>
                <td>
                  <select value="" disabled={busy} title="The others become planned erases; nothing is erased here" onChange={(e) => decide(v, e.target.value as "newer" | "a" | "b" | "both")}>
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
