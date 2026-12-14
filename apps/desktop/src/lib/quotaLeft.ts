import type { QuotaWindow } from "@tokencup/contract";

/*
 * How every quota is shown, in one place (like a fuel gauge). Pure: no React, no i18n, so the
 * rules run under `node --test` (quotaLeft.test.ts).
 *
 * 1. The lit part of a ring or bar is what is LEFT; the dim track is what was used. Every ring starts at 12 o'clock
 *    and runs clockwise, every bar runs left to right, and both are full again after a reset.
 * 2. The number is always % left, written "41%" with no "left" / "used" word (aria-labels and tooltips may say it).
 *    Used up: an empty ring and the reset time ("⟳ 2d4h").
 * 3. Colour is tension: the vendor's own colour while there is plenty, a warm colour under LOW_LEFT, red under
 *    CRITICAL_LEFT. These two thresholds are the only ones.
 * 4. One reset per subscription (resetToShow), next to the window it belongs to.
 * 5. Sorting and "the tightest" go by % left, least first (compareLeft).
 * The backend sends `usedPercent` (contract unchanged); this file turns it into what is left.
 */

/** Under this % left a window is low: warm colour. */
export const LOW_LEFT = 20;
/** Under this % left a window is critical: red. */
export const CRITICAL_LEFT = 10;

export type Tension = "ok" | "low" | "critical";

type Used = Pick<QuotaWindow, "usedPercent">;

/** % left of a window, 0..100. */
export const leftOf = (w: Used): number => Math.min(100, Math.max(0, 100 - w.usedPercent));

/** The whole % shown for a window; tension and ties use it too, so the colour always matches the number. */
export const leftShown = (w: Used): number => Math.round(leftOf(w));

/** Used up: what the number shows is 0 %. */
export const isOut = (w: Used): boolean => leftShown(w) <= 0;

/** Tension of a % left (rounded, as shown). */
export function tensionOf(left: number): Tension {
  const p = Math.round(left);
  if (p < CRITICAL_LEFT) return "critical";
  if (p < LOW_LEFT) return "low";
  return "ok";
}

const TENSION_COLOR: Record<Tension, string | null> = { ok: null, low: "var(--warn)", critical: "var(--bad)" };

/** Colour for a % left, or null while there is plenty (the number keeps its ink, the mark its vendor colour). */
export const tensionColor = (left: number): string | null => TENSION_COLOR[tensionOf(left)];

/** Fill of a ring or bar: the vendor colour while there is plenty, the tension colour once low. */
export const markColor = (left: number, vendor: string): string => tensionColor(left) ?? vendor;

/* ---------- windows ---------- */

type Win = Pick<QuotaWindow, "kind" | "label" | "usedPercent" | "resetsAtMs"> & { windowMinutes?: number | null };

const isMainKind = (w: Pick<QuotaWindow, "kind">) => w.kind === "five_hour" || w.kind === "weekly";
const POOL_LABEL = /^(.+?)\s+(5\s*h|weekly)$/i;

/**
 * A window's model pool: `scope`, or (older agy snapshots without it) the label before " 5h" / " weekly"
 * ("Gemini 5h" → "Gemini"). Only for typed 5h / weekly windows: per-model windows such as Claude's "Fable weekly" or
 * agy's "Gemini Argon weekly" arrive as `other` and are not pools.
 */
export const poolOf = (w: Pick<QuotaWindow, "kind" | "label" | "scope">): string | null =>
  w.scope ?? (isMainKind(w) ? (w.label.match(POOL_LABEL)?.[1] ?? null) : null);

/** Per-model limits (Opus / Sonnet weekly, "Fable weekly", "Gemini Argon weekly"): never a slot, never the reset shown. */
export const isPerModel = (w: Pick<QuotaWindow, "kind" | "label">) =>
  w.kind === "weekly_opus" || w.kind === "weekly_sonnet" || (w.kind === "other" && /\bweekly$/i.test(w.label));

const H = 3_600_000;

/** How long one cycle of the window is (ms), 0 when unknown. Breaks ties: the longer window is the one that binds. */
export function periodMs(w: Pick<QuotaWindow, "kind" | "label"> & { windowMinutes?: number | null }): number {
  if (w.windowMinutes) return w.windowMinutes * 60_000;
  switch (w.kind) {
    case "five_hour":
      return 5 * H;
    case "daily":
      return 24 * H;
    case "weekly":
    case "weekly_opus":
    case "weekly_sonnet":
      return 168 * H;
    case "monthly":
      return 720 * H;
  }
  if (/^3\s*h$/i.test(w.label.trim())) return 3 * H;
  if (/weekly$/i.test(w.label)) return 168 * H;
  if (/credit/i.test(w.label)) return 720 * H;
  return 0;
}

/** Least left first; equal (as shown) → the longer window first. For sorting and for "the tightest". */
export const compareLeft = (a: Win, b: Win): number => leftShown(a) - leftShown(b) || periodMs(b) - periodMs(a);

/**
 * The one reset a subscription shows ("⟳ 2d14h"), over all its windows (every model pool's too). Per-model limits
 * and windows without a reset don't count, nor windows whose reset has already passed (stale data: that window has
 * refilled, and its next reset isn't known yet).
 *   1. Some window is used up: when the subscription can be used again, the latest reset among the used-up windows.
 *      (Weekly used up and 5h resets in 30 min: the weekly reset, since the 5h reset doesn't help.)
 *   2. None is used up: the window with the least left; equal → the longer one.
 *      (5h 10 % / weekly 60 % → 5h; 5h 90 % / weekly 15 % → weekly.)
 *   3. One window (GPT Pro: weekly only): that one.
 * Null when no window qualifies.
 */
export function resetToShow<W extends Win>(windows: readonly W[], now: number): W | null {
  const live = windows.filter((w) => !isPerModel(w) && w.resetsAtMs != null && w.resetsAtMs > now);
  if (live.length === 0) return null;
  const out = live.filter(isOut);
  if (out.length) return out.reduce((a, b) => (b.resetsAtMs! > a.resetsAtMs! ? b : a));
  return live.reduce((a, b) => (compareLeft(b, a) < 0 ? b : a));
}
