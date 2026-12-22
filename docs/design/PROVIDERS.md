# Provider configs and API-key plans (MiMo, Kimi, GLM, MiniMax …)

Status: approved direction (2026-12-05). Backend task B15; UI in Settings → Providers and on the Quotas page.

## Sources
1. **Official logins already on the machine** (Claude OAuth, Codex/ChatGPT, Kimi Code, Antigravity, Gemini, Grok):
   detected automatically, no setup. When they are queried follows the network rule below.
2. **cc-switch, if installed** (`~/.cc-switch/cc-switch.db`, read-only, `mode=ro`): its provider list is read
   by default (`AppSettings.readCcSwitch`, default true).
   - Names and base URLs are shown.
   - Keys are read from cc-switch **only at the moment a quota is fetched**. They are never copied, stored,
     logged or displayed.
   - Tokencup never writes to cc-switch.
3. **Manual providers**: when there is no cc-switch, or for anything missing, the user adds name + base URL +
   API key. The key goes to the **OS credential store** (Windows Credential Manager / macOS Keychain, crate
   `keyring`). Only `hasKey: true` is kept in Tokencup settings.

## Network rule (2026-12-05)
Every source has one of three modes. The user can change any of them, and every card has a refresh button.

| Default | Sources |
|---|---|
| **Automatic** | Everything that needs no network (logs, Codex rollouts, local files). Domestic platforms: Kimi, Zhipu `bigmodel.cn`, MiniMax `.cn` / `minimaxi.com`, MiMo, Volcengine, DeepSeek, StepFun, SiliconFlow, Qoder / CodeBuddy / WorkBuddy. |
| **On refresh** | Overseas platforms: Codex / ChatGPT API, Antigravity, Gemini, z.ai, minimax.io, OpenRouter, Ollama Cloud, … Fetched when the user clicks refresh/sync; can be switched to automatic. |

**Changed 2026-12-06 (docs/design/ACCOUNTS.md):** official subscriptions, Claude included, are **automatic** by
default. Claude checks use the OAuth usage API and can fall back to the CLI for authentication failures.
`quotaNetworkDisabled` still turns any source off.

Settings: `quotaNetworkEnabled` makes a harness automatic, `quotaNetworkDisabled` switches
it off, and `quotaNetworkAuto: false` makes every network source on-refresh. API-key providers use the same rule by
base-URL host (domestic automatic, overseas on refresh), with `set_provider_quota` as the per-provider switch.

Quota requests look up the proxy in the user-level configuration for the harness making the request.
An API-key account uses the `app` of the provider entry selected for that fetch. When several entries share
a key, the existing account preference selects one entry and one route. An entry with no `app` starts with
the process environment. The lookup reads the following files without modifying them.

| Harness | User-level proxy lookup |
|---|---|
| Claude Code | `~/.claude/settings.json` `env`, using `CLAUDE_CONFIG_DIR` or the config directory of the login being queried. |
| Codex | `~/.codex/config.toml` `[shell_environment_policy.set]`, then `[shell_environment_policy.env]` or `[env]`, using `CODEX_HOME` or the home of the login being queried. |
| Gemini CLI | `~/.gemini/settings.json` `env`, then `~/.gemini/.env`. With `GEMINI_CLI_HOME` set, look under its `.gemini` subdirectory. [Gemini CLI configuration](https://geminicli.com/docs/reference/configuration/) |
| Antigravity | `~/.gemini/antigravity-cli/settings.json` `env`, then `.env` in the same directory. `TOKENCUP_AGY_HOME` can specify the directory. The quota subprocess receives the resolved proxy variables. [AGY CLI configuration](https://antigravity.google/docs/cli/using?app=antigravity-ide) |
| Kimi Code | `~/.kimi-code/config.toml` or `KIMI_CODE_HOME`. Use `[providers.<name>.env]` for the provider that supplied the login or key, then `[env]`. For an externally configured API-key entry, use the default model's provider. [Kimi Code configuration](https://github.com/moonshotai/kimi-code/blob/main/docs/en/configuration/config-files.md) |
| CodeBuddy Code, Qoder CLI, WorkBuddy | `settings.json` `env` in `~/.codebuddy`, `~/.qoder`, or `~/.workbuddy`. Respect `CODEBUDDY_CONFIG_DIR`, `QODER_CONFIG_DIR`, or `WORKBUDDY_CONFIG_DIR`. [CodeBuddy settings](https://www.codebuddy.ai/docs/cli/settings), [Qoder settings](https://docs.qoder.com/cli/settings-reference) |
| GitHub Copilot CLI | `proxyUrl` in `~/.copilot/settings.json`, respecting `COPILOT_HOME`. [Copilot CLI settings](https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference) |
| Grok Build | Same TOML proxy fields as Codex in `~/.grok/config.toml`, respecting `GROK_HOME`. [Grok Build configuration](https://github.com/xai-org/grok-build/blob/main/crates/codegen/xai-grok-pager/docs/user-guide/26-config-reference.md) |
| DeepSeek Harness | `~/.dsh/.env`, respecting `DSH_HOME`. [DSH network proxy](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/user/guide/network-proxy.md) |
| OpenCode | `env` in the managed service's `~/.config/opencode/service.json`, respecting `XDG_CONFIG_HOME`. Foreground shell settings can be inherited from the process environment. [OpenCode service files](https://opencode.ai/docs/troubleshooting) |
| Pi | `httpProxy` in `~/.pi/agent/settings.json`, respecting `PI_CODING_AGENT_DIR`. [Pi settings](https://docs.pi.dev/latest/settings) |
| Oh My Pi | `.env` in the active agent directory, then `.env` in the active config root. Respect `PI_CONFIG_DIR`, `OMP_PROFILE` or `PI_PROFILE`, and `PI_CODING_AGENT_DIR` for the default profile. [Oh My Pi environment](https://github.com/can1357/oh-my-pi/blob/main/docs/environment-variables.md) |
| ZCode | `httpProxy` and `httpProxyNoProxy` in `~/.zcode/v2/setting.json`, respecting `ZCODE_HOME`. [ZCode network proxy](https://www.zcode.network/en/docs/install/) |
| Other harnesses | Process environment, then the OS system proxy. |

Official Claude requests validate the selected login's proxy before connecting. Invalid files, invalid
proxy values and conflicting case variants stop the check. A configured proxy takes precedence over
`NO_PROXY`. Tokencup remembers an explicit Claude settings proxy across restarts with an empty
marker under `claude-proxy-required/<config-directory-hash>` in its own data directory. No URL,
port, credentials or original path is saved. If the marker cannot be checked or created, the check stops.
If the proxy disappears, API calls and CLI renewal stop until a valid proxy is restored in that
configuration directory. Changing the proxy address is supported. On a profile that has never
specified one, process then static OS settings apply. With no proxy configured it can connect directly.

Harness-provided `HTTP_PROXY`, `HTTPS_PROXY`, and `ALL_PROXY` support lowercase spellings. A single harness
proxy covers both schemes. When a harness has no usable proxy, use the process proxy for the request scheme,
then the static Windows or macOS system proxy. A process `ALL_PROXY` applies before the OS fallback.
`NO_PROXY` uses the same configuration order. Reqwest's default configuration reads process proxies, and its
optional native system-proxy integration fills missing per-scheme settings before applying `ALL_PROXY`.
Tokencup resolves the order explicitly for both HTTP clients and the Antigravity subprocess. OS lookup uses the
enabled Windows Internet Settings proxy or the enabled HTTP/HTTPS macOS proxy. PAC, auto-discovery, and
workspace-level settings are outside this lookup.

### Polling cadence (2026-12-05; idea from token-monitor, MIT)
Applies only to sources in **automatic** mode (the network rule above decides which ones). Backend B27.
- **Base interval:** the user's poll interval setting (default 5 min).
- **Adaptive:** after each fetch, the next one for that account is due at
  `clamp(remaining% / burnRate / 4, 60 s, base)`, using the forecast's rate for the tightest window.
  - Near exhaustion it checks more often; an idle quota (rate ≈ 0) stays at the base interval.
  - A faster burn takes effect at once; a slowdown decays slowly.
- **Errors:**
  - honour `Retry-After` (capped at 1 h, ±10 % jitter);
  - otherwise back off 5 s → 10 s → … → 5 min;
  - reset on success.
  - The last good result stays (B22). The card shows a short public cause.
- Manual refresh ignores the schedule, but never a pending `Retry-After`. Then the UI says "N 秒后可刷新".
- No timer runs while nothing is due. One scheduler wakes for the earliest due account.

### Subprocess sources (2026-12-07)
Running a CLI costs memory and CPU, so it needs limits of its own. Some quotas come only from the vendor's own CLI:
Antigravity `agy usage --json`, since Google's tokens may not be used (ACCOUNTS.md §3).
- **Cost of one run** (measured 2026-12-07 on Windows):
  - `agy` is a 268 MB binary;
  - one run takes 5.6–5.9 s, peaks at 170–183 MB working set, and uses 0.8–1.2 s of CPU.
  - It is far heavier than an HTTP call, so these sources get their own cadence instead of the adaptive one above.
- **Run only when the result can have changed** (and only while a window is visible, as for all polling):
  1. new events of that harness were collected since the last run (the user is using it here);
  2. a window's `resetsAt` has passed;
  3. manual refresh, or the Quotas page opened with a result older than 5 min.
  Without any of these, at most one run per 30 min catches usage from the user's other devices.
- **Never more than one run per 5 min**, burn rate or not (manual refresh excepted), and never two runs at once.
- **Below-normal process priority**, no window, stdout read and the process dropped at once. A run that exceeds 20 s
  is killed.
- **Between runs the card shows the last result** with its age. Forecasts extrapolate from the collected events, not
  from extra runs.

## Several subscriptions on one platform
Common case: several keys of one coding plan, two Claude accounts, a work and a personal ChatGPT.
- **Account = one subscription.** Every quota snapshot has `accountKey`: a hash of the account id / email / API key
  (16 hex chars, never reversible to the key). The store and the Quotas page already key by `(harness, accountKey)`.
- **Same key, several entries → one account.** cc-switch often has the same key in several entries (one per app or
  per model). Providers whose keys hash the same share `accountKey`; the quota is fetched once and shown once, with
  "used by: Kimi For Coding, Kimi For Coding (2)".
- **Different keys → separate cards**, grouped under the platform (`QuotaSnapshot.vendor`: `kimi`, `zhipu`, `mimo`,
  `anthropic`, `openai` …), so a MiMo plan used through Claude Code sits under MiMo, not under Claude.
  Inside a group: tightest first, then by name. The widget shows the tightest account per platform, and the Large
  tier lists all of them.
- **Names.** Default label: plan name from the API, else the provider name, else "账号 2". The user can rename an
  account (`AppSettings.accountLabels["<harness>:<accountKey>"]`) or hide it (`hiddenAccounts`; data kept).
- **Official logins with several accounts.** Only the account currently logged in can be queried. Accounts seen
  before keep their last snapshot and show "上次 3 小时前 · 未登录". Extra config dirs are scanned too:
  `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, and Kimi's multiple OAuth slots.
- **Dedupe is per account.** Codex rollout snapshots are superseded only by an API snapshot of the same
  `accountKey` (both derive it from the ChatGPT account id).
- **Usage and cost stay per harness / project / model.** Logs don't say which key paid for a request, so per-account
  cost is not shown, except when exactly one account of that platform exists.

## Supported plan kinds (detected from base URL; ported from cc-switch, MIT, with attribution)
| Kind | Base URL host / path | Endpoint |
|---|---|---|
| `kimi` | `api.kimi.com` / `api.kimi.ai` `/coding…` | `GET {root}/coding/v1/usages` |
| `zhipu_cn` / `zhipu_en` | `bigmodel.cn` / `api.z.ai` | coding plan quota |
| `minimax_cn` / `minimax_en` | `api.minimaxi.com`, `api.minimax.cn` / `api.minimax.io` | `/v1/api/openplatform/coding_plan/remains` |
| `mimo_token_plan` | `token-plan-cn.xiaomimimo.com` | `GET /v1/platform/token_plan` |
| `volcengine` | `volces.com` `/api/plan`, `/api/coding` | plan usage |
| `opencode_go` | `opencode.ai` `/zen/go`, `/inference/go` | `/zen/go/v1/usage` |
| `ollama_cloud` | `ollama.com` | `/api/balance` |
| `zenmux`, `commandcode` | per cc-switch | per cc-switch |
| balance only: `deepseek`, `stepfun`, `siliconflow`, `openrouter`, `novita`, `mimo` (API) | per cc-switch `balance.rs` | credits → `QuotaSnapshot.creditsUsd` |

Unknown base URLs are listed as "no quota API". They still count for usage and cost.

## Provider switching — REMOVED 2026-12-06 (docs/design/ACCOUNTS.md §4); kept for history
Goal: users who configure providers in Tokencup don't need cc-switch as well. This is the basic cc-switch flow only,
on one page (Settings → 供应商 / Providers), not a headline feature.
- **Per harness, pick the active provider:** Claude Code (also used by Claude Code desktop), Codex, Gemini CLI first;
  more later. The page lists the providers for each harness, with the active one marked and a "切换" button.
- **Add / edit / delete** manual providers: name, harness, base URL, API key, optional model names. The same entry
  is used for quotas, so it is configured once.
- **What switching writes**, and nothing else:
  - Claude Code: the `env` keys in `~/.claude/settings.json` (`ANTHROPIC_BASE_URL`, `ANTHROPIC_AUTH_TOKEN`,
    model vars). Other keys in that file are preserved.
  - Codex: `~/.codex/auth.json` + `model_provider` / `base_url` / `model` in `~/.codex/config.toml`.
  - Gemini CLI: `~/.gemini/.env`.
  - "Official login" restores the harness's own login by removing the keys Tokencup wrote.
- **What the user sees (simplified 2026-12-05):**
  - One list per harness. "官方登录" is an ordinary entry next to the other subscriptions. Click an entry to use
    it; the active one is marked "使用中" with the hint "下次启动 <harness> 生效".
  - No "备份" (backup) or "撤销上次切换" (undo) in the UI.
  - The first switch away from the official login saves it silently (that saved copy is what `official:<harness>`
    restores). From then on it is just another entry.
  - A message appears only when something is wrong. Example: the config was changed by another program, so
    restoring the official login was refused.
- **Safe by default (internal):**
  - A copy of every file is kept before each change; the last 10 per harness are kept.
  - The write is atomic (temp file + rename). Only the provider keys are edited; the user's other settings stay.
  - Project files are never touched.
  - `undo_provider_switch` / `get_provider_switches` stay in the contract for recovery, but the UI does not show
    them.
- **cc-switch present:** its providers are listed (read-only, as above). For a harness that cc-switch manages,
  Tokencup **does not switch** and shows "在 cc-switch 中切换".
  - Why: cc-switch copies the live config back into the provider it thinks is active when you next switch there.
    A switch made behind its back would overwrite one of its saved providers with another provider's key.
  - Tokencup never writes cc-switch's database.
  - Without cc-switch, or for harnesses it doesn't manage, Tokencup switches directly.
- Keys written into harness config files are plaintext there, the same as cc-switch and the harness itself.
  Tokencup's own copy stays in the OS keychain.
- Contract (0.7.0, after B15 merges):
  - `ProviderInput` gains `app`, `models`;
  - `ProviderConfig` gains `switchable` + `switchBlockedReason`;
  - commands `switch_provider { id }` → `ProviderConfig[]`, `undo_provider_switch { app }` → `ProviderConfig[]`.
  - Backend task B17.

## Information architecture (2026-12-05)
Providers vs subscriptions was confusing, and Settings was overloaded with provider management.
Two sides, managed separately, connected by one idea: **an account is a credential (an official login or one key);
a tool uses one account.**

| Page | Unit | Content |
|---|---|---|
| **订阅** (replaces "配额") | vendor → accounts | Grouped by vendor (SUBSCRIPTIONS.md). An account is a `QuotaView` (official login) or a provider entry with a key. Provider entries with the same `accountKey` (one key configured in several harnesses) are **one account**, with "用于：Claude Code、Codex". Shows quota, 7-day usage and actions (rename, pin, hide, refresh). "添加账号" (manual key → keychain) lives here. |
| **Harness** (new; called "Harness", not "工具") | harness | One card per detected harness: "当前：Kimi · 账号 2 · kimi-k3" (the entry with `activeInHarness`), a picker of the entries for that harness (`ProviderConfig.app`), official login first, then `switch_provider`. Also today's requests, tok/s and CPU / memory (`get_resources`). A harness managed by cc-switch shows its current entry and "在 cc-switch 中切换", without a picker. |
| **设置** | — | App settings only. The provider list, keys and switching move out. The only cc-switch item left is the toggle "从 cc-switch 同步供应商" under 数据来源. |

**cc-switch stays in the background.** It is a data source, not a section of the UI. Entries read from it carry a
small "cc-switch" tag, and there is no cc-switch page, banner or explanation block. The network rule, keychain and
switching safety rules above are unchanged.

No contract change: `ProviderConfig.app` / `accountKey` / `activeInHarness` / `switchable`, `QuotaView` and
`get_resources` already carry everything.

## Contract (0.6.0)
- `ProviderOrigin`: `cc_switch | manual`.
- `ProviderConfig { id, name, origin, app, baseUrl, kind, quotaSupported, hasKey, accountKey, quotaEnabled,
  activeInHarness, lastSyncMs, lastError }`, where `app` is the harness the provider is configured for (claude / codex / …).
- `ProviderInput { id?, name, baseUrl, apiKey? }`.
- Commands:
  - `get_providers` → `ProviderConfig[]`;
  - `save_provider { provider }` → `ProviderConfig` (manual only);
  - `delete_provider { id }` → `void` (manual only; also deletes the keychain entry);
  - `set_provider_quota { id, enabled }` → `ProviderConfig`;
  - `sync_providers { ids? }` → `ProviderConfig[]` (re-read cc-switch, fetch the quotas of the given providers or
    all quota-supported ones, mark them enabled, emit `quota://updated`).
- `AppSettings.readCcSwitch: boolean` (default true); `accountLabels: Record<string,string>`; `hiddenAccounts: string[]`.
- `QuotaSnapshot.vendor`, `QuotaSnapshot.providerId` (both optional; null on old snapshots).
