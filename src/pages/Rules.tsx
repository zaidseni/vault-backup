import { useCallback, useEffect, useState } from "react";
import { api, errorText, type Recommendation, type Rule, type RuleInput, type Settings as SettingsData } from "../api";
import { dayLabel, formatBytes, formatCount, formatDate, timeAgo } from "../format";
import { locationById, type Store } from "../store";
import { Empty, Help, KindBadge, OnlineDot, PageHead } from "../components/ui";
import { sortBy, Th, useContextMenu, useSort, type MenuItem } from "../components/desk";
import Jobs from "./Jobs";

const STANDARD = ["Music", "Documents", "Pictures", "Movies", "Videos", "Others", "Unprocessed"];

const SUNDAYS: { n: number; label: string; title: string }[] = [
  { n: 1, label: "1st", title: "First Sunday of the month" },
  { n: 2, label: "2nd", title: "Second Sunday" },
  { n: 3, label: "3rd", title: "Third Sunday" },
  { n: 4, label: "4th", title: "Fourth Sunday" },
  { n: 5, label: "5th", title: "Fifth Sunday, in the months that have one" },
];

/** Which Sundays the app reminds you to connect a vault; part of the Rules tab because it defines when the loop runs. */
function BackupDays({ store }: { store: Store }) {
  const [settings, setSettings] = useState<SettingsData | null>(null);
  const [rec, setRec] = useState<Recommendation | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api.getSettings().then(setSettings).catch((e) => store.toast(errorText(e), "error"));
    api.recommendation().then(setRec).catch(() => setRec(null));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const toggle = async (n: number) => {
    if (!settings) return;
    const weeks = settings.recommend_weeks.includes(n) ? settings.recommend_weeks.filter((w) => w !== n) : [...settings.recommend_weeks, n].sort();
    const next = { ...settings, recommend_weeks: weeks };
    setSettings(next);
    setBusy(true);
    try {
      setSettings(await api.setSettings(next));
      api.recommendation().then(setRec).catch(() => {});
    } catch (e) {
      store.toast(errorText(e), "error");
      setSettings(await api.getSettings().catch(() => settings));
    } finally {
      setBusy(false);
    }
  };
  if (!settings) return null;
  const chosen = settings.recommend_weeks;
  return (
    <div className="panel">
      <div className="row-between">
        <div className="row"><h3 style={{ margin: 0 }}>Backup days</h3><Help>On these Sundays the app says which vault to connect, with the device or staging drive that holds its waiting files. If the computer is off that day, the reminder comes the next time the app runs that week. Windows notifications for it are switched in Settings → Backing up.</Help></div>
        <span className="small muted">Sundays of the month</span>
      </div>
      <div className="days" role="group" aria-label="Backup Sundays">
        {SUNDAYS.map((s) => (
          <button key={s.n} type="button" className={`day ${chosen.includes(s.n) ? "on" : ""}`} disabled={busy} title={s.title} aria-pressed={chosen.includes(s.n)} onClick={() => toggle(s.n)}>
            <b>{s.label}</b>
            <span>Sun</span>
          </button>
        ))}
      </div>
      <dl className="kv">
        <dt>Next</dt><dd>{rec?.backup_day ? "today" : rec?.next_backup_day ? dayLabel(rec.next_backup_day) : chosen.length === 0 ? <span className="warn">none chosen</span> : "…"}</dd>
        <dt>Last reminder</dt><dd>{settings.last_recommended ? formatDate(settings.last_recommended) : <span className="muted">never</span>}</dd>
      </dl>
      {chosen.length === 0 && <div className="callout warn">No backup day chosen: no reminders. Home still shows what is waiting.</div>}
    </div>
  );
}

interface Draft {
  id: string | null;
  device_location_id: string;
  folder: string;
  vault_location_id: string;
  excludesText: string;
  auto_run: boolean;
}

/** Backup rules: "folder X of device D goes to vault V", proposed by the app, accepted or edited here. */
export default function Rules({ store }: { store: Store }) {
  const [rules, setRules] = useState<Rule[] | null>(null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [busy, setBusy] = useState(false);
  const [showDismissed, setShowDismissed] = useState(false);
  const [showJobs, setShowJobs] = useState(false);
  const key = `${store.locations.map((l) => `${l.id}:${l.online}:${l.file_count}`).join("|")}/${store.plan?.done ?? 0}`;

  const load = useCallback(async () => {
    try {
      setRules(await api.listRules());
    } catch (e) {
      store.toast(errorText(e), "error");
      setRules([]);
    }
  }, [store]);

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  const act = async (fn: () => Promise<unknown>, after?: string) => {
    setBusy(true);
    try {
      await fn();
      if (after) store.toast(after, "success");
      await load();
      await store.refreshPlan();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  const input = (r: Rule, status: "active" | "proposed" | "dismissed"): RuleInput => ({
    id: r.id,
    device_location_id: r.device_location_id,
    folder: r.folder,
    vault_location_id: r.vault_location_id,
    excludes: r.excludes,
    auto_run: r.auto_run,
    status,
  });
  const accept = (r: Rule) => act(() => api.saveRule(input(r, "active")), `${r.folder} on ${r.device_name} goes to ${r.vault_name ?? "the chosen vault"}.`);
  const dismiss = (r: Rule) => act(() => api.setRuleStatus(r.id, "dismissed"), `${r.folder} on ${r.device_name} is left out of backups.`);
  const restore = (r: Rule) => act(() => api.setRuleStatus(r.id, "proposed"));
  const run = (r: Rule) =>
    act(async () => {
      const res = await api.runRule(r.id);
      store.toast(res.message, res.approved > 0 ? "success" : "info");
    });
  const edit = (r: Rule) => setDraft({ id: r.id, device_location_id: r.device_location_id, folder: r.folder, vault_location_id: r.vault_location_id ?? "", excludesText: r.excludes.join("\n"), auto_run: r.auto_run });
  const newDraft = () => {
    const device = store.locations.find((l) => l.kind === "device");
    const vault = store.locations.find((l) => l.kind === "vault");
    setDraft({ id: null, device_location_id: device?.id ?? "", folder: "Pictures", vault_location_id: vault?.id ?? "", excludesText: "", auto_run: false });
  };
  const saveDraft = () => {
    if (!draft) return;
    const excludes = draft.excludesText.split("\n").map((s) => s.trim()).filter(Boolean);
    void act(
      () => api.saveRule({ id: draft.id, device_location_id: draft.device_location_id, folder: draft.folder, vault_location_id: draft.vault_location_id || null, excludes, auto_run: draft.auto_run, status: "active" }),
      "Rule saved.",
    ).then(() => setDraft(null));
  };

  const devices = store.locations.filter((l) => l.kind === "device");
  const vaults = store.locations.filter((l) => l.kind === "vault");
  const proposed = rules?.filter((r) => r.status === "proposed") ?? [];
  const active = rules?.filter((r) => r.status === "active") ?? [];
  const dismissed = rules?.filter((r) => r.status === "dismissed") ?? [];
  const sorter = useSort("rules", { col: "device", dir: 1 });
  const ctx = useContextMenu();
  const sortedActive = sortBy(active, sorter.sort, { device: (r) => r.device_name, folder: (r) => r.folder, vault: (r) => r.vault_name ?? "", waiting: (r) => r.waiting_files, last: (r) => r.last_copy ?? "" });

  return (
    <div className="page">
      <PageHead title="Backup rules" help={<>A rule says where one folder of one device goes: <i>Pictures on PHONE → Big vault</i>. The app proposes one for every folder it finds on a device: your folder assignment first, then the vault that already holds that folder, then free space. <b>Copy now</b> approves the planner's copies for that folder and applies them, straight to the vault when it is connected, to the staging drive while it is away. Rules only add and update files; nothing is ever erased by a rule.</>}>
        <button className="btn btn-primary" disabled={devices.length === 0 || vaults.length === 0} onClick={() => (draft ? setDraft(null) : newDraft())}>{draft ? "Close" : "+ Rule"}</button>
      </PageHead>

      <div className="rules-grid">
      {ctx.menu}
      <div className="rules-main">
      {draft && (
        <div className="panel">
          <h3 style={{ margin: 0 }}>{draft.id ? "Edit rule" : "New rule"}</h3>
          <div className="form-grid">
            <label>
              <span>Device</span>
              <select value={draft.device_location_id} disabled={!!draft.id} onChange={(e) => setDraft({ ...draft, device_location_id: e.target.value })}>
                {devices.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
              </select>
            </label>
            <label>
              <span>Folder</span>
              <select value={draft.folder} disabled={!!draft.id} onChange={(e) => setDraft({ ...draft, folder: e.target.value })}>
                {STANDARD.map((f) => <option key={f} value={f}>{f}</option>)}
              </select>
            </label>
            <label>
              <span>Vault</span>
              <select value={draft.vault_location_id} onChange={(e) => setDraft({ ...draft, vault_location_id: e.target.value })}>
                <option value="">by folder assignment / free space</option>
                {vaults.map((v) => <option key={v.id} value={v.id}>{v.name}</option>)}
              </select>
            </label>
            <label className="row" style={{ alignItems: "center", gap: 8 }}>
              <input type="checkbox" checked={draft.auto_run} onChange={(e) => setDraft({ ...draft, auto_run: e.target.checked })} />
              <span>Run without asking when both drives are connected</span>
              <Help>Copies and updates only, started right after the device's scan; the result shows as a notice and in the drive's history. Off by default: the app asks each time.</Help>
            </label>
            <label className="span-2">
              <span title="One name or pattern per line">Leave out</span>
              <textarea rows={3} value={draft.excludesText} placeholder={"*.tmp\nScreenshots/"} onChange={(e) => setDraft({ ...draft, excludesText: e.target.value })} />
            </label>
          </div>
          <div className="row-end">
            <button className="btn btn-ghost" onClick={() => setDraft(null)}>Cancel</button>
            <button className="btn btn-primary" disabled={busy || !draft.device_location_id} onClick={saveDraft}>Save</button>
          </div>
        </div>
      )}

      {rules === null ? (
        <div className="muted">Loading…</div>
      ) : devices.length === 0 ? (
        <Empty title="No device registered">Scan a device with a “to Backup” folder first.</Empty>
      ) : (
        <>
          {proposed.length > 0 && (
            <section>
              <div className="section-head"><div className="row"><h2>Proposed</h2><Help>Folders found on your devices without a rule. Accept the proposal, change the vault first, or dismiss the folder to leave it out of backups.</Help></div></div>
              <div className="list">
                {proposed.map((r) => (
                  <div key={r.id} className="card rule-card">
                    <div className="card-head">
                      <RuleTitle r={r} store={store} />
                      <span className="row" style={{ marginLeft: "auto" }}>
                        <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => dismiss(r)}>Dismiss</button>
                        <button className="btn btn-sm" disabled={busy} onClick={() => edit(r)}>Edit</button>
                        <button className="btn btn-sm btn-primary" disabled={busy || !r.vault_location_id} onClick={() => accept(r)}>Accept</button>
                      </span>
                    </div>
                    <div className="small muted">{r.reason}. {waitingText(r)}</div>
                  </div>
                ))}
              </div>
            </section>
          )}

          <section>
            <div className="section-head"><h2>Rules</h2></div>
            {active.length === 0 ? (
              <div className="small muted">No rule accepted yet{proposed.length > 0 ? "; the proposals above are waiting." : "."}</div>
            ) : (
              <table className="table compact">
                <thead>
                  <tr><Th col="device" s={sorter}>Device</Th><Th col="folder" s={sorter}>Folder</Th><Th col="vault" s={sorter}>Vault</Th><Th col="waiting" s={sorter} className="right">Waiting</Th><th>Auto-run</th><Th col="last" s={sorter}>Last copy</Th><th></th></tr>
                </thead>
                <tbody>
                  {sortedActive.map((r) => {
                    const device = locationById(store, r.device_location_id);
                    const vault = r.vault_location_id ? locationById(store, r.vault_location_id) : undefined;
                    const staging = store.locations.find((l) => l.kind === "staging" && l.online);
                    const canRun = !!device?.online && (!!vault?.online || !!staging);
                    const label = vault?.online ? "Copy now" : staging ? "Stage now" : "Copy now";
                    const why = !device?.online ? `Connect ${r.device_name}` : !vault?.online && !staging ? `Connect ${r.vault_name ?? "a vault"} or the staging drive` : vault?.online ? `Copy straight to ${r.vault_name}` : `${r.vault_name ?? "The vault"} is away: put the files on ${staging?.name} for now`;
                    const items: MenuItem[] = [
                      { label, primary: true, disabled: busy || !canRun || r.waiting_files === 0, title: why, onClick: () => run(r) },
                      { label: "Edit", disabled: busy, onClick: () => edit(r) },
                      "-",
                      { label: "Remove", danger: true, disabled: busy, title: "Leave this folder out of backups (the rule can be restored)", onClick: () => dismiss(r) },
                    ];
                    return (
                      <tr key={r.id} className="pick" onContextMenu={(e) => ctx.open(e, items)} onDoubleClick={() => edit(r)}>
                        <td className="nowrap"><OnlineDot online={!!device?.online} /> <span className="name" title={r.device_name}>{r.device_name}</span></td>
                        <td className="strong">{r.folder}</td>
                        <td className="nowrap">{vault ? <><OnlineDot online={vault.online} /> <span className="name" title={vault.name}>{vault.name}</span></> : <span className="muted">by assignment / free space</span>}</td>
                        <td className="right nowrap small" title={`${formatCount(r.files)} files on the device, ${formatBytes(r.bytes)}`}>{r.waiting_files > 0 ? <><b>{formatCount(r.waiting_files)}</b> · {formatBytes(r.waiting_bytes)}</> : <span className="muted">all on a vault</span>}</td>
                        <td className="small muted">{r.auto_run ? "yes" : "asks"}{r.excludes.length > 0 && <span title={r.excludes.join("\n")}> · {r.excludes.length} left out</span>}</td>
                        <td className="small muted nowrap">{r.last_copy ? timeAgo(r.last_copy) : "never"}</td>
                        <td className="nowrap right">
                          <button className="btn btn-sm" disabled={busy || !canRun || r.waiting_files === 0} title={why} onClick={() => run(r)}>{label}</button>{" "}
                          <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => edit(r)}>Edit</button>{" "}
                          <button className="btn btn-sm btn-ghost danger" disabled={busy} title="Leave this folder out of backups (the rule can be restored)" onClick={() => dismiss(r)}>Remove</button>
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            )}
          </section>

          {dismissed.length > 0 && (
            <section>
              <button className="group-head" onClick={() => setShowDismissed((v) => !v)} aria-expanded={showDismissed}>
                <span className={`chev ${showDismissed ? "open" : ""}`}>▶</span>
                <b>{dismissed.length}</b> folder{dismissed.length === 1 ? "" : "s"} left out of backups
              </button>
              {showDismissed && (
                <ul className="plain small">
                  {dismissed.map((r) => (
                    <li key={r.id} className="row-between">
                      <span><b>{r.folder}</b> on {r.device_name} · {formatCount(r.files)} files, {formatBytes(r.bytes)}</span>
                      <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => restore(r)}>Restore</button>
                    </li>
                  ))}
                </ul>
              )}
            </section>
          )}
        </>
      )}

      <section>
        <button className="group-head" onClick={() => setShowJobs((v) => !v)} aria-expanded={showJobs}>
          <span className={`chev ${showJobs ? "open" : ""}`}>▶</span>
          <b title="Copy any folder to any drive, outside the rules">Manual jobs</b> <span className="muted">· {store.jobs.length}</span>
        </button>
        {showJobs && <Jobs store={store} embedded />}
      </section>
      </div>
      <aside className="aside">
        <BackupDays store={store} />
      </aside>
      </div>
    </div>
  );
}

function waitingText(r: Rule): string {
  if (r.files === 0) return "Nothing in this folder right now.";
  if (r.waiting_files === 0) return `${formatCount(r.files)} files, all on a vault already.`;
  return `${formatCount(r.waiting_files)} of ${formatCount(r.files)} files (${formatBytes(r.waiting_bytes)}) are not on a vault yet.`;
}

function RuleTitle({ r, store }: { r: Rule; store: Store }) {
  const device = locationById(store, r.device_location_id);
  const vault = r.vault_location_id ? locationById(store, r.vault_location_id) : undefined;
  return (
    <span className="rule-title">
      <b>{r.folder}</b> <span className="muted">on</span> <OnlineDot online={!!device?.online} /> {r.device_name} {device && <KindBadge kind={device.kind} />}
      <span className="muted"> → </span>
      {vault ? <><OnlineDot online={vault.online} /> <b>{vault.name}</b> <KindBadge kind={vault.kind} /></> : <span className="warn">no vault yet</span>}
    </span>
  );
}
