import { reportDate } from "./reportTime.ts";
import type { SeriesBucket, SeriesPoint } from "@tokencup/contract";

/**
 * Reading `ProjectSummary.series` (0.25.1): its buckets follow the range (hour ≤ 2 days, day ≤ 90 days, else week).
 * Pure helpers, tested with `node --test`.
 */

export type Bucket = Exclude<SeriesBucket, "auto">;

const HOUR = 3_600_000;
const DAY = 86_400_000;
const LEN: Record<Bucket, number> = { hour: HOUR, day: DAY, week: 7 * DAY };

/** The bucket a project series uses. Null (an older backend) means daily. */
export function bucketOf(p: { seriesBucket?: SeriesBucket | null }): Bucket {
  const b = p.seriesBucket;
  return b === "hour" || b === "week" ? b : "day";
}

/** i18n key of the chart title: 每小时 / 每日 / 每周走势. */
export function trendKey(b: Bucket): "projects.trendHour" | "projects.trend" | "projects.trendWeek" {
  return b === "hour" ? "projects.trendHour" : b === "week" ? "projects.trendWeek" : "projects.trend";
}

const filled = (p: SeriesPoint) => p.costUsd > 0 || p.tokens > 0 || p.requests > 0;

/** Fewer than 3 non-empty buckets draw as bars: two points joined by a line read as a trend that is not there. */
export function drawAsBars(series: readonly SeriesPoint[]): boolean {
  let n = 0;
  for (const p of series) if (filled(p) && ++n >= 3) return false;
  return true;
}

/** Index of the bucket holding `now`; null when the series ends before it (or starts after it). */
export function nowIndex(series: readonly SeriesPoint[], b: Bucket, now: number): number | null {
  for (let i = series.length - 1; i >= 0; i--) {
    if (series[i].tsMs <= now) return now < series[i].tsMs + LEN[b] ? i : null;
  }
  return null;
}

const pad = (n: number) => String(n).padStart(2, "0");

/** X label of bucket i of n: HH:00 for hours, M/D for days and week starts; about 7 labels, the rest null. */
export function axisLabel(ms: number, i: number, n: number, b: Bucket): string | null {
  if (i % Math.max(1, Math.ceil(n / 7)) !== 0) return null;
  const d = reportDate(ms);
  return b === "hour" ? `${pad(d.getHours())}:00` : `${d.getMonth() + 1}/${d.getDate()}`;
}

/**
 * Tooltip header: "12月9日 05:00" for hours, "12月9日周二" style for days (as before), "12月1日那周" for weeks
 * (`weekOf` wraps the date, from i18n).
 */
export function tipTitle(ms: number, b: Bucket, zh: boolean, weekOf: (date: string) => string): string {
  const d = reportDate(ms);
  const loc = zh ? "zh-CN" : "en-US";
  const date = zh ? `${d.getMonth() + 1}月${d.getDate()}日` : d.toLocaleDateString(loc, { month: "short", day: "numeric" });
  if (b === "hour") return `${date}${zh ? " " : ", "}${pad(d.getHours())}:00`;
  if (b === "week") return weekOf(date);
  return d.toLocaleDateString(loc, { month: "short", day: "numeric", weekday: "short" });
}
