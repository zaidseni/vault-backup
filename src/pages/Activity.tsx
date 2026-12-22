import { api, errorText, type JobProgress, type ScanProgress } from "../api";
import { formatBytes, formatCount } from "../format";
import { locationById, type Store } from "../store";
import { Empty, Help, Progress } from "../components/ui";

interface Row {
  key: string;
  title: string;
  detail: string;
  value: number;
  total: number;
  current: string;
  pausable: boolean;
}

/** Everything running right now, with pause, resume and stop. */
export default function Activity({ store }: { store: Store }) {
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
  jobRows(store.runs, "job", (id) => `Job: ${store.jobs.find((j) => j.id === id)?.name ?? id}`);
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
      <header className="page-head">
        <div className="row"><h1>Activity</h1><Help>Everything the app is doing right now. Pausing a copy holds it at the next block; stopping leaves no half-written file behind.</Help></div>
      </header>
      {rows.length === 0 && <Empty title="Nothing running">Scans, backup jobs, applied changes and file copies show up here while they run.</Empty>}
      {rows.length > 0 && (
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
    </div>
  );
}
