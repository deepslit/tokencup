# Tokencup CLI

Install from the repository root, then open the desktop app once to index usage.
Make sure Cargo's bin directory is on `PATH` in the terminal and in any harness
that runs the command.

```sh
cargo install --path crates/cli
tokencup status
tokencup doctor
```

`Tokencup` reads the desktop app's SQLite database in WAL mode. It works while
the app is syncing and makes no network requests. `doctor` shows the DB path,
schema version, last event, local source detection, retained event counts, and
quota snapshot ages. It identifies accounts by number within each harness.

## Remote runs

Use this opt-in pipe when the **execution host** has the session logs and this
computer only receives the result. Install the CLI and desktop app from the same
revision and use the same data directory. The desktop app consumes new rows at
startup and on file changes. Search Sessions for `Remote` under the executing tool.

PowerShell examples for a single run, with the original JSON forwarded to the caller.
Use the model ID you actually selected. Generate a fresh run ID for each invocation.

```powershell
$run = [guid]::NewGuid().ToString()
agy --remote-agent --model $model --output-format stream-json --print $task |
    tokencup remote agy --run-id $run --model $model --caller codex --tee

$run = [guid]::NewGuid().ToString()
codex exec --remote wss://devbox.example/codex --json --model $model $task |
    tokencup remote codex --run-id $run --model $model --tee
```

SSH and remote-runner examples on POSIX shells:

```sh
ssh devbox 'claude -p "Summarize failing tests" --output-format json' |
    tokencup remote claude --run-id "claude-$(uuidgen)" --tee

ssh devbox 'codebuddy -p "Check build" --output-format stream-json' |
    tokencup remote codebuddy --run-id "cb-$(uuidgen)" --tee

ssh devbox 'grok -p "Audit diff" --output-format json' |
    tokencup remote grokbuild --run-id "grok-$(uuidgen)" --tee

ssh devbox 'mcode exec "Run lint" --output-format stream-json' |
    tokencup remote mcode --run-id "mcode-$(uuidgen)" --tee

opencode session export "$SESSION_ID" --sanitize |
    tokencup remote opencode --run-id "oc-$SESSION_ID" --at-ms "$COMPLETED_MS"
```

Use `--caller codex` when running under Codex. It picks up the thread ID from
`CODEX_THREAD_ID` when available. The caller appears in the title. Only the
executing tool gets usage. Omit `--tee` to consume the result silently. The
pipeline status reflects the importer, so check the runner's status separately.

For an existing UTF-8 result, supply its original completion time in epoch
milliseconds. Replay the same stream in the same order with the same run ID
and timestamp to preserve request identity and date. Use a distinct run ID
for later turns in the same session. Native request IDs take precedence.
Without a timestamp, receipt time is used. Supply `--session` if the runner
does not provide one, otherwise the run ID also serves as the session ID.

```sh
tokencup remote claude --run-id job-42 --at-ms 1797777777000 < result.json
```

| Tool | Usage-bearing output accepted |
| --- | --- |
| Antigravity (`agy`) | [Headless JSON or `stream-json`](https://antigravity.google/docs/cli/headless/) (`init`, `step_update`, cumulative multi-turn `result` delta) |
| Codex | [Exec JSONL](https://developers.openai.com/codex/noninteractive/) (`thread.started` and `turn.completed`, including `--remote` app-server streams) |
| Claude Code | [Print JSON or `stream-json`](https://code.claude.com/docs/en/cli-reference) (`system/init`, per-model `modelUsage` with multi-turn and resumed delta handling, or `usage`) |
| Kimi Code | [Wire JSON-RPC 2.0](https://www.kimi.com/code/docs/en/kimi-code-cli/reference/kimi-command.html) `StatusUpdate.token_usage` (`kimi --wire`) or exported remote `wire.jsonl` |
| Gemini CLI | [Headless JSON or `stream-json`](https://google-gemini.github.io/gemini-cli/docs/cli/headless.html) (`stats.models` and `result.stats`) |
| OpenCode | [Run JSON](https://opencode.ai/docs/cli/commands/) `step_finish` (`part.tokens`) or `opencode session export` JSON |
| GitHub Copilot | Exported `events.jsonl` (`session.start` and `session.usage_record` with IDs and token counts) |
| CodeBuddy and WorkBuddy | [Stream-JSON](https://www.workbuddy.ai/docs/cli/stream-json-turn-usage) `usage_update` / `result._meta["codebuddy.ai/turnUsage"]` model stages |
| Grok Build (`grok`) | Headless `json`, `streaming-json` (`end`/`usage`), or `streaming-messages-json` (`assistant`/`result`) |
| MCode | [Exec JSON or `stream-json`](https://code.minimax.io/docs/cli/automation) (`schemaVersion: 1` `turn.completed`, `exec.completed`, `exec.result`) |
| Pi and Oh My Pi | [JSON / RPC events](https://docs.pi.dev/latest/json) (`message_end`, `get_state`) or exported session `.jsonl` (`message`, `compaction`, `model_usage`) |
| DeepSeek Harness (`dsh`) | Exported `session.v4.jsonl` (`session`/`header` and `assistant/message`, skipping seeded fork prefixes) |

This is an input format list. Cloud task links, acknowledgements, quota percentages,
credits and plain text do not provide counts. `kimi --print --output-format=stream-json`,
`copilot -p --output-format json`, and `dsh --profile headless --json` omit token
fields on stdout; `codex exec --cloud --json` currently emits zeroed usage upstream
(`openai/codex#68605`). `qoder`, `zcode`, and `codebuddy_ide` have no stable
remote usage export and are rejected. The command exits nonzero if no usable
result arrives. Costs use local pricing and remain unpriced when the model is
`unknown`. Supply `--model` when the result omits it.

Use one ingestion path per run. Local sessions, including [Claude Remote Control](https://code.claude.com/docs/en/remote-control),
Antigravity Remote Control, WorkBuddy Desktop Remote Control, and [Kimi remote environments](https://www.kimi.com/code/docs/en/kimi-code-cli/guides/remote-environment.html),
already write native local logs; across both small-batch live sync (`apply_sync_batch`) and
chunked ingestion (`write_event_chunk`), the desktop store atomically replaces `remote:<session>`
rows only when same-request coverage is proven (matching explicit request/turn IDs—including
model-composite keys—with compatible models and identical disjoint token counts, or tight
`<= 2.5s` co-execution only when at least one source is authoritatively positional rather than
inferred from `:digits` or numeric string shapes), persisting a strict 1-to-1 claim across
restarts so a native row is never reused to suppress later requests, hard-vetoing unequal
explicit request IDs, and retaining both rows (along with uncovered turns and ratings) whenever
same-request evidence is insufficient, so do not pipe local runs.
The importer does not log in to providers or fetch cloud history. It validates non-empty
single-line identifiers without lossy ID normalization and appends usage, identifiers,
completion time and failure state to `remote-usage/<tool>.jsonl` beside the desktop database
(maintaining an incremental `O(1)` per-turn `remote-usage/claude.idx` `TCRI0003` sidecar that
grows linearly with session turns and upgrades older indexes automatically on demand from
`claude.jsonl`). These files persist independently of DB retention.
Only pass non-sensitive IDs and model names. Prompts and answers stay out of
the receipt files. Explicit `--tee` passes the complete input to stdout.

## Status formats

```sh
tokencup status --format line --cwd "$PWD"
tokencup status --format json
tokencup status --format '{today_cost} {quota_5h} {project}' --no-color
```

The default line omits metrics with missing data. For example,
`$12.40 today · 5h 37% ↻1h12m · 182 tok/s`. Set `--cwd` to show the
matching project's name and today's cost. Claude Code supplies the directory
on stdin if `--cwd` is absent. Stdin is read only when redirected, with a
50 ms wait limit and a 64 KiB input limit. Quota segments show the whole percent
remaining. They use green above 20%, yellow from 10% through 20%, and red below
10%. `--no-color` or any set `NO_COLOR`
disables color. Plain
pipes also disable color unless the input has the Claude statusline shape.

The default line shows the window with the least remaining across accounts, with
ties favoring the longer window. The selected subscription shows one reset from
its current windows. The latest reset among empty windows takes priority. When
all current windows have quota left, the window with the least remaining supplies
the reset. Per-model and expired windows are omitted from the statusline. Today starts at
local midnight. Throughput averages output tokens over the past 60 seconds
and sessions are counted over the past five minutes.

When the database is missing, all formats print
`tokencup: open the app once to index usage` and exit successfully. When the
database is unreadable, `status` prints a one-line hint to run `doctor`.

### JSON public interface

`--format json` emits one JSON object per invocation with the following fields.
Amounts are USD and timestamps are epoch milliseconds. Today totals exclude
hidden projects and a direct `--cwd` lookup can still show a hidden project.

```json
{
  "todayCostUsd": 12.4,
  "todayTokens": 11048,
  "outputTokensPerSec": 182.0,
  "activeSessions": 2,
  "project": { "id": "p_demo", "name": "demo", "todayCostUsd": 3.1 },
  "quotas": [
    { "harness": "claude", "label": "5h", "usedPercent": 63, "resetsAtMs": 1764868500000 },
    { "harness": "codex", "label": "Weekly", "usedPercent": 41, "resetsAtMs": null }
  ],
  "lastEventMs": 1764864179000
}
```

`project` and `lastEventMs` are `null` when unavailable. `quotas` includes all
current windows from each account's latest snapshot, including multiple entries
for a harness when applicable. An empty quota list is `[]`, and usage totals
and rates start at zero. `todayTokens` counts input, output, and cache tokens
without counting reasoning tokens twice.

### Template placeholders

| Placeholder | Value |
| --- | --- |
| `{today_cost}` | Today's cost, e.g. `$12.40` |
| `{today_tokens}` | Today's token count |
| `{output_tokens_per_sec}` | Output tokens per second, without the unit suffix |
| `{active_sessions}` | Active session count |
| `{project}` | Project display name |
| `{project_id}` | Stable project ID |
| `{project_cost}` | Today's project cost, e.g. `$3.10` |
| `{quota_5h}` | Tightest five-hour quota segment, e.g. `5h 37% ↻1h12m` |
| `{quota_7d}` | Tightest weekly quota segment, e.g. `7d 59%` |
| `{last_event_ms}` | Timestamp of the latest visible usage event |

Missing project, quota, and timestamp values expand to an empty string.
Unrecognized placeholders are copied literally.

## Setup examples

### Claude Code

Add `statusLine` to `~/.claude/settings.json`, alongside existing settings.

```json
{
  "statusLine": { "type": "command", "command": "tokencup status" }
}
```

### tmux

Add to `~/.tmux.conf`, then reload the configuration.

```tmux
set -g status-right '#(tokencup status --no-color)'
```

### zsh

Add to `~/.zshrc`.

```zsh
setopt PROMPT_SUBST
tokencup_prompt() {
  local usage
  usage=$(tokencup status --cwd "$PWD" --no-color)
  print -rn -- "${usage//\%/%%}"
}
PROMPT='$(tokencup_prompt) %~ %# '
```

### PowerShell

Add to `$PROFILE`.

```powershell
function prompt {
    $usage = tokencup status --cwd $PWD.Path --no-color
    if ($usage) { Write-Host "$usage " -NoNewline }
    "PS $($PWD.Path)> "
}
```

### Codex CLI 0.171.0

Custom footers use an experimental MCP provider interface. Set
`tui_extensions_statusline = true` under `[features]` in `~/.codex/config.toml`,
restart the TUI, and select a registered provider from `/statusline`.
To use Tokencup, the provider can run
`tokencup status --no-color --cwd <thread-directory>` and return its text. Follow
the versioned provider guide to build and register the wrapper. [Codex 0.171.0 release](https://github.com/openai/codex/releases/tag/rust-v0.171.0) · [Provider guide and Python starter](https://github.com/openai/codex/tree/rust-v0.171.0/codex-rs/skills/src/assets/samples/create-statusline)

## Performance test

```sh
cargo test -p tokencup-cli --release year_of_usage_status_performance -- --ignored --nocapture
```

The test builds a temporary SQLite database with one year of synthetic usage
and quota snapshots, warms the disk cache, and measures startup to output across
11 fresh status processes.
