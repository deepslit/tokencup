# History sources: import what other trackers already recorded

Status: approved (2026-12-06). The per-tool facts come from the tools' source code, read 2026-12-06.

## Goal
- A user who switches from another tracker keeps all the history that tool recorded, for every harness.
- Tokencup tells them what it found.
- Nothing is counted twice.

## Sources and priority
Every usage number has exactly one source. Sources are ranked. A lower-ranked source only fills what no
higher-ranked source has. Nothing is ever summed across sources.

| Rank | Kind | Unit it claims | Examples |
|---|---|---|---|
| 1 | **Tokencup collector**: the harness's own logs on disk | session | `~/.claude/projects`, `~/.codex/sessions`, … |
| 2 | **Per-request rows** with the harness's native session id | session | cc-switch (log-parsed rows), magpie |
| 3 | **Per-session totals** with the native session id | session | Token Monitor session archive |
| 4 | **Per-request rows without a session id** but with a message id | message | Claude-Code-Usage-Monitor warehouse (Claude `message.id` + `requestId`) |
| 5 | **Time-bucket aggregates** (day, half hour) | bucket `(harness, bucket, model?)` | TokenTracker (half hour), Token Monitor daily archive, codeburn daily cache |

- **Session units (ranks 1–3):** for each `(harness, session id)`, the highest-ranked source that has the session
  supplies all of it. Within one rank, the source with more rows for that session wins. Ties go to the order in
  the code table.
- **Message units (rank 4):** a message is imported only when no event from ranks 1–3 carries the same Claude
  message id. Adapters for ranks 1–2 keep the message id where the source has it. Without it, the rank-4 row
  falls back to bucket rules.
- **Bucket units (rank 5):** per `(harness, bucket, model)` (model omitted if the source has none), Tokencup adds
  only the shortfall: `max(0, source tokens − tokens ranks 1–4 already have in that bucket)`.
  - So the bucket total equals the larger of the two, never their sum. A bucket that Tokencup already covers adds 0.
  - Among several rank-5 sources for the same bucket, only the largest counts.
  - Shortfall rows are `estimated`.
- **Proxy duplicates:** proxy-based sources (magpie, cc-switch proxy rows, claude-code-router, ccflare) record
  requests that the harness also logs. Their rows obey the same unit rules. A proxy row without a session id or
  message id is rank 5 (bucketed by hour).
- **Late arrivals:** when a higher-ranked source later gains a unit (a log reappears, the collector catches up, a
  source is turned on), the lower-ranked rows for that unit are dropped or their shortfall is recomputed.
- **Detected, nothing to import:** tools that only re-read harness logs at query time are listed so the user knows
  Tokencup saw them. Their data is already in rank 1. Examples: ccusage; tokscale (its bincode parse cache is not a
  stable format); CodexBar (a cache that is dropped with its source files).

## Reading order (cc-switch first, then align)
With any rank 2–5 source present:
1. On first run, import those sources first. History appears in seconds.
2. The collector then scans in the background and replaces imported units session by session.
Live numbers (today, tok/s, running sessions) always come from the collector. Without any source, the collector
works alone, as today. Tokencup never depends on another tool being installed.

## Import rules (every source)
- **Read-only.** SQLite opened `mode=ro` (or via a backup-API copy if the file is locked); JSON/JSONL read only. Never
  write, migrate or lock another app's files. Never read credentials from them, except cc-switch's provider keys
  (PROVIDERS.md, unchanged).
- **Mapping:** one adapter per source, one table `source kind → tokencup Harness`. Unknown kinds are skipped and
  counted.
- **Tokens and cost:**
  - Token semantics are normalised to Tokencup's (input excluding cache, etc.). Each adapter states its semantics,
    and a test checks overlapping sessions against the collector (≤ 1 % per session).
  - Cost is always Tokencup's own price, never the source's.
- **Imported events:**
  - have no project ("未知项目") unless the source has a cwd;
  - are `timing_estimated`;
  - are marked with their source id (internal column).
- **Accounts:** attributed like any event (ACCOUNTS.md §3).
- **Sync:** imported events are this device's usage. They go to peers in the normal summaries, never twice: peers
  receive summaries, not source rows.
- **Schema drift:** a source whose schema the adapter does not recognise is reported "found, unsupported version".
  It is skipped, never guessed.
- **Switch:** each source can be turned off (`AppSettings.historySources[<id>].enabled`, default on). Off removes
  its imported events. The existing `readCcSwitch` becomes cc-switch's entry.
- **Performance:**
  - First import in the background, throttled: < 10 s per 150k rows, never on the UI thread.
  - Then incremental by cursor, only when the file's mtime/size changed: < 50 ms when nothing changed.
  - No polling while no window is visible.

## Telling the user (contract)
- `get_history_sources() -> HistorySource[]`, plus an event `history://updated` when a scan changes it.
- `HistorySource`:
  - `id`, `name`, `detected: boolean`;
  - `status`: `imported | importing | nothing_to_import | unsupported | off | error`;
  - `harnesses: Harness[]`;
  - `fromMs`, `toMs`: the span it covers;
  - `sessions`: units seen;
  - `importedSessions`: units it supplies;
  - `duplicateSessions`: units a higher source already had;
  - `events`, `costUsd`: what it adds;
  - `note?`.
- UI (frontend):
  - first-run discovery: "识别到 cc-switch：M/D 起 n 条记录，已导入 m 个会话（与本机日志重复的 k 个已跳过）";
  - Settings → 数据来源: one row per source, with its switch;
  - a small "导入" marker on imported sessions.

## Per-tool table (v1 adapters)
Paths: `~` is the home dir. Each adapter accepts an env override for tests (`TOKENCUP_SRC_<ID>`).

| id | Tool (stars) | Store | Unit, rank | Fields we use | Dedup key | Notes |
|---|---|---|---|---|---|---|
| `cc-switch` | cc-switch | `~/.cc-switch/cc-switch.db` (SQLite) `proxy_request_logs` | request; rank 2 (`data_source` = `session_log` / `codex_session` / `agy_session` / `kimi_session`), rank 5 hourly (proxy-only rows); `usage_daily_rollups` rank 5 daily (cc-switch moves requests older than 30 days there) | `app_type`, `session_id`, `request_id`, `model`, token columns, `input_token_semantics`, `created_at` (epoch s) | `(harness, session_id)` | B49 |
| `magpie` | yetone/magpie (46k) | `~/.config/magpie/usage.jsonl` on all OSes (`$XDG_CONFIG_HOME/magpie` if set; portable: `<exe>/data/usage.jsonl`) | request; rank 2 with `session`, else rank 5 hourly | `t` (RFC 3339), `agent`, `session`, `rid`, `model`, `in` (excludes cache), `out`, `cache_read`, `cache_write`, `cache_write_1h`, `reasoning`, `handed_on`, `computer` | `(harness, session)` | proxy. Skip `handed_on=true`. Rows with `computer` ≠ "" come from another device: skip (Tokencup's own sync covers devices). Ignore the `*.bin` caches. |
| `token-monitor` | Javis603/token-monitor (4k) | `<data>/Token Monitor/`: macOS `~/Library/Application Support`, Windows `%APPDATA%`, Linux `$XDG_CONFIG_HOME` or `~/.config`; `TOKEN_MONITOR_SHARED_DIR` | (a) `session-usage-archive.sqlite` table `sessions(session_key, entry_json)`: rank 3. (b) `daily-history-archive.json`: rank 5 daily. | (a) `periods.allTime`: `client`, `sessionId` / `nativeSessionId` (Codex), token fields (input excludes cache; reasoning ⊂ output), `startedAt`, `lastUsedAt`, `models`, `projectLabel`. (b) per day × (client, model) tokens. | (a) `(harness, sessionId)`. (b) bucket. | The legacy JSON archive is read only if no SQLite exists. Ignore `codex-local-usage.sqlite` until its schema is checked. |
| `tokentracker` | TokenTracker / tokentracker-cli (2k) | `~/.tokentracker/tracker/queue.jsonl` (+ `project.queue.jsonl`) | rank 5, half hour UTC | `source`, `model`, `hour_start`, `input_tokens` (non-cached), `cached_input_tokens`, `cache_creation_input_tokens`, `output_tokens`, `reasoning_output_tokens` (⊂ output for Codex-family sources) | bucket; the last row per `(source, model, hour_start)` wins inside the file | no session ids |
| `codeburn` | getagentseal/codeburn (12k) | `~/.cache/codeburn/daily-cache.v*.json` (highest version; `CODEBURN_CACHE_DIR`) | rank 5, local day | `days[].date`, `models{}` tokens | bucket | Its file version changes often. An unknown shape is `unsupported`. |
| `claude-monitor` | Claude-Code-Usage-Monitor (9k) | `~/.claude-monitor/warehouse/usage.json` (opt-in `--warehouse`) | message; rank 4 | `timestamp`, `project` (cwd), `model`, `message_id`, `request_id`, token fields (Claude semantics) | Claude `message_id` | Claude only. When the warehouse is absent: `nothing_to_import`, note "warehouse not enabled". |
| `ccusage` | ccusage (20k) | none | — | — | — | `nothing_to_import` if found (`~/.claude/ccusage*` or the CLI on PATH; detection must not run it) |
| `tokscale` | tokscale (6k) | `<config>/tokscale/cache/` (bincode) | — | — | — | `nothing_to_import` |
| `codexbar` | CodexBar (24k) | `~/Library/Caches/CodexBar/` | — | — | — | `nothing_to_import`. macOS only. |

Not in v1 (low value, proxy duplicates with weak keys):
- claude-code-router `usage.sqlite` (no session id);
- ccflare (Claude only, stale).
They can be added later as rank-5 hourly adapters. Claude-Usage-Tracker (hamed-elfayome) keeps quota snapshots
only, not usage.
