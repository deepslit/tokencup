# Upgrades and restarts must not be felt

Status: approved direction (2026-12-09). Reopening or upgrading the app must not reread everything or load the machine.
Backend B78.

## What happened
- **Upgrade replays.** When a release bumps a collector's `parser_version`, every file of that harness is parsed
  again from the start. On real data:
  - B74 (command capture): 192 s, about 23–47 % of one core;
  - B76 (Antigravity capture): several minutes at 4–8 % of one core.

  Releases came daily, so users would feel every upgrade.
- **Restart checks.** Startup sync is incremental and usually takes 1–6 s. But Codex sometimes took 17–50 s and
  added 0 events (few files had changed). That looks like whole-file rereads where a tail read was expected.

## Rules
1. **Scoped replays.** A parser change declares what it affects: usage events, capture rows (turns / tools / edits
   / facts), or one capture kind. The replay recomputes only that, and only from the files that can contain it.
   Usage events are never re-derived because of a capture-only change. Never a blind full re-parse.
2. **Invisible pacing.** Replays run as background work:
   - ≤ 2 % of one core averaged over any minute;
   - paused while the harnesses are actively writing (live sessions running) or the machine is busy, and resumed
     when idle;
   - resumable across restarts (progress is stored, so a restart never starts over);
   - never delays new usage. New lines are read first; the replay fills in behind them.
6. **A replay always finishes** (added 2026-12-15, after the Antigravity replay of 0.1.0 stayed pending for a day and
   held back all new Antigravity usage):
   - Replay reads have their own read state (cooldowns, caches, partial progress), separate from live reads, and skip
     the live admission throttle: a file that keeps growing is still replayed. The replay's CPU budget paces it.
   - A deferred replay read keeps its partial progress. An input that fails three times is skipped.
   - A replay that makes no progress for 2 h of complete passes, only waiting on unavailable or failing inputs, logs a
     warning and ends.
   - Harnesses take turns: each has its own retry time and the one waiting longest goes first. One harness's waiting
     replay never holds back another's.
   - A replay uses at most half of the hourly budget for copying other apps' databases, so new usage keeps the rest.
   - A replay also runs while every window is hidden (added 2026-12-15, after the 0.1.1 Antigravity replay paused in
     the tray with only its last check left). Hidden, it uses the slowest pace (about 1/128 of one core, under 1 %);
     visible, the normal pace. The busy-machine pause and every other gate stay. This is the only background work
     that keeps going while hidden: other reads, refreshes and animation still stop.
3. **Restarts read only what's new.** Startup sync reads appended bytes only. A file whose head is unchanged is never
   reread from the start. Rewritten or compacted files are detected by fingerprint and handled with the cheapest
   correct path. Target: every harness's startup sync < 5 s on the real-data copy, and the Codex outlier explained
   and fixed.
4. **Batch parser changes.** One version bump per harness per release at most. A bump needs a line in the release
   notes saying what is replayed and what it costs.
5. **Measured.** Each replay logs its scope, files, wall time and CPU. Every change that bumps a version reports these
   numbers measured on the real-data copy.

## Bumps by release
- **0.1.3** (usage scope only; capture not replayed). Synthetic cost, 300 sessions × 40 turns per harness
  (`replay_cost_bench.rs`, release build): Kimi Code usage 1, wires with `modelSteps` only, take the provider model
  (52.8 MB, 4.6 s CPU, about 5 min paced visible / 10 min hidden). Pi usage 1, sessions with `cacheWrite1h` only,
  split the 1-hour cache write (42.5 MB, 1.3 s CPU, 1.3 / 2.7 min). Oh My Pi usage 2, every session, the 1-hour split
  plus a repeated response counted once, with stored rows the log no longer produces removed (42.5 MB, 0.9 s CPU,
  1 / 2 min).
- **0.1.4** (usage scope only; capture not replayed). Synthetic cost (`replay_cost_bench.rs`, release build): ZCode
  usage 1, requests of subagent sessions (`subagent` / `workflow_child`, or a parent on anything but `fork` /
  `workflow_parent`) belong to the top-level session; event ids are unchanged. The one database is read again, and
  when the replay ends the tool's session rows that no request (detail or rollup) refers to and that are unrated are
  removed (the old child sessions). 300 sessions × 40 requests, every fourth with a subagent: 12,000 requests, 750
  moved, 75 child rows removed (2.3 MB database, 1.1 s CPU, about 1.2 min paced visible / 2.4 min hidden). The ZCode
  cursor also gains a request fingerprint: an older cursor makes the first live sync after the update read the
  database once in full (the same full read 0.1.3 did on every database change), which also writes the parent
  session rows.
  Antigravity usage 1, every conversation: steps a forked
  conversation copied from its parent (native step source session ≠ the conversation) are left out, and the rows
  stored for them are removed (`replay_prunes_usage`; a conversation is published once its native read completes, and
  a conversation with no rows left is checked too). Synthetic cost, 300 conversations × 40 turns, every fifth a fork
  copying half of its parent (`replay_cost_bench.rs`, release build): 44.5 MB, 4.3 s CPU, 12 000 → 10 800 rows, about
  4.6 min paced visible / 9.2 min hidden. On a real history of ~440 conversations / 29k requests: 36.5 s CPU,
  ~39 min paced visible / ~78 min hidden. Live reads don't wait for the full native read: a new conversation is
  published once a light check of its step metadata has found the copied steps.
