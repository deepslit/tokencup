# Architecture

```
 harness logs (read-only)          quota endpoints / logs (read-only)
 ~/.claude/projects/**.jsonl        Claude  GET api.anthropic.com/api/oauth/usage
 ~/.codex/sessions/**.jsonl         Codex   GET chatgpt.com/backend-api/wham/usage
 ~/.gemini/antigravity*/brain/**             + rollout `rate_limits` (offline)
 ~/.kimi-code/sessions/**/wire.jsonl Kimi/Zhipu coding-plan endpoints, `agy usage --json`
          │                                   │
   crates/collector  (UsageSource)     crates/quota (QuotaProvider)
          │  UsageEvent/SessionMeta           │ QuotaSnapshot
          ▼                                   ▼
   crates/store  ── SQLite (WAL) in app data dir: tokencup.db ──┐
          ▲  crates/pricing fills cost_usd on insert           │
          │                                                    ▼
   crates/insights  (read models: Overview, ModelStats, QuotaView, Wrapped…)
          │
   apps/desktop/src-tauri  (commands, scheduler, file watcher, tray, widget)
          │  invoke / events  (contract: crates/model → packages/contract)
          ▼
   apps/desktop/src  (React UI: main window + floating widget + Wrapped)
   crates/cli  (`tokencup status` for statuslines, reads the same DB)
```

## Crates
| Crate | Responsibility | Depends on |
|---|---|---|
| `model` | Types, sink/source traits, TS export | serde, ts-rs |
| `pricing` | Price table (bundled snapshot, models.dev / LiteLLM refresh, peer and manual prices, family estimates: docs/design/PRICES.md), model-id normalization, `cost(model, harness, tokens) -> USD` | model |
| `collector` | One `UsageSource` per harness; incremental, idempotent; extracts cwd / git branch / tools | model |
| `quota` | One `QuotaProvider` per harness/plan; credentials read from the harness's own files (or cc-switch's DB read-only, or the OS keychain for manual providers), never stored in Tokencup; see `docs/design/PROVIDERS.md` | model |
| `store` | SQLite schema + migrations, `UsageSink` + `QuotaSink` impl, query helpers, rollups | model, pricing |
| `insights` | Aggregations and forecasts producing `dto::*` | model, store |
| `cli` | `tokencup status [--format …]` | model, store, insights |
| `src-tauri` | Tauri app shell | all |

## Data rules
- Events are upserted by `UsageEvent.id` (stable across re-parses; a later row with the same id replaces the earlier one, so streaming partials are superseded).
- Token buckets are disjoint (see `TokenCounts` docs). Collectors normalize harness quirks.
- Cost is computed at insert time with the price table of that moment, and can be recomputed (`store::reprice`).
- Detail rows are kept for 400 days (configurable); daily rollups by (date, harness, project, model) are kept forever, so Wrapped and per-project history never lose the session/project dimension.
- The optional statistics time zone is a per-device display and query preference. The desktop and CLI use IANA rules at the event instant. Named zones regroup retained usage from UTC hours, reading event detail at partial hours and splitting at offset changes. This leaves ingestion, prices, quota snapshots, the OS clock and sync payloads untouched. Archived and peer daily totals retain their recorded dates. Imported buckets with a timestamp use their recorded start and cannot be split into individual requests.
- Project identity uses stable IDs shared across harnesses. The store preserves collector cwds, caches directory resolution, and groups usage by Git worktree, remote and path keys. See [Project Identity](design/PROJECT-IDENTITY.md).

## Runtime (src-tauri)
- On start: full incremental sync on a background thread, then a `notify` file watcher on every `UsageSource::watch_roots()`; changes are batched (1.25 s while a window is visible, 10 s while hidden; every 5 s for Claude Code and Codex when two or more of their sessions were written to within the last minute) and trigger a sync of that source → `usage://updated`.
- In builds with the update key, one sleeping worker checks GitHub about once a day, or Gitee when GitHub doesn't answer, even in the tray. The dashboard reads its cached status and receives changes through `update://changed`. Settings → About & updates turns daily checks off. Only a click downloads the installer. Tokencup verifies the file and its version before stopping workers, checkpointing SQLite and releasing the app lock. See [Updates](design/UPDATES.md).
- Before changing a nonempty database layout, the writer saves one SQLite snapshot beside the database as `<name>.before-v<old layout>.bak`. A completed copy replaces the previous backup. The CLI and read-only connections never make a backup.
- Safety net: a full incremental sync every 5 minutes.
- Quota: poll every `quota_poll_minutes` (default 5) for providers enabled in settings; offline sources (Codex rollout) refresh on every sync → `quota://updated`.
- Windows: `main` (dashboard), `widget` (frameless, transparent, always-on-top, skip taskbar, Mica/Acrylic on Windows, vibrancy on macOS), tray icon with today's cost (tooltip on Windows, title on macOS, label and first menu line on Linux).
- Login launches pass `--autostart` and create only the tray. Duplicate login launches leave the running instance alone. A tray click or manual launch opens the dashboard and restores an enabled widget. The tray menu and shortcut can also open the widget independently. Closing the last window releases dashboard response caches and idle readers while incremental collection and alerts continue.
- Data dir: `tokencup_store::default_data_dir()` — `$TOKENCUP_DATA_DIR` if set (every `cargo` run in this repo sets it to `.dev/data`), else the OS data dir + `dev.tokencup.app` (same as Tauri `app_data_dir()`). It holds `tokencup.db`, the price cache, webview data and logs; the desktop app and CLI share it. Folder layout: `docs/DEV-ENVIRONMENT.md`.

- [Enhanced Claude CLI collection](design/CLAUDE-OTEL.md) and [enhanced Codex CLI collection](design/CODEX-OTEL.md) are independently off by default. Only an explicit toggle can add or remove Tokencup's own telemetry entries in the respective user settings. The tools share a loopback OTLP/HTTP listener with separate random paths. Disabling the last one releases the port. Native usage takes precedence for each session.

## Harness data locations (override with env vars for tests)
Other apps' SQLite databases are opened only through `tokencup_sqlite_ro::open` (or the Antigravity reader in
`collector/common/database`): nothing in their folders is created, written or deleted, and rows still in their WAL are
read.
A database the other app has closed (WAL mode, no `-wal`/`-shm`) is read in place with `immutable=1` through the
read-only VFS after 2 s without writes, and its file stamp is checked again afterwards; a change means the read is
retried.

| Harness | Path | Env override |
|---|---|---|
| cc-switch (read-only) | `~/.cc-switch/cc-switch.db` tables `providers` and `proxy_request_logs` (usage backfill, `docs/design/CCSWITCH-HISTORY.md`) | `TOKENCUP_CC_SWITCH_DB` |
| Device type (read-only, Linux) | World-readable hardware info only: `/sys/class/dmi/id/chassis_type` and `type`/`scope` of `/sys/class/power_supply/*`. macOS asks IOKit whether a smart battery exists; Windows asks for the power status | — |
| Other trackers' usage stores (read-only, history import) | magpie `~/.config/magpie/usage.jsonl`; Token Monitor `<app data>/Token Monitor/`; TokenTracker `~/.tokentracker/tracker/`; codeburn `~/.cache/codeburn/`; Claude-Code-Usage-Monitor `~/.claude-monitor/warehouse/` (docs/design/HISTORY-SOURCES.md) | `TOKENCUP_SRC_<ID>` |
| Git (opt-in, read-only, per project; off by default) | project roots, through the `git` program only: `log --numstat`, `rev-list`, `for-each-ref`, `rev-parse`, `config --get user.email` (docs/design/GIT.md) | — |
| Claude | `~/.claude/projects/<encoded>/<session>.jsonl` (+ `<session>/subagents/**`); live state only: `~/.claude/sessions/<pid>.json` (keys `pid`, `procStart`, `sessionId`, `status`, `statusUpdatedAt`, `name`, `updatedAt`) | `CLAUDE_CONFIG_DIR` |
| Codex | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`, `~/.codex/archived_sessions/`; session names only: `~/.codex/session_index.jsonl` and table `threads` (columns `id`, `name`, `title`, `updated_at_ms`) of `~/.codex/state_*.sqlite`, opened read-only (`mode=ro`) | `CODEX_HOME` |
| Antigravity | `~/.gemini/{antigravity-cli,antigravity,antigravity-ide,antigravity-acp}/brain/**` (CLI, desktop app, standalone IDE, standalone ACP; `.system_generated/logs/transcript_full[.jsonl]` or chunks) + `conversations/<id>.db` + `conversation_summaries.db`; a conversation id found in several homes is read from the first. Quota: only the `gateway.enabled` flag of `~/.gemini/config/config.json` (no quota query while an Enterprise Gateway is on) | `TOKENCUP_AGY_HOME` (the Gemini directory, or one home; passed to `agy` as `--gemini_dir`) |
| Kimi | `~/.kimi-code/sessions/<workspace>/<session>/[agents/agent-N/]wire.jsonl` | `KIMI_CODE_HOME` |
| Gemini CLI | `~/.gemini/tmp/<project>/{chats/session-*.json[l],.project_root}` | `GEMINI_CLI_HOME` (config root `$GEMINI_CLI_HOME/.gemini`) |
| OpenCode | `~/.local/share/opencode/opencode.db` (SQLite, V1 + V2 layouts) | `XDG_DATA_HOME`, `OPENCODE_DB` |
| ZCode | `~/.zcode/cli/db/db.sqlite` (also read by the cc-switch history import, session table only, to put subagent sessions under their parent) | `ZCODE_HOME` |
| Copilot CLI | `~/.copilot/session-state/<id>/{events.jsonl,workspace.yaml}` | `COPILOT_HOME` |
| Pi | `~/.pi/agent/sessions` | `PI_CODING_AGENT_SESSION_DIR`, `sessionDir` in the agent's `settings.json`, `PI_CODING_AGENT_DIR` |
| Oh My Pi | `~/.omp/agent/sessions`; Linux/macOS `$XDG_DATA_HOME/omp[/profiles/<p>]/sessions` | `PI_CODING_AGENT_SESSION_DIR`, `PI_CONFIG_DIR`, `OMP_PROFILE`/`PI_PROFILE`, `PI_CODING_AGENT_DIR` |
| MCode (MiniMax) | `~/.minimax` | `MINIMAX_DATA_DIR`, `MAVIS_DATA_DIR` |
| DeepSeek Harness | `~/.dsh/sessions` (zstd or v4 JSONL) | `DSH_HOME` |
| CodeBuddy Code | `~/.codebuddy/projects/**` | `CODEBUDDY_CONFIG_DIR` (parent of `projects`) |
| CodeBuddy IDE | Win `~/AppData/Local/CodeBuddyExtension/Data`, macOS `~/Library/Application Support/CodeBuddyExtension/Data`, else `~/.local/share/CodeBuddyExtension/Data` | — |
| Grok Build | `~/.grok/{sessions,archived_sessions}`; Grok Build 2: `~/.grok/agent-host/sessions/<id>/{usage.json,meta.json}` and `~/.grok/agent-host/last-heads/<id>.json` | `GrokBuildSource::new(root)` |
| Qoder | `~/.qoder/projects/**` (Global), `~/.qoder-cn/projects/**` (China) | `QODER_CONFIG_DIR` / `QODERCN_CONFIG_DIR` |
| WorkBuddy | `~/.workbuddy/projects/**` (China), `~/.workbuddy-ai/projects/**` (Global, "WorkBuddy AI"); both read when both exist | `WORKBUDDY_CONFIG_DIR` (China, or Global when its last segment is `.workbuddy-ai`), `WORKBUDDY_AI_CONFIG_DIR` (Global); parents of `projects` |

### Login identity sources (read-only; docs/design/ACCOUNTS.md)
Only the account id (or email) is read, and only as a hash (`accountKey`); tokens are used in memory for the vendor's
own quota endpoint and never stored.
- Claude Code: `.credentials.json` OAuth profile; on macOS the keychain identity observed during a normal quota read.
- Codex: `auth.json` (`tokens.id_token` / account id).
- Gemini CLI and Antigravity CLI: their own active Google account cache and OAuth identity record; Gemini CLI also
  checks the selected auth mode. On Windows, Antigravity keeps its OAuth record in the Credential Manager (generic
  target `gemini:antigravity`), not in a file.
- Kimi Code: the default model → its configured file-backed OAuth slot.
- Qoder and CodeBuddy Code: the active key in their `settings.json`.
