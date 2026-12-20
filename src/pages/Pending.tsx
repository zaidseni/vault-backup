import { useCallback, useEffect, useState } from "react";
import { api, errorText, type Action, type ActionStatus, type FolderVault } from "../api";
import { actionLabel, actionStatusLabel, formatBytes, formatCount, formatDate } from "../format";
import type { Store } from "../store";
import { Empty, KindBadge, OnlineDot, Progress, Stat } from "../components/ui";

const FILTERS: { value: ActionStatus | ""; label: string }[] = [
  { value: "pending", label: "Waiting for decision" },
  { value: "approved", label: "Approved" },
  { value: "rejected", label: "Rejected" },
  { value: "failed", label: "Failed" },
  { value: "done", label: "Done" },
  { value: "", label: "Everything" },
];

export default function Pending({ store }: { store: Store }) {
  const plan = store.plan;
  const vaults = plan?.targets ?? [];
  const [vaultId, setVaultId] = useState<string | null>(store.focusVault ?? vaults[0]?.location_id ?? null);
  const [filter, setFilter] = useState<ActionStatus | "">("pending");
  const [actions, setActions] = useState<Action[]>([]);
  const [busy, setBusy] = useState(false);
  const [assignments, setAssignments] = useState<FolderVault[]>([]);
  const [showAssign, setShowAssign] = useState(false);
  const realVaults = store.locations.filter((l) => l.kind === "vault");

  useEffect(() => {
    api.folderVaults().then(setAssignments).catch(() => setAssignments([]));
  }, [plan]);

  const assign = async (folder: string, locationId: string | null) => {
    setBusy(true);
    try {
      await api.setFolderVault(folder, locationId);
      setAssignments(await api.folderVaults());
      await store.refreshPlan();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };
  const unassigned = assignments.filter((a) => !a.location_id).length;
  const [paused, setPaused] = useState<Set<string>>(new Set());
  const togglePause = async (key: string) => {
    const next = !paused.has(key);
    try {
      await api.pauseOp(key, next);
      setPaused((p) => { const s = new Set(p); if (next) s.add(key); else s.delete(key); return s; });
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  useEffect(() => {
    if (store.focusVault) {
      setVaultId(store.focusVault);
      store.setFocusVault(null);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [store.focusVault]);

  useEffect(() => {
    if (!vaultId && vaults.length) setVaultId(vaults[0].location_id);
  }, [vaults, vaultId]);

  const load = useCallback(async () => {
    if (!vaultId) return setActions([]);
    try {
      setActions(await api.listActions(filter, vaultId));
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  }, [vaultId, filter, store]);

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [vaultId, filter, plan]);

  const act = async (fn: () => Promise<unknown>, after?: string) => {
    setBusy(true);
    try {
      await fn();
      if (after) store.toast(after, "success");
      await store.refreshPlan();
      await load();
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  const vault = vaults.find((v) => v.location_id === vaultId);
  const live = vaultId ? store.applies[vaultId] : undefined;
  const applying = live && !live.done;

  return (
    <div className="page">
      <header className="page-head row-between">
        <div>
          <h1>Pending changes</h1>
          <p className="muted">
            What has to happen on each drive so every file in a "to Backup" folder reaches one vault, up to date, with no two vaults holding the same file. New files go to the staging drive first; you choose which vault each folder lives on. Nothing is touched until you approve it.
          </p>
        </div>
        <div className="row">
          <button className="btn" disabled={busy} onClick={() => setShowAssign((v) => !v)}>{showAssign ? "Hide vault assignment" : `Vault assignment${unassigned && realVaults.length > 1 ? ` (${unassigned} unassigned)` : ""}`}</button>
          <button className="btn" disabled={busy} onClick={() => act(() => api.rebuildPlan(), "Plan rebuilt from the catalog")}>Rebuild plan</button>
        </div>
      </header>

      {showAssign && (
        <div className="panel">
          <h3 style={{ margin: 0 }}>Which vault each folder lives on</h3>
          <p className="small muted">Files from a folder go to its assigned vault. Unassigned folders are suggested by free space, and every proposal still waits for your approval.</p>
          <div className="assign-grid">
            {assignments.map((a) => (
              <label key={a.folder}>
                <span>{a.folder}</span>
                <select value={a.location_id ?? ""} disabled={busy} onChange={(e) => assign(a.folder, e.target.value || null)}>
                  <option value="">Suggest automatically</option>
                  {realVaults.map((v) => <option key={v.id} value={v.id}>{v.name}</option>)}
                </select>
              </label>
            ))}
          </div>
        </div>
      )}

      {plan && (
        <div className="stats">
          <Stat label="Waiting for decision" value={formatCount(plan.pending)} />
          <Stat label="Approved, not applied" value={formatCount(plan.approved)} sub="applied when the vault is connected" />
          <Stat label="Applied so far" value={formatCount(plan.done)} />
        </div>
      )}

      {vaults.length === 0 ? (
        <Empty title="No vault or staging drive yet">Register a vault under <b>Drives & vaults</b> or plug one in and answer the prompt.</Empty>
      ) : (
        <>
          <div className="chips">
            {vaults.map((v) => (
              <button key={v.location_id} className={`chip ${vaultId === v.location_id ? "chip-active" : ""}`} onClick={() => setVaultId(v.location_id)}>
                <OnlineDot online={v.online} /> {v.name} <KindBadge kind={v.kind} /> · {formatCount(v.pending + v.approved)}
              </button>
            ))}
          </div>

          {vault && (
            <div className="panel">
              <div className="row-between">
                <div>
                  <h3 style={{ margin: 0 }}>
                    <OnlineDot online={vault.online} /> {vault.name} <KindBadge kind={vault.kind} />
                  </h3>
                  <div className="small muted">
                    {formatCount(vault.pending)} waiting · {formatCount(vault.approved)} approved · {formatBytes(vault.bytes)}
                    {!vault.online && " · not connected: approved changes run when it is plugged in"}
                  </div>
                </div>
                <div className="row">
                  <button className="btn btn-sm" disabled={busy || !vault.pending} title="Conflicts (vault copy newer) are left for you to decide one by one" onClick={() => act(() => api.decideAll(vault.location_id, "approved"), "All proposals approved (conflicts left for you)")}>Approve all</button>
                  <button className="btn btn-sm btn-ghost" disabled={busy || !vault.pending} onClick={() => act(() => api.decideAll(vault.location_id, "rejected"), "All proposals rejected")}>Reject all</button>
                  {applying ? (
                    <>
                      <button className="btn btn-sm" onClick={() => togglePause(`apply:${vault.location_id}`)}>{paused.has(`apply:${vault.location_id}`) ? "Resume" : "Pause"}</button>
                      <button className="btn btn-sm btn-danger" onClick={() => api.cancelOp(`apply:${vault.location_id}`)}>Stop</button>
                    </>
                  ) : (
                    <button className="btn btn-sm btn-primary" disabled={busy || !vault.online || !vault.approved} title={vault.online ? "" : "Connect the drive first"} onClick={() => act(() => api.applyActions(vault.location_id), `Applying changes on ${vault.name}…`)}>
                      Apply approved
                    </button>
                  )}
                </div>
              </div>
              {applying && (
                <div className="run-live">
                  <div className="row-between small">
                    <span className="accent">Applying {formatCount(live.files_done)} / {formatCount(live.files_total)}</span>
                    <span className="muted">{formatBytes(live.bytes_done)} / {formatBytes(live.bytes_total)}</span>
                  </div>
                  <Progress value={live.bytes_done} total={live.bytes_total} />
                  <div className="small muted ellipsis">{live.current}</div>
                </div>
              )}
            </div>
          )}

          <div className="row-between">
            <div className="segmented">
              {FILTERS.map((f) => (
                <button key={f.value} className={filter === f.value ? "active" : ""} onClick={() => setFilter(f.value)}>{f.label}</button>
              ))}
            </div>
            <span className="small muted">{actions.length} shown</span>
          </div>

          {actions.length === 0 ? (
            <Empty title={filter === "pending" ? "Nothing waiting for this drive" : "Nothing here"}>
              {filter === "pending" && "Plug in a device, scan its to Backup folder, or rebuild the plan."}
            </Empty>
          ) : (
            <table className="table compact">
              <thead>
                <tr>
                  <th>Change</th>
                  <th>File on {vault?.name ?? "the drive"}</th>
                  <th>Why</th>
                  <th className="right">Size</th>
                  <th>Status</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {actions.map((a) => (
                  <tr key={a.id} className={a.status === "rejected" ? "muted" : ""}>
                    <td className="nowrap"><span className={`tag tag-${a.kind}`}>{actionLabel(a.kind)}</span></td>
                    <td className="path-cell">
                      {a.target_rel}
                      {a.kind !== "delete" && a.kind !== "release" && a.source_name && <div className="small muted">from {a.source_name}: {a.source_rel}</div>}
                    </td>
                    <td className="small">{a.reason}{a.note && <div className="muted">{a.note}</div>}</td>
                    <td className="right nowrap">{formatBytes(a.size)}</td>
                    <td className="nowrap small">
                      <span className={`status status-${a.status}`}>{actionStatusLabel(a.status)}</span>
                      {a.status === "done" && <div className="muted">{formatDate(a.updated_at)}</div>}
                    </td>
                    <td className="right nowrap">
                      {a.status === "pending" && a.kind === "conflict" && (
                        <>
                          <button className="btn btn-sm" disabled={busy} title="Leave the vault's newer copy as it is" onClick={() => act(() => api.setActionsStatus([a.id], "rejected"))}>Keep vault's</button>{" "}
                          <button className="btn btn-sm btn-ghost danger" disabled={busy} title="Replace the vault's copy with this one; the vault's copy goes to the trash first" onClick={() => act(() => api.setActionsStatus([a.id], "approved"))}>Replace anyway</button>
                        </>
                      )}
                      {a.status === "pending" && a.kind !== "conflict" && (
                        <>
                          <button className="btn btn-sm" disabled={busy} onClick={() => act(() => api.setActionsStatus([a.id], "approved"))}>Approve</button>{" "}
                          <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => act(() => api.setActionsStatus([a.id], "rejected"))}>Reject</button>
                        </>
                      )}
                      {(a.status === "approved" || a.status === "rejected" || a.status === "failed") && (
                        <button className="btn btn-sm btn-ghost" disabled={busy} onClick={() => act(() => api.setActionsStatus([a.id], "pending"))}>Undo</button>
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          )}
        </>
      )}
    </div>
  );
}
