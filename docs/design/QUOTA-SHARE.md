# Quota share: what percent of my subscription did this use?

Status: redesign approved (2026-12-10). Contract 0.28.0, which replaces 0.27.x semantics.
Backend B90.

Requirements:
- Show what percent of the weekly subscription was used. Subscribers care about this more than about dollars.
- Account for models having different quota multipliers.
- Show it in most places that show a price, as a card of equal importance.
- Extrapolate longer ranges, such as 30 days, from a few days of evidence. When there isn't enough data, say so.
- It is an estimate and may differ from the vendor's number. Never force the two to match.

## Why the redesign
0.27 allocated each observed rise of the vendor's percent to the requests since the previous rise. It forced every
window to reconcile exactly, and that needed patches:
- "other" for rises with no requests;
- "before tracking" for usage Tokencup never saw;
- false windows from account switches and stale readings;
- no percent at all before the first quota reading.

Ranges of 7 and 30 days looked identical, and new users saw numbers built on one or two rises.

## Principle: learn a rate, apply one formula everywhere
For each pool, Tokencup learns how much quota a dollar of API-equivalent usage costs. The vendor percent teaches the
model and checks it. It is never something to split up.

```
estimated percent of a request = cost_usd × weight(model) × rate(pool)
```

- **rate(pool):** percent of one window per USD for the pool's reference model.
- **weight(model):** the model's quota multiplier relative to the reference model, which is 1.

Every place that shows a percent uses this one formula: today, 7 days, 30 days, projects, sessions, models, payback,
recap, history before the first quota reading, and peers' synced usage.

Evidence that the rate is learnable (2026-12-10): in one real data set, the percent of a week per $100, taken by day,
stayed within about ±10 % of its mean for a Claude plan and within about ±25 % for Codex and Antigravity Gemini.

## Learning
- **Evidence.** Every rise in a pool's used percent is an observation:
  - the rise, in percent points;
  - the API-equivalent cost per model of that subscription's usage between the previous rise and this one, local and
    peer usage both included.

  - **A window the vendor restarts before its deadline** (the deadline jumps more than 30 minutes later and the new
    window began after the last reading) is a reset even when the used percent went up. The rise counts from zero at
    the new window's start, and the old window's spending since the last reading is left out. Case, 2026-12-16, a
    Codex weekly pool: a reading from the old window, read in later, put 20 hours of spending ($149) on an 8 % rise
    of the new window. That one bucket pushed the fit's error past the Low threshold, and every established model fell
    back to "no evidence".

  Aggregate observations into buckets of about 6 hours, or one window if shorter. This lets integer percents (Claude,
  Codex) average out.
- **Fit.** Non-negative least squares per pool: rise ≈ Σ over models of `a_m` × cost_m. Then `rate = a_ref` and
  `weight_m = a_m / a_ref`.
  - Use robust loss (Huber or similar), so a web-chat burst doesn't drag the fit.
  - Weight recent evidence more, with a half-life of about 14 days, so plan and limit changes are picked up.
  - **New models (B93).** A model whose share of a pool's cost jumps, for example a newly released one, is not an
    outlier. The robust loss must not down-weight buckets just because they contain a model the fit has little
    evidence for.
    - Estimate a new model's weight from the buckets since it appeared, as soon as they make the weight identifiable.
      Other models' weights stay anchored by their longer history.
    - Until then, its weight is unknown, not 1. Estimates that depend on it widen their uncertainty by its cost share.
    - The rule against jumps over 2× applies to weights with long evidence, not to a model's first estimate.
    - Case, 2026-12-11, a Claude weekly pool: after Fable 5.2 appeared and took most of the cost, the percent per $100
      in each bucket about doubled against Opus-only buckets, which implies Fable ≈ 2.5–3× Opus. The fit kept Fable at
      weight 1 and showed less than half of the official percent, with ±15 %.
  - **Drift check (B93).** If the last few buckets' predictions are all off in the same direction beyond the pool's
    uncertainty, the uncertainty widens until a refit absorbs it, and the pool is marked as adjusting. The estimate is
    never shown as confident while it is visibly off.
- **Readings while hidden (B93).** Evidence needs vendor readings during use. While no window is visible, poll a
  vendor only if its tools were used since the last reading, at most every 15 minutes. Take one reading shortly before
  a known weekly reset. Nothing is polled while idle.
- **Rises with no requests** (web chat, another tool) are residuals. They aren't allocated anywhere and don't move
  `a_m`.
- **Plans, not accounts (B91).** Rates belong to the vendor's plan. Fit per plan key: vendor, plan type from
  snapshots, window kind and scope. Pool the evidence of every account on that plan.
  - Each account keeps its own pool and percents, because each account has its own quota. All accounts on a plan use
    the plan's fit.
  - An account with little evidence of its own is still ready when its plan is ready.
  - An account whose own evidence disagrees strongly gets a diagnostic and a wider uncertainty.
  - With an unknown plan type, fall back to per-account fits.
- **Uncertainty.** Relative error of the bucket predictions, from a rolling backtest: fit on earlier buckets, predict
  the next one. Report it as one relative number, `uncertainty`, for example 0.12 for ±12 %.
- **Ready vs learning.** A pool is ready when all of these hold:
  - evidence spans ≥ 3 distinct days;
  - observed rises total ≥ 15 percent points;
  - `uncertainty` ≤ 0.35.

  Otherwise it is learning. While learning:
  - no shares are produced for that pool;
  - `needDays` is a rough estimate from the current pace of evidence, and null when there is no usage at all;
  - the UI says "还在学习：已积累 N 天，大约再用 M 天".

  The thresholds are tuning constants, set from real-data backtests in B90.

## Fast and Ultrafast on ChatGPT plans (B100, B101)
Fast keeps the Standard price but uses the included quota faster, so one model needs more than one weight. Fast and
Ultrafast are also rows of their own in every list. A row that holds requested and confirmed usage adds up their quota.
The weight details on the Models page show a requested mode as a multiple of Standard.

- **Keys.** Inside the fit, Standard and unmarked usage share the model's weight. Each accelerated mode has its own key,
  and requested and confirmed modes are separate because their dollars differ (Standard rate against Fast rate).
- **Published multiples.** `quota_share/official.rs` is the only copy, with source and read date. A mode starts at
  multiple × the model's weight, marked `default`. A confirmed mode divides out its price ratio. A model without a
  published multiple follows the rule for unknown weights.
- **Learning.** Until a mode has 12 points of evidence of its own and its model has 3, its cost × multiple counts as
  Standard cost in the fit. So a little Fast can't move Standard. After that it is fitted as its own column. A result
  more than 2× away from the published multiple needs a second fit that agrees.
- **ChatGPT Business** counts Fast at the Standard rate through 2026-12-31 (UTC). Requested Fast uses the Standard
  weight on those plans until then, in evidence and in reads. Ultrafast is not part of the exception.
- **Upgrade.** Requests from before the markers get them from usage replay 1 of the Codex parser, which parses only
  rollouts with an accelerated setting. Saved Codex fits stay in use as they were until it ends, at most two days. Then
  each plan is refitted once, so estimates move once. Codex evidence saved earlier is rebuilt from events.
- **Not covered.** A request priced with an API key can't be told apart locally, so a Fast preference there is also
  priced at Standard.

## Applying the rate
- **Which usage.** Usage that belongs to the subscription, by the existing attribution rules: account timeline,
  routes, B82's switch rules. API-key and pay-as-you-go usage never gets a percent.
- **History before the first quota reading.** Use the fit of the plan in force then, if known, or else the earliest
  fit of that subscription. Mark these shares `extrapolated`.
  - Usage before the subscription was ever seen gets no percent at all, for example usage of another account that
    Tokencup never saw in a quota snapshot.
- **Peers.** Peer synced usage uses the same formula on its synced costs. The all-device views simply add it.
- **Windows.** A range that spans several windows adds percents, so a total can pass 100 %, meaning "1.3 weeks of
  quota".

## Comparing with the vendor number
- `estimatePercentNow` is the formula applied to the current window's usage, from the window start
  (`resetsAt − length`) to now, local and peers.
- Overview shows the estimate for the selected range and its progress bar. Its tooltip describes the limits of recorded usage. Cloud tasks and unlinked devices can be missing.
- Detail views can show the weekly estimate next to the vendor number and never force them equal, for example
  "本周估算 ≈83%（±8%）· 官方 89%".
  - The difference covers web usage, usage before tracking, and model error. The UI explains this on hover:
    "差值包括网页端用量、开始记录前的用量和估算误差".
  - "当前窗口" is never used as a label.

## Which window
Weekly, everywhere, decided on 2026-12-10. The UI never asks for `window: "five_hour"`.
- Subscriptions with no weekly window show dollars only.
- Claude's `weekly_opus` and `weekly_sonnet` are pools of their own, with only their models.
- The Quotas page and the quota rings still show every vendor window.

## Where it shows
"Same importance as price": wherever a page has a cost **card**, add a quota card of equal weight. In tables and
rows, the percent sits next to the dollars.

| Place | What |
|---|---|
| Widget | Under today's cost: "周额度 ≈x%" of the top pool; hover lists all |
| Overview | A "额度" card next to the cost card. The harness, model and project tables get a % column. The cost chart toggles 美元 / 额度 |
| Projects | List: % column; detail: a quota card per pool |
| Sessions | List: % column; detail: a quota card |
| Models | % per model, plus the multiplier card from `get_quota_weights` |
| Payback | Each cycle's quota split by project |
| Recap | A quota card beside the money card |

Display rules:
- Always "≈". Show `±uncertainty` on the cards; tables show "≈" only.
- Extrapolated values are marked "推算" on hover. In charts, draw them dashed or lighter.
- Never sum percents across pools. Show one chip per pool, highest first, or the top one plus "+N".
- A learning pool shows its learning state instead of a number, never 0 %.

## Contract 0.28.0
- `get_quota_shares({ range, group, window?, scope? })` → `QuotaShares { pools, rows }`.
  - `group`: `total | harness | model | project | session | day | hour`.
  - It honours `scope.devices` and `scope.subscription`.
- `QuotaSharePool { id, subscriptionId, label, harness, windowKind, scope, usedPercentNow, estimatePercentNow, rate }`
- `QuotaRate { status: learning|ready, percentPerUsd, uncertainty, evidenceDays, evidencePercent, needDays,
  trackedFromMs }`
- `QuotaShare { poolId, percent, extrapolated }`
- Removed from 0.27:
  - `QuotaShares.other`, `QuotaShareOther`;
  - `QuotaSharePool.reconciled`, `current`, `coveredFromMs`, `QuotaShareWindowSplit`;
  - `QuotaShare.estimated`, which became `extrapolated`.
- `get_quota_weights()` → `QuotaModelWeight[]`, unchanged.
- The event `quota-shares://updated` fires when a fit changes or new usage changes visible shares, coalesced to at most
  once per second. Because shares now move with every request, coalesce to once per 5 s while usage is streaming.

## Cost budget
- **Shares are a linear read model.** Per pool, the percent is Σ over models of `a_m` × cost_m. Compute it from
  per-hour cost rollups by (subscription, plan, model, project, session), never per event at read time.
  - `get_quota_shares` must stay under 20 ms for 30 days grouped by session, cached per (usage revision, fit
    revision).
- **Fit:** at most once per hour per pool, and only when new rises arrived. Under 50 ms.
- **No per-event allocation tables.** The 0.27 allocation tables are dropped after the new path is live, in a one-time
  paced cleanup.
- **Upgrade:** fitting over existing snapshots is cheap. It is paced and resumable under UPGRADE-REPLAY, and the
  current pools are fitted first.
