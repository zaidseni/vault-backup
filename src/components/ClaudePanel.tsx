import { useEffect, useRef, useState } from "react";
import { api, errorText, type ClaudeState, type HiddenFolder, type Settings } from "../api";
import { timeAgo } from "../format";
import type { Store } from "../store";
import { Help } from "./ui";

const clean = (s: string) => s.replace(/\\/g, "/").replace(/^\/+|\/+$/g, "").trim();
const same = (a: HiddenFolder, b: HiddenFolder) => a.location_id === b.location_id && a.folder.toLowerCase() === b.folder.toLowerCase();

/** Settings → Claude: the switch, what Claude does not see, and how to connect it. */
export default function ClaudePanel({ store, settings, busy, save }: { store: Store; settings: Settings; busy: boolean; save: (next: Settings) => Promise<void> }) {
  const [state, setState] = useState<ClaudeState | null>(null);
  const [drive, setDrive] = useState("");
  const [folder, setFolder] = useState("");
  const [inside, setInside] = useState<string[]>([]);
  const [checking, setChecking] = useState(false);
  const drives = store.locations.filter((l) => l.kind !== "ignored");
  const nameOf = (id: string) => store.locations.find((l) => l.id === id)?.name ?? "a removed drive";
  const { claude, claude_hidden: hidden } = settings;
  // Looking a folder up takes a moment; what was changed meanwhile stays.
  const latest = useRef(settings);
  latest.current = settings;

  useEffect(() => {
    if (!claude) return setState(null);
    const look = () => void api.claudeState().then(setState).catch(() => setState(null));
    look();
    const t = window.setInterval(look, 3000);
    return () => window.clearInterval(t);
  }, [claude]);

  // The folders to choose from, below what is typed so far.
  const above = folder.includes("/") ? folder.slice(0, folder.lastIndexOf("/")) : "";
  useEffect(() => {
    let off = false;
    setInside([]);
    if (drive) void api.listDir(`vault://${drive}/${above}`).then((d) => { if (!off) setInside(d.entries.filter((e) => e.is_dir).map((e) => (above ? `${above}/${e.name}` : e.name))); }).catch(() => {});
    return () => { off = true; };
  }, [drive, above]);

  const hide = async () => {
    const next = { location_id: drive, folder: clean(folder) };
    setChecking(true);
    try {
      // A name that is not there would hide nothing.
      const found = !next.folder || (await api.listDir(`vault://${drive}/${next.folder}`)).entries.length > 0;
      if (!found) return store.toast(`"${next.folder}" is not on the record of ${nameOf(drive)}`, "error");
      const s = latest.current;
      if (!s.claude_hidden.some((h) => same(h, next))) await save({ ...s, claude_hidden: [...s.claude_hidden, next] });
      setFolder("");
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setChecking(false);
    }
  };
  const [sentence, setSentence] = useState("");
  const copy = async () => {
    const text = `Add Vault Backup as an MCP server for my user, in all projects. It is a stdio server named "vault-backup" with the command ${JSON.stringify(state?.program ?? "")} and the single argument "--claude".`;
    try {
      await navigator.clipboard.writeText(text);
      store.toast("Copied. Paste it to Claude.", "success");
    } catch {
      setSentence(text); // to copy by hand
    }
  };

  return (
    <div className="panel">
      <div className="row"><h3 style={{ margin: 0 }}>Claude</h3><Help>Claude can then look through the record of your drives, connected or not, and suggest groups to erase, copy or move. Its suggestions wait in <b>Files</b>, Suggested; only you can agree to them and start them. It works while this app runs, also in the tray.</Help></div>
      <label className="field check">
        <input type="checkbox" disabled={busy} checked={claude} onChange={(e) => void save({ ...settings, claude: e.target.checked })} />
        <span>Let Claude connect <span className="muted">(names, folders, sizes and dates of your files go to Claude; their content does not)</span></span>
      </label>
      <div className="maint-row">
        <div>
          <div title="Everything below them is left out too. A folder you rename later has to be added again.">Folders Claude does not see</div>
          {hidden.map((h) => (
            <div key={`${h.location_id}|${h.folder}`} className="row nowrap small">
              <span className="ellipsis" title={`${nameOf(h.location_id)}: ${h.folder || "the whole drive"}`}>{h.folder || "The whole drive"} <span className="muted">{nameOf(h.location_id)}</span></span>
              <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => void save({ ...settings, claude_hidden: hidden.filter((x) => !same(x, h)) })}>Show again</button>
            </div>
          ))}
          <div className="row nowrap claude-hide">
            <select aria-label="Drive" value={drive} onChange={(e) => { setDrive(e.target.value); setFolder(""); }}>
              <option value="">Drive…</option>
              {drives.map((l) => <option key={l.id} value={l.id}>{l.name}</option>)}
            </select>
            <input aria-label="Folder" type="text" list="claude-folders" placeholder="Folder" title="Leave it empty for the whole drive" disabled={!drive} value={folder} onChange={(e) => setFolder(e.target.value.replace(/\\/g, "/"))} />
            <datalist id="claude-folders">{inside.map((f) => <option key={f} value={f} />)}</datalist>
            <button className="btn btn-sm" disabled={busy || checking || !drive} onClick={() => void hide()}>Hide</button>
          </div>
        </div>
      </div>
      {claude && (
        <div className="maint-row">
          <div>
            <div>Connect Claude</div>
            <div className={`small ${state?.error ? "danger" : "muted"}`}>{state?.error ?? (state?.last ? `Claude last asked ${timeAgo(state.last)}` : "Once: copy the sentence, paste it to Claude, then start a new chat there")}</div>
          </div>
          <button className="btn btn-sm" disabled={!state?.program} onClick={() => void copy()}>Copy the sentence</button>
        </div>
      )}
      {claude && sentence && <div className="callout small">{sentence}</div>}
    </div>
  );
}
