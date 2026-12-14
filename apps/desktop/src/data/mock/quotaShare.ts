import type { QuotaModelWeight, QuotaShareGroup, QuotaSharePool, QuotaShareRow, QuotaShares, QuotaWindowKind, TimeRange } from "@tokencup/contract";
import { DAY, HOUR } from "@/lib/range";
import { eachSlice, type MockSession, type Slice } from "./generator";
import { projectOf } from "./projects";

/**
 * Mock of get_quota_shares / get_quota_weights (0.28.0, docs/design/QUOTA-SHARE.md). The real backend learns a rate
 * per pool (percent per USD) from the vendor's rises; the mock uses a fixed one, percent = cost × weight × rate, from
 * the same slices as every other mock view, so a project's % follows its $. Usage before a pool's first quota reading
 * is `extrapolated`; one pool is still learning and gets no shares. Synthetic data only.
 */
interface MockPool {
  subscriptionId: string;
  label: string;
  harness: "claude" | "codex" | "antigravity";
  scope: string | null;
  /** weighted API-equivalent $ that fills one weekly window */
  weeklyUsd: number;
  takes: (s: MockSession, sl: Slice) => boolean;
  /** quota multipliers relative to the reference model (1); missing models = 1 */
  weights: Record<string, number>;
  reference: string;
  /** still learning its rate: listed, but no shares */
  learning?: { evidenceDays: number; evidencePercent: number; needDays: number | null };
  /** relative backtest error (0.1 = ±10 %) */
  uncertainty: number;
  /** first quota reading, days before now; earlier usage is extrapolated */
  trackedDaysAgo: number;
  /** the estimate for the current week as a fraction of the vendor's number (web use, usage before tracking…) */
  estimateOfUsed: number;
}

const POOLS: MockPool[] = [
  {
    subscriptionId: "claude:claude-default",
    label: "Claude Max 20x",
    harness: "claude",
    scope: null,
    weeklyUsd: 420,
    takes: (s, sl) => s.harness === "claude" && sl.model.startsWith("claude-"),
    // one model at 2×: Opus drains the weekly quota twice as fast as Sonnet for the same $
    weights: { "claude-sonnet-5-5": 1, "claude-opus-5-5": 2, "claude-haiku-5-5": 1 },
    reference: "claude-sonnet-5-5",
    uncertainty: 0.1,
    trackedDaysAgo: 9.4,
    estimateOfUsed: 0.94,
  },
  {
    subscriptionId: "sub-chatgpt-pro",
    label: "ChatGPT Pro",
    harness: "codex",
    scope: null,
    weeklyUsd: 150,
    takes: (s, sl) => s.harness === "codex" && sl.model.startsWith("gpt-"),
    weights: { "gpt-6.2-sol": 1, "gpt-6.2-sol [Fast]": 2 },
    reference: "gpt-6.2-sol",
    uncertainty: 0.16,
    trackedDaysAgo: 6.3,
    estimateOfUsed: 0.9,
  },
  // two Antigravity logins with the same plan (mock/quota.ts agy-default, agy-b21c): the overview tags them
  {
    subscriptionId: "antigravity:agy-default",
    label: "Antigravity · Gemini",
    harness: "antigravity",
    scope: "Gemini",
    weeklyUsd: 70,
    takes: (s, sl) => s.harness === "antigravity" && sl.model.startsWith("gemini-") && !secondLogin(s),
    weights: { "gemini-4-hydrogen-high": 1 },
    reference: "gemini-4-hydrogen-high",
    uncertainty: 0.24,
    trackedDaysAgo: 5.6,
    estimateOfUsed: 1.05,
  },
  {
    subscriptionId: "antigravity:agy-b21c",
    label: "Antigravity · Gemini",
    harness: "antigravity",
    scope: "Gemini",
    weeklyUsd: 70,
    takes: (s, sl) => s.harness === "antigravity" && sl.model.startsWith("gemini-") && secondLogin(s),
    weights: { "gemini-4-hydrogen-high": 1 },
    reference: "gemini-4-hydrogen-high",
    uncertainty: 0.3,
    trackedDaysAgo: 3.4,
    estimateOfUsed: 0.92,
  },
  {
    subscriptionId: "antigravity:agy-default",
    label: "Antigravity · Claude/GPT",
    harness: "antigravity",
    scope: "Claude/GPT",
    weeklyUsd: 160,
    takes: (s, sl) => s.harness === "antigravity" && !sl.model.startsWith("gemini-"),
    weights: { "claude-sonnet-5-5": 1 },
    reference: "claude-sonnet-5-5",
    // not enough rises yet: "还在学习"
    learning: { evidenceDays: 2, evidencePercent: 9, needDays: 3 },
    uncertainty: 0,
    trackedDaysAgo: 2.2,
    estimateOfUsed: 0,
  },
];

/** About a third of Antigravity sessions ran on the second login. */
const secondLogin = (s: MockSession) => [...s.id].reduce((n, c) => n + c.charCodeAt(0), 0) % 3 === 0;

const poolId = (p: MockPool, w: QuotaWindowKind) => `${p.subscriptionId}|${w}|${p.scope ?? ""}`;
const pad = (n: number) => String(n).padStart(2, "0");
const dayKey = (ms: number) => {
  const d = new Date(ms);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
};

function keyOf(group: QuotaShareGroup, s: MockSession, sl: Slice, at: number): string | null {
  switch (group) {
    case "total":
      return "";
    case "harness":
      return s.harness;
    case "model":
      return sl.model;
    case "project":
      return projectOf(s)?.id ?? null;
    case "session":
      return `${s.harness}:${s.id}`;
    case "day":
      return dayKey(at);
    case "hour":
      return String(Math.floor(at / HOUR) * HOUR);
  }
}

/** The learning pool's vendor number (the Quotas page has its own mock). */
const LEARNING_USED_NOW = 77;

function weekStart(now: number): number {
  const d = new Date(now);
  d.setHours(9, 0, 0, 0);
  d.setDate(d.getDate() - ((d.getDay() + 6) % 7));
  return d.getTime() > now ? d.getTime() - 7 * DAY : d.getTime();
}

export function mockQuotaShares(range: TimeRange, group: QuotaShareGroup, now: number): QuotaShares {
  const w: QuotaWindowKind = "weekly";
  const pools = POOLS;
  const tracked = (p: MockPool) => now - p.trackedDaysAgo * DAY;
  const sums = new Map<string, Map<string, number>>(); // key → poolId → weighted $
  const extra = new Set<string>(); // `${poolId}#${key}` with usage before the pool's first reading
  eachSlice(range.fromMs, range.toMs, now, (s, sl, k, a) => {
    const p = pools.find((x) => x.takes(s, sl));
    if (!p || p.learning) return;
    const key = keyOf(group, s, sl, a);
    if (key == null) return;
    let m = sums.get(key);
    if (!m) sums.set(key, (m = new Map()));
    const id = poolId(p, w);
    m.set(id, (m.get(id) ?? 0) + sl.cost * k * (p.weights[sl.model] ?? 1));
    if (a < tracked(p)) extra.add(`${id}#${key}`);
  });
  const byId = new Map(pools.map((p) => [poolId(p, w), p]));
  const rows: QuotaShareRow[] = [...sums.entries()]
    .map(([key, m]) => ({
      key,
      shares: [...m.entries()]
        // rate = 100 / weeklyUsd percent per weighted $
        .map(([id, usd]) => ({ poolId: id, percent: (usd / byId.get(id)!.weeklyUsd) * 100, extrapolated: extra.has(`${id}#${key}`) }))
        .filter((x) => x.percent > 0.005)
        .sort((a, b) => b.percent - a.percent),
    }))
    .filter((r) => r.shares.length > 0);
  // the current weekly window (mock: resets every Monday 09:00 local): estimate from the same formula, and the vendor's
  // number a little off from it (web use, usage before tracking)
  const ws = weekStart(now);
  const week = new Map<MockPool, number>();
  eachSlice(ws, now, now, (s, sl, k) => {
    const p = pools.find((x) => x.takes(s, sl));
    if (p && !p.learning) week.set(p, (week.get(p) ?? 0) + sl.cost * k * (p.weights[sl.model] ?? 1));
  });
  const estNow = (p: MockPool) => ((week.get(p) ?? 0) / p.weeklyUsd) * 100;
  return {
    pools: pools.map(
      (p): QuotaSharePool => ({
        id: poolId(p, w),
        subscriptionId: p.subscriptionId,
        label: p.label,
        harness: p.harness,
        windowKind: w,
        scope: p.scope,
        usedPercentNow: p.learning ? LEARNING_USED_NOW : Math.min(100, Math.round(estNow(p) / p.estimateOfUsed)),
        estimatePercentNow: p.learning ? null : estNow(p),
        rate: {
          status: p.learning ? "learning" : "ready",
          percentPerUsd: p.learning ? null : 100 / p.weeklyUsd,
          uncertainty: p.learning ? null : p.uncertainty,
          evidenceDays: p.learning?.evidenceDays ?? Math.floor(p.trackedDaysAgo),
          evidencePercent: p.learning?.evidencePercent ?? 60,
          needDays: p.learning?.needDays ?? null,
          trackedFromMs: tracked(p),
        },
      }),
    ),
    rows,
  };
}

export function mockQuotaWeights(): QuotaModelWeight[] {
  const out: QuotaModelWeight[] = [];
  for (const p of POOLS)
    for (const [model, weight] of Object.entries(p.weights))
      out.push({
        poolId: poolId(p, "weekly"),
        model,
        weight,
        reference: model === p.reference,
        confidence: model === p.reference ? "high" : weight !== 1 ? "medium" : "default",
        evidencePercent: model === p.reference ? 38 : weight !== 1 ? 14 : 0,
      });
  // asked for, at the published multiple: not learned yet
  return out.map((w) => (w.model.endsWith(" [Fast]") ? { ...w, model: w.model.replace("]", "?]"), confidence: "default", evidencePercent: 3, officialMultiple: 2 } : w));
}
