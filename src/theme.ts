/** Appearance: colour theme and text size, applied to the document root.
 *  The last applied values are kept in localStorage so the window opens in
 *  the right theme before the catalog has answered. */

export type Theme = "system" | "dark" | "light";
export const THEMES: { value: Theme; label: string; help: string }[] = [
  { value: "system", label: "Windows setting", help: "Follows the light or dark mode chosen in Windows." },
  { value: "dark", label: "Dark", help: "" },
  { value: "light", label: "Light", help: "" },
];
export const SCALES = [90, 100, 110, 120, 130];

const KEY = "vb-appearance";

export function applyAppearance(theme: string, scale: number) {
  const root = document.documentElement;
  if (theme === "dark" || theme === "light") root.dataset.theme = theme;
  else delete root.dataset.theme;
  const pct = Math.min(130, Math.max(90, Math.round(scale || 100)));
  // The stylesheet is in pixels; zoom scales everything at once.
  (root.style as CSSStyleDeclaration & { zoom?: string }).zoom = pct === 100 ? "" : `${pct}%`;
  try {
    localStorage.setItem(KEY, JSON.stringify({ theme, scale: pct }));
  } catch {
    // storage unavailable: the setting still applies for this session
  }
}

/** Re-apply what was used last time, before the backend answers. */
export function applySavedAppearance() {
  try {
    const raw = localStorage.getItem(KEY);
    if (!raw) return;
    const saved = JSON.parse(raw) as { theme?: string; scale?: number };
    applyAppearance(saved.theme ?? "system", saved.scale ?? 100);
  } catch {
    // ignore a bad value
  }
}
