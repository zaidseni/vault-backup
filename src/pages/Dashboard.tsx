import { useEffect, useState } from "react";
import { api, errorText, type FolderProtection, type Rule } from "../api";
import { formatBytes, formatCount, timeAgo } from "../format";
import type { Store } from "../store";
import { DriveName, Empty, Help, PageHead, Progress, ScanBar } from "../components/ui";
import RecommendationPanel from "../components/Recommendation";

const STALE_DAYS = 30;

export default function Dashboard({ store }: { store: Store }) {
  const { locations } = store;
  const drives = locations.filter((l) => l.kind !== "ignored");
  const [prot, setProt] = useState<FolderProtection[] | null>(null);
  const protKey = `${store.plan?.done ?? 0}/${locations.map((l) => `${l.id}:${l.file_count}`).join(",")}`;
  useEffect(() => {
    api.protection().then(setProt).catch((e) => { store.toast(errorText(e), "error"); setProt([]); });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [protKey]);

  const toDecide = store.plan?.pending ?? 0;
  const approved = store.plan?.approved ?? 0;
  const [proposedRules, setProposedRules] = useState<Rule[]>([]);
  useEffect(() => {
    if (!locations.some((l) => l.kind === "device")) { setProposedRules([]); return; }
    api.listRules().then((rs) => setProposedRules(rs.filter((r) => r.status === "proposed"))).catch(() => setProposedRules([]));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [protKey]);

  return (
    <div className="page">
      <PageHead
        title="Is my data safe?"
        help={
          <>
            <p><b>Protection</b> shows, per standard folder, how much of what the app knows is on a vault, how much also has a second copy in the cloud folder, and how much still only sits on a device or the staging drive.</p>
            <p><b>Next</b> is what to do: connect the drives of the next backup day, decide the changes waiting for you.</p>
            <p><b>Drives</b> is one line per registered drive with its health light; click one for the details. <b>Attention</b> lists what needs a look.</p>
          </>
        }
      />

      <section>
        <div className="section-head">
          <h2>Protection</h2>
          <div className="legend">
            <span><i className="prot-safer" />on a vault and in the cloud</span>
            <span><i className="prot-safe" />on a vault</span>
            <span><i className="prot-open" />only on a device or the staging drive</span>
          </div>
        </div>
        {prot === null ? (
          <div className="small muted">Counting…</div>
        ) : prot.every((p) => p.files === 0) ? (
          <Empty title="Nothing on record yet">Register your vault drives and scan them; the bars fill in from the catalog.</Empty>
        ) : (
          <div className="panel prot">
            {prot.filter((p) => p.files > 0).map((p) => <ProtectionRow key={p.folder} p={p} store={store} />)}
            {prot.filter((p) => p.files > 0).length > 1 && <ProtectionRow p={totals(prot)} store={store} total />}
          </div>
        )}
      </section>

      <div className="two-col">
        <section>
          <div className="section-head"><h2>Next</h2></div>
          <RecommendationPanel store={store} />
          {(toDecide > 0 || approved > 0) && (
            <div className="panel row-between" style={{ marginTop: 10 }}>
              <div>
                <b>{formatCount(toDecide)} change{toDecide === 1 ? "" : "s"} to decide</b>
                {approved > 0 && <span className="muted"> · {formatCount(approved)} approved, waiting for a drive</span>}
              </div>
              <button className="btn btn-sm btn-primary" onClick={() => store.go("pending")}>Review</button>
            </div>
          )}
          {proposedRules.length > 0 && (
            <div className="panel row-between" style={{ marginTop: 10 }}>
              <div>
                <b>{formatCount(proposedRules.length)} folder{proposedRules.length === 1 ? "" : "s"} need{proposedRules.length === 1 ? "s" : ""} a backup rule</b>
                <span className="muted"> · {proposedRules.slice(0, 3).map((r) => `${r.folder} on ${r.device_name}`).join(", ")}{proposedRules.length > 3 ? ", …" : ""}</span>
              </div>
              <button className="btn btn-sm" onClick={() => store.go("rules")}>Decide</button>
            </div>
          )}
        </section>

        <section>
          <div className="section-head">
            <h2>Drives</h2>
            <button className="btn btn-ghost btn-sm" onClick={() => store.go("locations")}>Manage</button>
          </div>
          {drives.length === 0 ? (
            <Empty title="No drives registered">Add them under <b>Drives & vaults</b>.</Empty>
          ) : (
            <table className="table compact strip">
              <tbody>
                {drives.map((l) => {
                  const used = (l.total_bytes ?? 0) - (l.free_bytes ?? 0);
                  return (
                    <tr key={l.id} className="drive-row" onClick={() => { store.setFocusDrive(l.id); store.go("locations"); }}>
                      <td><DriveName l={l} health={store.health[l.id]} where={false} /></td>
                      <td className="nowrap">
                        {l.total_bytes ? <span title={`${formatBytes(used)} used of ${formatBytes(l.total_bytes)}`}><Progress value={used} total={l.total_bytes} className="mini-bar" /> <span className="small muted">{formatBytes(l.free_bytes)} free</span></span> : <span className="small muted">{l.online ? "" : `seen ${timeAgo(l.last_seen)}`}</span>}
                      </td>
                      <td className="small muted right" title="Last scan">{store.scans[l.id] && !store.scans[l.id].done ? <ScanBar live={store.scans[l.id]} compact className="right" /> : timeAgo(l.last_scan)}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </section>
      </div>

      <Attention store={store} />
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
      <span className="folder">{p.folder}</span>
      <div className="prot-bar" onClick={() => { store.setFocusPath(p.folder === "All" || p.folder === "Other" ? "" : p.folder); store.go("library"); }} title={`${formatCount(p.second_copy)} with a second copy · ${formatCount(safeOnly)} on a vault only · ${formatCount(p.unprotected)} not yet on a vault`}>
        <span className="prot-safer" style={{ width: `${pct(p.second_copy)}%` }} title={`${formatCount(p.second_copy)} files, ${formatBytes(p.second_copy_bytes)}: on a vault and in the cloud`} />
        <span className="prot-safe" style={{ width: `${pct(safeOnly)}%` }} title={`${formatCount(safeOnly)} files, ${formatBytes(p.on_vault_bytes - p.second_copy_bytes)}: on a vault`} />
        <span className="prot-open" style={{ width: `${pct(p.unprotected)}%` }} title={`${formatCount(p.unprotected)} files, ${formatBytes(p.unprotected_bytes)}: only on a device or the staging drive`} />
      </div>
      <span className="small nowrap right">
        <b className={p.unprotected ? "warn" : ""}>{protectedPct}%</b> <span className="muted">of {formatCount(p.files)} · {formatBytes(p.bytes)}</span>
      </span>
    </div>
  );
}

function Attention({ store }: { store: Store }) {
  const items: { key: string; text: string; go?: () => void }[] = [];
  const now = Date.now();
  for (const l of store.locations) {
    if (l.kind === "ignored") continue;
    const h = store.health[l.id];
    if (l.online && h && (h.light === "red" || h.light === "amber")) {
      items.push({ key: `h-${l.id}`, text: `${l.name}: ${h.reasons[0] ?? (h.light === "red" ? "at risk" : "warning")}`, go: () => { store.setFocusDrive(l.id); store.go("locations"); } });
    }
    if (!l.online && l.last_seen && (now - new Date(l.last_seen).getTime()) / 86_400_000 > STALE_DAYS && l.kind !== "device") {
      items.push({ key: `s-${l.id}`, text: `${l.name} has not been connected for ${Math.round((now - new Date(l.last_seen).getTime()) / 86_400_000)} days; its record is getting stale.` });
    }
    if (l.online && l.kind !== "cloud" && !l.last_scan && !(store.scans[l.id] && !store.scans[l.id].done)) {
      items.push({ key: `n-${l.id}`, text: `${l.name} has never been scanned.`, go: () => { store.setFocusDrive(l.id); store.go("locations"); } });
    }
  }
  const failed = store.plan?.targets.filter((t) => t.online && (t.pending > 0)).length ?? 0;
  if (failed > 0 && (store.plan?.pending ?? 0) > 0) {
    items.push({ key: "plan", text: `${formatCount(store.plan!.pending)} changes wait for your decision on connected drives.`, go: () => store.go("pending") });
  }
  return (
    <section>
      <div className="section-head">
        <div className="row"><h2>Attention</h2><Help>Health warnings, drives whose record is getting stale, drives never scanned, and decisions waiting while their drives are connected.</Help></div>
      </div>
      {items.length === 0 ? (
        <div className="small muted">Nothing needs a look.</div>
      ) : (
        <ul className="attention small">
          {items.map((i) => (
            <li key={i.key}>
              {i.text}{i.go && <> <button className="btn btn-sm btn-ghost" onClick={i.go}>Open</button></>}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
