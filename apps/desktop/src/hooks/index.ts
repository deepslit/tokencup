// Portions derived from Amicro (https://github.com/Subhan-code/Amicro--Micro-transitions-),
// MIT License — useReducedMotion (registry/hooks/use-reduced-motion.ts).
import { useEffect, useState, useSyncExternalStore } from "react";
import { onReportZone, reportZone } from "@/lib/reportTime";
import { usePageShown } from "@/components/layout/pageReady";
import { dayStart, HOUR, startOfDay, startOfHour } from "@/lib/range";

/**
 * A clock for countdowns: every second while `Date.now() < until` (a timer or countdown is on screen), else once a
 * minute on the minute; nothing while the window is hidden. One per view, never per row.
 */
export function useTicker(until: number, enabled = true): number {
  const [now, setNow] = useState(() => Date.now());
  const active = useWindowActive() && enabled;
  const fast = now < until;
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    if (fast) {
      const id = setInterval(() => setNow(Date.now()), 1000);
      return () => clearInterval(id);
    }
    // slow: once a minute, on the minute (labels are minute-resolution), instead of every 30 s (PERF-10X.md)
    let id = 0;
    const next = () => {
      id = window.setTimeout(() => {
        setNow(Date.now());
        next();
      }, 60_000 - (Date.now() % 60_000) + 50);
    };
    next();
    return () => clearTimeout(id);
  }, [active, fast]);
  return now;
}

/** A single timeout per boundary per window. Activity removes subscriptions
 * while a page is hidden. A visible page always reads the current bucket,
 * including when the machine wakes from sleep or the local clock changes. */
function boundary(start: (now: number) => number, next: (current: number) => number) {
  const subscribers = new Set<() => void>();
  let timeout: number | undefined;
  const read = () => start(Date.now());
  const schedule = () => {
    window.clearTimeout(timeout);
    if (document.visibilityState === "hidden" || !subscribers.size) return;
    const now = Date.now();
    timeout = window.setTimeout(refresh, Math.max(50, next(start(now)) - now + 50));
  };
  function refresh() {
    schedule();
    if (document.visibilityState !== "hidden") subscribers.forEach((notify) => notify());
  }
  function subscribe(notify: () => void) {
    subscribers.add(notify);
    if (subscribers.size === 1) {
      document.addEventListener("visibilitychange", refresh);
      window.addEventListener("focus", refresh);
      schedule();
    }
    return () => {
      subscribers.delete(notify);
      if (!subscribers.size) {
        document.removeEventListener("visibilitychange", refresh);
        window.removeEventListener("focus", refresh);
        window.clearTimeout(timeout);
      }
    };
  }
  return function useBoundary() { return useSyncExternalStore(subscribe, read); };
}

/** Reset date-derived page state only after a committed calendar change. */
export const useReportZone = () => useSyncExternalStore(onReportZone, reportZone);
export const useHour = boundary(startOfHour, (cur) => cur + HOUR);
export const useToday = boundary(startOfDay, (cur) => dayStart(cur, 1));

/** Re-render every `ms` (for countdowns). Pauses while the document is hidden. */
export function useNow(ms = 1000, enabled = true): number {
  const [now, setNow] = useState(() => Date.now());
  // Timers run in effects. Hidden Activities have no effects, so changing
  // PageShown need not rerender every account card twice on a route switch.
  const active = useSyncExternalStore(subscribeVisibility, isVisible) && enabled;
  useEffect(() => {
    if (!active) return;
    const current = Date.now();
    const remaining = ms - (current - now);
    if (remaining <= 0 || remaining > ms) {
      setNow(current);
      return;
    }
    const id = setTimeout(() => setNow(Date.now()), remaining);
    return () => clearTimeout(id);
  }, [ms, active, now]);
  return now;
}

const subscribeMql = (q: string) => (cb: () => void) => {
  const m = matchMedia(q);
  m.addEventListener("change", cb);
  return () => m.removeEventListener("change", cb);
};

export function useMediaQuery(q: string): boolean {
  return useSyncExternalStore(subscribeMql(q), () => matchMedia(q).matches);
}

/** Resolved from the Motion setting + the OS preference (lib/motionPref.ts). */
export { useReducedMotion } from "@/lib/motionPref";

const isVisible = () => document.visibilityState === "visible";
function subscribeVisibility(cb: () => void) {
  document.addEventListener("visibilitychange", cb);
  window.addEventListener("blur", cb);
  window.addEventListener("focus", cb);
  return () => {
    document.removeEventListener("visibilitychange", cb);
    window.removeEventListener("blur", cb);
    window.removeEventListener("focus", cb);
  };
}

/**
 * True while the window is visible. Also toggles `html[data-paused]`, which
 * pauses every CSS animation (see index.css) — the widget lives forever, so
 * nothing should spin while nobody can see it.
 */
export function useWindowActive(): boolean {
  const visible = useSyncExternalStore(subscribeVisibility, isVisible);
  useEffect(() => {
    if (visible) delete document.documentElement.dataset.paused;
    else document.documentElement.dataset.paused = "";
  }, [visible]);
  const shown = usePageShown();
  return visible && shown;
}

/** Only request expensive samples while at least part of the panel is in view. */
export function usePanelActive() {
  const active = useWindowActive();
  const [element, setElement] = useState<HTMLElement | null>(null);
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    if (!active || !element) return;
    if (typeof IntersectionObserver === "undefined") {
      setVisible(true);
      return;
    }
    const io = new IntersectionObserver((entries) => {
      const entry = entries.at(-1);
      setVisible(!!entry?.isIntersecting && entry.intersectionRatio > 0);
    }, { threshold: [0, 0.0001] });
    io.observe(element);
    return () => {
      io.disconnect();
      setVisible(false);
    };
  }, [active, element]);
  return [setElement, active && !!element && visible] as const;
}
