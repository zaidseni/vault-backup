import { useEffect, useState } from "react";
import { api, errorText, type Recommendation as Rec } from "../api";
import { formatBytes, formatCount } from "../format";
import type { Store } from "../store";
import { KindBadge, OnlineDot } from "../components/ui";

function dayLabel(iso: string): string {
  const d = new Date(`${iso}T12:00:00`);
  return d.toLocaleDateString(undefined, { weekday: "long", day: "numeric", month: "long" });
}

export function describeTarget(t: Rec["targets"][number]): string {
  const with_ = t.sources.map((s) => s.name);
  const changes = `${formatCount(t.pending + t.approved)} change${t.pending + t.approved === 1 ? "" : "s"}`;
  if (with_.length === 0) return `Connect ${t.name} (${changes})`;
  return `Connect ${t.name} together with ${with_.join(", ")} (${changes})`;
}

/** The backup calendar and which drives should meet, for the Overview. */
export default function RecommendationPanel({ store }: { store: Store }) {
  const [rec, setRec] = useState<Rec | null>(null);
  const key = `${store.plan?.pending ?? 0}/${store.plan?.approved ?? 0}/${store.locations.filter((l) => l.online).length}`;
  useEffect(() => {
    api.recommendation().then(setRec).catch((e) => { store.toast(errorText(e), "error"); setRec(null); });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);
  if (!rec) return null;
  const next = rec.next_backup_day ? dayLabel(rec.next_backup_day) : null;
  return (
    <section className="panel recommendation">
      <div className="section-head" style={{ marginBottom: 0 }}>
        <h2 style={{ margin: 0 }}>{rec.backup_day ? "Today is a backup day" : "Next backup day"}</h2>
        <span className="muted small">{rec.backup_day ? "Connect the drives below and review the pending changes" : next ? next : "no backup day chosen in Settings"}</span>
      </div>
      {rec.targets.length === 0 ? (
        <p className="muted small" style={{ margin: 0 }}>Nothing is waiting: every file the app knows about is on a vault, up to date.</p>
      ) : (
        <ul className="rec-list">
          {rec.targets.map((t) => (
            <li key={t.location_id}>
              <div className="rec-line">
                <OnlineDot online={t.online} /> <b>{t.name}</b> <KindBadge kind={t.kind} />
                <span className="muted small">{formatCount(t.pending + t.approved)} change{t.pending + t.approved === 1 ? "" : "s"} · {formatBytes(t.bytes)}{t.approved ? ` · ${formatCount(t.approved)} approved` : ""}</span>
                <button className="btn btn-sm" style={{ marginLeft: "auto" }} onClick={() => { store.setFocusVault(t.location_id); store.go("pending"); }}>Review</button>
              </div>
              {t.sources.length > 0 && (
                <div className="rec-sources small muted">
                  together with {t.sources.map((s, i) => (
                    <span key={s.location_id}>{i > 0 && ", "}<OnlineDot online={s.online} /> {s.name} ({formatCount(s.count)})</span>
                  ))}
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
