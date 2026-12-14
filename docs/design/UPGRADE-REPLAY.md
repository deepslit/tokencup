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
3. **Restarts read only what's new.** Startup sync reads appended bytes only. A file whose head is unchanged is never
   reread from the start. Rewritten or compacted files are detected by fingerprint and handled with the cheapest
   correct path. Target: every harness's startup sync < 5 s on the real-data copy, and the Codex outlier explained
   and fixed.
4. **Batch parser changes.** One version bump per harness per release at most. A bump needs a line in the release
   notes saying what is replayed and what it costs.
5. **Measured.** Each replay logs its scope, files, wall time and CPU. Every change that bumps a version reports these
   numbers measured on the real-data copy.
