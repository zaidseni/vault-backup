import { useEffect, useRef, useState, type ReactNode } from "react";
import type { Location } from "../api";
import { locationById, type Store } from "../store";
import Icon from "./icons";

/* Small pieces the pages share (docs/DESIGN-v10-map.md). */

/** Title, what the page adds, and the search that leads to Files. */
export function Top({ title, store, children }: { title: ReactNode; store?: Store; children?: ReactNode }) {
  return (
    <div className="v-top">
      <h1>{title}</h1>
      <span className="grow" />
      {children}
      {store && (
        <label className="v-find" title="Ctrl+F">
          <Icon n="find" />
          <input type="search" value="" placeholder="Find a file" aria-label="Find a file" onChange={(e) => store.show({ filter: "all", query: e.target.value })} />
        </label>
      )}
    </div>
  );
}

export interface Part { n: number; color: "safe" | "wait" | "not" | "gone" | "accent" | "line"; label: string }

/** One bar cut into parts; a small part stays visible. */
export function ShareBar({ parts, title, height }: { parts: Part[]; title?: string; height?: number }) {
  const on = parts.filter((p) => p.n > 0);
  return <div className="v-bar" data-tip={title} style={height ? { height } : undefined}>{on.map((p) => <i key={p.color} style={{ flex: `${p.n} 0 4px`, background: `var(--${p.color})` }} />)}</div>;
}

/** "V1" for Vault One, "Ca" for Camera. */
export function short(name: string): string {
  const w = name.trim().split(/[\s_-]+/).filter(Boolean);
  const number = w.length > 1 && /^\d+$/.test(w[w.length - 1]) ? w[w.length - 1] : "";
  if (number) return `${w[0][0].toUpperCase()}${number}`;
  return w.length > 1 ? (w[0][0] + w[1][0]).toUpperCase() : `${name.slice(0, 1).toUpperCase()}${name.slice(1, 2)}`;
}

export function Dots({ store, ids }: { store: Store; ids: string[] }) {
  return (
    <div className="v-dots">
      {ids.map((id) => {
        const l = locationById(store, id);
        return <span key={id} className={`v-dot ${l?.online ? "" : "off"}`} data-tip={`${l?.name ?? "Removed drive"}${l?.online ? "" : ", away"}`}>{short(l?.name ?? "?")}</span>;
      })}
    </div>
  );
}

/** Who had the idea: fixed rules of the app, or Claude. */
export function Maker({ by }: { by: "app" | "claude" }) {
  return <span className={`v-maker ${by}`} title={by === "app" ? "A fixed rule of the app. Works without internet" : "Suggested by Claude in a conversation"}>{by === "app" ? "App" : "Claude"}</span>;
}

export const usedShare = (l: Location) => (l.total_bytes ? Math.min(100, Math.max(0, (100 * (l.total_bytes - (l.free_bytes ?? 0))) / l.total_bytes)) : null);

/** A sheet over the page, closed with Esc or a click beside it. */
export function Sheet({ title, onClose, children, narrow }: { title: ReactNode; onClose: () => void; children: ReactNode; narrow?: boolean }) {
  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    const key = (e: KeyboardEvent) => { if (e.key === "Escape" && !document.querySelector(".modal-backdrop")) close.current(); };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, []);
  return (
    <div className="sheet-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) onClose(); }}>
      <div className={`sheet ${narrow ? "sheet-narrow" : ""}`} role="dialog" aria-label={typeof title === "string" ? title : undefined}>
        <div className="row-between"><h3 style={{ margin: 0 }}>{title}</h3><button className="btn btn-sm btn-ghost" onClick={onClose}>Close</button></div>
        {children}
      </div>
    </div>
  );
}

/** The one hover text of the window: shown for anything with `data-tip`. */
export function Tips() {
  const [tip, setTip] = useState<{ text: string; x: number; y: number } | null>(null);
  useEffect(() => {
    const move = (e: PointerEvent) => {
      const el = (e.target as HTMLElement | null)?.closest?.<HTMLElement>("[data-tip]");
      setTip((t) => (el?.dataset.tip ? { text: el.dataset.tip, x: e.clientX, y: e.clientY } : t === null ? t : null));
    };
    const off = () => setTip(null);
    window.addEventListener("pointermove", move, { passive: true });
    window.addEventListener("pointerdown", off);
    window.addEventListener("blur", off);
    return () => { window.removeEventListener("pointermove", move); window.removeEventListener("pointerdown", off); window.removeEventListener("blur", off); };
  }, []);
  if (!tip) return null;
  const low = tip.y + 60 > window.innerHeight;
  return <div className="v-tip" style={{ left: Math.max(6, Math.min(tip.x + 14, window.innerWidth - 260)), ...(low ? { bottom: window.innerHeight - tip.y + 10 } : { top: tip.y + 18 }) }}>{tip.text}</div>;
}
