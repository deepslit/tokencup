import type { AppSettings, QuotaView, QuotaWindow } from "@tokencup/contract";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useProviders, useQuotas } from "@/data/queries";
import { accountId, accountName, displayNames, lastUsedOf, liveAccounts, orderAccounts, preferLoggedIn, splitMain, vendorMeta, vendorOf } from "@/lib/accounts";
import { ago } from "@/lib/format";
import { compareLeft, isOut } from "@/lib/quotaLeft";
import { overviewSubs, runsOutAt, type FlatWindow } from "@/lib/quotaWindows";

/* Shared by the widget and the dashboard's ring strip (moved out of widget/WidgetPage.tsx). */

/** One subscription as the widget shows it: its two overview slots, short then long (SUBSCRIPTIONS.md). */
export interface Sub {
  view: QuotaView;
  name: string;
  vendor: string;
  /** the vendor colour: ring and bar fill, its 20 % tint the track */
  color: string;
  /** the newest fetch failed and this is the last good snapshot: fills at 35 % */
  stale: boolean;
  slots: FlatWindow[];
  /** the slot whose reset is shown, "⟳" at the end of its line (lib/quotaLeft resetToShow); null: none known */
  reset: FlatWindow | null;
  /** the slot with the least left (lib/quotaLeft compareLeft) */
  tight: FlatWindow;
  /** earliest forecast run-out over the slots (only set when one runs out before its reset); the dashboard says
   *  it, the widget doesn't */
  runOut: number | null;
}

/**
 * Subscriptions the widget shows: pinned + frequent only (all when there are none), never hidden,
 * failing or logged-out ones (SUBSCRIPTIONS.md). Accounts without a usage window (balance only) are left out.
 */
export function useSubs(settings: AppSettings | undefined, now: number, enabled = true) {
  const { t } = useTranslation();
  const quotas = useQuotas(enabled);
  const providers = useProviders(enabled);
  const minute = Math.floor(now / 60_000);
  return useMemo(() => {
    const at = minute * 60_000;
    // named over what the widget can show, so "· 使用中" only appears next to a pinned old login
    const names = displayNames(preferLoggedIn(quotas.data ?? []), settings, providers.data, t("quotas.inUse"), (v) => t("quotas.signedOut", { time: ago(lastUsedOf(v), at) }));
    const name = (v: QuotaView) => names.get(accountId(v.snapshot)) ?? accountName(v.snapshot, settings, providers.data, v.aliases);
    // main/rest over every account (a fresh login sits next to the one it replaced), then only the live ones;
    // per harness the login in use wins over an older one unless that one is pinned
    const ordered = orderAccounts(quotas.data ?? []);
    const live = new Set(liveAccounts(ordered, settings, at));
    const split = splitMain(ordered);
    const shownMain = preferLoggedIn(split.main).filter((v) => live.has(v));
    const main = shownMain.length ? shownMain : [...live];
    const rest = shownMain.length ? split.rest.filter((v) => live.has(v)) : [];
    const subs = main.flatMap((v): Sub[] => {
      const o = overviewSubs([v], at)[0];
      const slots = o?.slots ?? [];
      if (!o || slots.length === 0) return [];
      const tight = slots.reduce((a, b) => (compareLeft(b.win, a.win) < 0 ? b : a));
      // a used-up window has nothing left to run out: its reset is what the card says
      const outs = slots.map((f) => (isOut(f.win) ? null : runsOutAt(f.forecast))).filter((x): x is number => x != null);
      const vendor = vendorOf(v);
      return [{ view: v, name: name(v), vendor, color: vendorMeta(vendor).color, stale: !!v.lastError, slots, reset: o.reset, tight, runOut: outs.length ? Math.min(...outs) : null }];
    });
    /** `others`: occasional subscriptions left out ("还有 N 个订阅") */
    return { subs, others: rest.length, unavailable: quotas.isError, pending: quotas.isPending };
  }, [quotas.data, quotas.isError, quotas.isPending, providers.data, settings, minute, t]);
}



/** "2h14m" / "3d4h" / "12m" — terse, fits a 46px slot in both languages. */
export function shortLeft(ms: number): string {
  if (ms <= 0) return "0m";
  const m = Math.floor(ms / 60_000);
  const d = Math.floor(m / 1440);
  const h = Math.floor((m % 1440) / 60);
  if (d > 0) return `${d}d${h}h`;
  if (h > 0) return `${h}h${m % 60}m`;
  return `${m}m`;
}


type T = ReturnType<typeof useTranslation>["t"];

/** Slot name as the widget and the ring strip show it: "5h", "周", pool name in front when there is one. */
export function windowLabel(t: T, win: QuotaWindow): string {
  if (win.kind === "other") return win.label;
  const kind = t(`widget.kinds.${win.kind}`, { defaultValue: win.label }) as string;
  if (!win.scope) return kind;
  const slug = win.scope.toLowerCase().replace(/[^a-z0-9]+/g, "_");
  return `${t(`widget.scopes.${slug}`, { defaultValue: win.scope }) as string} ${kind}`;
}

