# Usage history from cc-switch (backfill)

cc-switch is the first adapter of `docs/design/HISTORY-SOURCES.md`. That doc's priority and unit rules apply. This
file keeps the cc-switch specifics.

Status: approved (2026-12-06).

## Problem
Tokencup counts usage from the harness logs that are still on disk. Harnesses and users delete old logs. In
one real case, almost all Codex rollout files were gone, but cc-switch had already read them into its own DB. Its
`proxy_request_logs` table held weeks of Codex requests that Tokencup never saw, including a large part of the current
billing cycle. Claude shows the same pattern: cc-switch knows sessions whose transcripts Claude Code has already
deleted (its 30-day cleanup).

## Order: cc-switch first, then align
cc-switch often has the longer record, so it is read first.
- **With cc-switch:**
  1. On first run, import cc-switch's history before the collector's startup scan. The dashboard shows full
     history within seconds, instead of after a long log scan or never (logs that were already deleted).
  2. The collector then runs as usual: it scans in the background, throttled, and watches live. Per session, its
     rows replace the imported ones. They add what cc-switch lacks: cwd / project, git branch, tool calls, timing,
     subagents.
  3. Sessions whose logs are gone keep the imported rows for good.
  4. The UI may show "正在对齐 n / m" from the existing sync status, with no new contract field unless the
     frontend asks.
- **Without cc-switch:** the collector alone, as today. Tokencup never depends on cc-switch being installed.
- Live numbers (today, tok/s, sessions) always come from the collector. cc-switch only syncs its logs periodically.
- **Robustness:**
  - A cc-switch schema Tokencup does not recognise (missing table or column) skips the import, logs one line and
    falls back to the collector.
  - cc-switch is never required, migrated or written.

## Rule
cc-switch's DB (`~/.cc-switch/cc-switch.db`, `TOKENCUP_CC_SWITCH_DB`) is opened read-only (`mode=ro`), as for the
provider list. Its usage rows may fill sessions that Tokencup's own collector does not have.
- **Every harness cc-switch knows, not only Claude and Codex.**
  - Source rows are `proxy_request_logs` rows that cc-switch parsed from a harness's own logs. Seen so far:
    `session_log` (Claude), `codex_session`, `agy_session` (Antigravity), `kimi_session`.
  - The mapping is one table: `app_type` / `data_source` → Tokencup `Harness`.
  - Adding Gemini, OpenCode, Copilot, … when cc-switch adds them is one row each, plus a session-id check.
  - Each mapped harness gets the same treatment: import, session dedup, collector replacement, normalisation check.
  - Proxy-only rows are not imported: cc-switch's proxy traffic is also in the harness logs.
  - Unknown `data_source` values are skipped and counted.
- **Session match:** `session_id` matches Tokencup's own ids for the same harness (on real data: about 99 % of Codex
  and Antigravity sessions, 85 % of Claude sessions). A session that Tokencup's collector has, now or later, is never
  imported. The collector always wins: if a log for an imported session appears later, the imported rows for that
  session are dropped and replaced by the collector's.
  - ZCode: cc-switch keeps a subagent request under the child session, while the collector counts it in the top-level
    session. The import maps such rows to the top-level session, reading only ZCode's `session` table (read-only), so
    the collector's rows for that session replace them.
- **Tokens and price:** tokens come from cc-switch's columns, normalised by `input_token_semantics` to Tokencup's
  meaning (validate on the overlapping sessions: per-session totals within 1 %). The cost is Tokencup's own price for
  the model and tokens. cc-switch's `total_cost_usd` is ignored.
- **What an imported event lacks:** cwd and project are unknown (no project, "未知项目"). Timing is
  `timing_estimated`. There are no tool calls. Events are marked imported (internal column, not in the contract).
- **Accounts:** imported events are attributed like any other event (login intervals, ACCOUNTS.md §3).
- **Sync:** imported events are this device's usage and go to peers in the normal summaries.
- **Switch:** `AppSettings.readCcSwitch` (default true) gates this too. Turning it off removes imported events.
- **Performance:**
  - The first import runs once in the background, throttled. Budget: < 10 s for 140k rows, never on the UI thread.
  - After that, an incremental read from a rowid / `created_at` cursor, only when the DB file's mtime or size
    changed. Budget: < 50 ms when nothing changed.
