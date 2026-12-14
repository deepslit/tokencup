import type { ProviderConfig, ProviderInput } from "@tokencup/contract";
import { isDomesticKind } from "@/lib/quotaMode";
import { sameProviderOrigin } from "@/lib/providerInput";
import { detectKind as kindOf } from "@/lib/accounts";
import { OFFICIAL_APPS, isOfficialLike, officialId } from "@/lib/switching";
import { hash } from "./generator";

/**
 * Mock of B15 + B17 (docs/design/PROVIDERS.md): cc-switch entries (read-only) + manual
 * ones. Several entries can share one key → same `accountKey` → one account.
 * Network rule 0.6.1: domestic plans are fetched automatically (quotaEnabled by
 * default); overseas ones only after Sync. No switching (0.10.0, ACCOUNTS.md):
 * `switchable` is always false; `activeInHarness` only says which entry a harness uses.
 * One `official:<harness>` entry per harness unless cc-switch lists one.
 */

const BASE: ProviderConfig = {
  id: "",
  name: "",
  origin: "manual",
  app: null,
  baseUrl: null,
  kind: null,
  quotaSupported: false,
  hasKey: false,
  accountKey: null,
  quotaEnabled: false,
  activeInHarness: false,
  lastSyncMs: null,
  lastError: null,
  model: null,
  fastModel: null,
  switchable: false,
  switchBlocked: null,
};

const T = Date.now();
const SEED: ProviderConfig[] = [
  // cc-switch lists the official login as a provider of its own (no base URL)
  { ...BASE, id: "ccs-claude-official", name: "Claude Official", origin: "cc_switch", app: "claude" },
  { ...BASE, id: "ccs-kimi", name: "Kimi For Coding", origin: "cc_switch", app: "claude", baseUrl: "https://api.kimi.com/coding/", kind: "kimi", quotaSupported: true, hasKey: true, accountKey: "6b1f0c9e2a7d4e31", quotaEnabled: true, activeInHarness: true, lastSyncMs: T - 4 * 60_000, model: "kimi-k3" },
  { ...BASE, id: "ccs-kimi-2", name: "Kimi For Coding (2)", origin: "cc_switch", app: "claude", baseUrl: "https://api.kimi.com/coding/v1", kind: "kimi", quotaSupported: true, hasKey: true, accountKey: "6b1f0c9e2a7d4e31", quotaEnabled: true, lastSyncMs: T - 4 * 60_000 },
  { ...BASE, id: "ccs-kimi-work", name: "Kimi For Coding", origin: "cc_switch", app: "claude", baseUrl: "https://api.kimi.com/coding/", kind: "kimi", quotaSupported: true, hasKey: true, accountKey: "d40a77e1c5b98f02", quotaEnabled: true, lastSyncMs: T - 4 * 60_000 },
  // real-world shape: 3 different Kimi keys, all called "Kimi For Coding", each listed for claude and
  // claude-desktop (cc-switch ids `ccs:<app_type>:<id>`); the third key's login expired
  { ...BASE, id: "ccs:claude-desktop:kimi", name: "Kimi For Coding", origin: "cc_switch", app: "claude", baseUrl: "https://api.kimi.com/coding/", kind: "kimi", quotaSupported: true, hasKey: true, accountKey: "6b1f0c9e2a7d4e31", quotaEnabled: true, lastSyncMs: T - 4 * 60_000 },
  { ...BASE, id: "ccs:claude-desktop:kimi-work", name: "Kimi For Coding", origin: "cc_switch", app: "claude", baseUrl: "https://api.kimi.com/coding/", kind: "kimi", quotaSupported: true, hasKey: true, accountKey: "d40a77e1c5b98f02", quotaEnabled: true, lastSyncMs: T - 4 * 60_000 },
  { ...BASE, id: "ccs-kimi-old", name: "Kimi For Coding", origin: "cc_switch", app: "claude", baseUrl: "https://api.kimi.com/coding/", kind: "kimi", quotaSupported: true, hasKey: true, accountKey: "3c5a9e7d1b0f8264", quotaEnabled: true, lastSyncMs: T - 4 * 60_000, lastError: "login expired" },
  { ...BASE, id: "ccs-mimo", name: "MiMo Token Plan", origin: "cc_switch", app: "claude", baseUrl: "https://token-plan-cn.xiaomimimo.com/anthropic", kind: "mimo_token_plan", quotaSupported: true, hasKey: true, accountKey: "91c3e5a0f7b2d648", quotaEnabled: true, lastSyncMs: T - 4 * 60_000 },
  { ...BASE, id: "ccs-glm", name: "GLM Coding Plan", origin: "cc_switch", app: "claude", baseUrl: "https://open.bigmodel.cn/api/anthropic", kind: "zhipu_cn", quotaSupported: true, hasKey: true, accountKey: "2e8d6f4b1a0c9375", quotaEnabled: true, lastSyncMs: T - 4 * 60_000 },
  { ...BASE, id: "ccs-zai", name: "Z.ai GLM", origin: "cc_switch", app: "claude", baseUrl: "https://api.z.ai/api/anthropic", kind: "zhipu_en", quotaSupported: true, hasKey: true, accountKey: "5a9e0d3c7f1b2468" },
  // domestic, accountKey not known until the first poll
  { ...BASE, id: "ccs-ark", name: "火山方舟 Coding Plan", origin: "cc_switch", app: "claude", baseUrl: "https://ark.cn-beijing.volces.com/api/coding", kind: "volcengine", quotaSupported: true, hasKey: true, quotaEnabled: true },
  { ...BASE, id: "ccs-relay", name: "某中转站", origin: "cc_switch", app: "claude", baseUrl: "https://relay.example.com/v1", hasKey: true, accountKey: "0f5e3c8a7b6d2914" },
  { ...BASE, id: "manual-deepseek", name: "DeepSeek", origin: "manual", app: "codex", baseUrl: "https://api.deepseek.com/v1", kind: "deepseek", quotaSupported: true, hasKey: true, accountKey: "c7a2b9e05d1f6384", quotaEnabled: true, lastSyncMs: T - 4 * 60_000, model: "deepseek-v4-reasoner" },
  { ...BASE, id: "manual-openrouter", name: "OpenRouter", origin: "manual", app: "codex", baseUrl: "https://openrouter.ai/api/v1", kind: "openrouter", quotaSupported: true, hasKey: true, accountKey: "e3f1a0c9b8d72645", model: "openai/gpt-6.2-sol" },
  { ...BASE, id: "manual-gemini-relay", name: "Gemini 中转", origin: "manual", app: "gemini", baseUrl: "https://gemini-relay.example.com", hasKey: true, accountKey: "7c2d9e1f0a5b3846" },
  { ...BASE, id: "manual-siliconflow", name: "SiliconFlow 余额", origin: "manual", baseUrl: "https://api.siliconflow.cn/v1", kind: "siliconflow", quotaSupported: true, hasKey: true, accountKey: "a1b2c3d4e5f60718", quotaEnabled: true, lastSyncMs: T - 4 * 60_000 },
];

const KEY = "tokencup.mock.providers.v4";

function load(): ProviderConfig[] {
  try {
    const raw = localStorage.getItem(KEY);
    if (raw) return JSON.parse(raw) as ProviderConfig[];
  } catch {
    /* ignore */
  }
  return SEED.map((p) => ({ ...p }));
}

let all = load();
const save = () => {
  try {
    localStorage.setItem(KEY, JSON.stringify(all));
  } catch {
    /* ignore */
  }
};

function officialEntries(visible: ProviderConfig[]): ProviderConfig[] {
  return OFFICIAL_APPS.filter((app) => !visible.some((p) => p.app === app && isOfficialLike(p))).map((app) => ({
    ...BASE,
    id: officialId(app),
    name: "官方登录",
    app,
    kind: "official_login",
    activeInHarness: !visible.some((p) => p.app === app && p.activeInHarness),
  }));
}

export function providerList(readCcSwitch: boolean): ProviderConfig[] {
  const visible = all.filter((p) => readCcSwitch || p.origin === "manual");
  return [...officialEntries(visible), ...visible].map((p) => ({ ...p, switchable: false, switchBlocked: null }));
}

export function saveProvider(input: ProviderInput): ProviderConfig {
  const prev = input.id ? all.find((p) => p.id === input.id) : undefined;
  if (prev && prev.origin !== "manual") throw new Error("cc-switch providers are read-only");
  if (prev?.hasKey && !input.apiKey && !sameProviderOrigin(prev.baseUrl, input.baseUrl)) throw new Error("Enter a key for the new address");
  const kind = kindOf(input.baseUrl);
  const next: ProviderConfig = {
    ...(prev ?? BASE),
    id: prev?.id ?? `manual-${(hash(input.name + input.baseUrl + Date.now()) >>> 0).toString(16)}`,
    name: input.name.trim(),
    origin: "manual",
    baseUrl: input.baseUrl.trim(),
    kind,
    quotaSupported: kind != null,
    app: input.app,
    model: input.model?.trim() || null,
    fastModel: input.fastModel?.trim() || null,
    // domestic plans are fetched automatically; overseas ones wait for Sync
    quotaEnabled: prev?.quotaEnabled ?? isDomesticKind(kind),
    hasKey: prev?.hasKey || !!input.apiKey,
    // Mock identifiers are unrelated to the key or its length.
    accountKey: input.apiKey ? crypto.randomUUID().replaceAll("-", "").slice(0, 16) : (prev?.accountKey ?? null),
  };
  all = prev ? all.map((p) => (p.id === next.id ? next : p)) : [...all, next];
  save();
  return { ...next };
}

export function deleteProvider(id: string) {
  all = all.filter((p) => p.id !== id || p.origin !== "manual");
  save();
}

export function setProviderQuota(id: string, enabled: boolean): ProviderConfig {
  all = all.map((p) => (p.id === id ? { ...p, quotaEnabled: enabled } : p));
  save();
  const p = all.find((x) => x.id === id);
  if (!p) throw new Error(`unknown provider ${id}`);
  return { ...p };
}

/** "Sync all" (ids null) skips providers the user switched off; the user's switch always wins. */
export function syncProviders(ids: string[] | null | undefined, readCcSwitch: boolean): ProviderConfig[] {
  const now = Date.now();
  all = all.map((p) => {
    if (!readCcSwitch && p.origin === "cc_switch") return p;
    if (ids && !ids.includes(p.id)) return p;
    if (!p.quotaSupported) return p;
    if (!ids && !p.quotaEnabled && p.lastSyncMs != null) return p;
    if (!p.hasKey) return { ...p, lastSyncMs: now, lastError: "no API key" };
    const accountKey = p.accountKey ?? (hash(`acct:${p.id}`) >>> 0).toString(16).padStart(16, "0");
    return { ...p, accountKey, quotaEnabled: true, lastSyncMs: now, lastError: null };
  });
  save();
  return providerList(readCcSwitch);
}

/** Providers whose quota is fetched (enabled, has key) — grouped by account (by id until the key is known). */
export function enabledAccounts(readCcSwitch: boolean): Map<string, ProviderConfig[]> {
  const m = new Map<string, ProviderConfig[]>();
  for (const p of providerList(readCcSwitch)) {
    if (!p.quotaEnabled || !p.quotaSupported || !p.accountKey) continue;
    m.set(p.accountKey, [...(m.get(p.accountKey) ?? []), p]);
  }
  return m;
}
