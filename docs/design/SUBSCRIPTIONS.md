# Subscriptions first: group by who you pay, rank by what you use

Status: approved (2026-12-05). Backend B18; UI by the frontend. Contract 0.8.0.

## Problem
Quotas were grouped and labelled by harness. A Kimi key configured in Claude Code showed up as "Claude · 每周 100%",
so a main Claude subscription looked exhausted. Rarely used plans also took over the widget's
"tightest quota" slot.

## Rules
1. **One card = one subscription account.**
   - Group by `QuotaView.vendor` (platform: `anthropic`, `openai`, `google`, `kimi`, `zhipu`, `mimo`, …).
   - Never label a window with the harness name. Windows show "5 小时 / 每周 / Fable 每周 / Credits", prefixed by
     `QuotaWindow.scope` when an account has several pools.
   - Harnesses appear only as "用于：Claude Code、Claude 桌面版".
2. **Usage is attributed to the subscription that served it** (last 7 days, from usage events):
   | Event | Subscription |
   |---|---|
   | harness `antigravity` (any model, incl. Claude Sonnet inside agy) | the Antigravity / Google account |
   | harness `codex`, OpenAI model | the Codex official account |
   | harness `claude`, Anthropic model | the Claude official account |
   | harness `kimi` | the Kimi Code login (or a Kimi API account when Kimi Code runs on a key) |
   | any harness, third-party model (`kimi*`, `k\d*`, `glm*`, `mimo*`, `minimax*`/`abab*`, `deepseek*`, `doubao*`, `qwen*` …) | that vendor's account: the provider entry active in that harness, else the vendor's most recently fetched account |
   | anything else | unattributed (not shown) |
   Model → vendor detection is one table in `crates/insights`, unit-tested.
   **Route first (2026-12-07).** When the route timeline (ANALYTICS.md A.3) places the event:
   - route = a provider entry (cc-switch or manual) → the event belongs to that provider's account, whatever the model,
     and never to the harness's official account (a relay serving `claude-*` models is not the Claude plan);
   - route = official → the table above, official rows only (a third-party model on an official route stays
     unattributed);
   - no route (before the timeline began, or a harness without the signal) → the table above, unchanged. History is not
     guessed.
3. **Frequent subscriptions first.**
   - `frequent` = at least 20 requests in the last 7 days, or at least 2 % of all attributed requests.
   - `get_quotas` order:
     1. pinned (`AppSettings.pinnedAccounts`, keys `"<harness>:<accountKey>"`);
     2. frequent, by 7-day requests (descending);
     3. the rest, by vendor then label.
   - The UI collapses the rest into one line: "其他 N 个订阅 · 最紧：Kimi 已用完".
4. **Widget / overview "tightest quota"** is chosen among pinned + frequent accounts only. Only when none exist, it
   falls back to all accounts. Hidden accounts are never chosen.
   - `TightestQuota` gains `vendor`, `accountLabel`, `scope`, so the widget can say "Claude Max · 5 小时" and never
     shows a bare harness.

## Overview card: the two windows per subscription (2026-12-05)
The overview quota card shows at most **two bars per subscription**: the one that stops you soonest (short slot) and
the one that sets your budget (long slot). The Quotas page keeps showing every window.

Generic rule, applied by the frontend on `QuotaView.snapshot.windows` (no backend change):
1. **Short slot:** `five_hour`; else a `3h` window; else `daily`.
2. **Long slot:** `weekly`; else `monthly` (incl. Codex "30 days"); else a plan-period window (`Credits` with a
   reset time, e.g. MiMo).
3. Per-model windows (`weekly_opus`, `weekly_sonnet`, other kinds labelled "<Model> weekly") and windows without a
   reset (pay-as-you-go `Credits`, extra usage) never take a slot.
   - **Exception:** if such a window is at ≥ 90 % and above both slots, show it as a small red line under the bars
     ("Opus 每周 95%"), because it really blocks that model.
4. **Several pools** (`scope`, agy): use the pool whose higher slot is tighter, and prefix both bars with the pool
   ("Gemini · 5 小时"). If `scope` is null on older snapshots, infer it from the label prefix before " 5h" /
   " weekly".
5. If only one slot exists, show one bar. Balance-only accounts show the balance text, no bar.

What this gives for each supported provider:
| Provider | Short slot | Long slot | Not on the overview |
|---|---|---|---|
| Claude (official) | 5 小时 | 每周 | Opus / Sonnet / Fable 每周, OAuth apps / Cowork / Design 每周, extra usage |
| Codex (ChatGPT) | 5 小时 | 每周 | — (plans without 5h, e.g. Pro Lite: 每周 only; free: 每天 + 30 天) |
| Antigravity | tighter pool's 5 小时 | same pool's 每周 | the other pool, Argon 每周 |
| Kimi Code | 5 小时 | 每周 | — |
| Zhipu GLM Coding Plan | 5 小时 | 每周 | 每月 (MCP / tool calls) |
| MiniMax Coding Plan | 5 小时 | 每周 (when the plan has one) | — |
| Volcengine Ark Coding Plan | 5 小时 | 每周, else 每月 | — |
| Xiaomi MiMo Token Plan | — | plan credits (period reset) | — |
| Ollama / monthly allowance plans | — | 每月 | — |
| Balance-only APIs (DeepSeek, OpenRouter, …) | — | balance text | — |
| Anything else | by the generic rule | | |

## Hidden projects still count (2026-12-06)
Hiding a project removes it from project lists and analytics. It does not change what a subscription was used
for: payback (`get_subscription_roi`, `get_subscription_history`) and quota usage count hidden projects' usage
too. Before this rule, payback dropped it.

## Every subscription on the Quotas page is in payback (2026-12-07)
Problem: auto-add needed a known plan and dates, so official logins whose plan Tokencup cannot read (such as
Antigravity accounts: quota windows but `plan: null`) never reached payback.
- **Rule:** every official-login account with a quota card (Claude, ChatGPT/Codex, Google/Antigravity, Kimi Code,
  Gemini, …; not API-key plans, which have no monthly price) gets a payback entry automatically:
  `id = "<harness>:<accountKey>"`, `billingSource = detected`.
  - Same dedup as ACCOUNTS.md §3 "No duplicate subscriptions": never for `default`, never twice for one account.
  - `dismissedPlans` is still honoured.
- **Plan known** → label and price from the plan table.
- **Plan unknown:**
  - label "<Harness> 订阅";
  - `monthlyUsd = 0`;
  - the UI asks for the plan or price only, as today for unknown prices.
  - Payback still shows usage (API equivalent) and the multiple shows "—" until a price exists.
- **Billing day unknown:** day 1, until a source reports one or the user edits it (which makes it `manual`).
- When a plan becomes known later (the vendor starts reporting it), a `detected` entry follows. `manual` never
  changes.
- **Google plan detection:**
  - Only the Antigravity CLI quota payload's `plan`, when present. No network call: Google forbids using its OAuth
    tokens in other software (ACCOUNTS.md §3 "Google plan").
  - A plan id or name maps through the plan table (`g1-pro-tier` / "Google AI Pro", ids containing `ultra` /
    "Google AI Ultra"). Unknown ones keep the name and ask for the price.
  - No plan: "<Harness> 订阅" at $0, and the UI asks for the price once.
- **Plan table additions** (USD/month, editable by the user like all prices):
  - Google AI Pro $19.99;
  - Google AI Ultra $249.99.

## Plan dates (2026-12-06)
The user should not have to type them. Billing day and start date come from the harness's own local login record. No
network call, no new file.

| Plan | Source (read-only) | `billingDay` | `sinceMs` |
|---|---|---|---|
| Claude (Pro / Max) | `.claude.json` `oauthAccount.subscriptionCreatedAt` (the file the Claude identity already reads) | day of month of that date | that date |
| ChatGPT (Codex) | `~/.codex/auth.json` id_token claims `https://api.openai.com/auth`: `chatgpt_subscription_active_until` (and `_start`) | day of month of `active_until` | null: `active_start` may be the current period, not the first one, and must not cut history |
| Kimi, GLM and other coding plans | their quota endpoints report window resets only | not detected | not detected |

- Day of month in local time, clamped to 1..=28 like today.
- **Auto-add.** When an official Claude or ChatGPT login with a known plan has dates, the backend adds a subscription
  `id = "<harness>:<accountKey>"`, `billingSource = detected`, unless that id exists or is in
  `AppSettings.dismissedPlans`. Price from the known plan table; unknown → 0 and the UI asks for the price only.
- **Refresh.** A `detected` subscription follows its source when the dates change. `manual` (or null) is never
  touched.
- **One-time upgrade of old entries.** A subscription with no `billingSource`, an id `<harness>:<accountKey>` (accepted
  from a detected-plan suggestion) and `billingDay == 1` was never edited from the old default: it becomes
  `detected` and takes the detected dates. Any other old entry becomes `manual`.
- **UI.** A detected subscription shows "自动获取". Editing its billing day or start date sets `manual`. Deleting it
  adds its id to `dismissedPlans`.
- Settings changes made by the backend are saved and broadcast with `settings://changed`.

## Plan changes (2026-12-06)
Upgrades should be picked up for every vendor where possible. Evidence from a Claude billing page: after an upgrade
from Pro to Max in the middle of a cycle, the charge was pro rata and the renewal day moved to the upgrade day.
`subscriptionCreatedAt` still gave the first subscription date, so B35's billing day was wrong.

- **Plan-change log**, per `(harness, accountKey)`: `from_plan`, `to_plan`, `at_ms`, `source`. Inputs, read-only:
  - every quota snapshot's `plan` (all vendors);
  - local login records (Claude `subscriptionType` / `rateLimitTier`, Codex id_token `chatgpt_plan_type`);
  - history where it exists locally: Codex rollout `rate_limits.plan_type`, Tokencup's own snapshot history, and any
    other local record found (cc-switch DB read-only, harness caches). Backfill once.
- **Direction** from a per-vendor tier order (e.g. Claude `pro` < `max_5x` < `max_20x`). Unknown order → "changed",
  never guessed as an upgrade.
- **Effect on a `detected` subscription:**
  - label and price follow the new plan;
  - billing day: a vendor-reported date always wins (Codex `active_until`); otherwise only where the vendor's rule is
    known. Anthropic: an upgrade restarts the cycle on the upgrade day; a downgrade takes effect at renewal and keeps
    the day. Other vendors: unchanged until their rule is confirmed;
  - `sinceMs` stays the first subscription date.
- `manual` subscriptions are never changed.
- **Payback history** prices each cycle by the plan in effect (prorated by days when it changed inside the cycle) and
  reports `SubscriptionRoi.plan` / `planChangedMs`.

## Contract (0.8.0)
- `QuotaView`: `vendor: string`, `usage: SubscriptionUsage { requests7d, tokens7d, costUsd7d, lastUsedMs }`,
  `frequent: boolean`, `pinned: boolean`.
- `TightestQuota`: `vendor?`, `accountLabel?`, `scope?`.
- `AppSettings.pinnedAccounts: string[]`.

## Sessions (same review, LIVE-SESSIONS.md)
- No "jump back to the session" feature: Tokencup can only open its own window.
- `waiting_input` is shown as **本轮完成** (turn done), not "等你回复". No amber, no pulse, no "等你 N 个" count.
  The widget shows "运行中 N" plus recently finished sessions that fade out.
- `waiting_approval` stays as a small, unobtrusive marker "可能需要确认". It is the only state where the agent really
  waits for the user, and it is labelled a guess.
