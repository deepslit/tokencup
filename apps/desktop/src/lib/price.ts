import type { PriceSource } from "@tokencup/contract";

/**
 * Where a cost comes from (contract 0.29.0, docs/design/PRICES.md): a missing price is never shown as $0. Pure, tested
 * with `node --test`.
 */
/** The optional 0.29.0 fields: a request or a model has `priceSource`, a sum over requests the other two. */
export interface Priced {
  priceSource?: PriceSource;
  priceFrom?: string;
  estimatedCostUsd?: number;
  unpricedRequests?: number;
}

/** A cost with the parts that aren't from a real price. */
export interface CostMix {
  costUsd: number;
  estimatedUsd: number;
  unpriced: number;
  /** the model whose price every estimated part uses, when there is exactly one */
  from: string | null;
}

/** "none": no price at all, show 无价格 instead of $0. "estimated": all of it is. "partial": some is. */
export type CostKind = "listed" | "estimated" | "partial" | "none";

export function costKind(m: CostMix): CostKind {
  if (m.unpriced > 0 && m.costUsd <= 0) return "none";
  if (m.unpriced > 0) return "partial";
  if (m.estimatedUsd <= 0) return "listed";
  return m.estimatedUsd >= m.costUsd * 0.999 ? "estimated" : "partial";
}

/** Mix of a sum that carries `estimatedCostUsd` / `unpricedRequests` (Overview, breakdowns, sessions, projects, live). */
export function mixOfSum(costUsd: number, p: Priced): CostMix {
  return { costUsd, estimatedUsd: p.estimatedCostUsd ?? 0, unpriced: p.unpricedRequests ?? 0, from: null };
}

/** A sum with its estimated and unpriced parts. */
export type CostSum = { costUsd: number } & Priced;

/** Such sums added up (a day of sessions, a project's harnesses): again a row with the same three fields. */
export function addSums(rows: readonly CostSum[]): CostSum {
  let costUsd = 0;
  let estimatedCostUsd = 0;
  let unpricedRequests = 0;
  for (const r of rows) {
    costUsd += r.costUsd;
    estimatedCostUsd += r.estimatedCostUsd ?? 0;
    unpricedRequests += r.unpricedRequests ?? 0;
  }
  return { costUsd, estimatedCostUsd, unpricedRequests };
}

/** A recap's total has no fields of its own; its harnesses add up to it. */
export function recapMix(r: { costUsd: number; byHarness: readonly CostSum[] }): CostMix {
  return mixOfSum(r.costUsd, addSums(r.byHarness));
}

/** Requests or model rows with optional exact billing parts. */
type PriceRow = { costUsd: number; requests: number } & Priced;

export function mixOfRows(rows: readonly (PriceRow & { billing?: PriceRow[] })[]): CostMix {
  const m: CostMix = { costUsd: 0, estimatedUsd: 0, unpriced: 0, from: null };
  const froms = new Set<string | null>();
  for (const r of rows) {
    m.costUsd += r.costUsd;
    if (r.billing) {
      // Historical amounts can differ from the current local catalog.
      for (const part of r.billing) {
        m.unpriced += part.unpricedRequests ?? 0;
        m.estimatedUsd += part.estimatedCostUsd ?? 0;
        if (part.estimatedCostUsd) froms.add(part.priceFrom ?? null);
      }
    } else if (r.priceSource === "none") m.unpriced += r.requests;
    else if (r.priceSource === "estimated") {
      m.estimatedUsd += r.costUsd;
      froms.add(r.priceFrom ?? null);
    }
  }
  if (froms.size === 1) m.from = [...froms][0];
  return m;
}

/** Status of the amount shown. A zero budget allows no expense. Only a
 * blank budget disables it. Ratios have no meaning for a zero limit. */
export function budgetStatus(cost: number, limit: number | null | undefined, kind: CostKind) {
  if (kind === "none" || limit == null || limit < 0 || !Number.isFinite(limit) || !Number.isFinite(cost) || cost < 0) return null;
  const ratio = limit > 0 ? cost / limit : NaN;
  return { limit, over: cost > limit, ratio: Number.isFinite(ratio * 100) ? ratio : null };
}

/** A typed price: "" is null (not given), anything that isn't a number ≥ 0 is undefined (invalid). */
export function parsePrice(text: string): number | null | undefined {
  if (!text.trim()) return null;
  const s = text.trim().replace(/^\$/, "");
  if (!/^(\d+\.?\d*|\.\d+)$/.test(s)) return undefined;
  const value = Number(s);
  return Number.isFinite(value) ? value : undefined;
}

/** The native store limits the trimmed key in UTF-8 bytes, including its tier. */
export function validPriceModel(text: string) {
  const id = text.trim();
  return !!id && id.length <= 512 && !/\p{Cc}/u.test(id) && new TextEncoder().encode(id).length <= 512;
}
