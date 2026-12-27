import type { DriveRoom, KeptOn } from "../api";
import { formatBytes, formatCount } from "../format";

/* "Keep on": which drive keeps files that sit on several. The same menu in
   the plan and in Files; a drive that has none yet says whether they fit. */

/** Percent of a vault the app leaves free when it recommends one (keep.rs). */
export const HEADROOM = 15;

export interface Choice { value: string; label: string; disabled?: boolean }

/** The last folder of a path and, where the other path ends in the same one, the first folder up from there that tells them apart. */
export function shortName(path: string, other: string): { name: string; hint: string } {
  const x = path.split("/").reverse(), y = other.split("/").reverse();
  let i = 0;
  while (i < x.length && i < y.length && x[i].toLowerCase() === y[i].toLowerCase()) i++;
  return { name: x[0] || "(root)", hint: i > 0 ? x[i] ?? "" : "" };
}

const share = (free: number, total: number) => Math.max(0, Math.round((free / total) * 100));

/** A drive as a choice, with `need` bytes to copy there first. */
export function driveChoice(r: DriveRoom, need: number): Choice {
  const value = r.location_id;
  if (need === 0) return { value, label: r.name };
  if (r.free_bytes === null) return { value, label: `${r.name}: copy there first` };
  const left = r.free_bytes - r.incoming - need;
  if (left < 0) return { value, label: `${r.name}: ${formatBytes(-left)} short`, disabled: true };
  return { value, label: `${r.name}: copy there, ${r.total_bytes ? `${share(left, r.total_bytes)}%` : formatBytes(left)} left free` };
}

export default function KeepSelect({ value, placeholder, choices, disabled, title, onPick }: { value: string; placeholder: string; choices: Choice[]; disabled: boolean; title?: string; onPick: (value: string) => void }) {
  return (
    <select className="keep-on" aria-label="Keep on" value={choices.some((c) => c.value === value) ? value : ""} disabled={disabled} title={title} onChange={(e) => onPick(e.target.value)}>
      <option value="" disabled hidden>{placeholder}</option>
      {choices.map((c) => <option key={c.value} value={c.value} disabled={c.disabled}>{c.label}</option>)}
    </select>
  );
}

/** What a choice did, for a toast; `next` is where it is approved. */
export function keptText(k: KeptOn, name: string, next: string): { text: string; kind: "success" | "info" } {
  const n = (x: number) => `${formatCount(x)} ${x === 1 ? "file" : "files"}`;
  const parts: string[] = [];
  if (k.files) parts.push(`${name} keeps ${n(k.files)}.`);
  if (k.copies) parts.push(`${n(k.copies)} (${formatBytes(k.bytes)}) to copy to ${name} first; the old ones go to the trash once that is checked.`);
  if (k.blocked) parts.push(`${n(k.blocked)} left as before: another file has the place on ${name}.`);
  if (!parts.length) return { text: "Nothing to change.", kind: "info" };
  return { text: `${parts.join(" ")}${k.files + k.copies > 0 && next ? ` ${next}` : ""}`, kind: k.blocked ? "info" : "success" };
}

/** The vaults and what is free on them, on one line. */
export function Rooms({ rooms }: { rooms: DriveRoom[] }) {
  const known = rooms.filter((r) => r.total_bytes && r.free_bytes !== null);
  if (!known.length) return null;
  return (
    <div className="rooms">
      {known.map((r) => {
        const total = r.total_bytes!, free = r.free_bytes! - r.incoming, tight = free / total < HEADROOM / 100;
        return (
          <span key={r.location_id} className="room" title={`${formatBytes(r.free_bytes!)} free of ${formatBytes(total)}${r.online ? "" : ", when last seen"}${r.incoming ? `\n${formatBytes(r.incoming)} planned to go there` : ""}${tight ? `\nBelow ${HEADROOM}% free: not recommended for keeping more` : ""}\nWhat goes to its trash frees space when the trash is emptied`}>
            <b>{r.name}</b>
            <span className={`room-bar ${tight ? "tight" : ""}`}><i style={{ width: `${100 - share(r.free_bytes!, total)}%` }} /><i className="in" style={{ width: `${Math.min(share(r.free_bytes!, total), (r.incoming / total) * 100)}%` }} /></span>
            <span className={tight ? "warn" : "muted"}>{free < 0 ? `${formatBytes(-free)} short` : `${formatBytes(free)} free`}</span>
          </span>
        );
      })}
    </div>
  );
}
