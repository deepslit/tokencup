/**
 * Ranking rules for the Models page. Pure, tested with `node --test`.
 */

interface PriceLike {
  costUsd: number;
  costPerMOutput: number | null;
}
interface CacheLike {
  cacheHitRate: number | null;
}

/** $ per 1M output tokens, or null for a model with no cost (unpriced or free): it shows "—" and never ranks as cheapest. */
export function pricedPerM(m: PriceLike): number | null {
  return m.costUsd > 0 && m.costPerMOutput != null && m.costPerMOutput > 0 ? m.costPerMOutput : null;
}

/** Sort comparator on a value that may be missing: missing values go last in either direction. */
export function rankCompare(x: number | null, y: number | null, desc: boolean): number {
  if (x == null || y == null) return x == null ? (y == null ? 0 : 1) : -1;
  return desc ? y - x : x - y;
}

/** The entry with the highest cache hit rate; only entries that have one (> 0). Ties keep the first. */
export function bestCache<T>(items: readonly T[], stats: (x: T) => CacheLike): T | null {
  let best: T | null = null;
  let top = 0;
  for (const x of items) {
    const v = stats(x).cacheHitRate;
    if (v != null && v > top) {
      best = x;
      top = v;
    }
  }
  return best;
}
