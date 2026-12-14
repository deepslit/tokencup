import type { WidgetModules, WidgetSettings, WidgetSize } from "@tokencup/contract";

/** Widget module ids (WIDGET-TIERS.md). Kept apart so Settings doesn't pull in the widget chunk. */
export type WidgetModule = "quota" | "cost" | "speed" | "sessions" | "chart" | "resources";

/**
 * What each size can show, in chip order (WIDGET-TIERS.md "Modules per size", 0.15.0). `resources` (0.8.1, one
 * "agent 合计 CPU · 内存" line) is Large only. A module not listed for a size never shows there.
 */
export const SIZE_MODULES: Record<WidgetSize, WidgetModule[]> = {
  compact: ["speed", "sessions", "quota"],
  regular: ["speed", "cost", "quota"],
  expanded: ["speed", "cost", "quota", "sessions", "chart", "resources"],
};

/** Stored hidden lists per size; the legacy `hiddenModules` was the expanded size's while the new field is null. */
function stored(w: WidgetSettings): WidgetModules {
  // A snapshot can predate per-size settings or contain only one size.
  const by = w.hiddenModulesBySize;
  return {
    compact: Array.isArray(by?.compact) ? by.compact : [],
    regular: Array.isArray(by?.regular) ? by.regular : [],
    expanded: Array.isArray(by?.expanded) ? by.expanded : Array.isArray(w.hiddenModules) ? w.hiddenModules : [],
  };
}

/**
 * Modules a size shows. Never empty: a size whose stored list hides everything (an old `hiddenModules` could)
 * keeps its first module on, which is what the chips show too.
 */
export function visibleModules(w: WidgetSettings | undefined, size: WidgetSize): WidgetModule[] {
  const all = SIZE_MODULES[size];
  if (!w) return all;
  const hidden = stored(w)[size];
  const on = all.filter((m) => !hidden.includes(m));
  return on.length ? on : all.slice(0, 1);
}

/** Patch that flips `m` for `size`, or null when it is the last module on (至少保留一个). */
export function toggleModule(w: WidgetSettings, size: WidgetSize, m: WidgetModule): Partial<WidgetSettings> | null {
  if (!SIZE_MODULES[size].includes(m)) return null;
  const on = visibleModules(w, size);
  const show = !on.includes(m);
  if (!show && on.length <= 1) return null;
  const next = new Set(on);
  if (show) next.add(m);
  else next.delete(m);
  const by: WidgetModules = { ...stored(w), [size]: SIZE_MODULES[size].filter((x) => !next.has(x)) };
  // the legacy field keeps mirroring the expanded size, for a backend older than 0.15.0
  return { hiddenModulesBySize: by, hiddenModules: by.expanded };
}
