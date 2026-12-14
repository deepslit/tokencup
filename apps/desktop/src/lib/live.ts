import type { LiveSession, LiveStats, SessionActivity } from "@tokencup/contract";

/**
 * Live sessions (docs/design/LIVE-SESSIONS.md, revised by SUBSCRIPTIONS.md / contract 0.8.0):
 * a session whose turn ended (`waiting_input`) is simply "本轮完成" — not "waiting for you", no
 * amber, no pulse, no count. `waiting_approval` is a guess (a tool call without a result), shown as
 * a small "可能需要确认" next to an otherwise running session.
 */

/** Finished turns and ended sessions fade out of the widget after this long (WIDGET-TIERS.md). */
export const ENDED_FADE_MS = 2 * 60_000;

/** Mid-turn: running, or (a guess) stuck on a tool approval. */
export const isActive = (a: SessionActivity) => a === "running" || a === "waiting_approval";

/** The turn is over: "本轮完成", or the session ended. */
export const isFinished = (a: SessionActivity) => a === "waiting_input" || a === "ended";

const RANK: Record<SessionActivity, number> = { running: 0, waiting_approval: 0, waiting_input: 1, idle: 2, ended: 3 };

/** Running first (longest turn first), then the most recently finished, idle, ended. */
export function sortLive(list: LiveSession[]): LiveSession[] {
  return [...list].sort(
    (a, b) => RANK[a.activity] - RANK[b.activity] || (isActive(a.activity) ? a.activitySinceMs - b.activitySinceMs : b.activitySinceMs - a.activitySinceMs),
  );
}

export interface LiveSummary {
  /** running + waiting_approval (still inside a turn) */
  running: number;
  /** turns finished / sessions ended within ENDED_FADE_MS, newest first */
  recent: LiveSession[];
}

export function summarizeLive(list: LiveSession[] | undefined, now: number): LiveSummary {
  const out: LiveSummary = { running: 0, recent: [] };
  for (const s of list ?? []) {
    if (isActive(s.activity)) out.running++;
    else if (isFinished(s.activity) && recentlyFinished(s, now)) out.recent.push(s);
  }
  out.recent.sort((a, b) => finishedAt(b) - finishedAt(a));
  return out;
}

const finishedAt = (s: LiveSession) => (s.activity === "ended" ? (s.endedMs ?? s.activitySinceMs) : s.activitySinceMs);
const recentlyFinished = (s: LiveSession, now: number) => now - finishedAt(s) < ENDED_FADE_MS;

/** "0:42", "6:05", "1:12:40" — a running timer. */
export function timer(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const ss = String(s % 60).padStart(2, "0");
  return h > 0 ? `${h}:${String(m).padStart(2, "0")}:${ss}` : `${m}:${ss}`;
}

/** Widget: what is running, plus turns that finished in the last ENDED_FADE_MS (they fade out). */
export const visibleInWidget = (s: LiveSession, now: number) => isActive(s.activity) || (isFinished(s.activity) && recentlyFinished(s, now));

/** Context occupancy in %, or null when the backend doesn't know it (unknown is never shown as 0). */
export const contextPct = (s: LiveSession): number | null => (s.contextTokens && s.contextWindow ? (s.contextTokens / s.contextWindow) * 100 : null);

export const contextColor = (pct: number) => (pct >= 90 ? "var(--bad)" : pct >= 75 ? "var(--warn)" : "var(--ink-3)");

/** ms left on the prompt cache (`cacheExpiresMs`); ≤ 0 when expired, unknown, or the session ended. */
export const cacheLeftMs = (s: LiveSession, now: number): number => (s.cacheExpiresMs != null && s.activity !== "ended" ? s.cacheExpiresMs - now : 0);

/** Until when a view of these sessions needs 1 s ticks: forever while a turn runs, else until the last cache countdown ends. */
export function tickUntil(list: LiveSession[]): number {
  let until = 0;
  for (const s of list) {
    if (isActive(s.activity)) return Infinity;
    if (s.activity !== "ended" && s.cacheExpiresMs != null) until = Math.max(until, s.cacheExpiresMs);
  }
  return until;
}

/** Timer reference: the running turn's start, else when the current state began. */
export const timerStart = (s: LiveSession) => (isActive(s.activity) && s.turnStartedMs ? s.turnStartedMs : s.activitySinceMs);

export const ACTIVITY_COLOR: Record<SessionActivity, string> = {
  running: "var(--good)",
  // still in the turn — the approval part is only a guess, so no warning colour
  waiting_approval: "var(--good)",
  waiting_input: "var(--ink-3)",
  idle: "var(--ink-4)",
  ended: "var(--ink-4)",
};

/** Recorded output across the last minute. Preserve sub-unit rates until display. */
export function liveSpeed(live: LiveStats | undefined): number | null {
  const s = live?.outputTokensPerSec;
  if (s == null || !Number.isFinite(s) || s < 0) return null;
  return s > 0 || (live?.activeSessions ?? 0) > 0 ? s : null;
}

export function rateText(value: number | null, format: (n: number) => string = String): string {
  if (value == null || !Number.isFinite(value) || value < 0) return "—";
  return value > 0 && value < 1 ? "<1" : format(Math.round(value));
}

/** Median per completed request with usable timing, weighted by request, over the last five minutes. */
export function requestMedianSpeed(live: LiveStats | undefined): number | null {
  const s = live?.sessionOutputTokensPerSec;
  return s != null && s > 0 && Number.isFinite(s) ? s : null;
}

/** Never infer current output from sessions with recent activity, including on older backends. */
export function outputSessions(live: LiveStats | undefined): number | null {
  return live?.outputByHarness?.reduce((sum, r) => sum + r.sessions, 0) ?? null;
}

/** Also age away tool-only sessions when the series has no bars. */
export function liveInterval(live: LiveStats | undefined): number | false {
  if (!live) return false;
  // A last usage event can precede publication of the throttled snapshot.
  if (live.refreshPending) return 1_250;
  if (live.outputTokensPerSec > 0) return 5_000;
  if (live.activeSessions > 0 || live.tokensPerSecSeries.some((x) => x > 0)) return 30_000;
  return false;
}
