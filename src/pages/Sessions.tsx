import { useEffect, useState } from "react";
import { api, errorText, type Session } from "../api";
import { formatBytes, formatCount, formatDate } from "../format";
import type { Store } from "../store";
import { Empty, Help } from "../components/ui";

export default function Sessions({ store }: { store: Store }) {
  const [sessions, setSessions] = useState<Session[] | null>(null);
  const refreshKey = store.plan?.done ?? 0;
  useEffect(() => {
    api.listSessions(200).then(setSessions).catch((e) => { store.toast(errorText(e), "error"); setSessions([]); });
    // `store` changes every app render; refetch only when asked.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [refreshKey]);

  return (
    <div className="page">
      <header className="page-head">
        <div className="row"><h1>Backup sessions</h1><Help>Every time approved changes were applied on a drive: what was copied, updated, erased or released, and what had to wait for a drive that was not connected.</Help></div>
      </header>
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
    </div>
  );
}
