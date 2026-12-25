import { Fragment, useEffect, useMemo, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type Change, type JobProgress, type ScanProgress, type Session } from "../api";
import { actionLabel, formatBytes, formatCount, formatDate, scanPhaseText, scanReads } from "../format";
import { locationById, type Page, type Store } from "../store";
import { FinishButton } from "../components/Finish";
import { Empty, Help, PageHead, Progress } from "../components/ui";
import { sortBy, Th, useContextMenu, useSort, type MenuItem } from "../components/desk";

interface Row {
  key: string;
  title: string;
  detail: string;
  value: number;
  total: number;
  current: string;
  pausable: boolean;
}

/** History: what runs now, every backup session, and the change log with undo. */
export default function History({ store, page }: { store: Store; page: Page }) {
  return (
    <div className="page">
      <PageHead
        title="History"
        help={
          <>
            <p><b>Running now</b> is everything the app is doing at this moment. Pausing a copy holds it at the next block; stopping leaves no half-written file behind.</p>
            <p><b>Sessions</b> is every time approved changes were applied on a drive, with an Undo for the whole session.</p>
            <p><b>Change log</b> is every change the app made to a file, one row each, with its undo: every change can be undone until the trash that holds what it displaced is emptied.</p>
          </>
        }
      />
      {page === "activity" && <RunningNow store={store} />}
      {page === "sessions" && <Sessions store={store} />}
      {page === "changes" && <ChangeLog store={store} />}
    </div>
  );
}

function RunningNow({ store }: { store: Store }) {
  const states = store.opStates;
  const rows: Row[] = [];
  for (const [id, s] of Object.entries(store.scans) as [string, ScanProgress][]) {
    if (s.done) continue;
    const loc = locationById(store, id);
    const hashing = scanReads(s.phase);
    rows.push({
      key: id === "candidates" ? "hash-candidates" : `scan:${id}`,
      title: id === "candidates" ? "Checksumming likely duplicates" : `Scanning ${loc?.name ?? id}`,
      detail: hashing && s.phase !== "comparing" ? `${scanPhaseText(s)} · ${formatCount(s.hash_done)} of ${formatCount(s.hash_total)} files` : scanPhaseText(s),
      value: hashing ? s.hash_bytes_done : s.files,
      total: hashing ? s.hash_bytes_total : s.expected_files > 0 ? Math.max(s.expected_files, s.files + 1) : 0,
      current: s.current,
      pausable: false,
    });
  }
  const jobRows = (map: Record<string, JobProgress>, prefix: string, label: (id: string) => string) => {
    for (const [id, p] of Object.entries(map)) {
      if (p.done) continue;
      rows.push({ key: prefix ? `${prefix}:${id}` : id, title: label(id), detail: `${p.phase} · ${formatCount(p.files_done)} / ${formatCount(p.files_total)} files · ${formatBytes(p.bytes_done)} / ${formatBytes(p.bytes_total)}`, value: p.bytes_done, total: p.bytes_total, current: p.current, pausable: true });
    }
  };
  jobRows(store.runs, "job", (id) => `Manual job: ${store.jobs.find((j) => j.id === id)?.name ?? id}`);
  jobRows(store.applies, "apply", (id) => `Applying changes on ${locationById(store, id)?.name ?? id}`);
  jobRows(store.fileOps, "", () => "Copying files");
  for (const s of states) {
    if (rows.some((r) => r.key === s.key)) continue;
    const [kind, id] = s.key.split(":");
    rows.push({ key: s.key, title: kind === "disconnect" ? `Ejecting ${locationById(store, id ?? "")?.name ?? id}` : s.key, detail: "running", value: 0, total: 0, current: "", pausable: false });
  }
  const pausedKeys = new Set(states.filter((s) => s.paused).map((s) => s.key));
  const waitingKeys = new Set(states.filter((s) => s.waiting).map((s) => s.key));
  const act = async (f: () => Promise<unknown>) => {
    try {
      await f();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };
  return (
    <section>
      <div className="section-head row-between"><h2>Running now</h2><FinishButton store={store} /></div>
      {rows.length === 0 ? (
        <div className="small muted">Nothing is running.</div>
      ) : (
        <div className="ops-bar">
          {rows.map((r) => (
            <div key={r.key} className="op-row">
              <div>
                <div className="row-between small">
                  <span className="accent">{r.title}{pausedKeys.has(r.key) ? " · paused" : ""}{waitingKeys.has(r.key) ? " · waiting for your answer" : ""}</span>
                  <span className="muted">{r.detail}</span>
                </div>
                {r.total > 0 && <Progress value={r.value} total={r.total} />}
                {r.current && <div className="small muted ellipsis">{r.current}</div>}
              </div>
              <div className="row">
                {r.pausable && <button className="btn btn-sm" onClick={() => void store.setPaused(r.key, !pausedKeys.has(r.key))}>{pausedKeys.has(r.key) ? "Resume" : "Pause"}</button>}
                <button className="btn btn-sm btn-danger" onClick={() => act(() => api.cancelOp(r.key))}>Stop</button>
              </div>
            </div>
          ))}
        </div>
      )}
    </section>
  );
}

/** "4 min" between two timestamps. */
function duration(from: string, to: string): string {
  const s = Math.max(0, Math.round((new Date(to).getTime() - new Date(from).getTime()) / 1000));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.round(s / 60)} min`;
  return `${Math.floor(s / 3600)} h ${Math.round((s % 3600) / 60)} min`;
}

/** "will put back 2 files, remove 312; 7 cannot be undone (trash emptied)" */
function undoSentence(p: { put_back: number; remove: number; gone: number; undone: number; gone_why: string[] }): string {
  const parts: string[] = [];
  if (p.put_back) parts.push(`put back ${formatCount(p.put_back)} file${p.put_back === 1 ? "" : "s"}`);
  if (p.remove) parts.push(`remove ${formatCount(p.remove)} copied file${p.remove === 1 ? "" : "s"} (to the trash)`);
  let s = parts.length ? `Undo will ${parts.join(" and ")}.` : "Nothing in this session can be undone now.";
  if (p.gone) s += ` ${formatCount(p.gone)} cannot be undone${p.gone_why.length ? ` (${p.gone_why.join("; ")})` : ""}.`;
  if (p.undone) s += ` ${formatCount(p.undone)} already undone.`;
  return s;
}

function Sessions({ store }: { store: Store }) {
  const [sessions, setSessions] = useState<Session[] | null>(null);
  const [busy, setBusy] = useState<number | null>(null);
  const [openId, setOpenId] = useState<number | null>(null);
  const sorter = useSort("sessions", { col: "started", dir: -1 });
  const ctx = useContextMenu();
  const refreshKey = store.plan?.done ?? 0;
  useEffect(() => {
    api.listSessions(200).then(setSessions).catch((e) => { store.toast(errorText(e), "error"); setSessions([]); });
    // `store` changes every app render; refetch only when a session ends.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshKey]);

  const undo = async (s: Session) => {
    setBusy(s.id);
    try {
      const plan = await api.undoSessionPlan(s.id);
      if (!plan.online) {
        store.toast(`Connect ${plan.location_name} to undo this session.`, "info");
        return;
      }
      if (plan.put_back + plan.remove === 0) {
        store.toast(undoSentence(plan), "info");
        return;
      }
      const ok = await confirm(`${undoSentence(plan)}\n\nUndo this session on ${plan.location_name}? Each undo is itself logged and can be undone in turn.`, { title: "Undo session", kind: "warning", okLabel: "Undo", cancelLabel: "Keep" });
      if (!ok) return;
      const r = await api.undoSession(s.id);
      store.toast(`${formatCount(r.undone)} change${r.undone === 1 ? "" : "s"} undone${r.skipped ? `, ${formatCount(r.skipped)} could not be` : ""}${r.failed ? `, ${formatCount(r.failed)} failed` : ""}`, r.failed ? "error" : "success");
      if (r.errors.length) store.toast(r.errors.slice(0, 3).join("\n"), "error");
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(null);
    }
  };

  const undoable = (s: Session) => s.copied + s.replaced + s.erased + s.released > 0;
  const openChanges = (s: Session) => { sessionFilter.set(s.id); store.go("changes"); };
  const rows = sortBy(sessions ?? [], sorter.sort, {
    drive: (s) => s.location_name,
    started: (s) => s.started_at,
    result: (s) => s.status,
    changes: (s) => s.copied + s.replaced + s.erased + s.released,
    size: (s) => s.bytes,
  });
  const items = (s: Session): MenuItem[] => [
    { label: "Changes", primary: true, title: "Every change of this session, one per row", onClick: () => openChanges(s) },
    { label: "Undo…", disabled: !undoable(s) || s.status === "running" || busy === s.id, title: "Put back what it replaced or erased and remove what it copied, newest first, as far as the trash allows", onClick: () => undo(s) },
    "-",
    { label: "Open drive", onClick: () => { store.setFocusDrive(s.location_id); store.go("locations"); } },
  ];
  return (
    <section>
      <div className="section-head"><h2 title="Click a row for its counts, double-click for its changes, right-click for actions">Sessions</h2></div>
      {ctx.menu}
      {sessions && sessions.length === 0 && (
        <Empty title="No sessions yet">Recorded when approved changes are applied.</Empty>
      )}
      {sessions && sessions.length > 0 && (
        <table className="table compact sessions">
          <thead>
            <tr>
              <th className="chev-col" />
              <Th col="drive" s={sorter}>Drive</Th>
              <Th col="started" s={sorter}>Started</Th>
              <Th col="result" s={sorter}>Result</Th>
              <Th col="changes" s={sorter}>Changes</Th>
              <Th col="size" s={sorter} className="right">Size</Th>
            </tr>
          </thead>
          <tbody>
            {rows.map((s) => {
              const open = openId === s.id;
              return (
                <Fragment key={s.id}>
                  <tr className={`pick ${open ? "open" : ""}`} onClick={() => setOpenId(open ? null : s.id)} onDoubleClick={() => openChanges(s)} onContextMenu={(e) => ctx.open(e, items(s))}>
                    <td className="chev-col"><span className={`chev ${open ? "open" : ""}`}>▶</span></td>
                    <td><span className="name" title={s.location_name}>{s.location_name}</span></td>
                    <td className="small nowrap" title={s.finished_at ? `finished ${formatDate(s.finished_at)}, took ${duration(s.started_at, s.finished_at)}` : "running"}>{formatDate(s.started_at)}</td>
                    <td className="small"><span className={`status status-${s.status}`}>{s.status.replace(/_/g, " ")}</span></td>
                    <td className="small" title={breakdown(s)}>{summary(s)}</td>
                    <td className="right nowrap small">{formatBytes(s.bytes)}</td>
                  </tr>
                  {open && (
                    <tr className="detail">
                      <td />
                      <td colSpan={5}>
                        <div className="detail-grid">
                          <dl className="kv">
                            <dt>Copied</dt><dd>{formatCount(s.copied)}</dd>
                            <dt>Replaced</dt><dd>{formatCount(s.replaced)}</dd>
                            <dt>Erased</dt><dd>{formatCount(s.erased)}</dd>
                            <dt>Released</dt><dd>{formatCount(s.released)}</dd>
                          </dl>
                          <dl className="kv">
                            <dt>Waiting</dt><dd title="Changes that still need a drive that was not connected">{formatCount(s.waiting)}</dd>
                            <dt>Failed</dt><dd className={s.failed ? "warn" : ""}>{formatCount(s.failed)}</dd>
                            <dt>Finished</dt><dd>{s.finished_at ? `${formatDate(s.finished_at)} · ${duration(s.started_at, s.finished_at)}` : "running"}</dd>
                            <dt>Drive</dt><dd><button className="link-btn" onClick={() => { store.setFocusDrive(s.location_id); store.go("locations"); }}>{s.location_name}</button></dd>
                          </dl>
                          <div className="row">
                            <button className="btn btn-sm" title="Every change of this session, one per row" onClick={() => openChanges(s)}>Changes</button>
                            {undoable(s) && s.status !== "running" && <button className="btn btn-sm btn-ghost" disabled={busy === s.id} title="Put back what this session replaced or erased and remove what it copied, newest first, as far as the trash still allows" onClick={() => undo(s)}>{busy === s.id ? "Undoing…" : "Undo…"}</button>}
                          </div>
                        </div>
                      </td>
                    </tr>
                  )}
                </Fragment>
              );
            })}
          </tbody>
        </table>
      )}
    </section>
  );
}

/** "12 copied · 3 replaced · 1 failed", only the counts that are not zero. */
function summary(s: Session) {
  const parts: { n: number; word: string; cls?: string }[] = [
    { n: s.copied, word: "copied" }, { n: s.replaced, word: "replaced" }, { n: s.erased, word: "erased" }, { n: s.released, word: "released" },
    { n: s.waiting, word: "waiting", cls: "muted" }, { n: s.failed, word: "failed", cls: "warn" },
  ].filter((p) => p.n > 0);
  if (parts.length === 0) return <span className="muted">nothing changed</span>;
  return parts.map((p, i) => <span key={p.word} className={p.cls}>{i > 0 ? " · " : ""}{formatCount(p.n)} {p.word}</span>);
}
function breakdown(s: Session): string {
  return `${formatCount(s.copied)} copied, ${formatCount(s.replaced)} replaced, ${formatCount(s.erased)} erased, ${formatCount(s.released)} released, ${formatCount(s.waiting)} waiting, ${formatCount(s.failed)} failed · ${formatBytes(s.bytes)}`;
}

/** The session the Change log opens filtered on, handed over from Sessions. */
const sessionFilter = {
  value: null as number | null,
  set(id: number | null) { this.value = id; },
  take(): number | null { const v = this.value; this.value = null; return v; },
};

const UNDO_LABEL: Record<string, string> = { ready: "Undo", offline: "Connect to undo", gone: "Gone", undone: "Undone", none: "" };

function ChangeLog({ store }: { store: Store }) {
  const [changes, setChanges] = useState<Change[] | null>(null);
  const [drive, setDrive] = useState<string>("");
  const [kind, setKind] = useState<string>("");
  const [session, setSession] = useState<number | null>(() => sessionFilter.take());
  const [onlyUndoable, setOnlyUndoable] = useState(false);
  const [busy, setBusy] = useState<number | null>(null);
  const [reload, setReload] = useState(0);
  const refreshKey = store.plan?.done ?? 0;
  useEffect(() => {
    api.listChanges(drive || null, session, 1000).then(setChanges).catch((e) => { store.toast(errorText(e), "error"); setChanges([]); });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [drive, session, refreshKey, reload]);

  const shown = useMemo(() => (changes ?? []).filter((c) => (!kind || c.kind === kind) && (!onlyUndoable || c.undo === "ready")), [changes, kind, onlyUndoable]);
  const undo = async (c: Change) => {
    setBusy(c.id);
    try {
      const note = await api.undoChange(c.id);
      store.toast(note, "success");
      setReload((n) => n + 1);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(null);
    }
  };
  const drives = store.locations.filter((l) => l.kind !== "device");
  const sorter = useSort("changes", { col: "when", dir: -1 });
  const sorted = sortBy(shown, sorter.sort, { when: (c) => c.at, drive: (c) => c.location_name, what: (c) => c.kind, file: (c) => c.rel_path, size: (c) => c.size ?? 0 });
  return (
    <section>
      <div className="section-head">
        <h2>Change log</h2>
        <div className="row small">
          <select value={drive} onChange={(e) => setDrive(e.target.value)}>
            <option value="">All drives</option>
            {drives.map((l) => <option key={l.id} value={l.id}>{l.name}</option>)}
          </select>
          <select value={kind} onChange={(e) => setKind(e.target.value)}>
            <option value="">All changes</option>
            <option value="copy">Copies</option>
            <option value="move">Moves</option>
            <option value="replace">Replacements</option>
            <option value="delete">Erasures</option>
            <option value="release">Releases</option>
            <option value="mismatch">Changed on the drive</option>
          </select>
          <label className="check nowrap"><input type="checkbox" checked={onlyUndoable} onChange={(e) => setOnlyUndoable(e.target.checked)} /> Still undoable</label>
          {session != null && <button className="btn btn-sm btn-ghost" onClick={() => setSession(null)}>Session {session} × </button>}
          <Help>Every change the app made to a file, newest first. Undo puts back what a replace or erase displaced (from the drive's trash) or moves a copied file to the trash. An undo is itself a change in the log. "Gone" means the trash that held the file was emptied; "Changed on the drive" rows are verification mismatches, which the drive made and only another copy can undo.</Help>
        </div>
      </div>
      {changes && changes.length === 0 && (
        <Empty title="No changes yet">Every copy, replacement, erasure or release lands here, with its undo.</Empty>
      )}
      {changes && changes.length > 0 && shown.length === 0 && <div className="small muted">Nothing matches these filters.</div>}
      {shown.length > 0 && (
        <table className="table compact changes">
          <thead>
            <tr>
              <Th col="when" s={sorter}>When</Th>
              <Th col="drive" s={sorter}>Drive</Th>
              <Th col="what" s={sorter}>What</Th>
              <Th col="file" s={sorter}>File</Th>
              <th>From</th>
              <th>Why</th>
              <Th col="size" s={sorter} className="right">Size</Th>
              <th>Undo</th>
            </tr>
          </thead>
          <tbody>
            {sorted.map((c) => (
              <tr key={c.id} className={c.undone_at ? "muted" : ""}>
                <td className="small nowrap">{formatDate(c.at)}</td>
                <td><span className="name" title={c.location_name}>{c.location_name}</span></td>
                <td className="small nowrap">{actionLabel(c.kind)}</td>
                <td className="mono small ellipsis" title={c.rel_path}>{c.rel_path}</td>
                <td className="small">{c.kind === "delete" || c.kind === "release" ? (c.source_name ? `copy kept on ${c.source_name}` : "") : c.source_name ?? ""}</td>
                <td className="small muted" title={c.note ?? ""}>{c.reason || c.note || ""}</td>
                <td className="right small">{c.size ? formatBytes(c.size) : ""}</td>
                <td className="nowrap">
                  {c.undo === "ready" ? (
                    <button className="btn btn-sm" disabled={busy === c.id} title={c.undo_why} onClick={() => undo(c)}>{busy === c.id ? "Undoing…" : "Undo"}</button>
                  ) : (
                    <span className={`small ${c.undo === "gone" ? "muted" : c.undo === "offline" ? "warn" : "muted"}`} title={c.undo_why}>{c.undo === "offline" ? c.undo_why : UNDO_LABEL[c.undo] ?? ""}{c.undo === "undone" && c.undone_at ? ` ${formatDate(c.undone_at)}` : ""}{c.undo === "none" && c.kind === "mismatch" ? "restore from another copy" : ""}</span>
                  )}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </section>
  );
}
