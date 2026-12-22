import { reportDate } from "./reportTime.ts";
import type { SeriesBucket, TimeRange, UsagePoint, UsageSeries } from "@tokencup/contract";
import { HOUR, isHourly } from "./range.ts";

type Bucket = Exclude<SeriesBucket, "auto">;

function endOf(start: number, bucket: Bucket) {
  if (bucket === "hour") return start + HOUR;
  const end = reportDate(start);
  end.setDate(end.getDate() + (bucket === "week" ? 7 : 1));
  return end.getTime();
}

export function nowIndex(points: UsagePoint[], bucket: Bucket, now: number): number | null {
  const last = points.at(-1);
  if (!last || now >= endOf(last.startMs, bucket)) return null;
  for (let i = points.length - 1; i >= 0; i--) if (points[i].startMs <= now) return i;
  return null;
}

/** Completed buckets plus the elapsed fraction of the current one. Missing or misaligned data cannot be
 * interpreted as zero. Match the actual bucket boundaries, including 23/25-hour days and partial weeks. */
export function previousSoFar(s: UsageSeries, now: number, value: (p: UsagePoint) => number, until = Infinity): number | null {
  if (now >= until || s.previousPoints?.length !== s.points.length || s.bucket === "auto") return null;
  const i = nowIndex(s.points, s.bucket, now);
  if (i == null) return null;
  const start = s.points[i].startMs;
  const end = Math.min(until, s.points[i + 1]?.startMs ?? endOf(start, s.bucket));
  if (end <= start) return null;
  let v = 0;
  for (let k = 0; k < i; k++) v += value(s.previousPoints[k]);
  return v + value(s.previousPoints[i]) * Math.min(1, (now - start) / (end - start));
}

export const changePct = (cur: number, prev: number | null | undefined) => (prev != null && prev > 0 ? ((cur - prev) / prev) * 100 : null);

/** Daily rollups can outlive timestamps. Never manufacture an hourly peak. */
export function hourlyCoverage(data: {
  range: TimeRange;
  requests: number;
  series: readonly { requests: number }[];
}): "complete" | "partial" | "missing" {
  if (!isHourly(data.range) || data.requests <= 0) return "complete";
  const known = data.series.reduce((n, p) => n + p.requests, 0);
  if (known === 0) return "missing";
  return known < data.requests ? "partial" : "complete";
}

/** Don't let yesterday's cached live result override a fresh overview after local midnight. */
export const withinRange = (ts: number, range: TimeRange) => ts >= range.fromMs && ts < range.toMs;
