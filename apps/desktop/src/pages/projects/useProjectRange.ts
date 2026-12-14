import { useMemo } from "react";
import { useLocation, useSearchParams } from "react-router";
import { useRange, type RangeState } from "@/hooks/useRange";
import { useToday } from "@/hooks";
import { lastDays } from "@/lib/range";

/** A palette result opens in the searched interval without changing every dashboard page.
 * Picking a different interval returns control to the global range picker. */
export function useProjectRange(): RangeState {
  const state = useRange("7d");
  const [params, setParams] = useSearchParams();
  const { state: locationState } = useLocation();
  const span = params.get("span");
  const today = useToday();
  const range = useMemo(() => lastDays(span === "365d" ? 365 : 30, today), [span, today]);
  if (span !== "30d" && span !== "365d") return state;
  const release = () => {
    const next = new URLSearchParams(params);
    next.delete("span");
    setParams(next, { replace: true, state: locationState });
  };
  return {
    key: span === "365d" ? "custom" : "30d",
    range,
    setKey: (key) => { state.setKey(key); release(); },
    setCustom: (from, to) => { state.setCustom(from, to); release(); },
  };
}
