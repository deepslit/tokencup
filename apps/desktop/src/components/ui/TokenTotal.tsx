import type { TokenCounts } from "@tokencup/contract";
import { int, tokens, totalTokens } from "@/lib/format";

/** Keep table columns compact while exposing the exact count on hover. */
export function TokenTotal({ counts }: { counts: TokenCounts }) {
  const total = totalTokens(counts);
  return <span title={int(total)}>{tokens(total)}</span>;
}
