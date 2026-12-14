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
