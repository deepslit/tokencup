import type { NamedCount, WrappedModel } from "@tokencup/contract";

/**
 * Pure helpers for Year Wrapped v2.1 (docs/design/YEAR-WRAPPED.md "v2.1"). No React, no i18n: tested with `node --test`.
 */

/** Capture data (turns, tools, edits) starts after Jan 1: capture pages say "自 X 起". */
export function capturedLate(captureSinceMs: number | null | undefined, year: number): boolean {
  return captureSinceMs != null && captureSinceMs >= new Date(year, 0, 2).getTime();
}

/** More than one device counted: capture numbers (this device only) say "本机". Null from older backends = 1. */
export const multiDevice = (devices: number | null | undefined) => (devices ?? 1) > 1;

/** The top `n` models by cost. The backend caps at 8; older builds returned every model (33 on real data). */
export function topModels(models: readonly WrappedModel[] | null | undefined, n = 8): WrappedModel[] {
  return [...(models ?? [])].sort((a, b) => b.costUsd - a.costUsd || b.requests - a.requests).slice(0, n);
}

export type StaffRole = "main" | "priciest" | "fastest" | "rookie";

/**
 * The AI team: 主力 (most requests), 最贵 (most cost), 最快 (speed), 新人 (latest first use, only with 3+ models).
 * A model that wins several roles gets one card with all of them, so no title is handed to a runner-up.
 */
export function staffPicks(models: readonly WrappedModel[]): { model: WrappedModel; roles: StaffRole[] }[] {
  if (!models.length) return [];
  const best = (f: (m: WrappedModel) => number | null) => {
    let top: WrappedModel | null = null;
    for (const m of models) {
      const v = f(m);
      if (v != null && (top == null || v > (f(top) ?? -Infinity))) top = m;
    }
    return top;
  };
  const picks: [StaffRole, WrappedModel | null][] = [
    ["main", best((m) => m.requests)],
    ["priciest", best((m) => (m.costUsd > 0 ? m.costUsd : null))],
    ["fastest", best((m) => m.speed)],
    ["rookie", models.length >= 3 ? best((m) => m.firstUsedMs) : null],
  ];
  const out: { model: WrappedModel; roles: StaffRole[] }[] = [];
  for (const [role, m] of picks) {
    if (!m) continue;
    const card = out.find((c) => c.model.model === m.model);
    if (card) card.roles.push(role);
    else out.push({ model: m, roles: [role] });
  }
  return out;
}

/** Model debuts: the top `n` models by cost, listed by first use (a vertical list, never a crowded axis). */
export function debuts(models: readonly WrappedModel[] | null | undefined, n = 6): WrappedModel[] {
  return topModels(models, n).sort((a, b) => a.firstUsedMs - b.firstUsedMs);
}

/** Below this a habit or phrase is noise ("说了 14 次"), so it is not shown. */
export const MIN_COUNT = 20;

/** The top habit for "你说的话" ("question" counts questions, not a habit). Null when none reaches MIN_COUNT. */
export function topHabit(habits: readonly NamedCount[]): NamedCount | null {
  const top = habits.filter((h) => h.name !== "question" && h.count >= MIN_COUNT).sort((a, b) => b.count - a.count)[0];
  return top ?? null;
}

/** Phrases worth showing (count ≥ MIN_COUNT), most said first. */
export const phrasesWorth = (phrases: readonly NamedCount[]) => phrases.filter((p) => p.count >= MIN_COUNT).sort((a, b) => b.count - a.count);

/** Shares of a list (top `n`, the rest summed as "other"), 0–1. */
export function shares(rows: readonly NamedCount[], n: number): { name: string; share: number; other?: boolean }[] {
  const total = rows.reduce((a, r) => a + r.count, 0);
  if (total <= 0) return [];
  const sorted = [...rows].sort((a, b) => b.count - a.count);
  const top = sorted.slice(0, n).map((r) => ({ name: r.name, share: r.count / total }));
  const rest = sorted.slice(n).reduce((a, r) => a + r.count, 0);
  return rest > 0 ? [...top, { name: "other", share: rest / total, other: true }] : top;
}

/** A per-active-day average; 0 without active days. */
export const perDay = (total: number, days: number) => (days > 0 ? total / days : 0);

/* ─────────────── data-drawn visuals (v2.1 "Art (decided)") ─────────────── */

/** Days in a calendar year. */
export const daysInYear = (year: number) => Math.round((new Date(year + 1, 0, 1).getTime() - new Date(year, 0, 1).getTime()) / 86_400_000);

/**
 * The year ring: one ray per day (Jan 1 first), length 0–1 on a sqrt scale so one huge day doesn't flatten the rest.
 * `active` counts days with tokens; the ring is skipped under 7.
 */
export function ringRays(cells: readonly { date: string; tokens: number }[], year: number): { rays: number[]; active: number } {
  const n = daysInYear(year);
  const raw = new Array<number>(n).fill(0);
  const start = new Date(year, 0, 1).getTime();
  for (const c of cells) {
    const [y, m, d] = c.date.split("-").map(Number);
    if (y !== year || !(c.tokens > 0)) continue;
    const i = Math.round((new Date(y, m - 1, d).getTime() - start) / 86_400_000);
    if (i >= 0 && i < n) raw[i] += c.tokens;
  }
  const max = Math.sqrt(Math.max(0, ...raw));
  return { rays: raw.map((v) => (max > 0 ? Math.sqrt(v) / max : 0)), active: raw.filter((v) => v > 0).length };
}

/** 7×24 star field: brightness 0–1 per cell (weekday 0 = Monday), sqrt scale. Null when there is no activity. */
export function starField(cells: readonly { weekday: number; hour: number; requests: number }[]): number[][] | null {
  const grid = Array.from({ length: 7 }, () => new Array<number>(24).fill(0));
  for (const c of cells) if (c.weekday >= 0 && c.weekday < 7 && c.hour >= 0 && c.hour < 24) grid[c.weekday][c.hour] += Math.max(0, c.requests);
  const max = Math.sqrt(Math.max(0, ...grid.flat()));
  return max > 0 ? grid.map((row) => row.map((v) => Math.sqrt(v) / max)) : null;
}
/** The dashboard's warm palette (dark theme accent → accent-2), plus a pink end for the late year. */
const RING_STOPS: [number, [number, number, number]][] = [
  [0, [255, 178, 122]],
  [0.6, [255, 106, 61]],
  [1, [255, 107, 166]],
];
export function ringColor(t: number, alpha = 1): string {
  let i = 0;
  while (i < RING_STOPS.length - 2 && t > RING_STOPS[i + 1][0]) i++;
  const [a, ca] = RING_STOPS[i];
  const [b, cb] = RING_STOPS[i + 1];
  const k = Math.min(1, Math.max(0, (t - a) / (b - a)));
  const c = ca.map((v, j) => Math.round(v + (cb[j] - v) * k));
  return `rgba(${c[0]},${c[1]},${c[2]},${alpha})`;
}

/** Ray geometry shared by the slide (SVG) and the poster (canvas): unit vectors from 12 o'clock, clockwise. */
export function rayAngle(i: number, n: number) {
  return -Math.PI / 2 + (i / n) * Math.PI * 2;
}

/** Night hours glow (local 22:00–05:59, the same window as the persona's hours axis). */
export const isNightHour = (h: number) => h >= 22 || h < 6;

/**
 * Downsample a ridge to at most `max` points with min/max per bucket, in time order, so a compaction cliff (a sharp
 * drop) survives.
 */
export function downsample(points: readonly [number, number][], max = 400): [number, number][] {
  if (points.length <= max) return [...points];
  const buckets = Math.max(1, Math.floor(max / 2));
  const size = points.length / buckets;
  const out: [number, number][] = [];
  for (let b = 0; b < buckets; b++) {
    const slice = points.slice(Math.floor(b * size), Math.floor((b + 1) * size));
    if (!slice.length) continue;
    let lo = 0;
    let hi = 0;
    slice.forEach((p, i) => {
      if (p[1] < slice[lo][1]) lo = i;
      if (p[1] > slice[hi][1]) hi = i;
    });
    for (const i of lo === hi ? [lo] : lo < hi ? [lo, hi] : [hi, lo]) out.push(slice[i]);
  }
  return out;
}

/** Compactions as cliffs: indexes where the context falls by at least `drop` (share) from the previous point. */
export function cliffs(points: readonly [number, number][], drop = 0.4): number[] {
  const out: number[] = [];
  for (let i = 1; i < points.length; i++) if (points[i - 1][1] > 0 && points[i][1] <= points[i - 1][1] * (1 - drop)) out.push(i);
  return out;
}

/**
 * The persona palette from its letters: night (N) = cool violet/cyan, day (D) = warm coral/amber. Hands-off (A) and
 * many agents (M) add glow layers; terse (T) is cleaner, one fewer.
 */
export function personaPalette(code: string): { colors: [string, string, string]; layers: number; night: boolean } {
  const night = code[1] !== "D";
  const colors: [string, string, string] = night ? ["#8f7bff", "#4fd8eb", "#c38bff"] : ["#ff7a5c", "#ffb547", "#ff9f80"];
  const layers = Math.max(1, Math.min(4, 2 + (code[0] === "A" ? 1 : 0) + (code[2] === "M" ? 1 : 0) - (code[3] === "T" ? 1 : 0)));
  return { colors, layers, night };
}

/** Under this much data the copy says "这段时间" / "so far", not "这一年" (installed late in the year). */
export const SHORT_SPAN_DAYS = 120;
/** Whether the data from `sinceMs` to the end of `year` (or now, if earlier) is a short span. */
export function shortSpan(sinceMs: number | null | undefined, year: number, nowMs = Date.now()): boolean {
  if (sinceMs == null) return false;
  const end = Math.min(nowMs, new Date(year + 1, 0, 1).getTime());
  return end - sinceMs < SHORT_SPAN_DAYS * 86_400_000;
}
