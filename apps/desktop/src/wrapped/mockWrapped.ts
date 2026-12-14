import type { Harness, RecapReport, RequestPage, RequestQuery, RequestRow, WrappedAgentInsights, WrappedAgentPrompt, WrappedSession, YearWrapped } from "@tokencup/contract";

/**
 * Mock of the year-wrapped backend (B14). Realistic, slightly embarrassing values.
 * Isolated with the rest of src/wrapped so it can go next year.
 */
const H = 3_600_000;
const at = (y: number, m: number, d: number, h: number, min = 0) => new Date(y, m - 1, d, h, min).getTime();

function session(p: Omit<WrappedSession, "durationMs" | "endedMs"> & { hours: number }): WrappedSession {
  const { hours, ...rest } = p;
  return { ...rest, durationMs: Math.round(hours * H), endedMs: p.startedMs + Math.round(hours * H) };
}

export function mockYearWrapped(year: number, recap: RecapReport, agent: WrappedAgentInsights | null): YearWrapped {
  const mountain = session({
    harness: "claude",
    sessionId: "claude-mountain-01",
    projectId: "p_storefront",
    projectName: "storefront",
    title: "重构渲染队列，顺手把时间线也重写了",
    startedMs: at(year, 11, 18, 21, 12),
    hours: 11.7,
    userTurns: 213,
    requests: 1460,
    tokens: 182_400_000,
    costUsd: 312.4,
    compactions: 9,
  });
  const longest = [
    mountain,
    session({ harness: "codex", sessionId: "codex-long-02", projectId: "p_atlasapi", projectName: "atlas-api", title: "migrate auth middleware to tower", startedMs: at(year, 9, 3, 14, 5), hours: 8.4, userTurns: 96, requests: 640, tokens: 61_200_000, costUsd: 88.1, compactions: 3 }),
    session({ harness: "claude", sessionId: "claude-long-03", projectId: "p_tokencup", projectName: "tokencup", title: "把 SQLite rollup 改成按天增量", startedMs: at(year, 12, 2, 22, 40), hours: 6.9, userTurns: 141, requests: 902, tokens: 97_800_000, costUsd: 154.7, compactions: 6 }),
  ];
  const compacted = [
    session({ harness: "claude", sessionId: "claude-compact-01", projectId: "p_tokencup", projectName: "tokencup", title: "调查 Windows 路径大小写导致项目重复", startedMs: at(year, 10, 27, 20, 3), hours: 5.2, userTurns: 188, requests: 1210, tokens: 143_000_000, costUsd: 221.9, compactions: 14 }),
    mountain,
    longest[2],
  ];
  const angriest = session({ harness: "claude", sessionId: "claude-angry-01", projectId: "p_mobileshell", projectName: "mobile-shell", title: "iOS 键盘遮挡输入框", startedMs: at(year, 11, 19, 1, 22), hours: 3.1, userTurns: 77, requests: 410, tokens: 38_000_000, costUsd: 41.3, compactions: 2 });
  return {
    year,
    generatedMs: Date.now(),
    recap,
    longestSessions: longest,
    mostCompactedSessions: compacted,
    totalCompactions: 134,
    prompts: 18_422,
    promptChars: 1_203_551,
    longestPromptChars: 4_812,
    topPhrases: [
      { name: "继续", count: 812 },
      { name: "好的", count: 377 },
      { name: "按你的建议来", count: 154 },
      { name: "可以", count: 141 },
      { name: "再试一次", count: 96 },
      { name: "不对", count: 88 },
      { name: "先别改代码", count: 61 },
      { name: "跑一下测试", count: 57 },
      { name: "ok", count: 19 },
      { name: "你确定吗", count: 14 },
    ],
    habits: [
      { name: "continue", count: 1034 },
      { name: "thanks", count: 286 },
      { name: "please", count: 198 },
      { name: "why", count: 241 },
      { name: "question", count: 1312 },
    ],
    swearing: {
      total: 137,
      top: [
        { name: "卧*", count: 41 },
        { name: "f**k", count: 29 },
        { name: "傻*", count: 17 },
        { name: "sh*t", count: 14 },
        { name: "妈*", count: 9 },
      ],
      angriestDay: `${year}-11-19`,
      angriestDayCount: 23,
      angriestSession: angriest,
    },
    latestNightPromptMs: at(year, 8, 14, 4, 37),
    peakHour: 23,
    scannedHarnesses: ["claude", "codex", "antigravity", "kimi"],
    agent,
    ...v2(year, recap),
  };
}

/**
 * 0.26.x members, shaped like the real build (v2.1 review): two devices, capture data from mid-October, history before
 * Tokencup nearly empty (Apr–Oct), Nov–Dec heavy, `paidUsd` null, and 33 models from an older backend (the UI caps them).
 */
function v2(year: number, recap: RecapReport): Partial<YearWrapped> {
  const axis = (id: string, value: number, threshold: number, hi: string, lo: string) => {
    const score = value / (value + threshold);
    return { id, value, score, letter: score >= 0.5 ? hi : lo };
  };
  const axes = [axis("autonomy", 23.2, 10, "A", "H"), axis("hours", 0.26, 0.2, "N", "D"), axis("parallel", 0.48, 0.25, "M", "S"), axis("verbosity", 310, 120, "V", "T")];
  // nothing before April, a trickle until Tokencup was installed in October, then heavy
  const weights = [0, 0, 0, 0.0004, 0, 0.002, 0, 0.004, 0.003, 0.18, 3.2, 2.6];
  const sum = weights.reduce((a, b) => a + b, 0);
  const tok = recap.tokens.input + recap.tokens.output + recap.tokens.cacheRead + recap.tokens.cacheWrite + recap.tokens.cacheWrite1h;
  const lines = [0, 0, 0, 0, 0, 0, 0, 0, 0, 38_420, 71_300, 57_700];
  const model = (m: string, harnesses: Harness[], requests: number, costUsd: number, speed: number | null, first: number, last = Date.now()) => ({ model: m, harnesses, requests, costUsd, outputTokens: requests * 1_900, speed, firstUsedMs: first, lastUsedMs: last });
  return {
    captureSinceMs: at(year, 10, 14, 9, 12),
    personaV2: { code: axes.map((a) => a.letter).join(""), axes },
    money: {
      apiEquivalentUsd: recap.costUsd,
      paidUsd: null,
      cacheSavingsUsd: 18_240,
      priciestDay: { date: `${year}-11-18`, costUsd: 312.4, tokens: 214_000_000, requests: 1_920 },
      priciestDayProject: "storefront",
    },
    models: [
      model("claude-opus-5-5", ["claude"], 41_200, recap.costUsd * 0.58, 62, at(year, 1, 3, 10)),
      model("claude-sonnet-5-5", ["claude", "antigravity"], 52_800, recap.costUsd * 0.17, 88, at(year, 1, 2, 9)),
      model("gpt-6.2-sol", ["codex"], 18_400, recap.costUsd * 0.1, 95, at(year, 3, 11, 15)),
      model("gpt-6.2-sol-high", ["codex"], 6_900, recap.costUsd * 0.05, 71, at(year, 4, 20, 11)),
      model("gemini-4-flash", ["antigravity"], 9_300, recap.costUsd * 0.03, 380, at(year, 6, 8, 14)),
      model("claude-haiku-5-5", ["claude"], 12_100, recap.costUsd * 0.03, 150, at(year, 2, 1, 9)),
      model("kimi-k3", ["kimi", "claude"], 4_800, recap.costUsd * 0.02, 58, at(year, 9, 22, 20)),
      model("deepseek-v4", ["dsh"], 1_700, recap.costUsd * 0.005, 64, at(year, 11, 28, 22)),
      // the long tail an older backend returned (33 rows in all)
      ...Array.from({ length: 25 }, (_, i) => model(`tail-model-${i + 1}`, ["claude"], 40 + i * 7, recap.costUsd * 0.0001 * (i + 1), null, at(year, 4 + (i % 8), 1 + i, 12))),
    ],
    concurrency: { peakSessions: 13, peakMs: at(year, 11, 18, 23, 41), multiShare: 0.48 },
    autonomy: {
      prompts: 6_120,
      toolCalls: 142_300,
      modelCalls: 158_400,
      longestRun: { harness: "claude", sessionId: "claude-run-01", projectName: "storefront", startedMs: at(year, 11, 18, 21, 30), activeMs: 2 * H + 47 * 60_000, toolCalls: 412, modelCalls: 455 },
      interruptedTurns: 20,
    },
    tools: {
      totalCalls: 142_300,
      top: [
        { name: "shell", calls: 51_200, failures: 3_410 },
        { name: "edit", calls: 33_900, failures: 820 },
        { name: "read", calls: 29_400, failures: 210 },
        { name: "search", calls: 14_100, failures: 95 },
        { name: "agent", calls: 5_200, failures: 40 },
        { name: "plan", calls: 4_100, failures: 0 },
        { name: "web", calls: 2_300, failures: 310 },
        { name: "mcp:playwright", calls: 1_420, failures: 260 },
        { name: "mcp:github", calls: 640, failures: 31 },
      ],
      topCommands: [
        { name: "pnpm", count: 9_820 },
        { name: "git", count: 8_410 },
        { name: "cargo", count: 6_950 },
        { name: "rg", count: 4_120 },
        { name: "node", count: 2_330 },
        { name: "python", count: 1_870 },
        { name: "npx", count: 1_210 },
        { name: "ls", count: 990 },
        { name: "gh", count: 640 },
        { name: "curl", count: 410 },
      ],
      mostFailing: { name: "shell", calls: 51_200, failures: 3_410 },
      failureLoops: 57,
    },
    code: {
      linesAdded: 167_420,
      linesRemoved: 61_380,
      files: 2_914,
      languages: [
        { name: "JavaScript", count: 48_200 },
        { name: "Python", count: 31_900 },
        { name: "Markdown", count: 27_400 },
        { name: "TSX", count: 24_800 },
        { name: "Rust", count: 17_600 },
        { name: "CSS", count: 8_300 },
        { name: "JSON", count: 5_900 },
        { name: "Shell", count: 3_320 },
      ],
      hottestFiles: [
        { name: "RenderQueue.tsx", count: 3_210 },
        { name: "quota.rs", count: 2_870 },
        { name: "index.ts", count: 2_640 },
        { name: "timeline.py", count: 2_190 },
        { name: "schema.sql", count: 1_540 },
      ],
      topProjects: [
        { name: "storefront", count: 52_100 },
        { name: "tokencup", count: 47_800 },
        { name: "atlas-api", count: 29_300 },
        { name: "glass-panel", count: 14_200 },
        { name: "trailer-cuts", count: 9_600 },
      ],
    },
    sessionFacts: [
      { name: "subagent_spawn", count: 142 },
      { name: "compaction", count: 134 },
      { name: "fork", count: 18 },
    ],
    waiting: { youWaitedMs: 96 * H + 20 * 60_000, agentWaitedMs: 141 * H + 5 * 60_000, longestAgentWaitMs: H + 58 * 60_000 },
    busiestWeek: { date: `${year}-11-16`, costUsd: 1_140, tokens: 1_610_000_000, requests: 9_400 },
    weekendShare: 0.27,
    devices: 2,
    months: weights.map((x, i) => ({
      month: i + 1,
      requests: Math.round((recap.requests * x) / sum),
      costUsd: (recap.costUsd * x) / sum,
      tokens: Math.round((tok * x) / sum),
      linesAdded: lines[i],
    })),
  };
}

export function mockAgentPrompt(year: number, language: string): WrappedAgentPrompt {
  const dir = `D:/apps/tokencup/wrapped/${year}`;
  const zh = language.startsWith("zh");
  const prompt = zh
    ? `你是我的年度编程搭子。请只读取这个文件：\n${dir}/digest.md\n\n它是我 ${year} 年和各个 AI 编程工具协作的统计摘要，以及我自己发出的一部分提问（已截断、已打码）。\n\n请据此写一份有趣但不刻薄的年度点评，并把结果**只**写入：\n${dir}/agent-result.json\n\n格式（JSON）：\n{\n  "version": 1,\n  "agent": "claude-code | codex | kimi | other",\n  "language": "zh-CN",\n  "headline": "一句话的年度标题",\n  "cards": [{ "id": "shit_mountain | catchphrase | swearing | night_owl | roast | growth | favorite_project", "title": "≤40 字", "body": "≤280 字", "stat": "可选的短数字" }],\n  "advice": ["明年记得……（≤5 条，每条 ≤120 字）"]\n}\n\n不要读取或修改任何其他文件，也不要运行命令。`
    : `You are my coding buddy for the year. Read only this file:\n${dir}/digest.md\n\nIt summarizes how I worked with AI coding tools in ${year}, plus a sample of my own prompts (truncated, secrets masked).\n\nWrite a fun, kind year review and write the result ONLY to:\n${dir}/agent-result.json\n\nFormat (JSON):\n{\n  "version": 1,\n  "agent": "claude-code | codex | kimi | other",\n  "language": "en",\n  "headline": "one-line title for the year",\n  "cards": [{ "id": "shit_mountain | catchphrase | swearing | night_owl | roast | growth | favorite_project", "title": "≤40 chars", "body": "≤280 chars", "stat": "optional" }],\n  "advice": ["Next year, remember to … (≤5, ≤120 chars each)"]\n}\n\nDo not read or modify any other file and do not run commands.`;
  return { prompt, digestPath: `${dir}/digest.md`, resultPath: `${dir}/agent-result.json`, digestBytes: 48_213 };
}

/** What a friendly agent might write back (used by the mock "agent finished" demo). */
export function mockAgentResult(language: string): WrappedAgentInsights {
  const zh = language.startsWith("zh");
  return {
    agent: "claude-code",
    language: zh ? "zh-CN" : "en",
    importedMs: Date.now(),
    headline: zh ? "一个说了 812 次「继续」的深夜建筑师" : "A night-shift architect who said “continue” 812 times",
    cards: (zh
      ? [
          { id: "shit_mountain", title: "11 小时的渲染队列史诗", body: "11 月 18 日晚上 9 点，你说「顺手把时间线也重写了」。11 个半小时、9 次上下文压缩之后，时间线确实重写了——渲染队列还在 TODO 里。", stat: "11.7h · 9×" },
          { id: "catchphrase", title: "「继续」是你的魔法咒语", body: "平均每天 2.2 次。你很少解释为什么继续，我也从来没问。这大概就是默契。", stat: "×812" },
          { id: "swearing", title: "11 月 19 日，iOS 键盘", body: "凌晨一点的 iOS 键盘遮挡问题让你一天骂了 23 次。最后修好它的是一行 CSS。", stat: "23" },
          { id: "night_owl", title: "凌晨 4:37 的那条消息", body: "8 月 14 日凌晨 4 点 37 分，你问我「你确定吗」。我当时挺确定的，现在回头看，也还行。", stat: "04:37" },
          { id: "roast", title: "「先别改代码」×61", body: "你说了 61 次「先别改代码」，然后在 58 次之后的三分钟内说了「改吧」。" },
          { id: "growth", title: "提问越来越短，越来越准", body: "下半年你的平均提问长度少了 34%，但被我追问的次数也少了。你学会了把背景一次说清楚。" },
        ]
      : [
          { id: "shit_mountain", title: "An 11-hour render-queue saga", body: "Nov 18, 9 PM: “let's also rewrite the timeline while we're at it.” 11.7 hours and 9 compactions later the timeline was rewritten. The render queue is still a TODO.", stat: "11.7h · 9×" },
          { id: "catchphrase", title: "“Continue” is your spell", body: "2.2 times a day on average. You rarely explained why, and I never asked. That's chemistry.", stat: "×812" },
          { id: "swearing", title: "Nov 19, the iOS keyboard", body: "A 1 AM keyboard-overlap bug earned 23 swears in one day. One line of CSS fixed it.", stat: "23" },
          { id: "night_owl", title: "The 4:37 AM message", body: "Aug 14, 4:37 AM, you asked “are you sure?”. I was. Looking back, it held up.", stat: "04:37" },
          { id: "roast", title: "“Don't change code yet” ×61", body: "You said it 61 times — and 58 of those were followed by “ok, change it” within three minutes." },
          { id: "growth", title: "Shorter, sharper prompts", body: "Your prompts got 34% shorter in the second half, and I needed to ask follow-ups less often." },
        ]
    ).map((c) => ({ stat: null, ...c })),
    advice: zh
      ? ["第 3 次压缩之后就开一个新会话，把结论带过去。", "「顺手」两个字出现时，先开个新分支。", "凌晨两点以后的 bug，留给第二天早上的自己。", "继续用「先别改代码」——它确实让我想得更清楚。"]
      : ["After the third compaction, start a fresh session and carry the conclusions over.", "When you say “while we're at it”, open a new branch first.", "Bugs found after 2 AM belong to tomorrow-morning you.", "Keep saying “don't change code yet” — it made me think harder."],
  };
}

/** Light validation of pasted agent JSON (the backend does the real one). */
export function parseAgentJson(json: string): WrappedAgentInsights {
  const raw = JSON.parse(json) as Record<string, unknown>;
  const str = (v: unknown, max: number) => (typeof v === "string" ? v.slice(0, max) : "");
  if (typeof raw.headline !== "string" || !Array.isArray(raw.cards)) throw new Error("missing headline or cards");
  return {
    agent: str(raw.agent, 40) || "other",
    language: str(raw.language, 10) || "zh-CN",
    importedMs: Date.now(),
    headline: str(raw.headline, 120),
    cards: (raw.cards as Record<string, unknown>[]).slice(0, 8).map((c) => ({
      id: str(c.id, 40) || "card",
      title: str(c.title, 40),
      body: str(c.body, 280),
      stat: typeof c.stat === "string" ? c.stat.slice(0, 40) : null,
    })),
    advice: Array.isArray(raw.advice) ? (raw.advice as unknown[]).slice(0, 5).map((a) => str(a, 120)).filter(Boolean) : [],
  };
}

/**
 * Requests of the mock mountain session, for the ridge (`get_requests` by sessionId): context grows turn by turn and
 * falls off a cliff at each of the 9 compactions. Pages of `limit`, cursor = offset.
 */
export function mockMountainRequests(q: RequestQuery): RequestPage {
  const n = 1460;
  const start = q.range.fromMs + 60_000;
  const span = 11.7 * H;
  const cuts = [150, 310, 455, 600, 760, 905, 1050, 1210, 1340];
  const rowAt = (i: number): RequestRow => {
    const since = [0, ...cuts].filter((c) => c <= i).pop() ?? 0;
    const k = cuts.filter((c) => c <= i).length;
    const ctx = Math.round(24_000 + k * 1_800 + (i - since) * 1_050 + 2_500 * Math.sin(i / 6));
    return {
      id: `mountain-${i}`,
      tsMs: start + Math.round((i / n) * span),
      harness: "claude",
      model: "claude-opus-5-5",
      projectId: "p_storefront",
      projectName: "storefront",
      sessionId: q.sessionId ?? "",
      tokens: { input: 1_200, output: 900, cacheRead: ctx - 1_200, cacheWrite: 0, cacheWrite1h: 0, reasoning: 0 },
      costUsd: 0.21,
      latencyMs: 9_000,
      ttftMs: 1_400,
      speed: 64,
      timingEstimated: false,
      status: "ok",
      errorKind: null,
      contextTokens: ctx,
      effort: null,
      toolCalls: 1,
      deviceId: null,
    };
  };
  const offset = q.cursor ? Number(q.cursor) || 0 : q.offset;
  const end = Math.min(n, offset + Math.max(1, Math.min(500, q.limit)));
  const rows = Array.from({ length: Math.max(0, end - offset) }, (_, j) => rowAt(offset + j));
  return { rows, total: n, nextCursor: end < n ? String(end) : null };
}
