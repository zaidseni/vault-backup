import { useCallback, useEffect, useLayoutEffect, useRef, useState, type MouseEvent as ReactMouseEvent, type ReactNode } from "react";

/* Desktop conventions (Windows UX guide): right-click menus that carry the
   same commands as the buttons, with the default one bold and first; column
   headers that sort up on the first click and down on the second, remembered
   per table. */

// ------------------------------------------------------------ context menu

export type MenuItem =
  | { label: string; onClick: () => void; disabled?: boolean; danger?: boolean; primary?: boolean; title?: string; key?: string }
  | "-";

export function useContextMenu() {
  const [state, setState] = useState<{ x: number; y: number; items: MenuItem[]; under?: DOMRect } | null>(null);
  /** At the pointer, or under a button (above it when there is no room). */
  const open = (e: ReactMouseEvent, items: MenuItem[], under?: DOMRect) => {
    e.preventDefault();
    e.stopPropagation();
    setState({ x: e.clientX, y: e.clientY, items, under });
  };
  const menu = state ? <ContextMenu x={state.x} y={state.y} items={state.items} under={state.under} close={() => setState(null)} /> : null;
  return { open, menu };
}

function ContextMenu({ x, y, items, under, close }: { x: number; y: number; items: MenuItem[]; under?: DOMRect; close: () => void }) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState({ x, y });
  useLayoutEffect(() => {
    const r = ref.current?.getBoundingClientRect();
    if (!r) return;
    const left = under ? under.left : x;
    const top = !under ? y : under.bottom + 4 + r.height <= window.innerHeight - 4 ? under.bottom + 4 : under.top - 4 - r.height;
    setPos({ x: Math.max(4, Math.min(left, window.innerWidth - r.width - 4)), y: Math.max(4, Math.min(top, window.innerHeight - r.height - 4)) });
  }, [x, y, under]);
  useEffect(() => {
    const down = (e: MouseEvent) => { if (!ref.current?.contains(e.target as Node)) close(); };
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") { e.stopPropagation(); close(); } };
    document.addEventListener("mousedown", down);
    document.addEventListener("keydown", key, true);
    document.addEventListener("scroll", close, true);
    window.addEventListener("blur", close);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("mousedown", down);
      document.removeEventListener("keydown", key, true);
      document.removeEventListener("scroll", close, true);
      window.removeEventListener("blur", close);
      window.removeEventListener("resize", close);
    };
  }, [close]);
  useEffect(() => { ref.current?.querySelector<HTMLButtonElement>("button:not(:disabled)")?.focus(); }, []);
  return (
    <div className="ctx" ref={ref} role="menu" style={{ left: pos.x, top: pos.y }} onContextMenu={(e) => e.preventDefault()}>
      {items.map((it, i) =>
        it === "-" ? (
          <div className="ctx-sep" key={i} />
        ) : (
          <button key={i} type="button" role="menuitem" className={`ctx-item ${it.danger ? "danger" : ""} ${it.primary ? "primary" : ""}`} disabled={it.disabled} title={it.title} onClick={() => { close(); it.onClick(); }}>
            <span>{it.label}</span>
            {it.key && <span className="ctx-key">{it.key}</span>}
          </button>
        ),
      )}
    </div>
  );
}

// ------------------------------------------------------------- long lists

/** Rows drawn beyond each edge of what is visible, so scrolling shows no gaps. */
const SPARE = 12;

/**
 * Draws only the rows of a long table that can be seen. A folder of 6,000
 * files took a second per redraw, more often than which a running copy
 * reports. Rows must all be equally high and carry `data-row`; `before` and
 * `after` are the heights to keep free above and below them.
 */
export function useWindowed(count: number): { box: (el: HTMLDivElement | null) => void; from: number; to: number; before: number; after: number } {
  const el = useRef<HTMLDivElement | null>(null);
  const [view, setView] = useState({ from: 0, to: 60, row: 28 });
  const look = useCallback(() => {
    const b = el.current;
    if (!b) return;
    setView((v) => {
      const row = b.querySelector<HTMLElement>("[data-row]")?.getBoundingClientRect().height || v.row;
      const from = Math.max(0, Math.floor(b.scrollTop / row) - SPARE);
      const to = Math.ceil((b.scrollTop + b.clientHeight) / row) + SPARE;
      return v.from === from && v.to === to && v.row === row ? v : { from, to, row };
    });
  }, []);
  const stop = useRef<(() => void) | null>(null);
  const box = useCallback((b: HTMLDivElement | null) => {
    stop.current?.();
    stop.current = null;
    el.current = b;
    if (!b) return;
    b.addEventListener("scroll", look, { passive: true });
    const size = new ResizeObserver(look);
    size.observe(b);
    stop.current = () => { b.removeEventListener("scroll", look); size.disconnect(); };
  }, [look]);
  useLayoutEffect(look, [count, look]);
  // A list that became shorter: never past its end.
  const to = Math.min(count, view.to);
  const from = Math.min(view.from, Math.max(0, to - 1));
  return { box, from, to, before: from * view.row, after: (count - to) * view.row };
}

// ------------------------------------------------------------------- sort

export interface Sort { col: string; dir: 1 | -1 }
export interface Sorter { sort: Sort; toggle: (col: string) => void }

/** Sort state for one table, remembered under `key`. */
export function useSort(key: string, def: Sort): Sorter {
  const [sort, setSort] = useState<Sort>(() => {
    try {
      const s = JSON.parse(localStorage.getItem(`vb-sort-${key}`) ?? "");
      if (s && typeof s.col === "string" && (s.dir === 1 || s.dir === -1)) return s;
    } catch { /* first time */ }
    return def;
  });
  const toggle = (col: string) => setSort((s) => {
    const n: Sort = s.col === col ? { col, dir: s.dir === 1 ? -1 : 1 } : { col, dir: 1 };
    localStorage.setItem(`vb-sort-${key}`, JSON.stringify(n));
    return n;
  });
  return { sort, toggle };
}

type Key<T> = (r: T) => string | number | boolean | null | undefined;

/** Rows in the sorter's order; empty values last, text compared like Explorer does (numbers inside names in order). */
export function sortBy<T>(rows: T[], sort: Sort, keys: Record<string, Key<T>>): T[] {
  const k = keys[sort.col];
  if (!k) return rows;
  const cmp = (a: T, b: T) => {
    const x = k(a), y = k(b);
    const xe = x == null || x === "", ye = y == null || y === "";
    if (xe && ye) return 0;
    if (xe) return 1;
    if (ye) return -1;
    if (typeof x === "number" && typeof y === "number") return x - y;
    if (typeof x === "boolean" && typeof y === "boolean") return Number(x) - Number(y);
    return String(x).localeCompare(String(y), undefined, { numeric: true, sensitivity: "base" });
  };
  return rows.map((r, i) => [r, i] as const).sort((a, b) => {
    const c = cmp(a[0], b[0]);
    // Empty values stay last whichever way the column points; ties keep their order.
    const xe = k(a[0]) == null || k(a[0]) === "", ye = k(b[0]) == null || k(b[0]) === "";
    if (xe !== ye) return c;
    return c !== 0 ? sort.dir * c : a[1] - b[1];
  }).map(([r]) => r);
}

export function Th({ col, s, children, className = "", title }: { col: string; s: Sorter; children: ReactNode; className?: string; title?: string }) {
  const on = s.sort.col === col;
  return (
    <th className={`sortable ${on ? "on" : ""} ${className}`} aria-sort={on ? (s.sort.dir === 1 ? "ascending" : "descending") : "none"} title={title ?? "Sort by this column; click again to reverse"} onClick={() => s.toggle(col)}>
      <span className="th-label">{children}<span className="sort-arrow">{on ? (s.sort.dir === 1 ? "▲" : "▼") : ""}</span></span>
    </th>
  );
}

/** Shift extends from the last plain click, Ctrl toggles, a plain click picks one row. */
export function pickRows<T>(e: { shiftKey: boolean; ctrlKey: boolean; metaKey: boolean }, rows: T[], id: (r: T) => string, clicked: string, selected: Set<string>, anchor: string | null): { selected: Set<string>; anchor: string } {
  const ids = rows.map(id);
  if (e.shiftKey && anchor !== null && ids.includes(anchor)) {
    const a = ids.indexOf(anchor), b = ids.indexOf(clicked);
    const [lo, hi] = a < b ? [a, b] : [b, a];
    const n = e.ctrlKey || e.metaKey ? new Set(selected) : new Set<string>();
    for (let i = lo; i <= hi; i++) n.add(ids[i]);
    return { selected: n, anchor };
  }
  if (e.ctrlKey || e.metaKey) {
    const n = new Set(selected);
    if (n.has(clicked)) n.delete(clicked); else n.add(clicked);
    return { selected: n, anchor: clicked };
  }
  return { selected: new Set([clicked]), anchor: clicked };
}

/** True when the click landed on a control inside the row, which keeps its own meaning. */
export function onControl(e: ReactMouseEvent): boolean {
  return !!(e.target as HTMLElement).closest?.("button, a, input, select, textarea, label");
}
