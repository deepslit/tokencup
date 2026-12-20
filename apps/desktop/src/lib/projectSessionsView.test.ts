/// <reference types="node" />
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { describe, it } from "node:test";
import type { ProjectSummary, SessionQuery, SessionSummary, TimeRange } from "@tokencup/contract";
import {
  PROJECT_SESSIONS_PAGE_SIZE,
  buildProjectRangeStats,
  buildProjectSessionsPageQuery,
  computeTaskStatsFromSummaries,
  resolveSelectedProjectSession,
  shouldTaskRowAutoExpand,
  sliceProjectSessionsPage,
  sortSessionSummaries,
} from "./projectSessionsView.ts";
import { groupSessionSummaries, nodeMatchesQuery } from "./taskGroups.ts";

const BASE_MS = Date.UTC(2026, 11, 15, 0, 0, 0);
const RANGE: TimeRange = {
  fromMs: BASE_MS - 3_600_000,
  toMs: BASE_MS + 10 * 86_400_000,
};

function makeSession(
  id: string,
  opts: Partial<SessionSummary> & { startedMs: number; lastActiveMs: number },
): SessionSummary {
  return {
    harness: "codex",
    sessionId: id,
    cwd: "/workspace/tokencup",
    projectId: "p_large",
    projectName: "tokencup-large",
    title: opts.title ?? `Task ${id}`,
    gitBranch: "main",
    costUsd: opts.costUsd ?? 1.0,
    tokens: opts.tokens ?? {
      input: 1000,
      output: 200,
      cacheRead: 0,
      cacheWrite: 0,
      cacheWrite1h: 0,
      reasoning: 50,
    },
    requests: opts.requests ?? 1,
    models: opts.models ?? ["gpt-5.4"],
    toolCalls: opts.toolCalls ?? 1,
    rating: null,
    busyMs: opts.busyMs ?? 2000,
    awaitingUserMs: opts.awaitingUserMs ?? 500,
    deviceId: null,
    importedFrom: null,
    ...opts,
  };
}

/**
 * Construct the TC-001-R02 repro dataset:
 * - R1..R2001 ordered newest (R1) to oldest (R2001) activity, each $1.00 and 1 request.
 * - Add an earlier child session on oldest R2001, also $1.00 and 1 request, with agentRole = "unique-marker".
 */
function buildLarge2001Fixture() {
  const raw: SessionSummary[] = [];
  for (let i = 1; i <= 2001; i++) {
    // R1 is newest (largest timestamp), R2001 is oldest (smallest timestamp).
    const activeMs = BASE_MS + (2005 - i) * 60_000;
    raw.push(
      makeSession(`R${i}`, {
        title: `Root Task R${i}`,
        startedMs: activeMs - 20_000,
        lastActiveMs: activeMs,
        costUsd: 1.0,
        requests: 1,
        sessionKind: "main",
      }),
    );
  }
  const r2001Start = BASE_MS + (2005 - 2001) * 60_000 - 20_000;
  raw.push(
    makeSession("R2001-child-earlier", {
      title: "Earlier Subagent Worker",
      startedMs: r2001Start - 30_000,
      lastActiveMs: r2001Start - 10_000,
      costUsd: 1.0,
      requests: 1,
      parentSessionId: "R2001",
      agentRole: "unique-marker",
      agentPath: "/root/unique-marker",
      sessionKind: "subagent",
    }),
  );

  const allGrouped = groupSessionSummaries(raw);
  const taskStats = computeTaskStatsFromSummaries(raw, allGrouped, RANGE);

  const totalCost = raw.reduce((acc, s) => acc + s.costUsd, 0);
  const totalRequests = raw.reduce((acc, s) => acc + s.requests, 0);
  const totalTokens = raw.reduce(
    (acc, s) => ({
      input: acc.input + s.tokens.input,
      output: acc.output + s.tokens.output,
      cacheRead: acc.cacheRead + s.tokens.cacheRead,
      cacheWrite: acc.cacheWrite + s.tokens.cacheWrite,
      cacheWrite1h: acc.cacheWrite1h + s.tokens.cacheWrite1h,
      reasoning: acc.reasoning + s.tokens.reasoning,
    }),
    { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, cacheWrite1h: 0, reasoning: 0 },
  );

  const projectSummary: ProjectSummary = {
    id: "p_large",
    name: "tokencup-large",
    rootPath: "/workspace/tokencup",
    remote: null,
    paths: ["/workspace/tokencup"],
    hidden: false,
    byHarness: [
      {
        key: "codex",
        label: "Codex",
        harness: "codex",
        costUsd: totalCost,
        tokens: totalTokens,
        requests: totalRequests,
        sessions: raw.length,
      },
    ],
    byModel: [
      {
        key: "gpt-5.4",
        label: "gpt-5.4",
        harness: "codex",
        costUsd: totalCost,
        tokens: totalTokens,
        requests: totalRequests,
        sessions: raw.length,
      },
    ],
    costUsd: totalCost,
    tokens: totalTokens,
    requests: totalRequests,
    sessions: raw.length,
    lastActiveMs: raw[0].lastActiveMs,
    harnesses: ["codex"],
    topModel: "gpt-5.4",
    series: [],
    taskStats,
  };

  // Simulated backend pagination handler (mirrors Rust `Store::sessions_grouped` / `sessions`)
  const queryBackend = (query: SessionQuery): SessionSummary[] => {
    const q = (query.search ?? "").trim().toLowerCase();
    if (query.groupByTask) {
      const merged = groupSessionSummaries(raw, {
        search: q || null,
        sessionId: query.sessionId ?? null,
      });
      const sorted = sortSessionSummaries(merged, query.sort);
      return sorted.slice(query.offset, query.offset + query.limit);
    }
    const filtered = raw
      .filter((s) => !query.sessionId || s.sessionId === query.sessionId)
      .filter((s) => !q || nodeMatchesQuery(s, q));
    const sorted = sortSessionSummaries(filtered, query.sort);
    return sorted.slice(query.offset, query.offset + query.limit);
  };

  return { raw, allGrouped, projectSummary, queryBackend };
}

describe("ProjectSessions R02 >2000-session pagination, search & invariant totals", () => {
  it("eliminates CAP=2000 client-side truncation from ProjectSessions.tsx", () => {
    const sourceText = readFileSync(
      new URL("../pages/projects/ProjectSessions.tsx", import.meta.url),
      "utf8",
    );
    assert.ok(!sourceText.includes("const CAP ="), "ProjectSessions.tsx must not define CAP");
    assert.ok(
      !sourceText.includes("slice(0, CAP)"),
      "ProjectSessions.tsx must not slice rows at CAP",
    );
  });

  it("counts all 2,001 root tasks, 2,002 raw sessions, 2,002 requests, and $2,002.00 across pages, collapse/expand, search, and raw toggle", () => {
    const { projectSummary, queryBackend } = buildLarge2001Fixture();

    const groupedStats = buildProjectRangeStats(projectSummary, RANGE, true)!;
    assert.equal(groupedStats.count, 2001);
    assert.equal(groupedStats.rootTasks, 2001);
    assert.equal(groupedStats.rawCount, 2002);
    assert.equal(groupedStats.requests, 2002);
    assert.equal(groupedStats.cost.costUsd, 2002.0);
    assert.equal(groupedStats.harness[0].count, 2001);

    // Page 0 fetches only PAGE_SIZE + 1 (= 51) rows, never all 2,001 tasks
    const p0Query = buildProjectSessionsPageQuery({
      range: RANGE,
      projectId: "p_large",
      search: "",
      grouped: true,
      sort: "time",
      page: 0,
    });
    assert.equal(p0Query.limit, PROJECT_SESSIONS_PAGE_SIZE + 1);
    assert.equal(p0Query.offset, 0);
    const p0Window = sliceProjectSessionsPage(queryBackend(p0Query));
    assert.equal(p0Window.rows.length, 50);
    assert.equal(p0Window.hasNext, true);
    assert.equal(p0Window.rows[0].sessionId, "R1");
    assert.equal(p0Window.rows[49].sessionId, "R50");

    // Navigating to the last page (page 40 -> offset 2000) reaches R2001 ($2.00 merged) while project total stays $2,002.00
    const p40Query = buildProjectSessionsPageQuery({
      range: RANGE,
      projectId: "p_large",
      search: "",
      grouped: true,
      sort: "time",
      page: 40,
    });
    assert.equal(p40Query.offset, 2000);
    const p40Window = sliceProjectSessionsPage(queryBackend(p40Query));
    assert.equal(p40Window.rows.length, 1);
    assert.equal(p40Window.hasNext, false);
    assert.equal(p40Window.rows[0].sessionId, "R2001");
    assert.equal(p40Window.rows[0].costUsd, 2.0);
    assert.equal(p40Window.rows[0].own?.costUsd, 1.0);
    assert.equal(p40Window.rows[0].children?.[0].costUsd, 1.0);

    const statsOnLastPage = buildProjectRangeStats(projectSummary, RANGE, true)!;
    assert.equal(statsOnLastPage.cost.costUsd, 2002.0);
    assert.equal(statsOnLastPage.requests, 2002);
    assert.equal(statsOnLastPage.rootTasks, 2001);

    // Toggling to Raw view keeps project total at $2,002.00 and 2,002 requests while showing 2,002 raw sessions
    const rawStats = buildProjectRangeStats(projectSummary, RANGE, false)!;
    assert.equal(rawStats.count, 2002);
    assert.equal(rawStats.rawCount, 2002);
    assert.equal(rawStats.requests, 2002);
    assert.equal(rawStats.cost.costUsd, 2002.0);
    assert.equal(rawStats.harness[0].count, 2002);
  });

  it("locates and auto-expands oldest task R2001 ($1.00 main + $1.00 child = $2.00) when searching unique-marker", () => {
    const { projectSummary, queryBackend } = buildLarge2001Fixture();

    const searchQuery = buildProjectSessionsPageQuery({
      range: RANGE,
      projectId: "p_large",
      search: "unique-marker",
      grouped: true,
      sort: "time",
      page: 0,
    });
    const hits = sliceProjectSessionsPage(queryBackend(searchQuery));
    assert.equal(hits.rows.length, 1);
    assert.equal(hits.hasNext, false);

    const r2001 = hits.rows[0];
    assert.equal(r2001.sessionId, "R2001");
    assert.equal(r2001.costUsd, 2.0);
    assert.equal(r2001.requests, 2);
    assert.equal(r2001.own?.costUsd, 1.0);
    assert.equal(r2001.children?.length, 1);
    assert.equal(r2001.children?.[0].agentRole, "unique-marker");
    assert.equal(r2001.children?.[0].costUsd, 1.0);
    assert.deepEqual(r2001.matchedChildIds, ["R2001-child-earlier"]);

    // Auto-expands without manual expand click, and collapsing/expanding never changes project total ($2,002.00)
    assert.equal(
      shouldTaskRowAutoExpand({
        task: r2001,
        searchQuery: "unique-marker",
        expandedKeys: new Set(),
        resolved: null,
      }),
      true,
    );
    assert.equal(buildProjectRangeStats(projectSummary, RANGE, true)!.cost.costUsd, 2002.0);
  });

  it("resolves off-page deep-linked sessions via targeted lookup and handles empty project ranges cleanly", () => {
    const { queryBackend } = buildLarge2001Fixture();
    const page0 = sliceProjectSessionsPage(
      queryBackend(
        buildProjectSessionsPageQuery({
          range: RANGE,
          projectId: "p_large",
          search: "",
          grouped: true,
          sort: "time",
          page: 0,
        }),
      ),
    ).rows;

    // Deep-linking to R2001-child-earlier while on page 0 uses targeted sessionId lookup (1 item)
    const targeted = queryBackend({
      range: RANGE,
      harness: "codex",
      projectId: "p_large",
      search: null,
      sessionId: "R2001-child-earlier",
      groupByTask: true,
      limit: 1,
      offset: 0,
    });
    const sel = resolveSelectedProjectSession({
      pageRows: page0,
      lookupRows: targeted,
      selId: "R2001-child-earlier",
      harness: "codex",
      selOwn: false,
      grouped: true,
    });
    assert.equal(sel.onCurrentPage, false);
    assert.equal(sel.resolved?.root.sessionId, "R2001");
    assert.equal(sel.resolved?.target.sessionId, "R2001-child-earlier");
    assert.equal(sel.resolved?.isChild, true);

    // Empty range (`get_project` returns null after loading) renders zeroed stats instead of null skeleton
    const emptyStats = buildProjectRangeStats(null, RANGE, true);
    assert.ok(emptyStats !== null);
    assert.equal(emptyStats.count, 0);
    assert.equal(emptyStats.cost.costUsd, 0);
  });

  it("auto-expands same-session agentBreakdown rows on matchedAgentIds without inflating project totals", () => {
    const claudeSession: SessionSummary = {
      harness: "claude",
      sessionId: "claude-root-1",
      cwd: "/repo/demo",
      projectId: "p_demo",
      projectName: "demo",
      title: "Multi-agent review",
      gitBranch: "main",
      startedMs: 1_700_000_000_000,
      lastActiveMs: 1_700_000_060_000,
      costUsd: 10.0,
      estimatedCostUsd: 10.0,
      unpricedRequests: 1,
      tokens: { input: 5000, output: 1000, cacheRead: 0, cacheWrite: 0, cacheWrite1h: 0, reasoning: 0 },
      requests: 4,
      models: ["claude-sonnet-4-6", "unpriced-model"],
      toolCalls: 2,
      rating: null,
      busyMs: null,
      awaitingUserMs: null,
      agentBreakdown: [
        {
          agentId: "main",
          isMain: true,
          startedMs: 1_700_000_000_000,
          lastActiveMs: 1_700_000_010_000,
          costUsd: 6.0,
          estimatedCostUsd: 6.0,
          tokens: { input: 3000, output: 600, cacheRead: 0, cacheWrite: 0, cacheWrite1h: 0, reasoning: 0 },
          requests: 1,
          toolCalls: 1,
          models: ["claude-sonnet-4-6"],
        },
        {
          agentId: "agent-a",
          isMain: false,
          agentRole: "explore",
          agentPath: "agent-a.jsonl",
          startedMs: 1_700_000_015_000,
          lastActiveMs: 1_700_000_030_000,
          costUsd: 3.0,
          estimatedCostUsd: 3.0,
          tokens: { input: 1000, output: 200, cacheRead: 0, cacheWrite: 0, cacheWrite1h: 0, reasoning: 0 },
          requests: 1,
          toolCalls: 1,
          models: ["claude-sonnet-4-6"],
        },
        {
          agentId: "agent-b",
          isMain: false,
          parentAgentId: "agent-a",
          agentRole: "coder",
          startedMs: 1_700_000_035_000,
          lastActiveMs: 1_700_000_045_000,
          costUsd: 1.0,
          estimatedCostUsd: 1.0,
          tokens: { input: 500, output: 100, cacheRead: 0, cacheWrite: 0, cacheWrite1h: 0, reasoning: 0 },
          requests: 1,
          toolCalls: 0,
          models: ["claude-sonnet-4-6"],
        },
        {
          agentId: "agent-u",
          isMain: false,
          startedMs: 1_700_000_050_000,
          lastActiveMs: 1_700_000_060_000,
          costUsd: 0.0,
          unpricedRequests: 1,
          tokens: { input: 500, output: 100, cacheRead: 0, cacheWrite: 0, cacheWrite1h: 0, reasoning: 0 },
          requests: 1,
          toolCalls: 0,
          models: ["unpriced-model"],
        },
      ],
      matchedAgentIds: ["agent-a"],
    };

    assert.equal(
      shouldTaskRowAutoExpand({
        task: claudeSession,
        searchQuery: "",
        expandedKeys: new Set(),
        resolved: null,
      }),
      false,
    );
    assert.equal(
      shouldTaskRowAutoExpand({
        task: claudeSession,
        searchQuery: "explore",
        expandedKeys: new Set(),
        resolved: null,
      }),
      true,
    );
    assert.equal(
      shouldTaskRowAutoExpand({
        task: claudeSession,
        searchQuery: "",
        expandedKeys: new Set(["claude:claude-root-1"]),
        resolved: null,
      }),
      true,
    );
  });
});
