import assert from "node:assert/strict";
import { test } from "node:test";
import type { SessionSummary, TokenCounts } from "@tokencup/contract";
import { addSums } from "./price.ts";
import {
  agentRoleLabel,
  childRoleLabel,
  filterGroupedTasks,
  flattenAgentBreakdown,
  flattenTaskBreakdown,
  groupSessionSummaries,
  hasAgentBreakdown,
  rawSessionCountOf,
  shortSessionId,
  subagentBreakdownCount,
  taskWallSpanMs,
  totalRequestsOf,
} from "./taskGroups.ts";

const ZERO_TOKENS: TokenCounts = {
  input: 1000,
  output: 500,
  cacheRead: 0,
  cacheWrite: 0,
  cacheWrite1h: 0,
  reasoning: 100,
};

function makeSession(overrides: Partial<SessionSummary> & { sessionId: string }): SessionSummary {
  return {
    harness: "codex",
    cwd: "/workspace/sample-film",
    projectId: "proj-film",
    projectName: "sample-film",
    title: "制作样片",
    gitBranch: "main",
    startedMs: 1_766_000_000_000,
    lastActiveMs: 1_766_000_600_000,
    costUsd: 0,
    tokens: ZERO_TOKENS,
    requests: 0,
    models: ["gpt-5.4"],
    toolCalls: 0,
    rating: null,
    busyMs: null,
    awaitingUserMs: null,
    ...overrides,
  };
}

test("fixed acceptance dataset: R (制作样片) + 5 children + 2 unpriced reviews + same-title S", () => {
  const base = 1_766_100_000_000;
  const raw: SessionSummary[] = [
    makeSession({
      sessionId: "019b0000-0000-7000-8000-00000000000r",
      costUsd: 60.0,
      requests: 300,
      startedMs: base,
      lastActiveMs: base + 1_200_000,
      sessionKind: "main",
      efforts: ["high"],
    }),
    makeSession({
      sessionId: "019b0000-0000-7000-8000-00000000000a",
      parentSessionId: "019b0000-0000-7000-8000-00000000000r",
      agentRole: "动效",
      costUsd: 30.0,
      requests: 150,
      startedMs: base + 60_000,
      lastActiveMs: base + 1_500_000,
      sessionKind: "subagent",
      efforts: ["xhigh"],
    }),
    makeSession({
      sessionId: "019b0000-0000-7000-8000-00000000000b",
      parentSessionId: "019b0000-0000-7000-8000-00000000000r",
      agentRole: "审片",
      costUsd: 6.0,
      requests: 30,
      startedMs: base + 120_000,
      lastActiveMs: base + 900_000,
      sessionKind: "subagent",
      efforts: ["high"],
    }),
    makeSession({
      sessionId: "019b0000-0000-7000-8000-00000000000c",
      parentSessionId: "019b0000-0000-7000-8000-00000000000r",
      agentRole: "原画",
      costUsd: 2.0,
      requests: 10,
      startedMs: base + 180_000,
      lastActiveMs: base + 800_000,
      sessionKind: "subagent",
      efforts: ["medium"],
    }),
    makeSession({
      sessionId: "019b0000-0000-7000-8000-00000000000d",
      parentSessionId: "019b0000-0000-7000-8000-00000000000r",
      agentRole: "场景",
      costUsd: 1.5,
      requests: 8,
      startedMs: base + 240_000,
      lastActiveMs: base + 700_000,
      sessionKind: "subagent",
      efforts: ["medium"],
    }),
    makeSession({
      sessionId: "019b0000-0000-7000-8000-00000000000e",
      parentSessionId: "019b0000-0000-7000-8000-00000000000r",
      agentRole: "道具",
      costUsd: 0.5,
      requests: 2,
      startedMs: base + 300_000,
      lastActiveMs: base + 600_000,
      sessionKind: "subagent",
      efforts: ["low"],
    }),
    makeSession({
      sessionId: "019b0000-0000-7000-8000-0000000000g1",
      title: "Guardian review",
      costUsd: 0,
      requests: 3,
      unpricedRequests: 3,
      models: ["codex-guardian-internal"],
      startedMs: base + 400_000,
      lastActiveMs: base + 420_000,
      sessionKind: "guardian",
    }),
    makeSession({
      sessionId: "019b0000-0000-7000-8000-0000000000g2",
      title: "制作样片", // even with identical title, no verifiable parent -> stays independent!
      costUsd: 0,
      requests: 3,
      unpricedRequests: 3,
      models: ["codex-guardian-internal"],
      startedMs: base + 500_000,
      lastActiveMs: base + 520_000,
      sessionKind: "guardian",
    }),
  ];

  const grouped = groupSessionSummaries(raw);
  assert.equal(raw.length, 8);
  assert.equal(rawSessionCountOf(grouped), 8);
  assert.equal(grouped.length, 3); // 1 production task R + 2 independent Guardian reviews

  const taskR = grouped.find((s) => s.sessionId.endsWith("0000000r"))!;
  assert.ok(taskR);
  assert.equal(taskR.childCount, 5);
  assert.equal(taskR.children?.length, 5);
  assert.equal(taskR.costUsd, 100.0);
  assert.equal(taskR.requests, 500);
  assert.equal(taskR.own?.costUsd, 60.0);
  assert.equal(taskR.own?.requests, 300);
  // Wall-clock span is first-to-last (1500s), never sum of parallel durations
  assert.equal(taskWallSpanMs(taskR), 1_500_000);

  // Project totals match between raw, collapsed grouped, and expanded breakdown
  const rawTotals = addSums(raw);
  const groupedTotals = addSums(grouped);
  assert.equal(groupedTotals.costUsd, 100.0);
  assert.equal(groupedTotals.unpricedRequests, 6);
  assert.equal(rawTotals.costUsd, groupedTotals.costUsd);
  assert.equal(rawTotals.unpricedRequests, groupedTotals.unpricedRequests);
  assert.equal(totalRequestsOf(grouped), 506);

  const breakdown = flattenTaskBreakdown(taskR);
  assert.equal(breakdown.length, 6); // 1 main_own + 5 direct children
  assert.equal(breakdown[0].kind, "main_own");
  assert.equal(breakdown[0].summary.costUsd, 60.0);
  assert.deepEqual(
    breakdown.slice(1).map((b) => [b.roleLabel, b.summary.requests, b.summary.costUsd]),
    [
      ["动效", 150, 30.0],
      ["审片", 30, 6.0],
      ["原画", 10, 2.0],
      ["场景", 8, 1.5],
      ["道具", 2, 0.5],
    ],
  );

  // Add independent root task S with identical title 「制作样片」, same cwd, overlapping time, cost $7.00
  const withSameTitleS = [
    ...raw,
    makeSession({
      sessionId: "019b0000-0000-7000-8000-00000000000s",
      title: "制作样片",
      costUsd: 7.0,
      requests: 25,
      startedMs: base + 100_000,
      lastActiveMs: base + 1_600_000,
      sessionKind: "main",
    }),
  ];
  const groupedWithS = groupSessionSummaries(withSameTitleS);
  assert.equal(groupedWithS.length, 4);
  const rAfter = groupedWithS.find((s) => s.sessionId.endsWith("0000000r"))!;
  const sAfter = groupedWithS.find((s) => s.sessionId.endsWith("0000000s"))!;
  assert.equal(rAfter.costUsd, 100.0);
  assert.equal(sAfter.costUsd, 7.0);
  assert.equal(addSums(groupedWithS).costUsd, 107.0);
});

test("missing role falls back to short ID without guessing, and child search locates parent task", () => {
  const raw: SessionSummary[] = [
    makeSession({ sessionId: "019b0000-0000-7000-8000-parent01", costUsd: 10, requests: 5 }),
    makeSession({
      sessionId: "019b0000-0000-7000-8000-norole99",
      parentSessionId: "019b0000-0000-7000-8000-parent01",
      title: "负责动效渲染", // must NEVER guess role from title
      agentPath: "/root/motion_worker", // must NEVER guess role from agentPath
      costUsd: 4,
      requests: 2,
      models: ["o3-pro"],
    }),
  ];
  const grouped = groupSessionSummaries(raw);
  assert.equal(grouped.length, 1);
  const child = grouped[0].children![0];
  const role = childRoleLabel(child);
  assert.equal(role.isFallbackId, true);
  assert.equal(role.label, "norole99");
  assert.equal(shortSessionId(child.sessionId), "norole99");

  const located = filterGroupedTasks(grouped, "o3-pro");
  assert.equal(located.length, 1);
  assert.equal(located[0].sessionId, "019b0000-0000-7000-8000-parent01");
  assert.deepEqual(located[0].matchedChildIds, ["019b0000-0000-7000-8000-norole99"]);
});

test("3-level nesting, child-before-parent, parent cycle, and cross-project reference guard", () => {
  // 1. Child before parent (orphan stays independent until parent arrives)
  const childOnly = [
    makeSession({
      sessionId: "child-1",
      parentSessionId: "parent-missing",
      costUsd: 12.5,
      requests: 10,
    }),
  ];
  assert.equal(groupSessionSummaries(childOnly).length, 1);
  assert.equal(groupSessionSummaries(childOnly)[0].costUsd, 12.5);

  // 2. 3-level nesting (R -> L1 -> L2) + cross-project child (ignored)
  const nested = [
    makeSession({ sessionId: "lvl-2", parentSessionId: "lvl-1", costUsd: 5, requests: 2, startedMs: 300, lastActiveMs: 900 }),
    makeSession({ sessionId: "lvl-1", parentSessionId: "lvl-0", costUsd: 15, requests: 6, startedMs: 200, lastActiveMs: 700 }),
    makeSession({ sessionId: "lvl-0", costUsd: 30, requests: 12, startedMs: 100, lastActiveMs: 500 }),
    makeSession({
      sessionId: "cross-proj-child",
      parentSessionId: "lvl-0",
      projectId: "proj-other",
      costUsd: 99,
      requests: 40,
    }),
  ];
  const forest = groupSessionSummaries(nested);
  assert.equal(forest.length, 2);
  const root = forest.find((s) => s.sessionId === "lvl-0")!;
  assert.equal(root.costUsd, 50);
  assert.equal(root.requests, 20);
  assert.equal(root.childCount, 2);
  const flat = flattenTaskBreakdown(root);
  assert.deepEqual(
    flat.map((x) => [x.kind, x.depth, x.summary.sessionId, x.summary.costUsd]),
    [
      ["main_own", 0, "lvl-0", 30],
      ["child", 1, "lvl-1", 15],
      ["child", 2, "lvl-2", 5],
    ],
  );

  // 3. Parent-chain cycle (cyc-a <-> cyc-b) breaks deterministically without losing or duplicating cost
  const cyclic = [
    makeSession({ sessionId: "cyc-b", parentSessionId: "cyc-a", costUsd: 8, requests: 4, startedMs: 200 }),
    makeSession({ sessionId: "cyc-a", parentSessionId: "cyc-b", costUsd: 12, requests: 6, startedMs: 100 }),
  ];
  const broken = groupSessionSummaries(cyclic);
  assert.equal(broken.length, 1);
  assert.equal(broken[0].sessionId, "cyc-a");
  assert.equal(broken[0].costUsd, 20);
  assert.equal(broken[0].requests, 10);
});

test("same-session agentBreakdown flattens nested hierarchy, preserves zero double-counting, and matches search", () => {
  const session = makeSession({
    harness: "kimi",
    sessionId: "kimi-s1",
    title: "Unified accounting sample",
    costUsd: 10.0,
    estimatedCostUsd: 10.0,
    unpricedRequests: 1,
    requests: 4,
    models: ["kimi-k2.5", "unknown-local-model"],
    agentBreakdown: [
      {
        agentId: "main",
        isMain: true,
        startedMs: 1_700_000_000_000,
        lastActiveMs: 1_700_000_010_000,
        costUsd: 6.0,
        estimatedCostUsd: 6.0,
        tokens: ZERO_TOKENS,
        requests: 1,
        toolCalls: 1,
        models: ["kimi-k2.5"],
      },
      {
        agentId: "agent-1",
        isMain: false,
        agentRole: "explore",
        agentPath: "agents/agent-1/wire.jsonl",
        startedMs: 1_700_000_015_000,
        lastActiveMs: 1_700_000_030_000,
        costUsd: 3.0,
        estimatedCostUsd: 3.0,
        tokens: ZERO_TOKENS,
        requests: 1,
        toolCalls: 1,
        models: ["kimi-k2.5"],
      },
      {
        agentId: "agent-2",
        isMain: false,
        parentAgentId: "agent-1",
        agentRole: "coder",
        agentPath: "agents/agent-2/wire.jsonl",
        startedMs: 1_700_000_035_000,
        lastActiveMs: 1_700_000_045_000,
        costUsd: 1.0,
        estimatedCostUsd: 1.0,
        tokens: ZERO_TOKENS,
        requests: 1,
        toolCalls: 0,
        models: ["kimi-k2.5"],
      },
      {
        agentId: "agent-unpriced-99887766",
        isMain: false,
        startedMs: 1_700_000_050_000,
        lastActiveMs: 1_700_000_060_000,
        costUsd: 0.0,
        unpricedRequests: 1,
        tokens: ZERO_TOKENS,
        requests: 1,
        toolCalls: 0,
        models: ["unknown-local-model"],
      },
    ],
  });

  const standaloneS = makeSession({
    harness: "kimi",
    sessionId: "kimi-s2",
    title: "Unified accounting sample", // same title, must stay standalone!
    costUsd: 7.0,
    estimatedCostUsd: 7.0,
    requests: 1,
    models: ["kimi-k2.5"],
  });

  assert.equal(hasAgentBreakdown(session), true);
  assert.equal(subagentBreakdownCount(session), 3);
  assert.equal(hasAgentBreakdown(standaloneS), false);
  assert.equal(subagentBreakdownCount(standaloneS), 0);

  // Sum across top-level sessions = $17 known, 5 requests, 1 unpriced (zero double counting)
  const totals = addSums([session, standaloneS]);
  assert.equal(totals.costUsd, 17.0);
  assert.equal(totals.estimatedCostUsd, 17.0);
  assert.equal(totals.unpricedRequests, 1);
  assert.equal(totalRequestsOf([session, standaloneS]), 5);

  // Sum across in-session slices equals session total exactly
  const flat = flattenAgentBreakdown(session);
  assert.deepEqual(
    flat.map((x) => [x.isMain, x.depth, x.slice.agentId, x.roleLabel, x.roleIsFallbackId, x.slice.costUsd]),
    [
      [true, 0, "main", "", false, 6.0],
      [false, 1, "agent-1", "explore", false, 3.0],
      [false, 2, "agent-2", "coder", false, 1.0],
      [false, 1, "agent-unpriced-99887766", "99887766", true, 0.0],
    ],
  );
  assert.equal(
    flat.reduce((acc, item) => acc + item.slice.costUsd, 0),
    session.costUsd,
  );
  assert.equal(
    flat.reduce((acc, item) => acc + item.slice.requests, 0),
    session.requests,
  );
  assert.equal(flat[3].slice.unpricedRequests, 1);
  assert.equal(agentRoleLabel(flat[1].slice).isFallbackId, false);
  assert.equal(agentRoleLabel(flat[3].slice).isFallbackId, true);

  // Search by sub-agent role matches parent session and populates matchedAgentIds
  const hits = filterGroupedTasks([session, standaloneS], "coder");
  assert.equal(hits.length, 1);
  assert.equal(hits[0].sessionId, "kimi-s1");
  assert.deepEqual(hits[0].matchedAgentIds, ["agent-2"]);

  // Conservative fallback collectors (e.g. antigravity, grokbuild) stay standalone even with same title/cwd
  const fallbackA = makeSession({
    harness: "antigravity",
    sessionId: "ag-1",
    title: "Same title",
    costUsd: 4.0,
    requests: 2,
  });
  const fallbackB = makeSession({
    harness: "antigravity",
    sessionId: "ag-2",
    title: "Same title",
    costUsd: 5.0,
    requests: 3,
  });
  const fallbackGrouped = groupSessionSummaries([fallbackA, fallbackB]);
  assert.equal(fallbackGrouped.length, 2);
  assert.equal(hasAgentBreakdown(fallbackGrouped[0]), false);
});
