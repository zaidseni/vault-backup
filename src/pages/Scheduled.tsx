import { Fragment, useCallback, useEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type ReviewFile, type ReviewFolder, type ScheduledGroup, type ScheduledView } from "../api";
import { formatBytes, formatCount } from "../format";
import { everyChange, locationById, type Store } from "../store";
import { useContextMenu, type MenuItem } from "../components/desk";
import { folderLinks, list, nFiles } from "../components/folders";
import { Empty, PageHead } from "../components/ui";
import { allWork, WorkBar } from "../components/Work";

/* Back up → Scheduled: everything you decided that is not done yet, by what it
   waits for. Every row, and every file in it, can be taken off again; nothing
   on a drive is touched by that. On top, what a scan took back because a file
   is not what it was when you decided. */

const ROWS = 60;
const FILES = 200;
const VERB: Record<string, string> = { duplicate: "Erase copy", delete: "Erase", copy: "Copy", move: "Move", replace: "Update", conflict: "Update", release: "Free space" };
const WHY: Record<string, string> = { changed: "Changed since you decided", in_way: "Another file is in its place", gone: "No longer there", moved: "Moved elsewhere", different: "Not a copy after all", confirm: "Not seen when you decided" };

const at = (drive: string, folder: string) => `${drive} › ${folder || "(top)"}`;
const erases = (f: ReviewFolder) => f.kind === "duplicate" || f.kind === "delete" || f.kind === "release";
const idsOf = (files: ReviewFile[]) => files.flatMap((x) => [x.id, ...x.more]);
const sizeOf = (files: ReviewFile[]) => files.reduce((n, x) => n + x.size, 0);

/** Where the files are taken from, and what happens to them, in words. */
function told(f: ReviewFolder): { from: string; then: string } {
  const p = f.places;
  if (f.kind === "duplicate") {
    const stays = p[f.stays];
    const goes = p.filter((x) => x !== stays && !x.coming);
    if (!stays) return { from: p.map((x) => at(x.name, x.folder)).join(" and "), then: "one copy of each stays" };
    return { from: goes.map((x) => at(x.name, x.folder)).join(" and "), then: `the one in ${at(stays.name, stays.folder)} stays` };
  }
  if (erases(f)) return { from: p[0] ? at(p[0].name, p[0].folder) : "", then: p[1]?.name ? `the one in ${at(p[1].name, p[1].folder)} stays` : "" };
  const from = p.slice(1).map((x) => at(x.name, x.folder)).join(" and ");
  return { from, then: p[0] ? `to ${at(p[0].name, p[0].folder)}` : "" };
}

/** The files of a row that the words fit; the folder itself may fit too. */
function fitting(f: ReviewFolder, words: string[]): ReviewFile[] {
  if (words.length === 0) return f.files;
  const above = f.places.map((p) => `${p.name}/${p.folder}/`).join(" ").toLowerCase();
  return f.files.filter((x) => { const hay = `${above} ${x.name} ${x.names.join(" ")}`.toLowerCase(); return words.every((w) => hay.includes(w)); });
}

function head(g: ScheduledGroup): { title: string; why: string; start: string | null } {
  const scans = g.waits_for !== "" && g.waits_for.split(" and ").every((x) => x.startsWith("a scan of "));
  if (g.by_itself) return { title: g.waits_for ? `By itself, after ${g.waits_for}` : "By itself, when its moment comes", why: "From a routine that acts without asking", start: null };
  if (!g.waits_for) return { title: "Can start now", why: "Its drives are connected and scanned. Each file is checked once more right before", start: "Do it now" };
  if (scans) return { title: `Waits for ${g.waits_for}`, why: "The scan looks whether the files are still what you decided about", start: "Scan and do it" };
  return { title: `Waits for ${g.waits_for}`, why: "When it is connected, the app scans it, checks these files and tells you. You start it", start: null };
}

interface Said { text: string; token: number }

export default function Scheduled({ store }: { store: Store }) {
  const [view, setView] = useState<ScheduledView | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [text, setText] = useState("");
  const [open, setOpen] = useState<string | null>(null);
  const [more, setMore] = useState<Record<string, number>>({});
  const [said, setSaid] = useState<Said | null>(null);
  const ctx = useContextMenu();
  const find = useRef<HTMLInputElement>(null);
  const turn = useRef(0);

  const load = useCallback(async () => {
    const mine = ++turn.current;
    try {
      const v = await api.scheduledView();
      if (mine === turn.current) { setView(v); setFailed(null); }
    } catch (e) {
      if (mine === turn.current) setFailed(errorText(e));
    }
  }, []);
  // Also when a drive comes, goes or was scanned.
  const drives = store.locations.map((l) => `${l.id}${l.online}${l.checked}`).join("|");
  useEffect(() => { void load(); }, [load, store.plan, drives]);
  useEffect(() => {
    const onFind = () => { find.current?.focus(); find.current?.select(); };
    window.addEventListener("vb:find", onFind);
    return () => window.removeEventListener("vb:find", onFind);
  }, []);

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
      await store.refreshPlan();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
    await load();
    setBusy(false);
  };
  const off = (files: ReviewFile[], ask?: string) => run(async () => {
    if (ask && !(await confirm(`Take ${nFiles(files.length)} ${ask} off?\n\nNothing happens to the files. You can undo this.`, { title: "Take off", kind: "info", okLabel: `Take off ${nFiles(files.length)}`, cancelLabel: "Cancel" }))) return;
    const r = await api.scheduledCancel(idsOf(files));
    if (r.changes === 0) return store.toast("Nothing was left to take off: it is done already, or was taken off.", "info");
    setSaid({ token: r.token, text: `${nFiles(files.length)} taken off. Nothing was touched.${r.proposed > 0 ? " What the app had suggested is a suggestion under Changes again." : ""}` });
  });
  const undo = (token: number) => run(async () => {
    const n = await api.scheduledUndo(token);
    setSaid(null);
    store.toast(n > 0 ? "Scheduled again, as it was." : "You decided otherwise about these since; they stay off.", n > 0 ? "success" : "info");
  });
  const start = (files: ReviewFile[]) => run(async () => {
    const r = await api.scheduledStart(idsOf(files));
    if (r.files === 0) store.toast("Nothing here can start any more.", "info");
    else if (r.missing.length > 0) store.toast(`The rest needs ${list(r.missing)}.`, "info");
  });
  const again = (files: ReviewFile[]) => run(() => api.setActionsStatus(idsOf(files), "approved"));

  const words = useMemo(() => text.toLowerCase().split(/\s+/).filter(Boolean), [text]);
  const cut = (folders: ReviewFolder[]) => folders.map((f) => ({ f, files: fitting(f, words) })).filter((x) => x.files.length > 0);
  const groups = (view?.groups ?? []).map((g) => ({ g, key: `${g.by_itself}|${g.waits_for}`, rows: cut(g.folders) })).filter((x) => x.rows.length > 0);
  const trouble = cut(view?.trouble ?? []);
  const total = view ? view.groups.reduce((n, g) => n + g.files, 0) + view.trouble.reduce((n, f) => n + f.files.length, 0) : 0;
  const works = allWork(store).filter((w) => !w.done && w.key.startsWith("apply:"));

  const menu = (e: ReactMouseEvent, f: ReviewFolder, files: ReviewFile[]) => {
    const one = files.length === 1 ? files[0] : null;
    const items: MenuItem[] = f.places.filter((p) => !p.coming && p.name).map((p) => {
      const i = f.places.indexOf(p), leaf = one ? one.names[i] ?? one.name : "";
      const rel = [p.folder, leaf].filter(Boolean).join("/");
      return { label: `Show on ${p.name}`, title: rel || "(top)", disabled: !locationById(store, p.location_id)?.online, onClick: () => void api.revealIn(p.location_id, rel).catch((x) => store.toast(errorText(x), "error")) };
    });
    ctx.open(e, [...items, "-", ...folderLinks(store, f.places[0]?.folder ?? "")]);
  };

  const row = (key: string, f: ReviewFolder, files: ReviewFile[], bad: boolean) => {
    const t = told(f), k = `${key}|${f.key}`, isOpen = open === k;
    const one = files.length === 1 ? files[0] : null;
    const reasons = [...new Set(files.map((x) => (x.status === "failed" ? "Failed" : WHY[x.fault ?? ""] ?? "No longer valid")))];
    const redo = files.filter((x) => x.status === "pending" || x.status === "failed");
    return (
      <Fragment key={k}>
        <div className="sch-row" onContextMenu={(e) => menu(e, f, files)}>
          <button className="sch-what" aria-expanded={isOpen} title={isOpen ? "Hide the files" : "See the files"} onClick={() => setOpen(isOpen ? null : k)}>
            <span className={`chev ${isOpen ? "open" : ""}`}>▶</span>
            <span className={`sch-verb ${erases(f) ? "goes" : ""}`}>{VERB[f.kind] ?? f.kind}</span>
            <span className="sch-text">
              <span className="dup-path"><b>{one ? one.name : nFiles(files.length)}</b> <span className="muted">in</span> {t.from}</span>
              {t.then && <span className="small muted dup-path">{t.then}{f.kind === "duplicate" && f.careful ? ", under another name" : ""}</span>}
              {bad && <span className="small warn" title={[...new Set(files.map((x) => x.note).filter(Boolean))].slice(0, 5).join("\n")}>{reasons.join(", ")}{one?.note ? `: ${one.note}` : ""}</span>}
            </span>
          </button>
          <span className="small muted nowrap">{formatBytes(sizeOf(files))}</span>
          {bad && redo.length > 0 && (f.careful
            ? <button className="btn btn-sm" title="It would write over, or erase, something else than you decided about: look at it under Changes" onClick={() => { everyChange.set(true); store.go("pending"); }}>Look</button>
            : <button className="btn btn-sm" disabled={busy} title="With the files as they are now" onClick={() => void again(redo)}>{redo.every((x) => x.status === "failed") ? "Try again" : "Approve again"}</button>)}
          <button className="btn btn-sm" disabled={busy} title="It will not be done. Nothing happens to the files" onClick={() => void off(files)}>Take off</button>
        </div>
        {isOpen && <Files files={files} bad={bad} busy={busy} f={f} off={(x) => void off([x])} />}
      </Fragment>
    );
  };
  const rows = (key: string, l: { f: ReviewFolder; files: ReviewFile[] }[], bad: boolean) => {
    const max = more[key] ?? ROWS;
    return <>
      {l.slice(0, max).map((x) => row(key, x.f, x.files, bad))}
      {l.length > max && <button className="btn btn-sm btn-ghost" onClick={() => setMore({ ...more, [key]: max + 200 })}>Show more ({formatCount(l.length - max)})</button>}
    </>;
  };

  return (
    <div className="page">
      {ctx.menu}
      <PageHead
        title="Scheduled"
        help={
          <>
            <p>What you decided and is not done yet. When its drives are connected, the app scans them, checks that these files are still the same, and tells you. You start it.</p>
            <p><b>Take off</b> takes a decision back. No file is touched, and it can be undone.</p>
          </>
        }
      >
        {total > 5 && <input ref={find} className="sch-find" type="search" placeholder="Find a file or folder" value={text} onChange={(e) => setText(e.target.value)} />}
      </PageHead>

      {said && (
        <div className="callout dc-said" role="status">
          <span>{said.text}</span>
          <button className="btn btn-sm" disabled={busy} onClick={() => void undo(said.token)}>Undo</button>
          <button className="btn btn-sm btn-ghost dc-close" aria-label="Close" title="Close" onClick={() => setSaid(null)}>✕</button>
        </div>
      )}
      {works.length > 0 && (
        <section className="panel">
          {works.map((w) => (
            <div key={w.key} className="scan-row">
              <span className="name ellipsis" title={w.title}>{w.title}</span>
              <WorkBar w={w} className="grow" />
              <span className="row-end"><button className="btn btn-sm btn-danger" title="What is not done yet stays scheduled" onClick={() => void api.cancelOp(w.key).catch((e) => store.toast(errorText(e), "error"))}>Stop</button></span>
            </div>
          ))}
        </section>
      )}

      {failed ? <div className="small warn">{failed}</div> : !view ? <div className="small muted">Reading…</div>
        : total === 0 ? <Empty title="Nothing is scheduled">What you approve or clean up while a drive is away waits here.</Empty>
        : groups.length === 0 && trouble.length === 0 ? <Empty title="Nothing matches">Clear the search to see all of it.</Empty>
        : (
          <>
            {trouble.length > 0 && (
              <section>
                <div className="section-head">
                  <h2 title="Not done, because a file is not what it was when you decided">Needs another look <span className="muted">· {nFiles(trouble.reduce((n, x) => n + x.files.length, 0))}</span></h2>
                  <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => void off(trouble.flatMap((x) => x.files), "that need another look")}>Take all off…</button>
                </div>
                <div className="sch-list">{rows("!", trouble, true)}</div>
              </section>
            )}
            {groups.map(({ g, key, rows: l }) => {
              const h = head(g), files = l.flatMap((x) => x.files);
              return (
                <section key={key}>
                  <div className="section-head">
                    <h2 title={h.why}>{h.title} <span className="muted">· {nFiles(files.length)}, {formatBytes(sizeOf(files))}</span></h2>
                    <span className="row">
                      <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => void off(files, words.length ? "that the search shows" : "in this list")}>Take all off…</button>
                      {h.start && <button className="btn btn-sm btn-primary" disabled={busy} title="Erased and replaced files go to the drive's trash" onClick={() => void start(files)}>{h.start}</button>}
                    </span>
                  </div>
                  <div className="sch-list">{rows(key, l, false)}</div>
                </section>
              );
            })}
          </>
        )}
    </div>
  );
}

function Files({ files, f, bad, busy, off }: { files: ReviewFile[]; f: ReviewFolder; bad: boolean; busy: boolean; off: (x: ReviewFile) => void }) {
  const [shown, setShown] = useState(FILES);
  /** With another name on the other side: both. */
  const name = (x: ReviewFile) => {
    if (x.names.length === 0) return x.name;
    const stays = f.kind === "duplicate" ? x.stays : erases(f) ? 1 : 0;
    const goes = x.names.filter((_, i) => i !== stays && !f.places[i]?.coming);
    return <>{goes.join(", ")} <span className="muted">{erases(f) ? "· stays as" : "→"}</span> {x.names[stays] ?? ""}</>;
  };
  return (
    <div className="sch-files small">
      {files.slice(0, shown).map((x) => (
        <div key={x.id} className="sch-file">
          <span className="dup-path grow">{name(x)}{bad && files.length > 1 && x.note && <span className="warn"> · {x.note}</span>}</span>
          <span className="muted nowrap">{formatBytes(x.size)}</span>
          {files.length > 1 && <button className="btn btn-sm btn-ghost" disabled={busy} title="Only this file" onClick={() => off(x)}>Take off</button>}
        </div>
      ))}
      {files.length > shown && <button className="link-btn" onClick={() => setShown(shown + 1000)}>{formatCount(files.length - shown)} more files</button>}
    </div>
  );
}
