import { useEffect, useState } from "react";
import { api, errorText, CONFLICT_POLICIES, type ConflictPolicy, type Settings as SettingsData } from "../api";
import type { Store } from "../store";

const SUNDAYS: { n: number; label: string }[] = [
  { n: 1, label: "1st Sunday" },
  { n: 2, label: "2nd Sunday" },
  { n: 3, label: "3rd Sunday" },
  { n: 4, label: "4th Sunday" },
  { n: 5, label: "5th Sunday (when the month has one)" },
];

export default function Settings({ store }: { store: Store }) {
  const [settings, setSettings] = useState<SettingsData | null>(null);
  const [busy, setBusy] = useState(false);
  const [health, setHealth] = useState<string | null>(null);

  useEffect(() => {
    // Once on mount: `store` is a new object every render of the app, so
    // depending on it would refetch (and overwrite a save) on every event.
    api.getSettings().then(setSettings).catch((e) => store.toast(errorText(e), "error"));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const save = async (next: SettingsData) => {
    setSettings(next);
    setBusy(true);
    try {
      setSettings(await api.setSettings(next));
    } catch (e) {
      store.toast(errorText(e), "error");
      setSettings(await api.getSettings().catch(() => next));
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

  if (!settings) return <div className="page"><p className="muted">Loading…</p></div>;

  return (
    <div className="page">
      <header className="page-head">
        <h1>Settings</h1>
        <p className="muted">How the app runs in the background and when it reminds you to connect your drives. Changes are saved as you make them.</p>
      </header>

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
        {settings.last_recommended && <p className="small muted">Last reminder: {settings.last_recommended}</p>}
      </div>

      <div className="panel">
        <h3 style={{ margin: 0 }}>Copying</h3>
        <p className="small muted">Copies go through Windows' own copy routine; small files run several at a time, large files one at a time and without filling the system cache.</p>
        <label className="field check">
          <input type="checkbox" disabled={busy} checked={settings.verify_copies} onChange={(e) => save({ ...settings, verify_copies: e.target.checked })} />
          <span>Verify every backup copy with a checksum (reads both sides again; catches bad cables and failing drives)</span>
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
            <span>Checked each time a drive is connected. Erased and released files live in the drive's trash until then.</span>
          </label>
          <label className="field check">
            <input type="checkbox" disabled={busy} checked={settings.pause_auto_scans} onChange={(e) => save({ ...settings, pause_auto_scans: e.target.checked })} />
            <span>Pause automatic scans (drives are not scanned when connected or when their files change; scan by hand from Drives & vaults)</span>
          </label>
        </div>
      </div>

      <div className="panel">
        <h3 style={{ margin: 0 }}>Catalog</h3>
        <p className="small muted">The catalog is the app's record of every file on every drive. It is checked at startup and every two hours; a failed check is reported with a reset option.</p>
        <div className="row">
          <button className="btn" disabled={busy} onClick={checkCatalog}>Check now</button>
          {health && <span className="small muted">{health}</span>}
        </div>
      </div>
    </div>
  );
}
