import { useState } from "react";
import { api, errorText, type FileEntry } from "../api";
import { formatBytes, formatMtime } from "../format";
import { locationById, type Store } from "../store";
import { Empty, OnlineDot } from "../components/ui";

export default function Catalog({ store }: { store: Store }) {
  const [query, setQuery] = useState("");
  const [locationId, setLocationId] = useState("");
  const [results, setResults] = useState<FileEntry[] | null>(null);
  const [busy, setBusy] = useState(false);

  const search = async () => {
    if (!query.trim() && !locationId) return;
    setBusy(true);
    try {
      setResults(await api.searchFiles(query.trim(), locationId || null, 500));
    } catch (e) {
      store.toast(errorText(e), "error");
    } finally {
      setBusy(false);
    }
  };

  const total = store.locations.reduce((a, l) => a + l.file_count, 0);

  return (
    <div className="page">
      <header className="page-head">
        <h1>Catalog</h1>
        <p className="muted">
          Search every file the app has ever scanned, including drives that are unplugged right now. {total.toLocaleString()} files on record.
        </p>
      </header>

      <div className="searchbar">
        <input
          autoFocus
          value={query}
          placeholder="Search by name or folder, e.g. tax 2023 pdf"
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => e.key === "Enter" && search()}
        />
        <select value={locationId} onChange={(e) => setLocationId(e.target.value)}>
          <option value="">All locations</option>
          {store.locations.map((l) => (
            <option key={l.id} value={l.id}>{l.name}{l.online ? "" : " (offline)"}</option>
          ))}
        </select>
        <button className="btn btn-primary" disabled={busy} onClick={search}>{busy ? "Searching…" : "Search"}</button>
      </div>

      {results === null ? (
        total === 0 ? (
          <Empty title="The catalog is empty">Run a scan on a drive under <b>Drives & vaults</b> and its files will show up here.</Empty>
        ) : null
      ) : results.length === 0 ? (
        <Empty title="No matches" />
      ) : (
        <>
          <div className="small muted">{results.length === 500 ? "First 500 matches — narrow your search to see more." : `${results.length} matches`}</div>
          <table className="table">
            <thead>
              <tr>
                <th>Location</th>
                <th>Path</th>
                <th className="right">Size</th>
                <th>Modified</th>
                <th>Checksum</th>
              </tr>
            </thead>
            <tbody>
              {results.map((f) => {
                const loc = locationById(store, f.location_id);
                return (
                  <tr key={f.id}>
                    <td className="nowrap"><OnlineDot online={!!loc?.online} /> {f.location_name}</td>
                    <td className="path-cell" title={`${loc?.root_path ?? ""}\\${f.rel_path}`}>{f.rel_path}</td>
                    <td className="right nowrap">{formatBytes(f.size)}</td>
                    <td className="nowrap">{formatMtime(f.mtime)}</td>
                    <td className="mono small muted">{f.hash ? f.hash.slice(0, 12) : "–"}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </>
      )}
    </div>
  );
}
