import type {
  Breakdown,
  Harness,
  HeatmapCell,
  RecapReport,
  RhythmCell,
  TokenCounts,
  WrappedModel,
  WrappedSession,
  YearWrapped,
} from "@tokencup/contract";

/**
 * Synthetic Year Wrapped profiles (docs/design/YEAR-WRAPPED.md "For every user, not one"). Dev only: pick one with
 * `/wrapped?wrap=light`, or from the switcher on the intro page in the mock app. "heavy" is the base mock (2
 * devices, 4 harnesses, Nov–Dec heavy); every other profile reshapes it.
 */
export const WRAP_PROFILES = [
  "heavy",
  "light",
  "codex",
  "kimi",
  "single",
  "december",
  "imported",
  "english",
  "huge",
  "unpriced",
  "daytime",
] as const;
export type WrapProfile = (typeof WRAP_PROFILES)[number];

export function currentProfile(): WrapProfile {
  if (typeof location === "undefined") return "heavy";
  const p = new URLSearchParams(location.search).get("wrap");
  return (WRAP_PROFILES as readonly string[]).includes(p ?? "")
    ? (p as WrapProfile)
    : "heavy";
}

const H = 3_600_000;
const MIN = 60_000;
const at = (y: number, m: number, d: number, h: number, min = 0) =>
  new Date(y, m - 1, d, h, min).getTime();
const totalOf = (t: TokenCounts) =>
  t.input + t.output + t.cacheRead + t.cacheWrite + t.cacheWrite1h;
const scaleTokens = (t: TokenCounts, k: number): TokenCounts => ({
  input: Math.round(t.input * k),
  output: Math.round(t.output * k),
  cacheRead: Math.round(t.cacheRead * k),
  cacheWrite: Math.round(t.cacheWrite * k),
  cacheWrite1h: Math.round(t.cacheWrite1h * k),
  reasoning: Math.round((t.reasoning ?? 0) * k),
});
/** Recap scaled to a target total of tokens, with the given overrides. */
function recapOf(
  base: RecapReport,
  tokens: number,
  o: Partial<RecapReport>,
  harnesses?: Harness[],
): RecapReport {
  const k = tokens / Math.max(1, totalOf(base.tokens));
  const byHarness: Breakdown[] = harnesses
    ? harnesses.map((h, i) => ({
        key: h,
        label: h,
        harness: h,
        costUsd:
          ((o.costUsd ?? base.costUsd) * (i ? 0.3 : 0.7)) /
          Math.max(1, harnesses.length - 1 || 1),
        requests: Math.round(
          ((o.requests ?? base.requests) * (i ? 0.3 : 0.7)) /
            Math.max(1, harnesses.length - 1 || 1),
        ),
        tokens: scaleTokens(
          base.tokens,
          k * (harnesses.length === 1 ? 1 : i ? 0.3 : 0.7),
        ),
        sessions: 1,
      }))
    : base.byHarness.map((b) => ({
        ...b,
        costUsd: b.costUsd * k,
        requests: Math.round(b.requests * k),
        tokens: scaleTokens(b.tokens, k),
      }));
  return { ...base, tokens: scaleTokens(base.tokens, k), byHarness, byModel: [], ...o };
}
function session(
  p: Omit<WrappedSession, "durationMs" | "endedMs"> & { hours: number },
): WrappedSession {
  const { hours, ...rest } = p;
  return {
    ...rest,
    durationMs: Math.round(hours * H),
    endedMs: p.startedMs + Math.round(hours * H),
  };
}
const axis = (
  id: string,
  value: number,
  threshold: number,
  hi: string,
  lo: string,
) => {
  const score = value / (value + threshold);
  return { id, value, score, letter: score >= 0.5 ? hi : lo };
};
/** The persona from the four axis values, with the backend's thresholds. */
const persona = (
  autonomy: number,
  night: number,
  parallel: number,
  chars: number,
) => {
  const axes = [
    axis("autonomy", autonomy, 10, "A", "H"),
    axis("hours", night, 0.2, "N", "D"),
    axis("parallel", parallel, 0.25, "M", "S"),
    axis("verbosity", chars, 120, "V", "T"),
  ];
  return { code: axes.map((a) => a.letter).join(""), axes };
};
const model = (
  m: string,
  harnesses: Harness[],
  requests: number,
  costUsd: number,
  speed: number | null,
  first: number,
): WrappedModel => ({
  model: m,
  harnesses,
  requests,
  costUsd,
  outputTokens: requests * 1_700,
  speed,
  firstUsedMs: first,
  lastUsedMs: Date.now() - 2 * H,
});
const months = (
  year: number,
  from: number,
  req: number,
  cost: number,
  tok: number,
  lines: number,
) => {
  const w = Array.from({ length: 12 }, (_, i) =>
    i + 1 < from ? 0 : 1 + i * 0.15,
  );
  const sum = w.reduce((a, b) => a + b, 0) || 1;
  void year;
  return w.map((x, i) => ({
    month: i + 1,
    requests: Math.round((req * x) / sum),
    costUsd: (cost * x) / sum,
    tokens: Math.round((tok * x) / sum),
    linesAdded: Math.round((lines * x) / sum),
  }));
};
const noSwearing = {
  total: 0,
  top: [],
  angriestDay: null,
  angriestDayCount: 0,
  angriestSession: null,
};

/** One harness only (Codex or Kimi): no Claude-only facts (compactions, Task subagents), no timing → no speeds. */
function oneHarness(w: YearWrapped, h: "codex" | "kimi"): YearWrapped {
  const y = w.year;
  const names =
    h === "codex"
      ? ["gpt-6.2-sol", "gpt-6.2-sol-high", "gpt-6.2-mini"]
      : ["kimi-k3", "kimi-k3-turbo", "kimi-k2.6"];
  const tok = 1_900_000_000;
  const cost = 1_480;
  const s = (
    id: string,
    title: string,
    start: number,
    hours: number,
    requests: number,
  ) =>
    session({
      harness: h,
      sessionId: `${h}-${id}`,
      projectId: "p_atlasapi",
      projectName: "atlas-api",
      title,
      startedMs: start,
      hours,
      userTurns: Math.round(requests / 7),
      requests,
      tokens: requests * 61_000,
      costUsd: requests * 0.05,
      compactions: 0,
    });
  const longest = [
    s("long-01", "migrate the auth middleware", at(y, 11, 4, 13, 20), 6.2, 820),
    s("long-02", "flaky upload test", at(y, 10, 21, 10, 5), 4.8, 540),
    s("long-03", "split the billing service", at(y, 12, 1, 15, 0), 3.9, 410),
  ];
  return {
    ...w,
    recap: recapOf(
      w.recap,
      tok,
      {
        costUsd: cost,
        requests: 31_400,
        activeDays: 141,
        longestStreakDays: 12,
      },
      [h],
    ),
    scannedHarnesses: [h],
    longestSessions: longest,
    mostCompactedSessions: [],
    totalCompactions: 0,
    sessionFacts: [],
    devices: 1,
    money: {
      apiEquivalentUsd: cost,
      paidUsd: null,
      cacheSavingsUsd: 210,
      priciestDay: {
        date: `${y}-11-04`,
        costUsd: 61.2,
        tokens: 74_000_000,
        requests: 1_120,
      },
      priciestDayProject: "atlas-api",
    },
    models: [
      model(names[0], [h], 21_000, cost * 0.7, null, at(y, 2, 3, 9)),
      model(names[1], [h], 6_400, cost * 0.24, null, at(y, 5, 12, 11)),
      model(names[2], [h], 4_000, cost * 0.06, null, at(y, 9, 30, 16)),
    ],
    concurrency: {
      peakSessions: 3,
      peakMs: at(y, 11, 4, 15, 10),
      multiShare: 0.12,
    },
    autonomy: {
      prompts: 4_300,
      toolCalls: 38_200,
      modelCalls: 40_100,
      longestRun: {
        harness: h,
        sessionId: `${h}-long-01`,
        projectName: "atlas-api",
        startedMs: at(y, 11, 4, 13, 40),
        activeMs: 52 * MIN,
        toolCalls: 186,
        modelCalls: 190,
      },
      interruptedTurns: 31,
    },
    tools: {
      ...w.tools!,
      totalCalls: 38_200,
      top: [
        { name: "shell", calls: 24_100, failures: 1_900 },
        { name: "edit", calls: 9_800, failures: 300 },
        { name: "read", calls: 4_300, failures: 40 },
      ],
      topCommands: [
        { name: "cargo", count: 4_100 },
        { name: "git", count: 3_300 },
        { name: "rg", count: 2_100 },
      ],
      mostFailing: null,
      failureLoops: 0,
    },
    code: {
      linesAdded: 48_900,
      linesRemoved: 19_300,
      files: 610,
      languages: [
        { name: "Rust", count: 31_000 },
        { name: "TOML", count: 6_200 },
        { name: "Markdown", count: 5_100 },
        { name: "SQL", count: 3_900 },
      ],
      hottestFiles: [],
      topProjects: [
        { name: "atlas-api", count: 39_000 },
        { name: "infra", count: 9_900 },
      ],
    },
    waiting: {
      youWaitedMs: 41 * H,
      agentWaitedMs: 37 * H,
      longestAgentWaitMs: 48 * MIN,
    },
    personaV2: persona(8.9, 0.11, 0.12, 140),
    months: months(y, 2, 31_400, cost, tok, 48_900),
  };
}

export function applyProfile(w: YearWrapped, p: WrapProfile): YearWrapped {
  const x = shape(w, p);
  // daytime: the recap's own 7×24 (the hour bars, the peak hour) follows the office-hours rhythm too
  if (p !== "daytime") return x;
  return { ...x, recap: { ...x.recap, rhythm: profileRhythm(x.recap.rhythm, x, p) }, busiestWeek: { date: `${x.year}-05-18`, costUsd: 21, tokens: 31_000_000, requests: 480 } };
}

function shape(w: YearWrapped, p: WrapProfile): YearWrapped {
  const y = w.year;
  switch (p) {
    case "heavy":
      return w;
    case "single":
      return { ...w, devices: 1 };
    case "codex":
    case "kimi":
      return oneHarness(w, p);
    case "light": {
      const since = at(y, 3, 9, 14, 2);
      const top = session({
        harness: "claude",
        sessionId: "claude-light-01",
        projectId: "p_notes",
        projectName: "notes-app",
        title: "add dark mode",
        startedMs: at(y, 6, 14, 15, 10),
        hours: 1.6,
        userTurns: 22,
        requests: 96,
        tokens: 3_100_000,
        costUsd: 3.2,
        compactions: 0,
      });
      return {
        ...w,
        recap: recapOf(
          w.recap,
          21_000_000,
          {
            costUsd: 20.4,
            requests: 412,
            sessions: 19,
            projects: 2,
            activeDays: 11,
            longestStreakDays: 3,
            firstEventMs: since,
            latestNightMs: null,
          },
          ["claude"],
        ),
        captureSinceMs: since,
        scannedHarnesses: ["claude"],
        longestSessions: [top],
        mostCompactedSessions: [],
        totalCompactions: 0,
        prompts: 160,
        promptChars: 160 * 180,
        longestPromptChars: 820,
        topPhrases: [{ name: "继续", count: 9 }],
        habits: [
          { name: "continue", count: 12 },
          { name: "thanks", count: 6 },
          { name: "question", count: 40 },
        ],
        swearing: noSwearing,
        latestNightPromptMs: null,
        peakHour: 15,
        devices: 1,
        personaV2: persona(3.2, 0.04, 0.03, 180),
        money: {
          apiEquivalentUsd: 20.4,
          paidUsd: null,
          cacheSavingsUsd: 6.1,
          priciestDay: {
            date: `${y}-06-14`,
            costUsd: 4.1,
            tokens: 3_900_000,
            requests: 70,
          },
          priciestDayProject: "notes-app",
        },
        models: [
          model("claude-sonnet-5-5", ["claude"], 300, 16, 88, at(y, 3, 9, 14)),
          model("claude-haiku-5-5", ["claude"], 112, 4.4, 150, at(y, 4, 2, 10)),
        ],
        concurrency: { peakSessions: 1, peakMs: null, multiShare: 0.03 },
        autonomy: {
          prompts: 160,
          toolCalls: 520,
          modelCalls: 610,
          longestRun: {
            harness: "claude",
            sessionId: "claude-light-01",
            projectName: "notes-app",
            startedMs: at(y, 6, 14, 15, 20),
            activeMs: 9 * MIN,
            toolCalls: 38,
            modelCalls: 41,
          },
          interruptedTurns: 2,
        },
        tools: {
          totalCalls: 520,
          top: [
            { name: "edit", calls: 230, failures: 6 },
            { name: "read", calls: 190, failures: 0 },
            { name: "shell", calls: 100, failures: 9 },
          ],
          topCommands: [
            { name: "npm", count: 61 },
            { name: "git", count: 30 },
            { name: "node", count: 9 },
          ],
          mostFailing: null,
          failureLoops: 0,
        },
        code: {
          linesAdded: 3_240,
          linesRemoved: 880,
          files: 41,
          languages: [
            { name: "TypeScript", count: 1_900 },
            { name: "CSS", count: 700 },
            { name: "Markdown", count: 640 },
          ],
          hottestFiles: [],
          topProjects: [
            { name: "notes-app", count: 2_800 },
            { name: "dotfiles", count: 440 },
          ],
        },
        sessionFacts: [],
        waiting: {
          youWaitedMs: 2 * H + 6 * MIN,
          agentWaitedMs: 5 * H + 24 * MIN,
          longestAgentWaitMs: 40 * MIN,
        },
        busiestWeek: {
          date: `${y}-06-14`,
          costUsd: 7.9,
          tokens: 6_200_000,
          requests: 140,
        },
        weekendShare: 0.36,
        months: months(y, 3, 412, 20.4, 21_000_000, 3_240),
      };
    }
    case "december": {
      const since = at(y, 12, 1, 10, 30);
      const s = (
        id: string,
        d: number,
        hours: number,
        requests: number,
        compactions: number,
      ) =>
        session({
          harness: "claude",
          sessionId: `claude-dec-${id}`,
          projectId: "p_tokencup",
          projectName: "tokencup",
          title: "set up the project",
          startedMs: at(y, 12, d, 14, 0),
          hours,
          userTurns: Math.round(requests / 6),
          requests,
          tokens: requests * 90_000,
          costUsd: requests * 0.09,
          compactions,
        });
      return {
        ...w,
        recap: recapOf(
          w.recap,
          260_000_000,
          {
            costUsd: 188,
            requests: 3_900,
            sessions: 41,
            projects: 3,
            activeDays: 8,
            longestStreakDays: 6,
            firstEventMs: since,
          },
          ["claude", "codex"],
        ),
        captureSinceMs: since,
        longestSessions: [s("01", 3, 4.2, 610, 2), s("02", 6, 2.9, 380, 1)],
        mostCompactedSessions: [s("01", 3, 4.2, 610, 2)],
        totalCompactions: 5,
        devices: 1,
        money: {
          apiEquivalentUsd: 188,
          paidUsd: null,
          cacheSavingsUsd: 74,
          priciestDay: {
            date: `${y}-12-03`,
            costUsd: 52,
            tokens: 61_000_000,
            requests: 820,
          },
          priciestDayProject: "tokencup",
        },
        models: [
          model(
            "claude-opus-5-5",
            ["claude"],
            2_100,
            130,
            61,
            at(y, 12, 1, 10),
          ),
          model(
            "claude-sonnet-5-5",
            ["claude"],
            1_300,
            41,
            86,
            at(y, 12, 2, 9),
          ),
          model("gpt-6.2-sol", ["codex"], 500, 17, 94, at(y, 12, 5, 16)),
        ],
        concurrency: {
          peakSessions: 4,
          peakMs: at(y, 12, 6, 16, 0),
          multiShare: 0.31,
        },
        autonomy: {
          prompts: 690,
          toolCalls: 9_100,
          modelCalls: 9_800,
          longestRun: {
            harness: "claude",
            sessionId: "claude-dec-01",
            projectName: "tokencup",
            startedMs: at(y, 12, 3, 15, 0),
            activeMs: 41 * MIN,
            toolCalls: 120,
            modelCalls: 131,
          },
          interruptedTurns: 4,
        },
        tools: {
          ...w.tools!,
          totalCalls: 9_100,
          topCommands: [
            { name: "pnpm", count: 640 },
            { name: "git", count: 410 },
            { name: "cargo", count: 300 },
          ],
          failureLoops: 2,
        },
        code: {
          ...w.code!,
          linesAdded: 12_400,
          linesRemoved: 3_100,
          files: 230,
          topProjects: [
            { name: "tokencup", count: 9_800 },
            { name: "notes", count: 2_600 },
          ],
        },
        sessionFacts: [
          { name: "subagent_spawn", count: 9 },
          { name: "compaction", count: 5 },
        ],
        waiting: {
          youWaitedMs: 9 * H,
          agentWaitedMs: 6 * H + 30 * MIN,
          longestAgentWaitMs: 52 * MIN,
        },
        busiestWeek: {
          date: `${y}-12-01`,
          costUsd: 140,
          tokens: 190_000_000,
          requests: 2_900,
        },
        topPhrases: w.topPhrases.map((x) => ({
          ...x,
          count: Math.round(x.count / 14),
        })),
        habits: w.habits.map((x) => ({
          ...x,
          count: Math.round(x.count / 14),
        })),
        swearing: {
          ...w.swearing,
          total: 6,
          top: w.swearing.top.slice(0, 2).map((x) => ({ ...x, count: 3 })),
          angriestDay: `${y}-12-04`,
          angriestDayCount: 3,
        },
        latestNightPromptMs: at(y, 12, 4, 1, 12),
        personaV2: persona(13.1, 0.16, 0.31, 96),
        months: months(y, 12, 3_900, 188, 260_000_000, 12_400),
      };
    }
    case "imported":
      // only history imported from other trackers: all-device totals, no captured details, no persona
      return {
        ...w,
        devices: 1,
        captureSinceMs: null,
        personaV2: null,
        longestSessions: [],
        mostCompactedSessions: [],
        totalCompactions: 0,
        prompts: 0,
        promptChars: 0,
        longestPromptChars: 0,
        topPhrases: [],
        habits: [],
        swearing: noSwearing,
        latestNightPromptMs: null,
        concurrency: null,
        autonomy: null,
        tools: null,
        code: null,
        sessionFacts: null,
        waiting: null,
      };
    case "english":
      return {
        ...w,
        longestSessions: w.longestSessions.map((s, i) => ({
          ...s,
          title:
            [
              "rewrite the render queue and the timeline",
              "migrate auth middleware to tower",
              "make the SQLite rollup incremental",
            ][i] ?? s.title,
        })),
        topPhrases: [
          { name: "continue", count: 790 },
          { name: "looks good", count: 240 },
          { name: "go ahead", count: 151 },
          { name: "try again", count: 97 },
          { name: "run the tests", count: 58 },
          { name: "wait", count: 33 },
        ],
        swearing: {
          ...w.swearing,
          top: [
            { name: "f**k", count: 61 },
            { name: "sh*t", count: 38 },
            { name: "wtf", count: 22 },
            { name: "damn", count: 16 },
          ],
        },
      };
    case "huge": {
      const k = 100_000_000_000 / Math.max(1, totalOf(w.recap.tokens));
      return {
        ...w,
        recap: recapOf(w.recap, 100_000_000_000, {
          costUsd: 50_400,
          requests: 2_140_000,
          sessions: 18_300,
          activeDays: 351,
          longestStreakDays: 212,
        }),
        longestSessions: w.longestSessions.map((s) => ({
          ...s,
          durationMs: s.durationMs * 2.7,
          requests: s.requests * 6,
          tokens: s.tokens * 9,
          costUsd: s.costUsd * 8,
          compactions: s.compactions * 5,
        })),
        totalCompactions: 4_210,
        prompts: 214_000,
        money: {
          apiEquivalentUsd: 50_400,
          paidUsd: null,
          cacheSavingsUsd: 141_000,
          priciestDay: {
            date: `${y}-11-18`,
            costUsd: 2_310,
            tokens: 3_100_000_000,
            requests: 41_000,
          },
          priciestDayProject: "a-very-long-monorepo-name-for-the-platform-team",
        },
        models: (w.models ?? []).map((m) => ({
          ...m,
          requests: Math.round(m.requests * k * 0.3),
          costUsd: m.costUsd * 8,
        })),
        concurrency: {
          peakSessions: 48,
          peakMs: w.concurrency?.peakMs ?? null,
          multiShare: 0.81,
        },
        autonomy: w.autonomy && {
          ...w.autonomy,
          prompts: 61_000,
          toolCalls: 9_840_000,
          modelCalls: 10_200_000,
          interruptedTurns: 1_240,
        },
        tools: w.tools && {
          ...w.tools,
          totalCalls: 9_840_000,
          topCommands: w.tools.topCommands.map((c) => ({
            ...c,
            count: c.count * 60,
          })),
        },
        code: w.code && {
          ...w.code,
          linesAdded: 4_210_000,
          linesRemoved: 1_930_000,
          files: 61_200,
        },
        sessionFacts: [
          { name: "subagent_spawn", count: 31_400 },
          { name: "compaction", count: 4_210 },
        ],
        waiting: {
          youWaitedMs: 1_210 * H,
          agentWaitedMs: 2_960 * H,
          longestAgentWaitMs: 9 * H,
        },
        busiestWeek: {
          date: `${y}-11-16`,
          costUsd: 9_100,
          tokens: 12_400_000_000,
          requests: 251_000,
        },
        habits: w.habits.map((x) => ({ ...x, count: x.count * 11 })),
      };
    }
    case "unpriced":
      // no subscription, and only models without a price: every $ is 0
      return {
        ...w,
        devices: 1,
        recap: {
          ...w.recap,
          costUsd: 0,
          subscriptionUsd: 0,
          byHarness: w.recap.byHarness.map((b) => ({ ...b, costUsd: 0 })),
        },
        money: w.money && {
          ...w.money,
          apiEquivalentUsd: 0,
          cacheSavingsUsd: 0,
          priciestDay: w.money.priciestDay && {
            ...w.money.priciestDay,
            costUsd: 0,
          },
        },
        models: (w.models ?? [])
          .slice(0, 5)
          .map((m, i) => ({
            ...m,
            model: [
              "qwen3-coder-local",
              "llama-5-70b",
              "glm-5",
              "mistral-dev",
              "phi-5",
            ][i],
            costUsd: 0,
          })),
        longestSessions: w.longestSessions.map((s) => ({ ...s, costUsd: 0 })),
        busiestWeek: w.busiestWeek && { ...w.busiestWeek, costUsd: 0 },
      };
    case "daytime":
      // office hours, one task at a time, short prompts, hands on
      return {
        ...w,
        devices: 1,
        recap: recapOf(
          w.recap,
          640_000_000,
          {
            costUsd: 412,
            requests: 9_800,
            activeDays: 172,
            longestStreakDays: 9,
            latestNightMs: at(y, 3, 12, 19, 41),
          },
          ["claude"],
        ),
        scannedHarnesses: ["claude"],
        latestNightPromptMs: at(y, 3, 12, 19, 41),
        peakHour: 10,
        concurrency: { peakSessions: 1, peakMs: null, multiShare: 0.02 },
        autonomy: w.autonomy && {
          ...w.autonomy,
          prompts: 3_100,
          toolCalls: 14_600,
          modelCalls: 16_000,
          interruptedTurns: 46,
        },
        tools: w.tools && { ...w.tools, totalCalls: 14_600 },
        money: w.money && {
          ...w.money,
          apiEquivalentUsd: 412,
          cacheSavingsUsd: 190,
          priciestDay: {
            date: `${y}-05-20`,
            costUsd: 9.8,
            tokens: 14_000_000,
            requests: 230,
          },
        },
        weekendShare: 0.03,
        personaV2: persona(4.7, 0.01, 0.02, 41),
        swearing: noSwearing,
      };
  }
}

/** The ring's data for a profile: the base heatmap trimmed to the profile's days and scaled to its total. */
export function profileHeatmap(
  cells: HeatmapCell[],
  w: YearWrapped,
  p: WrapProfile,
): HeatmapCell[] {
  if (p === "heavy" || p === "single" || p === "english" || p === "imported")
    return cells;
  const since = w.recap.firstEventMs ?? 0;
  let kept = cells.filter(
    (c) => new Date(c.date).getTime() >= since - 86_400_000,
  );
  if (kept.length > w.recap.activeDays) {
    const step = kept.length / w.recap.activeDays;
    kept = Array.from(
      { length: w.recap.activeDays },
      (_, i) => kept[Math.floor(i * step)],
    );
  }
  const sum = kept.reduce((a, c) => a + c.tokens, 0) || 1;
  const k = totalOf(w.recap.tokens) / sum;
  return kept.map((c) => ({
    ...c,
    tokens: Math.round(c.tokens * k),
    costUsd: c.costUsd * (w.recap.costUsd ? k : 0),
    requests: Math.round(c.requests * k),
  }));
}

/** The star field's data for a profile: office hours for "daytime", scaled to the profile's requests. */
export function profileRhythm(
  cells: RhythmCell[],
  w: YearWrapped,
  p: WrapProfile,
): RhythmCell[] {
  const sum = cells.reduce((a, c) => a + c.requests, 0) || 1;
  const k = w.recap.requests / sum;
  return cells.map((c) => {
    const office = c.hour >= 9 && c.hour < 19 && c.weekday < 5;
    const r =
      p === "daytime"
        ? office
          ? c.requests * 1.6
          : c.requests * 0.02
        : c.requests;
    return {
      ...c,
      requests: Math.round(r * k),
      costUsd: w.recap.costUsd ? c.costUsd * k : 0,
    };
  });
}

/** The report `get_year_wrapped` returns before the transcript scan is done (0.26.2): transcript fields empty. */
export function transcriptsPending(w: YearWrapped): YearWrapped {
  return {
    ...w,
    transcriptsPending: true,
    prompts: 0,
    promptChars: 0,
    longestPromptChars: 0,
    topPhrases: [],
    habits: [],
    swearing: { total: 0, top: [], angriestDay: null, angriestDayCount: 0, angriestSession: null },
    latestNightPromptMs: null,
    peakHour: null,
    longestSessions: [],
    mostCompactedSessions: [],
    totalCompactions: 0,
  };
}
