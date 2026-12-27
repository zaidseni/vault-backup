import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type MouseEvent as ReactMouseEvent } from "react";
import { api, errorText, type ActionStatus, type Family, type ReviewFile, type DriveRoom, type ReviewFolder, type Routine } from "../api";
import { actionStatusLabel, formatBytes, formatCount, formatDate } from "../format";
import { locationById, type Store } from "../store";
import { onControl, sortBy, Th, useContextMenu, useSort, type MenuItem } from "./desk";
import { FAMILY_LABEL } from "./FindBar";
import { folderLinks } from "./folders";
import KeepSelect, { driveChoice, keptText, Rooms, shortName, type Choice } from "./KeepOn";
import { Empty } from "./ui";

/* The review: one list for all drives, one row per folder with every drive it
   is on, so a folder that sits on two is one decision. "Keep on" says which
   drive keeps it. Open a row to tick single files; a row's controls then act
   on the ticked ones. Small folders share one row. */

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

interface Narrow { changes: string[]; drives: string[]; families: Family[] }
const NOTHING: Narrow = { changes: [], drives: [], families: [] };

const change = (g: ReviewFolder) => (g.proof === "in_way" ? "in_way" : g.kind === "delete" && g.proof === "different" ? "version" : g.kind);
const CHANGE: Record<string, string> = { duplicate: "Duplicate", copy: "Copy", move: "Move", replace: "Replace", delete: "Erase", version: "Not a copy", release: "Release", conflict: "Vault newer", in_way: "In the way" };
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
/** Where a change that is not about duplicates leaves the file, and where it is now. */
const ends = (g: ReviewFolder) => (g.kind === "delete" || g.kind === "release" ? g.places[1] : g.places[0]);
const now = (g: ReviewFolder) => (g.kind === "copy" && g.proof !== "in_way" || g.kind === "move" ? g.places.slice(1) : g.places);

export default function Review({ store, status, setStatus, routines, busy, act }: {
  store: Store;
  status: ActionStatus | "";
  setStatus: (s: ActionStatus | "") => void;
  routines: Routine[];
  busy: boolean;
  act: (fn: () => Promise<unknown>) => Promise<void>;
}) {
  const [folders, setFolders] = useState<ReviewFolder[] | null>(null);
  const [rooms, setRooms] = useState<DriveRoom[]>([]);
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
      const r = await api.reviewFolders(status);
      if (n === asked.current) { setFolders(r.folders); setRooms(r.rooms); }
    } catch (e) {
      store.toast(errorText(e), "error");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [status]);
  useEffect(() => { void load(); }, [load, store.plan]);
  useEffect(() => { setTicked(new Set()); setLimits({}); anchor.current = null; }, [status]);
  // Asked for from another page: that drive's part of the list.
  useEffect(() => {
    if (!store.focusVault) return;
    setText("");
    setNarrow({ ...NOTHING, drives: [store.focusVault] });
    store.setFocusVault(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [store.focusVault]);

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
      if (narrow.drives.length && !g.places.some((p) => narrow.drives.includes(p.location_id))) continue;
      const above = g.places.map((p) => `${p.folder}/ `).join("").toLowerCase();
      const files = words.length === 0 && narrow.families.length === 0 ? g.files : g.files.filter((f) => {
        if (narrow.families.length && !narrow.families.includes(f.family)) return false;
        const hay = `${above}${f.name} ${f.names.join(" ")}`.toLowerCase();
        return words.every((w) => hay.includes(w));
      });
      if (files.length) out.push({ g, files, ids: files.map((f) => f.id), bytes: files.reduce((s, f) => s + f.size, 0) });
    }
    return out;
  }, [folders, text, narrow]);

  const sorted = useMemo(() => sortBy(views, sorter.sort, {
    folder: (v) => v.g.places[0].folder,
    on: (v) => now(v.g).map((p) => p.name).join(" "),
    keep: (v) => (v.g.kind === "duplicate" ? v.g.places[v.g.stays]?.name : ends(v.g)?.name),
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
  /** Every change behind these decisions. */
  const full = (ids: number[]) => ids.flatMap((id) => [id, ...(info.get(id)?.f.more ?? [])]);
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
    if (left > 0) store.toast(`${plural(left, "file")} left for you: decide ${left === 1 ? "it on its" : "each on its"} own row.`, "info");
    if (go.length === 0) return;
    void act(() => api.setActionsStatus(full(go), to)).then(() => set(go, false));
  };
  /** May this row's button approve a careful change? A copy with another name
      takes the name with it: that is said file by file, not for a folder. */
  const mine = (r: Row, ids: number[]) => {
    if (r.t === "file") return true;
    if (r.t !== "folder" && r.t !== "sub") return false;
    return r.v.g.kind !== "duplicate" || ids.length === 1 || (open.has(r.key) && ids.every((id) => ticked.has(id)));
  };
  /** Duplicates among them that can still be decided. */
  const movable = (ids: number[]) => ids.filter((id) => {
    const x = info.get(id);
    return !!x && x.g.kind === "duplicate" && x.f.status !== "done" && x.f.status !== "void";
  });
  const keep = (ids: number[], drive: string | null, folder: string | null, name: string) => {
    void act(async () => {
      const t = keptText(await api.keepOn(full(ids), drive, folder), name, status === "pending" ? "" : "Approve under Show: Waiting.");
      store.toast(t.text, t.kind);
    }).then(() => set(ids, false));
  };
  const keepAll = (ids: number[]) => void act(() => api.setActionsStatus(full(ids), "rejected")).then(() => set(ids, false));
  /** Bytes a vault still has to get to keep all of these. */
  const need = (ids: number[], drive: string) => ids.reduce((s, id) => { const x = info.get(id)!; return x.g.places.some((p) => p.location_id === drive) ? s : s + x.f.size; }, 0);
  const pick = (ids: number[], value: string, g: ReviewFolder | null) => {
    if (value === "all") keepAll(ids);
    else if (value === "best") keep(ids, null, null, "The recommended drive");
    else {
      const p = value.startsWith("#") ? g?.places[Number(value.slice(1))] : undefined;
      const id = p?.location_id ?? value;
      const twice = !!p && g!.places.filter((x) => x.location_id === id).length > 1;
      keep(ids, id, twice ? p!.folder : null, p?.name ?? rooms.find((r) => r.location_id === id)?.name ?? "The drive");
    }
  };
  const EVERY: Choice = { value: "all", label: "All of them, erase nothing" };
  /** The choices for one row: where the files are, then the other vaults. */
  const choices = (ids: number[], g: ReviewFolder): Choice[] => [
    ...g.places.map((p, i) => {
      const twin = g.places.find((x) => x !== p && x.location_id === p.location_id);
      const s = twin && shortName(p.folder, twin.folder);
      return { value: `#${i}`, label: `${p.name}${s ? ` › ${s.name}${s.hint ? ` in ${s.hint}` : ""}` : ""}${p.coming ? " (copied first)" : i === g.recommended ? " (recommended)" : ""}` };
    }),
    ...rooms.filter((r) => !g.places.some((p) => p.location_id === r.location_id)).map((r) => driveChoice(r, need(ids, r.location_id))),
    EVERY,
  ];
  /** For many rows at once. */
  const many = (ids: number[]): Choice[] => [{ value: "best", label: "The recommended drive" }, ...rooms.map((r) => driveChoice(r, need(ids, r.location_id))), EVERY];
  /** The menu of a row; null where there is nothing to choose. */
  const keeper = (r: Row, g: ReviewFolder | null) => {
    const own = movable(r.ids);
    if (!own.length) return null;
    const ids = movable(part(r));
    const files = own.map((id) => info.get(id)!);
    const same = <T,>(of: (x: (typeof files)[number]) => T): T | null => (files.every((x) => of(x) === of(files[0])) ? of(files[0]) : null);
    const kept = files.every((x) => x.f.status === "rejected");
    const value = kept ? "all" : g ? `#${same((x) => x.f.stays) ?? -1}` : same((x) => x.g.places[x.f.stays]?.location_id) ?? "";
    const coming = !!g && !kept && !!g.places[same((x) => x.f.stays) ?? -1]?.coming;
    return <KeepSelect value={value} placeholder="Mixed" choices={g ? choices(ids, g) : many(ids)} disabled={busy || !ids.length} title={coming ? "Copied there and read back first; only then the old ones go to the trash" : kept ? "Every copy stays" : "The others go to their drive's trash, once you approve"} onPick={(v) => pick(ids, v, g)} />;
  };
  const reveal = (loc: string, rel: string) => api.revealIn(loc, rel).catch((e) => store.toast(errorText(e), "error"));
  const online = (loc: string) => !!locationById(store, loc)?.online;

  /** The files a row's buttons act on: the ticked ones when only some are. */
  const part = (r: Row) => {
    const t = r.ids.filter((id) => ticked.has(id));
    return t.length > 0 && t.length < r.ids.length ? t : r.ids;
  };

  /** A row's path in one of its places. */
  const at = (r: Row, g: ReviewFolder, i: number) => join(g.places[i].folder, r.t === "file" ? r.f.names[i] ?? r.f.name : r.t === "sub" ? r.name : "");

  const menuFor = (e: ReactMouseEvent, r: Row) => {
    if (r.t === "more") return;
    // Right-click on a ticked row speaks for everything ticked, else for the row.
    const wide = r.ids.every((id) => ticked.has(id)) && chosen.length > r.ids.length;
    const ids = wide ? chosen : part(r);
    const has = (p: (s: string) => boolean) => ids.some((id) => p(info.get(id)?.f.status ?? ""));
    const n = ids.length > 1 ? ` ${formatCount(ids.length)}` : "";
    const g = r.t === "folder" || r.t === "sub" || r.t === "file" ? r.v.g : null;
    const own = !wide && mine(r, ids);
    const items: MenuItem[] = [
      { label: `Approve${n}`, primary: true, disabled: busy || !has(undecided), onClick: () => decide(ids, "approved", own) },
      { label: `Reject${n}`, disabled: busy || !has(undecided), onClick: () => decide(ids, "rejected", own) },
      { label: `Undo${n}`, disabled: busy || !has(undoable), onClick: () => decide(ids, "pending", own) },
    ];
    const dups = movable(ids);
    if (dups.length) {
      const one = wide ? null : g;
      items.push("-", ...(one ? choices(dups, one) : many(dups)).map((c) => ({ label: `Keep on ${c.label}`.replace("on All of them", "all of them").replace("on The rec", "on the rec"), disabled: busy || c.disabled, onClick: () => pick(dups, c.value, one) })));
    }
    if (g) {
      items.push("-", ...g.places.filter((p) => !p.coming).map((p) => ({ label: `Open on ${p.name}`, disabled: !online(p.location_id), onClick: () => reveal(p.location_id, at(r, g, g.places.indexOf(p))) })));
      items.push(...folderLinks(store, at(r, g, 0)));
      items.push({ label: "Copy path", onClick: () => void navigator.clipboard?.writeText(`${locationById(store, g.places[0].location_id)?.root_path.replace(/\\$/, "") ?? ""}\\${at(r, g, 0).replace(/\//g, "\\")}`) });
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
  const path = (g: ReviewFolder) => {
    const rel = g.places[0].folder;
    const cut = rel.lastIndexOf("/");
    return <span className="rv-path" title={g.places.map((p) => `${p.name}: ${p.folder || "top of the drive"}`).join("\n")}><b>{rel ? rel.slice(cut + 1) : "Top of the drive"}</b>{cut > 0 && <span className="rv-dim"><bdi>{rel.slice(0, cut)}</bdi></span>}</span>;
  };
  /** The drives a row's files are on now. */
  const on = (g: ReviewFolder) => {
    const names = new Map<string, number>();
    for (const p of now(g)) if (!p.coming) names.set(p.name, (names.get(p.name) ?? 0) + 1);
    const text = [...names].map(([n, x]) => (x > 1 ? `${n} ×${x}` : n)).join(", ");
    return <span className="ellipsis" title={g.places.filter((p) => !p.coming).map((p) => `${p.name}: ${p.folder || "top of the drive"}`).join("\n")}>{text}</span>;
  };
  const chev = (key: string) => <button type="button" className="rv-chev" aria-expanded={open.has(key)} aria-label={open.has(key) ? "Close" : "Open"} onClick={() => toggle(key)}><span className={`chev ${open.has(key) ? "open" : ""}`}>▶</span></button>;
  const buttons = (r: Row, g: ReviewFolder | null) => {
    const ids = part(r);
    const st = ids.map((id) => info.get(id)?.f.status ?? "");
    const n = ids.length < r.ids.length ? ` ${formatCount(ids.length)}` : "";
    const inWay = g?.proof === "in_way";
    const newer = g?.kind === "conflict" || inWay;
    const version = g?.kind === "delete" && g.proof === "different";
    const name = g?.places[0].name ?? "the drive";
    const theirs = inWay ? `a different file on ${name}` : "the vault's newer copy";
    if (st.some(undecided)) return (
      <>
        <button className={`btn btn-sm ${newer || version ? "danger" : ""}`} disabled={busy} title={newer ? `Replace ${theirs}; it goes to the trash first` : version ? `Erase the version on ${name}; it goes to the trash` : undefined} onClick={() => decide(ids, "approved", mine(r, ids))}>{newer ? "Replace" : version ? "Erase" : "Approve"}{n}</button>
        <button className="btn btn-sm btn-ghost" disabled={busy} title={newer ? `Leave ${theirs} as it is` : undefined} onClick={() => decide(ids, "rejected", true)}>{newer || version ? "Keep" : "Reject"}{n}</button>
      </>
    );
    if (st.some(undoable)) return <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => decide(ids, "pending", true)}>Undo{n}</button>;
    return null;
  };

  const draw = (r: Row) => {
    if (r.t === "more") return (
      <tr key={`m${r.key}`} className="rv-more"><td /><td colSpan={6}><button className="link-btn small" onClick={() => setLimits((l) => ({ ...l, [r.key]: (l[r.key] ?? PAGE) + PAGE * 5 }))}>Show more ({formatCount(r.left)} left)</button></td></tr>
    );
    const sel = r.ids.length > 0 && r.ids.every((id) => ticked.has(id));
    const common = { onClick: (e: ReactMouseEvent) => onRow(e, r), onContextMenu: (e: ReactMouseEvent) => menuFor(e, r) };
    if (r.t === "routine") return (
      <tr key={r.key} className="routine-group" {...common}>
        <td className="sel-col">{box(r, "Tick this routine's changes")}</td>
        <td colSpan={5}><span className="ellipsis" title={r.routine?.sentence}><b>{r.routine ? r.routine.name : "No longer in a routine"}</b>{r.routine && <span className="muted"> · {r.routine.sentence}</span>}</span></td>
        <td className="rv-act">{r.routine && <button className="btn btn-sm btn-ghost" onClick={() => { store.setFocusRoutine(r.routine!.id); store.planPage("map"); }}>Edit routine</button>}</td>
      </tr>
    );
    if (r.t === "bundle") return (
      <tr key={r.key} className={`rv-row ${sel ? "sel" : ""}`} {...common}>
        <td className="sel-col">{box(r, "Tick the small folders")}</td>
        <td colSpan={2}><div className="rv-cell">{chev(r.key)}<span className="rv-path"><b>{plural(r.views.length, "small folder")}</b><span className="muted">{smallLabel(small).replace("Under", "under")} each</span></span></div></td>
        <td>{keeper(r, null)}</td>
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
        <tr key={r.key} className={`rv-file ${sel ? "sel" : ""}`} {...common}>
          <td className="sel-col">{box(r, r.label)}</td>
          <td colSpan={2}><div className="rv-cell" style={pad}><span className="rv-gap" /><span className="ellipsis" title={g.places.map((p, i) => `${p.name}: ${at(r, g, i)}`).join("\n")}>{r.label}{why && <span className="muted small"> · {why}</span>}</span>{g.places.map((p, i) => !p.coming && openBtn(p.location_id, at(r, g, i), p.name))}</div></td>
          <td className={f.stays !== g.stays ? "" : "rv-quiet"}>{keeper(r, g)}</td>
          <td className="right small nowrap">{status === "" && <span className={`status status-${f.status}`}>{f.status === "pending" ? "Waiting" : actionStatusLabel(f.status)}</span>}{f.status === "done" && status !== "" && <span className="muted" title={formatDate(f.updated_at)}>{formatDate(f.updated_at).split(" ")[0]}</span>}</td>
          <td className="right nowrap">{formatBytes(f.size)}</td>
          <td className="rv-act">{buttons(r, g)}</td>
        </tr>
      );
    }
    if (r.t === "sub") return (
      <tr key={r.key} className={`rv-row ${sel ? "sel" : ""}`} {...common}>
        <td className="sel-col">{box(r, r.name)}</td>
        <td colSpan={2}><div className="rv-cell" style={pad}>{chev(r.key)}<span className="ellipsis" title={r.name}>{r.name}</span></div></td>
        <td className="rv-quiet">{keeper(r, g)}</td>
        <td className="right nowrap">{formatCount(r.ids.length)}</td>
        <td className="right nowrap">{formatBytes(r.bytes)}</td>
        <td className="rv-act">{buttons(r, g)}</td>
      </tr>
    );
    const every = r.v.files.length === g.files.length;
    const kind = change(g);
    const faults = r.v.files.filter((f) => f.fault);
    const likely = g.kind === "duplicate" && g.proof === "likely";
    const most = Math.max(0, ...g.places.map((p) => p.files));
    const goal = ends(g);
    return (
      <Fragment key={r.key}>
        <tr className={`rv-row ${sel ? "sel" : ""}`} {...common}>
          <td className="sel-col">{box(r, g.places[0].folder || "Top of the drive")}</td>
          <td><div className="rv-cell" style={pad}>{chev(r.key)}{g.kind !== "duplicate" && <span className={`tag tag-${g.kind}`} title={g.reason || undefined}>{CHANGE[kind] ?? kind}</span>}{path(g)}{every && g.whole && !(g.same && likely) && <span className={`rv-mark ${g.same ? "same" : ""}`} title={g.same ? "These folders hold exactly the same files" : "One of these folders holds nothing else; another holds more, or has other names"}>{g.same ? "identical" : "whole folder"}</span>}{likely && <span className="rv-mark" title="Same size, start and end. Both are read in full before anything is erased.">likely the same</span>}{faults.length > 0 && <span className="rv-mark warn" title={[...new Set(faults.map((f) => f.note ?? ""))].slice(0, 6).join("\n")}>{FAULT[faults[0].fault!] ?? "check again"}</span>}</div></td>
          <td className="small">{on(g)}</td>
          <td>{g.kind === "duplicate" ? keeper(r, g) ?? <span className="small muted">{g.places[g.stays]?.name}</span> : goal && <span className="small ellipsis" title={`${goal.name}: ${goal.folder || "top of the drive"}`}>{kind === "version" ? `${goal.name}'s version` : goal.name}</span>}</td>
          <td className="right nowrap" title={g.places.filter((p) => p.files > 0).map((p) => `${p.name}: ${formatCount(p.files)} files in the folder`).join("\n") || undefined}>{formatCount(r.v.files.length)}{most > r.v.files.length && <span className="muted"> / {formatCount(most)}</span>}</td>
          <td className="right nowrap">{formatBytes(r.v.bytes)}</td>
          <td className="rv-act">{buttons(r, g)}</td>
        </tr>
        {open.has(r.key) && (
          <tr className="rv-places">
            <td />
            <td colSpan={6}>
              <div className="dup-paths" style={{ marginLeft: r.depth * 18 + 22 }}>
                {g.places.map((p, i) => (
                  <Fragment key={i}>
                    <span className="muted">{p.name}</span>
                    <span className="dup-path">{p.folder || "Top of the drive"}{p.coming && <span className="muted small"> · copied there first</span>}</span>
                    {p.coming ? <span /> : openBtn(p.location_id, p.folder, p.name)}
                  </Fragment>
                ))}
              </div>
            </td>
          </tr>
        )}
      </Fragment>
    );
  };

  // --- filters in use, as tokens
  const kinds = [...new Set((folders ?? []).map(change))];
  const drives = new Map((folders ?? []).flatMap((g) => g.places.map((p) => [p.location_id, p.name] as const)));
  const families = [...new Set((folders ?? []).flatMap((g) => g.files.map((f) => f.family)))];
  const tokens = [
    { key: "c", text: narrow.changes.map((k) => CHANGE[k] ?? k).join(", "), clear: { ...narrow, changes: [] } },
    { key: "o", text: narrow.drives.map((d) => drives.get(d) ?? locationById(store, d)?.name ?? "?").join(", "), clear: { ...narrow, drives: [] } },
    { key: "f", text: narrow.families.map((f) => FAMILY_LABEL[f]).join(", "), clear: { ...narrow, families: [] } },
  ].filter((t) => t.text);
  const opt = (key: string, label: string, on: boolean, click: () => void) => <button key={key} type="button" className={`fopt ${on ? "on" : ""}`} aria-pressed={on} onClick={click}>{label}</button>;
  const some = chosen.length > 0;
  /** The bar speaks for the ticked files, or for everything shown. */
  const target = some ? chosen : [...info.keys()];
  const waiting = target.some((id) => undecided(info.get(id)!.f.status));
  const dups = some ? movable(chosen) : [];

  return (
    <div className="subpanel review" ref={root} tabIndex={-1} onKeyDown={onKey}>
      <Rooms rooms={rooms} />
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
              <span className="fpanel-l">Drive</span>
              <div>{[...drives].map(([id, n]) => opt(id, n, narrow.drives.includes(id), () => setNarrow({ ...narrow, drives: flip(narrow.drives, id) })))}</div>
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
          {status === "void" && all > 0 && <button className="btn btn-sm btn-ghost" disabled={busy} title="Take them off this list; no file is touched" onClick={() => void act(() => api.clearVoid())}>Clear the list</button>}
          {chosen.some((id) => undoable(info.get(id)!.f.status)) && <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => decide(chosen, "pending", false)}>Undo</button>}
          {dups.length > 0 && <KeepSelect value="" placeholder="Keep on…" choices={many(dups)} disabled={busy} title={`Which drive keeps the ${plural(dups.length, "ticked duplicate")}`} onPick={(v) => pick(dups, v, null)} />}
          {(some || waiting) && <button className="btn btn-sm" disabled={busy || !waiting} title={some ? undefined : "Everything shown: nothing is copied or erased"} onClick={() => decide(target, "rejected", false)}>Reject {some ? "ticked" : "all"}</button>}
          {(some || waiting) && <button className="btn btn-sm btn-primary" disabled={busy || !waiting} title={some ? undefined : "Everything shown but the careful ones: a newer copy on the vault, a different file in the way, or the erase of another version"} onClick={() => decide(target, "approved", false)}>Approve {some ? "ticked" : "all"}</button>}
        </span>
      </div>
      {folders === null ? (
        <div className="small muted">Loading…</div>
      ) : rows.length === 0 ? (
        <Empty title={folders.length > 0 ? "No match" : status === "pending" ? "Nothing waiting" : "Nothing here"} />
      ) : (
        <table className="table compact review-table">
          <thead>
            <tr>
              <th className="sel-col"><input type="checkbox" aria-label="Tick everything shown" title="Everything shown (Ctrl+A)" checked={all > 0 && chosen.length === all} ref={(el) => { if (el) el.indeterminate = some && chosen.length < all; }} onChange={() => (chosen.length === all ? setTicked(new Set()) : set([...info.keys()], true))} /></th>
              <Th col="folder" s={sorter}>Folder</Th>
              <Th col="on" s={sorter} title="The drives that have it now">On</Th>
              <Th col="keep" s={sorter} title="The drive that has it afterwards. Of duplicates the other copies go to the trash">Keep on</Th>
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
