import { useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type CompareResult, type DiffStatus, type Job, type JobInput, type JobMode, type Run, CONFLICT_POLICIES, type ConflictPolicy } from "../api";
import { diffLabel, formatBytes, formatCount, formatDate, formatMtime, statusLabel, timeAgo } from "../format";
import { locationById, type Store } from "../store";
import { Empty, OnlineDot, Progress } from "../components/ui";

const EMPTY: JobInput = {
  name: "",
  source_location_id: "",
  source_subpath: "",
  dest_location_id: "",
  dest_subpath: "",
  mode: "add",
  verify: true,
  on_conflict: "newer_wins",
  excludes: [],
};

type Panel = { kind: "compare"; result: CompareResult | null; busy: boolean } | { kind: "history"; runs: Run[] } | null;

export default function Jobs({ store }: { store: Store }) {
  const [editing, setEditing] = useState<JobInput | null>(null);
  // The exclude box as typed, one pattern per line (the list is derived).
  const [excludesText, setExcludesText] = useState("");
  const [saving, setSaving] = useState(false);
  const [open, setOpen] = useState<string | null>(null);
  const [panel, setPanel] = useState<Panel>(null);

  const startEdit = (job?: Job) => {
    setExcludesText(job ? job.excludes.join("\n") : "");
    setEditing(
      job
        ? {
            id: job.id,
            name: job.name,
            source_location_id: job.source_location_id,
            source_subpath: job.source_subpath,
            dest_location_id: job.dest_location_id,
            dest_subpath: job.dest_subpath,
            mode: job.mode,
            verify: job.verify,
            on_conflict: job.on_conflict,
            excludes: job.excludes,
          }
        : {
            ...EMPTY,
            source_location_id: store.locations.find((l) => l.kind === "device" || l.kind === "staging")?.id ?? "",
            dest_location_id: store.locations.find((l) => l.kind === "vault")?.id ?? "",
          },
    );
  };

  const save = async () => {
    if (!editing) return;
    setSaving(true);
    try {
      await api.saveJob(editing);
      setEditing(null);
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setSaving(false);
    }
  };

  const run = async (job: Job) => {
    try {
      await api.startJob(job.id);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const cancel = (job: Job) => api.cancelOp(`job:${job.id}`).catch((e) => store.toast(errorText(e), "error"));
  const [paused, setPaused] = useState<Set<string>>(new Set());
  const togglePause = async (job: Job) => {
    const key = `job:${job.id}`;
    const next = !paused.has(key);
    try {
      await api.pauseOp(key, next);
      setPaused((p) => { const s = new Set(p); if (next) s.add(key); else s.delete(key); return s; });
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const remove = async (job: Job) => {
    const ok = await confirm(`Delete the job "${job.name}"?\n\nFiles already backed up stay where they are.`, { title: "Delete job", kind: "warning" });
    if (!ok) return;
    try {
      await api.deleteJob(job.id);
      if (open === job.id) setOpen(null);
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const showCompare = async (job: Job) => {
    setOpen(job.id);
    setPanel({ kind: "compare", result: null, busy: true });
    try {
      const result = await api.compareJob(job.id);
      setPanel({ kind: "compare", result, busy: false });
    } catch (e) {
      store.toast(errorText(e), "error");
      setPanel(null);
    }
  };

  const showHistory = async (job: Job) => {
    setOpen(job.id);
    try {
      setPanel({ kind: "history", runs: await api.listRuns(job.id, 30) });
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const vaults = store.locations.filter((l) => l.kind === "vault");

  return (
    <div className="page">
      <header className="page-head row-between">
        <div>
          <h1>Backup jobs</h1>
          <p className="muted">Each job copies one folder into a vault. Run them whenever the drives are plugged in.</p>
        </div>
        <button className="btn btn-primary" disabled={store.locations.length < 2 && !editing} onClick={() => (editing ? setEditing(null) : startEdit())}>
          {editing ? "Close" : "+ New job"}
        </button>
      </header>

      {store.locations.length < 2 && !editing && (
        <Empty title="Register at least two locations first">You need a source (device or folder) and a vault before you can create a job.</Empty>
      )}

      {editing && (
        <div className="panel">
          <h3>{editing.id ? "Edit job" : "New backup job"}</h3>
          <div className="form-grid">
            <label className="span-2">
              <span>Name</span>
              <input value={editing.name} onChange={(e) => setEditing({ ...editing, name: e.target.value })} placeholder="Photos → Vault A" />
            </label>
            <label>
              <span>Copy from</span>
              <select value={editing.source_location_id} onChange={(e) => setEditing({ ...editing, source_location_id: e.target.value })}>
                <option value="">Choose a location…</option>
                {store.locations.map((l) => (
                  <option key={l.id} value={l.id}>{l.name} ({l.kind}){l.online ? "" : " – offline"}</option>
                ))}
              </select>
            </label>
            <label>
              <span>Sub folder (optional)</span>
              <input value={editing.source_subpath} onChange={(e) => setEditing({ ...editing, source_subpath: e.target.value })} placeholder="DCIM" />
            </label>
            <label>
              <span>Copy to</span>
              <select value={editing.dest_location_id} onChange={(e) => setEditing({ ...editing, dest_location_id: e.target.value })}>
                <option value="">Choose a vault…</option>
                {(vaults.length ? vaults : store.locations).map((l) => (
                  <option key={l.id} value={l.id}>{l.name} ({l.kind}){l.online ? "" : " – offline"}</option>
                ))}
              </select>
            </label>
            <label>
              <span>Sub folder on the vault (optional)</span>
              <input value={editing.dest_subpath} onChange={(e) => setEditing({ ...editing, dest_subpath: e.target.value })} placeholder="Phone/Photos" />
            </label>
            <div className="span-2 radio-row">
              <label className="radio">
                <input type="radio" checked={editing.mode === "add"} onChange={() => setEditing({ ...editing, mode: "add" as JobMode })} />
                <div>
                  <b>Add & update</b>
                  <div className="small muted">Copy new and changed files. Never removes anything from the vault.</div>
                </div>
              </label>
              <label className="radio">
                <input type="radio" checked={editing.mode === "mirror"} onChange={() => setEditing({ ...editing, mode: "mirror" as JobMode })} />
                <div>
                  <b>Mirror</b>
                  <div className="small muted">Vault becomes an exact copy. Files deleted at the source move to a dated trash folder on the vault.</div>
                </div>
              </label>
            </div>
            <label className="check span-2">
              <input type="checkbox" checked={editing.verify} onChange={(e) => setEditing({ ...editing, verify: e.target.checked })} />
              <span>Verify every copy with a checksum (slower, catches corrupted copies and bad cables)</span>
            </label>
            <label className="span-2">
              <span>When a file is already at the destination</span>
              <select value={editing.on_conflict} onChange={(e) => setEditing({ ...editing, on_conflict: e.target.value as ConflictPolicy })}>
                {CONFLICT_POLICIES.map((p) => <option key={p.value} value={p.value}>{p.label}</option>)}
              </select>
              <div className="small muted">{CONFLICT_POLICIES.find((p) => p.value === editing.on_conflict)?.help} A replaced file goes to the destination's trash folder first.</div>
            </label>
            <label className="span-2">
              <span>Exclude (one per line, names or patterns like *.iso or Cache/)</span>
              <textarea
                rows={3}
                value={excludesText}
                onChange={(e) => {
                  // Keep the raw text while typing (so Enter works) and
                  // derive the list from it.
                  setExcludesText(e.target.value);
                  setEditing({ ...editing, excludes: e.target.value.split("\n").map((s) => s.trim()).filter(Boolean) });
                }}
                placeholder={"node_modules\n*.iso"}
              />
            </label>
          </div>
          <div className="row-end">
            <button className="btn btn-ghost" onClick={() => setEditing(null)}>Cancel</button>
            <button className="btn btn-primary" disabled={saving || !editing.name.trim() || !editing.source_location_id || !editing.dest_location_id} onClick={save}>
              {saving ? "Saving…" : "Save job"}
            </button>
          </div>
        </div>
      )}

      <div className="list">
        {store.jobs.map((job) => {
          const s = locationById(store, job.source_location_id);
          const d = locationById(store, job.dest_location_id);
          const live = store.runs[job.id];
          const running = live && !live.done;
          const ready = !!(s?.online && d?.online);
          const last = job.last_run;
          const isOpen = open === job.id;
          return (
            <div key={job.id} className="card">
              <div className="card-head">
                <div className="card-title">{job.name}</div>
                <span className={`badge ${job.mode === "mirror" ? "badge-warn" : "badge-source"}`}>{job.mode === "mirror" ? "Mirror" : "Add & update"}</span>
                {job.verify && <span className="badge badge-cloud">Verified</span>}
                <span className="grow" />
                {running ? (
                  <>
                    <button className="btn btn-sm" onClick={() => togglePause(job)}>{paused.has(`job:${job.id}`) ? "Resume" : "Pause"}</button>
                    <button className="btn btn-sm btn-danger" onClick={() => cancel(job)}>Stop</button>
                  </>
                ) : (
                  <button className="btn btn-sm btn-primary" disabled={!ready} title={ready ? "" : "Both drives must be connected"} onClick={() => run(job)}>Run now</button>
                )}
                <button className="btn btn-sm" disabled={!ready || running} title="Compare source and vault without copying" onClick={() => showCompare(job)}>Check changes</button>
                <button className="btn btn-sm btn-ghost" onClick={() => (isOpen && panel?.kind === "history" ? (setOpen(null), setPanel(null)) : showHistory(job))}>History</button>
                <button className="btn btn-sm btn-ghost" onClick={() => startEdit(job)}>Edit</button>
                <button className="btn btn-sm btn-ghost danger" onClick={() => remove(job)}>Delete</button>
              </div>
              <div className="path">
                <OnlineDot online={!!s?.online} /> {s?.name ?? "missing"}{job.source_subpath ? ` / ${job.source_subpath}` : ""}
                <span className="muted"> → </span>
                <OnlineDot online={!!d?.online} /> {d?.name ?? "missing"}{job.dest_subpath ? ` / ${job.dest_subpath}` : ""}
              </div>

              {running ? (
                <div className="run-live">
                  <div className="row-between small">
                    <span className="accent">
                      {live.phase === "scanning" && `Looking through the source… ${formatCount(live.files_total)} files, ${formatBytes(live.bytes_total)}`}
                      {live.phase === "copying" && `Copying ${formatCount(live.files_done)} / ${formatCount(live.files_total)} files`}
                      {live.phase === "mirroring" && `Moving ${formatCount(live.deleted)} removed files to trash…`}
                    </span>
                    <span className="muted">{formatBytes(live.bytes_done)} / {formatBytes(live.bytes_total)}</span>
                  </div>
                  <Progress value={live.bytes_done} total={live.bytes_total} />
                  <div className="small muted ellipsis">{live.current}</div>
                  <div className="small muted">
                    {formatCount(live.copied)} copied · {formatCount(live.skipped)} unchanged
                    {live.conflicts ? ` · ${live.conflicts} conflicts` : ""}
                    {live.failed ? ` · ${live.failed} failed` : ""}
                  </div>
                </div>
              ) : last ? (
                <div className="small">
                  <span className={`status status-${last.status}`}>{statusLabel(last.status)}</span>
                  <span className="muted"> {timeAgo(last.finished_at ?? last.started_at)} · </span>
                  {formatCount(last.copied)} copied ({formatBytes(last.bytes_copied)}) · {formatCount(last.skipped)} unchanged
                  {last.deleted ? ` · ${formatCount(last.deleted)} moved to trash` : ""}
                  {last.conflicts ? <span className="warn"> · {last.conflicts} vault copies newer than source</span> : ""}
                  {last.failed ? <span className="danger"> · {last.failed} failed</span> : ""}
                </div>
              ) : (
                <div className="small muted">Never run</div>
              )}

              {isOpen && panel?.kind === "compare" && <ComparePanel panel={panel} sourceName={s?.name ?? "source"} vaultName={d?.name ?? "vault"} onClose={() => { setOpen(null); setPanel(null); }} />}
              {isOpen && panel?.kind === "history" && <HistoryPanel runs={panel.runs} />}
            </div>
          );
        })}
      </div>
    </div>
  );
}

const DIFF_ORDER: DiffStatus[] = ["dest_newer", "size_differs", "source_newer", "only_source", "only_dest"];

function ComparePanel({ panel, sourceName, vaultName, onClose }: { panel: { result: CompareResult | null; busy: boolean }; sourceName: string; vaultName: string; onClose: () => void }) {
  const [filter, setFilter] = useState<DiffStatus | "all">("all");
  if (panel.busy || !panel.result) return <div className="subpanel muted">Comparing {sourceName} with {vaultName}…</div>;
  const r = panel.result;
  const counts: Record<DiffStatus, number> = {
    dest_newer: r.dest_newer,
    size_differs: r.size_differs,
    source_newer: r.source_newer,
    only_source: r.only_source,
    only_dest: r.only_dest,
  };
  const items = filter === "all" ? r.items : r.items.filter((i) => i.status === filter);
  const total = r.same + DIFF_ORDER.reduce((a, k) => a + counts[k], 0);
  return (
    <div className="subpanel">
      <div className="row-between">
        <h4>What differs between {sourceName} and {vaultName}</h4>
        <button className="btn btn-sm btn-ghost" onClick={onClose}>Close</button>
      </div>
      <div className="chips">
        <button className={`chip ${filter === "all" ? "chip-active" : ""}`} onClick={() => setFilter("all")}>All differences ({formatCount(total - r.same)})</button>
        {DIFF_ORDER.map((k) => (
          <button key={k} className={`chip chip-${k} ${filter === k ? "chip-active" : ""}`} disabled={!counts[k]} onClick={() => setFilter(k)}>
            {diffLabel(k)} ({formatCount(counts[k])})
          </button>
        ))}
        <span className="small muted">{formatCount(r.same)} identical</span>
      </div>
      {r.dest_newer > 0 && (
        <div className="callout warn">
          {r.dest_newer} file{r.dest_newer === 1 ? " was" : "s were"} changed on the vault after the source. A run leaves them untouched and reports them as conflicts, so you can decide which version to keep.
        </div>
      )}
      {items.length === 0 ? (
        <div className="muted small">Nothing to show{filter === "all" ? ": the vault is up to date." : "."}</div>
      ) : (
        <table className="table compact">
          <thead>
            <tr>
              <th>Status</th>
              <th>Path</th>
              <th className="right">Source</th>
              <th className="right">Vault</th>
            </tr>
          </thead>
          <tbody>
            {items.slice(0, 1000).map((i) => (
              <tr key={i.rel_path}>
                <td className="nowrap"><span className={`tag tag-${i.status}`}>{diffLabel(i.status)}</span></td>
                <td className="path-cell">{i.rel_path}</td>
                <td className="right nowrap small">{i.source_size != null ? `${formatBytes(i.source_size)} · ${formatMtime(i.source_mtime)}` : "–"}</td>
                <td className="right nowrap small">{i.dest_size != null ? `${formatBytes(i.dest_size)} · ${formatMtime(i.dest_mtime)}` : "–"}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
      {(r.truncated || items.length > 1000) && <div className="small muted">Showing the first 1000 entries.</div>}
    </div>
  );
}

function HistoryPanel({ runs }: { runs: Run[] }) {
  const [expanded, setExpanded] = useState<number | null>(null);
  if (runs.length === 0) return <div className="subpanel muted small">This job has not run yet.</div>;
  return (
    <div className="subpanel">
      <h4>Run history</h4>
      <table className="table compact">
        <thead>
          <tr>
            <th>Started</th>
            <th>Result</th>
            <th className="right">Copied</th>
            <th className="right">Unchanged</th>
            <th className="right">Trashed</th>
            <th className="right">Conflicts</th>
            <th className="right">Failed</th>
            <th />
          </tr>
        </thead>
        <tbody>
          {runs.map((r) => (
            <>
              <tr key={r.id}>
                <td className="nowrap">{formatDate(r.started_at)}</td>
                <td><span className={`status status-${r.status}`}>{statusLabel(r.status)}</span></td>
                <td className="right">{formatCount(r.copied)} <span className="muted small">({formatBytes(r.bytes_copied)})</span></td>
                <td className="right">{formatCount(r.skipped)}</td>
                <td className="right">{formatCount(r.deleted)}</td>
                <td className="right">{r.conflicts ? <span className="warn">{r.conflicts}</span> : "0"}</td>
                <td className="right">{r.failed ? <span className="danger">{r.failed}</span> : "0"}</td>
                <td className="right">
                  {r.errors.length > 0 && (
                    <button className="btn btn-sm btn-ghost" onClick={() => setExpanded(expanded === r.id ? null : r.id)}>
                      {expanded === r.id ? "Hide" : `${r.errors.length} notes`}
                    </button>
                  )}
                </td>
              </tr>
              {expanded === r.id && (
                <tr key={`${r.id}-err`}>
                  <td colSpan={8}>
                    <pre className="errors">{r.errors.join("\n")}</pre>
                  </td>
                </tr>
              )}
            </>
          ))}
        </tbody>
      </table>
    </div>
  );
}
