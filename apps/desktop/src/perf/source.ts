import { COMMANDS } from "@tokencup/contract";
import type { DataSource } from "@tokencup/contract";

/**
 * Perf-run data sources (docs/design/FRONTEND-PERF.md "How to measure"), only in dev and `VITE_PERF` builds:
 * - `?source=mock-large`: the mock with ~500 projects / ~5,000 sessions. Every read is computed once (the tour's
 *   warm-up round, or on first use for new arguments), then answered after 20 ms. A cache miss also includes
 *   real synchronous generator CPU, reported separately in the tour.
 * - `?source=mock-fast`: the normal mock, every read answered after a fixed 10 ms (a local read plus IPC) instead
 *   of its simulated 60–280 ms: cold-open runs then time the frontend, not the simulated network (PERF-10X.md).
 * - `?source=replay`: `.dev/perf/replay.json` (real responses + measured backend durations, B53), served by the
 *   dev / preview server at `/__perf/replay.json`. Commands it doesn't hold fall back to the large mock.
 * Events are silent in both: nothing changes during a tour, so idle measurements see only the UI itself.
 */
export type PerfMode = "mock-large" | "mock-fast" | "replay";

const LATENCY_MS = 20;
let generation = { calls: 0, totalMs: 0, worstMs: 0, slowest: "" };
export function takeGenerationCosts() {
  const previous = generation;
  generation = { calls: 0, totalMs: 0, worstMs: 0, slowest: "" };
  return { ...previous, totalMs: Math.round(previous.totalMs * 10) / 10, worstMs: Math.round(previous.worstMs * 10) / 10 };
}
const DAY_MS = 86_400_000;
const wait = <T,>(v: T, ms: number) => new Promise<T>((res) => setTimeout(() => res(v), ms));
const isRead = (name: string) => name.startsWith("get");
const isEvent = (name: string) => name.startsWith("on");

/** Reads cached per args and answered after `latency`; events silent; everything else passes through. */
function fixedLatency(ds: DataSource, latency: (name: string, args: unknown) => number): DataSource {
  const cache = new Map<string, Promise<unknown>>();
  return new Proxy(ds, {
    get(target, prop) {
      const v = (target as unknown as Record<string, unknown>)[prop as string];
      if (typeof v !== "function") return v;
      const name = String(prop);
      if (isEvent(name)) return async () => () => {};
      if (!isRead(name)) return (v as (a: unknown) => unknown).bind(target);
      return (args: unknown) => {
        const key = name + JSON.stringify(args ?? null);
        let p = cache.get(key);
        if (!p) {
          const start = performance.now();
          p = Promise.resolve((v as (a: unknown) => unknown).call(target, args));
          const elapsed = performance.now() - start;
          generation.calls++;
          generation.totalMs += elapsed;
          if (elapsed > generation.worstMs) {
            generation.worstMs = elapsed;
            generation.slowest = name;
          }
          cache.set(key, p);
          p.catch(() => cache.delete(key));
        }
        return p.then((r) => wait(r, latency(name, args)));
      };
    },
  });
}

/** Replay matching stats for the tour (`exact` args, `nearest` same-command fallback, `mock` command not recorded). */
export const replayStats = {
  exact: 0,
  nearest: 0,
  mock: 0,
  nearestBy: {} as Record<string, number>,
  mockBy: {} as Record<string, number>,
  exactBy: {} as Record<string, number>,
  /** nearest calls that found no recording of the same args shape (fell back to any range of the command) */
  shapeMissBy: {} as Record<string, number>,
  /** the args shape (without range) and range length of each nearest call, per command, with its count */
  nearestShapes: {} as Record<string, Record<string, number>>,
};
export function resetReplayStats() {
  Object.assign(replayStats, { exact: 0, nearest: 0, mock: 0, nearestBy: {}, mockBy: {}, exactBy: {}, shapeMissBy: {}, nearestShapes: {} });
}

interface ReplayEntry {
  command: string;
  args: unknown;
  response: unknown;
  durationMs: number;
}

/** Range length of an args object (ranges move with the clock, so recorded ones never match exactly). */
function rangeLen(a: unknown): number | null {
  const r = (a as { range?: { fromMs: number; toMs: number } | null } | null)?.range;
  return r ? r.toMs - r.fromMs : null;
}
/**
 * Args in a form that compares equal whatever the key order: keys sorted at every level (serde_json writes them
 * sorted, the frontend in source order), and a missing field the same as `null` (the recorder writes the fields
 * the frontend leaves out as `null`), so both are dropped; an object left empty is `null` too (no-arg commands are
 * recorded as `{}`, the frontend sends nothing). Array order is kept.
 */
function canon(v: unknown): unknown {
  if (Array.isArray(v)) return v.map((x) => (x === undefined ? null : canon(x)));
  if (v === null || typeof v !== "object") return v ?? null;
  const out: Record<string, unknown> = {};
  for (const k of Object.keys(v).sort()) {
    const x = (v as Record<string, unknown>)[k];
    const c = x == null ? null : canon(x);
    if (c != null) out[k] = c;
  }
  return Object.keys(out).length ? out : null;
}
const key = (a: unknown) => JSON.stringify(canon(a));
const withoutRange = (a: unknown) => key(a && typeof a === "object" && !Array.isArray(a) ? { ...(a as object), range: undefined } : a);
// recorded entries never change: their two keys are computed once
const entryKeys = new WeakMap<ReplayEntry, { exact: string; shape: string }>();
const keysOf = (e: ReplayEntry) => {
  let k = entryKeys.get(e);
  if (!k) entryKeys.set(e, (k = { exact: key(e.args), shape: withoutRange(e.args) }));
  return k;
};

/** The recorded entry for a call: same args, else same args but the range, the closest range length. */
function pick(list: ReplayEntry[], args: unknown): ReplayEntry {
  const exact = key(args);
  const hit = list.find((e) => keysOf(e).exact === exact);
  if (hit) {
    replayStats.exact++;
    replayStats.exactBy[hit.command] = (replayStats.exactBy[hit.command] ?? 0) + 1;
    return hit;
  }
  replayStats.nearest++;
  replayStats.nearestBy[list[0].command] = (replayStats.nearestBy[list[0].command] ?? 0) + 1;
  const shape = withoutRange(args);
  const len = rangeLen(args);
  const same = list.filter((e) => keysOf(e).shape === shape);
  const cmd = list[0].command;
  const shapes = (replayStats.nearestShapes[cmd] ??= {});
  const asked = `${shape} range=${len == null ? "null" : `${Math.round((len / DAY_MS) * 100) / 100}d`}`;
  shapes[asked] = (shapes[asked] ?? 0) + 1;
  if (!same.length) replayStats.shapeMissBy[cmd] = (replayStats.shapeMissBy[cmd] ?? 0) + 1;
  const pool = same.length ? same : list;
  if (len == null) return pool[0];
  return pool.reduce((b, e) => (Math.abs((rangeLen(e.args) ?? Infinity) - len) < Math.abs((rangeLen(b.args) ?? Infinity) - len) ? e : b));
}

/**
 * `?without=getSeries,getBreakdown`: an older backend without those commands (kept for the tab's session; `?without=`
 * clears it). The redesigned Overview then shows the previous layout, so one build measures both.
 */
const WITHOUT_KEY = "tokencup.perfWithout";
function without(ds: DataSource): DataSource {
  const q = new URLSearchParams(location.search).get("without");
  if (q != null) sessionStorage.setItem(WITHOUT_KEY, q);
  const drop = new Set((sessionStorage.getItem(WITHOUT_KEY) ?? "").split(",").filter(Boolean));
  if (!drop.size) return ds;
  console.info(`[perf] without: ${[...drop].join(", ")}`);
  return new Proxy(ds, { get: (target, prop) => (drop.has(String(prop)) ? undefined : (target as unknown as Record<string | symbol, unknown>)[prop]) });
}

export async function perfSource(mode: PerfMode): Promise<DataSource> {
  return without(await baseSource(mode));
}

async function baseSource(mode: PerfMode): Promise<DataSource> {
  if (mode === "mock-fast") {
    (globalThis as { __CCP_MOCK_LATENCY__?: number }).__CCP_MOCK_LATENCY__ = 10;
    return (await import("@/data/mock")).mockSource;
  }
  (globalThis as { __CCP_MOCK_LARGE__?: boolean }).__CCP_MOCK_LARGE__ = true;
  // fixedLatency supplies the IPC delay for every read. Do not add the
  // interactive demo's random 60–280 ms a second time on the first read.
  (globalThis as { __CCP_MOCK_LATENCY__?: number }).__CCP_MOCK_LATENCY__ = 0;
  const { mockSource } = await import("@/data/mock");
  const mock = fixedLatency(mockSource, () => LATENCY_MS);
  if (mode === "mock-large") return mock;

  const res = await fetch("/__perf/replay.json", { cache: "no-store", headers: { "X-Tokencup-Perf": "replay" } });
  if (!res.ok) throw new Error(`replay: ${res.status} (start the local dev or preview server with CCP_PERF_REPLAY=1 or CCP_REPLAY_FILE set)`);
  const data = (await res.json()) as { entries: ReplayEntry[] };
  const byCommand = new Map<string, ReplayEntry[]>();
  for (const e of data.entries) byCommand.set(e.command, [...(byCommand.get(e.command) ?? []), e]);
  const commands = COMMANDS as Record<string, string>;
  console.info(`[perf] replay: ${data.entries.length} entries, ${byCommand.size} commands`);
  return new Proxy(mock, {
    get(target, prop) {
      const name = String(prop);
      const list = byCommand.get(commands[name] ?? "");
      if (!list || !isRead(name)) {
        const v = (target as unknown as Record<string, unknown>)[name];
        if (!isRead(name) || typeof v !== "function") return v;
        return (args: unknown) => {
          replayStats.mock++;
          replayStats.mockBy[name] = (replayStats.mockBy[name] ?? 0) + 1;
          return (v as (a: unknown) => unknown)(args);
        };
      }
      return (args: unknown) => {
        const e = pick(list, args);
        return wait(e.response, e.durationMs);
      };
    },
  });
}
