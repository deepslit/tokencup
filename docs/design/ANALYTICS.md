# Analytics catalogue: what vibecoders care about, and the data behind it

Status: approved direction (2026-12-07):
- richer analytics are Tokencup's main strength;
- they are not limited to what cc-switch shows or to the data already collected: new data may be captured.

Backend: B59 (tables, request log, series), B60 (new capture), B61 (insights). The UI is designed separately.

## Principles
- **The range drives everything.** Every analytic below answers "in this range (today / 7 d / 30 d / custom), with this
  scope (devices, subscription, harness)". Each one comes with a comparison to the previous equal period ("比上一周期
  +12%").
- **Local and private:**
  - capture counts, durations, sizes, names and paths, never prompt or response text;
  - file paths stay on this device: they are not in sync summaries, and peers get only aggregates (MULTI-DEVICE.md §4
    unchanged unless that doc says otherwise);
  - read-only towards harness logs, as always.
- **Cheap:**
  - parsed once, incrementally, by the collectors;
  - stored compactly;
  - read from B55-style read models (< 20 ms per command);
  - no new background polling.
- **Honest:** estimated values are marked "≈". Anything inferred states its rule in the doc and in a UI tooltip.

## A. Parity and beyond cc-switch (existing data; B59)
1. **KPI strip:**
   - 总成本, 请求数, 真实消耗 tokens (all kinds), 缓存命中率;
   - then 新增输入 / 输出 / 缓存写入 / 缓存读取;
   - each with the previous-period delta and a sparkline.
2. **Series:** any metric bucketed by hour (≤ 2 d), day (≤ 90 d) or week. Metrics: tokens by kind, cost, requests,
   errors, speed, TTFT, active sessions.
3. **Tables:**
   - 模型, 供应商, 项目, 会话;
   - 供应商 = harness, as cc-switch shows it ("Claude Code", "Codex", …). Decided 2026-12-07: no separate
     route / relay / maker tables. A relay or plan is looked at through the subscription view, which already filters
     the whole page by subscription; a second table for the same thing would only confuse;
   - **Route timeline** (backend only, not a table): Tokencup records, per harness, when the active endpoint changed,
     in the same way as the account timeline (ACCOUNTS.md §3). Signals, read-only: the harness config's base URL
     (e.g. Claude Code `settings.json` `env.ANTHROPIC_BASE_URL`, Codex `config.toml` provider), matched to a cc-switch
     or manual provider by base URL; none = official. Only the provider id is stored, never credentials. It is used
     only to credit usage to the right subscription (SUBSCRIPTIONS.md rule 2). History before the timeline began is
     not guessed;
   - columns: requests, cost, tokens, success rate, speed (median, per request, SPEED.md), TTFT, cache hit rate,
     cost per 1M output;
   - sortable.
4. **请求日志** (request log):
   - every request: time, harness, model, project, session, input / output / cache tokens, cost,
     latency, TTFT, speed, status (ok / error kind), tool calls;
   - paged and filterable by any column;
   - click-through to the session.

## B. New data to capture from the logs we already read (B60)
Per request:
- context size (input + cache read + cache write: what the model saw);
- reasoning tokens where reported;
- reasoning effort / thinking level where logged;
- error kind: rate limit 429, overloaded 529, context overflow, auth, network, tool-use refusal, other.

Per turn (one user message → the agent's work until it yields):
- user prompt count and length in characters (never content);
- turn wall time, split into model generation, tool execution and other;
- model calls per turn, tool calls per turn;
- outcome: completed, interrupted / aborted by the user, error.

Per tool call:
- tool name, normalised (Bash, Edit, Write, Read, Grep, apply_patch, web, MCP `server/tool`);
- duration (call → result timestamps);
- success or failure (`is_error`, non-zero exit where logged);
- for file edits: file extension (→ language), and lines added and removed. Derive these from the edit payload in the
  log (Claude `structuredPatch` / old/new strings, Codex `apply_patch` hunks), counting only, never storing the text.
- For shell commands: the command's first word only (`cargo`, `pnpm`, `git`, `pytest`…), so we can tell build/test/git
  time apart.

Per session:
- compactions (context resets) and their trigger;
- subagent spawns;
- resumes and forks;
- models used;
- peak context.

## C. Analytics built on A + B (B61)
**Spend**
- Cost per active hour.
- Cost per session (distribution).
- Cost per 1,000 lines changed.
- Month-end projection at the current rate.
- Cache savings in $ (what cache reads would have cost as fresh input).
- Spend spikes: a day or hour well above the trailing median, with the session behind it.

**Efficiency**
- Cache hit rate trend.
- Cache write waste: written cache never read before expiry, in $.
- Context bloat:
  - average and p90 context per request;
  - sessions that ran above 80 % of the model's window;
  - compactions per session.
- Retry cost: tokens spent on requests that errored.

**How the agent works**
- Autonomy: tool calls and model calls per user prompt. Longest autonomous run (time and steps).
- Where the time goes:
  - per range, generation vs tool execution vs waiting for you (time between the agent yielding and your next
    prompt);
  - per tool category: build/test/git/edit/read/search/web/MCP.
- Tool mix and tool failure rate. Top failing tools. Loops: the same tool failing ≥ 3 times in a row.
- Interruptions: turns you aborted, and how far in.
- Parallelism: concurrent sessions over time, peak, and the share of time with ≥ 2 agents running.
- Subagent share of tokens and cost.

**What got built**
- Lines added and removed by agents, per project, per language, per day. Files touched, and the hottest files.
- Languages: share of edits by language.
- Per project: cost, lines, sessions, active time, and cost per line, side by side.

**Models**
- Model mix over time.
- Effort / thinking distribution.
- Reasoning share of output.
- Cost-effectiveness: cost per 1M output vs speed vs success rate, per model (a quadrant).
- Service health:
  - speed and TTFT vs the model's usual;
  - error rate by kind (429 / 529) per hour;
  - "slow hours" of the day.

**Subscriptions and quotas** (range-independent ones stay small, see UI note)
- Value per day vs price.
- Quota window utilisation: how much of each 5 h / weekly window was used. Windows that reset mostly unused are
  "unused quota".
- Time blocked by limits (429 / quota exhausted), and when it happens.
- Best hours to use: lowest error and latency.

**Habits**
- Rhythm (hour × weekday).
- Streaks.
- Late nights.
- Prompt length trend.
- Prompts per day.
- Sessions per day.
- First and last activity per day.

**From the frontend's dashboard proposal (2026-12-07)**
- "休息的代价": a prompt that comes back after the cache expired (> 5 min, or > 1 h for 1 h cache) re-pays the
  context as cache write. Count and $ per range.
- Paid unit price vs list price: per subscription (in the subscription view), effective cost per 1M tokens vs the list
  price; shows relay discounts or multipliers (cc-switch's per-provider multiplier where it has one).
- Model fit: expensive-model requests with short output (e.g. Opus < 200 output tokens), and what the next tier down
  would have cost. A hint only; Tokencup never switches anything.
- Same-hour anomaly: this hour vs the median of the same hour on past days, marked on the chart.

## D. New sources, opt-in (later; each needs its own doc and an AGENTS.md exception)
- **Git (read-only):** commits and committed lines per project per day, from `git log --numstat` in project roots
  that sessions ran in. Together with B it gives "AI-edited lines that reached a commit" (retention) and cost per
  commit. Off by default, with a per-project switch.
- **Harness config facts:** which MCP servers, hooks and plugins are configured (names only), to explain tool mix.

## UI note (for the frontend discussion)
- Range-independent widgets (current quota rings, live speed) shrink to a compact strip. The space goes to
  range-driven analytics.
- The range picker must not shift layout. Switching ranges must be instant: cached reads, keep previous data.
