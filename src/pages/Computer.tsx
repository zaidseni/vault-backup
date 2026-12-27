import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { confirm } from "@tauri-apps/plugin-dialog";
import { api, errorText, type ComputerFolder, type ComputerPick, type ComputerRow, type ComputerStand, type ComputerSums, type ComputerView, type PlannedReport, type TrashBatch } from "../api";
import { onControl, sortBy, Th, useContextMenu, useSort, useWindowed, type MenuItem } from "../components/desk";
import { STANDARD } from "../components/FindBar";
import { Empty, PageHead } from "../components/ui";
import { askEmpty } from "../components/trash";
import { scanWork, WorkBar } from "../components/Work";
import { formatBytes, formatCount, formatMtime, timeAgo } from "../format";
import type { Store } from "../store";

/** The user's own folder, as the backend names it. */
const HOME = "this-computer";
/** Looked at longer ago than this: look again when the page opens. */
const STALE = 10 * 60_000;

const STAND: Record<ComputerStand, { label: string; why: string }> = {
  new: { label: "Not on a vault", why: "No vault has a file with this name, size and date" },
  maybe: { label: "Maybe on a vault", why: "A file on a vault is much like it: same size, but another name or date" },
  planned: { label: "On its way", why: "A copy to a vault is planned, or it is on the staging drive" },
  left: { label: "Stays here", why: "You said it stays on this computer" },
  vault: { label: "On a vault", why: "A vault has a file with the same name, size and date, or the same content" },
};
const STANDS = Object.keys(STAND) as ComputerStand[];

const files = (n: number) => `${formatCount(n)} file${n === 1 ? "" : "s"}`;
const keyOf = (p: ComputerPick) => `${p.location_id}|${p.rel.toLowerCase()}`;
const isNew = (s: ComputerSums) => s.new.files + s.maybe.files > 0;

/** One line of the tree: a chosen folder, or what is in one. */
interface Line {
  key: string;
  depth: number;
  pick: ComputerPick;
  name: string;
  isDir: boolean;
  sums: ComputerSums;
  left: boolean;
  folder?: ComputerFolder;
  row?: ComputerRow;
  /** Ticked with a folder above it. */
  under: boolean;
}

export default function Computer({ store }: { store: Store }) {
  const [view, setView] = useState<ComputerView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [all, setAll] = useState(false);
  const [open, setOpen] = useState<Record<string, ComputerRow[] | null>>({});
  const [ticked, setTicked] = useState<Map<string, Line>>(new Map());
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [trash, setTrash] = useState<{ id: string; batches: TrashBatch[] }[]>([]);
  const menu = useContextMenu();
  // The largest first: they are what is worth deciding about.
  const sorter = useSort("computer", { col: "size", dir: -1 });
  const openRef = useRef(open);
  openRef.current = open;
  const tickedRef = useRef(ticked);
  tickedRef.current = ticked;

  const looking = (view?.location_ids ?? []).filter((id) => store.scans[id] && !store.scans[id].done);
  const load = useCallback(async () => {
    try {
      const v = await api.computerView();
      setView(v);
      setError(null);
      const keys = Object.keys(openRef.current);
      const list = (k: string) => api.computerList(k.slice(0, k.indexOf("|")), k.slice(k.indexOf("|") + 1)).catch(() => []);
      const kids = await Promise.all(keys.map(list));
      // What is ticked counts with today's figures, also in a folder that is
      // closed by now; what is gone is not ticked any more.
      const parent = (l: Line) => `${l.pick.location_id}|${l.pick.rel.slice(0, Math.max(0, l.pick.rel.lastIndexOf("/")))}`;
      const old = [...tickedRef.current.values()];
      const more = [...new Set(old.filter((l) => !l.folder).map(parent))].filter((k) => !keys.includes(k));
      const rows = new Map([...keys.map((k, i) => [k, kids[i]] as const), ...(await Promise.all(more.map(async (k) => [k, await list(k)] as const)))]);
      const now = (l: Line): Line | null => {
        if (l.folder) {
          const f = v.folders.find((f) => keyOf(f) === keyOf(l.pick));
          return f ? { ...l, folder: f, sums: f.sums, left: f.left } : null;
        }
        const r = rows.get(parent(l))?.find((r) => r.rel.toLowerCase() === l.pick.rel.toLowerCase());
        return r ? { ...l, row: r, sums: r.sums, left: r.left } : null;
      };
      setTicked((t) => new Map([...t].flatMap(([k, l]) => { const n = old.includes(l) ? now(l) : l; return n ? [[k, n] as const] : []; })));
      setOpen((o) => ({ ...o, ...Object.fromEntries(keys.map((k, i) => [k, kids[i]] as const).filter(([k]) => k in o)) }));
      void Promise.all(v.location_ids.map(async (id) => ({ id, batches: await api.listTrash(id).catch(() => []) }))).then(setTrash);
      return v;
    } catch (e) {
      setError(errorText(e));
      return null;
    }
  }, []);

  // Again whenever a look ends or the plan moves.
  const changed = `${looking.length}/${store.plan?.pending ?? 0}/${store.plan?.approved ?? 0}/${store.plan?.done ?? 0}`;
  const opened = useRef(false);
  useEffect(() => {
    void load().then((v) => {
      if (!v || opened.current) return;
      opened.current = true;
      if (v.never || !v.looked_at || Date.now() - new Date(v.looked_at).getTime() > STALE) void api.computerLook().catch((e) => store.toast(errorText(e), "error"));
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [changed, load]);

  const act = async (fn: () => Promise<unknown>, keep = false) => {
    setBusy(true);
    try {
      await fn();
      if (!keep) setTicked(new Map());
      await Promise.all([load(), store.refreshPlan()]);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const look = () => act(() => api.computerLook(), true);
  const addFolder = async () => {
    const path = await api.pickFolder("Folder to look at");
    if (path) await act(async () => { await api.computerAddFolder(path); await api.computerLook(); }, true);
  };

  const toggle = async (l: Line) => {
    const id = `${l.pick.location_id}|${l.pick.rel}`;
    if (id in open) return setOpen(({ [id]: _, ...rest }) => rest);
    setOpen((o) => ({ ...o, [id]: null }));
    try {
      const rows = await api.computerList(l.pick.location_id, l.pick.rel);
      setOpen((o) => (id in o ? { ...o, [id]: rows } : o));
    } catch (e) {
      setOpen(({ [id]: _, ...rest }) => rest);
      store.toast(errorText(e), "error");
    }
  };

  const lines = useMemo(() => {
    const out: Line[] = [];
    const add = (l: Omit<Line, "key">, path: string) => {
      const key = `${path}>${keyOf(l.pick)}`;
      out.push({ ...l, key });
      const kids = open[`${l.pick.location_id}|${l.pick.rel}`];
      if (!l.isDir || !kids) return;
      const under = l.under || ticked.has(keyOf(l.pick));
      for (const r of sortBy(kids, sorter.sort, { name: (r) => r.name, size: (r) => (all ? r.sums.all.bytes : r.sums.new.bytes + r.sums.maybe.bytes), when: (r) => r.mtime })) {
        if (!all && !isNew(r.sums)) continue;
        add({ depth: l.depth + 1, pick: { location_id: l.pick.location_id, rel: r.rel }, name: r.name, isDir: r.is_dir, sums: r.sums, left: r.left, row: r, under }, key);
      }
    };
    for (const f of view?.folders ?? []) add({ depth: 0, pick: { location_id: f.location_id, rel: f.rel }, name: f.name, isDir: true, sums: f.sums, left: f.left, folder: f, under: false }, "");
    return out;
  }, [view, open, ticked, all, sorter.sort]);
  const win = useWindowed(lines.length);

  const tick = (l: Line) => setTicked((t) => {
    const n = new Map(t);
    if (!n.delete(keyOf(l.pick))) n.set(keyOf(l.pick), l);
    return n;
  });
  // A pick inside another one counts with it.
  const picked = useMemo(() => [...ticked.values()].filter((l) => ![...ticked.values()].some((o) => o !== l && o.pick.location_id === l.pick.location_id && (o.pick.rel === "" || l.pick.rel.toLowerCase().startsWith(`${o.pick.rel.toLowerCase()}/`)))), [ticked]);
  const sum = useMemo(() => {
    const of = (get: (s: ComputerSums) => { files: number; bytes: number }) => picked.reduce((a, l) => ({ files: a.files + get(l.sums).files, bytes: a.bytes + get(l.sums).bytes }), { files: 0, bytes: 0 });
    // A file left here goes along only when it, or its folder, is picked itself.
    const go = picked.map((l) => [l.sums.new, l.sums.maybe, ...(l.left ? [l.sums.left] : [])]).flat();
    return { go: { files: go.reduce((a, s) => a + s.files, 0), bytes: go.reduce((a, s) => a + s.bytes, 0) }, free: of((s) => s.can_free), all: of((s) => s.all) };
  }, [picked]);
  const picks = picked.map((l) => l.pick);

  const free = async () => {
    const cloud = picked.some((l) => /onedrive|dropbox|google ?drive|icloud|sharepoint|nextcloud/i.test(store.computers.find((c) => c.id === l.pick.location_id)?.root_path + "/" + l.pick.rel));
    const ok = await confirm(
      `Take ${files(sum.free.files)} (${formatBytes(sum.free.bytes)}) off this computer?\n\nThey wait in Files, Waiting, until you start them there. Each file is then compared with its copy on the vault, and goes to this computer's trash. The room comes back when you empty that trash.${cloud ? "\n\nFiles in a cloud folder disappear from the cloud and from your other devices too." : ""}`,
      { title: "Free space", kind: "warning", okLabel: "Plan it", cancelLabel: "Cancel" },
    );
    if (ok) await act(async () => { const r = await api.computerFree(picks); say(r, "to take off this computer"); });
  };
  const say = (r: PlannedReport, what: string) => {
    const parts = [
      r.planned > 0 && `${files(r.planned)} (${formatBytes(r.bytes)}) planned ${what}${r.needs.length ? `; connect ${r.needs.join(" and ")}` : ""}`,
      r.conflicts > 0 && `${formatCount(r.conflicts)} would replace a different file: decide under Plan, Every change`,
      r.skipped.length > 0 && `${formatCount(r.skipped.length)} left out (${r.skipped[0]})`,
      r.short && "there may not be enough room",
    ].filter(Boolean);
    store.toast(parts.length ? `${parts.join(". ")}.` : "Nothing to plan.", r.short || r.skipped.length > 0 ? "error" : "success");
  };

  const context = (l: Line): MenuItem[] => [
    ...(l.isDir ? [{ label: "Open", primary: true, onClick: () => void toggle(l) }] : []),
    { label: "Show in Explorer", onClick: () => void api.revealIn(l.pick.location_id, l.pick.rel).catch((e) => store.toast(errorText(e), "error")) },
    { label: l.left ? "Do not leave it here" : "Leave it here", title: "What stays here is not shown as new any more", onClick: () => void act(() => api.computerLeave([l.pick], !l.left)) },
    ...(l.folder ? ["-" as const,
      { label: l.folder.claude ? "Hide from Claude" : "Let Claude see it", title: "Names, sizes and dates; Claude never reads files", onClick: () => void act(() => api.computerLetClaude(l.pick.location_id, l.pick.rel, !l.folder!.claude), true) },
      { label: "Take off this page", title: "The files stay where they are", onClick: () => void takeOff(l.folder!) }] : []),
  ];
  const takeOff = async (f: ComputerFolder) => {
    const ok = f.sums.planned.files === 0 || await confirm(`${files(f.sums.planned.files)} of ${f.name} are on their way to a vault; copies that did not start are called off. The files stay where they are.`, { title: "Take off this page", kind: "warning", okLabel: "Take it off", cancelLabel: "Keep" });
    if (ok) await act(() => api.computerRemoveFolder(f.location_id, f.rel));
  };

  const inTrash = trash.flatMap((t) => t.batches).reduce((a, b) => ({ files: a.files + b.files, bytes: a.bytes + b.bytes }), { files: 0, bytes: 0 });
  const emptyTrash = async () => {
    if (!(await askEmpty(trash.map((t) => t.id), `${files(inTrash.files)} (${formatBytes(inTrash.bytes)}) in this computer's trash`))) return;
    await act(async () => {
      let failed = 0;
      for (const t of trash.filter((t) => t.batches.length > 0)) failed += (await api.purgeTrash(t.id)).failed;
      if (failed > 0) store.toast(`${files(failed)} could not be deleted.`, "error");
    }, true);
  };

  const home = store.computers.find((c) => c.id === HOME)?.root_path ?? "";
  const toBackup = store.locations.find((l) => l.kind === "device" && home !== "" && l.root_path.toLowerCase().startsWith(`${home.toLowerCase()}\\`));
  const makeToBackup = async () => {
    const ok = await confirm(`Make a "to Backup" folder with the standard folders in ${home}?\n\nWhat you put there is planned for its vault without being picked here.`, { title: "to Backup", okLabel: "Make it", cancelLabel: "Cancel" });
    if (ok) await act(async () => { await api.addLocation("to Backup (this computer)", "device", home); await store.refresh(); }, true);
  };

  const s = view?.sums;
  return (
    <div className="page pc">
      <PageHead
        title="This computer"
        help={
          <>
            <p>Your folders, and what in them is not on a vault yet. The app only looks at names, sizes and dates. Nothing is copied, moved or sorted until you pick it.</p>
            <p><b>Back up</b> plans a copy; it waits until the vault is connected. <b>Leave it here</b> hides something from what is new, with everything that comes into it later. <b>Free space</b> takes files off this computer that a vault has, after comparing both.</p>
            <p>☁ marks files that are only in the cloud. They are fetched when they are copied, and need not stay here after it. Unfinished downloads are not listed.</p>
          </>
        }
      >
        <button className="btn btn-sm btn-ghost" onClick={() => void addFolder()} disabled={busy}>Add a folder</button>
        <button className="btn btn-sm" disabled={busy || looking.length > 0} title={view?.looked_at ? `Last looked ${timeAgo(view.looked_at)}` : "Not looked at yet"} onClick={() => void look()}>Look again</button>
      </PageHead>

      {error && <div className="callout warn">{error}</div>}
      {looking.map((id) => <WorkBar key={id} w={scanWork(store, id, store.scans[id])} compact />)}
      {looking.length === 0 && view?.trouble && <div className="callout warn" title={view.trouble}>The last look was not complete. What it did not reach is kept as it was.</div>}

      {s && s.all.files > 0 && (
        <div className="pc-sum">
          <Split sums={s} />
          <div className="pc-legend small">
            {STANDS.filter((k) => s[k].files > 0).map((k) => <span key={k} title={`${STAND[k].why}. ${files(s[k].files)}`}><i className={`pc-dot pc-${k}`} />{STAND[k].label} <b>{formatBytes(s[k].bytes)}</b></span>)}
            {s.cloud.files > 0 && <span className="muted" title={`${files(s.cloud.files)} take no room on this computer`}>☁ {formatBytes(s.cloud.bytes)} only in the cloud</span>}
          </div>
        </div>
      )}

      <div className="row-between">
        <div className="segmented">
          <button className={all ? "" : "active"} onClick={() => setAll(false)}>What is new</button>
          <button className={all ? "active" : ""} onClick={() => setAll(true)}>Everything</button>
        </div>
        <div className="row small">
          {s && s.planned.files > 0 && <button className="btn btn-sm btn-ghost" title="They start under Waiting" onClick={() => store.show({ filter: "wait", place: null })}>{files(s.planned.files)} on their way →</button>}
          {inTrash.files > 0 && <button className="btn btn-sm btn-ghost" disabled={busy} title={`${files(inTrash.files)} taken off this computer; emptying gives the room back`} onClick={() => void emptyTrash()}>Empty trash ({formatBytes(inTrash.bytes)})</button>}
          {home && (toBackup
            ? <button className="btn btn-sm btn-ghost" title="What you put there is planned for its vault without being picked here" onClick={() => void api.revealPath(toBackup.root_path).catch((e) => store.toast(errorText(e), "error"))}>Open “to Backup”</button>
            : <button className="btn btn-sm btn-ghost" disabled={busy} title="A folder for things that should go to a vault without being picked here" onClick={() => void makeToBackup()}>Make a “to Backup” folder</button>)}
        </div>
      </div>

      {view && view.folders.length === 0 ? <Empty title="No folder is looked at">Add one to see what of it is not on a vault.</Empty> : (
        <div className="pc-box" ref={win.box}>
          <table className="table pc-table">
            <thead><tr><Th col="name" s={sorter}>Folder</Th><Th col="size" s={sorter} className="right">{all ? "Size" : "Not on a vault"}</Th><th className="pc-bar-col">Where it stands</th><Th col="when" s={sorter} className="right">Changed</Th></tr></thead>
            <tbody>
              {win.before > 0 && <tr style={{ height: win.before }}><td colSpan={4} /></tr>}
              {lines.slice(win.from, win.to).map((l) => <TreeRow key={l.key} l={l} all={all} on={ticked.has(keyOf(l.pick)) || l.under} open={open[`${l.pick.location_id}|${l.pick.rel}`]} tick={() => tick(l)} toggle={() => void toggle(l)} menu={(e) => menu.open(e, context(l))} />)}
              {win.after > 0 && <tr style={{ height: win.after }}><td colSpan={4} /></tr>}
            </tbody>
          </table>
        </div>
      )}

      {picked.length > 0 && (
        <div className="pc-pick">
          <span><b>{formatCount(picked.length)} picked</b> <span className="muted">{sum.go.files > 0 ? `${files(sum.go.files)}, ${formatBytes(sum.go.bytes)} to back up` : "nothing in it is new"}</span></span>
          <span className="grow" />
          <button className="btn btn-sm btn-ghost" onClick={() => setTicked(new Map())}>Clear</button>
          {sum.free.files > 0 && <button className="btn btn-sm" disabled={busy} title={`${files(sum.free.files)} that a vault has; they go to the trash first`} onClick={() => void free()}>Free {formatBytes(sum.free.bytes)}…</button>}
          {picked.every((l) => l.left)
            ? <button className="btn btn-sm" disabled={busy} onClick={() => void act(() => api.computerLeave(picks, false))}>Do not leave it here</button>
            : <button className="btn btn-sm" disabled={busy} title="Not shown as new any more, nor what comes into it later" onClick={() => void act(() => api.computerLeave(picks, true))}>Leave it here</button>}
          <button className="btn btn-sm btn-primary" disabled={busy || sum.go.files === 0} onClick={() => setAsking(true)}>Back up…</button>
        </div>
      )}
      {asking && <Where store={store} picked={picked} folders={view?.folders ?? []} size={sum.go} close={() => setAsking(false)} go={(vault, folder) => { setAsking(false); void act(async () => { const r = await api.computerBackUp(picks, vault, folder); say(r, `for ${store.locations.find((l) => l.id === vault)?.name ?? "the vault"}`); }); }} />}
      {menu.menu}
    </div>
  );
}

function Split({ sums }: { sums: ComputerSums }) {
  const title = STANDS.filter((k) => sums[k].files > 0).map((k) => `${STAND[k].label}: ${files(sums[k].files)}, ${formatBytes(sums[k].bytes)}`).join("\n");
  return <div className="pc-split" title={title}>{STANDS.filter((k) => sums[k].bytes > 0).map((k) => <i key={k} className={`pc-${k}`} style={{ flexGrow: sums[k].bytes }} />)}</div>;
}

function TreeRow({ l, all, on, open, tick, toggle, menu }: { l: Line; all: boolean; on: boolean; open: ComputerRow[] | null | undefined; tick: () => void; toggle: () => void; menu: (e: React.MouseEvent) => void }) {
  const fresh = { files: l.sums.new.files + l.sums.maybe.files, bytes: l.sums.new.bytes + l.sums.maybe.bytes };
  const cloud = l.sums.cloud.files > 0;
  const tip = l.folder ? `${l.folder.path}${l.folder.inside ? `\nAlso part of ${l.folder.inside}` : ""}` : l.name;
  return (
    <tr data-row className={on ? "on" : ""} onContextMenu={menu} onClick={(e) => { if (!onControl(e)) { if (l.isDir) toggle(); else if (!l.under) tick(); } }}>
      <td>
        <div className="pc-name" style={{ paddingLeft: l.depth * 20 }}>
          <input type="checkbox" checked={on} disabled={l.under || l.folder?.missing} aria-label={`Pick ${l.name}`} title={l.under ? "Picked with its folder" : undefined} onChange={tick} />
          {l.isDir ? <button className={`chev ${open !== undefined ? "open" : ""}`} aria-expanded={open !== undefined} aria-label={`${open !== undefined ? "Close" : "Open"} ${l.name}`} onClick={toggle}>▶</button> : <span className="chev" />}
          <span className={`ellipsis ${l.folder ? "strong" : ""}`} title={tip}>{l.name}</span>
          {cloud && <span className="muted" title={l.isDir ? `${files(l.sums.cloud.files)} (${formatBytes(l.sums.cloud.bytes)}) only in the cloud` : "Only in the cloud; fetched when it is copied"}>☁</span>}
          {l.left && <span className="tag" title={STAND.left.why}>Stays here</span>}
          {l.folder?.claude && <span className="badge badge-claude" title="Claude may see names, sizes and dates here">Claude</span>}
          {l.folder?.missing && <span className="tag tag-dest_newer" title={`${l.folder.path} is not there now; what is on record is kept`}>Not found</span>}
        </div>
      </td>
      <td className="right">{l.isDir
        ? all && l.sums.all.files > 0 ? <span title={`${files(l.sums.all.files)}, ${formatBytes(fresh.bytes)} not on a vault`}>{formatBytes(l.sums.all.bytes)}</span> : fresh.files > 0 ? <span title={files(fresh.files)}>{formatBytes(fresh.bytes)}</span> : <span className="muted">{l.sums.all.files > 0 ? "–" : ""}</span>
        : <span className={fresh.files > 0 ? "" : "muted"}>{formatBytes(l.sums.all.bytes)}</span>}</td>
      <td className="pc-bar-col">{l.isDir ? l.sums.all.files > 0 && <Split sums={l.sums} /> : l.row && <span className="small nowrap" title={[STAND[l.row.stand].why, ...l.row.on].join("\n")}><i className={`pc-dot pc-${l.row.stand}`} />{STAND[l.row.stand].label}</span>}</td>
      <td className="right small muted nowrap">{l.row ? formatMtime(l.row.mtime) : ""}</td>
    </tr>
  );
}

/** Which vault, and which of its folders. */
function Where({ store, picked, folders, size, close, go }: { store: Store; picked: Line[]; folders: ComputerFolder[]; size: { files: number; bytes: number }; close: () => void; go: (vault: string, folder: string) => void }) {
  const vaults = store.locations.filter((l) => l.kind === "vault" && !l.retired_vault);
  const [folder, setFolder] = useState(() => {
    // Of the chosen folders the first pick is in, the innermost says it best.
    const p = picked[0].pick;
    const around = folders.filter((f) => f.location_id === p.location_id && (f.rel === "" || `${p.rel.toLowerCase()}/`.startsWith(`${f.rel.toLowerCase()}/`)));
    return around.sort((a, b) => b.rel.length - a.rel.length)[0]?.goes_to ?? "Unprocessed";
  });
  const [vault, setVault] = useState<string | null>(null);
  const [usual, setUsual] = useState<string | null>(null);
  useEffect(() => { void api.computerUsualVault(folder).then(setUsual).catch(() => setUsual(null)); }, [folder]);
  useEffect(() => {
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") close(); };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [close]);
  const to = vaults.find((v) => v.id === (vault ?? usual)) ?? vaults[0];
  const one = picked.length === 1 ? picked[0].name : null;
  const short = to?.free_bytes != null && to.free_bytes < size.bytes;
  return (
    <div className="modal-backdrop" onMouseDown={(e) => { if (e.target === e.currentTarget) close(); }}>
      <form className="modal pc-where" role="dialog" aria-label="Back up" onSubmit={(e) => { e.preventDefault(); if (to) go(to.id, folder); }}>
        <h3>Back up {files(size.files)}, {formatBytes(size.bytes)}</h3>
        {vaults.length === 0 ? <div className="muted">Add a vault first (+ next to Places).</div> : (
          <>
            <label className="row-between"><span>Folder</span>
              <select value={folder} onChange={(e) => setFolder(e.target.value)}>{STANDARD.map((f) => <option key={f}>{f}</option>)}</select>
            </label>
            <label className="row-between"><span>Vault</span>
              <select value={to?.id ?? ""} onChange={(e) => setVault(e.target.value)}>{vaults.map((v) => <option key={v.id} value={v.id}>{v.name}{v.online ? "" : " (away)"}</option>)}</select>
            </label>
            <div className={`small ${short ? "warn" : "muted"}`}>
              {short ? `${to!.name} had ${formatBytes(to!.free_bytes)} free.` : to?.online ? "Start it in Files, Waiting." : `Waits until ${to?.name} is connected.`}
              {one && picked[0].isDir && one.toLowerCase() !== folder.toLowerCase() ? ` Goes into ${folder} / ${one}.` : ""}
            </div>
          </>
        )}
        <div className="row-end">
          <button type="button" className="btn" onClick={close}>Cancel</button>
          <button className="btn btn-primary" autoFocus disabled={!to}>Plan the copy</button>
        </div>
      </form>
    </div>
  );
}
