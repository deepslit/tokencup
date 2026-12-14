import { queryClient } from "@/data/queries";
import { routeSamples, type RouteSample } from "./marks";
import { replayStats, resetReplayStats, takeGenerationCosts } from "./source";

/**
 * The route tour of docs/design/FRONTEND-PERF.md. In a `VITE_PERF` build (or dev), run `await ccpTour()` in the
 * console of the main window (`?source=mock-large` or `?source=replay`):
 * 1. a warm-up round fills the perf source's cache (not measured), then the query cache is cleared;
 * 2. `rounds` rounds over every sidebar route: round 1 is cold (data over the source's latency), later rounds warm;
 *    on Overview / Projects / 模型榜 it also clicks the range picker (interactions);
 * 3. 5 s idle on Overview: DOM mutations, running animations and long tasks;
 * and prints the table. Long tasks come from a PerformanceObserver over the whole run.
 * `paint: true` (a visible window, e.g. the real app through perf/overlay.ts) also times every switch and range
 * click to the next painted frame (rAF, then the task after it); a background window throttles frames, so the
 * default times them to the end of the main-thread work instead.
 */

const ROUTES = ["/", "/projects", "/sessions", "/models", "/quotas", "/harness", "/payback", "/recap", "/settings"];
const READY_TIMEOUT = 8000;

/** The task after the click's work (rAF is throttled in a background window, see marks.ts). */
const frame = () => new Promise<void>((r) => setTimeout(r, 0));
const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));
const pct = (xs: number[], p: number) => {
  if (!xs.length) return NaN;
  const s = [...xs].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.ceil((p / 100) * s.length) - 1)];
};
const r1 = (x: number) => Math.round(x * 10) / 10;
/** The frame after the current work has been painted: rAF runs before its style / layout / paint, the message task
 *  after it. Only meaningful in a visible window. */
const painted = () =>
  new Promise<void>((r) =>
    requestAnimationFrame(() => {
      const c = new MessageChannel();
      c.port1.onmessage = () => r();
      c.port2.postMessage(0);
    }),
  );
let paint = false;
const paintSamples: { path: string; ms: number }[] = [];

function navLink(path: string): HTMLAnchorElement | null {
  const links = [...document.querySelectorAll<HTMLAnchorElement>("nav a")];
  return links.find((a) => (a.getAttribute("href") ?? "").split("?")[0] === path) ?? null;
}

/** Pointer over a link before the click, as a mouse does (the sidebar wakes the page on hover): 100 ms, at the
 *  short end of a real hover-to-click (~200–400 ms). `hover: false` clicks straight away (keyboard, scripts). */
const HOVER_MS = 100;
let hover = true;

async function visit(path: string): Promise<RouteSample | null> {
  // The history is capped at 500. Its length stops changing in long-running windows.
  const before = routeSamples.at(-1);
  const a = navLink(path);
  if (!a) throw new Error(`no sidebar link for ${path}`);
  if (hover) {
    a.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }));
    await sleep(HOVER_MS);
  }
  const t0 = performance.now();
  a.click();
  while (performance.now() - t0 < READY_TIMEOUT) {
    // paint: the first frame painted after the page is ready (the switch as the user sees it)
    await (paint ? painted() : sleep(4));
    const sample = routeSamples.at(-1);
    if (sample && sample !== before && sample.path === path) {
      if (paint) paintSamples.push({ path, ms: performance.now() - t0 });
      return sample;
    }
  }
  return null;
}

/**
 * Click → the page on screen updated, for the buttons whose text matches, in the main area:
 * - `paint`: to the next painted frame (INP-style);
 * - otherwise to the end of the visible page's own work: React's commit (a microtask after the click) plus a forced
 *   style + layout, which the frame would do. Work React does later in a transition (pages kept off screen) is
 *   not on this path: the browser paints between its slices. `task` keeps the older measure, to the next task,
 *   which runs after some of those slices too.
 */
async function interact(labels: RegExp[], task: number[]): Promise<number[]> {
  const out: number[] = [];
  for (const re of labels) {
    // the range presets are buttons in the top bar (RangePicker's segmented control)
    const b = preset(re);
    if (!b) continue;
    const t0 = performance.now();
    b.click();
    if (paint) {
      await painted();
      out.push(performance.now() - t0);
    } else {
      await Promise.resolve();
      void document.body.offsetHeight;
      out.push(performance.now() - t0);
      await frame();
      task.push(performance.now() - t0);
    }
    await sleep(250);
  }
  return out;
}

const RANGES = [/^(7 天|7d)$/, /^(30 天|30d)$/, /^(今天|Today)$/];

// A hidden Activity may come first in DOM order. Exercise only the picker
// that a user can reach in the active route.
const picker = () => [...document.querySelectorAll<HTMLElement>("main .tc-range")].find((e) => e.getClientRects().length);
const preset = (label: RegExp) => [...(picker()?.querySelectorAll("button") ?? [])].find((b) => label.test(b.innerText.trim()));
const rangeTrigger = () => picker()?.querySelector<HTMLButtonElement>("button[aria-haspopup='dialog']");

async function openRangePopover() {
  const t = rangeTrigger();
  if (!t || t.getAttribute("aria-expanded") === "true") return;
  t.click();
  await frame();
  await sleep(60);
}

/** Start of the day `n` days before today (the calendar's `data-day`). */
const dayAgo = (n: number) => {
  const d = new Date();
  d.setHours(0, 0, 0, 0);
  d.setDate(d.getDate() - n);
  return d.getTime();
};

/**
 * 自定义 ↔ 今天 on the Overview, `times` round trips: custom = the last 7 days picked in the calendar (two days,
 * then 应用), then the 今天 preset in the top bar. Returns the click → updated times, the layout shift (CLS sum; scripted clicks are not
 * "recent input", so every shift counts) and the long tasks in that stretch. Nothing in the header may move.
 */
async function rangeToggle(times: number): Promise<{ ms: number[]; cls: number; longTasks: number; triggerMoved: boolean }> {
  const ms: number[] = [];
  let cls = 0;
  let longTasks = 0;
  const po = new PerformanceObserver((l) => {
    for (const e of l.getEntries()) {
      if (e.entryType === "layout-shift") cls += (e as PerformanceEntry & { value: number }).value;
      else longTasks++;
    }
  });
  po.observe({ type: "layout-shift", buffered: false });
  po.observe({ type: "longtask", buffered: false });
  const x0 = rangeTrigger()?.getBoundingClientRect().left;
  let moved = false;
  const click = async (b: HTMLButtonElement | undefined) => {
    if (!b) return;
    const t0 = performance.now();
    b.click();
    await Promise.resolve();
    void document.body.offsetHeight;
    ms.push(performance.now() - t0);
    await sleep(400);
    if (rangeTrigger()?.getBoundingClientRect().left !== x0) moved = true;
  };
  for (let k = 0; k < times; k++) {
    await openRangePopover();
    const dialog = picker()?.querySelector("[role='dialog']");
    for (const n of [6, 0]) {
      dialog?.querySelector<HTMLButtonElement>(`button[data-day="${dayAgo(n)}"]`)?.click();
      await frame();
    }
    await click([...(dialog?.querySelectorAll<HTMLButtonElement>("button") ?? [])].at(-1));
    await click(preset(/^(今天|Today)$/));
  }
  po.disconnect();
  return { ms, cls, longTasks, triggerMoved: moved };
}

export interface TourResult {
  routeColdP50: number;
  routeColdP95: number;
  routeWarmP50: number;
  routeWarmP95: number;
  routeAllP95: number;
  timeouts: number;
  /** Click → page on screen updated (see `interact`); to the painted frame with `paint`. */
  interactionP95: number;
  /** Click → next task (the measure before 2026-12-07); not with `paint`. */
  interactionTaskP95: number;
  /** 自定义 ↔ 今天 on the Overview (rangeToggle): click → updated p95, layout shift, long tasks, header moved. */
  rangeToggleP95: number;
  rangeToggleCls: number;
  rangeToggleLongTasks: number;
  rangeTriggerMoved: boolean;
  /** `paint`: click → first painted frame with the new page, all switches. */
  routePaintP50: number;
  routePaintP95: number;
  routeWarmPaintP95: number;
  /** Synthetic data computed on the UI thread. Its cost is included in the raw route and long task timings. */
  mockGeneration: ReturnType<typeof takeGenerationCosts>;
  warmupLongTasks: number;
  warmupLongTaskMs: number;
  longTasks: number;
  longTaskMs: number;
  idleMutations: number;
  idleAnimations: number;
  idleLongTasks: number;
  heapMb: number[];
  perRoute: Record<string, { cold: number; warm: number; paint?: number }>;
  hover: boolean;
  paint: boolean;
  /** `?source=replay`: how the reads matched the recorded file (all zero with the mock). */
  replay: typeof replayStats;
}

export type TourOptions = { rounds?: number; warmup?: boolean; hover?: boolean; paint?: boolean };

export async function tour(opts: TourOptions = {}): Promise<TourResult> {
  const rounds = opts.rounds ?? 3;
  hover = opts.hover ?? true;
  paint = opts.paint ?? false;
  const longTasks: PerformanceEntry[] = [];
  const obs = new PerformanceObserver((l) => longTasks.push(...l.getEntries()));
  obs.observe({ type: "longtask", buffered: false });

  takeGenerationCosts();
  if (opts.warmup !== false) {
    for (const p of ROUTES) {
      await visit(p);
      await sleep(400);
    }
    await visit("/");
    queryClient.clear();
    await sleep(300);
  }
  const warmupLongTasks = longTasks.length;
  const warmupLongTaskMs = Math.round(longTasks.reduce((sum, task) => sum + task.duration, 0));
  takeGenerationCosts();
  longTasks.length = 0;
  paintSamples.length = 0;
  resetReplayStats();

  const cold: RouteSample[] = [];
  const warm: RouteSample[] = [];
  const inter: number[] = [];
  const interTask: number[] = [];
  const heap: number[] = [];
  let timeouts = 0;
  let coldPaintCount = 0;
  for (let round = 0; round < rounds; round++) {
    for (const p of ROUTES) {
      // "/" first in round 1 is already open: leave it once so the switch is measured
      if (round === 0 && p === "/") await visit("/settings");
      const s = await visit(p);
      if (!s) timeouts++;
      else (round === 0 ? cold : warm).push(s);
      await sleep(200);
      if (p === "/" || p === "/projects" || p === "/models") inter.push(...(await interact(RANGES, interTask)));
    }
    if (round === 0) coldPaintCount = paintSamples.length;
    const mem = (performance as { memory?: { usedJSHeapSize: number } }).memory;
    if (mem) heap.push(r1(mem.usedJSHeapSize / 2 ** 20));
  }
  const mockGeneration = takeGenerationCosts();
  const tourPaint = paintSamples.slice();
  const tourLong = longTasks.length;
  const tourLongMs = longTasks.reduce((a, e) => a + e.duration, 0);

  await visit("/");
  await sleep(400);
  const toggle = await rangeToggle(3);

  // idle: Overview, nothing changes for 5 s
  await visit("/");
  await sleep(1000);
  longTasks.length = 0;
  let mutations = 0;
  const mo = new MutationObserver((l) => (mutations += l.length));
  mo.observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true });
  await sleep(5000);
  mo.disconnect();
  const animations = document.getAnimations().filter((a) => a.playState === "running").length;
  const idleLong = longTasks.length;
  obs.disconnect();

  const perRoute: TourResult["perRoute"] = {};
  for (const p of ROUTES) {
    const c = cold.filter((s) => s.path === p).map((s) => s.ms);
    const w = warm.filter((s) => s.path === p).map((s) => s.ms);
    perRoute[p] = { cold: r1(pct(c, 50)), warm: r1(pct(w, 50)) };
    if (paint) perRoute[p].paint = r1(pct(tourPaint.filter((s) => s.path === p).map((s) => s.ms), 50));
  }
  const result: TourResult = {
    routeColdP50: r1(pct(cold.map((s) => s.ms), 50)),
    routeColdP95: r1(pct(cold.map((s) => s.ms), 95)),
    routeWarmP50: r1(pct(warm.map((s) => s.ms), 50)),
    routeWarmP95: r1(pct(warm.map((s) => s.ms), 95)),
    routeAllP95: r1(pct([...cold, ...warm].map((s) => s.ms), 95)),
    timeouts,
    interactionP95: r1(pct(inter, 95)),
    interactionTaskP95: r1(pct(interTask, 95)),
    rangeToggleP95: r1(pct(toggle.ms, 95)),
    rangeToggleCls: Math.round(toggle.cls * 1000) / 1000,
    rangeToggleLongTasks: toggle.longTasks,
    rangeTriggerMoved: toggle.triggerMoved,
    routePaintP50: r1(pct(tourPaint.map((s) => s.ms), 50)),
    routePaintP95: r1(pct(tourPaint.map((s) => s.ms), 95)),
    routeWarmPaintP95: r1(pct(tourPaint.slice(coldPaintCount).map((s) => s.ms), 95)),
    mockGeneration,
    warmupLongTasks,
    warmupLongTaskMs,
    longTasks: tourLong,
    longTaskMs: Math.round(tourLongMs),
    idleMutations: mutations,
    idleAnimations: animations,
    idleLongTasks: idleLong,
    heapMb: heap,
    perRoute,
    hover,
    paint,
    replay: JSON.parse(JSON.stringify(replayStats)) as typeof replayStats,
  };
  console.table(perRoute);
  console.info("[perf] tour", result);
  (window as { __ccpTourResult?: TourResult }).__ccpTourResult = result;
  return result;
}

/** Widget window (`/widget`): DOM mutations per second over `seconds` (≈ re-renders that changed something). */
export async function widgetProbe(seconds = 10): Promise<number> {
  let n = 0;
  const mo = new MutationObserver((l) => (n += l.length ? 1 : 0));
  mo.observe(document.body, { subtree: true, childList: true, characterData: true, attributes: true });
  await sleep(seconds * 1000);
  mo.disconnect();
  return r1(n / seconds);
}
