import { reportDate } from "../../lib/reportTime.ts";
import type { Harness, ModelStats, TimeRange } from "@tokencup/contract";
import { autoBucket, DAY, type RangeKey } from "@/lib/range";
import { useScope } from "@/lib/subscriptionView";
import type { QuotaShare } from "@tokencup/contract";
import { ShareChips, ShareHead, sharesOf, useShareView, type ShareView } from "@/components/quota/QuotaShare";
import { BillingModel } from "@/components/ui/BillingModel";
import { TierSummary } from "./TierSummary";
import { QuotaWeightsCard } from "./QuotaWeights";
import { ArrowDown, ArrowUp, ChevronRight, Database, Gauge, Search, ThumbsUp, Zap } from "lucide-react";
import { Fragment, memo, useCallback, useDeferredValue, useMemo, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { PageHeader } from "@/components/layout/PageHeader";
import { Card, CardHeader } from "@/components/ui/Card";
import { Chip, TextField, Toggle } from "@/components/ui/form";
import { HarnessLogo, HarnessStack } from "@/components/ui/HarnessLogo";
import { Skeleton } from "@/components/ui/misc";
import { RangePicker } from "@/components/ui/RangePicker";
import { Segmented } from "@/components/ui/Segmented";
import { useModelStats, useQuotaShares } from "@/data/queries";
import { DeviceFilter } from "@/components/ui/DeviceFilter";
import { SubscriptionChip } from "@/components/ui/SubscriptionFilter";
import { useRange } from "@/hooks/useRange";
import { cn } from "@/lib/cn";
import { int, pct, shortModel, totalTokens, usd } from "@/lib/format";
import { HARNESS, modelColor } from "@/lib/harness";
import { groupModels, VENDOR_NAME, VENDORS, vendorOf, type ModelGroup, type Vendor } from "@/lib/modelFamily";
import { SpeedVsUsual, usualRange } from "./SpeedVsUsual";
import { CostByModel } from "./CostByModel";
import { countModels } from "@/lib/modelTier";
import { bestCache, pricedPerM, rankCompare } from "@/lib/modelRank";
import { EmptyState } from "@/components/ui/EmptyState";
import { tuned } from "@/lib/tone";
import { Cost } from "@/components/ui/Cost";
import { Units } from "@/components/ui/Units";
import { TokenTotal } from "@/components/ui/TokenTotal";
import { mixOfRows, type CostMix } from "@/lib/price";
import { useRouteReady } from "@/perf/marks";

type SortKey = "tokens" | "requests" | "ttft" | "tps" | "costPerM" | "cache" | "error" | "thumbs" | "cost";

/** Sort values; null (no data, or no price) always sorts last. */
const getters: Record<SortKey, (m: ModelStats) => number | null> = {
  tokens: (m) => totalTokens(m.tokens),
  requests: (m) => m.requests,
  ttft: (m) => m.p50TtftMs || null,
  tps: (m) => m.outputTokensPerSec || null,
  costPerM: pricedPerM,
  cache: (m) => m.cacheHitRate,
  error: (m) => m.errorRate,
  thumbs: (m) => m.thumbsUpRate ?? null,
  cost: (m) => m.costUsd,
};

/** The chart card's views. 每次会话 returns with the B61 contract; until then only views that work. */
const CHARTS = ["cost", "speed"] as const;
type ChartKind = (typeof CHARTS)[number];
const CHART_KEY = "tokencup.models.chart";
const readChart = (): ChartKind => {
  try {
    const v = localStorage.getItem(CHART_KEY);
    return (CHARTS as readonly string[]).includes(v ?? "") ? (v as ChartKind) : "speed";
  } catch {
    return "speed";
  }
};
const THRESHOLDS = ["0", "10", "50", "200"] as const;

export function ModelsPage() {
  const { t } = useTranslation();
  const rs = useRange("30d");
  const scope = useScope();
  const { data } = useModelStats(rs.range, scope);
  // 额度 per model (0.27.0): a column next to the $, and the quota-weight card
  const share = useShareView(useQuotaShares(rs.range, "model", { scope }).data);
  useRouteReady(!!data);

  // filters shared by the chart, the highlights and the table
  const [vendors, setVendors] = useState<Set<Vendor>>(new Set());
  const [harness, setHarness] = useState<Harness | null>(null);
  const [minReq, setMinReq] = useState<(typeof THRESHOLDS)[number]>("10");
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [chart, setChartState] = useState<ChartKind>(readChart);
  const setChart = (c: ChartKind) => {
    setChartState(c);
    try {
      localStorage.setItem(CHART_KEY, c);
    } catch {
      /* private mode */
    }
  };
  const toggleFamily = useCallback((f: string) => setExpanded((s) => toggled(s, f)), []);

  /** vendor / harness filters, shared by the chart, the highlights and the table */
  const keep = useCallback(
    (m: ModelStats) => (vendors.size === 0 || vendors.has(vendorOf(m.model))) && (!harness || m.harness === harness),
    [vendors, harness],
  );

  const present = useMemo(() => {
    const v = new Map<Vendor, number>();
    const h = new Map<Harness, number>();
    for (const m of data ?? []) {
      v.set(vendorOf(m.model), (v.get(vendorOf(m.model)) ?? 0) + m.requests);
      h.set(m.harness, (h.get(m.harness) ?? 0) + m.requests);
    }
    return { vendors: VENDORS.filter((x) => v.has(x)), harnesses: [...h.entries()].sort((a, b) => b[1] - a[1]).map(([x]) => x) };
  }, [data]);

  /** Families after vendor / harness filters, with the request threshold applied per family. */
  const selected = useMemo(() => (data ?? []).filter(keep), [data, keep]);
  const families = useMemo(() => {
    return groupModels(selected, true)
      .filter((g) => g.stats.requests >= Number(minReq))
      .sort((a, b) => b.stats.requests - a.stats.requests);
  }, [selected, minReq]);


  const best = useMemo(() => {
    if (!families.length) return null;
    // only models that have the value: a harness without timing data (Codex before B21) shows "—", never 0
    const by = (has: (m: ModelStats) => boolean, f: (m: ModelStats) => number) =>
      families.filter((g) => has(g.stats)).sort((a, b) => f(b.stats) - f(a.stats))[0] ?? null;
    return {
      fast: by((m) => (m.outputTokensPerSec ?? 0) > 0, (m) => m.outputTokensPerSec ?? 0),
      quick: by((m) => m.p50TtftMs != null && m.p50TtftMs > 0, (m) => -(m.p50TtftMs ?? Infinity)),
      // $/M output was mostly the list price, and picked free models at $0.00
      cache: bestCache(families, (g) => g.stats),
      liked: by((m) => m.thumbsUpRate != null, (m) => m.thumbsUpRate ?? -1),
    };
  }, [families]);

  const toggleVendor = (v: Vendor) => setVendors((s) => toggled(s, v));

  return (
    <div className="px-2 pb-6">
      <PageHeader title={t("nav.models")} subtitle={t("models.subtitle")}>
        <SubscriptionChip />
        <DeviceFilter />
        <RangePicker state={rs} />
      </PageHeader>

      {/* filters */}
      <div className="mb-4 flex flex-wrap items-center gap-x-5 gap-y-2 px-1">
        <FilterGroup label={t("models.vendor")}>
          <Chip active={vendors.size === 0} onClick={() => setVendors(new Set())}>
            {t("models.all")}
          </Chip>
          {present.vendors.map((v) => (
            <Chip key={v} active={vendors.has(v)} onClick={() => toggleVendor(v)}>
              {v === "other" ? t("models.otherVendor") : VENDOR_NAME[v]}
            </Chip>
          ))}
        </FilterGroup>
        <FilterGroup label={t("models.harness")}>
          <Chip active={harness === null} onClick={() => setHarness(null)}>
            {t("models.all")}
          </Chip>
          {present.harnesses.map((h) => (
            <Chip key={h} active={harness === h} icon={<HarnessLogo harness={h} size={16} />} onClick={() => setHarness(harness === h ? null : h)}>
              {HARNESS[h].short}
            </Chip>
          ))}
        </FilterGroup>
        <FilterGroup label={t("models.minReq")}>
          <Segmented size="sm" value={minReq} onChange={(v) => setMinReq(v === minReq ? "0" : v)} options={THRESHOLDS.map((v) => ({ value: v, label: v === "0" ? t("models.minReqAll") : `≥ ${v}` }))} />
        </FilterGroup>
      </div>

      <div className="grid grid-cols-12 gap-4">
        <Card eager index={0} className="col-span-12 xl:col-span-8" glow={[{ tone: "violet", className: "-top-28 left-1/3", size: 360 }]}>
          <CardHeader
            hud={t(`models.charts.${chart}.hud`, { range: rangeLabel(t, rs.key, rs.range), by: t(`beta.by.${autoBucket(rs.range)}`), days: Math.round((usualRange(rs.range).toMs - usualRange(rs.range).fromMs) / DAY) })}
            title={t(`models.charts.${chart}.title`)}
            extra={<Segmented size="sm" value={chart} onChange={setChart} options={CHARTS.map((c) => ({ value: c, label: t(`models.charts.${c}.tab`) }))} />}
          />
          {chart === "speed" ? <SpeedVsUsual range={rs.range} keep={keep} /> : <><CostByModel range={rs.range} />{(vendors.size > 0 || harness != null) && <p className="mt-2 text-[12px] text-ink-3">{t("tier.allUsage")}</p>}</>}
        </Card>

        <div className="col-span-12 grid grid-cols-2 gap-4 xl:col-span-4 xl:grid-cols-1">
          {best ? (
            <>
              <Highlight index={1} icon={<Zap size={14} />} label={t("models.tps")} g={best.fast} value={best.fast ? `${Math.round(best.fast.stats.outputTokensPerSec ?? 0)} tok/s` : "—"} tone="cyan" est={best.fast?.stats.timingEstimated} />
              <Highlight index={2} icon={<Gauge size={14} />} label={t("models.ttft")} g={best.quick} value={best.quick ? `${((best.quick.stats.p50TtftMs ?? 0) / 1000).toFixed(2)} s` : "—"} tone="violet" est={best.quick?.stats.timingEstimated} />
              <Highlight index={3} icon={<Database size={14} />} label={t("models.cacheTop")} g={best.cache} value={best.cache ? pct(best.cache.stats.cacheHitRate) : "—"} tone="amber" />
              <Highlight index={4} icon={<ThumbsUp size={14} />} label={t("models.thumbsUp")} g={best.liked} value={best.liked ? pct(best.liked.stats.thumbsUpRate ?? 0) : "—"} tone="coral" />
            </>
          ) : data ? (
            <div className="col-span-full"><NoMatch text={t("models.noMatch")} /></div>
          ) : (
            [0, 1, 2, 3].map((i) => <Skeleton key={i} className="h-[78px] rounded-[var(--radius-card)]" />)
          )}
          <QuotaWeightsCard view={share} index={5} />
        </div>

        <TierSummary rows={selected} />
        <Leaderboard families={families} share={harness ? null : share} total={data ? countModels(data.map((m) => m.model)) : undefined} expanded={expanded} onToggle={toggleFamily} />
      </div>
    </div>
  );
}

/** "近 7 天" for a preset; the dates ("12/1–12/9") for a custom range. */
function rangeLabel(t: ReturnType<typeof useTranslation>["t"], key: RangeKey, r: TimeRange): string {
  if (key !== "custom") return t(`beta.range.${key}`);
  const md = (ms: number) => `${reportDate(ms).getMonth() + 1}/${reportDate(ms).getDate()}`;
  return `${md(r.fromMs)}–${md(r.toMs - 1)}`;
}

/** A copy of `s` with `x` flipped. Never mutate `s`: StrictMode runs updaters twice, and a mutated set re-adds what was just removed. */
function toggled<T>(s: Set<T>, x: T): Set<T> {
  const next = new Set(s);
  if (!next.delete(x)) next.add(x);
  return next;
}

function FilterGroup({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      <span className="hud mr-1">{label}</span>
      {children}
    </div>
  );
}

function Leaderboard({ families, share, total, expanded, onToggle }: { families: ModelGroup[]; share: ShareView | null; total: number | undefined; expanded: Set<string>; onToggle: (f: string) => void }) {
  const { t } = useTranslation();
  const [sort, setSort] = useState<{ key: SortKey; desc: boolean }>({ key: "requests", desc: true });
  const [search, setSearch] = useState("");
  const q = useDeferredValue(search.trim().toLowerCase());
  const [byFamily, setByFamily] = useState(true);

  const rows = useMemo(() => {
    const groups = byFamily ? families : groupModels(families.flatMap((f) => f.rows), false);
    const g = getters[sort.key];
    return groups
      .filter((x) => !q || [x.key, ...x.variants].some((v) => v.toLowerCase().includes(q) || shortModel(v).toLowerCase().includes(q)))
      .sort((a, b) => rankCompare(g(a.stats), g(b.stats), sort.desc));
  }, [families, byFamily, q, sort]);
  const modelCount = countModels(rows.flatMap((r) => r.variants));

  const cols: [SortKey, string][] = [
    ["tokens", t("overview.tokens")],
    ["requests", t("common.requests")],
    ["ttft", t("models.ttft")],
    ["tps", t("models.tps")],
    ["costPerM", t("models.costPerM")],
    ["cache", t("models.cacheHit")],
    ["error", t("models.errorRate")],
    ["thumbs", t("models.thumbsUp")],
    ["cost", t("common.cost")],
  ];

  return (
    <Card index={5} className="col-span-12" padded={false}>
      <div className="flex flex-wrap items-center justify-between gap-3 px-5 pt-5 pb-2">
        <div>
          <div className="hud">{t("models.leaderboard")}</div>
          <h2 className="font-display text-[15px] font-medium text-ink">{total == null ? "…" : t("models.shown", { shown: modelCount, total })}</h2>
        </div>
        <div className="flex flex-wrap items-center gap-4">
          <label className="flex items-center gap-2 text-[12px] text-ink-2">
            {t("models.byFamily")}
            <Toggle checked={byFamily} onChange={setByFamily} label={t("models.byFamily")} />
          </label>
          <TextField aria-label={t("models.search")} className="w-[220px]" icon={<Search size={14} />} placeholder={t("models.search")} value={search} onChange={(e) => setSearch(e.target.value)} />
          <span className="text-[11.5px] text-ink-3">≈ {t("models.estimatedHint")}</span>
        </div>
      </div>
      <div className="overflow-x-auto px-2 pb-3" tabIndex={0} role="region" aria-label={t("models.leaderboard")}>
        <table className="w-full min-w-[880px] border-separate border-spacing-0 text-[12.5px]">
          <thead>
            <tr className={"whitespace-nowrap text-left text-[11px] text-ink-3"}>
              <th className="sticky left-0 z-10 rounded-l-[14px] bg-surface-strong px-3 py-2 font-medium">{t("models.model")}</th>
              {cols.map(([k, label]) => (
                <th key={k} aria-sort={sort.key === k ? (sort.desc ? "descending" : "ascending") : undefined} className="px-3 py-2 text-right font-medium">
                  <button type="button" onClick={() => setSort((s) => ({ key: k, desc: s.key === k ? !s.desc : !["ttft", "costPerM", "error"].includes(k) }))} className={cn("inline-flex items-center gap-1 hover:text-ink", sort.key === k && "text-ink")}>
                    {label}
                    {sort.key === k && (sort.desc ? <ArrowDown size={11} /> : <ArrowUp size={11} />)}
                  </button>
                </th>
              ))}
              {share && <ShareHead className="px-3 py-2 text-right font-medium" />}
            </tr>
          </thead>
          <tbody>
            {rows.map((g, i) => {
              const canExpand = byFamily && g.variants.length > 1;
              const open = canExpand && expanded.has(g.key);
              return (
                <Fragment key={g.key}>
                  <Row
                    rank={i + 1}
                    name={g.key}
                    harnesses={g.harnesses}
                    m={g.stats}
                    mix={mixOfRows(g.rows)}
                    share={share}
                    shares={sharesOf(share, g.variants)}
                    sub={canExpand ? t("models.variants", { n: g.variants.length }) : null}
                    expand={canExpand ? { open, onToggle: () => onToggle(g.key) } : null}
                  />
                  {open &&
                    groupModels(g.rows, false)
                      .sort((a, b) => b.stats.requests - a.stats.requests)
                      .map((v) => <Row key={v.key} variant name={v.key} harnesses={v.harnesses} m={v.stats} mix={mixOfRows(v.rows)} share={share} shares={sharesOf(share, v.variants)} />)}
                </Fragment>
              );
            })}
          </tbody>
        </table>
        {rows.length === 0 && total != null && <NoMatch text={t("models.noMatch")} />}
      </div>
    </Card>
  );
}

const Row = memo(function Row({
  rank,
  name,
  harnesses,
  m,
  mix,
  sub,
  expand,
  variant,
  share,
  shares,
}: {
  share: ShareView | null;
  /** this row's shares per pool (a family adds its variants, per pool) */
  shares: QuotaShare[] | undefined;
  rank?: number;
  name: string;
  harnesses: Harness[];
  m: ModelStats;
  /** where this row's price comes from (0.29.0) */
  mix: CostMix;
  sub?: string | null;
  expand?: { open: boolean; onToggle: () => void } | null;
  variant?: boolean;
}) {
  const { t } = useTranslation();
  const tps = m.outputTokensPerSec ?? 0;
  const tpsP = Math.min(100, (tps / 220) * 100);
  return (
    <tr className={cn("group", variant && "text-[12px]")}>
      <td className="sticky left-0 z-[1] rounded-l-[14px] bg-surface-strong px-3 py-2.5">
        <span className={cn("flex items-center gap-2.5", variant && "pl-10")}>
          {!variant && <span className="num w-4 text-[11px] text-ink-4">{rank}</span>}
          <HarnessStack harnesses={harnesses} size={variant ? 16 : 20} />
          <span className="size-2 shrink-0 rounded-full" style={{ background: tuned(modelColor(name)) }} />
          <BillingModel full model={name} className={cn("max-w-[275px] font-mono", variant ? "text-ink-2" : "text-ink")} />
          {expand && (
            <button type="button" aria-expanded={expand.open} aria-label={`${name} · ${sub ?? t("models.byFamily")}`} onClick={expand.onToggle} className="inline-flex items-center gap-0.5 rounded-full px-1.5 py-0.5 text-[11px] text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink">
              <ChevronRight size={12} className={cn("transition-transform duration-200", expand.open && "rotate-90")} />
              {sub}
            </button>
          )}
        </span>
      </td>
      <Td><TokenTotal counts={m.tokens} /></Td>
      <Td>{int(m.requests)}</Td>
      <Td est={m.timingEstimated}>
        <Units text={m.p50TtftMs ? `${(m.p50TtftMs / 1000).toFixed(2)}s` : "—"} />
      </Td>
      <Td est={m.timingEstimated}>
        {/* tinted track + transform fill (no width); the number keeps a fixed width so bars line up */}
        <span className="inline-flex items-center gap-2.5">
          <span className="relative h-1 w-14 overflow-hidden rounded-full bg-[color-mix(in_oklab,var(--cyan)_16%,transparent)]">
            {tps > 0 && <span className="pl-bar-fill pl-bar-in absolute inset-0 rounded-full bg-[var(--cyan)]" style={{ transform: `translateX(${tpsP - 100}%)` }} />}
          </span>
          <span className="inline-block w-7 text-right">{tps ? Math.round(tps) : <span className="text-ink-4">—</span>}</span>
        </span>
      </Td>
      <Td>
        <Units text={pricedPerM(m) != null ? usd(m.costPerMOutput ?? 0) : "—"} />
      </Td>
      <Td>
        <Units text={pct(m.cacheHitRate)} />
      </Td>
      <Td className={m.errorRate > 0.015 ? "text-bad" : undefined}>
        <Units text={pct(m.errorRate, 1)} />
      </Td>
      <Td>
        <Units text={m.thumbsUpRate != null ? pct(m.thumbsUpRate) : "—"} />
      </Td>
      <Td last={!share}>
        <Cost mix={mix} units />
      </Td>
      {share && (
        <Td last className="text-ink-2">
          <ShareChips view={share} shares={shares} />
        </Td>
      )}
    </tr>
  );
});

/** The shared empty state (icon in a soft disc + one line). */
function NoMatch({ text }: { text: string }) {
  return <EmptyState icon={<Search size={16} />} text={text} />;
}

function Td({ children, est, last, className }: { children: ReactNode; est?: boolean; last?: boolean; className?: string }) {
  // "≈" and the value never split over two lines
  return (
    <td className={cn("num px-3 py-2.5 text-right text-ink group-hover:bg-[var(--hairline-2)]", last && "rounded-r-[14px]", "whitespace-nowrap", className)}>
      {est && <span className="mr-0.5 text-ink-4">≈</span>}
      {children}
    </td>
  );
}

function Highlight({ index, icon, label, g, value, tone, est }: { index: number; icon: ReactNode; label: string; g: ModelGroup | null; value: string; tone: "cyan" | "violet" | "amber" | "coral"; est?: boolean }) {
  return (
    <Card index={index} className="!p-4" glow={[{ tone, className: "-right-12 -top-16", size: 180 }]}>
      <div className="flex items-center gap-1.5 text-[11.5px] text-ink-3">
        {icon}
        {label}
      </div>
      <div className="mt-2 flex items-end justify-between gap-2">
        <span className="flex min-w-0 items-center gap-2">
          {g && <HarnessStack harnesses={g.harnesses} size={22} />}
          {g ? <BillingModel model={g.key} className="font-mono text-[13px] text-ink" /> : <span className="text-[13px] text-ink-4">—</span>}
        </span>
        <span className="num shrink-0 text-[20px] font-light text-ink">
          {g && est && <span className="mr-0.5 text-ink-4">≈</span>}
          <Units text={value} lg />
        </span>
      </div>
    </Card>
  );
}
