const UNITS = ["B", "KB", "MB", "GB", "TB", "PB"];

export function formatBytes(n: number | null | undefined): string {
  if (n == null || !Number.isFinite(n)) return "–";
  if (n < 1024) return `${n} B`;
  let v = n;
  let i = 0;
  while (v >= 1024 && i < UNITS.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v < 10 ? v.toFixed(2) : v < 100 ? v.toFixed(1) : Math.round(v)} ${UNITS[i]}`;
}

export function formatCount(n: number | null | undefined): string {
  if (n == null) return "–";
  return n.toLocaleString();
}

export function formatDate(iso: string | null | undefined): string {
  if (!iso) return "never";
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleString(undefined, {
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function formatMtime(secs: number | null | undefined): string {
  if (secs == null) return "–";
  return formatDate(new Date(secs * 1000).toISOString());
}

/** "Sunday 3 January" for a YYYY-MM-DD date. */
export function dayLabel(iso: string): string {
  return new Date(`${iso}T12:00:00`).toLocaleDateString(undefined, { weekday: "long", day: "numeric", month: "long" });
}

export function timeAgo(iso: string | null | undefined): string {
  if (!iso) return "never";
  const then = new Date(iso).getTime();
  if (Number.isNaN(then)) return iso;
  const s = Math.max(0, Math.round((Date.now() - then) / 1000));
  if (s < 60) return "just now";
  const m = Math.round(s / 60);
  if (m < 60) return `${m} min ago`;
  const h = Math.round(m / 60);
  if (h < 48) return `${h} h ago`;
  const d = Math.round(h / 24);
  if (d < 60) return `${d} days ago`;
  return formatDate(iso);
}

export function percent(done: number, total: number): number {
  if (!total || total <= 0) return 0;
  return Math.min(100, Math.max(0, (done / total) * 100));
}

export function statusLabel(status: string): string {
  switch (status) {
    case "done":
      return "Completed";
    case "done_with_errors":
      return "Completed with errors";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Cancelled";
    case "running":
      return "Running";
    default:
      return status;
  }
}

export function diffLabel(status: string): string {
  switch (status) {
    case "dest_newer":
      return "Vault copy is newer";
    case "source_newer":
      return "Source changed";
    case "only_source":
      return "Not backed up yet";
    case "only_dest":
      return "Only in vault";
    case "size_differs":
      return "Size differs";
    default:
      return status;
  }
}

export function actionLabel(kind: string): string {
  switch (kind) {
    case "copy":
      return "Copy";
    case "move":
      return "Move";
    case "replace":
      return "Replace";
    case "delete":
      return "Erase (to trash)";
    case "release":
      return "Release";
    case "conflict":
      return "Vault copy is newer";
    case "mismatch":
      return "Changed on the drive";
    default:
      return kind;
  }
}

export function actionStatusLabel(status: string): string {
  switch (status) {
    case "pending":
      return "Waiting for your decision";
    case "scheduled":
      return "Scheduled";
    case "void":
      return "No longer valid";
    case "approved":
      return "Approved";
    case "rejected":
      return "Rejected";
    case "done":
      return "Done";
    case "failed":
      return "Failed";
    default:
      return status;
  }
}

/** "4 h 20 min left", "12 min left", "under a minute left". */
export function formatEta(secs: number | null | undefined): string {
  if (secs == null || secs < 0) return "";
  if (secs < 60) return "under a minute left";
  const m = Math.round(secs / 60);
  if (m < 60) return `${m} min left`;
  const h = Math.floor(m / 60);
  const rest = m % 60;
  return `${h} h${rest ? ` ${rest} min` : ""} left`;
}

/** Whether a scan is past the listing and reading files, so its bar goes by bytes. */
export function scanReads(phase: string): boolean {
  return phase === "comparing" || phase === "checksumming" || phase === "verifying";
}

/** What a scan is doing right now, in a few words, from its progress report. */
export function scanPhaseText(s: { phase: string; files: number; bytes: number; expected_files: number; hash_done: number; hash_total: number; hash_bytes_done: number; hash_bytes_total: number; rate: number; eta_secs: number | null }, compact = false): string {
  switch (s.phase) {
    case "checksumming":
    case "verifying": {
      const pct = s.hash_bytes_total > 0 ? Math.min(99, Math.floor((s.hash_bytes_done / s.hash_bytes_total) * 100)) : 0;
      const eta = formatEta(s.eta_secs);
      if (compact) return `${s.phase === "verifying" ? "verify" : "checksums"} ${pct}%${eta ? ` · ${eta}` : ""}`;
      return `${s.phase === "verifying" ? "Verifying" : "Checksums"} ${pct}% · ${formatBytes(s.hash_bytes_done)} of ${formatBytes(s.hash_bytes_total)}${s.rate > 0 ? ` · ${formatBytes(s.rate)}/s` : ""}${eta ? ` · ${eta}` : ""}`;
    }
    case "comparing": {
      const pct = s.hash_bytes_total > 0 ? Math.min(99, Math.floor((s.hash_bytes_done / s.hash_bytes_total) * 100)) : 0;
      const eta = formatEta(s.eta_secs);
      const count = compact ? "" : ` · ${formatCount(s.hash_done)} of ${formatCount(s.hash_total)} files`;
      return `${compact ? "duplicates" : "Looking for duplicates"} ${pct}%${count}${eta ? ` · ${eta}` : ""}`;
    }
    case "waiting": return compact ? "waiting to checksum" : "Recorded · waiting its turn to checksum";
    case "writing": return "Updating the record";
    default: {
      const known = s.expected_files > 0;
      const pct = known ? Math.min(99, Math.floor((s.files / s.expected_files) * 100)) : 0;
      if (compact) return known ? `${pct}% · ${formatCount(s.files)} files` : `${formatCount(s.files)} files`;
      return `${known ? `${pct}% · ` : ""}${formatCount(s.files)} files · ${formatBytes(s.bytes)}`;
    }
  }
}
