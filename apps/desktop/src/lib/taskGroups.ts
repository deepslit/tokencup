import type { Harness, SessionAgentBreakdown, SessionSummary, TokenCounts } from "@tokencup/contract";

const UUID_LIKE = /^[0-9a-f]{8}-[0-9a-f]{4}-/i;

/**
 * Concise, collision-resistant short ID for subagent display.
 * Codex ThreadIds are UUIDv7 whose leading 8 hex digits share the millisecond
 * timestamp across parallel subagents; taking the trailing 8 characters keeps
 * sibling subagents distinct while preserving short human-readable IDs intact.
 */
export function shortSessionId(sessionId: string): string {
  const trimmed = sessionId.trim();
  if (trimmed.length <= 10) return trimmed;
  if (UUID_LIKE.test(trimmed)) return trimmed.slice(-8);
  const compact = trimmed.replace(/^rollout-\d{4}-\d{2}-\d{2}T[\d-]+-/, "");
  return compact.length <= 10 ? compact : compact.slice(-8);
}

/**
 * Strict role label rule: use explicit `agentRole` only; if absent, fall back
 * to `shortSessionId(sessionId)`. Never infer or guess roles from titles,
 * prompts, paths, or generated content.
 */
export function childRoleLabel(s: SessionSummary): { label: string; isFallbackId: boolean } {
  const role = s.agentRole?.trim();
  if (role) return { label: role, isFallbackId: false };
  return { label: shortSessionId(s.sessionId), isFallbackId: true };
}

export function agentRoleLabel(a: SessionAgentBreakdown): { label: string; isFallbackId: boolean } {
  const role = a.agentRole?.trim();
  if (role) return { label: role, isFallbackId: false };
  return { label: shortSessionId(a.agentId), isFallbackId: true };
}

export function isGroupedTask(s: SessionSummary): boolean {
  return (s.children?.length ?? 0) > 0 || (s.childCount ?? 0) > 0;
}

export function hasAgentBreakdown(s: SessionSummary): boolean {
  return (s.agentBreakdown?.some((a) => !a.isMain) ?? false);
}

export function subagentBreakdownCount(s: SessionSummary): number {
  return s.agentBreakdown?.filter((a) => !a.isMain).length ?? 0;
}

export function isGuardianSession(s: SessionSummary): boolean {
  return s.sessionKind === "guardian";
}

/** First-to-last wall-clock span in ms (never sums parallel child durations). */
export function taskWallSpanMs(s: SessionSummary): number {
  return Math.max(0, s.lastActiveMs - s.startedMs);
}

/** Count of underlying raw sessions represented by a list of top-level rows. */
export function rawSessionCountOf(rows: readonly SessionSummary[]): number {
  let n = 0;
  for (const r of rows) n += 1 + (r.childCount ?? countDescendants(r.children));
  return n;
}

/** Total requests across top-level rows (each merged task already includes its descendants once). */
export function totalRequestsOf(rows: readonly SessionSummary[]): number {
  let req = 0;
  for (const r of rows) req += r.requests;
  return req;
}

function countDescendants(children: readonly SessionSummary[] | undefined): number {
  if (!children?.length) return 0;
  let total = 0;
  for (const c of children) total += 1 + countDescendants(c.children);
  return total;
}

export interface TaskBreakdownItem {
  key: string;
  kind: "main_own" | "child";
  depth: number;
  summary: SessionSummary;
  roleLabel: string;
  roleIsFallbackId: boolean;
  shortId: string;
  matched: boolean;
}

export interface AgentBreakdownItem {
  key: string;
  isMain: boolean;
  depth: number;
  slice: SessionAgentBreakdown;
  roleLabel: string;
  roleIsFallbackId: boolean;
  shortId: string;
  matched: boolean;
}

/**
 * Flatten an expanded grouped task into:
 *   1. Main session's own unmerged row (`depth = 0`)
 *   2. Hierarchical pre-order child rows (`depth = 1, 2, ...`), each carrying its own cost & requests
 */
export function flattenTaskBreakdown(task: SessionSummary): TaskBreakdownItem[] {
  if (!task.children?.length) return [];
  const matchedSet = new Set(task.matchedChildIds ?? []);
  const own = task.own ?? {
    ...task,
    children: undefined,
    own: undefined,
    childCount: undefined,
    matchedChildIds: undefined,
  };
  const items: TaskBreakdownItem[] = [
    {
      key: `own:${own.harness}:${own.sessionId}`,
      kind: "main_own",
      depth: 0,
      summary: own,
      roleLabel: "",
      roleIsFallbackId: false,
      shortId: shortSessionId(own.sessionId),
      matched: false,
    },
  ];
  const walk = (kids: readonly SessionSummary[], depth: number) => {
    for (const child of kids) {
      const role = childRoleLabel(child);
      items.push({
        key: `child:${child.harness}:${child.sessionId}`,
        kind: "child",
        depth,
        summary: child,
        roleLabel: role.label,
        roleIsFallbackId: role.isFallbackId,
        shortId: shortSessionId(child.sessionId),
        matched: matchedSet.has(child.sessionId),
      });
      if (child.children?.length) walk(child.children, depth + 1);
    }
  };
  walk(task.children, 1);
  return items;
}

/**
 * Flatten a session's same-session `agentBreakdown` into main (`depth = 0`) followed
 * by cycle-safe hierarchical sub-agent slices (`depth = 1, 2, ...`).
 */
export function flattenAgentBreakdown(s: SessionSummary): AgentBreakdownItem[] {
  const list = s.agentBreakdown;
  if (!list?.length || !list.some((a) => !a.isMain)) return [];
  const matchedSet = new Set(s.matchedAgentIds ?? []);
  const items: AgentBreakdownItem[] = [];
  const mainSlice = list.find((a) => a.isMain);
  if (mainSlice) {
    items.push({
      key: `agent:${s.harness}:${s.sessionId}:main`,
      isMain: true,
      depth: 0,
      slice: mainSlice,
      roleLabel: "",
      roleIsFallbackId: false,
      shortId: shortSessionId(s.sessionId),
      matched: false,
    });
  }
  const subs = list
    .filter((a) => !a.isMain)
    .sort((a, b) => a.startedMs - b.startedMs || a.agentId.localeCompare(b.agentId));
  const byId = new Map<string, SessionAgentBreakdown>();
  for (const sub of subs) byId.set(sub.agentId, sub);

  const childrenOf = new Map<string, SessionAgentBreakdown[]>();
  const topSubs: SessionAgentBreakdown[] = [];
  for (const sub of subs) {
    const pid = sub.parentAgentId?.trim();
    if (pid && pid !== sub.agentId && byId.has(pid)) {
      let arr = childrenOf.get(pid);
      if (!arr) {
        arr = [];
        childrenOf.set(pid, arr);
      }
      arr.push(sub);
    } else {
      topSubs.push(sub);
    }
  }

  const visited = new Set<string>();
  const walk = (nodes: readonly SessionAgentBreakdown[], depth: number) => {
    for (const slice of nodes) {
      if (visited.has(slice.agentId)) continue;
      visited.add(slice.agentId);
      const role = agentRoleLabel(slice);
      items.push({
        key: `agent:${s.harness}:${s.sessionId}:${slice.agentId}`,
        isMain: false,
        depth,
        slice,
        roleLabel: role.label,
        roleIsFallbackId: role.isFallbackId,
        shortId: shortSessionId(slice.agentId),
        matched: matchedSet.has(slice.agentId),
      });
      const kids = childrenOf.get(slice.agentId);
      if (kids?.length) walk(kids, depth + 1);
    }
  };
  walk(topSubs, 1);
  // Any disconnected cycle members still render deterministically at depth 1.
  for (const sub of subs) {
    if (!visited.has(sub.agentId)) walk([sub], 1);
  }
  return items;
}

export function agentSliceMatchesQuery(slice: SessionAgentBreakdown, qLower: string): boolean {
  if (!qLower) return true;
  return (
    slice.agentId.toLowerCase().includes(qLower) ||
    shortSessionId(slice.agentId).toLowerCase().includes(qLower) ||
    (slice.agentRole ?? "").toLowerCase().includes(qLower) ||
    (slice.agentPath ?? "").toLowerCase().includes(qLower) ||
    slice.models.some((m) => m.toLowerCase().includes(qLower)) ||
    (slice.efforts ?? []).some((e) => e.toLowerCase().includes(qLower))
  );
}

export function nodeMatchesQuery(s: SessionSummary, qLower: string): boolean {
  if (!qLower) return true;
  return (
    s.sessionId.toLowerCase().includes(qLower) ||
    shortSessionId(s.sessionId).toLowerCase().includes(qLower) ||
    (s.title ?? "").toLowerCase().includes(qLower) ||
    (s.gitBranch ?? "").toLowerCase().includes(qLower) ||
    (s.cwd ?? "").toLowerCase().includes(qLower) ||
    (s.projectName ?? "").toLowerCase().includes(qLower) ||
    (s.agentRole ?? "").toLowerCase().includes(qLower) ||
    (s.agentPath ?? "").toLowerCase().includes(qLower) ||
    (s.sessionKind ?? "").toLowerCase().includes(qLower) ||
    s.models.some((m) => m.toLowerCase().includes(qLower)) ||
    (s.efforts ?? []).some((e) => e.toLowerCase().includes(qLower)) ||
    (s.agentBreakdown ?? []).some((a) => !a.isMain && agentSliceMatchesQuery(a, qLower))
  );
}

/**
 * Filter grouped root tasks by search string: matches if the root session OR
 * any descendant OR any same-session sub-agent matches, recording matched IDs
 * so the UI can locate and expand the parent row.
 */
export function filterGroupedTasks(tasks: readonly SessionSummary[], rawSearch: string): SessionSummary[] {
  const q = rawSearch.trim().toLowerCase();
  if (!q) return [...tasks];
  const out: SessionSummary[] = [];
  for (const task of tasks) {
    const rootSelf = task.own ?? task;
    const rootHit = nodeMatchesQuery(rootSelf, q);
    const matchedIds: string[] = [];
    const scanKids = (kids: readonly SessionSummary[] | undefined) => {
      if (!kids) return;
      for (const c of kids) {
        if (nodeMatchesQuery(c, q)) matchedIds.push(c.sessionId);
        scanKids(c.children);
      }
    };
    scanKids(task.children);
    const matchedAgents = (task.agentBreakdown ?? [])
      .filter((a) => !a.isMain && agentSliceMatchesQuery(a, q))
      .map((a) => a.agentId);
    if (rootHit || matchedIds.length > 0 || matchedAgents.length > 0) {
      let next = task;
      if (matchedIds.length > 0 || matchedAgents.length > 0) {
        next = {
          ...task,
          ...(matchedIds.length > 0 ? { matchedChildIds: matchedIds } : null),
          ...(matchedAgents.length > 0 ? { matchedAgentIds: matchedAgents } : null),
        };
      }
      out.push(next);
    }
  }
  return out;
}

/**
 * Locate either a top-level task, its `own` main session (`own:<id>`), or any
 * nested descendant session across a list of tasks.
 */
export function findSessionInTasks(
  tasks: readonly SessionSummary[],
  targetId: string,
  harness?: Harness | null,
  preferOwn = false,
): { root: SessionSummary; target: SessionSummary; isChild: boolean; isMainOwn: boolean } | null {
  for (const root of tasks) {
    if (harness && root.harness !== harness) continue;
    if (root.sessionId === targetId) {
      if (preferOwn && root.own) {
        return { root, target: root.own, isChild: false, isMainOwn: true };
      }
      return { root, target: root, isChild: false, isMainOwn: false };
    }
    const findChild = (kids: readonly SessionSummary[] | undefined): SessionSummary | null => {
      if (!kids) return null;
      for (const c of kids) {
        if (c.sessionId === targetId) return c;
        const found = findChild(c.children);
        if (found) return found;
      }
      return null;
    };
    const child = findChild(root.children);
    if (child) return { root, target: child, isChild: true, isMainOwn: false };
  }
  return null;
}

function addTokenCounts(a: TokenCounts, b: TokenCounts): TokenCounts {
  return {
    input: a.input + b.input,
    output: a.output + b.output,
    cacheRead: a.cacheRead + b.cacheRead,
    cacheWrite: a.cacheWrite + b.cacheWrite,
    cacheWrite1h: a.cacheWrite1h + b.cacheWrite1h,
    reasoning: a.reasoning + b.reasoning,
  };
}

/**
 * Pure TypeScript mirror of `crates/store/src/task_groups.rs::build_task_forest`
 * for mock mode and deterministic frontend verification:
 * - Merges ONLY on verifiable `parentSessionId` within the exact same `(harness, projectId)`
 * - Never merges by title, directory, or overlapping timestamps
 * - Breaks parent-chain cycles deterministically at the earliest `(startedMs, sessionId)` node
 * - Preserves each child's own cost & requests while rolling up exact totals to the root task
 */
export function groupSessionSummaries(
  raw: readonly SessionSummary[],
  opts?: { search?: string | null; sessionId?: string | null },
): SessionSummary[] {
  if (raw.length === 0) return [];
  const nodes = [...raw].sort(
    (a, b) =>
      a.startedMs - b.startedMs ||
      a.harness.localeCompare(b.harness) ||
      a.sessionId.localeCompare(b.sessionId),
  );
  const n = nodes.length;
  const keyOf = (h: Harness, id: string) => `${h}\0${id}`;
  const idxByKey = new Map<string, number>();
  nodes.forEach((s, i) => idxByKey.set(keyOf(s.harness, s.sessionId), i));

  const parentIdx: (number | null)[] = new Array(n).fill(null);
  for (let i = 0; i < n; i++) {
    const pid = nodes[i].parentSessionId?.trim();
    if (!pid || pid === nodes[i].sessionId) continue;
    const p = idxByKey.get(keyOf(nodes[i].harness, pid));
    if (p === undefined) continue;
    if ((nodes[p].projectId ?? null) !== (nodes[i].projectId ?? null)) continue;
    parentIdx[i] = p;
  }

  // Deterministic cycle detection & breaking
  const state = new Uint8Array(n);
  for (let start = 0; start < n; start++) {
    if (state[start] !== 0) continue;
    const chain: number[] = [];
    let cur: number | null = start;
    while (cur !== null) {
      if (state[cur] === 0) {
        state[cur] = 1;
        chain.push(cur);
        cur = parentIdx[cur];
      } else {
        if (state[cur] === 1) {
          const pos = chain.indexOf(cur);
          if (pos >= 0) {
            const cycle = chain.slice(pos);
            let best = cycle[0];
            for (const cand of cycle.slice(1)) {
              if (
                nodes[cand].startedMs < nodes[best].startedMs ||
                (nodes[cand].startedMs === nodes[best].startedMs &&
                  nodes[cand].sessionId.localeCompare(nodes[best].sessionId) < 0)
              ) {
                best = cand;
              }
            }
            parentIdx[best] = null;
          }
        }
        break;
      }
    }
    for (const u of chain) state[u] = 2;
  }

  const childrenOf: number[][] = Array.from({ length: n }, () => []);
  const roots: number[] = [];
  for (let i = 0; i < n; i++) {
    const p = parentIdx[i];
    if (p !== null) childrenOf[p].push(i);
    else roots.push(i);
  }
  for (const kids of childrenOf) {
    kids.sort(
      (a, b) =>
        nodes[a].startedMs - nodes[b].startedMs ||
        nodes[a].sessionId.localeCompare(nodes[b].sessionId),
    );
  }

  interface Rollup {
    costUsd: number;
    estimatedCostUsd: number;
    unpricedRequests: number;
    tokens: TokenCounts;
    requests: number;
    toolCalls: number;
    minStartedMs: number;
    maxLastActiveMs: number;
    models: Set<string>;
    efforts: Set<string>;
    descendantCount: number;
  }

  const assemble = (u: number, isRoot: boolean): { row: SessionSummary; rollup: Rollup } => {
    const base = { ...nodes[u] };
    const rollup: Rollup = {
      costUsd: base.costUsd,
      estimatedCostUsd: base.estimatedCostUsd ?? 0,
      unpricedRequests: base.unpricedRequests ?? 0,
      tokens: { ...base.tokens },
      requests: base.requests,
      toolCalls: base.toolCalls,
      minStartedMs: base.startedMs,
      maxLastActiveMs: base.lastActiveMs,
      models: new Set(base.models),
      efforts: new Set(base.efforts ?? []),
      descendantCount: 0,
    };
    const childRows: SessionSummary[] = [];
    for (const c of childrenOf[u]) {
      const built = assemble(c, false);
      rollup.costUsd += built.rollup.costUsd;
      rollup.estimatedCostUsd += built.rollup.estimatedCostUsd;
      rollup.unpricedRequests += built.rollup.unpricedRequests;
      rollup.tokens = addTokenCounts(rollup.tokens, built.rollup.tokens);
      rollup.requests += built.rollup.requests;
      rollup.toolCalls += built.rollup.toolCalls;
      rollup.minStartedMs = Math.min(rollup.minStartedMs, built.rollup.minStartedMs);
      rollup.maxLastActiveMs = Math.max(rollup.maxLastActiveMs, built.rollup.maxLastActiveMs);
      for (const m of built.rollup.models) rollup.models.add(m);
      for (const e of built.rollup.efforts) rollup.efforts.add(e);
      rollup.descendantCount += 1 + built.rollup.descendantCount;
      childRows.push(built.row);
    }

    if (isRoot && childRows.length > 0) {
      const ownSelf: SessionSummary = { ...base, own: undefined, children: undefined, childCount: undefined };
      const merged: SessionSummary = {
        ...base,
        startedMs: rollup.minStartedMs,
        lastActiveMs: rollup.maxLastActiveMs,
        costUsd: rollup.costUsd,
        tokens: rollup.tokens,
        requests: rollup.requests,
        toolCalls: rollup.toolCalls,
        models: [...rollup.models].sort(),
        efforts: rollup.efforts.size > 0 ? [...rollup.efforts].sort() : undefined,
        estimatedCostUsd: rollup.estimatedCostUsd > 0 ? rollup.estimatedCostUsd : undefined,
        unpricedRequests: rollup.unpricedRequests > 0 ? rollup.unpricedRequests : undefined,
        childCount: rollup.descendantCount,
        own: ownSelf,
        children: childRows,
      };
      return { row: merged, rollup };
    }
    if (!isRoot && childRows.length > 0) {
      base.childCount = rollup.descendantCount;
      base.children = childRows;
    }
    return { row: base, rollup };
  };

  let tasks = roots.map((r) => assemble(r, true).row);
  if (opts?.sessionId) {
    const tid = opts.sessionId;
    tasks = tasks.flatMap((task) => {
      const hit = findSessionInTasks([task], tid);
      if (!hit) return [];
      if (hit.isChild) {
        return [{ ...task, matchedChildIds: [...new Set([...(task.matchedChildIds ?? []), tid])] }];
      }
      return [task];
    });
  }
  if (opts?.search?.trim()) {
    tasks = filterGroupedTasks(tasks, opts.search);
  }
  tasks.sort(
    (a, b) =>
      b.lastActiveMs - a.lastActiveMs ||
      a.harness.localeCompare(b.harness) ||
      a.sessionId.localeCompare(b.sessionId),
  );
  return tasks;
}
