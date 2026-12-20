import { useEffect, useState } from "react";
import { api, errorText, type Settings as SettingsData } from "../api";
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
    api.getSettings().then(setSettings).catch((e) => store.toast(errorText(e), "error"));
  }, [store]);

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
