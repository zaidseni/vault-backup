import { Fragment, useCallback, useEffect, useState } from "react";
import { api, errorText, type Action, type ActionStatus, type FolderVault, type Recommendation, type Routine, type Settings as SettingsData, type TargetPlan } from "../api";
import { actionLabel, actionStatusLabel, dayLabel, formatBytes, formatCount, formatDate, timeAgo } from "../format";
import { askDisconnect, locationById, PauseButton, type Store } from "../store";
import { Empty, Help, KindBadge, OnlineDot, PageHead, Progress, ScanBar } from "../components/ui";

/// The Back up page is the loop as a sequence: Connect → Scan → Decide →
/// Copy → Eject. The app lights the step from its own state (design v5 §5);
/// the user never picks it. Every step is a section below the rail, the
/// current one open, the others folded to one line and openable.

type StepId = "connect" | "scan" | "decide" | "copy" | "eject";
const STEPS: { id: StepId; label: string }[] = [
  { id: "connect", label: "Connect" },
  { id: "scan", label: "Scan" },
  { id: "decide", label: "Decide" },
  { id: "copy", label: "Copy" },
  { id: "eject", label: "Eject" },
];

const FILTERS: { value: ActionStatus | ""; label: string }[] = [
  { value: "pending", label: "Waiting for decision" },
  { value: "scheduled", label: "Scheduled" },
  { value: "approved", label: "Approved" },
  { value: "rejected", label: "Rejected" },
  { value: "failed", label: "Failed" },
  { value: "done", label: "Done" },
  { value: "", label: "Everything" },
];

function list(names: string[]): string {
  if (names.length <= 1) return names.join("");
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

/** The review table in routine order: the planner's own changes first (no heading), then one group per routine with its sentence. */
function groupByRoutine(actions: Action[], lookup: (id: string | null | undefined) => Routine | undefined): { key: string; routine: Routine | null | undefined; rows: Action[] }[] {
  const plain = actions.filter((a) => !a.routine_id);
  const groups: { key: string; routine: Routine | null | undefined; rows: Action[] }[] = plain.length > 0 ? [{ key: "plan", routine: undefined, rows: plain }] : [];
  const seen = new Map<string, Action[]>();
  for (const a of actions) {
    if (!a.routine_id) continue;
    const rows = seen.get(a.routine_id) ?? [];
    rows.push(a);
    seen.set(a.routine_id, rows);
  }
  for (const [id, rows] of seen) {
    groups.push({ key: `r:${id}`, routine: lookup(id) ?? null, rows });
  }
  return groups;
}

/** Still open: waiting for the owner, or for its routine's moment. */
function undecided(a: Action): boolean {
  return a.status === "pending" || a.status === "scheduled";
}

function plural(n: number, one: string, many = `${one}s`): string {
  return `${formatCount(n)} ${n === 1 ? one : many}`;
}

/** "312 files to copy (4.1 GB), 2 to update, 7 to erase": what waits on one drive. */
export function changesSentence(t: TargetPlan): string {
  const parts: string[] = [];
  if (t.copies) parts.push(`${plural(t.copies, "file")} to copy (${formatBytes(t.copy_bytes)})`);
  if (t.replaces) parts.push(`${formatCount(t.replaces)} to replace`);
  if (t.erases) parts.push(`${formatCount(t.erases)} to erase (to the trash)`);
  if (t.releases) parts.push(`${formatCount(t.releases)} staged ${t.releases === 1 ? "copy" : "copies"} to release`);
  if (t.conflicts) parts.push(`${formatCount(t.conflicts)} where the vault's copy is newer`);
  return parts.length ? parts.join(", ") : `${plural(t.pending + t.approved, "change")}`;
}

export default function Pending({ store }: { store: Store }) {
  const plan = store.plan;
  const targets = plan?.targets ?? [];
  const online = targets.filter((t) => t.online);
  const [rec, setRec] = useState<Recommendation | null>(null);
  const [settings, setSettings] = useState<SettingsData | null>(null);
  const [assignments, setAssignments] = useState<FolderVault[]>([]);
  const [routines, setRoutines] = useState<Routine[]>([]);
  const suggested = routines.filter((r) => r.status === "suggested").length;
  const routineById = (id: string | null | undefined) => (id ? routines.find((r) => r.id === id) : undefined);
  const [busy, setBusy] = useState(false);
  const realVaults = store.locations.filter((l) => l.kind === "vault");

  const key = `${plan?.pending ?? 0}/${plan?.approved ?? 0}/${plan?.done ?? 0}/${store.locations.map((l) => `${l.id}:${l.online ? 1 : 0}`).join(",")}`;
  useEffect(() => {
    api.recommendation().then(setRec).catch(() => setRec(null));
    api.folderVaults().then(setAssignments).catch(() => setAssignments([]));
    api.listRoutines().then(setRoutines).catch(() => setRoutines([]));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  useEffect(() => {
    api.getSettings().then(setSettings).catch(() => setSettings(null));
  }, []);

  // --- what is true right now
  const scanning = Object.entries(store.scans).filter(([, s]) => !s.done);
  const applying = targets.filter((t) => store.applies[t.location_id] && !store.applies[t.location_id].done);
  const ruleRuns = Object.entries(store.runs).filter(([, r]) => !r.done);
  const copying = applying.length + ruleRuns.length > 0;
  const decideTargets = online.filter((t) => t.pending > 0);
  const applyReady = online.filter((t) => t.approved > 0 && !applying.some((a) => a.location_id === t.location_id));
  const waitingOffline = targets.filter((t) => !t.online && t.pending + t.approved > 0);
  const runningOn = (id: string) =>
    (store.scans[id] && !store.scans[id].done) || (store.applies[id] && !store.applies[id].done) || store.opStates.some((s) => s.key === `disconnect:${id}`);
  /** Eject is refused only while the app writes to the drive or is already ejecting it; a scan is stopped for it. */
  const ejectBlocked = (id: string) => (store.applies[id] && !store.applies[id].done) || store.opStates.some((s) => s.key === `disconnect:${id}`);

  let step: StepId;
  if (copying) step = "copy";
  else if (scanning.length > 0) step = "scan";
  else if (online.length === 0) step = "connect";
  else if (decideTargets.length > 0) step = "decide";
  else if (applyReady.length > 0) step = "copy";
  else step = "eject";
  const stepIndex = STEPS.findIndex((s) => s.id === step);

  // The current step's section is open; the user may open the others too.
  const [open, setOpen] = useState<Record<StepId, boolean>>({ connect: false, scan: false, decide: false, copy: false, eject: false });
  useEffect(() => {
    setOpen((o) => ({ ...o, [step]: true }));
  }, [step]);
  const toggle = (id: StepId) => setOpen((o) => ({ ...o, [id]: !o[id] }));

  // Review table: which drive, which filter.
  const [reviewVault, setReviewVault] = useState<string | null>(null);
  const [filter, setFilter] = useState<ActionStatus | "">("pending");
  const [actions, setActions] = useState<Action[]>([]);
  useEffect(() => {
    if (store.focusVault) {
      setReviewVault(store.focusVault);
      setOpen((o) => ({ ...o, decide: true }));
      store.setFocusVault(null);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [store.focusVault]);

  const load = useCallback(async () => {
    if (!reviewVault) return setActions([]);
    try {
      setActions(await api.listActions(filter, reviewVault));
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  }, [reviewVault, filter, store]);
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reviewVault, filter, plan]);

  const act = async (fn: () => Promise<unknown>, after?: string) => {
    setBusy(true);
    try {
      await fn();
      if (after) store.toast(after, "success");
      await store.refreshPlan();
      await load();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const assign = async (folder: string, locationId: string | null) => {
    setBusy(true);
    try {
      await api.setFolderVault(folder, locationId);
      setAssignments(await api.folderVaults());
      await store.refreshPlan();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const scan = (id: string, deep: boolean) => api.startScan(id, deep).catch((e) => store.toast(errorText(e), "error"));
  const stop = (opId: string) => api.cancelOp(opId).catch((e) => store.toast(errorText(e), "error"));
  const disconnect = (t: TargetPlan) => {
    const l = locationById(store, t.location_id);
    if (l) askDisconnect(store, l);
  };

  const unassigned = assignments.filter((a) => !a.location_id);
  const needAssign = unassigned.length > 0 && realVaults.length > 1;
  const recTarget = (id: string) => rec?.targets.find((t) => t.location_id === id);
  const nextToConnect = rec?.targets.filter((t) => !t.online) ?? [];
  const dayLine = rec?.backup_day ? "Today is a backup day." : rec?.next_backup_day ? `Next backup day: ${dayLabel(rec.next_backup_day)}.` : "No backup day chosen (Routines tab).";

  // --- one line per step, for the rail and the folded sections
  const toDecide = decideTargets.reduce((s, t) => s + t.pending, 0);
  const summary: Record<StepId, string> = {
    connect: targets.length === 0 ? "No vault registered yet" : online.length === 0 ? (nextToConnect.length ? `Connect ${list(nextToConnect.map((t) => t.name))}` : "No vault connected") : `${online.length} of ${targets.length} connected`,
    scan: scanning.length > 0 ? `Scanning ${list(scanning.map(([id]) => (id === "candidates" ? "duplicate candidates" : locationById(store, id)?.name ?? id)))}` : online.length === 0 ? "Waits for a drive" : "Nothing scanning",
    decide: decideTargets.length > 0 ? `${plural(toDecide, "change")} ${toDecide === 1 ? "waits" : "wait"} for you on ${list(decideTargets.map((t) => t.name))}` : waitingOffline.length > 0 && online.length === 0 ? `${plural(waitingOffline.reduce((s, t) => s + t.pending, 0), "change")} wait on drives that are not connected` : "Nothing to decide",
    copy: applying.length > 0 ? `Applying on ${list(applying.map((t) => t.name))}` : ruleRuns.length > 0 ? `${plural(ruleRuns.length, "manual job")} copying` : applyReady.length > 0 ? `${plural(applyReady.reduce((s, t) => s + t.approved, 0), "approved change")} ready to apply` : "Nothing to copy",
    eject: online.filter((t) => t.kind !== "cloud").length > 0 ? `${plural(online.filter((t) => t.kind !== "cloud").length, "drive")} connected` : waitingOffline.length > 0 ? "Waits for the next drive" : "Done for today",
  };

  const section = (id: StepId, body: React.ReactNode) => {
    const i = STEPS.findIndex((s) => s.id === id);
    const state = i < stepIndex ? "done" : i === stepIndex ? "current" : "upcoming";
    return (
      <section className={`step-section ${state} ${open[id] ? "open" : ""}`} id={`step-${id}`}>
        <button className="step-head" onClick={() => toggle(id)} aria-expanded={open[id]}>
          <span className={`step-n ${state}`}>{state === "done" ? "✓" : i + 1}</span>
          <b>{STEPS[i].label}</b>
          <span className="muted small ellipsis">{summary[id]}</span>
          <span className={`chev ${open[id] ? "open" : ""}`} style={{ marginLeft: "auto" }}>▶</span>
        </button>
        {open[id] && <div className="step-body">{body}</div>}
      </section>
    );
  };

  const reviewTarget = reviewVault ? targets.find((t) => t.location_id === reviewVault) : undefined;

  return (
    <div className="page">
      <PageHead
        title="Back up"
        help={
          <>
            <p>One backup is five steps, and the app lights the one you are at: <b>Connect</b> the vault of the day, let it <b>Scan</b>, <b>Decide</b> on the changes it proposes, let it <b>Copy</b>, then <b>Eject</b> safely. Nothing is written to a drive until you approve it, and every replaced or erased file goes to the drive's trash first.</p>
            <p>Each step is also a section below; the current one is open, the others fold to one line and open on click.</p>
          </>
        }
      />

      <div className="step-rail" role="list">
        {STEPS.map((s, i) => (
          <button key={s.id} role="listitem" className={`step ${i < stepIndex ? "done" : i === stepIndex ? "current" : ""}`} onClick={() => { setOpen((o) => ({ ...o, [s.id]: true })); document.getElementById(`step-${s.id}`)?.scrollIntoView({ behavior: "smooth", block: "nearest" }); }}>
            <span className="step-n">{i < stepIndex ? "✓" : i + 1}</span>
            <span className="step-label">{s.label}</span>
            <span className="step-sub ellipsis">{summary[s.id]}</span>
          </button>
        ))}
      </div>

      {targets.length === 0 ? (
        <Empty title="No vault or staging drive yet">Register one under <b>Drives</b>.</Empty>
      ) : (
        <>
          {section("connect", (
            <>
              <div className="small muted">{dayLine}</div>
              <div className="target-list">
                {targets.map((t) => {
                  const r = recTarget(t.location_id);
                  const loc = locationById(store, t.location_id);
                  const waiting = t.pending + t.approved;
                  return (
                    <div key={t.location_id} className={`target-row ${t.online ? "" : "off"}`}>
                      <OnlineDot online={t.online} />
                      <b>{t.name}</b>
                      <KindBadge kind={t.kind} />
                      <span className="small muted ellipsis">
                        {t.online
                          ? "connected"
                          : waiting > 0
                            ? <>{plural(waiting, "change")} waiting{r && r.sources.length > 0 ? <> · with {list(r.sources.map((s) => s.name))}</> : null}</>
                            : `nothing waiting · seen ${timeAgo(loc?.last_seen)}`}
                      </span>
                    </div>
                  );
                })}
              </div>
              
            </>
          ))}

          {section("scan", (
            <>
              {scanning.map(([id, s]) => (
                <div key={id} className="scan-row">
                  <span className="row nowrap"><span className="name">{id === "candidates" ? "Duplicate candidates" : locationById(store, id)?.name ?? id}</span></span>
                  <ScanBar live={s} className="grow" />
                  <span className="row-end"><button className="btn btn-sm btn-danger" onClick={() => stop(s.op_id)}>Stop</button></span>
                </div>
              ))}
              {store.locations.filter((l) => l.online && l.kind !== "ignored" && !(store.scans[l.id] && !store.scans[l.id].done)).map((l) => (
                <div key={l.id} className="scan-row">
                  <span className="row nowrap"><OnlineDot online /> <span className="name" title={l.name}>{l.name}</span> <KindBadge kind={l.kind} /></span>
                  <span className="small muted ellipsis">{l.last_scan ? `scanned ${timeAgo(l.last_scan)} · ${formatCount(l.file_count)} files` : "never scanned"}</span>
                  <span className="row-end">
                    <button className="btn btn-sm" disabled={!!runningOn(l.id)} title="Names, sizes and dates; changes only after the first time" onClick={() => scan(l.id, false)}>Scan now</button>
                    <button className="btn btn-sm btn-ghost" disabled={!!runningOn(l.id)} title="Also reads every file and checks it against its stored checksum: slow, catches silent corruption" onClick={() => scan(l.id, true)}>Deep scan</button>
                  </span>
                </div>
              ))}
              {scanning.length === 0 && !store.locations.some((l) => l.online && l.kind !== "ignored") && <div className="small muted">Connect a drive first.</div>}
            </>
          ))}

          {section("decide", (
            <>
              {needAssign && (
                <div className="card">
                  <div className="card-head"><b>Which vault each folder lives on</b><Help>Files from a folder go to its assigned vault. Unassigned folders are suggested by free space, and every proposal still waits for your approval.</Help></div>
                  <div className="assign-grid">
                    {assignments.map((a) => (
                      <label key={a.folder}>
                        <span>{a.folder}</span>
                        <select value={a.location_id ?? ""} disabled={busy} onChange={(e) => assign(a.folder, e.target.value || null)}>
                          <option value="">Suggest automatically</option>
                          {realVaults.map((v) => <option key={v.id} value={v.id}>{v.name}</option>)}
                        </select>
                      </label>
                    ))}
                  </div>
                </div>
              )}
              {suggested > 0 && (
                <div className="target-row">
                  <span className="small">{plural(suggested, "folder")} on your devices {suggested === 1 ? "waits" : "wait"} for a routine.</span>
                  <span className="grow" />
                  <button className="btn btn-sm" onClick={() => store.go("routines")}>Routines</button>
                </div>
              )}
              {online.filter((t) => t.pending + t.approved > 0).map((t) => {
                const isReview = reviewVault === t.location_id;
                return (
                  <div key={t.location_id} className="card">
                    <div className="card-head">
                      <OnlineDot online />
                      <span><b>On {t.name}:</b> {changesSentence(t)}{t.approved > 0 && t.pending > 0 ? ` · ${formatCount(t.approved)} already approved` : t.pending === 0 ? " · all approved" : ""}</span>
                      <span className="row" style={{ marginLeft: "auto" }}>
                        <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => setReviewVault(isReview ? null : t.location_id)}>{isReview ? "Hide list" : "Review"}</button>
                        {t.pending > 0 && <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => act(() => api.decideAll(t.location_id, "rejected"), "All proposals rejected")}>Reject all</button>}
                        {t.pending > 0 && <button className="btn btn-sm btn-primary" disabled={busy} title={t.conflicts ? "Files whose vault copy is newer are left for you to decide one by one" : ""} onClick={() => act(() => api.decideAll(t.location_id, "approved"), t.conflicts ? "Approved; the newer-on-vault files are left for you" : "All proposals approved")}>Approve all</button>}
                      </span>
                    </div>
                  </div>
                );
              })}
              {waitingOffline.map((t) => (
                <div key={t.location_id} className="target-row off">
                  <OnlineDot online={false} />
                  <span className="small muted">Connect <b>{t.name}</b> to decide {plural(t.pending + t.approved, "change")}.</span>
                  <span className="grow" />
                  <button className="btn btn-sm btn-ghost" onClick={() => setReviewVault(reviewVault === t.location_id ? null : t.location_id)}>{reviewVault === t.location_id ? "Hide list" : "Look"}</button>
                </div>
              ))}
              {targets.filter((t) => t.scheduled > 0).map((t) => (
                <div key={`s:${t.location_id}`} className="card"><div className="card-head">
                  <OnlineDot online={t.online} />
                  <span className="small muted" title="From routines that act without asking; each waits for its moment and its drives">{plural(t.scheduled, "change")} on <b>{t.name}</b> {t.scheduled === 1 ? "runs" : "run"} by {t.scheduled === 1 ? "itself" : "themselves"} ({formatBytes(t.scheduled_bytes)}).</span>
                  <span className="grow" />
                  <button className="btn btn-sm btn-ghost" onClick={() => { setFilter("scheduled"); setReviewVault(t.location_id); }}>Look</button>
                </div></div>
              ))}
              {decideTargets.length === 0 && applyReady.length === 0 && waitingOffline.length === 0 && (
                <div className="small muted">Nothing to decide.</div>
              )}

              {reviewTarget && (
                <div className="subpanel">
                  <div className="row-between">
                    <div className="segmented">
                      {FILTERS.map((f) => (
                        <button key={f.value} className={filter === f.value ? "active" : ""} onClick={() => setFilter(f.value)}>{f.label}</button>
                      ))}
                    </div>
                    <span className="small muted">{actions.length} shown on {reviewTarget.name}</span>
                  </div>
                  {actions.length === 0 ? (
                    <Empty title={filter === "pending" ? "Nothing waiting for this drive" : "Nothing here"} />
                  ) : (
                    <table className="table compact">
                      <thead>
                        <tr>
                          <th>Change</th>
                          <th>File on {reviewTarget.name}</th>
                          <th>Why</th>
                          <th className="right">Size</th>
                          <th>Status</th>
                          <th />
                        </tr>
                      </thead>
                      <tbody>
                        {groupByRoutine(actions, routineById).map((g) => (
                          <Fragment key={g.key}>
                            {g.routine !== undefined && (
                              <tr className="routine-group">
                                <td colSpan={6}>
                                  <div className="row-between">
                                    <span className="ellipsis" title={g.routine?.sentence ?? ""}>
                                      <b>{g.routine ? g.routine.name : "No longer in a routine"}</b>
                                      {g.routine && <span className="muted"> · {g.routine.sentence}</span>}
                                      <span className="muted"> · {g.rows.length} change{g.rows.length === 1 ? "" : "s"}</span>
                                    </span>
                                    <span className="row nowrap">
                                      {g.rows.some(undecided) && (
                                        <>
                                          <button className="btn btn-sm" disabled={busy} title="Approve this routine's changes on this drive" onClick={() => act(() => api.setActionsStatus(g.rows.filter(undecided).map((a) => a.id), "approved"))}>Approve all</button>
                                          <button className="btn btn-sm btn-ghost" disabled={busy} title="Reject them this time; the routine stays and proposes again after the next scan" onClick={() => act(() => api.setActionsStatus(g.rows.filter(undecided).map((a) => a.id), "rejected"))}>Skip this time</button>
                                        </>
                                      )}
                                      {g.routine && <button className="btn btn-sm btn-ghost" onClick={() => { store.setFocusRoutine(g.routine!.id); store.go("routines"); }}>Edit routine</button>}
                                    </span>
                                  </div>
                                </td>
                              </tr>
                            )}
                            {g.rows.map((a) => (
                          <tr key={a.id} className={a.status === "rejected" ? "muted" : ""}>
                            <td className="nowrap"><span className={`tag tag-${a.kind}`}>{actionLabel(a.kind)}</span></td>
                            <td className="path-cell">
                              {a.target_rel}
                              {a.kind !== "delete" && a.kind !== "release" && a.source_name && <div className="small muted">from {a.source_name}: {a.source_rel}</div>}
                            </td>
                            <td className="small">{a.reason}{a.note && <div className="muted">{a.note}</div>}</td>
                            <td className="right nowrap">{formatBytes(a.size)}</td>
                            <td className="nowrap small">
                              <span className={`status status-${a.status}`}>{actionStatusLabel(a.status)}</span>
                              {a.status === "done" && <div className="muted">{formatDate(a.updated_at)}</div>}
                            </td>
                            <td className="right nowrap">
                              {a.status === "pending" && a.kind === "conflict" && (
                                <>
                                  <button className="btn btn-sm" disabled={busy} title="Leave the vault's newer copy as it is" onClick={() => act(() => api.setActionsStatus([a.id], "rejected"))}>Keep vault's</button>{" "}
                                  <button className="btn btn-sm btn-ghost danger" disabled={busy} title="Replace the vault's copy with this one; the vault's copy goes to the trash first" onClick={() => act(() => api.setActionsStatus([a.id], "approved"))}>Replace anyway</button>
                                </>
                              )}
                              {undecided(a) && a.kind !== "conflict" && (
                                <>
                                  <button className="btn btn-sm" disabled={busy} onClick={() => act(() => api.setActionsStatus([a.id], "approved"))}>Approve</button>{" "}
                                  <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => act(() => api.setActionsStatus([a.id], "rejected"))}>Reject</button>
                                </>
                              )}
                              {(a.status === "approved" || a.status === "rejected" || a.status === "failed") && (
                                <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => act(() => api.setActionsStatus([a.id], "pending"))}>Undo</button>
                              )}
                            </td>
                          </tr>
                            ))}
                          </Fragment>
                        ))}
                      </tbody>
                    </table>
                  )}
                </div>
              )}
            </>
          ))}

          {section("copy", (
            <>
              {applying.map((t) => {
                const live = store.applies[t.location_id];
                return (
                  <div key={t.location_id} className="run-live">
                    <div className="row-between small">
                      <span className="accent">Applying on {t.name} · {formatCount(live.files_done)} / {formatCount(live.files_total)} files</span>
                      <span className="row">
                        <span className="muted">{formatBytes(live.bytes_done)} / {formatBytes(live.bytes_total)}</span>
                        <PauseButton opId={`apply:${t.location_id}`} store={store} />
                        <button className="btn btn-sm btn-danger" onClick={() => stop(`apply:${t.location_id}`)}>Stop</button>
                      </span>
                    </div>
                    <Progress value={live.bytes_done} total={live.bytes_total} />
                    <div className="small muted ellipsis">{live.current}</div>
                  </div>
                );
              })}
              {ruleRuns.map(([id, p]) => (
                <div key={id} className="run-live">
                  <div className="row-between small">
                    <span className="accent">Manual job: {store.jobs.find((j) => j.id === id)?.name ?? id} · {formatCount(p.files_done)} / {formatCount(p.files_total)} files</span>
                    <span className="row">
                      <span className="muted">{formatBytes(p.bytes_done)} / {formatBytes(p.bytes_total)}</span>
                      <PauseButton opId={`job:${id}`} store={store} />
                      <button className="btn btn-sm btn-danger" onClick={() => stop(`job:${id}`)}>Stop</button>
                    </span>
                  </div>
                  <Progress value={p.bytes_done} total={p.bytes_total} />
                  <div className="small muted ellipsis">{p.current}</div>
                </div>
              ))}
              {applyReady.map((t) => {
                const held = store.health[t.location_id]?.needs_check;
                return (
                  <div key={t.location_id} className="target-row">
                    <OnlineDot online />
                    <span><b>{t.name}</b>: {plural(t.approved, "approved change")} ({formatBytes(t.bytes)}) ready.{held ? <span className="warn" title="Windows wants to check this disk first; copies to it wait. Drives → Tools → Scan and repair."> Held by Windows.</span> : ""}</span>
                    <span className="grow" />
                    <button className="btn btn-sm btn-primary" disabled={busy || !!held} onClick={() => act(() => api.applyActions(t.location_id), `Applying changes on ${t.name}…`)}>Apply approved</button>
                  </div>
                );
              })}
              {!copying && applyReady.length === 0 && <div className="small muted">Nothing to copy.</div>}
              {(copying || applyReady.length > 0) && settings && !settings.keep_awake && (
                <div className="small muted">The computer may sleep while copying (Settings → Keep awake).</div>
              )}
            </>
          ))}

          {section("eject", (
            <>
              {online.filter((t) => t.kind !== "cloud").map((t) => {
                const blocked = ejectBlocked(t.location_id);
                const scanningIt = store.scans[t.location_id] && !store.scans[t.location_id].done;
                const waits = t.pending > 0 || t.approved > 0;
                return (
                  <div key={t.location_id} className="target-row">
                    <OnlineDot online />
                    <b>{t.name}</b>
                    <KindBadge kind={t.kind} />
                    <span className="small muted ellipsis">{blocked ? "busy writing" : scanningIt ? "scanning" : waits ? `${plural(t.pending + t.approved, "change")} still waiting` : "done"}</span>
                    <span className="grow" />
                    <button className="btn btn-sm" disabled={!!blocked} title="Stop the app's work on it and eject it, with or without refreshing its record" onClick={() => disconnect(t)}>Safe disconnect</button>
                  </div>
                );
              })}
              {online.filter((t) => t.kind !== "cloud").length === 0 && (
                <div className="small muted">{waitingOffline.length > 0 ? `Next: connect ${list(waitingOffline.map((t) => t.name))}.` : "Done for today."}</div>
              )}
            </>
          ))}
        </>
      )}
    </div>
  );
}
