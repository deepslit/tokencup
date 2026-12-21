import type { BurnForecast, QuotaPoint, QuotaView, QuotaWindow, QuotaWindowKind, SubscriptionUsage, TightestQuota } from "@tokencup/contract";
import { HOUR } from "@/lib/range";
import { BOOT, hash } from "./generator";
import { enabledAccounts } from "./providers";
import type { QuotaMode } from "@/lib/quotaMode";

interface WinDef {
  kind: QuotaWindowKind;
  label: string;
  lenMin: number;
  /** ms from BOOT to the first reset */
  resetIn: number;
  /** used % at BOOT */
  base: number;
  /** % per hour */
  rate: number;
  /** model pool (QuotaWindow.scope, 0.7.1) */
  scope?: string;
  /** used up until its first reset (the "out" knob below) */
  out?: boolean;
}

/**
 * Dev knob `localStorage["tokencup.mock.quota"] = "out"`: one window used up per kind of subscription —
 * Claude Max's 5h, ChatGPT Pro (weekly only, like a plan without a 5h limit) and Antigravity's
 * "Claude and GPT 5h" pool. After the first reset they refill as usual.
 */
const OUT: Record<string, (w: WinDef) => WinDef | null> = {
  "claude-default": (w) => (w.kind === "five_hour" ? { ...w, out: true } : w),
  "codex-default": (w) => (w.kind === "five_hour" ? null : { ...w, out: true }),
  "agy-b21c": (w) => (w.label === "Claude and GPT 5h" ? { ...w, out: true } : w),
};
const outMode = () => typeof localStorage !== "undefined" && localStorage.getItem("tokencup.mock.quota") === "out";
function withOut(a: AccountDef): AccountDef {
  const f = OUT[a.accountKey];
  return f ? { ...a, windows: a.windows.flatMap((w) => f(w) ?? []) } : a;
}

interface AccountDef {
  harness: QuotaView["snapshot"]["harness"];
  accountKey: string;
  accountLabel: string;
  plan: string;
  source: QuotaView["snapshot"]["source"];
  creditsUsd: number | null;
  windows: WinDef[];
  error?: string;
  /** the newest fetch failed (QuotaView.lastError, 0.8.2); the snapshot is the last good one */
  lastError?: string;
  vendor?: string;
  providerId?: string | null;
  /** last snapshot is this old (account no longer logged in on this machine) */
  staleMs?: number;
  /** 0.10.0: another login replaced this one this long ago (loggedIn = false, lastLoginMs) */
  loggedOutAgo?: number;
  /** 0.10.0: part of its usage predates the login timeline */
  usageEstimated?: boolean;
  /** 7-day requests this account served (default: the vendor's total for its first live account) */
  requests7d?: number;
  /** 0.25.0: "已失效" (dead key / expired login, unused for 14 days) unless pinned */
  stale?: boolean;
  /** 0.25.0: other keys merged into this view */
  aliases?: string[];
}

/**
 * 0.25.0 (ACCOUNTS.md §6): of three "Kimi For Coding" keys, the "work" one is the same
 * account as the Kimi Code login (merged into it), and the old one is a dead key (已失效).
 */
const MERGED_INTO: Record<string, string[]> = { "kimi-default": ["claude:d40a77e1c5b98f02"] };
const MERGED_AWAY = new Set(Object.values(MERGED_INTO).flatMap((ks) => ks.map((k) => k.slice(k.indexOf(":") + 1))));
const DEAD_KEYS = new Set(["3c5a9e7d1b0f8264"]);

const M = 60_000;
const ACCOUNTS: AccountDef[] = [
  {
    harness: "claude",
    accountKey: "claude-default",
    accountLabel: "Claude Max",
    plan: "max_20x",
    source: "cli",
    creditsUsd: null,
    usageEstimated: true,
    windows: [
      { kind: "five_hour", label: "5h", lenMin: 300, resetIn: 108 * M, base: 58, rate: 12.5 },
      { kind: "weekly", label: "Weekly", lenMin: 10080, resetIn: 55 * HOUR + 20 * M, base: 46, rate: 0.55 },
      { kind: "weekly_opus", label: "Opus weekly", lenMin: 10080, resetIn: 55 * HOUR + 20 * M, base: 71, rate: 0.9 },
      { kind: "weekly_sonnet", label: "Sonnet weekly", lenMin: 10080, resetIn: 55 * HOUR + 20 * M, base: 18, rate: 0.2 },
      // per-model limit near its cap: the overview card shows it as one red line ("Fable 每周 92%")
      { kind: "other", label: "Fable weekly", lenMin: 10080, resetIn: 55 * HOUR + 20 * M, base: 92, rate: 0.1 },
    ],
  },
  {
    harness: "codex",
    accountKey: "codex-default",
    accountLabel: "ChatGPT Pro",
    plan: "pro",
    source: "session_log",
    creditsUsd: null,
    windows: [
      { kind: "five_hour", label: "5h", lenMin: 300, resetIn: 192 * M, base: 22, rate: 4.2 },
      { kind: "weekly", label: "Weekly", lenMin: 10080, resetIn: 98 * HOUR, base: 58, rate: 0.7 },
    ],
  },
  {
    harness: "antigravity",
    accountKey: "agy-default",
    accountLabel: "Google AI Pro",
    plan: "ai_pro",
    source: "cli",
    creditsUsd: null,
    // this login served most of the week, then agy switched to another
    // Google AI Pro two hours ago — "已切换账号 · 上次使用 2 小时前", sorted after the new login
    staleMs: 2 * HOUR,
    loggedOutAgo: 2 * HOUR,
    requests7d: 2630,
    // agy: two model pools, each with a 5h and a weekly window (QuotaWindow.scope, 0.7.1)
    windows: [
      { kind: "five_hour", label: "Gemini 5h", lenMin: 300, resetIn: 41 * M, base: 37, rate: 2.1, scope: "Gemini" },
      { kind: "weekly", label: "Gemini weekly", lenMin: 10080, resetIn: 3 * 24 * 60 * M, base: 22, rate: 0.3, scope: "Gemini" },
      { kind: "five_hour", label: "Claude and GPT 5h", lenMin: 300, resetIn: 41 * M, base: 64, rate: 3.2, scope: "Claude and GPT" },
      { kind: "weekly", label: "Claude and GPT weekly", lenMin: 10080, resetIn: 3 * 24 * 60 * M, base: 48, rate: 0.5, scope: "Claude and GPT" },
    ],
  },
  {
    // the login agy uses now: few requests yet, but its weekly Gemini pool runs out before the reset
    harness: "antigravity",
    accountKey: "agy-b21c",
    accountLabel: "Google AI Pro",
    plan: "ai_pro",
    source: "cli",
    creditsUsd: null,
    requests7d: 640,
    windows: [
      { kind: "five_hour", label: "Gemini 5h", lenMin: 300, resetIn: 3 * HOUR + 12 * M, base: 30, rate: 1.6, scope: "Gemini" },
      { kind: "weekly", label: "Gemini weekly", lenMin: 10080, resetIn: 6 * 24 * HOUR, base: 10, rate: 0.9, scope: "Gemini" },
      { kind: "five_hour", label: "Claude and GPT 5h", lenMin: 300, resetIn: 3 * HOUR + 12 * M, base: 8, rate: 0.6, scope: "Claude and GPT" },
      { kind: "weekly", label: "Claude and GPT weekly", lenMin: 10080, resetIn: 6 * 24 * HOUR, base: 4, rate: 0.2, scope: "Claude and GPT" },
    ],
  },
  {
    harness: "kimi",
    accountKey: "kimi-default",
    accountLabel: "Kimi Code Plan",
    plan: "allegretto",
    source: "api",
    creditsUsd: 12.4,
    windows: [
      { kind: "five_hour", label: "5h", lenMin: 300, resetIn: 266 * M, base: 9, rate: 1.4 },
      { kind: "weekly", label: "Weekly", lenMin: 10080, resetIn: 130 * HOUR, base: 31, rate: 0.25 },
    ],
    // what the real backend reports on this machine today; B22 keeps the last good snapshot
    lastError: "login expired — open Kimi Code to refresh",
    staleMs: 22 * M,
    aliases: MERGED_INTO["kimi-default"],
  },
  {
    // a second Claude login seen before (CLAUDE_CONFIG_DIR) — not logged in any more
    harness: "claude",
    accountKey: "claude-3fa1c27b",
    accountLabel: "Claude Pro",
    plan: "pro",
    source: "api",
    creditsUsd: null,
    staleMs: 3 * 24 * HOUR + 2 * HOUR,
    loggedOutAgo: 3 * 24 * HOUR + 2 * HOUR,
    windows: [
      { kind: "five_hour", label: "5h", lenMin: 300, resetIn: 20 * M, base: 34, rate: 3 },
      { kind: "weekly", label: "Weekly", lenMin: 10080, resetIn: 75 * HOUR, base: 27, rate: 0.3 },
    ],
  },
];

/** Plan templates for API-key providers, by `ProviderConfig.kind`. */
const PLAN: Record<string, { vendor: string; label: string; plan: string; windows: Array<Pick<WinDef, "kind" | "label" | "lenMin">>; credits?: boolean; nonUsd?: boolean }> = {
  kimi: { vendor: "kimi", label: "Kimi For Coding", plan: "kimi_for_coding", windows: [{ kind: "five_hour", label: "5h", lenMin: 300 }, { kind: "weekly", label: "Weekly", lenMin: 10080 }] },
  mimo_token_plan: { vendor: "mimo", label: "MiMo Token Plan", plan: "token_plan_lite", windows: [{ kind: "other", label: "Credits", lenMin: 43200 }] },
  zhipu_cn: { vendor: "zhipu", label: "GLM Coding Plan Pro", plan: "glm_pro", windows: [{ kind: "five_hour", label: "5h", lenMin: 300 }, { kind: "weekly", label: "Weekly", lenMin: 10080 }] },
  zhipu_en: { vendor: "zhipu", label: "GLM Coding Plan", plan: "glm_lite", windows: [{ kind: "five_hour", label: "5h", lenMin: 300 }] },
  minimax_cn: { vendor: "minimax", label: "MiniMax Coding Plan", plan: "starter", windows: [{ kind: "five_hour", label: "5h", lenMin: 300 }] },
  minimax_en: { vendor: "minimax", label: "MiniMax Coding Plan", plan: "starter", windows: [{ kind: "five_hour", label: "5h", lenMin: 300 }] },
  volcengine: { vendor: "volcengine", label: "火山方舟 Coding Plan", plan: "lite", windows: [{ kind: "five_hour", label: "5h", lenMin: 300 }, { kind: "weekly", label: "Weekly", lenMin: 10080 }] },
  deepseek: { vendor: "deepseek", label: "DeepSeek", plan: "balance", windows: [], credits: true },
  openrouter: { vendor: "openrouter", label: "OpenRouter", plan: "credits", windows: [], credits: true },
  // CNY-only balance: the backend reports it as an error string (creditsUsd is USD-only)
  siliconflow: { vendor: "siliconflow", label: "SiliconFlow", plan: "balance", windows: [], nonUsd: true },
};

function providerAccounts(readCcSwitch: boolean): AccountDef[] {
  const out: AccountDef[] = [];
  for (const [accountKey, ps] of enabledAccounts(readCcSwitch)) {
    if (MERGED_AWAY.has(accountKey)) continue; // returned inside the view it was merged into
    const p = ps[0];
    const t = PLAN[p.kind ?? ""];
    if (!t) continue;
    const h = hash(accountKey) >>> 0;
    out.push({
      harness: p.app ?? "claude",
      accountKey,
      accountLabel: t.label,
      plan: t.plan,
      source: "api",
      creditsUsd: t.credits ? Math.round((h % 9000) / 10) / 10 + 3 : null,
      vendor: t.vendor,
      providerId: p.id,
      ...(DEAD_KEYS.has(accountKey) ? { stale: true, staleMs: 9 * 24 * HOUR, requests7d: 0 } : {}),
      error: ps.find((x) => x.lastError)?.lastError ?? (t.nonUsd ? "Provider reports a balance in a currency other than USD" : undefined),
      windows: t.windows.map((w, i) => ({
        ...w,
        resetIn: (((h >>> (i * 4)) % 50) / 50) * Math.min(w.lenMin, 600) * M + 10 * M,
        base: 8 + ((h >>> (i * 3)) % 70),
        rate: w.lenMin <= 300 ? 1 + ((h >>> i) % 9) : 0.05 + ((h >>> i) % 5) / 10,
      })),
    });
  }
  return out;
}

/** Sawtooth: grows at `rate` within each window, resets to ~0 at each reset. */
function usedAt(w: WinDef, t: number): { used: number; resetsAt: number } {
  const len = w.lenMin * M;
  const firstReset = BOOT + w.resetIn;
  // which window is t in? window k ends at firstReset + k*len
  const k = Math.ceil((t - firstReset) / len + 1e-9);
  const resetsAt = firstReset + Math.max(k, 0) * len;
  const windowStart = resetsAt - len;
  if (w.out && k <= 0) return { used: 100, resetsAt };
  let used: number;
  if (k <= 0 && t >= BOOT) {
    used = w.base + (w.rate * (t - BOOT)) / HOUR;
  } else if (k <= 0) {
    // before BOOT in the first window: walk back along the same slope
    used = w.base - (w.rate * (BOOT - t)) / HOUR;
    if (used < 0) used = Math.max(0, w.base * 0.4 + Math.sin(t / 3.7e6) * 6);
  } else {
    used = (w.rate * 0.9 * (t - windowStart)) / HOUR;
  }
  // sub-hour wobble so the sparkline is not a ruler
  used += Math.sin(t / 9.1e5) * 0.6;
  return { used: Math.max(0, Math.min(100, used)), resetsAt };
}

function forecast(w: WinDef, now: number, used: number, resetsAt: number): BurnForecast {
  const rate = w.rate * (0.92 + 0.16 * Math.abs(Math.sin(now / 7.3e6)));
  const hits = rate > 0.05 ? now + ((100 - used) / rate) * HOUR : null;
  const resetsFirst = hits == null || hits > resetsAt;
  return { kind: w.kind, ratePctPerHour: rate, hitsLimitAtMs: resetsFirst ? null : hits, resetsFirst };
}

/**
 * `off`: official logins the user switched off (or all of them when auto is off).
 * API-key providers appear once synced (`quotaEnabled`), cc-switch ones only with `readCcSwitch`.
 */
export function quotaViews(
  nowMs = Date.now(),
  opts: QuotaOpts = {},
): QuotaView[] {
  const mode = opts.mode ?? (() => "auto" as const);
  const official = ACCOUNTS.flatMap((a): AccountDef[] => {
    if (a.source === "session_log") return [a]; // offline, always
    const m = mode(a.harness);
    if (m === "off") return [];
    if (m === "refresh") {
      // on-refresh sources show what the last refresh fetched
      if (opts.refreshedAt == null) return [];
      return [{ ...a, staleMs: Math.max(a.staleMs ?? 0, nowMs - opts.refreshedAt) }];
    }
    return [a];
  });
  const accounts = [...(outMode() ? official.map(withOut) : official), ...providerAccounts(opts.readCcSwitch ?? true)];
  const pinned = new Set(opts.pinned ?? []);
  const served = new Set<string>();
  const views = accounts.map((a): QuotaView => {
    const now = nowMs - (a.staleMs ?? 0);
    const windows: QuotaWindow[] = a.windows.map((w) => {
      const { used, resetsAt } = usedAt(w, now);
      return { kind: w.kind, label: w.label, usedPercent: used, resetsAtMs: resetsAt, windowMinutes: w.lenMin, scope: w.scope ?? null };
    });
    const forecasts = a.windows.map((w, i) => forecast(w, now, windows[i].usedPercent, windows[i].resetsAtMs!));
    const tight = a.windows.length === 0 ? -1 : a.windows.reduce((best, _w, i) => (windows[i].usedPercent > windows[best].usedPercent ? i : best), 0);
    // like the backend: points only when the value changed; only Codex's session log reaches back 12 h,
    // the other sources have been recorded for ~3.5 h ("13:31 起")
    const history: QuotaPoint[] = [];
    const span = a.source === "session_log" ? 47 : 14;
    for (let i = span; tight >= 0 && i >= 0; i--) {
      const t = now - i * 15 * M;
      const used = Math.round(usedAt(a.windows[tight], t).used);
      if (history.length === 0 || history[history.length - 1].usedPercent !== used) history.push({ tsMs: t, usedPercent: used });
    }
    return {
      snapshot: {
        harness: a.harness,
        accountKey: a.accountKey,
        accountLabel: a.accountLabel,
        plan: a.plan,
        source: a.source,
        fetchedMs: a.staleMs ? now : now - (((now - BOOT) % (5 * M)) + 5 * M) % (5 * M),
        windows,
        creditsUsd: a.creditsUsd,
        error: a.error ?? null,
        vendor: a.vendor ?? VENDOR[a.harness] ?? null,
        providerId: a.providerId ?? null,
      },
      forecasts,
      history,
      lastError: a.lastError ?? null,
      lastAttemptMs: a.lastError ? nowMs - 2 * M : null,
      // official logins: the current login of their harness unless another replaced it; keys: not reported
      ...(a.providerId ? {} : { loggedIn: a.loggedOutAgo == null }),
      ...(a.loggedOutAgo != null ? { lastLoginMs: nowMs - a.loggedOutAgo } : {}),
      ...(a.usageEstimated ? { usageEstimated: true } : {}),
      ...(a.aliases ? { aliases: a.aliases } : {}),
      // the backend never calls a pinned account stale
      ...(a.stale && !pinned.has(`${a.harness}:${a.accountKey}`) ? { stale: true } : {}),
      ...subscription(a, served, pinned, nowMs),
    };
  });
  return order(views);
}

export interface QuotaOpts {
  mode?: (h: QuotaView["snapshot"]["harness"]) => QuotaMode;
  readCcSwitch?: boolean;
  refreshedAt?: number | null;
  /** AppSettings.pinnedAccounts */
  pinned?: string[];
  /** AppSettings.hiddenAccounts (never the tightest) */
  hidden?: string[];
}

/**
 * Mock of B18 attribution (SUBSCRIPTIONS.md): 7-day requests per vendor, served by the first live
 * account of that vendor (the one in use); the others served nothing. Made-up numbers.
 */
const REQUESTS_7D: Record<string, number> = { anthropic: 3000, google: 2800, openai: 2400, kimi: 20, mimo: 5, zhipu: 0, deepseek: 0 };
const TOKENS_PER_REQ: Record<string, number> = { anthropic: 41_000, google: 28_000, openai: 33_000 };

function subscription(a: AccountDef, served: Set<string>, pinned: Set<string>, now: number): Pick<QuotaView, "vendor" | "usage" | "frequent" | "pinned"> {
  const vendor = a.vendor ?? VENDOR[a.harness] ?? a.harness;
  // the logged-out demo account (stale by design) served nothing; refresh-only staleness doesn't matter
  const retired = ACCOUNTS.some((x) => x.accountKey === a.accountKey && x.staleMs);
  const first = a.requests7d == null && !served.has(vendor) && !retired && !a.error;
  if (first) served.add(vendor);
  const requests7d = a.requests7d ?? (first ? (REQUESTS_7D[vendor] ?? 0) : 0);
  const tokens7d = requests7d * (TOKENS_PER_REQ[vendor] ?? 9_000);
  const usage: SubscriptionUsage = {
    requests7d,
    tokens7d,
    costUsd7d: Math.round(tokens7d * 0.0000042 * 100) / 100,
    lastUsedMs: requests7d > 0 ? now - (a.loggedOutAgo ?? 0) - (hash(a.accountKey) % 50) * M : null,
  };
  // B18 rule: ≥ 20 requests in 7 days (or ≥ 2 % of all) — Kimi / MiMo here are occasional
  return { vendor, usage, frequent: requests7d >= 20, pinned: pinned.has(`${a.harness}:${a.accountKey}`) };
}

/** `get_quotas` order: pinned → frequent by 7-day requests → the rest by vendor, then label. */
function order(views: QuotaView[]): QuotaView[] {
  const rank = (v: QuotaView) => (v.pinned ? 0 : v.frequent ? 1 : 2);
  return [...views].sort(
    (a, b) =>
      rank(a) - rank(b) ||
      (rank(a) === 1 ? b.usage.requests7d - a.usage.requests7d : 0) ||
      a.vendor.localeCompare(b.vendor) ||
      (a.snapshot.accountLabel ?? "").localeCompare(b.snapshot.accountLabel ?? ""),
  );
}

/** Among pinned + frequent accounts only (all when there are none); never a hidden one (B18). */
export function tightest(now = Date.now(), opts: QuotaOpts = {}): TightestQuota | null {
  const hidden = new Set(opts.hidden ?? []);
  const views = quotaViews(now, opts).filter((v) => !hidden.has(`${v.snapshot.harness}:${v.snapshot.accountKey}`) && !v.snapshot.error);
  const main = views.filter((v) => v.pinned || v.frequent);
  let best: TightestQuota | null = null;
  for (const v of main.length ? main : views) {
    for (const w of v.snapshot.windows) {
      if (!best || w.usedPercent > best.usedPercent)
        best = {
          harness: v.snapshot.harness,
          label: w.label,
          usedPercent: w.usedPercent,
          resetsAtMs: w.resetsAtMs,
          vendor: v.vendor,
          accountLabel: v.snapshot.accountLabel ?? undefined,
          scope: w.scope ?? undefined,
        };
    }
  }
  return best;
}

const VENDOR: Partial<Record<QuotaView["snapshot"]["harness"], string>> = {
  claude: "anthropic",
  codex: "openai",
  antigravity: "google",
  kimi: "kimi",
};
