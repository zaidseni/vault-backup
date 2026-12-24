import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { api, errorText, type Family, type Recommendation, type Routine, type RoutineInput, type RoutinePreview, type RoutineStats, type RoutineTemplate, type Settings as SettingsData } from "../api";
import { dayLabel, formatBytes, formatCount, formatDate, formatMtime, timeAgo } from "../format";
import { locationById, type Store } from "../store";
import { Empty, Help, KindBadge, OnlineDot, PageHead } from "../components/ui";
import { useContextMenu, type MenuItem } from "../components/desk";
import Jobs from "./Jobs";

/* Routines (design v6): one standing instruction each, read as a sentence
   and kept in an ordered list the planner walks top to bottom. The app
   suggests one per standard folder it finds on a device; you accept, edit
   or leave the folder out. */

const STANDARD = ["Music", "Documents", "Pictures", "Movies", "Videos", "Others", "Unprocessed"];
const FAMILIES: { key: Family; label: string }[] = [
  { key: "photos", label: "Photos" },
  { key: "video", label: "Video" },
  { key: "audio", label: "Audio" },
  { key: "documents", label: "Documents" },
  { key: "archives", label: "Archives" },
  { key: "other", label: "Other" },
];
const MB = 1024 * 1024;

/** Where the Find page leaves a draft for "Save as routine". */
export const DRAFT_KEY = "vb:routine-draft";

const SUNDAYS: { n: number; label: string; title: string }[] = [
  { n: 1, label: "1st", title: "First Sunday of the month" },
  { n: 2, label: "2nd", title: "Second Sunday" },
  { n: 3, label: "3rd", title: "Third Sunday" },
  { n: 4, label: "4th", title: "Fourth Sunday" },
  { n: 5, label: "5th", title: "Fifth Sunday, in the months that have one" },
];

/** Which Sundays the app reminds you to connect a vault; part of this tab because it defines when the loop runs. */
function BackupDays({ store }: { store: Store }) {
  const [settings, setSettings] = useState<SettingsData | null>(null);
  const [rec, setRec] = useState<Recommendation | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api.getSettings().then(setSettings).catch((e) => store.toast(errorText(e), "error"));
    api.recommendation().then(setRec).catch(() => setRec(null));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const toggle = async (n: number) => {
    if (!settings) return;
    const weeks = settings.recommend_weeks.includes(n) ? settings.recommend_weeks.filter((w) => w !== n) : [...settings.recommend_weeks, n].sort();
    const next = { ...settings, recommend_weeks: weeks };
    setSettings(next);
    setBusy(true);
    try {
      setSettings(await api.setSettings(next));
      api.recommendation().then(setRec).catch(() => {});
    } catch (e) {
      store.toast(errorText(e), "error");
      setSettings(await api.getSettings().catch(() => settings));
    } finally {
      setBusy(false);
    }
  };
  if (!settings) return null;
  const chosen = settings.recommend_weeks;
  return (
    <div className="panel">
      <div className="row-between">
        <div className="row"><h3 style={{ margin: 0 }}>Backup days</h3><Help>On these Sundays the app says which vault to connect, with the device or staging drive that holds its waiting files. If the computer is off that day, the reminder comes the next time the app runs that week. Windows notifications for it are switched in Settings → Backing up.</Help></div>
        <span className="small muted">Sundays of the month</span>
      </div>
      <div className="days" role="group" aria-label="Backup Sundays">
        {SUNDAYS.map((s) => (
          <button key={s.n} type="button" className={`day ${chosen.includes(s.n) ? "on" : ""}`} disabled={busy} title={s.title} aria-pressed={chosen.includes(s.n)} onClick={() => toggle(s.n)}>
            <b>{s.label}</b>
            <span>Sun</span>
          </button>
        ))}
      </div>
      <dl className="kv">
        <dt>Next</dt><dd>{rec?.backup_day ? "today" : rec?.next_backup_day ? dayLabel(rec.next_backup_day) : chosen.length === 0 ? <span className="warn">none chosen</span> : "…"}</dd>
        <dt>Last reminder</dt><dd>{settings.last_recommended ? formatDate(settings.last_recommended) : <span className="muted">never</span>}</dd>
      </dl>
      {chosen.length === 0 && <div className="callout warn">No backup day chosen: no reminders. Home still shows what is waiting.</div>}
    </div>
  );
}

// ---------------------------------------------------------------- the page

export default function Routines({ store }: { store: Store }) {
  const [routines, setRoutines] = useState<Routine[] | null>(null);
  const [stats, setStats] = useState<Record<string, RoutineStats>>({});
  const [editing, setEditing] = useState<RoutineInput | null>(null);
  const [picking, setPicking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [showDismissed, setShowDismissed] = useState(false);
  const [showJobs, setShowJobs] = useState(false);
  const ctx = useContextMenu();
  const key = `${store.locations.map((l) => `${l.id}:${l.online}:${l.file_count}`).join("|")}/${store.plan?.done ?? 0}`;

  const load = useCallback(async () => {
    try {
      const rs = await api.listRoutines();
      setRoutines(rs);
      api.routineStats().then((st) => setStats(Object.fromEntries(st.map((s) => [s.id, s])))).catch(() => {});
    } catch (e) {
      store.toast(errorText(e), "error");
      setRoutines([]);
    }
  }, [store]);
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  // Opened from elsewhere: a routine to edit (Changes → Edit routine), or a
  // draft from Find → Save as routine.
  useEffect(() => {
    if (store.focusRoutine && routines) {
      const r = routines.find((x) => x.id === store.focusRoutine);
      if (r) setEditing(toInput(r));
      store.setFocusRoutine(null);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [store.focusRoutine, routines]);
  useEffect(() => {
    const raw = sessionStorage.getItem(DRAFT_KEY);
    if (!raw) return;
    sessionStorage.removeItem(DRAFT_KEY);
    try {
      setEditing(JSON.parse(raw) as RoutineInput);
    } catch {
      /* a stale draft */
    }
  }, []);

  const act = async (fn: () => Promise<unknown>, after?: string) => {
    setBusy(true);
    try {
      await fn();
      if (after) store.toast(after, "success");
      await load();
      await store.refreshPlan();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  const accept = (r: Routine) => act(() => api.saveRoutine({ ...toInput(r), enabled: true }), `${r.scope.folder} on ${r.scope_name} goes to ${r.target_name ?? "the chosen vault"}.`);
  const leaveOut = (r: Routine) => act(() => api.dismissSuggestion(r.id), `${r.scope.folder} on ${r.scope_name} is left out of backups.`);
  const run = (r: Routine) =>
    act(async () => {
      const res = await api.runRoutine(r.id);
      store.toast(res.message, res.approved > 0 ? "success" : "info");
    });
  const pause = (r: Routine) => act(() => api.setRoutineStatus(r.id, r.status === "paused" ? "active" : "paused"));
  const remove = (r: Routine) => act(() => (r.id.startsWith("builtin:") || r.status === "dismissed" ? api.deleteRoutine(r.id) : api.setRoutineStatus(r.id, "dismissed")), r.status === "dismissed" ? "Routine deleted." : "Routine removed; it can be restored below.");
  const restore = (r: Routine) => act(() => api.setRoutineStatus(r.id, "active"));
  const duplicate = (r: Routine) => setEditing({ ...toInput(r), id: null, name: `${r.name} (copy)` });
  const move = (r: Routine, dir: -1 | 1) => {
    const ordered = listed.map((x) => x.id);
    const i = ordered.indexOf(r.id);
    const j = i + dir;
    if (i < 0 || j < 0 || j >= ordered.length) return;
    [ordered[i], ordered[j]] = [ordered[j], ordered[i]];
    void act(() => api.reorderRoutines(ordered));
  };
  const saved = async (input: RoutineInput) => {
    await act(() => api.saveRoutine(input), "Routine saved.");
    setEditing(null);
  };

  const devices = store.locations.filter((l) => l.kind === "device");
  const suggested = routines?.filter((r) => r.status === "suggested") ?? [];
  const listed = routines?.filter((r) => r.status === "active" || r.status === "paused") ?? [];
  const dismissed = routines?.filter((r) => r.status === "dismissed") ?? [];

  const menuFor = (r: Routine): MenuItem[] => {
    const canRun = r.status === "active" && r.enabled && r.action.kind !== "skip";
    return [
      { label: "Run now", primary: true, disabled: busy || !canRun, title: canRun ? "Approve what it matches right now and start copying" : r.action.kind === "skip" ? "A Skip is always on; there is nothing to run" : "Paused", onClick: () => run(r) },
      { label: "Edit", disabled: busy, onClick: () => setEditing(toInput(r)) },
      { label: r.status === "paused" ? "Resume" : "Pause", disabled: busy, onClick: () => pause(r) },
      { label: "Duplicate", disabled: busy, onClick: () => duplicate(r) },
      "-",
      { label: "Move up", disabled: busy || listed[0]?.id === r.id, onClick: () => move(r, -1) },
      { label: "Move down", disabled: busy || listed[listed.length - 1]?.id === r.id, onClick: () => move(r, 1) },
      "-",
      { label: "Remove", danger: true, disabled: busy, title: "Stop the routine; it can be restored below", onClick: () => remove(r) },
    ];
  };

  return (
    <div className="page">
      {ctx.menu}
      <PageHead title="Routines" help={<>A routine is one standing instruction, read as a sentence: <i>Keep everything in Pictures on PHONE on Big vault, when connected, asking first.</i> The list is read top to bottom; the first routine that matches a file decides. <b>Keep</b> copies to a vault, <b>Skip</b> leaves files out, <b>Prefer</b> picks the vault, <b>Also in the cloud</b> adds a second copy to the cloud folder, <b>Erase</b> removes old files after a delay. The app suggests a Keep for every folder it finds on a device. Nothing runs without the drives it needs, and a routine that asks first puts its changes in <b>Changes</b> for you to approve.</>}>
        <button className="btn btn-primary" onClick={() => setPicking(true)}>+ Routine</button>
      </PageHead>

      <div className="rules-grid">
        <div className="rules-main">
          {routines === null ? (
            <div className="muted">Loading…</div>
          ) : (
            <>
              {suggested.length > 0 && (
                <section>
                  <div className="section-head"><div className="row"><h2>Suggested</h2><Help>Folders found on your devices that no routine covers yet. Accept the suggestion, change its vault first, or leave the folder out of backups.</Help></div></div>
                  <div className="list">
                    {suggested.map((r) => {
                      const st = stats[r.id];
                      return (
                        <div key={r.id} className="card rule-card">
                          <div className="card-head">
                            <SuggestionTitle r={r} store={store} />
                            <span className="row" style={{ marginLeft: "auto" }}>
                              <button className="btn btn-sm btn-ghost" disabled={busy} title="A Skip routine for this folder" onClick={() => leaveOut(r)}>Leave out</button>
                              <button className="btn btn-sm" disabled={busy} onClick={() => setEditing(toInput(r))}>Edit</button>
                              <button className="btn btn-sm btn-primary" disabled={busy || !r.action.target_location_id} onClick={() => accept(r)}>Accept</button>
                            </span>
                          </div>
                          <div className="small muted">{r.reason}. {st ? waitingText(st) : ""}</div>
                        </div>
                      );
                    })}
                  </div>
                </section>
              )}

              <section>
                <div className="section-head"><div className="row"><h2>Routines</h2><Help>In the order the planner reads them. The switch pauses a routine without losing it; right-click a row for every command, double-click to edit.</Help></div><span className="small muted">{listed.length === 0 ? "" : `${listed.length} · read top to bottom`}</span></div>
                {listed.length === 0 ? (
                  devices.length === 0 && suggested.length === 0 ? (
                    <Empty title="No routine yet">Scan a device with a “to Backup” folder and the app suggests one per folder, or add one with + Routine.</Empty>
                  ) : (
                    <div className="small muted">No routine yet{suggested.length > 0 ? "; the suggestions above are waiting." : "."}</div>
                  )
                ) : (
                  <table className="table compact routines">
                    <thead>
                      <tr><th className="sel-col" title="On / paused"></th><th>Routine</th><th className="right col-matches">Matches</th><th className="col-runs">Runs</th><th className="col-act"></th></tr>
                    </thead>
                    <tbody>
                      {listed.map((r) => {
                        const st = stats[r.id];
                        const off = r.status === "paused" || !r.enabled || !!r.paused_reason;
                        const counts = r.action.kind === "keep" || r.action.kind === "prefer";
                        return (
                          <tr key={r.id} className={`pick ${off ? "muted" : ""}`} onContextMenu={(e) => ctx.open(e, menuFor(r))} onDoubleClick={() => setEditing(toInput(r))}>
                            <td className="sel-col"><input type="checkbox" checked={r.status === "active" && r.enabled} disabled={busy} title={r.status === "paused" ? "Paused: switch on" : "On: switch off"} onChange={() => pause(r)} /></td>
                            <td>
                              <div className="row nowrap"><span className="name" title={r.name} style={{ "--name-w": "260px" } as React.CSSProperties}>{r.name}</span>{r.shadowed_by && <span className="badge badge-warn" title={`Never reached: "${r.shadowed_by}" above it matches the same files first`}>shadowed</span>}{r.paused_reason && <span className="badge badge-ignored" title={r.paused_reason}>waiting</span>}</div>
                              <div className="small muted routine-line" title={r.sentence}>{r.sentence}</div>
                            </td>
                            <td className="right nowrap small" title={st ? `${formatCount(st.files)} files on the last scans` : "counting…"}>
                              {st ? <>{formatCount(st.files)} <span className="muted">· {formatBytes(st.bytes)}</span></> : <span className="muted">…</span>}
                              {counts && st && st.files > 0 && <div className="muted">{st.waiting_files > 0 ? <><b className="accent">{formatCount(st.waiting_files)}</b> waiting</> : "all on a vault"}</div>}
                            </td>
                            <td className="small muted" title={st?.last_change ? `Last change ${timeAgo(st.last_change)}` : r.last_run ? `Last run ${timeAgo(r.last_run)}` : "Has not changed anything yet"}>
                              <div className="ellipsis">{triggerWords(r)}</div>
                              {!off && r.next_run ? <div className="ellipsis">next {dayLabel(r.next_run)}</div> : (st?.last_change ?? r.last_run) ? <div className="ellipsis">last {timeAgo(st?.last_change ?? r.last_run)}</div> : null}
                            </td>
                            <td className="nowrap right">
                              {r.action.kind !== "skip" && <button className="btn btn-sm" disabled={busy || off} title="Approve what it matches right now and start copying" onClick={() => run(r)}>Run now</button>}{" "}
                              <button className="btn btn-sm btn-ghost" disabled={busy} title="Edit, pause, duplicate, move, remove" onClick={(e) => ctx.open(e, menuFor(r))}>⋯</button>
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                )}
              </section>

              {dismissed.length > 0 && (
                <section>
                  <button className="group-head" onClick={() => setShowDismissed((v) => !v)} aria-expanded={showDismissed}>
                    <span className={`chev ${showDismissed ? "open" : ""}`}>▶</span>
                    <b>{dismissed.length}</b> removed routine{dismissed.length === 1 ? "" : "s"}
                  </button>
                  {showDismissed && (
                    <ul className="plain small">
                      {dismissed.map((r) => (
                        <li key={r.id} className="row-between">
                          <span className="ellipsis" title={r.sentence}><b>{r.name}</b> <span className="muted">· {r.sentence}</span></span>
                          <span className="row nowrap">
                            <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => restore(r)}>Restore</button>
                            {!r.id.startsWith("builtin:") && <button className="btn btn-sm btn-ghost danger" disabled={busy} onClick={() => remove(r)}>Delete</button>}
                          </span>
                        </li>
                      ))}
                    </ul>
                  )}
                </section>
              )}
            </>
          )}

          <section>
            <button className="group-head" onClick={() => setShowJobs((v) => !v)} aria-expanded={showJobs}>
              <span className={`chev ${showJobs ? "open" : ""}`}>▶</span>
              <b title="Copy any folder to any drive, outside the routines">Manual jobs</b> <span className="muted">· {store.jobs.length}</span>
            </button>
            {showJobs && <Jobs store={store} embedded />}
          </section>
        </div>
        <aside className="aside">
          <BackupDays store={store} />
        </aside>
      </div>

      {picking && <TemplatePicker store={store} close={() => setPicking(false)} pick={(input) => { setPicking(false); setEditing(input); }} />}
      {editing && <Editor store={store} input={editing} busy={busy} close={() => setEditing(null)} save={saved} />}
    </div>
  );
}

function waitingText(st: RoutineStats): string {
  if (st.files === 0) return "Nothing in this folder right now.";
  if (st.waiting_files === 0) return `${formatCount(st.files)} files, all on a vault already.`;
  return `${formatCount(st.waiting_files)} of ${formatCount(st.files)} files (${formatBytes(st.waiting_bytes)}) are not on a vault yet.`;
}

function triggerWords(r: Routine): string {
  if (r.action.kind === "skip") return "always";
  switch (r.trigger.kind) {
    case "connected": return "when connected";
    case "backup_days": return "backup days";
    case "after_scan": return "after scans";
    case "at_time": return `daily from ${r.trigger.time ?? "a set time"}`;
    case "low_space": return `under ${r.trigger.under_gb ?? "?"} GB free`;
    default: return "by hand";
  }
}

function SuggestionTitle({ r, store }: { r: Routine; store: Store }) {
  const device = r.scope.location_id ? locationById(store, r.scope.location_id) : undefined;
  const vault = r.action.target_location_id ? locationById(store, r.action.target_location_id) : undefined;
  return (
    <span className="rule-title">
      <b>{r.scope.folder}</b> <span className="muted">on</span> <OnlineDot online={!!device?.online} /> {r.scope_name} {device && <KindBadge kind={device.kind} />}
      <span className="muted"> → </span>
      {vault ? <><OnlineDot online={vault.online} /> <b>{vault.name}</b> <KindBadge kind={vault.kind} /></> : <span className="warn">no vault yet</span>}
    </span>
  );
}

export function toInput(r: Routine): RoutineInput {
  return { id: r.id, name: r.name, enabled: r.enabled, scope: { ...r.scope }, match: { ...r.match }, action: { ...r.action }, trigger: { ...r.trigger }, ask_first: r.ask_first };
}

// ------------------------------------------------------------- templates

function TemplatePicker({ store, close, pick }: { store: Store; close: () => void; pick: (input: RoutineInput) => void }) {
  const [templates, setTemplates] = useState<RoutineTemplate[] | null>(null);
  useEffect(() => {
    api.routineTemplates().then(setTemplates).catch((e) => { store.toast(errorText(e), "error"); setTemplates([]); });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useEffect(() => {
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") close(); };
    document.addEventListener("keydown", key);
    return () => document.removeEventListener("keydown", key);
  }, [close]);
  const blank: RoutineInput = { name: "", scope: { location_kind: "device", folder_kind: "top", folder: "Pictures", recursive: true }, match: {}, action: { kind: "keep", target: "assigned" }, trigger: { kind: "connected" }, ask_first: true };
  return (
    <div className="sheet-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) close(); }}>
      <div className="sheet sheet-narrow" role="dialog" aria-label="New routine">
        <div className="row-between">
          <h3 style={{ margin: 0 }}>New routine</h3>
          <button className="btn btn-sm btn-ghost" onClick={close}>Close</button>
        </div>
        <p className="small muted" style={{ margin: 0 }}>Start from one of these, or from nothing. Everything can be changed in the next step, with a live preview of what it would match.</p>
        {templates === null ? <div className="muted">Loading…</div> : (
          <div className="templates">
            {templates.map((t) => (
              <button key={t.key} className="template" onClick={() => pick({ ...t.input, name: t.input.name || t.name })}>
                <b>{t.name}</b>
                <span className="small muted">{t.why}</span>
              </button>
            ))}
            <button className="template" onClick={() => pick(blank)}>
              <b>Blank</b>
              <span className="small muted">Keep one folder of a device on its assigned vault; change anything.</span>
            </button>
          </div>
        )}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------- editor

type Draft = RoutineInput & { match: NonNullable<RoutineInput["match"]>; trigger: NonNullable<RoutineInput["trigger"]> };

function normalise(input: RoutineInput): Draft {
  return {
    ...input,
    enabled: input.enabled ?? true,
    scope: { location_id: input.scope.location_id ?? null, location_kind: input.scope.location_kind ?? (input.scope.location_id ? null : "device"), folder_kind: input.scope.folder_kind ?? "any", folder: input.scope.folder ?? "", recursive: input.scope.recursive ?? true },
    match: { ...(input.match ?? {}) },
    action: { ...input.action },
    trigger: input.trigger ?? { kind: "connected" },
    ask_first: input.ask_first ?? true,
  };
}

/** Four clause rows (Where, Which, Do, When) with a live preview of the heaviest matches; Enter saves, Esc closes. */
function Editor({ store, input, busy, close, save }: { store: Store; input: RoutineInput; busy: boolean; close: () => void; save: (input: RoutineInput) => Promise<void> }) {
  const [d, setD] = useState<Draft>(() => normalise(input));
  const [preview, setPreview] = useState<RoutinePreview | null>(null);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [excludesText, setExcludesText] = useState((input.match?.excludes ?? []).join("\n"));
  const nameRef = useRef<HTMLInputElement>(null);
  useEffect(() => { nameRef.current?.focus(); }, []);

  const drives = store.locations.filter((l) => l.kind !== "ignored");
  const vaults = store.locations.filter((l) => l.kind === "vault" && !l.retired_vault);
  const set = (patch: Partial<Draft>) => setD((x) => ({ ...x, ...patch }));
  const setScope = (patch: Partial<Draft["scope"]>) => setD((x) => ({ ...x, scope: { ...x.scope, ...patch } }));
  const setMatch = (patch: Partial<Draft["match"]>) => setD((x) => ({ ...x, match: { ...x.match, ...patch } }));
  const setAction = (patch: Partial<Draft["action"]>) => setD((x) => ({ ...x, action: { ...x.action, ...patch } }));
  const setTrigger = (patch: Partial<Draft["trigger"]>) => setD((x) => ({ ...x, trigger: { ...x.trigger, ...patch } }));

  const payload = useMemo((): RoutineInput => {
    const excludes = excludesText.split("\n").map((s) => s.trim()).filter(Boolean);
    const m = { ...d.match, excludes };
    if (m.name_op && !m.name) delete m.name_op;
    if (!m.name_op) { delete m.name; }
    return { ...d, match: m, name: d.name.trim() };
  }, [d, excludesText]);

  // The preview follows every change, a moment behind the typing.
  useEffect(() => {
    const t = setTimeout(async () => {
      try {
        setPreview(await api.previewRoutine({ ...payload, name: payload.name || "preview" }, 60));
        setPreviewError(null);
      } catch (e) {
        setPreviewError(errorText(e));
      }
    }, 350);
    return () => clearTimeout(t);
  }, [payload]);

  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === "Escape") { e.stopPropagation(); close(); }
    if (e.key === "Enter" && !(e.target instanceof HTMLTextAreaElement) && !busy && payload.name) { e.preventDefault(); void save(payload); }
  };

  const scopeValue = d.scope.location_id ? `id:${d.scope.location_id}` : `kind:${d.scope.location_kind ?? "any"}`;
  const kinds = d.match.kinds ?? [];
  const toggleKind = (k: Family) => setMatch({ kinds: kinds.includes(k) ? kinds.filter((x) => x !== k) : [...kinds, k] });
  const sizeMb = (b: number | null | undefined) => (b == null ? "" : String(Math.round(b / MB)));
  const needsTarget = d.action.kind === "keep" || d.action.kind === "prefer";
  const erases = d.action.kind === "erase";
  // An erase that may take the only copy always asks; the app enforces it too.
  const mustAsk = erases && !["on_vault", "two_vaults", "staged_and_vault"].includes(d.match.copies ?? "");
  const targetValue = d.action.target_location_id ? `id:${d.action.target_location_id}` : d.action.target ?? "assigned";

  return (
    <div className="sheet-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) close(); }}>
      <div className="sheet routine-editor" role="dialog" aria-label={d.id ? "Edit routine" : "New routine"} onKeyDown={onKey}>
        <div className="row-between">
          <div className="row grow">
            <h3 style={{ margin: 0 }}>{d.id ? "Edit routine" : "New routine"}</h3>
            <input ref={nameRef} className="inline grow" style={{ maxWidth: 420 }} placeholder="Name it (what it is for)" value={d.name} onChange={(e) => set({ name: e.target.value })} />
          </div>
          <span className="row">
            <button className="btn btn-ghost" onClick={close}>Cancel <kbd>Esc</kbd></button>
            <button className="btn btn-primary" disabled={busy || !payload.name} onClick={() => void save(payload)}>Save <kbd>Enter</kbd></button>
          </span>
        </div>

        <div className="clauses">
          <div className="clause">
            <div className="clause-label"><b>Where</b><span className="small muted">which drive and folder</span></div>
            <div className="clause-body">
              <select className="inline" value={scopeValue} onChange={(e) => {
                const v = e.target.value;
                if (v.startsWith("id:")) setScope({ location_id: v.slice(3), location_kind: locationById(store, v.slice(3))?.kind ?? null });
                else setScope({ location_id: null, location_kind: v.slice(5) });
              }}>
                <optgroup label="Any drive of a kind">
                  <option value="kind:device">any device</option>
                  <option value="kind:vault">any vault</option>
                  <option value="kind:staging">the staging drive</option>
                  <option value="kind:cloud">the cloud folder</option>
                  <option value="kind:any">every drive</option>
                </optgroup>
                <optgroup label="One drive">
                  {drives.map((l) => <option key={l.id} value={`id:${l.id}`}>{l.name} ({l.kind})</option>)}
                </optgroup>
              </select>
              <select className="inline" value={d.scope.folder_kind ?? "any"} onChange={(e) => setScope({ folder_kind: e.target.value, folder: e.target.value === "any" ? "" : d.scope.folder || (e.target.value === "top" ? "Pictures" : "") })}>
                <option value="any">every folder</option>
                <option value="top">the top-level folder</option>
                <option value="named">any folder called</option>
                <option value="path">the folder at</option>
              </select>
              {d.scope.folder_kind === "top" && (
                <select className="inline" value={STANDARD.includes(d.scope.folder) ? d.scope.folder : "__other"} onChange={(e) => setScope({ folder: e.target.value === "__other" ? "" : e.target.value })}>
                  {STANDARD.map((f) => <option key={f} value={f}>{f}</option>)}
                  <option value="__other">another name…</option>
                </select>
              )}
              {d.scope.folder_kind !== "any" && (d.scope.folder_kind !== "top" || !STANDARD.includes(d.scope.folder)) && (
                <input className="inline" style={{ width: 220 }} placeholder={d.scope.folder_kind === "path" ? "Pictures/2024" : d.scope.folder_kind === "named" ? "Screenshots or *.lrdata" : "Folder name"} value={d.scope.folder} onChange={(e) => setScope({ folder: e.target.value })} />
              )}
              {d.scope.folder_kind !== "any" && (
                <label className="row small nowrap" title="Off: only files directly in that folder, not in the folders inside it"><input type="checkbox" checked={d.scope.recursive} onChange={(e) => setScope({ recursive: e.target.checked })} /> and the folders inside</label>
              )}
            </div>
          </div>

          <div className="clause">
            <div className="clause-label"><b>Which</b><span className="small muted">every file unless narrowed</span></div>
            <div className="clause-body wrap">
              <span className="chips">
                {FAMILIES.map((f) => <button key={f.key} type="button" className={`chip ${kinds.includes(f.key) ? "chip-active" : ""}`} onClick={() => toggleKind(f.key)}>{f.label}</button>)}
              </span>
              <span className="row nowrap">
                <select className="inline" value={d.match.name_op ?? ""} onChange={(e) => setMatch({ name_op: (e.target.value || null) as Draft["match"]["name_op"] })}>
                  <option value="">any name</option>
                  <option value="contains">name contains</option>
                  <option value="starts">name starts with</option>
                  <option value="ends">name ends with</option>
                  <option value="glob">name matches</option>
                </select>
                {d.match.name_op && <input className="inline" style={{ width: 160 }} placeholder={d.match.name_op === "glob" ? "IMG_*.HEIC" : "text"} value={d.match.name ?? ""} onChange={(e) => setMatch({ name: e.target.value })} />}
              </span>
              <span className="row nowrap small">
                <span className="muted">size</span>
                <input className="inline num" placeholder="min" title="At least this many MB" value={sizeMb(d.match.min_bytes)} onChange={(e) => setMatch({ min_bytes: e.target.value ? Number(e.target.value) * MB : null })} />
                <span className="muted">to</span>
                <input className="inline num" placeholder="max" title="At most this many MB" value={sizeMb(d.match.max_bytes)} onChange={(e) => setMatch({ max_bytes: e.target.value ? Number(e.target.value) * MB : null })} />
                <span className="muted">MB</span>
              </span>
              <span className="row nowrap small">
                <span className="muted">changed</span>
                <select className="inline" value={d.match.newer_than_days != null ? `new:${d.match.newer_than_days}` : d.match.older_than_days != null ? `old:${d.match.older_than_days}` : ""} onChange={(e) => {
                  const v = e.target.value;
                  setMatch({ newer_than_days: v.startsWith("new:") ? Number(v.slice(4)) : null, older_than_days: v.startsWith("old:") ? Number(v.slice(4)) : null });
                }}>
                  <option value="">any time</option>
                  <option value="new:7">in the last week</option>
                  <option value="new:30">in the last month</option>
                  <option value="new:365">in the last year</option>
                  <option value="old:30">more than a month ago</option>
                  <option value="old:365">more than a year ago</option>
                  <option value="old:730">more than two years ago</option>
                </select>
              </span>
              <span className="row nowrap small">
                <span className="muted">copies</span>
                <select className="inline" value={d.match.copies ?? ""} onChange={(e) => setMatch({ copies: (e.target.value || null) as Draft["match"]["copies"] })}>
                  <option value="">any</option>
                  <option value="only_here">no other copy</option>
                  <option value="on_vault">already on a vault</option>
                  <option value="two_vaults">on two vaults</option>
                  <option value="staged_and_vault">staged and on a vault</option>
                </select>
              </span>
              <label className="row nowrap small" title="One name or pattern per line, like *.tmp or Screenshots/">
                <span className="muted">except</span>
                <textarea rows={1} className="inline excludes" placeholder="*.tmp" value={excludesText} onChange={(e) => setExcludesText(e.target.value)} />
              </label>
            </div>
          </div>

          <div className="clause">
            <div className="clause-label"><b>Do</b><span className="small muted">what happens to them</span></div>
            <div className="clause-body">
              <select className="inline" value={d.action.kind} onChange={(e) => {
                const kind = e.target.value as Draft["action"]["kind"];
                if (kind !== "erase" && d.trigger.kind === "low_space") setTrigger({ kind: "connected" });
                setAction({ kind, after_days: kind === "erase" ? d.action.after_days ?? 30 : null, target: kind === "keep" || kind === "prefer" ? d.action.target ?? "assigned" : null, target_location_id: kind === "keep" || kind === "prefer" ? d.action.target_location_id : null });
              }}>
                <option value="keep">Keep on a vault</option>
                <option value="skip">Skip (leave out of backups)</option>
                <option value="prefer">Prefer a vault</option>
                <option value="cloud">Also keep in the cloud folder</option>
                <option value="erase">Erase</option>
              </select>
              {needsTarget && (
                <select className="inline" value={targetValue} onChange={(e) => {
                  const v = e.target.value;
                  if (v.startsWith("id:")) setAction({ target: "named", target_location_id: v.slice(3) });
                  else setAction({ target: v as Draft["action"]["target"], target_location_id: null });
                }}>
                  <option value="assigned">the folder's assigned vault</option>
                  <option value="free_space">the vault with the most free space</option>
                  {vaults.map((v) => <option key={v.id} value={`id:${v.id}`}>{v.name}</option>)}
                </select>
              )}
              {d.action.kind === "erase" && (
                <span className="row nowrap small">
                  <input className="inline num" value={d.action.after_days ?? ""} onChange={(e) => setAction({ after_days: e.target.value ? Number(e.target.value) : null })} />
                  <span className="muted">days after the last change (to the drive's trash first)</span>
                </span>
              )}
            </div>
          </div>

          {d.action.kind !== "skip" && <div className="clause">
            <div className="clause-label"><b>When</b><span className="small muted">and whether it asks</span></div>
            <div className="clause-body">
              <select className="inline" value={d.trigger.kind} onChange={(e) => {
                const kind = e.target.value as Draft["trigger"]["kind"];
                setTrigger({ kind, time: kind === "at_time" ? d.trigger.time ?? "02:00" : null, under_gb: kind === "low_space" ? d.trigger.under_gb ?? 100 : null });
              }}>
                <option value="connected">when the drives are connected</option>
                <option value="backup_days">on backup days</option>
                <option value="after_scan">after every scan</option>
                <option value="at_time">once a day, from</option>
                {erases && <option value="low_space">when free space is under</option>}
                <option value="manual">only when I run it</option>
              </select>
              {d.trigger.kind === "at_time" && <input type="time" className="inline" value={d.trigger.time ?? "02:00"} onChange={(e) => setTrigger({ time: e.target.value })} />}
              {d.trigger.kind === "low_space" && <span className="row nowrap small"><input className="inline num" value={d.trigger.under_gb ?? ""} onChange={(e) => setTrigger({ under_gb: Number(e.target.value.replace(/\D/g, "")) || null })} /><span className="muted">GB</span></span>}
              <label className="row nowrap small" title={mustAsk ? "To erase without asking, set Which → copies to “already on a vault”" : undefined}><input type="checkbox" disabled={mustAsk} checked={mustAsk || (d.ask_first ?? true)} onChange={(e) => set({ ask_first: e.target.checked })} /> ask first {mustAsk ? "(needed: it may take the only copy)" : "(its changes wait in Changes)"}</label>
              <Help>Without asking, the changes start by themselves at that moment, once the drives they need are connected and free. A backup day you miss is made up for within the week; a set time, later the same day. Asking first, they wait in Changes, and a set time or low space sends a reminder. Erased files go to the same drive's trash, so space comes back when you empty it; without asking, a routine erases at most 5,000 files or 50 GB a day.</Help>
            </div>
          </div>}
        </div>

        <div className="preview">
          <div className="row-between">
            <span className="small"><b>Reads as:</b> <span className="routine-sentence">{preview?.sentence ?? "…"}</span></span>
            <span className="small muted nowrap">{preview ? `${formatCount(preview.files)} file${preview.files === 1 ? "" : "s"} · ${formatBytes(preview.bytes)} match right now${preview.no_other_copy > 0 ? ` · ${formatCount(preview.no_other_copy)} with no other copy` : ""}` : previewError ? "" : "counting…"}</span>
          </div>
          {previewError && <div className="callout warn">{previewError}</div>}
          {preview?.warnings.map((w) => <div key={w} className="callout warn">{w}</div>)}
          {preview && preview.sample.length > 0 && (
            <table className="table compact preview-table">
              <thead><tr><th>Heaviest matches</th><th>Drive</th><th className="right">Size</th><th>Modified</th><th className="right">Vault copies</th></tr></thead>
              <tbody>
                {preview.sample.slice(0, 12).map((m) => (
                  <tr key={`${m.location_id}:${m.rel_path}`}>
                    <td className="ellipsis" title={m.rel_path}>{m.rel_path}</td>
                    <td className="nowrap small">{m.location_name}</td>
                    <td className="right nowrap">{formatBytes(m.size)}</td>
                    <td className="nowrap small muted">{formatMtime(m.mtime)}</td>
                    <td className={`right nowrap small ${m.vault_copies === 0 ? "warn" : ""}`}>{m.vault_copies}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
          {preview && preview.files === 0 && !previewError && <div className="small muted">Nothing on the last scans matches yet; the routine still applies to what arrives later.</div>}
        </div>
      </div>
    </div>
  );
}

