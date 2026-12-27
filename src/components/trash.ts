import { confirm } from "@tauri-apps/plugin-dialog";
import { api } from "../api";
import { formatCount } from "../format";

/** Asks before the trash of these places (or one batch of it) is emptied, and
    says what is lost with it. `what`: "12 files (3 GB) in the trash of …". */
export async function askEmpty(ids: string[], what: string, stamp?: string): Promise<boolean> {
  // Null when one of them could not be asked: then that is said, not "none".
  const sum = async (f: (id: string) => Promise<number>) => (await Promise.all(ids.map((id) => f(id).catch(() => null)))).reduce<number | null>((a, b) => (a === null || b === null ? null : a + b), 0);
  const [undoable, last] = await Promise.all([sum((id) => api.changesInTrash(id, stamp)), sum((id) => api.lastInTrash(id, stamp))]);
  const final = undoable ?? 0;
  const lines = [
    `Delete ${what} for good? This cannot be undone.`,
    last === null && "It could not be checked whether other copies of these are left. Some may exist only there.",
    last !== null && last > 0 && `Of ${last === 1 ? "one of them" : `${formatCount(last)} of them`} no other copy is on record: ${last === 1 ? "it exists" : "they exist"} only there.`,
    final > 0 && `${formatCount(final)} change${final === 1 ? "" : "s"} in the change log can then no longer be undone.`,
  ].filter(Boolean);
  return confirm(lines.join("\n\n"), { title: "Empty trash", kind: "warning", okLabel: "Delete for good", cancelLabel: "Keep" });
}
