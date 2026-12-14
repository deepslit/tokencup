import type { Harness, ModelStats } from "@tokencup/contract";

import { modelIdentity, splitModelTier } from "./modelTier.ts";

export type Vendor = "anthropic" | "openai" | "google" | "moonshot" | "zhipu" | "mimo" | "deepseek" | "other";
export const VENDORS: Vendor[] = ["anthropic", "openai", "google", "moonshot", "zhipu", "mimo", "deepseek", "other"];
export const VENDOR_NAME: Record<Vendor, string> = {
  anthropic: "Anthropic",
  openai: "OpenAI",
  google: "Google",
  moonshot: "Moonshot",
  zhipu: "Zhipu",
  mimo: "MiMo",
  deepseek: "DeepSeek",
  other: "",
};

/** Bare model id: drops a provider path (`openrouter/anthropic/…`) and a `[1m]`-style tag. */
const bare = (model: string) => model.toLowerCase().split("/").pop()!.replace(/\[.*?\]$/, "");

export function vendorOf(model: string): Vendor {
  const m = bare(splitModelTier(model).base);
  if (/^(claude|anthropic)/.test(m)) return "anthropic";
  if (/^(gpt|o\d|codex|openai|chatgpt)/.test(m)) return "openai";
  if (/^(gemini|gemma|google)/.test(m)) return "google";
  if (/^(kimi|moonshot)/.test(m)) return "moonshot";
  if (/^(glm|chatglm|zhipu|codegeex)/.test(m)) return "zhipu";
  if (/^(mimo|xiaomi)/.test(m)) return "mimo";
  if (/^deepseek/.test(m)) return "deepseek";
  return "other";
}

/** Effort / reasoning suffixes that are the same model run differently. */
const EFFORT = /-(xhigh|high|medium|med|low|minimal|max|none)$/;

/** Family id: `gemini-4-hydrogen-high` → `gemini-4-hydrogen`, `claude-opus-5-5-20261101` → `claude-opus-5-5`. */
export function familyOf(model: string): string {
  const key = modelIdentity(model);
  const { base, suffix } = splitModelTier(key);
  if (suffix === " [Raw]") return key;
  let m = bare(base).replace(/-\d{8}$/, "");
  while (EFFORT.test(m)) m = m.replace(EFFORT, "");
  return m + suffix;
}

/** One family (or one variant row) with metrics merged from its rows, weighted sensibly. */
export interface ModelGroup {
  key: string;
  label: string;
  vendor: Vendor;
  harnesses: Harness[];
  rows: ModelStats[];
  /** distinct model ids inside the family */
  variants: string[];
  stats: ModelStats;
}

const wavg = (rows: ModelStats[], v: (m: ModelStats) => number | null, w: (m: ModelStats) => number) => {
  let num = 0;
  let den = 0;
  for (const r of rows) {
    const x = v(r);
    if (x == null || !Number.isFinite(x)) continue;
    num += x * w(r);
    den += w(r);
  }
  return den > 0 ? num / den : null;
};

/** Merge rows (same family across harnesses / variants) into one ModelStats. */
export function mergeStats(model: string, rows: ModelStats[]): ModelStats {
  if (rows.length === 1) return rows[0];
  const req = (m: ModelStats) => Math.max(1, m.requests);
  const out = (m: ModelStats) => Math.max(1, m.tokens.output);
  const sum = (f: (m: ModelStats) => number) => rows.reduce((a, r) => a + f(r), 0);
  const top = [...rows].sort((a, b) => b.requests - a.requests)[0];
  return {
    model,
    harness: top.harness,
    requests: sum((m) => m.requests),
    tokens: {
      input: sum((m) => m.tokens.input),
      output: sum((m) => m.tokens.output),
      cacheRead: sum((m) => m.tokens.cacheRead),
      cacheWrite: sum((m) => m.tokens.cacheWrite),
      cacheWrite1h: sum((m) => m.tokens.cacheWrite1h),
      reasoning: sum((m) => m.tokens.reasoning),
    },
    costUsd: sum((m) => m.costUsd),
    avgTtftMs: wavg(rows, (m) => m.avgTtftMs, req),
    p50TtftMs: wavg(rows, (m) => m.p50TtftMs, req),
    outputTokensPerSec: wavg(rows, (m) => m.outputTokensPerSec, out),
    // a variant without a price (0.29.0) must not pull the average down
    costPerMOutput: wavg(rows, (m) => (m.priceSource === "none" ? null : m.costPerMOutput), out),
    cacheHitRate: wavg(rows, (m) => m.cacheHitRate, req) ?? 0,
    errorRate: wavg(rows, (m) => m.errorRate, req) ?? 0,
    thumbsUpRate: wavg(rows, (m) => m.thumbsUpRate, req),
    timingEstimated: rows.some((m) => m.timingEstimated),
  };
}

/** Group rows by family (or by exact model id when `byFamily` is false). */
export function groupModels(rows: ModelStats[], byFamily: boolean): ModelGroup[] {
  const map = new Map<string, ModelStats[]>();
  for (const r of rows) {
    const k = byFamily ? familyOf(r.model) : modelIdentity(r.model);
    const list = map.get(k);
    if (list) list.push(r);
    else map.set(k, [r]);
  }
  return [...map.entries()].map(([key, rs]) => ({
    key,
    label: key,
    vendor: vendorOf(rs[0].model),
    harnesses: [...new Set(rs.map((r) => r.harness))],
    rows: rs,
    variants: [...new Set(rs.map((r) => modelIdentity(r.model)))],
    stats: mergeStats(key, rs),
  }));
}
