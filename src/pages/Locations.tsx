import { useEffect, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type DiskInfo, type DriveEventRow, type DriveHealth, type Location, type LocationKind, type TrashBatch } from "../api";
import { formatBytes, formatCount, formatDate, timeAgo } from "../format";
import type { Store } from "../store";
import { DriveName, Empty, HealthLight, Help, KindBadge, LIGHT_LABEL, OnlineDot, PageHead, Progress, ROLE_LABEL, roleLabel, ScanBar, whereNow } from "../components/ui";
import DriveTools from "../components/DriveTools";

const KIND_HELP: Record<LocationKind, string> = {
  vault: "Final storage: seven folders at its root, scanned on every connection, receives only approved changes.",
  staging: "Collects changes from devices so vaults are written rarely, in batches.",
  device: "Only its \"to Backup\" folder is backed up; the rest of the drive is never touched.",
  cloud: "Your OneDrive / SharePoint folder: the second copy of the vaults' Documents.",
  ignored: "Never scanned or changed, never asked about again.",
};

const ROLE_ORDER: LocationKind[] = ["vault", "staging", "device", "cloud", "ignored"];

/** What changing to `to` means for this location; shown before the change is made. */
function roleChangeWarning(l: Location, to: LocationKind): string {
  const base = l.kind === "device" ? l.root_path.replace(/[\\/]+to Backup$/i, "") : l.root_path;
  if (to === "device") return `Tracked through a "to Backup" folder at ${base}; its ${formatCount(l.file_count)} file records are rebuilt on the next scan. The drive must be connected.`;
  if (l.kind === "device") return `Its folder moves from ${l.root_path} to ${base}; the records are rebuilt on the next scan. The drive must be connected.`;
  if (l.kind === "vault" && to === "ignored") return `Retires this vault: its ${formatCount(l.file_count)} records are kept, so files only here are proposed for a vault still in service.`;
  switch (to) {
    case "vault": return "Seven folders at its root, a full scan on every connection, only approved changes. Its record is kept.";
    case "staging": return "Collects changes from devices until a backup session moves them to a vault. Its record is kept.";
    case "cloud": return "Only Documents are kept in step with the vaults. Its record is kept.";
    default: return "No more scans, no more questions. Its record is kept.";
  }
}

function mountOf(l: Location): string | null {
  return /^[A-Za-z]:/.test(l.root_path) ? `${l.root_path.slice(0, 2)}\\` : null;
}

export default function Locations({ store }: { store: Store }) {
  const [adding, setAdding] = useState(false);
  const [disks, setDisks] = useState<DiskInfo[]>([]);
  const [name, setName] = useState("");
  const [kind, setKind] = useState<LocationKind>("vault");
  const [path, setPath] = useState("");
  const [saving, setSaving] = useState(false);
  const [openId, setOpenId] = useState<string | null>(null);
  const [showOther, setShowOther] = useState(false);
  const [showIgnored, setShowIgnored] = useState(false);

  const reloadDisks = () => api.listDisks().then(setDisks).catch(() => setDisks([]));
  useEffect(() => { void reloadDisks(); }, [store.locations]);

  // The Overview hands over a drive to open.
  useEffect(() => {
    if (store.focusDrive) {
      setOpenId(store.focusDrive);
      store.setFocusDrive(null);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [store.focusDrive]);

  const registered = new Set(store.locations.map((l) => l.root_path.toLowerCase().replace(/[\\/]+$/, "")));
  const registeredMounts = new Set(store.locations.map((l) => mountOf(l)?.toLowerCase()).filter(Boolean));

  const startAdd = (preset?: DiskInfo) => {
    setAdding(true);
    if (preset) {
      setPath(preset.mount_point);
      setName(suggestName(preset.mount_point, disks));
    }
  };

  const browse = async () => {
    const picked = await api.pickFolder("Choose the folder to register");
    if (picked) {
      setPath(picked);
      if (!name) setName(suggestName(picked, disks));
    }
  };

  const save = async () => {
    setSaving(true);
    try {
      await api.addLocation(name, kind, path);
      store.toast(`Added ${name}`, "success");
      setAdding(false);
      setName("");
      setPath("");
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setSaving(false);
    }
  };

  const ignoreDisk = async (d: DiskInfo) => {
    try {
      await api.addLocation(suggestName(d.mount_point, disks), "ignored", d.mount_point);
      store.toast(`${d.mount_point} will be ignored from now on`);
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const active = store.locations.filter((l) => l.kind !== "ignored");
  const ignored = store.locations.filter((l) => l.kind === "ignored");
  const others = disks.filter((d) => {
    const m = d.mount_point.toLowerCase();
    if (registeredMounts.has(m) || registered.has(m.replace(/[\\/]+$/, ""))) return false;
    if (m.startsWith("c:")) return false;
    return true;
  });

  return (
    <div className="page">
      <PageHead
        title="Drives & vaults"
        help={
          <>
            <p>Every drive, device and synced folder the app knows, with its role. Click a row for its identity, health, trash, history and tools.</p>
            <p>A drive is recognised by the app's marker file and by its serial numbers, never by its letter or label: rename it or let Windows move it to another letter and it is still the same drive. After a format the app recognises the physical disk and offers its old record back.</p>
            <p>Vaults and the staging drive are scanned automatically when connected.</p>
          </>
        }
      >
        <button className="btn btn-primary" onClick={() => (adding ? setAdding(false) : startAdd())}>{adding ? "Close" : "+ Add"}</button>
      </PageHead>

      {adding && (
        <div className="panel">
          <h3>Register a drive or folder</h3>
          <div className="form-grid">
            <label>
              <span>Nickname</span>
              <input value={name} onChange={(e) => setName(e.target.value)} placeholder="Big vault" />
            </label>
            <label>
              <span>Role</span>
              <select value={kind} onChange={(e) => setKind(e.target.value as LocationKind)}>
                {ROLE_ORDER.map((k) => <option key={k} value={k}>{ROLE_LABEL[k]}</option>)}
              </select>
            </label>
            <label className="span-2">
              <span>Folder</span>
              <div className="row">
                <input value={path} onChange={(e) => setPath(e.target.value)} placeholder="E:\ or C:\Users\you\OneDrive - Company" />
                <button className="btn" onClick={browse}>Browse…</button>
              </div>
            </label>
          </div>
          <p className="small muted">{KIND_HELP[kind]}</p>
          {disks.length > 0 && (
            <div className="chips">
              <span className="small muted">Attached:</span>
              {disks.map((d) => {
                const taken = registered.has(d.mount_point.toLowerCase().replace(/[\\/]+$/, ""));
                return (
                  <button
                    key={d.mount_point}
                    className={`chip ${taken ? "chip-muted" : ""}`}
                    title={taken ? "Already registered" : `${formatBytes(d.free_bytes)} free of ${formatBytes(d.total_bytes)}${d.model ? ` · ${d.model}` : ""}`}
                    onClick={() => {
                      setPath(d.mount_point);
                      if (!name) setName(suggestName(d.mount_point, disks));
                    }}
                  >
                    {d.mount_point} {d.name ? `· ${d.name}` : ""} · {formatBytes(d.total_bytes)}
                  </button>
                );
              })}
            </div>
          )}
          <div className="row-end">
            <button className="btn btn-primary" disabled={saving || !name.trim() || !path.trim()} onClick={save}>
              {saving ? "Adding…" : "Add"}
            </button>
          </div>
        </div>
      )}

      {store.locations.length === 0 && !adding ? (
        <Empty title="Nothing registered yet">
          Start with your vault drives and the staging drive, then add the devices and folders you want protected.
        </Empty>
      ) : (
        <table className="table drives">
          <thead>
            <tr>
              <th>Drive</th>
              <th>Now</th>
              <th style={{ width: 180 }}>Used</th>
              <th className="right">Files</th>
              <th>Last scan</th>
              <th style={{ width: 24 }} />
            </tr>
          </thead>
          <tbody>
            {active.map((l) => (
              <DriveRow key={l.id} l={l} store={store} open={openId === l.id} toggle={() => setOpenId((v) => (v === l.id ? null : l.id))} />
            ))}
          </tbody>
        </table>
      )}

      {others.length > 0 && (
        <section>
          <button className="group-head" onClick={() => setShowOther((v) => !v)}>
            <span className={`chev ${showOther ? "open" : ""}`}>▶</span>
            <b>{others.length} other drive{others.length === 1 ? "" : "s"}</b> connected now, not registered
          </button>
          {showOther && (
            <table className="table compact">
              <tbody>
                {others.map((d) => (
                  <tr key={d.mount_point}>
                    <td className="strong">{d.mount_point} {d.name && <span className="muted">“{d.name}”</span>}</td>
                    <td className="small muted">{formatBytes(d.total_bytes)}{d.model ? ` · ${d.model}` : ""}{d.bus ? ` · ${d.bus}` : ""}{d.removable ? " · removable" : ""}</td>
                    <td className="right nowrap">
                      <button className="btn btn-sm" onClick={() => startAdd(d)}>Register…</button>{" "}
                      <button className="btn btn-sm btn-ghost" onClick={() => ignoreDisk(d)}>Ignore</button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </section>
      )}

      {ignored.length > 0 && (
        <section>
          <button className="group-head" onClick={() => setShowIgnored((v) => !v)}>
            <span className={`chev ${showIgnored ? "open" : ""}`}>▶</span>
            <b>{ignored.length} ignored</b> drive{ignored.length === 1 ? "" : "s"}
          </button>
          {showIgnored && (
            <table className="table compact">
              <tbody>
                {ignored.map((l) => (
                  <IgnoredRow key={l.id} l={l} store={store} />
                ))}
              </tbody>
            </table>
          )}
        </section>
      )}
    </div>
  );
}

function DriveRow({ l, store, open, toggle }: { l: Location; store: Store; open: boolean; toggle: () => void }) {
  const live = store.scans[l.id];
  const running = !!live && !live.done;
  const used = (l.total_bytes ?? 0) - (l.free_bytes ?? 0);
  const health = store.health[l.id];
  return (
    <>
      <tr className={`drive-row ${open ? "open" : ""}`} onClick={toggle}>
        <td><DriveName l={l} health={health} where={false} /></td>
        <td className="small muted nowrap">{whereNow(l)}</td>
        <td>
          {l.total_bytes ? (
            <div className="row" title={`${formatBytes(used)} used of ${formatBytes(l.total_bytes)}`}>
              <Progress value={used} total={l.total_bytes} className="grow" />
              <span className="small muted nowrap">{formatBytes(l.free_bytes)} free</span>
            </div>
          ) : (
            <span className="small muted">{l.online ? "—" : `seen ${timeAgo(l.last_seen)}`}</span>
          )}
        </td>
        <td className="right nowrap">{formatCount(l.file_count)} <span className="small muted">· {formatBytes(l.byte_count)}</span></td>
        <td className="small nowrap">
          {running ? <ScanBar live={live} compact /> : <span className="muted">{timeAgo(l.last_scan)}</span>}
        </td>
        <td><span className={`chev ${open ? "open" : ""}`}>▶</span></td>
      </tr>
      {open && (
        <tr className="drive-panel">
          <td colSpan={6}><DrivePanel l={l} store={store} /></td>
        </tr>
      )}
    </>
  );
}

function DrivePanel({ l, store }: { l: Location; store: Store }) {
  const [name, setName] = useState(l.name);
  const [kind, setKind] = useState<LocationKind>(l.kind);
  const [history, setHistory] = useState<DriveEventRow[] | null>(null);
  const [trash, setTrash] = useState<TrashBatch[] | null>(null);
  const [tools, setTools] = useState(false);
  const [reading, setReading] = useState(false);
  const live = store.scans[l.id];
  const running = !!live && !live.done;
  const health: DriveHealth | undefined = store.health[l.id];

  useEffect(() => { setName(l.name); setKind(l.kind); }, [l.name, l.kind]);

  const saveEdit = async () => {
    if (kind !== l.kind) {
      const ok = await confirm(`Change "${l.name}" from ${roleLabel(l.kind).toLowerCase()} to ${roleLabel(kind).toLowerCase()}?\n\n${roleChangeWarning(l, kind)}`, { title: "Change role", kind: "warning" });
      if (!ok) { setKind(l.kind); return; }
    }
    try {
      const updated = await api.updateLocation(l.id, name, kind);
      if (kind !== l.kind) {
        store.toast(`${updated.name} is now a ${roleLabel(updated.kind).toLowerCase()}${updated.retired_vault ? " (retired vault, record kept)" : ""}.`, "success");
        setHistory(null);
      } else if (name !== l.name) {
        store.toast(`Renamed to ${updated.name}`, "success");
      }
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const scan = (deep: boolean) => api.startScan(l.id, deep).catch((e) => store.toast(errorText(e), "error"));
  const cancel = () => api.cancelOp(`scan:${l.id}`).catch((e) => store.toast(errorText(e), "error"));

  const remove = async () => {
    const ok = await confirm(`Remove "${l.name}" from Vault Backup?\n\nNo files on the drive are touched; only the app's records of it go.`, { title: "Remove", kind: "warning" });
    if (!ok) return;
    try {
      await api.removeLocation(l.id);
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const disconnect = async () => {
    try {
      await api.prepareDisconnect(l.id);
      store.toast(`Updating the record of ${l.name} before ejecting…`);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const checkFolders = async () => {
    try {
      const r = await api.checkLayout(l.id);
      const parts = [];
      if (r.created.length) parts.push(`created ${r.created.join(", ")}`);
      if (r.moved.length) parts.push(`moved ${r.moved.length} item(s) into Unprocessed`);
      store.toast(parts.length ? `${l.name}: ${parts.join("; ")}` : `${l.name}: folders are in order`, "success");
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const loadTrash = async () => {
    try {
      setTrash(await api.listTrash(l.id));
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };
  const restoreBatch = async (b: TrashBatch) => {
    try {
      const r = await api.restoreTrash(l.id, b.base, b.stamp);
      const parts = [`${formatCount(r.restored)} restored`];
      if (r.skipped) parts.push(`${formatCount(r.skipped)} left in the trash (a file is back in their place)`);
      if (r.failed) parts.push(`${formatCount(r.failed)} failed`);
      store.toast(`${l.name}: ${parts.join(", ")}${r.restored ? "; rescanning" : ""}`, r.failed ? "error" : "success");
      await loadTrash();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };
  const purgeBatch = async (b: TrashBatch | null) => {
    const what = b ? `the batch of ${formatDate(stampToIso(b.stamp))} (${formatCount(b.files)} files, ${formatBytes(b.bytes)})` : `everything in the trash of ${l.name}`;
    const ok = await confirm(`Delete ${what} for good? This cannot be undone.`, { title: "Empty trash", kind: "warning", okLabel: "Delete for good", cancelLabel: "Keep" });
    if (!ok) return;
    try {
      const r = await api.purgeTrash(l.id, b?.base, b?.stamp);
      store.toast(`${l.name}: ${formatCount(r.purged)} files (${formatBytes(r.bytes)}) deleted for good${r.failed ? `, ${r.failed} failed` : ""}`, r.failed ? "error" : "success");
      await loadTrash();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const loadHistory = async () => {
    try {
      setHistory(await api.driveHistory(l.id));
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const readSmart = async (deviceType?: string) => {
    setReading(true);
    await store.checkHealth(l.id, true, deviceType);
    setReading(false);
  };

  const mount = mountOf(l);
  const smart = health?.smart;
  const lightKind = !l.online ? "grey" : health?.light ?? "basic";

  return (
    <div>
      <div className="panel-grid">
        <div>
          <h4>Identity</h4>
          <div className="row" style={{ marginBottom: 8 }}>
            <input className="inline" value={name} onChange={(e) => setName(e.target.value)} style={{ maxWidth: 220 }} />
            <select className="inline" value={kind} onChange={(e) => setKind(e.target.value as LocationKind)}>
              {ROLE_ORDER.map((k) => <option key={k} value={k}>{ROLE_LABEL[k]}</option>)}
            </select>
            {(name.trim() !== l.name || kind !== l.kind) && (
              <>
                <button className="btn btn-sm btn-primary" disabled={!name.trim()} onClick={saveEdit}>Save</button>
                <button className="btn btn-sm btn-ghost" onClick={() => { setName(l.name); setKind(l.kind); }}>Cancel</button>
              </>
            )}
          </div>
          <dl className="kv">
            <dt>Folder</dt><dd className="mono">{l.root_path}</dd>
            <dt>Label</dt><dd>{l.volume_label ? `“${l.volume_label}”` : <span className="muted">none</span>}</dd>
            <dt>Volume serial</dt><dd className="mono">{l.volume_serial ?? <span className="muted">unknown</span>} <Help>Windows gives a volume a new serial at every format. Together with the marker file it tells this drive from any other on the same letter.</Help></dd>
            <dt>Disk</dt><dd>{l.disk_model ?? <span className="muted">unknown</span>}{l.hardware_id && <span className="mono small muted"> · {l.hardware_id}</span>}</dd>
            <dt>Marker</dt><dd>{l.has_marker ? "present at the root" : <span className="warn">none: tracked by path only</span>}</dd>
            <dt>Status</dt><dd>{l.online ? "Connected" : `Not connected · last seen ${timeAgo(l.last_seen)}`}</dd>
            <dt>Registered</dt><dd>{formatDate(l.created_at)}</dd>
          </dl>
          {running && (
            <div style={{ marginTop: 8 }}>
              <ScanBar live={live} />
              <div className="small muted ellipsis">{live.current}</div>
            </div>
          )}
        </div>
        <div>
          <h4>Health</h4>
          <div className="row">
            <HealthLight health={health} online={l.online} />
            <b>{LIGHT_LABEL[lightKind]}</b>
            {health && <span className="small muted">· checked {timeAgo(health.checked_at)}</span>}
          </div>
          {health && health.reasons.length > 0 && <ul className="reasons">{health.reasons.map((r) => <li key={r}>{r}</li>)}</ul>}
          {health?.needs_check && mount && l.online && (
            <div className="row" style={{ marginTop: 6 }}>
              <button className="btn btn-sm btn-primary" onClick={() => setTools(true)}>Check the drive now</button>
              <span className="small muted">Drive tools → Scan and repair clears the flag; then Re-check.</span>
            </div>
          )}
          <dl className="kv" style={{ marginTop: 8 }}>
            {health?.disk && (
              <>
                <dt>Windows says</dt><dd>{health.disk.windows_health || "—"}{health.disk.operational ? ` · ${health.disk.operational}` : ""} · {health.disk.bus}{health.disk.media && health.disk.media !== "Unspecified" ? ` ${health.disk.media}` : ""}</dd>
              </>
            )}
            {smart && (
              <>
                <dt>SMART</dt><dd>{smart.standby ? "disk asleep, not read" : smart.passed === null ? "no overall status" : smart.passed ? "passed" : <span className="danger">FAILING</span>}{smart.device_type ? <span className="muted small"> · via {smart.device_type}</span> : ""}</dd>
                {smart.temperature_c != null && <><dt>Temperature</dt><dd>{smart.temperature_c} °C</dd></>}
                {smart.power_on_hours != null && <><dt>Powered on</dt><dd>{formatCount(smart.power_on_hours)} h ({Math.round(smart.power_on_hours / 24)} days)</dd></>}
                {(smart.reallocated != null || smart.pending != null) && <><dt>Sectors</dt><dd>{smart.reallocated ?? 0} reallocated · {smart.pending ?? 0} pending · {smart.offline_uncorrectable ?? 0} offline uncorrectable</dd></>}
                {smart.uncorrectable != null && <><dt>Uncorrectable</dt><dd>{smart.uncorrectable}</dd></>}
                {smart.command_timeouts != null && <><dt>Timeouts</dt><dd>{smart.command_timeouts}</dd></>}
                {smart.wear_percent != null && <><dt>Wear</dt><dd>{smart.wear_percent}% of rated endurance used</dd></>}
                {smart.self_test && <><dt>Last self-test</dt><dd>{smart.self_test}</dd></>}
              </>
            )}
            {health?.smart_error && <><dt>SMART</dt><dd className="warn">{health.smart_error}</dd></>}
            {health && !health.smartctl_available && <><dt>SMART</dt><dd className="muted">smartctl is not installed; only Windows' flag and the app's own evidence are used.</dd></>}
          </dl>
          <div className="row" style={{ marginTop: 10, flexWrap: "wrap" }}>
            <button className="btn btn-sm" disabled={reading} onClick={() => void store.checkHealth(l.id, false)}>Re-check</button>
            {health?.smartctl_available && l.online && (
              <button className="btn btn-sm" disabled={reading} title="Runs smartctl as administrator (one prompt)" onClick={() => readSmart()}>{reading ? "Reading…" : smart ? "Read SMART again" : "Read SMART (admin)"}</button>
            )}
            {health?.smartctl_available && l.online && health.smart_error && (
              <button className="btn btn-sm btn-ghost" disabled={reading} title="Some USB enclosures need the SAT pass-through named explicitly" onClick={() => readSmart("sat")}>Retry as SATA bridge</button>
            )}
          </div>
        </div>
      </div>

      <div className="panel-actions">
        {running ? (
          <button className="btn btn-sm btn-danger" onClick={cancel}>Stop scan</button>
        ) : (
          <>
            <button className="btn btn-sm" disabled={!l.online} title="Record every file's name, size and date" onClick={() => scan(false)}>Quick scan</button>
            <button className="btn btn-sm" disabled={!l.online} title="Also checksum every file (slow; needed for duplicates and integrity)" onClick={() => scan(true)}>Deep scan</button>
          </>
        )}
        {(l.kind === "vault" || l.kind === "staging") && !running && (
          <button className="btn btn-sm" disabled={!l.online || !!store.scans[l.id] || !!(store.applies[l.id] && !store.applies[l.id].done)} title="Refresh its record, then eject it" onClick={disconnect}>Safe disconnect</button>
        )}
        <button className="btn btn-sm btn-ghost" disabled={!l.online} title="Create any missing standard folder; move strays into Unprocessed" onClick={checkFolders}>Check folders</button>
        {l.kind !== "device" && (
          <button className="btn btn-sm btn-ghost" disabled={!l.online} title="Erased and released files wait here until you restore or delete them" onClick={() => (trash ? setTrash(null) : loadTrash())}>{trash ? "Hide trash" : "Trash"}</button>
        )}
        <button className="btn btn-sm btn-ghost" onClick={() => (history ? setHistory(null) : loadHistory())}>{history ? "Hide history" : "History"}</button>
        {mount && l.online && <button className="btn btn-sm btn-ghost" title="Rename, check, convert or format (administrator)" onClick={() => setTools((v) => !v)}>{tools ? "Hide tools" : "Drive tools"}</button>}
        <span className="grow" />
        <button className="btn btn-sm btn-ghost danger" onClick={remove}>Remove</button>
      </div>

      {trash && (
        <div className="subpanel">
          <div className="row-between">
            <b className="small">Trash on this drive</b>
            {trash.length > 0 && <button className="btn btn-sm btn-ghost danger" onClick={() => purgeBatch(null)}>Empty trash</button>}
          </div>
          {trash.length === 0 && <div className="small muted">Empty.</div>}
          {trash.map((b) => (
            <div key={`${b.base}/${b.stamp}`} className="row-between small">
              <span>{formatDate(stampToIso(b.stamp))}{b.base ? ` · in ${b.base}` : ""} · {formatCount(b.files)} files · {formatBytes(b.bytes)}</span>
              <span className="row">
                <button className="btn btn-sm" onClick={() => restoreBatch(b)}>Restore</button>
                <button className="btn btn-sm btn-ghost danger" onClick={() => purgeBatch(b)}>Delete for good</button>
              </span>
            </div>
          ))}
        </div>
      )}
      {history && (
        <div className="subpanel">
          <b className="small">History</b>
          <ul className="role-history small muted">
            <li>Registered as {roleLabel(l.kind).toLowerCase()} on {formatDate(l.created_at)}.</li>
            {history.map((h, i) => <li key={i} title={h.kind}><span className="mono">{formatDate(h.at)}</span> · {h.text}</li>)}
          </ul>
        </div>
      )}
      {tools && mount && <DriveTools store={store} mount={mount} />}
    </div>
  );
}

function IgnoredRow({ l, store }: { l: Location; store: Store }) {
  const [kind, setKind] = useState<LocationKind | "">("");
  const apply = async () => {
    if (!kind) return;
    const ok = await confirm(`Give "${l.name}" the role ${roleLabel(kind).toLowerCase()}?\n\n${roleChangeWarning(l, kind)}`, { title: "Give it a role", kind: "warning" });
    if (!ok) return;
    try {
      await api.updateLocation(l.id, l.name, kind);
      store.toast(`${l.name} is now a ${roleLabel(kind).toLowerCase()}.`, "success");
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };
  const forget = async () => {
    const ok = await confirm(`Forget "${l.name}"? The app will ask about it again when it is plugged in.`, { title: "Forget", kind: "warning" });
    if (!ok) return;
    try {
      await api.removeLocation(l.id);
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };
  return (
    <tr>
      <td><OnlineDot online={l.online} /> <b>{l.name}</b> {l.retired_vault && <KindBadge kind="ignored" retired />}</td>
      <td className="small muted">{whereNow(l)}{l.retired_vault ? ` · ${formatCount(l.file_count)} files still on record` : ""}</td>
      <td className="right nowrap">
        <select className="inline" value={kind} onChange={(e) => setKind(e.target.value as LocationKind)}>
          <option value="">Give it a role…</option>
          {ROLE_ORDER.filter((k) => k !== "ignored").map((k) => <option key={k} value={k}>{ROLE_LABEL[k]}</option>)}
        </select>{" "}
        <button className="btn btn-sm" disabled={!kind} onClick={apply}>Apply</button>{" "}
        <button className="btn btn-sm btn-ghost danger" onClick={forget}>Forget</button>
      </td>
    </tr>
  );
}

function suggestName(path: string, disks: DiskInfo[]): string {
  const d = disks.find((x) => x.mount_point.toLowerCase() === path.toLowerCase());
  if (d?.name) return d.name;
  const parts = path.replace(/[\\/]+$/, "").split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

/** Trash batches are named like 2026-12-20_10-15-30 (local time). */
function stampToIso(stamp: string): string {
  const m = /^(\d{4})-(\d{2})-(\d{2})_(\d{2})-(\d{2})-(\d{2})$/.exec(stamp);
  return m ? `${m[1]}-${m[2]}-${m[3]}T${m[4]}:${m[5]}:${m[6]}` : stamp;
}
