import { useCallback, useEffect, useState } from "react";
import { api, errorText, type DupResult } from "../api";
import { formatBytes, formatCount } from "../format";
import { locationById, type Store } from "../store";
import { Empty, Help, OnlineDot, Stat } from "../components/ui";

export default function Duplicates({ store }: { store: Store }) {
  const [scope, setScope] = useState<"within" | "all">("within");
  const [data, setData] = useState<DupResult | null>(null);
  const [busy, setBusy] = useState(false);
  const hashing = store.scans["candidates"];
  const hashingLive = hashing && !hashing.done;

  const load = useCallback(async () => {
    setBusy(true);
    try {
      setData(await api.listDuplicates(scope, 200));
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  }, [scope, store]);

  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [scope, hashing?.done]);

  const hashCandidates = async () => {
    try {
      await api.startHashCandidates();
    } catch (e) {
      store.toast(errorText(e), "error");
    }
  };

  return (
    <div className="page">
      <header className="page-head row-between">
        <div>
          <div className="row"><h1>Duplicates</h1><Help>Identical files found by checksum. Only files from a deep scan, or hashed below, can be matched.</Help></div>
        </div>
        <div className="segmented">
          <button className={scope === "within" ? "active" : ""} onClick={() => setScope("within")} title="Copies inside the same drive: real wasted space">Within a drive</button>
          <button className={scope === "all" ? "active" : ""} onClick={() => setScope("all")} title="Also the same file on different drives (your backups)">Across drives</button>
        </div>
      </header>

      {data && (
        <div className="stats">
          <Stat label="Duplicate groups" value={formatCount(data.groups.length)} sub={data.groups.length === 200 ? "showing the 200 largest" : undefined} />
          <Stat label="Space you could free" value={formatBytes(data.total_wasted)} sub={scope === "all" ? "includes intended backup copies" : "keeping one copy of each"} />
          <Stat
            label="Unconfirmed candidates"
            value={formatCount(data.unhashed_candidates)}
            sub={
              data.unhashed_candidates > 0 ? (
                hashingLive ? (
                  <span className="accent">Hashing… {formatCount(hashing.files)} done ({formatBytes(hashing.bytes)})</span>
                ) : (
                  <button className="btn btn-sm" onClick={hashCandidates}>Checksum them now</button>
                )
              ) : (
                "same-size files not yet checksummed"
              )
            }
          />
        </div>
      )}
      {hashingLive && (
        <div className="row-end">
          <button className="btn btn-sm btn-danger" onClick={() => api.cancelOp("hash-candidates")}>Stop hashing</button>
        </div>
      )}

      {busy && !data ? (
        <div className="muted">Loading…</div>
      ) : data && data.groups.length === 0 ? (
        <Empty title="No duplicates found">
          {data.unhashed_candidates > 0
            ? `${formatCount(data.unhashed_candidates)} files share a size with another file but have no checksum yet. Checksum them to find out.`
            : "Run a deep scan on a drive to look for duplicates there."}
        </Empty>
      ) : (
        data && (
          <div className="list">
            {data.groups.map((g) => (
              <div key={g.hash} className="card">
                <div className="card-head">
                  <div className="card-title">{g.entries.length} copies · {formatBytes(g.size)} each</div>
                  <span className="badge badge-warn">{formatBytes(g.wasted_bytes)} wasted</span>
                  <span className="mono small muted">{g.hash.slice(0, 16)}</span>
                </div>
                <ul className="plain">
                  {g.entries.map((e) => {
                    const loc = locationById(store, e.location_id);
                    return (
                      <li key={e.id} className="row small">
                        <OnlineDot online={!!loc?.online} />
                        <span className="strong nowrap">{e.location_name}</span>
                        <span className="path-cell">{e.rel_path}</span>
                      </li>
                    );
                  })}
                </ul>
              </div>
            ))}
          </div>
        )
      )}
    </div>
  );
}
