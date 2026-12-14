/// <reference types="node" />
import assert from "node:assert/strict";
import { test } from "node:test";
import type { UsagePoint, UsageSeries } from "@tokencup/contract";
import { changePct, hourlyCoverage, nowIndex, previousSoFar, withinRange } from "./periodComparison.ts";
import { HOUR } from "./range.ts";

const point = (startMs: number, costUsd = 0) => ({ startMs, costUsd }) as UsagePoint;
const series = {
  bucket: "hour",
  points: [point(0), point(HOUR), point(2 * HOUR)],
  previousPoints: [point(-3 * HOUR, 4), point(-2 * HOUR, 8), point(-HOUR, 100)],
} as UsageSeries;
const cost = (p: UsagePoint) => p.costUsd;

test("hourly charts distinguish missing timestamps from an empty day", () => {
  const data = { range: { fromMs: 0, toMs: 48 * HOUR }, requests: 3, series: [{ requests: 1 }, { requests: 2 }] };
  assert.equal(hourlyCoverage(data), "complete");
  assert.equal(hourlyCoverage({ ...data, requests: 4 }), "partial");
  assert.equal(hourlyCoverage({ ...data, series: [{ requests: 0 }] }), "missing");
  assert.equal(hourlyCoverage({ ...data, series: [], requests: 0 }), "complete");
  assert.equal(hourlyCoverage({ ...data, series: [], range: { fromMs: 0, toMs: 49 * HOUR } }), "complete");
});

test("an unfinished period includes only elapsed buckets and a proportional estimate", () => {
  assert.equal(previousSoFar(series, 0, cost), 0);
  assert.equal(previousSoFar(series, HOUR, cost), 4);
  const elapsed = previousSoFar(series, HOUR * 1.5, cost);
  assert.equal(elapsed, 8);
  assert.equal(changePct(12, elapsed), 50);
  assert.equal(changePct(12, 0), null);
  assert.equal(previousSoFar(series, HOUR * 3, cost), null);
  assert.equal(previousSoFar({ ...series, previousPoints: [] }, HOUR, cost), null);
});

test("short last bucket and a completed selection stop at the exclusive end", () => {
  const end = HOUR * 2.5;
  assert.equal(previousSoFar(series, HOUR * 2.25, cost, end), 62);
  assert.equal(previousSoFar(series, end, cost, end), null);
  assert.equal(withinRange(-1, { fromMs: 0, toMs: end }), false);
  assert.equal(withinRange(0, { fromMs: 0, toMs: end }), true);
  assert.equal(withinRange(end, { fromMs: 0, toMs: end }), false);
});

test("the last bucket lasts all 25 hours on a fall-back day", () => {
  const zone = process.env.TZ;
  try {
    process.env.TZ = "America/New_York";
    const from = new Date(2026, 10, 1).getTime();
    const day = { ...series, bucket: "day" as const, points: [point(from)], previousPoints: [point(from - 24 * HOUR, 25)] };
    assert.equal(nowIndex(day.points, "day", from + 24 * HOUR), 0);
    assert.equal(previousSoFar(day, from + 24 * HOUR, cost), 24);
    assert.equal(previousSoFar(day, from + 25 * HOUR, cost), null);
  } finally {
    if (zone === undefined) delete process.env.TZ;
    else process.env.TZ = zone;
  }
});
