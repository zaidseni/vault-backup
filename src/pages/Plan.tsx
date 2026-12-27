import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { api, errorText, type ActionStatus, type Board, type Family, type FolderVault, type Recommendation, type Routine, type RoutineInput, type RoutineStats, type TidySort } from "../api";
import { dayLabel, formatBytes, formatCount } from "../format";
import { locationById, PC, type PlanTab, type Store } from "../store";
import { list, nFiles } from "../components/folders";
import Icon, { kindIcon, type IconName } from "../components/icons";
import { Maker, Sheet, Top } from "../components/parts";
import Review from "../components/Review";
import Routines, { DRAFT_KEY, Editor, FAMILIES, TemplatePicker, toInput, triggerWords } from "./Routines";

/* Plan: where files come from, what they are, and where they go. The cards in
   the middle are the routines, read from the top; the first that fits a file
   decides. Every change is saved at once and can be taken back. */

const OTHER = "other", SKIP = "skip";
const FEW = 9;
const TABS: { key: PlanTab; label: string; title: string }[] = [
  { key: "map", label: "Map", title: "From, what, to" },
  { key: "rules", label: "All rules", title: "The same cards as a list, with backup days, removed ones and your own copy jobs" },
  { key: "changes", label: "Every change", title: "Each file that would be copied, replaced or erased. You decide here too" },
];
const FOLDERS = ["Pictures", "Videos", "Movies", "Music", "Documents", "Software", "Others", "Unprocessed"];

const isCard = (r: Routine) => r.action.kind === "keep" || r.action.kind === "skip" || r.action.kind === "prefer";
/** What a card is about, to find the second copy that belongs to it. */
function about(r: { scope: Routine["scope"]; match: Routine["match"] }): string {
  const m = Object.entries(r.match).filter(([, v]) => v !== null && v !== false && v !== "" && !(Array.isArray(v) && v.length === 0)).sort(([a], [b]) => a.localeCompare(b));
  return JSON.stringify([r.scope.folder_kind === "any" ? "" : r.scope.folder.toLowerCase(), r.scope.folder_kind ?? "any", m]);
}
/** How the planner reads them: what is left out first, wherever it stands in
    the list, then the cards with a place, then the mere preferences. */
const rank = (r: Routine) => (r.action.kind === "skip" ? 0 : r.action.kind === "prefer" ? 2 : 1);
const TINT: [string, string[], string[], string[]][] = [
  ["photos", ["photos"], ["pictures"], ["photos", "screenshots", "received", "wallpapers", "graphics"]],
  ["videos", ["video"], ["videos", "movies"], ["films", "series", "anime", "clips", "received_videos", "recordings"]],
  ["music", ["audio"], ["music"], ["songs", "albums", "audiobooks", "podcasts", "voice"]],
  ["docs", ["documents"], ["documents"], ["finance", "contracts", "personal", "health", "studies", "work", "manuals", "books"]],
];
function tint(r: Routine): string {
  const kinds = r.match.kinds ?? [], sorts = r.match.sorts ?? [], top = r.scope.folder.split("/")[0].toLowerCase();
  for (const [c, k, f, s] of TINT) if (sorts.length > 0 ? sorts.every((x) => s.includes(x)) : kinds.length > 0 ? kinds.every((x) => k.includes(x)) : f.includes(top)) return c;
  return "rest";
}
const when = (r: Routine): IconName => (r.action.kind === "skip" ? "skip" : r.trigger.kind === "backup_days" ? "clock" : r.trigger.kind === "manual" ? "hand" : r.trigger.kind === "at_time" ? "clock" : "plug");

export default function Plan({ store }: { store: Store }) {
  const tab = store.planTab;
  const [routines, setRoutines] = useState<Routine[]>([]);
  const [busy, setBusy] = useState(false);
  const [filter, setFilter] = useState<ActionStatus | "">("pending");
  useEffect(() => { if (tab === "changes") api.listRoutines().then(setRoutines).catch(() => {}); }, [tab]);
  const act = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try { await fn(); await store.refreshPlan(); } catch (e) { store.toast(errorText(e), "error"); } finally { setBusy(false); }
  };
  const vaults = store.locations.some((l) => l.kind === "vault");
  return (
    <>
      <Top title="Plan" store={store}>
        <div className="segmented">{TABS.map((t) => <button key={t.key} className={tab === t.key ? "active" : ""} title={t.title} onClick={() => store.planPage(t.key)}>{t.label}</button>)}</div>
      </Top>
      <div className="v-body">
        {tab === "map" ? <TheMap store={store} /> : tab === "rules" ? <Routines store={store} />
          : vaults ? <Review store={store} status={filter} setStatus={setFilter} routines={routines} busy={busy} act={act} />
          : <div className="v-card v-note">Add a vault first. Then every change it would get is listed here.</div>}
      </div>
    </>
  );
}

interface Wire { d: string; color: string; width: number; on: boolean; dash?: string }

function TheMap({ store }: { store: Store }) {
  const [all, setAll] = useState<Routine[] | null>(null);
  const [stats, setStats] = useState<Record<string, RoutineStats>>({});
  const [board, setBoard] = useState<Board | null>(null);
  const [rec, setRec] = useState<Recommendation | null>(null);
  const [assigned, setAssigned] = useState<FolderVault[]>([]);
  const [sorts, setSorts] = useState<TidySort[]>([]);
  const [sel, setSel] = useState<string>("");
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const [adding, setAdding] = useState(false);
  const [templates, setTemplates] = useState(false);
  const [editing, setEditing] = useState<RoutineInput | null>(null);
  const [undo, setUndo] = useState<{ text: string; run: () => Promise<unknown> } | null>(null);
  const key = `${store.locations.map((l) => `${l.id}:${l.kind}:${l.online}:${l.last_scan ?? ""}`).join("|")}/${store.plan?.done ?? 0}/${store.plan?.approved ?? 0}/${store.plan?.pending ?? 0}`;

  const load = useCallback(async () => {
    try { setAll(await api.listRoutines()); } catch (e) { store.toast(errorText(e), "error"); setAll((a) => a ?? []); }
    api.board().then(setBoard).catch(() => {});
    api.routineStats().then((s) => setStats(Object.fromEntries(s.map((x) => [x.id, x])))).catch(() => {});
    api.folderVaults().then(setAssigned).catch(() => {});
    api.recommendation().then(setRec).catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useEffect(() => { void load(); }, [key, load]);
  useEffect(() => { api.tidyView().then((v) => setSorts(v.sorts)).catch(() => {}); }, []);
  // A card to open, or a draft, handed over by another page.
  useEffect(() => {
    if (!store.focusRoutine || !all) return;
    const r = all.find((x) => x.id === store.focusRoutine);
    if (r) { setSel(r.id); setEditing(toInput(r)); }
    store.setFocusRoutine(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [store.focusRoutine, all]);
  useEffect(() => {
    const raw = sessionStorage.getItem(DRAFT_KEY);
    if (!raw) return;
    sessionStorage.removeItem(DRAFT_KEY);
    try { setEditing(JSON.parse(raw) as RoutineInput); } catch { /* a stale draft */ }
  }, []);
  useEffect(() => {
    if (!undo) return;
    const t = window.setTimeout(() => setUndo(null), 12_000);
    return () => window.clearTimeout(t);
  }, [undo]);

  /** Save something; `back` undoes it. */
  const change = async (text: string, fn: () => Promise<unknown>, back?: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
      setUndo(back ? { text, run: back } : null);
      if (!back) store.toast(text, "success");
      return true;
    } catch (e) {
      store.toast(errorText(e), "error");
      return false;
    } finally {
      await load();
      await store.refreshPlan().catch(() => {});
      setBusy(false);
    }
  };

  const flows = board?.flows ?? [];
  const vaults = store.locations.filter((l) => l.kind === "vault" && !l.retired_vault);
  const clouds = store.locations.filter((l) => l.kind === "cloud");
  const on = useMemo(() => (all ?? []).filter((r) => r.status === "active" || r.status === "paused"), [all]);
  const main = on.filter(isCard);
  const clouded = on.filter((r) => r.action.kind === "cloud" && r.status === "active");
  const second = (r: Routine) => (r.action.kind === "skip" ? undefined : clouded.find((c) => about(c) === about(r)));
  const attached = new Set(main.map((r) => second(r)?.id).filter(Boolean));
  /** Other cards about the same files, from other drives: one second copy serves all. */
  const sharing = (r: Routine) => main.filter((c) => c.id !== r.id && c.action.kind !== "skip" && about(c) === about(r));
  /** A second copy that is not for this card to change. */
  const kept = (r: Routine, twin: Routine) => twin.id.startsWith("builtin:") || sharing(r).length > 0;
  const cards = on.filter((r) => isCard(r) || (r.action.kind === "cloud" && !attached.has(r.id))).sort((a, b) => rank(a) - rank(b));
  const skips = cards.filter((r) => rank(r) === 0).length;
  const rest = on.length - cards.length - attached.size;
  const suggested = (all ?? []).filter((r) => r.status === "suggested");
  const shown = more || cards.length <= FEW + 1 ? cards : [...cards.slice(0, FEW), ...cards.slice(FEW).filter((r) => r.id === sel)];
  const card = cards.find((r) => r.id === sel);
  const picked = card ? card.id : sel === OTHER || cards.length === 0 ? OTHER : cards[0].id;
  const shownCard = card ?? (picked === OTHER ? undefined : cards[0]);

  const save = (r: Routine, patch: Partial<RoutineInput>, text: string) => {
    const before = toInput(r), twin = second(r);
    const next = { ...before, ...patch };
    const files = about({ scope: { ...r.scope, ...next.scope }, match: { ...next.match } });
    const follows = twin && files !== about(r) ? twin : undefined;
    let made: Routine | null = null;
    // Another moment, or asking or not: what was approved for it is asked again.
    const agreed = (patch.trigger || (patch.ask_first !== undefined && patch.ask_first !== r.ask_first)) ? flows.filter((f) => f.routine_id === r.id).reduce((n, f) => n + f.approved, 0) : 0;
    return change(agreed > 0 ? `${text}. ${nFiles(agreed)} you had approved ${agreed === 1 ? "waits" : "wait"} for your yes again` : text, async () => {
      await api.saveRoutine(next);
      // The second copy stays about the same files.
      if (!follows) return;
      const copy = { ...toInput(follows), scope: { ...next.scope, location_id: null, location_kind: "vault" }, match: next.match };
      if (!kept(r, follows)) await api.saveRoutine(copy);
      else if (!clouded.some((c) => about(c) === files)) made = await api.saveRoutine({ ...copy, id: undefined, name: `${next.name}, second copy` });
    }, async () => {
      await api.saveRoutine(before);
      if (made) await api.deleteRoutine(made.id);
      else if (follows && !kept(r, follows)) await api.saveRoutine(toInput(follows));
    });
  };
  const goTo = (r: Routine, to: string) => {
    if (r.action.kind === "cloud") return;
    if (clouds.some((c) => c.id === to)) return void cloud(r, true);
    if (to === SKIP) return void save(r, { action: { kind: "skip" }, ask_first: false }, `${r.name}: left out`);
    if (to === "assigned") return void save(r, { action: { ...r.action, kind: r.action.kind === "prefer" ? "prefer" : "keep", target: "assigned", target_location_id: null }, ask_first: r.action.kind === "skip" ? true : r.ask_first }, `${r.name}: by folder`);
    void save(r, { action: { ...r.action, kind: r.action.kind === "prefer" ? "prefer" : "keep", target: "named", target_location_id: to }, ask_first: r.action.kind === "skip" ? true : r.ask_first }, `${r.name} goes to ${locationById(store, to)?.name ?? "the vault"}`);
  };
  const cloud = (r: Routine, yes: boolean) => {
    const twin = second(r);
    if (yes === !!twin || r.action.kind === "skip") return;
    const others = sharing(r).map((c) => c.name);
    if (!yes) return void change(`${list([r.name, ...others])}: no second copy. What is in the cloud stays`, () => api.setRoutineStatus(twin!.id, "dismissed"), () => api.setRoutineStatus(twin!.id, "active"));
    let made: Routine | null = null;
    const old = (all ?? []).find((c) => c.action.kind === "cloud" && c.status !== "active" && about(c) === about(r));
    void change(`${r.name}: second copy in the cloud`, async () => {
      if (old) await api.setRoutineStatus(old.id, "active");
      else made = await api.saveRoutine({ name: `${r.name}, second copy`, scope: { ...r.scope, location_id: null, location_kind: "vault" }, match: r.match, action: { kind: "cloud" }, trigger: { kind: "connected" }, ask_first: r.ask_first });
    }, async () => { if (old) await api.setRoutineStatus(old.id, old.status); else if (made) await api.deleteRoutine(made.id); });
  };
  const reorder = (wanted: string[]) => {
    const before = cards.map((r) => r.id);
    const ids = wanted.map((id) => cards.find((c) => c.id === id)!).sort((a, b) => rank(a) - rank(b)).map((r) => r.id);
    if (ids.join() === before.join()) return;
    void change("Order changed", () => api.reorderRoutines(ids), () => api.reorderRoutines(before));
  };
  const add = (input: RoutineInput) => {
    setAdding(false);
    let made: Routine | null = null;
    void change(`${input.name} added at the top`, async () => {
      made = await api.saveRoutine(input);
      await api.reorderRoutines([made.id]);
      setSel(made.id);
    }, async () => { if (made) await api.deleteRoutine(made.id); });
  };
  const remove = (r: Routine) => {
    const own = second(r), twin = own && !kept(r, own) ? own : undefined;
    void change(`${r.name} removed`, async () => { await api.setRoutineStatus(r.id, "dismissed"); if (twin) await api.setRoutineStatus(twin.id, "dismissed"); }, async () => { await api.setRoutineStatus(r.id, r.status); if (twin) await api.setRoutineStatus(twin.id, "active"); });
  };

  // ------------------------------------------------------------- the map
  const pcs = new Set(store.computers.map((c) => c.id));
  const from = [...store.locations.filter((l) => l.kind === "device" || l.kind === "staging").map((l) => ({ id: l.id, name: l.name, icon: kindIcon(l.kind), online: l.online })), { id: PC, name: "This computer", icon: "pc" as IconName, online: true }];
  const source = (id: string) => (pcs.has(id) ? PC : id);
  const of = (r: Routine | undefined) => flows.filter((f) => (r ? f.routine_id === r.id : f.routine_id === null || !cards.some((c) => c.id === f.routine_id)));
  /** Sources a card listens to, even when nothing waits. */
  const heard = (r: Routine) => from.filter((s) => { const l = locationById(store, s.id); return !!l && (r.scope.location_id ? r.scope.location_id === l.id : !r.scope.location_kind || r.scope.location_kind === "any" || r.scope.location_kind === l.kind); }).map((s) => s.id);
  const targets = (r: Routine): string[] => {
    if (r.action.kind === "skip") return [SKIP];
    if (r.action.kind === "cloud") return clouds.map((c) => c.id);
    if (r.action.target_location_id) return [r.action.target_location_id];
    const by = r.scope.folder_kind === "top" ? assigned.find((a) => a.folder.toLowerCase() === r.scope.folder.toLowerCase())?.location_id : null;
    if (by) return [by];
    const live = [...new Set(of(r).map((f) => f.to))];
    return live.length > 0 ? live : vaults.map((v) => v.id);
  };
  const box = useRef<HTMLDivElement>(null);
  const [wires, setWires] = useState<Wire[]>([]);
  const [pull, setPull] = useState<{ id: string; x: number; y: number; over: string | null } | null>(null);
  const [drag, setDrag] = useState<{ id: string; before: string | null } | null>(null);
  const moved = useRef(false);

  const draw = () => {
    const m = box.current;
    if (!m) return;
    const r0 = m.getBoundingClientRect();
    const at = (attr: string, id: string, right: boolean): [number, number] | null => {
      const e = [...m.querySelectorAll<HTMLElement>(`[data-${attr}]`)].find((x) => x.getAttribute(`data-${attr}`) === id);
      if (!e) return null;
      const b = e.getBoundingClientRect();
      return [Math.round((right ? b.right : b.left) - r0.left), Math.round(b.top + b.height / 2 - r0.top)];
    };
    const curve = (a: [number, number], b: [number, number]) => { const d = Math.max(30, (b[0] - a[0]) / 2); return `M${a[0]} ${a[1]}C${a[0] + d} ${a[1]} ${b[0] - d} ${b[1]} ${b[0]} ${b[1]}`; };
    const most = Math.max(1, ...flows.map((f) => f.bytes));
    const thick = (bytes: number) => (bytes > 0 ? Math.max(2, Math.min(12, 12 * Math.sqrt(bytes / most))) : 1.5);
    const out: Wire[] = [];
    const line = (a: ReturnType<typeof at>, b: ReturnType<typeof at>, color: string, bytes: number, lit: boolean, dash?: string) => { if (a && b) out.push({ d: curve(a, b), color: `var(--${color})`, width: thick(bytes), on: lit, dash }); };
    for (const r of [...shown, undefined]) {
      const id = r?.id ?? OTHER, lit = picked === id, c = r ? tint(r) : "rest", mine = of(r);
      if (r?.status === "paused") continue;
      const sum = (k: (f: (typeof mine)[number]) => string) => { const s: Record<string, number> = {}; for (const f of mine) s[k(f)] = (s[k(f)] ?? 0) + f.bytes; return s; };
      const ins = sum((f) => source(f.from)), outs = sum((f) => f.to);
      for (const s of new Set([...(r ? heard(r) : []), ...Object.keys(ins)])) line(at("src", s, true), at("card", id, false), c, ins[s] ?? 0, lit);
      for (const t of new Set([...(r ? targets(r) : []), ...Object.keys(outs)])) line(at("card", id, true), at("dst", t, false), c, outs[t] ?? 0, lit, t === SKIP ? "2 9" : undefined);
      if (r && second(r)) for (const t of clouds) line(at("card", id, true), at("dst", t.id, false), c, 0, lit, "6 6");
    }
    if (pull) { const a = at("card", pull.id, true); if (a) out.push({ d: curve(a, [pull.x - r0.left, pull.y - r0.top]), color: "var(--accent)", width: 3, on: true }); }
    setWires((w) => (JSON.stringify(w) === JSON.stringify(out) ? w : out));
  };
  useLayoutEffect(draw);
  const again = useRef(draw);
  again.current = draw;
  const loaded = all !== null;
  useEffect(() => {
    if (!box.current) return;
    const o = new ResizeObserver(() => again.current());
    o.observe(box.current);
    return () => o.disconnect();
  }, [loaded]);

  /** Follow the pointer until it is let go; Esc or a lost pointer gives up. */
  const follow = (move: (e: PointerEvent) => void, end: (kept: boolean) => void) => {
    const stop = (kept: boolean) => { window.removeEventListener("pointermove", move); window.removeEventListener("pointerup", up); window.removeEventListener("pointercancel", off); window.removeEventListener("keydown", key); end(kept); };
    const up = () => stop(true), off = () => stop(false), key = (e: KeyboardEvent) => { if (e.key === "Escape") stop(false); };
    window.addEventListener("pointermove", move); window.addEventListener("pointerup", up); window.addEventListener("pointercancel", off); window.addEventListener("keydown", key);
  };
  const startPull = (e: React.PointerEvent, r: Routine) => {
    if (e.button !== 0 || busy) return;
    e.preventDefault(); e.stopPropagation();
    setSel(r.id);
    let over: string | null = null;
    setPull({ id: r.id, x: e.clientX, y: e.clientY, over });
    follow((ev) => {
      over = (document.elementFromPoint(ev.clientX, ev.clientY) as HTMLElement | null)?.closest<HTMLElement>("[data-dst]")?.dataset.dst ?? null;
      setPull({ id: r.id, x: ev.clientX, y: ev.clientY, over });
    }, (kept) => { setPull(null); if (kept && over) goTo(r, over); });
  };
  const startDrag = (e: React.PointerEvent, r: Routine) => {
    if (rank(r) === 0 || e.button !== 0 || busy || (e.target as HTMLElement).closest(".v-port")) return;
    const y0 = e.clientY;
    let before: string | null | undefined;
    moved.current = false;
    follow((ev) => {
      if (before === undefined && Math.abs(ev.clientY - y0) < 6) return;
      const next = [...(box.current?.querySelectorAll<HTMLElement>("[data-drag]") ?? [])].find((x) => { const b = x.getBoundingClientRect(); return ev.clientY < b.top + b.height / 2; });
      before = next?.dataset.drag ?? null;
      setDrag({ id: r.id, before });
    }, (kept) => {
      setDrag(null);
      if (before === undefined) return;
      moved.current = true;
      window.setTimeout(() => { moved.current = false; });
      if (!kept || before === r.id) return;
      const ids = cards.map((c) => c.id).filter((id) => id !== r.id);
      // Below the last one that shows: right after it, not after the hidden ones.
      const last = shown.filter((c) => c.id !== r.id).map((c) => c.id).pop();
      ids.splice(before ? ids.indexOf(before) : last ? ids.indexOf(last) + 1 : ids.length, 0, r.id);
      reorder(ids);
    });
  };
  const nudge = (e: React.KeyboardEvent, r: Routine) => {
    if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setSel(r.id); return; }
    if (!e.altKey || (e.key !== "ArrowUp" && e.key !== "ArrowDown")) return;
    e.preventDefault();
    const ids = cards.map((c) => c.id), i = ids.indexOf(r.id), j = i + (e.key === "ArrowUp" ? -1 : 1);
    if (busy || i < skips || j < skips || j >= ids.length) return;
    [ids[i], ids[j]] = [ids[j], ids[i]];
    setSel(r.id);
    reorder(ids);
  };

  const sub = (r: Routine) => {
    const st = stats[r.id];
    if (r.paused_reason) return `Off: ${r.paused_reason}`;
    if (r.status === "paused") return "Paused";
    if (!st) return "…";
    if (r.action.kind === "skip") return `${formatCount(st.files)} left out`;
    if (st.files === 0) return "Nothing now";
    return st.waiting_files > 0 ? `${nFiles(st.waiting_files)}, ${formatBytes(st.waiting_bytes)}` : `${formatCount(st.files)}, all safe`;
  };
  const rests = of(undefined);
  const amount = (id: string) => flows.filter((f) => source(f.from) === id).reduce((n, f) => ({ files: n.files + f.files, bytes: n.bytes + f.bytes }), { files: 0, bytes: 0 });

  if (!all) return <p className="v-dim">Reading…</p>;
  return (
    <>
      {suggested.length > 0 && (
        <div className="v-card v-list" style={{ marginBottom: 14 }}>
          {suggested.slice(0, more ? undefined : 4).map((r) => (
            <div key={r.id} className="v-sug" title={[r.sentence, r.reason].filter(Boolean).join("\n")}>
              <Maker by={r.maker === "claude" ? "claude" : "app"} />
              <span className="ellipsis grow"><b>{r.maker === "claude" ? r.name : `${r.scope.folder} on ${r.scope_name}`}</b> <span className="muted">{r.maker === "claude" ? r.sentence : `to ${r.target_name ?? "a vault"}`}</span></span>
              <button className="v-quiet" disabled={busy} title={r.maker === "claude" ? "Nothing changes" : "Never back this folder up"} onClick={() => void change(r.maker === "claude" ? "Not added" : `${r.scope.folder} on ${r.scope_name} is left out`, () => api.dismissSuggestion(r.id))}>{r.maker === "claude" ? "No" : "Leave out"}</button>
              <button className="v-quiet" disabled={busy} onClick={() => setEditing(toInput(r))}>Edit</button>
              <button className="v-btn go" disabled={busy || (r.action.target === "named" && !r.action.target_location_id)} onClick={() => { setSel(r.id); void change("Added to the plan", () => api.acceptCard(r.id)); }}>Accept</button>
            </div>
          ))}
          {suggested.length > 4 && !more && <button className="v-quiet" onClick={() => setMore(true)}>{suggested.length - 4} more suggestions</button>}
        </div>
      )}
      {undo && <div className="v-card v-sug" role="status" style={{ marginBottom: 14, borderTop: undefined }}><Icon n="ok" /><span className="grow">{undo.text}</span><button className="v-btn" disabled={busy} onClick={() => { const u = undo; setUndo(null); void change("Taken back", u.run); }}>Undo</button></div>}
      <div className="v-split">
        <div className="v-card v-mapwrap">
          <div className="v-map" ref={box}>
            <svg className="wires" aria-hidden="true">{[...wires].sort((a, b) => Number(a.on) - Number(b.on)).map((w, i) => <path key={i} d={w.d} fill="none" stroke={w.color} strokeWidth={w.width} strokeLinecap="round" strokeDasharray={w.dash} opacity={w.on ? 0.85 : 0.22} />)}</svg>
            <div className="v-colw">
              <h3>From</h3>
              <div className="v-col ends">
                {from.map((s) => { const a = amount(s.id); return (
                  <button key={s.id} data-src={s.id} className="v-node" title={s.id === PC ? "Its files are chosen by you, in Files" : s.name} onClick={() => store.show({ filter: "all", place: s.id, path: null, query: "" })}><Icon n={s.icon} /><span><b>{s.name}</b><small>{a.files > 0 ? formatBytes(a.bytes) : s.online ? "Nothing waits" : "Away"}</small></span></button>
                ); })}
              </div>
            </div>
            <div className="v-colw">
              <h3 title="What is left out comes first, always. Then the first card that fits a file decides">What, first match wins</h3>
              <div className="v-col">
                {shown.map((r) => {
                  const n = cards.indexOf(r) + 1 - skips, c = tint(r), out = rank(r) === 0;
                  return (
                    <div key={r.id} data-card={r.id} data-drag={out ? undefined : r.id} tabIndex={0} role="button" aria-pressed={picked === r.id} title={`${r.sentence}\n${out ? "Always first: no other card takes these files" : "Drag to reorder (Alt+↑ ↓)"}`}
                      className={`v-node kind ${picked === r.id ? "on" : ""} ${drag?.id === r.id ? "drag" : ""} ${drag && drag.id !== r.id && drag.before === r.id ? "over" : ""} ${r.status === "paused" || r.paused_reason ? "paused" : ""}`}
                      onPointerDown={(e) => startDrag(e, r)} onKeyDown={(e) => nudge(e, r)} onClick={() => { if (!moved.current) setSel(r.id); }}>
                      <span style={{ color: "var(--muted)", width: 14, display: "flex", marginRight: -4 }}>{!out && <Icon n="grip" />}</span>
                      <span className="v-num" style={{ background: `var(--${out ? "rest" : c})` }}>{out ? <Icon n="skip" size={13} /> : n}</span>
                      <span><b>{r.name}</b><small>{sub(r)}</small></span>
                      <span className="v-when" data-tip={`${r.action.kind === "skip" ? "Left out" : triggerWords(r)}${r.ask_first && r.action.kind !== "skip" ? ", asks first" : ""}`}><Icon n={when(r)} /></span>
                      {r.action.kind !== "cloud" && <span className="v-port" style={{ borderColor: `var(--${c})` }} title="Drag to a drive" onPointerDown={(e) => startPull(e, r)} />}
                    </div>
                  );
                })}
                {cards.length > shown.length && <button className="v-quiet" onClick={() => setMore(true)}>{cards.length - shown.length} more</button>}
                <div data-card={OTHER} tabIndex={0} role="button" aria-pressed={picked === OTHER} className={`v-node kind last ${picked === OTHER ? "on" : ""} ${drag && drag.before === null ? "over" : ""}`} title="What no card fits goes to the vault of its folder" onClick={() => setSel(OTHER)} onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); setSel(OTHER); } }}>
                  <span className="v-num" style={{ background: "var(--rest)" }}><Icon n="any" size={13} /></span>
                  <span><b>Everything else</b><small>{rests.length > 0 ? `${nFiles(rests.reduce((n, f) => n + f.files, 0))}, ${formatBytes(rests.reduce((n, f) => n + f.bytes, 0))}` : "Nothing waits"}</small></span>
                </div>
                <button className="v-add" onClick={() => setAdding(true)}>+ Add a kind</button>
                {rest > 0 && <button className="v-quiet" title="Rules that clean up or copy at a set time" onClick={() => store.planPage("rules")}>{rest} other rule{rest === 1 ? "" : "s"}</button>}
              </div>
            </div>
            <div className="v-colw">
              <h3>To</h3>
              <div className="v-col ends">
                {[...vaults, ...clouds].map((l) => <button key={l.id} data-dst={l.id} className={`v-node ${pull?.over === l.id ? "drop" : ""}`} title={l.kind === "cloud" ? "A second copy of what is on a vault" : l.name} onClick={() => store.show({ filter: "all", place: l.id, path: null, query: "" })}><Icon n={kindIcon(l.kind)} /><span><b>{l.name}</b><small>{l.kind === "cloud" ? "Second copy" : l.online ? `${formatBytes(l.free_bytes)} free` : "Away"}</small></span></button>)}
                <div data-dst={SKIP} className={`v-node ${pull?.over === SKIP ? "drop" : ""}`} title="Files that stay where they are and are never backed up"><Icon n="skip" /><span><b>Leave out</b></span></div>
              </div>
            </div>
          </div>
          <Soon store={store} rec={rec} cards={cards} />
        </div>
        <aside className="v-card v-panel">
          {shownCard ? <Card key={shownCard.id} store={store} r={shownCard} sorts={sorts} busy={busy} second={!!second(shownCard)} save={save} goTo={goTo} cloud={cloud} remove={remove} edit={() => setEditing(toInput(shownCard))} vaults={vaults} clouds={clouds}
              pause={() => void change(shownCard.status === "paused" ? `${shownCard.name} is on` : `${shownCard.name} is paused`, () => api.setRoutineStatus(shownCard.id, shownCard.status === "paused" ? "active" : "paused"), () => api.setRoutineStatus(shownCard.id, shownCard.status))}
              run={() => void change("Started", async () => { const res = await api.runRoutine(shownCard.id); store.toast(res.message, res.approved > 0 ? "success" : "info"); })} waiting={stats[shownCard.id]?.waiting_files ?? 0} />
            : <Else assigned={assigned} vaults={vaults} busy={busy} set={(folder, id) => { const old = assigned.find((a) => a.folder === folder)?.location_id ?? null; void change(id ? `New files in ${folder} go to ${locationById(store, id)?.name}` : `${folder}: the vault with the most room`, () => api.setFolderVault(folder, id), () => api.setFolderVault(folder, old)); }} />}
        </aside>
      </div>
      {adding && <AddCard sorts={sorts} close={() => setAdding(false)} add={add} templates={() => { setAdding(false); setTemplates(true); }} />}
      {templates && <TemplatePicker store={store} close={() => setTemplates(false)} pick={(i) => { setTemplates(false); setEditing(i); }} />}
      {editing && <Editor store={store} input={editing} busy={busy} close={() => setEditing(null)} save={async (i) => { if (await change("Saved", async () => { const r = await api.saveRoutine(i); setSel(r.id); })) setEditing(null); }} />}
    </>
  );
}

function Else({ assigned, vaults, busy, set }: { assigned: FolderVault[]; vaults: Store["locations"]; busy: boolean; set: (folder: string, id: string | null) => void }) {
  return (
    <>
      <h2>Everything else</h2>
      <p title="Files that are on another vault already are not moved">What no card fits goes by its folder.</p>
      {assigned.map((a) => (
        <label key={a.folder} className="v-copy"><span className="ellipsis" style={{ width: 92 }}>{a.folder}</span>
          <select className="grow" value={a.location_id ?? ""} disabled={busy} onChange={(e) => set(a.folder, e.target.value || null)}><option value="">Most room</option>{vaults.map((v) => <option key={v.id} value={v.id}>{v.name}</option>)}</select>
        </label>
      ))}
    </>
  );
}

function Card({ store, r, sorts, busy, second, waiting, vaults, clouds, save, goTo, cloud, pause, remove, edit, run }: {
  store: Store; r: Routine; sorts: TidySort[]; busy: boolean; second: boolean; waiting: number; vaults: Store["locations"]; clouds: Store["locations"];
  save: (r: Routine, patch: Partial<RoutineInput>, text: string) => Promise<boolean>; goTo: (r: Routine, to: string) => void; cloud: (r: Routine, yes: boolean) => void; pause: () => void; remove: (r: Routine) => void; edit: () => void; run: () => void;
}) {
  const [name, setName] = useState(r.name);
  useEffect(() => setName(r.name), [r.name]);
  const rename = () => { const n = name.trim(); if (!n) setName(r.name); else if (n !== r.name) void save(r, { name: n }, `Now called ${n}`); };
  const kinds = r.match.kinds ?? [], chosen = r.match.sorts ?? [];
  const skip = r.action.kind === "skip";
  const only = r.action.kind === "cloud";
  const turn = <T,>(l: T[], x: T) => (l.includes(x) ? l.filter((y) => y !== x) : [...l, x]);
  const to = skip ? SKIP : r.action.target_location_id ?? "assigned";
  const folder = r.scope.folder_kind === "any" || !r.scope.folder ? "" : r.scope.folder_kind === "top" && FOLDERS.includes(r.scope.folder) ? r.scope.folder : "*";
  const moments = [["connected", "Plugged in", "As soon as the drives are there"], ["backup_days", "Backup days", "On the Sundays you chose under All rules"], ["manual", "By hand", "Only when you press Back up"]] as const;
  const extra = [r.match.name && "name", (r.match.min_bytes != null || r.match.max_bytes != null) && "size", (r.match.older_than_days || r.match.newer_than_days || r.match.modified_after || r.match.modified_before) && "age", r.match.extensions?.length && "file type", r.match.copies && "copies", r.match.excludes?.length && "exceptions"].filter((x): x is string => !!x);
  const sources = store.locations.filter((l) => l.kind === "device" || l.kind === "staging");
  const from = r.scope.location_id ?? r.scope.location_kind ?? "any";
  return (
    <>
      <div className="row nowrap"><input className="inline grow" style={{ fontWeight: 650, fontSize: 16, minWidth: 0 }} aria-label="Name" value={name} disabled={busy} onChange={(e) => setName(e.target.value)} onBlur={rename} onKeyDown={(e) => { if (e.key === "Enter") e.currentTarget.blur(); }} />{r.maker !== "you" && <Maker by={r.maker} />}</div>
      <h4 title="Nothing chosen: every kind">Kinds</h4>
      <div className="v-chips">
        {FAMILIES.map((f) => <button key={f.key} className={`v-chip s ${kinds.includes(f.key) ? "on" : ""}`} aria-pressed={kinds.includes(f.key)} disabled={busy} onClick={() => void save(r, { match: { ...r.match, kinds: turn<Family | string>(kinds, f.key) as string[] } }, `${r.name}: kinds changed`)}>{f.label}</button>)}
      </div>
      <h4 title="Smaller groups the app tells apart by itself, by name and folder">Only</h4>
      <div className="v-chips">
        {chosen.map((k) => <button key={k} className="v-chip s on" disabled={busy} title="Take off" onClick={() => void save(r, { match: { ...r.match, sorts: turn(chosen, k) } }, `${r.name}: changed`)}>{sorts.find((s) => s.key === k)?.label ?? k} ×</button>)}
        <select className="inline" style={{ maxWidth: 140 }} value="" disabled={busy} aria-label="Add a group" onChange={(e) => e.target.value && void save(r, { match: { ...r.match, sorts: [...chosen, e.target.value] } }, `${r.name}: changed`)}>
          <option value="">{chosen.length > 0 ? "Add…" : "Choose…"}</option>
          {FOLDERS.map((f) => { const l = sorts.filter((s) => s.folder.startsWith(`${f}/`) && !chosen.includes(s.key)); return l.length > 0 && <optgroup key={f} label={f}>{l.map((s) => <option key={s.key} value={s.key}>{s.label}</option>)}</optgroup>; })}
        </select>
      </div>
      <h4>From</h4>
      <div className="row nowrap">
        <select value={folder} disabled={busy} aria-label="Folder" onChange={(e) => e.target.value !== "*" && void save(r, { scope: { ...r.scope, folder: e.target.value, folder_kind: e.target.value ? "top" : "any", recursive: true } }, `${r.name}: ${e.target.value || "any folder"}`)}>
          <option value="">Any folder</option>{FOLDERS.map((f) => <option key={f} value={f}>{f}</option>)}{folder === "*" && <option value="*">{r.scope.folder}</option>}
        </select>
        {!only && <select value={from} disabled={busy} aria-label="Drive" onChange={(e) => { const l = locationById(store, e.target.value); void save(r, { scope: { ...r.scope, location_id: l ? l.id : null, location_kind: l ? null : e.target.value } }, `${r.name}: from ${l?.name ?? (e.target.value === "device" ? "any device" : "any drive")}`); }}>
          <option value="device">Any device</option><option value="any">Any drive</option>{["staging", "vault", "cloud"].includes(from) && <option value={from}>{from === "staging" ? "Staging" : from}</option>}{sources.map((l) => <option key={l.id} value={l.id}>{l.name}</option>)}{r.scope.location_id && !sources.some((l) => l.id === r.scope.location_id) && <option value={r.scope.location_id}>{r.scope_name}</option>}
        </select>}
      </div>
      {extra.length > 0 && <button className="link-btn small" style={{ alignSelf: "start", marginTop: 6 }} onClick={edit}>Also by {list(extra)}</button>}
      {only ? <p style={{ marginTop: 14 }}>A second copy in {clouds[0]?.name ?? "the cloud"} of what is on a vault.</p> : (
        <>
          <h4>Goes to</h4>
          <div className="v-pick">
            {vaults.map((v) => <button key={v.id} className={to === v.id ? "on" : ""} aria-pressed={to === v.id} disabled={busy} onClick={() => goTo(r, v.id)}><Icon n="vault" />{v.name}</button>)}
            <button className={to === "assigned" ? "on" : ""} aria-pressed={to === "assigned"} disabled={busy} title="The vault of its folder, else the one with the most room" onClick={() => goTo(r, "assigned")}><Icon n="files" />{r.action.target === "free_space" ? "Most room" : "By folder"}</button>
            <button className={skip ? "on" : ""} aria-pressed={skip} disabled={busy} title="Never backed up. Copies already on a vault stay" onClick={() => goTo(r, SKIP)}><Icon n="skip" />Leave out</button>
          </div>
        </>
      )}
      {!skip && !only && clouds.length > 0 && <label className="v-sw" style={{ marginTop: 6 }}><input type="checkbox" checked={second} disabled={busy} onChange={(e) => cloud(r, e.target.checked)} />Second copy in {clouds[0].name}</label>}
      {!skip && (
        <>
          <h4>When</h4>
          <div className="v-seg">{moments.map(([k, l, t]) => <button key={k} className={r.trigger.kind === k ? "on" : ""} aria-pressed={r.trigger.kind === k} title={t} disabled={busy} onClick={() => r.trigger.kind !== k && void save(r, { trigger: { kind: k } }, `${r.name}: ${l.toLowerCase()}`)}>{l}</button>)}</div>
          {!moments.some(([k]) => k === r.trigger.kind) && <span className="v-dim" style={{ marginTop: 6 }}>Now: {triggerWords(r)}</span>}
          <label className="v-sw" style={{ marginTop: 6 }} title="Off: it copies by itself. Replacing or erasing always asks"><input type="checkbox" checked={r.ask_first} disabled={busy} onChange={(e) => void save(r, { ask_first: e.target.checked }, e.target.checked ? `${r.name} asks first` : `${r.name} copies by itself`)} />Ask me first</label>
        </>
      )}
      {!skip && waiting > 0 && r.status === "active" && <button className="v-btn go" disabled={busy || !!r.paused_reason} onClick={run}>Back up {nFiles(waiting)}</button>}
      <div className="v-foot-links"><button className="v-quiet" disabled={busy} onClick={pause}>{r.status === "paused" ? "Turn on" : "Pause"}</button><button className="v-quiet" disabled={busy} title="It can be restored under All rules" onClick={() => remove(r)}>Remove</button><button className="v-quiet" disabled={busy} title="Name, size, age, exceptions, with a preview" onClick={edit}>All settings</button></div>
    </>
  );
}

const card = (name: string, match: RoutineInput["match"]): RoutineInput => ({ name, enabled: true, scope: { location_kind: "device", folder_kind: "any", folder: "", recursive: true }, match, action: { kind: "keep", target: "assigned" }, trigger: { kind: "connected" }, ask_first: true });

function AddCard({ sorts, close, add, templates }: { sorts: TidySort[]; close: () => void; add: (i: RoutineInput) => void; templates: () => void }) {
  return (
    <Sheet title="Add a kind" onClose={close} narrow>
      <div className="v-kinds">
        <div><h4>All of a kind</h4><div className="v-chips">{FAMILIES.map((f) => <button key={f.key} className="v-chip" onClick={() => add(card(f.label, { kinds: [f.key] }))}>{f.label}</button>)}<button className="v-chip" title="Over 4 GB" onClick={() => add(card("Big files", { min_bytes: 4 * 1024 ** 3 }))}>Big files</button></div></div>
        {FOLDERS.map((f) => { const l = sorts.filter((s) => s.folder.startsWith(`${f}/`)); return l.length > 0 && <div key={f}><h4>{f}</h4><div className="v-chips">{l.map((s) => <button key={s.key} className="v-chip" title={s.from ? `Like ${s.from}` : undefined} onClick={() => add(card(s.label, { sorts: [s.key] }))}>{s.label}</button>)}</div></div>; })}
        <div><button className="v-quiet" onClick={templates}>By name, size, age or something else…</button></div>
      </div>
    </Sheet>
  );
}

/** What happens next, and what has to be plugged in for it. */
function Soon({ store, rec, cards }: { store: Store; rec: Recommendation | null; cards: Routine[] }) {
  const see = () => store.show({ filter: "wait", place: null, path: null, query: "" });
  const on = cards.filter((r) => r.status === "active" && r.action.kind !== "skip" && !r.paused_reason);
  const names = (k: string) => on.filter((r) => r.trigger.kind === k).map((r) => r.name);
  const targets = store.plan?.targets ?? [];
  const now = targets.filter((t) => t.online).reduce((n, t) => n + t.ready, 0);
  const away = targets.filter((t) => !t.online && t.approved + t.scheduled > 0);
  const day = names("backup_days"), hand = names("manual");
  const next = rec?.backup_day ? "Today" : rec?.next_backup_day ? dayLabel(rec.next_backup_day) : null;
  const items: { icon: IconName; title: string; text: string; run: () => void; now?: boolean }[] = [
    { icon: "plug", title: "Now", text: now > 0 ? `${nFiles(now)}, when you start it` : store.plan?.pending ? `${nFiles(store.plan.pending)} for you to decide` : "Nothing left", run: now > 0 || !store.plan?.pending ? see : () => store.planPage("changes"), now: true },
    ...away.slice(0, 2).map((t) => ({ icon: "vault" as IconName, title: `${t.name} plugged in`, text: nFiles(t.approved + t.scheduled), run: see })),
    ...(next ? [{ icon: "clock" as IconName, title: next, text: day.length > 0 ? list(day.slice(0, 3)) : "Backup day", run: () => store.planPage("rules") }] : []),
    ...(hand.length > 0 ? [{ icon: "hand" as IconName, title: "When you say so", text: list(hand.slice(0, 3)), run: () => store.planPage("rules") }] : []),
  ];
  return (
    <div className="v-soon">
      <h3>Coming up</h3>
      <div className="v-line">{items.slice(0, 4).map((i) => <button key={i.title} className={i.now ? "now" : ""} onClick={i.run}><i><Icon n={i.icon} /></i><b>{i.title}</b><small>{i.text}</small></button>)}</div>
    </div>
  );
}
