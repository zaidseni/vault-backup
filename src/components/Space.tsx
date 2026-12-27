import { useEffect, useState } from "react";
import { api, errorText, type DriveSpace, type SpaceReport } from "../api";
import { formatBytes, formatCount } from "../format";
import type { Store } from "../store";
import { STANDARD } from "./FindBar";
import { Empty, KindBadge, OnlineDot } from "./ui";

/** What fills each vault, and what would free room. */
export default function Space({ store, onDups, onTrash, onBrowse }: { store: Store; onDups: (locationId: string) => void; onTrash: (locationId: string) => void; onBrowse: (p: string) => void }) {
  const [report, setReport] = useState<SpaceReport | null>(null);
  const [trash, setTrash] = useState<Record<string, number>>({});
  const [error, setError] = useState<string | null>(null);
  const catalogKey = store.locations.map((l) => `${l.id}:${l.file_count}:${l.online}`).join("|");
  useEffect(() => {
    api.spaceReport().then((r) => { setReport(r); setError(null); }).catch((e) => setError(errorText(e)));
  }, [catalogKey, store.plan]);
  useEffect(() => {
    if (!report) return;
    for (const d of report.drives.filter((d) => d.online)) {
      api.listTrash(d.location_id).then((b) => setTrash((t) => ({ ...t, [d.location_id]: b.reduce((a, x) => a + x.bytes, 0) }))).catch(() => {});
    }
  }, [report]);
  if (error) return <div className="warn small">{error}</div>;
  if (!report) return <div className="muted">Loading…</div>;
  if (report.drives.length === 0) return <Empty title="No vault yet">Add one with + in the sidebar.</Empty>;
  return (
    <div className="list">
      {report.drives.map((d) => (
        <DriveSpaceCard key={d.location_id} d={d} store={store} trashBytes={trash[d.location_id]} onDups={onDups} onTrash={onTrash} onBrowse={onBrowse} />
      ))}
    </div>
  );
}

function DriveSpaceCard({ d, store, trashBytes, onDups, onTrash, onBrowse }: { d: DriveSpace; store: Store; trashBytes?: number; onDups: (id: string) => void; onTrash: (id: string) => void; onBrowse: (p: string) => void }) {
  const total = d.total_bytes ?? 0;
  const free = d.free_bytes ?? 0;
  const base = total > 0 ? total : d.used_bytes || 1;
  const other = total > 0 ? Math.max(0, total - free - d.used_bytes) : 0;
  const frees: { key: string; text: string; bytes: number; go?: () => void; label?: string }[] = [];
  if (d.dup_wasted > 0) frees.push({ key: "dup", text: `${formatCount(d.dup_files)} extra copies inside this drive`, bytes: d.dup_wasted, go: () => onDups(d.location_id), label: "See" });
  if (d.pending_bytes > 0) frees.push({ key: "pend", text: `${formatCount(d.pending_files)} erases to decide about`, bytes: d.pending_bytes, go: () => { store.setFocusVault(d.location_id); store.planPage("changes"); }, label: "Decide" });
  for (const m of d.misplaced) frees.push({ key: `m-${m.folder}`, text: `${m.folder} is assigned to ${m.assigned_name}; ${formatCount(m.files)} files here`, bytes: m.bytes, go: () => onBrowse(m.folder), label: "Browse" });
  if (trashBytes && trashBytes > 0) frees.push({ key: "trash", text: "in the drive's trash folder", bytes: trashBytes, go: () => onTrash(d.location_id), label: "Open" });
  return (
    <div className="card">
      <div className="card-head">
        <OnlineDot online={d.online} />
        <span className="card-title">{d.name}</span>
        <KindBadge kind={d.kind} />
        <span className="small muted">{formatCount(d.used_files)} files on record · {formatBytes(d.used_bytes)}{total > 0 && <> · {formatBytes(free)} free of {formatBytes(total)}</>}</span>
      </div>
      <div className="space-bar" title={total > 0 ? `${formatBytes(total - free)} used of ${formatBytes(total)}` : undefined}>
        {d.by_folder.map((f) => (
          <span key={f.folder} className={`seg seg-${segIndex(f.folder)}`} style={{ width: `${(100 * f.bytes) / base}%` }} title={`${f.folder}: ${formatCount(f.files)} files, ${formatBytes(f.bytes)}`} />
        ))}
        {other > 0 && <span className="seg seg-other" style={{ width: `${(100 * other) / base}%` }} title={`${formatBytes(other)} not in the catalog (other folders, trash, system)`} />}
      </div>
      <div className="space-legend small">
        {d.by_folder.map((f) => (
          <button key={f.folder} className="legend-item" onClick={() => onBrowse(f.folder === "Other" ? "" : f.folder)} title={`${formatCount(f.files)} files`}>
            <span className={`seg-dot seg-${segIndex(f.folder)}`} />{f.folder} <b>{formatBytes(f.bytes)}</b>
          </button>
        ))}
        {other > 0 && <span className="legend-item muted"><span className="seg-dot seg-other" />not in the catalog <b>{formatBytes(other)}</b></span>}
      </div>
      {frees.length > 0 && (
        <div className="frees">
          <div className="small muted">Would free space</div>
          <ul className="plain small">
            {frees.map((f) => (
              <li key={f.key} className="row-between">
                <span><b>{formatBytes(f.bytes)}</b> · {f.text}</span>
                {f.go && <button className="btn btn-sm btn-ghost" onClick={f.go}>{f.label}</button>}
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}

function segIndex(folder: string): number {
  const i = STANDARD.indexOf(folder);
  return i < 0 ? 8 : i;
}
