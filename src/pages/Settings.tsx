import { useEffect, useState } from "react";
import { confirm, open } from "@tauri-apps/plugin-dialog";
import { api, errorText, CONFLICT_POLICIES, type CatalogInfo, type ConflictPolicy, type MaintenanceKind, type Settings as SettingsData } from "../api";
import { formatBytes, formatCount, formatDate } from "../format";
import type { Store } from "../store";
import { applyAppearance, SCALES, THEMES } from "../theme";
import { Help } from "../components/ui";

const SUNDAYS: { n: number; label: string }[] = [
  { n: 1, label: "1st Sunday" },
  { n: 2, label: "2nd Sunday" },
  { n: 3, label: "3rd Sunday" },
  { n: 4, label: "4th Sunday" },
  { n: 5, label: "5th Sunday (when the month has one)" },
];

export default function Settings({ store }: { store: Store }) {
  const [settings, setSettings] = useState<SettingsData | null>(null);
  const [info, setInfo] = useState<CatalogInfo | null>(null);
  const [busy, setBusy] = useState(false);
  const [health, setHealth] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);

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

  const toggleWeek = (n: number) => {
    if (!settings) return;
    const weeks = settings.recommend_weeks.includes(n)
      ? settings.recommend_weeks.filter((w) => w !== n)
      : [...settings.recommend_weeks, n].sort();
    void save({ ...settings, recommend_weeks: weeks });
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
        <div className="row"><h1>Settings</h1><Help>How the app looks and runs, what it does with copies and trash, and the upkeep of its own records. Changes are saved as you make them.</Help></div>
      </header>

      <div className="panel">
        <h3 style={{ margin: 0 }}>Appearance</h3>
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
      </div>

      <div className="panel">
        <h3 style={{ margin: 0 }}>Background</h3>
        <label className="field check">
          <input type="checkbox" disabled={busy} checked={settings.start_with_windows} onChange={(e) => save({ ...settings, start_with_windows: e.target.checked })} />
          <span>Start with Windows (in the tray, without opening the window)</span>
        </label>
        <label className="field check">
          <input type="checkbox" disabled={busy} checked={settings.close_to_tray} onChange={(e) => save({ ...settings, close_to_tray: e.target.checked })} />
          <span>Closing the window keeps the app running in the tray (use Quit in the tray menu to stop it)</span>
        </label>
        <label className="field check">
          <input type="checkbox" disabled={busy} checked={settings.notifications} onChange={(e) => save({ ...settings, notifications: e.target.checked })} />
          <span>Windows notifications on backup days</span>
        </label>
        <label className="field check">
          <input type="checkbox" disabled={busy} checked={settings.keep_awake} onChange={(e) => save({ ...settings, keep_awake: e.target.checked })} />
          <span>Keep the computer awake while a backup, scan or job runs (the screen may still turn off)</span>
        </label>
        <p className="small muted">The app only watches for drives and scans them while it runs; nothing is copied or erased without your approval.</p>
      </div>

      <div className="panel">
        <h3 style={{ margin: 0 }}>Backup days</h3>
        <p className="small muted">On these Sundays the app lists which vault to connect, together with the device or staging drive that holds its waiting files. If the computer is off that day, the reminder comes the next time the app runs within that week.</p>
        <div className="form-grid">
          {SUNDAYS.map((s) => (
            <label key={s.n} className="field check">
              <input type="checkbox" disabled={busy} checked={settings.recommend_weeks.includes(s.n)} onChange={() => toggleWeek(s.n)} />
              <span>{s.label}</span>
            </label>
          ))}
        </div>
        {settings.recommend_weeks.length === 0 && <div className="callout warn">No backup day chosen: the app will not remind you. The Overview still shows what is waiting.</div>}
        {settings.last_recommended && <p className="small muted">Last reminder: {formatDate(settings.last_recommended)}</p>}
      </div>

      <div className="panel">
        <h3 style={{ margin: 0 }}>Copying</h3>
        <p className="small muted">Copies go through Windows' own copy routine; small files run several at a time, large files one at a time and without filling the system cache. Every copy is size-checked and flushed to the disk before the old file is moved to the trash.</p>
        <label className="field check">
          <input type="checkbox" disabled={busy} checked={settings.verify_copies} onChange={(e) => save({ ...settings, verify_copies: e.target.checked })} />
          <span>Verify every copy with a checksum (reads both sides again; catches bad cables and failing drives)</span>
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
            <span>{CONFLICT_POLICIES.find((p) => p.value === settings.default_conflict)?.help} Backups and Pending changes always show you a conflict instead.</span>
          </label>
        </div>
      </div>

      <div className="panel">
        <h3 style={{ margin: 0 }}>Trash and scans</h3>
        <div className="form-grid">
          <label className="field">
            <span>Delete trash batches for good after</span>
            <select value={settings.trash_keep_days} disabled={busy} onChange={(e) => save({ ...settings, trash_keep_days: Number(e.target.value) })}>
              <option value={0}>never (only by hand)</option>
              {[7, 14, 30, 60, 90, 180, 365].map((n) => <option key={n} value={n}>{n} days</option>)}
            </select>
            <span>Checked each time a drive is connected. Batches the planner made by erasing duplicates are never purged automatically: they may hold the last copy.</span>
          </label>
          <label className="field check">
            <input type="checkbox" disabled={busy} checked={settings.pause_auto_scans} onChange={(e) => save({ ...settings, pause_auto_scans: e.target.checked })} />
            <span>Pause automatic scans (drives are not scanned when connected or when their files change; scan by hand from Drives & vaults)</span>
          </label>
        </div>
      </div>

      <div className="panel">
        <h3 style={{ margin: 0 }}>Catalog and data</h3>
        <p className="small muted">The catalog is the app's record of every file on every drive, plus your approvals, folder assignments and retired-vault records. Nothing below touches a file on your drives.</p>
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
          <button className="btn" disabled={busy} onClick={backup}>Save a copy of the catalog…</button>
          {health && <span className="small muted">{health}</span>}
        </div>
        <p className="small muted">Keep a copy on a vault now and then: if this computer is lost, the copy brings back the approvals, assignments and retired-vault records that are not on the drives themselves.</p>

        <div className="maint-row">
          <div>
            <div>Clear the proposed changes and rebuild the plan</div>
            <div className="small muted">Drops every proposed (not yet approved) change and works them out again from the catalog. Use it when Pending changes looks stale.</div>
          </div>
          <button className="btn btn-sm" disabled={busy} onClick={() => run("plan")}>Rebuild plan</button>
        </div>
        <div className="maint-row">
          <div>
            <div>Clear finished history</div>
            <div className="small muted">Removes finished and failed changes, scan entries older than the latest per drive, and sessions and job runs older than 90 days.</div>
          </div>
          <button className="btn btn-sm" disabled={busy} onClick={() => run("history", "Clear the finished history? Pending and approved changes, and the latest scan of every drive, are kept.")}>Clear history</button>
        </div>
        <div className="maint-row">
          <div>
            <div>Clear temp files</div>
            <div className="small muted">Job files left behind by the administrator helper{info ? ` (${formatCount(info.worker_temp_files)} file${info.worker_temp_files === 1 ? "" : "s"}, ${formatBytes(info.worker_temp_bytes)})` : ""}.</div>
          </div>
          <button className="btn btn-sm" disabled={busy || (info?.worker_temp_files ?? 0) === 0} onClick={() => run("worker_temp")}>Clear temp files</button>
        </div>
        <div className="maint-row">
          <div>
            <div>Compact the catalog</div>
            <div className="small muted">Reclaims space after history has been cleared or drives removed. Runs only while nothing else is working.</div>
          </div>
          <button className="btn btn-sm" disabled={busy} onClick={() => run("compact")}>Compact</button>
        </div>
        {(info?.quarantined_catalogs ?? 0) > 0 && (
          <div className="maint-row">
            <div>
              <div>Remove old damaged catalogs</div>
              <div className="small muted">{formatCount(info!.quarantined_catalogs)} earlier catalog{info!.quarantined_catalogs === 1 ? "" : "s"} moved aside after a failed integrity check are still in the data folder.</div>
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
            <div className="small muted">Everything on this page goes back to how it was installed. Drives, catalog, approvals and jobs are untouched.</div>
          </div>
          <button className="btn btn-sm" disabled={busy} onClick={resetSettings}>Reset settings</button>
        </div>
        <div className="maint-row">
          <div>
            <div>Start the catalog over</div>
            <div className="small muted">Moves the current catalog aside and starts empty. Drives are re-registered from their marker files when connected and rescanned. Approvals, folder assignments and retired-vault records are lost unless you saved a copy above. No file on any drive is touched.</div>
          </div>
          <button className="btn btn-sm btn-danger" disabled={busy} onClick={resetCatalog}>Reset catalog</button>
        </div>
      </div>
    </div>
  );
}
