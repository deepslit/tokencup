# Prices: new models, offline machines, blocked networks

Status: approved (2026-12-12). Contract 0.29.0. Backend B96.

## Why
On 2026-12-11 `gpt-6.3-astra` came out. Tokencup recorded the first request at once (harness, model, tokens, effort),
but with no cost: the bundled table didn't have the model, and the daily models.dev refresh was ~5 h away. Until it
ran, today's cost was low and quota-share estimates were skewed, right when the new model was used most.

Users' machines also differ from ours:
- many are offline or on networks where models.dev is slow or blocked;
- many reach the internet only through a proxy set as the Windows / macOS **system proxy** (proxy apps' "system
  proxy" mode). The price fetch read only `HTTP(S)_PROXY` env vars, so it failed there. It failed silently: the only
  trace was a warning line in the log.

## Rules
1. **A new model never shows $0 or blank.** Every request has a price source: `listed` (a real price row),
   `estimated` (borrowed from the same family's previous version, rule 4), `manual` (the user typed it) or `none`.
   The UI marks costs from `estimated` as "估算价" and models with `none` as "无价格".
2. **Look up new models early.** When a request's model has no listed price (estimated or none), the price worker
   fetches now instead of waiting for the daily refresh:
   - at most one fetch per 10 min overall;
   - for each still-unlisted model, retry every 2 h for 24 h after it was first seen, then the daily refresh only;
   - on startup, unlisted models seen in the last 24 h restart this schedule;
   - when a fetch brings the price, reprice only that model's requests (rule 7).
3. **Same network path as quota.** The price fetch resolves its proxy like quota requests do: env vars, then the OS
   system proxy. Use one shared resolver, not a copy. The harness-specific proxy configs stay quota-only.
4. **Family estimate, fully offline.** For a model with no listed price, use the nearest *earlier* version of the
   same family from the same vendor:
   - split the id into its version (`6.3`, `5-5`, `3.1`) and the other tokens (`gpt`, `astra`; `claude`, `opus`;
     `gemini`, `pro`, `preview`);
   - candidates have identical other tokens and a lower version; pick the highest of them;
   - variant suffixes that already have their own rule (speed, rule 12; dates, effort, `[1m]`) keep it;
   - no candidate → `none`. Never a higher version, never another family (no `sol` for `astra`).
   - Example: `gpt-6.3-astra` → `gpt-6.2-astra`; `claude-opus-5-6` → `claude-opus-5-5`.
5. **Sources, tried in order.** All are public files, downloaded whole. Tokencup never sends which models it is
   looking for, and it sends nothing personal:
   1. `https://models.dev/api.json` (primary);
   2. LiteLLM's public price table through the jsDelivr CDN
      (`https://cdn.jsdelivr.net/gh/BerriAI/litellm@main/model_prices_and_context_window.json`), which is often
      reachable where models.dev isn't;
   3. the same file on `raw.githubusercontent.com`.
   A backup source fills only models the primary snapshot lacks: models.dev rates win for a model both list.
6. **Paired devices share the table.** With multi-device sync on, a device sends its latest fetched snapshot (price
   rows + `fetchedMs` + source, no usage data) to its peers. A peer takes a snapshot newer than its own and applies it
   like a fetch (rule 7). Older peers ignore the unknown section. `docs/design/MULTI-DEVICE.md` §4 lists it.
7. **Repricing is targeted.** A price change reprices only the affected models' events, in chunks off the writer
   lock. It updates their costs in rollups, quota-share evidence buckets (`costs{model}`) and the read caches, then
   emits one usage-updated event. Budget: ≤ 200 ms of work per 10 k affected events, and no full-table reprice when
   one model changed. A daily refresh that changes nothing touches no rows.
8. **Manual prices.** The user can set input / output / cache read / cache write per 1M tokens for a model (relays,
   private models, offline machines). Manual beats every other source until removed. Stored in Tokencup's DB. A blank cache read or cache write price counts
   as 0 (the form says "留空按 0").
9. **Online updates can be turned off.** `AppSettings.pricesOnline` (default on). Off: no price fetch at all; the
   bundled table, peers, manual prices and family estimates still work.
10. **Visible status.** `get_price_status` reports when the table was last updated and from where, the last attempt,
    why it failed (offline, blocked or timed out, bad response, turned off), the models still unlisted with their
    request counts and estimate source, and the manual prices. The Settings page shows it with a "立即更新" button.
11. **The bundled table is refreshed before each release.** A maintainer-run tool
    (`cargo run -p tokencup-pricing --example refresh_bundled --features net`) rewrites
    `crates/pricing/data/prices.json` from models.dev for the vendors already in it, keeping aliases and unpriced
    markers. Its diff is reviewed like code.
    `regenerate_prices` rebuilds the file and would drop rows taken from a vendor's own page. A test lists them. Today
    that is `grok-4.7 [Fast]`, from https://docs.grok.com/developers/pricing.md (read 2026-12-13).
12. **A speed is not the ordinary model (B101).** Some tools name a faster or cheaper mode in the model id: `-fast`,
    `-ultrafast`, `-flex`, `-priority`, `-highspeed`, `-ultraspeed`. Such an id gets, in order:
    1. its exact row, or an exact manual price;
    2. the row with the same speed under its model's alias (`kimi-code/k3.1-pro-highspeed` →
       `kimi-k3.1-pro-highspeed`);
    3. the model's `[Fast]`, `[Ultrafast]` or `[Flex]` price (`-priority` counts as Fast);
    4. the model's ordinary rate, marked `estimated`.
    Models whose real name ends in `-fast` (`grok-code-fast-1`, `grok-4-fast`, `grok-4-1-fast`) have only their own
    price and never borrow. The id itself is stored as the tool wrote it.
    Costs stored before this rule used the ordinary rate and were marked `listed`. Migration 26 puts those models in the
    reprice queue once, and the price worker corrects them as in rule 7.

## Contract 0.29.0 (additive)
- `PriceSource` = `listed | estimated | manual | none`.
- `RequestRow.priceSource?` and, for estimates, `RequestRow.priceFrom?` (the model id whose rates were used).
- `ModelStats.priceSource?` / `priceFrom?` (the model's current source).
- `BreakdownRow`, `Breakdown`, `Overview`, `SessionSummary`, `ProjectSummary`, `LiveStats` (for `todayCostUsd`, from
  the cached today totals, within `get_live`'s 5 ms): `estimatedCostUsd?` (the part of `costUsd` from estimated prices) and
  `unpricedRequests?` (requests with source `none`). Both 0 / absent when everything is listed.
- `get_price_status` → `PriceStatus { updatedMs?, source?: models_dev | litellm | peer | bundled, lastAttemptMs?,
  lastError?: offline | blocked | bad_response | disabled, unlisted: UnlistedModel[], manual: ManualPrice[] }`;
  `UnlistedModel { harness, model, requests, firstSeenMs, priceSource, priceFrom? }`.
- `refresh_prices` → `PriceStatus` (manual "立即更新"; ignores the 10-minute limit, not `pricesOnline = false`).
- `set_manual_price { model, harness?, price: ManualPriceInput | null }` → `PriceStatus`;
  `ManualPrice { model, harness?, inputPerM, outputPerM, cacheReadPerM?, cacheWritePerM?, setMs }`.
- `AppSettings.pricesOnline?` (null = on).
- No new event: repricing emits the usual usage-updated event.
