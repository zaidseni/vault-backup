import { useEffect, useMemo, useRef, useState } from "react";
import type { Family, Location } from "../api";
import { formatCount } from "../format";

/* One line for searching and narrowing. The filters live behind the Filter
   button; only the ones in use show, as tokens inside the box. Typing a word
   that names a filter ("photos", "week", ">500mb", a drive) offers it, Tab
   takes it; Backspace in an empty box drops the last token. */

export interface Filters {
  drives: string[];
  kinds: Family[];
  /** Changed within this many days. */
  days: number | null;
  minBytes: number | null;
  folder: string | null;
}
export const NO_FILTERS: Filters = { drives: [], kinds: [], days: null, minBytes: null, folder: null };
export const FAMILY_LABEL: Record<Family, string> = { photos: "Photos", video: "Video", audio: "Audio", documents: "Documents", archives: "Archives", other: "Other" };
export const STANDARD = ["Music", "Documents", "Pictures", "Movies", "Videos", "Others", "Unprocessed"];
const MB = 1024 * 1024;
const DAYS: { d: number; label: string; word: string }[] = [
  { d: 1, label: "Today", word: "today" },
  { d: 7, label: "This week", word: "week" },
  { d: 30, label: "This month", word: "month" },
  { d: 365, label: "This year", word: "year" },
];
const SIZES = [10 * MB, 100 * MB, 1024 * MB];
const KIND_WORDS: Record<Family, string[]> = { photos: ["photos", "images"], video: ["video", "clips"], audio: ["audio", "songs"], documents: ["documents"], archives: ["archives", "zips"], other: [] };

export function activeCount(f: Filters): number {
  return (f.drives.length > 0 ? 1 : 0) + (f.kinds.length > 0 ? 1 : 0) + (f.days != null ? 1 : 0) + (f.minBytes != null ? 1 : 0) + (f.folder ? 1 : 0);
}

function sizeLabel(b: number): string {
  const gb = b / (1024 * MB);
  return gb >= 1 ? `Over ${Number(gb.toFixed(1))} GB` : `Over ${Number((b / MB).toFixed(1))} MB`;
}

function flip<T>(list: T[], x: T): T[] {
  return list.includes(x) ? list.filter((y) => y !== x) : [...list, x];
}

interface Hint { key: string; group: string; label: string; next: Filters }

/** Filters the last typed word may stand for. */
function hintsFor(query: string, f: Filters, drives: Location[]): Hint[] {
  const word = (query.match(/(\S+)$/)?.[1] ?? "").toLowerCase();
  const out: Hint[] = [];
  const size = word.match(/^>(\d+(?:\.\d+)?)(k|m|g|t)b?$/);
  if (size) {
    const unit = { k: 1024, m: MB, g: 1024 * MB, t: 1024 * 1024 * MB }[size[2] as "k" | "m" | "g" | "t"];
    const b = Math.round(Number(size[1]) * unit);
    if (b > 0 && b !== f.minBytes) out.push({ key: "size", group: "Size", label: sizeLabel(b), next: { ...f, minBytes: b } });
  }
  if (word.length >= 2) {
    for (const l of drives) if (l.name.toLowerCase().startsWith(word) && !f.drives.includes(l.id)) out.push({ key: l.id, group: "Drive", label: l.name, next: { ...f, drives: [...f.drives, l.id] } });
  }
  if (word.length >= 3) {
    for (const k of Object.keys(FAMILY_LABEL) as Family[]) if (KIND_WORDS[k].some((w) => w.startsWith(word)) && !f.kinds.includes(k)) out.push({ key: `k${k}`, group: "Kind", label: FAMILY_LABEL[k], next: { ...f, kinds: [...f.kinds, k] } });
    for (const o of DAYS) if (o.word.startsWith(word) && f.days !== o.d) out.push({ key: `d${o.d}`, group: "Changed", label: o.label, next: { ...f, days: o.d } });
    for (const n of STANDARD) if (n.toLowerCase().startsWith(word) && f.folder !== n) out.push({ key: `f${n}`, group: "Folder", label: n, next: { ...f, folder: n } });
  }
  return out.slice(0, 5);
}

export default function FindBar({ query, setQuery, filters, setFilters, drives, total }: { query: string; setQuery: (q: string) => void; filters: Filters; setFilters: (f: Filters) => void; drives: Location[]; total: number }) {
  const [open, setOpen] = useState(false);
  const [focused, setFocused] = useState(false);
  const [at, setAt] = useState(0);
  const [dismissed, setDismissed] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);
  const barRef = useRef<HTMLDivElement>(null);
  const n = activeCount(filters);
  const name = (id: string) => drives.find((l) => l.id === id)?.name ?? "removed drive";

  useEffect(() => {
    const onFind = () => { inputRef.current?.focus(); inputRef.current?.select(); };
    window.addEventListener("vb:find", onFind);
    return () => window.removeEventListener("vb:find", onFind);
  }, []);
  useEffect(() => {
    if (!open) return;
    const down = (e: MouseEvent) => { if (!barRef.current?.contains(e.target as Node)) setOpen(false); };
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") { e.stopPropagation(); setOpen(false); inputRef.current?.focus(); } };
    document.addEventListener("mousedown", down);
    document.addEventListener("keydown", key, true);
    return () => { document.removeEventListener("mousedown", down); document.removeEventListener("keydown", key, true); };
  }, [open]);

  const hints = useMemo(() => hintsFor(query, filters, drives), [query, filters, drives]);
  const showHints = focused && !open && hints.length > 0 && dismissed !== query;
  useEffect(() => setAt(0), [query]);
  const take = (h: Hint) => {
    setFilters(h.next);
    setQuery(query.replace(/\S+$/, ""));
    inputRef.current?.focus();
  };

  // One token per group, however many values it holds.
  const tokens: { key: string; text: string; title: string; clear: Filters }[] = [];
  if (filters.drives.length) tokens.push({ key: "drives", text: filters.drives.map(name).join(", "), title: "Drive", clear: { ...filters, drives: [] } });
  if (filters.kinds.length) tokens.push({ key: "kinds", text: filters.kinds.map((k) => FAMILY_LABEL[k]).join(", "), title: "Kind", clear: { ...filters, kinds: [] } });
  if (filters.folder) tokens.push({ key: "folder", text: `in ${filters.folder}`, title: "Folder", clear: { ...filters, folder: null } });
  if (filters.days != null) tokens.push({ key: "days", text: DAYS.find((o) => o.d === filters.days)?.label ?? `${filters.days} days`, title: "Changed", clear: { ...filters, days: null } });
  if (filters.minBytes != null) tokens.push({ key: "size", text: sizeLabel(filters.minBytes), title: "Size", clear: { ...filters, minBytes: null } });

  const onKey = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (showHints) {
      if (e.key === "Tab" && !e.shiftKey) { e.preventDefault(); take(hints[Math.min(at, hints.length - 1)]); return; }
      if (e.key === "ArrowDown") { e.preventDefault(); setAt((i) => (i + 1) % hints.length); return; }
      if (e.key === "ArrowUp") { e.preventDefault(); setAt((i) => (i + hints.length - 1) % hints.length); return; }
      if (e.key === "Escape") { e.stopPropagation(); setDismissed(query); return; }
    }
    if (e.key === "ArrowDown" && e.altKey) { e.preventDefault(); setOpen(true); }
    if (e.key === "Backspace" && query === "" && tokens.length > 0) { e.preventDefault(); setFilters(tokens[tokens.length - 1].clear); }
  };

  const opt = (key: string, label: string, on: boolean, next: Filters, extra?: { title?: string; count?: number; off?: boolean }) => (
    <button key={key} type="button" className={`fopt ${on ? "on" : ""} ${extra?.off ? "off" : ""}`} aria-pressed={on} title={extra?.title} onClick={() => setFilters(next)}>
      {label}{extra?.count != null && <span className="fopt-n">{formatCount(extra.count)}</span>}
    </button>
  );

  return (
    <div className="findbar" ref={barRef}>
      <div className="findbox" onMouseDown={(e) => { if (e.target === e.currentTarget) { e.preventDefault(); inputRef.current?.focus(); } }}>
        {tokens.map((t) => (
          <span key={t.key} className="ftoken" title={`${t.title}: ${t.text}`}>
            <button type="button" className="ftoken-text" onClick={() => setOpen(true)}>{t.text}</button>
            <button type="button" className="ftoken-x" aria-label={`Remove ${t.title.toLowerCase()} filter`} onClick={() => { setFilters(t.clear); inputRef.current?.focus(); }}>×</button>
          </span>
        ))}
        <input ref={inputRef} autoFocus title="Search (Ctrl+F)" value={query} placeholder={n > 0 ? "and named…" : `Search ${formatCount(total)} files…`} onChange={(e) => setQuery(e.target.value)} onKeyDown={onKey} onFocus={() => setFocused(true)} onBlur={() => setFocused(false)} />
        {(n > 0 || query) && <button type="button" className="findbox-btn" title="Clear the search and its filters" onClick={() => { setQuery(""); setFilters(NO_FILTERS); inputRef.current?.focus(); }}>Clear</button>}
        <button type="button" className={`findbox-btn filter ${open ? "on" : ""}`} aria-expanded={open} title="Narrow by drive, kind, folder, date or size (Alt+↓)" onClick={() => setOpen((v) => !v)}>Filter <span aria-hidden="true">▾</span></button>
      </div>

      {showHints && (
        <div className="fhints" role="listbox" aria-label="Use as a filter">
          {hints.map((h, i) => (
            <button key={h.key} type="button" role="option" aria-selected={i === at} className={i === at ? "on" : ""} onMouseDown={(e) => e.preventDefault()} onClick={() => take(h)}>
              <span className="muted">{h.group}</span> <b>{h.label}</b>{i === at && <kbd>Tab</kbd>}
            </button>
          ))}
        </div>
      )}

      {open && (
        <div className="fpanel" role="dialog" aria-label="Filters">
          <span className="fpanel-l">Drive</span>
          <div>{drives.map((l) => opt(l.id, l.name, filters.drives.includes(l.id), { ...filters, drives: flip(filters.drives, l.id) }, { count: l.file_count, off: !l.online, title: l.online ? "Connected" : "Not connected; its files are still listed" }))}</div>
          <span className="fpanel-l">Kind</span>
          <div>{(Object.keys(FAMILY_LABEL) as Family[]).map((k) => opt(k, FAMILY_LABEL[k], filters.kinds.includes(k), { ...filters, kinds: flip(filters.kinds, k) }))}</div>
          <span className="fpanel-l">Folder</span>
          <div>{STANDARD.map((f) => opt(f, f, filters.folder === f, { ...filters, folder: filters.folder === f ? null : f }))}</div>
          <span className="fpanel-l">Changed</span>
          <div>{DAYS.map((o) => opt(String(o.d), o.label, filters.days === o.d, { ...filters, days: filters.days === o.d ? null : o.d }))}</div>
          <span className="fpanel-l">Size</span>
          <div>{SIZES.map((b) => opt(String(b), sizeLabel(b), filters.minBytes === b, { ...filters, minBytes: filters.minBytes === b ? null : b }))}</div>
        </div>
      )}
    </div>
  );
}
