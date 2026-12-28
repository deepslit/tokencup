# AGENTS.md — rules for every coding agent working in this repo

Tokencup is a local-first desktop dashboard for AI coding harness usage
(Claude Code, Codex, Antigravity, Kimi…): cost, tokens, quotas (5h / weekly),
per-project and per-model stats, a floating widget, and a year-in-review.
Read `docs/ARCHITECTURE.md` before starting.

## Development tools
Do not use Computer Use for development, debugging, previews or verification.
Do not open or control the user's browser, desktop apps, mouse or keyboard.
Use terminal commands, automated tests, builds and APIs instead.

## Ownership (do not edit outside your area)
| Area | Owner |
|---|---|
| `apps/desktop/src/**`, `apps/desktop/index.html`, `apps/desktop/public/**`, `apps/desktop/vite.config.ts`, `apps/desktop/tsconfig*.json`, `apps/desktop/package.json` | Frontend |
| `crates/**`, `apps/desktop/src-tauri/**`, `fixtures/**` | Backend |
| `crates/model/**`, `packages/contract/**`, `docs/**`, root configs, CI | Maintainer. Contract changes need a note in `docs/API-CONTRACT.md`. |

If your task needs a change outside your area, stop and write it under
"Requests to maintainer" in your final report instead of making it.

## Conventions
- **Performance first (product rule).** Tokencup runs all day next to heavy agent workloads and must not take
  noticeable resources from the user's machine. Every feature has a cost budget:
  - idle CPU ≈ 0: no busy loops, no polling or animation while nothing changed or nothing is visible;
  - incremental reads (cursors, tails) instead of rescans;
  - cache read models and invalidate on change;
  - `get_live` < 5 ms, other read commands < 20 ms;
  - background work is throttled and pauses when windows are hidden. One exception: a parser-upgrade replay keeps
    running while hidden at its slowest pace (≤ 1 % of one core, still paused while the machine is busy), so it
    always finishes for people who keep Tokencup in the tray (`docs/design/UPGRADE-REPLAY.md` rule 6).
  Briefs state the budget, and reports include a measurement.
- Rust: stable toolchain, edition 2021, `cargo fmt` + `cargo clippy --all-targets -- -D warnings` clean. No `unwrap()`/`expect()` on data from disk or network.
- Library crates must not depend on Tauri. Only `apps/desktop/src-tauri` does.
- Times are epoch **milliseconds** (`i64`); money is USD `f64`; tokens `u64`.
- Never log, store, or send credentials. Never read files outside the harness data dirs listed in `docs/ARCHITECTURE.md`.
  Exceptions:
  - cc-switch's DB is opened read-only (`mode=ro`) for its provider list (`docs/design/PROVIDERS.md`) and its usage
    history (`docs/design/CCSWITCH-HISTORY.md`). Keys from it are used only in memory, for that provider's own quota
    endpoint.
  - Other trackers' usage stores are read read-only for history import (`docs/design/HISTORY-SOURCES.md`, paths in
    `docs/ARCHITECTURE.md`). Credentials are never read from them.
  - Keys the user types for a manual provider go to the OS credential store (`keyring`), never to Tokencup's DB,
    settings or logs.
  - Git repos of projects the user turned on (off by default, `docs/design/GIT.md`) are read through read-only `git`
    commands (`--no-optional-locks`, `--numstat` counts only): never file contents or diffs, never author emails stored,
    never synced.
- Never write to another app's files or database (harness logs, harness configs, `~/.cc-switch/*`, project files).
  The only exceptions are the two explicit user toggles for enhanced Claude CLI and Codex CLI collection.
  Each can add or remove only its own telemetry entries in that tool's user settings
  (`docs/design/CLAUDE-OTEL.md`, `docs/design/CODEX-OTEL.md`). No startup writes or automatic repair.
  Credentials found in harness files (`docs/design/ACCOUNTS.md` §1) are read at request time, kept in memory only, and
  sent only to that vendor's own quota endpoint (Claude also: Anthropic's profile endpoint to identify a token,
  `docs/design/ACCOUNTS.md` §3).
- **Google logins (Antigravity, Gemini CLI): Tokencup never reads or sends their OAuth tokens, to any endpoint.**
  Google's Antigravity terms forbid using its credentials (such as OAuth tokens) in third-party software, and accounts
  were suspended for it. Their quota and plan come only from Google's own programs (`agy usage`) and local files.
  The token record may be opened only to derive the account key (identity fields), never the token itself.
- Usage data leaves the machine only through multi-device sync (`docs/design/MULTI-DEVICE.md`): only when the user
  turned it on, only to the user's own paired devices, only the summaries in §4 of that doc, over the authenticated
  encrypted channel. Never raw events, prompts, file contents or credentials. Pairing keys live in the OS credential
  store only.
- Code ported from cc-switch gets this header and stays MIT:
  `// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),`
  `// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.`
- Tests use synthetic fixtures under `fixtures/` (see `fixtures/README.md`). Never commit real logs.
- Commits: Conventional Commits (`feat(collector): …`, `fix(store): …`). One task = one branch `task/<id>-<slug>`.
- Regenerate TS bindings after touching `crates/model`: `pnpm contract`.

## Commands
- `cargo test --workspace` / `cargo clippy --workspace --all-targets -- -D warnings`
- `pnpm install` / `pnpm dev` (Vite only, mock data) / `pnpm tauri dev` (full app)
