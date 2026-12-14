# tokencup-insights

Read models for the desktop app and CLI. The crate takes a borrowed
`Ctx { store: &Store, now_ms: i64, settings: &AppSettings }`. Pass an epoch
millisecond timestamp for `now_ms`. Fallible functions return
`tokencup_store::StoreResult`, also exported as `tokencup_insights::Result`.

| Function | Output |
| --- | --- |
| `overview(ctx, range)` | Usage totals, cost breakdowns, series, and change vs. the previous equal-length period |
| `projects(ctx, range)`, `project(ctx, id, range)` | Cost-sorted summaries with harness and top-five model splits, or one project by ID or alias |
| `project_suggestions(ctx)` | Candidate project pairs with a reason and kind |
| `sessions(ctx, &query)` | Store-filtered, paginated session summaries |
| `model_stats(ctx, range)` | Cost, usage, timing, and ratings per model and harness |
| `quotas(ctx)` | Latest snapshot per account, forecast per window, and up to 96 history points for the tightest window |
| `live(ctx)` | Recent throughput, active sessions, today's usage, and the tightest unexpired quota |
| `heatmap(ctx, year)`, `rhythm(ctx, range)` | Local dates with activity and a Monday-first 7 × 24 activity grid |
| `recap(ctx, range, period)` | Shareable usage recap with highlights, persona, and a daily or monthly series |
| `subscription_roi(ctx, range)` | API-equivalent usage and prorated multiple per configured subscription |
| `sync_status(ctx, syncing, &[SyncSource])` | Runtime source state from the scheduler with retained event counts from the store |
| `settings::defaults()`, `settings::load(&store)`, `settings::save(&mut store, &settings)` | Defaults and persistence under the `settings` KV key |

Usage queries use half-open ranges. The overview uses local hours through
48 hours and local dates for longer ranges. Project series always use local
dates. Series include empty buckets. Calendar boundaries follow the store's
current fixed offset and historical rollups retain their recorded dates.
Live windows include events at the injected clock timestamp. The live
last-event timestamp comes directly from the store.

Daily summaries and ROI use rollups for complete dates and retained detail
for partial dates. When detail is pruned, daily totals remain available, including in
overview and recap periods of up to 48 hours. Their hourly charts include
only retained timestamps. A smaller chart request count than the period
total indicates missing hourly detail, so no peak hour should be inferred.
Distinct counts union retained harness/session pairs and use the largest
applicable rollup session count as a per-harness lower bound. A project's
latest recorded day supplies midnight when the day has no retained
timestamp. Hourly series, rhythm, timing, and ratings depend on retained
detail.

The [project identity design](../../docs/design/PROJECT-IDENTITY.md) defines
how the store attributes usage across harnesses. Sessions include the original
cwd and the resolved project ID and name. Hidden projects are excluded from
analytics and lists. A direct project lookup can show a hidden project.

The overview counts known active projects and includes unattributed usage
under `__unknown__` in the project breakdown. Project and model breakdowns
put the top ten in cost order, followed by the combined remainder. A
project's top model is the one with the highest cost.

The caller supplies detection, last-sync timestamps, and errors for
`sync_status`. Session rating writes use `Store::set_session_rating`.
Settings load valid fields on a field-by-field basis and default missing or
unrecognized values, including nested widget settings. Storage failures are
returned to the caller.

```sh
cargo test -p tokencup-insights
cargo test -p tokencup-insights --release year_of_usage_performance -- --ignored --nocapture
```

## Recap reports

`recap(ctx, range, period)` uses `range` for all calculations and returns
`period` as the display label. The series includes local days through 92
days and local calendar months for longer ranges. Both include empty
buckets. Harness and model breakdowns keep the top ten by cost and fold
remaining entries into `__other__`. Subscription spend uses a 30.4375-day
month and begins at each plan's `since_ms` when it falls within the range.

Day highlights and streaks use daily totals. Night, rhythm, tools, and
speed use retained event detail. The fastest model uses the model leaderboard's
timing filters and needs at least 20 qualifying speed samples from one
harness. The longest session uses the stored session timestamps and totals
for its activity in the range. Persona rules are evaluated in the order
listed in `recap.rs`, and the `big_spender` rule requires positive subscription
spend. `recap::TOKEN_EQUIVALENCES` exposes the approximate sizes and English
labels for localization. Smaller nonzero counts are displayed in tokens.

```sh
cargo test -p tokencup-insights --release --test recap year_recap_performance -- --ignored --nocapture
```
