import { useEffect, useState } from "react";
import { api, errorText, type FolderProtection, type Recommendation, type Routine, type Session } from "../api";
import { dayLabel, formatBytes, formatCount, formatDate, timeAgo } from "../format";
import { askDisconnect, canEject, type Store } from "../store";
import { Empty, HealthLight, PageHead, whereNow } from "../components/ui";
import { scanWork, workLine } from "../components/Work";

/** Days unplugged before a reminder: an SSD's unpowered retention is rated in months, a hard drive's in years. */
function shelfLimit(media: string | null): number {
  const m = (media ?? "").toUpperCase();
  return m.includes("SSD") || m.includes("NVME") ? 60 : 180;
}

/** The five words Home can say; the order is the priority when several apply. */
type State = "attention" | "busy" | "decide" | "connect" | "safe";

interface Headline {
  state: State;
  word: string;
  text: string;
  action?: { label: string; go: () => void };
}

interface Note {
  key: string;
  text: string;
  go?: () => void;
}

function list(names: string[]): string {
  if (names.length <= 1) return names.join("");
  return `${names.slice(0, -1).join(", ")} and ${names[names.length - 1]}`;
}

/** Home: one headline state with the next step, the protection bars, the drives. */
export default function Dashboard({ store }: { store: Store }) {
  const { locations } = store;
  const drives = locations.filter((l) => l.kind !== "ignored");
  const [prot, setProt] = useState<FolderProtection[] | null>(null);
  const [rec, setRec] = useState<Recommendation | null>(null);
  const [last, setLast] = useState<Session | null | undefined>(undefined);
  const [suggested, setSuggested] = useState<Routine[]>([]);
  const key = `${store.plan?.done ?? 0}/${store.plan?.pending ?? 0}/${store.plan?.approved ?? 0}/${locations.map((l) => `${l.id}:${l.online ? 1 : 0}:${l.file_count}:${l.twins}`).join(",")}`;
  useEffect(() => {
    api.protection().then(setProt).catch((e) => { store.toast(errorText(e), "error"); setProt([]); });
    api.recommendation().then(setRec).catch(() => setRec(null));
    api.listSessions(1).then((s) => setLast(s[0] ?? null)).catch(() => setLast(null));
    if (locations.some((l) => l.kind === "device")) {
      api.listRoutines().then((rs) => setSuggested(rs.filter((r) => r.status === "suggested"))).catch(() => setSuggested([]));
    } else {
      setSuggested([]);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  // --- what is true right now
  const flagged = drives.filter((l) => l.online && store.health[l.id] && (store.health[l.id].light === "red" || store.health[l.id].light === "amber"));
  const scanning = Object.entries(store.scans).filter(([, s]) => !s.done);
  const copying = [...Object.values(store.runs), ...Object.values(store.applies), ...Object.values(store.fileOps)].filter((p) => !p.done);
  const onlineTargets = store.plan?.targets.filter((t) => t.online && t.pending > 0) ?? [];
  const waitingTargets = rec?.targets.filter((t) => !t.online) ?? [];
  const approvedOffline = store.plan?.targets.filter((t) => !t.online && t.approved > 0) ?? [];

  let head: Headline;
  if (flagged.length > 0) {
    const l = flagged[0];
    const h = store.health[l.id];
    head = {
      state: "attention",
      word: "Attention",
      text: `${l.name}: ${h.reasons[0] ?? (h.light === "red" ? "at risk" : "warning")}`,
      action: { label: "Open the drive", go: () => { store.setFocusDrive(l.id); store.go("locations"); } },
    };
  } else if (copying.length > 0 || scanning.length > 0) {
    const nameOf = (id: string) => (id === "candidates" ? "likely duplicates" : locations.find((l) => l.id === id)?.name ?? id);
    const names = scanning.map(([id]) => nameOf(id));
    head = {
      state: "busy",
      word: copying.length > 0 ? "Backing up" : "Scanning",
      text: copying.length > 0
        ? `${copying.length === 1 ? "A copy is" : `${copying.length} copies are`} running${scanning.length ? `, and ${list(names)} ${scanning.length === 1 ? "is" : "are"} being scanned` : ""}. The computer stays awake until it is done.`
        : scanning.map(([id, s]) => `${nameOf(id)}: ${workLine(scanWork(store, id, s))}`).join("  |  "),
      action: { label: "Watch", go: () => store.go("activity") },
    };
  } else if (onlineTargets.length > 0) {
    const n = onlineTargets.reduce((s, t) => s + t.pending, 0);
    head = {
      state: "decide",
      word: "Decide",
      text: `${formatCount(n)} change${n === 1 ? "" : "s"} wait${n === 1 ? "s" : ""} for your decision on ${list(onlineTargets.map((t) => t.name))}. Nothing is written until you approve.`,
      action: { label: "Review the changes", go: () => { store.setFocusVault(onlineTargets[0].location_id); store.go("pending"); } },
    };
  } else if (waitingTargets.length > 0 || approvedOffline.length > 0) {
    const names = list([...new Set([...waitingTargets.map((t) => t.name), ...approvedOffline.map((t) => t.name)])]);
    const when = rec?.backup_day ? "Today is a backup day." : rec?.next_backup_day ? `Next backup day: ${dayLabel(rec.next_backup_day)}.` : "";
    head = {
      state: "connect",
      word: "Connect",
      text: `${when} Connect ${names} to bring ${waitingTargets.length + approvedOffline.length === 1 ? "it" : "them"} up to date.`.trim(),
      action: { label: "What is waiting", go: () => store.go("pending") },
    };
  } else {
    const total = prot ? totals(prot) : null;
    const open = total?.unprotected ?? 0;
    head = {
      state: "safe",
      word: "Safe",
      text: drives.length === 0
        ? "Register your vault drives and scan them; the app takes it from there."
        : open > 0
          ? `${formatCount(open)} file${open === 1 ? "" : "s"} still only on a device or the staging drive; the rest is on a vault.${last ? ` Last backup ${timeAgo(last.finished_at ?? last.started_at)}.` : ""}`
          : `Everything on record is on a vault.${last ? ` Last backup ${timeAgo(last.finished_at ?? last.started_at)} on ${last.location_name}.` : ""}`,
      action: drives.length === 0 ? { label: "Add a drive", go: () => store.go("locations") } : { label: "Find a file", go: () => { store.setFocusPath(""); store.go("library"); } },
    };
  }

  // --- the smaller things, under the headline
  const notes: Note[] = [];
  const now = Date.now();
  for (const l of flagged.slice(head.state === "attention" ? 1 : 0)) {
    notes.push({ key: `h-${l.id}`, text: `${l.name}: ${store.health[l.id].reasons[0] ?? "warning"}`, go: () => { store.setFocusDrive(l.id); store.go("locations"); } });
  }
  for (const l of drives) {
    const age = l.last_seen ? (now - new Date(l.last_seen).getTime()) / 86_400_000 : 0;
    if (!l.online && l.kind !== "device" && age > shelfLimit(l.disk_media)) {
      notes.push({ key: `s-${l.id}`, text: `${l.name} has not been connected for ${Math.round(age)} days. ${shelfLimit(l.disk_media) === 60 ? "An unpowered SSD keeps its data for months, not years: plug it in and let it verify." : "Plug it in now and then and let it verify, so its data is read and checked."}` });
    }
    if (l.gone && !(store.scans[l.id] && !store.scans[l.id].done)) {
      notes.push({ key: `g-${l.id}`, text: `${l.name}: ${formatCount(l.gone.files)} files on record are not on the drive any more. Was that you?`, go: () => { store.setFocusDrive(l.id); store.go("locations"); } });
    }
    if (l.twins > 0) {
      notes.push({ key: `t-${l.id}`, text: `${l.name}: ${formatCount(l.twins)} file names differ only in capitals; those files are left alone.`, go: () => { store.setFocusDrive(l.id); store.go("locations"); } });
    }
    if (l.online && l.kind === "vault" && store.health[l.id]?.verify_due && !(store.scans[l.id] && !store.scans[l.id].done)) {
      notes.push({ key: `v-${l.id}`, text: `${l.name} is due for a full verification: every file read back against its checksum.`, go: () => { store.setFocusDrive(l.id); store.go("locations"); } });
    }
    if (l.online && l.kind !== "cloud" && !l.last_scan && !(store.scans[l.id] && !store.scans[l.id].done)) {
      notes.push({ key: `n-${l.id}`, text: `${l.name} has never been scanned.`, go: () => { store.setFocusDrive(l.id); store.go("locations"); } });
    }
  }
  const fromClaude = store.suggestions.filter((s) => s.status === "open").length;
  if (fromClaude > 0) {
    notes.push({ key: "claude", text: `Claude suggests ${fromClaude === 1 ? "something" : `${formatCount(fromClaude)} things`}.`, go: () => store.go("pending") });
  }
  if (suggested.length > 0) {
    notes.push({ key: "routines", text: `${formatCount(suggested.length)} folder${suggested.length === 1 ? "" : "s"} wait${suggested.length === 1 ? "s" : ""} for a routine: ${suggested.slice(0, 3).map((r) => `${r.scope.folder} on ${r.scope_name}`).join(", ")}${suggested.length > 3 ? ", …" : ""}`, go: () => store.go("routines") });
  }
  if (head.state !== "decide" && onlineTargets.length > 0) {
    notes.push({ key: "decide", text: `${formatCount(onlineTargets.reduce((s, t) => s + t.pending, 0))} changes wait for your decision.`, go: () => store.go("pending") });
  }
  if (head.state !== "connect" && rec && !rec.backup_day && rec.next_backup_day && (waitingTargets.length > 0 || approvedOffline.length > 0)) {
    notes.push({ key: "day", text: `Next backup day: ${dayLabel(rec.next_backup_day)}.` });
  }

  return (
    <div className="page">
      <PageHead
        title="Is my data safe?"
        help={
          <>
            <p>The headline is one of five words: <b>Safe</b>, <b>Backing up</b>, <b>Decide</b>, <b>Connect</b>, <b>Attention</b>. The sentence under it says why and the button does the next step.</p>
            <p><b>Protection</b> shows, per standard folder, how much of what the app knows is on a vault, how much also has a second copy in the cloud folder, and how much still only sits on a device or the staging drive.</p>
            <p><b>Drives</b> is one chip per registered drive with its health light; click one for the details.</p>
          </>
        }
      />

      <section className={`headline state-${head.state}`}>
        <div className="headline-main">
          <div className="headline-word">{head.word}</div>
          <div className="headline-text">{head.text}</div>
        </div>
        {head.action && <button className="btn btn-primary" onClick={head.action.go}>{head.action.label}</button>}
      </section>
      {notes.length > 0 && (
        <ul className="also small">
          {notes.map((n) => (
            <li key={n.key}>{n.text}{n.go && <> <button className="btn btn-sm btn-ghost" onClick={n.go}>Open</button></>}</li>
          ))}
        </ul>
      )}

      <div className="home-grid">
      <section>
        <div className="section-head">
          <h2>Protection</h2>
          <div className="legend">
            <span title="On a vault and in the cloud folder"><i className="prot-safer" />vault + cloud</span>
            <span title="On a vault"><i className="prot-safe" />vault</span>
            <span title="Only on a device or the staging drive"><i className="prot-open" />not yet</span>
          </div>
        </div>
        {prot === null ? (
          <div className="small muted">Counting…</div>
        ) : prot.every((p) => p.files === 0) ? (
          <Empty title="Nothing on record yet">Register and scan a vault under <b>Drives</b>.</Empty>
        ) : (
          <div className="panel prot">
            {prot.filter((p) => p.files > 0).map((p) => <ProtectionRow key={p.folder} p={p} store={store} />)}
            {prot.filter((p) => p.files > 0).length > 1 && <ProtectionRow p={totals(prot)} store={store} total />}
          </div>
        )}
      </section>

      <section>
        <div className="section-head">
          <h2>Drives</h2>
          <button className="btn btn-ghost btn-sm" onClick={() => store.go("locations")}>Manage</button>
        </div>
        {drives.length === 0 ? (
          <Empty title="No drives registered">Add them under <b>Drives</b>.</Empty>
        ) : (
          <div className="drive-list">
            {drives.map((l) => (
              <div key={l.id} className="home-drive">
              <button className={`drive-line ${l.online ? "" : "off"}`} title={l.online ? `${whereNow(l)} · ${formatBytes((l.total_bytes ?? 0) - (l.free_bytes ?? 0))} used of ${formatBytes(l.total_bytes)}` : `Last seen ${formatDate(l.last_seen)}`} onClick={() => { store.setFocusDrive(l.id); store.go("locations"); }}>
                <HealthLight health={store.health[l.id]} online={l.online} />
                <span className="drive-line-main">
                  <b className="ellipsis">{l.name}</b>
                  <span className="small muted ellipsis">{l.online ? whereNow(l) : `seen ${timeAgo(l.last_seen)}`}{store.health[l.id]?.reasons?.[0] ? ` · ${store.health[l.id].reasons[0]}` : ""}</span>
                </span>
                <span className="small muted nowrap">{l.total_bytes ? `${formatBytes(l.free_bytes)} free` : l.online ? "connected" : ""}</span>
              </button>
              {canEject(l) && <button className="btn btn-sm btn-ghost" disabled={store.opStates.some((o) => o.key === `disconnect:${l.id}`)} title={`Make ${l.name} safe to unplug`} onClick={() => void askDisconnect(store, l)}>Eject</button>}
              </div>
            ))}
          </div>
        )}
      </section>
      </div>
    </div>
  );
}

function totals(rows: FolderProtection[]): FolderProtection {
  const t: FolderProtection = { folder: "All", files: 0, bytes: 0, on_vault: 0, on_vault_bytes: 0, second_copy: 0, second_copy_bytes: 0, unprotected: 0, unprotected_bytes: 0 };
  for (const r of rows) {
    t.files += r.files; t.bytes += r.bytes;
    t.on_vault += r.on_vault; t.on_vault_bytes += r.on_vault_bytes;
    t.second_copy += r.second_copy; t.second_copy_bytes += r.second_copy_bytes;
    t.unprotected += r.unprotected; t.unprotected_bytes += r.unprotected_bytes;
  }
  return t;
}

function ProtectionRow({ p, store, total = false }: { p: FolderProtection; store: Store; total?: boolean }) {
  const pct = (n: number) => (p.files ? (100 * n) / p.files : 0);
  const safeOnly = p.on_vault - p.second_copy;
  const protectedPct = Math.round(pct(p.on_vault));
  return (
    <div className={`prot-row ${total ? "strong" : ""}`} style={total ? { borderTop: "1px solid var(--line)", paddingTop: 10 } : undefined}>
      <span className="folder ellipsis">{p.folder}</span>
      <b className={`prot-pct right ${p.unprotected ? "warn" : ""}`}>{protectedPct}%</b>
      <div className="prot-bar" onClick={() => { store.setFocusPath(p.folder === "All" || p.folder === "Other" ? "" : p.folder); store.go("library"); }} title={`${formatCount(p.second_copy)} with a second copy · ${formatCount(safeOnly)} on a vault only · ${formatCount(p.unprotected)} not yet on a vault`}>
        <span className="prot-safer" style={{ width: `${pct(p.second_copy)}%` }} title={`${formatCount(p.second_copy)} files, ${formatBytes(p.second_copy_bytes)}: on a vault and in the cloud`} />
        <span className="prot-safe" style={{ width: `${pct(safeOnly)}%` }} title={`${formatCount(safeOnly)} files, ${formatBytes(p.on_vault_bytes - p.second_copy_bytes)}: on a vault`} />
        <span className="prot-open" style={{ width: `${pct(p.unprotected)}%` }} title={`${formatCount(p.unprotected)} files, ${formatBytes(p.unprotected_bytes)}: only on a device or the staging drive`} />
      </div>
      <span className="small muted nowrap right">{formatCount(p.files)} · {formatBytes(p.bytes)}</span>
    </div>
  );
}
