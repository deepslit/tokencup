import type { TokenCounts } from "@tokencup/contract";

export type ModelUsage = { key: string; tokens: TokenCounts };

export function totalTokens(t: TokenCounts): number {
  return t.input + t.output + t.cacheRead + t.cacheWrite + t.cacheWrite1h;
}

/** Never count the folded overview bucket as a model. Keep cached rows in their original order. */
export function modelTokens(rows: readonly ModelUsage[], search = "") {
  const q = search.trim().toLowerCase();
  const matches = rows
    .filter((row) => row.key !== "__other__" && row.key.toLowerCase().includes(q))
    .map(({ key, tokens }) => ({ key, tokens, total: totalTokens(tokens) }))
    .sort((a, b) => b.total - a.total || a.key.localeCompare(b.key));
  return { matches, total: matches.reduce((sum, row) => sum + row.total, 0) };
}
