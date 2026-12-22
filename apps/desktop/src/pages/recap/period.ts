import { reportDate } from "../../lib/reportTime.ts";
import type { RecapPeriod, TimeRange } from "@tokencup/contract";
import { DAY, dayStart, startOfWeek } from "../../lib/range.ts";

/** Calendar window for a recap period, `offset` periods back from the one containing `now`. */
export function periodRange(period: Exclude<RecapPeriod, "custom">, offset: number, now = Date.now()): TimeRange {
  const d = reportDate(now);
  const y = d.getFullYear(),
    m = d.getMonth();
  switch (period) {
    case "day": {
      return { fromMs: dayStart(now, -offset), toMs: dayStart(now, 1 - offset) };
    }
    case "week": {
      const fromMs = dayStart(startOfWeek(now, 1), -7 * offset);
      return { fromMs, toMs: dayStart(fromMs, 7) };
    }
    case "month":
      return { fromMs: reportDate(y, m - offset, 1).getTime(), toMs: reportDate(y, m - offset + 1, 1).getTime() };
    case "quarter": {
      const q = Math.floor(m / 3) * 3 - offset * 3;
      return { fromMs: reportDate(y, q, 1).getTime(), toMs: reportDate(y, q + 3, 1).getTime() };
    }
    case "year":
      return { fromMs: reportDate(y - offset, 0, 1).getTime(), toMs: reportDate(y - offset + 1, 0, 1).getTime() };
  }
}

/** ISO-8601 week number. */
function isoWeek(ms: number): number {
  const d = reportDate(ms);
  d.setHours(0, 0, 0, 0);
  d.setDate(d.getDate() + 3 - ((d.getDay() + 6) % 7));
  const w1 = reportDate(d.getFullYear(), 0, 4);
  return 1 + Math.round(((d.getTime() - w1.getTime()) / DAY - 3 + ((w1.getDay() + 6) % 7)) / 7);
}

/** Human label for a window: "2026 年 12 月", "第 49 周", "2026 Q4", "2026"… */
export function periodLabel(period: RecapPeriod, r: TimeRange, lang: string): string {
  const zh = lang.startsWith("zh");
  const f = reportDate(r.fromMs);
  const last = reportDate(r.toMs - 1);
  const md = (d: Date) => d.toLocaleDateString(lang, { month: "short", day: "numeric" });
  switch (period) {
    case "day":
      return f.toLocaleDateString(lang, { year: zh ? undefined : "numeric", month: "long", day: "numeric", weekday: "short" });
    case "week": {
      // Thursday defines the ISO week-year, even when the week begins in December.
      const year = reportDate(dayStart(r.fromMs, 3)).getFullYear();
      return zh ? `${year} 第 ${isoWeek(r.fromMs)} 周 · ${md(f)} – ${md(last)}` : `Week ${isoWeek(r.fromMs)}, ${year} · ${md(f)} – ${md(last)}`;
    }
    case "month":
      return f.toLocaleDateString(lang, { year: "numeric", month: "long" });
    case "quarter":
      return `${f.getFullYear()} Q${Math.floor(f.getMonth() / 3) + 1}`;
    case "year":
      return String(f.getFullYear());
    case "custom":
      return `${f.toLocaleDateString(lang, { year: "numeric", month: "short", day: "numeric" })} – ${last.toLocaleDateString(lang, { year: f.getFullYear() === last.getFullYear() ? undefined : "numeric", month: "short", day: "numeric" })}`;
  }
}

export const toDateInput = (ms: number) => {
  const d = reportDate(ms);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
};
export const fromDateInput = (s: string) => reportDate(s + "T00:00:00").getTime();
