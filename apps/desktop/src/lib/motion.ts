// Portions derived from Amicro (https://github.com/Subhan-code/Amicro--Micro-transitions-),
// MIT License — spring presets (registry/lib/presets.ts), useStagger (registry/hooks/use-stagger.ts).
import type { Transition } from "motion/react";

/** Motion tokens. Use these instead of ad-hoc springs. */
export const spring = {
  /** Crisp, ultra-responsive: toggles, pills, hover. */
  snappy: { type: "spring", stiffness: 400, damping: 28, mass: 0.8 },
  /** Playful overshoot: badges, celebratory pops. */
  bouncy: { type: "spring", stiffness: 300, damping: 15, mass: 1 },
  /** Default for layout and entrances. */
  smooth: { type: "spring", stiffness: 220, damping: 24, mass: 1 },
  /** Slow drifts: ambient glows, big numbers settling. */
  gentle: { type: "spring", stiffness: 120, damping: 14, mass: 1 },
  /** High tension: segmented-control slider (CategoryPillBar). */
  stiff: { type: "spring", stiffness: 480, damping: 34, mass: 0.6 },
} as const satisfies Record<string, Transition>;

export const easeOutExpo = [0.16, 1, 0.3, 1] as const;

/** Fade-up entrance used for cards. `i` = stagger index. */
export const fadeUp = {
  // no animated blur: filter animations on every card made page switches janky in WebView2
  hidden: { opacity: 0, y: 12 },
  show: (i: number = 0) => ({
    opacity: 1,
    y: 0,
    transition: { ...spring.smooth, delay: Math.min(i, 6) * 0.04 },
  }),
};

/** Stagger delays (seconds) from the first / last / center / a given index. */
export function staggerDelays(
  count: number,
  { baseDelay = 0, step = 0.05, from = "first" as "first" | "last" | "center" | number } = {},
): number[] {
  const center = from === "center" ? (count - 1) / 2 : from === "last" ? count - 1 : typeof from === "number" ? from : 0;
  return Array.from({ length: count }, (_, i) => {
    const distance = from === "first" ? i : from === "last" ? count - 1 - i : Math.abs(i - center);
    return baseDelay + distance * step;
  });
}
