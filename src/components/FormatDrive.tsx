import { useEffect, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type DriveToolsInfo, type FileSystem, type Location, type Reformat } from "../api";
import { formatBytes, formatCount } from "../format";
import { locationById, type Store } from "../store";
import { copyWork, WorkBar } from "./Work";
import { Help } from "./ui";

/* Formatting a registered drive: its files are brought to safety first, and
   the name is typed just before the drive is wiped (src-tauri reformat.rs). */

const files = (n: number) => `${formatCount(n)} file${n === 1 ? "" : "s"}`;
/** The place is the drive itself, not a folder on it. */
export function isWholeDrive(l: Location): boolean {
  return /^[A-Z]:\\?$/i.test(l.root_path) || (l.kind === "device" && /^[A-Z]:\\to backup\\?$/i.test(l.root_path));
}
/** Left free on the drive that takes the files in, as the backend asks. */
const SPARE = 1 << 30;

/** Drives the files could wait on: vaults here now, on another letter. */
function holdersFor(store: Store, l: Location, bytes: number) {
  return store.locations
    .filter((o) => o.id !== l.id && o.online && (o.kind === "vault" || o.kind === "staging") && o.root_path.slice(0, 2).toUpperCase() !== l.root_path.slice(0, 2).toUpperCase())
    .map((o) => ({ o, fits: (o.free_bytes ?? 0) > bytes + SPARE }))
    .sort((a, b) => Number(b.fits) - Number(a.fits) || (b.o.free_bytes ?? 0) - (a.o.free_bytes ?? 0));
}

function HolderSelect({ store, l, bytes, value, onChange }: { store: Store; l: Location; bytes: number; value: string; onChange: (id: string) => void }) {
  const list = holdersFor(store, l, bytes);
  const first = list.find((h) => h.fits)?.o.id ?? "";
  const known = list.some((h) => h.fits && h.o.id === value);
  useEffect(() => { if (!known && value !== first) onChange(first); }, [known, first, value, onChange]);
  if (!first) return <span className="small warn">No connected vault has {formatBytes(bytes)} free.</span>;
  return (
    <select aria-label="Drive for the files" value={value} onChange={(e) => onChange(e.target.value)} style={{ maxWidth: 260 }}>
      {list.map(({ o, fits }) => <option key={o.id} value={o.id} disabled={!fits}>{o.name} · {formatBytes(o.free_bytes ?? 0)} free{fits ? "" : ", too little"}</option>)}
    </select>
  );
}

/** The row in the drive's tools that starts it. */
export function ChangeType({ store, l, info }: { store: Store; l: Location; info: DriveToolsInfo }) {
  const now = info.file_system.toUpperCase();
  const small = info.total_bytes <= 32 * 1024 ** 3;
  const [fs, setFs] = useState<FileSystem>(now === "NTFS" ? "exFAT" : "NTFS");
  const [keep, setKeep] = useState(true);
  const [quick, setQuick] = useState(true);
  const [holder, setHolder] = useState("");
  const [busy, setBusy] = useState(false);
  const used = Math.max(0, info.total_bytes - info.free_bytes);

  const start = async () => {
    setBusy(true);
    try {
      await api.startReformat({ location_id: l.id, fs, label: l.name, quick, keep, holder_id: keep ? holder : null });
      await store.refreshReformats();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="tool">
      <div>
        <b>Format</b> <Help>NTFS suits Windows and large drives. exFAT is also read by Macs, TVs and cameras, but is easier to damage by pulling the cable. FAT32 is for old devices: 32 GB at most, 4 GB per file. Windows cannot make ext4, the Linux type.</Help>
        <div className="small muted">{info.file_system || "Unknown type"} now.</div>
      </div>
      <div>
        <div className="row">
          <select aria-label="New type" value={fs} onChange={(e) => setFs(e.target.value as FileSystem)} style={{ maxWidth: 120 }}>
            <option value="NTFS">NTFS</option>
            <option value="exFAT">exFAT</option>
            <option value="FAT32" disabled={!small}>FAT32{small ? "" : " (≤ 32 GB)"}</option>
          </select>
          <select aria-label="What happens to the files" value={keep ? "keep" : "empty"} onChange={(e) => setKeep(e.target.value === "keep")} style={{ maxWidth: 170 }}>
            <option value="keep">Keep my files</option>
            <option value="empty">Start empty</option>
          </select>
          {keep && <HolderSelect store={store} l={l} bytes={used} value={holder} onChange={setHolder} />}
          <label className="check small" title="Off: the whole surface is written and tested, which takes hours on a large drive"><input type="checkbox" checked={quick} onChange={(e) => setQuick(e.target.checked)} /><span>quick</span></label>
        </div>
        <div className="row" style={{ marginTop: 6 }}>
          <button className="btn btn-sm" disabled={busy || (keep && !holder)} onClick={start}>{keep ? "Copy the files out" : "Look for files only here"}</button>
          <span className="small muted" title={keep ? "Every file is copied to the other drive and read back, then you type the drive's name, it is formatted, and the files are copied back and read back again. The copies end up in the other drive's trash." : "Every file has to be on another connected vault, with the same content. The ones that are not can be copied first."}>Nothing is erased yet.</span>
          <span className="small muted" title="It is not part of the files the app looks after">Windows' Recycle Bin on it is emptied.</span>
        </div>
      </div>
    </div>
  );
}

/** Where a format stands; shown on top of the drive's panel until it is over. */
export function FormatJob({ store, l }: { store: Store; l: Location }) {
  const j = store.reformats.find((r) => r.location_id === l.id);
  const held = store.reformats.find((r) => r.holder_id === l.id);
  if (j) return <Job store={store} l={l} j={j} />;
  if (held) return <div className="callout">Holds files of {held.name} while that drive is formatted.</div>;
  return null;
}

function Job({ store, l, j }: { store: Store; l: Location; j: Reformat }) {
  const [typed, setTyped] = useState("");
  const [holder, setHolder] = useState("");
  const [busy, setBusy] = useState(false);
  const key = `format:${j.id}`;
  const live = store.fileOps[key];
  const running = (!!live && !live.done) || store.opStates.some((s) => s.key === key);
  const other = j.holder_id ? locationById(store, j.holder_id)?.name ?? "the other drive" : "";
  const named = typed.trim().toLowerCase() === j.name.trim().toLowerCase();

  const act = async (what: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await what();
      setTyped("");
      await store.refreshReformats();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const goOn = (name?: string, to?: string) => act(() => api.resumeReformat(j.id, to, name));
  const wiped = j.state === "back" || j.state === "formatting";
  const callOff = async () => {
    const lost = !!j.holder_id && !locationById(store, j.holder_id)?.online;
    const text = lost && !l.online ? `${j.name} and ${other} are both away. Stop looking after this format? When ${other} is connected again, the files on it show up in a folder "From ${j.name}".`
      : lost && wiped ? `${other} is away, and it has ${j.keep ? `the files of ${j.name}` : "files that were only here"}. End the format without them? If ${other} is connected again they show up on it in a folder "From ${j.name}"; if it never is, they are gone.`
      : lost ? `Call off the format of ${j.name}? Nothing on it changes. The copies on ${other} go to its trash when it is connected again.`
      : !wiped && !l.online && j.holder_id ? `${j.name} is not connected. Call off its format? The copies stay on ${other}, in a folder called "From ${j.name}".`
      : wiped && !j.holder_id ? `End the format of ${j.name}?`
      : wiped ? `Leave the files on ${other}? They stay there in a folder called "From ${j.name}".` : `Call off the format of ${j.name}? Nothing on it changes.${j.holder_id ? ` The copies on ${other} go to its trash.` : ""}`;
    if (await confirm(text, { title: "Format", kind: "warning", okLabel: lost && wiped ? "End it" : wiped && j.holder_id ? "Leave them there" : "Call it off", cancelLabel: "Go back" })) await act(() => api.dropReformat(j.id, lost));
  };

  const off = <button className="btn btn-sm btn-ghost" disabled={busy} onClick={callOff}>{wiped && j.holder_id ? `Leave them on ${other}` : "Call it off"}</button>;
  const name = (
    <form className="row" onSubmit={(e) => { e.preventDefault(); if (named && !busy) void goOn(typed); }}>
      <input value={typed} onChange={(e) => setTyped(e.target.value)} placeholder={`Type ${j.name}`} aria-label={`Type ${j.name} to format it`} style={{ maxWidth: 220 }} />
      <button className="btn btn-sm btn-danger" type="submit" disabled={busy || !named}>Format as {j.fs}</button>
      {off}
    </form>
  );

  let body;
  if (running) {
    body = live ? <WorkBar w={copyWork(store, key, `Format of ${j.name}`, live)} /> : <span className="small muted">Starting…</span>;
  } else if (j.state === "short") {
    body = (
      <>
        <div><b className="warn">{files(j.left_files)} exist only here</b> · {formatBytes(j.left_bytes)}</div>
        <div className="row">
          <HolderSelect store={store} l={l} bytes={j.left_bytes} value={holder} onChange={setHolder} />
          <button className="btn btn-sm btn-primary" disabled={busy || !holder} title={`They end up in a folder "From ${j.name}"`} onClick={() => goOn(undefined, holder)}>Copy them first</button>
          <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => goOn()}>Look again</button>
          {off}
        </div>
      </>
    );
  } else if (j.state === "ready") {
    body = (
      <>
        <div title="Looked at once more, on both sides, right before the format">{j.files === 0 ? "The drive is empty." : j.keep ? <>All {files(j.files)} are safe on {other}.</> : <>All {files(j.files)} are on other drives.</>}</div>
        {name}
      </>
    );
  } else if (j.state === "formatting") {
    body = <><div>The format did not finish.{j.keep && ` The files are on ${other}.`}</div><div className="row"><button className="btn btn-sm" disabled={busy} onClick={() => goOn()}>Look again</button></div>{name}</>;
  } else if (j.state === "back") {
    body = (
      <>
        <div>{j.keep ? <><b className="warn">{files(j.left_files)}</b> still to come back from {other}.</> : "Formatted; the record is not updated yet."}</div>
        <div className="row"><button className="btn btn-sm btn-primary" disabled={busy} onClick={() => goOn()}>{j.keep ? "Bring them back" : "Go on"}</button>{off}</div>
      </>
    );
  } else {
    body = <><div>{files(j.left_files)} still to copy{other && ` to ${other}`}.</div><div className="row"><button className="btn btn-sm btn-primary" disabled={busy} onClick={() => goOn()}>Go on</button>{off}</div></>;
  }
  return (
    <div className={`callout format-job ${wiped && !running ? "warn" : ""}`}>
      <b>Format as {j.fs}</b>
      {body}
      {!running && j.note && <div className="small muted">{j.note[0].toUpperCase() + j.note.slice(1)}.</div>}
    </div>
  );
}
