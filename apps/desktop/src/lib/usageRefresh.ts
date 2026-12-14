import type { Harness, UsageUpdated } from "@tokencup/contract";
import type { Query, QueryClient } from "@tanstack/react-query";

/**
 * Which usage reads follow a `usage://updated` event, and how fast (docs/design/FRONTEND-PERF.md). During a busy
 * session the event comes about once a second and every refetch after it misses the backend's response cache, so the
 * reads are split by cost. A read after a quiet spell always runs at once; only the repeats are spaced out, and the
 * last event of a burst is always followed by one refetch.
 */
export interface UsageScope {
  /** The read is filtered to one harness. */
  harness?: Harness | null;
  /** End of the read's range; null = no range. */
  toMs?: number | null;
  /** Rows asked for; set on row lists only (sessions, request log). */
  limit?: number;
}
export type UsageLane = "light" | "list" | "slow";
export const LANE_MS: Record<UsageLane, number> = { light: 2_500, list: 5_000, slow: 30_000 };
/** Lists from this size up are heavy: the 24 h timeline (500), a project's sessions (200 and 2,000). */
export const BIG_LIST = 200;

/** Query `meta` of a usage read. Reads without it are "light" and follow every event. */
export const usageMeta = (usage: UsageScope) => ({ usage });
const scopeOf = (q: Pick<Query, "meta">) => (q.meta as { usage?: UsageScope } | undefined)?.usage ?? {};

export function laneOf(s: UsageScope, now: number): UsageLane {
  // a range that is over changes only by late imports
  if ((s.toMs != null && s.toMs <= now) || (s.limit ?? 0) >= BIG_LIST) return "slow";
  return s.limit != null ? "list" : "light";
}

/** Harnesses the events named since the lane's last run; null = an event named none, so anything may have changed. */
type Touched = ReadonlySet<Harness> | null;

/**
 * Does this read run with `lane`? A read filtered to a harness the events didn't name drops to the slow lane instead
 * of being skipped: a project that was re-resolved can ride on another harness's event.
 */
export function runsIn(lane: UsageLane, s: UsageScope, touched: Touched, now: number): boolean {
  const own = !s.harness || !touched || touched.has(s.harness);
  return lane === (own ? laneOf(s, now) : "slow");
}

/** Quota-share reads: refetched on quota-shares://updated, not on every log append (0.27.1). */
export const isShareQuery = (q: { queryKey: readonly unknown[] }) => q.queryKey[0] === "usage" && (q.queryKey[1] === "quota-shares" || q.queryKey[1] === "quota-weights");

/**
 * `usage://updated` → refetches: only active queries (inactive ones are just marked stale), and nothing while the
 * window is hidden; what is pending then runs when it becomes visible.
 */
export function usageRefresher(qc: QueryClient) {
  const lanes = (Object.keys(LANE_MS) as UsageLane[]).map((lane) => {
    let touched: Set<Harness> | null = new Set();
    const t = throttledVisible(() => {
      const hit = touched;
      touched = new Set();
      const now = Date.now();
      void qc.invalidateQueries({ queryKey: ["usage"], predicate: (q) => !isShareQuery(q) && runsIn(lane, scopeOf(q), hit, now), refetchType: "active" });
      if (lane === "light") void qc.invalidateQueries({ queryKey: ["sync"], refetchType: "active" });
    }, LANE_MS[lane]);
    return {
      fire: (harnesses: Harness[]) => {
        if (!harnesses.length) touched = null;
        else for (const h of harnesses) touched?.add(h);
        t.fire();
      },
      dispose: t.dispose,
    };
  });
  return {
    /** No event = anything may have changed. */
    fire: (e?: Pick<UsageUpdated, "harnesses">) => lanes.forEach((l) => l.fire(e?.harnesses ?? [])),
    dispose: () => lanes.forEach((l) => l.dispose()),
  };
}

/** Runs `work` at most once per `ms`; while the window is hidden it waits and runs once on becoming visible. */
export function throttledVisible(work: () => void, ms: number) {
  let last = 0;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let pending = false;
  let disposed = false;
  const run = () => {
    timer = null;
    if (disposed || document.visibilityState === "hidden") return;
    pending = false;
    last = Date.now();
    work();
  };
  const onVisibility = () => {
    if (document.visibilityState === "hidden") {
      if (timer != null) clearTimeout(timer);
      timer = null;
    } else if (pending && timer == null) {
      // The backend and the window both signal a catch-up. Coalesce them
      // with events already queued while hidden, including other listeners
      // on this same visibilitychange.
      timer = setTimeout(run, 0);
    }
  };
  document.addEventListener("visibilitychange", onVisibility);
  return {
    fire: () => {
      if (disposed) return;
      pending = true;
      if (timer != null || document.visibilityState === "hidden") return;
      timer = setTimeout(run, Math.max(0, last + ms - Date.now()));
    },
    dispose: () => {
      disposed = true;
      if (timer != null) clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    },
  };
}
