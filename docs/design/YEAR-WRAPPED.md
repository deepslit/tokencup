# Vibecoding Year Wrapped (year-end easter egg)

Status: approved direction (2026-12-05). Backend task B14; UI by the frontend.
v2 redesign approved (2026-12-09): 12 pages built around a 16-type
"Vibecoder persona", using the capture data of B60 (turns, tools, edits, session facts). Backend B74; UI by the
frontend session. The v2 section below wins where it disagrees with the older text.
v2.1 (review of the real build, 2026-12-09) wins over v2 where they disagree.

## v2.1: what the real build showed, and the changes
Notes on the real build:
- the growth page showed an absurd ratio between two months, and the model timeline labels piled on top of each other;
- "生成提示词" showed nothing and felt stuck;
- the poster should show what people brag about (money, tokens), not the persona axes;
- the money page was wrong (far too low for the year, and a made-up "paid");
- emoji don't fit the style.

Findings on the real data:
- **Wrapped counted this device only.** Usage on paired devices was missing. Synced `day` rows (date × harness × model
  × project usage) and `session` rows carry cost, tokens, requests, models and days for every paired device.
- **`paidUsd` can't be known.** Past subscriptions before Tokencup are not on record, and configured prices are not
  what was paid. Dropped.
- **Months are meaningless for a new install.** History before Tokencup is sparse (a month can have a single request),
  so any month ratio or 2027 projection is noise (the projection was lower than the year so far). Dropped.
- **`models` returned every model** instead of the top 8, which is what made the timeline unreadable.
- `recap.longestSession` can be a session with a few requests spread over weeks: the v1 wall-clock rule. Use
  `longestSessions[0]` (active time) everywhere.
- Lines of code are inflated by `Write` of whole files (far more lines added than removed). Keep them, labelled "AI 写下的
  行数", but never as the hero number.
- Low-signal pages: tool ranking, failure loops, hottest file names (masked, so nothing to see), phrases with low counts.

**Scope rule.** Money, tokens, requests, sessions, models, active days, streak, busiest day, latest night and peak
hour are **all devices** (this device + paired devices' synced rows, like the dashboard's "all devices"). Capture
details (tools, commands, lines, autonomy, waiting, compactions, phrases, swearing, persona axes) are **this device**
and say "本机" when paired devices exist. Never mix the two in one number.

**The story (10 pages):**

| # | Page | Hero | Supporting |
|---|---|---|---|
| 1 | 开场 | total tokens of the year (all devices) | requests, active days, first day on record |
| 2 | 钱 | API-equivalent value of the year | per active day, the priciest day and its project, cache savings (small) |
| 3 | 你的 AI 团队 | the 主力 model | 4 staff cards (主力 / 最贵 / 最快 / 新人), harness mix, peak concurrent agents |
| 4 | AI 替你干的活 | tool calls | tool calls per prompt, top 3 commands, the longest autonomous run, interrupts |
| 5 | 代码 | lines written by AI | languages; top project by lines (hidden with the money/project switch) |
| 6 | 屎山 | the longest session's active hours | its requests, cost, compactions ("失忆 N 次"), subagents |
| 7 | 你说的话 | the top habit ("继续" × N) | phrases only with count ≥ 20, swearing (masked) |
| 8 | 互相等待 | you waited vs the agent waited | |
| 9 | 作息 | longest streak | latest night, peak hour, busiest week, weekend share |
| 10 | 人格 + 海报 | persona name | the 4 axes on the reveal page only |

- Dropped: the growth page, the 2027 projection, the payback multiple and paid, hottest files, the tool ranking,
  failure loops.
- Model debuts move into page 3 as a vertical list of the top 6 models with their first-use dates. No horizontal
  timeline.
- Pages under a minimum are skipped:
  - page 7 when no habit has ≥ 20;
  - page 8 without captured turns;
  - page 3's 新人 card when fewer than 3 models.

**For every user, not one.** The first real-data review covered one heavy user's data. Every page, rule, threshold and
line of copy must also work for these profiles; both sides test them with synthetic data:

| Profile | What must hold |
|---|---|
| Light: 1 harness, about 10 active days, $20 | no page looks empty or mocking; small numbers read well ("12 天"); pages under their minimum are skipped; the story still has ≥ 5 pages |
| Codex-only or Kimi-only | no Claude-only facts assumed (cache write, compaction markers, `Task` subagents); missing timing → no speed claims |
| Single device | no "本机" or "2 台设备合计" labels |
| Installed in December | "自 X 起" everywhere; no year-long claims ("这一年") on a few weeks of data, say "这段时间" |
| No capture data (only imported history) | capture pages are skipped, persona is null → the reveal page is replaced by a numbers finale, not an error |
| English UI | every string translated; numbers and dates localised; the swear lexicon and habit counters work on English prompts |
| Very heavy: 100B tokens, $50k | number formatting (100B, $50k), no overflow on 9:16 and 1:1 cards |
| No subscription, unpriced models only | the money page shows tokens instead of $0, never "$0.00" as a hero |
| Day-time, one task at a time, terse | persona copy for all 16 types is fair and fun, never insulting; no type reads as "worse" |

- Copy is written for "you" in general. It never contains facts from one user's data. Numbers in copy come
  from the user's own fields.
- Persona thresholds were checked on one data set: keep them as named constants. Before the release, recheck them
  against the synthetic profiles so each pole is reachable by realistic usage.

**The poster (share card):**
- hero: total tokens, then the API-equivalent value;
- 4 tiles: requests, active days, the longest session's hours, peak concurrent agents;
- the persona name as a title badge, with no axis sliders;
- the money/project switch hides the $ figure and swaps it for tokens per active day.

**Art (decided 2026-12-09):** no illustrations and no generated images. Several directions were tried; none added
meaning, since people share the numbers and the persona name. Instead:
- Typography first: one big number and one line per page, in the dashboard's dark glow style. No emoji; UI glyphs
  are line icons.
- Three data-drawn visuals, drawn in code from each user's own data, rendered once and static:
  - **开场**: the year as a ring, one ray per day, length = tokens, from `get_heatmap({ year, scope: null })`;
  - **作息**: the 7×24 rhythm as a star field, from `get_rhythm` with the year range and `scope: null`;
  - **屎山**: the longest session's context per request as a mountain silhouette, where a compaction is a cliff, from
    `get_requests({ sessionId, range })` `contextTokens` (this device), downsampled to ≤ 400 points.
- **Persona page**: the 4 letters, the name and the roast are the hero. The axes set the palette: night → cool
  violet/cyan, day → warm coral/amber; hands-off/many agents → more glow layers. No picture.

## v2: the story (12 pages)
The share hook is the persona (page 12). Every page is a single screenshot-worthy statement with one big number.
Pages without data are skipped (e.g. no captured turns → no page 4), never shown empty.

| # | Page | Content | Data |
|---|---|---|---|
| 1 | 开场 | lines of code written with AI this year, a fun equivalence (books, "a Linux 0.01 kernel"), first day on record | `code`, `recap.firstEventMs` |
| 2 | 钱 | API-equivalent value vs what the subscriptions cost → payback multiple; the priciest day and its project; cache savings | `money` |
| 3 | 你的 AI 团队 | models as staff cards: 主力 (most requests), 最贵 (most cost), 最快 (speed), 新人 (latest first use); harness mix; peak concurrent agents | `models`, `recap.byHarness`, `concurrency` |
| 4 | 放手程度 | tool calls per prompt; the longest autonomous run (time, steps, project); turns you interrupted | `autonomy` |
| 5 | AI 的一年 | tool call ranking, most-run commands, the most failing tool, "hit the same wall 3× in a row" loops | `tools` |
| 6 | 代码 | lines added / removed, language rainbow, hottest files (masked by default), top project by lines | `code` |
| 7 | 屎山 | the longest session, compactions ("失忆 N 次"), subagents spawned | `longestSessions`, `mostCompactedSessions`, `totalCompactions`, `sessionFacts` |
| 8 | 你说的话 | catchphrases, how many "继续", politeness, swearing (masked) | existing fields |
| 9 | 互相等待 | hours you waited for the agent vs hours the agent waited for you | `waiting` |
| 10 | 作息 | latest night, peak hour, longest streak, busiest week, weekend share | `recap`, `rhythm`, `busiestWeek`, `weekendShare` |
| 11 | 成长 | month by month; "December was N× April"; model timeline (first use of each model) | `months`, `models[].firstUsedMs` |
| 12 | 人格揭晓 + 分享 | persona type, its 4 axes, poster with the persona + 4 headline numbers; hide money / project names switch; every page shareable alone | `personaV2` |

Optional, kept: the agent insights (roast and advice, layer 2 below) and a "照这个速度 2027 年…" projection, computed
by the UI from `months` (average of the last 3 full months × 12, marked ≈).

Not done: rankings against other users ("超过 90% 的用户"). Tokencup has no one else's data; a made-up percentile would
be dishonest.

### Persona: 16 types from 4 axes
The backend returns the measured value and score per axis and the 4-letter code. Names, roasts and art are UI copy
(i18n), so they can be rewritten without a backend change. Axis order is fixed: autonomy, hours, parallel, verbosity.

| Axis | Letters | Value | 0.5 point |
|---|---|---|---|
| autonomy | **A** 放手 / **H** 盯梢 | tool calls per user prompt (captured turns) | 10 |
| hours | **N** 夜行 / **D** 日间 | share of requests at local 22:00–05:59 | 0.20 |
| parallel | **M** 多开 / **S** 专一 | share of active minutes with ≥ 2 sessions producing requests | 0.25 |
| verbosity | **V** 话痨 / **T** 寡言 | mean prompt length in characters (captured turns) | 120 |

- `score = value / (value + threshold)`: monotonic in 0–1, exactly 0.5 at the threshold. The first letter wins when
  `score ≥ 0.5`. The UI draws each axis as a slider at `score`.
- Axes without data (e.g. no captured turns) get `value: null`, `score: 0.5`, and the letter of the lower pole; the
  persona is still produced when at least 2 axes have data, else `persona` is null.
- Thresholds are constants in the backend; they were checked against one real data set only, revisit with more.

Draft names (UI copy; the frontend polishes them):

| Code | 名字 | Code | 名字 |
|---|---|---|---|
| ANMV | 夜班总指挥 | HNMV | 通宵监工 |
| ANMT | 深夜包工头 | HNMT | 夜巡多线程 |
| ANSV | 午夜导演 | HNSV | 深夜结对搭子 |
| ANST | 夜行甩手掌柜 | HNST | 夜猫手艺人 |
| ADMV | 白天调度中心 | HDMV | 盯盘交易员 |
| ADMT | 流水线厂长 | HDMT | 多线程审稿人 |
| ADSV | 产品经理型 | HDSV | 结对编程老师 |
| ADST | 一句话老板 | HDST | 精雕匠人 |

### Data rules (B74)
All from Tokencup's own database, for the local calendar year. Capture data (turns, tools, edits, session facts) only
exists since B60 ran, and only for logs still on disk then: `captureSinceMs` is the earliest captured turn in the year,
and pages 4, 5, 6, 9 and the autonomy/verbosity axes say "自 X 起" when it is later than Jan 1.
- **Active time** of a run or turn: the sum of gaps ≤ 5 min between its consecutive records (requests, tool starts and
  ends). A turn left open overnight must not count as a 100-hour run. Real data had a "turn" of several days.
- **Longest autonomous run:** the turn with the most active time; with tool calls, model calls, project, start.
- **You waited:** the sum of turn active time. **The agent waited:** for each turn after the first in a session, the gap
  from the previous turn's end to this turn's start, counted only when ≤ 2 h (a session left overnight is not
  waiting). Also the longest such gap.
- **Commands:** the first word of the real command: skip leading `cd …`, `export …`, `set …`, `VAR=value`, `sudo`,
  `env`, and look past `&&`, `;`, `|`. On real data, `cd` was the top command, about three quarters of all. Fixed in
  the collector capture with a capture parser version bump, so stored rows are recomputed; the one-time recapture must
  stay inside the existing throttled sync and be measured.
- **Tool names** normalized across harnesses for the ranking: `shell` (Bash, exec, shell, run_command…), `read`,
  `edit` (Edit, Write, MultiEdit, apply_patch…), `search` (Grep, Glob…), `web`, `agent` (Task / subagents),
  `plan` (todo / plan tools), `mcp:<server>`. Raw names stay in the database.
- **Failure loops:** the same normalized tool failing ≥ 3 times in a row within a session counts once.
- **Concurrency:** per local minute, the number of distinct sessions with a request in that minute. Peak and when.
- **Hottest files:** file name only (no directory), top 5 by lines added + removed. Never full paths in the result.
- **Languages:** by extension, mapped to a language name (`ts`/`tsx` → TypeScript, `md` → Markdown …), by lines added.
- **Money:** `apiEquivalentUsd` = the year's cost. `paidUsd` = the configured subscriptions' prices over the billing
  cycles that overlap the year, clipped to the year and to cycles after the subscription was added (same rules as
  `get_subscription_history`); null when no subscription is configured. Priciest day with its top project. Cache
  savings = sum of `cache_savings_usd`.
- **Months:** 12 entries (zeros included), requests, cost, tokens, lines added.
- **Budget:** computed on demand when Wrapped opens, cached in kv per year like v1, invalidated by `refresh`; first
  computation < 2 s on a year of real data, then < 20 ms. No background work, no new polling.

## What it is and is not
- A **one-off easter egg** for the end of the year: people open it once, screenshot it, share it. It is
  **not** part of the everyday dashboard and **not** the same as Recap (`get_recap`), which stays the
  regular week/month/quarter view of numbers.
- Its own menu entry, shown only in season (default: Dec 1 – Jan 31 local time), with a dismiss/hide
  option. Code is kept small and isolated so it can be removed or re-skinned next year.
- Goes deeper than numbers: the story of how you worked with agents this year: the longest "shit-mountain"
  session (how long, how many compactions), what you said most often, how often you swore, and
  agent-written roasts and "next year, remember to …" advice.

## Two layers
### 1. Local scan (free, private, automatic)
Tokencup reads the harness logs of the year **once, on demand**, computes aggregates, and keeps only the
aggregates (kv cache per year). No message text goes into the database, and nothing is sent anywhere.
- **Longest sessions:** the top 3 by wall-clock duration and the top 3 by compactions, each with duration,
  user turns, requests, tokens, cost, compactions and project name. Compactions come from log markers
  (Claude `system/compact_boundary`, Codex compaction events, others where available).
- **What you said:** user prompts only (never assistant output, tool output, pasted code or file contents).
  - Normalization: trim; drop code blocks, paths, URLs and anything over 200 chars.
  - Most-said short phrases: whole prompts ≤ 20 chars, e.g. "继续", "好的", "按你的建议来"; top 10 with
    counts.
  - Totals: prompt count, total characters, longest prompt.
  - Habit counters: "continue"-type nudges, thanks/please, "why"/"为什么", questions.
- **Swearing:** a built-in zh + en lexicon (mild/strong). Count, top words (shown masked by default, e.g.
  "f**k"), the angriest day, and the session where you swore most.
- **Time:** the latest night prompt, the hour you are most active, and the longest streak (reuse the year
  recap).
- Plus the year `RecapReport` numbers (tokens, cost, favorite model, top project, persona).

### 2. Agent insights (optional, the user's own agent, copy-paste)
For qualitative parts (what the shit-mountain was about, a roast, advice) the user uses the agent they
already have (Claude Code, Codex, Kimi …). Tokencup never calls an LLM itself.
1. The user clicks "Let my agent analyze". Tokencup writes a **digest** to
   `<data dir>/wrapped/<year>/digest.md`: the local-scan aggregates plus a bounded sample of the user's own
   prompts from the top sessions, ≤ 60 KB. Each prompt is truncated and has obvious secrets (keys, tokens,
   emails) masked. Tokencup shows a ready prompt with a Copy button.
2. The prompt tells the agent to read **only** that digest file, write **only** the result file
   `<data dir>/wrapped/<year>/agent-result.json` matching a JSON schema embedded in the prompt, and
   touch nothing else.
3. Tokencup watches that path, validates the JSON and imports it (`wrapped://agent-imported`). The user can
   also paste the JSON into a text box (fallback for agents that cannot write files).
4. "Delete wrapped data" removes the digest, the result and the cached aggregates.

Privacy copy in the UI:
- The local scan never leaves the machine.
- The agent step is optional. It sends the digest to whichever model the user's agent uses, just like
  pasting it into that agent yourself.

## Contract (0.5.0)
Types (`crates/model/src/dto.rs`): `YearWrapped`, `WrappedSession`, `WrappedSwearing`, `WrappedAgentPrompt`,
`WrappedAgentInsights`, `WrappedCard`. Commands:

| Command | Args | Returns |
|---|---|---|
| `get_year_wrapped` | `{ year, refresh? }` | `YearWrapped` (runs the scan on first call / refresh; cached afterwards) |
| `get_wrapped_agent_prompt` | `{ year, language }` | `WrappedAgentPrompt` (writes the digest, returns prompt text + paths) |
| `import_wrapped_agent` | `{ year, json? }` | `WrappedAgentInsights` (from pasted text, or from the result file when `json` is null) |
| `clear_year_wrapped` | `{ year }` | `void` |

Event: `wrapped://agent-imported` → payload `WrappedAgentInsights`.

## Agent result schema (what the agent writes)
```json
{
  "version": 1,
  "agent": "claude-code | codex | kimi | other",
  "language": "zh-CN | en",
  "headline": "one-line title for the year",
  "cards": [
    { "id": "shit_mountain", "title": "...", "body": "...", "stat": "optional short number/phrase" }
  ],
  "advice": ["next year, remember to …", "..."]
}
```
Known card ids (the UI has art for them; others render generically): `shit_mountain`, `catchphrase`,
`swearing`, `night_owl`, `roast`, `growth`, `favorite_project`. Limits: ≤ 8 cards, title ≤ 40 chars,
body ≤ 280 chars, advice ≤ 5 × 120 chars. Unknown fields are ignored; oversize text is truncated on import.
