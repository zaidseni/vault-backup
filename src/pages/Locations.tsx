import { useEffect, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type DiskInfo, type Location, type LocationKind, type RoleChange, type TrashBatch } from "../api";
import { formatBytes, formatCount, formatDate, timeAgo } from "../format";
import type { Store } from "../store";
import { Empty, KindBadge, OnlineDot, Progress, ROLE_LABEL, roleLabel } from "../components/ui";
import DriveTools from "../components/DriveTools";

const KIND_HELP: Record<LocationKind, string> = {
  vault: "Final storage. The seven standard folders are created at its root, it gets a full scan whenever it is connected, and it only ever receives changes you approved.",
  staging: "The intermediate drive. Collects new and changed files from devices so vaults are written rarely, in batches. Seven folders at its root; scanned on connection.",
  device: "A device with files worth protecting: USB stick, SD card, phone folder, another PC's share. A \"to Backup\" folder with the standard folders is created at its root; only what you put inside it is backed up, the rest of the drive is never touched.",
  cloud: "Your OneDrive / SharePoint sync folder. Only Documents are kept there, as the second copy of the vault's Documents.",
  ignored: "Remembered so the app never asks about it again. Nothing on it is read or changed.",
};

const ROLE_ORDER: LocationKind[] = ["vault", "staging", "device", "cloud", "ignored"];

/** What changing to `to` means for this location; shown before the change is made. */
function roleChangeWarning(l: Location, to: LocationKind): string {
  const base = l.kind === "device" ? l.root_path.replace(/[\\/]+to Backup$/i, "") : l.root_path;
  if (to === "device") {
    return `Its files will be tracked through a "to Backup" folder at ${base}. The current record of ${formatCount(l.file_count)} files is dropped and rebuilt on the next scan. The drive must be connected.`;
  }
  if (l.kind === "device") {
    return `Its folder moves from ${l.root_path} to ${base}. The current record is dropped and rebuilt on the next scan. The drive must be connected.`;
  }
  if (l.kind === "vault" && to === "ignored") {
    return `Retire this vault. Its record of ${formatCount(l.file_count)} files is kept, so anything that exists only here is proposed for moving to a vault still in service. It is no longer scanned.`;
  }
  switch (to) {
    case "vault":
      return "It becomes a vault: seven folders at its root, a full scan on every connection, and it receives only the changes you approve. Its record is kept.";
    case "staging":
      return "It becomes the staging drive: it collects changes from devices until a backup session moves them to a vault. Its record is kept.";
    case "cloud":
      return "Only Documents are kept in step with the vaults. Its record is kept.";
    default:
      return "The app stops scanning it and never asks about it again. Its record is kept.";
  }
}

export default function Locations({ store }: { store: Store }) {
  const [adding, setAdding] = useState(false);
  const [disks, setDisks] = useState<DiskInfo[]>([]);
  const [name, setName] = useState("");
  const [kind, setKind] = useState<LocationKind>("vault");
  const [path, setPath] = useState("");
  const [saving, setSaving] = useState(false);
  const [editing, setEditing] = useState<Location | null>(null);
  const [history, setHistory] = useState<Record<string, RoleChange[] | undefined>>({});
  const [showIgnored, setShowIgnored] = useState(false);

  useEffect(() => {
    if (adding) api.listDisks().then(setDisks).catch(() => setDisks([]));
  }, [adding]);

  const registered = new Set(store.locations.map((l) => l.root_path.toLowerCase().replace(/[\\/]+$/, "")));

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

  const scan = async (l: Location, deep: boolean) => {
    try {
      await api.startScan(l.id, deep);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const cancel = (l: Location) => api.cancelOp(`scan:${l.id}`).catch((e) => store.toast(errorText(e), "error"));

  const remove = async (l: Location) => {
    const ok = await confirm(
      `Remove "${l.name}" from Vault Backup?\n\nNo files on the drive are touched. Only the catalog entries and jobs pointing at it stop working.`,
      { title: "Remove location", kind: "warning" },
    );
    if (!ok) return;
    try {
      await api.removeLocation(l.id);
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const disconnect = async (l: Location) => {
    try {
      await api.prepareDisconnect(l.id);
      store.toast(`Updating the record of ${l.name} before ejecting…`);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const checkFolders = async (l: Location) => {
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

  const saveEdit = async () => {
    if (!editing) return;
    const before = store.locations.find((l) => l.id === editing.id);
    if (before && before.kind !== editing.kind) {
      const ok = await confirm(
        `Change "${before.name}" from ${roleLabel(before.kind).toLowerCase()} to ${roleLabel(editing.kind).toLowerCase()}?\n\n${roleChangeWarning(before, editing.kind)}`,
        { title: "Change role", kind: "warning" },
      );
      if (!ok) return;
    }
    try {
      const updated = await api.updateLocation(editing.id, editing.name, editing.kind);
      if (before && before.kind !== updated.kind) {
        store.toast(`${updated.name} is now a ${roleLabel(updated.kind).toLowerCase()}${updated.retired_vault ? " (retired vault, record kept)" : ""}.`, "success");
        setHistory((h) => ({ ...h, [updated.id]: undefined }));
      }
      setEditing(null);
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const [trash, setTrash] = useState<Record<string, TrashBatch[] | undefined>>({});

  const loadTrash = async (l: Location) => {
    try {
      const rows = await api.listTrash(l.id);
      setTrash((t) => ({ ...t, [l.id]: rows }));
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };
  const toggleTrash = async (l: Location) => {
    if (trash[l.id]) {
      setTrash((t) => ({ ...t, [l.id]: undefined }));
      return;
    }
    await loadTrash(l);
  };
  const restoreBatch = async (l: Location, b: TrashBatch) => {
    try {
      const r = await api.restoreTrash(l.id, b.base, b.stamp);
      const parts = [`${formatCount(r.restored)} restored`];
      if (r.skipped) parts.push(`${formatCount(r.skipped)} left in the trash (a file is back in their place)`);
      if (r.failed) parts.push(`${formatCount(r.failed)} failed`);
      store.toast(`${l.name}: ${parts.join(", ")}${r.restored ? "; rescanning" : ""}`, r.failed ? "error" : "success");
      await loadTrash(l);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };
  const purgeBatch = async (l: Location, b: TrashBatch | null) => {
    const what = b ? `the batch of ${formatDate(stampToIso(b.stamp))} (${formatCount(b.files)} files, ${formatBytes(b.bytes)})` : `everything in the trash of ${l.name}`;
    const ok = await confirm(`Delete ${what} for good? This cannot be undone.`, { title: "Empty trash", kind: "warning", okLabel: "Delete for good", cancelLabel: "Keep" });
    if (!ok) return;
    try {
      const r = await api.purgeTrash(l.id, b?.base, b?.stamp);
      store.toast(`${l.name}: ${formatCount(r.purged)} files (${formatBytes(r.bytes)}) deleted for good${r.failed ? `, ${r.failed} failed` : ""}`, r.failed ? "error" : "success");
      await loadTrash(l);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const toggleHistory = async (l: Location) => {
    if (history[l.id]) {
      setHistory((h) => ({ ...h, [l.id]: undefined }));
      return;
    }
    try {
      const rows = await api.roleHistory(l.id);
      setHistory((h) => ({ ...h, [l.id]: rows }));
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  const active = store.locations.filter((l) => l.kind !== "ignored");
  const ignored = store.locations.filter((l) => l.kind === "ignored");

  return (
    <div className="page">
      <header className="page-head row-between">
        <div>
          <h1>Drives & vaults</h1>
          <p className="muted">Every drive, device and synced folder the app knows about, with its role. New drives are detected when plugged in; registered ones are recognised again even on a different letter. Vaults and the staging drive are scanned automatically on connection.</p>
        </div>
        <button className="btn btn-primary" onClick={() => setAdding((a) => !a)}>{adding ? "Close" : "+ Add location"}</button>
      </header>

      {adding && (
        <div className="panel">
          <h3>Register a drive or folder</h3>
          <div className="form-grid">
            <label>
              <span>Name</span>
              <input value={name} onChange={(e) => setName(e.target.value)} placeholder="Vault A (4 TB)" />
            </label>
            <label>
              <span>Role</span>
              <select value={kind} onChange={(e) => setKind(e.target.value as LocationKind)}>
                <option value="vault">Vault (final storage)</option>
                <option value="staging">Staging drive (collects changes)</option>
                <option value="device">Device to back up</option>
                <option value="cloud">OneDrive / SharePoint folder (Documents)</option>
                <option value="ignored">Ignored drive</option>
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
              <span className="small muted">Attached volumes:</span>
              {disks.map((d) => {
                const taken = registered.has(d.mount_point.toLowerCase().replace(/[\\/]+$/, ""));
                return (
                  <button
                    key={d.mount_point}
                    className={`chip ${taken ? "chip-muted" : ""}`}
                    title={taken ? "Already registered" : `${formatBytes(d.free_bytes)} free of ${formatBytes(d.total_bytes)}`}
                    onClick={() => {
                      setPath(d.mount_point);
                      if (!name) setName(suggestName(d.mount_point, disks));
                    }}
                  >
                    {d.mount_point} {d.name ? `· ${d.name}` : ""} · {formatBytes(d.total_bytes)}{d.removable ? " · removable" : ""}
                  </button>
                );
              })}
            </div>
          )}
          <div className="row-end">
            <button className="btn btn-primary" disabled={saving || !name.trim() || !path.trim()} onClick={save}>
              {saving ? "Adding…" : "Add location"}
            </button>
          </div>
        </div>
      )}

      {store.locations.length === 0 && !adding ? (
        <Empty title="Nothing registered yet">
          Start with your vault drives and the staging drive, then add the devices and folders you want protected.
        </Empty>
      ) : (
        <div className="list">
          {active.map((l) => {
            const live = store.scans[l.id];
            const running = live && !live.done;
            const used = (l.total_bytes ?? 0) - (l.free_bytes ?? 0);
            const isEditing = editing?.id === l.id;
            return (
              <div key={l.id} className={`card card-row ${l.online ? "" : "card-off"}`}>
                <div className="card-main">
                  <div className="card-head">
                    <OnlineDot online={l.online} />
                    {isEditing ? (
                      <>
                        <input className="inline" value={editing.name} onChange={(e) => setEditing({ ...editing, name: e.target.value })} />
                        <select className="inline" value={editing.kind} onChange={(e) => setEditing({ ...editing, kind: e.target.value as LocationKind })}>
                          {ROLE_ORDER.map((k) => <option key={k} value={k}>{ROLE_LABEL[k]}</option>)}
                        </select>
                        <button className="btn btn-sm btn-primary" onClick={saveEdit}>Save</button>
                        <button className="btn btn-sm btn-ghost" onClick={() => setEditing(null)}>Cancel</button>
                      </>
                    ) : (
                      <>
                        <div className="card-title">{l.name}</div>
                        <KindBadge kind={l.kind} retired={l.retired_vault} />
                        {l.volume_label && <span className="small muted">“{l.volume_label}”</span>}
                      </>
                    )}
                  </div>
                  <div className="path">{l.root_path}</div>
                  {l.total_bytes ? (
                    <div className="row">
                      <Progress value={used} total={l.total_bytes} className="grow" />
                      <span className="small muted nowrap">{formatBytes(used)} / {formatBytes(l.total_bytes)}</span>
                    </div>
                  ) : null}
                  <div className="small muted">
                    {l.online ? "Connected" : `Offline · last seen ${timeAgo(l.last_seen)}`} · {formatCount(l.file_count)} files ({formatBytes(l.byte_count)}) in catalog · last scan {timeAgo(l.last_scan)}
                  </div>
                  {running && (
                    <div className="small accent">
                      Scanning… {formatCount(live.files)} files, {formatBytes(live.bytes)} <span className="muted ellipsis">{live.current}</span>
                    </div>
                  )}
                  {trash[l.id] && (
                    <div className="subpanel">
                      <div className="row-between">
                        <b className="small">Trash on this drive</b>
                        {trash[l.id]!.length > 0 && <button className="btn btn-sm btn-ghost danger" onClick={() => purgeBatch(l, null)}>Empty trash</button>}
                      </div>
                      {trash[l.id]!.length === 0 && <div className="small muted">Empty. Erased and released files land here, in a folder per batch, until you restore or delete them.</div>}
                      {trash[l.id]!.map((b) => (
                        <div key={`${b.base}/${b.stamp}`} className="row-between small">
                          <span>{formatDate(stampToIso(b.stamp))}{b.base ? ` · in ${b.base}` : ""} · {formatCount(b.files)} files · {formatBytes(b.bytes)}</span>
                          <span className="row">
                            <button className="btn btn-sm" onClick={() => restoreBatch(l, b)}>Restore</button>
                            <button className="btn btn-sm btn-ghost danger" onClick={() => purgeBatch(l, b)}>Delete for good</button>
                          </span>
                        </div>
                      ))}
                    </div>
                  )}
                  {history[l.id] && (
                    <ul className="role-history small muted">
                      {history[l.id]!.length === 0 && <li>Registered as {roleLabel(l.kind).toLowerCase()} on {formatDate(l.created_at)}; no role changes.</li>}
                      {history[l.id]!.map((h) => <li key={h.id}>{formatDate(h.changed_at)}: {roleLabel(h.old_kind).toLowerCase()} → {roleLabel(h.new_kind).toLowerCase()}</li>)}
                    </ul>
                  )}
                </div>
                <div className="card-actions">
                  {running ? (
                    <button className="btn btn-sm btn-danger" onClick={() => cancel(l)}>Stop scan</button>
                  ) : (
                    <>
                      <button className="btn btn-sm" disabled={!l.online} title="Record every file's name, size and date" onClick={() => scan(l, false)}>Quick scan</button>
                      <button className="btn btn-sm" disabled={!l.online} title="Also checksum every file (slow, needed for duplicates and integrity)" onClick={() => scan(l, true)}>Deep scan</button>
                    </>
                  )}
                  {(l.kind === "vault" || l.kind === "staging") && !running && (
                    <button className="btn btn-sm" disabled={!l.online || !!store.scans[l.id] || !!(store.applies[l.id] && !store.applies[l.id].done)} title="Refresh its record, then eject it" onClick={() => disconnect(l)}>Safe disconnect</button>
                  )}
                  <button className="btn btn-sm btn-ghost" disabled={!l.online} onClick={() => checkFolders(l)}>Check folders</button>
                  {l.kind !== "device" && (
                    <button className="btn btn-sm btn-ghost" disabled={!l.online} title="Erased and released files wait here until you restore or delete them" onClick={() => toggleTrash(l)}>{trash[l.id] ? "Hide trash" : "Trash"}</button>
                  )}
                  <button className="btn btn-sm btn-ghost" onClick={() => setEditing(l)}>Edit</button>
                  <button className="btn btn-sm btn-ghost" onClick={() => toggleHistory(l)}>{history[l.id] ? "Hide history" : "History"}</button>
                  <button className="btn btn-sm btn-ghost danger" onClick={() => remove(l)}>Remove</button>
                </div>
              </div>
            );
          })}
          {ignored.length > 0 && (
            <div className="panel">
              <div className="row-between">
                <div>
                  <b>Ignored drives</b> <span className="small muted">· {ignored.length}, never scanned or changed</span>
                </div>
                <button className="btn btn-sm btn-ghost" onClick={() => setShowIgnored((v) => !v)}>{showIgnored ? "Hide" : "Show"}</button>
              </div>
              {showIgnored && (
                <div className="list">
                  {ignored.map((l) => (
                    <div key={l.id} className={`card card-row ${l.online ? "" : "card-off"}`}>
                      <div className="card-main">
                        <div className="card-head">
                          <OnlineDot online={l.online} />
                          <div className="card-title">{l.name}</div>
                          <KindBadge kind={l.kind} retired={l.retired_vault} />
                          {l.volume_label && <span className="small muted">“{l.volume_label}”</span>}
                        </div>
                        <div className="path">{l.root_path}</div>
                        <div className="small muted">
                          {l.online ? "Connected" : `Offline · last seen ${timeAgo(l.last_seen)}`}
                          {l.retired_vault && ` · retired vault, ${formatCount(l.file_count)} files still on record`}
                        </div>
                      </div>
                      <div className="card-actions">
                        <button className="btn btn-sm" onClick={() => setEditing(l)}>Give it a role</button>
                        <button className="btn btn-sm btn-ghost danger" onClick={() => remove(l)}>Forget</button>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}
        </div>
      )}
      {editing && store.locations.find((l) => l.id === editing.id)?.kind === "ignored" && !active.some((l) => l.id === editing.id) && (
        <div className="modal-backdrop">
          <div className="modal">
            <h3>Give {editing.name} a role</h3>
            <select value={editing.kind} onChange={(e) => setEditing({ ...editing, kind: e.target.value as LocationKind })}>
              {ROLE_ORDER.map((k) => <option key={k} value={k}>{ROLE_LABEL[k]}</option>)}
            </select>
            <p className="small muted">{KIND_HELP[editing.kind]}</p>
            <div className="row-end">
              <button className="btn btn-ghost" onClick={() => setEditing(null)}>Cancel</button>
              <button className="btn btn-primary" disabled={editing.kind === "ignored"} onClick={saveEdit}>Apply</button>
            </div>
          </div>
        </div>
      )}

      <DriveTools store={store} />
    </div>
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
