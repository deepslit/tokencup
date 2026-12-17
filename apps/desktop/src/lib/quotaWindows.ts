import type { BurnForecast, QuotaView, QuotaWindow } from "@tokencup/contract";
import { useTranslation } from "react-i18next";
import { compareLeft, isOut, isPerModel, leftOf, poolOf, resetToShow, tensionColor } from "./quotaLeft";

export { compareLeft, isPerModel, poolOf, resetToShow } from "./quotaLeft";

/*
 * Quota window rules shared by the dashboard and the widget (moved out of pages/overview/QuotaPanel.tsx so the
 * widget's bundle doesn't pull the overview card, the router and the motion library in with them; PERF-10X.md).
 * How a window is shown (what is left, tension, the one reset) lives in lib/quotaLeft.
 */

export interface FlatWindow {
  view: QuotaView;
  win: QuotaWindow;
  forecast: BurnForecast | undefined;
}

/** One subscription on the overview card: at most two bars, maybe a red alert line, or a balance. */
export interface OverviewSub {
  view: QuotaView;
  /** Short slot first (5h / 3h / daily), then the long one (weekly / monthly / credits period). */
  slots: FlatWindow[];
  /** The slot whose reset the subscription shows (resetToShow), or null (no reset known). */
  reset: FlatWindow | null;
  /** A per-model window with under 10 % left, tighter than both slots ("Opus 每周 5%"). */
  alert: QuotaWindow | null;
  /** Balance-only accounts (DeepSeek, OpenRouter): USD balance, no bar. */
  balance: number | null;
}

/**
 * The window's overview slot, lower rank wins: short 5h → 3h → daily; long weekly → monthly (Codex
 * "30 days" too) → a plan-period "Credits" window with a reset (MiMo). Pay-as-you-go credits and
 * extra usage have no reset and take no slot.
 */
function slotOf(w: QuotaWindow): { long: boolean; rank: number } | null {
  if (isPerModel(w)) return null;
  if (w.kind === "five_hour") return { long: false, rank: 0 };
  if (w.kind === "other" && /^3\s*h$/i.test(w.label.trim())) return { long: false, rank: 1 };
  if (w.kind === "daily") return { long: false, rank: 2 };
  if (w.kind === "weekly") return { long: true, rank: 0 };
  if (w.kind === "monthly") return { long: true, rank: 1 };
  if (w.kind === "other" && /credit/i.test(w.label) && w.resetsAtMs != null) return { long: true, rank: 2 };
  return null;
}

/**
 * The overview card's rule: per subscription at most two bars, a short and a long slot. Accounts with
 * several model pools (agy) show one pool, its name in front of both bars: the pool of the reset the subscription
 * shows (resetToShow over every pool's slots), else the pool with the least left. A per-model window with under
 * 10 % left and below both slots adds one red line. The Quotas page keeps every window.
 */
export function overviewSubs(views: QuotaView[], now: number): OverviewSub[] {
  return views.flatMap<OverviewSub>((view) => {
    const all = view.snapshot.windows.map((w, i) => ({ w, i, pool: poolOf(w), slot: slotOf(w) }));
    type X = (typeof all)[number];
    type Pick = { short?: X; long?: X };
    const pools = new Map<string | null, Pick>();
    for (const x of all) {
      if (!x.slot) continue;
      const p = pools.get(x.pool) ?? {};
      const key = x.slot.long ? "long" : "short";
      const cur = p[key];
      if (!cur?.slot || x.slot.rank < cur.slot.rank) p[key] = x;
      pools.set(x.pool, p);
    }
    const shown = [...pools.values()].flatMap((p) => [p.short, p.long].filter((x): x is X => x != null));
    const resetW = resetToShow(shown.map((x) => x.w), now);
    const tightest = [...shown].sort((a, b) => compareLeft(a.w, b.w))[0];
    const anchor = shown.find((x) => x.w === resetW) ?? tightest;
    const pick = anchor ? pools.get(anchor.pool) : undefined;
    const chosen = [pick?.short, pick?.long].filter((x): x is X => x != null);
    const slots = chosen.map((x) => ({ view, win: { ...x.w, scope: x.pool }, forecast: forecastFor(view, x.w, x.i) }));
    if (slots.length === 0) {
      const balance = view.snapshot.creditsUsd;
      return balance != null ? [{ view, slots, reset: null, alert: null, balance }] : [];
    }
    const k = chosen.findIndex((x) => x.w === resetW);
    const least = Math.min(...slots.map((s) => leftOf(s.win)));
    const alert = all
      .filter((x) => isPerModel(x.w) && leftOf(x.w) < 10 && leftOf(x.w) < least)
      .sort((a, b) => compareLeft(a.w, b.w))[0];
    return [{ view, slots, reset: k >= 0 ? slots[k] : null, alert: alert?.w ?? null, balance: null }];
  });
}

/** Forecasts are keyed by kind; several `other` windows (agy pools) match by position first. */
export function forecastFor(view: QuotaView, win: QuotaWindow, i: number): BurnForecast | undefined {
  const at = view.forecasts[i];
  return at?.kind === win.kind ? at : view.forecasts.find((f) => f.kind === win.kind);
}

/** Model pool name (`QuotaWindow.scope`, 0.7.1), translated when known: "Claude and GPT" → "Claude 和 GPT". */
export function useScopeLabel() {
  const { t } = useTranslation();
  return (scope: string) => t(`quota.scopes.${scope.toLowerCase().replace(/[^a-z0-9]+/g, "_")}`, { defaultValue: scope }) as string;
}

/**
 * Window label. Windows of a model pool get the pool name in front ("Gemini 每周") unless
 * `bare` — the quota card shows the pool as a header instead.
 */
export function useWindowLabel() {
  const { t } = useTranslation();
  const scopeLabel = useScopeLabel();
  return (w: QuotaWindow, opts?: { bare?: boolean }) => {
    // Keep the vendor's model name, translating the interval in labels like "Fable weekly".
    if (w.kind === "other") return w.label.replace(/\s+weekly$/i, () => ` ${t("quota.kinds.weekly")}`);
    const base = (t(`quota.kinds.${w.kind}`, { defaultValue: w.label }) as string) || w.label;
    if (!w.scope || opts?.bare) return base;
    return `${scopeLabel(w.scope)} ${base}`;
  };
}

/**
 * When the window runs out at the current pace — only if that happens before it resets
 * (`hitsLimitAtMs` set). The dashboard says it ("约 3 小时后用完"); the widget doesn't (it shows the reset).
 */
export const runsOutAt = (f: BurnForecast | undefined | null): number | null => (f?.hitsLimitAtMs != null && !f.resetsFirst ? f.hitsLimitAtMs : null);

/** Tension colour of a window's number (lib/quotaLeft), or null while there is plenty. */
export const windowTone = (w: QuotaWindow): string | null => tensionColor(leftOf(w));

/** Windows that will still run out at this pace: a used-up one has nothing left to run out (its reset is the news). */
const runOuts = (v: QuotaView) =>
  v.snapshot.windows
    .map((w, i) => ({ w, at: isOut(w) ? null : runsOutAt(forecastFor(v, w, i)) }))
    .filter((x): x is { w: QuotaWindow; at: number } => x.at != null)
    .sort((a, b) => a.at - b.at);

/** The earliest run-out among a subscription's windows, or null. */
export const earliestRunOut = (v: QuotaView): number | null => runOuts(v)[0]?.at ?? null;

/** Tension colour of the window that runs out first (for a card-level forecast line), or null. */
export function earliestRunOutTone(v: QuotaView): string | null {
  const first = runOuts(v)[0];
  return first ? windowTone(first.w) : null;
}
