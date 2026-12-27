import { useCallback, useEffect, useRef, useState } from "react";
import { applyAppearance, applySavedAppearance } from "./theme";
import { api, errorText, type DriveEvent, type DriveHealth, type EjectProgress, type FinishAction, type FinishState, type Job, type JobProgress, type Location, type OpState, type PlanSummary, type Reformat, type ScanProgress, type Suggestion } from "./api";
import { askDisconnect, type Page, type Store, type Toast } from "./store";
import { formatCount } from "./format";
import Prompts, { type Prompt, type PromptInput } from "./components/Prompts";
import { FinishButton, FinishCountdown } from "./components/Finish";
import Dashboard from "./pages/Dashboard";
import Locations from "./pages/Locations";
import Pending from "./pages/Pending";
import Routines from "./pages/Routines";
import Scheduled from "./pages/Scheduled";
import Library from "./pages/Library";
import Computer from "./pages/Computer";
import Settings from "./pages/Settings";
import History from "./pages/History";
import { Safe } from "./components/ui";
import { Strip } from "./components/Work";
import { checkForUpdate, useUpdateState } from "./updates";

/// The sidebar follows the three jobs (Home, Back up, Find), then the
/// supporting pages. A section may hold several pages, shown as tabs.
interface Section {
  id: string;
  label: string;
  icon: string;
  pages: Page[];
  tabs?: { page: Page; label: string }[];
}
const SECTIONS: Section[] = [
  { id: "home", label: "Home", icon: "◫", pages: ["dashboard"] },
  { id: "backup", label: "Back up", icon: "⇄", pages: ["pending", "scheduled", "routines"], tabs: [{ page: "pending", label: "Changes" }, { page: "scheduled", label: "Scheduled" }, { page: "routines", label: "Routines" }] },
  { id: "find", label: "Find", icon: "⌕", pages: ["library"] },
  { id: "drives", label: "Drives", icon: "⛁", pages: ["locations"] },
  { id: "computer", label: "This computer", icon: "▭", pages: ["computer"] },
  { id: "history", label: "History", icon: "◔", pages: ["activity", "sessions", "changes"], tabs: [{ page: "activity", label: "Running now" }, { page: "sessions", label: "Sessions" }, { page: "changes", label: "Change log" }] },
  { id: "settings", label: "Settings", icon: "⚙", pages: ["settings"] },
];
const PAGES: Page[] = SECTIONS.flatMap((s) => s.pages);
const sectionOf = (page: Page): Section => SECTIONS.find((s) => s.pages.includes(page)) ?? SECTIONS[0];

export default function App() {
  const [page, setPage] = useState<Page>("dashboard");
  const [locations, setLocations] = useState<Location[]>([]);
  const [computers, setComputers] = useState<Location[]>([]);
  const [jobs, setJobs] = useState<Job[]>([]);
  const [scans, setScans] = useState<Record<string, ScanProgress>>({});
  const [runs, setRuns] = useState<Record<string, JobProgress>>({});
  const [applies, setApplies] = useState<Record<string, JobProgress>>({});
  const [reformats, setReformats] = useState<Reformat[]>([]);
  const [suggestions, setSuggestions] = useState<Suggestion[]>([]);
  const [fileOps, setFileOps] = useState<Record<string, JobProgress>>({});
  const [fileErrors, setFileErrors] = useState<Record<string, string[]>>({});
  const errorsRef = useRef(fileErrors);
  errorsRef.current = fileErrors;
  const dismissFileOp = useCallback((opId: string) => {
    setFileOps((m) => { const n = { ...m }; delete n[opId]; return n; });
    setFileErrors((m) => { const n = { ...m }; delete n[opId]; return n; });
  }, []);
  const [plan, setPlan] = useState<PlanSummary | null>(null);
  const [opStates, setOpStates] = useState<OpState[]>([]);
  // Timers skip a turn while their last question is unanswered: on a busy
  // drive they would pile up.
  const asking = useRef({ all: 0, ops: 0 });
  const refreshOps = useCallback(() => {
    asking.current.ops++;
    return api.opStates().then(setOpStates).catch(() => {}).finally(() => { asking.current.ops--; });
  }, []);
  const setPaused = useCallback(async (opId: string, paused: boolean) => {
    try {
      await api.pauseOp(opId, paused);
    } catch (e) {
      toast(errorText(e), "error");
    }
    await refreshOps();
  }, [refreshOps]); // eslint-disable-line react-hooks/exhaustive-deps
  const [focusVault, setFocusVault] = useState<string | null>(null);
  const [focusDrive, setFocusDrive] = useState<string | null>(null);
  const [focusPath, setFocusPath] = useState<string | null>(null);
  const [focusRoutine, setFocusRoutine] = useState<string | null>(null);
  const [health, setHealth] = useState<Record<string, DriveHealth>>({});
  const checkHealth = useCallback(async (id: string, smart = false, deviceType?: string) => {
    try {
      const h = await api.driveHealth(id, smart, deviceType);
      setHealth((m) => ({ ...m, [id]: h }));
      return h;
    } catch (e) {
      toast(errorText(e), "error");
      return null;
    }
  }, []); // eslint-disable-line react-hooks/exhaustive-deps
  // Health lights follow the drives: re-read (Windows' flag, own evidence;
  // never SMART, which asks for administrator rights) when one comes or goes.
  const healthKey = locations.filter((l) => l.kind !== "ignored").map((l) => `${l.id}:${l.online ? 1 : 0}`).join(",");
  useEffect(() => {
    if (!healthKey) return;
    let live = true;
    (async () => {
      for (const id of healthKey.split(",").map((k) => k.split(":")[0])) {
        if (!live) return;
        try {
          const h = await api.driveHealth(id, false);
          if (live) setHealth((m) => ({ ...m, [id]: h }));
        } catch {
          // a drive removed meanwhile; nothing to show
        }
      }
    })();
    return () => { live = false; };
  }, [healthKey]);
  const [collapsed, setCollapsed] = useState(() => localStorage.getItem("vb-sidebar") === "collapsed");
  const toggleSidebar = useCallback(() => setCollapsed((c) => {
    localStorage.setItem("vb-sidebar", c ? "open" : "collapsed");
    return !c;
  }), []);
  // Keyboard layer (Windows UX guide: Ctrl+letter and function keys for the
  // frequent commands, shown in the tooltips). Pages pick up the F-keys as
  // window events so the shell needs to know nothing about them.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const inField = !!(e.target as HTMLElement)?.closest?.("input, textarea, select, [contenteditable]");
      if (e.ctrlKey && !e.shiftKey && !e.altKey) {
        const k = e.key.toLowerCase();
        if (k === "b") { e.preventDefault(); toggleSidebar(); return; }
        if (k === "f") { e.preventDefault(); setPage("library"); window.dispatchEvent(new CustomEvent("vb:find")); return; }
        const n = Number(e.key);
        if (n >= 1 && n <= SECTIONS.length) { e.preventDefault(); setPage(SECTIONS[n - 1].pages[0]); return; }
        return;
      }
      if (e.key === "F5") { e.preventDefault(); window.dispatchEvent(new CustomEvent("vb:rescan")); return; }
      if (e.key === "F2" && !inField) { e.preventDefault(); window.dispatchEvent(new CustomEvent("vb:rename")); }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [toggleSidebar]);
  const [loading, setLoading] = useState(true);
  const [toasts, setToasts] = useState<Toast[]>([]);
  const update = useUpdateState();
  useEffect(() => {
    // A quiet look at GitHub a little after start, then once a day.
    const first = window.setTimeout(() => void checkForUpdate(), 15_000);
    const daily = window.setInterval(() => void checkForUpdate(), 24 * 60 * 60 * 1000);
    return () => {
      window.clearTimeout(first);
      window.clearInterval(daily);
    };
  }, []);
  const [prompts, setPrompts] = useState<Prompt[]>([]);
  const nextId = useRef(0);
  const [ejects, setEjects] = useState<Record<string, EjectProgress>>({});
  const ejectsRef = useRef(ejects);
  // An old "safe to unplug" must never be seen on a new eject.
  const clearEject = useCallback((id: string) => {
    const { [id]: _old, ...rest } = ejectsRef.current;
    ejectsRef.current = rest;
    setEjects(rest);
  }, []);

  const toast = useCallback((text: string, kind: Toast["kind"] = "info") => {
    const id = ++nextId.current;
    setToasts((t) => [...t, { id, kind, text }]);
    window.setTimeout(() => setToasts((t) => t.filter((x) => x.id !== id)), kind === "error" ? 9000 : 4500);
  }, []);

  const pushPrompt = useCallback((p: PromptInput) => {
    setPrompts((q) => {
      const dupe = q.some((x) =>
        (x.kind === "unknown-drive" && p.kind === "unknown-drive" && x.mount === p.mount) ||
        (x.kind === "backup-day" && p.kind === "backup-day") ||
        (x.kind === "conflict" && p.kind === "conflict" && x.q.id === p.q.id) ||
        (x.kind === "denied" && p.kind === "denied" && x.d.op_id === p.d.op_id) ||
        (x.kind === "disconnect" && p.kind === "disconnect" && x.locationId === p.locationId),
      );
      if (dupe) return q;
      // The notice after a scan is the only word about those drives.
      const rest = p.kind !== "work-ready" ? q : q.filter((x) => !(
        (x.kind === "work-ready" && x.report.drives.some((d) => p.report.drives.some((n) => n.location_id === d.location_id)))
      ));
      return [...rest, { ...p, id: ++nextId.current } as Prompt];
    });
  }, []);
  const dismiss = useCallback((id: number) => setPrompts((q) => q.filter((p) => p.id !== id)), []);

  const [finish, setFinishState] = useState<FinishState | null>(null);
  const setFinish = useCallback(async (action: FinishAction, force: boolean) => {
    try {
      const s = await api.setFinish(action, force);
      setFinishState(s);
    } catch (e) {
      toast(errorText(e), "error");
    }
  }, [toast]);
  const finishNow = useCallback(() => api.finishNow().catch((e) => toast(errorText(e), "error")), [toast]);
  const showFinishReport = useCallback(() => api.takeFinishReport().then((r) => { if (r) pushPrompt({ kind: "finish-report", r }); }).catch(() => {}), [pushPrompt]);
  useEffect(() => {
    void api.finishState().then(setFinishState).catch(() => {});
    void showFinishReport();
  }, [showFinishReport]);

  const refreshPlan = useCallback(async () => {
    try {
      setPlan(await api.planSummary());
    } catch (e) {
      toast(errorText(e), "error");
    }
  }, [toast]);

  const refreshReformats = useCallback(async () => {
    await api.listReformats().then(setReformats).catch(() => {});
  }, []);

  const refreshSuggestions = useCallback(async () => {
    await api.listSuggestions().then(setSuggestions).catch(() => {});
  }, []);

  const refresh = useCallback(async () => {
    asking.current.all++;
    try {
      const [locs, jbs, pl] = await Promise.all([api.listLocations(), api.listJobs(), api.planSummary()]);
      setLocations(locs.filter((l) => l.kind !== "computer"));
      setComputers(locs.filter((l) => l.kind === "computer"));
      setJobs(jbs);
      setPlan(pl);
      void refreshReformats();
      void refreshSuggestions();
    } catch (e) {
      toast(errorText(e), "error");
    } finally {
      asking.current.all--;
      setLoading(false);
    }
  }, [toast, refreshReformats, refreshSuggestions]);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => { if (!asking.current.all) void refresh(); }, 15000);
    return () => window.clearInterval(timer);
  }, [refresh]);

  // Pause and waiting flags for every page's buttons.
  useEffect(() => {
    void refreshOps();
    const t = window.setInterval(() => { if (!asking.current.ops) void refreshOps(); }, 2000);
    return () => window.clearInterval(t);
  }, [refreshOps]);

  // Conflict questions asked while this window was not listening (opened
  // from the tray, reloaded): fetch them on load and whenever we come back.
  useEffect(() => {
    const ask = () => api.pendingQuestions().then((qs) => qs.forEach((q) => pushPrompt({ kind: "conflict", q }))).catch(() => {});
    ask();
    window.addEventListener("focus", ask);
    return () => window.removeEventListener("focus", ask);
  }, [pushPrompt]);

  // Theme and text size: last used at once, then the saved setting.
  useEffect(() => {
    applySavedAppearance();
    api.getSettings().then((s) => applyAppearance(s.theme, s.ui_scale)).catch(() => {});
  }, []);

  useEffect(() => {
    const unlisteners: (() => void)[] = [];
    // A listener that resolves after this effect was cleaned up (StrictMode
    // mounts twice) is released at once instead of living on and doubling
    // every event.
    let disposed = false;
    const keep = (u: () => void) => { if (disposed) u(); else unlisteners.push(u); };
    void api.onScanProgress((p) => {
      setScans((s) => ({ ...s, [p.location_id]: p }));
      if (p.done) {
        if (p.error) toast(p.error, p.error.includes("cancelled") ? "info" : "error");
        else if (p.location_id === "candidates") toast(`Hashed ${p.files.toLocaleString()} candidate files`, "success");
        else if (p.verified > 0) toast(`Verified: ${p.verified.toLocaleString()} files read back, ${p.mismatches.toLocaleString()} mismatch${p.mismatches === 1 ? "" : "es"}`, p.mismatches > 0 ? "error" : "success");
        else toast(`Scan finished: ${p.files.toLocaleString()} files`, "success");
        void refresh();
        window.setTimeout(() => setScans((s) => {
          const copy = { ...s };
          if (copy[p.location_id]?.done) delete copy[p.location_id];
          return copy;
        }), 4000);
      }
    }).then(keep);
    void api.onJobProgress((p) => {
      setRuns((r) => ({ ...r, [p.job_id]: p }));
      if (p.done) {
        const kind = p.status === "done" ? "success" : p.status === "cancelled" ? "info" : "error";
        toast(`Backup ${p.status.replace(/_/g, " ")}: ${p.copied.toLocaleString()} copied, ${p.skipped.toLocaleString()} unchanged` + (p.failed ? `, ${p.failed} failed` : "") + (p.conflicts ? `, ${p.conflicts} conflicts` : ""), kind);
        void refresh();
        window.setTimeout(() => setRuns((r) => {
          const copy = { ...r };
          if (copy[p.job_id]?.done) delete copy[p.job_id];
          return copy;
        }), 6000);
      }
    }).then(keep);
    void api.onApplyProgress((p) => {
      setApplies((r) => ({ ...r, [p.job_id]: p }));
      if (p.done) {
        const kind = p.status === "done" ? "success" : p.status === "cancelled" ? "info" : "error";
        toast(`Vault changes ${p.status.replace(/_/g, " ")}: ${p.copied.toLocaleString()} copied, ${p.deleted.toLocaleString()} erased` + (p.returned ? `, ${p.returned} no longer valid` : "") + (p.skipped ? `, ${p.skipped} still waiting` : "") + (p.failed ? `, ${p.failed} failed` : ""), kind);
        void refresh();
        window.setTimeout(() => setApplies((r) => {
          const copy = { ...r };
          if (copy[p.job_id]?.done) delete copy[p.job_id];
          return copy;
        }), 6000);
      }
    }).then(keep);
    void api.onDriveEvent((e: DriveEvent) => {
      switch (e.kind) {
        case "unknown":
          pushPrompt({ kind: "unknown-drive", mount: e.mount_point, disk: e.disk });
          break;
        case "formatted":
          if (e.location) pushPrompt({ kind: "formatted-drive", mount: e.mount_point, disk: e.disk, location: e.location });
          break;
        case "attached":
          if (e.location) {
            clearEject(e.location.id);
            const back = e.location.id;
            const at = e.location.root_path.toLowerCase();
            // Known after all: the question what it is goes away too.
            setPrompts((q) => q.filter((p) => !(p.kind === "disconnect" && p.locationId === back) && !((p.kind === "unknown-drive" || p.kind === "formatted-drive") && at.startsWith(p.mount.toLowerCase()))));
            const extra = e.message ? ` (${e.message})` : "";
            switch (e.location.kind) {
              case "vault":
                toast(`${e.location.name} connected. Checking its folders and scanning it.${extra}`, "success");
                break;
              case "staging":
                toast(`Staging drive ${e.location.name} connected. Scanning it.${extra}`, "success");
                break;
              case "cloud":
                toast(`Cloud folder ${e.location.name} is reachable. Scanning it.${extra}`);
                break;
              case "device":
                // What changed on it since last time is on Home when it is read.
                toast(`${e.location.name} connected.${extra}`, "success");
                break;
              default:
                break; // ignored drives: nothing to say
            }
          }
          void refresh();
          break;
        case "detached":
          if (e.location) {
            // Questions about a drive that is gone go with it.
            const gone = e.location.id;
            setPrompts((q) => q.filter((p) => !(p.kind === "work-ready" && (p.report.drives.some((d) => d.location_id === gone) || p.report.targets.includes(gone)))));
            if (e.location.kind !== "ignored" && e.location.kind !== "computer" && ejectsRef.current[e.location.id]?.phase !== "ejected") toast(`${e.location.name} disconnected`);
          }
          void refresh();
          break;
        case "ejected":
          void refresh();
          break;
        case "catalog_corrupt":
          pushPrompt({ kind: "catalog-corrupt", text: e.message ?? "" });
          break;
      }
    }).then(keep);
    void api.onEjectProgress((p) => {
      ejectsRef.current = { ...ejectsRef.current, [p.location_id]: p };
      setEjects(ejectsRef.current);
      // Hidden meanwhile: the outcome brings the dialog back.
      if (p.phase === "ejected" || p.phase === "failed") pushPrompt({ kind: "disconnect", locationId: p.location_id, name: p.drives[0] ?? "the drive", refresh: false, drives: p.drives, ask: false });
      if (p.phase === "cancelled") {
        setPrompts((q) => q.filter((x) => !(x.kind === "disconnect" && x.locationId === p.location_id)));
        toast(p.message);
      }
    }).then(keep);
    void api.onEjectRequest((id) => {
      api.listLocations().then((ls) => {
        const l = ls.find((x) => x.id === id);
        if (l) void askDisconnect({ prompt: pushPrompt, toast, clearEject }, l);
      }).catch((e) => toast(errorText(e), "error"));
    }).then(keep);
    void api.onFinishState(setFinishState).then(keep);
    void api.onFinishReport(() => void showFinishReport()).then(keep);
    void api.onPlanUpdated(setPlan).then(keep);
    void api.onWorkReady((report) => {
      pushPrompt({ kind: "work-ready", report });
    }).then(keep);
    void api.onRecommendation((r) => {
      pushPrompt({ kind: "backup-day", rec: r });
    }).then(keep);
    void api.onDeviceReport((report) => {
      const id = report.location.id;
      void api.folderNews().then((rows) => {
        const n = rows.filter((r) => r.location_id === id && r.what !== "moved").reduce((sum, r) => sum + r.open, 0);
        toast(`${report.location.name}: ${n > 0 ? `${n.toLocaleString()} file${n === 1 ? "" : "s"} changed since last time. See Home.` : "read, nothing new that needs you."}`);
      }).catch(() => {});
    }).then(keep);
    void api.onRuleRun((message) => {
      toast(message, "success");
    }).then(keep);
    void api.onFilesProgress((p) => {
      setFileOps((m) => ({ ...m, [p.job_id]: p }));
      if (p.done && p.job_id.startsWith("format:")) {
        // What is left of it to do is in the list of formats.
        dismissFileOp(p.job_id);
        void refresh();
      } else if (p.done) {
        const text = p.status === "done" ? `${p.moving ? "Moved" : "Copied"} ${p.copied} file${p.copied === 1 ? "" : "s"}` : p.status === "cancelled" ? "Copy stopped" : p.status === "done_with_errors" ? `Copied ${p.copied}, ${p.failed} failed` : "Copy failed";
        toast(text, p.status === "done" ? "success" : p.status === "cancelled" ? "info" : "error");
        // One with something to read stays until it is dismissed.
        if (p.status === "done" || p.status === "cancelled") window.setTimeout(() => { if (!errorsRef.current[p.job_id]) dismissFileOp(p.job_id); }, 6000);
      }
    }).then(keep);
    void api.onReformatsChanged(() => { void refreshReformats(); }).then(keep);
    void api.onSuggestionsChanged(() => { void refreshSuggestions(); }).then(keep);
    void api.onFilesErrors((e) => {
      if (e.op_id.startsWith("format:")) {
        toast(e.errors[e.errors.length - 1], "error");
        return;
      }
      setFileErrors((m) => ({ ...m, [e.op_id]: e.errors }));
    }).then(keep);
    void api.onDeniedFiles((d) => {
      pushPrompt({ kind: "denied", d });
    }).then(keep);
    void api.onConflictQuestion((q) => {
      pushPrompt({ kind: "conflict", q });
    }).then(keep);
    void api.onConflictClosed((id) => {
      setPrompts((list) => list.filter((p) => !(p.kind === "conflict" && p.q.id === id)));
    }).then(keep);
    // The backend's reminder can fire before this window is listening
    // (startup, or the window hidden in the tray): ask once on load too.
    void api.recommendation().then((r) => {
      if (r.backup_day && r.targets.length > 0) pushPrompt({ kind: "backup-day", rec: r });
    }).catch(() => {});
    void api.onNavigate((p) => {
      if ((PAGES as string[]).includes(p)) setPage(p as Page);
    }).then(keep);
    return () => { disposed = true; unlisteners.forEach((u) => u()); };
  }, [refresh, refreshReformats, refreshSuggestions, toast, pushPrompt, clearEject, showFinishReport, dismissFileOp]);

  const store: Store = { locations, computers, ejects, clearEject, jobs, scans, runs, applies, fileOps, fileErrors, dismissFileOp, reformats, refreshReformats, suggestions, refreshSuggestions, opStates, setPaused, finish, setFinish, finishNow, plan, focusVault, setFocusVault, focusDrive, setFocusDrive, focusPath, setFocusPath, focusRoutine, setFocusRoutine, health, checkHealth, loading, refresh, refreshPlan, toast, prompt: pushPrompt, go: setPage };
  const busy =
    Object.values(scans).filter((s) => !s.done).length +
    Object.values(runs).filter((r) => !r.done).length +
    Object.values(applies).filter((r) => !r.done).length +
    Object.values(fileOps).filter((r) => !r.done).length;
  const decided = plan?.approved ?? 0;
  const waiting = plan ? plan.pending + plan.approved : 0;

  return (
    <div className={`shell ${collapsed ? "rail" : ""}`}>
      <aside className={`sidebar ${collapsed ? "collapsed" : ""}`}>
        <div className="brand">
          <button className="brand-mark" title={collapsed ? "Expand the sidebar (Ctrl+B)" : "Collapse the sidebar (Ctrl+B)"} onClick={toggleSidebar}>V</button>
          <div className="brand-text">
            <div className="brand-name">Vault Backup</div>
            <div className="brand-sub">{locations.filter((l) => l.online).length}/{locations.length} drives online</div>
          </div>
        </div>
        <nav>
          {SECTIONS.map((n, i) => (
            <button key={n.id} className={`nav-item ${sectionOf(page).id === n.id ? "active" : ""} ${i === 3 ? "nav-gap" : ""}`} title={`${n.label} (Ctrl+${i + 1})`} onClick={() => setPage(n.pages[0])}>
              <span className="nav-icon">{n.icon}</span>
              <span className="nav-label">{n.label}</span>
              {n.id === "backup" && waiting > 0 && <span className="nav-badge">{waiting > 999 ? "999+" : waiting}</span>}
              {n.id === "history" && busy > 0 && <span className="nav-badge">{busy}</span>}
            </button>
          ))}
        </nav>
        <div className="sidebar-foot">
          {busy > 0 ? <span className="pulse">{busy} operation{busy > 1 ? "s" : ""} running</span>
            : update.phase === "available" ? <button className="link-btn" title="Open Settings to install it" onClick={() => setPage("settings")}>Update {update.version} is ready</button>
            : <span className="muted">Watching for drives</span>}
        </div>
        <FinishButton store={store} compact={collapsed} />
      </aside>
      <main className="content">
        {sectionOf(page).tabs && (
          <div className="section-tabs">
            {sectionOf(page).tabs!.map((t) => (
              <button key={t.page} className={page === t.page ? "active" : ""} onClick={() => setPage(t.page)}>{t.label}{t.page === "scheduled" && decided > 0 ? ` (${formatCount(decided)})` : ""}</button>
            ))}
          </div>
        )}
        <Safe key={page}>
        {page === "dashboard" && <Dashboard store={store} />}
        {page === "locations" && <Locations store={store} />}
        {page === "pending" && <Pending store={store} />}
        {page === "scheduled" && <Scheduled store={store} />}
        {page === "routines" && <Routines store={store} />}
        {page === "library" && <Library store={store} />}
        {page === "computer" && <Computer store={store} />}
        {(page === "activity" || page === "sessions" || page === "changes") && <History store={store} page={page} />}
        {page === "settings" && <Settings store={store} />}
        </Safe>
      </main>
      <Safe><Strip store={store} hidden={page === "activity"} /></Safe>
      <Safe><Prompts prompts={prompts} dismiss={dismiss} store={store} /></Safe>
      <FinishCountdown store={store} />
      <div className="toasts">
        {toasts.map((t) => (
          <div key={t.id} className={`toast toast-${t.kind}`} onClick={() => setToasts((x) => x.filter((y) => y.id !== t.id))}>
            {t.text}
          </div>
        ))}
      </div>
    </div>
  );
}
