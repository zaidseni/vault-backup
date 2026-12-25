import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type MouseEvent as ReactMouseEvent } from "react";
import { api, errorText, type ActionStatus, type Family, type ReviewFile, type ReviewFolder, type Routine } from "../api";
import { actionStatusLabel, formatBytes, formatCount, formatDate } from "../format";
import { locationById, type Store } from "../store";
import { onControl, sortBy, Th, useContextMenu, useSort, type MenuItem } from "./desk";
import { FAMILY_LABEL } from "./FindBar";
import { Empty } from "./ui";

/* The review: one row per folder pair, so a folder that sits on two drives is
   one decision. Open a row to tick single files; a row's buttons then act on
   the ticked ones. Small folders share one row. */

const STATUSES: { value: ActionStatus | ""; label: string }[] = [
  { value: "pending", label: "Waiting" },
  { value: "scheduled", label: "Scheduled" },
  { value: "approved", label: "Approved" },
  { value: "rejected", label: "Rejected" },
  { value: "failed", label: "Failed" },
  { value: "void", label: "No longer valid" },
  { value: "done", label: "Done" },
  { value: "", label: "Everything" },
];
const MB = 1024 * 1024;
const SMALL = [0, 1, 10, 100, 1024];
const SMALL_KEY = "vb-review-small";
const smallLabel = (mb: number) => (mb === 0 ? "Off" : mb >= 1024 ? "Under 1 GB" : `Under ${mb} MB`);
/** Rows drawn at once; more on request. */
const PAGE = 200;

interface Narrow { changes: string[]; others: string[]; families: Family[] }
const NOTHING: Narrow = { changes: [], others: [], families: [] };

const change = (g: ReviewFolder) => (g.proof === "in_way" ? "in_way" : g.kind === "delete" && g.proof === "different" ? "version" : g.kind);
const CHANGE: Record<string, string> = { copy: "Copy", move: "Move", replace: "Replace", delete: "Erase", version: "Not a copy", release: "Release", conflict: "Vault newer", in_way: "In the way" };
const FAULT: Record<string, string> = { changed: "changed since", in_way: "new file there", gone: "gone", moved: "moved", different: "not a copy", confirm: "confirm again" };

/** A folder with the files the filter leaves. */
interface View { g: ReviewFolder; files: ReviewFile[]; ids: number[]; bytes: number }

type Row =
  | { t: "routine"; key: string; ids: number[]; routine: Routine | null; views: View[] }
  | { t: "bundle"; key: string; ids: number[]; views: View[]; bytes: number }
  | { t: "folder"; key: string; ids: number[]; v: View; depth: number }
  | { t: "sub"; key: string; ids: number[]; v: View; name: string; bytes: number; depth: number }
  | { t: "file"; key: string; ids: number[]; v: View; f: ReviewFile; label: string; depth: number }
  | { t: "more"; key: string; ids: number[]; left: number };

function flip<T>(list: T[], x: T): T[] {
  return list.includes(x) ? list.filter((y) => y !== x) : [...list, x];
}
function join(folder: string, name: string): string {
  return folder && name ? `${folder}/${name}` : folder || name;
}
function plural(n: number, one: string): string {
  return `${formatCount(n)} ${n === 1 ? one : `${one}s`}`;
}
const undecided = (s: string) => s === "pending" || s === "scheduled";
const undoable = (s: string) => s === "approved" || s === "rejected" || s === "failed";

export default function Review({ store, locationId, name, status, setStatus, routines, busy, act }: {
  store: Store;
  locationId: string;
  name: string;
  status: ActionStatus | "";
  setStatus: (s: ActionStatus | "") => void;
  routines: Routine[];
  busy: boolean;
  act: (fn: () => Promise<unknown>) => Promise<void>;
}) {
  const [folders, setFolders] = useState<ReviewFolder[] | null>(null);
  const [text, setText] = useState("");
  const [narrow, setNarrow] = useState<Narrow>(NOTHING);
  const [small, setSmall] = useState(() => { const v = Number(localStorage.getItem(SMALL_KEY) ?? 1); return SMALL.includes(v) ? v : 1; });
  const [panel, setPanel] = useState(false);
  const [open, setOpen] = useState<Set<string>>(new Set());
  const [ticked, setTicked] = useState<Set<number>>(new Set());
  const [limits, setLimits] = useState<Record<string, number>>({});
  const anchor = useRef<string | null>(null);
  const root = useRef<HTMLDivElement>(null);
  const bar = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const sorter = useSort("review", { col: "size", dir: -1 });
  const ctx = useContextMenu();

  // The newest request wins: a slow answer never replaces a later one.
  const asked = useRef(0);
  const load = useCallback(async () => {
    const n = ++asked.current;
    try {
      const f = await api.reviewFolders(locationId, status);
      if (n === asked.current) setFolders(f);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [locationId, status]);
  useEffect(() => { void load(); }, [load, store.plan]);
  useEffect(() => { setTicked(new Set()); setLimits({}); anchor.current = null; }, [locationId, status]);
  useEffect(() => { setFolders(null); setNarrow(NOTHING); setOpen(new Set()); }, [locationId]);

  useEffect(() => {
    const onFind = () => { input.current?.focus(); input.current?.select(); };
    window.addEventListener("vb:find", onFind);
    return () => window.removeEventListener("vb:find", onFind);
  }, []);
  useEffect(() => {
    if (!panel) return;
    const down = (e: MouseEvent) => { if (!bar.current?.contains(e.target as Node)) setPanel(false); };
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") { e.stopPropagation(); setPanel(false); } };
    document.addEventListener("mousedown", down);
    document.addEventListener("keydown", key, true);
    return () => { document.removeEventListener("mousedown", down); document.removeEventListener("keydown", key, true); };
  }, [panel]);

  // --- what the filter leaves
  const views = useMemo(() => {
    const words = text.toLowerCase().split(/\s+/).filter(Boolean);
    const out: View[] = [];
    for (const g of folders ?? []) {
      if (narrow.changes.length && !narrow.changes.includes(change(g))) continue;
      if (narrow.others.length && !narrow.others.includes(g.other_location_id)) continue;
      const above = `${g.folder}/ ${g.other_folder}/ `.toLowerCase();
      const files = words.length === 0 && narrow.families.length === 0 ? g.files : g.files.filter((f) => {
        if (narrow.families.length && !narrow.families.includes(f.family)) return false;
        const hay = `${above}${f.name} ${f.other ?? ""}`.toLowerCase();
        return words.every((w) => hay.includes(w));
      });
      if (files.length) out.push({ g, files, ids: files.map((f) => f.id), bytes: files.reduce((s, f) => s + f.size, 0) });
    }
    return out;
  }, [folders, text, narrow]);

  const sorted = useMemo(() => sortBy(views, sorter.sort, {
    change: (v) => CHANGE[change(v.g)] ?? v.g.kind,
    folder: (v) => v.g.folder,
    other: (v) => `${v.g.other_name} ${v.g.other_folder}`,
    files: (v) => v.files.length,
    size: (v) => v.bytes,
  }), [views, sorter.sort]);

  // --- the rows in the order they are drawn
  const rows = useMemo(() => {
    const out: Row[] = [];
    const page = <T,>(key: string, list: T[], draw: (x: T) => void) => {
      const max = limits[key] ?? PAGE;
      list.slice(0, max).forEach(draw);
      if (list.length > max) out.push({ t: "more", key, ids: [], left: list.length - max });
    };
    const file = (v: View, f: ReviewFile, label: string, depth: number) => out.push({ t: "file", key: `f${f.id}`, ids: [f.id], v, f, label, depth });
    const folder = (v: View, depth: number) => {
      const key = v.g.key;
      out.push({ t: "folder", key, ids: v.ids, v, depth });
      if (!open.has(key)) return;
      const subs = new Map<string, ReviewFile[]>();
      const top: ReviewFile[] = [];
      for (const f of v.files) {
        const cut = f.name.lastIndexOf("/");
        if (cut < 0) top.push(f);
        else {
          const s = f.name.slice(0, cut);
          const l = subs.get(s);
          if (l) l.push(f); else subs.set(s, [f]);
        }
      }
      const byName = (a: ReviewFile, b: ReviewFile) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" });
      page(`${key}/`, [...subs.keys()].sort((a, b) => a.localeCompare(b, undefined, { numeric: true, sensitivity: "base" })), (s) => {
        const files = subs.get(s)!;
        const sk = `${key}/${s}`;
        out.push({ t: "sub", key: sk, ids: files.map((f) => f.id), v, name: s, bytes: files.reduce((n, f) => n + f.size, 0), depth: depth + 1 });
        if (open.has(sk)) page(`${sk}//`, files.sort(byName), (f) => file(v, f, f.name.slice(s.length + 1), depth + 2));
      });
      page(`${key}//`, top.sort(byName), (f) => file(v, f, f.name, depth + 1));
    };
    const section = (key: string, list: View[]) => {
      const tiny = small > 0 ? list.filter((v) => !v.g.careful && v.bytes < small * MB) : [];
      const bundled = tiny.length > 1;
      page(`${key}#`, bundled ? list.filter((v) => !tiny.includes(v)) : list, (v) => folder(v, 0));
      if (!bundled) return;
      const bk = `${key}#small`;
      out.push({ t: "bundle", key: bk, ids: tiny.flatMap((v) => v.ids), views: tiny, bytes: tiny.reduce((s, v) => s + v.bytes, 0) });
      if (open.has(bk)) page(bk, tiny, (v) => folder(v, 1));
    };
    section("plan", sorted.filter((v) => !v.g.routine_id));
    for (const id of new Set(sorted.map((v) => v.g.routine_id))) {
      if (!id) continue;
      const list = sorted.filter((v) => v.g.routine_id === id);
      out.push({ t: "routine", key: `r:${id}`, ids: list.flatMap((v) => v.ids), routine: routines.find((r) => r.id === id) ?? null, views: list });
      section(`r:${id}`, list);
    }
    return out;
  }, [sorted, open, small, limits, routines]);

  // --- ticks: file ids, only those the filter shows count
  const info = useMemo(() => {
    const m = new Map<number, { f: ReviewFile; g: ReviewFolder }>();
    for (const v of views) for (const f of v.files) m.set(f.id, { f, g: v.g });
    return m;
  }, [views]);
  const all = info.size;
  const chosen = useMemo(() => [...ticked].filter((id) => info.has(id)), [ticked, info]);
  const chosenFolders = useMemo(() => new Set(chosen.map((id) => info.get(id)!.g.key)).size, [chosen, info]);
  const chosenBytes = useMemo(() => chosen.reduce((s, id) => s + info.get(id)!.f.size, 0), [chosen, info]);
  const totalBytes = useMemo(() => views.reduce((s, v) => s + v.bytes, 0), [views]);

  const set = (ids: number[], on: boolean) => setTicked((t) => {
    const n = new Set(t);
    for (const id of ids) if (on) n.add(id); else n.delete(id);
    return n;
  });
  /** A tick; with Shift, the same for every row since the last one. */
  const tick = (r: Row, range: boolean) => {
    const on = !r.ids.every((id) => ticked.has(id));
    const from = range && anchor.current ? rows.findIndex((x) => x.key === anchor.current) : -1;
    const to = rows.findIndex((x) => x.key === r.key);
    if (from >= 0) {
      const span = rows.slice(Math.min(from, to), Math.max(from, to) + 1);
      // An open row between the two ends is covered by the rows below it.
      set(span.filter((x) => x === r || (x.t !== "routine" && !open.has(x.key))).flatMap((x) => x.ids), on);
    } else set(r.ids, on);
    anchor.current = r.key;
  };
  const toggle = (key: string) => setOpen((o) => new Set(flip([...o], key)));

  // --- decisions
  /** `own`: the row's own button, the only way to approve a careful change. */
  const decide = (ids: number[], to: "approved" | "rejected" | "pending", own: boolean) => {
    const fits = ids.filter((id) => { const s = info.get(id)?.f.status ?? ""; return to === "pending" ? undoable(s) : undecided(s); });
    const go = to === "approved" && !own ? fits.filter((id) => !info.get(id)!.g.careful) : fits;
    const left = fits.length - go.length;
    if (left > 0) store.toast(`${plural(left, "file")} left for you: decide ${left === 1 ? "it on its" : "them on their"} own row.`, "info");
    if (go.length === 0) return;
    void act(() => api.setActionsStatus(go, to)).then(() => set(go, false));
  };
  const swappable = (ids: number[]) => ids.filter((id) => {
    const x = info.get(id);
    return !!x && x.g.kind === "delete" && !x.g.careful && x.f.status !== "done" && x.f.status !== "void";
  });
  const swap = (ids: number[]) => {
    const go = swappable(ids);
    if (!go.length) return;
    const others = [...new Set(go.map((id) => info.get(id)!.g.other_name))];
    void act(async () => {
      const n = await api.swapActions(go);
      store.toast(`${name} keeps ${plural(n, "file")}; ${n === 1 ? "the copy" : "the copies"} on ${others.join(" and ")} ${n === 1 ? "is" : "are"} approved to go instead.`, "success");
    }).then(() => set(go, false));
  };
  const reveal = (loc: string, rel: string) => api.revealIn(loc, rel).catch((e) => store.toast(errorText(e), "error"));
  const online = (loc: string) => !!locationById(store, loc)?.online;

  /** The files a row's buttons act on: the ticked ones when only some are. */
  const part = (r: Row) => {
    const t = r.ids.filter((id) => ticked.has(id));
    return t.length > 0 && t.length < r.ids.length ? t : r.ids;
  };

  const menuFor = (e: ReactMouseEvent, r: Row) => {
    if (r.t === "more") return;
    // Right-click on a ticked row speaks for everything ticked, else for the row.
    const many = r.ids.every((id) => ticked.has(id)) && chosen.length > r.ids.length;
    const ids = many ? chosen : part(r);
    const has = (p: (s: string) => boolean) => ids.some((id) => p(info.get(id)?.f.status ?? ""));
    const n = ids.length > 1 ? ` ${formatCount(ids.length)}` : "";
    const g = r.t === "folder" || r.t === "sub" || r.t === "file" ? r.v.g : null;
    const own = !many && (r.t !== "bundle");
    const items: MenuItem[] = [
      { label: `Approve${n}`, primary: true, disabled: busy || !has(undecided), onClick: () => decide(ids, "approved", own) },
      { label: `Reject${n}`, disabled: busy || !has(undecided), onClick: () => decide(ids, "rejected", own) },
      { label: `Undo${n}`, disabled: busy || !has(undoable), onClick: () => decide(ids, "pending", own) },
    ];
    if (swappable(ids).length) items.push("-", { label: `Keep ${name}'s, erase the other`, disabled: busy, onClick: () => swap(ids) });
    if (g) {
      const at = r.t === "file" ? r.f.name : r.t === "sub" ? r.name : "";
      const there = r.t === "file" ? r.f.other ?? r.f.name : r.t === "sub" ? r.name : "";
      items.push("-",
        { label: `Open on ${name}`, disabled: !online(locationId), onClick: () => reveal(locationId, join(g.folder, at)) },
        { label: `Open on ${g.other_name || "the other drive"}`, disabled: !online(g.other_location_id), onClick: () => reveal(g.other_location_id, join(g.other_folder, there)) },
        { label: "Copy path", onClick: () => void navigator.clipboard?.writeText(`${locationById(store, locationId)?.root_path.replace(/\\$/, "") ?? ""}\\${join(g.folder, at).replace(/\//g, "\\")}`) });
    }
    ctx.open(e, items);
  };

  const onRow = (e: ReactMouseEvent, r: Row) => {
    if (onControl(e)) return;
    if (r.t === "more") return;
    root.current?.focus({ preventScroll: true });
    if (e.shiftKey || e.ctrlKey || e.metaKey || r.t === "file") tick(r, e.shiftKey);
    else if (r.t !== "routine") toggle(r.key);
  };
  const onKey = (e: ReactKeyboardEvent) => {
    if ((e.target as HTMLElement).closest("input:not([type=checkbox]), select")) return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "a") { e.preventDefault(); set([...info.keys()], true); }
    else if (e.key === "Escape" && chosen.length) { e.stopPropagation(); setTicked(new Set()); }
  };

  // --- pieces of a row
  const box = (r: Row, label: string) => {
    const n = r.ids.filter((id) => ticked.has(id)).length;
    return <input type="checkbox" aria-label={label} checked={n > 0 && n === r.ids.length} ref={(el) => { if (el) el.indeterminate = n > 0 && n < r.ids.length; }} onChange={() => undefined} onClick={(e) => tick(r, e.shiftKey)} />;
  };
  const openBtn = (loc: string, rel: string, drive: string) => (
    <button type="button" className="rv-open" disabled={!online(loc)} aria-label={`Open on ${drive}`} title={online(loc) ? `Open in Explorer\n${drive}: ${rel || "top of the drive"}` : `${drive} is not connected`} onClick={() => reveal(loc, rel)}>
      <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinejoin="round" strokeLinecap="round" aria-hidden="true"><path d="M6.5 3.5H2.5v9h11v-4" /><path d="M9.5 2.5h4v4M13.2 2.8 8 8" /></svg>
    </button>
  );
  const path = (rel: string) => {
    const cut = rel.lastIndexOf("/");
    return <span className="rv-path" title={rel || "Top of the drive"}><b>{rel ? rel.slice(cut + 1) : "Top of the drive"}</b>{cut > 0 && <span className="rv-dim"><bdi>{rel.slice(0, cut)}</bdi></span>}</span>;
  };
  const chev = (key: string) => <button type="button" className="rv-chev" aria-expanded={open.has(key)} aria-label={open.has(key) ? "Close" : "Open"} onClick={() => toggle(key)}><span className={`chev ${open.has(key) ? "open" : ""}`}>▶</span></button>;
  const buttons = (r: Row, g: ReviewFolder | null) => {
    const ids = part(r);
    const st = ids.map((id) => info.get(id)?.f.status ?? "");
    const n = ids.length < r.ids.length ? ` ${formatCount(ids.length)}` : "";
    const inWay = g?.proof === "in_way";
    const newer = g?.kind === "conflict" || inWay;
    const version = g?.kind === "delete" && g.proof === "different";
    const theirs = inWay ? `a different file on ${name}` : "the vault's newer copy";
    if (st.some(undecided)) return (
      <>
        <button className={`btn btn-sm ${newer || version ? "danger" : ""}`} disabled={busy} title={newer ? `Replace ${theirs}; it goes to the trash first` : version ? `Erase the version on ${name}; it goes to the trash` : undefined} onClick={() => decide(ids, "approved", r.t !== "bundle")}>{newer ? "Replace" : version ? "Erase" : "Approve"}{n}</button>
        <button className="btn btn-sm btn-ghost" disabled={busy} title={newer ? `Leave ${theirs} as it is` : undefined} onClick={() => decide(ids, "rejected", true)}>{newer || version ? "Keep" : "Reject"}{n}</button>
      </>
    );
    if (st.some(undoable)) return <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => decide(ids, "pending", true)}>Undo{n}</button>;
    return null;
  };

  const draw = (r: Row) => {
    if (r.t === "more") return (
      <tr key={`m${r.key}`} className="rv-more"><td /><td /><td colSpan={5}><button className="link-btn small" onClick={() => setLimits((l) => ({ ...l, [r.key]: (l[r.key] ?? PAGE) + PAGE * 5 }))}>Show more ({formatCount(r.left)} left)</button></td></tr>
    );
    const on = r.ids.length > 0 && r.ids.every((id) => ticked.has(id));
    const common = { onClick: (e: ReactMouseEvent) => onRow(e, r), onContextMenu: (e: ReactMouseEvent) => menuFor(e, r) };
    if (r.t === "routine") return (
      <tr key={r.key} className="routine-group" {...common}>
        <td className="sel-col">{box(r, "Tick this routine's changes")}</td>
        <td colSpan={5}><span className="ellipsis" title={r.routine?.sentence}><b>{r.routine ? r.routine.name : "No longer in a routine"}</b>{r.routine && <span className="muted"> · {r.routine.sentence}</span>}</span></td>
        <td className="rv-act">{r.routine && <button className="btn btn-sm btn-ghost" onClick={() => { store.setFocusRoutine(r.routine!.id); store.go("routines"); }}>Edit routine</button>}</td>
      </tr>
    );
    if (r.t === "bundle") return (
      <tr key={r.key} className={`rv-row ${on ? "sel" : ""}`} {...common}>
        <td className="sel-col">{box(r, "Tick the small folders")}</td>
        <td><span className="tag">Small</span></td>
        <td colSpan={2}><div className="rv-cell">{chev(r.key)}<span className="rv-path"><b>{plural(r.views.length, "small folder")}</b><span className="muted">{smallLabel(small).replace("Under", "under")} each</span></span></div></td>
        <td className="right nowrap">{formatCount(r.ids.length)}</td>
        <td className="right nowrap">{formatBytes(r.bytes)}</td>
        <td className="rv-act">{buttons(r, null)}</td>
      </tr>
    );
    const g = r.v.g;
    const pad = { paddingLeft: r.depth * 18 };
    if (r.t === "file") {
      const f = r.f;
      const why = f.note ?? f.reason;
      return (
        <tr key={r.key} className={`rv-file ${on ? "sel" : ""}`} {...common}>
          <td className="sel-col">{box(r, r.label)}</td>
          <td />
          <td><div className="rv-cell" style={pad}><span className="rv-gap" /><span className="ellipsis" title={join(g.folder, f.name)}>{r.label}</span>{openBtn(locationId, join(g.folder, f.name), name)}</div></td>
          <td><div className="rv-cell"><span className="ellipsis muted" title={why ?? join(g.other_folder, f.other ?? f.name)}>{why ?? f.other ?? ""}</span>{g.other_location_id && openBtn(g.other_location_id, join(g.other_folder, f.other ?? f.name), g.other_name)}</div></td>
          <td className="right small nowrap">{status === "" && <span className={`status status-${f.status}`}>{f.status === "pending" ? "Waiting" : actionStatusLabel(f.status)}</span>}{f.status === "done" && status !== "" && <span className="muted" title={formatDate(f.updated_at)}>{formatDate(f.updated_at).split(" ")[0]}</span>}</td>
          <td className="right nowrap">{formatBytes(f.size)}</td>
          <td className="rv-act">{buttons(r, g)}</td>
        </tr>
      );
    }
    if (r.t === "sub") return (
      <tr key={r.key} className={`rv-row ${on ? "sel" : ""}`} {...common}>
        <td className="sel-col">{box(r, r.name)}</td>
        <td />
        <td><div className="rv-cell" style={pad}>{chev(r.key)}<span className="ellipsis" title={r.name}>{r.name}</span>{openBtn(locationId, join(g.folder, r.name), name)}</div></td>
        <td />
        <td className="right nowrap">{formatCount(r.ids.length)}</td>
        <td className="right nowrap">{formatBytes(r.bytes)}</td>
        <td className="rv-act">{buttons(r, g)}</td>
      </tr>
    );
    const full = r.v.files.length === g.files.length;
    const turn = swappable(part(r));
    const kind = change(g);
    const faults = r.v.files.filter((f) => f.fault);
    const likely = g.kind === "delete" && g.proof === "likely";
    return (
      <tr key={r.key} className={`rv-row ${on ? "sel" : ""}`} {...common}>
        <td className="sel-col">{box(r, g.folder || "Top of the drive")}</td>
        <td><span className={`tag tag-${g.kind}`} title={g.reason || undefined}>{CHANGE[kind] ?? kind}</span></td>
        <td><div className="rv-cell" style={pad}>{chev(r.key)}{path(g.folder)}{full && g.whole && !(g.same && likely) && <span className={`rv-mark ${g.same ? "same" : ""}`} title={g.same ? "Both folders hold exactly the same files" : "Every file in this folder is also on the other side; the folder there holds more, or other names"}>{g.same ? "identical" : "whole folder"}</span>}{likely && <span className="rv-mark" title="Same size, start and end. Both are read in full before anything is erased.">likely the same</span>}{faults.length > 0 && <span className="rv-mark warn" title={[...new Set(faults.map((f) => f.note ?? ""))].slice(0, 6).join("\n")}>{FAULT[faults[0].fault!] ?? "check again"}</span>}{openBtn(locationId, g.folder, name)}</div></td>
        <td><div className="rv-cell">{g.other_name && <span className="rv-drive" title={g.kind === "delete" || g.kind === "release" ? "The copy that stays" : "Where it comes from"}>{g.other_name}</span>}{path(g.other_folder)}{turn.length > 0 && <button type="button" className="rv-open" disabled={busy} aria-label="Keep the other one" title={`Keep the one on ${name}, erase this one`} onClick={() => swap(part(r))}><svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinejoin="round" strokeLinecap="round" aria-hidden="true"><path d="M2.5 5.5h10M10 3l2.5 2.5L10 8M13.5 10.5h-10M6 8l-2.5 2.5L6 13" /></svg></button>}{g.other_location_id && openBtn(g.other_location_id, g.other_folder, g.other_name)}</div></td>
        <td className="right nowrap" title={g.folder_files > 0 ? `${formatCount(r.v.files.length)} of the ${formatCount(g.folder_files)} files in this folder` : undefined}>{formatCount(r.v.files.length)}{g.folder_files > r.v.files.length && <span className="muted"> / {formatCount(g.folder_files)}</span>}</td>
        <td className="right nowrap">{formatBytes(r.v.bytes)}</td>
        <td className="rv-act">{buttons(r, g)}</td>
      </tr>
    );
  };

  // --- filters in use, as tokens
  const kinds = [...new Set((folders ?? []).map(change))];
  const drives = new Map((folders ?? []).filter((g) => g.other_location_id).map((g) => [g.other_location_id, g.other_name]));
  const families = [...new Set((folders ?? []).flatMap((g) => g.files.map((f) => f.family)))];
  const tokens = [
    { key: "c", text: narrow.changes.map((k) => CHANGE[k] ?? k).join(", "), clear: { ...narrow, changes: [] } },
    { key: "o", text: narrow.others.map((o) => drives.get(o) ?? "?").join(", "), clear: { ...narrow, others: [] } },
    { key: "f", text: narrow.families.map((f) => FAMILY_LABEL[f]).join(", "), clear: { ...narrow, families: [] } },
  ].filter((t) => t.text);
  const opt = (key: string, label: string, on: boolean, click: () => void) => <button key={key} type="button" className={`fopt ${on ? "on" : ""}`} aria-pressed={on} onClick={click}>{label}</button>;
  const some = chosen.length > 0;

  return (
    <div className="subpanel review" ref={root} tabIndex={-1} onKeyDown={onKey}>
      <div className="rv-top">
        <div className="findbar" ref={bar}>
          <div className="findbox">
            {tokens.map((t) => (
              <span key={t.key} className="ftoken"><button type="button" className="ftoken-text" onClick={() => setPanel(true)}>{t.text}</button><button type="button" className="ftoken-x" aria-label="Remove this filter" onClick={() => setNarrow(t.clear)}>×</button></span>
            ))}
            <input ref={input} value={text} placeholder="Folder or file name" title="Ctrl+F" onChange={(e) => setText(e.target.value)} onKeyDown={(e) => { if (e.key === "Backspace" && !text && tokens.length) setNarrow(tokens[tokens.length - 1].clear); }} />
            {(text || tokens.length > 0) && <button type="button" className="findbox-btn" onClick={() => { setText(""); setNarrow(NOTHING); }}>Clear</button>}
            <button type="button" className={`findbox-btn filter ${panel ? "on" : ""}`} aria-expanded={panel} onClick={() => setPanel((p) => !p)}>Filter <span aria-hidden="true">▾</span></button>
          </div>
          {panel && (
            <div className="fpanel" role="dialog" aria-label="Filters">
              <span className="fpanel-l">Change</span>
              <div>{kinds.map((k) => opt(k, CHANGE[k] ?? k, narrow.changes.includes(k), () => setNarrow({ ...narrow, changes: flip(narrow.changes, k) })))}</div>
              <span className="fpanel-l">Other drive</span>
              <div>{[...drives].map(([id, n]) => opt(id, n, narrow.others.includes(id), () => setNarrow({ ...narrow, others: flip(narrow.others, id) })))}</div>
              <span className="fpanel-l">Kind</span>
              <div>{families.map((f) => opt(f, FAMILY_LABEL[f], narrow.families.includes(f), () => setNarrow({ ...narrow, families: flip(narrow.families, f) })))}</div>
            </div>
          )}
        </div>
        <label className="rv-pick" title="Folders smaller than this share one row, decided together"><span>Small folders</span>
          <select value={small} onChange={(e) => { const v = Number(e.target.value); setSmall(v); localStorage.setItem(SMALL_KEY, String(v)); }}>{SMALL.map((s) => <option key={s} value={s}>{smallLabel(s)}</option>)}</select>
        </label>
        <label className="rv-pick"><span>Show</span>
          <select value={status} onChange={(e) => setStatus(e.target.value as ActionStatus | "")}>{STATUSES.map((s) => <option key={s.value} value={s.value}>{s.label}</option>)}</select>
        </label>
      </div>
      <div className={`rv-bar ${some ? "on" : ""}`}>
        <span className="small">
          {some ? <><b>{plural(chosen.length, "file")}</b> ticked in {plural(chosenFolders, "folder")} · {formatBytes(chosenBytes)}</> : <span className="muted">{plural(views.length, "folder")} · {plural(all, "file")} · {formatBytes(totalBytes)}</span>}
        </span>
        <span className="rv-bulk">
          {some && <button className="btn btn-sm btn-ghost" title="Esc" onClick={() => setTicked(new Set())}>Clear</button>}
          {status === "void" && all > 0 && <button className="btn btn-sm btn-ghost" disabled={busy} title="Take them off this list; no file is touched" onClick={() => void act(() => api.clearVoid(locationId))}>Clear the list</button>}
          {chosen.some((id) => undoable(info.get(id)!.f.status)) && <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => decide(chosen, "pending", false)}>Undo</button>}
          <button className="btn btn-sm" disabled={busy || !chosen.some((id) => undecided(info.get(id)!.f.status))} onClick={() => decide(chosen, "rejected", false)}>Reject ticked</button>
          <button className="btn btn-sm btn-primary" disabled={busy || !chosen.some((id) => undecided(info.get(id)!.f.status))} onClick={() => decide(chosen, "approved", false)}>Approve ticked</button>
        </span>
      </div>
      {folders === null ? (
        <div className="small muted">Loading…</div>
      ) : rows.length === 0 ? (
        <Empty title={folders.length > 0 ? "No match" : status === "pending" ? "Nothing waiting for this drive" : "Nothing here"} />
      ) : (
        <table className="table compact review-table">
          <thead>
            <tr>
              <th className="sel-col"><input type="checkbox" aria-label="Tick everything shown" title="Everything shown (Ctrl+A)" checked={all > 0 && chosen.length === all} ref={(el) => { if (el) el.indeterminate = some && chosen.length < all; }} onChange={() => (chosen.length === all ? setTicked(new Set()) : set([...info.keys()], true))} /></th>
              <Th col="change" s={sorter}>Change</Th>
              <Th col="folder" s={sorter}>On {name}</Th>
              <Th col="other" s={sorter}>Stays on / from</Th>
              <Th col="files" s={sorter} className="right">Files</Th>
              <Th col="size" s={sorter} className="right">Size</Th>
              <th />
            </tr>
          </thead>
          <tbody>{rows.map(draw)}</tbody>
        </table>
      )}
      {ctx.menu}
    </div>
  );
}
