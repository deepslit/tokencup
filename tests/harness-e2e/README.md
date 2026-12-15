# Harness end-to-end tests

Checks that Tokencup's collectors read the logs written by the **real, current release** of each harness CLI,
not only the synthetic fixtures under `fixtures/`. Runs in GitHub Actions
(`.github/workflows/harness-e2e.yml`): by hand, weekly, and on pushes to `task/harness-e2e*`.

No accounts, credentials, repository secrets or paid API calls are involved. Never run these CLIs on a
developer machine: they would write into the real `~/.claude`, `~/.codex`… folders that Tokencup reads.

## How it works
1. `fake-server.mjs` is a local HTTP server that speaks enough of the Anthropic Messages, OpenAI Chat
   Completions, OpenAI Responses and Gemini APIs for a CLI to finish a turn. Response *n* reports distinctive
   usage (fresh input `n*10000+1111`, cache read `+2222`, Anthropic cache writes `+3333` / `+4444` for 5 min /
   1 h, output `n*100+55`, reasoning 7) in each API's own shape, and is logged to a ledger.
2. `run.mjs install <harness>` installs the CLI's latest release from the vendor's own package or installer.
3. `run.mjs run <harness>` makes a throwaway `HOME` (and XDG dirs) and a throwaway git project, writes the
   CLI's documented custom-endpoint settings (`harnesses.mjs`) with a dummy key, and runs two prompts: one
   new and one that continues the same session.
4. After each prompt the `e2e_dump` example (`crates/collector/examples/e2e_dump.rs`) reads that HOME with
   the collector, incrementally from the previous read and also from scratch, and prints the events.
5. The checks, per stage:
   - every event matches one served response exactly: fresh input, output, cache read, 5 min and 1 h cache
     write, model (a billing tier marker may follow it), cwd = the project;
   - every main-turn response (one sent with the harness's tool set) is read, none twice;
   - helper calls (titles, routers, summaries) may be absent from the session log and are listed;
   - the expected number of sessions, a session row for each, no sync errors, a second sync adds nothing,
     and the incremental read equals the full read.
   Reasoning tokens are a warning only, since some logs do not keep them.
6. Each leg writes a job summary row and uploads its ledger, CLI output, collector output and the HOME it
   wrote (synthetic content only) as an artifact.

## Harnesses
| Harness | Package | Endpoint setting | API |
|---|---|---|---|
| Claude Code | `@anthropic-ai/claude-code` | `ANTHROPIC_BASE_URL`, `ANTHROPIC_API_KEY` | Anthropic Messages |
| Codex | `@openai/codex` | `model_providers.<id>` in `config.toml` | OpenAI Responses |
| Gemini CLI | `@google/gemini-cli` | `GOOGLE_GEMINI_BASE_URL`, `GEMINI_API_KEY`, API-key auth | Gemini |
| OpenCode 1 | `opencode-ai` | `provider.<id>` with `@ai-sdk/openai-compatible` | Chat Completions |
| OpenCode 2 | `@opencode/cli` | `providers.<id>` with `aisdk:@ai-sdk/openai-compatible` | Chat Completions |
| Kimi Code | `@moonshot-ai/kimi-code` | `KIMI_MODEL_*` | Chat Completions |
| GitHub Copilot CLI | `@github/copilot` | `COPILOT_PROVIDER_*` (bring your own model, no GitHub login) | Chat Completions |
| Grok Build | `https://x.ai/cli/unified/install.sh` | `[model.<id>]` in `~/.grok/config.toml`, `XAI_API_KEY` | Chat Completions |
| CodeBuddy Code | `@tencent-ai/codebuddy-code` | `~/.codebuddy/models.json` | Chat Completions |
| Pi | `@earendil-works/pi-coding-agent` | `~/.pi/agent/models.json` | Anthropic Messages |
| Oh My Pi | `@oh-my-pi/pi-coding-agent` (Bun) | `~/.omp/agent/models.yml` | Chat Completions |
| MCode (MiniMax) | `@minimax-ai/code` | `mcode provider add` | Chat Completions |
| DeepSeek Harness | `@deepseek-ai/dsh` | `llm-pi-ai` providers in a profile patch list | Chat Completions |

Not tested, and why:
- **Antigravity**: GUI app with a Google login. Tokencup never uses Google logins (`AGENTS.md`).
- **CodeBuddy IDE, WorkBuddy**: desktop apps without a CLI (WorkBuddy has no Linux build).
- **Qoder**: the CLI requires a Qoder account (browser login or personal access token); bring-your-own
  model is set up only in an interactive wizard and needs a paid plan.
- **ZCode**: only the desktop app is released. Its CLI exists only as source in the ZCode repository, not as
  a published release.

## Adding a harness
Add an entry to `harnesses.mjs` (install command, settings, two prompts, and `sessions` if a continued prompt
starts a new session) and its id to the workflow matrix. Use only the vendor's documented custom-endpoint
settings with a dummy key. If the CLI needs a real login, document it above instead.
