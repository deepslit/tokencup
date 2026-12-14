import type { Harness, ProviderConfig } from "@tokencup/contract";

/** Harnesses whose official login has an entry of its own (`official:<harness>`); no switching (0.10.0). */
export const OFFICIAL_APPS: Harness[] = ["claude", "codex", "gemini"];

export const officialId = (app: Harness) => `official:${app}`;

/** `official:<harness>` entries (kind `official_login`) switch a harness back to its own login. */
export const isOfficialEntry = (p: ProviderConfig) => p.kind === "official_login" || p.id.startsWith("official:");

/** Also cc-switch's own official-login entries ("Claude Official"): no base URL, nothing to configure. */
export const isOfficialLike = (p: ProviderConfig) => isOfficialEntry(p) || (p.origin === "cc_switch" && !p.baseUrl);

/** Backend reports a balance in CNY etc. as an error string (USD-only `creditsUsd` for now). */
export const isNonUsdBalance = (error: string | null | undefined) => !!error && /currency other than USD/i.test(error);
