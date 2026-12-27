import { useCallback, useEffect, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type TidyFile, type TidyGroup, type TidySort, type TidyView } from "../api";
import { formatBytes, formatCount } from "../format";
import { type Store } from "../store";
import { list, nFiles } from "../components/folders";
import { Maker, Top } from "../components/parts";
import Suggestions from "../components/Suggestions";

/* Tidy: loose files into the subfolders of the standard folders, with one way
   of naming for each. Off until the owner wants it. Nothing moves without a
   yes, every move can be undone, and the old name is remembered. */

const PROMPT = "Use the Vault Backup connector. Look at the files that lie loose in my standard folders on the vaults and that the app cannot place by itself (Tidy). Suggest where each belongs and a clear name for it, as move suggestions in the app. Do not change anything yourself: I decide in the app.";

export default function Tidy({ store }: { store: Store }) {
  const [view, setView] = useState<TidyView | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const key = `${store.locations.map((l) => `${l.id}:${l.online}:${l.last_scan ?? ""}`).join("|")}/${store.plan?.done ?? 0}/${store.plan?.approved ?? 0}`;
  const load = useCallback(async () => {
    try { setView(await api.tidyView()); setFailed(null); } catch (e) { setFailed(errorText(e)); }
  }, []);
  useEffect(() => { void load(); }, [key, load]);
  const set = async (s: TidyView["settings"]) => {
    setBusy(true);
    try { setView(await api.tidySet(s)); } catch (e) { store.toast(errorText(e), "error"); } finally { setBusy(false); }
  };
  const answer = async (g: TidyGroup, label: string, files: TidyFile[], yes: boolean) => {
    const ok = yes ? await confirm(`Move ${nFiles(files.length)} to ${label}?\n\nThey stay on their drives and only change folder or name. The old names are remembered, and History can undo it.`, { title: "Tidy", kind: "info", okLabel: "Move them", cancelLabel: "Cancel" })
      : await confirm(`Leave ${files.length === 1 ? "this file" : `these ${formatCount(files.length)} files`} where ${files.length === 1 ? "it is" : "they are"}? Tidy will not ask about ${files.length === 1 ? "it" : "them"} again.`, { title: "Tidy", kind: "info", okLabel: "Leave them", cancelLabel: "Cancel" });
    if (!ok) return;
    setBusy(true);
    try {
      const d = await api.tidyAnswer(g.key, files.map(({ rel, to }) => ({ rel, to })), yes);
      if (yes) store.toast(d.files === 0 ? "Nothing to move any more." : d.missing.length > 0 ? `${nFiles(d.files)} noted. Connect ${list(d.missing)} for the rest.` : `Moving ${nFiles(d.files)}.`, d.files === 0 ? "info" : "success");
      await load();
      await store.refreshPlan();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const ask = async () => {
    try { await navigator.clipboard.writeText(PROMPT); store.toast("Question copied. Paste it to Claude; its ideas appear here and in Files.", "success"); } catch (e) { store.toast(errorText(e), "error"); }
  };

  const s = view?.settings;
  const tops = [...new Set((view?.sorts ?? []).map((x) => x.folder.split("/")[0]))];
  const moves = store.suggestions.filter((x) => x.status === "open" && x.kind === "move");
  return (
    <>
      <Top title="Tidy" store={store}>
        <button className="v-quiet" onClick={() => store.show({ filter: "all" })}>Back to Files</button>
        {s?.on && <button className="v-quiet" disabled={busy} title="Nothing that was moved goes back" onClick={() => void set({ ...s, on: false })}>Turn off</button>}
      </Top>
      <div className="v-body v-stack">
        {failed && <div className="small warn">{failed}</div>}
        {!view && !failed && <p className="v-dim">Reading…</p>}
        {s && !s.on && (
          <div className="v-card v-next" style={{ minHeight: 0 }}>
            <h2>Sort loose files into folders</h2>
            <p>Photos by year, films and series the way media players expect, documents with the date first. You say yes before anything moves.</p>
            <div className="row"><button className="v-btn go big" disabled={busy} onClick={() => void set({ ...s, on: true })}>Turn on</button></div>
          </div>
        )}
        {s?.on && view && (
          <>
            {moves.length > 0 && <Suggestions store={store} only="move" />}
            <div className="v-card v-list">
              {tops.map((t) => (
                <div key={t}>
                  <div className="v-folder-h">{t}</div>
                  {view.sorts.filter((x) => x.folder.startsWith(`${t}/`)).sort((a, b) => Number(!!group(view, b.key)) - Number(!!group(view, a.key))).map((x) => (
                    <Sort key={x.key} x={x} g={group(view, x.key)} view={view} busy={busy} set={(v) => void set(v)} answer={(f, yes) => { const g = group(view, x.key); if (g) void answer(g, x.folder, f, yes); }} fail={(e) => store.toast(errorText(e), "error")} />
                  ))}
                </div>
              ))}
            </div>
            <div className="v-card v-sug" style={{ borderTop: undefined }}>
              <Maker by="claude" />
              <span className="grow">{view.unknown > 0 ? `${nFiles(view.unknown)} the app cannot place.` : "The app can place every loose file."}{view.left_out.length > 0 && <span className="v-dim" title={view.left_out.join("\n")}> Not looked at: {list(view.left_out.slice(0, 3))}.</span>}</span>
              {view.unknown > 0 && <button className="v-btn" title="Copies a question to paste to Claude. Needs internet; the rest of this page does not" onClick={() => void ask()}>Ask Claude</button>}
            </div>
          </>
        )}
      </div>
    </>
  );
}

const group = (v: TidyView, key: string) => v.groups.find((g) => g.key === key);
const MOST = 5000, SHOWN = 300;

function Sort({ x, g, view, busy, set, answer, fail }: { x: TidySort; g: TidyGroup | undefined; view: TidyView; busy: boolean; set: (s: TidyView["settings"]) => void; answer: (files: TidyFile[], yes: boolean) => void; fail: (e: unknown) => void }) {
  const [files, setFiles] = useState<TidyFile[] | null>(null);
  const [open, setOpen] = useState(false);
  const [off, setOff] = useState<Set<string>>(new Set());
  const s = view.settings;
  const on = !s.off.includes(x.key), names = !s.names_off.includes(x.key);
  const turn = (l: string[], yes: boolean) => (yes ? l.filter((k) => k !== x.key) : [...l, x.key]);
  const read = useCallback(async () => { try { const f = await api.tidyFiles(x.key); setFiles(f); return f; } catch (e) { fail(e); return null; }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [x.key]);
  // Read again when something changed; what was unticked stays unticked.
  useEffect(() => { if (open) void read(); }, [open, read, view]);
  const picked = files && open ? files.filter((i) => !off.has(i.rel)).length : null;
  const go = async (yes: boolean) => {
    const f = files && open ? files : await read();
    if (f) answer(f.filter((i) => !off.has(i.rel)).slice(0, MOST), yes);
  };
  const example = x.from && x.to && x.from !== x.to;
  return (
    <>
      <div className={`v-tidy ${on ? "" : "off"}`}>
        <label className="v-sw" style={{ padding: 0 }} title={on ? "On: Tidy suggests files for it" : "Off"}><input type="checkbox" checked={on} disabled={busy} onChange={(e) => set({ ...s, off: turn(s.off, e.target.checked) })} />{x.label}</label>
        <div className="ex">
          <div className="muted" title={x.folder}>{x.folder}</div>
          {example && <div title={`${x.from} becomes ${x.to}`}>{names ? <>{x.from} <span className="muted">→</span> {x.to}</> : <span className="muted">Names stay as they are</span>}</div>}
        </div>
        <div className="row nowrap">
          {example && on && <label className="v-sw v-dim" style={{ padding: 0 }} title="Also give them a name after this pattern"><input type="checkbox" checked={names} disabled={busy} onChange={(e) => set({ ...s, names_off: turn(s.names_off, e.target.checked) })} />Rename</label>}
          {g && on ? (
            <>
              <button className="v-btn" title={`${formatBytes(g.bytes)}, ${formatCount(g.renamed)} with a new name${g.needs.length > 0 ? `\nNeeds ${list(g.needs)}` : ""}`} aria-expanded={open} onClick={() => { setOff(new Set()); setOpen((o) => !o); }}>{nFiles(g.files)}</button>
              <button className="v-quiet" disabled={busy || picked === 0} onClick={() => void go(false)}>No</button>
              <button className="v-btn go" disabled={busy || picked === 0} onClick={() => void go(true)}>Move{picked !== null && off.size > 0 ? ` ${formatCount(picked)}` : ""}</button>
            </>
          ) : <span className="v-dim">{on ? "Nothing loose" : ""}</span>}
        </div>
      </div>
      {open && g && on && (
        <div className="v-tidy-files">
          {!files ? <div className="v-note">Reading…</div> : files.slice(0, SHOWN).map((f) => (
            <label key={`${f.rel}|${f.to}`} className="v-tidy-file">
              <input type="checkbox" checked={!off.has(f.rel)} onChange={() => setOff((o) => { const n = new Set(o); if (!n.delete(f.rel)) n.add(f.rel); return n; })} />
              <span title={`${f.rel}\nOn ${list(f.on)}`}>{f.rel}</span><span title={f.to}>{f.to}</span><span className="right muted">{formatBytes(f.size)}</span>
            </label>
          ))}
          {files && files.length > SHOWN && <div className="v-note">And {formatCount(files.length - SHOWN)} more.</div>}
        </div>
      )}
    </>
  );
}
