/**
 * Deterministic synthetic usage. Everything derives from a list of sessions per
 * local day, each split into hourly slices, so every view (overview, projects,
 * sessions, model stats, heatmap, wrapped) is mutually consistent. Slices that
 * overlap "now" are clipped proportionally, so today's numbers grow every
 * second without any stored state.
 */
import type { Harness, SessionKind, TokenCounts } from "@tokencup/contract";
import { DAY, HOUR, startOfDay, dayStart as localDay } from "@/lib/range";
import { HARNESS_MODELS, HOUR_WEIGHT, MOCK_LARGE, MODEL_BY_ID, PROFILE, PROJECTS, TITLES, WEEKDAY_FACTOR, type Price } from "./catalog";

// ── seeded random ────────────────────────────────────────────────────────────
export function hash(s: string | number): number {
  let h = 2166136261 ^ 0;
  const str = String(s);
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

export function rng(seed: number) {
  let a = seed || 1;
  return () => {
    a |= 0;
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function pick<T>(r: () => number, items: [T, number][]): T {
  const total = items.reduce((s, [, w]) => s + w, 0);
  let x = r() * total;
  for (const [v, w] of items) {
    x -= w;
    if (x <= 0) return v;
  }
  return items[items.length - 1][0];
}

const jitter = (r: () => number, v: number, amt = 0.4) => v * (1 - amt + r() * amt * 2);

// ── types ────────────────────────────────────────────────────────────────────
export interface Slice {
  from: number;
  to: number;
  model: string;
  requests: number;
  tokens: TokenCounts;
  cost: number;
  toolCalls: number;
  errors: number;
}

export interface MockSession {
  id: string;
  harness: Harness;
  /** catalog project root (generator-internal; the UI only sees cwd → projectId) */
  project: string;
  /** raw working directory, as a harness would log it */
  cwd: string | null;
  branch: string | null;
  title: string;
  start: number;
  end: number;
  models: string[];
  tools: string[];
  slices: Slice[];
  parentSessionId?: string;
  agentRole?: string;
  agentPath?: string;
  sessionKind?: SessionKind;
  efforts?: string[];
}

export const BOOT = Date.now();

// ── generation ──────────────────────────────────────────────────────────────
const zero = (): TokenCounts => ({ input: 0, output: 0, cacheRead: 0, cacheWrite: 0, cacheWrite1h: 0, reasoning: 0 });

export function addTokens(a: TokenCounts, b: TokenCounts, k = 1): TokenCounts {
  a.input += b.input * k;
  a.output += b.output * k;
  a.cacheRead += b.cacheRead * k;
  a.cacheWrite += b.cacheWrite * k;
  a.cacheWrite1h += b.cacheWrite1h * k;
  a.reasoning += b.reasoning * k;
  return a;
}
export const emptyTokens = zero;

function costOf(model: string, t: TokenCounts): number {
  const p = MODEL_BY_ID[model]?.price;
  if (!p) return 0;
  return (t.input * p.input + t.output * p.output + t.cacheRead * p.cacheRead + t.cacheWrite * p.cacheWrite + t.cacheWrite1h * p.cacheWrite * 1.6) / 1e6;
}

const byPath = new Map(PROJECTS.map((p) => [p.path, p]));
const projectWeights: [string, number][] = PROJECTS.map((p) => [p.path, p.weight]);

function buildSession(r: () => number, id: string, harness: Harness, project: string, start: number, end: number, modelHint?: string): MockSession {
  const prof = PROFILE[harness] ?? PROFILE.claude!;
  const picked = modelHint ?? pick(r, HARNESS_MODELS[harness] ?? [["claude-sonnet-5-5", 1]]);
  const mainModel = modelHint ? picked : newModel(id, harness, start) ?? picked;
  const models = [mainModel];
  // Claude sessions often spin up a cheaper sub-agent model.
  if (harness === "claude" && mainModel !== "claude-haiku-5-5" && r() < 0.45) models.push("claude-haiku-5-5");
  const rate = prof.reqPerHour[0] + r() * (prof.reqPerHour[1] - prof.reqPerHour[0]);
  const proj = byPath.get(project)!;
  const titles = TITLES[project] ?? TITLES.__unknown__;
  const slices: Slice[] = [];
  for (let h = Math.floor(start / HOUR) * HOUR; h < end; h += HOUR) {
    const from = Math.max(start, h);
    const to = Math.min(end, h + HOUR);
    const frac = (to - from) / HOUR;
    models.forEach((model, mi) => {
      const share = models.length === 1 ? 1 : mi === 0 ? 0.78 : 0.22;
      const req = jitter(r, rate * frac * share, 0.35);
      if (req < 0.05) return;
      const tk: TokenCounts = {
        input: jitter(r, prof.input) * req,
        output: jitter(r, prof.output) * req,
        cacheRead: jitter(r, prof.cacheRead, 0.3) * req,
        cacheWrite: jitter(r, prof.cacheWrite) * req,
        cacheWrite1h: jitter(r, prof.cacheWrite1h) * req,
        reasoning: jitter(r, prof.reasoning) * req,
      };
      if (mi > 0) {
        // sub-agents: smaller contexts
        tk.cacheRead *= 0.4;
        tk.cacheWrite *= 0.5;
      }
      slices.push({
        from,
        to,
        model,
        requests: req,
        tokens: tk,
        cost: costOf(model, tk),
        toolCalls: req * (0.6 + r() * 0.5),
        errors: req * (MODEL_BY_ID[model]?.errorRate ?? 0.01) * jitter(r, 1, 0.8),
      });
    });
  }
  // A random sort comparator consumes an engine-dependent number of draws.
  // Fisher–Yates keeps the next seeded session stable across reloads.
  const tools = [...prof.tools];
  for (let i = tools.length - 1; i > 0; i--) {
    const j = Math.floor(r() * (i + 1));
    [tools[i], tools[j]] = [tools[j], tools[i]];
  }
  tools.splice(3 + Math.floor(r() * 3));
  const branch = proj.branches.length ? proj.branches[Math.floor(r() * proj.branches.length)] : null;
  return {
    id,
    harness,
    project,
    cwd: cwdFor(id, harness, project, branch),
    branch,
    title: titles[Math.floor(r() * titles.length)],
    start,
    end,
    models,
    tools,
    slices,
  };
}

/**
 * Where a harness "was" for this session: usually the repo root, sometimes a
 * sub-folder, a git worktree (Claude's `.claude/worktrees/*`, external `-wt`
 * folders), a second clone, or a temp dir with no project at all.
 */
function cwdFor(id: string, harness: Harness, project: string, branch: string | null): string | null {
  const r = rng(hash("cwd" + id));
  const x = r();
  if (project === "__unknown__") return x < 0.3 ? null : `c:/users/dev/appdata/local/temp/scratch-${Math.floor(r() * 900 + 100)}`;
  const slug = (branch ?? "main").replace(/[^a-z0-9]+/gi, "-");
  const name = project.split("/").pop()!;
  const alt = CWD_VARIANTS[project];
  if (branch && branch !== "main" && x < 0.35) {
    if (harness === "claude") return `${project}/.claude/worktrees/${slug}-${Math.floor(r() * 9000 + 1000).toString(16)}`;
    if (harness === "codex") return `g:/${name}-wt/${slug}`;
  }
  if (alt && x > 1 - alt.share && (!alt.harness || alt.harness === harness)) return alt.cwd;
  if (x > 0.85 && SUBDIRS[project]) return `${project}/${SUBDIRS[project][Math.floor(r() * SUBDIRS[project].length)]}`;
  return project;
}

const SUBDIRS: Record<string, string[]> = {
  "g:/code/tokencup": ["apps/desktop", "crates/collector", "crates/store"],
  "d:/work/storefront": ["packages/editor", "packages/renderer"],
  "d:/work/atlas-api": ["services/auth"],
};

/** cwds that resolve to a *different* raw project until the user merges them. */
const CWD_VARIANTS: Record<string, { cwd: string; share: number; harness?: Harness }> = {
  // a fork cloned elsewhere — same name, different remote owner → "same_name" suggestion
  "d:/work/atlas-api": { cwd: "e:/forks/atlas-api", share: 0.3, harness: "codex" },
  // a non-git example folder with its own AGENTS.md inside the repo → "nested" suggestion
  "g:/code/motion-lab": { cwd: "g:/code/motion-lab/examples/thread-weave", share: 0.35 },
};

/** Day-level intensity with streaks and a few quiet days (no activity at all). */
function dayIntensity(dayStart: number): number {
  const r = rng(hash("day" + dayStart));
  const d = new Date(dayStart);
  const wd = (d.getDay() + 6) % 7;
  // a sparse start and a heavy end (the real shape of a year with agents): many days off early, usage grows steeply,
  // plus a "launch crunch" bump in November. December is about where it was before, so today's numbers stay put.
  const yearFrac = (d.getMonth() + d.getDate() / 31) / 12;
  if (r() < (yearFrac < 0.25 ? 0.5 : yearFrac < 0.5 ? 0.2 : 0.07)) return 0; // day off
  const growth = 0.06 + 1.35 * yearFrac ** 2.4;
  const crunch = d.getMonth() === 10 ? 1.25 : 1;
  return WEEKDAY_FACTOR[wd] * growth * crunch * (0.6 + r() * 0.8);
}

/** Since yesterday some sessions run on models the price table doesn't have yet (0.29.0, mock/prices.ts). */
function newModel(id: string, harness: Harness, start: number): string | null {
  if (start < localDay(BOOT, -1)) return null;
  if (harness === "codex") return hash("new" + id) % 2 === 0 ? "gpt-6.3-astra" : null;
  return harness === "claude" && hash("new" + id) % 3 === 0 ? "relay-coder-1" : null;
}

const dayCache = new Map<number, MockSession[]>();

/** A model's price changed (mock/prices.ts): its slices built so far get the new cost. */
export function repriceModel(model: string, price: Price) {
  MODEL_BY_ID[model].price = price;
  for (const day of dayCache.values()) for (const s of day) for (const sl of s.slices) if (sl.model === model) sl.cost = costOf(model, sl.tokens);
}

export function sessionsOfDay(dayStart: number): MockSession[] {
  const cached = dayCache.get(dayStart);
  if (cached) return cached;
  const r = rng(hash("sessions" + dayStart));
  const intensity = dayIntensity(dayStart);
  // perf runs: ~9× the sessions (about 5,000 over 40 days)
  const n = Math.round(intensity * (10 + r() * 8) * (MOCK_LARGE ? 9 : 1));
  const out: MockSession[] = [];
  const hourItems = HOUR_WEIGHT.map((w, h) => [h, w] as [number, number]);
  for (let i = 0; i < n; i++) {
    const hour = pick(r, hourItems);
    const start = dayStart + hour * HOUR + Math.floor(r() * 55) * 60_000;
    const dur = (8 + r() * r() * 200) * 60_000; // 8 min … ~3.5 h, skewed short
    const project = pick(r, projectWeights);
    const harness = pick(r, byPath.get(project)!.harness);
    out.push(buildSession(r, `${harness}-${dayStart.toString(36)}-${i}`, harness, project, start, start + dur));
  }
  // Two sessions that are live "right now" so the dashboard and widget feel alive.
  if (dayStart === startOfDay(BOOT)) {
    const lr = rng(hash("live"));
    out.push(buildSession(lr, "claude-live-01", "claude", "g:/code/tokencup", BOOT - 128 * 60_000, BOOT + 5 * HOUR, "claude-opus-5-5"));
    out.push(buildSession(lr, "codex-live-02", "codex", "d:/work/atlas-api", BOOT - 12 * 60_000, BOOT + 2 * HOUR, "gpt-6.3-astra"));
  }
  out.push(...renderSessions(dayStart));
  out.sort((a, b) => a.start - b.start);
  dayCache.set(dayStart, out);
  return out;
}

/**
 * Merge case (docs/design/PROJECT-MERGE.md): an Antigravity session in render-cli starts Codex runs in
 * throw-away worktrees `f:/render-worktrees/issue-*` (deleted afterwards, so each became its own small project),
 * plus a few sessions in an unrelated `d:/scratch/render-docs` (a weak "名称相近" candidate).
 */
export const RENDER_ISSUES: [string, number][] = [
  ["issue-101", 12],
  ["issue-102", 9],
  ["issue-103", 7],
  ["issue-104", 6],
  ["issue-105", 4],
  ["issue-106", 1],
];
const ISSUE_TITLES = ["fix: 下拉框选项错位", "导出结果为空时重试", "下载路径含中文时报错"];
function renderSessions(dayStart: number): MockSession[] {
  const ago = Math.round((startOfDay(BOOT) - dayStart) / DAY);
  if (ago < 1 || ago > 20) return [];
  const r = rng(hash("render" + dayStart));
  const out: MockSession[] = [];
  const issue = RENDER_ISSUES.find(([, d]) => d === ago)?.[0];
  if (issue || r() < 0.7) {
    const start = dayStart + 13 * HOUR + Math.floor(r() * 50) * 60_000;
    out.push(buildSession(r, `antigravity-render-${dayStart.toString(36)}`, "antigravity", "f:/render-cli", start, start + (2 + r()) * HOUR, "gemini-4-hydrogen-high"));
    if (issue)
      for (let k = 0; k < 2; k++) {
        const s0 = start + (20 + k * 55) * 60_000;
        const s = buildSession(r, `codex-render-${issue}-${k}`, "codex", "f:/render-cli", s0, s0 + (30 + r() * 15) * 60_000, "gpt-6.2-sol");
        out.push({ ...s, cwd: `f:/render-worktrees/${issue}`, branch: issue, title: ISSUE_TITLES[k % ISSUE_TITLES.length] });
      }
  }
  if (ago === 3 || ago === 8 || ago === 15) {
    const s0 = dayStart + 10 * HOUR;
    const s = buildSession(r, `claude-render-docs-${dayStart.toString(36)}`, "claude", "f:/render-cli", s0, s0 + 70 * 60_000, "claude-sonnet-5-5");
    out.push({ ...s, cwd: "d:/scratch/render-docs", branch: null, title: "整理 render 使用文档" });
  }
  return out;
}

/** Sessions of hidden projects are left out of every total and list (data is kept). */
let visible: (s: MockSession) => boolean = () => true;
export function setSessionFilter(f: (s: MockSession) => boolean) {
  visible = f;
}

/** Multi-device mock (devices.ts): sessions of unpaired devices or outside the device scope. Applies even with `all`. */
let onDevice: (s: MockSession) => boolean = () => true;
export function setDeviceFilter(f: (s: MockSession) => boolean) {
  onDevice = f;
}

/** Sessions overlapping [from, to). `all` includes hidden projects. */
export function sessionsIn(from: number, to: number, all = false): MockSession[] {
  const out: MockSession[] = [];
  // sessions can spill over midnight by a few hours
  for (let d = localDay(from, -1); d < to; d = localDay(d, 1)) {
    for (const s of sessionsOfDay(d)) if (s.start < to && s.end > from && (all || visible(s)) && onDevice(s)) out.push(s);
  }
  return out;
}

/**
 * Visit every slice's portion inside [from, min(to, now)), scaled
 * proportionally. `k` is the fraction of the slice that is inside.
 */
export function eachSlice(
  from: number,
  to: number,
  now: number,
  fn: (s: MockSession, sl: Slice, k: number, clipFrom: number, clipTo: number) => void,
  all = false,
) {
  const end = Math.min(to, now);
  if (end <= from) return;
  for (const s of sessionsIn(from, end, all)) {
    if (s.start >= now) continue;
    for (const sl of s.slices) {
      const a = Math.max(sl.from, from);
      const b = Math.min(sl.to, end);
      if (b <= a) continue;
      fn(s, sl, (b - a) / (sl.to - sl.from), a, b);
    }
  }
}
