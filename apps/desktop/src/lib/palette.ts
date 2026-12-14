/**
 * Palettes (色卡, `AppSettings.palette`, 0.21.1). The ids and values are the frontend's: the backend stores the id
 * as is. Values live in styles/palette.css as `--p-*` roles; this module only picks the id for the window.
 * Mirrored onto `<html data-palette>` (absent for the default) and cached in localStorage, so the next window
 * paints in the right colours before settings arrive.
 */
import { splitModelTier, tierShade } from "./modelTier.ts";

export type PaletteId = "ember" | "aurora" | "graphite";
export const PALETTES: PaletteId[] = ["ember", "aurora", "graphite"];
export const DEFAULT_PALETTE: PaletteId = "ember";

/** Swatches for the picker (dark values; the picker draws them on a dark chip in both themes). */
export const PALETTE_SWATCHES: Record<PaletteId, string[]> = {
  ember: ["#ff6a3d", "#3d8bff", "#9b5cff", "#2fd4c0", "#a6e22e"],
  aurora: ["#ff4fa3", "#22d3ee", "#c6f432", "#ffb020", "#7c6cff"],
  graphite: ["#e8e3d8", "#c8d0dc", "#d8d0e8", "#cfe0dc", "#ff6a3d"],
};

/** Roles a view may colour by. `var(--p-<role>)` in CSS. */
export type PaletteRole = "cost" | "tok" | "quota" | "req" | "speed" | "neu";
export const role = (r: PaletteRole, partner = false) => `var(--p-${r}${partner ? "-2" : ""})`;
/** Colour of the i-th stacked series; `other` for the rest group. */
export const cat = (i: number | "other") => (i === "other" ? "var(--p-cat-other)" : `var(--p-cat-${(i % 8) + 1})`);

/** Colours of series stacked by model: in order, and a model's Fast series takes a tint of its model's colour. */
export function modelCats(keys: readonly string[]): string[] {
  return keys.map((key, i) => {
    if (key === "other") return cat("other");
    const base = keys.indexOf(splitModelTier(key).base);
    return base < 0 || base === i ? cat(i) : tierShade(cat(base), key);
  });
}

const KEY = "tokencup.palette";
export const paletteOf = (id: string | null | undefined): PaletteId => (PALETTES.includes(id as PaletteId) ? (id as PaletteId) : DEFAULT_PALETTE);

export function applyPalette(id: string | null | undefined) {
  const p = paletteOf(id);
  const el = document.documentElement;
  if (p === DEFAULT_PALETTE) delete el.dataset.palette;
  else el.dataset.palette = p;
  try {
    if (p === DEFAULT_PALETTE) localStorage.removeItem(KEY);
    else localStorage.setItem(KEY, p);
  } catch {
    /* ignore */
  }
}
