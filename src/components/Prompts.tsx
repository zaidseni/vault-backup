import { useState } from "react";
import { api, errorText, type DiskInfo, type Location, type LocationKind, type Recommendation } from "../api";
import { describeTarget } from "./Recommendation";
import { formatBytes, formatCount } from "../format";
import type { Store } from "../store";

export type Prompt =
  | { id: number; kind: "unknown-drive"; mount: string; disk: DiskInfo | null }
  | { id: number; kind: "scan-device"; location: Location; message: string | null }
  | { id: number; kind: "vault-plan"; locationId: string; name: string; role: LocationKind; pending: number; approved: number; bytes: number }
  | { id: number; kind: "notice"; title: string; text: string; tone: "info" | "warn" }
  | { id: number; kind: "catalog-corrupt"; text: string }
  | { id: number; kind: "backup-day"; rec: Recommendation };

type DistributiveOmit<T, K extends keyof never> = T extends unknown ? Omit<T, K> : never;
/** A prompt before it is queued (the queue assigns the id). */
export type PromptInput = DistributiveOmit<Prompt, "id">;

export default function Prompts({ prompts, dismiss, store }: { prompts: Prompt[]; dismiss: (id: number) => void; store: Store }) {
  const current = prompts[0];
  if (!current) return null;
  return (
    <div className="modal-backdrop">
      <div className="modal">
        {current.kind === "unknown-drive" && <UnknownDrive p={current} dismiss={dismiss} store={store} />}
        {current.kind === "scan-device" && <ScanDevice p={current} dismiss={dismiss} store={store} />}
        {current.kind === "vault-plan" && <VaultPlanPrompt p={current} dismiss={dismiss} store={store} />}
        {current.kind === "catalog-corrupt" && <CatalogCorrupt p={current} dismiss={dismiss} store={store} />}
        {current.kind === "backup-day" && (
          <>
            <h3>Backup day</h3>
            {current.rec.targets.length === 0 ? (
              <p className="muted">Nothing is waiting: every file the app knows about is on a vault, up to date.</p>
            ) : (
              <>
                <p className="muted">Connect these drives together, then review and approve the pending changes:</p>
                <ul className="rec-list">
                  {current.rec.targets.map((t) => <li key={t.location_id}>{describeTarget(t)}</li>)}
                </ul>
              </>
            )}
            <div className="row-end">
              <button className="btn btn-ghost" onClick={() => dismiss(current.id)}>Later</button>
              <button className="btn btn-primary" onClick={() => { store.go("dashboard"); dismiss(current.id); }}>Open the overview</button>
            </div>
          </>
        )}
        {current.kind === "notice" && (
          <>
            <h3>{current.title}</h3>
            <p className={current.tone === "warn" ? "warn" : ""}>{current.text}</p>
            <div className="row-end">
              <button className="btn btn-primary" onClick={() => dismiss(current.id)}>OK</button>
            </div>
          </>
        )}
        {prompts.length > 1 && <div className="small muted modal-count">{prompts.length - 1} more waiting</div>}
      </div>
    </div>
  );
}

function UnknownDrive({ p, dismiss, store }: { p: Extract<Prompt, { kind: "unknown-drive" }>; dismiss: (id: number) => void; store: Store }) {
  const [name, setName] = useState(p.disk?.name || p.mount.replace(/[\\/]+$/, ""));
  const [busy, setBusy] = useState(false);
  const register = async (kind: LocationKind) => {
    setBusy(true);
    try {
      await api.addLocation(name, kind, p.mount);
      const done: Record<LocationKind, string> = {
        vault: `${name} registered as a vault. Checking its folders and scanning it now.`,
        staging: `${name} registered as the staging drive. Its folders are ready and it is being scanned.`,
        device: `${name} registered. Its "to Backup" folder is ready.`,
        cloud: `${name} registered as a cloud folder.`,
        ignored: `${name} will be ignored from now on.`,
      };
      store.toast(done[kind], kind === "ignored" ? "info" : "success");
      await store.refresh();
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <h3>New drive detected: {p.mount}</h3>
      <p className="muted">
        {p.disk?.name ? `"${p.disk.name}" · ` : ""}
        {p.disk ? `${formatBytes(p.disk.total_bytes)} total, ${formatBytes(p.disk.free_bytes)} free${p.disk.removable ? ", removable" : ""}` : ""}
      </p>
      <label className="field">
        <span>Name</span>
        <input value={name} onChange={(e) => setName(e.target.value)} />
      </label>
      <div className="choice-grid">
        <button className="choice" disabled={busy || !name.trim()} onClick={() => register("vault")}>
          <b>This is a vault</b>
          <span className="small muted">Backups live here. Music, Documents, Pictures, Movies, Videos, Others and Unprocessed are created at its root and a full scan starts.</span>
        </button>
        <button className="choice" disabled={busy || !name.trim()} onClick={() => register("device")}>
          <b>Device to back up</b>
          <span className="small muted">A "to Backup" folder with the same seven folders is created at {p.mount}. Only what you put there is backed up; the rest of the drive is never touched.</span>
        </button>
        <button className="choice" disabled={busy || !name.trim()} onClick={() => register("staging")}>
          <b>Staging drive</b>
          <span className="small muted">Collects new and changed files from your devices so the vaults are written rarely, in batches. The seven folders are created at its root.</span>
        </button>
        <button className="choice" disabled={busy || !name.trim()} onClick={() => register("ignored")}>
          <b>Ignore this drive</b>
          <span className="small muted">Remember it and never ask again. Nothing on it is read or changed. You can give it a role later under Drives & vaults.</span>
        </button>
      </div>
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Decide later</button>
      </div>
    </>
  );
}

function ScanDevice({ p, dismiss, store }: { p: Extract<Prompt, { kind: "scan-device" }>; dismiss: (id: number) => void; store: Store }) {
  const scan = async () => {
    try {
      await api.startScan(p.location.id, false);
    } catch (e) {
      store.toast(errorText(e), "error");
    }
    dismiss(p.id);
  };
  return (
    <>
      <h3>{p.location.name} connected</h3>
      <p className="muted">Its "to Backup" folder is in place{p.message ? ` (${p.message})` : ""}. Scan it now to find files that still need to reach a vault?</p>
      <div className="row-end">
        <button className="btn btn-ghost" onClick={() => dismiss(p.id)}>Later</button>
        <button className="btn btn-primary" onClick={scan}>Scan now</button>
      </div>
    </>
  );
}

function VaultPlanPrompt({ p, dismiss, store }: { p: Extract<Prompt, { kind: "vault-plan" }>; dismiss: (id: number) => void; store: Store }) {
  const [busy, setBusy] = useState(false);
  const review = () => {
    store.setFocusVault(p.locationId);
    store.go("pending");
    dismiss(p.id);
  };
  const approveAll = async () => {
    setBusy(true);
    try {
      await api.decideAll(p.locationId, "approved");
      await api.applyActions(p.locationId);
      store.toast(`Applying changes on ${p.name}…`, "success");
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <h3>{p.name} has changes waiting</h3>
      <p className="muted">
        {formatCount(p.pending)} proposed change{p.pending === 1 ? "" : "s"}
        {p.approved ? ` and ${formatCount(p.approved)} already approved` : ""} ({formatBytes(p.bytes)}) for this {p.role === "staging" ? "staging drive" : p.role === "cloud" ? "cloud folder" : "vault"}. Review them, or approve everything and apply now. Erased and released files go to the drive's trash folder, never straight to deletion.
      </p>
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Later</button>
        <button className="btn" disabled={busy} onClick={review}>Review changes</button>
        <button className="btn btn-primary" disabled={busy} onClick={approveAll}>Approve all & apply</button>
      </div>
    </>
  );
}

function CatalogCorrupt({ p, dismiss, store }: { p: Extract<Prompt, { kind: "catalog-corrupt" }>; dismiss: (id: number) => void; store: Store }) {
  const [busy, setBusy] = useState(false);
  const reset = async () => {
    setBusy(true);
    try {
      await api.resetCatalog();
      store.toast("Catalog reset. Connected drives are being registered again from their markers.", "success");
      await store.refresh();
      dismiss(p.id);
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <h3>The catalog needs a reset</h3>
      <p className="warn">{p.text}</p>
      <p className="muted small">The catalog is only the app's record of what is on your drives; no files on any drive are touched. The damaged file is kept next to the new one.</p>
      <div className="row-end">
        <button className="btn btn-ghost" disabled={busy} onClick={() => dismiss(p.id)}>Later</button>
        <button className="btn btn-primary" disabled={busy} onClick={reset}>{busy ? "Resetting…" : "Reset catalog"}</button>
      </div>
    </>
  );
}
