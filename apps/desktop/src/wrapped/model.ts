import { reportDate } from "../lib/reportTime.ts";
import type { NamedCount, WrappedModel, WrappedPersona, WrappedProgress, YearWrapped } from "@tokencup/contract";

/**
 * Pure helpers for Year Wrapped v2.1 (docs/design/YEAR-WRAPPED.md "v2.1"). No React, no i18n: tested with `node --test`.
 */

/** Capture data (turns, tools, edits) starts after Jan 1: capture pages say "自 X 起". */
export function capturedLate(captureSinceMs: number | null | undefined, year: number): boolean {
  return captureSinceMs != null && captureSinceMs >= reportDate(year, 0, 2).getTime();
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

/** Older reports assigned a low-pole letter even to unmeasured axes. */
export function measuredCode(persona?: WrappedPersona | null): string {
  return persona && ["autonomy", "hours", "parallel", "verbosity"].every(
    (id) => persona.axes.some((axis) => axis.id === id && axis.value != null),
  ) ? persona.code : "";
}

/** Fewest highest-volume days accounting for half the tokens in the heatmap. */
export function halfVolume(days: readonly number[]) {
  const ranked = days.filter((v) => v > 0).sort((a, b) => b - a);
  if (ranked.length < 7) return null;
  const total = ranked.reduce((sum, v) => sum + v, 0);
  let sum = 0;
  let count = 0;
  while (sum < total / 2) sum += ranked[count++];
  return { count, active: ranked.length, share: sum / total };
}

/** The opening is independent of the full report and the transcript reader. */
export function openingDays(cells: readonly { date: string; requests: number; tokens: number }[], year: number) {
  const days = cells.filter(d => d.date.startsWith(year + "-") && (d.requests > 0 || d.tokens > 0))
    .sort((a, b) => a.date.localeCompare(b.date));
  if (!days.length) return null;
  return {
    first: days[0], last: days[days.length - 1],
    peak: days.reduce((a, b) => a.tokens >= b.tokens ? a : b),
    active: days.length,
    requests: days.reduce((v, d) => v + d.requests, 0),
    tokens: days.reduce((v, d) => v + d.tokens, 0),
  };
}

/** Days in a calendar year. */
export const daysInYear = (year: number) => Math.round((reportDate(year + 1, 0, 1).getTime() - reportDate(year, 0, 1).getTime()) / 86_400_000);

/**
 * The year ring: one ray per day (Jan 1 first), length 0–1 on a sqrt scale so one huge day doesn't flatten the rest.
 * `active` counts days with tokens; the ring is skipped under 7.
 */
export function ringRays(cells: readonly { date: string; tokens: number }[], year: number) {
  const n = daysInYear(year);
  const raw = new Array<number>(n).fill(0);
  const start = reportDate(year, 0, 1).getTime();
  for (const c of cells) {
    const [y, m, d] = c.date.split("-").map(Number);
    if (y !== year || !(c.tokens > 0)) continue;
    const i = Math.round((reportDate(y, m - 1, d).getTime() - start) / 86_400_000);
    if (i >= 0 && i < n) raw[i] += c.tokens;
  }
  const max = Math.sqrt(Math.max(0, ...raw));
  return { rays: raw.map((v) => (max > 0 ? Math.sqrt(v) / max : 0)), active: raw.filter((v) => v > 0).length, half: halfVolume(raw) };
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
  const end = Math.min(nowMs, reportDate(year + 1, 0, 1).getTime());
  return end - sinceMs < SHORT_SPAN_DAYS * 86_400_000;
}

/** Rolling local three-hour window. A peak can straddle midnight. */
export function focusHours(hourly: readonly number[]) {
  const total = hourly.reduce((sum, v) => sum + v, 0);
  if (hourly.length !== 24 || total < 20) return null;
  const counts = hourly.map((v, h) => v + hourly[(h + 1) % 24] + hourly[(h + 2) % 24]);
  const max = Math.max(...counts);
  const start = counts.indexOf(max);
  if (start !== counts.lastIndexOf(max)) return null;
  return { start, end: (start + 3) % 24, share: max / total };
}

/** One day overtook the preceding N active days combined. Ignore calendar
 * gaps and require at least a week of activity as a basis for comparison. */
export function timeCapsule(cells: readonly { date: string; tokens: number }[], year: number) {
  const days = cells.filter(d => d.date.startsWith(year + "-") && d.tokens > 0)
    .sort((a, b) => a.date.localeCompare(b.date));
  if (days.length < 8) return null;
  let best = null;
  for (let i = 3; i < days.length; i++) {
    let first = i;
    let sum = 0;
    while (first > 0 && sum + days[first - 1].tokens < days[i].tokens) sum += days[--first].tokens;
    const n = i - first;
    if (n >= 3 && (!best || n > best.n || (n === best.n && days[i].tokens > best.tokens))) {
      best = { n, date: days[i].date, tokens: days[i].tokens, first: days[first].date, sum };
    }
  }
  return best;
}

/** Workers finish independently. Wait for every detected source on a
 * first import, including the gap before the final syncing flag clears. */
export function firstImportCount(sync?: {
  syncing: boolean; sources: { lastSyncMs: number | null; eventsTotal: number; detected?: boolean }[];
}, waiting = false) {
  if (!sync?.syncing) return null;
  const active = sync.sources.filter(s => s.detected !== false);
  if (!waiting && active.length && active.every(s => s.lastSyncMs != null)) return null;
  return sync.sources.reduce((total, s) => total + s.eventsTotal, 0);
}

/** Transcript-only history is valid even if the tracker has no token rows. */
export function hasAnnualActivity(w: YearWrapped) {
  const r = w.recap;
  return r.requests > 0 || r.activeDays > 0 || r.sessions > 0 || w.prompts > 0 ||
    w.longestSessions.length > 0 || !!(w.tools?.totalCalls || w.autonomy?.toolCalls || w.code?.linesAdded) ||
    Object.values(r.tokens).some(n => n > 0);
}

/** The story is a single snapshot. Imported/older reports may omit the pending flag. */
export function storyReady(report: { transcriptsPending?: boolean | null } | undefined, ...pending: boolean[]) {
  return !!report && !report.transcriptsPending && !pending.some(Boolean);
}

// Illustrative USD prices, not vendor quotes or actual spending. Prefer a
// recognizable milestone (e.g. ten phones) and use at most two scales.
const references = [
  ["car", 40_000], ["mac", 2_000], ["phone", 1_000],
  ["headset", 200], ["gamepad", 50], ["coffee", 5],
] as const;
export type ReferenceItem = typeof references[number][0];

export function purchasingPower(usd: number) {
  if (!Number.isFinite(usd) || usd < 5) return null;
  const options = references.filter(([, price]) => usd >= price);
  const [item, price] = options.find(([item, price]) => item === "phone" && Math.floor(usd / price) === 10) ?? options[0];
  const count = Math.floor(usd / price);
  let bundle = 1;
  while (count / bundle > 20) bundle *= 10;
  const drawings = Math.floor(count / bundle);
  // A substantial remainder earns a second illustration. Never draw more
  // than twenty items, and don't explain the change with tiny loose items.
  const left = usd - count * price;
  const second = bundle === 1 && left >= usd * 0.15
    ? options.find(([, unit]) => unit <= left && Math.floor(left / unit) <= Math.min(6, 20 - drawings))
    : undefined;
  const extra = second ? { item: second[0], price: second[1], count: Math.floor(left / second[1]) } : null;
  return { item, price, count, bundle, drawings, rest: count % bundle, extra };
}

/** Repeated messages can qualify on their own, even without a recognized habit. */
export function wordHighlight(w: { habits: NamedCount[]; topPhrases: NamedCount[]; prompts: number }) {
  const habit = topHabit(w.habits);
  if (habit) return habit;
  return w.prompts > 0 && phrasesWorth(w.topPhrases).length ? { name: "", count: w.prompts } : null;
}

/** Coverage only measures the scan, not chart rendering or the initial import. */
export function scanCoverage(w?: YearWrapped, p?: WrappedProgress) {
  if (!p || !w?.transcriptsPending || w.year !== p.year || w.generatedMs !== p.generatedMs || !p.totalFiles) return null;
  if (p.doneFiles < p.reusedFiles || p.doneFiles > p.totalFiles || p.doneBytes < 0 || p.doneBytes > p.totalBytes) return null;
  const finished = p.doneFiles === p.totalFiles;
  const ratio = p.totalBytes ? p.doneBytes / p.totalBytes : p.doneFiles / p.totalFiles;
  const percent = finished ? 100 : Math.min(99, Math.floor(ratio * 100));
  const seconds = !finished && p.remainingMs && p.remainingMs > 0 ? Math.ceil(p.remainingMs / 1000) : 0;
  return { ...p, percent, seconds, finished };
}
