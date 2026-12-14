import type { AppSettings, Harness, ProviderConfig, QuotaSnapshot, QuotaView, QuotaWindow } from "@tokencup/contract";
import { isStale, isViewHidden, splitKey, viewLabel } from "./accountKeys";
import { HARNESS, harnessMeta } from "./harness";
import { compareLeft, leftShown } from "./quotaLeft";
import { officialMode, type QuotaMode } from "./quotaMode";

/**
 * Subscription accounts (docs/design/PROVIDERS.md, "Several subscriptions on one
 * platform"). Account = one subscription = `(harness, accountKey)`. Grouped by
 * platform (`QuotaSnapshot.vendor`, falling back to the harness).
 */

/** `"<harness>:<accountKey>"` — a key of `AppSettings.accountLabels` / `hiddenAccounts`. A view merged from several
 *  entries (0.25.0 `aliases`) has more than one: read and write those settings through lib/accountKeys. */
export const accountId = (s: Pick<QuotaSnapshot, "harness" | "accountKey">) => `${s.harness}:${s.accountKey}`;

const HARNESS_VENDOR: Partial<Record<Harness, string>> = {
  claude: "anthropic",
  codex: "openai",
  antigravity: "google",
  gemini: "google",
  kimi: "kimi",
  grokbuild: "xai",
  dsh: "deepseek",
};

export const vendorOfSnapshot = (s: QuotaSnapshot) => s.vendor ?? HARNESS_VENDOR[s.harness] ?? s.harness;

/** The subscription's platform (contract 0.8.0: `QuotaView.vendor`, always set). Never the harness. */
export const vendorOf = (v: QuotaView) => v.vendor || vendorOfSnapshot(v.snapshot);

/**
 * Subscriptions first (SUBSCRIPTIONS.md): the accounts shown by default are the pinned and the
 * frequently used ones; everything else folds into "其他 N 个订阅". With neither, all are main.
 * Keeps the backend order (pinned → frequent by 7-day requests → rest).
 */
export function splitMain(views: QuotaView[]): { main: QuotaView[]; rest: QuotaView[] } {
  const isMain = (v: QuotaView) =>
    v.pinned ||
    v.frequent ||
    // a fresh login (not frequent yet) stands next to the old account of its harness it replaced
    (v.loggedIn === true && views.some((o) => o !== v && o.snapshot.harness === v.snapshot.harness && (o.pinned || o.frequent)));
  const main = views.filter(isMain);
  if (main.length === 0) return { main: views, rest: [] };
  return { main, rest: views.filter((v) => !isMain(v)) };
}

/** Official login of its harness (not an API key, not a session log): the ones `loggedIn` speaks about. */
const isOfficial = (v: QuotaView) => !v.snapshot.providerId && v.snapshot.source !== "session_log";

/**
 * Order within one harness (2026-12): the account logged in now first, then pinned, then by 7-day
 * requests. Each harness keeps the slots the backend gave it (pinned → frequent → rest), so only
 * accounts of the same harness trade places.
 */
export function orderAccounts(views: QuotaView[]): QuotaView[] {
  const rank = (v: QuotaView) => (v.loggedIn === true && isOfficial(v) ? 0 : v.pinned ? 1 : 2);
  const byHarness = new Map<string, QuotaView[]>();
  for (const v of views) byHarness.set(v.snapshot.harness, [...(byHarness.get(v.snapshot.harness) ?? []), v]);
  for (const vs of byHarness.values()) vs.sort((a, b) => rank(a) - rank(b) || b.usage.requests7d - a.usage.requests7d);
  const next = new Map<string, number>();
  return views.map((v) => {
    const h = v.snapshot.harness;
    const i = next.get(h) ?? 0;
    next.set(h, i + 1);
    return byHarness.get(h)![i];
  });
}

/**
 * The widget shows the login a harness uses now, not the one it replaced — unless the user pinned the
 * old one. Accounts of harnesses without a current login are left alone.
 */
export function preferLoggedIn(views: QuotaView[]): QuotaView[] {
  const current = new Set(views.filter((v) => v.loggedIn === true && isOfficial(v)).map((v) => v.snapshot.harness));
  return views.filter((v) => v.pinned || v.loggedIn === true || !isOfficial(v) || !current.has(v.snapshot.harness));
}

/** When a replaced login was last used: its last login, last request or last fetch, whichever is newest. */
export const lastUsedOf = (v: QuotaView) => Math.max(v.lastLoginMs ?? 0, v.usage.lastUsedMs ?? 0, v.snapshot.fetchedMs);

interface VendorMeta {
  name: string;
  /** harness whose logo stands for the platform, when we ship one */
  logo?: Harness;
  color: string;
}

const VENDOR_META: Record<string, VendorMeta> = {
  anthropic: { name: "Anthropic / Claude", logo: "claude", color: "#d97757" },
  openai: { name: "OpenAI", logo: "codex", color: "#5a6bff" },
  google: { name: "Google", logo: "antigravity", color: "#8e6cf6" },
  kimi: { name: "Kimi", logo: "kimi", color: "#1783ff" },
  moonshot: { name: "Kimi", logo: "kimi", color: "#1783ff" },
  deepseek: { name: "DeepSeek", logo: "dsh", color: "#4d6bfe" },
  xai: { name: "xAI", logo: "grokbuild", color: "#2b2f36" },
  zhipu: { name: "智谱", color: "#3859ff" },
  minimax: { name: "MiniMax", color: "#e2425c" },
  mimo: { name: "小米 MiMo", color: "#ff6900" },
  volcengine: { name: "火山方舟", color: "#1664ff" },
  openrouter: { name: "OpenRouter", color: "#6467f2" },
  stepfun: { name: "StepFun", color: "#0a7cff" },
  siliconflow: { name: "SiliconFlow", color: "#7c3aed" },
  ollama: { name: "Ollama", color: "#222" },
};

export function vendorMeta(v: string): VendorMeta {
  if (VENDOR_META[v]) return VENDOR_META[v];
  const h = HARNESS[v as Harness];
  return h ? { name: h.name, logo: h.id, color: h.color } : { name: v, color: "#9aa3ae" };
}

/** Providers (cc-switch / manual) that use this account's key, or (0.25.0) the key of one merged into it. */
export function usedBy(s: QuotaSnapshot, providers: ProviderConfig[] | undefined, aliases?: readonly string[] | null): ProviderConfig[] {
  if (!providers) return [];
  const keys = new Set([s.accountKey, ...(aliases ?? []).map((k) => splitKey(k).accountKey)]);
  return providers.filter((p) => (p.accountKey != null && keys.has(p.accountKey)) || (s.providerId != null && p.id === s.providerId));
}

/** Display name: user nickname (on any key of a merged view) → plan label from the API → provider name → harness name. */
export function accountName(s: QuotaSnapshot, settings: AppSettings | undefined, providers?: ProviderConfig[], aliases?: readonly string[] | null): string {
  return (
    viewLabel({ snapshot: s, aliases }, settings?.accountLabels) ||
    s.accountLabel ||
    usedBy(s, providers)[0]?.name ||
    harnessMeta(s.harness).name
  );
}

/**
 * An official login whose snapshot stopped updating (logged out, or another
 * account is logged in now). API-key providers and session logs never count,
 * nor do sources that are only fetched on refresh (old data is expected there).
 * Antigravity's quota comes from running `agy` (~170 MB per run), only when it can have changed and otherwise once
 * per 30 min (PROVIDERS.md "Subprocess sources"), so its results are judged against that cadence.
 */
export function isLoggedOut(s: QuotaSnapshot, now: number, settings: AppSettings | undefined): boolean {
  if (s.providerId || s.source === "session_log") return false;
  if (officialMode(s.harness, settings) !== "auto") return false;
  const every = s.harness === "antigravity" ? SUBPROCESS_IDLE_MIN : (settings?.quotaPollMinutes ?? 5);
  return now - s.fetchedMs > Math.max(3 * every, 30) * 60_000;
}
const SUBPROCESS_IDLE_MIN = 30;

/** The window with the least left (lib/quotaLeft compareLeft). */
export const tightestWindow = (v: QuotaView): QuotaWindow | undefined =>
  v.snapshot.windows.reduce<QuotaWindow | undefined>((b, w) => (!b || compareLeft(w, b) < 0 ? w : b), undefined);

/** % left of the tightest window; 101 without one, so those sort last */
const leftPct = (v: QuotaView) => {
  const w = tightestWindow(v);
  return w ? leftShown(w) : 101;
};

export interface VendorGroup {
  vendor: string;
  accounts: QuotaView[];
}

/**
 * Platform groups by `QuotaView.vendor`, in the order `get_quotas` returns them (pinned →
 * frequent → rest): a group sits where its first account does, accounts keep their order.
 */
export function groupByVendor(views: QuotaView[]): VendorGroup[] {
  const m = new Map<string, QuotaView[]>();
  for (const v of views) {
    const k = vendorOf(v);
    m.set(k, [...(m.get(k) ?? []), v]);
  }
  return [...m.entries()].map(([vendor, accounts]) => ({ vendor, accounts }));
}

/** The account with the fullest window (for "最紧：…"). */
export function tightestAccount(views: QuotaView[]): QuotaView | undefined {
  return views.reduce<QuotaView | undefined>((b, v) => (!b || leftPct(v) < leftPct(b) ? v : b), undefined);
}

/** Accounts the widget may show: not hidden (every key, lib/accountKeys), not stale, not failing, not logged out. */
export function liveAccounts(views: QuotaView[] | undefined, settings: AppSettings | undefined, now: number): QuotaView[] {
  return (views ?? []).filter((v) => v.snapshot.windows.length > 0 && isLiveAccount(v, settings, now));
}

/** Keep hidden and replaced logins out of compact summaries. Balance-only accounts may have no windows. */
export function isLiveAccount(v: QuotaView, settings: AppSettings | undefined, now: number): boolean {
  return !isViewHidden(v, settings?.hiddenAccounts) && !isStale(v) && !v.snapshot.error &&
    (v.pinned || v.loggedIn === true || (v.loggedIn == null && !isLoggedOut(v.snapshot, now, settings)));
}

/* ── API-key plan kinds (ProviderConfig.kind; table in PROVIDERS.md) ── */

const KIND: Record<string, { vendor: string; plan: string }> = {
  kimi: { vendor: "kimi", plan: "Kimi For Coding" },
  zhipu_cn: { vendor: "zhipu", plan: "GLM Coding Plan" },
  zhipu_en: { vendor: "zhipu", plan: "Z.ai GLM Coding Plan" },
  minimax_cn: { vendor: "minimax", plan: "MiniMax Coding Plan" },
  minimax_en: { vendor: "minimax", plan: "MiniMax Coding Plan" },
  mimo_token_plan: { vendor: "mimo", plan: "MiMo Token Plan" },
  volcengine: { vendor: "volcengine", plan: "火山方舟 Coding Plan" },
  opencode_go: { vendor: "opencode", plan: "OpenCode Go" },
  ollama_cloud: { vendor: "ollama", plan: "Ollama Cloud" },
  zenmux: { vendor: "zenmux", plan: "ZenMux" },
  commandcode: { vendor: "commandcode", plan: "Command Code" },
  deepseek: { vendor: "deepseek", plan: "DeepSeek" },
  stepfun: { vendor: "stepfun", plan: "StepFun" },
  siliconflow: { vendor: "siliconflow", plan: "SiliconFlow" },
  openrouter: { vendor: "openrouter", plan: "OpenRouter" },
  novita: { vendor: "novita", plan: "Novita" },
  mimo: { vendor: "mimo", plan: "MiMo API" },
};

/** Balance-only kinds report credits, not windows. */
export const BALANCE_KINDS = new Set(["deepseek", "stepfun", "siliconflow", "openrouter", "novita", "mimo"]);

export const kindInfo = (kind: string | null) => (kind ? KIND[kind] : undefined);

/** Same detection as the backend's base-URL table — for the add form's preview only. */
export function detectKind(url: string): string | null {
  const u = url.trim().toLowerCase();
  if (!u) return null;
  if (/api\.kimi\.(com|ai)\/coding/.test(u)) return "kimi";
  if (u.includes("token-plan-cn.xiaomimimo.com")) return "mimo_token_plan";
  if (u.includes("xiaomimimo.com")) return "mimo";
  if (u.includes("bigmodel.cn")) return "zhipu_cn";
  if (u.includes("api.z.ai")) return "zhipu_en";
  if (/api\.minimaxi\.com|api\.minimax\.cn/.test(u)) return "minimax_cn";
  if (u.includes("api.minimax.io")) return "minimax_en";
  if (u.includes("volces.com") && /\/api\/(plan|coding)/.test(u)) return "volcengine";
  if (u.includes("opencode.ai") && /\/(zen|inference)\/go/.test(u)) return "opencode_go";
  if (u.includes("ollama.com")) return "ollama_cloud";
  if (u.includes("deepseek.com")) return "deepseek";
  if (u.includes("stepfun.com")) return "stepfun";
  if (u.includes("siliconflow.")) return "siliconflow";
  if (u.includes("openrouter.ai")) return "openrouter";
  if (u.includes("novita.ai")) return "novita";
  return null;
}

/* ── quota cards ── */

/**
 * Mode shown on a quota card. API-key accounts (`providerId` set) follow their provider switch:
 * on → automatic, off → on refresh. Only official logins follow the harness network mode, so a Kimi
 * key configured for Claude Code is never "not enabled" just because Claude's own login is opt-in.
 */
export function snapshotMode(s: QuotaSnapshot, settings: AppSettings | undefined, providers: ProviderConfig[] | undefined): QuotaMode {
  if (s.source === "session_log") return "auto";
  if (s.providerId) {
    const ps = usedBy(s, providers);
    return ps.length === 0 || ps.some((p) => p.quotaEnabled) ? "auto" : "refresh";
  }
  return officialMode(s.harness, settings);
}

/**
 * Card titles that tell same-name accounts apart (several keys all called "Kimi For Coding").
 * Within a platform, when two or more accounts share a name: the one in use gets "· 使用中", the
 * others are numbered in a stable order (by first provider id): "· 2", "· 3". A name the user gave
 * an account is shown as is. Never derived from the key.
 *
 * Official logins (2026-12, `QuotaView.loggedIn`): when a harness has seen several logins, the one it
 * uses now gets "· 使用中" and a replaced one `switched(v)` ("· 已切换账号 · 上次使用 2 小时前"), or
 * its plain name where the caller shows that on its own (the 订阅 card's status line).
 */
export function displayNames(
  views: QuotaView[],
  settings: AppSettings | undefined,
  providers: ProviderConfig[] | undefined,
  inUse: string,
  switched?: (v: QuotaView) => string,
): Map<string, string> {
  const out = new Map<string, string>();
  const buckets = new Map<string, QuotaView[]>();
  const logins = new Map<string, QuotaView[]>();
  for (const v of views) if (isOfficial(v) && v.loggedIn != null) logins.set(v.snapshot.harness, [...(logins.get(v.snapshot.harness) ?? []), v]);
  const handled = new Set<QuotaView>();
  for (const vs of logins.values()) if (vs.length > 1 && vs.some((v) => v.loggedIn === true)) vs.forEach((v) => handled.add(v));
  const previousNumber = new Map<QuotaView, number>();
  for (const vs of logins.values()) {
    const previous = vs.filter((v) => !v.loggedIn && handled.has(v) && !viewLabel(v, settings?.accountLabels));
    if (previous.length > 1) {
      previous.sort((a, b) => accountId(a.snapshot).localeCompare(accountId(b.snapshot)));
      previous.forEach((v, i) => previousNumber.set(v, i + 2));
    }
  }
  for (const v of views) {
    const id = accountId(v.snapshot);
    const base = accountName(v.snapshot, settings, providers, v.aliases);
    out.set(id, base);
    if (viewLabel(v, settings?.accountLabels)) continue;
    if (handled.has(v)) {
      if (v.loggedIn) out.set(id, `${base} · ${inUse}`);
      else {
        const n = previousNumber.get(v);
        out.set(id, [base, n, switched?.(v)].filter(Boolean).join(" · "));
      }
      continue;
    }
    const k = `${vendorOf(v)}\u0000${base}`;
    buckets.set(k, [...(buckets.get(k) ?? []), v]);
  }
  const order = (v: QuotaView) => usedBy(v.snapshot, providers, v.aliases).map((p) => p.id).sort()[0] ?? v.snapshot.providerId ?? v.snapshot.accountKey;
  for (const vs of buckets.values()) {
    if (vs.length < 2) continue;
    vs.sort((a, b) => order(a).localeCompare(order(b)));
    const active = vs.find((v) => usedBy(v.snapshot, providers, v.aliases).some((p) => p.activeInHarness));
    let n = active ? 2 : 1;
    for (const v of vs) {
      const id = accountId(v.snapshot);
      const base = out.get(id) ?? "";
      if (v === active) out.set(id, `${base} · ${inUse}`);
      else out.set(id, n++ === 1 ? base : `${base} · ${n - 1}`);
    }
  }
  return out;
}

/** Where a provider entry is used: its harness; cc-switch's claude-desktop entries (`ccs:claude-desktop:…`) map to Claude. */
export function entryApp(p: ProviderConfig, desktop: string): string {
  if (/^ccs:claude[-_]desktop:/.test(p.id)) return desktop;
  return p.app ? harnessMeta(p.app).name : p.name;
}
