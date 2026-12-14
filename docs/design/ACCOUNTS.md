# Zero-config discovery and accounts

Status: approved (2026-12-06). It replaces provider switching (PROVIDERS.md "Provider switching") and the
"Claude off until enabled" network rule.

## Goal
After installing Tokencup, the user sees all their harnesses and subscriptions at once, with nothing to configure.
Tokencup doesn't switch accounts. It records which accounts were logged in and counts each one separately.

## 1. Discovery (first run and every sync, read-only)
| What | Where |
|---|---|
| Installed harnesses | Their log dirs (docs/ARCHITECTURE.md) |
| Official logins | Each harness's own credential file: Claude `~/.claude/.credentials.json` (macOS keychain item), Codex `~/.codex/auth.json`, Antigravity / Gemini OAuth files, Kimi Code login |
| Third-party key plans | Harness configs: Claude `settings.json` `env.ANTHROPIC_BASE_URL` + `ANTHROPIC_AUTH_TOKEN` / `ANTHROPIC_API_KEY`; Codex `config.toml` `model_providers.*` (`base_url`, key only if stored in the file); Kimi / Gemini equivalents. Also cc-switch's DB, read-only (`mode=ro`), as before. |

- Credentials are read only at the moment of a quota request and held in memory. They are never stored, logged or
  sent anywhere but that vendor's own quota endpoint (and, for Claude, Anthropic's
  profile endpoint, §3 "Claude token identity").
- Tokencup writes nothing outside its own data dir.
- Manual "API Key" entry stays only as a fallback, under Settings → 高级. Its keys go to the OS keychain as before.

## 2. Quotas
- **Claude:** API first: the OAuth token from Claude Code's credentials, through Claude Code's own proxy (B22).
  - On 403 / unreachable / timeout, fall back to the Claude Code CLI:
    `claude --tools "" --no-session-persistence -p -- /usage`, run in a probe dir inside Tokencup's data dir.
  - Only for CLI ≥ 2.1.178 (`claude --version`). Older versions would send "/usage" to the model as a prompt and
    spend tokens.
  - Parse "current session" / "current week" percentages and resets. Snapshot `source = cli`.
  - If both fail, automatic polling for Claude pauses with the reason on the card, and the next manual refresh
    tries again.
- **Public releases keep the API-first default** (decided 2026-12-12; cc-switch does the same for Claude and Codex).
  - Known risk: Anthropic's "Authentication and credential use" terms restrict third-party use of Claude.ai
    credentials and allow enforcement without notice. A popular tool doing it is not permission.
  - So: only the local token, only Anthropic's quota / profile endpoints, never stored or forwarded, never used for
    model requests. The README and first-run summary say so, and the per-harness off switch stays easy to find.
  - The CLI fallback must keep working, so a release can switch the default if the API is blocked.
  - Google logins stay excluded (below), although cc-switch reads them.
- **Default network mode** (changes PROVIDERS.md "Network rule"): every official subscription is **automatic** by
  default, Claude included.
  - Adaptive cadence (B27).
  - No fetch while no Tokencup window is visible.
  - The user can switch any source off.
- Codex, Antigravity and key plans: unchanged.

## 3. Accounts and attribution (no switching)
- **Account identity:** `accountKey` = hash of the vendor account id (or of the key for key plans), as today.
- **Claude token identity.** Claude Code's credentials file carries no account id; `.claude.json` `oauthAccount` names
  the last account Claude Code itself signed in. Another tool can replace the credentials with a different account's
  token and leave `.claude.json` alone (seen in practice: the two named different plans in the same config dir). So:
  - The `.claude.json` account is the token's identity only when their plans agree (credentials
    `subscriptionType` / `rateLimitTier` vs `oauthAccount.organizationType` / `organizationRateLimitTier`), or when
    the credentials carry no plan.
  - On disagreement, Tokencup may ask Anthropic who the token is: `GET https://api.anthropic.com/api/oauth/profile`,
    same token, same proxy and timeout as the usage call. Once per token (in-memory fingerprint), never while no
    window is visible, never stored. This is the only call besides the quota endpoints that a harness credential may be sent to.
  - Unresolved (expired token, offline, 4xx): the token gets a provisional key of its own (hash of config dir +
    "unverified" + plan), labelled "<plan> (未确认账号)". Its plan, quota and login interval never go to the
    `.claude.json` account. When the profile call later resolves it, provisional rows move to the real key.
  - A provisional login interval starts at the credentials file's mtime (its sign-in), not at first observation.
    Earlier events on that device stay with the `.claude.json` account: Claude Code's own last sign-in.
- **Google plan (Antigravity / Gemini logins): never asked over the network.**
  - Google's Antigravity terms forbid using its credentials (OAuth tokens) in third-party software; accounts were
    suspended for calls like `loadCodeAssist` from other tools. There is no official public endpoint for the plan.
  - So Tokencup never reads or sends a Google OAuth token (AGENTS.md). The plan comes only from what Google's own
    programs report: the `agy usage` payload's `plan`, when present (today it carries none, checked
    2026-12-07).
  - Otherwise the plan stays unknown, and the payback entry asks the user for the price once (`manual` after that).
  - B51's `loadCodeAssist` call was removed before release (B52); it never ran outside tests.
- **Evidence without an account (`default`), every harness**, not only Codex and Claude Code.
  - Some sources carry a plan or quota but no account: Codex rollout `rate_limits`, Antigravity's local quota
    cache, any reader that falls back to the `default` key.
  - When the device has exactly one known login for that harness and vendor, their rows belong to that account.
  - With several logins, the login interval containing the row's time decides.
  - With no login at all, the rows stay under `default`, but no subscription is suggested for them.
  - No `default` account is ever shown next to a real account of the same harness and vendor, or suggested, or
    paid for.
- **No duplicate subscriptions, every harness.**
  - A plan suggestion is offered only for an account that no subscription already covers. "Covers" means:
    - the same `<harness>:<accountKey>`;
    - or the same real account through `default`, a resolved provisional key, or the same account on another device.
  - On save, two subscriptions covering one account collapse into one: `manual` > `detected` > none, then the
    older one.
- **Login timeline:** at each sync, Tokencup records which account is the active login (or active key) per
  harness. A change opens a new interval: `(harness, accountKey, fromMs, toMs?)`.
- **Usage attribution:** each event goes to the account whose interval contains its timestamp, then via the
  model → vendor table (SUBSCRIPTIONS.md).
  - Events before the first recorded interval go to the earliest known account of that harness / vendor, and
    `usageEstimated = true`.
- **Logged-out accounts** (the harness now uses another login): the last known quota, `loggedIn = false`,
  `lastLoginMs`. The card says "未登录 · 上次 3 天前". Usage stays attributed.
- Hidden / pinned / labels: unchanged (`AppSettings.hiddenAccounts`, `pinnedAccounts`, `accountLabels`).

## 4. Removed
- Provider switching: commands `switch_provider`, `undo_provider_switch`, `get_provider_switches`, the harness
  config writes, backups and the UI.
- `ProviderConfig.switchable` / `switchBlocked` / `activeInHarness`: kept for one release as read-only facts.
  `activeInHarness` still tells which entry a harness uses.
- AGENTS.md's write exception for switching.

## 5. UI
- **First run:** a one-screen summary, "发现 4 个 harness · 5 个订阅", listing them with marks. No form.
- **订阅:** accounts by vendor as now, plus "未登录 · 上次 X" for logged-out ones. "添加账号" moves to Settings →
  高级.
- **Harness:** read-only. Per harness: the current account or provider, model, today's usage, tok/s, CPU / memory.
- **Widget rings:** see WIDGET-TIERS.md.

## 6. Dead entries and duplicate accounts
The 订阅 page could list more accounts of a vendor than the user really has. For example, with Kimi:
- cc-switch can hold several "Kimi For Coding" keys for Claude Code (live accounts with different quotas, and expired
  keys), plus copies for Claude Desktop.
- There can also be a Kimi Code login whose token expired, and a "Kimi Official" entry.

Keys of one account hash differently, and an OAuth login shares no identifier with an API key. So `accountKey` alone
can't tell that they are the same. Two general rules handle this.

### Rule 1: dead entries fold away (`QuotaView.stale`)
- An account is **stale** when all of these hold:
  - its newest successful fetch is older than 24 h, or there was none, while fetches have been attempted since;
  - it served no usage in the last 14 days (`usage.lastUsedMs`, across every key of the view);
  - it is not pinned.
- A transient error (offline for an hour) never makes an account stale, and neither does an account in active use.
- The UI:
  - folds stale accounts into a collapsed "已失效 (n)" group at the bottom of 订阅;
  - leaves them out of account counts, the first-run summary, the widget, and the overview subscription selector;
  - in payback, folds their cards the same way. Their past cycles stay viewable.
- A successful fetch (re-login, renewed key) clears it.
- Quota fetches for stale accounts back off to at most once per 6 h, since a dead key needn't be retried every few
  minutes.

### Rule 2: the same account behind two entries merges (`QuotaView.aliases`)
- **Evidence:** two accounts of the same vendor match when **3 consecutive fetch pairs** agree:
  - each pair was fetched within 5 min of each other;
  - both pairs have the same window set (`kind` / `scope`);
  - `usedPercent` is within 0.5 points;
  - `resetsAtMs` is within 60 s.
- **Not evidence:** pairs where every window is at 0 % or has no reset time. Idle accounts can look alike, so they
  don't count.
- **Primary:** the merged view keeps one key:
  1. an official login (a harness's own sign-in) over an API key;
  2. then the newest successful fetch;
  3. then the older key.

  `aliases` lists the others. Their snapshots are not returned separately, and `usage` sums every key.
- **Settings by key:**
  - a label, pin or hide set on any key applies to the view;
  - the view is hidden only when every key is hidden.
- **Persistence:** the merge is stored, so it doesn't flicker. It splits again after 2 consecutive pairs disagree
  clearly (usedPercent > 2 points apart, or resets > 5 min apart).
- **Subscriptions:** aliases count as the same account for "No duplicate subscriptions" (§3).
  - Two subscriptions covering one merged account collapse by the existing rule: `manual` > `detected` > none, then
    the older one. The backend emits `settings://changed`.
  - Payback and the 0.17.0 subscription scope credit usage from every key of the view.
- **Google:** Google accounts (Antigravity / Gemini) match only on what `agy usage` and local files report. No token
  is ever read.

### Contract (0.25.0)
- `QuotaView.stale?: boolean | null`.
- `QuotaView.aliases?: string[] | null`: `"<harness>:<accountKey>"` keys merged into this view.

## Contract (0.10.0)
- `QuotaView.loggedIn?: boolean`: this account is the harness's current login or active key.
- `QuotaView.lastLoginMs?: number`: the last time it was seen as the active login.
- `QuotaView.usageEstimated?: boolean`: part of `usage` was attributed by the fallback rule.
- Switching commands are removed from `COMMANDS` / `DataSource` when B30 lands.
