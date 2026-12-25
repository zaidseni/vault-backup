import { TWINS_WHY } from "./ui";
import { useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type ConflictAnswer, type ConflictQuestion, type DeniedFiles, type DeviceReport, type DiskInfo, type EjectBlocker, type FinishReport, type Location, type LocationKind, type ReadyReport, type Recommendation } from "../api";
import { formatMtime } from "../format";
import { describeTarget } from "./Recommendation";
import { formatBytes, formatCount } from "../format";
import { locationById, type Store } from "../store";
import { FinishSummary } from "./Finish";

export type Prompt =
  | { id: number; kind: "unknown-drive"; mount: string; disk: DiskInfo | null }
  | { id: number; kind: "formatted-drive"; mount: string; disk: DiskInfo | null; location: Location }
  | { id: number; kind: "scan-device"; location: Location; message: string | null }
  | { id: number; kind: "device-report"; report: DeviceReport }
  | { id: number; kind: "work-ready"; report: ReadyReport }
  | { id: number; kind: "notice"; title: string; text: string; tone: "info" | "warn" }
  | { id: number; kind: "catalog-corrupt"; text: string }
  | { id: number; kind: "backup-day"; rec: Recommendation }
  | { id: number; kind: "finish-report"; r: FinishReport }
  | { id: number; kind: "conflict"; q: ConflictQuestion }
  | { id: number; kind: "denied"; d: DeniedFiles }
  | { id: number; kind: "disconnect"; locationId: string; name: string; refresh: boolean; drives: string[]; ask: boolean };

type DistributiveOmit<T, K extends keyof never> = T extends unknown ? Omit<T, K> : never;
/** A prompt before it is queued (the queue assigns the id). */
export type PromptInput = DistributiveOmit<Prompt, "id">;

export default function Prompts({ prompts, dismiss, store }: { prompts: Prompt[]; dismiss: (id: number) => void; store: Store }) {
  // A question an operation is waiting on (a conflict, files Windows
  // refused) goes first: a copy must not sit behind a reminder. Then an
  // eject: somebody is standing there with a hand on the cable.
  const current = prompts.find((p) => p.kind === "conflict" || p.kind === "denied") ?? prompts.find((p) => p.kind === "disconnect") ?? prompts[0];
  if (!current) return null;
  return (
    <div className="modal-backdrop">
      <div className="modal">
        {current.kind === "unknown-drive" && <UnknownDrive p={current} dismiss={dismiss} store={store} />}
        {current.kind === "formatted-drive" && <FormattedDrive p={current} dismiss={dismiss} store={store} />}
        {current.kind === "scan-device" && <ScanDevice p={current} dismiss={dismiss} store={store} />}
        {current.kind === "device-report" && <DeviceReportPrompt p={current} dismiss={dismiss} store={store} />}
        {current.kind === "work-ready" && <WorkReady key={current.id} p={current} dismiss={dismiss} store={store} />}
        {current.kind === "catalog-corrupt" && <CatalogCorrupt p={current} dismiss={dismiss} store={store} />}
        {current.kind === "conflict" && <ConflictPrompt p={current} dismiss={dismiss} store={store} />}
        {current.kind === "denied" && <DeniedPrompt p={current} dismiss={dismiss} store={store} />}
        {current.kind === "disconnect" && <DisconnectPrompt key={current.id} p={current} dismiss={dismiss} store={store} />}
        {current.kind === "finish-report" && <FinishSummary r={current.r} close={() => dismiss(current.id)} store={store} />}
        {current.kind === "backup-day" && (
          <>
            <h3>Backup day</h3>
            {current.rec.targets.length === 0 ? (
              <p className="muted">Nothing is waiting: every file the app knows about is on a vault, up to date.</p>
            ) : (
              <>
                <p className="muted">Connect these drives together, then review and approve the pending changes:</p>
                <ul className="rec-list">
                  {current.rec.targets.map((t) => <li key={t.location_id}>{describeTarget(t)}</li>)}
                </ul>
              </>
            )}
            <div className="row-end">
              <button className="btn btn-ghost" onClick={() => dismiss(current.id)}>Later</button>
              <button className="btn btn-primary" onClick={() => { store.go("dashboard"); dismiss(current.id); }}>Open the overview</button>
            </div>
          </>
        )}
        {current.kind === "notice" && (
          <>
            <h3>{current.title}</h3>
            <p className={current.tone === "warn" ? "warn" : ""}>{current.text}</p>
            <div className="row-end">
              <button className="btn btn-primary" onClick={() => dismiss(current.id)}>OK</button>
            </div>
          </>
        )}
        {prompts.length > 1 && <div className="small muted modal-count">{prompts.length - 1} more waiting</div>}
      </div>
    </div>
  );
}

/** An eject from start to "you can unplug it": what the app waits for, and who is in the way. */
function DisconnectPrompt({ p, dismiss, store }: { p: Extract<Prompt, { kind: "disconnect" }>; dismiss: (id: number) => void; store: Store }) {
  const [ask, setAsk] = useState(p.ask);
  const [busy, setBusy] = useState(false);
  const now = ask ? undefined : store.ejects[p.locationId];
  const phase = now?.phase ?? "ejecting";
  const drives = now?.drives.length ? now.drives : p.drives;
  const others = drives.filter((d) => d !== p.name);

  const start = async (writing: "ask" | "stop" | "wait") => {
    setBusy(true);
    store.clearEject(p.locationId);
    try {
      const r = await api.prepareDisconnect(p.locationId, p.refresh, writing);
      setAsk(!r.started);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const end = async (b: EjectBlocker) => {
    const ok = await confirm(`End ${b.name}?\n\nAnything it has not saved is lost.`, { title: "End program", kind: "warning" });
    if (!ok) return;
    try {
      store.toast(`${await api.endBlocker(b.pid)} ended`);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };
  const together = others.length > 0 && <p className="small muted">{others.join(" and ")} {others.length === 1 ? "is" : "are"} on the same USB device and {others.length === 1 ? "leaves" : "leave"} with it.</p>;

  if (ask) {
    return (
      <>
        <h3>A copy is running on {p.name}</h3>
        <p className="muted">Stopping is safe: finished files stay, the half-copied one is removed, and approved changes continue the next time it is connected.</p>
        {together}
        <div className="row-end">
          <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Cancel</button>
          <button className="btn" disabled={busy} onClick={() => start("wait")}>Finish it, then eject</button>
          <button className="btn btn-primary" disabled={busy} onClick={() => start("stop")}>Stop it and eject</button>
        </div>
      </>
    );
  }
  if (phase === "ejected") {
    return (
      <>
        <h3 className="eject-ok">✓ Safe to unplug</h3>
        <p>{now!.message}</p>
        <div className="row-end"><button className="btn btn-primary" autoFocus onClick={() => dismiss(p.id)}>Done</button></div>
      </>
    );
  }
  const failed = phase === "failed";
  return (
    <>
      <h3>{failed ? `${p.name} is still in use. Do not unplug it yet.` : `Ejecting ${p.name}`}</h3>
      <p className={failed ? "warn" : "muted"}>{failed ? now!.message : <span className="pulse">{now?.message ?? "Asking Windows to let go"}</span>}</p>
      {!!now?.blockers.some((b) => b.can_end) && (
        <ul className="blockers">
          {now.blockers.filter((b) => b.can_end).map((b) => (
            <li key={b.pid}><b className="ellipsis" title={b.path}>{b.name}</b><button className="btn btn-sm" title="End this program so the drive can go" onClick={() => end(b)}>End program</button></li>
          ))}
        </ul>
      )}
      {together}
      <div className="row-end">
        {failed ? (
          <>
            <button className="btn btn-ghost" onClick={() => dismiss(p.id)}>Close</button>
            <button className="btn btn-primary" disabled={busy} onClick={() => start("ask")}>Try again</button>
          </>
        ) : (
          <>
            <button className="btn btn-ghost" title="Keep it connected" onClick={() => api.cancelOp(`disconnect:${p.locationId}`).catch(() => {})}>Cancel</button>
            <button className="btn" title="It carries on; you are told when you can unplug" onClick={() => dismiss(p.id)}>Hide</button>
          </>
        )}
      </div>
    </>
  );
}

/** A registered drive's physical disk came back without its marker: formatted, or the marker deleted. */
function FormattedDrive({ p, dismiss, store }: { p: Extract<Prompt, { kind: "formatted-drive" }>; dismiss: (id: number) => void; store: Store }) {
  const [asNew, setAsNew] = useState(false);
  const [busy, setBusy] = useState(false);
  if (asNew) return <UnknownDrive p={{ id: p.id, kind: "unknown-drive", mount: p.mount, disk: p.disk }} dismiss={dismiss} store={store} />;
  const keep = async () => {
    setBusy(true);
    try {
      const loc = await api.readoptLocation(p.location.id, p.mount);
      store.toast(`${loc.name} is back under its old record; scanning it now.`, "success");
      await store.refresh();
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <h3>{p.location.name} is back, but formatted</h3>
      <p className="muted">
        The disk at {p.mount}{p.disk?.name ? ` (“${p.disk.name}”)` : ""} has the hardware serial of <b>{p.location.name}</b>, but the app's marker is gone and the volume is new. Its files are rescanned either way.
      </p>
      <div className="choice-grid">
        <button className="choice" disabled={busy} onClick={keep}>
          <b>It is {p.location.name}: keep its record</b>
          <span className="small muted">Name, role, history and folder assignments stay. Old file records are replaced by a fresh scan.</span>
        </button>
        <button className="choice" disabled={busy} onClick={() => setAsNew(true)}>
          <b>Register it as a new drive</b>
          <span className="small muted">The old record stays offline as it is.</span>
        </button>
      </div>
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Not now</button>
      </div>
    </>
  );
}

function UnknownDrive({ p, dismiss, store }: { p: Extract<Prompt, { kind: "unknown-drive" }>; dismiss: (id: number) => void; store: Store }) {
  const [name, setName] = useState(p.disk?.name || p.mount.replace(/[\\/]+$/, ""));
  const [busy, setBusy] = useState(false);
  const register = async (kind: LocationKind) => {
    setBusy(true);
    try {
      await api.addLocation(name, kind, p.mount);
      const done: Record<LocationKind, string> = {
        vault: `${name} registered as a vault. Checking its folders and scanning it now.`,
        staging: `${name} registered as the staging drive. Its folders are ready and it is being scanned.`,
        device: `${name} registered. Its "to Backup" folder is ready.`,
        cloud: `${name} registered as a cloud folder.`,
        ignored: `${name} will be ignored from now on.`,
      };
      store.toast(done[kind], kind === "ignored" ? "info" : "success");
      await store.refresh();
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <h3>New drive detected: {p.mount}</h3>
      <p className="muted">
        {p.disk?.name ? `"${p.disk.name}" · ` : ""}
        {p.disk ? `${formatBytes(p.disk.total_bytes)} total, ${formatBytes(p.disk.free_bytes)} free${p.disk.removable ? ", removable" : ""}` : ""}
      </p>
      <label className="field">
        <span>Name</span>
        <input value={name} onChange={(e) => setName(e.target.value)} />
      </label>
      <div className="choice-grid">
        <button className="choice" disabled={busy || !name.trim()} onClick={() => register("vault")}>
          <b>This is a vault</b>
          <span className="small muted">Backups live here. Music, Documents, Pictures, Movies, Videos, Others and Unprocessed are created at its root and a full scan starts.</span>
        </button>
        <button className="choice" disabled={busy || !name.trim()} onClick={() => register("device")}>
          <b>Device to back up</b>
          <span className="small muted">A "to Backup" folder with the same seven folders is created at {p.mount}. Only what you put there is backed up; the rest of the drive is never touched.</span>
        </button>
        <button className="choice" disabled={busy || !name.trim()} onClick={() => register("staging")}>
          <b>Staging drive</b>
          <span className="small muted">Collects new and changed files from your devices so the vaults are written rarely, in batches. The seven folders are created at its root.</span>
        </button>
        <button className="choice" disabled={busy || !name.trim()} onClick={() => register("ignored")}>
          <b>Ignore this drive</b>
          <span className="small muted">Remember it and never ask again. Nothing on it is read or changed. You can give it a role later under Drives.</span>
        </button>
      </div>
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Decide later</button>
      </div>
    </>
  );
}

function ScanDevice({ p, dismiss, store }: { p: Extract<Prompt, { kind: "scan-device" }>; dismiss: (id: number) => void; store: Store }) {
  const scan = async () => {
    try {
      await api.startScan(p.location.id, false);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
    dismiss(p.id);
  };
  return (
    <>
      <h3>{p.location.name} connected</h3>
      <p className="muted">Its "to Backup" folder is in place{p.message ? ` (${p.message})` : ""}. Scan it now to find files that still need to reach a vault?</p>
      <div className="row-end">
        <button className="btn btn-ghost" onClick={() => dismiss(p.id)}>Later</button>
        <button className="btn btn-primary" onClick={scan}>Scan now</button>
      </div>
    </>
  );
}

/** The hierarchy prompt (design v4 §8, step 4): what a scanned device needs and where it can go right now. */
function DeviceReportPrompt({ p, dismiss, store }: { p: Extract<Prompt, { kind: "device-report" }>; dismiss: (id: number) => void; store: Store }) {
  const [busy, setBusy] = useState(false);
  const r = p.report;
  const vaults = r.targets.filter((t) => t.kind === "vault");
  const toStaging = r.targets.find((t) => t.kind === "staging");
  const awayVaults = r.folders.filter((f) => f.target_name && !f.target_online && f.waiting_files > 0).map((f) => f.target_name as string).filter((v, i, a) => a.indexOf(v) === i);
  const newFolders = r.folders.filter((f) => f.rule_status === "proposed" || f.rule_status === "none").map((f) => f.folder);
  const go = async (targetId: string) => {
    setBusy(true);
    try {
      const res = await api.approveDevice(r.location.id, targetId);
      store.toast(res.message, res.approved > 0 ? "success" : "info");
      await store.refreshPlan();
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const review = (targetId?: string) => {
    if (targetId) store.setFocusVault(targetId);
    store.go("pending");
    dismiss(p.id);
  };
  return (
    <>
      <h3>{r.location.name} scanned</h3>
      <p className="muted">
        {r.waiting_files > 0
          ? <>{formatCount(r.waiting_files)} file{r.waiting_files === 1 ? "" : "s"} ({formatBytes(r.waiting_bytes)}) on it {r.waiting_files === 1 ? "is" : "are"} not on a vault yet.</>
          : <>Everything {r.location.twins > 0 ? "else " : ""}on it is already on a vault.</>}
      </p>
      {r.location.twins > 0 && <p className="warn" title={TWINS_WHY}>{formatCount(r.location.twins)} file names differ only in capitals; those files are not backed up.</p>}
      {(vaults.length > 0 || toStaging || newFolders.length > 0) && (
        <ul className="plain report-lines">
          {vaults.map((t) => (
            <li key={t.location_id} className="row-between">
              <span>{t.online ? <><b>{t.name}</b> is connected: {formatCount(t.files)} file{t.files === 1 ? "" : "s"} ({formatBytes(t.bytes)}) can go straight to it.</> : <><b>{t.name}</b> is away; {formatCount(t.files)} file{t.files === 1 ? "" : "s"} ({formatBytes(t.bytes)}) wait for it.</>}</span>
              {t.online ? <button className="btn btn-sm btn-primary" disabled={busy} onClick={() => go(t.location_id)}>Copy now</button> : <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => review(t.location_id)}>Review</button>}
            </li>
          ))}
          {toStaging && (
            <li className="row-between">
              <span>{awayVaults.length > 0 ? `${awayVaults.join(", ")} ${awayVaults.length === 1 ? "is" : "are"} away. ` : ""}{formatCount(toStaging.files)} file{toStaging.files === 1 ? "" : "s"} ({formatBytes(toStaging.bytes)}) can wait on the transit drive <b>{toStaging.name}</b>{toStaging.online ? "" : ", which is not connected"}.</span>
              {toStaging.online ? <button className="btn btn-sm btn-primary" disabled={busy} onClick={() => go(toStaging.location_id)}>Stage now</button> : <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => review(toStaging.location_id)}>Review</button>}
            </li>
          )}
          {newFolders.length > 0 && (
            <li className="row-between">
              <span>{newFolders.length === 1 ? "One folder has" : `${newFolders.length} folders have`} no routine yet: <b>{newFolders.join(", ")}</b>.</span>
              <button className="btn btn-sm" disabled={busy} onClick={() => { store.go("routines"); dismiss(p.id); }}>Routines</button>
            </li>
          )}
        </ul>
      )}
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Later</button>
      </div>
    </>
  );
}

const FAULT: Record<string, string> = {
  changed: "changed since you approved",
  in_way: "met another file at the destination",
  gone: "no longer there",
  moved: "moved elsewhere",
  different: "not a copy after all",
  confirm: "to confirm once more",
};

/** After the scan of drives that came: what can be done now, what waits, and what no longer holds. */
function WorkReady({ p, dismiss, store }: { p: Extract<Prompt, { kind: "work-ready" }>; dismiss: (id: number) => void; store: Store }) {
  const [busy, setBusy] = useState(false);
  const r = p.report;
  const names = r.drives.map((d) => d.name).join(" and ");
  const what = [
    r.copies && `copy ${formatCount(r.copies)}`,
    r.moves && `move ${formatCount(r.moves)}`,
    r.erases && `erase ${formatCount(r.erases)} (to the trash)`,
  ].filter(Boolean).join(", ");
  // Nothing approved, only proposals: the shortcut takes those of the drives that came.
  const proposals = r.ready === 0 && r.faults.length === 0 ? (store.plan?.targets ?? []).filter((t) => t.online && t.pending > 0 && r.drives.some((d) => d.location_id === t.location_id)) : [];

  const run = async (ids: string[], approve: boolean) => {
    setBusy(true);
    try {
      for (const id of ids) {
        if (approve) await api.decideAll(id, "approved");
        await api.applyActions(id);
      }
      store.toast(`Working on ${ids.map((id) => locationById(store, id)?.name ?? "the drive").join(" and ")}…`, "success");
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
      setBusy(false);
    }
    await store.refreshPlan();
  };
  const review = () => {
    const id = r.review ?? r.targets[0];
    if (id) store.setFocusVault(id);
    store.go("pending");
    dismiss(p.id);
  };
  return (
    <>
      <h3>{names} checked</h3>
      <ul className="plain report-lines">
        {r.ready > 0 && <li><b className="ok">Ready now:</b> {what}{r.copy_bytes > 0 && <span className="muted"> · {formatBytes(r.copy_bytes)}</span>}</li>}
        {r.waiting.map((w) => <li key={w.what} className="muted">{formatCount(w.files)} {w.files === 1 ? "waits" : "wait"} for {w.what}</li>)}
        {r.faults.map((f) => <li key={f.kind} className="warn" title={`${f.sample.join("\n")}${f.files > f.sample.length ? `\nand ${formatCount(f.files - f.sample.length)} more` : ""}`}>{formatCount(f.files)} {FAULT[f.kind] ?? "no longer valid"}</li>)}
        {r.to_decide > 0 && <li className="muted">{formatCount(r.to_decide)} new {r.to_decide === 1 ? "change" : "changes"} to look at</li>}
      </ul>
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Later</button>
        <button className={`btn ${r.ready === 0 && proposals.length === 0 ? "btn-primary" : ""}`} disabled={busy} onClick={review}>Review</button>
        {r.ready > 0 && <button className="btn btn-primary" disabled={busy} title="Erased and replaced files go to the drive's trash first" onClick={() => run(r.targets, false)}>Do it now</button>}
        {proposals.length > 0 && <button className="btn btn-primary" disabled={busy} title="Erased and replaced files go to the drive's trash first; the careful ones stay for you" onClick={() => run(proposals.map((t) => t.location_id), true)}>Approve all & start</button>}
      </div>
    </>
  );
}

function CatalogCorrupt({ p, dismiss, store }: { p: Extract<Prompt, { kind: "catalog-corrupt" }>; dismiss: (id: number) => void; store: Store }) {
  const [busy, setBusy] = useState(false);
  const reset = async () => {
    setBusy(true);
    try {
      await api.resetCatalog();
      store.toast("Catalog reset. Connected drives are being registered again from their markers.", "success");
      await store.refresh();
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <h3>The catalog needs a reset</h3>
      <p className="warn">{p.text}</p>
      <p className="muted small">The catalog is only the app's record of what is on your drives; no files on any drive are touched. The damaged file is kept next to the new one.</p>
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Later</button>
        <button className="btn btn-primary" disabled={busy} onClick={reset}>{busy ? "Resetting…" : "Reset catalog"}</button>
      </div>
    </>
  );
}

function ConflictPrompt({ p, dismiss, store }: { p: Extract<Prompt, { kind: "conflict" }>; dismiss: (id: number) => void; store: Store }) {
  const [all, setAll] = useState(false);
  const [busy, setBusy] = useState(false);
  const q = p.q;
  const answer = async (choice: ConflictAnswer["choice"]) => {
    setBusy(true);
    try {
      await api.answerConflict(q.id, { choice, apply_to_all: all });
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
      dismiss(p.id);
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <h3>This file is already there</h3>
      <p className="muted small" style={{ margin: 0 }}>{q.rel}</p>
      <div className="conflict-sides">
        <div>
          <b>Incoming</b>
          <div>{formatBytes(q.incoming.size)} · {formatMtime(q.incoming.mtime)}{!q.existing_newer && q.incoming.mtime > q.existing.mtime + 2 ? " · newer" : ""}</div>
          <div className="path">{q.incoming.path}</div>
        </div>
        <div>
          <b>Already there</b>
          <div>{formatBytes(q.existing.size)} · {formatMtime(q.existing.mtime)}{q.existing_newer ? " · newer" : ""}</div>
          <div className="path">{q.existing.path}</div>
        </div>
      </div>
      <p className="small muted">A replaced file goes to the drive's trash folder first, so this can be undone. "Keep both" writes the incoming one as "name (2).ext".</p>
      {q.remaining > 0 && (
        <label className="check">
          <input type="checkbox" checked={all} onChange={(e) => setAll(e.target.checked)} />
          <span>Do the same for the remaining {formatCount(q.remaining)} file{q.remaining === 1 ? "" : "s"} that are already there</span>
        </label>
      )}
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => answer("cancel")}>Stop the operation</button>
        <button className="btn" disabled={busy} onClick={() => answer("skip")}>Skip</button>
        <button className="btn" disabled={busy} onClick={() => answer("keep_both")}>Keep both</button>
        <button className="btn btn-primary" disabled={busy} onClick={() => answer("replace")}>Replace</button>
      </div>
    </>
  );
}

function DeniedPrompt({ p, dismiss, store }: { p: Extract<Prompt, { kind: "denied" }>; dismiss: (id: number) => void; store: Store }) {
  const [busy, setBusy] = useState(false);
  const d = p.d;
  const n = d.items.length;
  const retry = async () => {
    setBusy(true);
    try {
      const r = await api.retryElevated(d);
      store.toast(`As administrator: ${r.message}${r.errors.length ? ` · ${r.errors[0]}` : ""}`, r.ok ? "success" : "error");
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
      setBusy(false);
    }
  };
  return (
    <>
      <h3>Windows refused {n === 1 ? "a file" : `${formatCount(n)} files`}</h3>
      <p className="muted small">
        {n === 1 ? "This file" : "These files"} could not be written with your normal rights ("Access is denied"). The rest of the operation went ahead.
        Retrying as administrator runs just {n === 1 ? "this copy" : "these copies"} in a small helper with elevated rights; Windows shows one prompt.
      </p>
      <ul className="role-history small muted">
        {d.items.slice(0, 6).map((i) => <li key={i.dst}>{i.dst}</li>)}
        {n > 6 && <li>… and {formatCount(n - 6)} more</li>}
      </ul>
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Not now</button>
        <button className="btn btn-primary" disabled={busy} onClick={retry}>{busy ? "Waiting for Windows…" : "Retry as administrator"}</button>
      </div>
    </>
  );
}
