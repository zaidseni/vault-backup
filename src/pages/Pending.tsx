import { useEffect, useState } from "react";
import { api, errorText, type ActionStatus, type FolderRow, type FolderVault, type Recommendation, type Routine, type Settings as SettingsData, type TargetPlan } from "../api";
import { dayLabel, formatBytes, formatCount } from "../format";
import { everyChange, type Store } from "../store";
import { FolderTable, KeptOn, nFiles, told, useFolders, useFolderSteps, type Twice } from "../components/folders";
import Review from "../components/Review";
import Suggestions from "../components/Suggestions";
import { Empty, Help, OnlineDot, PageHead } from "../components/ui";
import { allWork, WorkBar } from "../components/Work";

/// The Back up page: what is under way, then the folders that have something
/// to copy, then every single change for who wants to see it. The app works
/// out the drives; one is named only when it has to be connected.

function plural(n: number, one: string, many = `${one}s`): string {
  return `${formatCount(n)} ${n === 1 ? one : many}`;
}

/** "3 wait for Alpha, 2 for a scan of Beta". */
function waitsText(t: TargetPlan): string {
  return t.waiting_for.map((w, i) => `${formatCount(w.files)} ${i > 0 ? "" : w.files === 1 ? "waits " : "wait "}${w.what === t.name ? "until it is connected" : `for ${w.what}`}`).join(", ");
}

/** Something can start: ready, or only a scan away (which "Do it now" starts). */
const startable = (t: TargetPlan) => t.online && (t.ready > 0 || t.waiting_for.some((w) => w.what.split(" and ").every((x) => x.startsWith("a scan of "))));

const toCopy = (r: FolderRow) => r.new + r.changed + r.older + r.going > 0;
const noTwice = (): Twice => ({ files: 0, bytes: 0, scope: "within" });

export default function Pending({ store }: { store: Store }) {
  const targets = store.plan?.targets ?? [];
  const [again, setAgain] = useState(0);
  const { tree, failed, key } = useFolders(store, again);
  const steps = useFolderSteps(store, () => setAgain((n) => n + 1));
  const [rec, setRec] = useState<Recommendation | null>(null);
  const [settings, setSettings] = useState<SettingsData | null>(null);
  const [assignments, setAssignments] = useState<FolderVault[]>([]);
  const [routines, setRoutines] = useState<Routine[]>([]);
  const suggested = routines.filter((r) => r.status === "suggested").length;
  const [busy, setBusy] = useState(false);
  const realVaults = store.locations.filter((l) => l.kind === "vault");
  const [filter, setFilter] = useState<ActionStatus | "">("pending");
  /** Null: open when what waits can only be decided there. */
  const [every, setEvery] = useState<boolean | null>(() => everyChange.take());
  useEffect(() => {
    const show = () => { if (everyChange.take()) { setEvery(true); document.getElementById("every")?.scrollIntoView({ behavior: "smooth" }); } };
    window.addEventListener("vb:every", show);
    return () => window.removeEventListener("vb:every", show);
  }, []);

  useEffect(() => {
    api.recommendation().then(setRec).catch(() => setRec(null));
    api.folderVaults().then(setAssignments).catch(() => setAssignments([]));
    api.listRoutines().then(setRoutines).catch(() => setRoutines([]));
  }, [key]);
  useEffect(() => {
    api.getSettings().then(setSettings).catch(() => setSettings(null));
  }, []);
  // Asked for from another page; the list narrows itself to the drive.
  useEffect(() => {
    if (store.focusVault) setEvery(true);
  }, [store.focusVault]);

  const applying = targets.filter((t) => store.applies[t.location_id] && !store.applies[t.location_id].done);
  const copies = allWork(store).filter((w) => !w.done && /^(apply|job):/.test(w.key));
  const applyReady = targets.filter((t) => startable(t) && !applying.some((a) => a.location_id === t.location_id));
  // Approved, and nothing to do about it but connect a drive.
  const held = targets.filter((t) => t.approved > 0 && !startable(t) && !applying.some((a) => a.location_id === t.location_id));
  const pending = targets.reduce((s, t) => s + t.pending, 0);

  const act = async (fn: () => Promise<unknown>, after?: string) => {
    setBusy(true);
    try {
      await fn();
      if (after) store.toast(after, "success");
      await store.refreshPlan();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const assign = (folder: string, locationId: string | null) =>
    act(async () => {
      await api.setFolderVault(folder, locationId);
      setAssignments(await api.folderVaults());
    });
  const stop = (opId: string) => api.cancelOp(opId).catch((e) => store.toast(errorText(e), "error"));

  const sum = tree?.sum;
  const showEvery = every ?? (pending > 0 && sum?.ready === 0);
  const day = rec?.backup_day ? "Today is a backup day." : rec?.next_backup_day ? `Next backup day: ${dayLabel(rec.next_backup_day)}.` : undefined;

  return (
    <div className="page">
      {steps.menu}
      <PageHead
        title="Back up"
        help={
          <>
            <p>The folders with something new. The app knows which drives they go to; when one has to be connected it says so, and what you decided waits for it.</p>
            <p>Nothing is copied, replaced or erased without your click.</p>
          </>
        }
      >
        {day && <span className="small muted">{day}</span>}
        {sum && sum.ready > 0 && (
          <button className="btn btn-primary" disabled={steps.busy} title={`${nFiles(sum.ready)}, new and changed`} onClick={() => void steps.step(async () => told(await api.folderBackUp(""), "Backing up"))}>Back up everything ({formatCount(sum.ready)})</button>
        )}
      </PageHead>

      {targets.length === 0 ? (
        <Empty title="No vault yet">Register one under <b>Drives</b>.</Empty>
      ) : (
        <>
          <Suggestions store={store} />

          {(copies.length > 0 || applyReady.length > 0 || held.length > 0) && (
            <section className="panel">
              {copies.map((w) => (
                <div key={w.key} className="scan-row">
                  <span className="name ellipsis" title={w.title}>{w.title}</span>
                  <WorkBar w={w} className="grow" />
                  <span className="row-end"><button className="btn btn-sm btn-danger" onClick={() => stop(w.key)}>Stop</button></span>
                </div>
              ))}
              {applyReady.map((t) => {
                const unwell = store.health[t.location_id]?.needs_check;
                return (
                  <div key={t.location_id} className="target-row">
                    <OnlineDot online />
                    <span><b>{t.name}</b>: {t.ready > 0 ? <>{plural(t.ready, "approved change")} ({formatBytes(t.ready_bytes)}) ready.</> : <>{plural(t.approved, "approved change")}, scanned first.</>}{t.ready > 0 && t.waiting_for.length > 0 && <span className="small muted"> {waitsText(t)}.</span>}{unwell ? <span className="warn" title="Windows wants to check this disk first; copies to it wait. Drives → Tools → Scan and repair."> Held by Windows.</span> : ""}</span>
                    <span className="grow" />
                    <button className="btn btn-sm btn-ghost" title="See what it is, or take some of it off" onClick={() => store.go("scheduled")}>See</button>
                    <button className="btn btn-sm btn-primary" disabled={busy || !!unwell} onClick={() => act(() => api.applyActions(t.location_id), t.ready > 0 ? `Applying changes on ${t.name}…` : undefined)}>Do it now</button>
                  </div>
                );
              })}
              {held.map((t) => (
                <div key={t.location_id} className={`target-row ${t.online ? "" : "off"}`}>
                  <OnlineDot online={t.online} />
                  <span className="small muted"><b>{t.name}</b>: {waitsText(t)}.</span>
                  <span className="grow" />
                  <button className="btn btn-sm btn-ghost" title="See what waits, or take some of it off" onClick={() => store.go("scheduled")}>See</button>
                </div>
              ))}
              {(copies.length > 0 || applyReady.length > 0) && settings && !settings.keep_awake && (
                <div className="small muted">The computer may sleep while copying (Settings → Keep awake).</div>
              )}
            </section>
          )}

          <section>
            <div className="section-head"><h2>Folders</h2></div>
            {failed ? <div className="small warn">{failed}</div> : !tree ? <div className="small muted">Reading…</div>
              : !tree.rows.some(toCopy) ? <div className="small muted">Nothing new to back up.</div>
              : <FolderTable store={store} roots={tree.rows} only={toCopy} reloadKey={key} steps={steps} twice={noTwice} />}
          </section>

          {(realVaults.length > 1 || suggested > 0) && (
            <details className="more-block">
              <summary>Where new files go</summary>
              <div className="step-body">
                {realVaults.length > 1 && (
                  <div className="card">
                    <div className="card-head"><b>Which vault each folder lives on</b><Help>Files from a folder go to its assigned vault. Unassigned folders are suggested by free space.</Help></div>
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
              </div>
            </details>
          )}

              {targets.filter((t) => t.void > 0).map((t) => (
                <div key={`v:${t.location_id}`} className="target-row">
                  <OnlineDot online={t.online} />
                  <span className="small muted" title="The file is gone, or is not the one you approved. Nothing was done with it">{plural(t.void, "approved change")} on <b>{t.name}</b> no longer {t.void === 1 ? "holds" : "hold"}.</span>
                  <span className="grow" />
                  <button className="btn btn-sm btn-ghost" onClick={() => store.go("scheduled")}>See</button>
                </div>
              ))}
              {targets.filter((t) => t.scheduled > 0).map((t) => (
                <div key={`s:${t.location_id}`} className="card"><div className="card-head">
                  <OnlineDot online={t.online} />
                  <span className="small muted" title="From routines that act without asking; each waits for its moment and its drives">{plural(t.scheduled, "change")} on <b>{t.name}</b> {t.scheduled === 1 ? "runs" : "run"} by {t.scheduled === 1 ? "itself" : "themselves"} ({formatBytes(t.scheduled_bytes)}).</span>
                  <span className="grow" />
                  <button className="btn btn-sm btn-ghost" onClick={() => store.go("scheduled")}>See</button>
                </div></div>
              ))}
          <details className="more-block" id="every" open={showEvery}>
            <summary onClick={(e) => { e.preventDefault(); setEvery(!showEvery); }}>Every change{pending > 0 ? ` (${formatCount(pending)})` : ""}</summary>
            {showEvery && <div className="step-body"><Review store={store} status={filter} setStatus={setFilter} routines={routines} busy={busy} act={act} /></div>}
          </details>
        </>
      )}
      <KeptOn store={store} />
    </div>
  );
}
