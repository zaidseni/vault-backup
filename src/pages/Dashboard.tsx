import { api, errorText } from "../api";
import { formatBytes, formatCount, statusLabel, timeAgo } from "../format";
import { locationById, type Store } from "../store";
import { Empty, KindBadge, OnlineDot, Progress, Stat } from "../components/ui";

export default function Dashboard({ store }: { store: Store }) {
  const { locations, jobs, runs, scans } = store;
  const online = locations.filter((l) => l.online).length;
  const files = locations.reduce((a, l) => a + l.file_count, 0);
  const bytes = locations.reduce((a, l) => a + l.byte_count, 0);
  const vaults = locations.filter((l) => l.kind === "vault");
  const vaultFree = vaults.reduce((a, l) => a + (l.online ? l.free_bytes ?? 0 : 0), 0);
  const problems = jobs.filter((j) => j.last_run && j.last_run.status !== "done" && j.last_run.status !== "running");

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
        <Stat label="Backup jobs" value={jobs.length} sub={problems.length ? `${problems.length} need attention` : "all healthy"} />
      </div>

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

      <section>
        <div className="section-head">
          <h2>Backup jobs</h2>
          <button className="btn btn-ghost" onClick={() => store.go("jobs")}>Manage</button>
        </div>
        {jobs.length === 0 ? (
          <Empty title="No backup jobs yet">
            A job copies one folder to a vault. Create your first one under <b>Backup jobs</b>.
          </Empty>
        ) : (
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
    </div>
  );
}
