import { reportDate } from "../../../lib/reportTime.ts";
import type { SeriesBucket, UsagePoint } from "@tokencup/contract";
import { locale } from "@/lib/format";
import { HOUR } from "@/lib/range";
export { changePct, nowIndex, previousSoFar } from "@/lib/periodComparison";

type Bucket = Exclude<SeriesBucket, "auto">;
const pad = (n: number) => String(n).padStart(2, "0");

/** Bucket title for a tooltip: "14:00 – 15:00", "12月7日 周一", "12/1 – 12/7". */
export function bucketTitle(startMs: number, bucket: Bucket): string {
  const d = reportDate(startMs);
  if (bucket === "hour") return `${pad(d.getHours())}:00 – ${pad(reportDate(startMs + HOUR).getHours())}:00`;
  if (bucket === "day") return d.toLocaleDateString(locale(), { month: "short", day: "numeric", weekday: "short" });
  const e = reportDate(startMs);
  e.setDate(d.getDate() + 6);
  return `${d.getMonth() + 1}/${d.getDate()} – ${e.getMonth() + 1}/${e.getDate()}`;
}

/**
 * Sparse x labels: hours every 6 (00 06 12 18) plus "now"; days about 6 across; weeks every other.
 * `nowLabel` replaces the label of the now bucket.
 */
export function xLabeler(points: UsagePoint[], bucket: Bucket, nowIdx: number | null, nowLabel: string) {
  const n = points.length;
  const every = bucket === "hour" ? 6 : Math.max(1, Math.ceil(n / 6));
  return (i: number): string | null => {
    if (i === nowIdx) return nowLabel;
    // keep clear of the now label
    if (nowIdx != null && Math.abs(i - nowIdx) < Math.max(2, every / 2)) return null;
    const d = reportDate(points[i].startMs);
    if (bucket === "hour") return d.getHours() % every === 0 ? pad(d.getHours()) : null;
    return i % every === 0 || i === n - 1 ? `${d.getMonth() + 1}/${d.getDate()}` : null;
  };
}

export const tokensOf = (p: UsagePoint) => p.tokens.input + p.tokens.output + p.tokens.cacheRead + p.tokens.cacheWrite + p.tokens.cacheWrite1h;
