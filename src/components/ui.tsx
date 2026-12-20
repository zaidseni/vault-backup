import type { ReactNode } from "react";
import type { LocationKind } from "../api";
import { percent } from "../format";

export function KindBadge({ kind }: { kind: LocationKind | string }) {
  const label = kind === "vault" ? "Vault" : kind === "cloud" ? "Cloud sync" : "Device";
  return <span className={`badge badge-${kind}`}>{label}</span>;
}

export function OnlineDot({ online }: { online: boolean }) {
  return (
    <span className={`dot ${online ? "dot-on" : "dot-off"}`} title={online ? "Plugged in" : "Not connected"} />
  );
}

export function Progress({ value, total, className = "" }: { value: number; total: number; className?: string }) {
  const pct = percent(value, total);
  return (
    <div className={`progress ${className}`}>
      <div className="progress-bar" style={{ width: `${pct}%` }} />
    </div>
  );
}

export function Empty({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="empty">
      <div className="empty-title">{title}</div>
      {children && <div className="empty-body">{children}</div>}
    </div>
  );
}

export function Stat({ label, value, sub }: { label: string; value: ReactNode; sub?: ReactNode }) {
  return (
    <div className="stat">
      <div className="stat-label">{label}</div>
      <div className="stat-value">{value}</div>
      {sub && <div className="stat-sub">{sub}</div>}
    </div>
  );
}
