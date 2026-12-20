import { useEffect, useState } from "react";
import { api, errorText, type Session } from "../api";
import { formatBytes, formatCount, formatDate, statusLabel, timeAgo } from "../format";
import { locationById, type Store } from "../store";
import { Empty, KindBadge, OnlineDot, Progress, Stat } from "../components/ui";
import RecommendationPanel from "../components/Recommendation";

export default function Dashboard({ store }: { store: Store }) {
  const { locations, jobs, runs, scans } = store;
  const online = locations.filter((l) => l.online).length;
  const files = locations.reduce((a, l) => a + l.file_count, 0);
  const bytes = locations.reduce((a, l) => a + l.byte_count, 0);
  const vaults = locations.filter((l) => l.kind === "vault");
  const vaultFree = vaults.reduce((a, l) => a + (l.online ? l.free_bytes ?? 0 : 0), 0);
  
  const run = async (id: string) => {
    try {
      await api.startJob(id);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  return (
    <div className="page">
      <header className="page-head">
        <h1>Overview</h1>
        <p className="muted">Where your data lives and when it was last protected.</p>
      </header>

      <div className="stats">
        <Stat label="Drives connected" value={`${online} / ${locations.length}`} sub={`${vaults.length} vault${vaults.length === 1 ? "" : "s"}`} />
        <Stat label="Files cataloged" value={formatCount(files)} sub={formatBytes(bytes)} />
        <Stat label="Free on connected vaults" value={formatBytes(vaultFree)} />
        <Stat
          label="Changes waiting"
          value={formatCount((store.plan?.pending ?? 0) + (store.plan?.approved ?? 0))}
          sub={store.plan ? `${formatCount(store.plan.pending)} to decide · ${formatCount(store.plan.approved)} approved` : undefined}
        />
      </div>

      <RecommendationPanel store={store} />

      {store.plan && store.plan.targets.length > 0 && (
        <section>
          <div className="section-head">
            <h2>Changes waiting per drive</h2>
            <button className="btn btn-ghost" onClick={() => store.go("pending")}>Review</button>
          </div>
          <table className="table">
            <thead>
              <tr>
                <th>Drive</th>
                <th className="right">To decide</th>
                <th className="right">Approved</th>
                <th className="right">Size</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {store.plan.targets.map((v) => (
                <tr key={v.location_id}>
                  <td className="strong"><OnlineDot online={v.online} /> {v.name} <KindBadge kind={v.kind} /></td>
                  <td className="right">{formatCount(v.pending)}</td>
                  <td className="right">{formatCount(v.approved)}</td>
                  <td className="right">{formatBytes(v.bytes)}</td>
                  <td className="right">
                    <button className="btn btn-sm" disabled={!v.pending && !v.approved} onClick={() => { store.setFocusVault(v.location_id); store.go("pending"); }}>Open</button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </section>
      )}

      <RecentSessions store={store} />

      <section>
        <div className="section-head">
          <h2>Drives & vaults</h2>
          <button className="btn btn-ghost" onClick={() => store.go("locations")}>Manage</button>
        </div>
        {locations.length === 0 ? (
          <Empty title="No drives registered yet">
            Add your vault drives, your devices and your OneDrive / SharePoint folder under <b>Drives & vaults</b>.
          </Empty>
        ) : (
          <div className="grid">
            {locations.map((l) => {
              const scan = scans[l.id];
              const used = (l.total_bytes ?? 0) - (l.free_bytes ?? 0);
              return (
                <div key={l.id} className={`card ${l.online ? "" : "card-off"}`}>
                  <div className="card-head">
                    <OnlineDot online={l.online} />
                    <div className="card-title">{l.name}</div>
                    <KindBadge kind={l.kind} />
                  </div>
                  <div className="path">{l.root_path}</div>
                  {l.total_bytes ? (
                    <>
                      <Progress value={used} total={l.total_bytes} />
                      <div className="row-between small muted">
                        <span>{formatBytes(used)} used</span>
                        <span>{formatBytes(l.free_bytes)} free</span>
                      </div>
                    </>
                  ) : (
                    <div className="small muted">{l.online ? "Size unknown" : `Last seen ${timeAgo(l.last_seen)}`}</div>
                  )}
                  <div className="small muted">
                    {formatCount(l.file_count)} files · {formatBytes(l.byte_count)} cataloged · scanned {timeAgo(l.last_scan)}
                  </div>
                  {scan && !scan.done && (
                    <div className="small accent">Scanning… {formatCount(scan.files)} files</div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </section>

      {jobs.length > 0 && (
      <section>
        <div className="section-head">
          <h2>Manual jobs</h2>
          <button className="btn btn-ghost" onClick={() => store.go("jobs")}>Manage</button>
        </div>
        {(
          <table className="table">
            <thead>
              <tr>
                <th>Job</th>
                <th>From → To</th>
                <th>Last run</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {jobs.map((j) => {
                const s = locationById(store, j.source_location_id);
                const d = locationById(store, j.dest_location_id);
                const live = runs[j.id];
                const ready = !!(s?.online && d?.online);
                return (
                  <tr key={j.id}>
                    <td className="strong">{j.name}</td>
                    <td className="small">
                      <OnlineDot online={!!s?.online} /> {s?.name ?? "?"}{j.source_subpath ? `/${j.source_subpath}` : ""} →{" "}
                      <OnlineDot online={!!d?.online} /> {d?.name ?? "?"}{j.dest_subpath ? `/${j.dest_subpath}` : ""}
                    </td>
                    <td className="small">
                      {live && !live.done ? (
                        <span className="accent">{live.phase}… {formatCount(live.files_done)}/{formatCount(live.files_total)}</span>
                      ) : j.last_run ? (
                        <span className={`status status-${j.last_run.status}`}>
                          {statusLabel(j.last_run.status)} · {timeAgo(j.last_run.finished_at ?? j.last_run.started_at)}
                        </span>
                      ) : (
                        <span className="muted">never</span>
                      )}
                    </td>
                    <td className="right">
                      <button className="btn btn-sm" disabled={!ready || (live && !live.done)} onClick={() => run(j.id)}>
                        Run
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
      </section>
      )}
    </div>
  );
}

function RecentSessions({ store }: { store: Store }) {
  const [sessions, setSessions] = useState<Session[]>([]);
  const refreshKey = store.plan?.done ?? 0;
  useEffect(() => {
    api.listSessions(8).then(setSessions).catch(() => setSessions([]));
  }, [refreshKey, store.locations]);
  if (sessions.length === 0) return null;
  return (
    <section>
      <div className="section-head">
        <h2>Recent backup sessions</h2>
      </div>
      <table className="table">
        <thead>
          <tr>
            <th>Drive</th>
            <th>When</th>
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
    </section>
  );
}
