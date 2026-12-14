# tokencup-store

`Store` implements `UsageSink` and `QuotaSink` using bundled SQLite. The API is
blocking and the desktop app can share a store through a mutex.
`Store::open` creates the database and its parent directory as needed.
`Store::open_in_memory` uses the same schema in memory. File-backed stores use
WAL. Connections use a five-second busy timeout, NORMAL synchronization, and
foreign-key enforcement. `Store::open_read_only` requires an initialized database
at the supported schema version.

`default_db_path()` prefers `TOKENCUP_DATA_DIR`, then `CCPULSE_DATA_DIR`.
Without an override, it uses `dev.tokencup.app` under the platform data directory
unless only `dev.ccpulse.app` contains a database. Each directory prefers
`tokencup.db` and otherwise reuses `ccpulse.db` in place.

Migration 1 creates the schema and
records its version in `PRAGMA user_version` in the same transaction.
Migration 2 assigns project IDs to existing directory records, including
rollups whose event details have been pruned.

## Project identity

See the [project identity design](../../docs/design/PROJECT-IDENTITY.md).
Use `ProjectIdentitySink::new(&mut store)` for each collector sync pass.
The store preserves each collector's `cwd`, assigns `project_id`, and caches
filesystem facts by cwd. The sync wrapper retries provisional paths on startup
and at most every five minutes. A path previously found on disk keeps its
cached identity if it disappears.

For missing paths, linked worktree roots are also recognized as prefixes.
A repo-named directory such as demo-wt can attribute removed sibling
worktrees when an observed checkout verifies its Git common directory.
Observations that point to different common directories disable this fallback.

`Store` exposes project records, aliases, suggestions, and merge, split, rename,
hide, list, and delete-rule operations. Manual changes update attributed event,
session, and rollup rows in one transaction. Rollups retain cwd partitions for
pruned history and count distinct sessions across partitions at query time.

## Usage and retention

- Event scans take a half-open epoch millisecond `TimeRange` and a
  `UsageFilter` with optional harness, project, and model. They deliver one
  `EventRow` at a time. An unknown project is stored as NULL on the event and
  matches the `__unknown__` filter and rollup key. Analytics omit hidden projects
  by default. Pass `include_hidden` for direct inspection.
- The local date, hour, and weekday use the machine's current fixed offset
  at insertion. Replacing the same ID at the same timestamp preserves its
  calendar fields. A changed timestamp is bucketed using the new insertion
  offset. Existing buckets remain recorded as timezone settings change.
- `rollups_in_range` returns whole local days touched by the time range,
  evaluated using the current offset. `rollups_by_local_date` queries stored
  date keys directly with inclusive bounds. Distinct sessions are counted
  per rollup key. A session can contribute to several keys.
- `insert_events` returns the count of new detail IDs. The last occurrence
  of an ID in a batch wins. Changes to event detail, daily totals, and
  `rollup_sessions` are committed together. `rollup_sessions` stores the
  request count per bucket and session to preserve distinct counts across
  replacements and pruning.
- Supplied event cost takes precedence at insert. The configured pricer
  fills missing costs and estimates cache savings. Unknown costs are stored
  as NULL and contribute zero to aggregate cost. Token columns and
  aggregate counters use signed SQLite integers and reject values outside
  their range. Cursors store opaque unsigned values by preserving their bits.
- Pruning removes event detail strictly older than the given number of
  24-hour days. Rollups and session membership survive. `reprice_all`
  updates retained event prices and their contributions to the totals.
  Costs for pruned events remain frozen. An ID can be counted again if a
  collector replays detail after its removal, so normal incremental
  collection should keep the stored file cursors.

## Read helpers

- `sessions` accepts the model's `SessionQuery` and returns `SessionRow`
  values with event totals. A range limits the aggregated events and
  includes metadata-only matches whose last activity falls in the range.
  The search is a case-insensitive substring across title, project, and
  matching event models. Rows sort by descending last activity, with
  harness and session ID resolving ties. `limit = 0` returns no rows.
- `latest_quota_per_account` returns one full snapshot for each harness and
  account. `quota_history` starts at an inclusive timestamp. On equal
  timestamps, insertion order resolves ties. `tightest_quota_snapshot`
  uses the stored maximum window usage among the latest account snapshots.
- `last_event_ms` and `event_count_by_harness` describe retained event
  detail. `kv_get` and `kv_set` read and write typed JSON settings.

## Benchmark

```sh
cargo test -p tokencup-store --release bench_insert_and_scan -- --ignored --nocapture
```

The benchmark measures a 100,000-event transaction and a 30-day scan of
50,000 synthetic events in a temporary WAL database.
