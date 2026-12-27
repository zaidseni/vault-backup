import { useState } from "react";
import { api, errorText, type SuggestedFile, type Suggestion } from "../api";
import { formatBytes, formatCount, timeAgo } from "../format";
import type { Store } from "../store";
import { Maker } from "./parts";

const files = (n: number) => `${formatCount(n)} file${n === 1 ? "" : "s"}`;
const SHOWN = 500;

/** "Erase 312 files (4.1 GB) on Alpha; the copy on Beta stays": from the app's
 * own record, whatever the title says. */
function what(s: Suggestion): string {
  const n = `${files(s.files)} (${formatBytes(s.bytes)})`;
  const on = s.on.join(", ");
  const other = s.other.join(", ");
  if (s.kind === "erase") return `Erase ${n} on ${on}; ${s.files === 1 ? "the copy" : "the copies"} on ${other} ${s.files === 1 ? "stays" : "stay"}`;
  return `${s.kind === "move" ? "Move" : "Copy"} ${n} from ${on} to ${other}${s.folder ? `: ${s.folder}` : ""}`;
}

/** What Claude or the app suggests, one card each. Agreeing approves it; it
 * still waits under Files, Waiting, until it is started. */
export default function Suggestions({ store, only }: { store: Store; only?: Suggestion["kind"] }) {
  const mine = store.suggestions.filter((s) => !only || s.kind === only);
  const open = mine.filter((s) => s.status === "open");
  const refused = mine.filter((s) => s.status === "declined");
  const [busy, setBusy] = useState(false);
  const [past, setPast] = useState(false);

  const answer = async (s: Suggestion, a: "agree" | "no" | "again") => {
    setBusy(true);
    try {
      const t = await api.answerSuggestion(s.id, a);
      if (a === "agree") store.toast(`${files(t.files)} approved.${t.left_out > 0 ? ` ${formatCount(t.left_out)} left out (${t.why}).` : ""}`, "success");
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      await store.refreshSuggestions();
      setBusy(false);
    }
  };

  return (
    <>
      {open.map((s) => <Card key={s.id} s={s} busy={busy} answer={(a) => void answer(s, a)} />)}
      {refused.length > 0 && (
        <div className="suggest-past small muted">
          <button className="btn btn-sm btn-ghost" aria-expanded={past} title="Claude's suggestions you said no to; Claude cannot suggest the same again" onClick={() => setPast(!past)}>{past ? "Hide" : "Show"} {formatCount(refused.length)} you said no to</button>
          {past && refused.map((s) => (
            <div key={s.id} className="row nowrap">
              <span className="ellipsis" title={what(s)}>{s.title}</span>
              <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => void answer(s, "again")}>Ask me again</button>
            </div>
          ))}
        </div>
      )}
    </>
  );
}

function Card({ s, busy, answer }: { s: Suggestion; busy: boolean; answer: (a: "agree" | "no") => void }) {
  const [rows, setRows] = useState<SuggestedFile[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const show = async () => {
    setError(null);
    if (rows) return setRows(null);
    await api.suggestedFiles(s.id, SHOWN).then(setRows).catch((e) => setError(errorText(e)));
  };
  return (
    <div className="card suggest">
      <div className="card-head">
        <Maker by={s.maker} /><span className="small muted">{timeAgo(s.created_at)}</span>
        <b className="ellipsis" title={s.why}>{s.title}</b>
      </div>
      <div className="small" title={s.why}>
        {what(s)}
        {s.likely > 0 && <span className="muted" title="Same size, and the same beginning and end where known. Both are read in full before anything is erased"> · {s.likely === s.files ? "" : `${formatCount(s.likely)} `}likely the same</span>}
      </div>
      <div className="row">
        <button className="btn btn-sm btn-primary" disabled={busy} title={`Approves them; nothing happens before you start it under Waiting, and it can be undone after`} onClick={() => answer("agree")}>Agree</button>
        <button className="btn btn-sm" disabled={busy} title="Puts it aside; Claude cannot suggest the same again" onClick={() => answer("no")}>No</button>
        <button className="btn btn-sm btn-ghost" aria-expanded={!!rows} onClick={() => void show()}>{rows ? "Hide files" : "Show files"}</button>
      </div>
      {error && <div className="small danger">{error}</div>}
      {rows && (
        <div className="suggest-files small">
          <table className="table">
            <thead><tr><th>{s.kind === "erase" ? "Erase" : "From"}</th><th>{s.kind === "erase" ? "Stays" : "To"}</th><th className="right">Size</th></tr></thead>
            <tbody>
              {rows.map((f) => (
                <tr key={`${f.drive}|${f.rel}`}>
                  <td title={`${f.drive}: ${f.rel}`}><span className="muted">{f.drive}</span> {f.rel}</td>
                  <td title={`${f.other_drive}: ${f.other_rel}`}><span className="muted">{f.other_drive}</span> {f.other_rel}</td>
                  <td className="right">{formatBytes(f.size)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {s.files > rows.length && <div className="muted">The {formatCount(rows.length)} largest of {formatCount(s.files)}</div>}
        </div>
      )}
    </div>
  );
}
