import { reportDate } from "../lib/reportTime.ts";
import { animate, motion } from "motion/react";
import { useEffect, useState, type ReactNode } from "react";
import i18n from "@/i18n";
import { useReducedMotion } from "@/lib/motionPref";
import { cn } from "@/lib/cn";
import { easeOutExpo, spring } from "@/lib/motion";

export const lang = () => (i18n.language?.startsWith("zh") ? "zh-CN" : "en-US");

/** Count up from 0 once the slide is shown. */
export function CountUp({ value, format = (v) => Math.round(v).toLocaleString(lang()), duration = 0.62, delay = 0 }: { value: number; format?: (v: number) => string; duration?: number; delay?: number }) {
  const reduce = useReducedMotion();
  const [v, setV] = useState(reduce ? value : 0);
  useEffect(() => {
    if (reduce) {
      setV(value);
      return;
    }
    const c = animate(0, value, { duration, delay, ease: easeOutExpo, onUpdate: setV });
    return () => c.stop();
  }, [value, duration, delay, reduce]);
  return <span className="tabular-nums">{format(v)}</span>;
}

/** Staggered entrance for slide content. */
export function In({ i = 0, children, className, y = 18 }: { i?: number; children: ReactNode; className?: string; y?: number }) {
  return (
    <motion.div
      className={className}
      initial={{ opacity: 0, y }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ ...spring.smooth, delay: Math.min(i, 6) * 0.035 }}
    >
      {children}
    </motion.div>
  );
}

export function Kicker({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn("text-[12px] font-semibold tracking-[0.22em] text-white/60 uppercase", className)}>{children}</div>;
}

/** A frosted tile on the vivid slide ground. */
export function Tile({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn("rounded-[26px] bg-white/[0.09] p-5 ring-1 ring-white/[0.12]", className)}>{children}</div>;
}

export function fmtDate(ms: number, withWeekday = false): string {
  return reportDate(ms).toLocaleDateString(lang(), { month: "long", day: "numeric", ...(withWeekday ? { weekday: "long" } : {}) });
}

export function fmtDay(ymd: string): string {
  const [y, m, d] = ymd.split("-").map(Number);
  return fmtDate(reportDate(y, (m ?? 1) - 1, d ?? 1).getTime(), true);
}

export const hm = (ms: number) => {
  const m = Math.round(ms / 60_000);
  return { h: Math.floor(m / 60), m: m % 60 };
};

/** A small scope chip ("本机 · 自 10月14日 起", "2 台设备合计"). */
export function Chip({ children }: { children: ReactNode }) {
  return <span className="ml-3 inline-flex rounded-full bg-white/10 px-2.5 py-0.5 align-middle text-[11px] font-medium tracking-normal text-white/70 normal-case ring-1 ring-white/10">{children}</span>;
}

/** A quoted phrase in the reader's language: 「继续」 / “continue”. */
export const quote = (s: string) => (lang().startsWith("zh") ? `「${s}」` : `“${s}”`);
