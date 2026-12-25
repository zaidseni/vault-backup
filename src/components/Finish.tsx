import { useEffect, type MouseEvent } from "react";
import type { FinishAction, FinishReport, FinishState } from "../api";
import type { Store } from "../store";
import { formatDate } from "../format";
import { useContextMenu, type MenuItem } from "./desk";
import { Progress } from "./ui";

/* "When everything is done": the choice (sidebar and Running now), the
   countdown over the whole window, and the summary shown afterwards. */

const LABEL: Record<FinishAction, string> = { none: "Stay on", sleep: "Sleep", hibernate: "Hibernate", shutdown: "Shut down" };
const DOING: Record<FinishAction, string> = { none: "", sleep: "Going to sleep", hibernate: "Hibernating", shutdown: "Shutting down" };
const DID: Record<FinishAction, string> = { none: "", sleep: "went to sleep", hibernate: "hibernated", shutdown: "shut down" };
const HINT: Record<FinishAction, string> = {
  none: "Nothing happens when the work is done",
  sleep: "Wakes up quickly, uses a little power",
  hibernate: "Off, with your open programs as you left them",
  shutdown: "Off. Waits if another program has unsaved work",
};

/** What the choice is doing now, for the hover text. */
function where(f: FinishState, held: boolean): string {
  if (f.action === "none") return "What the computer does when all scans and backups are done";
  if (held) return "Something is paused or waits for your answer: the computer stays on until that is settled";
  switch (f.phase) {
    case "idle": return "Waits for the next scan or backup, then acts when it is done";
    case "settling": return "Checking that nothing else starts";
    default: return "When all scans and backups are done. One time only; you get a minute to cancel";
  }
}

export function FinishButton({ store, compact = false }: { store: Store; compact?: boolean }) {
  const ctx = useContextMenu();
  const f = store.finish;
  if (!f) return null;
  const on = f.action !== "none";
  const held = on && store.opStates.length > 0 && store.opStates.every((s) => s.paused || s.waiting);
  const open = (e: MouseEvent<HTMLButtonElement>) => {
    const pick = (a: FinishAction): MenuItem => ({ label: LABEL[a], title: HINT[a], key: f.action === a ? "✓" : "", primary: f.action === a, onClick: () => void store.setFinish(a, f.force) });
    const items: MenuItem[] = [pick("none"), "-", ...f.options.map(pick)];
    if (f.action === "shutdown") {
      items.push("-", { label: "Even with unsaved work", key: f.force ? "✓" : "", title: "Closes other programs without asking; what they have not saved is lost", onClick: () => void store.setFinish(f.action, !f.force) });
    }
    ctx.open(e, items, e.currentTarget.getBoundingClientRect());
  };
  return (
    <>
      <button type="button" className={`finish-btn ${on ? "on" : ""} ${held ? "held" : ""} ${compact ? "compact" : ""}`} title={`When done: ${LABEL[f.action].toLowerCase()}\n${where(f, held)}`} aria-label={`When done: ${LABEL[f.action]}`} aria-haspopup="menu" onClick={open}>
        <span className="finish-icon" aria-hidden>⏻</span>
        {!compact && <><span className="finish-text">When done</span><b>{LABEL[f.action]}</b><span className="finish-caret" aria-hidden>▾</span></>}
      </button>
      {ctx.menu}
    </>
  );
}

/** The last minute. Over everything else: this one cannot wait in a queue. */
export function FinishCountdown({ store }: { store: Store }) {
  const f = store.finish;
  const counting = f?.phase === "countdown";
  const { setFinish } = store;
  useEffect(() => {
    if (!counting) return;
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") { e.stopPropagation(); void setFinish("none", false); }
    };
    document.addEventListener("keydown", key, true);
    return () => document.removeEventListener("keydown", key, true);
  }, [counting, setFinish]);
  if (!f || !counting) return null;
  return (
    <div className="modal-backdrop finish-over">
      <div className="modal" role="alertdialog" aria-label={DOING[f.action]}>
        <h3>{DOING[f.action]} in <span className="finish-secs">{f.seconds}</span> s</h3>
        <Progress value={60 - f.seconds} total={60} />
        <Lines lines={f.lines} />
        <div className="row-end">
          <button className="btn btn-ghost" onClick={() => void store.finishNow()}>{LABEL[f.action]} now</button>
          <button className="btn btn-primary" autoFocus title="Esc" onClick={() => void setFinish("none", false)}>Keep it on</button>
        </div>
      </div>
    </div>
  );
}

function Lines({ lines }: { lines: FinishState["lines"] }) {
  if (lines.length === 0) return null;
  return (
    <ul className="finish-lines">
      {lines.map((l) => <li key={l.key} className={l.bad ? "warn" : ""}><span aria-hidden>{l.bad ? "!" : "✓"}</span>{l.text}</li>)}
    </ul>
  );
}

/** Shown when the computer is on again. */
export function FinishSummary({ r, close, store }: { r: FinishReport; close: () => void; store: Store }) {
  return (
    <>
      <h3>{r.error ? "The computer stayed on" : `Work done, computer ${DID[r.action]}`}</h3>
      <p className={r.error ? "warn" : "muted small"}>{r.error ?? formatDate(r.at)}</p>
      <Lines lines={r.lines} />
      <div className="row-end">
        <button className="btn btn-ghost" onClick={() => { store.go("sessions"); close(); }}>Open history</button>
        <button className="btn btn-primary" autoFocus onClick={close}>OK</button>
      </div>
    </>
  );
}
