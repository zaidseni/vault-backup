import { useCallback, useEffect, useState } from "react";
import { api, errorText, type Action, type ActionStatus } from "../api";
import { actionLabel, actionStatusLabel, formatBytes, formatCount, formatDate } from "../format";
import type { Store } from "../store";
import { Empty, OnlineDot, Progress, Stat } from "../components/ui";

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
  const vaults = plan?.vaults ?? [];
  const [vaultId, setVaultId] = useState<string | null>(store.focusVault ?? vaults[0]?.location_id ?? null);
  const [filter, setFilter] = useState<ActionStatus | "">("pending");
  const [actions, setActions] = useState<Action[]>([]);
  const [busy, setBusy] = useState(false);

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
            What has to happen on each vault so every file in a "to Backup" folder is on one vault, up to date, and no two vaults hold the same file. Nothing is touched until you approve it.
          </p>
        </div>
        <button className="btn" disabled={busy} onClick={() => act(() => api.rebuildPlan(), "Plan rebuilt from the catalog")}>Rebuild plan</button>
      </header>

      {plan && (
        <div className="stats">
          <Stat label="Waiting for decision" value={formatCount(plan.pending)} />
          <Stat label="Approved, not applied" value={formatCount(plan.approved)} sub="applied when the vault is connected" />
          <Stat label="Applied so far" value={formatCount(plan.done)} />
        </div>
      )}

      {vaults.length === 0 ? (
        <Empty title="No vaults yet">Register a vault under <b>Drives & vaults</b> or plug one in and answer the prompt.</Empty>
      ) : (
        <>
          <div className="chips">
            {vaults.map((v) => (
              <button key={v.location_id} className={`chip ${vaultId === v.location_id ? "chip-active" : ""}`} onClick={() => setVaultId(v.location_id)}>
                <OnlineDot online={v.online} /> {v.name} · {formatCount(v.pending + v.approved)}
              </button>
            ))}
          </div>

          {vault && (
            <div className="panel">
              <div className="row-between">
                <div>
                  <h3 style={{ margin: 0 }}>
                    <OnlineDot online={vault.online} /> {vault.name}
                  </h3>
                  <div className="small muted">
                    {formatCount(vault.pending)} waiting · {formatCount(vault.approved)} approved · {formatBytes(vault.bytes)}
                    {!vault.online && " · not connected: approved changes run as soon as it is plugged in"}
                  </div>
                </div>
                <div className="row">
                  <button className="btn btn-sm" disabled={busy || !vault.pending} onClick={() => act(() => api.decideAll(vault.location_id, "approved"), "All proposals approved")}>Approve all</button>
                  <button className="btn btn-sm btn-ghost" disabled={busy || !vault.pending} onClick={() => act(() => api.decideAll(vault.location_id, "rejected"), "All proposals rejected")}>Reject all</button>
                  {applying ? (
                    <button className="btn btn-sm btn-danger" onClick={() => api.cancelOp(`apply:${vault.location_id}`)}>Stop</button>
                  ) : (
                    <button className="btn btn-sm btn-primary" disabled={busy || !vault.online || !vault.approved} title={vault.online ? "" : "Connect the vault first"} onClick={() => act(() => api.applyActions(vault.location_id), `Applying changes on ${vault.name}…`)}>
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
            <Empty title={filter === "pending" ? "Nothing waiting for this vault" : "Nothing here"}>
              {filter === "pending" && "Plug in a device, scan its to Backup folder, or rebuild the plan."}
            </Empty>
          ) : (
            <table className="table compact">
              <thead>
                <tr>
                  <th>Change</th>
                  <th>File on {vault?.name ?? "vault"}</th>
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
                      {a.kind !== "delete" && a.source_name && <div className="small muted">from {a.source_name}: {a.source_rel}</div>}
                    </td>
                    <td className="small">{a.reason}{a.note && <div className="muted">{a.note}</div>}</td>
                    <td className="right nowrap">{formatBytes(a.size)}</td>
                    <td className="nowrap small">
                      <span className={`status status-${a.status}`}>{actionStatusLabel(a.status)}</span>
                      {a.status === "done" && <div className="muted">{formatDate(a.updated_at)}</div>}
                    </td>
                    <td className="right nowrap">
                      {a.status === "pending" && (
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
