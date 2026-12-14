# Frontend performance: budget, measurement, 10× goal

Status: approved (2026-12-07). The goal is a frontend 10× faster than the baseline below.
Owner: frontend. Backend latency: B53 (read path < 20 ms per command).

## The goal, measured
"10× faster" is judged on the same recorded data, before and after, with these metrics:

| Metric | Definition | Target |
|---|---|---|
| **Route switch** | sidebar click → the new page's main content painted (`performance.mark` "route:start" → "route:ready", the first frame where the page's primary query data is rendered) | p95 ≤ 1/10 of the baseline, and ≤ 100 ms cold, ≤ 16 ms (one frame) when the data is cached |
| **Interaction** | click/keypress → next paint (INP-style) on filters, range pickers, tabs, hide/unhide | p95 ≤ 50 ms |
| **Long tasks** | main-thread tasks > 50 ms during a full route tour | 0 |
| **Idle main window** | CPU while visible and nothing changes | ≈ 0: no rAF loops, no CSS animations running, no re-renders without changed data |
| **Widget** | re-renders per second | ≤ 1, and only when a shown value changed; no size change (stable box) |
| **Memory** | JS heap after a full route tour, ×3 tours | flat (no growth across tours) |

The baseline goes into this doc before optimising (table below), the result after.

## How to measure (no GUI, real data)
1. **Replay data.** B53 writes `.dev/perf/replay.json`: for every read command the pages issue, the real response
   from a read-only backup of a real Tokencup DB plus its measured backend duration. The file holds real usage data:
   local only, `.dev/` is gitignored, never commit or upload it.
2. **Replay source.** A dev-only `DataSource` (`?source=replay`) serves those responses after the recorded duration,
   so IPC cost is realistic and the render work uses real sizes (hundreds of projects and thousands of sessions).
   Start the dev or preview server with `CCP_PERF_REPLAY=1` to enable the default file, or set `CCP_REPLAY_FILE`
   to an explicit path. Open the page at `localhost` or `127.0.0.1` on the same machine. The endpoint is disabled
   by default and accepts only local, same-origin perf-client requests. Synthetic mock tours need neither variable.
3. **Tour script.** It clicks through every sidebar route 3×, toggles common filters, records the metrics above with
   `performance.mark/measure`, a `PerformanceObserver` for long tasks, and `performance.memory`, and prints a table.
   Run in the built-in browser (Chromium, the same engine as WebView2) against `vite preview` (production build), not
   the dev server.

## Likely wins (prove each with the tour)
- **Routes:**
  - preload every route chunk at idle after first paint;
  - prefetch a route's queries on sidebar hover/focus;
  - never leave an empty frame: keep the previous data, use skeletons, and an error boundary that retries.
- **Queries:**
  - no waterfalls (parallel queries per page);
  - sensible `staleTime` so revisiting a page renders from cache in one frame;
  - `select` to subscribe components to the slice they show.
- **Renders:**
  - the 1 s live poll must re-render only what shows live values, never the page tree;
  - memoise heavy children;
  - stable props;
  - no context value that changes every second at the root.
- **Lists:** virtualise projects, sessions and model rows beyond ~50 items.
- **Charts and sparklines:**
  - memoise paths per data identity;
  - no per-row `d3` recompute on parent re-render;
  - canvas or a single SVG path for dense charts.
- **Paint:**
  - the large blurred background blobs are expensive in WebView2: use a static pre-rendered gradient or image, with no
    `filter: blur()` on big layers;
  - `backdrop-filter` only on small surfaces;
  - animate only `transform` / `opacity`;
  - no infinite animations while nothing changes;
  - stop all animations when the window is hidden.
- **Motion:** no layout animations on long lists. Entry animations ≤ 200 ms, never blocking content.
- **Build:**
  - `build.emptyOutDir` so stale chunks stop piling up: `dist/` held 1650 files / 33 MB from old builds, all embedded
    in the exe;
  - check what is in the 210 KB entry chunk and split rarely used parts.

## Baseline / result
Production build (`VITE_PERF=1 vite build`, `vite preview`) in the built-in browser, `ccpTour()`: 3 rounds over the 9
sidebar routes with a 100 ms hover before each click, range clicks on Overview / Projects / 模型榜, then 5 s idle on
Overview. Route times run from click to the task after the page's data commit (`route:ready`). The pane was in the
background (frames throttled to ~8 fps), so the times exclude paint and carry frame-timing noise.

**Replay data** (`?source=replay`, `.dev/perf/replay.json` from main 8d0e434, durations before B55). "Before" is
73f6652, the code before the optimisations, with the same perf tooling; it warms up and clears the query cache, so
round 1 is cold. "After" is 1be879e, run after the idle pre-render finished (`ccpTour({ warmup: false })`), which is
what a user gets after app start.

| Metric | Before (2 runs) | After (2 runs) | Target |
|---|---|---|---|
| Route p95, all switches | 91.7 / 158.6 ms | 29.2 / 40.3 ms | ≤ 1/10 of the baseline |
| Route p50, first / later visit | 30.9–39.1 / 24.2–29.0 ms | 20.1–22.2 / 16.5–18.5 ms | |
| Settings first / later visit | 91.7–146 / 82.8–158.6 ms | 7.7–7.9 / 7.4–7.9 ms | |
| Interaction p95 (range picker) | 60.8 / 91.9 ms | 46.6 / 46.4 ms | ≤ 50 ms |
| Long tasks in a tour | 3 (218 ms) / 0 | 2 (105 ms) / 1 (52 ms) | 0 |
| Idle on Overview: DOM mutations / running animations | 0 / 24–40 | 9–23 / 0 | ≈ 0 |
| JS heap per round | 34–58 MB | 35–68 MB | flat |

Replay matching over a tour: 10–12 exact, 28–41 nearest (same command, closest range), 0 fallback to the mock.

**Large mock** (`?source=mock-large`: 500 projects, ~5,000 sessions, 20 ms per read). Before: route p95 155.7 /
190.9 ms; Settings ~160 ms (≈9,000 nodes). After: route p95 38–43 ms.

**Where the switch time went, and what remains.**
- React's commit of the new page now lands 3–6 ms after the click, with < 3 ms of render (React Profiler, profiling build).
- The rest of the 8–40 ms is the browser's style, layout and paint of the page that appears, plus frame alignment in
  the throttled pane.
- The pages with charts (Overview, Projects, Sessions, 模型榜, Quotas) take longest.
- A visible window (the real app in WebView2) is needed to measure click → paint.

Changes, each measured with the tour:
- Sidebar pages kept mounted in `<Activity>` and pre-rendered at idle. Alone this made switches slower, because
  every page re-rendered on each navigation; fixed by memoising the kept pages.
- The pages just left and the hovered page stay connected for 15 s. Showing or hiding an `<Activity>` walks the
  whole page tree. Keeping all nine connected was slower (p95 46 ms), because every connected page re-renders on
  live updates.
- A page keeps its location object while its URL is unchanged.
- No forced layout during a switch: scroll position comes from a passive listener, and the active sidebar pill
  slides with CSS instead of motion `layoutId`.
- The Settings projects list renders 40 rows and adds more as it scrolls.
- Pages shown again do not replay their entrance animations.

**Second pass** (perf/frontend-paint). Same replay file and pane.
- **Build.** Vite's `emptyOutDir` deletes nothing here: on Windows with Node 24.2.0, `fs.rmSync` returns without error
  but does nothing on a path with non-ASCII characters (such as a repo folder with a Chinese name). A plugin in
  `vite.config.ts` empties the outDir with `unlink` / `rmdir`. `dist/assets` went from 171 files to 106, and stays at
  106 after a second build.
- **Paint.**
  - The background blobs are already radial gradients (no `filter: blur()`).
  - Dialog scrims have `backdrop-filter: none`.
  - Charts draw one memoised path per series.
  - Cards get `content-visibility: auto`. Forced style + layout when a page appears, median, summed over the
    9 routes: 70.3 → 10.3 ms. Settings: 22.7 → 1.0 ms.
  - `html[data-paused] *` restyled every element, all kept pages included, on each window show or hide. Listing
    the animated classes instead: 6–10 → 0.1–0.3 ms per toggle.
- **Interaction.** Now measured as click → the page on screen updated: React's commit plus a forced style + layout.
  The older measure ran to the next task, which also counted later transition work. Both builds below use the new
  tour and the replay file regenerated after B55; two runs each.

  | Metric | Before (ebb4b54) | After (70f7919) | Target |
  |---|---|---|---|
  | Interaction p95 | 82.3 / 85.1 ms | 21.9 / 25.0 ms | ≤ 50 ms |
  | (old measure, to the next task) | 91.1 / 89.5 ms | 30.6 / 34.5 ms | |
  | Long tasks in a tour | 6 (410 ms) / 6 (432 ms) | 0 / 0 | 0 |
  | Route p95, all switches | 36.4 / 36.8 ms | 28.7 / 32.1 ms | |

  - The range and device stores render the page on screen at once and the pages kept awake off screen in a
    transition (`hooks/pageStore.ts`).
  - The Projects list renders 30 rows and adds more as it scrolls. The 30-day click on Projects (over 100 rows) went
    from 114 to 20–31 ms.
- **Real WebView2.** A `VITE_PERF=1` build (or dev) runs the tour in the visible main window on Ctrl+Alt+Shift+P,
  timed to painted frames (`paint: true`), and shows the table with a copy button (`perf/overlay.ts`). It is not in a
  normal build: a case-sensitive grep of `dist/assets` finds none of its strings. Paint numbers from the background
  pane are meaningless (frames throttled to 1–8 fps); these come from that run.

**What the user gets: frontend and backend together.** "Before" is 73f6652 on the replay file captured before B55
(the table above). "After" is 70f7919 on the replay file regenerated after B55 (main 8221d44: the slowest read is
`get_subscription_history` at ~50 ms, `get_recap` ~31 ms). It runs with `ccpTour({ warmup: false })` after the idle
pre-render. Two runs each, same background pane: the times run to the end of the main-thread work, not to paint.

| Metric | Before (73f6652, old durations) | After (70f7919, B55 durations) | Factor | Target |
|---|---|---|---|---|
| Route p95, all switches | 91.7 / 158.6 ms | 28.7 / 32.1 ms | 3.2–4.9× | ≤ 1/10 of the baseline |
| Route p50, first / later visit | 30.9–39.1 / 24.2–29.0 ms | 17.8–19.5 / 16.6–26.0 ms | ~1.5× | |
| Settings first / later visit | 91.7–146 / 82.8–158.6 ms | 9.3–9.4 / 8.9–9.0 ms | ~10–17× | |
| Interaction p95 (old measure, to the next task) | 60.8 / 91.9 ms | 30.6 / 34.5 ms | 2–2.7× | ≤ 50 ms |
| Interaction p95 (page on screen updated) | – | 21.9 / 25.0 ms | | ≤ 50 ms |
| Long tasks in a tour | 3 (218 ms) / 0 | 0 / 0 | | 0 |
| Idle on Overview: DOM mutations / running animations | 0 / 24–40 | 11–17 / 0 | | ≈ 0 |
| JS heap per round | 34–58 MB | 46–56 MB | | flat |

Replay matching: 14 exact, 28–29 nearest, 0 fallback to the mock.

- The interaction, long-task and idle targets are met.
- The route switch is not at 1/10. A switch now takes 9–28 ms (median per route). The pages with charts
  (Projects, Sessions, 模型榜, Recap) take the longest.
- React commits the new page within a few milliseconds of the click. What remains is the browser's style, layout
  and paint of the page that appears, plus frame alignment in the throttled pane. These numbers cannot separate the
  two.
- The paint-timed run in the real window (Ctrl+Alt+Shift+P) is the number that decides what to do next.

### Dashboard redesign: 正式版 (2026-12-07, branch feat/dashboard-redesign)
The redesigned Overview against the previous one, in the same `VITE_PERF` build: `?without=getSeries,getBreakdown,getRequests`
hides the new reads, so the page falls back to the previous layout (perf/source.ts). Large mock (`?source=mock-large`;
the replay file has no get_series / get_breakdown / get_requests yet), 1440 × 1000, background pane. Two tours per
layout in one page load: the first also computes the mock's answers for the range clicks on the main thread (that is
where its long tasks come from), the second runs on the source's warm cache.

| Metric | Previous layout (1st / 2nd tour) | 正式版 (1st / 2nd tour) | Budget |
|---|---|---|---|
| Route p95, all switches | 18.7 / 23.9 ms | 17.1 / 20.0 ms | ≤ previous + 10 % |
| Overview route, cold / warm median | 5.9–10.3 / 7.8–8.0 ms | 5.5–5.7 / 4.7–5.5 ms | |
| Interaction p95 (page on screen updated) | 13.0 / 9.5 ms | 15.4 / 12.5 ms | ≤ 50 ms |
| Long tasks in a tour | 3 (389 ms) / 0 | 1 (181 ms) / 0 | 0 |
| Idle on Overview: DOM mutations / running animations | 31 / 15, 0 | 3 / 7, 0 | ≈ 0 |
| JS heap per round | 76–114 MB | 93–138 MB | flat |

- The long tasks of the first tours are the mock computing a new range, not rendering: both layouts have them, and
  both drop to 0 once the source's cache is warm.
- The Overview switch is faster than before (fewer, simpler cards; one path per chart series).

### Dashboard redesign: Beta (2026-12-07, branch feat/dashboard-redesign)
Beta (the nine light-through cards, lazy chunk) against 正式版, same `VITE_PERF` build and large mock, background pane
at its own size. The variant comes from the mock settings (`dashboardVariant`), one page load per variant, two tours
each as above. Beta reads two more grouped series (by model, by harness), two breakdowns (range and previous range) and
a 7-day hourly series for the heatmap.

| Metric | 正式版 (1st / 2nd tour) | Beta (1st / 2nd tour) | Budget |
|---|---|---|---|
| Route p95, all switches | 21.8 / 22.9 ms | 17.8 / 23.8 ms | ≤ 正式版 + 10 % (25.2 ms) |
| Overview route, cold / warm median | 5.4 / 6.1, 4.7 / 5.1 ms | 6.7 / 6.3, 5.8 / 4.9 ms | |
| Interaction p95 (page on screen updated) | 19.3 / 13.0 ms | 21.8 / 12.6 ms | ≤ 正式版 + 10 %, ≤ 50 ms |
| Long tasks in a tour | 1 (238 ms) / 0 | 1 (242 ms) / 0 | 0 |
| Idle on Overview: DOM mutations / running animations | 0 / 7, 0 | 1 / 1, 0 | ≈ 0 |
| JS heap per round | 74–99 MB | 74–121 MB | flat |

- Warm tours (2nd) are within budget: route p95 +3.9 %, interaction p95 lower, no long task, no running animation.
- The first-tour long task is again the mock computing a new range (both variants, same size).
- Run-to-run noise on route p95 is about ±4 ms here (the 1st tours rank the other way round).

### 正式版 after feedback (2026-12-07, branch feat/standard-feedback)
正式版 back to the previous Overview's cards (今日花费 with KPIs and hourly chart, 订阅额度, 输出速度, Token 构成,
按 harness), then the tables (harness filter, body capped at ~12 rows with a sticky header). The range picker is a
fixed-width trigger plus a popover (presets and custom dates inside), and the Overview keeps the previous range's
data while the next loads. Same `VITE_PERF` build method, large mock, background pane, two tours in one page load.
The tour now opens the range popover before a preset click (untimed) and ends with `rangeToggle`: 自定义 (last 7
days, 应用) ↔ 今天, three round trips, recording layout shift (scripted clicks are not "recent input", so every shift
counts), long tasks and whether the trigger moved. Baseline: the 正式版 column of the Beta pass above (same day,
same machine).

| Metric | 正式版 before (1st / 2nd tour) | After feedback (1st / 2nd tour) | Budget |
|---|---|---|---|
| Route p95, all switches | 21.8 / 22.9 ms | 28.5 / 19.2 ms | ≤ before |
| Overview route, cold / warm median | 5.4 / 6.1, 4.7 / 5.1 ms | 8.4 / 6.4, 10.8 / 6.0 ms | |
| Interaction p95 (page on screen updated) | 19.3 / 13.0 ms | 20.4 / 12.2 ms | ≤ before, ≤ 50 ms |
| Long tasks in a tour | 1 (238 ms) / 0 | 1 (298 ms) / 0 | 0 |
| 自定义 ↔ 今天: click → updated p95 / CLS / long tasks / trigger moved | — | 11.1 / 0 / 0 / no, 10.6 / 0 / 0 / no | CLS 0, 0 |
| Idle on Overview: DOM mutations / running animations | 0 / 7, 0 | 0 / 0, 0 | ≈ 0 |
| JS heap per round | 74–99 MB | 83–93 MB | flat |

- Warm tour within budget: route p95 −16 %, interaction p95 −6 %, no long task, no idle DOM change.
- The Overview switch costs a few ms more than the ring-strip layout (the previous cards draw more: area chart,
  quota bars), still far under 50 ms.
- The first run of `rangeToggle` measured CLS 0.007: the 今日花费 digits slid sideways when the number changed
  length ($189 → $1,234). RollingNumber now re-keys its glyphs when the length changes, so they mount in place
  (no roll for that one change); CLS 0 since.
- First-tour long task: the mock computing new ranges, as before.


### Replay after B64 (2026-12-08, main 5d8ebb4 + branch perf/replay-match)
First tours on real data with the new reads: `.dev/perf/replay.json` re-recorded by B64 (287 entries: get_series 17,
get_breakdown 16, get_requests 22, ranges of 1 / 7 / 30 / 365 days). `VITE_PERF` build, `?source=replay`, background
pane, two tours in one page load, numbers from the 2nd. The tour clears the query cache, so most reads come once per
range; the counts are calls, not unique args.

How the reads matched the file (`replayStats`, now also per command and with the args shape of every nearest call):

| Run | exact | nearest | mock |
|---|---|---|---|
| main 5d8ebb4 (keys sorted, null = missing) | 29 | 33 | 0 |
| + `{}` = no args (no-arg reads are recorded as `{}`) | 61 | 1 | 0 |
| + 项目设置 on the day-aligned year range | 62 | 0 | 0 |

- The 33: all twelve no-arg reads (get_live ×14, get_resources ×6, get_live_sessions ×3, get_settings …), each
  falling back to "any entry of the command". Answers were the same (one entry each), only the stats were wrong.
- The last nearest: Settings → 项目 asked for a rolling year (`Date.now() − 365 d … + 1 d`), which never repeats.
  It now uses the merge picker's day-aligned `lastYear()`: one projects query instead of two on that page, and
  the calls match the recorded 365-day entries.
- Not in the tour, checked by hand (`ccpReplayReset()` / `ccpReplayStats()` in the console): 请求日志 with all /
  errors only / one harness (get_requests 3 exact), Beta Overview on 今天 / 7 天 / 30 天 (16 exact), the widget's
  Beta tiles (24 h hourly get_series exact). 0 nearest, 0 mock.

| Metric (正式版, replay, 2nd tour) | Result | Budget |
|---|---|---|
| Route p95, all switches / cold p50 / warm p50 | 8.8 / 6.1 / 6.3 ms | ≤ 50 ms |
| Slowest routes, cold / warm median | /projects 8.3 / 8.1, /models 8.4 / 8.4, /quotas 7.6 / 7.8 ms | |
| Interaction p95 (page updated) / its task p95 | 11.6 / 18.6 ms | ≤ 50 ms |
| 自定义 ↔ 今天: p95 / CLS / long tasks / trigger moved | 11.0 ms / 0 / 0 / no | CLS 0 |
| Long tasks in the tour | 0 | 0 |
| Idle on Overview: DOM mutations / running animations / long tasks | 0 / 0 / 0 | ≈ 0 |
| JS heap per round | 51–59 MB | flat |

### F-10x: renderer memory, cold open, widget bundle (2026-12-08, branch perf/f-10x)

Goal from `PERF-10X.md`: idle overview renderer ≤ 70 MB, cold open ≤ 600 ms, widget entry with widget code only.
Baseline is e118d46 (main + the perf marks below), both built with `VITE_PERF=1 vite build`, served by `vite preview`
in the background pane. `?source=mock-fast` is the mock with a fixed 10 ms latency, so the timings show the app and
not the mock's random 60–280 ms. Cold open is the `ccp:first-ready` mark (first page has its data, measured from
navigation start), median of 7 loads in a fresh iframe.

What changed:
- Only the current page and up to two awake pages (just left, or hovered) stay mounted, for 15 s; no idle
  pre-render of all nine pages. A page left longer is unmounted and loses its local UI state (range and device
  filters persist).
- Pages and the first-screen roots are `preloadable`: once the code is in, React renders them without suspending.
  Most of the old cold open was React's 300 ms Suspense reveal throttle (main thread idle 309 of 404 ms in a profile).
- Entry per window: the shared entry holds React, react-query, i18n and the theme; `app/DashboardRoot` (router, motion,
  shell) or `widget/WidgetRoot` loads in parallel with the data source and the active language only.
- Settings render from a localStorage snapshot and are corrected by `get_settings` at once.
- Query `gcTime` 60 s (was 5 min).
- The widget no longer pulls motion or the router (quota helpers moved to `lib/quotaWindows`).
- A window that becomes visible again reads usage and live itself (B67 sends no `usage://updated` while hidden).
- `useTicker` slow mode: once a minute on the minute (was every 30 s).

| Metric | Before (e118d46) | After |
|---|---|---|
| Cold open, `ccp:first-ready`, mock-fast, median of 7 | 373 ms | 90 ms (min 80) |
| Idle overview at 45 s: JS heap used / total | 23.5 / 26.2 MB | 9.7 / 12.5 MB |
| Idle overview: DOM nodes / SVG elements | 9,424 / 633 | 972 / 30 |
| Idle overview: queries cached / their data (JSON) | 38 / 1.23 MB | 15 / 0.17 MB |
| Idle overview: JS files loaded | 105 | 84 |
| First load, entry (static imports) | 433 KB (gz 146) | 320 KB (gz 101) + 34 KB language |
| First load, dashboard on Overview | 725 KB | 661 KB |
| First load, widget | 638 KB | 422 KB (gz 142) + 34 KB language |
| Widget page in the browser preview: JS files / KB / motion or router chunks | 49 / 726 / yes | 44 / 547 / none |
| Route p95, all switches / warm p50 (mock-large, 2nd tour) | 28 / 8.7 ms | 14.5 / 9.5 ms |
| Interaction p95 (mock-large) | 11.9 ms | 6.5 ms |
| Tour: CLS / long tasks / idle DOM mutations | 0 / 0 / 0 | 0 / 0 / 0 |

Replay (real data, earlier run on the baseline): first-ready 561 ms, 9,192 DOM nodes after the warm-up pre-render.

Not measured here: the renderer process's private working set and the WebView2 creation time, which only the real
app shows (the JS heap is a part of the renderer's memory; the rest is Blink, V8 code and GPU shares). The idle
animations count in the tour reads 16 on the new build: one-shot entrance animations that the background pane
never finishes because it doesn't advance the document timeline; none repeat.

#### On the real machine (installed aecb125, 2026-12-08)

Private working set, from `PERF-10X.md` "Result on the real machine" (windows opened and closed by hand):

| Renderer | Before (baseline build) | aecb125 | Target |
|---|---|---|---|
| Dashboard, just reopened | 117 MB | 86 MB | ≤ 70 MB ❌ |
| Widget | — | 21–26 MB | — |
| Dashboard + widget open, all UI processes | — | ~160 MB | — |
| Cold open from the tray | — | fast by eye (not timed) | ≤ 600 ms |

The WebView2 fixed cost with any window open is about 84 MB (browser 30, gpu 42, utility and crashpad 12); the
frontend can't change it.

#### Where the dashboard renderer's memory goes (headless Edge, 2026-12-08)

To see whether a cheap frontend change could take another ~15 MB off the dashboard renderer, the same build ran in
headless Edge (the Blink / V8 that WebView2 ships), 1280×860, fresh profile, `?source=mock-fast`, 40 s after load,
with a `memory-infra` dump over CDP. Steady private working set of the overview renderer: 61–63 MB (3 runs); a blank
page: 16 MB; the widget page: 35 MB. Other pages vary by ±30 MB between runs, so only repeated runs say anything.

| Allocator (effective) | Blank page | Overview |
|---|---|---|
| malloc, allocated / partition overhead (7.7 MB of it per-thread caches) | 8.9 / 0.9 MB | 26 / 14.5 MB |
| Blink GC heap / live objects in it | 1.4 / — MB | 17 / 4.3 MB |
| V8 heap (JS heap used 9.1 MB; query cache data 0.06 MB, 11 queries) | 2.8 MB | 8.6 MB |
| Tile memory (shared memory in software raster; GPU process in WebView2) | — | 13–18 MB |

So what the frontend controls directly is small: the JS heap is ~9 MB, of which the data is 0.06 MB; the DOM is
~1,200–1,600 nodes and its live Blink objects are ~4 MB. Most of the growth over a blank page is allocator slack
(PartitionAlloc thread caches and partitions, Blink GC pages kept after startup) and malloc'd layout / paint /
font data that follows from showing a page at all. No change found here takes ~15 MB off, so F-10x stops here.

V8 flags as WebView2 arguments, same setup, 3 runs each: `--js-flags=--optimize-for-size` 60–62 MB (no change),
`--js-flags=--lite-mode` 58–61 MB (about −3 MB, and it turns off the optimising compilers). Neither is worth it.

`?source=replay` isn't usable for memory: the replay file (~17 MB of JSON) is held in the page, so the JS heap reads
23 MB instead of 9.

### Usage refetches by cost (2026-12-12, branch perf/usage-refetch)

`usage://updated` used to refetch every active usage read at most every 2.5 s. `lib/usageRefresh.ts` now spaces the
repeats by what a read costs. After a quiet spell every read still follows at once, and the last event of a burst is
always followed by one refetch.

| Reads | At most every |
|---|---|
| Totals, breakdowns, series, projects, models, sync status | 2.5 s (as before) |
| Row lists under 200 rows (sessions, request log) | 5 s |
| Lists of 200 rows and more (24 h timeline, a project's sessions), ranges that are over, a list filtered to a harness the events didn't name | 30 s |

`get_sessions` calls with the Sessions page open for 10 minutes: builds of main a77815c and this branch side by side in
headless Edge, visible throughout, synthetic rows answered after 30 ms, events naming Codex only.

| Events | 60-row list, before → after | 500-row timeline, before → after | Total |
|---|---|---|---|
| One a second | 240 → 120 | 241 → 21 | 481 → 141 (−71 %) |
| One a second, list filtered to Claude | 240 → 20 | 241 → 21 | 481 → 41 (−91 %) |
| One every 10 s | 60 → 60 | 61 → 21 | 121 → 81 (−33 %) |

These are call counts, not CPU time. The payload names harnesses but not a time range, so a range is judged only by
whether it has ended. A filtered list drops to 30 s rather than never, because a re-resolved project can ride on another
harness's event.
