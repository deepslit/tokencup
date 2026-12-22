import { TZDate } from "@date-fns/tz";

// Each WebView has one committed reporting zone. Never change the OS zone or
// override Date globally. Timers, elapsed time and API timestamps remain instants.
let zone: string | undefined;
const listeners = new Set<() => void>();
export const reportZone = () => zone;
export const onReportZone = (listener: () => void) => {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
};

export function setReportZone(name?: string | null): boolean {
  let next = name || undefined;
  if (next === zone) return false;
  if (next) {
    try { new Intl.DateTimeFormat("en", { timeZone: next }); }
    catch { next = undefined; }
  }
  if (next === zone) return false;
  zone = next;
  listeners.forEach((listener) => listener());
  return true;
}

export function reportDate(value: number | string | Date = Date.now(), month?: number, day = 1, hour = 0, minute = 0, second = 0, ms = 0): Date {
  if (typeof value === "number" && month !== undefined) {
    return zone ? new TZDate(value, month, day, hour, minute, second, ms, zone)
      : new Date(value, month, day, hour, minute, second, ms);
  }
  if (typeof value === "string") {
    // Parse date-only input in the reporting calendar, never the host's zone.
    const match = /^(\d{4})-(\d{2})-(\d{2})(?:T00:00:00)?$/.exec(value);
    if (match) {
      const year = Number(match[1]);
      const date = reportDate(year, Number(match[2]) - 1, Number(match[3]));
      if (year < 100) date.setFullYear(year);
      return date;
    }
  }
  const instant = typeof value === "string" ? Date.parse(value) : Number(value);
  return zone ? new TZDate(instant, zone) : new Date(instant);
}

export function reportFormatter(locale: string, options: Intl.DateTimeFormatOptions) {
  return new Intl.DateTimeFormat(locale, { timeZone: zone, ...options });
}

export function availableZones(): string[] {
  const intl = Intl as typeof Intl & { supportedValuesOf?: (key: "timeZone") => string[] };
  return [...new Set(["Asia/Shanghai", "UTC", "America/Los_Angeles", ...(intl.supportedValuesOf?.("timeZone") ?? [])])];
}
