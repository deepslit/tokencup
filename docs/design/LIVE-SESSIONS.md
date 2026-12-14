# Live session states

Status: approved direction (2026-12-05). Backend task B16; UI in the widget and on the Sessions page.

## What the user sees
For each session active recently:
- **running**: the agent is working (since when, how long this turn).
- **waiting for you**: the turn ended and the agent waits for your next message (since when).
- **maybe waiting for approval**: a tool call has no result and no other activity for a while; usually a permission
  prompt (labelled as a guess).
- **idle / ended**: no activity for a long time, or an explicit end. Ended sessions fade out of the widget after
  2 minutes and stay visible on the Sessions page.

Historical totals per session (also for old sessions, computed from log timestamps):
- `busyMs`: time the agent was working.
- `awaitingUserMs`: time the agent waited for you. Gaps over 2 h count as idle, not waiting.

These feed small facts such as "today agents waited 47 min for you" and the Wrapped easter egg.

## How it is derived (read-only, from the logs we already tail)
- A collector exposes the live state of the sessions whose files changed recently. Cheap: it reads only the tail
  of active files, which the watcher already reports.
- Claude Code:
  - A user prompt or a `tool_result` starts or continues **running**.
  - An assistant message with `stop_reason = end_turn` (or no pending tool_use) → **waiting_input**.
  - A `tool_use` without a matching `tool_result` for ≥ 15 s, with the file quiet → **waiting_approval** (guess).
  - Compaction and summary records do not change the state.
- Codex: `task_started` → running; `task_complete` / turn end → waiting_input; approval-request events if present
  in rollouts → waiting_approval.
- Kimi, Antigravity, Gemini, others: best-effort from their turn markers. Without markers, recent writes ⇒
  running and 2 min of quiet after an assistant message ⇒ waiting_input.
- **Idle** after 30 min without activity. **Ended** on an explicit end marker, or after 6 h idle.
- Timestamps come from the log records, not file mtimes. The clock skew between log time and now is clamped.

## Contract (0.6.0)
- `SessionActivity`: `running | waiting_input | waiting_approval | idle | ended`.
- `LiveSession { harness, sessionId, projectId, projectName, cwd, title, model, activity, activitySinceMs,
  startedMs, lastEventMs, turnStartedMs, turnOutputTokens, endedMs }`.
- `get_live_sessions` → `LiveSession[]` (not ended, or ended within the last 10 min).
- Event `sessions://live`, payload `LiveSession[]`, emitted on any state change, at most twice per second.
- `SessionSummary` gains `busyMs` and `awaitingUserMs` (null when the harness has no turn markers).

## Live detail (2026-12-05; ideas from token-monitor, MIT)
Contract 0.9.0, backend B26. All fields optional; absent means unknown, never 0.
- **Exact state for Claude Code.** Claude Code keeps one small file per running process:
  `~/.claude/sessions/<pid>.json`, with keys `pid`, `procStart`, `sessionId`, `status` (`busy` / `idle` / …),
  `statusUpdatedAt`, `name`, `updatedAt`.
  - When the file exists and its process is alive (same `pid` and process start time), it decides `activity`:
    - `busy` → running;
    - `idle` → waiting_input ("本轮完成");
    - any waiting / approval status → waiting_approval.
  - Set `activityExact = true`.
  - A file whose process is gone means the session ended (or is idle by the existing rules).
  - Its `name` is a session title source for B24's priority, as the user rename.
  - Never read `messagingSocketPath` or any other field beyond these. Log-timing inference stays the fallback for
    other harnesses.
- **Context occupancy.** `contextTokens` = input + cache read + cache write of the latest request (Claude);
  for Codex, `last_token_usage` / `model_context_window` from `token_count`.
  - `contextWindow`: Claude 200k, or 1M when the model id carries `[1m]` or the logs say so; Codex from the log.
  - A compaction resets it.
- **Prompt-cache countdown.** `cacheExpiresMs` = latest request time + 5 min, or + 1 h when the request wrote the
  1-hour tier (`cache_write_1h > 0`). Only for harnesses whose logs show cache writes (Claude). The UI shows "缓存
  还剩 3:12" because sending after expiry re-pays the cached input at full price.
- **Reasoning effort.** `reasoningEffort` from Codex `turn_context` (`effort`), and from Claude logs or settings
  when present.
- Cost: everything comes from the tails we already read, plus one small JSON read per Claude process when its file
  changes (watched dir, no polling).
