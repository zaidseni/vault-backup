import type { Location } from "../api";
import { formatBytes, formatCount, timeAgo } from "../format";
import { driveItems } from "../pages/Locations";
import { NEW_DRIVE, PC, type Page, type PlanTab, type Store } from "../store";
import type { UpdateState } from "../updates";
import { useContextMenu } from "./desk";
import { FinishButton } from "./Finish";
import Icon, { kindIcon, type IconName } from "./icons";
import { ShareBar, usedShare } from "./parts";
import { HealthLight, whereNow } from "./ui";

const ORDER = ["vault", "staging", "device", "cloud"];
/** Places in the order of the sidebar: vaults first. */
export const placesOf = (all: Location[]) => all.filter((l) => l.kind !== "ignored").sort((a, b) => ORDER.indexOf(a.kind) - ORDER.indexOf(b.kind) || a.name.localeCompare(b.name));

/** Three pages, the places the files are in, and what is seldom needed at the bottom. */
export default function Side({ store, page, rail, toggle, busy, update }: { store: Store; page: Page; rail: boolean; toggle: () => void; busy: number; update: UpdateState }) {
  const ctx = useContextMenu();
  const { view } = store;
  const nav = (n: IconName, label: string, on: boolean, run: () => void, key: string, count?: string) => (
    <button className={`v-nav ${on ? "on" : ""}`} aria-current={on ? "page" : undefined} title={`${label} (${key})`} onClick={run}>
      <Icon n={n} /><span className="t">{label}</span>{count && <span className="v-count">{count}</span>}
    </button>
  );
  const at = page === "files" ? view.place : null;
  const goTo = (place: string) => store.show({ filter: "all", place, path: null, query: "" });
  return (
    <aside className={`v-side ${rail ? "rail" : ""}`}>
      {ctx.menu}
      <button className="v-plain v-brand" title={`${rail ? "Widen" : "Narrow"} the sidebar (Ctrl+B)`} onClick={toggle}>
        <svg width="28" height="28" viewBox="0 0 28 28" aria-hidden="true"><rect width="28" height="28" rx="8" fill="var(--accent)" /><path d="M8 9l6 11 6-11" fill="none" stroke="var(--on-accent)" strokeWidth="3" strokeLinecap="round" strokeLinejoin="round" /></svg>
        <span className="t">Vault Backup</span>
      </button>
      {nav("home", "Home", page === "home", () => store.go("home"), "Ctrl+1")}
      {nav("files", "Files", page === "files" && at === null, () => store.show({ filter: "all", place: null, path: null, query: "" }), "Ctrl+2")}
      {nav("plan", "Plan", page === "plan", () => store.planPage("map" satisfies PlanTab), "Ctrl+3")}

      <div className="v-side-h"><span className="t">Places</span><button title="Add a drive or folder" aria-label="Add a drive or folder" onClick={() => goTo(NEW_DRIVE)}><Icon n="plus" size={16} /></button></div>
      {placesOf(store.locations).map((l) => {
        const used = usedShare(l);
        const h = store.health[l.id];
        const running = store.scans[l.id] && !store.scans[l.id].done;
        return (
          <button key={l.id} className={`v-place ${l.online ? "" : "off"} ${at === l.id ? "on" : ""}`} title={`${l.name}: ${l.online ? `connected, ${whereNow(l)}` : `away, seen ${timeAgo(l.last_seen)}`}${l.free_bytes != null ? `\n${formatBytes(l.free_bytes)} free` : ""}`} onClick={() => goTo(l.id)} onContextMenu={(e) => ctx.open(e, driveItems(store, l, () => store.details(l.id)))}>
            <Icon n={kindIcon(l.kind)} />
            <span className="t ellipsis">{l.name}</span>
            <span className="t v-dim">{running ? "scan" : !l.online ? "away" : h && (h.light === "red" || h.light === "amber") ? <HealthLight health={h} online /> : ""}</span>
            {used !== null && <span className="t" style={{ gridColumn: "2 / 4" }}><ShareBar parts={[{ n: used, color: l.online ? "accent" : "wait", label: "Used" }, { n: 100 - used, color: "line", label: "Free" }]} /></span>}
          </button>
        );
      })}
      <button className={`v-place ${at === PC ? "on" : ""}`} title="Your own folders on this computer" onClick={() => goTo(PC)}><Icon n="pc" /><span className="t ellipsis">This computer</span></button>

      <div className="v-push">
        {update.phase === "available" && <button className="v-nav" title={`Version ${update.version} is ready to install`} onClick={() => store.go("settings")}><Icon n="update" /><span className="t">Update ready</span></button>}
        {nav("log", "History", page === "activity" || page === "sessions" || page === "changes", () => store.go(busy > 0 ? "activity" : "sessions"), "Ctrl+4", busy > 0 ? formatCount(busy) : undefined)}
        {nav("gear", "Settings", page === "settings", () => store.go("settings"), "Ctrl+5")}
        <FinishButton store={store} compact={rail} />
      </div>
    </aside>
  );
}
