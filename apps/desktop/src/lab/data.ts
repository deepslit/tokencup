/**
 * Mock data for the dev-only `/lab` gallery (visual pass, 2026-12). Nothing here reads the data source:
 * the lab must look the same in the browser preview and in `pnpm tauri dev`.
 */

export interface LabSlot {
  /** "5h" / "周" */
  label: string;
  /** % of the window LEFT (what the rings show today). */
  left: number;
  /** % predicted to be left at the reset at the current burn rate (BurnForecast); < 0 = runs out first. */
  forecastLeft: number;
  /** ms until the window resets. */
  resetIn: number;
  /** Usage per 10-min bucket since the window opened, 0–1 (dense bar strip; not in the contract yet). */
  burn: number[];
}

export interface LabSub {
  id: string;
  name: string;
  vendor: string;
  color: string;
  slots: [LabSlot, LabSlot];
  /** ms until the tighter slot runs out at the current rate, or null. */
  runOutIn: number | null;
}

const H = 3_600_000;
const M = 60_000;

/** Deterministic pseudo-random burn history (no Math.random: screenshots must be stable). */
function burn(seed: number, n: number, base: number): number[] {
  let x = seed;
  return Array.from({ length: n }, (_, i) => {
    x = (x * 9301 + 49297) % 233280;
    const r = x / 233280;
    const wave = 0.5 + 0.5 * Math.sin(i / 2.3 + seed);
    return Math.max(0.06, Math.min(1, base * (0.45 + 0.55 * wave) + (r - 0.5) * 0.35));
  });
}

export const LAB_SUBS: LabSub[] = [
  {
    id: "claude",
    name: "Claude Max",
    vendor: "anthropic",
    color: "#d97757",
    runOutIn: null,
    slots: [
      { label: "5h", left: 38, forecastLeft: 14, resetIn: H + 47 * M, burn: burn(3, 19, 0.62) },
      { label: "周", left: 71, forecastLeft: 52, resetIn: 76 * H, burn: burn(5, 24, 0.4) },
    ],
  },
  {
    id: "codex",
    name: "ChatGPT Pro",
    vendor: "openai",
    color: "#5a6bff",
    runOutIn: 38 * M,
    slots: [
      { label: "5h", left: 12, forecastLeft: -20, resetIn: 2 * H + 5 * M, burn: burn(11, 17, 0.9) },
      { label: "周", left: 54, forecastLeft: 30, resetIn: 50 * H, burn: burn(7, 24, 0.5) },
    ],
  },
  {
    id: "kimi",
    name: "Kimi",
    vendor: "kimi",
    color: "#1783ff",
    runOutIn: null,
    slots: [
      { label: "5h", left: 86, forecastLeft: 80, resetIn: 3 * H + 12 * M, burn: burn(2, 11, 0.22) },
      { label: "周", left: 93, forecastLeft: 90, resetIn: 120 * H, burn: burn(9, 24, 0.15) },
    ],
  },
];

/** Live tok/s over the last 10 minutes (widget hero bars). */
export const LAB_TPS = burn(21, 30, 0.6).map((v) => Math.round(v * 2400));

/** Cost per hour today, USD (stat tile). */
export const LAB_HOURLY = burn(17, 24, 0.5).map((v, i) => (i < 8 ? v * 0.15 : v * 1.4));

/** Today's cost by model (per-model bars). */
export const LAB_MODELS = [
  { name: "Opus 4.7", usd: 7.85, color: "#d97757" },
  { name: "Sonnet 4.6", usd: 2.4, color: "#e8a27c" },
  { name: "GPT-5.5", usd: 1.62, color: "#5a6bff" },
  { name: "Kimi K3", usd: 0.53, color: "#1783ff" },
];

export const isLowSlot = (s: LabSlot) => s.left < 20 || s.forecastLeft < 0;

/** The vendor colour at `pct` % alpha. */
export const tint = (c: string, pct: number) => `color-mix(in oklab, ${c} ${pct}%, transparent)`;

/** A lighter step of the vendor colour (gradient start). */
export const lighter = (c: string, pct = 55) => `color-mix(in oklab, ${c} ${pct}%, white)`;

export const fillOf = (s: LabSlot, c: string) => (isLowSlot(s) ? "var(--bad)" : c);

export function shortLeft(ms: number): string {
  const m = Math.round(ms / M);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 48) return `${h}h${String(m % 60).padStart(2, "0")}m`;
  return `${Math.floor(h / 24)}d${h % 24}h`;
}

/** Safe id for SVG gradients from React's useId (":r1:" / "«r1»" don't work in url(#…)). */
export const svgId = (id: string) => `g${id.replace(/[^a-zA-Z0-9_-]/g, "")}`;
