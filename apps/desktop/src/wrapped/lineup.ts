import { reportDate } from "../lib/reportTime.ts";
import type { Breakdown, BreakdownRow, Harness, RhythmCell, SeriesGroup, WrappedModel, YearWrapped } from "@tokencup/contract";

export interface Player {
  key: string;
  harness: Harness | null;
  requests: number;
  sessions: number;
  output: number;
  cost: number;
}
export type Metric = "requests" | "output" | "sessions" | "depth" | "length" | "cost";
export const score = (p: Player, by: Metric) =>
  by === "depth" ? (p.sessions ? p.requests / p.sessions : 0) : by === "length" ? (p.requests ? p.output / p.requests : 0) : p[by];

export function order(players: Player[], by: Metric) {
  return players
    .filter((p) => score(p, by) > 0)
    .sort((a, b) => score(b, by) - score(a, by) || b.requests - a.requests || a.key.localeCompare(b.key));
}
const named = (name: string) => name && !["other", "__other__", "unknown", "__unknown__"].includes(name.toLowerCase());
const row = (r: Breakdown): Player => ({
  key: r.key,
  harness: r.harness,
  requests: r.requests,
  output: r.tokens.output,
  sessions: r.sessions,
  cost: r.costUsd,
});

// The recap is truncated by cost. A free, high-volume model may be hidden
// inside "other". Only combine a breakdown with a matching snapshot. Rows
// from getBreakdown have no session counts, so never invent one.
export function recoverFolded(list: Breakdown[], by: "model" | "harness", rows?: BreakdownRow[]): Player[] | undefined {
  const other = list.find(r => r.key === "__other__");
  if (!other || !rows?.length || rows.some(r => r.key === "__other__")) return;
  if (new Set(rows.map(r => r.key)).size !== rows.length) return;
  const listed = new Map(list.map(r => [r.key, r.requests]));
  const tail = rows.filter(r => !listed.has(r.key));
  if (tail.reduce((sum, r) => sum + r.requests, 0) !== other.requests) return;
  if (rows.some(r => listed.has(r.key) && listed.get(r.key) !== r.requests)) return;
  if (rows.length - tail.length !== listed.size - 1) return;
  if (by === "harness" && tail.some(r => r.harnesses.length !== 1 || r.harnesses[0] !== r.key)) return;
  return tail.filter(r => named(r.key) && r.requests > 0).map(r => ({
    key: r.key, requests: r.requests, output: r.tokens.output, cost: r.costUsd, sessions: 0, harness: by === "harness" ? r.harnesses[0] : null,
  }));
}

export function roster(w: YearWrapped, omitted?: Player[]) {
  const extraTools = omitted?.filter(p => p.harness) ?? [];
  const missingTools = w.recap.byHarness.some(t => t.key === "__other__") && !extraTools.length;
  const listedTools = w.recap.byHarness.filter(x => x.harness && named(x.harness)).map(row);
  const tools = missingTools ? [] : order([...listedTools, ...extraTools], "requests");
  const detailed = (w.models ?? [])
    .filter((m) => named(m.model) && m.requests > 0)
    .sort((a, b) => b.costUsd - a.costUsd || b.requests - a.requests)
    .slice(0, 8);
  const all = new Map<string, Player>(w.recap.byModel.filter((m) => named(m.key)).map((m) => [m.key, { ...row(m), harness: null }]));
  for (const m of detailed) {
    if (!all.has(m.model))
      all.set(m.model, { key: m.model, harness: null, requests: m.requests, sessions: 0, output: m.outputTokens, cost: m.costUsd });
  }
  for (const model of omitted ?? []) if (!model.harness) all.set(model.key, model);
  const ranked = order([...all.values()], "requests");
  // If another source changed during generation or the optional API failed,
  // a known missing winner must not be silently replaced by a runner-up.
  const favorite = w.recap.favoriteModel;
  const missingFavorite = w.recap.byModel.some(r => r.key === "__other__") &&
    favorite && named(favorite) && !all.has(favorite);
  const models = missingFavorite ? [] : ranked;
  return { tools, models, detailed, entrants: tools.length >= 2 ? tools : models };
}

// A tie is not a reversal. Prefer a surprise in output, then session count.
export function reversal(tools: Player[], models: Player[]) {
  for (const players of [tools, models]) {
    if (players.length < 2 || players[0].requests === players[1].requests) continue;
    for (const by of ["output", "sessions"] as const) {
      if (by === "sessions" && players.some(p => !p.sessions)) continue;
      const [winner, runnerUp] = order(players, by);
      const first = players[0];
      if (runnerUp && winner[by] > runnerUp[by] && winner.requests < first.requests && first[by] > 0) {
        return { players, first, winner, by, ratio: winner[by] / first[by] };
      }
    }
  }
  return null;
}

export function contrast(players: Player[]) {
  // Tiny one-off sessions should not dominate the story.
  const ranked = order(
    players.filter((p) => p.requests >= 20 && p.sessions >= 5),
    "depth",
  );
  const high = ranked[0];
  const low = ranked.at(-1);
  if (!low || high === low) return null;
  const ratio = score(high, "depth") / score(low, "depth");
  return ratio >= 1.2 ? { ranked, high, low, ratio } : null;
}

export function timeline(models: WrappedModel[]) {
  const rows = models
    .filter((m) => m.firstUsedMs > 0 && m.lastUsedMs >= m.firstUsedMs)
    .sort((a, b) => a.firstUsedMs - b.firstUsedMs || a.model.localeCompare(b.model));
  const family = (m: WrappedModel) => m.model.toLowerCase().replace(/\d+([.-]\d+)*/g, "#");
  const pairs = rows.flatMap((from) =>
    rows
      .filter((to) => to.firstUsedMs > from.lastUsedMs && family(from) === family(to) && from.requests >= 20 && to.requests >= 20)
      .map((to) => ({ from, to, gap: to.firstUsedMs - from.lastUsedMs })),
  );
  const handoff = pairs.filter((x) => x.gap <= 28 * 86400000).sort((a, b) => a.gap - b.gap)[0];
  const veteran = [...rows].sort((a, b) => b.lastUsedMs - b.firstUsedMs - (a.lastUsedMs - a.firstUsedMs))[0];
  return { rows, handoff, veteran };
}

export const dayIndex = (ms: number) => {
  const d = reportDate(ms);
  return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / 86400000;
};

export function calendar(groups: SeriesGroup[], year: number, asOf?: number) {
  const months = Array.from({ length: 12 }, () => new Map<string, number>());
  let returnee: { name: string; gap: number; at: number } | undefined;
  let instant: { name: string; requests: number; month: number } | undefined;
  let turnover: { from: string; to: string; drop: number } | undefined;
  const debut = new Map<string, number>();
  let weekend: { name: string; share: number } | undefined;
  let cameo: { name: string; at: number; requests: number } | undefined;
  for (const group of groups.filter((g) => named(g.key))) {
    const days = group.points.filter((p) => p.requests > 0 && reportDate(p.startMs).getFullYear() === year);
    if (days.length) debut.set(group.key, reportDate(days[0].startMs).getMonth());
    let total = 0,
      off = 0;
    for (const [i, p] of days.entries()) {
      const d = reportDate(p.startMs);
      const bucket = months[d.getMonth()];
      bucket.set(group.key, (bucket.get(group.key) ?? 0) + p.requests);
      total += p.requests;
      if (d.getDay() === 0 || d.getDay() === 6) off += p.requests;
      const gap = i ? dayIndex(p.startMs) - dayIndex(days[i - 1].startMs) - 1 : 0;
      if (gap >= 30 && gap > (returnee?.gap ?? 0)) returnee = { name: group.key, gap, at: p.startMs };
    }
    if (days.length >= 4 && total >= 50 && off / total > (weekend?.share ?? 0.4)) weekend = { name: group.key, share: off / total };
    if (days.length === 1 && total > (cameo?.requests ?? 0)) cameo = { name: group.key, at: days[0].startMs, requests: total };
  }
  const leaders = months.map((bucket, month) => {
    const [a, b] = [...bucket].sort((x, y) => y[1] - x[1]);
    return a && (!b || a[1] !== b[1]) ? { name: a[0], month, requests: a[1] } : null;
  });
  for (const [i, current] of leaders.entries()) {
    if (!current || i === 0 || debut.get(current.name) !== i || current.requests < 50) continue;
    if (!instant || current.requests > instant.requests) instant = current;
    const previous = leaders[i - 1];
    if (!previous || previous.requests < 50) continue;
    if (asOf != null && asOf < reportDate(year, i + 1, 1).getTime()) continue;
    const drop = 1 - (months[i].get(previous.name) ?? 0) / previous.requests;
    if (drop >= 0.5 && drop > (turnover?.drop ?? 0)) turnover = { from: previous.name, to: current.name, drop };
  }
  return { leaders, returnee, weekend, cameo, instant, turnover };
}

export function completeToolSeries(tools: Player[], groups: SeriesGroup[]) {
  if (groups.length !== tools.length || !tools.length) return [];
  const totals = new Map(groups.map(g => [g.key, g.points.reduce((n, p) => n + p.requests, 0)]));
  return tools.every(t => totals.get(t.key) === t.requests) ? groups : [];
}

export function toolDays(groups: SeriesGroup[]) {
  const days = new Map<number, Set<string>>();
  for (const { key, points } of groups) {
    if (!named(key)) continue;
    for (const { startMs, requests } of points) {
      if (requests <= 0) continue;
      const tools = days.get(startMs) ?? new Set<string>();
      tools.add(key);
      days.set(startMs, tools);
    }
  }
  return days;
}

export function crossover(groups: SeriesGroup[]) {
  const days = toolDays(groups);
  const [peak] = [...days].filter(([, set]) => set.size >= 2).sort(([a, x], [b, y]) => y.size - x.size || a - b);
  return peak ? { at: peak[0], tools: peak[1].size } : null;
}

export function shifts(data: { name: string; cells: RhythmCell[] }[]) {
  const best = (match: (c: RhythmCell) => boolean) => {
    const [a, b] = data
      .map(({ name, cells }) => ({ name, count: cells.reduce((n, c) => n + (match(c) ? c.requests : 0), 0) }))
      .sort((x, y) => y.count - x.count);
    return b && a.count > b.count && a.count >= 20 ? a : undefined;
  };
  return { night: best((c) => c.hour < 6), work: best((c) => c.weekday < 5 && c.hour >= 9 && c.hour < 18) };
}

export type Extras = ReturnType<typeof calendar> &
  ReturnType<typeof shifts> & {
    omitted?: Player[];
    mixedDays?: { count: number; active: number };
    together: ReturnType<typeof crossover>;
    project?: { name: string; tools: number };
  };

export type HalfDays = { count: number; active: number; share: number };
export function habitsOfYear(w: YearWrapped, extra: Extras | null, half?: HalfDays | null) {
  const r = w.recap;
  if (!(r.requests >= 50 && r.activeDays >= 7)) return null;
  const { models, tools } = roster(w, extra?.omitted);
  const shares = (p: Player | undefined) => (p && p.requests <= r.requests ? p.requests / r.requests : undefined);
  const pairs = (extra?.leaders ?? []).flatMap((a, i) => {
    const b = extra?.leaders[i + 1];
    return a && b && a.requests >= 20 && b.requests >= 20 ? [a.name !== b.name] : [];
  });
  const mixed = extra?.mixedDays;
  const depth = r.sessions >= 5 && r.sessions <= r.requests ? r.requests / r.sessions : undefined;
  return {
    model: shares(models[0]),
    modelKey: models[0]?.key,
    tool: shares(tools[0]),
    primary: tools[0],
    swaps: pairs.length >= 2 ? { count: pairs.filter(Boolean).length, total: pairs.length } : undefined,
    mixed: mixed && mixed.active >= 7 && mixed.count <= mixed.active ? mixed : undefined,
    weekend: w.weekendShare != null && w.weekendShare >= 0 && w.weekendShare <= 1 && r.activeDays >= 14 ? w.weekendShare : undefined,
    half: half && half.active >= 7 && half.count > 0 && half.count <= half.active ? half : undefined,
    depth,
  };
}
