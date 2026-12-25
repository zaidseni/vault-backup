import { Component, useEffect, useRef, useState, type ReactNode } from "react";
import type { DriveHealth, Location, LocationKind, ScanProgress } from "../api";
import { percent, scanPhaseText, scanReads } from "../format";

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

/** Live scan progress: while looking, a bar against the last scan's count (moving when there is none); while reading files, a bar by bytes with the rate and the time left. */
export function ScanBar({ live, compact = false, className = "" }: { live: ScanProgress; compact?: boolean; className?: string }) {
  const hashing = scanReads(live.phase);
  const known = hashing ? live.hash_bytes_total > 0 : live.expected_files > 0;
  const pct = hashing
    ? (known ? Math.min(99, Math.floor((live.hash_bytes_done / live.hash_bytes_total) * 100)) : 0)
    : (known ? Math.min(99, Math.floor((live.files / live.expected_files) * 100)) : 0);
  const waiting = live.phase === "waiting";
  return (
    <div className={`scan-bar ${className}`} title={live.current}>
      <div className={`progress ${known || waiting ? "" : "indeterminate"}`}>
        <div className="progress-bar" style={waiting ? { width: 0 } : known ? { width: `${pct}%` } : undefined} />
      </div>
      <span className={`small nowrap scan-text ${waiting ? "muted" : ""}`} title={scanPhaseText(live, compact)}>{scanPhaseText(live, compact)}</span>
    </div>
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

/** Keeps a mistake in one part from blanking the whole window. The work itself runs outside the window and is not touched. */
export class Safe extends Component<{ children: ReactNode; onClose?: () => void }, { why: string | null }> {
  state = { why: null };
  static getDerivedStateFromError(e: unknown) {
    return { why: e instanceof Error ? e.message : String(e) };
  }
  render() {
    if (this.state.why === null) return this.props.children;
    return (
      <div className="callout warn safe" role="alert">
        <span title={this.state.why}>This part could not be shown. Copies and scans carry on.</span>
        <button className="btn btn-sm" onClick={() => this.setState({ why: null })}>Show again</button>
        {this.props.onClose && <button className="btn btn-sm btn-ghost" onClick={this.props.onClose}>Close</button>}
      </div>
    );
  }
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

/** A small "?" that opens the explanation on click; the page itself stays terse. */
export function Help({ children, wide = false }: { children: ReactNode; wide?: boolean }) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [open]);
  return (
    <span className="help" ref={ref}>
      <button type="button" className={`help-btn ${open ? "on" : ""}`} aria-label="What is this?" title="What is this?" onClick={() => setOpen((v) => !v)}>?</button>
      {open && <div className={`help-pop ${wide ? "wide" : ""}`}>{children}</div>}
    </span>
  );
}

/** Title, optional "?" and the page's actions on one line. */
export function PageHead({ title, help, children }: { title: ReactNode; help?: ReactNode; children?: ReactNode }) {
  return (
    <header className="page-head row-between">
      <div className="row">
        <h1>{title}</h1>
        {help && <Help>{help}</Help>}
      </div>
      {children && <div className="row">{children}</div>}
    </header>
  );
}

/** Hover text wherever files with the same name in other capitals are counted. */
export const TWINS_WHY = "Windows and the app treat such names as one file, so these are not tracked, copied, replaced or erased. Rename one of each pair, then scan.";

export const LIGHT_LABEL: Record<string, string> = {
  green: "Healthy (SMART read)",
  basic: "No problem known (Windows' flag only)",
  amber: "Warning",
  red: "Failing or at risk",
  grey: "Not connected",
};

/** The drive's health light; hover for the reasons. */
export function HealthLight({ health, online }: { health?: DriveHealth | null; online: boolean }) {
  const kind = !online ? "grey" : health?.light ?? "basic";
  const title = [LIGHT_LABEL[kind] ?? kind, ...(online ? health?.reasons ?? [] : [])].join("\n");
  return <span className={`light light-${kind}`} title={title} />;
}

/** A tiny line chart of a counter over time; the last value beside it. Amber when it rose. */
export function Sparkline({ values, label, title }: { values: (number | null)[]; label: string; title?: string }) {
  const pts = values.map((v, i) => [i, v] as const).filter((p): p is readonly [number, number] => p[1] != null);
  if (pts.length === 0) return null;
  const w = 72;
  const h = 18;
  const max = Math.max(1, ...pts.map((p) => p[1]));
  const first = pts[0][1];
  const last = pts[pts.length - 1][1];
  const rose = last > first;
  const x = (i: number) => (pts.length === 1 ? w / 2 : (i / (values.length - 1)) * (w - 2) + 1);
  const y = (v: number) => h - 1 - (v / max) * (h - 2);
  const d = pts.map((p, k) => `${k === 0 ? "M" : "L"}${x(p[0]).toFixed(1)},${y(p[1]).toFixed(1)}`).join(" ");
  return (
    <span className={`spark ${rose ? "warn" : last > 0 ? "" : "muted"}`} title={title ?? `${label}: ${first} → ${last} over ${pts.length} reads`}>
      <svg width={w} height={h} viewBox={`0 0 ${w} ${h}`} aria-hidden="true">
        <path d={d} fill="none" stroke="currentColor" strokeWidth="1.5" />
        <circle cx={x(pts[pts.length - 1][0])} cy={y(last)} r="2" fill="currentColor" />
      </svg>
      <span className="spark-label">{label} <b>{last}</b>{rose ? ` ↑ from ${first}` : ""}</span>
    </span>
  );
}

/** The current letter and label of a drive, muted: identity is the nickname. */
export function whereNow(l: Location): string {
  const letter = /^[A-Za-z]:/.test(l.root_path) ? l.root_path.slice(0, 2) : l.root_path;
  if (!l.online) return l.volume_label ? `was ${letter} “${l.volume_label}”` : `was ${letter}`;
  return l.volume_label && l.volume_label.toLowerCase() !== l.name.toLowerCase() ? `${letter} “${l.volume_label}”` : letter;
}

/** Nickname in bold, role badge, then where the drive is right now. */
export function DriveName({ l, health, where = true }: { l: Location; health?: DriveHealth | null; where?: boolean }) {
  return (
    <span className="drive-name">
      <HealthLight health={health} online={l.online} />
      <OnlineDot online={l.online} />
      <b className="name" title={l.name}>{l.name}</b>
      <KindBadge kind={l.kind} retired={l.retired_vault} />
      {where && <span className="small muted nowrap">{whereNow(l)}</span>}
    </span>
  );
}
