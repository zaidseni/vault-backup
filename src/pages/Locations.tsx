import { useEffect, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type DiskInfo, type Location, type LocationKind } from "../api";
import { formatBytes, formatCount, timeAgo } from "../format";
import type { Store } from "../store";
import { Empty, KindBadge, OnlineDot, Progress } from "../components/ui";

const KIND_HELP: Record<LocationKind, string> = {
  vault: "A drive that holds backups. The seven standard folders are created at its root and it is scanned automatically whenever it is connected.",
  source: "A device with files worth protecting: USB stick, SD card, phone folder, another PC's share. A \"to Backup\" folder with the standard folders is created inside; only what you put there is backed up.",
  cloud: "A folder kept in sync by OneDrive or SharePoint. Also tracked through a \"to Backup\" folder inside it.",
};

export default function Locations({ store }: { store: Store }) {
  const [adding, setAdding] = useState(false);
  const [disks, setDisks] = useState<DiskInfo[]>([]);
  const [name, setName] = useState("");
  const [kind, setKind] = useState<LocationKind>("vault");
  const [path, setPath] = useState("");
  const [saving, setSaving] = useState(false);
  const [editing, setEditing] = useState<Location | null>(null);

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
    try {
      await api.updateLocation(editing.id, editing.name, editing.kind);
      setEditing(null);
      await store.refresh();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  return (
    <div className="page">
      <header className="page-head row-between">
        <div>
          <h1>Drives & vaults</h1>
          <p className="muted">Every drive, device and synced folder the app knows about. New drives are detected when plugged in; registered ones are recognised again even on a different letter. Vaults are scanned automatically on connection.</p>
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
              <span>Type</span>
              <select value={kind} onChange={(e) => setKind(e.target.value as LocationKind)}>
                <option value="vault">Vault (backup target)</option>
                <option value="source">Device / drive to protect</option>
                <option value="cloud">OneDrive / SharePoint sync folder</option>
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
          Start with your vault drives, then add the devices and folders you want protected.
        </Empty>
      ) : (
        <div className="list">
          {store.locations.map((l) => {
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
                          <option value="vault">Vault</option>
                          <option value="source">Device</option>
                          <option value="cloud">Cloud sync</option>
                        </select>
                        <button className="btn btn-sm btn-primary" onClick={saveEdit}>Save</button>
                        <button className="btn btn-sm btn-ghost" onClick={() => setEditing(null)}>Cancel</button>
                      </>
                    ) : (
                      <>
                        <div className="card-title">{l.name}</div>
                        <KindBadge kind={l.kind} />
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
                  {l.kind === "vault" && !running && (
                    <button className="btn btn-sm" disabled={!l.online || !!store.scans[l.id] || !!(store.applies[l.id] && !store.applies[l.id].done)} title="Refresh its record, then eject it" onClick={() => disconnect(l)}>Safe disconnect</button>
                  )}
                  <button className="btn btn-sm btn-ghost" disabled={!l.online} onClick={() => checkFolders(l)}>Check folders</button>
                  <button className="btn btn-sm btn-ghost" onClick={() => setEditing(l)}>Edit</button>
                  <button className="btn btn-sm btn-ghost danger" onClick={() => remove(l)}>Remove</button>
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}

function suggestName(path: string, disks: DiskInfo[]): string {
  const d = disks.find((x) => x.mount_point.toLowerCase() === path.toLowerCase());
  if (d?.name) return d.name;
  const parts = path.replace(/[\\/]+$/, "").split(/[\\/]/);
  return parts[parts.length - 1] || path;
}
