import { useEffect, useState, type ReactNode } from "react";
import { api, type Board, type Family, type Recommendation, type Routine } from "../api";
import { dayLabel, formatBytes, formatCount, timeAgo } from "../format";
import { askDisconnect, canEject, locationById, NEW_DRIVE, PC, type Store } from "../store";
import { FAMILY_LABEL, NO_FILTERS } from "../components/FindBar";
import { openWith } from "./Duplicates";
import { list, nFiles, told, useFolders, useFolderSteps, useTwice } from "../components/folders";
import Icon, { kindIcon, type IconName } from "../components/icons";
import { useNews } from "../components/News";
import { Maker, ShareBar, Top } from "../components/parts";
import { allWork, WorkCard } from "../components/Work";

/** Days unplugged before a reminder: an SSD's unpowered retention is rated in months, a hard drive's in years. */
function shelfLimit(media: string | null): number {
  const m = (media ?? "").toUpperCase();
  return m.includes("SSD") || m.includes("NVME") ? 60 : 180;
}

interface Item {
  key: string;
  icon: IconName;
  color: "gone" | "not" | "accent" | "wait" | "safe";
  title: string;
  sub: ReactNode;
  label: string;
  run: () => void;
  other?: { label: string; run: () => void };
}

const LATER = "vb-home-later";

/** Home: how much is safe, the one thing to do next, and what there is. */
export default function Home({ store }: { store: Store }) {
  const { locations, plan } = store;
  const [again, setAgain] = useState(0);
  const { tree, failed, key } = useFolders(store, again);
  const steps = useFolderSteps(store, () => setAgain((n) => n + 1));
  const twice = useTwice(store)("");
  const news = useNews(store, key);
  const [board, setBoard] = useState<Board | null>(null);
  const [rec, setRec] = useState<Recommendation | null>(null);
  const [cards, setCards] = useState<Routine[]>([]);
  const [pc, setPc] = useState<{ files: number; bytes: number } | null>(null);
  const [later, setLater] = useState<string[]>(() => { try { const v = JSON.parse(sessionStorage.getItem(LATER) ?? "[]"); return Array.isArray(v) ? v : []; } catch { return []; } });
  const [whole, setWhole] = useState(false);
  /** Taken from the row below to be looked at now. */
  const [front, setFront] = useState<string | null>(null);
  /** Backed up from here: said when it is through. */
  const [after, setAfter] = useState<string | null>(null);
  useEffect(() => {
    let old = false;
    const take = <T,>(set: (v: T) => void) => (v: T) => { if (!old) set(v); };
    api.board().then(take(setBoard)).catch(() => {});
    api.recommendation().then(take(setRec)).catch(() => {});
    api.listRoutines().then(take((r: Routine[]) => setCards(r.filter((x) => x.status === "suggested")))).catch(() => {});
    return () => { old = true; };
  }, [key]);
  // Only once the owner has opened that page: it is what sets it up.
  const pcKey = `${store.computers.map((c) => `${c.id}:${c.last_scan ?? ""}`).join(",")}/${plan?.done ?? 0}/${plan?.approved ?? 0}`;
  useEffect(() => {
    if (store.computers.length === 0) return setPc(null);
    let old = false;
    api.computerView().then((v) => { if (!old) setPc({ files: v.sums.new.files + v.sums.maybe.files, bytes: v.sums.new.bytes + v.sums.maybe.bytes }); }).catch(() => { if (!old) setPc(null); });
    return () => { old = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pcKey]);

  const drives = locations.filter((l) => l.kind !== "ignored");
  const sum = tree?.sum;
  const place = (id: string) => store.show({ filter: "all", place: id, path: null, query: "" });
  const see = (filter: Parameters<Store["show"]>[0]["filter"]) => store.show({ filter, place: null, path: null, query: "" });
  const scanning = (id: string) => !!store.scans[id] && !store.scans[id].done;

  // --- what there is to do, the most pressing first
  const items: Item[] = [];
  for (const l of drives) {
    const h = store.health[l.id];
    if (l.online && h?.light === "red") items.push({ key: `h-${l.id}`, icon: "warn", color: "gone", title: `${l.name} is not well`, sub: h.reasons[0] ?? "The drive reports trouble", label: "Look at it", run: () => store.details(l.id) });
  }
  for (const l of drives) if (l.gone && !scanning(l.id)) items.push({ key: `g-${l.id}`, icon: "warn", color: "gone", title: `${nFiles(l.gone.files)} missing on ${l.name}`, sub: "The record was kept. Say if you removed them", label: "Look at it", run: () => place(l.id) });
  if (sum && sum.gone > 0) items.push({ key: "gone", icon: "warn", color: "gone", title: `${nFiles(sum.gone)} gone, with no other copy`, sub: "Not on any drive the app knows", label: "See them", run: () => see("gone") });
  if (sum && sum.damaged > 0) items.push({ key: "damaged", icon: "warn", color: "gone", title: `${nFiles(sum.damaged)} damaged`, sub: "Changed on the drive without being saved", label: "See them", run: () => see("not") });
  // What the last scans found, drive by drive.
  let listed = 0;
  for (const l of drives) {
    const mine = news.filter((r) => r.location_id === l.id && (r.what === "new" || r.what === "changed"));
    const ready = mine.reduce((n, r) => n + r.ready, 0);
    if (ready === 0) continue;
    listed += ready;
    const to = [...new Set(mine.flatMap((r) => r.places))].filter((n) => n !== l.name);
    items.push({
      key: `n-${l.id}`, icon: kindIcon(l.kind), color: "not", title: `${nFiles(ready)} on ${l.name} ${ready === 1 ? "is" : "are"} new`,
      sub: `${formatBytes(mine.reduce((n, r) => n + r.bytes, 0))}${to.length > 0 ? `, for ${list(to)}` : ""}`, label: "Back up",
      run: () => void steps.step(async () => { const d = await api.folderBackUp("", l.id, "all"); setAfter(l.id); return told(d, "Backing up"); }),
      other: { label: "Look first", run: () => place(l.id) },
    });
  }
  const rest = (sum?.ready ?? 0) - listed;
  if (rest > 0 && listed === 0) items.push({ key: "rest", icon: "up", color: "not", title: `${nFiles(rest)} ${rest === 1 ? "is" : "are"} not backed up`, sub: `On no vault yet, or changed since`, label: "Back up", run: () => void steps.step(async () => told(await api.folderBackUp(""), "Backing up")), other: { label: "Look first", run: () => see("not") } });
  else if (rest > 0) items.push({ key: "rest", icon: "up", color: "not", title: `${nFiles(rest)} more not backed up`, sub: "From before the last scan", label: "See them", run: () => see("not") });
  const stuck = sum ? sum.new + sum.changed + sum.older - sum.ready : 0;
  if (sum && stuck > 0) {
    if (!drives.some((l) => l.kind === "vault")) items.push({ key: "novault", icon: "vault", color: "not", title: "No vault yet", sub: `${nFiles(stuck)} wait for a drive to keep them`, label: "Add a drive", run: () => place(NEW_DRIVE) });
    else items.push({ key: "stuck", icon: "plan", color: "not", title: `${nFiles(stuck)} need a decision`, sub: sum.older > 0 ? "A vault has another version, or no card sends them anywhere" : "No card sends them to a vault", label: "See them", run: () => store.planPage("changes"), other: { label: "In Files", run: () => see("not") } });
  }
  const applying = (id: string) => !!store.applies[id] && !store.applies[id].done;
  const ready = plan?.targets.filter((t) => t.online && t.ready > 0 && !applying(t.location_id)) ?? [];
  if (ready.length > 0) items.push({ key: "ready", icon: "ok", color: "accent", title: `${formatCount(ready.reduce((n, t) => n + t.ready, 0))} decided, not started`, sub: `For ${list(ready.map((t) => t.name))}`, label: "See them", run: () => see("wait") });
  if (plan?.void) items.push({ key: "void", icon: "warn", color: "not", title: `${nFiles(plan.void)} changed since you decided`, sub: "Nothing was done with them", label: "See them", run: () => see("wait") });
  for (const l of drives) {
    const h = store.health[l.id];
    if (!l.online || scanning(l.id)) continue;
    if (h?.light === "amber") items.push({ key: `a-${l.id}`, icon: "warn", color: "not", title: `${l.name} needs a look`, sub: h.reasons[0] ?? "", label: "Look at it", run: () => store.details(l.id) });
    if (l.kind === "vault" && h?.verify_due) items.push({ key: `v-${l.id}`, icon: "shield", color: "accent", title: `Check ${l.name} for damage`, sub: h.last_verify ? `Last time ${timeAgo(h.last_verify)}. Reads every file, slow` : "Never done. Reads every file, slow", label: "Check it", run: () => void steps.step(async () => { await api.startScan(l.id, true, true); return `Checking ${l.name}.`; }), other: { label: "Details", run: () => store.details(l.id) } });
    if (l.kind !== "cloud" && !l.last_scan) items.push({ key: `s-${l.id}`, icon: kindIcon(l.kind), color: "accent", title: `${l.name} was never scanned`, sub: "The app does not know what is on it", label: "Scan it", run: () => void steps.step(async () => { await api.startScan(l.id, false, false); return `Scanning ${l.name}.`; }), other: { label: "Details", run: () => store.details(l.id) } });
  }
  const away = new Map<string, number>();
  for (const t of plan?.targets ?? []) if (!t.online && t.approved + t.scheduled > 0) away.set(t.name, t.approved + t.scheduled);
  if (rec?.backup_day) for (const t of rec.targets) if (!t.online && !away.has(t.name)) away.set(t.name, 0);
  if (away.size > 0) {
    const n = [...away.values()].reduce((a, b) => a + b, 0);
    items.push({ key: "away", icon: "plug", color: "wait", title: `Plug in ${list([...away.keys()])}`, sub: `${rec?.backup_day ? "Backup day today. " : ""}${n > 0 ? `${nFiles(n)} wait for ${away.size === 1 ? "it" : "them"}` : ""}`, label: "See what waits", run: () => see("wait") });
  }
  if (pc && pc.files > 0) items.push({ key: "pc", icon: "pc", color: "not", title: `${nFiles(pc.files)} on this computer`, sub: `${formatBytes(pc.bytes)}, not on a vault`, label: "Choose", run: () => place(PC) });
  const ideas = store.suggestions.filter((s) => s.status === "open");
  if (ideas.length > 0) items.push({ key: "ideas", icon: "idea", color: "accent", title: ideas.length === 1 ? ideas[0].title : `${ideas.length} suggestions`, sub: <Makers by={ideas.map((s) => s.maker)} />, label: "See", run: () => see("ideas") });
  if (cards.length > 0) items.push({ key: "cards", icon: "plan", color: "accent", title: cards.length === 1 ? "A card for your plan" : `${cards.length} cards for your plan`, sub: <Makers by={cards.map((c) => (c.maker === "claude" ? "claude" : "app"))} />, label: "See", run: () => store.planPage("map") });
  if (twice.files > 0) items.push({ key: "twice", icon: "two", color: "accent", title: `Free ${formatBytes(twice.bytes)}`, sub: `${nFiles(twice.files)} are there twice`, label: "Look at them", run: () => { openWith({}, twice.scope); see("twice"); } });
  for (const l of drives) {
    if (l.twins > 0) items.push({ key: `t-${l.id}`, icon: "two", color: "not", title: `${formatCount(l.twins)} names differ only in capitals`, sub: `On ${l.name}. Those files are left alone`, label: "Look at it", run: () => store.details(l.id) });
    const age = l.last_seen ? (Date.now() - new Date(l.last_seen).getTime()) / 86_400_000 : 0;
    if (!l.online && l.kind !== "device" && age > shelfLimit(l.disk_media)) items.push({ key: `d-${l.id}`, icon: "plug", color: "not", title: `${l.name} was away ${Math.round(age)} days`, sub: "Plug it in now and then, so it can be checked", label: "See it", run: () => place(l.id) });
  }

  const ordered = [...items.filter((i) => !later.includes(i.key)), ...later.map((k) => items.find((i) => i.key === k)).filter((i): i is Item => !!i)];
  const put = (l: string[]) => { sessionStorage.setItem(LATER, JSON.stringify(l)); setLater(l); };
  const works = allWork(store).filter((w) => !w.done);
  const done = after ? locationById(store, after) : undefined;
  const through = !!done && works.length === 0 && news.length > 0 && !news.some((r) => r.location_id === done.id && (r.what === "new" || r.what === "changed") && (r.open > 0 || r.going > 0));
  const first = ordered.find((i) => i.key === front) ?? ordered[0];
  const queue = works.length > 0 || through ? ordered : ordered.filter((i) => i !== first);

  const all = sum ? sum.files - sum.here : 0;
  const open = sum ? sum.new + sum.changed + sum.older + sum.going + sum.gone + sum.damaged : 0;
  // Never a full circle while something is open.
  const safe = all > 0 ? (open === 0 ? 100 : Math.min(99.9, Math.floor((1000 * sum!.safe) / all) / 10)) : null;

  return (
    <>
      <Top title="Home" store={store}>{rec?.next_backup_day && !rec.backup_day && <span className="v-dim">Next backup day: {dayLabel(rec.next_backup_day)}</span>}</Top>
      <div className="v-body">
        <div className="v-card v-hero">
          <div className="v-ring"><Ring safe={sum?.safe ?? 0} wait={sum?.going ?? 0} not={open - (sum?.going ?? 0)} /><div><b>{safe === null ? "–" : `${safe}%`}</b><span className="v-dim">{safe === null ? "" : "safe"}</span></div></div>
          <div className="v-next">
            {works.length > 0 ? <div className="v-stack">{works.slice(0, 2).map((w) => <WorkCard key={w.key} w={w} store={store} />)}{works.length > 2 && <button className="link-btn small" onClick={() => store.go("activity")}>{works.length - 2} more</button>}</div>
              : through ? (
                <>
                  <h2>{done.name} is backed up</h2><p>Every new file on it is on a vault.</p>
                  <div className="row">{canEject(done) && <button className="v-btn go big" onClick={() => { setAfter(null); void askDisconnect(store, done); }}>Eject {done.name}</button>}<button className="v-quiet" onClick={() => setAfter(null)}>Next</button></div>
                </>
              ) : first ? (
                <>
                  <h2>{first.title}</h2><p>{first.sub}</p>
                  <div className="row"><button className="v-btn go big" disabled={steps.busy} onClick={first.run}>{first.label}</button>{first.other && <button className="v-btn big" onClick={first.other.run}>{first.other.label}</button>}{ordered.length > 1 && <button className="v-quiet" onClick={() => { setFront(null); put([...later.filter((k) => k !== first.key), first.key]); }}>Later</button>}</div>
                </>
              ) : drives.length === 0 && !store.loading ? (
                <><h2>Add your first drive</h2><p>A vault keeps the copies. A device is what you back up.</p><div className="row"><button className="v-btn go big" onClick={() => place(NEW_DRIVE)}>Add a drive</button></div></>
              ) : failed ? <><h2>The record could not be read</h2><p>{failed}</p></>
              : !sum || !board ? <p>Reading…</p>
              : open > 0 ? <><h2>Nothing for you to do now</h2><p>{nFiles(open)} are on their way.</p></>
              : all === 0 ? <><h2>Nothing on record yet</h2><p>Connect a drive. It is scanned by itself.</p></>
              : <><h2>Everything is safe</h2><p>{nFiles(all)} are on a vault.</p></>}
          </div>
        </div>

        <div className="v-queue">
          {queue.slice(0, whole || queue.length <= 6 ? undefined : 5).map((i) => (
            <button key={i.key} className="v-card v-q" title={i.title} onClick={() => (works.length > 0 ? (i.other ?? i).run() : (setAfter(null), setFront(i.key)))}>
              <span className="v-sign" style={{ background: `var(--${i.color})` }}><Icon n={i.icon} /></span>
              <span><b>{i.title}</b><small>{i.sub}</small></span>
            </button>
          ))}
          {!whole && queue.length > 6 && (
            <button className="v-card v-q" onClick={() => setWhole(true)}>
              <span className="v-sign" style={{ background: "var(--bg-3)", color: "var(--text)" }}><Icon n="more" /></span>
              <span><b>{queue.length - 5} more</b></span>
            </button>
          )}
        </div>

        {board && board.kinds.length > 0 && (
          <div className="v-two">
            <Have board={board} store={store} />
            <Weeks board={board} open={() => store.go("sessions")} />
          </div>
        )}
      </div>
    </>
  );
}

function Makers({ by }: { by: ("app" | "claude")[] }) {
  return <span className="row" style={{ gap: 5 }}>{[...new Set(by)].map((m) => <Maker key={m} by={m} />)}</span>;
}

function Ring({ safe, wait, not }: { safe: number; wait: number; not: number }) {
  const total = Math.max(1, safe + wait + not);
  // A sliver that is not safe still shows.
  const least = (n: number) => (n > 0 ? Math.max(1.5, (100 * n) / total) : 0);
  const w = least(wait), n = least(not), s = safe > 0 ? Math.max(0, 100 - w - n) : 0;
  const arc = (from: number, len: number, color: string) => len > 0 && <circle key={color} cx="50" cy="50" r="43" fill="none" stroke={`var(--${color})`} strokeWidth="9" pathLength="100" strokeDasharray={`${Math.max(0.6, len - (len < 100 ? 0.9 : 0))} 100`} strokeDashoffset={-from} />;
  return (
    <svg viewBox="0 0 100 100" role="img" aria-label={`${formatCount(safe)} safe, ${formatCount(wait)} on the way, ${formatCount(not)} not safe`} data-tip={`${formatCount(safe)} safe\n${formatCount(wait)} on the way\n${formatCount(not)} not safe`}>
      <circle cx="50" cy="50" r="43" fill="none" stroke="var(--line)" strokeWidth="9" />
      {arc(0, s, "safe")}{arc(s, w, "wait")}{arc(s + w, n, "not")}
    </svg>
  );
}

function Have({ board, store }: { board: Board; store: Store }) {
  const size = (k: Board["kinds"][number]) => k.safe.bytes + k.waiting.bytes + k.open.bytes + k.here.bytes;
  const kinds = board.kinds.filter((k) => size(k) > 0).sort((a, b) => size(b) - size(a));
  const most = Math.max(1, ...kinds.map(size));
  const here = kinds.some((k) => k.here.bytes > 0);
  const show = (k: Family) => store.show({ filter: "all", place: null, path: null, query: "", filters: { ...NO_FILTERS, kinds: [k], noPc: true } });
  return (
    <div className="v-card v-box">
      <h3>What you have <span>{formatBytes(kinds.reduce((n, k) => n + size(k), 0))}</span></h3>
      {kinds.map((k) => {
        const tip = [["safe", k.safe], ["waiting", k.waiting], ["not yet", k.open], ["only here, your choice", k.here]].filter(([, p]) => (p as { bytes: number }).bytes > 0).map(([w, p]) => `${formatBytes((p as { bytes: number }).bytes)} ${w}`).join("\n");
        return (
          <button key={k.key} className="v-kind" data-tip={tip} onClick={() => show(k.key)}>
            <span>{FAMILY_LABEL[k.key]}</span>
            <div style={{ width: `${Math.max(6, (100 * size(k)) / most)}%` }}><ShareBar height={14} parts={[{ n: k.safe.bytes, color: "safe", label: "" }, { n: k.waiting.bytes, color: "wait", label: "" }, { n: k.open.bytes, color: "not", label: "" }, { n: k.here.bytes, color: "line", label: "" }]} /></div>
            <span>{formatBytes(size(k))}</span>
          </button>
        );
      })}
      <div className="v-key"><span><i style={{ background: "var(--safe)" }} />Safe</span><span><i style={{ background: "var(--wait)" }} />Waiting</span><span><i style={{ background: "var(--not)" }} />Not yet</span>{here && <span title="Left out of backup by you"><i style={{ background: "var(--line)" }} />Left out</span>}</div>
    </div>
  );
}

function Weeks({ board, open }: { board: Board; open: () => void }) {
  const most = Math.max(1, ...board.weeks.map((w) => w.bytes));
  const total = board.weeks.reduce((n, w) => n + w.bytes, 0);
  const day = (iso: string) => new Date(`${iso.slice(0, 10)}T00:00`).toLocaleDateString(undefined, { day: "numeric", month: "short" });
  return (
    <div className="v-card v-box">
      <h3>Backed up each week <span>{formatBytes(total)}</span></h3>
      <div className="v-cols">
        {board.weeks.map((w) => (
          <button key={w.from} aria-label={`Week of ${day(w.from)}: ${formatBytes(w.bytes)}`} data-tip={`Week of ${day(w.from)}\n${w.files > 0 ? `${formatBytes(w.bytes)}, ${nFiles(w.files)}` : "Nothing"}`} onClick={open}><i style={{ height: w.bytes > 0 ? `${Math.max(3, (100 * w.bytes) / most)}%` : "2px", background: w.bytes > 0 ? undefined : "var(--line)" }} /></button>
        ))}
      </div>
      {board.weeks.length > 0 && <div className="v-axis"><span>{day(board.weeks[0].from)}</span><span>This week</span></div>}
    </div>
  );
}
