import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api, errorText, type JobProgress, type Location, type ScanProgress } from "../api";
import { formatBytes, formatCount, formatEta } from "../format";
import { locationById, type Store } from "../store";

/* Everything that runs (copies, backups, manual jobs, scans, checksums,
   ejects) in one shape, drawn by one card. The strip at the bottom of the
   window shows it on every page; pages use the one-line `WorkBar`. */

export interface Work {
  /** The key to pause or stop it by. */
  key: string;
  title: string;
  done: boolean;
  ok: boolean;
  /** Nothing moves, and why. */
  still: string | null;
  /** Needs the owner: an answer, or a drive back. */
  needs: boolean;
  /** What it is doing, when that is not plain copying. */
  doing: string;
  /** Percent, or null while the total is not known. */
  part: number | null;
  counts: string;
  file: string;
  /** Percent of a large file it is at. */
  filePart: number | null;
  rate: number;
  left: string;
  paused: boolean;
  pausable: boolean;
  messages: string[];
  /** Cannot be stopped at this point. */
  fixed?: boolean;
  /** Where the owner goes on with it. */
  open?: () => void;
}

const LARGE = 64 * 1024 * 1024;

function pct(done: number, total: number): number | null {
  return total > 0 ? Math.min(100, Math.max(0, (done / total) * 100)) : null;
}

/** The name the owner gave the drive with this letter, or the letter. */
function driveAt(store: Store, path: string): string {
  const letter = path.slice(0, 2).toUpperCase();
  const on = store.locations.filter((l) => l.root_path.slice(0, 2).toUpperCase() === letter && l.root_path.length <= 3);
  return (on.find((l) => l.online) ?? on[0])?.name ?? letter;
}

/** "Alpha" for a folder on it: the deepest registered place that holds it. */
export function placeOf(locations: Location[], path: string): Location | undefined {
  const p = path.toLowerCase();
  return locations
    .filter((l) => l.online && l.root_path && (p === l.root_path.toLowerCase() || p.startsWith(l.root_path.toLowerCase().replace(/\\?$/, "\\"))))
    .sort((a, b) => b.root_path.length - a.root_path.length)[0];
}

type Held = Pick<Work, "still" | "needs" | "paused">;

function held(store: Store, key: string, busy: string | null, gone: string | null, quiet: boolean): Held {
  const op = store.opStates.find((s) => s.key === key);
  if (op?.waiting) return { still: "Waits for your answer", needs: true, paused: false };
  if (op?.paused) return { still: "Paused", needs: false, paused: true };
  if (gone !== null) return { still: `${driveAt(store, gone)} went away. Goes on when it is back`, needs: true, paused: false };
  if (busy !== null) return { still: busy ? `Waits: ${driveAt(store, busy)} is busy` : "Waits: another drive is being read", needs: false, paused: false };
  if (quiet) return { still: "The drive is not answering", needs: true, paused: false };
  return { still: null, needs: false, paused: false };
}

const DOING: Record<string, string> = {
  scanning: "Counting", mirroring: "Clearing up", removing: "Removing the originals",
  saving: "Copying the files out", formatting: "Formatting", back: "Bringing the files back", checking: "Checking",
  looking: "Listing", writing: "Updating the record", planning: "Working out what to copy", comparing: "Looking for duplicates", checksumming: "Checksums", verifying: "Verifying",
};

export function copyWork(store: Store, key: string, title: string, p: JobProgress): Work {
  const h = held(store, key, p.step === "busy" ? p.drive : null, p.step === "gone" ? p.drive : null, p.step === "quiet");
  const total = p.work_total > 0 ? p.work_total : p.bytes_total;
  const over = [
    `${formatCount(p.copied)} copied`,
    p.deleted > 0 && `${formatCount(p.deleted)} erased`,
    p.skipped > 0 && `${formatCount(p.skipped)} skipped`,
    p.conflicts > 0 && `${formatCount(p.conflicts)} newer there`,
    p.failed > 0 && `${formatCount(p.failed)} failed`,
  ].filter(Boolean).join(" · ");
  return {
    key, title, ...h,
    done: p.done,
    ok: p.done && p.status === "done",
    doing: p.step === "checking" ? "Checking the copy" : p.step === "comparing" ? "Comparing both copies" : key.startsWith("format:") && p.phase === "comparing" ? "Looking for copies" : DOING[p.phase] ?? "",
    part: p.phase === "scanning" ? null : pct(p.work_total > 0 ? p.work_done : p.bytes_done, total) ?? pct(p.files_done, p.files_total),
    counts: p.done ? (p.status === "cancelled" ? `Stopped · ${over}` : over)
      : p.files_total === 0 ? ""
      : p.phase === "scanning" ? `${formatCount(p.files_total)} files · ${formatBytes(p.bytes_total)}`
      : `${formatCount(p.files_done)} of ${formatCount(p.files_total)} files · ${formatBytes(p.bytes_done)} of ${formatBytes(p.bytes_total)}`,
    file: p.current,
    filePart: p.current_size >= LARGE ? pct(p.current_done, p.current_size) : null,
    rate: h.still ? 0 : p.rate,
    left: h.still ? "" : formatEta(p.eta_secs),
    pausable: p.phase !== "formatting",
    fixed: p.phase === "formatting",
    messages: store.fileErrors[key] ?? [],
  };
}

export function scanWork(store: Store, id: string, s: ScanProgress): Work {
  const all = id === "candidates";
  const key = all ? "hash-candidates" : `scan:${id}`;
  const h = held(store, key, s.phase === "waiting" ? s.drive : null, null, false);
  const reads = s.hash_total > 0;
  return {
    key, ...h,
    title: all ? "Checking likely duplicates" : `Scan of ${locationById(store, id)?.name ?? "a drive"}`,
    done: s.done,
    ok: s.done && !s.error,
    doing: DOING[s.phase] ?? "",
    // What follows the walk has no count: a full bar would look finished.
    part: s.phase === "writing" || s.phase === "planning" ? null : reads ? pct(s.hash_bytes_done, s.hash_bytes_total) : pct(Math.min(s.files, s.expected_files), s.expected_files),
    counts: reads ? `${formatCount(s.hash_done)} of ${formatCount(s.hash_total)} files · ${formatBytes(s.hash_bytes_done)} of ${formatBytes(s.hash_bytes_total)}` : `${formatCount(s.files)} files · ${formatBytes(s.bytes)}`,
    file: s.phase === "looking" || s.phase === "writing" || s.phase === "planning" ? "" : s.current,
    filePart: null,
    rate: h.still ? 0 : s.rate,
    left: h.still ? "" : formatEta(s.eta_secs),
    pausable: s.phase !== "writing" && s.phase !== "planning",
    messages: s.error ? [s.error] : [],
  };
}

/** All that runs, what moves first; then what waits; then what just ended. */
export function allWork(store: Store): Work[] {
  const name = (id: string) => locationById(store, id)?.name ?? "a drive";
  const formatOf = (key: string) => store.reformats.find((r) => key === `format:${r.id}`);
  const out: Work[] = [
    ...Object.entries(store.fileOps).map(([key, p]) => copyWork(store, key, key.startsWith("format:") ? `Format of ${formatOf(key)?.name ?? "a drive"}` : `${p.done ? (p.moving ? "Moved" : "Copied") : p.moving ? "Moving" : "Copying"}${p.to ? ` to ${placeOf(store.locations, p.to)?.name ?? driveAt(store, p.to)}` : ""}`, p)),
    ...Object.entries(store.applies).map(([id, p]) => copyWork(store, `apply:${id}`, `Changes on ${name(id)}`, p)),
    ...Object.entries(store.runs).map(([id, p]) => copyWork(store, `job:${id}`, store.jobs.find((j) => j.id === id)?.name ?? "Manual job", p)),
    ...Object.entries(store.scans).map(([id, s]) => scanWork(store, id, s)),
  ];
  for (const s of store.opStates) {
    if (out.some((w) => w.key === s.key)) continue;
    const [kind, id = ""] = s.key.split(":");
    const title = kind === "disconnect" ? `Ejecting ${name(id)}` : kind === "scan" ? `Scan of ${name(id)}` : kind === "apply" ? `Changes on ${name(id)}` : kind === "hash-candidates" ? "Checking likely duplicates" : kind === "format" ? `Format of ${formatOf(s.key)?.name ?? "a drive"}` : "Copying";
    const after = s.after.length > 0 ? { still: `Starts after the scan of ${s.after.map(name).join(" and ")}` } : {};
    out.push({ key: s.key, title, ...held(store, s.key, null, null, false), ...after, done: false, ok: false, doing: "", part: null, counts: "", file: "", filePart: null, rate: 0, left: "", pausable: false, messages: [] });
  }
  // A format that is not over, and nothing works on it.
  for (const r of store.reformats) {
    const key = `format:${r.id}`;
    if (out.some((w) => w.key === key)) continue;
    const still = r.state === "ready" ? "Type its name to format it" : r.state === "short" ? `${formatCount(r.left_files)} file${r.left_files === 1 ? "" : "s"} exist only on it` : r.state === "back" && r.keep ? "Its files are on the other drive" : "Not finished";
    out.push({ key, title: `Format of ${r.name}`, still, needs: true, paused: false, done: false, ok: false, doing: "", part: null, counts: "", file: "", filePart: null, rate: 0, left: "", pausable: false, messages: [], open: () => { store.setFocusDrive(r.location_id); store.go("locations"); } });
  }
  const rank = (w: Work) => (w.done ? 3 : w.needs ? 0 : w.still ? 2 : 1);
  return out.map((w, i) => [w, i] as const).sort((a, b) => rank(a[0]) - rank(b[0]) || a[1] - b[1]).map(([w]) => w);
}

const speed = (rate: number) => (rate > 0 ? `${formatBytes(rate)}/s` : "");

/** The state in a few words: why it stands still, or speed and time left. */
export function workLine(w: Work): string {
  if (w.still) return w.still;
  return [w.part !== null && `${Math.floor(w.part)}%`, speed(w.rate), w.left].filter(Boolean).join(" · ") || w.doing || w.counts;
}

function Bar({ w }: { w: Work }) {
  return (
    <div className={`progress ${w.part === null && !w.still && !w.done ? "indeterminate" : ""}`} role="progressbar" aria-label={w.title} aria-valuenow={w.part === null ? undefined : Math.floor(w.part)}>
      <div className={`progress-bar ${w.still ? "still" : ""}`} style={w.part === null ? (w.still ? { width: 0 } : undefined) : { width: `${w.part}%` }} />
    </div>
  );
}

/** One line, for a page that shows the thing being worked on. */
export function WorkBar({ w, compact = false, className = "" }: { w: Work; compact?: boolean; className?: string }) {
  return (
    <div className={`scan-bar ${className}`} title={[w.doing, w.counts, w.file].filter(Boolean).join("\n")}>
      <Bar w={w} />
      <span className={`small nowrap scan-text ${w.still ? "muted" : ""}`}>{compact ? workLine(w) : [workLine(w), w.still ? "" : w.counts].filter(Boolean).join(" · ")}</span>
    </div>
  );
}

// ---------------------------------------------------------- speed, a minute

const speeds = new Map<string, number[]>();
const KEPT = 60;

/** Notes the speed of everything that runs once a second. */
function useSpeeds(works: Work[]) {
  const now = useRef(works);
  now.current = works;
  useEffect(() => {
    const t = window.setInterval(() => {
      const live = now.current.filter((w) => !w.done);
      for (const k of [...speeds.keys()]) if (!live.some((w) => w.key === k)) speeds.delete(k);
      for (const w of live) if (!w.still) speeds.set(w.key, [...(speeds.get(w.key) ?? []), w.rate].slice(-KEPT));
    }, 1000);
    return () => window.clearInterval(t);
  }, []);
}

function Graph({ id }: { id: string }) {
  const v = speeds.get(id) ?? [];
  if (v.length < 3 || !v.some((r) => r > 0)) return <span className="work-graph" />;
  const max = Math.max(...v, 1);
  const pts = v.map((r, i) => `${(((KEPT - v.length + i) / (KEPT - 1)) * 120).toFixed(1)},${(29 - (r / max) * 26).toFixed(1)}`);
  return (
    <svg className="work-graph" width="120" height="30" viewBox="0 0 120 30" role="img" aria-label={`Speed over the last minute, at most ${speed(max)}`}>
      <title>{`Last minute, at most ${speed(max)}`}</title>
      <polyline points={pts.join(" ")} fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinejoin="round" />
    </svg>
  );
}

// ---------------------------------------------------------------- the card

function Buttons({ w, store }: { w: Work; store: Store }) {
  if (w.done) {
    return w.key.startsWith("files:") ? <button className="btn btn-sm btn-ghost" onClick={() => store.dismissFileOp(w.key)}>Dismiss</button> : null;
  }
  if (w.open) return <button className="btn btn-sm" onClick={w.open}>Go on</button>;
  if (w.fixed) return null;
  return (
    <>
      {w.pausable && <button className="btn btn-sm" title={w.paused ? undefined : "Others may use the drives meanwhile"} onClick={() => void store.setPaused(w.key, !w.paused)}>{w.paused ? "Resume" : "Pause"}</button>}
      <button className="btn btn-sm btn-danger" title="What is finished stays; a file on the way is not left half done" onClick={() => void api.cancelOp(w.key).catch((e) => store.toast(errorText(e), "error"))}>Stop</button>
    </>
  );
}

export function WorkCard({ w, store, line = false }: { w: Work; store: Store; line?: boolean }) {
  const messages = w.messages.length > 0 && w.done && (
    <details className="small"><summary>{formatCount(w.messages.length)} message{w.messages.length === 1 ? "" : "s"}</summary><ul className="role-history muted">{w.messages.slice(0, 50).map((m, i) => <li key={i}>{m}</li>)}</ul></details>
  );
  if (line || w.done) {
    return (
      <div className="work work-line">
        <span className="work-title ellipsis">{w.done && <span className={w.ok ? "ok" : "warn"} aria-label={w.ok ? "Done" : "Not everything was done"}>{w.ok ? "✓ " : "! "}</span>}{w.title}</span>
        {!w.done && w.part !== null && <Bar w={w} />}
        <span className={`small grow ellipsis ${w.needs ? "warn" : "muted"}`} title={w.counts}>{w.done ? w.counts : workLine(w)}</span>
        {messages}
        <span className="work-buttons"><Buttons w={w} store={store} /></span>
      </div>
    );
  }
  return (
    <div className="work">
      <div className="work-top">
        <div className="work-what">
          <div className="work-title ellipsis">{w.title}{w.doing && !w.still && <span className="small muted"> · {w.doing}</span>}</div>
          <div className="small muted ellipsis" title={w.file}>{w.file || " "}{w.filePart !== null && ` · ${Math.floor(w.filePart)}%`}</div>
        </div>
        {w.still ? (
          <span className={`work-still ${w.needs ? "warn" : "muted"}`}>{w.still}</span>
        ) : (
          <>
            <Graph id={w.key} />
            <div className="work-speed"><b>{speed(w.rate)}</b><span className="small muted">{w.left || " "}</span></div>
          </>
        )}
        <span className="work-buttons"><Buttons w={w} store={store} /></span>
      </div>
      <Bar w={w} />
      <div className="small muted row-between"><span>{w.counts}</span>{w.part !== null && <span>{Math.floor(w.part)}%</span>}</div>
    </div>
  );
}

/** The whole list, for History → Running now. */
export function WorkList({ store }: { store: Store }) {
  const works = allWork(store);
  if (works.length === 0) return <div className="small muted">Nothing is running.</div>;
  return <div className="work-list">{works.map((w) => <WorkCard key={w.key} w={w} store={store} />)}</div>;
}

const MANY = 3;

/** At the bottom of the window, on every page and under the copy window. */
export function Strip({ store, hidden }: { store: Store; hidden: boolean }) {
  const works = allWork(store);
  useSpeeds(works);
  const [small, setSmall] = useState(() => localStorage.getItem("vb-strip") === "small");
  const [all, setAll] = useState(false);
  const ref = useRef<HTMLElement>(null);
  const shown = works.length > 0 && !hidden;
  // Sheets end where the strip begins.
  useLayoutEffect(() => {
    const root = document.documentElement.style;
    const el = ref.current;
    if (!shown || !el) {
      root.setProperty("--strip", "0px");
      return;
    }
    const size = new ResizeObserver(() => root.setProperty("--strip", `${el.offsetHeight}px`));
    size.observe(el);
    return () => { size.disconnect(); root.setProperty("--strip", "0px"); };
  }, [shown]);
  if (!shown) return null;
  const toggle = () => setSmall((s) => { localStorage.setItem("vb-strip", s ? "open" : "small"); return !s; });
  const list = small ? works.slice(0, 1) : all ? works : works.slice(0, MANY);
  const more = works.length - list.length;
  return (
    <footer className={`strip ${small ? "small-strip" : ""}`} ref={ref} aria-label="Running now">
      <button className="strip-fold" title={small ? "Show more" : "Show less"} aria-expanded={!small} onClick={toggle}>{small ? "▴" : "▾"}</button>
      <div className="strip-list">{list.map((w, i) => <WorkCard key={w.key} w={w} store={store} line={small || i > 0} />)}</div>
      {!small && (more > 0 || all) && works.length > MANY && <button className="link-btn small" onClick={() => setAll((a) => !a)}>{all ? "Fewer" : `${more} more`}</button>}
      {small && more > 0 && <span className="small muted nowrap">+{more}</span>}
    </footer>
  );
}
