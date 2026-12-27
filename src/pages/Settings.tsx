import { useEffect, useState } from "react";
import { confirm, open } from "@tauri-apps/plugin-dialog";
import { api, errorText, CONFLICT_POLICIES, type CatalogInfo, type ConflictPolicy, type MaintenanceKind, type Settings as SettingsData } from "../api";
import { formatBytes, formatCount } from "../format";
import type { Store } from "../store";
import { applyAppearance, SCALES, THEMES } from "../theme";
import ClaudePanel from "../components/ClaudePanel";
import { Help, Progress } from "../components/ui";
import { checkForUpdate, currentVersion, installUpdate, useUpdateState } from "../updates";

export default function Settings({ store }: { store: Store }) {
  const [settings, setSettings] = useState<SettingsData | null>(null);
  const [info, setInfo] = useState<CatalogInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [health, setHealth] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const update = useUpdateState();
  const [version, setVersion] = useState("");
  useEffect(() => { void currentVersion().then(setVersion); }, []);

  const loadInfo = () => api.catalogInfo().then(setInfo).catch(() => setInfo(null));

  useEffect(() => {
    // Once on mount: `store` is a new object every render of the app, so
    // depending on it would refetch (and overwrite a save) on every event.
    api.getSettings().then(setSettings).catch((e) => store.toast(errorText(e), "error"));
    void loadInfo();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const save = async (next: SettingsData) => {
    setSettings(next);
    applyAppearance(next.theme, next.ui_scale);
    setBusy(true);
    try {
      const saved = await api.setSettings(next);
      setSettings(saved);
      applyAppearance(saved.theme, saved.ui_scale);
    } catch (e) {
      store.toast(errorText(e), "error");
      const back = await api.getSettings().catch(() => next);
      setSettings(back);
      applyAppearance(back.theme, back.ui_scale);
    } finally {
      setBusy(false);
    }
  };

  const checkCatalog = async () => {
    setBusy(true);
    try {
      await api.catalogHealth();
      setHealth("The catalog passed its integrity check.");
    } catch (e) {
      setHealth(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  const run = async (kind: MaintenanceKind, question?: string) => {
    if (question) {
      const ok = await confirm(question, { title: "Settings", kind: "warning", okLabel: "Go ahead", cancelLabel: "Cancel" });
      if (!ok) return;
    }
    setBusy(true);
    try {
      const msg = await api.maintain(kind);
      setNote(msg);
      store.toast(msg, "success");
      await loadInfo();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  const backup = async () => {
    const dir = await open({ directory: true, multiple: false, title: "Where to save a copy of the catalog" });
    if (!dir || Array.isArray(dir)) return;
    setBusy(true);
    try {
      const path = await api.backupCatalog(dir);
      setNote(`Catalog copy saved: ${path}`);
      store.toast("Catalog copy saved", "success");
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  const resetSettings = async () => {
    const ok = await confirm("Put every setting back to its default? Your drives, catalog, approvals and jobs are not touched.", { title: "Reset settings", kind: "warning", okLabel: "Reset settings", cancelLabel: "Keep" });
    if (!ok) return;
    setBusy(true);
    try {
      const s = await api.resetSettings();
      setSettings(s);
      applyAppearance(s.theme, s.ui_scale);
      store.toast("Settings are back to their defaults", "success");
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  const resetCatalog = async () => {
    const ok = await confirm(
      "Start the catalog over? The current one is moved aside (not deleted) and the app forgets every file record, approval, folder assignment and retired-vault record. Drives are re-registered from their marker files and rescanned when connected. No file on any drive is touched.",
      { title: "Reset catalog", kind: "warning", okLabel: "Reset catalog", cancelLabel: "Keep" },
    );
    if (!ok) return;
    setBusy(true);
    try {
      const stamp = await api.resetCatalog();
      setNote(`The old catalog was kept next to the new one as vault-backup.sqlite.corrupt-${stamp}.`);
      store.toast("Catalog reset. Connect your drives to rebuild it.", "success");
      // The settings were in it: a later save must not bring the old ones back.
      const s = await api.getSettings();
      setSettings(s);
      applyAppearance(s.theme, s.ui_scale);
      await loadInfo();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  if (!settings) return <div className="page"><p className="muted">Loading…</p></div>;

  return (
    <div className="page">
      <header className="page-head">
        <div className="row"><h1>Settings</h1><Help>Grouped by job: how copies are made, how drives are treated, how the app itself runs, and the upkeep of its own records. Changes are saved as you make them.</Help></div>
      </header>

      <div className="settings-cols">
      <div className="panel">
        <div className="row"><h3 style={{ margin: 0 }}>Backing up</h3><Help>How copies are made. Backup days and rules are under <b>Plan</b>, All rules. Copies go through Windows' own copy routine; small files run several at a time, large files one at a time and without filling the system cache. Every copy is size-checked and flushed to the disk before the old file is moved to the trash.</Help></div>
        <label className="field check" title="Reads both sides again after the copy; catches bad cables and failing drives">
          <input type="checkbox" disabled={busy} checked={settings.verify_copies} onChange={(e) => save({ ...settings, verify_copies: e.target.checked })} />
          <span>Verify every copy with a checksum</span>
        </label>
        <div className="form-grid">
          <label className="field">
            <span>Small files copied at the same time</span>
            <select value={settings.copy_parallel} disabled={busy} onChange={(e) => save({ ...settings, copy_parallel: Number(e.target.value) })}>
              {[1, 2, 3, 4, 6, 8, 12, 16].map((n) => <option key={n} value={n}>{n}{n === 1 ? " (one at a time)" : ""}</option>)}
            </select>
          </label>
          <label className="field">
            <span>Bypass the system cache for files over</span>
            <select value={settings.unbuffered_over_mb} disabled={busy} onChange={(e) => save({ ...settings, unbuffered_over_mb: Number(e.target.value) })}>
              {[64, 256, 512, 1024, 4096, 1048576].map((n) => <option key={n} value={n}>{n >= 1048576 ? "never" : n >= 1024 ? `${n / 1024} GB` : `${n} MB`}</option>)}
            </select>
          </label>
          <label className="field span-2">
            <span>When a manual copy finds the file already there</span>
            <select value={settings.default_conflict} disabled={busy} onChange={(e) => save({ ...settings, default_conflict: e.target.value as ConflictPolicy })}>
              {CONFLICT_POLICIES.map((p) => <option key={p.value} value={p.value}>{p.label}</option>)}
            </select>
            <span title="Back up always shows you a conflict instead">{CONFLICT_POLICIES.find((p) => p.value === settings.default_conflict)?.help}</span>
          </label>
        </div>
        <label className="field check" title="The days are chosen under Plan, All rules">
          <input type="checkbox" disabled={busy} checked={settings.notifications} onChange={(e) => save({ ...settings, notifications: e.target.checked })} />
          <span>Windows notifications on backup days</span>
        </label>
        <label className="field check" title="While a backup, scan or job runs; the screen may still turn off">
          <input type="checkbox" disabled={busy} checked={settings.keep_awake} onChange={(e) => save({ ...settings, keep_awake: e.target.checked })} />
          <span>Keep the computer awake while something runs</span>
        </label>
      </div>
      <div className="panel">
        <div className="row"><h3 style={{ margin: 0 }}>Drives</h3><Help>Health lights, SMART and the disk tools are on each drive: pick it under <b>Places</b>, then Details and tools.</Help></div>
        <div className="form-grid">
          <label className="field" title="Checked each time a drive is connected. Batches the planner made by erasing duplicates are never purged automatically: they may hold the last copy.">
            <span>Changes can be undone for</span>
            <select value={settings.trash_keep_days} disabled={busy} onChange={(e) => save({ ...settings, trash_keep_days: Number(e.target.value) })}>
              <option value={0}>ever (trash emptied only by hand)</option>
              {[7, 14, 30, 60, 90, 180, 365].map((n) => <option key={n} value={n}>{n} days</option>)}
            </select>
          </label>
          <label className="field" title="Reads every file back and compares it with its checksum: the one test that catches silent corruption, and it exercises every sector. Overdue shows amber on the vault; the verify runs the next time it is connected.">
            <span>Verify each vault every</span>
            <select value={settings.verify_months} disabled={busy} onChange={(e) => save({ ...settings, verify_months: Number(e.target.value) })}>
              <option value={0}>never (only by hand)</option>
              {[3, 6, 12].map((n) => <option key={n} value={n}>{n} months</option>)}
            </select>
          </label>
        </div>
        <label className="field check" title="Drives are then not scanned when connected or when their files change; scan by hand from Drives">
          <input type="checkbox" disabled={busy} checked={settings.pause_auto_scans} onChange={(e) => save({ ...settings, pause_auto_scans: e.target.checked })} />
          <span>Pause automatic scans</span>
        </label>
      </div>
      <div className="panel">
        <h3 style={{ margin: 0 }}>App</h3>
        <div className="form-grid">
          <label className="field">
            <span>Theme</span>
            <div className="seg" role="radiogroup" aria-label="Theme">
              {THEMES.map((t) => (
                <button key={t.value} type="button" role="radio" aria-checked={settings.theme === t.value} className={settings.theme === t.value ? "on" : ""} disabled={busy} onClick={() => save({ ...settings, theme: t.value })}>{t.label}</button>
              ))}
            </div>
            <span>{THEMES.find((t) => t.value === settings.theme)?.help || " "}</span>
          </label>
          <label className="field">
            <span>Text size</span>
            <select value={settings.ui_scale} disabled={busy} onChange={(e) => save({ ...settings, ui_scale: Number(e.target.value) })}>
              {SCALES.map((n) => <option key={n} value={n}>{n}%{n === 100 ? " (default)" : ""}</option>)}
            </select>
          </label>
        </div>
        <label className="field check" title="In the tray, without opening the window. The app only watches for drives and scans them while it runs; nothing is copied or erased without your approval.">
          <input type="checkbox" disabled={busy} checked={settings.start_with_windows} onChange={(e) => save({ ...settings, start_with_windows: e.target.checked })} />
          <span>Start with Windows</span>
        </label>
        <label className="field check" title="Use Quit in the tray menu to stop it">
          <input type="checkbox" disabled={busy} checked={settings.close_to_tray} onChange={(e) => save({ ...settings, close_to_tray: e.target.checked })} />
          <span>Closing the window keeps the app in the tray</span>
        </label>
      </div>
      <ClaudePanel store={store} settings={settings} busy={busy} save={save} />
      <div className="panel">
        <div className="row"><h3 style={{ margin: 0 }}>Updates</h3><Help>New versions come from the project's releases on GitHub, signed with the app's own key; a download that does not match the key is refused. The app looks once a day and when you ask. Nothing is installed until you choose to.</Help></div>
        <div className="maint-row">
          <div>
            <div>{version ? `Version ${version}` : "Version"}{update.phase === "available" && <> · <b>{update.version} is ready</b></>}</div>
            <div className="small muted">{updateLine(update)}</div>
          </div>
          <div className="row">
            {update.phase === "available"
              ? <button className="btn btn-sm btn-primary" onClick={() => void installUpdate()}>Install and restart</button>
              : <button className="btn btn-sm" disabled={update.phase === "checking" || update.phase === "downloading" || update.phase === "installing"} onClick={() => void checkForUpdate()}>{update.phase === "checking" ? "Checking…" : "Check now"}</button>}
          </div>
        </div>
        {update.phase === "downloading" && <Progress value={update.downloaded} total={update.total ?? Math.max(update.downloaded, 1)} />}
        {update.phase === "available" && update.notes && <div className="callout small" style={{ whiteSpace: "pre-wrap" }}>{update.notes}</div>}
      </div>
      <div className="panel">
        <div className="row"><h3 style={{ margin: 0 }}>Data</h3><Help>The catalog is the app's record of every file on every drive, plus your approvals, folder assignments and retired-vault records. Nothing in this group touches a file on your drives.</Help></div>
        {info && (
          <dl className="kv">
            <dt>Data folder</dt><dd>{info.data_dir} <button className="btn btn-sm btn-ghost" onClick={() => api.openDataFolder().catch((e) => store.toast(errorText(e), "error"))}>Open</button></dd>
            <dt>Catalog</dt><dd>{formatBytes(info.catalog_bytes)} · {formatCount(info.files)} file records on {formatCount(info.locations)} location{info.locations === 1 ? "" : "s"}</dd>
            <dt>Changes</dt><dd>{formatCount(info.actions_pending)} proposed · {formatCount(info.actions_approved)} approved · {formatCount(info.actions_done)} finished</dd>
            <dt>History</dt><dd>{formatCount(info.scans)} scans · {formatCount(info.sessions)} sessions · {formatCount(info.runs)} job runs</dd>
          </dl>
        )}
        <div className="row">
          <button className="btn" disabled={busy} onClick={checkCatalog}>Check integrity</button>
          <button className="btn" disabled={busy} title="Keep a copy on a vault now and then: if this computer is lost, it brings back the approvals, assignments and retired-vault records that are not on the drives themselves" onClick={backup}>Save a copy…</button>
          {health && <span className="small muted">{health}</span>}
        </div>

        <div className="maint-row">
          <div>
            <div>Rebuild the plan</div>
            <div className="small muted" title="Drops every proposed (not yet approved) change and works them out again from the catalog">When the changes under Plan look stale.</div>
          </div>
          <button className="btn btn-sm" disabled={busy} onClick={() => run("plan")}>Rebuild plan</button>
        </div>
        <div className="maint-row">
          <div>
            <div>Clear finished history</div>
            <div className="small muted" title="Removes finished and failed changes, scan entries older than the latest per drive, and sessions and job runs older than 90 days">Finished changes, old scans, runs over 90 days.</div>
          </div>
          <button className="btn btn-sm" disabled={busy} onClick={() => run("history", "Clear the finished history? Pending and approved changes, and the latest scan of every drive, are kept.")}>Clear history</button>
        </div>
        <div className="maint-row">
          <div>
            <div>Clear temp files</div>
            <div className="small muted" title="Job files left behind by the administrator helper">{info ? `${formatCount(info.worker_temp_files)} file${info.worker_temp_files === 1 ? "" : "s"} · ${formatBytes(info.worker_temp_bytes)}` : "…"}</div>
          </div>
          <button className="btn btn-sm" disabled={busy || (info?.worker_temp_files ?? 0) === 0} onClick={() => run("worker_temp")}>Clear temp files</button>
        </div>
        <div className="maint-row">
          <div>
            <div>Compact the catalog</div>
            <div className="small muted" title="Reclaims space after history has been cleared or drives removed; runs only while nothing else is working">After clearing history or removing drives.</div>
          </div>
          <button className="btn btn-sm" disabled={busy} onClick={() => run("compact")}>Compact</button>
        </div>
        {(info?.quarantined_catalogs ?? 0) > 0 && (
          <div className="maint-row">
            <div>
              <div>Remove old damaged catalogs</div>
              <div className="small muted" title="Moved aside after a failed integrity check; still in the data folder">{formatCount(info!.quarantined_catalogs)} in the data folder.</div>
            </div>
            <button className="btn btn-sm" disabled={busy} onClick={() => run("quarantined", "Delete the old damaged catalog files for good? They cannot be opened by the app any more.")}>Remove</button>
          </div>
        )}
        {note && <div className="callout small">{note}</div>}
      </div>
      <div className="panel">
        <h3 style={{ margin: 0 }}>Reset</h3>
        <div className="maint-row">
          <div>
            <div>Reset settings to defaults</div>
            <div className="small muted">Drives, catalog, approvals and jobs stay.</div>
          </div>
          <button className="btn btn-sm" disabled={busy} onClick={resetSettings}>Reset settings</button>
        </div>
        <div className="maint-row">
          <div>
            <div>Start the catalog over</div>
            <div className="small muted" title="The current catalog is moved aside. Drives come back from their marker files when connected and are rescanned. Approvals, folder assignments and retired-vault records are lost unless you saved a copy. No file on any drive is touched.">Starts empty; approvals and assignments are lost unless saved.</div>
          </div>
          <button className="btn btn-sm btn-danger" disabled={busy} onClick={resetCatalog}>Reset catalog</button>
        </div>
      </div>
      </div>
    </div>
  );
}

/** One line under the version: where the check stands. */
function updateLine(u: ReturnType<typeof useUpdateState>): string {
  const when = (iso: string | null) => (iso ? `Checked ${new Date(iso).toLocaleString(undefined, { hour: "2-digit", minute: "2-digit", day: "numeric", month: "short" })}` : "Not checked yet");
  switch (u.phase) {
    case "idle": return when(u.checked);
    case "checking": return "Asking GitHub…";
    case "none": return `${when(u.checked)} · up to date`;
    case "available": return `${when(u.checked)}${u.date ? ` · released ${u.date.slice(0, 10)}` : ""}`;
    case "downloading": return u.total ? `Downloading ${formatBytes(u.downloaded)} of ${formatBytes(u.total)}` : `Downloading ${formatBytes(u.downloaded)}`;
    case "installing": return "Installing; the app restarts by itself";
    case "error": return `${when(u.checked)} · ${u.message}`;
  }
}
