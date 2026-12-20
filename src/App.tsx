import { useCallback, useEffect, useRef, useState } from "react";
import { api, errorText, type Job, type JobProgress, type Location, type ScanProgress } from "./api";
import type { Page, Store, Toast } from "./store";
import Dashboard from "./pages/Dashboard";
import Locations from "./pages/Locations";
import Jobs from "./pages/Jobs";
import Catalog from "./pages/Catalog";
import Duplicates from "./pages/Duplicates";

const NAV: { page: Page; label: string; icon: string }[] = [
  { page: "dashboard", label: "Overview", icon: "◫" },
  { page: "locations", label: "Drives & vaults", icon: "⛁" },
  { page: "jobs", label: "Backup jobs", icon: "⇄" },
  { page: "catalog", label: "Catalog", icon: "⌕" },
  { page: "duplicates", label: "Duplicates", icon: "≡" },
];

export default function App() {
  const [page, setPage] = useState<Page>("dashboard");
  const [locations, setLocations] = useState<Location[]>([]);
  const [jobs, setJobs] = useState<Job[]>([]);
  const [scans, setScans] = useState<Record<string, ScanProgress>>({});
  const [runs, setRuns] = useState<Record<string, JobProgress>>({});
  const [loading, setLoading] = useState(true);
  const [toasts, setToasts] = useState<Toast[]>([]);
  const toastId = useRef(0);

  const toast = useCallback((text: string, kind: Toast["kind"] = "info") => {
    const id = ++toastId.current;
    setToasts((t) => [...t, { id, kind, text }]);
    window.setTimeout(() => setToasts((t) => t.filter((x) => x.id !== id)), kind === "error" ? 9000 : 4500);
  }, []);

  const refresh = useCallback(async () => {
    try {
      const [locs, jbs] = await Promise.all([api.listLocations(), api.listJobs()]);
      setLocations(locs);
      setJobs(jbs);
    } catch (e) {
      toast(errorText(e), "error");
    } finally {
      setLoading(false);
    }
  }, [toast]);

  useEffect(() => {
    void refresh();
    // Re-check which drives are plugged in every 15 seconds.
    const timer = window.setInterval(() => void refresh(), 15000);
    return () => window.clearInterval(timer);
  }, [refresh]);

  useEffect(() => {
    let unScan: (() => void) | undefined;
    let unJob: (() => void) | undefined;
    void api.onScanProgress((p) => {
      setScans((s) => ({ ...s, [p.location_id]: p }));
      if (p.done) {
        if (p.error) toast(p.error, p.error.includes("cancelled") ? "info" : "error");
        else if (p.location_id === "candidates") toast(`Hashed ${p.files.toLocaleString()} candidate files`, "success");
        else toast(`Scan finished: ${p.files.toLocaleString()} files`, "success");
        void refresh();
        window.setTimeout(
          () =>
            setScans((s) => {
              const copy = { ...s };
              if (copy[p.location_id]?.done) delete copy[p.location_id];
              return copy;
            }),
          4000,
        );
      }
    }).then((u) => (unScan = u));
    void api.onJobProgress((p) => {
      setRuns((r) => ({ ...r, [p.job_id]: p }));
      if (p.done) {
        const kind = p.status === "done" ? "success" : p.status === "cancelled" ? "info" : "error";
        toast(
          `Backup ${p.status.replace(/_/g, " ")}: ${p.copied.toLocaleString()} copied, ${p.skipped.toLocaleString()} unchanged` +
            (p.failed ? `, ${p.failed} failed` : "") +
            (p.conflicts ? `, ${p.conflicts} conflicts` : ""),
          kind,
        );
        void refresh();
        window.setTimeout(
          () =>
            setRuns((r) => {
              const copy = { ...r };
              if (copy[p.job_id]?.done) delete copy[p.job_id];
              return copy;
            }),
          6000,
        );
      }
    }).then((u) => (unJob = u));
    return () => {
      unScan?.();
      unJob?.();
    };
  }, [refresh, toast]);

  const store: Store = { locations, jobs, scans, runs, loading, refresh, toast, go: setPage };
  const busy = Object.values(scans).filter((s) => !s.done).length + Object.values(runs).filter((r) => !r.done).length;

  return (
    <div className="shell">
      <aside className="sidebar">
        <div className="brand">
          <div className="brand-mark">V</div>
          <div>
            <div className="brand-name">Vault Backup</div>
            <div className="brand-sub">{locations.filter((l) => l.online).length}/{locations.length} drives online</div>
          </div>
        </div>
        <nav>
          {NAV.map((n) => (
            <button key={n.page} className={`nav-item ${page === n.page ? "active" : ""}`} onClick={() => setPage(n.page)}>
              <span className="nav-icon">{n.icon}</span>
              {n.label}
              {n.page === "jobs" && busy > 0 && <span className="nav-badge">{busy}</span>}
            </button>
          ))}
        </nav>
        <div className="sidebar-foot">
          {busy > 0 ? <span className="pulse">{busy} operation{busy > 1 ? "s" : ""} running</span> : <span className="muted">Idle</span>}
        </div>
      </aside>
      <main className="content">
        {page === "dashboard" && <Dashboard store={store} />}
        {page === "locations" && <Locations store={store} />}
        {page === "jobs" && <Jobs store={store} />}
        {page === "catalog" && <Catalog store={store} />}
        {page === "duplicates" && <Duplicates store={store} />}
      </main>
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
