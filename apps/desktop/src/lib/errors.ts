import type { ErrorKind, RequestRow, UsagePoint } from "@tokencup/contract";

/*
 * Contract 0.23.0 (backend B60) request fields. All optional on the wire: rows written before 0.23.0 (and history
 * still being backfilled after an install) carry null, and the UI then falls back ("N 次失败", context from the
 * token counts, no effort pill).
 */
export type { ErrorKind };

export const ERROR_KINDS: ErrorKind[] = ["rate_limit", "overloaded", "context_overflow", "auth", "network", "timeout", "other"];

export const errorKindOf = (r: RequestRow): ErrorKind | null => r.errorKind ?? null;
export const errorsByKindOf = (p: UsagePoint): Partial<Record<ErrorKind, number>> | null => p.errorsByKind ?? null;
/** What the model saw (input + cache read + cache write); computed from the tokens for rows without the field. */
export const contextOf = (r: RequestRow): number => r.contextTokens ?? r.tokens.input + r.tokens.cacheRead + r.tokens.cacheWrite + r.tokens.cacheWrite1h;
/** Reasoning effort as logged ("high", "8k"); null when not logged. */
export const effortOf = (r: RequestRow): string | null => r.effort ?? null;
