import { confirm } from "@tauri-apps/plugin-dialog";
import { useState } from "react";
import { api, errorText, type GoneReport, type Location } from "../api";
import { formatBytes, formatCount } from "../format";
import type { Store } from "../store";

const files = (n: number) => `${formatCount(n)} file${n === 1 ? "" : "s"}`;

/** Most of the record is gone from the drive: the owner says whether that was
 * their doing. Nothing on any drive is touched, only the app's record. */
export default function GoneNotice({ store, l, gone }: { store: Store; l: Location; gone: GoneReport }) {
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);

  const start = async (go: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await go();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const accept = async () => {
    const lost = gone.nowhere > 0 ? `\n\n${files(gone.nowhere)} (${formatBytes(gone.nowhere_bytes)}) ${gone.nowhere === 1 ? "has" : "have"} no other copy on record.` : "";
    const ok = await confirm(
      `Did you move or erase these ${files(gone.files)} yourself?\n\nThe app scans "${l.name}" again and forgets them if the same files are missing. Nothing on the drive is touched.${lost}`,
      { title: "Update the record", kind: "warning", okLabel: "Yes, update the record", cancelLabel: "Keep the record" },
    );
    if (ok) await start(() => api.acceptGone(l.id, gone.stamp));
  };

  return (
    <section className="callout warn gone-notice">
      <div>
        <b title="A failing drive looks the same, so the app kept its record of them.">{files(gone.files)} on record {gone.files === 1 ? "is" : "are"} not on this drive any more.</b> Was that you?
      </div>
      <ul className="small">
        {gone.moved > 0 && <li title="Same name, size and date">{formatCount(gone.moved)} in another folder of this drive</li>}
        {gone.elsewhere > 0 && <li title="Same checksum, or same name and size, when that drive was last scanned">{formatCount(gone.elsewhere)} on record on another drive</li>}
        {gone.nowhere > 0 && <li className="danger">{formatCount(gone.nowhere)} ({formatBytes(gone.nowhere_bytes)}) with no other copy on record</li>}
      </ul>
      <div className="row">
        <button className="btn btn-sm btn-primary" disabled={busy || !l.online} title={l.online ? "Scans the drive again first" : "Connect the drive first"} onClick={accept}>I did this, update the record…</button>
        <button className="btn btn-sm" disabled={busy || !l.online} onClick={() => start(() => api.startScan(l.id, false))}>Scan again</button>
        <button className="btn btn-sm btn-ghost" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? "Hide files" : "Show files"}</button>
      </div>
      {open && (
        <div className="gone-lists small">
          <table className="table">
            <thead><tr><th>Folder</th><th className="right">Gone</th><th className="right">Size</th><th className="right">No other copy</th></tr></thead>
            <tbody>
              {gone.folders.map((f) => (
                <tr key={f.folder}>
                  <td className="ellipsis" title={f.folder}>{f.folder || "Not in a folder"}</td>
                  <td className="right">{formatCount(f.files)}</td>
                  <td className="right">{formatBytes(f.bytes)}</td>
                  <td className={`right${f.nowhere > 0 ? " danger" : " muted"}`}>{f.nowhere > 0 ? formatCount(f.nowhere) : "–"}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {gone.examples.length > 0 && (
            <>
              <b>No other copy on record{gone.nowhere > gone.examples.length ? `, the ${gone.examples.length} largest` : ""}</b>
              <ul>
                {gone.examples.map((f) => <li key={f.rel_path} className="mono ellipsis" title={f.rel_path}>{f.rel_path} <span className="muted">{formatBytes(f.size)}</span></li>)}
              </ul>
            </>
          )}
        </div>
      )}
    </section>
  );
}
