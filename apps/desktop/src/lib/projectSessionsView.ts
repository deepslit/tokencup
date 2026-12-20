import type {
  Harness,
  ProjectActivityBucket,
  ProjectHarnessCount,
  ProjectLongestItem,
  ProjectSummary,
  ProjectTaskStats,
  SessionQuery,
  SessionSort,
  SessionSummary,
  TimeRange,
} from "@tokencup/contract";
import type { TokenCounts } from "@tokencup/contract";

const sumTokens = (t: TokenCounts) =>
  t.input + t.output + t.cacheRead + t.cacheWrite + t.cacheWrite1h + t.reasoning;
import { type CostSum } from "./price.ts";
import { DAY, HOUR, dayStart } from "./range.ts";
import {
  findSessionInTasks,
  hasAgentBreakdown,
  isGroupedTask,
  taskWallSpanMs,
} from "./taskGroups.ts";

export type ResolvedTaskSelection = NonNullable<ReturnType<typeof findSessionInTasks>>;

/** Backend-paginated page size for `/projects/:id/sessions` (matches SessionsPage & P95 budget). */
export const PROJECT_SESSIONS_PAGE_SIZE = 50;

export interface ProjectRangeStats {
  count: number;
  rootTasks: number;
  rawCount: number;
  requests: number;
  cost: CostSum;
  tokens: number;
  avg: number;
  longest: ProjectLongestItem | null;
  busy: number | null;
  awaiting: number | null;
  harness: { key: Harness; cost: CostSum; count: number }[];
  buckets: { ts: number; n: number }[];
  bucketMs: number;
}

export function projectRangeBuckets(range: TimeRange): {
  bucketMs: number;
  starts: number[];
} {
  const span = Math.max(0, range.toMs - range.fromMs);
  if (span <= 0) {
    return { bucketMs: HOUR, starts: [range.fromMs] };
  }
  const days = Math.round(
    (dayStart(range.toMs - 1, 1) - dayStart(range.fromMs, 0)) / DAY,
  );
  const bucketMs = days <= 1 || span <= DAY ? HOUR : days <= 62 ? DAY : 7 * DAY;
  const n = Math.max(
    1,
    Math.ceil(bucketMs === HOUR ? span / HOUR : days / (bucketMs / DAY)),
  );
  const starts = Array.from({ length: n }, (_, i) =>
    bucketMs === HOUR
      ? range.fromMs + i * HOUR
      : dayStart(range.fromMs, i * (bucketMs / DAY)),
  );
  return { bucketMs, starts };
}

/**
 * Build full-range project statistics strictly from `get_project` (`ProjectSummary` + `taskStats`).
 * Because these values come from the backend's full-range aggregation rather than the current
 * 50-row page slice, paging, searching, collapsing/expanding tasks, or toggling raw view never
 * alters project cost, request count, or token totals.
 */
export function buildProjectRangeStats(
  project: ProjectSummary | null | undefined,
  range: TimeRange,
  grouped: boolean,
): ProjectRangeStats | null {
  if (project === undefined) return null;

  const fallbackGrid = projectRangeBuckets(range);
  if (project === null) {
    return {
      count: 0,
      rootTasks: 0,
      rawCount: 0,
      requests: 0,
      cost: { costUsd: 0 },
      tokens: 0,
      avg: 0,
      longest: null,
      busy: null,
      awaiting: null,
      harness: [],
      buckets: fallbackGrid.starts.map((ts) => ({ ts, n: 0 })),
      bucketMs: fallbackGrid.bucketMs,
    };
  }

  const ts = project.taskStats ?? null;
  const rootTasks = ts ? ts.rootTasks : project.sessions;
  const rawCount = ts ? ts.rawSessions : project.sessions;
  const count = grouped ? rootTasks : rawCount;
  const avg = grouped
    ? (ts?.avgTaskDurationMs ?? 0)
    : (ts?.avgSessionDurationMs ?? 0);
  const longest = grouped
    ? (ts?.longestTask ?? null)
    : (ts?.longestSession ?? null);

  const countByHarness = new Map<Harness, { tasks: number; sessions: number }>();
  for (const c of ts?.byHarnessCounts ?? []) {
    countByHarness.set(c.harness, { tasks: c.tasks, sessions: c.sessions });
  }

  const harness = project.byHarness
    .filter((b): b is typeof b & { harness: Harness } => b.harness != null)
    .map((b) => {
      const hc = countByHarness.get(b.harness);
      return {
        key: b.harness,
        cost: {
          costUsd: b.costUsd,
          ...(b.estimatedCostUsd != null
            ? { estimatedCostUsd: b.estimatedCostUsd }
            : null),
          ...(b.unpricedRequests != null
            ? { unpricedRequests: b.unpricedRequests }
            : null),
        },
        count: hc ? (grouped ? hc.tasks : hc.sessions) : b.sessions,
      };
    })
    .sort((a, b) => b.cost.costUsd - a.cost.costUsd);

  const bucketMs =
    ts && ts.buckets.length > 0 ? ts.bucketMs : fallbackGrid.bucketMs;
  const buckets =
    ts && ts.buckets.length > 0
      ? ts.buckets.map((b) => ({
          ts: b.tsMs,
          n: grouped ? b.tasks : b.sessions,
        }))
      : fallbackGrid.starts.map((tsMs) => ({ ts: tsMs, n: 0 }));

  return {
    count,
    rootTasks,
    rawCount,
    requests: project.requests,
    cost: {
      costUsd: project.costUsd,
      ...(project.estimatedCostUsd != null
        ? { estimatedCostUsd: project.estimatedCostUsd }
        : null),
      ...(project.unpricedRequests != null
        ? { unpricedRequests: project.unpricedRequests }
        : null),
    },
    tokens: sumTokens(project.tokens),
    avg,
    longest,
    busy: ts?.busyMs ?? null,
    awaiting: ts?.awaitingUserMs ?? null,
    harness,
    buckets,
    bucketMs,
  };
}

export function buildProjectSessionsPageQuery(opts: {
  range: TimeRange;
  projectId: string;
  search: string;
  grouped: boolean;
  sort: SessionSort;
  page: number;
  pageSize?: number;
}): SessionQuery {
  const pageSize = opts.pageSize ?? PROJECT_SESSIONS_PAGE_SIZE;
  const trimmed = opts.search.trim();
  return {
    range: opts.range,
    harness: null,
    projectId: opts.projectId,
    search: trimmed.length > 0 ? trimmed : null,
    groupByTask: opts.grouped,
    sort: opts.sort,
    limit: pageSize + 1,
    offset: Math.max(0, opts.page) * pageSize,
  };
}

export function sliceProjectSessionsPage(
  fetched: SessionSummary[] | undefined,
  pageSize = PROJECT_SESSIONS_PAGE_SIZE,
): { rows: SessionSummary[]; hasNext: boolean } {
  if (!fetched || fetched.length === 0) {
    return { rows: [], hasNext: false };
  }
  return {
    rows: fetched.slice(0, pageSize),
    hasNext: fetched.length > pageSize,
  };
}

export function findSelectedInRows(
  rows: SessionSummary[],
  selId: string | null,
  harness: Harness | null,
  selOwn: boolean,
  grouped: boolean,
): ResolvedTaskSelection | null {
  if (!selId) return null;
  if (grouped) {
    return findSessionInTasks(rows, selId, harness, selOwn);
  }
  const found = rows.find(
    (s) => s.sessionId === selId && (!harness || s.harness === harness),
  );
  return found
    ? { root: found, target: found, isChild: false, isMainOwn: false }
    : null;
}

export function resolveSelectedProjectSession(opts: {
  pageRows: SessionSummary[];
  lookupRows: SessionSummary[] | undefined;
  selId: string | null;
  harness: Harness | null;
  selOwn: boolean;
  grouped: boolean;
}): { resolved: ResolvedTaskSelection | null; onCurrentPage: boolean } {
  const onPage = findSelectedInRows(
    opts.pageRows,
    opts.selId,
    opts.harness,
    opts.selOwn,
    opts.grouped,
  );
  if (onPage) {
    return { resolved: onPage, onCurrentPage: true };
  }
  const fromLookup = opts.lookupRows
    ? findSelectedInRows(
        opts.lookupRows,
        opts.selId,
        opts.harness,
        opts.selOwn,
        opts.grouped,
      )
    : null;
  return { resolved: fromLookup, onCurrentPage: false };
}

export function shouldTaskRowAutoExpand(opts: {
  task: SessionSummary;
  searchQuery: string;
  expandedKeys: ReadonlySet<string>;
  resolved: ResolvedTaskSelection | null;
}): boolean {
  const { task, searchQuery, expandedKeys, resolved } = opts;
  const expandable = isGroupedTask(task) || hasAgentBreakdown(task);
  if (!expandable) return false;
  const key = `${task.harness}:${task.sessionId}`;
  if (expandedKeys.has(key)) return true;
  if (
    searchQuery.trim().length > 0 &&
    ((task.matchedChildIds?.length ?? 0) > 0 || (task.matchedAgentIds?.length ?? 0) > 0)
  ) {
    return true;
  }
  if (
    resolved &&
    resolved.root.sessionId === task.sessionId &&
    resolved.root.harness === task.harness &&
    (resolved.isChild || resolved.isMainOwn)
  ) {
    return true;
  }
  return false;
}

export function sortSessionSummaries(
  rows: SessionSummary[],
  sort: SessionSort | null | undefined,
): SessionSummary[] {
  const mode: SessionSort = sort ?? "time";
  const copy = [...rows];
  copy.sort((a, b) => {
    if (mode === "cost") {
      const dc = b.costUsd - a.costUsd;
      if (dc !== 0) return dc;
    } else if (mode === "duration") {
      const dd = taskWallSpanMs(b) - taskWallSpanMs(a);
      if (dd !== 0) return dd;
    }
    const dt = b.lastActiveMs - a.lastActiveMs;
    if (dt !== 0) return dt;
    if (a.harness !== b.harness) return a.harness < b.harness ? -1 : 1;
    return a.sessionId < b.sessionId ? -1 : a.sessionId > b.sessionId ? 1 : 0;
  });
  return copy;
}

/**
 * Pure task/raw stats builder used by the browser mock DataSource and regression tests
 * to mirror `Store::project_task_stats`.
 */
export function computeTaskStatsFromSummaries(
  rawRows: SessionSummary[],
  groupedRows: SessionSummary[],
  range: TimeRange,
): ProjectTaskStats {
  const { bucketMs, starts } = projectRangeBuckets(range);
  const buckets: ProjectActivityBucket[] = starts.map((tsMs) => ({
    tsMs,
    tasks: 0,
    sessions: 0,
  }));

  const bucketIndexFor = (startedMs: number): number => {
    const start = Math.max(startedMs, range.fromMs);
    if (bucketMs === HOUR) {
      return Math.floor((start - range.fromMs) / HOUR);
    }
    return Math.floor(
      Math.round((dayStart(start, 0) - dayStart(range.fromMs, 0)) / DAY) /
        (bucketMs / DAY),
    );
  };

  const byH = new Map<Harness, { tasks: number; sessions: number }>();
  let rawDurTotal = 0;
  let longestSession: ProjectLongestItem | null = null;
  let busyMs: number | null = null;
  let awaitingUserMs: number | null = null;

  for (const r of rawRows) {
    const dur = taskWallSpanMs(r);
    rawDurTotal += dur;
    if (!longestSession || dur > longestSession.durationMs) {
      longestSession = {
        harness: r.harness,
        sessionId: r.sessionId,
        title: r.title,
        durationMs: dur,
      };
    }
    if (r.busyMs != null) busyMs = (busyMs ?? 0) + r.busyMs;
    if (r.awaitingUserMs != null) {
      awaitingUserMs = (awaitingUserMs ?? 0) + r.awaitingUserMs;
    }
    const hc = byH.get(r.harness) ?? { tasks: 0, sessions: 0 };
    hc.sessions += 1;
    byH.set(r.harness, hc);
    const bi = bucketIndexFor(r.startedMs);
    if (bi >= 0 && bi < buckets.length) buckets[bi].sessions += 1;
  }

  let taskDurTotal = 0;
  let longestTask: ProjectLongestItem | null = null;
  for (const t of groupedRows) {
    const dur = taskWallSpanMs(t);
    taskDurTotal += dur;
    if (!longestTask || dur > longestTask.durationMs) {
      longestTask = {
        harness: t.harness,
        sessionId: t.sessionId,
        title: t.title,
        durationMs: dur,
      };
    }
    const hc = byH.get(t.harness) ?? { tasks: 0, sessions: 0 };
    hc.tasks += 1;
    byH.set(t.harness, hc);
    const bi = bucketIndexFor(t.startedMs);
    if (bi >= 0 && bi < buckets.length) buckets[bi].tasks += 1;
  }

  const byHarnessCounts: ProjectHarnessCount[] = [...byH.entries()].map(
    ([harness, c]) => ({
      harness,
      tasks: c.tasks,
      sessions: c.sessions,
    }),
  );

  return {
    rootTasks: groupedRows.length,
    rawSessions: rawRows.length,
    avgTaskDurationMs: groupedRows.length ? taskDurTotal / groupedRows.length : 0,
    avgSessionDurationMs: rawRows.length ? rawDurTotal / rawRows.length : 0,
    ...(longestTask ? { longestTask } : null),
    ...(longestSession ? { longestSession } : null),
    busyMs,
    awaitingUserMs,
    bucketMs,
    buckets,
    byHarnessCounts,
  };
}
