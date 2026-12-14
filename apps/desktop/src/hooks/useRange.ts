import { useCallback, useMemo } from "react";
import type { TimeRange } from "@tokencup/contract";
import { calendarRange, RANGE_KEYS, rangeFor, type RangeKey } from "@/lib/range";
import { useHour } from "./index";
import { usePageStore } from "./pageStore";

function readCustom(): TimeRange | undefined {
  try {
    const raw = sessionStorage.getItem("tokencup.range.custom");
    const r = raw ? (JSON.parse(raw) as TimeRange) : undefined;
    return r && Number.isSafeInteger(r.fromMs) && Number.isSafeInteger(r.toMs) && r.toMs > r.fromMs ? r : undefined;
  } catch {
    return undefined;
  }
}

/*
 * One range for every page, as before: pages are kept mounted now (AppShell), so the choice lives in a small store
 * (persisted per session) instead of each page's state read at mount. A page without a stored choice uses its
 * default. Hidden pages don't subscribe (<Activity> removes effects) and pick the change up when shown.
 */
const saved = sessionStorage.getItem("tokencup.range");
const savedCustom = readCustom();
let stored: { key: RangeKey | null; custom: TimeRange | undefined } = {
  key: saved === "custom" && savedCustom ? "custom" : RANGE_KEYS.find((k) => k === saved) ?? null,
  custom: savedCustom,
};
const listeners = new Set<() => void>();
const subscribe = (f: () => void) => (listeners.add(f), () => void listeners.delete(f));
const getStored = () => stored;
function setStored(next: Partial<typeof stored>) {
  stored = { ...stored, ...next };
  listeners.forEach((f) => f());
}

/** Range picker state shared by pages (persisted per session). Recomputes hourly. */
export function useRange(defaultKey: RangeKey = "today") {
  const s = usePageStore(subscribe, getStored);
  const key = s.key ?? defaultKey;
  const custom = s.custom;
  const hour = useHour();
  const range: TimeRange = useMemo(() => rangeFor(key, hour, custom), [key, hour, custom]);
  const setKey = useCallback((k: RangeKey) => {
    sessionStorage.setItem("tokencup.range", k);
    setStored({ key: k });
  }, []);
  /** Inclusive local dates → [start of `from`, start of day after `to`). */
  const setCustom = useCallback((fromMs: number, toMs: number) => {
    const r = calendarRange(fromMs, toMs);
    sessionStorage.setItem("tokencup.range.custom", JSON.stringify(r));
    sessionStorage.setItem("tokencup.range", "custom");
    setStored({ key: "custom", custom: r });
  }, []);
  return { key, setKey, range, setCustom };
}

export type RangeState = ReturnType<typeof useRange>;
