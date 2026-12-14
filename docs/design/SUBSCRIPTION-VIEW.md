# Per-subscription view

Status: approved (2026-12-07). Goal: pick one subscription, for example on the Overview, and see all of its data.
Contract 0.17.0. Backend B54. UI by the frontend.

## What the user sees
- **Selector in the Overview header:** "全部 / Claude Max 5x / Claude Pro / Codex Pro / …", one entry per subscription
  in `AppSettings.subscriptions`, next to the device scope.
  - Choosing one filters every number on the page to that subscription's usage: cost, tokens, cache, charts, projects,
    models, sessions, heatmap and rhythm.
  - The page also shows that account's quota card and its payback line ("本周期 API 等价 $X · N× 月费"), from data the
    page already has (`QuotaView.accountKey`, `get_subscription_roi`).
- **Projects, Sessions, 模型榜:** these pages keep the selection while the user navigates. A chip "订阅：Claude Max 5x ×"
  clears it.
- **Entry points:** each subscription card on 订阅 and 订阅回本 links to the Overview filtered to it.
- The selection lives in the URL (`?sub=<id>`) and in memory for the app session, so it survives visiting pages that do not filter (订阅回本, 设置). It resets on restart, is not persisted in settings, and is not in the widget.

## Rule: a subscription's usage is exactly what payback credits to it
One definition, shared with payback (docs/design/SUBSCRIPTIONS.md), so the numbers always agree:
- the event's harness is in `harnesses`;
- its model matches `modelPrefixes` (empty = every model);
- its time is at or after `sinceMs` (when set);
- for a subscription tied to an account (`id = "<harness>:<accountKey>"`), the event belongs to that account under
  the attribution rules of ACCOUNTS.md §3: the login interval per device, `default` evidence, and the single-login
  rule. Peer devices' usage goes through the same rules, using their synced login intervals.
- A manual subscription without an account gets every matching event.

**Invariant (tested):** for any billing cycle, the filtered Overview's API-equivalent cost equals that subscription's
`SubscriptionRoi.apiEquivalentUsd`.

## Contract 0.17.0
- `DeviceScope.subscription?: string | null`: a subscription id; null or absent = no filter. Every read command that
  takes `scope` honours it: `get_overview`, `get_projects`, `get_project`, `get_sessions`, `get_model_stats`,
  `get_heatmap`, `get_rhythm`, `get_recap`.
- `get_subscription_roi` / `get_subscription_history` ignore it (they are per subscription already).
- An unknown id returns empty results, not an error.

## Cost
- Same budget as the unscoped reads (< 20 ms).
- The attribution is computed once per settings revision and per account login change, as a list of
  `(device, harness, account, from, to)` intervals, and then applied as a SQL range filter. No per-event lookup in
  Rust.
