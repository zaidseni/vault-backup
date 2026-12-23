import { useEffect, useState } from "react";
import { api, errorText, type JobProgress, type ScanProgress, type Session } from "../api";
import { formatBytes, formatCount, formatDate } from "../format";
import { locationById, type Store } from "../store";
import { Empty, PageHead, Progress } from "../components/ui";

interface Row {
  key: string;
  title: string;
  detail: string;
  value: number;
  total: number;
  current: string;
  pausable: boolean;
}

/** History: what runs now, on top, then every backup session. */
export default function History({ store }: { store: Store }) {
  const [sessions, setSessions] = useState<Session[] | null>(null);
  const refreshKey = store.plan?.done ?? 0;
  useEffect(() => {
    api.listSessions(200).then(setSessions).catch((e) => { store.toast(errorText(e), "error"); setSessions([]); });
    // `store` changes every app render; refetch only when a session ends.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshKey]);

  const states = store.opStates;
  const rows: Row[] = [];
  for (const [id, s] of Object.entries(store.scans) as [string, ScanProgress][]) {
    if (s.done) continue;
    const loc = locationById(store, id);
    rows.push({ key: id === "candidates" ? "hash-candidates" : `scan:${id}`, title: id === "candidates" ? "Checksumming duplicate candidates" : `Scanning ${loc?.name ?? id}`, detail: `${s.expected_files > 0 ? `${Math.min(99, Math.floor((s.files / s.expected_files) * 100))}% · ` : ""}${formatCount(s.files)} files · ${formatBytes(s.bytes)}`, value: s.files, total: s.expected_files > 0 ? Math.max(s.expected_files, s.files + 1) : 0, current: s.current, pausable: false });
  }
  const jobRows = (map: Record<string, JobProgress>, prefix: string, label: (id: string) => string) => {
    for (const [id, p] of Object.entries(map)) {
      if (p.done) continue;
      rows.push({ key: prefix ? `${prefix}:${id}` : id, title: label(id), detail: `${p.phase} · ${formatCount(p.files_done)} / ${formatCount(p.files_total)} files · ${formatBytes(p.bytes_done)} / ${formatBytes(p.bytes_total)}`, value: p.bytes_done, total: p.bytes_total, current: p.current, pausable: true });
    }
  };
  jobRows(store.runs, "job", (id) => `Backup rule: ${store.jobs.find((j) => j.id === id)?.name ?? id}`);
  jobRows(store.applies, "apply", (id) => `Applying changes on ${locationById(store, id)?.name ?? id}`);
  jobRows(store.fileOps, "", () => "Copying files");
  for (const s of states) {
    if (rows.some((r) => r.key === s.key)) continue;
    const [kind, id] = s.key.split(":");
    rows.push({ key: s.key, title: kind === "disconnect" ? `Preparing ${locationById(store, id ?? "")?.name ?? id} for disconnect` : s.key, detail: "running", value: 0, total: 0, current: "", pausable: false });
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
    <div className="page">
      <PageHead
        title="History"
        help={
          <>
            <p><b>Running now</b> is everything the app is doing at this moment. Pausing a copy holds it at the next block; stopping leaves no half-written file behind.</p>
            <p><b>Sessions</b> is every time approved changes were applied on a drive: what was copied, updated, erased or released, and what had to wait for a drive that was not connected.</p>
          </>
        }
      />

      <section>
        <div className="section-head"><h2>Running now</h2></div>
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

      <section>
        <div className="section-head"><h2>Sessions</h2></div>
        {sessions && sessions.length === 0 && (
          <Empty title="No sessions yet">A session is recorded each time you apply approved changes on a vault, the staging drive or the cloud folder.</Empty>
        )}
        {sessions && sessions.length > 0 && (
          <table className="table">
            <thead>
              <tr>
                <th>Drive</th>
                <th>Started</th>
                <th>Finished</th>
                <th>Result</th>
                <th className="right">Copied</th>
                <th className="right">Updated</th>
                <th className="right">Erased</th>
                <th className="right">Released</th>
                <th className="right">Waiting</th>
                <th className="right">Failed</th>
                <th className="right">Size</th>
              </tr>
            </thead>
            <tbody>
              {sessions.map((s) => (
                <tr key={s.id}>
                  <td className="strong">{s.location_name}</td>
                  <td className="small">{formatDate(s.started_at)}</td>
                  <td className="small">{formatDate(s.finished_at)}</td>
                  <td className="small"><span className={`status status-${s.status}`}>{s.status.replace(/_/g, " ")}</span></td>
                  <td className="right">{formatCount(s.copied)}</td>
                  <td className="right">{formatCount(s.replaced)}</td>
                  <td className="right">{formatCount(s.erased)}</td>
                  <td className="right">{formatCount(s.released)}</td>
                  <td className="right">{formatCount(s.waiting)}</td>
                  <td className="right">{formatCount(s.failed)}</td>
                  <td className="right">{formatBytes(s.bytes)}</td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </section>
    </div>
  );
}
