import { reportDate } from "../../lib/reportTime.ts";
import type { DeviceScope, Overview, SeriesPoint, UsageSeries } from "@tokencup/contract";
import { useMemo, useState, type CSSProperties } from "react";
import { bucketKey, extrapolatedHint, fmtShare, isReady, poolLabel, topPool, useShareView } from "@/components/quota/QuotaShare";
import { Select } from "@/components/ui/Select";
import { Segmented } from "@/components/ui/Segmented";
import { useTranslation } from "react-i18next";
import { AreaChart } from "@/components/charts/AreaChart";
import { Card } from "@/components/ui/Card";
import { CostNote } from "@/components/ui/Cost";
import { budgetStatus, costKind, mixOfSum } from "@/lib/price";
import { Delta, LiveDot, Skeleton, Stat } from "@/components/ui/misc";
import { RollingNumber } from "@/components/ui/RollingNumber";
import { int, pct, tokens, totalTokens, usd } from "@/lib/format";
import { changePct, hourlyCoverage, previousSoFar, withinRange } from "@/lib/periodComparison";
import { isHourly, type RangeKey } from "@/lib/range";
import { useLiveStats, useQuotaShares, useSettings } from "@/data/queries";
import { usePanelActive } from "@/hooks";

export function Hero({ data, series, rangeKey, live: useLive = true, scope = null }: { data: Overview | undefined; series: UsageSeries | undefined; rangeKey: RangeKey; live?: boolean; scope?: DeviceScope | null }) {
  const { t, i18n } = useTranslation();
  const [observe, active] = usePanelActive();
  const isToday = rangeKey === "today";
  const live = useLiveStats(isToday && active && useLive);
  const settings = useSettings();
  // 美元 / 额度 (0.27.0): the chart can plot one pool's share per bucket instead of $; never summed across pools
  const [mode, setMode] = useState<"usd" | "quota">("usd");
  const [pick, setPick] = useState<string | null>(null);
  const shareRange = data?.range ?? { fromMs: 0, toMs: 0 };
  const shares = useQuotaShares(shareRange, data && isHourly(data.range) ? "hour" : "day", { scope, enabled: !!data });
  const view = useShareView(shares.data);
  const pool = useMemo(() => {
    const selected = pick && view?.pools.get(pick);
    return selected && isReady(selected) ? selected : topPool(view);
  }, [pick, view]);

  if (!data) return <HeroSkeleton />;

  const now = isToday && useLive && live.data && withinRange(live.data.tsMs, data.range) ? live.data : undefined;
  const cost = now ? now.todayCostUsd : data.costUsd;
  // 0.29.0: which part of it is estimated or has no price; nothing priced at all is 无价格, never $0
  const mix = mixOfSum(cost, now ?? data);
  const at = Date.now();
  const priorCost = series && previousSoFar(series, at, (p) => p.costUsd, data.range.toMs);
  const priorTokens = series && previousSoFar(series, at, (p) => totalTokens(p.tokens), data.range.toMs);
  const costChange = priorCost == null ? data.vsPrevious?.costPct : changePct(cost, priorCost);
  const tokenChange = priorTokens == null ? data.vsPrevious?.tokensPct : changePct(totalTokens(data.tokens), priorTokens);
  const comparison = priorCost == null ? t("common.vsPrevious") : t(isToday ? "common.vsYesterday" : "overview.vsElapsed");
  const hourly = isHourly(data.range);
  const budget = isToday && !scope ? budgetStatus(cost, settings.data?.budgetDailyUsd, costKind(mix)) : null;
  const zh = i18n.language.startsWith("zh");

  const formatX = (ms: number, i: number) => {
    const d = reportDate(ms);
    if (hourly) return d.getHours() % 3 === 0 ? String(d.getHours()).padStart(2, "0") : null;
    const n = data.series.length;
    const every = Math.max(1, Math.ceil(n / 7));
    return i % every === 0 || i === n - 1 ? `${d.getMonth() + 1}/${d.getDate()}` : null;
  };

  const coverage = hourlyCoverage(data);
  const quota = coverage !== "missing" && mode === "quota" && !!view && !!pool;
  const shareOf = (ms: number) => view?.rows.get(bucketKey(ms, hourly))?.find((s) => s.poolId === pool?.id);
  const shareAt = (ms: number) => shareOf(ms)?.percent ?? 0;
  // 推算 (extrapolated, before the pool's first quota reading) is drawn dashed: everything up to the last such bucket
  let lastEx = -1;
  if (quota) data.series.forEach((p, i) => shareOf(p.tsMs)?.extrapolated && (lastEx = i));
  const dashedBefore = lastEx < 0 ? null : (data.series[lastEx + 1]?.tsMs ?? Number.POSITIVE_INFINITY);
  const quotaTip = (p: SeriesPoint) => {
    const d = reportDate(p.tsMs);
    const s = shareOf(p.tsMs);
    const v = s?.percent ?? 0;
    return (
      <div className="w-[150px]">
        <div className="text-[11px] text-ink-3">{hourly ? `${String(d.getHours()).padStart(2, "0")}:00` : `${d.getMonth() + 1}/${d.getDate()}`}</div>
        <div className="num mt-0.5 text-[16px] text-ink">{v > 0 ? fmtShare(v) : "—"}</div>
        <div className="truncate text-[11px] text-ink-3">{poolLabel(t, pool ?? undefined)}</div>
        {s?.extrapolated && <div className="mt-0.5 text-[11px] text-ink-4">{extrapolatedHint(t, pool ?? undefined)}</div>}
      </div>
    );
  };

  const tip = (p: SeriesPoint) => {
    const d = reportDate(p.tsMs);
    const head = hourly
      ? `${String(d.getHours()).padStart(2, "0")}:00 – ${String(reportDate(p.tsMs + 3600_000).getHours()).padStart(2, "0")}:00`
      : d.toLocaleDateString(zh ? "zh-CN" : "en-US", { month: "short", day: "numeric", weekday: "short" });
    return (
      <div className="w-[130px]">
        <div className="text-[11px] text-ink-3">{head}</div>
        <div className="num mt-0.5 text-[16px] text-ink">{usd(p.costUsd)}</div>
        <div className="num text-[11px] text-ink-3">
          {t("overview.chartPoint", { tokens: tokens(p.tokens), requests: int(p.requests) })}
        </div>
      </div>
    );
  };

  const unpriced = costKind(mix) === "none";
  const peak = data.series.reduce<SeriesPoint | null>((best, p) =>
    p.tsMs <= at && p.costUsd > (best?.costUsd ?? 0) ? p : best, null);
  const peakTime = peak && reportDate(peak.tsMs);
  const peakLabel = peak && peakTime ? t("overview.peak", {
    at: hourly ? `${String(peakTime.getHours()).padStart(2, "0")}:00` : `${peakTime.getMonth() + 1}/${peakTime.getDate()}`,
    cost: usd(peak.costUsd, { compact: true }),
  }) : null;
  const exactCost = usd(cost, { decimals: 2 });
  const available = budget ? "100cqw - clamp(134px, 28cqw, 176px) - 66px" : "100cqw - 54px";
  const fits = `calc((${available}) / ${Math.max(1, exactCost.length * 0.6)})`;
  const readyPools = view ? [...view.pools.values()].filter(isReady) : [];

  return (
    <Card index={0} className="tc-hero min-w-0" padded={false}>
      <div className="tc-hero-main" ref={observe}>
        <div className="tc-total flex items-center justify-between gap-3">
          <div className="min-w-0">
            <h2 className="flex items-center gap-2 font-display text-[16px] font-semibold tracking-tight text-ink">
              {now && <LiveDot />}
              {isToday ? t("overview.spendToday") : t("overview.spendRange")}
            </h2>
            <div className="mt-1 flex min-h-14 items-center" style={{ "--tc-money-fit": fits } as CSSProperties}>
              {unpriced ? (
                <span className="text-[32px] font-medium leading-tight text-ink-3" title={t("prices.noneHint")}>{t("prices.none")}</span>
              ) : (
                <RollingNumber value={cost} format={() => exactCost} className="tc-money text-ink" />
              )}
            </div>
          </div>
          {budget && <BudgetMeter spent={cost} budget={budget} />}
        </div>
        <div className="mt-2 mb-4 flex min-h-[22px] flex-wrap items-center gap-x-3 gap-y-1 text-[12px] text-ink-3">
          {!unpriced && costChange != null && (
            <span className="inline-flex items-center gap-1.5" title={priorCost != null ? t("overview.vsHint") : undefined}>
              <Delta pct={costChange} />
              <span>{priorCost != null && "≈ "}{comparison}</span>
            </span>
          )}
          <CostNote mix={mix} className="rounded-md bg-accent-soft px-2 py-0.5 text-accent-ink" />
        </div>
        <div className="tc-kpis">
          <Stat label={t("overview.tokens")} value={tokens(totalTokens(data.tokens))} sub={<Delta pct={tokenChange} className="!px-1.5 !py-0 !text-[11px]" />} />
          <Stat label={t("overview.requests")} value={amount(data.requests)} sub={t("overview.errorRate", { rate: pct(data.errorRate, 1) })} />
          <Stat label={t("overview.cacheHit")} value={pct(data.cacheHitRate, 1)} sub={<span className="text-good" title={usd(data.cacheSavingsUsd)}>{t("overview.cacheSaved", { amount: usd(data.cacheSavingsUsd, { compact: true }) })}</span>} />
          <Stat label={t("common.sessions")} value={amount(data.sessions)} sub={t("overview.projectsCount", { n: int(data.activeProjects) })} />
        </div>
      </div>
      <div className="tc-trend" data-kind={quota ? "quota" : "usd"}>
        <div className="mb-1 flex min-h-[34px] items-center justify-between gap-2 px-2">
          <h3 className="shrink-0 text-[13px] font-semibold text-ink">{hourly ? t("overview.hourly") : t("overview.daily")}</h3>
          {quota && pool ? (
            readyPools.length > 1 ? (
              <Select value={pool.id} label={t("overview.chartPool")} onChange={setPick}
                className="mr-auto min-w-0 max-w-[48%]" trigger="field"
                options={readyPools.map((p) => ({ value: p.id, label: poolLabel(t, p) }))} />
            ) : (
              <span className="mr-auto truncate text-[12px] text-ink-3" title={poolLabel(t, pool)}>{poolLabel(t, pool)}</span>
            )
          ) : coverage === "complete" && peakLabel && !unpriced ? (
            <span className="tc-peak num mr-auto text-[12px] text-ink-3" title={peakLabel}>{peakLabel}</span>
          ) : null}
          {coverage !== "missing" && view && pool && (
            <Segmented size="sm" label={t("overview.chartUnit")} className="shrink-0" value={quota ? "quota" : "usd"} onChange={setMode}
              options={[{ value: "usd", label: t("share.chartUsd") }, { value: "quota", label: t("share.chartQuota") }]} />
          )}
        </div>
        {coverage === "partial" && (
          <p className="mb-2 px-2 text-[12px] text-ink-2">{t("overview.partialHours")}</p>
        )}
        {coverage === "missing" ? (
          <p className="flex min-h-36 items-center justify-center px-4 text-center text-[13px] text-ink-2">{t("overview.missingHours")}</p>
        ) : quota ? (
          <AreaChart
            data={data.series}
            label={`${t("share.chartQuota")} · ${poolLabel(t, pool ?? undefined)}`}
            describe={(p) => fmtShare(shareAt(p.tsMs))}
            height={144}
            fill
            value={(p) => shareAt(p.tsMs)}
            formatX={formatX}
            formatY={(v) => `${v >= 10 ? Math.round(v) : v.toFixed(1)}%`}
            tooltip={quotaTip}
            nowMs={at}
            dashedBefore={dashedBefore}
          />
        ) : unpriced ? (
          <div className="flex min-h-36 items-center px-2 text-[13px] text-ink-3">{t("prices.noneHint")}</div>
        ) : (
          <AreaChart
            data={data.series}
            label={t(isToday ? "overview.spendToday" : "overview.spendRange")}
            describe={(p) => `${usd(p.costUsd)} · ${t("overview.chartPoint", { tokens: int(p.tokens), requests: int(p.requests) })}`}
            height={144}
            fill
            formatX={formatX}
            formatY={(v) => usd(v, { compact: true, decimals: v >= 10 || v === 0 ? 0 : v >= 0.1 ? 1 : 3 })}
            tooltip={tip}
            nowMs={at}
          />
        )}
      </div>
    </Card>
  );
}

function amount(value: number) {
  return value < 100_000 ? int(value) : <span title={int(value)}>{tokens(value)}</span>;
}

function BudgetMeter({ spent, budget: status }: { spent: number; budget: NonNullable<ReturnType<typeof budgetStatus>> }) {
  const { t } = useTranslation();
  const { limit: budget, over, ratio } = status;
  const p = ratio == null ? Number(over) : Math.min(1, ratio);
  const name = t("overview.budget", { amount: usd(budget, { compact: true, decimals: Number.isInteger(budget) ? 0 : 2 }) });
  const percent = ratio == null ? usd(spent, { compact: true }) : pct(ratio);
  const shown = ratio != null && ratio >= 1000 ? `${tokens(ratio)}×` : percent;
  return (
    <div className={`tc-budget${over ? " is-over" : ""}`} role="meter" aria-label={name} aria-valuetext={t("overview.spentPct", { percent }) + (over ? ` · ${t("overview.over")}` : "")}
      aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.round(p * 100)} title={`${usd(spent)} / ${usd(budget)} · ${percent}`}>
      <div className="text-[12px] font-medium text-[#d6dbe1]">{name}</div>
      <div className="num mt-0.5 mb-2 flex flex-wrap items-baseline gap-x-1.5 font-medium">
        <span className="text-[22px] leading-tight [overflow-wrap:anywhere]" style={{ color: over ? "var(--tc-gauge)" : undefined }}>{shown}</span>
        <span className="text-[11.5px] text-[#d6dbe1]">{t(over ? "overview.over" : "overview.used")}</span>
      </div>
      <div className="tc-budget-meter">
        <div className="pl-bar-fill h-full origin-left" style={{ transform: `scaleX(${p})`, background: "var(--tc-gauge)" }} />
      </div>
    </div>
  );
}

function HeroSkeleton() {
  return (
    <Card index={0} className="tc-hero min-w-0" padded={false} aria-busy>
      <div className="tc-hero-main">
        <div className="tc-total flex flex-col justify-center gap-2">
          <Skeleton className="h-4 w-24" />
          <Skeleton className="h-14 w-2/3" />
        </div>
        <Skeleton className="mt-2 mb-4 h-[22px] w-40" />
        <div className="tc-kpis">
          {[0, 1, 2, 3].map((i) => <Skeleton key={i} className="h-[67px]" />)}
        </div>
      </div>
      <div className="tc-trend"><Skeleton className="h-[182px]" /></div>
    </Card>
  );
}
