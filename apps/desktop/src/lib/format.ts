import { reportDate, reportFormatter, reportZone } from "./reportTime.ts";
import type { TokenCounts } from "@tokencup/contract";
import { splitModelTier, tierName } from "./modelTier";
import i18n from "@/i18n";
import { dayStart, startOfDay } from "./range";

export const locale = () => (i18n.language?.startsWith("zh") ? "zh-CN" : "en-US");

// Reusing Intl formatters removes repeated locale negotiation on long lists.
const compactUsd = new Intl.NumberFormat("en-US", { notation: "compact", maximumFractionDigits: 1 });
const usdFormats = new Map<number, Intl.NumberFormat>();
const byLocale = <T,>(make: (language: string) => T) => {
  const cache = new Map<string, T>();
  return () => {
    const language = locale();
    const key = language + "/" + (reportZone() ?? "system");
    if (!cache.has(key)) cache.set(key, make(language));
    return cache.get(key)!;
  };
};
const integer = byLocale((language) => new Intl.NumberFormat(language));
const clockTime = byLocale((language) => reportFormatter(language, { hour: "2-digit", minute: "2-digit", hour12: false }));
const chartTime = byLocale((language) => reportFormatter(language, {
  month: "short", day: "numeric", hour: "2-digit", minute: "2-digit", hour12: false,
}));
export const chartMoment = (tsMs: number) => chartTime().format(tsMs);
const weekday = byLocale((language) => reportFormatter(language, { weekday: "short" }));
const monthDay = byLocale((language) => reportFormatter(language, { month: "short", day: "numeric" }));

/** USD with sensible precision: $0.042 · $4.21 · $1,284 */
export function usd(v: number, opts: { compact?: boolean; decimals?: number } = {}): string {
  const abs = Math.abs(v);
  if (opts.compact && abs >= 10_000) {
    return "$" + compactUsd.format(v);
  }
  const decimals = opts.decimals ?? (abs === 0 ? 2 : abs < 0.1 ? 3 : abs >= 1000 ? 0 : 2);
  let formatter = usdFormats.get(decimals);
  if (!formatter) {
    formatter = new Intl.NumberFormat("en-US", { minimumFractionDigits: decimals, maximumFractionDigits: decimals });
    usdFormats.set(decimals, formatter);
  }
  return (v < 0 ? "-$" : "$") + formatter.format(abs);
}

/** Token counts: 842 · 12.4K · 3.1M · 1.2B (Latin units in both languages, as in harness CLIs). */
export function tokens(v: number, digits = 1): string {
  const abs = Math.abs(v);
  if (abs < 1000) return Math.round(v).toString();
  const units: [number, string][] = [
    [1e12, "T"],
    [1e9, "B"],
    [1e6, "M"],
    [1e3, "K"],
  ];
  for (const [n, u] of units) {
    if (abs >= n) {
      const x = v / n;
      return (x >= 100 ? x.toFixed(0) : x.toFixed(digits)).replace(/\.0$/, "") + u;
    }
  }
  return String(v);
}

export function int(v: number): string {
  return integer().format(Math.round(v));
}

export function pct(v01: number, digits = 0): string {
  return (v01 * 100).toFixed(digits) + "%";
}

export function signedPct(p: number | null | undefined, digits = 0): string {
  if (p == null || !Number.isFinite(p)) return "—";
  const s = Math.abs(p).toFixed(digits);
  return (p > 0 ? "+" : p < 0 ? "−" : "±") + s + "%";
}

export function totalTokens(t: TokenCounts): number {
  return t.input + t.output + t.cacheRead + t.cacheWrite + t.cacheWrite1h;
}

/** Countdown like 2h 14m / 3d 4h / 42s */
export function countdown(ms: number): string {
  const zh = locale() === "zh-CN";
  if (ms <= 0) return zh ? "即将" : "now";
  const s = Math.floor(ms / 1000);
  const d = Math.floor(s / 86400);
  const h = Math.floor((s % 86400) / 3600);
  const m = Math.floor((s % 3600) / 60);
  const u = zh ? { d: "天", h: "小时", m: "分", s: "秒" } : { d: "d", h: "h", m: "m", s: "s" };
  const sp = zh ? "" : " ";
  if (d > 0) return `${d}${u.d}${sp}${h}${u.h}`;
  if (h > 0) return `${h}${u.h}${sp}${m}${u.m}`;
  if (m > 0) return `${m}${u.m}`;
  return `${s}${u.s}`;
}

export function clock(ms: number): string {
  return clockTime().format(ms);
}

/** "今天 16:42" / "周四 09:10" / "12月8日" */
export function when(ms: number, now = Date.now()): string {
  const d = reportDate(ms);
  const today = reportDate(now);
  const sameDay = d.toDateString() === today.toDateString();
  const tomorrow = dayStart(now, 1) === startOfDay(ms);
  const zh = locale() === "zh-CN";
  if (sameDay) return (zh ? "今天 " : "today ") + clock(ms);
  if (tomorrow) return (zh ? "明天 " : "tomorrow ") + clock(ms);
  if (Math.abs(ms - now) < 6 * 86400000)
    return weekday().format(d) + " " + clock(ms);
  return monthDay().format(d);
}

export function relative(ms: number, now = Date.now()): string {
  const diff = now - ms;
  const zh = locale() === "zh-CN";
  if (diff < 60_000) return zh ? "刚刚" : "just now";
  if (diff < 3600_000) return zh ? `${Math.floor(diff / 60000)} 分钟前` : `${Math.floor(diff / 60000)}m ago`;
  if (diff < 86400_000) return zh ? `${Math.floor(diff / 3600000)} 小时前` : `${Math.floor(diff / 3600000)}h ago`;
  return when(ms, now);
}

/** "3 天前" / "3d ago" past a day (relative() switches to a date there); relative() below that. */
export function ago(ms: number, now = Date.now()): string {
  const days = Math.floor((now - ms) / 86400_000);
  if (days < 1) return relative(ms, now);
  return locale() === "zh-CN" ? `${days} 天前` : `${days}d ago`;
}

export function shortModel(id: string): string {
  const { base, tier } = splitModelTier(id);
  return base.replace(/^claude-/, "").replace(/-\d{8}$/, "") + (tier && tier !== "standard" ? ` ${tierName(tier)}` : "");
}

/** Elapsed time: 42s · 18m · 2h 05m */
export function duration(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  return `${Math.floor(m / 60)}h ${String(m % 60).padStart(2, "0")}m`;
}

/** "2.1 GB" / "640 MB" (binary units, as task managers show them). */
export function bytes(v: number): string {
  const GB = 1024 ** 3;
  const MB = 1024 ** 2;
  if (v >= GB) return `${(v / GB).toFixed(v >= 10 * GB ? 0 : 1)} GB`;
  return `${Math.max(0, Math.round(v / MB))} MB`;
}

/** CPU share of the whole machine: "0.2 %", "4.6 %", "38 %". */
export function cpuPct(p: number): string {
  return `${p < 10 ? p.toFixed(1) : Math.round(p)} %`;
}
