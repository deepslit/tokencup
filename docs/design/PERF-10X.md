# Performance round "10x" (B66, B67, frontend F-10x)

The goal is one thorough performance round that cuts Tokencup's resource use about 10×. The reference point is
cc-switch's background, which is barely visible.

## Baseline (installed eb94d68, 2026-12-08)
Measured on a real Windows 10 machine. The dashboard and widget are open, and 2 Claude sessions are writing. Figures
are over 30 s.

| Process | Kind | CPU, % of one core | Private working set |
|---|---|---:|---:|
| `tokencup-desktop.exe` | backend | 4.4 % | 106 MB |
| WebView2 renderer | dashboard page | 1.6 % | 117 MB |
| WebView2 renderer | widget page | 0.1 % | 43 MB |
| WebView2 gpu-process | | 0.8 % | 53 MB |
| WebView2 browser | | 0.3 % | 31 MB |
| WebView2 utility ×2, crashpad | | 0 | 12 MB |
| **Tree** | | **≈ 7 %** | **≈ 361 MB** |

**Why it disagrees with Task Manager.** Tokencup's "自身 363 MB" is the whole tree. Task Manager on Windows 10 shows
only the backend under "Tokencup (≈104 MB)" and lists the WebView2 processes separately as "Microsoft Edge WebView2".
Neither number is wrong, but the UI must show the split (contract 0.24.0 below).

## Where it goes
1. **WebView2 is ~70 % of memory.** It stays alive while no window is visible: the main window and the widget are only
   hidden, never destroyed.
2. **The backend costs 106 MB and ~4 % of a core with 2 active sessions.** Every append triggers a sync, a read-model
   refresh and an emit about once a second, even when nothing is on screen. Other always-on work:
   - `windows::poll` wakes every 250 ms for life;
   - `metrics` runs on a 1 s cadence;
   - live-session scans;
   - SQLite caches across several connections.

## Targets (per scenario, measured the same way as the baseline)
| Scenario | Now | Target |
|---|---|---|
| S1 **Tray only** (no window visible), 2 active sessions | backend 106 MB / ~4 %, plus 255 MB of WebView2 | **tree ≤ 30 MB, ≤ 0.5 % of one core**. No WebView2 processes. |
| S1b Tray only, no harness activity | | **0 wakeups more often than once a minute**, CPU ≈ 0 |
| S2 Widget only | ≈ 361 MB (both webviews alive) | **tree ≤ 120 MB**, ≤ 0.5 % of one core |
| S3 Dashboard open, idle overview | renderer 117 MB | **renderer ≤ 70 MB**, tree ≤ 200 MB, ≤ 1 % of one core |
| Reopening the dashboard from tray (cold webview) | instant (hidden) | **first meaningful paint ≤ 600 ms** |

S1 is where Tokencup spends most of its day, and that is where 10x is fully reachable. With a window on screen, WebView2
has a floor of about 80–100 MB (browser + gpu + renderer), so S2/S3 aim lower but can't reach 10x.

## Rules for this round
- **No window visible means no WebView2.**
  - Closing the dashboard destroys its webview, and the tray, hotkey and widget menu recreate it.
  - The widget's webview exists only while the widget is shown.
  - Settings, position and size survive, as today.
- **Hidden means lazy.** While no window shows usage:
  - sync still ingests, coalesced to ≥ 10 s windows;
  - read models are marked dirty and rebuilt on the next read, not on every append;
  - no `usage://updated` emits;
  - the tray text updates at most every 30 s;
  - notifications (budget and quota alerts) still fire on time: they read cheap live counters, not the read models.
- No timers that wake while there is nothing to do. `windows::poll` runs only while the widget is visible and
  click-through or hide-in-fullscreen needs it.
- Memory is bounded:
  - SQLite cache and mmap limits per connection;
  - caches with caps;
  - buffers released after bursts;
  - the allocator returns memory to the OS (measure; mimalloc with purge is allowed if it measurably helps).

## Contract 0.24.0
`ResourceSnapshot` gets `appUiCpuPercent` and `appUiMemoryBytes`. These are the WebView2 share, already
included in `appCpuPercent` and `appMemoryBytes`. Its processes are `msedgewebview2.exe` descendants of
Tokencup. The UI shows "Tokencup 后台 X · 界面 Y" and explains that Task Manager lists 界面 as "Microsoft Edge WebView2".

## Split
- **B66 (backend, windows):** webview lifecycle, the `windows::poll` cadence, WebView2 memory-target hints, and
  0.24.0 in `crates/resources`. Files: `src-tauri/src/windows.rs`, `platform.rs`, `lib.rs` (window parts),
  `crates/resources/**`.
- **B67 (backend, engine):** S1 CPU and backend memory, measured headless (extend `steady_bench`). Files: `crates/store`,
  `crates/collector`, `crates/insights`, `src-tauri/src/{sync/**, metrics.rs, live_sessions/**, quota*, prices.rs,
  state.rs}`.
- **F-10x (frontend):**
  - renderer memory;
  - cold-open speed, since the window is now recreated;
  - the widget page bundle;
  - the 0.24.0 split display.
- **Real-machine check:** S1–S3 are measured with the built app on a real machine, because the webview numbers need
  real windows.

## Result on the real machine (installed aecb125, 2026-12-08)
The figures are private working set and CPU as % of one core, from 10 s samples. Windows were opened and closed by hand.

| Scenario | Baseline | aecb125 | Target |
|---|---|---|---|
| S1 tray only (no window) | 361 MB, ~7 % | **26 MB (backend only, 0 WebView2 processes), ~0.05 % (mostly 0.00)** | ≤ 30 MB, ≤ 0.5 % ✅ |
| S2 widget only | ≈ 361 MB | 156 MB (backend 47, UI 110) | ≤ 120 MB ❌ |
| S3 dashboard + widget, steady | 361 MB, ~7 % | ~200 MB (backend ~41, UI ~160), backend mostly 0–0.5 % with short bursts on new usage | tree ≤ 200 MB ✅, ≤ 1 % ✅ |
| S3 dashboard renderer, just reopened | 117 MB | 86 MB | ≤ 70 MB ❌ |
| Reopening from tray | — | fast by eye | ≤ 600 ms (not timed) |

S1 is 14x less memory, and its CPU is near zero. With a window open, the WebView2 fixed cost is about 84 MB: browser 30, gpu 42,
utility and crashpad 12. That sets S2 and S3. The next step is to measure B66's `TOKENCUP_WEBVIEW_ARGS` candidates
(`--renderer-process-limit=1`, `--disable-background-networking`) and the backend's memory while a window is visible
(~41–47 MB, against 26 MB hidden).
