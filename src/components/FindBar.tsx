import { useEffect, useMemo, useRef, useState } from "react";
import type { DupType, Family, Location, SearchFilter } from "../api";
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
  /** File types without the dot. */
  exts: string[];
  /** Not changed for this many days. */
  older: number | null;
  maxBytes: number | null;
  /** Duplicates only: how sure the match is, and what was decided. */
  proof: "same" | "likely" | null;
  state: "new" | "asked" | "kept" | null;
  /** Without the files on this computer. */
  noPc: boolean;
}
export const NO_FILTERS: Filters = { drives: [], kinds: [], days: null, minBytes: null, folder: null, exts: [], older: null, maxBytes: null, proof: null, state: null, noPc: false };
const PROOF_LABEL = { same: "Identical", likely: "Only likely" } as const;
const STATE_LABEL = { new: "Not asked yet", asked: "Waiting", kept: "Both stay" } as const;
export function searchFilter(f: Filters): SearchFilter {
  return { families: f.kinds, extensions: f.exts, modified_days: f.days, older_days: f.older, min_bytes: f.minBytes, max_bytes: f.maxBytes, folder: f.folder, location_ids: f.drives, skip_computer: f.noPc };
}
export const FAMILY_LABEL: Record<Family, string> = { photos: "Photos", video: "Video", audio: "Audio", documents: "Documents", archives: "Archives", other: "Other" };
export const STANDARD = ["Music", "Documents", "Pictures", "Movies", "Videos", "Software", "Others", "Unprocessed"];
const MB = 1024 * 1024;
const DAYS: { d: number; label: string; word: string }[] = [
  { d: 1, label: "Today", word: "today" },
  { d: 7, label: "This week", word: "week" },
  { d: 30, label: "This month", word: "month" },
  { d: 365, label: "This year", word: "year" },
];
const OLDER: { d: number; label: string }[] = [
  { d: 365, label: "Over a year ago" },
  { d: 1825, label: "Over 5 years ago" },
];
const SIZES = [MB, 10 * MB, 100 * MB, 1024 * MB];
const KIND_WORDS: Record<Family, string[]> = { photos: ["photos", "images"], video: ["video", "clips"], audio: ["audio", "songs"], documents: ["documents"], archives: ["archives", "zips"], other: [] };

/** Filters that find something by themselves; leaving the computer out does not. */
export function activeCount(f: Filters): number {
  return (f.drives.length > 0 ? 1 : 0) + (f.kinds.length > 0 ? 1 : 0) + (f.days != null ? 1 : 0) + (f.older != null ? 1 : 0) + (f.minBytes != null || f.maxBytes != null ? 1 : 0) + (f.folder ? 1 : 0) + (f.exts.length > 0 ? 1 : 0) + (f.proof ? 1 : 0) + (f.state ? 1 : 0);
}

function sizeText(b: number): string {
  const [n, u] = b >= 1024 * MB ? [b / (1024 * MB), "GB"] : b >= MB ? [b / MB, "MB"] : [b / 1024, "KB"];
  return `${Number(n.toFixed(1))} ${u}`;
}
function sizeLabel(min: number | null, max: number | null): string {
  return min != null && max != null ? `${sizeText(min)} to ${sizeText(max)}` : min != null ? `Over ${sizeText(min)}` : `Under ${sizeText(max ?? 0)}`;
}

function flip<T>(list: T[], x: T): T[] {
  return list.includes(x) ? list.filter((y) => y !== x) : [...list, x];
}

interface Hint { key: string; group: string; label: string; next: Filters }

/** Filters the last typed word may stand for. */
function hintsFor(query: string, f: Filters, drives: Location[]): Hint[] {
  const word = (query.match(/(\S+)$/)?.[1] ?? "").toLowerCase();
  const out: Hint[] = [];
  const size = word.match(/^([<>])(\d+(?:\.\d+)?)(k|m|g|t)b?$/);
  if (size) {
    const unit = { k: 1024, m: MB, g: 1024 * MB, t: 1024 * 1024 * MB }[size[3] as "k" | "m" | "g" | "t"];
    const b = Math.round(Number(size[2]) * unit);
    const over = size[1] === ">";
    if (b > 0 && b !== (over ? f.minBytes : f.maxBytes)) out.push({ key: "size", group: "Size", label: over ? sizeLabel(b, null) : sizeLabel(null, b), next: over ? { ...f, minBytes: b, maxBytes: f.maxBytes != null && f.maxBytes < b ? null : f.maxBytes } : { ...f, maxBytes: b, minBytes: f.minBytes != null && f.minBytes > b ? null : f.minBytes } });
  }
  const ext = word.match(/^\.([a-z0-9]{1,8})$/)?.[1];
  if (ext && !f.exts.includes(ext)) out.push({ key: "ext", group: "Type", label: `.${ext}`, next: { ...f, exts: [...f.exts, ext] } });
  if (word.length >= 2) {
    for (const l of drives) if (l.name.toLowerCase().startsWith(word) && !f.drives.includes(l.id)) out.push({ key: l.id, group: "Drive", label: l.name, next: { ...f, drives: [...f.drives, l.id] } });
  }
  if (word.length >= 3) {
    for (const k of Object.keys(FAMILY_LABEL) as Family[]) if (KIND_WORDS[k].some((w) => w.startsWith(word)) && !f.kinds.includes(k)) out.push({ key: `k${k}`, group: "Kind", label: FAMILY_LABEL[k], next: { ...f, kinds: [...f.kinds, k] } });
    for (const o of DAYS) if (o.word.startsWith(word) && f.days !== o.d) out.push({ key: `d${o.d}`, group: "Changed", label: o.label, next: { ...f, days: o.d, older: null } });
    for (const n of STANDARD) if (n.toLowerCase().startsWith(word) && f.folder !== n) out.push({ key: `f${n}`, group: "Folder", label: n, next: { ...f, folder: n } });
  }
  return out.slice(0, 5);
}

export default function FindBar({ query, setQuery, filters, setFilters, drives, computers = [], total, dups, focus }: {
  query: string; setQuery: (q: string) => void; filters: Filters; setFilters: (f: Filters) => void; drives: Location[]; total: number;
  /** Folders of this computer that are searched too. */
  computers?: Location[];
  /** On the duplicates page: the file types found there, and its own filters. */
  dups?: { types: DupType[]; versions: boolean };
  /** Typing went on from the search of another page: the caret waits here. */
  focus?: boolean;
}) {
  const [open, setOpen] = useState(false);
  const [focused, setFocused] = useState(false);
  const [at, setAt] = useState(0);
  const [dismissed, setDismissed] = useState("");
  const inputRef = useRef<HTMLInputElement>(null);
  const barRef = useRef<HTMLDivElement>(null);
  const n = activeCount(filters);
  const name = (id: string) => (drives.find((l) => l.id === id) ?? computers.find((l) => l.id === id))?.name ?? "removed drive";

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

  const hints = useMemo(() => hintsFor(query, filters, [...drives, ...computers]), [query, filters, drives, computers]);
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
  if (filters.noPc && computers.length) tokens.push({ key: "nopc", text: "Not this computer", title: "Computer", clear: { ...filters, noPc: false } });
  if (filters.kinds.length) tokens.push({ key: "kinds", text: filters.kinds.map((k) => FAMILY_LABEL[k]).join(", "), title: "Kind", clear: { ...filters, kinds: [] } });
  if (filters.exts.length) tokens.push({ key: "exts", text: filters.exts.map((e) => `.${e}`).join(", "), title: "Type", clear: { ...filters, exts: [] } });
  if (filters.folder) tokens.push({ key: "folder", text: `in ${filters.folder}`, title: "Folder", clear: { ...filters, folder: null } });
  if (filters.days != null) tokens.push({ key: "days", text: DAYS.find((o) => o.d === filters.days)?.label ?? `${filters.days} days`, title: "Changed", clear: { ...filters, days: null } });
  if (filters.older != null) tokens.push({ key: "older", text: OLDER.find((o) => o.d === filters.older)?.label ?? `Over ${filters.older} days ago`, title: "Changed", clear: { ...filters, older: null } });
  if (filters.minBytes != null || filters.maxBytes != null) tokens.push({ key: "size", text: sizeLabel(filters.minBytes, filters.maxBytes), title: "Size", clear: { ...filters, minBytes: null, maxBytes: null } });
  if (filters.proof) tokens.push({ key: "proof", text: PROOF_LABEL[filters.proof], title: "Match", clear: { ...filters, proof: null } });
  if (filters.state) tokens.push({ key: "state", text: STATE_LABEL[filters.state], title: "Asked", clear: { ...filters, state: null } });
  // The types found most, and those already picked.
  const types = (dups?.types ?? []).filter((t, i) => i < 10 || filters.exts.includes(t.ext));
  for (const e of filters.exts) if (!types.some((t) => t.ext === e)) types.push({ ext: e, files: 0, bytes: 0 });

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
        <input ref={inputRef} autoFocus={focus} title={dups ? "Search (Ctrl+F)" : 'Search names and folders (Ctrl+F)\n"star wars" keeps words together\n-trailer leaves a word out'} value={query} placeholder={n > 0 ? "and named…" : dups ? "Name or folder…" : `Search ${formatCount(total)} files…`} onChange={(e) => setQuery(e.target.value)} onKeyDown={onKey} onFocus={() => setFocused(true)} onBlur={() => setFocused(false)} />
        {(tokens.length > 0 || query) && <button type="button" className="findbox-btn" title="Clear the search and its filters" onClick={() => { setQuery(""); setFilters(NO_FILTERS); inputRef.current?.focus(); }}>Clear</button>}
        <button type="button" className={`findbox-btn filter ${open ? "on" : ""}`} aria-expanded={open} title="Narrow by drive, kind, type, folder, date or size (Alt+↓)" onClick={() => setOpen((v) => !v)}>Filter <span aria-hidden="true">▾</span></button>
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
          <div>{drives.map((l) => opt(l.id, l.name, filters.drives.includes(l.id), { ...filters, drives: flip(filters.drives, l.id) }, { count: dups ? undefined : l.file_count, off: !l.online, title: dups && !dups.versions ? `Extra copies on ${l.name}` : l.online ? "Connected" : "Not connected; its files are still listed" }))}</div>
          {computers.length > 0 && (
            <>
              <span className="fpanel-l">Computer</span>
              <div>
                {computers.map((l) => opt(l.id, l.name, filters.drives.includes(l.id), { ...filters, drives: flip(filters.drives, l.id), noPc: false }, { count: l.file_count, title: `Only the files of ${l.name}` }))}
                {opt("nopc", "Leave out", filters.noPc, { ...filters, noPc: !filters.noPc, drives: filters.drives.filter((id) => !computers.some((c) => c.id === id)) }, { title: "Only files on drives" })}
              </div>
            </>
          )}
          <span className="fpanel-l">Kind</span>
          <div>{(Object.keys(FAMILY_LABEL) as Family[]).map((k) => opt(k, FAMILY_LABEL[k], filters.kinds.includes(k), { ...filters, kinds: flip(filters.kinds, k) }))}</div>
          {types.length > 0 && (
            <>
              <span className="fpanel-l" title="More: type .jpg in the box">Type</span>
              <div>{types.map((t) => opt(t.ext, `.${t.ext}`, filters.exts.includes(t.ext), { ...filters, exts: flip(filters.exts, t.ext) }, { count: t.files || undefined }))}</div>
            </>
          )}
          <span className="fpanel-l">Folder</span>
          <div>{STANDARD.map((f) => opt(f, f, filters.folder === f, { ...filters, folder: filters.folder === f ? null : f }))}</div>
          <span className="fpanel-l">Changed</span>
          <div>{DAYS.map((o) => opt(String(o.d), o.label, filters.days === o.d, { ...filters, days: filters.days === o.d ? null : o.d, older: null }))}
            {OLDER.map((o) => opt(`o${o.d}`, o.label, filters.older === o.d, { ...filters, older: filters.older === o.d ? null : o.d, days: null }))}</div>
          <span className="fpanel-l" title="Any other: type <5mb or >500mb in the box">Size</span>
          <div>{opt("under", sizeLabel(null, MB), filters.maxBytes === MB, { ...filters, maxBytes: filters.maxBytes === MB ? null : MB, minBytes: null })}
            {SIZES.map((b) => opt(String(b), sizeLabel(b, null), filters.minBytes === b, { ...filters, minBytes: filters.minBytes === b ? null : b, maxBytes: null }))}</div>
          {dups && !dups.versions && (
            <>
              <span className="fpanel-l">Match</span>
              <div>{(["same", "likely"] as const).map((p) => opt(p, PROOF_LABEL[p], filters.proof === p, { ...filters, proof: filters.proof === p ? null : p }, { title: p === "same" ? "Both read in full and the same" : "Same size, start and end; read in full before anything is erased" }))}</div>
              <span className="fpanel-l">Asked</span>
              <div>{(["new", "asked", "kept"] as const).map((s) => opt(s, STATE_LABEL[s], filters.state === s, { ...filters, state: filters.state === s ? null : s }, { title: { new: "No erase asked for yet", asked: "An erase waits", kept: "You said both stay" }[s] }))}</div>
            </>
          )}
        </div>
      )}
    </div>
  );
}
