import type { AppSettings, Harness, ProviderConfig } from "@tokencup/contract";

/**
 * Quota network rule (docs/design/PROVIDERS.md "Network rule", ACCOUNTS.md §2 for 0.10.0):
 *  - auto:    offline sources, domestic platforms and Claude (automatic by default since 0.10.0);
 *             also anything in `quotaNetworkEnabled`
 *  - refresh: overseas platforms — fetched when the user clicks refresh / sync
 *  - off:     `quotaNetworkDisabled`
 */
export type QuotaMode = "auto" | "refresh" | "off";

/** Official logins Tokencup can query, and their default mode. */
export const OFFICIAL_DEFAULT: Partial<Record<Harness, QuotaMode>> = {
  claude: "auto",
  codex: "refresh", // rollouts are read offline anyway; the API call is on refresh
  antigravity: "refresh",
  gemini: "refresh",
  kimi: "auto",
  qoder: "auto",
  codebuddy: "auto",
  workbuddy: "auto",
};

export const OFFICIAL_HARNESSES = Object.keys(OFFICIAL_DEFAULT) as Harness[];

export function officialMode(h: Harness, s: AppSettings | undefined): QuotaMode {
  if (!s) return OFFICIAL_DEFAULT[h] ?? "refresh";
  if (s.quotaNetworkDisabled.includes(h)) return "off";
  if (s.quotaNetworkEnabled.includes(h)) return "auto";
  const d = OFFICIAL_DEFAULT[h] ?? "refresh";
  // global "automatic" off → every network source becomes on-refresh
  return s.quotaNetworkAuto ? d : "refresh";
}

/** Settings patch that puts harness `h` into `mode`. */
export function setOfficialMode(h: Harness, mode: QuotaMode, s: AppSettings): Partial<AppSettings> {
  const enabled = s.quotaNetworkEnabled.filter((x) => x !== h);
  const disabled = s.quotaNetworkDisabled.filter((x) => x !== h);
  if (mode === "off") disabled.push(h);
  // "auto" is explicit for overseas platforms; automatic defaults need no entry
  if (mode === "auto" && OFFICIAL_DEFAULT[h] !== "auto") enabled.push(h);
  return { quotaNetworkEnabled: enabled, quotaNetworkDisabled: disabled };
}

/** Plan kinds sold by domestic platforms (fetched automatically). Everything else is overseas. */
const DOMESTIC_KINDS = new Set(["kimi", "zhipu_cn", "minimax_cn", "mimo_token_plan", "mimo", "volcengine", "deepseek", "stepfun", "siliconflow"]);

export const isDomesticKind = (kind: string | null) => kind != null && DOMESTIC_KINDS.has(kind);

/** API-key providers: domestic hosts automatic, overseas ones on Sync / refresh; `quotaEnabled` is the switch. */
export function providerMode(p: ProviderConfig): QuotaMode {
  if (!p.quotaSupported) return "off";
  if (!p.quotaEnabled && (p.lastSyncMs != null || isDomesticKind(p.kind))) return "off";
  return isDomesticKind(p.kind) ? "auto" : "refresh";
}
