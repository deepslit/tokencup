/// <reference types="node" />
import assert from "node:assert/strict";
import { after, test } from "node:test";
import { calendarRange, DAY, HOUR, lastDays, rangeFor, shiftMonth, shortcutDays, startOfHour } from "./range.ts";
import { periodLabel, periodRange, toDateInput } from "../pages/recap/period.ts";

test("calendar keyboard month changes clamp short months and leap days", () => {
  for (const [date, offset, expected] of [
    ["2026-03-31", -1, "2026-02-28"],
    ["2024-01-31", 1, "2024-02-29"],
    ["2026-12-31", 1, "2027-01-31"],
  ] as const) {
    assert.equal(toDateInput(shiftMonth(Date.parse(date + "T12:00:00"), offset)), expected);
  }
});

const savedTz = process.env.TZ;
after(() => {
  if (savedTz == null) delete process.env.TZ;
  else process.env.TZ = savedTz;
});

test("today, custom and rolling 24h retain different semantics on DST dates", () => {
  process.env.TZ = "America/New_York";
  for (const [date, hours] of [["2026-03-08", 23], ["2026-11-01", 25]] as const) {
    const now = Date.parse(date + "T16:05:12");
    const day = rangeFor("today", now);
    assert.equal(day.toMs - day.fromMs, hours * HOUR);
    assert.equal(new Date(day.toMs).getHours(), 0);
    assert.deepEqual(calendarRange(now, now), day);
    assert.deepEqual(periodRange("day", 0, now), day);
    const rolling = rangeFor("24h", now);
    assert.equal(rolling.toMs - rolling.fromMs, DAY);
    assert.equal(new Date(rolling.toMs).getHours(), 17);
    for (const span of [7, 14, 30, 90]) {
      const r = lastDays(span, now);
      assert.equal(new Date(r.fromMs).getHours(), 0);
      assert.equal(r.toMs - r.fromMs, (span - 1) * DAY + hours * HOUR);
    }
    const week = periodRange("week", 0, now);
    assert.equal(new Date(week.fromMs).getDay(), 1);
    assert.equal(new Date(week.toMs).getHours(), 0);
    assert.equal(week.toMs - week.fromMs, 6 * DAY + hours * HOUR);
  }
});

test("calendar labels, inputs and export names use the same inclusive local dates", () => {
  process.env.TZ = "Asia/Shanghai";
  const now = Date.parse("2026-12-12T17:40:01");
  const r = rangeFor("custom", now);
  assert.equal(toDateInput(r.fromMs), "2026-11-29");
  assert.equal(toDateInput(r.toMs - 1), "2026-12-12");
  assert.deepEqual(calendarRange(now, r.fromMs), r);
  assert.equal(toDateInput(periodRange("month", 0, now).fromMs), "2026-12-01");
  assert.deepEqual(calendarRange(...shortcutDays("lastMonth", now, 1)), periodRange("month", 1, now));
  const yearEnd = Date.parse("2025-12-31T10:00:00");
  assert.match(periodLabel("week", periodRange("week", 0, yearEnd), "en"), /Week 1, 2026/);
});

test("local hour covers non-integer offsets and both occurrences of a repeated hour", () => {
  process.env.TZ = "Asia/Kathmandu";
  assert.equal(startOfHour(Date.parse("2026-11-01T00:14:22")), Date.parse("2026-11-01T00:00:00"));
  process.env.TZ = "America/New_York";
  for (const z of ["-04:00", "-05:00"]) {
    assert.equal(startOfHour(Date.parse("2026-11-01T01:56:00" + z)), Date.parse("2026-11-01T01:00:00" + z));
  }
});

import { reportDate, reportFormatter, setReportZone } from "./reportTime.ts";

test("reporting zone changes calendar dates without changing instants or the host", () => {
  process.env.TZ = "America/Los_Angeles";
  const t = Date.parse("2026-12-31T16:00:00Z");
  const system = rangeFor("today", t);
  try {
    setReportZone("Asia/Shanghai");
    assert.equal(toDateInput(t - 1), "2026-12-31");
    assert.equal(toDateInput(t), "2027-01-01");
    assert.equal(reportDate(t).getTime(), t);
    assert.equal(reportFormatter("en-US", { year: "numeric" }).format(t), "2027");
    assert.equal(reportDate(t).getHours(), 0);
    assert.equal(rangeFor("today", t).fromMs, t);
    assert.equal(periodRange("month", 0, t).fromMs, t);
    assert.equal(periodRange("year", 0, t).fromMs, t);
    assert.equal(new Date(t).getFullYear(), 2026);
    setReportZone("America/Los_Angeles");
    for (const [day, hours] of [["2026-03-08", 23], ["2026-11-01", 25]] as const) {
      const now = Date.parse(day + "T18:00:00Z");
      const r = rangeFor("today", now);
      assert.equal(r.toMs - r.fromMs, hours * HOUR);
      const rolling = rangeFor("24h", now);
      assert.equal(rolling.toMs - rolling.fromMs, DAY);
    }
    setReportZone("Asia/Kathmandu");
    assert.equal(startOfHour(t), t - 45 * 60_000);
  } finally {
    setReportZone(null);
  }
  assert.deepEqual(rangeFor("today", t), system);
});
