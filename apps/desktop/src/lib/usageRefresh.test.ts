import assert from "node:assert/strict";
import { afterEach, beforeEach, mock, test } from "node:test";
import { QueryClient, QueryObserver } from "@tanstack/react-query";
import type { Harness } from "@tokencup/contract";
import { laneOf, runsIn, throttledVisible, usageMeta, usageRefresher, type UsageScope } from "./usageRefresh.ts";

const NOW = Date.UTC(2026, 11, 12, 10);
const HOUR = 3_600_000;
const list: UsageScope = { harness: null, toMs: NOW + HOUR, limit: 60 };
const timeline: UsageScope = { ...list, limit: 500 };

let visibility = "visible";
let shown: (() => void)[] = [];
beforeEach(() => {
  visibility = "visible";
  shown = [];
  (globalThis as { document?: unknown }).document = {
    get visibilityState() {
      return visibility;
    },
    addEventListener: (_: string, f: () => void) => shown.push(f),
    removeEventListener: (_: string, f: () => void) => (shown = shown.filter((x) => x !== f)),
  };
  mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"], now: NOW });
});
afterEach(() => mock.timers.reset());

/** Real query observers on the refresher; `calls` counts the reads after the first load. */
async function mount(reads: Record<string, UsageScope | null>) {
  const qc = new QueryClient();
  const calls: Record<string, number> = {};
  const offs = Object.entries(reads).map(([name, usage]) => {
    calls[name] = -1;
    const o = new QueryObserver(qc, { queryKey: ["usage", name], meta: usage ? usageMeta(usage) : undefined, staleTime: Infinity, queryFn: () => ++calls[name]! });
    return o.subscribe(() => {});
  });
  const refresher = usageRefresher(qc);
  const run = async (ms: number, event?: { every: number; harnesses: Harness[] }) => {
    for (let t = 0; t < ms; t += 500) {
      if (event && t % event.every === 0) refresher.fire({ harnesses: event.harnesses });
      mock.timers.tick(500);
      // let the query functions and their notifications settle
      for (let i = 0; i < 10; i++) await Promise.resolve();
    }
  };
  await run(500);
  return { calls, refresher, run, end: () => (refresher.dispose(), offs.forEach((f) => f()), qc.clear()) };
}

test("a read's lane follows its size and range", () => {
  assert.equal(laneOf({}, NOW), "light");
  assert.equal(laneOf({ toMs: NOW + 1 }, NOW), "light");
  assert.equal(laneOf(list, NOW), "list");
  assert.equal(laneOf(timeline, NOW), "slow");
  assert.equal(laneOf({ toMs: null, limit: 200 }, NOW), "slow");
  assert.equal(laneOf({ toMs: NOW }, NOW), "slow");
});

test("a harness the events didn't name goes to the slow lane, never away", () => {
  const claude: UsageScope = { ...list, harness: "claude" };
  assert.ok(runsIn("list", claude, new Set<Harness>(["claude", "codex"]), NOW));
  assert.ok(runsIn("list", claude, null, NOW));
  assert.ok(!runsIn("list", claude, new Set<Harness>(["codex"]), NOW));
  assert.ok(runsIn("slow", claude, new Set<Harness>(["codex"]), NOW));
});

test("10 minutes of one event a second", async () => {
  const m = await mount({ light: null, list, timeline, claude: { ...list, harness: "claude" } });
  await m.run(600_000, { every: 1_000, harnesses: ["codex"] });
  assert.deepEqual(m.calls, { light: 240, list: 120, timeline: 20, claude: 20 });
  m.end();
});

test("after a quiet spell every read follows at once, and a burst's last event is never lost", async () => {
  const m = await mount({ light: null, list, timeline });
  await m.run(500, { every: 500, harnesses: ["codex"] });
  assert.deepEqual(m.calls, { light: 1, list: 1, timeline: 1 });
  await m.run(1_000, { every: 500, harnesses: ["codex"] });
  await m.run(60_000);
  assert.deepEqual(m.calls, { light: 2, list: 2, timeline: 2 });
  m.end();
});

test("a hidden window reads nothing and catches up once when shown", async () => {
  const m = await mount({ light: null, list, timeline });
  visibility = "hidden";
  await m.run(60_000, { every: 1_000, harnesses: ["codex"] });
  assert.deepEqual(m.calls, { light: 0, list: 0, timeline: 0 });
  visibility = "visible";
  shown.forEach((f) => f());
  await m.run(60_000);
  assert.deepEqual(m.calls, { light: 1, list: 1, timeline: 1 });
  m.end();
});

test("hidden events, resume and a backend catch-up become a single read", () => {
  let calls = 0;
  const queued = throttledVisible(() => calls++, 1_000);
  queued.fire();
  mock.timers.tick(50);
  assert.equal(calls, 1);
  queued.fire();
  visibility = "hidden";
  shown.forEach((f) => f());
  for (let i = 0; i < 50; i++) {
    queued.fire();
    mock.timers.tick(1_000);
  }
  assert.equal(calls, 1);
  visibility = "visible";
  shown.forEach((f) => f());
  queued.fire();
  mock.timers.tick(2_000);
  assert.equal(calls, 2);
  queued.fire();
  queued.dispose();
  queued.fire();
  mock.timers.tick(2_000);
  assert.equal(calls, 2);
  assert.equal(shown.length, 0);
});
