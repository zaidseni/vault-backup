import { useEffect, useState } from "react";
import { api, errorText, type ActionStatus, type FolderVault, type Recommendation, type Routine, type Settings as SettingsData, type TargetPlan } from "../api";
import { dayLabel, formatBytes, formatCount, timeAgo } from "../format";
import { askDisconnect, locationById, PauseButton, type Store } from "../store";
import Review from "../components/Review";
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

function list(names: string[]): string {
  if (names.length <= 1) return names.join("");
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

function plural(n: number, one: string, many = `${one}s`): string {
  return `${formatCount(n)} ${n === 1 ? one : many}`;
}

/** What "Approve all" did, and what it left on purpose. */
function approvedText(n: number, of: number): string {
  const left = of - n;
  return left > 0 ? `${plural(n, "change")} approved; ${formatCount(left)} left for you to look at` : `${plural(n, "change")} approved`;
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

/** "3 wait for Alpha, 2 for a scan of Beta". */
function waitsText(t: TargetPlan): string {
  return t.waiting_for.map((w, i) => `${formatCount(w.files)} ${i > 0 ? "" : w.files === 1 ? "waits " : "wait "}${w.what === t.name ? "until it is connected" : `for ${w.what}`}`).join(", ");
}

/** Something can start: ready, or only a scan away (which "Do it now" starts). */
const startable = (t: TargetPlan) => t.online && (t.ready > 0 || t.waiting_for.some((w) => w.what.split(" and ").every((x) => x.startsWith("a scan of "))));

export default function Pending({ store }: { store: Store }) {
  const plan = store.plan;
  const targets = plan?.targets ?? [];
  const online = targets.filter((t) => t.online);
  const [rec, setRec] = useState<Recommendation | null>(null);
  const [settings, setSettings] = useState<SettingsData | null>(null);
  const [assignments, setAssignments] = useState<FolderVault[]>([]);
  const [routines, setRoutines] = useState<Routine[]>([]);
  const suggested = routines.filter((r) => r.status === "suggested").length;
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
  const applyReady = targets.filter((t) => startable(t) && !applying.some((a) => a.location_id === t.location_id));
  // Approved, and nothing to do about it but connect a drive.
  const held = targets.filter((t) => t.approved > 0 && !startable(t) && !applying.some((a) => a.location_id === t.location_id));
  const waitingOffline = targets.filter((t) => !t.online && t.pending + t.approved > 0);
  const runningOn = (id: string) =>
    (store.scans[id] && !store.scans[id].done) || (store.applies[id] && !store.applies[id].done) || store.opStates.some((s) => s.key === `disconnect:${id}`);
  const writingTo = (id: string) => !!store.applies[id] && !store.applies[id].done;
  const ejecting = (id: string) => store.opStates.some((s) => s.key === `disconnect:${id}`);

  let step: StepId;
  if (copying) step = "copy";
  else if (scanning.length > 0) step = "scan";
  else if (online.length === 0) step = "connect";
  else if (decideTargets.length > 0) step = "decide";
  else if (applyReady.length > 0) step = "copy";
  else step = "eject";
  const stepIndex = STEPS.findIndex((s) => s.id === step);

  // No drive needed to decide: the plan is kept until they are here.
  const planAhead = waitingOffline.some((t) => t.pending > 0);
  // The current step's section is open; the user may open the others too.
  const [open, setOpen] = useState<Record<StepId, boolean>>({ connect: false, scan: false, decide: false, copy: false, eject: false });
  useEffect(() => {
    setOpen((o) => ({ ...o, [step]: true, ...(step === "connect" && planAhead ? { decide: true } : {}) }));
  }, [step, planAhead]);
  const toggle = (id: StepId) => setOpen((o) => ({ ...o, [id]: !o[id] }));

  // Review table: which drive, which filter. The
  // list of the first drive with decisions opens by itself; undefined = not
  // chosen yet, null = hidden.
  const [chosenVault, setReviewVault] = useState<string | null | undefined>(undefined);
  const reviewVault = chosenVault === undefined ? decideTargets[0]?.location_id ?? null : chosenVault;
  const [filter, setFilter] = useState<ActionStatus | "">("pending");
  useEffect(() => {
    if (store.focusVault) {
      setReviewVault(store.focusVault);
      setOpen((o) => ({ ...o, decide: true }));
      store.setFocusVault(null);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [store.focusVault]);

  const act = async (fn: () => Promise<unknown>, after?: string | ((result: unknown) => string)) => {
    setBusy(true);
    try {
      const result = await fn();
      if (after) store.toast(typeof after === "string" ? after : after(result), "success");
      await store.refreshPlan();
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
    if (l) void askDisconnect(store, l);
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
    scan: scanning.length > 0 ? `Scanning ${list(scanning.map(([id]) => (id === "candidates" ? "likely duplicates" : locationById(store, id)?.name ?? id)))}` : online.length === 0 ? "Waits for a drive" : "Nothing scanning",
    decide: decideTargets.length > 0 ? `${plural(toDecide, "change")} ${toDecide === 1 ? "waits" : "wait"} for you on ${list(decideTargets.map((t) => t.name))}` : waitingOffline.length > 0 && online.length === 0 ? `${plural(waitingOffline.reduce((s, t) => s + t.pending, 0), "change")} to decide ahead` : "Nothing to decide",
    copy: applying.length > 0 ? `Applying on ${list(applying.map((t) => t.name))}` : ruleRuns.length > 0 ? `${plural(ruleRuns.length, "manual job")} copying` : applyReady.length > 0 ? `${plural(applyReady.reduce((s, t) => s + (t.ready || t.approved), 0), "approved change")} ready` : held.length > 0 ? `${plural(held.reduce((s, t) => s + t.approved, 0), "approved change")} waiting for a drive` : "Nothing to copy",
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
            <p>One backup is five steps, and the app lights the one you are at: <b>Connect</b> the vault of the day, let it <b>Scan</b>, <b>Decide</b> on the changes it proposes, let it <b>Copy</b>, then <b>Eject</b> safely. You can <b>Decide</b> while a drive is away: the plan is kept, and checked again file by file when its drives are here. Nothing is written to a drive until you approve it, and every replaced or erased file goes to the drive's trash first.</p>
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
                  <span className="row nowrap"><span className="name">{id === "candidates" ? "Likely duplicates" : locationById(store, id)?.name ?? id}</span></span>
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
                    <button className="btn btn-sm btn-ghost" disabled={!!runningOn(l.id)} title="Reads every file that has no checksum yet, so a later verify can tell if it went bad. Can take hours; stop and go on any time" onClick={() => scan(l.id, true)}>Deep scan</button>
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
              {targets.filter((t) => t.pending + t.approved > 0).map((t) => {
                const isReview = reviewVault === t.location_id;
                return (
                  <div key={t.location_id} className="card">
                    <div className="card-head">
                      <OnlineDot online={t.online} />
                      <span title={t.online ? undefined : "Not connected. What you decide now is kept and checked again when it is"}><b>On {t.name}:</b> {changesSentence(t)}{t.approved > 0 && t.pending > 0 ? ` · ${formatCount(t.approved)} already approved` : t.pending === 0 ? " · all approved" : ""}</span>
                      <span className="row" style={{ marginLeft: "auto" }}>
                        <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => setReviewVault(isReview ? null : t.location_id)}>{isReview ? "Hide list" : "Review"}</button>
                        {t.pending > 0 && <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => act(() => api.decideAll(t.location_id, "rejected"), (n) => `${plural(Number(n), "change")} rejected`)}>Reject all</button>}
                        {t.pending > 0 && <button className="btn btn-sm btn-primary" disabled={busy} title="All but the careful ones: a newer copy on the vault, a different file in the way, or the erase of another version" onClick={() => act(() => api.decideAll(t.location_id, "approved"), (n) => approvedText(Number(n), t.pending))}>Approve all</button>}
                      </span>
                    </div>
                  </div>
                );
              })}
              {targets.filter((t) => t.void > 0).map((t) => (
                <div key={`v:${t.location_id}`} className="target-row">
                  <OnlineDot online={t.online} />
                  <span className="small muted" title="The file is gone, or is not the one you approved. Nothing was done with it">{plural(t.void, "approved change")} on <b>{t.name}</b> no longer {t.void === 1 ? "holds" : "hold"}.</span>
                  <span className="grow" />
                  <button className="btn btn-sm btn-ghost" onClick={() => { setFilter("void"); setReviewVault(t.location_id); }}>Look</button>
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
                <Review store={store} locationId={reviewTarget.location_id} name={reviewTarget.name} status={filter} setStatus={setFilter} routines={routines} busy={busy} act={act} />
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
                const unwell = store.health[t.location_id]?.needs_check;
                return (
                  <div key={t.location_id} className="target-row">
                    <OnlineDot online />
                    <span><b>{t.name}</b>: {t.ready > 0 ? <>{plural(t.ready, "approved change")} ({formatBytes(t.ready_bytes)}) ready.</> : <>{plural(t.approved, "approved change")}, scanned first.</>}{t.ready > 0 && t.waiting_for.length > 0 && <span className="small muted"> {waitsText(t)}.</span>}{unwell ? <span className="warn" title="Windows wants to check this disk first; copies to it wait. Drives → Tools → Scan and repair."> Held by Windows.</span> : ""}</span>
                    <span className="grow" />
                    <button className="btn btn-sm btn-primary" disabled={busy || !!unwell} onClick={() => act(() => api.applyActions(t.location_id), t.ready > 0 ? `Applying changes on ${t.name}…` : undefined)}>Do it now</button>
                  </div>
                );
              })}
              {held.map((t) => (
                <div key={t.location_id} className={`target-row ${t.online ? "" : "off"}`}>
                  <OnlineDot online={t.online} />
                  <span className="small muted"><b>{t.name}</b>: {waitsText(t)}.</span>
                </div>
              ))}
              {!copying && applyReady.length === 0 && held.length === 0 && <div className="small muted">Nothing to copy.</div>}
              {(copying || applyReady.length > 0) && settings && !settings.keep_awake && (
                <div className="small muted">The computer may sleep while copying (Settings → Keep awake).</div>
              )}
            </>
          ))}

          {section("eject", (
            <>
              {online.filter((t) => t.kind !== "cloud").map((t) => {
                const leaving = ejecting(t.location_id);
                const scanningIt = store.scans[t.location_id] && !store.scans[t.location_id].done;
                const waits = t.pending > 0 || t.approved > 0;
                return (
                  <div key={t.location_id} className="target-row">
                    <OnlineDot online />
                    <b>{t.name}</b>
                    <KindBadge kind={t.kind} />
                    <span className="small muted ellipsis">{leaving ? "ejecting" : writingTo(t.location_id) ? "copying" : scanningIt ? "scanning" : waits ? `${plural(t.pending + t.approved, "change")} still waiting` : "done"}</span>
                    <span className="grow" />
                    <button className="btn btn-sm" disabled={leaving} title="Stop the app's work on it and make it safe to unplug" onClick={() => disconnect(t)}>Eject</button>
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
