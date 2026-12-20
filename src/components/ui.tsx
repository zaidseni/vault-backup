import type { ReactNode } from "react";
import type { LocationKind } from "../api";
import { percent } from "../format";

export const ROLE_LABEL: Record<LocationKind, string> = {
  device: "Device",
  staging: "Staging drive",
  vault: "Vault",
  cloud: "Cloud folder",
  ignored: "Ignored",
};

export function roleLabel(kind: string): string {
  return ROLE_LABEL[kind as LocationKind] ?? kind;
}

export function KindBadge({ kind, retired = false }: { kind: LocationKind | string; retired?: boolean }) {
  return (
    <>
      <span className={`badge badge-${kind}`}>{roleLabel(kind)}</span>
      {retired && <span className="badge badge-warn" title="Its record is kept so files that exist only here can be moved to a vault still in service">Retired vault</span>}
    </>
  );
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
