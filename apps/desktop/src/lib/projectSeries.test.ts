import { test } from "node:test";
import assert from "node:assert/strict";
import { axisLabel, bucketOf, drawAsBars, nowIndex, tipTitle, trendKey } from "./projectSeries.ts";

const pt = (tsMs: number, costUsd = 0) => ({ tsMs, costUsd, tokens: costUsd ? 1000 : 0, requests: costUsd ? 1 : 0 });
const H = 3_600_000;

test("bucketOf: null and auto mean day", () => {
  assert.equal(bucketOf({}), "day");
  assert.equal(bucketOf({ seriesBucket: null }), "day");
  assert.equal(bucketOf({ seriesBucket: "auto" }), "day");
  assert.equal(bucketOf({ seriesBucket: "hour" }), "hour");
  assert.equal(bucketOf({ seriesBucket: "week" }), "week");
  assert.equal(trendKey("hour"), "projects.trendHour");
  assert.equal(trendKey("day"), "projects.trend");
  assert.equal(trendKey("week"), "projects.trendWeek");
});

test("drawAsBars: fewer than 3 non-empty buckets", () => {
  const t0 = new Date(2026, 11, 8).getTime();
  // the reported case: two partial days, $97 and $18
  assert.equal(drawAsBars([pt(t0, 97), pt(t0 + 24 * H, 18)]), true);
  assert.equal(drawAsBars([pt(t0, 5)]), true);
  assert.equal(drawAsBars([]), true);
  assert.equal(drawAsBars([pt(t0, 1), pt(t0 + H), pt(t0 + 2 * H, 2), pt(t0 + 3 * H)]), true);
  assert.equal(drawAsBars([pt(t0, 1), pt(t0 + H, 3), pt(t0 + 2 * H, 2)]), false);
});

test("nowIndex: the bucket holding now, null after the end", () => {
  const t0 = new Date(2026, 11, 9, 0).getTime();
  const s = Array.from({ length: 24 }, (_, i) => pt(t0 + i * H));
  assert.equal(nowIndex(s, "hour", t0 + 5 * H + 10), 5);
  assert.equal(nowIndex(s, "hour", t0 + 30 * H), null);
  assert.equal(nowIndex(s, "hour", t0 - 1), null);
  assert.equal(nowIndex([pt(t0)], "week", t0 + 6 * 24 * H), 0);
});

test("axisLabel: HH:00 for hours, M/D otherwise, thinned to about 7", () => {
  const t0 = new Date(2026, 11, 9, 5).getTime();
  assert.equal(axisLabel(t0, 0, 24, "hour"), "05:00");
  assert.equal(axisLabel(t0 + H, 1, 24, "hour"), null);
  assert.equal(axisLabel(t0 + 4 * H, 4, 24, "hour"), "09:00");
  const d = new Date(2026, 11, 1).getTime();
  assert.equal(axisLabel(d, 0, 7, "day"), "12/1");
  assert.equal(axisLabel(d, 0, 13, "week"), "12/1");
  const labels = Array.from({ length: 48 }, (_, i) => axisLabel(t0 + i * H, i, 48, "hour")).filter(Boolean);
  assert.ok(labels.length <= 7, String(labels.length));
});

test("tipTitle: hour, day and week headers", () => {
  const weekOf = (d: string) => `${d}那周`;
  assert.equal(tipTitle(new Date(2026, 11, 9, 5).getTime(), "hour", true, weekOf), "12月9日 05:00");
  assert.equal(tipTitle(new Date(2026, 11, 1).getTime(), "week", true, weekOf), "12月1日那周");
  assert.equal(tipTitle(new Date(2026, 11, 1).getTime(), "week", false, (d) => `Week of ${d}`), "Week of Dec 1");
  assert.equal(tipTitle(new Date(2026, 11, 9, 5).getTime(), "hour", false, weekOf), "Dec 9, 05:00");
  assert.match(tipTitle(new Date(2026, 11, 9).getTime(), "day", true, weekOf), /12月9日/);
});
