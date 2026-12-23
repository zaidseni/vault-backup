import { useEffect, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type DiskInfo, type DriveOp, type DriveToolsInfo } from "../api";
import { formatBytes } from "../format";
import type { Store } from "../store";
import { Help } from "./ui";

/**
 * Label, check, convert and format for attached drives; every tool runs as
 * administrator. With `mount` the tools for that one drive are shown at once
 * (inside a drive's panel); without it, a chip per attached drive.
 */
export default function DriveTools({ store, mount }: { store: Store; mount?: string }) {
  const [disks, setDisks] = useState<DiskInfo[]>([]);
  const [open, setOpen] = useState<string | null>(null);
  const [info, setInfo] = useState<DriveToolsInfo | null>(null);
  const [label, setLabel] = useState("");
  const [fs, setFs] = useState<"NTFS" | "exFAT" | "FAT32">("NTFS");
  const [newLabel, setNewLabel] = useState("");
  const [quick, setQuick] = useState(true);
  const [typed, setTyped] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [output, setOutput] = useState<string | null>(null);

  const reload = () => api.listDisks().then(setDisks).catch(() => setDisks([]));
  useEffect(() => { void reload(); }, [store.locations]);
  useEffect(() => {
    if (!mount) return;
    setOpen(mount);
    setInfo(null);
    api.driveInfo(mount).then((i) => { setInfo(i); setLabel(i.label); setNewLabel(i.label); }).catch((e) => store.toast(errorText(e), "error"));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [mount]);

  const show = async (d: DiskInfo) => {
    if (open === d.mount_point) {
      setOpen(null);
      setInfo(null);
      return;
    }
    setOpen(d.mount_point);
    setInfo(null);
    setOutput(null);
    setTyped("");
    try {
      const i = await api.driveInfo(d.mount_point);
      setInfo(i);
      setLabel(i.label);
      setNewLabel(i.label);
    } catch (e) {
      store.toast(errorText(e), "error");
      setOpen(null);
    }
  };

  const run = async (name: string, op: DriveOp, ask?: string) => {
    if (ask) {
      const ok = await confirm(ask, { title: "Drive tools", kind: "warning", okLabel: "Continue", cancelLabel: "Cancel" });
      if (!ok) return;
    }
    setBusy(name);
    setOutput(null);
    try {
      const text = await api.driveTool(op, op.op === "format" ? typed : undefined);
      setOutput(text);
      store.toast(`${name} done`, "success");
      if (info) {
        const i = await api.driveInfo(info.letter);
        setInfo(i);
        setLabel(i.label);
      }
      await reload();
      store.refresh();
    } catch (e) {
      setOutput(errorText(e));
      store.toast(errorText(e), "error");
    } finally {
      setBusy(null);
    }
  };

  if (!mount && disks.length === 0) return null;
  // An unlabeled drive takes the word FORMAT: a bare letter is too easy to type by reflex.
  const expected = info ? (info.label || "FORMAT") : "";
  const blocked = !!info && info.blockers.length > 0;

  return (
    <section className={mount ? "drive-tools embedded" : "drive-tools"}>
      {!mount && (
        <div className="row" style={{ marginBottom: 6 }}>
          <h2>Drive tools</h2>
          <Help>Rename, check, convert or format an attached drive. Each tool asks Windows for administrator rights once. Drives registered as a vault, staging drive, cloud folder or device, and the Windows drive, are refused until the location is retired or removed.</Help>
        </div>
      )}
      {!mount && <div className="chips">
        {disks.map((d) => (
          <button key={d.mount_point} className={`chip ${open === d.mount_point ? "chip-active" : ""}`} onClick={() => show(d)}>
            {d.mount_point} {d.name ? `· ${d.name}` : ""} · {formatBytes(d.total_bytes)}{d.removable ? " · removable" : ""}
          </button>
        ))}
      </div>}
      {open && !info && <p className="small muted">Looking at the drive…</p>}
      {info && (
        <div className="panel" style={{ marginTop: 10 }}>
          <div className="row-between">
            <div>
              <b>{info.root}</b> {info.label ? `“${info.label}”` : <span className="muted">no label</span>} · {info.file_system || "unknown file system"} · {formatBytes(info.free_bytes)} free of {formatBytes(info.total_bytes)}
            </div>
            {busy && <span className="accent small">{busy}… waiting for the administrator prompt and the tool</span>}
          </div>
          {blocked && (
            <div className="callout warn" style={{ marginTop: 8 }}>
              <b>Tools are off for this drive.</b>
              <ul className="role-history">{info.blockers.map((b) => <li key={b}>{b}</li>)}</ul>
            </div>
          )}
          {!blocked && (
            <>
              <div className="tool">
                <div><b>Name</b><div className="small muted">The volume label Windows shows.</div></div>
                <div className="row">
                  <input value={label} maxLength={32} onChange={(e) => setLabel(e.target.value)} placeholder="Drive name" style={{ maxWidth: 260 }} />
                  <button className="btn btn-sm" disabled={!!busy || label.trim() === info.label} onClick={() => run("Rename", { op: "label", letter: info.letter, label: label.trim() })}>Rename</button>
                </div>
              </div>
              <div className="tool">
                <div><b>Check</b><div className="small muted">Looks for file system errors. Repairing takes the drive offline for a moment.</div></div>
                <div className="row">
                  <button className="btn btn-sm" disabled={!!busy} onClick={() => run("Check", { op: "check", letter: info.letter, fix: false })}>Scan for errors</button>
                  <button className="btn btn-sm" disabled={!!busy} onClick={() => run("Repair", { op: "check", letter: info.letter, fix: true }, `Check and repair ${info.root}? Windows takes the drive offline while it works; close anything that uses it first.`)}>Scan and repair</button>
                </div>
              </div>
              <div className="tool">
                <div><b>Convert to NTFS</b><div className="small muted">{info.can_convert ? "Keeps every file; FAT32 only. NTFS removes the 4 GB file size limit." : `Only FAT32 converts in place; ${info.file_system || "this"} does not (back up, format, copy back).`}</div></div>
                <div className="row">
                  <button className="btn btn-sm" disabled={!!busy || !info.can_convert} onClick={() => run("Convert", { op: "convert", letter: info.letter }, `Convert ${info.root} from FAT32 to NTFS? Files stay in place, but the drive is dismounted while it runs. Have a backup anyway.`)}>Convert to NTFS</button>
                </div>
              </div>
              <div className="tool">
                <div><b>Format</b><div className="small muted">Erases everything on the drive. Type the drive's name to confirm (or FORMAT when it has none).</div></div>
                <div>
                  <div className="row">
                    <select value={fs} onChange={(e) => setFs(e.target.value as typeof fs)} style={{ maxWidth: 120 }}>
                      <option value="NTFS">NTFS</option>
                      <option value="exFAT">exFAT</option>
                      <option value="FAT32">FAT32 (≤ 32 GB)</option>
                    </select>
                    <input value={newLabel} maxLength={32} onChange={(e) => setNewLabel(e.target.value)} placeholder="New name" style={{ maxWidth: 200 }} />
                    <label className="check small"><input type="checkbox" checked={quick} onChange={(e) => setQuick(e.target.checked)} /><span>quick</span></label>
                  </div>
                  <div className="row" style={{ marginTop: 6 }}>
                    <input value={typed} onChange={(e) => setTyped(e.target.value)} placeholder={`Type ${expected} to confirm`} style={{ maxWidth: 260 }} />
                    <button className="btn btn-sm btn-danger" disabled={!!busy || typed.trim().toLowerCase() !== expected.toLowerCase()} onClick={() => run("Format", { op: "format", letter: info.letter, fs, label: newLabel.trim(), quick }, `Format ${info.root} as ${fs}? EVERYTHING on it is erased and cannot be recovered by this app.`)}>Format {info.root}</button>
                  </div>
                </div>
              </div>
            </>
          )}
          {output && <pre>{output}</pre>}
        </div>
      )}
      {mount && (
        <div className="tool" style={{ marginTop: 10 }}>
          <div><b>Rebuild plan</b><div className="small muted">Works out again, from the catalog, what every drive needs. Your approvals and rejections are kept. Useful after moving files by hand.</div></div>
          <div className="row">
            <button className="btn btn-sm" disabled={!!busy} onClick={async () => { setBusy("Rebuild plan"); try { await api.rebuildPlan(); store.toast("Plan rebuilt from the catalog", "success"); await store.refreshPlan(); } catch (e) { store.toast(errorText(e), "error"); } finally { setBusy(null); } }}>Rebuild plan</button>
          </div>
        </div>
      )}
    </section>
  );
}
