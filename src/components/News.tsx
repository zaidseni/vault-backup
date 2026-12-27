import { useEffect, useState } from "react";
import { api, errorText, type NewsRow } from "../api";
import { formatBytes, formatCount, timeAgo } from "../format";
import { locationById, type Store } from "../store";
import { list, nFiles, told, type FolderSteps } from "./folders";

/* What the last scans found changed in the folders, drive by drive, with the
   step for each. It takes the place of "scan this drive?" and of the report
   that followed. */

const SHOWN = 8;
const leaf = (r: NewsRow) => r.folder || "Not in a folder";

interface Line { tone: string; text: string; sub: string; act?: { label: string; title: string; run: () => void }; mine: boolean }

/** What the scans found, read again when the record changed. */
export function useNews(store: Store, reloadKey: string): NewsRow[] {
  const [rows, setRows] = useState<NewsRow[]>([]);
  useEffect(() => {
    let old = false;
    api.folderNews().then((r) => { if (!old) setRows(r); }).catch((e) => { if (!old) store.toast(errorText(e), "error"); });
    return () => { old = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reloadKey]);
  return rows;
}

export default function News({ store, steps, rows, clear, plain }: { store: Store; steps: FolderSteps; rows: NewsRow[]; clear?: boolean; plain?: boolean }) {
  const [all, setAll] = useState<string[]>([]);
  if (rows.length === 0) return null;

  const seen = (r: NewsRow) => steps.step(async () => { await api.newsSeen(r.location_id, r.what, r.folder); return "Noted."; });
  const line = (r: NewsRow): Line => {
    const on = locationById(store, r.location_id);
    const n = formatCount(r.files);
    const going = r.going > 0 ? "on the way" : "";
    if (r.what === "gone") {
      if (r.open > 0) return { tone: "danger", text: `${n} gone`, sub: r.open < r.files ? `${formatCount(r.open)} with no other copy known` : "no other copy known", mine: true };
      return {
        tone: "muted", text: `${n} gone`, sub: going || `still on ${list(r.places)}`, mine: true,
        act: on?.kind === "device" && r.going === 0 ? { label: "Put back", title: `Copy ${nFiles(r.files)} back to ${on.name}`, run: () => void steps.step(async () => told(await api.folderPutBack(r.location_id, r.folder), "Putting back")) } : undefined,
      };
    }
    if (r.what === "moved") {
      return {
        tone: "muted", text: r.from ? `Moved, was in ${r.from}` : "Moved", sub: r.follow > 0 ? `${list(r.places)} still has the old place` : "", mine: false,
        act: r.follow > 0 ? { label: "Move there too", title: "The same move on the vault, instead of a second copy", run: () => void steps.step(async () => told(await api.folderFollow(r.location_id, r.folder), "Moving")) } : undefined,
      };
    }
    const isNew = r.what === "new";
    const sub = r.open === 0 ? going || (on?.kind === "vault" ? "" : "backed up") : r.ready === 0 ? "no place on a vault yet" : isNew ? `goes to ${list(r.places)}` : `older one on ${list(r.places)}`;
    return {
      tone: r.open > 0 ? "warn" : "muted", text: `${n} ${isNew ? "new" : "changed"}`, sub, mine: false,
      act: r.ready > 0 ? { label: isNew ? "Back up" : "Update", title: `${nFiles(r.ready)} to ${list(r.places)}`, run: () => void steps.step(async () => told(await api.folderBackUp(r.folder, r.location_id, r.what), "Backing up")) } : undefined,
    };
  };

  const drives = [...new Set(rows.map((r) => r.location_id))];
  const quiet = rows.some((r) => r.what !== "gone" || r.open === 0);
  return (
    <section>
      {!plain && <div className="section-head">
        <h2>Since last time</h2>
        {clear && quiet && <button className="btn btn-sm btn-ghost" disabled={steps.busy} title="Clear this list. Files with no other copy stay on it" onClick={() => void steps.step(async () => { await api.newsSeen(null, "", ""); return "Cleared."; })}>Clear</button>}
      </div>}
      <div className="panel news">
        {drives.map((id) => {
          const mine = rows.filter((r) => r.location_id === id);
          const shown = all.includes(id) ? mine : mine.slice(0, SHOWN);
          const ready = mine.filter((r) => r.what === "new" || r.what === "changed").reduce((s, r) => s + r.ready, 0);
          const l = locationById(store, id);
          return (
            <div key={id} className="news-drive">
              <div className="news-head">
                <b>{plain ? "Since last time" : l?.name ?? "Removed drive"}</b>
                <span className="small muted">{mine[0].since ? `since ${timeAgo(mine[0].since)}` : ""}</span>
                <span className="grow" />
                {!plain && ready > 0 && mine.filter((r) => r.ready > 0).length > 1 && (
                  <button className="btn btn-sm btn-primary" disabled={steps.busy} title={`${nFiles(ready)}, new and changed`} onClick={() => void steps.step(async () => told(await api.folderBackUp("", id, "all"), "Backing up"))}>Back up all new</button>
                )}
              </div>
              {shown.map((r) => {
                const s = line(r);
                return (
                  <div key={`${r.what}:${r.folder}`} className="news-row">
                    <span className="ellipsis" title={`${r.folder}\n${r.names.join("\n")}${r.files > r.names.length ? "\n…" : ""}`}>{leaf(r)}</span>
                    <span className={`fo-state ${s.tone}`} title={formatBytes(r.bytes)}>{s.text}</span>
                    <span className="small muted ellipsis" title={s.sub}>{s.sub}</span>
                    <span className="news-acts">
                      {s.act && <button className="btn btn-sm" disabled={steps.busy} title={s.act.title} onClick={s.act.run}>{s.act.label}</button>}
                      {s.mine
                        ? <button className="btn btn-sm btn-ghost" disabled={steps.busy} title="You moved or erased these yourself. Only the record changes" onClick={() => void seen(r)}>That was me</button>
                        : <button className="btn btn-sm btn-ghost" disabled={steps.busy} aria-label="Off the list" title="Off the list" onClick={() => void seen(r)}>×</button>}
                    </span>
                  </div>
                );
              })}
              {mine.length > shown.length && <button className="link-btn small" onClick={() => setAll([...all, id])}>{formatCount(mine.length - shown.length)} more</button>}
            </div>
          );
        })}
      </div>
    </section>
  );
}
