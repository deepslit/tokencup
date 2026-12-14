# Output speed: two numbers, two questions

Status: approved (2026-12-07). Clarified 2026-12-09: the per-session rule is about the model ranking, not the live hero,
which sums all sessions.

Contract 0.18.0 / 0.26.3. Backend B57, B79. UI by the frontend.

## Two needs
1. **Live tok/s** (widget hero, Overview): how much output all my sessions are producing right now. It is a
   **sum over every running session** (throughput). 11 sessions generating at 50 tok/s each read about 550.
2. **Model speed** (模型榜 / Models page): how fast one model is. It is measured per request inside one session,
   never summed. 100 parallel sessions of one model show that model's speed, not 100×.

## Model speed rule
- **Per request:** output tokens (reasoning included) ÷ that model call's own generation time.
- **Aggregates are medians** of those per-request speeds, per model or per session.

## Generation time per harness
- **Measured** (Antigravity, harnesses that log request timing): use the logged duration.
- **Estimated from log order** (Claude Code, Codex, others): the window of one model call, from the last input item
  the model received to the call's last output item.
  - Start: the user message, tool result or turn start before the call's first output item.
  - End: the call's last output item (message, reasoning or tool call), **not** the usage record.
- **Codex:** `token_count` is written after the tool result that follows the call (seen 2026-12-07: a 1146-token
  call of ~24 s was logged with its count 0.28 s after the tool output). The old estimate (previous input → `token_count`)
  turned that into ~4000 tok/s, and gpt-6.2-sol's median read 432 tok/s. The usage record attaches tokens to the most
  recent completed call. It never ends a timing window.
- **Plausibility guard:** a per-request speed above 1500 tok/s, or with a generation window under 1 s for ≥ 200
  output tokens, is a timing error. Drop it from speed and count it in the diagnostics. Never show it.

## Live (widget hero, Overview): a speedometer
It shows the throughput of this moment, so a five-minute average is too slow. Decided 2026-12-09: a measured 60 s
window, not an estimate.
- **The hero is `LiveStats.outputTokensPerSec`:** output tokens over the last 60 s from every session on this device,
  divided by 60.
  - Each request's tokens are spread over its own generation window (`ts − latency … ts`).
  - Logs write tokens only when a request ends, so the value trails by about one request's length. This is accepted.
- **0 vs "—"** (the old "—" bug came from treating "nothing in 60 s" as no data):
  - **0** when sessions are active (`activeSessions > 0`, an event in the last 5 min) but nothing generated in the last
    60 s. 0 is a real speedometer reading.
  - **"—"** only when `activeSessions == 0` and the value is 0.
- **The value must age without new events.** The metrics worker refreshes while visible and active (5 s aging), and
  the B79 cache-miss repair stays.
- **The sparkline is `tokensPerSecSeries`.**
- `recentOutputTokensPerSec` (5 min) and `sessionOutputTokensPerSec` (the median per-request speed) stay in the contract.
  The secondary label reads “请求中位” because each qualifying request contributes one sample.
- **Prelaunch clarification.** The card and its detail view show the same 60 s output by tool, computed in
  the existing indexed scan and exposed in `outputByHarness`. A session contributes once per tool even when
  several requests overlap. The five-minute count includes completed requests and zero-output tool activity.
  Imported history, hidden projects and peer activity are excluded. A small positive rate displays as `<1`.
  The CLI applies the same 60 s overlap rule. The time next to the output count refers to the last contributing
  usage event. A newer tool event cannot make that timestamp fresher.
- If this feels too laggy, the next step is a "now" estimate: sessions that are generating at this moment, summed at
  their recent speed. It is not built.
