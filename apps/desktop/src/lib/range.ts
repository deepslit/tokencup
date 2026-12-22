import { reportDate } from "./reportTime.ts";
import type { TimeRange } from "@tokencup/contract";

/** "today" is the calendar day; "24h" the last 24 hours, rolling (hour by hour, below). */
export type RangeKey = "today" | "24h" | "7d" | "30d" | "custom";

/** The presets the top bar shows as buttons, in order. */
export const RANGE_KEYS = ["today", "24h", "7d", "30d"] as const satisfies readonly RangeKey[];

export const HOUR = 3600_000;
export const DAY = 86_400_000;

export function startOfDay(ms: number): number {
  const d = reportDate(ms);
  d.setHours(0, 0, 0, 0);
  return d.getTime();
}

/** Local midnight n calendar days away. A calendar day can have 23 or 25 hours. */
export function dayStart(ms: number, n: number): number {
  const d = reportDate(ms);
  d.setDate(d.getDate() + n);
  return d.setHours(0, 0, 0, 0);
}

/** Inclusive local dates to the half-open range used by every read command. */
export function calendarRange(a: number, b: number): TimeRange {
  return { fromMs: startOfDay(Math.min(a, b)), toMs: dayStart(Math.max(a, b), 1) };
}

/** Keyboard month navigation clamps to the shortest valid day of the target month. */
export function shiftMonth(ms: number, offset: number): number {
  const d = reportDate(ms);
  const last = reportDate(d.getFullYear(), d.getMonth() + offset + 1, 0).getDate();
  return reportDate(d.getFullYear(), d.getMonth() + offset, Math.min(last, d.getDate())).getTime();
}

export function lastDays(count: number, now = Date.now()): TimeRange {
  return { fromMs: dayStart(now, 1 - count), toMs: dayStart(now, 1) };
}

export function startOfHour(ms: number): number {
  // UTC hour boundaries land on :30 or :45 in some zones. Subtracting the local
  // minutes also preserves which occurrence of a repeated hour this is.
  const d = reportDate(ms);
  return ms - d.getMinutes() * 60_000 - d.getSeconds() * 1000 - d.getMilliseconds();
}

/**
 * Ranges end at the start of the next hour so query keys are stable within an hour. "24h" is now − 24 h → now at
 * that grain: the 24 whole hours up to the end of the current one (the current hour still filling).
 */
export function rangeFor(key: RangeKey, now = Date.now(), custom?: TimeRange): TimeRange {
  switch (key) {
    case "today":
      return lastDays(1, now);
    case "24h": {
      const to = startOfHour(now) + HOUR;
      return { fromMs: to - DAY, toMs: to };
    }
    case "7d":
      return lastDays(7, now);
    case "30d":
      return lastDays(30, now);
    case "custom":
      return custom ?? lastDays(14, now);
  }
}

export function previousRange(r: TimeRange): TimeRange {
  const len = r.toMs - r.fromMs;
  return { fromMs: r.fromMs - len, toMs: r.fromMs };
}

export const isHourly = (r: TimeRange) => r.toMs - r.fromMs <= 2 * DAY;

/** The bucket `get_series` `auto` picks for a range: hour ≤ 2 days, day ≤ 90 days, else week. */
export const autoBucket = (r: TimeRange): "hour" | "day" | "week" => (isHourly(r) ? "hour" : r.toMs - r.fromMs <= 90 * DAY ? "day" : "week");

/** The calendar's shortcuts: each is a whole-day range ending no later than today. */
export const RANGE_SHORTCUTS = ["thisWeek", "lastWeek", "thisMonth", "lastMonth", "90d", "thisYear"] as const;
export type RangeShortcut = (typeof RANGE_SHORTCUTS)[number];

/** Monday- or Sunday-first week start of the day holding `ms`. */
export function startOfWeek(ms: number, weekStart: 0 | 1): number {
  const d = reportDate(startOfDay(ms));
  const back = (d.getDay() - weekStart + 7) % 7;
  d.setDate(d.getDate() - back);
  return d.getTime();
}

/** Inclusive first and last day (each a start of day) of a shortcut, as of `now`. */
export function shortcutDays(k: RangeShortcut, now: number, weekStart: 0 | 1): [number, number] {
  const today = startOfDay(now);
  const d = reportDate(today);
  switch (k) {
    case "thisWeek":
      return [startOfWeek(today, weekStart), today];
    case "lastWeek": {
      const start = startOfWeek(today, weekStart);
      const from = reportDate(start);
      from.setDate(from.getDate() - 7);
      const to = reportDate(start);
      to.setDate(to.getDate() - 1);
      return [from.getTime(), to.getTime()];
    }
    case "thisMonth":
      return [reportDate(d.getFullYear(), d.getMonth(), 1).getTime(), today];
    case "lastMonth":
      return [reportDate(d.getFullYear(), d.getMonth() - 1, 1).getTime(), reportDate(d.getFullYear(), d.getMonth(), 0).getTime()];
    case "90d": {
      const from = reportDate(today);
      from.setDate(from.getDate() - 89);
      return [from.getTime(), today];
    }
    case "thisYear":
      return [reportDate(d.getFullYear(), 0, 1).getTime(), today];
  }
}
