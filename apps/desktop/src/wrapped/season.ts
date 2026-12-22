import { reportDate } from "../lib/reportTime.ts";
import { useSyncExternalStore } from "react";

/** The wrapped year shown now: in January we still celebrate last year. */
export const wrappedYear = (now = reportDate()) => (now.getMonth() === 0 ? now.getFullYear() - 1 : now.getFullYear());

/** Season: Dec 1 – Jan 31, local time. `?wrapped` in the URL forces it on (dev / demos). */
export const inSeason = (now = reportDate()) => now.getMonth() === 11 || now.getMonth() === 0 || location.search.includes("wrapped");

const KEY = (y: number) => `tokencup.wrapped.hidden.${y}`;
const subs = new Set<() => void>();
export function setWrappedHidden(year: number, hidden: boolean) {
  if (hidden) localStorage.setItem(KEY(year), "1");
  else localStorage.removeItem(KEY(year));
  subs.forEach((f) => f());
}
export function useWrappedHidden(year: number): boolean {
  return useSyncExternalStore(
    (cb) => (subs.add(cb), () => subs.delete(cb)),
    () => localStorage.getItem(KEY(year)) === "1",
  );
}
