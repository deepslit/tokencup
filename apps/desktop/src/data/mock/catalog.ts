import type { Harness } from "@tokencup/contract";

/** USD per 1M tokens. */
export interface Price {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
}

export interface ModelDef {
  id: string;
  harness: Harness[];
  price: Price;
  ttftMs: number;
  tps: number;
  errorRate: number;
  thumbsUp: number;
}

export const MODELS: ModelDef[] = [
  { id: "claude-opus-5-5", harness: ["claude"], price: { input: 5, output: 25, cacheRead: 0.5, cacheWrite: 6.25 }, ttftMs: 1450, tps: 100, errorRate: 0.008, thumbsUp: 0.91 },
  { id: "claude-sonnet-5-5", harness: ["claude", "antigravity"], price: { input: 3, output: 15, cacheRead: 0.3, cacheWrite: 3.75 }, ttftMs: 820, tps: 88, errorRate: 0.006, thumbsUp: 0.86 },
  { id: "claude-haiku-5-5", harness: ["claude"], price: { input: 1, output: 5, cacheRead: 0.1, cacheWrite: 1.25 }, ttftMs: 380, tps: 165, errorRate: 0.004, thumbsUp: 0.78 },
  { id: "gpt-6.2-sol", harness: ["codex"], price: { input: 2.5, output: 15, cacheRead: 0.25, cacheWrite: 0 }, ttftMs: 1900, tps: 50, errorRate: 0.012, thumbsUp: 0.88 },
  { id: "gpt-6.2-sol [Fast]", harness: ["codex"], price: { input: 2.5, output: 15, cacheRead: 0.25, cacheWrite: 0 }, ttftMs: 1500, tps: 81, errorRate: 0.012, thumbsUp: 0.88 },
  { id: "gpt-6.2-sol-mini", harness: ["codex"], price: { input: 0.6, output: 4.8, cacheRead: 0.06, cacheWrite: 0 }, ttftMs: 640, tps: 142, errorRate: 0.01, thumbsUp: 0.74 },
  { id: "gemini-4-hydrogen-high", harness: ["antigravity"], price: { input: 2, output: 12, cacheRead: 0.2, cacheWrite: 0 }, ttftMs: 2300, tps: 290, errorRate: 0.019, thumbsUp: 0.81 },
  { id: "gemini-4-flash", harness: ["antigravity"], price: { input: 0.3, output: 2.5, cacheRead: 0.03, cacheWrite: 0 }, ttftMs: 420, tps: 380, errorRate: 0.014, thumbsUp: 0.69 },
  { id: "glm-5", harness: ["claude"], price: { input: 0.8, output: 3.2, cacheRead: 0.16, cacheWrite: 0 }, ttftMs: 1050, tps: 70, errorRate: 0.015, thumbsUp: 0.75 },
  { id: "kimi-k3", harness: ["kimi", "claude"], price: { input: 0.6, output: 2.5, cacheRead: 0.15, cacheWrite: 0 }, ttftMs: 980, tps: 58, errorRate: 0.016, thumbsUp: 0.76 },
  { id: "deepseek-v4", harness: ["dsh"], price: { input: 0.4, output: 1.6, cacheRead: 0.04, cacheWrite: 0 }, ttftMs: 1100, tps: 64, errorRate: 0.013, thumbsUp: 0.79 },
  { id: "qwen4-coder-plus", harness: ["qoder"], price: { input: 1, output: 5, cacheRead: 0.2, cacheWrite: 0 }, ttftMs: 760, tps: 96, errorRate: 0.01, thumbsUp: 0.77 },
  { id: "kimi-k3-turbo", harness: ["kimi"], price: { input: 1.2, output: 5, cacheRead: 0.3, cacheWrite: 0 }, ttftMs: 520, tps: 118, errorRate: 0.011, thumbsUp: 0.8 },
  // effort variants (real logs carry these suffixes; the Models page folds them into families)
  { id: "gpt-6.2-sol-high", harness: ["codex"], price: { input: 2.5, output: 15, cacheRead: 0.25, cacheWrite: 0 }, ttftMs: 2600, tps: 46, errorRate: 0.012, thumbsUp: 0.9 },
  { id: "gpt-6.2-sol-medium", harness: ["codex"], price: { input: 2.5, output: 15, cacheRead: 0.25, cacheWrite: 0 }, ttftMs: 1700, tps: 52, errorRate: 0.011, thumbsUp: 0.87 },
  { id: "gpt-6.2-sol-low", harness: ["codex"], price: { input: 2.5, output: 15, cacheRead: 0.25, cacheWrite: 0 }, ttftMs: 1100, tps: 56, errorRate: 0.01, thumbsUp: 0.8 },
  { id: "gpt-6.2-sol-xhigh", harness: ["codex"], price: { input: 2.5, output: 15, cacheRead: 0.25, cacheWrite: 0 }, ttftMs: 4200, tps: 44, errorRate: 0.014, thumbsUp: 0.92 },
  { id: "gpt-6.2-sol-mini-minimal", harness: ["codex"], price: { input: 0.6, output: 4.8, cacheRead: 0.06, cacheWrite: 0 }, ttftMs: 380, tps: 150, errorRate: 0.01, thumbsUp: 0.7 },
  { id: "gemini-4-hydrogen-medium", harness: ["antigravity"], price: { input: 2, output: 12, cacheRead: 0.2, cacheWrite: 0 }, ttftMs: 1500, tps: 300, errorRate: 0.017, thumbsUp: 0.79 },
  { id: "gemini-4-hydrogen-low", harness: ["antigravity"], price: { input: 2, output: 12, cacheRead: 0.2, cacheWrite: 0 }, ttftMs: 900, tps: 310, errorRate: 0.016, thumbsUp: 0.74 },
  { id: "mimo-v3", harness: ["claude"], price: { input: 0.5, output: 2, cacheRead: 0.1, cacheWrite: 0 }, ttftMs: 700, tps: 120, errorRate: 0.02, thumbsUp: 0.7 },
  { id: "deepseek-v4-reasoner", harness: ["dsh"], price: { input: 0.6, output: 2.4, cacheRead: 0.06, cacheWrite: 0 }, ttftMs: 2400, tps: 52, errorRate: 0.015, thumbsUp: 0.82 },
  // out since yesterday, not in the price table yet (NEW_MODELS)
  { id: "gpt-6.3-astra", harness: ["codex"], price: { input: 4, output: 24, cacheRead: 0.4, cacheWrite: 0 }, ttftMs: 2100, tps: 61, errorRate: 0.013, thumbsUp: 0.9 },
  { id: "relay-coder-1", harness: ["claude"], price: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, ttftMs: 900, tps: 74, errorRate: 0.012, thumbsUp: 0.72 },
];

/** Models without a listed price (0.29.0): the model whose price is borrowed, or null for no price at all. */
export const NEW_MODELS: Record<string, string | null> = { "gpt-6.3-astra": "gpt-6.2-astra", "relay-coder-1": null };

export const MODEL_BY_ID = Object.fromEntries(MODELS.map((m) => [m.id, m])) as Record<string, ModelDef>;

/** Weighted model choice per harness. */
export const HARNESS_MODELS: Partial<Record<Harness, [string, number][]>> = {
  // Claude Code also routes to Kimi / GLM via custom endpoints — usage that the
  // Claude subscription (modelPrefixes ["claude-"]) must NOT count.
  claude: [
    ["claude-opus-5-5", 0.6],
    ["claude-sonnet-5-5", 0.24],
    ["claude-haiku-5-5", 0.09],
    ["kimi-k3", 0.035],
    ["glm-5", 0.03],
    ["mimo-v3", 0.005],
  ],
  codex: [
    ["gpt-6.2-sol-high", 0.3],
    ["gpt-6.2-sol-medium", 0.22],
    ["gpt-6.2-sol", 0.08],
    ["gpt-6.2-sol [Fast]", 0.04],
    ["gpt-6.2-sol-xhigh", 0.07],
    ["gpt-6.2-sol-low", 0.04],
    ["gpt-6.2-sol-mini", 0.23],
    ["gpt-6.2-sol-mini-minimal", 0.02],
  ],
  antigravity: [
    ["gemini-4-hydrogen-high", 0.34],
    ["gemini-4-hydrogen-medium", 0.2],
    ["gemini-4-hydrogen-low", 0.06],
    ["gemini-4-flash", 0.25],
    ["claude-sonnet-5-5", 0.15],
  ],
  kimi: [
    ["kimi-k3", 0.78],
    ["kimi-k3-turbo", 0.22],
  ],
  copilot: [
    ["claude-sonnet-5-5", 0.55],
    ["gpt-6.2-sol", 0.45],
  ],
  qoder: [["qwen4-coder-plus", 1]],
  dsh: [
    ["deepseek-v4", 0.85],
    ["deepseek-v4-reasoner", 0.15],
  ],
};

/** Tokens per request (mean) per harness. */
export const PROFILE: Partial<Record<Harness, { input: number; output: number; cacheRead: number; cacheWrite: number; cacheWrite1h: number; reasoning: number; reqPerHour: [number, number]; tools: string[] }>> = {
  claude: { input: 1200, output: 900, cacheRead: 62000, cacheWrite: 2600, cacheWrite1h: 500, reasoning: 220, reqPerHour: [36, 84], tools: ["Read", "Edit", "Bash", "Grep", "Glob", "Write", "TodoWrite", "Task", "WebFetch"] },
  codex: { input: 3100, output: 1400, cacheRead: 36000, cacheWrite: 0, cacheWrite1h: 0, reasoning: 620, reqPerHour: [22, 48], tools: ["shell", "apply_patch", "read_file", "update_plan", "web_search"] },
  antigravity: { input: 5600, output: 1100, cacheRead: 21000, cacheWrite: 0, cacheWrite1h: 0, reasoning: 380, reqPerHour: [18, 40], tools: ["view_file", "replace_file_content", "run_command", "browser_subagent", "grep_search"] },
  copilot: { input: 2600, output: 900, cacheRead: 30000, cacheWrite: 0, cacheWrite1h: 0, reasoning: 200, reqPerHour: [14, 30], tools: ["view", "edit", "bash", "grep"] },
  qoder: { input: 3800, output: 1000, cacheRead: 22000, cacheWrite: 0, cacheWrite1h: 0, reasoning: 240, reqPerHour: [12, 28], tools: ["read_file", "edit_file", "run_in_terminal", "search_codebase"] },
  dsh: { input: 3000, output: 1200, cacheRead: 28000, cacheWrite: 0, cacheWrite1h: 0, reasoning: 700, reqPerHour: [14, 30], tools: ["read", "write", "shell", "search"] },
  kimi: { input: 4200, output: 820, cacheRead: 26000, cacheWrite: 0, cacheWrite1h: 0, reasoning: 160, reqPerHour: [14, 34], tools: ["ReadFile", "StrReplaceFile", "Shell", "Grep", "SearchWeb"] },
};

export interface ProjectDef {
  path: string;
  weight: number;
  harness: [Harness, number][];
  branches: string[];
}

export const PROJECTS: ProjectDef[] = [
  { path: "g:/code/tokencup", weight: 0.22, harness: [["claude", 0.6], ["codex", 0.4]], branches: ["main", "feat/quota-ring", "task/b3-collector-cc", "fix/widget-drag"] },
  { path: "d:/work/storefront", weight: 0.19, harness: [["claude", 0.7], ["antigravity", 0.3]], branches: ["main", "feat/storyboard", "perf/timeline"] },
  { path: "d:/work/atlas-api", weight: 0.13, harness: [["codex", 0.6], ["claude", 0.4]], branches: ["main", "feat/tower-auth", "chore/deps"] },
  { path: "d:/work/mobile-shell", weight: 0.09, harness: [["kimi", 0.4], ["codex", 0.35], ["copilot", 0.25]], branches: ["main", "feat/push", "fix/ios-keyboard"] },
  { path: "g:/play/trailer-cuts", weight: 0.08, harness: [["claude", 0.5], ["antigravity", 0.5]], branches: ["main", "h3-pipeline"] },
  { path: "g:/code/motion-lab", weight: 0.07, harness: [["claude", 0.6], ["antigravity", 0.4]], branches: ["main", "thread-weave"] },
  { path: "d:/oss/glass-panel", weight: 0.07, harness: [["claude", 1]], branches: ["main", "mica-fallback"] },
  { path: "c:/users/dev/notes", weight: 0.06, harness: [["kimi", 0.45], ["claude", 0.3], ["qoder", 0.25]], branches: [] },
  { path: "d:/work/infra-terraform", weight: 0.05, harness: [["codex", 1]], branches: ["main", "staging-vpc"] },
  { path: "d:/work/ledger-sync", weight: 0.03, harness: [["antigravity", 0.45], ["dsh", 0.4], ["kimi", 0.15]], branches: ["main"] },
  { path: "__unknown__", weight: 0.01, harness: [["codex", 1]], branches: [] },
  // never picked at random: generator.ts adds its sessions (and its deleted issue-* worktrees, PROJECT-MERGE.md)
  { path: "f:/render-cli", weight: 0, harness: [["antigravity", 1]], branches: ["main"] },
];

/**
 * Perf runs (src/perf, `?source=mock-large`): 490 more small projects so lists have real-world sizes
 * (FRONTEND-PERF.md). Set before the mock is imported; never in a normal session.
 */
export const MOCK_LARGE = (globalThis as { __CCP_MOCK_LARGE__?: boolean }).__CCP_MOCK_LARGE__ === true;
if (MOCK_LARGE) {
  const kinds: [Harness, number][][] = [[["claude", 1]], [["codex", 1]], [["claude", 0.5], ["codex", 0.5]], [["kimi", 0.6], ["claude", 0.4]], [["antigravity", 1]]];
  for (let i = 0; i < 490; i++)
    PROJECTS.push({ path: `d:/bulk/project-${String(i).padStart(3, "0")}`, weight: 0.6 / 490, harness: kinds[i % kinds.length], branches: ["main", `feat/f${i % 7}`] });
}

export const TITLES: Record<string, string[]> = {
  "f:/render-cli": ["接入视频导出队列", "upscale 1080p 下载偶发失败", "重写导出参数映射", "CLI 进度条在 Windows 终端闪烁", "批量导出的重试和限流"],
  "g:/code/tokencup": [
    "重构配额环的燃烧速率预测",
    "fix: Codex rollout parser drops cached tokens",
    "给浮窗加 Mica 背景和拖拽区域",
    "把 SQLite rollup 改成按天增量",
    "调查 Windows 路径大小写导致项目重复",
    "implement Wrapped share card export",
    "写 ts-rs 契约导出测试",
  ],
  "d:/work/storefront": ["优化首页首屏渲染", "storyboard editor: undo/redo stack", "接入 Remotion 渲染队列", "fix timeline scrubbing jank on 4K", "add i18n for settings page"],
  "d:/work/atlas-api": ["migrate auth middleware to tower", "write e2e tests for /sessions search", "postgres 索引慢查询排查", "rate limiter: sliding window"],
  "d:/work/mobile-shell": ["iOS 键盘遮挡输入框", "push notification permissions flow", "升级 Expo SDK 并修复构建"],
  "g:/play/trailer-cuts": ["生成预告片分镜", "片头字幕对齐", "批量整理封面素材"],
  "g:/code/motion-lab": ["thread-weave 发光线束性能", "rolling number easing tweak", "string-art 改成 time-driven"],
  "d:/oss/glass-panel": ["Mica fallback on Windows 10", "macOS vibrancy material enum", "release 0.4.0 changelog"],
  "c:/users/dev/notes": ["整理发布说明", "summarize meeting notes", "读文档：SQLite WAL"],
  "d:/work/infra-terraform": ["terraform: split staging vpc", "rotate IAM keys runbook"],
  "d:/work/ledger-sync": ["reconcile CSV import edge cases", "对账脚本加重试"],
  __unknown__: ["quick question", "explain this regex"],
};

/** Local-hour activity weights — a night owl who also works days. */
export const HOUR_WEIGHT = [
  0.62, 0.46, 0.26, 0.1, 0.04, 0.03, 0.04, 0.1, 0.3, 0.66, 0.92, 1, 0.58, 0.55, 0.86, 1, 0.96, 0.8, 0.5, 0.55, 0.76, 0.9, 0.96, 0.86,
];

export const WEEKDAY_FACTOR = [1, 1.05, 1.1, 1, 0.95, 0.82, 0.9]; // Mon..Sun
