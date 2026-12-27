import { useEffect, useState } from "react";
import { api, type Recommendation } from "../api";
import { dayLabel, formatBytes, formatCount } from "../format";
import { findOn, type Store } from "../store";
import { FolderTable, KeptOn, list, needsYou, nFiles, useFolders, useFolderSteps, useTwice } from "../components/folders";
import GoneNotice from "../components/GoneNotice";
import News from "../components/News";
import { Empty, PageHead } from "../components/ui";
import { scanWork, workLine } from "../components/Work";

/** Days unplugged before a reminder: an SSD's unpowered retention is rated in months, a hard drive's in years. */
function shelfLimit(media: string | null): number {
  const m = (media ?? "").toUpperCase();
  return m.includes("SSD") || m.includes("NVME") ? 60 : 180;
}

interface Note { key: string; text: string; title?: string; bad?: boolean; label?: string; go?: () => void }

/** Home: the owner's folders, each with its state and next step; what changed in them since last time; where they are kept. */
export default function Dashboard({ store }: { store: Store }) {
  const { locations } = store;
  const [again, setAgain] = useState(0);
  const { tree, failed, key } = useFolders(store, again);
  const twice = useTwice(store);
  const steps = useFolderSteps(store, () => setAgain((n) => n + 1));
  const [only, setOnly] = useState(false);
  const [query, setQuery] = useState("");
  const [rec, setRec] = useState<Recommendation | null>(null);
  useEffect(() => { api.recommendation().then(setRec).catch(() => setRec(null)); }, [key]);
  // Only once the owner has opened that page: it is what sets it up.
  const pcKey = `${store.computers.map((c) => `${c.id}:${c.last_scan ?? ""}`).join(",")}/${store.plan?.done ?? 0}/${store.plan?.approved ?? 0}`;
  const [pc, setPc] = useState<{ files: number; bytes: number } | null>(null);
  useEffect(() => {
    if (store.computers.length === 0) return setPc(null);
    void api.computerView().then((v) => setPc({ files: v.sums.new.files + v.sums.maybe.files, bytes: v.sums.new.bytes + v.sums.maybe.bytes })).catch(() => setPc(null));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [pcKey]);

  const drives = locations.filter((l) => l.kind !== "ignored");
  const open = (id: string) => { store.setFocusDrive(id); store.go("locations"); };
  const scanning = (id: string) => !!store.scans[id] && !store.scans[id].done;
  const running = Object.entries(store.scans).filter(([, s]) => !s.done);
  const copying = [...Object.values(store.runs), ...Object.values(store.applies), ...Object.values(store.fileOps)].filter((p) => !p.done).length;
  const nameOf = (id: string) => (id === "candidates" ? "Likely duplicates" : locations.find((l) => l.id === id)?.name ?? id);

  // --- what is not about a folder, one line each
  const notes: Note[] = [];
  if (copying > 0 || running.length > 0) {
    notes.push({ key: "busy", text: [copying > 0 ? "Copying" : "", ...running.map(([id, s]) => `${nameOf(id)}: ${workLine(scanWork(store, id, s))}`)].filter(Boolean).join("  |  "), label: "Watch", go: () => store.go("activity") });
  }
  for (const l of drives) {
    const h = store.health[l.id];
    if (l.online && h && (h.light === "red" || h.light === "amber")) {
      notes.push({ key: `h-${l.id}`, bad: h.light === "red", text: `${l.name}: ${h.reasons[0] ?? (h.light === "red" ? "at risk" : "warning")}`, go: () => open(l.id) });
    }
    const age = l.last_seen ? (Date.now() - new Date(l.last_seen).getTime()) / 86_400_000 : 0;
    if (!l.online && l.kind !== "device" && age > shelfLimit(l.disk_media)) {
      notes.push({ key: `s-${l.id}`, text: `${l.name} has not been connected for ${Math.round(age)} days.`, title: shelfLimit(l.disk_media) === 60 ? "An unpowered SSD keeps its data for months, not years: plug it in and let it verify" : "Plug it in now and then and let it verify, so its data is read and checked" });
    }
    if (l.twins > 0) {
      notes.push({ key: `t-${l.id}`, text: `${l.name}: ${formatCount(l.twins)} file names differ only in capitals; those files are left alone.`, go: () => open(l.id) });
    }
    if (l.online && l.kind === "vault" && h?.verify_due && !scanning(l.id)) {
      notes.push({ key: `v-${l.id}`, text: `${l.name} is due for a full check.`, title: "Every file read back against its checksum", go: () => open(l.id) });
    }
    if (l.online && l.kind !== "cloud" && !l.last_scan && !scanning(l.id)) {
      notes.push({ key: `n-${l.id}`, text: `${l.name} has never been scanned.`, go: () => open(l.id) });
    }
  }
  // Approved work names a drive only when that drive has to come.
  const ready = store.plan?.targets.filter((t) => t.online && t.ready > 0 && !(store.applies[t.location_id] && !store.applies[t.location_id].done)) ?? [];
  if (ready.length > 0) notes.push({ key: "ready", text: `${nFiles(ready.reduce((s, t) => s + t.ready, 0))} decided and not started.`, label: "Open", go: () => store.go("scheduled") });
  const away = new Set(store.plan?.targets.filter((t) => !t.online && t.approved > 0).map((t) => t.name) ?? []);
  if (rec?.backup_day) rec.targets.filter((t) => !t.online).forEach((t) => away.add(t.name));
  if (away.size > 0) notes.push({ key: "away", text: `${rec?.backup_day ? "Today is a backup day. " : ""}Connect ${list([...away])}: something waits for ${away.size === 1 ? "it" : "them"}.`, title: rec && !rec.backup_day && rec.next_backup_day ? `Next backup day: ${dayLabel(rec.next_backup_day)}` : undefined, go: () => store.go(store.plan?.approved ? "scheduled" : "pending") });
  if (store.plan?.void) notes.push({ key: "void", text: `${nFiles(store.plan.void)} you decided about changed since: nothing was done with ${store.plan.void === 1 ? "it" : "them"}.`, go: () => store.go("scheduled") });
  if (pc && pc.files > 0) {
    notes.push({ key: "computer", text: `${nFiles(pc.files)} (${formatBytes(pc.bytes)}) on this computer ${pc.files === 1 ? "is" : "are"} not on a vault.`, go: () => store.go("computer") });
  }
  const fromClaude = store.suggestions.filter((s) => s.status === "open").length;
  if (fromClaude > 0) notes.push({ key: "claude", text: `Claude suggests ${fromClaude === 1 ? "something" : `${formatCount(fromClaude)} things`}.`, go: () => store.go("pending") });

  const sum = tree?.sum;
  const missing = sum ? sum.new + sum.changed : 0;
  return (
    <div className="page">
      {steps.menu}
      <PageHead
        title="Your files"
        help={
          <>
            <p>Every folder the app knows, whichever drives it is on. The button is the next step for it; right-click or ⋯ has the rest.</p>
            <p>Nothing is copied, replaced or erased without your click.</p>
          </>
        }
      >
        <form onSubmit={(e) => { e.preventDefault(); findOn.set({ tab: "search", query: query.trim() }); store.go("library"); }}>
          <input className="home-find" type="search" value={query} placeholder="Find a file or folder" aria-label="Find a file or folder" onChange={(e) => setQuery(e.target.value)} />
        </form>
      </PageHead>

      {notes.length > 0 && (
        <ul className="home-notes small">
          {notes.map((n) => (
            <li key={n.key} className={n.bad ? "danger" : ""} title={n.title}><span className="ellipsis">{n.text}</span>{n.go && <button className="btn btn-sm btn-ghost" onClick={n.go}>{n.label ?? "Open"}</button>}</li>
          ))}
        </ul>
      )}
      {drives.filter((l) => l.gone && !scanning(l.id)).map((l) => (
        <div key={l.id}><div className="group-head"><b>{l.name}</b></div><GoneNotice store={store} l={l} gone={l.gone!} /></div>
      ))}

      <News store={store} steps={steps} reloadKey={key} />

      <section>
        <div className="section-head">
          <h2>Folders</h2>
          {sum && sum.files > 0 && (
            <span className="row small">
              <span className="ok">{formatCount(sum.safe)} safe</span>
              {missing > 0 && <span className="warn" title={formatBytes(sum.open_bytes)}>{formatCount(missing)} not yet</span>}
              {sum.going > 0 && <span className="muted">{formatCount(sum.going)} on the way</span>}
              {sum.gone > 0 && <span className="danger" title="No other copy is known">{formatCount(sum.gone)} gone</span>}
              <span className="segmented">
                <button className={only ? "" : "active"} onClick={() => setOnly(false)}>All</button>
                <button className={only ? "active" : ""} onClick={() => setOnly(true)}>To do</button>
              </span>
            </span>
          )}
        </div>
        {drives.length === 0 && !store.loading ? (
          <Empty title="No drives yet"><button className="btn btn-primary" onClick={() => store.go("locations")}>Add a drive</button></Empty>
        ) : failed ? (
          <div className="small warn">{failed}</div>
        ) : !tree ? (
          <div className="small muted">Reading…</div>
        ) : tree.rows.length === 0 ? (
          <Empty title="Nothing on record yet">Connect a drive; it is scanned by itself.</Empty>
        ) : (
          <FolderTable store={store} roots={tree.rows} only={only ? needsYou : undefined} reloadKey={key} steps={steps} twice={twice} />
        )}
      </section>

      <KeptOn store={store} />
    </div>
  );
}
