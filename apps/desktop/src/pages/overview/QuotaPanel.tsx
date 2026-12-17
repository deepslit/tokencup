import type { QuotaView, QuotaWindow } from "@tokencup/contract";
import { ArrowUpRight, Flame } from "lucide-react";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { Card } from "@/components/ui/Card";
import { Skeleton } from "@/components/ui/misc";
import { VendorMark } from "@/components/ui/VendorMark";
import { useProviders, useSettings } from "@/data/queries";
import { accountId, accountName, displayNames, isLiveAccount, lastUsedOf, orderAccounts, preferLoggedIn, splitMain, vendorMeta, vendorOf } from "@/lib/accounts";
import { Ring } from "@/components/ui/Ring";
import { useNow } from "@/hooks";
import { ago, clock, countdown, usd, when } from "@/lib/format";
import { tuned } from "@/lib/tone";

export {
  earliestRunOut,
  earliestRunOutTone,
  forecastFor,
  isPerModel,
  overviewSubs,
  poolOf,
  runsOutAt,
  useScopeLabel,
  useWindowLabel,
  windowTone,
  type FlatWindow,
  type OverviewSub,
} from "@/lib/quotaWindows";
import { compareLeft, isOut, leftOf, leftShown, markColor } from "@/lib/quotaLeft";
import { overviewSubs, runsOutAt, useScopeLabel, useWindowLabel, windowTone, type FlatWindow } from "@/lib/quotaWindows";

/**
 * "按现在速度 16:40 用完" — renders nothing when the window lasts until its reset. `tone` (windowTone): the tension
 * colour of that window; calm ink while it has plenty.
 */
export function ForecastLine({ at, now, tone = null, className }: { at: number | null; now: number; tone?: string | null; className?: string }) {
  const { t } = useTranslation();
  if (at == null) return null;
  return (
    <span className={className} style={{ color: tone ?? "var(--ink-3)" }}>
      <Flame size={11} className="mr-1 inline -translate-y-px" />
      {t("quota.hitsAt", { time: at - now < 86400_000 ? clock(at) : when(at, now) })}
    </span>
  );
}

/**
 * Overview quota card. Subscriptions first (SUBSCRIPTIONS.md): only pinned + frequent accounts
 * (all when there are none), never hidden or failing ones; the headline is the tightest of those,
 * named "<account> · <window>" ("Claude Max · 5 小时"), never by harness.
 */
export function QuotaPanel({ views, failed }: { views: QuotaView[] | undefined; failed: boolean }) {
  const { t } = useTranslation();
  // countdowns show minutes at best: one tick a minute
  const now = useNow(60_000);
  const minute = Math.floor(now / 60_000);
  const windowLabel = useWindowLabel();
  const scopeLabel = useScopeLabel();
  // the pool in front of both bars: "Gemini · 5 小时"
  const label = (w: QuotaWindow) => (w.scope ? `${scopeLabel(w.scope)} · ${windowLabel(w, { bare: true })}` : windowLabel(w));
  // "Opus 每周", "Fable 每周"
  const alertLabel = (w: QuotaWindow) =>
    w.kind === "other" ? `${w.label.replace(/\s*weekly$/i, "")} ${t("quota.kinds.weekly")}` : windowLabel({ ...w, scope: null });
  const settings = useSettings().data;
  const providers = useProviders().data;
  const { subs, names } = useMemo(() => {
    const at = minute * 60_000;
    // Include balance-only accounts. Otherwise apply the same login and visibility rules as the widget.
    const shown = orderAccounts(views ?? []).filter((v) => isLiveAccount(v, settings, at));
    const main = preferLoggedIn(splitMain(shown).main);
    return {
      subs: overviewSubs(main, at),
      names: displayNames(preferLoggedIn(views ?? []), settings, providers, t("quotas.inUse"), (v) => t("quotas.signedOut", { time: ago(lastUsedOf(v), at) })),
    };
  }, [views, settings, providers, t, minute]);
  const nameOf = (v: QuotaView) => names.get(accountId(v.snapshot)) ?? accountName(v.snapshot, settings, providers, v.aliases);
  const top = subs.flatMap((s) => s.slots).sort((a, b) => compareLeft(a.win, b.win))[0];
  const topSub = top && subs.find((s) => s.slots.includes(top));
  const ordered = topSub ? [topSub, ...subs.filter((s) => s !== topSub)] : subs;
  const heading = (v: QuotaView) => (
    <div className="flex items-center gap-2">
      <VendorMark vendor={vendorOf(v)} size={17} />
      <span className="min-w-0 text-[13px] font-semibold text-ink [overflow-wrap:anywhere]" title={nameOf(v)}>{nameOf(v)}</span>
    </div>
  );
  let row = 0;
  return (
    <Card eager index={1} className="tc-quota-card min-w-0" padded={false}>
      <div className="p-5">
        <header className="mb-3 flex items-center justify-between gap-2">
          <h2 className="font-display text-[16px] font-semibold tracking-tight text-ink">{t("overview.quotaLeft")}</h2>
          <Link to="/quotas" className="inline-flex h-8 shrink-0 items-center gap-1 rounded-full bg-sunken px-3 text-[12px] text-ink-2 hover:bg-hairline-2 hover:text-ink">
            {t("overview.allQuotas")} <ArrowUpRight size={13} />
          </Link>
        </header>
        {views === undefined && !failed ? (
          <div className="flex flex-col gap-3">
            <Skeleton className="h-28" />
            <Skeleton className="h-8" />
            <Skeleton className="h-8" />
          </div>
        ) : !subs.length ? (
          <div className="rounded-2xl bg-sunken px-4 py-6 text-[13px] leading-relaxed text-ink-2">
            {failed ? t("pageStatus.readFailed") : t("overview.quotaEmpty")}
          </div>
        ) : (
          <ul className="divide-y divide-hairline-2">
            {ordered.map((s) => {
              const featured = top && s === topSub;
              const name = nameOf(s.view);
              const rest = s.slots.filter((f) => f !== top);
              return (
                <li key={accountId(s.view.snapshot)} className="tc-quota-sub py-3 first:pt-0 last:pb-0">
                  {featured ? (
                    <div className="mb-2 flex items-center gap-4">
                      <Ring value={leftOf(top.win)} size={108} stroke={10} ticks color={markColor(leftOf(top.win), toneOf(top))}
                        label={t("quota.leftAria", { name: `${name} · ${label(top.win)}`, n: leftShown(top.win) })}>
                        <div className="num text-[28px] font-medium leading-none text-ink" style={{ color: windowTone(top.win) ?? undefined }}>
                          {leftShown(top.win)}<span className="pl-unit">%</span>
                        </div>
                      </Ring>
                      <div className="min-w-0 flex-1 text-[12px]">
                        {heading(s.view)}
                        <div className="mt-1 text-ink-2 [overflow-wrap:anywhere]">{label(top.win)}</div>
                        {top.win.resetsAtMs != null && s.reset === top && (
                          <div className="num mt-1 font-medium text-ink-2">{t("quota.resetsIn", { time: countdown(top.win.resetsAtMs - now) })}</div>
                        )}
                        {!s.view.lastError && !isOut(top.win) && (
                          <>
                            <ForecastLine at={runsOutAt(top.forecast)} now={now} tone={windowTone(top.win)} className="mt-1 block" />
                            {top.forecast && (
                              <div className="num mt-0.5 text-ink-3" title={t("quota.rateHint")}>{t("quota.rate", { rate: top.forecast.ratePctPerHour.toFixed(1) })}</div>
                            )}
                          </>
                        )}
                      </div>
                    </div>
                  ) : (
                    <div className="mb-1 flex items-center justify-between gap-2">
                      {heading(s.view)}
                      {s.balance != null && <span className="num shrink-0 text-[13px] font-medium text-ink-2">{t("overview.balance", { amount: usd(s.balance) })}</span>}
                    </div>
                  )}
                  {s.view.lastError && <p className="my-1 text-[12px] text-warn">{t("quotas.stale", { time: ago(s.view.snapshot.fetchedMs, now) })}</p>}
                  {rest.map((f) => (
                    <QuotaRow key={`${f.win.kind}:${f.win.label}`} f={f} now={now} i={row++} name={name} label={label(f.win)} reset={f === s.reset} />
                  ))}
                  {s.alert && <AlertLine w={s.alert} label={alertLabel(s.alert)} className="mt-1" />}
                </li>
              );
            })}
          </ul>
        )}
      </div>
    </Card>
  );
}

/** A per-model limit that really blocks that model: "Opus 每周 5%" (what is left), one small red line. */
function AlertLine({ w, label, className = "" }: { w: QuotaWindow; label: string; className?: string }) {
  return (
    <span className={`tc-quota-alert num block text-[11.5px] text-[var(--bad)] ${className}`}>
      {label} {leftShown(w)}%
    </span>
  );
}

/** A quota mark's own colour (its vendor's); lib/quotaLeft markColor swaps in the tension colour once low. */
const toneOf = (f: FlatWindow) => vendorMeta(vendorOf(f.view)).color;

/**
 * "<name> · <window>  ▬▬▬──  41%  ⟳3d4h": the bar's lit part and the number are what is left; the reset only on the
 * subscription's one reset window (`reset`, lib/quotaLeft resetToShow).
 */
function QuotaRow({ f, now, i, name, label, reset }: { f: FlatWindow; now: number; i: number; name: string; label: string; reset: boolean }) {
  const { t } = useTranslation();
  const left = leftOf(f.win);
  const tone = windowTone(f.win);
  const warn = tone != null && !isOut(f.win) && runsOutAt(f.forecast) != null;
  const c = tuned(toneOf(f));
  const description = t("quota.leftAria", { name: `${name} · ${label}`, n: leftShown(f.win) });
  const until = reset && f.win.resetsAtMs != null ? countdown(f.win.resetsAtMs - now) : null;
  const resetText = until ? t("quota.resetsIn", { time: until }) : "";
  return (
    <div className="tc-quota-row grid grid-cols-[minmax(56px,1.3fr)_minmax(44px,1fr)_42px_minmax(76px,auto)] items-center gap-2 py-[3px] text-[12px]"
      title={[description, resetText].filter(Boolean).join(" · ")}>
      <span className="min-w-0 text-ink-2 [overflow-wrap:anywhere]">
        {label} {warn && !f.view.lastError && <Flame size={12} className="inline" style={{ color: tone ?? undefined }} />}
      </span>
      <span className="relative h-[5px] overflow-hidden rounded-full" style={{ background: `color-mix(in oklab, ${c} 16%, transparent)` }}
        role="meter" aria-label={`${name} · ${label}`} aria-valuenow={leftShown(f.win)} aria-valuemin={0} aria-valuemax={100} aria-valuetext={description}>
        <span className="pl-bar-fill pl-bar-in absolute inset-0 rounded-full" style={{ background: tone ?? c, transform: `translateX(${left - 100}%)`, animationDelay: `${100 + Math.min(i, 8) * 40}ms` }} />
      </span>
      <span aria-hidden className="num text-right text-[14px] font-medium leading-[18px] text-ink" style={{ color: tone ?? undefined }}>
        {leftShown(f.win)}<span className="pl-unit pl-unit-sm">%</span>
      </span>
      <span className="num text-right text-[11.5px] whitespace-nowrap text-ink-2">
        {until && <><span aria-hidden>⟳ {until}</span><span className="sr-only">{resetText}</span></>}
      </span>
    </div>
  );
}
