import type { BreakdownBy, BreakdownRow, Harness, PeriodTotals, RequestPage, RequestQuery, RequestRow, SeriesBucket, SeriesGroup, TimeRange, TokenCounts, UsagePoint, UsageSeries } from "@tokencup/contract";
import { DAY, HOUR, startOfDay } from "@/lib/range";
import { totalTokens } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import type { ErrorKind } from "@tokencup/contract";
import { MODEL_BY_ID } from "./catalog";
import { addTokens, eachSlice, emptyTokens, hash, rng, type MockSession, type Slice } from "./generator";
import { deviceOfSession, LOCAL_ID } from "./devices";
import { projectOf } from "./projects";
import { addPriced, priceFields, roundPriced } from "./prices";
import type { Priced } from "@/lib/price";

/**
 * Mock of the 0.19–0.20 analytics reads (get_series / get_breakdown / get_requests), built from the same hourly
 * slices as every other mock view, so totals agree with get_overview. Synthetic data only.
 */

/** Which dimensions the mock groups by. 0.22.0 drops provider / vendor; until then they read as harness. */
type Dim = "model" | "harness" | "project";
const dimOf = (by: BreakdownBy | null | undefined): Dim | null => (by == null ? null : by === "model" || by === "project" ? by : "harness");
function keyOf(dim: Dim, s: MockSession, sl: Slice): { key: string; label: string } | null {
  if (dim === "model") return { key: sl.model, label: sl.model };
  if (dim === "harness") return { key: s.harness, label: harnessMeta(s.harness).name };
  const p = projectOf(s);
  return p ? { key: p.id, label: p.name } : null;
}

// ── buckets ──────────────────────────────────────────────────────────────────
export function resolveBucket(r: TimeRange, b: SeriesBucket | null | undefined): Exclude<SeriesBucket, "auto"> {
  if (b && b !== "auto") return b;
  const len = r.toMs - r.fromMs;
  return len <= 2 * DAY ? "hour" : len <= 90 * DAY ? "day" : "week";
}
export function bucketStarts(r: TimeRange, b: Exclude<SeriesBucket, "auto">): number[] {
  const out: number[] = [];
  if (b === "hour") for (let t = r.fromMs; t < r.toMs; t += HOUR) out.push(t);
  else if (b === "day") for (let t = startOfDay(r.fromMs); t < r.toMs; t = startOfDay(t + DAY + 2 * HOUR)) out.push(t);
  else for (let t = startOfDay(r.fromMs); t < r.toMs; t = startOfDay(t + 7 * DAY + 2 * HOUR)) out.push(t);
  return out;
}
/** Index of the bucket holding `t` (starts ascending); -1 outside. */
export function bucketIndex(starts: number[], t: number): number {
  let lo = 0;
  let hi = starts.length - 1;
  if (!starts.length || t < starts[0]) return -1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (starts[mid] <= t) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

const blank = (startMs: number): UsagePoint => ({ startMs, tokens: emptyTokens(), costUsd: 0, requests: 0, errors: 0 });
const KINDS: [ErrorKind, number][] = [["rate_limit", 0.38], ["overloaded", 0.22], ["timeout", 0.14], ["network", 0.12], ["context_overflow", 0.08], ["other", 0.06]];

function addTo(p: UsagePoint, sl: Slice, k: number) {
  addTokens(p.tokens, sl.tokens, k);
  p.costUsd += sl.cost * k;
  p.requests += sl.requests * k;
  p.errors += sl.errors * k;
}
function rounded(p: UsagePoint): UsagePoint {
  const errors = Math.round(p.errors);
  const tk = p.tokens;
  const tokens: TokenCounts = { input: Math.round(tk.input), output: Math.round(tk.output), cacheRead: Math.round(tk.cacheRead), cacheWrite: Math.round(tk.cacheWrite), cacheWrite1h: Math.round(tk.cacheWrite1h), reasoning: Math.round(tk.reasoning) };
  const out: UsagePoint = { startMs: p.startMs, tokens, costUsd: p.costUsd, requests: Math.round(p.requests), errors };
  if (errors > 0) {
    // B60 field, synthetic split of the failures
    const byKind: Partial<Record<ErrorKind, number>> = {};
    let left = errors;
    const r = rng(hash("ek" + p.startMs));
    for (const [kind, w] of KINDS) {
      const n = kind === "other" ? left : Math.min(left, Math.round(errors * w * (0.6 + r() * 0.8)));
      if (n > 0) byKind[kind] = n;
      left -= n;
      if (left <= 0) break;
    }
    out.errorsByKind = byKind;
  }
  return out;
}

function totalsOf(r: TimeRange, now: number): PeriodTotals {
  const p = blank(r.fromMs);
  const sessions = new Set<string>();
  eachSlice(r.fromMs, r.toMs, now, (s, sl, k) => {
    addTo(p, sl, k);
    sessions.add(s.id);
  });
  const t = rounded(p).tokens;
  const promptIn = t.input + t.cacheRead + t.cacheWrite + t.cacheWrite1h;
  return { tokens: t, costUsd: p.costUsd, requests: Math.round(p.requests), errors: Math.round(p.errors), sessions: sessions.size, cacheHitRate: promptIn > 0 ? t.cacheRead / promptIn : null };
}

function pointsOf(r: TimeRange, starts: number[], now: number, filter?: (s: MockSession, sl: Slice) => boolean): UsagePoint[] {
  const pts = starts.map(blank);
  eachSlice(r.fromMs, r.toMs, now, (s, sl, k, a) => {
    if (filter && !filter(s, sl)) return;
    const i = bucketIndex(starts, a);
    if (i >= 0) addTo(pts[i], sl, k);
  });
  return pts.map(rounded);
}

export function mockSeries(range: TimeRange, bucket: SeriesBucket | null | undefined, groupBy: BreakdownBy | null | undefined, now: number): UsageSeries {
  const b = resolveBucket(range, bucket);
  const starts = bucketStarts(range, b);
  const len = range.toMs - range.fromMs;
  const prev: TimeRange = { fromMs: range.fromMs - len, toMs: range.fromMs };
  const prevStarts = starts.map((t) => t - len);
  const dim = dimOf(groupBy);
  let groups: SeriesGroup[] | null = null;
  if (dim) {
    const by = new Map<string, { label: string; cost: number; pts: UsagePoint[] }>();
    eachSlice(range.fromMs, range.toMs, now, (s, sl, k, a) => {
      const g = keyOf(dim, s, sl) ?? { key: "other", label: "其他" };
      let x = by.get(g.key);
      if (!x) by.set(g.key, (x = { label: g.label, cost: 0, pts: starts.map(blank) }));
      x.cost += sl.cost * k;
      const i = bucketIndex(starts, a);
      if (i >= 0) addTo(x.pts[i], sl, k);
    });
    const sorted = [...by.entries()].sort((x, y) => y[1].cost - x[1].cost);
    groups = sorted.slice(0, 8).map(([key, x]) => ({ key, label: x.label, points: x.pts.map(rounded) }));
    const rest = sorted.slice(8);
    if (rest.length) {
      const pts = starts.map(blank);
      for (const [, x] of rest)
        x.pts.forEach((p, i) => {
          addTokens(pts[i].tokens, p.tokens);
          pts[i].costUsd += p.costUsd;
          pts[i].requests += p.requests;
          pts[i].errors += p.errors;
        });
      groups.push({ key: "other", label: "其他", points: pts.map(rounded) });
    }
  }
  return {
    bucket: b,
    points: pointsOf(range, starts, now),
    totals: totalsOf(range, now),
    previous: totalsOf(prev, now),
    previousPoints: pointsOf(prev, prevStarts, now),
    groups,
  };
}

// ── breakdown ────────────────────────────────────────────────────────────────
interface Row {
  label: string;
  harnesses: Set<Harness>;
  tokens: TokenCounts;
  cost: number;
  requests: number;
  errors: number;
  /** output-weighted model speed / ttft */
  speedW: number;
  ttftW: number;
  outW: number;
  estimated: boolean;
  trendTokens: number[];
  trendCost: number[];
  /** 0.29.0: the parts without a listed price */
  priced: Priced;
}

export function mockBreakdown(range: TimeRange, by: BreakdownBy, now: number, excluded: Harness[] = []): BreakdownRow[] {
  const dim = dimOf(by) ?? "model";
  const starts = bucketStarts(range, resolveBucket(range, "auto"));
  const rows = new Map<string, Row>();
  eachSlice(range.fromMs, range.toMs, now, (s, sl, k, a) => {
    if (excluded.includes(s.harness)) return;
    const g = keyOf(dim, s, sl);
    if (!g) return;
    let x = rows.get(g.key);
    if (!x)
      rows.set(
        g.key,
        (x = { label: g.label, harnesses: new Set(), tokens: emptyTokens(), cost: 0, requests: 0, errors: 0, speedW: 0, ttftW: 0, outW: 0, estimated: false, trendTokens: starts.map(() => 0), trendCost: starts.map(() => 0), priced: {} }),
      );
    x.harnesses.add(s.harness);
    addTokens(x.tokens, sl.tokens, k);
    x.cost += sl.cost * k;
    addPriced(x.priced, sl.model, sl.cost * k, sl.requests * k);
    x.requests += sl.requests * k;
    x.errors += sl.errors * k;
    const def = MODEL_BY_ID[sl.model];
    const w = sl.tokens.output * k;
    if (def && w > 0) {
      x.speedW += def.tps * w;
      x.ttftW += def.ttftMs * w;
      x.outW += w;
    }
    if (s.harness !== "claude") x.estimated = true;
    const i = bucketIndex(starts, a);
    if (i >= 0) {
      x.trendTokens[i] += totalTokens(sl.tokens) * k;
      x.trendCost[i] += sl.cost * k;
    }
  });
  return [...rows.entries()]
    .map(([key, x]): BreakdownRow => {
      const t = rounded({ ...blank(0), tokens: x.tokens }).tokens;
      const promptIn = t.input + t.cacheRead + t.cacheWrite + t.cacheWrite1h;
      const req = Math.round(x.requests);
      const err = Math.min(req, Math.round(x.errors));
      const speed = x.outW > 0 ? x.speedW / x.outW : null;
      const ttft = x.outW > 0 ? x.ttftW / x.outW : null;
      return {
        key,
        label: x.label,
        harnesses: [...x.harnesses],
        requests: req,
        errors: err,
        tokens: t,
        costUsd: x.cost,
        successRate: req > 0 ? (req - err) / req : null,
        speed,
        speedP90: speed && speed * 1.38,
        ttftMs: ttft,
        ttftP90Ms: ttft && ttft * 1.9,
        timingEstimated: x.estimated,
        cacheHitRate: promptIn > 0 ? t.cacheRead / promptIn : null,
        costPerMOutput: t.output > 0 ? x.cost / (t.output / 1e6) : null,
        trendTokens: x.trendTokens.map(Math.round),
        trendCost: x.trendCost,
        ...roundPriced(x.priced),
      } as BreakdownRow;
    })
    .sort((a, b) => b.costUsd - a.costUsd);
}

// ── request log ──────────────────────────────────────────────────────────────
/** One slice's share of the range: its requests are spread evenly over [from, to). */
interface Chunk {
  s: MockSession;
  sl: Slice;
  k: number;
  from: number;
  to: number;
  n: number;
  errors: number;
}

const isError = (i: number, n: number, e: number) => Math.floor(((i + 1) * e) / n) > Math.floor((i * e) / n);

function chunksOf(q: RequestQuery, now: number, excluded: Harness[]): Chunk[] {
  const out: Chunk[] = [];
  eachSlice(q.range.fromMs, q.range.toMs, now, (s, sl, k, a, b) => {
    if ((q.harness && s.harness !== q.harness) || excluded.includes(s.harness)) return;
    if (q.model && sl.model !== q.model) return;
    if (q.sessionId && s.id !== q.sessionId) return;
    if (q.projectId && projectOf(s)?.id !== q.projectId) return;
    // a slice keeps its share of requests per clipped part; its end never passes "now"
    const n = Math.round(sl.requests * k);
    if (n <= 0) return;
    out.push({ s, sl, k, from: a, to: Math.min(b, now), n, errors: Math.min(n, Math.round(sl.errors * k)) });
  });
  return out;
}

function rowOf(c: Chunk, i: number): RequestRow {
  const { s, sl } = c;
  const r = rng(hash(`${s.id}|${sl.from}|${sl.model}|${c.from}|${i}`));
  const def = MODEL_BY_ID[sl.model];
  const tsMs = Math.round(c.to - ((i + 0.5) / c.n) * (c.to - c.from));
  const per = (v: number) => Math.round((v * c.k * (0.55 + r() * 0.9)) / c.n);
  const tokens: TokenCounts = { input: per(sl.tokens.input), output: per(sl.tokens.output), cacheRead: per(sl.tokens.cacheRead), cacheWrite: per(sl.tokens.cacheWrite), cacheWrite1h: per(sl.tokens.cacheWrite1h), reasoning: per(sl.tokens.reasoning) };
  const err = isError(i, c.n, c.errors);
  const speed = def && !err ? def.tps * (0.7 + r() * 0.6) : null;
  const ttft = def ? def.ttftMs * (0.6 + r() * 0.9) : null;
  const p = def?.price;
  const cost = p ? (tokens.input * p.input + tokens.output * p.output + tokens.cacheRead * p.cacheRead + (tokens.cacheWrite + tokens.cacheWrite1h * 1.6) * p.cacheWrite) / 1e6 : 0;
  const proj = projectOf(s);
  const dev = deviceOfSession(s);
  const row: RequestRow = {
    id: `${s.id}:${sl.from}:${sl.model}:${c.from}:${i}`,
    tsMs,
    harness: s.harness,
    model: sl.model,
    projectId: proj?.id ?? null,
    projectName: proj?.name ?? null,
    sessionId: s.id,
    tokens,
    costUsd: err ? cost * 0.15 : cost,
    latencyMs: ttft != null && speed ? ttft + (tokens.output / speed) * 1000 : ttft,
    ttftMs: ttft,
    speed,
    timingEstimated: s.harness !== "claude",
    status: err ? "error" : "ok",
    errorKind: err ? KINDS[Math.floor(r() * KINDS.length)][0] : null,
    contextTokens: tokens.input + tokens.cacheRead + tokens.cacheWrite + tokens.cacheWrite1h,
    effort: sl.model.match(/-(minimal|low|medium|high|xhigh)$/)?.[1] ?? (s.harness === "claude" && sl.model.includes("opus") ? "high" : null),
    toolCalls: Math.max(0, Math.round((sl.toolCalls / Math.max(1, sl.requests)) * (0.4 + r() * 1.2))),
    deviceId: dev === LOCAL_ID ? null : dev,
    ...priceFields(sl.model),
  };
  return row;
}

const SORTS: Record<string, (a: RequestRow, b: RequestRow) => number> = {
  newest: (a, b) => b.tsMs - a.tsMs,
  oldest: (a, b) => a.tsMs - b.tsMs,
  cost_desc: (a, b) => b.costUsd - a.costUsd,
  tokens_desc: (a, b) => totalTokens(b.tokens) - totalTokens(a.tokens),
  latency_desc: (a, b) => (b.latencyMs ?? -1) - (a.latencyMs ?? -1),
};

export function mockRequests(q: RequestQuery, now: number, excluded: Harness[] = []): RequestPage {
  const chunks = chunksOf(q, now, excluded);
  const want = (c: Chunk, i: number) => !q.status || (q.status === "error") === isError(i, c.n, c.errors);
  const total = chunks.reduce((n, c) => n + (q.status ? (q.status === "error" ? c.errors : c.n - c.errors) : c.n), 0);
  const offset = q.cursor ? Number(q.cursor) || 0 : q.offset;
  const limit = Math.max(1, Math.min(500, q.limit));
  const need = offset + limit;
  const sort = q.sort ?? "newest";
  let rows: RequestRow[] = [];
  if (sort === "newest" || sort === "oldest") {
    // time order: walk chunks from the right end and stop once the page cannot change any more
    const newest = sort === "newest";
    chunks.sort((a, b) => (newest ? b.to - a.to : a.from - b.from));
    for (const c of chunks) {
      if (rows.length >= need) {
        rows.sort(SORTS[sort]);
        const edge = rows[need - 1].tsMs;
        if (newest ? c.to <= edge : c.from >= edge) break;
      }
      for (let i = 0; i < c.n; i++) if (want(c, i)) rows.push(rowOf(c, i));
    }
  } else {
    for (const c of chunks) for (let i = 0; i < c.n; i++) if (want(c, i)) rows.push(rowOf(c, i));
  }
  rows.sort(SORTS[sort] ?? SORTS.newest);
  rows = rows.slice(offset, need);
  return { rows, total, nextCursor: need < total ? String(need) : null };
}
