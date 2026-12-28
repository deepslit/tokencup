import { mockUpdates } from "./updates";
import type {
  AppSettings,
  Breakdown,
  Harness,
  HeatmapCell,
  DataSource,
  LiveStats,
  ResourceSnapshot,
  ModelStats,
  Overview,
  ProjectSummary,
  RhythmCell,
  SeriesPoint,
  SessionQuery,
  SessionSummary,
  SubscriptionRoi,
  SyncStatus,
  TimeRange,
  TokenCounts,
  UsageUpdated,
  DetectedPlan,
  RecapPeriod,
  RecapReport,
  Subscription,
  WrappedAgentInsights,
  LiveSession,
  DeviceInfo,
  DeviceScope,
  HistorySource,
  MergeCandidate,
  MergeSignal,
  ProjectSuggestion,
  YearWrapped,
} from "@tokencup/contract";
import { mockAgentPrompt, mockAgentResult, mockMountainRequests, mockYearWrapped, parseAgentJson } from "@/wrapped/mockWrapped";
import { applyProfile, currentProfile, profileHeatmap, profileRhythm, transcriptsPending, type WrapProfile } from "@/wrapped/mockProfiles";

/** Year Wrapped dev profiles (`/wrapped?wrap=…`): the last wrapped built per year, so its heatmap and rhythm match. */
const profiled = new Map<number, YearWrapped>();
function withProfile<T>(year: number, cells: T, f: (cells: T, w: YearWrapped, p: WrapProfile) => T): T {
  const p = currentProfile();
  const w = profiled.get(year);
  return p === "heavy" || !w ? cells : f(cells, w, p);
}
import { DAY, HOUR, isHourly, startOfDay } from "@/lib/range";
import { totalTokens } from "@/lib/format";
import { ALL_HARNESSES, harnessMeta } from "@/lib/harness";
import { addSums, type Priced } from "@/lib/price";
import { computeTaskStatsFromSummaries, sortSessionSummaries } from "@/lib/projectSessionsView";
import { groupSessionSummaries, nodeMatchesQuery } from "@/lib/taskGroups";
import { MODEL_BY_ID } from "./catalog";
import { addPriced, mockPriceStatus, mockRefreshPrices, mockSetManualPrice, priceFields, roundPriced } from "./prices";
import { BOOT, addTokens, eachSlice, emptyTokens, hash, rng, sessionsIn, setSessionFilter, type MockSession } from "./generator";
import { addRule, canonProjects, canonicalId, deleteRule, getRules, normPath, projectOf, suggestions, under } from "./projects";
import { quotaViews, tightest } from "./quota";
import { bucketIndex, bucketStarts, mockBreakdown, mockRequests, mockSeries, resolveBucket } from "./analytics";
import { deleteProvider, providerList, saveProvider, setProviderQuota, syncProviders } from "./providers";
import { officialMode } from "@/lib/quotaMode";

const median = (xs: number[]) => {
  const s = [...xs].sort((a, b) => a - b);
  const m = s.length >> 1;
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
};
import { ccSwitchImported, historySources, importLeftMs, setHistoryEnabled } from "./history";
import { LOCAL_ID, addDeviceAddress, cancelPairing, deviceList, deviceOfSession, pairDevice, setSubscriptionHarnesses, startPairing, unpairDevice, withScope } from "./devices";
import { mockQuotaShares, mockQuotaWeights } from "./quotaShare";

const projectName = (id: string) => canonProjects().get(id)?.name ?? id;
// hidden projects drop out of every total and list (their data is kept)
setSessionFilter((s) => !projectOf(s)?.hidden);

// ── aggregation ─────────────────────────────────────────────────────────────
interface Acc {
  cost: number;
  tokens: TokenCounts;
  requests: number;
  errors: number;
  sessions: Set<string>;
  harness: Harness | null;
  last: number;
  harnesses: Set<Harness>;
  models: Map<string, number>;
  /** 0.29.0: the parts without a listed price */
  priced: Priced;
}
const acc = (harness: Harness | null = null): Acc => ({
  cost: 0,
  tokens: emptyTokens(),
  requests: 0,
  errors: 0,
  sessions: new Set(),
  harness,
  last: 0,
  harnesses: new Set(),
  models: new Map(),
  priced: {},
});

function bump(map: Map<string, Acc>, key: string, s: MockSession, sl: MockSession["slices"][number], k: number, b: number, harness: Harness | null = null) {
  let a = map.get(key);
  if (!a) map.set(key, (a = acc(harness)));
  a.cost += sl.cost * k;
  addPriced(a.priced, sl.model, sl.cost * k, sl.requests * k);
  addTokens(a.tokens, sl.tokens, k);
  a.requests += sl.requests * k;
  a.errors += sl.errors * k;
  a.sessions.add(s.id);
  a.last = Math.max(a.last, b);
  a.harnesses.add(s.harness);
  a.models.set(sl.model, (a.models.get(sl.model) ?? 0) + sl.cost * k);
}

function roundTokens(t: TokenCounts): TokenCounts {
  return {
    input: Math.round(t.input),
    output: Math.round(t.output),
    cacheRead: Math.round(t.cacheRead),
    cacheWrite: Math.round(t.cacheWrite),
    cacheWrite1h: Math.round(t.cacheWrite1h),
    reasoning: Math.round(t.reasoning),
  };
}

function toBreakdown(map: Map<string, Acc>, label: (k: string) => string, top = 10): Breakdown[] {
  const rows = [...map.entries()]
    .map(([key, a]) => ({
      key,
      label: label(key),
      harness: a.harness,
      costUsd: a.cost,
      tokens: roundTokens(a.tokens),
      requests: Math.round(a.requests),
      sessions: a.sessions.size,
      ...roundPriced(a.priced),
    }))
    .sort((x, y) => y.costUsd - x.costUsd);
  if (rows.length <= top) return rows;
  const rest = rows.slice(top);
  const other: Breakdown = {
    ...addSums(rest),
    key: "__other__",
    label: "Other",
    harness: null,
    costUsd: rest.reduce((s, r) => s + r.costUsd, 0),
    tokens: rest.reduce((t, r) => addTokens(t, r.tokens), emptyTokens()),
    requests: rest.reduce((s, r) => s + r.requests, 0),
    sessions: rest.reduce((s, r) => s + r.sessions, 0),
  };
  return [...rows.slice(0, top), other];
}

const seriesOf = (r: TimeRange, now: number) => series(r, now);
function series(r: TimeRange, now: number, filter?: (s: MockSession) => boolean, all = false): SeriesPoint[] {
  const hourly = isHourly(r);
  const step = hourly ? HOUR : DAY;
  const buckets: SeriesPoint[] = [];
  for (let t = r.fromMs; t < r.toMs; t += step) buckets.push({ tsMs: t, costUsd: 0, tokens: 0, requests: 0 });
  eachSlice(r.fromMs, r.toMs, now, (s, sl, k, a) => {
    if (filter && !filter(s)) return;
    const i = hourly ? Math.floor((a - r.fromMs) / HOUR) : Math.round((startOfDay(a) - r.fromMs) / DAY);
    const b = buckets[i];
    if (!b) return;
    b.costUsd += sl.cost * k;
    b.tokens += totalTokens(sl.tokens) * k;
    b.requests += sl.requests * k;
  }, all);
  // Synthetic slices can contain fractions of a request. Carry rounding
  // across buckets so the displayed activity agrees with the total.
  let requests = 0;
  return buckets.map((b) => {
    const previous = Math.round(requests);
    requests += b.requests;
    return { ...b, tokens: Math.round(b.tokens), requests: Math.round(requests) - previous };
  });
}

function cacheSavings(t: TokenCounts, byModel: Map<string, Acc>): number {
  let saved = 0;
  for (const [model, a] of byModel) {
    const p = MODEL_BY_ID[model]?.price;
    if (p) saved += (a.tokens.cacheRead * (p.input - p.cacheRead)) / 1e6;
  }
  void t;
  return saved;
}

function overview(range: TimeRange, now: number): Overview {
  const total = acc();
  const byHarness = new Map<string, Acc>();
  const byProject = new Map<string, Acc>();
  const byModel = new Map<string, Acc>();
  const byDevice = new Map<string, Acc>();
  const gaps: Priced = {};
  eachSlice(range.fromMs, range.toMs, now, (s, sl, k, _a, b) => {
    addPriced(gaps, sl.model, sl.cost * k, sl.requests * k);
    bump(new Map([["t", total]]), "t", s, sl, k, b);
    bump(byHarness, s.harness, s, sl, k, b, s.harness);
    bump(byDevice, deviceOfSession(s), s, sl, k, b);
    const p = projectOf(s);
    if (p) bump(byProject, p.id, s, sl, k, b);
    bump(byModel, sl.model, s, sl, k, b, s.harness);
  });
  // previous period: same elapsed span, shifted back by the range length
  const len = range.toMs - range.fromMs;
  const elapsedEnd = Math.min(range.toMs, now);
  const prev = acc();
  eachSlice(range.fromMs - len, elapsedEnd - len, now, (s, sl, k, _a, b) => bump(new Map([["p", prev]]), "p", s, sl, k, b));
  const pct = (a: number, b: number) => (b > 0 ? ((a - b) / b) * 100 : null);
  const tIn = total.tokens.input + total.tokens.cacheRead + total.tokens.cacheWrite + total.tokens.cacheWrite1h;
  return {
    ...roundPriced(gaps),
    range,
    costUsd: total.cost,
    tokens: roundTokens(total.tokens),
    requests: Math.round(total.requests),
    sessions: total.sessions.size,
    activeProjects: byProject.size,
    cacheHitRate: tIn > 0 ? total.tokens.cacheRead / tIn : 0,
    cacheSavingsUsd: cacheSavings(total.tokens, byModel),
    errorRate: total.requests > 0 ? total.errors / total.requests : 0,
    byHarness: toBreakdown(byHarness, (k) => k),
    byProject: toBreakdown(byProject, projectName),
    byModel: toBreakdown(byModel, (k) => k),
    byDevice: byDevice.size > 1 ? toBreakdown(byDevice, deviceName) : null,
    series: series(range, now),
    seriesByHarness: [...byHarness.keys()].map((h) => ({ harness: h as Harness, points: series(range, now, (s) => s.harness === h) })),
    vsPrevious: {
      costPct: pct(total.cost, prev.cost),
      tokensPct: pct(totalTokens(total.tokens), totalTokens(prev.tokens)),
      requestsPct: pct(total.requests, prev.requests),
    },
  };
}

function projects(range: TimeRange, now: number, includeHidden = false): ProjectSummary[] {
  const by = new Map<string, Acc>();
  // Fold each slice into its own project's series in this pass. Scanning the
  // entire interval once per project stalls the main thread in the large mock.
  const seriesBucket = resolveBucket(range, "auto");
  const starts = bucketStarts(range, seriesBucket);
  const split = new Map<string, { h: Map<string, Acc>; m: Map<string, Acc>; paths: Set<string>; series: SeriesPoint[] }>();
  eachSlice(
    range.fromMs,
    range.toMs,
    now,
    (s, sl, k, start, b) => {
      const p = projectOf(s);
      if (!p) return;
      bump(by, p.id, s, sl, k, b);
      let x = split.get(p.id);
      if (!x) {
        const series = starts.map((tsMs) => ({ tsMs, costUsd: 0, tokens: 0, requests: 0 }));
        x = { h: new Map(), m: new Map(), paths: new Set(), series };
        split.set(p.id, x);
      }
      const point = x.series[bucketIndex(starts, start)];
      if (point) {
        point.costUsd += sl.cost * k;
        point.tokens += totalTokens(sl.tokens) * k;
        point.requests += sl.requests * k;
      }
      bump(x.h, s.harness, s, sl, k, b, s.harness);
      bump(x.m, sl.model, s, sl, k, b, s.harness);
      if (s.cwd) x.paths.add(s.cwd);
    },
    includeHidden,
  );
  const canon = canonProjects();
  return [...by.entries()]
    .map(([id, a]): ProjectSummary => {
      const c = canon.get(id)!;
      const x = split.get(id)!;
      return {
        id,
        name: c.name,
        rootPath: c.rootPath,
        remote: c.remote,
        paths: [...x.paths].sort(),
        hidden: c.hidden,
        byHarness: toBreakdown(x.h, (k) => harnessMeta(k as Harness).name),
        byModel: toBreakdown(x.m, (k) => k, 5).filter((r) => r.key !== "__other__"),
        costUsd: a.cost,
        tokens: roundTokens(a.tokens),
        requests: Math.round(a.requests),
        sessions: a.sessions.size,
        lastActiveMs: a.last,
        harnesses: [...a.harnesses],
        topModel: [...a.models.entries()].sort((x, y) => y[1] - x[1])[0]?.[0] ?? null,
        ...roundPriced(a.priced),
        series: x.series.map((p) => ({ ...p, tokens: Math.round(p.tokens), requests: Math.round(p.requests) })),
        seriesBucket,
      };
    })
    .sort((x, y) => y.costUsd - x.costUsd);
}

// ── merge candidates (PROJECT-MERGE.md §2) ─────────────────────────────────
const SIGNAL_W: Record<MergeSignal, number> = {
  same_remote: 0.9,
  linked_worktree: 0.9,
  worktree_folder: 0.6,
  nested: 0.5,
  same_name: 0.4,
  similar_name: 0.25,
  concurrent_sessions: 0.35,
  shared_branch: 0.35,
  folder_gone: 0.1,
};
const SIGNAL_ORDER = Object.keys(SIGNAL_W) as MergeSignal[];
const STOP = new Set(["app", "web", "test", "demo", "src", "project", "new", "api", "lab", "code", "work", "main", "issue", "fix", "feat", "task", "tmp", "temp", "scratch", "wt"]);
const folderOf = (p: string) => p.split("/").pop() ?? p;
const stemOf = (name: string) => name.toLowerCase().split(/[-_. ()]/)[0];

/** Evidence that `src` is part of `dst`. The render worktrees' history-only facts are hard-coded (mock). */
function signalsFor(src: ProjectSummary, dst: ProjectSummary): MergeSignal[] {
  const out = new Set<MergeSignal>();
  if (src.remote && src.remote === dst.remote) out.add("same_remote");
  if (under(src.rootPath, dst.rootPath)) out.add("nested");
  if (folderOf(src.rootPath) === folderOf(dst.rootPath)) out.add("same_name");
  else {
    const s = stemOf(src.name);
    if (s.length >= 4 && !STOP.has(s) && stemOf(dst.name) === s) out.add("similar_name");
  }
  if (src.rootPath.startsWith("f:/render-worktrees/")) {
    if (dst.rootPath === "f:/render-cli") ["worktree_folder", "concurrent_sessions", "shared_branch", "folder_gone"].forEach((x) => out.add(x as MergeSignal));
    // a weak one: issue-106 also ran while a Tokencup session was open
    if (src.rootPath.endsWith("issue-106") && dst.rootPath === "g:/code/tokencup") out.add("concurrent_sessions");
  }
  return SIGNAL_ORDER.filter((x) => out.has(x));
}
const scoreOf = (sig: MergeSignal[]) => Math.min(1, 1 - sig.reduce((p, x) => p * (1 - SIGNAL_W[x]), 1));

function candidatesFor(id: string, all: ProjectSummary[]): MergeCandidate[] {
  const src = all.find((p) => p.id === canonicalId(id));
  if (!src) return [];
  // small → big: only projects with more cost (ties: more sessions) are targets
  const bigger = (d: ProjectSummary) => d.costUsd > src.costUsd || (d.costUsd === src.costUsd && d.sessions > src.sessions);
  return all
    .filter((d) => d.id !== src.id && !d.hidden && bigger(d))
    .map((d) => {
      const signals = signalsFor(src, d);
      return { projectId: d.id, signals, score: Math.round(scoreOf(signals) * 100) / 100 };
    })
    .filter((c) => c.signals.some((x) => x !== "folder_gone") && c.score >= 0.15)
    .sort((a, b) => b.score - a.score)
    .slice(0, 8);
}

const last90 = (): TimeRange => ({ fromMs: startOfDay(Date.now()) - 89 * DAY, toMs: startOfDay(Date.now()) + DAY });

/** likely_part groups (score ≥ 0.5, one target each) ahead of the pairwise suggestions they cover. */
function projectSuggestions(): ProjectSuggestion[] {
  const all = projects(last90(), Date.now());
  const groups = new Map<string, { sources: string[]; score: number; signals: Set<MergeSignal> }>();
  for (const p of all) {
    const best = candidatesFor(p.id, all)[0];
    if (!best || best.score < 0.5) continue;
    const g = groups.get(best.projectId) ?? { sources: [], score: 0, signals: new Set<MergeSignal>() };
    g.sources.push(p.id);
    g.score = Math.max(g.score, best.score);
    best.signals.forEach((x) => g.signals.add(x));
    groups.set(best.projectId, g);
  }
  const likely: ProjectSuggestion[] = [...groups.entries()]
    .map(([target, g]) => ({
      projectIds: [target, ...g.sources],
      kind: "likely_part" as const,
      reason: `${g.sources.length} project(s) look like parts of ${all.find((p) => p.id === target)?.name ?? target}`,
      targetId: target,
      score: g.score,
      signals: SIGNAL_ORDER.filter((x) => g.signals.has(x)),
    }))
    .sort((a, b) => b.score - a.score);
  const covered = (s: ProjectSuggestion) => likely.some((l) => s.projectIds.every((id) => l.projectIds.includes(id)));
  return [...likely, ...suggestions().filter((s) => !covered(s))];
}

const TURN_MARKERS = new Set<Harness>(["claude", "codex", "kimi", "antigravity"]);

function summarize(s: MockSession, now: number): SessionSummary {
  const tk = emptyTokens();
  const gaps: Priced = {};
  let cost = 0,
    req = 0,
    tools = 0;
  let last = s.start;
  for (const sl of s.slices) {
    const b = Math.min(sl.to, now);
    if (b <= sl.from) continue;
    const k = (b - sl.from) / (sl.to - sl.from);
    addTokens(tk, sl.tokens, k);
    cost += sl.cost * k;
    addPriced(gaps, sl.model, sl.cost * k, sl.requests * k);
    req += sl.requests * k;
    tools += sl.toolCalls * k;
    last = Math.max(last, b);
  }
  return {
    harness: s.harness,
    sessionId: s.id,
    cwd: s.cwd,
    projectId: projectOf(s)?.id ?? null,
    projectName: projectOf(s)?.name ?? null,
    title: s.title,
    gitBranch: s.branch,
    startedMs: s.start,
    lastActiveMs: last,
    costUsd: cost,
    tokens: roundTokens(tk),
    requests: Math.round(req),
    models: s.models,
    toolCalls: Math.round(tools),
    rating: ratings.has(`${s.harness}:${s.id}`) ? (ratings.get(`${s.harness}:${s.id}`) ?? null) : (ratings.get(s.id) ?? defaultRating(s.id)),
    // harnesses without turn markers report null
    busyMs: TURN_MARKERS.has(s.harness) ? Math.round((last - s.start) * (0.45 + (hash(s.id) % 30) / 100)) : null,
    awaitingUserMs: TURN_MARKERS.has(s.harness) ? Math.round((last - s.start) * (0.12 + (hash(s.id) % 15) / 100)) : null,
    deviceId: deviceOfSession(s) === LOCAL_ID ? null : deviceOfSession(s),
    importedFrom: null,
    ...(s.parentSessionId ? { parentSessionId: s.parentSessionId } : null),
    ...(s.agentRole ? { agentRole: s.agentRole } : null),
    ...(s.agentPath ? { agentPath: s.agentPath } : null),
    ...(s.sessionKind ? { sessionKind: s.sessionKind } : null),
    ...(s.efforts?.length ? { efforts: s.efforts } : null),
    ...roundPriced(gaps),
    ...(importedFrom(s) ? IMPORTED : null),
  };
}

/**
 * Older sessions whose logs the harness already deleted, known only from cc-switch (0.16.0): no project or cwd,
 * no tool calls or turn timing. Mock-only simplification: project totals still count them.
 */
const IMPORTED: Partial<SessionSummary> = { importedFrom: "cc-switch", projectId: null, projectName: null, cwd: null, title: null, gitBranch: null, toolCalls: 0, busyMs: null, awaitingUserMs: null };
function importedFrom(s: MockSession): boolean {
  return (
    ccSwitchImported() &&
    deviceOfSession(s) === LOCAL_ID &&
    ["claude", "codex", "antigravity", "kimi"].includes(s.harness) &&
    s.start < BOOT - 14 * DAY &&
    hash("imp:" + s.id) % 100 < 30
  );
}

const ratings = new Map<string, number | null>(JSON.parse(localStorage.getItem("tokencup.mock.ratings") ?? "[]"));
function defaultRating(id: string): number | null {
  const x = rng(hash("rate" + id))();
  return x < 0.18 ? 1 : x < 0.23 ? -1 : null;
}

function modelStats(range: TimeRange, now: number): ModelStats[] {
  const by = new Map<string, Acc>();
  eachSlice(range.fromMs, range.toMs, now, (s, sl, k, _a, b) => bump(by, sl.model, s, sl, k, b, s.harness));
  return [...by.entries()].map(([model, a]) => {
    const def = MODEL_BY_ID[model];
    const r = rng(hash(model + range.fromMs));
    const tIn = a.tokens.input + a.tokens.cacheRead + a.tokens.cacheWrite + a.tokens.cacheWrite1h;
    const ttft = def ? def.ttftMs * (0.9 + r() * 0.2) : null;
    return {
      model,
      harness: a.harness ?? "unknown",
      requests: Math.round(a.requests),
      tokens: roundTokens(a.tokens),
      costUsd: a.cost,
      avgTtftMs: ttft,
      p50TtftMs: ttft ? ttft * 0.86 : null,
      outputTokensPerSec: def ? def.tps * (0.9 + r() * 0.2) : null,
      costPerMOutput: a.tokens.output > 0 ? a.cost / (a.tokens.output / 1e6) : null,
      cacheHitRate: tIn > 0 ? a.tokens.cacheRead / tIn : 0,
      errorRate: a.requests > 0 ? a.errors / a.requests : 0,
      thumbsUpRate: def ? def.thumbsUp : null,
      timingEstimated: a.harness !== "claude",
      ...priceFields(model),
    };
  });
}

// ── settings ────────────────────────────────────────────────────────────────
const DEFAULT_SETTINGS: AppSettings = {
  language: "zh-CN",
  theme: "system",
  currency: "USD",
  budgetDailyUsd: 80,
  budgetMonthlyUsd: 1500,
  subscriptions: [
    // 0.12.0: added by the backend from the local login record (billingSource "detected")
    { id: "claude:claude-default", harnesses: ["claude"], modelPrefixes: ["claude-"], label: "Claude Max 20x", monthlyUsd: 200, billingDay: 12, sinceMs: new Date(2026, 1, 12).getTime(), billingSource: "detected" },
    { id: "sub-chatgpt-pro", harnesses: ["codex", "copilot"], modelPrefixes: ["gpt-"], label: "ChatGPT Pro", monthlyUsd: 200, billingDay: 3, sinceMs: new Date(2026, 4, 3).getTime() },
    { id: "sub-kimi", harnesses: ["kimi"], modelPrefixes: [], label: "Kimi Code Allegretto", monthlyUsd: 19, billingDay: 20, sinceMs: new Date(2026, 6, 20).getTime() },
    // 0.25.0: tied to the dead Kimi key (已失效): out of the 订阅 filter, folded on 订阅回本
    { id: "claude:3c5a9e7d1b0f8264", harnesses: ["claude"], modelPrefixes: ["kimi-"], label: "Kimi For Coding（旧 key）", monthlyUsd: 19, billingDay: 5, sinceMs: new Date(2026, 3, 5).getTime() },
    // added by hand without a price: 订阅回本 asks for it on the card
    { id: "sub-antigravity", harnesses: ["antigravity"], modelPrefixes: [], label: "Antigravity 订阅", monthlyUsd: 0, billingDay: 1, sinceMs: null },
  ],
  quotaNetworkEnabled: [],
  quotaNetworkAuto: true,
  quotaNetworkDisabled: [],
  quotaPollMinutes: 5,
  quotaAlertPercent: 85,
  widget: { enabled: true, size: "regular", alwaysOnTop: true, clickThrough: false, hideOnFullscreen: true, opacity: 0.92, hiddenModules: [], hiddenModulesBySize: null },
  widgetHotkey: "CmdOrCtrl+Shift+U",
  launchOnStartup: false,
  redactProjectsInShare: false,
  workspaceRoots: ["g:/", "d:/work"],
  accountLabels: {},
  hiddenAccounts: [],
  pinnedAccounts: [],
  readCcSwitch: true,
  sync: { enabled: true, deviceName: null, shareProjectNames: true, widgetAllDevices: true, allowAnyNetwork: false, manualAddresses: [] },
};

const deviceName = (id: string) => deviceList(loadSettings().sync).find((d) => d.id === id)?.name ?? id;

/** Mirrors the backend: auto queries every detected provider except the ones switched off. */
/** When the on-refresh (overseas) sources were last fetched — pretend once, two hours ago. */
let refreshedAt: number | null = BOOT - 2 * HOUR;

function quotaOpts() {
  const s = loadSettings();
  return { mode: (h: Harness) => officialMode(h, s), readCcSwitch: s.readCcSwitch, refreshedAt, pinned: s.pinnedAccounts, hidden: s.hiddenAccounts };
}

function loadSettings(): AppSettings {
  try {
    const raw = localStorage.getItem("tokencup.mock.settings");
    if (raw) {
      const saved = JSON.parse(raw) as Partial<AppSettings>;
      return { ...DEFAULT_SETTINGS, ...saved, widget: { ...DEFAULT_SETTINGS.widget, ...saved.widget } };
    }
  } catch {
    /* ignore */
  }
  return DEFAULT_SETTINGS;
}

// ── event bus (simulated backend pushes) ────────────────────────────────────
type Fn<T> = (x: T) => void;
// ── year wrapped (easter egg; see src/wrapped) ───────────────────────────────
const WRAP_KEY = (y: number) => `tokencup.mock.wrapped.agent.${y}`;
const scanned = new Set<number>();
/** The mock background transcript scan: when it ends, per year (B77 takes seconds to a minute on real data). */
const scanEnds = new Map<number, number>();
const MOCK_SCAN_MS = 9_000;
function wrappedAgent(y: number): WrappedAgentInsights | null {
  const raw = localStorage.getItem(WRAP_KEY(y));
  return raw ? (JSON.parse(raw) as WrappedAgentInsights) : null;
}
function saveAgent(y: number, a: WrappedAgentInsights) {
  localStorage.setItem(WRAP_KEY(y), JSON.stringify(a));
  queueMicrotask(() => bus.wrapped.forEach((f) => f(a)));
  return a;
}

const bus = {
  wrapped: new Set<Fn<WrappedAgentInsights>>(),
  usage: new Set<Fn<UsageUpdated>>(),
  quota: new Set<Fn<void>>(),
  quotaShares: new Set<Fn<void>>(),
  settings: new Set<Fn<AppSettings>>(),
  devices: new Set<Fn<DeviceInfo[]>>(),
  history: new Set<Fn<HistorySource[]>>(),
  wrappedUpdated: new Set<Fn<YearWrapped>>(),
};
// the importing source reports progress about once a second until it is done, like the backend (≤ 1/s)
(function historyTick() {
  const left = importLeftMs();
  queueMicrotask(() => bus.history.forEach((f) => f(historySources())));
  if (left > 0) setTimeout(historyTick, Math.min(1_000, left + 50));
})();
/** Pairing or sync on / off changes the device list and, with it, which peer data counts. */
function devicesChanged() {
  const list = deviceList(loadSettings().sync);
  queueMicrotask(() => {
    bus.devices.forEach((f) => f(list));
    bus.usage.forEach((f) => f({ tsMs: Date.now(), newEvents: 0, harnesses: [] }));
  });
}
/**
 * Dev knob `localStorage["tokencup.mock.activity"]`: "idle" (no new log lines, tok/s 0), "busy" (a
 * usage://updated every second, like the backend during a turn), default every 12 s. "tools" / "stalled": sessions
 * run but the 60 s rate is 0, with / without a 5-minute rate (getLive).
 */
const mockActivity = () => localStorage.getItem("tokencup.mock.activity");
(function usageTick() {
  const mode = mockActivity();
  if (mode !== "idle") {
    const e: UsageUpdated = { tsMs: Date.now(), newEvents: 3 + Math.floor(Math.random() * 20), harnesses: ["claude", "codex"] };
    bus.usage.forEach((f) => f(e));
  }
  setTimeout(usageTick, mode === "busy" ? 1_000 : 12_000);
})();
setInterval(() => bus.quota.forEach((f) => f()), 60_000);
// quota-shares://updated (0.27.1): the mock shares follow the clock, so they "change" every 30 s while usage ticks
setInterval(() => mockActivity() !== "idle" && bus.quotaShares.forEach((f) => f()), 30_000);
// other windows (widget ↔ main) share settings via storage events in the browser
window.addEventListener("storage", (e) => {
  if (e.key === "tokencup.mock.settings") bus.settings.forEach((f) => f(loadSettings()));
  if (e.key === "tokencup.mock.paired") devicesChanged();
});

/** A project rule changed: every usage view is re-resolved, like the backend's usage-updated push. */
function changed<T>(v: T): T {
  queueMicrotask(() => bus.usage.forEach((f) => f({ tsMs: Date.now(), newEvents: 0, harnesses: [] })));
  return v;
}

/** Simulated read latency (60–280 ms); perf runs (`?source=mock-fast`) set a fixed one instead (perf/source.ts). */
const delay = <T,>(v: T, ms = 60) => {
  const fixed = (globalThis as { __CCP_MOCK_LATENCY__?: number }).__CCP_MOCK_LATENCY__;
  return new Promise<T>((res) => setTimeout(() => res(v), fixed ?? ms + Math.random() * ms));
};

// 0.17.0 subscription scope: the mock filters by the subscription's harnesses (SUBSCRIPTION-VIEW.md has the real rule)
setSubscriptionHarnesses((id) => loadSettings().subscriptions.find((s) => s.id === id)?.harnesses ?? null);
const devicesOnly = (scope: DeviceScope | null | undefined) => (scope ? { devices: scope.devices } : scope);

// ── DataSource ──────────────────────────────────────────────────────────────
/** 0.29.0 `AppSettings.pricesOnline` (null = on). */
const pricesOnline = () => loadSettings().pricesOnline !== false;

let previewWidget: Window | null = null;

async function setPreviewVisibility(enabled: boolean) {
  const base = loadSettings();
  if (base.widget.enabled === enabled) return;
  await mockSource.setSettings({ base, settings: { ...base, widget: { ...base.widget, enabled } } });
}

export const mockSource: DataSource = {
  ...mockUpdates,
  getPriceStatus: () => delay(mockPriceStatus(pricesOnline()), 40),
  refreshPrices: () => delay(null, 700).then(() => mockRefreshPrices(pricesOnline())),
  setManualPrice: async ({ model, harness, price }) => {
    mockSetManualPrice(model, harness ?? null, price);
    return changed(mockPriceStatus(pricesOnline()));
  },
  getOverview: ({ range, scope }) => delay(withScope(scope, () => overview(range, Date.now())), 140),
  getProjects: ({ range, scope }) => delay(withScope(scope, () => projects(range, Date.now())), 120),
  getProject: ({ id, range, scope }) => {
    const cid = canonicalId(id);
    return delay(
      withScope(scope, () => {
        const now = Date.now();
        const found = projects(range, now, true).find((p) => p.id === cid);
        if (!found) return null;
        const raw = sessionsIn(range.fromMs, Math.min(range.toMs, now))
          .filter((s) => s.start < now && projectOf(s)?.id === cid)
          .map((s) => summarize(s, now));
        const grouped = groupSessionSummaries(raw);
        return {
          ...found,
          taskStats: computeTaskStatsFromSummaries(raw, grouped, range),
        };
      }),
    );
  },
  mergeProjects: async ({ ids, name }) => changed(addRule({ kind: "merge", projectIds: ids.map(canonicalId), name: name ?? null })),
  splitProject: async ({ path }) => changed(addRule({ kind: "split", path: normPath(path) })),
  renameProject: async ({ id, name }) => changed(addRule({ kind: "rename", projectId: canonicalId(id), name })),
  setProjectHidden: async ({ id, hidden }) => changed(addRule({ kind: "hide", projectId: canonicalId(id), hidden })),
  getProjectRules: () => delay(getRules()),
  deleteProjectRule: async ({ id }) => changed(deleteRule(id)),
  getProjectSuggestions: () => delay(projectSuggestions()),
  getMergeCandidates: ({ projectId }) => delay(candidatesFor(projectId, projects(last90(), Date.now()))),
  getSessions: ({ query, scope }) => delay(withScope(scope, () => sessions(query))),
  rateSession: async ({ harness, sessionId, rating }) => {
    ratings.set(`${harness}:${sessionId}`, rating);
    localStorage.setItem("tokencup.mock.ratings", JSON.stringify([...ratings.entries()]));
  },
  getModelStats: ({ range, scope }) => delay(withScope(scope, () => modelStats(range, Date.now()))),
  // 0.19–0.20 analytics reads (analytics.ts)
  getSeries: ({ range, bucket, groupBy, scope }) => delay(withScope(scope, () => mockSeries(range, bucket, groupBy, Date.now())), 50),
  getBreakdown: ({ range, by, scope, excludeHarnesses }) => delay(withScope(scope, () => mockBreakdown(range, by, Date.now(), excludeHarnesses)), 50),
  getRequests: ({ query, scope, excludeHarnesses }) => delay(withScope(scope, () => (query.sessionId?.startsWith("claude-mountain") ? mockMountainRequests(query) : mockRequests(query, Date.now(), excludeHarnesses))), 40),
  getQuotas: () => delay(quotaViews(Date.now(), quotaOpts())),
  // the mock has no subprocess sources (agy): nothing to refresh
  quotasPageOpened: async () => {},
  refreshQuotas: () => {
    refreshedAt = Date.now();
    return delay(quotaViews(Date.now(), quotaOpts()), 600);
  },
  getLive: async (): Promise<LiveStats> => {
    const now = Date.now();
    const idle = mockActivity() === "idle";
    const today = startOfDay(now);
    let cost = 0,
      tok = 0,
      active = 0;
    const gaps: Priced = {};
    eachSlice(today, today + DAY, now, (_s, sl, k) => {
      cost += sl.cost * k;
      addPriced(gaps, sl.model, sl.cost * k, sl.requests * k);
      tok += totalTokens(sl.tokens) * k;
    });
    let tps = 0;
    // the hero is the 60 s `outputTokensPerSec`, every session together (SPEED.md "Live"); `speeds` feed the
    // request median. Simulate one timed request from each session.
    const speeds: number[] = [];
    const parts = new Map<Harness, NonNullable<LiveStats["outputByHarness"]>[number]>();
    for (const s of idle ? [] : sessionsIn(now - 5 * 60_000, now)) {
      active++;
      const def = MODEL_BY_ID[s.models[0]];
      speeds.push((def?.tps ?? 60) * (0.9 + 0.2 * ((Math.abs(hash(s.id)) % 100) / 100)));
      // each live session spends ~40-70% of the time generating
      const t = now / 1000;
      const duty = 0.55 + 0.35 * Math.sin(t / 3.1 + hash(s.id)) * Math.sin(t / 7.7);
      const rate = (def?.tps ?? 60) * Math.max(0, duty);
      tps += rate;
      const row = parts.get(s.harness) ?? { harness: s.harness, sessions: 0, outputTokens: 0, lastOutputMs: now - 2_000 };
      row.sessions++;
      row.outputTokens += rate * 60;
      parts.set(s.harness, row);
    }
    // "tools": the agents are in tools / tests, nothing came out in 60 s but plenty in 5 min (0.15.0);
    // "stalled": nothing in 5 min either (the hero still reads 0 while sessions run)
    // and every 45 s, 12 s where every session is in a tool: the speedometer reads 0 with sessions running
    const lull = Math.floor(now / 1000) % 45 < 12;
    const quiet = mockActivity() === "tools" || mockActivity() === "stalled" || lull;
    const series = tpsSeries(now, Math.max(0, tps), active);
    series.fill(quiet ? 0 : tps, -2);
    if (mockActivity() === "stalled") series.fill(0, -10);
    return {
      tsMs: now,
      outputTokensPerSec: quiet ? 0 : Math.max(0, tps),
      outputByHarness: quiet ? [] : [...parts.values()],
      recentOutputTokensPerSec: active && mockActivity() !== "stalled" ? Math.max(1, tps * 0.72) : null,
      sessionOutputTokensPerSec: speeds.length && mockActivity() !== "stalled" ? median(speeds) : null,
      tokensPerSecSeries: series,
      activeSessions: active,
      ...roundPriced(gaps),
      todayCostUsd: cost,
      todayTokens: Math.round(tok),
      lastEventMs: active ? now - Math.floor(Math.random() * 3500) : now - 40 * 60_000,
      tightestQuota: tightest(now, quotaOpts()),
    };
  },
  getHeatmap: ({ year, scope }) => delay(withScope(scope, () => withProfile(year, heatmap(year), profileHeatmap))),
  getRhythm: ({ range, scope }) => delay(withScope(scope, () => withProfile(new Date(range.fromMs).getFullYear(), rhythm(range, Date.now()), profileRhythm))),
  // payback is per subscription already: these two ignore scope.subscription (0.17.0)
  // 0.27.0 quota share (QUOTA-SHARE.md): weighted $ ÷ a fixed budget per window, from the same slices
  getQuotaShares: ({ range, group, scope }) => delay(withScope(scope, () => mockQuotaShares(range, group, Date.now())), 60),
  getQuotaWeights: () => delay(mockQuotaWeights(), 40),
  getSubscriptionRoi: async ({ range, scope }) => withScope(devicesOnly(scope), () => loadSettings().subscriptions.map((sub) => roi(sub, range, Date.now()))),
  getSubscriptionHistory: ({ cycles, scope }) => delay(withScope(devicesOnly(scope), () => subscriptionHistory(cycles, Date.now())), 120),
  getDetectedPlans: async () => detectedPlans(),
  getYearWrapped: async ({ year, refresh }) => {
    // 0.26.2: the database part answers at once; the transcript scan runs in the background (B77) and
    // `wrapped://updated` delivers the full report when it is done
    const range = { fromMs: new Date(year, 0, 1).getTime(), toMs: new Date(year + 1, 0, 1).getTime() };
    const w = applyProfile(mockYearWrapped(year, recap(range, "year", Date.now()), wrappedAgent(year)), currentProfile());
    profiled.set(year, w);
    if (refresh || !scanned.has(year)) {
      scanned.add(year);
      scanEnds.set(year, Date.now() + MOCK_SCAN_MS);
      setTimeout(() => {
        scanEnds.delete(year);
        bus.wrappedUpdated.forEach((f) => f(w));
      }, MOCK_SCAN_MS);
    }
    return delay(scanEnds.has(year) ? transcriptsPending(w) : w, 250);
  },
  // slow enough to see the pending state (the real command takes ~1 s once Wrapped was opened); while the transcript
  // scan runs it fails with "still scanning", like B77
  getWrappedAgentPrompt: async ({ year, language }) => {
    if (scanEnds.has(year)) {
      await delay(null, 400);
      throw new Error("wrapped transcript scan still running");
    }
    return delay(mockAgentPrompt(year, language), 1800);
  },
  importWrappedAgent: async ({ year, json }) => {
    // json == null → "read the result file": in the mock, pretend the agent wrote the sample
    const lang = loadSettings().language;
    return saveAgent(year, json ? parseAgentJson(json) : mockAgentResult(lang));
  },
  clearYearWrapped: async ({ year }) => {
    localStorage.removeItem(WRAP_KEY(year));
    scanned.delete(year);
  },
  getRecap: ({ range, period, scope }) => delay(withScope(scope, () => recap(range, period, Date.now())), 260),
  getSyncStatus: async () => syncStatus(),
  syncNow: () => delay(syncStatus(), 800),
  getSettings: async () => loadSettings(),
  getDesktopStatus: async () => {
    const s = loadSettings();
    return { activeHotkey: s.widgetHotkey || null, hotkeyFailed: false, hotkeyUnsupported: false, activeStartup: s.launchOnStartup, startupFailed: false };
  },
  retryDesktopSettings: async () => {},
  setSettings: async ({ settings, base }) => {
    const current = loadSettings();
    if (base && JSON.stringify(base) !== JSON.stringify(current)) throw new Error("settings_conflict");
    const before = current.sync;
    localStorage.setItem("tokencup.mock.settings", JSON.stringify(settings));
    bus.settings.forEach((f) => f(settings));
    if (before?.enabled !== settings.sync?.enabled || before?.deviceName !== settings.sync?.deviceName) devicesChanged();
    return settings;
  },
  // multi-device sync (contract 0.13.0)
  getDevices: () => delay(deviceList(loadSettings().sync), 40),
  startPairing: () => delay(startPairing(), 200),
  cancelPairing: async () => cancelPairing(),
  pairDevice: async (a) => {
    await new Promise((r) => setTimeout(r, 900));
    const d = pairDevice(a, loadSettings().sync);
    devicesChanged();
    return d;
  },
  unpairDevice: async ({ id }) => {
    const ok = unpairDevice(id);
    devicesChanged();
    return ok;
  },
  addDeviceAddress: async ({ address }) => {
    await new Promise((r) => setTimeout(r, 700));
    const d = addDeviceAddress(address, loadSettings().sync);
    devicesChanged();
    return d;
  },
  // history sources (contract 0.16.0)
  getHistorySources: () => delay(historySources(), 60),
  getCodexCollection: async () => localStorage.getItem("tokencup.mock.codexCollection") === "on" ? "on" : "off",
  setCodexCollection: async ({ enabled }) => {
    localStorage.setItem("tokencup.mock.codexCollection", enabled ? "on" : "off");
    return enabled ? "on" : "off";
  },
  getClaudeCollection: async () => localStorage.getItem("tokencup.mock.claudeCollection") === "on" ? "on" : "off",
  setClaudeCollection: async ({ enabled }) => {
    localStorage.setItem("tokencup.mock.claudeCollection", enabled ? "on" : "off");
    return enabled ? "on" : "off";
  },
  setHistorySourceEnabled: async ({ id, enabled }) => {
    const list = setHistoryEnabled(id, enabled);
    // cc-switch: its switch is readCcSwitch too (providers + history), kept in step like the backend
    if (id === "cc-switch" && loadSettings().readCcSwitch !== enabled) {
      const settings = { ...loadSettings(), readCcSwitch: enabled };
      localStorage.setItem("tokencup.mock.settings", JSON.stringify(settings));
      bus.settings.forEach((f) => f(settings));
    }
    queueMicrotask(() => {
      bus.history.forEach((f) => f(list));
      bus.usage.forEach((f) => f({ tsMs: Date.now(), newEvents: 0, harnesses: [] }));
    });
    return list;
  },
  onHistoryUpdated: async (cb) => {
    bus.history.add(cb);
    return () => bus.history.delete(cb);
  },
  onDevicesChanged: async (cb) => {
    bus.devices.add(cb);
    return () => bus.devices.delete(cb);
  },
  // browser preview: the widget draws an in-page stand-in for the native menu
  showWidgetMenu: async () => {
    window.dispatchEvent(new CustomEvent("tokencup:widget-menu"));
  },
  showWidget: async () => {
    const existed = previewWidget && !previewWidget.closed;
    if (!existed) {
      previewWidget = window.open("/widget?preview=1", "tokencup-widget", "width=420,height=430");
      if (!previewWidget) throw new Error("Preview blocked");
    }
    try {
      previewWidget?.focus();
      await setPreviewVisibility(true);
    } catch (error) {
      if (!existed) previewWidget?.close();
      throw error;
    }
  },
  hideWidget: async () => {
    await setPreviewVisibility(false);
    if (location.pathname.startsWith("/widget")) window.close();
    else previewWidget?.close();
    previewWidget = null;
  },
  // the browser preview sizes its cards itself (Widget, non-native)
  fitWidget: async () => {},
  openMainWindow: async (a) => {
    if (a?.path) mockNavigateMain(a.path);
    if (location.pathname.startsWith("/widget")) window.open(a?.path ?? "/", "tokencup-main");
  },
  savePng: async ({ dataUrl, suggestedName }) => {
    const a = document.createElement("a");
    a.href = dataUrl;
    a.download = suggestedName;
    a.click();
    return suggestedName;
  },
  // `wrapped://updated` (0.26.2): the mock background transcript scan finished
  onWrappedUpdated: async (cb) => {
    bus.wrappedUpdated.add(cb);
    return () => void bus.wrappedUpdated.delete(cb);
  },
  onWrappedAgentImported: async (cb) => {
    bus.wrapped.add(cb);
    return () => bus.wrapped.delete(cb);
  },
  onUsageUpdated: async (cb) => {
    bus.usage.add(cb);
    return () => bus.usage.delete(cb);
  },
  onQuotaUpdated: async (cb) => {
    bus.quota.add(cb);
    return () => bus.quota.delete(cb);
  },
  onQuotaSharesUpdated: async (cb) => {
    bus.quotaShares.add(cb);
    return () => bus.quotaShares.delete(cb);
  },
  onSettingsChanged: async (cb) => {
    bus.settings.add(cb);
    return () => bus.settings.delete(cb);
  },
  getLiveSessions: async () => liveSessions(Date.now()),
  onSessionsLive: async (cb) => {
    const id = setInterval(() => cb(liveSessions(Date.now())), 2000);
    return () => clearInterval(id);
  },
  getProviders: () => delay(providerList(loadSettings().readCcSwitch)),
  saveProvider: async ({ provider }) => saveProvider(provider),
  deleteProvider: async ({ id }) => deleteProvider(id),
  setProviderQuota: async ({ id, enabled }) => {
    const p = setProviderQuota(id, enabled);
    bus.quota.forEach((f) => f());
    return p;
  },
  getResources: async () => mockResources(),
  syncProviders: async ({ ids }) => {
    await new Promise((r) => setTimeout(r, 900));
    const out = syncProviders(ids, loadSettings().readCcSwitch);
    bus.quota.forEach((f) => f());
    return out;
  },
  // the widget window (another browser window in pnpm dev) asks the main one to route
  onNavigate: async (cb) => {
    const ch = new BroadcastChannel("tokencup.navigate");
    ch.onmessage = (e) => typeof e.data === "string" && cb(e.data);
    return () => ch.close();
  },
};

/** Mock of the backend's `app://navigate` (sent from the widget's "设置…"). */
export function mockNavigateMain(path: string) {
  const ch = new BroadcastChannel("tokencup.navigate");
  ch.postMessage(path);
  ch.close();
}

function sessions(query: SessionQuery): SessionSummary[] {
  const now = Date.now();
  const r = query.range ?? { fromMs: now - 30 * DAY, toMs: now + DAY };
  const q = query.search?.toLowerCase().trim() ?? "";
  const base = sessionsIn(r.fromMs, Math.min(r.toMs, now))
    .filter((s) => s.start < now)
    .filter((s) => !query.harness || s.harness === query.harness)
    .filter((s) => !query.projectId || projectOf(s)?.id === canonicalId(query.projectId))
    .map((s) => summarize(s, now));
  if (query.groupByTask) {
    const grouped = sortSessionSummaries(
      groupSessionSummaries(base, {
        search: q || null,
        sessionId: query.sessionId ?? null,
      }),
      query.sort,
    );
    return grouped.slice(query.offset, query.offset + query.limit);
  }
  const rows = sortSessionSummaries(
    base
      .filter((s) => query.sessionId == null || s.sessionId === query.sessionId)
      .filter((s) => !q || nodeMatchesQuery(s, q)),
    query.sort,
  );
  return rows.slice(query.offset, query.offset + query.limit);
}

function heatmap(year: number): HeatmapCell[] {
  const now = Date.now();
  const out: HeatmapCell[] = [];
  for (let d = new Date(year, 0, 1).getTime(); d < new Date(year + 1, 0, 1).getTime() && d < now; d = startOfDay(d + DAY + HOUR)) {
    let cost = 0,
      tok = 0,
      req = 0;
    eachSlice(d, d + DAY, now, (_s, sl, k) => {
      cost += sl.cost * k;
      tok += totalTokens(sl.tokens) * k;
      req += sl.requests * k;
    });
    if (req > 0) out.push({ date: isoDate(d), costUsd: cost, tokens: Math.round(tok), requests: Math.round(req) });
  }
  return out;
}

function isoDate(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

function rhythm(range: TimeRange, now: number): RhythmCell[] {
  const cells: RhythmCell[] = [];
  for (let w = 0; w < 7; w++) for (let h = 0; h < 24; h++) cells.push({ weekday: w, hour: h, requests: 0, costUsd: 0 });
  eachSlice(range.fromMs, range.toMs, now, (_s, sl, k, a) => {
    const d = new Date(a);
    const c = cells[((d.getDay() + 6) % 7) * 24 + d.getHours()];
    c.requests += sl.requests * k;
    c.costUsd += sl.cost * k;
  });
  return cells.map((c) => ({ ...c, requests: Math.round(c.requests) }));
}

/** `?firstSync` in the URL simulates a first launch: 25 s of syncing with counts ramping up. */
const FIRST_SYNC_UNTIL = location.search.includes("firstSync") ? BOOT + 25_000 : 0;

function syncStatus(): SyncStatus {
  const now = Date.now();
  const first = now < FIRST_SYNC_UNTIL;
  const ramp = first ? Math.min(1, (now - BOOT) / 25_000) : 1;
  const src = (harness: Harness, detected: boolean, events: number) => ({
    harness,
    detected,
    lastSyncMs: detected && !first ? now - ((now - BOOT) % 90_000) : null,
    eventsTotal: detected ? Math.round((events + Math.floor((now - BOOT) / 4000)) * ramp) : 0,
    lastError: null,
  });
  return {
    syncing: first,
    sources: [
      src("claude", true, 182_440),
      src("codex", true, 61_208),
      src("antigravity", true, 23_914),
      src("kimi", true, 9_702),
      src("copilot", true, 4_118),
      src("qoder", true, 2_906),
      src("dsh", true, 3_377),
      ...ALL_HARNESSES.filter((h) => !["claude", "codex", "antigravity", "kimi", "copilot", "qoder", "dsh"].includes(h)).map((h) => src(h, false, 0)),
    ],
  };
}

// ── subscriptions ───────────────────────────────────────────────────────────
const CYCLE_DAYS = 30.44;

function covers(sub: Subscription, s: MockSession, model: string): boolean {
  if (!sub.harnesses.includes(s.harness)) return false;
  const m = model.toLowerCase();
  return sub.modelPrefixes.length === 0 || sub.modelPrefixes.some((p) => m.startsWith(p.toLowerCase()));
}

/**
 * 10 minutes of tok/s in 30 s buckets, oldest first. Lumpy on purpose: the backend counts tokens when a
 * response completes, so buckets jump between bursts and near-zero. Stable per bucket (hash of its index).
 */
function tpsSeries(now: number, current: number, active: number): number[] {
  const bucket = Math.floor(now / 30_000);
  const out: number[] = [];
  for (let i = 19; i >= 1; i--) {
    const b = bucket - i;
    if (!active) {
      out.push(0);
      continue;
    }
    const h = hash(`tps:${b}`) % 1000 / 1000;
    const wave = 0.6 + 0.4 * Math.sin(b / 3.3);
    out.push(h < 0.18 ? 0 : Math.round(current * wave * (0.4 + h * 1.4)));
  }
  out.push(Math.round(current));
  return out;
}

let lastResourcesCall = 0;

/** 0.8.1 harness resources (RESOURCES.md) — a plausible machine, mock only. Like the backend, the first
 * call after a pause (> 30 s) has no CPU yet: `cpuReady` false and CPU fields 0. */
function mockResources(): ResourceSnapshot {
  const now = Date.now();
  const cpuReady = now - lastResourcesCall < 30_000;
  lastResourcesCall = now;
  const j = (x: number) => Math.round(x * (0.85 + 0.3 * Math.abs(Math.sin(now / 7000 + x))) * 10) / 10;
  const GB = 1024 ** 3;
  const harnesses: ResourceSnapshot["harnesses"] = [
    { harness: "claude", variant: null, processes: 3, cpuPercent: j(4.2), memoryBytes: 1.4 * GB, childProcesses: 7, childCpuPercent: j(9.5), childMemoryBytes: 2.1 * GB },
    { harness: "claude", variant: "Claude 桌面版", processes: 1, cpuPercent: j(1.1), memoryBytes: 0.6 * GB, childProcesses: 2, childCpuPercent: j(0.4), childMemoryBytes: 0.3 * GB },
    { harness: "codex", variant: null, processes: 1, cpuPercent: j(2.3), memoryBytes: 0.4 * GB, childProcesses: 3, childCpuPercent: j(5.1), childMemoryBytes: 0.9 * GB },
    { harness: "antigravity", variant: null, processes: 1, cpuPercent: j(3.0), memoryBytes: 1.1 * GB, childProcesses: 4, childCpuPercent: j(1.2), childMemoryBytes: 0.5 * GB },
  ].map(
    (r) =>
      ({
        ...r,
        cpuPercent: cpuReady ? r.cpuPercent : 0,
        childCpuPercent: cpuReady ? r.childCpuPercent : 0,
        memoryBytes: Math.round(r.memoryBytes),
        childMemoryBytes: Math.round(r.childMemoryBytes),
      }) as ResourceSnapshot["harnesses"][number],
  );
  harnesses.sort((a, b) => b.cpuPercent + b.childCpuPercent - (a.cpuPercent + a.childCpuPercent));
  return {
    tsMs: now,
    cpuReady,
    harnesses,
    totalCpuPercent: Math.round(harnesses.reduce((s, r) => s + r.cpuPercent + r.childCpuPercent, 0) * 10) / 10,
    totalMemoryBytes: harnesses.reduce((s, r) => s + r.memoryBytes + r.childMemoryBytes, 0),
    appCpuPercent: cpuReady ? 0.3 : 0,
    appMemoryBytes: Math.round(0.18 * GB),
    // 0.24.0: the WebView2 share of the two above, about 70 %
    appUiCpuPercent: cpuReady ? 0.2 : 0,
    appUiMemoryBytes: Math.round(0.7 * 0.18 * GB),
    cpuCount: 16,
  };
}

function roi(sub: Subscription, range: TimeRange, now: number, fullCycle = false): SubscriptionRoi {
  const total = acc();
  const byModel = new Map<string, Acc>();
  eachSlice(range.fromMs, range.toMs, now, (s, sl, k, _a, b) => {
    if (!covers(sub, s, sl.model)) return;
    bump(new Map([["t", total]]), "t", s, sl, k, b);
    bump(byModel, sl.model, s, sl, k, b, s.harness);
  });
  const len = range.toMs - range.fromMs;
  const price = fullCycle ? sub.monthlyUsd : (sub.monthlyUsd * len) / (CYCLE_DAYS * DAY);
  const inProgress = range.toMs > now && range.fromMs <= now;
  const elapsed = Math.max(HOUR, now - range.fromMs);
  const claude = sub.harnesses.includes("claude");
  const switchAt = now - 95 * DAY;
  return {
    subscription: sub,
    range,
    inProgress,
    apiEquivalentUsd: total.cost,
    priceUsd: price,
    multiple: price > 0 ? total.cost / price : 0,
    projectedApiEquivalentUsd: inProgress ? (total.cost * len) / elapsed : null,
    byModel: toBreakdown(byModel, (k) => k, 6),
    tokens: roundTokens(total.tokens),
    requests: Math.round(total.requests),
    // contract 0.12.1: the Claude plan went Max 5x → Max 20x ~95 days ago, inside one cycle
    plan: claude ? (range.toMs <= switchAt ? "max_5x" : "max_20x") : null,
    planChangedMs: claude && range.fromMs <= switchAt && switchAt < range.toMs ? switchAt : null,
  };
}

function cycleRange(billingDay: number, now: number, back: number): TimeRange {
  const d = new Date(now);
  let y = d.getFullYear(),
    m = d.getMonth();
  if (new Date(y, m, billingDay).getTime() > now) m -= 1;
  return { fromMs: new Date(y, m - back, billingDay).getTime(), toMs: new Date(y, m - back + 1, billingDay).getTime() };
}

function subscriptionHistory(cycles: number, now: number): SubscriptionRoi[] {
  const out: SubscriptionRoi[] = [];
  for (const sub of loadSettings().subscriptions) {
    for (let i = 0; i < cycles; i++) {
      const r = cycleRange(sub.billingDay, now, i);
      if (sub.sinceMs != null && r.toMs <= sub.sinceMs) break;
      out.push(roi(sub, r, now, true));
    }
  }
  return out.sort((a, b) => b.range.fromMs - a.range.fromMs);
}

const PLAN_PRICES: Record<string, Omit<Subscription, "id" | "billingDay" | "sinceMs">> = {
  max_20x: { harnesses: ["claude"], modelPrefixes: ["claude-"], label: "Claude Max 20x", monthlyUsd: 200 },
  pro: { harnesses: ["codex"], modelPrefixes: ["gpt-"], label: "ChatGPT Pro", monthlyUsd: 200 },
  ai_pro: { harnesses: ["antigravity"], modelPrefixes: ["gemini-"], label: "Google AI Pro", monthlyUsd: 19.99 },
  allegretto: { harnesses: ["kimi"], modelPrefixes: [], label: "Kimi Code Allegretto", monthlyUsd: 19 },
};

function detectedPlans(): DetectedPlan[] {
  const subs = loadSettings().subscriptions;
  return quotaViews().flatMap((v): DetectedPlan[] => {
    const plan = v.snapshot.plan;
    if (!plan) return [];
    const base = PLAN_PRICES[plan] ?? { harnesses: [v.snapshot.harness], modelPrefixes: [], label: v.snapshot.accountLabel ?? plan, monthlyUsd: 0 };
    return [
      {
        harness: v.snapshot.harness,
        plan,
        accountLabel: v.snapshot.accountLabel,
        suggestion: { ...base, id: `sub-${v.snapshot.harness}-${plan}`, billingDay: new Date().getDate() > 28 ? 28 : new Date().getDate(), sinceMs: null },
        alreadyConfigured: subs.some((s) => s.harnesses.includes(v.snapshot.harness)),
      },
    ];
  }).filter((d, i, all) => all.findIndex((x) => x.suggestion.id === d.suggestion.id) === i); // one per plan, like the backend
}

// ── recap ───────────────────────────────────────────────────────────────────
const PERSONAS = {
  night_owl: { title: "Night Owl", description: "A large share of your requests comes in late at night." },
  weekend_warrior: { title: "Weekend Warrior", description: "Saturday and Sunday are big coding days for you." },
  polyglot: { title: "Polyglot", description: "You put several coding harnesses to work." },
  architect: { title: "Architect", description: "You use coding harnesses at your own pace." },
};

function recap(range: TimeRange, period: RecapPeriod, now: number): RecapReport {
  const end = Math.min(range.toMs, Math.max(now, range.fromMs));
  const ov = overview(range, now);
  const len = range.toMs - range.fromMs;
  // compare like with like: the same elapsed span of the previous period
  const prev = overview({ fromMs: range.fromMs - len, toMs: range.fromMs - len + (end - range.fromMs) }, now);
  const pct = (a: number, b: number) => (b > 0 ? ((a - b) / b) * 100 : null);
  const days = new Map<string, { cost: number; tok: number; req: number }>();
  let latest: { ms: number; minutes: number; project: string } | null = null;
  let first: number | null = null;
  const tools = new Map<string, number>();
  const seen = new Set<string>();
  eachSlice(range.fromMs, range.toMs, now, (s, sl, k, a) => {
    const key = isoDate(a);
    const d = days.get(key) ?? { cost: 0, tok: 0, req: 0 };
    d.cost += sl.cost * k;
    d.tok += totalTokens(sl.tokens) * k;
    d.req += sl.requests * k;
    days.set(key, d);
    first = first == null ? a : Math.min(first, a);
    s.tools.forEach((t, i) => tools.set(t, (tools.get(t) ?? 0) + (sl.toolCalls * k) / (i + 1)));
    if (!seen.has(s.id)) {
      seen.add(s.id);
      const e = new Date(Math.min(s.end, now));
      const h = e.getHours();
      const minutes = h < 6 ? (h + 24 - 18) * 60 + e.getMinutes() : h >= 18 ? (h - 18) * 60 + e.getMinutes() : -1;
      if (minutes >= 0 && (!latest || minutes > latest.minutes)) latest = { ms: e.getTime(), minutes, project: projectOf(s)?.name ?? "—" };
    }
  });
  const keys = [...days.keys()].sort();
  let streak = 0,
    cur = 0,
    prevDay = 0;
  for (const k of keys) {
    const t = new Date(k + "T00:00:00").getTime();
    cur = prevDay && t - prevDay <= DAY + HOUR ? cur + 1 : 1;
    streak = Math.max(streak, cur);
    prevDay = t;
  }
  const busiest = [...days.entries()].sort((a, b) => b[1].cost - a[1].cost)[0];
  const ps = projects(range, now);
  const ms = modelStats(range, now);
  const longest = sessionsIn(range.fromMs, end)
    .filter((s) => s.start < now)
    .sort((a, b) => Math.min(b.end, now) - b.start - (Math.min(a.end, now) - a.start))[0];
  // series: hourly up to 48 h (daily recap), daily up to ~92 days, monthly beyond
  let series: SeriesPoint[] = [];
  if (isHourly(range)) {
    series = seriesOf(range, now);
  } else if (len <= 92 * DAY) {
    for (let t = range.fromMs; t < range.toMs; t = startOfDay(t + DAY + HOUR)) {
      const d = days.get(isoDate(t));
      series.push({ tsMs: t, costUsd: d?.cost ?? 0, tokens: Math.round(d?.tok ?? 0), requests: Math.round(d?.req ?? 0) });
    }
  } else {
    const s0 = new Date(range.fromMs);
    for (let m = new Date(s0.getFullYear(), s0.getMonth(), 1); m.getTime() < range.toMs; m = new Date(m.getFullYear(), m.getMonth() + 1, 1)) {
      const from = m.getTime();
      const to = new Date(m.getFullYear(), m.getMonth() + 1, 1).getTime();
      let cost = 0,
        tok = 0,
        req = 0;
      for (const [k, d] of days) {
        const t = new Date(k + "T00:00:00").getTime();
        if (t >= from && t < to) {
          cost += d.cost;
          tok += d.tok;
          req += d.req;
        }
      }
      series.push({ tsMs: from, costUsd: cost, tokens: Math.round(tok), requests: Math.round(req) });
    }
  }
  const rh = rhythm(range, now);
  const totalReq = rh.reduce((s, c) => s + c.requests, 0) || 1;
  const night = rh.filter((c) => c.hour >= 22 || c.hour < 5).reduce((s, c) => s + c.requests, 0) / totalReq;
  const weekend = rh.filter((c) => c.weekday >= 5).reduce((s, c) => s + c.requests, 0) / totalReq;
  const pid: keyof typeof PERSONAS = night > 0.24 ? "night_owl" : weekend > 0.36 ? "weekend_warrior" : ov.byHarness.length >= 4 ? "polyglot" : "architect";
  const subs = loadSettings().subscriptions
    .filter((s) => s.sinceMs == null || s.sinceMs < range.toMs)
    .reduce((sum, s) => sum + (s.monthlyUsd * (end - range.fromMs)) / (CYCLE_DAYS * DAY), 0);
  const L = latest as { ms: number; minutes: number; project: string } | null;
  const tot = totalTokens(ov.tokens);
  return {
    period,
    range,
    vsPrevious: { costPct: pct(ov.costUsd, prev.costUsd), tokensPct: pct(tot, totalTokens(prev.tokens)), requestsPct: pct(ov.requests, prev.requests) },
    tokens: ov.tokens,
    costUsd: ov.costUsd,
    subscriptionUsd: subs,
    requests: ov.requests,
    sessions: ov.sessions,
    projects: ov.activeProjects,
    activeDays: days.size,
    longestStreakDays: streak,
    firstEventMs: first,
    busiestDay: busiest ? { date: busiest[0], costUsd: busiest[1].cost, tokens: Math.round(busiest[1].tok), requests: Math.round(busiest[1].req) } : null,
    latestNightMs: L?.ms ?? null,
    latestNightProject: L?.project ?? null,
    favoriteModel: ov.byModel[0]?.key ?? null,
    fastestModel: [...ms].sort((a, b) => (b.outputTokensPerSec ?? 0) - (a.outputTokensPerSec ?? 0))[0]?.model ?? null,
    topProject: ps[0] ?? null,
    longestSession: longest ? summarize(longest, now) : null,
    topTools: [...tools.entries()].sort((a, b) => b[1] - a[1]).slice(0, 8).map(([name, count]) => ({ name, count: Math.round(count) })),
    byHarness: ov.byHarness,
    byModel: ov.byModel,
    series,
    rhythm: rh,
    persona: { id: pid, ...PERSONAS[pid] },
    tokenEquivalence: tot >= 1_400_000 ? `≈ ${(tot / 1_400_000).toFixed(tot < 14_000_000 ? 1 : 0)} Harry Potter series` : null,
  };
}

/**
 * Mock of B16 (docs/design/LIVE-SESSIONS.md): a few sessions cycling through
 * running → waiting_input → running → waiting_approval, one idle, one that ends
 * ~2.5 min after launch. Deterministic in time so timers count smoothly.
 */
const LIVE_PHASES: Array<[LiveSession["activity"], number]> = [
  ["running", 95_000],
  ["waiting_input", 70_000],
  ["running", 140_000],
  ["waiting_approval", 45_000],
  ["running", 60_000],
  ["waiting_input", 380_000],
];
const LIVE_CYCLE = LIVE_PHASES.reduce((n, [, d]) => n + d, 0);
let livePicks: MockSession[] | null = null;
/** Same id as the session's row (as the backend does), except the last pick: a session the usage sync hasn't read
 *  yet (no row in get_sessions), so the Sessions page's live-only detail has something to show in `pnpm dev`. */
const liveId = (s: MockSession, i: number) => (livePicks && i === livePicks.length - 1 ? `unsynced-${s.id}` : s.id);

function liveSessions(now: number): LiveSession[] {
  if (!livePicks) {
    const seen = new Set<string>();
    livePicks = sessionsIn(BOOT - 3 * DAY, BOOT)
      .sort((x, y) => y.end - x.end)
      .filter((s) => (seen.has(s.project) ? false : (seen.add(s.project), true)))
      .slice(0, 5);
  }
  if (mockActivity() === "idle") {
    // nothing happened for half an hour: every session idle, caches long expired
    const since = now - 30 * 60_000;
    return livePicks.map((s, i) => ({
      harness: s.harness, sessionId: liveId(s, i), projectId: projectOf(s)?.id ?? null, projectName: projectOf(s)?.name ?? null, cwd: s.cwd, title: s.title,
      model: s.models[0] ?? null, startedMs: since - 3_600_000, activity: "idle", activitySinceMs: since, lastEventMs: since, turnStartedMs: null, turnOutputTokens: 0, endedMs: null,
    }));
  }
  return livePicks.flatMap((s, i): LiveSession[] => {
    const h = hash(s.id);
    // 0.9.0 detail: Claude has exact state + prompt cache; Codex has effort; others leave them unknown
    const claude = s.harness === "claude";
    const window = claude ? (h % 3 === 0 ? 1_000_000 : 200_000) : s.harness === "codex" ? 272_000 : null;
    const detail = (lastEventMs: number) => ({
      activityExact: claude ? true : null,
      contextWindow: window,
      contextTokens: window ? Math.round(window * (0.12 + (h % 70) / 100)) : null,
      cacheExpiresMs: claude ? lastEventMs + (h % 5 === 0 ? 60 : 5) * 60_000 : null,
      reasoningEffort: s.harness === "codex" ? ["medium", "high", "xhigh"][h % 3] : claude && h % 2 === 0 ? "high" : null,
    });
    const base = {
      harness: s.harness,
      sessionId: liveId(s, i),
      projectId: projectOf(s)?.id ?? null,
      projectName: projectOf(s)?.name ?? null,
      cwd: s.cwd,
      title: s.title,
      model: s.models[0] ?? null,
      startedMs: BOOT - (20 + (h % 90)) * 60_000,
    };
    if (i === 3) {
      const since = BOOT - 41 * 60_000;
      return [{ ...base, ...detail(since), activity: "idle", activitySinceMs: since, lastEventMs: since, turnStartedMs: null, turnOutputTokens: 0, endedMs: null }];
    }
    if (i === 4) {
      const endedMs = BOOT + 150_000;
      if (now > endedMs + 10 * 60_000) return [];
      if (now >= endedMs) return [{ ...base, ...detail(endedMs), activity: "ended", activitySinceMs: endedMs, lastEventMs: endedMs, turnStartedMs: null, turnOutputTokens: 0, endedMs }];
      const since = BOOT - 50_000;
      return [{ ...base, ...detail(now - 2_000), activity: "running", activitySinceMs: since, lastEventMs: now - 2_000, turnStartedMs: since, turnOutputTokens: Math.round((now - since) / 1000) * 41, endedMs: null }];
    }
    // phase offset per session so they don't move in lockstep
    // start offsets so a fresh load shows running, waiting-for-you and maybe-awaiting-approval at once
    let t = (now - BOOT + [20_000, 110_000, 320_000][i]) % LIVE_CYCLE;
    let k = 0;
    while (t >= LIVE_PHASES[k][1]) t -= LIVE_PHASES[k++][1];
    const [activity] = LIVE_PHASES[k];
    const since = now - t;
    const running = activity === "running";
    const lastEventMs = running ? now - (h % 4) * 1000 : since;
    return [
      {
        ...base,
        ...detail(lastEventMs),
        activity,
        activitySinceMs: since,
        lastEventMs,
        turnStartedMs: running || activity === "waiting_approval" ? since - (activity === "waiting_approval" ? 30_000 : 0) : null,
        turnOutputTokens: running ? Math.round(t / 1000) * (25 + (h % 40)) : 0,
        endedMs: null,
      },
    ];
  });
}
