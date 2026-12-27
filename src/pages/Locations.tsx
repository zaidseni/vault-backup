import { useEffect, useRef, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type DiskInfo, type DriveEventRow, type DriveHealth, type Location, type LocationKind, type Mismatch, type SmartReading, type TrashBatch, type Twin } from "../api";
import { formatBytes, formatCount, formatDate, timeAgo } from "../format";
import { askDisconnect, canEject, type Store } from "../store";
import { DriveName, Empty, HealthLight, Help, KindBadge, LIGHT_LABEL, OnlineDot, PageHead, Progress, ROLE_LABEL, roleLabel, Safe, Sparkline, TWINS_WHY, whereNow } from "../components/ui";
import { scanWork, WorkBar } from "../components/Work";
import DriveTools from "../components/DriveTools";
import GoneNotice from "../components/GoneNotice";
import { FormatJob, isWholeDrive } from "../components/FormatDrive";
import { sortBy, Th, useContextMenu, useSort, type MenuItem } from "../components/desk";
import Files from "./Files";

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
  const [openId, setOpenIdRaw] = useState<string | null>(null);
  const setOpenId = (v: string | null | ((p: string | null) => string | null)) => setOpenIdRaw(v);
  const [showOther, setShowOther] = useState(false);
  const [showIgnored, setShowIgnored] = useState(false);
  const sorter = useSort("drives", { col: "drive", dir: 1 });
  const ctx = useContextMenu();

  const reloadDisks = () => api.listDisks().then(setDisks).catch(() => setDisks([]));
  useEffect(() => { void reloadDisks(); }, [store.locations]);

  // Home hands over a drive to open.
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
  const selected = active.find((l) => l.id === openId) ?? active[0];
  const sortedActive = sortBy(active, sorter.sort, { drive: (l) => l.name, used: (l) => (l.total_bytes ? (l.total_bytes - (l.free_bytes ?? 0)) / l.total_bytes : null), scan: (l) => l.last_scan ?? "" });

  // Row commands, the same as the panel's buttons (right-click, F5, F2).
  const scanRow = (l: Location, deep: boolean) => api.startScan(l.id, deep, false).catch((e) => store.toast(errorText(e), "error"));
  const renameRow = (l: Location) => { setOpenId(l.id); window.setTimeout(() => window.dispatchEvent(new CustomEvent("vb:rename")), 60); };
  const removeRow = async (l: Location) => {
    const ok = await confirm(`Remove "${l.name}" from Vault Backup?\n\nNo files on the drive are touched; only the app's records of it go.`, { title: "Remove", kind: "warning" });
    if (!ok) return;
    try { await api.removeLocation(l.id); await store.refresh(); } catch (e) { store.toast(errorText(e), "error"); }
  };
  const rowItems = (l: Location): MenuItem[] => {
    const running = !!store.scans[l.id] && !store.scans[l.id].done;
    return [
      { label: "Scan now", key: "F5", primary: true, disabled: !l.online || running, title: "Names, sizes and dates, then a quick look for duplicates; only the changes after the first time", onClick: () => scanRow(l, false) },
      { label: "Deep scan", disabled: !l.online || running, title: "Reads every file that has no checksum yet, so a later verify can tell if it went bad. Can take hours; stop and go on any time", onClick: () => scanRow(l, true) },
      { label: "Eject", disabled: !canEject(l), title: "Stop the app's work on it and make it safe to unplug", onClick: () => void askDisconnect(store, l) },
      { label: "Update record, then eject", disabled: !canEject(l), title: "Notes what changed on it since the last scan first", onClick: () => void askDisconnect(store, l, true) },
      "-",
      { label: "Rename…", key: "F2", onClick: () => renameRow(l) },
      { label: "Remove", danger: true, title: "Forget this drive; no file on it is touched", onClick: () => removeRow(l) },
    ];
  };
  useEffect(() => {
    const onRescan = () => {
      if (!selected) return;
      if (!selected.online) { store.toast(`Connect ${selected.name} to scan it.`); return; }
      if (store.scans[selected.id] && !store.scans[selected.id].done) return;
      void scanRow(selected, false);
    };
    window.addEventListener("vb:rescan", onRescan);
    return () => window.removeEventListener("vb:rescan", onRescan);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected?.id, selected?.online]);
  const others = disks.filter((d) => {
    const m = d.mount_point.toLowerCase();
    if (registeredMounts.has(m) || registered.has(m.replace(/[\\/]+$/, ""))) return false;
    if (m.startsWith("c:")) return false;
    return true;
  });

  return (
    <div className="page">
      <PageHead
        title="Drives"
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
          Start with the vaults and the staging drive.
        </Empty>
      ) : (
      <div className="drives-split">
      <div className="drives-list">
        {ctx.menu}
        <table className="table drives">
          <thead>
            <tr>
              <Th col="drive" s={sorter}>Drive</Th>
              <Th col="used" s={sorter} className="used-col">Used</Th>
              <Th col="scan" s={sorter}>Last scan</Th>
            </tr>
          </thead>
          <tbody>
            {sortedActive.map((l) => (
              <DriveRow key={l.id} l={l} store={store} open={selected?.id === l.id} toggle={() => setOpenId(l.id)} menu={(e) => ctx.open(e, rowItems(l))} />
            ))}
          </tbody>
        </table>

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
      <div className="drives-detail">
        {selected ? (
          <>
            <div className="detail-head">
              <DriveName l={selected} health={store.health[selected.id]} where={false} />
              <span className="small muted">{whereNow(selected)}</span>
              <span className="small muted right grow">{formatCount(selected.file_count)} files · {formatBytes(selected.byte_count)}</span>
            </div>
            <DrivePanel key={selected.id} l={selected} store={store} />
          </>
        ) : (
          <Empty title="Choose a drive">Its state, record and tools show here.</Empty>
        )}
      </div>
      </div>
      )}
    </div>
  );
}

function DriveRow({ l, store, open, toggle, menu }: { l: Location; store: Store; open: boolean; toggle: () => void; menu: (e: React.MouseEvent) => void }) {
  const live = store.scans[l.id];
  const running = !!live && !live.done;
  const used = (l.total_bytes ?? 0) - (l.free_bytes ?? 0);
  const health = store.health[l.id];
  return (
    <>
      <tr className={`drive-row pick ${open ? "sel" : ""}`} onClick={toggle} onContextMenu={(e) => { toggle(); menu(e); }} aria-selected={open}>
        <td>
          <DriveName l={l} health={health} where={false} />
          <div className="small muted ellipsis">{whereNow(l)}</div>
        </td>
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
        <td className="small nowrap">
          {running ? <WorkBar w={scanWork(store, l.id, live)} compact /> : <span className="muted">{timeAgo(l.last_scan)}</span>}
        </td>
      </tr>
    </>
  );
}

function DrivePanel({ l, store }: { l: Location; store: Store }) {
  const [name, setName] = useState(l.name);
  const [kind, setKind] = useState<LocationKind>(l.kind);
  const [history, setHistory] = useState<DriveEventRow[] | null>(null);
  const [trash, setTrash] = useState<TrashBatch[] | null>(null);
  const [copier, setCopier] = useState(false);
  const [reading, setReading] = useState(false);
  const [trend, setTrend] = useState<SmartReading[] | null>(null);
  const [mismatches, setMismatches] = useState<Mismatch[] | null>(null);
  const [twins, setTwins] = useState<Twin[]>([]);
  const [testing, setTesting] = useState(false);
  const [testNote, setTestNote] = useState<string | null>(null);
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
        // Windows shows the same name; a drive in use may need a prompt.
        if (isWholeDrive(l) && l.online && !l.root_path.toUpperCase().startsWith("C:")) await api.matchLabel(l.id).catch((e) => store.toast(`Windows keeps the old name: ${errorText(e)}`, "info"));
      }
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const scan = (deep: boolean, verify = false) => api.startScan(l.id, deep, verify).catch((e) => store.toast(errorText(e), "error"));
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

  const disconnect = () => void askDisconnect(store, l);

  const checkFolders = async () => {
    try {
      const r = await api.checkLayout(l.id);
      const parts = [];
      if (r.created.length) parts.push(`created ${r.created.join(", ")}`);
      if (r.moved.length) parts.push(`moved ${r.moved.length} item(s) into Unprocessed, scanning it now`);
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
    const final = await api.changesInTrash(l.id, b?.stamp).catch(() => 0);
    const finalNote = final > 0 ? `\n\nThis makes ${formatCount(final)} change${final === 1 ? "" : "s"} in the change log final: ${final === 1 ? "it" : "they"} can no longer be undone.` : "";
    const ok = await confirm(`Delete ${what} for good? This cannot be undone.${finalNote}`, { title: "Empty trash", kind: "warning", okLabel: "Delete for good", cancelLabel: "Keep" });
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
    api.smartHistory(l.id).then(setTrend).catch(() => {});
  };
  const selfTest = async (long: boolean) => {
    setTesting(true);
    setTestNote(null);
    try {
      setTestNote(await api.startSelfTest(l.id, long, health?.smart?.device_type ?? undefined));
    } catch (e) {
      setTestNote(errorText(e));
    } finally {
      setTesting(false);
    }
  };
  // The SMART trend and the mismatch list follow the health reading.
  useEffect(() => {
    api.smartHistory(l.id).then(setTrend).catch(() => setTrend([]));
    if ((health?.mismatches ?? 0) > 0) api.listMismatches(l.id).then(setMismatches).catch(() => setMismatches([]));
    else setMismatches(null);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [l.id, health?.checked_at, health?.mismatches]);

  useEffect(() => {
    if (l.twins > 0) api.listTwins(l.id).then(setTwins).catch(() => setTwins([]));
    else setTwins([]);
  }, [l.id, l.twins, l.last_scan]);

  const mount = mountOf(l);
  const smart = health?.smart;
  const lightKind = !l.online ? "grey" : health?.light ?? "basic";
  const used = (l.total_bytes ?? 0) - (l.free_bytes ?? 0);
  const ejectBlocked = store.opStates.some((s) => s.key === `disconnect:${l.id}`);

  // Band 2 loads its lists when it is open; band 3 is folded by default.
  const [recordOpen, setRecordOpen] = useState(true);
  const [toolsOpen, setToolsOpen] = useState(false);
  const nameRef = useRef<HTMLInputElement>(null);
  // F2 or the row menu: open the tools band and put the cursor in the name.
  useEffect(() => {
    const onRename = () => { setToolsOpen(true); window.setTimeout(() => { nameRef.current?.focus(); nameRef.current?.select(); }, 40); };
    window.addEventListener("vb:rename", onRename);
    return () => window.removeEventListener("vb:rename", onRename);
  }, []);
  useEffect(() => {
    if (!recordOpen) return;
    void loadHistory();
    if (l.kind !== "device" && l.online) void loadTrash();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [recordOpen, l.online, store.plan?.done]);

  return (
    <div className="bands">
      <FormatJob store={store} l={l} />
      {l.gone && !running && <GoneNotice store={store} l={l} gone={l.gone} />}
      {/* ---- 1. State: what is true now, and the two things to do about it */}
      <section className="band">
        <div className="band-body">
          <div className="state-grid">
            <div>
              <div className="row">
                <HealthLight health={health} online={l.online} />
                <b>{LIGHT_LABEL[lightKind]}</b>
                {health && <span className="small muted">· checked {timeAgo(health.checked_at)}</span>}
              </div>
              {health && health.reasons.length > 0 && <ul className="reasons">{health.reasons.map((r) => <li key={r}>{r}</li>)}</ul>}
              {health?.needs_check && mount && l.online && (
                <div className="callout warn" style={{ marginTop: 8 }}>
                  <b>Windows wants to check this disk.</b> <span title="It was unplugged without ejecting. Copies to it wait until the check is done.">Copies wait.</span>
                  <div style={{ marginTop: 6 }}><button className="btn btn-sm btn-primary" onClick={() => setToolsOpen(true)}>Scan and repair…</button></div>
                </div>
              )}
              <dl className="kv" style={{ marginTop: 8 }}>
                <dt>Now</dt><dd>{l.online ? <>Connected as {whereNow(l)}</> : <>Not connected · last seen {timeAgo(l.last_seen)}</>}</dd>
                {l.total_bytes ? (
                  <><dt>Space</dt><dd><div className="row" title={`${formatBytes(used)} used of ${formatBytes(l.total_bytes)}`}><Progress value={used} total={l.total_bytes} className="grow" /><span className="small muted nowrap">{formatBytes(l.free_bytes)} free of {formatBytes(l.total_bytes)}</span></div></dd></>
                ) : null}
                <dt>Last scan</dt><dd>{running ? <WorkBar w={scanWork(store, l.id, live)} /> : l.last_scan ? <>{timeAgo(l.last_scan)} · {formatCount(l.file_count)} files · {formatBytes(l.byte_count)}</> : <span className="warn">never scanned</span>}</dd>
                {l.kind === "vault" && (
                  <><dt>Verified</dt><dd>
                    {health?.last_verify
                      ? <span className={health.mismatches > 0 ? "danger" : ""}>{timeAgo(health.last_verify)} · {formatCount(health.verified_files)} files read back · {formatCount(health.mismatches)} mismatch{health.mismatches === 1 ? "" : "es"}</span>
                      : <span className={health?.verify_due ? "warn" : "muted"}>never</span>}
                    {health?.verify_due && !running && l.online && <> <button className="btn btn-sm" title="Read every file back and compare it with its checksum (slow; the surface test that catches silent corruption)" onClick={() => scan(true, true)}>Verify now</button></>}
                    <Help>A verify reads every file on the drive and compares it with the checksum taken when it was recorded. SMART tests check the drive; this checks that the files are still what they were. Scheduled under Settings → Drives; a vault whose verify is overdue gets one when it is connected.</Help>
                  </dd></>
                )}
                {health?.disk && <><dt>Windows says</dt><dd>{health.disk.windows_health || "—"}{health.disk.operational ? ` · ${health.disk.operational}` : ""} · {health.disk.bus}{health.disk.media && health.disk.media !== "Unspecified" ? ` ${health.disk.media}` : ""}</dd></>}
              </dl>
            </div>
            <div>
              <dl className="kv">
                {trend && trend.length >= 2 && (
                  <><dt>SMART trend</dt><dd>
                    <div className="sparks">
                      <Sparkline label="reallocated" values={trend.map((r) => r.reallocated)} />
                      <Sparkline label="pending" values={trend.map((r) => r.pending)} />
                      <Sparkline label="uncorrectable" values={trend.map((r) => r.uncorrectable)} />
                      <Sparkline label="offline uncorr." values={trend.map((r) => r.offline_uncorrectable)} />
                      <Sparkline label="timeouts" values={trend.map((r) => r.command_timeouts)} />
                      <Sparkline label="°C" values={trend.map((r) => r.temperature_c)} />
                    </div>
                    <div className="small muted" title="A count that rises is the signal; a steady one is not.">{trend.length} reads since {formatDate(trend[0].at)}</div>
                  </dd></>
                )}
                {smart ? (
                  <>
                    <dt>SMART</dt><dd>{smart.standby ? "disk asleep, not read" : smart.passed === null ? "no overall status" : smart.passed ? "passed" : <span className="danger">FAILING</span>}{smart.device_type ? <span className="muted small"> · via {smart.device_type}</span> : ""}</dd>
                    {smart.temperature_c != null && <><dt>Temperature</dt><dd className={smart.temperature_c > 50 ? "warn" : ""}>{smart.temperature_c} °C{smart.temperature_c > 50 ? " · hot" : ""}</dd></>}
                    {smart.power_on_hours != null && <><dt>Powered on</dt><dd>{formatCount(smart.power_on_hours)} h ({Math.round(smart.power_on_hours / 24)} days)</dd></>}
                    {(smart.reallocated != null || smart.pending != null) && <><dt>Sectors</dt><dd>{smart.reallocated ?? 0} reallocated · {smart.pending ?? 0} pending · {smart.offline_uncorrectable ?? 0} offline uncorrectable</dd></>}
                    {smart.uncorrectable != null && <><dt>Uncorrectable</dt><dd>{smart.uncorrectable}</dd></>}
                    {smart.command_timeouts != null && <><dt>Timeouts</dt><dd>{smart.command_timeouts}</dd></>}
                    {smart.wear_percent != null && <><dt>Wear</dt><dd>{smart.wear_percent}% of rated endurance used</dd></>}
                    {smart.self_test && <><dt>Last self-test</dt><dd>{smart.self_test}</dd></>}
                  </>
                ) : (
                  <><dt>SMART</dt><dd className="muted">{health?.smart_error ? <span className="warn">{health.smart_error}</span> : health && !health.smartctl_available ? <span title="Only Windows' flag and the app's own evidence are used">smartctl not installed</span> : l.online ? <span title="Tools → Read SMART">not read yet</span> : <span title="Read when the drive is connected">needs the drive</span>}</dd></>
                )}
              </dl>
            </div>
          </div>
          {mismatches && mismatches.length > 0 && (
            <div className="callout warn">
              <b title="Size and date are unchanged, so the content changed underneath: silent corruption, or a write that did not land.">{formatCount(mismatches.length)} file{mismatches.length === 1 ? "" : "s"} no longer match{mismatches.length === 1 ? "es" : ""} the checksum on record.</b> Restore from another copy (Find shows where), then scan again.
              <ul className="role-history small" style={{ marginTop: 6 }}>
                {mismatches.slice(0, 20).map((m) => <li key={m.rel_path} className="mono" title={`found ${formatDate(m.found_at)}`}>{m.rel_path}</li>)}
                {mismatches.length > 20 && <li>and {formatCount(mismatches.length - 20)} more</li>}
              </ul>
            </div>
          )}
          {twins.length > 0 && (
            <div className="callout warn">
              <b title={TWINS_WHY}>{formatCount(twins.length)} file names differ only in capitals.</b> Left alone until one of each is renamed.
              <ul className="role-history small" style={{ marginTop: 6 }}>
                {twins.slice(0, 20).map((t) => <li key={t.rel_path} className="mono" title={formatBytes(t.size)}>{t.rel_path}</li>)}
                {twins.length > 20 && <li>and {formatCount(twins.length - 20)} more</li>}
              </ul>
            </div>
          )}
          <div className="row" style={{ flexWrap: "wrap", marginTop: 4 }}>
            {running ? (
              <button className="btn btn-sm btn-danger" onClick={cancel}>Stop scan</button>
            ) : (
              <button className="btn btn-sm btn-primary" disabled={!l.online} title="Names, sizes and dates, then a quick look for duplicates; only the changes after the first time" onClick={() => scan(false)}>Scan now</button>
            )}
            {canEject(l) && (
              <button className="btn btn-sm" disabled={ejectBlocked} title="Stop the app's work on it and make it safe to unplug" onClick={disconnect}>Eject</button>
            )}
          </div>
        </div>
      </section>

      {/* ---- 2. Record: what the app holds about this drive */}
      <section className={`band ${recordOpen ? "open" : ""}`}>
        <button className="band-head" onClick={() => setRecordOpen((v) => !v)} aria-expanded={recordOpen}>
          <span className={`chev ${recordOpen ? "open" : ""}`}>▶</span>
          <b>Record</b>
          <span className="muted small">{formatCount(l.file_count)} files · {formatBytes(l.byte_count)} · registered {formatDate(l.created_at)}</span>
        </button>
        {recordOpen && (
          <div className="band-body">
            <dl className="kv">
              <dt>Folder</dt><dd className="mono">{l.root_path}</dd>
              <dt>Label</dt><dd>{l.volume_label ? `“${l.volume_label}”` : <span className="muted">none</span>}</dd>
              <dt>Volume serial</dt><dd className="mono">{l.volume_serial ?? <span className="muted">unknown</span>} <Help>Windows gives a volume a new serial at every format. Together with the marker file it tells this drive from any other on the same letter.</Help></dd>
              <dt>Disk</dt><dd>{l.disk_model ?? <span className="muted">unknown</span>}{l.hardware_id && <span className="mono small muted"> · {l.hardware_id}</span>}</dd>
              <dt>Marker</dt><dd>{l.has_marker ? "present" : <span className="warn" title="Without the marker the drive is tracked by its path only">none</span>}</dd>
            </dl>
            {l.kind !== "device" && (
              <div className="subpanel">
                <div className="row-between">
                  <b className="small">Trash on this drive <Help>Every file the app replaced or erased here waits in the drive's trash folder until you restore it or delete it for good. This is what makes a change undoable.</Help></b>
                  {trash && trash.length > 0 && <button className="btn btn-sm btn-ghost danger" onClick={() => purgeBatch(null)}>Empty trash</button>}
                </div>
                {!l.online && <div className="small muted">Needs the drive.</div>}
                {l.online && trash && trash.length === 0 && <div className="small muted">Empty.</div>}
                {l.online && trash?.map((b) => (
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
            <div className="subpanel">
              <b className="small">History on this drive</b>
              <ul className="role-history small muted">
                <li>Registered as {roleLabel(l.kind).toLowerCase()} on {formatDate(l.created_at)}.</li>
                {history?.map((h, i) => <li key={i} title={h.kind}><span className="mono">{formatDate(h.at)}</span> · {h.text}</li>)}
                {history === null && <li>Loading…</li>}
              </ul>
            </div>
          </div>
        )}
      </section>

      {/* ---- 3. Tools: everything else, folded */}
      <section className={`band ${toolsOpen ? "open" : ""}`}>
        <button className="band-head" onClick={() => setToolsOpen((v) => !v)} aria-expanded={toolsOpen}>
          <span className={`chev ${toolsOpen ? "open" : ""}`}>▶</span>
          <b>Tools</b>
          <span className="muted small">scan · verify · SMART · folders · copier · rename · format</span>
        </button>
        {toolsOpen && (
          <div className="band-body">
            <div className="row" style={{ flexWrap: "wrap" }}>
              <button className="btn btn-sm" disabled={reading} onClick={() => void store.checkHealth(l.id, false)}>Re-check health</button>
              {health?.smartctl_available && l.online && (
                <button className="btn btn-sm" disabled={reading} title="Runs smartctl as administrator (one prompt)" onClick={() => readSmart()}>{reading ? "Reading…" : smart ? "Read SMART again" : "Read SMART (admin)"}</button>
              )}
              {health?.smartctl_available && l.online && health.smart_error && (
                <button className="btn btn-sm btn-ghost" disabled={reading} title="Some USB enclosures need the SAT pass-through named explicitly" onClick={() => readSmart("sat")}>Retry as SATA bridge</button>
              )}
              <button className="btn btn-sm" disabled={!l.online || running} title="Reads every file that has no checksum yet, so a later verify can tell if it went bad. Can take hours; stop and go on any time" onClick={() => scan(true)}>Deep scan</button>
              {l.kind === "vault" && <button className="btn btn-sm" disabled={!l.online || running} title="Reads every file back and compares it with its checksum: slow, catches silent corruption" onClick={() => scan(true, true)}>Verify now</button>}
              {health?.smartctl_available && l.online && health.disk && (
                <>
                  <button className="btn btn-sm" disabled={testing} title="The drive's own full-surface read, hours long, done by the drive itself while you keep working (administrator prompt). Useful before trusting a drive, and after any amber." onClick={() => selfTest(true)}>{testing ? "Starting…" : "Extended self-test"}</button>
                  <button className="btn btn-sm btn-ghost" disabled={testing} title="A couple of minutes; checks the electronics and a sample of the surface" onClick={() => selfTest(false)}>Short self-test</button>
                </>
              )}
              <button className="btn btn-sm btn-ghost" disabled={!l.online} title="Create any missing standard folder; move strays into Unprocessed" onClick={checkFolders}>Check folders</button>
              {l.online && <button className="btn btn-sm btn-ghost" title="Copy or move files to or from this drive, by hand" onClick={() => setCopier(true)}>Copy files…</button>}
            </div>
            {testNote && <div className="callout small">{testNote}</div>}
            <div className="row" style={{ marginTop: 10 }}>
              <span className="small muted">Nickname and role</span>
              <input ref={nameRef} className="inline" value={name} title="Nickname (F2)" onChange={(e) => setName(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter" && name.trim() && (name.trim() !== l.name || kind !== l.kind)) void saveEdit(); if (e.key === "Escape") { setName(l.name); setKind(l.kind); (e.target as HTMLInputElement).blur(); } }} style={{ maxWidth: 220 }} />
              <select className="inline" value={kind} onChange={(e) => setKind(e.target.value as LocationKind)}>
                {ROLE_ORDER.map((k) => <option key={k} value={k}>{ROLE_LABEL[k]}</option>)}
              </select>
              {(name.trim() !== l.name || kind !== l.kind) && (
                <>
                  <button className="btn btn-sm btn-primary" disabled={!name.trim()} onClick={saveEdit}>Save</button>
                  <button className="btn btn-sm btn-ghost" onClick={() => { setName(l.name); setKind(l.kind); }}>Cancel</button>
                </>
              )}
              <span className="grow" />
              <button className="btn btn-sm btn-ghost danger" title="Forget this drive; no file on it is touched" onClick={remove}>Remove</button>
            </div>
            {mount && l.online && !store.reformats.some((r) => r.location_id === l.id) && <DriveTools store={store} mount={mount} location={l} />}
          </div>
        )}
      </section>
      {copier && <Safe onClose={() => setCopier(false)}><Files store={store} sources={[]} start={l.root_path} onClose={() => setCopier(false)} /></Safe>}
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
