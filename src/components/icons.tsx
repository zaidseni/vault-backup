/* Line icons, 24 by 24. */

const P = {
  home: "M3 11 12 4l9 7v9h-6v-6H9v6H3z",
  files: "M3 6h6l2 2h10v11H3z",
  plan: "M4 6h5v4H4zM15 4h5v4h-5zM15 16h5v4h-5zM9 8h3v10h3M12 6h3",
  pc: "M3 5h18v11H3zM9 20h6M12 16v4",
  device: "M8 3h8v5H8zM6 8h12v13H6zM11 5.500v.01M13 5.500v.01",
  staging: "M4 7l8-4 8 4v10l-8 4-8-4zM4 7l8 4 8-4M12 11v10",
  vault: "M4 4h16v16H4zM12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6M17 8v.01",
  cloud: "M7 18a4 4 0 0 1 0-8 5 5 0 0 1 10-1 4.500 4.500 0 0 1 0 9z",
  skip: "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18M6 6l12 12",
  gear: "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6M12 3v3M12 18v3M3 12h3M18 12h3M6 6l2 2M16 16l2 2M18 6l-2 2M8 16l-2 2",
  log: "M12 21a9 9 0 1 0-9-9M3 5v7h7M12 8v5l3 2",
  find: "M11 18a7 7 0 1 0 0-14 7 7 0 0 0 0 14M16 16l5 5",
  warn: "M12 4 2 20h20zM12 10v5M12 17.500v.01",
  two: "M8 8h12v12H8zM4 16V4h12",
  down: "M12 4v11M7 11l5 5 5-5M4 20h16",
  up: "M12 20V8M7 12l5-5 5 5M4 4h16",
  ok: "M4 12l5 5L20 6",
  file: "M6 3h8l5 5v13H6zM14 3v5h5",
  eject: "M12 5l7 9H5zM5 18h14",
  open: "M14 4h6v6M20 4l-9 9M18 14v6H4V6h6",
  clock: "M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18M12 7v5l3 2",
  plug: "M9 3v5M15 3v5M6 8h12v4a6 6 0 0 1-12 0zM12 18v3",
  hand: "M12 3v11M7 9l5 5 5-5M5 20h14",
  shield: "M12 3l8 3v6c0 5-4 8-8 9-4-1-8-4-8-9V6z",
  trash: "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13",
  grip: "M9 6v.01M15 6v.01M9 12v.01M15 12v.01M9 18v.01M15 18v.01",
  plus: "M12 5v14M5 12h14",
  tidy: "M4 6h10M4 12h7M4 18h5M17 5v13M13 14l4 4 4-4",
  idea: "M9 18h6M10 21h4M12 3a6 6 0 0 0-4 10c1 1 1.500 2 1.500 3h5c0-1 .5-2 1.500-3a6 6 0 0 0-4-10",
  space: "M4 20V10M10 20V4M16 20v-7M21 20H3",
  more: "M6 12v.01M12 12v.01M18 12v.01",
  any: "M12 5v14M6 8.500l12 7M18 8.500l-12 7",
  update: "M20 12a8 8 0 1 1-2.500-5.800M20 4v5h-5",
} as const;
export type IconName = keyof typeof P;

export default function Icon({ n, size }: { n: IconName; size?: number }) {
  return <svg className="i" viewBox="0 0 24 24" aria-hidden="true" style={size ? { width: size, height: size } : undefined}><path d={P[n]} /></svg>;
}

export function kindIcon(kind: string | undefined): IconName {
  return kind === "vault" ? "vault" : kind === "cloud" ? "cloud" : kind === "staging" ? "staging" : kind === "computer" ? "pc" : "device";
}
