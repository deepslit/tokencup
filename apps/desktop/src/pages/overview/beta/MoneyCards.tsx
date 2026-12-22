import { reportDate } from "../../../lib/reportTime.ts";
import type { DeviceScope, Overview, SeriesBucket, UsagePoint, UsageSeries } from "@tokencup/contract";
import { memo, useMemo, useRef, useState, type CSSProperties } from "react";
import { useTranslation } from "react-i18next";
import { StackedBars, type StackSeries } from "@/components/charts/Bars";
import type { TipContent, TipRow } from "@/components/charts/bucketTip";
import { Segmented } from "@/components/ui/Segmented";
import { CostNote, mixNote } from "@/components/ui/Cost";
import { withinRange } from "@/lib/periodComparison";
import { useLiveStats, useSeries } from "@/data/queries";
import { budgetStatus, costKind, mixOfSum } from "@/lib/price";
import { useWindowActive } from "@/hooks";
import { int, locale, shortModel, tokens, usd } from "@/lib/format";
import { modelCats } from "@/lib/palette";
import { DAY, lastDays, startOfDay, type RangeKey } from "@/lib/range";
import { bucketTitle, changePct, nowIndex, previousSoFar, tokensOf, xLabeler } from "../standard/buckets";
import { BxCard, CardSkeleton, Legend, Money, Rich, TokenBig, upDown, useCellTip, useRangeName, type Light } from "./parts";

type Bucket = Exclude<SeriesBucket, "auto">;
type T = ReturnType<typeof useTranslation>["t"];

const L_COST: Light = { at: "100% 0%", hp: "45% 60%" };
const L_TOK: Light = { at: "100% 100%", hp: "45% 40%" };
const L_CACHE: Light = { at: "0% 100%", at2: "100% 0%", hp: "50% 45%" };
const L_HEAT: Light = { at: "0% 0%", at2: "100% 120%", hp: "55% 55%" };

/** "14 点" / "12月3日 周三" / "12/1 – 12/7": a bucket named in a sentence. */
export function whenOf(t: T, startMs: number, bucket: Bucket): string {
  if (bucket === "hour") return t("beta.at.hour", { h: reportDate(startMs).getHours() });
  if (bucket === "day") return reportDate(startMs).toLocaleDateString(locale(), { month: "short", day: "numeric", weekday: "short" });
  return bucketTitle(startMs, bucket);
}

/** X labels for the Beta bars: hours as 0 点 · 6 · 12 · 18 (now is marked above the bar), else the standard ones. */
function xLabelOf(t: T, points: UsagePoint[], bucket: Bucket) {
  if (bucket !== "hour") return xLabeler(points, bucket, null, "");
  return (i: number) => {
    const h = reportDate(points[i].startMs).getHours();
    return h % 6 ? null : h === 0 ? t("beta.at.hour", { h: 0 }) : String(h);
  };
}

/** The comparison's period: "比昨天这个时候" while today runs, "比上一段这个时候" while another range runs, else "比上一段". */
function vsOf(t: T, rangeKey: RangeKey, running: boolean) {
  return running ? (rangeKey === "today" ? t("beta.vs.yesterdayNow") : t("beta.vs.prevNow")) : t("beta.vs.prev");
}

/** "多 $2.65（+12%）" / "少 8%" with its tone. */
function diffText(t: T, cur: number, prev: number, fmt?: (v: number) => string) {
  const p = changePct(cur, prev);
  if (p == null) return { text: t("beta.vs.noBase"), cls: undefined };
  const d = cur - prev;
  if (Math.abs(p) < 0.5) return { text: t("beta.vs.same"), cls: undefined };
  const pp = `${d > 0 ? "+" : "-"}${Math.round(Math.abs(p))}%`;
  const v = fmt ? `${fmt(Math.abs(d))}（${pp}）` : pp.replace(/^[+-]/, "");
  return { text: t(d > 0 ? "beta.vs.more" : "beta.vs.less", { v }), cls: upDown(d) };
}

/* ---------- 今天花了多少 ---------- */

export const BxCostCard = memo(function BxCostCard({ series, overview, byModel, rangeKey, live: useLive, budget }: { budget?: number | null; series: UsageSeries | undefined; overview: Overview | undefined; byModel: UsageSeries | null | undefined; rangeKey: RangeKey; live: boolean }) {
  const { t } = useTranslation();
  const isToday = rangeKey === "today";
  const active = useWindowActive();
  const live = useLiveStats(isToday && active && useLive);
  const rangeName = useRangeName(rangeKey);
  const view = useMemo(() => {
    if (!series) return null;
    const s = series;
    const bucket = s.bucket as Bucket;
    const now = Date.now();
    const nowIdx = nowIndex(s.points, bucket, now);
    const values = s.points.map((p) => p.costUsd);
    const last = nowIdx ?? values.length - 1;
    let pk = -1;
    for (let i = 0; i <= last; i++) if (values[i] > 0 && (pk < 0 || values[i] > values[pk])) pk = i;
    const marks: { i: number; label: string; strong?: boolean }[] = [];
    if (pk >= 0) marks.push({ i: pk, label: pk === nowIdx ? `${t("std.now")} · ${t("beta.cost.peak", { v: usd(values[pk]) })}` : t("beta.cost.peak", { v: usd(values[pk]) }), strong: pk === nowIdx });
    // the now label only where it does not run into the peak's
    if (nowIdx != null && pk !== nowIdx && (pk < 0 || Math.abs(pk - nowIdx) > 2)) marks.push({ i: nowIdx, label: t("std.now"), strong: true });
    // the model that cost most in the peak bucket
    let top: { label: string; share: number } | null = null;
    const g = byModel?.groups?.filter((x) => x.key !== "other");
    if (pk >= 0 && g?.length) {
      const best = g.reduce((a, b) => ((b.points[pk]?.costUsd ?? 0) > (a.points[pk]?.costUsd ?? 0) ? b : a));
      const v = best.points[pk]?.costUsd ?? 0;
      if (v > 0) top = { label: shortModel(best.label), share: v / values[pk] };
    }
    return {
      bucket,
      nowIdx,
      pk,
      top,
      prev: previousSoFar(s, now, (p) => p.costUsd, overview?.range.toMs),
      stacks: [{ key: "cost", label: t("beta.cost.series"), color: "var(--c)", values }] as StackSeries[],
      ghost: (s.previousPoints ?? []).map((p) => p.costUsd),
      xLabel: xLabelOf(t, s.points, bucket),
      marks,
    };
  }, [series, byModel, t, overview?.range.toMs]);
  if (!series || !view) return <CardSkeleton span={6} role="cost" light={L_COST} />;
  const now = isToday && useLive && overview && live.data && withinRange(live.data.tsMs, overview.range) ? live.data : undefined;
  const cost = now ? now.todayCostUsd : series.totals.costUsd;
  // 0.29.0: the part without a listed price; nothing priced at all is 无价格, never $0
  const mix = mixOfSum(cost, now ?? overview ?? {});
  const over = isToday && budgetStatus(cost, budget, costKind(mix))?.over;
  const diff = diffText(t, cost, view.prev ?? series.previous.costUsd, (v) => usd(v, { decimals: 2 }));
  const unit = t(`beta.unit.${view.bucket}`);
  const tip = (i: number): TipContent => {
    const p = series.points[i];
    const rows: TipRow[] = [];
    const g = byModel?.groups;
    if (g?.length) {
      const colors = modelCats(g.map((x) => x.key));
      g.map((x, k) => ({ color: colors[k], label: x.key === "other" ? t("std.other") : shortModel(x.label), v: x.points[i]?.costUsd ?? 0 }))
        .filter((r) => r.v > 0)
        .sort((a, b) => b.v - a.v)
        .slice(0, 4)
        .forEach((r) => rows.push({ color: r.color, label: r.label, value: usd(r.v) }));
      rows.push({ label: t("std.total"), value: usd(p.costUsd), muted: true });
    } else rows.push({ color: "var(--c)", label: t("beta.cost.series"), value: usd(p.costUsd) });
    const prev = series.previousPoints?.[i];
    if (prev) rows.push({ label: isToday ? t("beta.cost.yesterday") : t("std.previous"), value: usd(prev.costUsd), muted: true });
    return { title: bucketTitle(p.startMs, view.bucket), rows };
  };
  return (
    <BxCard
      role="cost"
      span={6}
      light={L_COST}
      q={isToday ? t("beta.cost.q") : t("beta.cost.qRange")}
      scope={`${rangeName} · ${t(`beta.by.${view.bucket}`)}`}
      foot={
        view.pk < 0 ? (
          t("beta.cost.footNone")
        ) : (
          <Rich
            text={
              view.top
                ? t("beta.cost.foot", { when: whenOf(t, series.points[view.pk].startMs, view.bucket), unit, model: view.top.label, p: Math.round(view.top.share * 100) })
                : t("beta.cost.footPeak", { when: whenOf(t, series.points[view.pk].startMs, view.bucket), v: usd(series.points[view.pk].costUsd) })
            }
          />
        )
      }
    >
      {costKind(mix) === "none" ? <div className="bx-big text-ink-3">{t("prices.none")}</div> : <Money v={cost} style={over ? { color: "var(--bad)" } : undefined} />}
      <div className="bx-delta" title={view.prev != null ? t("overview.vsHint") : undefined}>
        {over && <strong className="text-[var(--bad)]">{t("overview.over")} · </strong>}
        {costKind(mix) !== "none" && <>{view.prev != null && "≈ "}{vsOf(t, rangeKey, view.prev != null)} <b className={diff.cls}>{diff.text}</b>{" · "}</>}
        {t("beta.cost.reqTok", { r: int(series.totals.requests), k: tokens(tokensOf({ ...series.points[0], tokens: series.totals.tokens })) })}
        {mixNote(t, mix) && " · "}
        <CostNote mix={mix} />
      </div>
      <StackedBars className="mt-4" series={view.stacks} ghost={view.ghost} height={132} nowIdx={view.nowIdx} nowColor="var(--bx-hi)" xLabel={view.xLabel} yLabel={(v) => usd(v, { decimals: v >= 10 || v === 0 ? 0 : 2 })} marks={view.marks} tip={tip} />
      <div className="bx-ends">
        <Legend items={[{ color: "var(--c)", label: isToday ? t("beta.cost.today") : t("beta.cost.thisRange") }, { color: "", label: isToday ? t("beta.cost.yesterday") : t("std.previous"), dashed: true }]} />
      </div>
    </BxCard>
  );
});

/* ---------- 每小时用了多少 Token ---------- */

/** Token types, bottom of the stack first, as tints of the card's colour. */
const TYPES = [
  { key: "cacheRead", color: "color-mix(in oklab, var(--c) 28%, var(--bx-base))", of: (p: UsagePoint) => p.tokens.cacheRead },
  { key: "cacheWrite", color: "color-mix(in oklab, var(--c) 55%, var(--bx-base))", of: (p: UsagePoint) => p.tokens.cacheWrite + p.tokens.cacheWrite1h },
  { key: "input", color: "color-mix(in oklab, var(--c) 80%, var(--bx-base))", of: (p: UsagePoint) => p.tokens.input },
  { key: "output", color: "var(--c)", of: (p: UsagePoint) => p.tokens.output },
] as const;

type Group = "type" | "model";

export const BxTokCard = memo(function BxTokCard({ series, byModel, rangeKey }: { series: UsageSeries | undefined; byModel: UsageSeries | null | undefined; rangeKey: RangeKey }) {
  const { t } = useTranslation();
  const [group, setGroup] = useState<Group>("type");
  const src = group === "model" && byModel?.groups ? byModel : series;
  const view = useMemo(() => {
    if (!series || !src) return null;
    const bucket = src.bucket as Bucket;
    const nowIdx = nowIndex(src.points, bucket, Date.now());
    const colors = modelCats(src.groups?.map((g) => g.key) ?? []);
    const stacks: StackSeries[] =
      group === "model" && src.groups
        ? src.groups.map((g, i) => ({ key: g.key, label: g.key === "other" ? t("std.other") : shortModel(g.label), color: colors[i], values: g.points.map(tokensOf) }))
        : TYPES.map((x) => ({ key: x.key, label: t(`std.tok.types.${x.key}`), color: x.color, values: src.points.map(x.of) }));
    const sums = stacks.map((s) => s.values.reduce((a, b) => a + b, 0));
    const total = tokensOf({ ...series.points[0], tokens: series.totals.tokens });
    return { bucket, nowIdx, stacks, sums, total, xLabel: xLabelOf(t, src.points, bucket), marks: nowIdx != null ? [{ i: nowIdx, label: t("std.now"), strong: true }] : [] };
  }, [series, src, group, t]);
  const rangeName = useRangeName(rangeKey);
  if (!series || !view) return <CardSkeleton span={8} role="tok" light={L_TOK} />;
  const tk = series.totals.tokens;
  const paid = tk.input + tk.output + tk.cacheWrite + tk.cacheWrite1h;
  const elapsed = previousSoFar(series, Date.now(), tokensOf);
  const prev = elapsed ?? tokensOf({ ...series.points[0], tokens: series.previous.tokens });
  const diff = diffText(t, view.total, prev);
  const tip = (i: number): TipContent | null => {
    const rows: TipRow[] = view.stacks
      .map((s) => ({ color: s.color, label: s.label, v: s.values[i] ?? 0 }))
      .filter((r) => r.v > 0)
      .sort((a, b) => b.v - a.v)
      .map((r) => ({ color: r.color, label: r.label, value: tokens(r.v) }));
    rows.push({ label: t("std.total"), value: tokens(view.stacks.reduce((n, s) => n + (s.values[i] ?? 0), 0)), muted: true });
    return { title: bucketTitle(src!.points[i].startMs, view.bucket), rows };
  };
  let foot: string;
  if (group === "model" && view.stacks.length) {
    const k = view.sums.indexOf(Math.max(...view.sums));
    foot = t("beta.tok.footModel", { model: view.stacks[k].label, p: Math.round((view.sums[k] / (view.total || 1)) * 100) });
  } else {
    const p = Math.round((tk.cacheRead / (view.total || 1)) * 100);
    foot = view.total === 0 ? t("beta.tok.footNone") : p >= 50 ? t("beta.tok.footCache", { p }) : t("beta.tok.footFull", { p });
  }
  return (
    <BxCard
      role="tok"
      span={8}
      light={L_TOK}
      q={t(`beta.tok.q.${view.bucket}`)}
      scope={
        <span className="flex items-center gap-2">
          <span className="bx-scope">{rangeName}</span>
          <Segmented<Group> size="sm" value={group} onChange={setGroup} options={(["type", "model"] as const).map((v) => ({ value: v, label: t(`beta.tok.group.${v}`) }))} />
        </span>
      }
      foot={<Rich text={foot} />}
    >
      <TokenBig v={view.total} />
      <div className="bx-delta" title={elapsed != null ? t("overview.vsHint") : undefined}>
        {elapsed != null && "≈ "}{vsOf(t, rangeKey, elapsed != null)} <b>{diff.text}</b>
        {" · "}
        <Rich text={t("beta.tok.paid", { v: tokens(paid) })} />
      </div>
      <div className="mt-3.5 mb-2.5">
        <Legend items={view.stacks.map((s, k) => ({ color: s.color, label: s.label, value: tokens(view.sums[k]) })).reverse()} />
      </div>
      <StackedBars series={view.stacks} height={190} nowIdx={view.nowIdx} xLabel={view.xLabel} yLabel={(v) => tokens(v)} marks={view.marks} tip={tip} />
    </BxCard>
  );
});

/* ---------- 缓存帮你省了多少 ---------- */

export const BxCacheCard = memo(function BxCacheCard({ series, overview, rangeKey }: { series: UsageSeries | undefined; overview: Overview | undefined; rangeKey: RangeKey }) {
  const { t } = useTranslation();
  const rangeName = useRangeName(rangeKey);
  if (!series) return <CardSkeleton span={4} role="tok" light={L_CACHE} />;
  const hit = series.totals.cacheHitRate;
  const prevHit = series.previous.cacheHitRate;
  const saved = overview?.cacheSavingsUsd ?? null;
  const p = hit ?? 0;
  let foot = "";
  if (hit != null && prevHit != null) {
    const d = (hit - prevHit) * 100;
    const when = rangeKey === "today" ? t("beta.cache.yesterday") : t("beta.cache.previous");
    foot = Math.abs(d) < 0.1 ? t("beta.cache.footSame", { when }) : t(d > 0 ? "beta.cache.footUp" : "beta.cache.footDown", { when, v: Math.abs(d).toFixed(1) });
  }
  foot += t("beta.cache.footTtl");
  return (
    <BxCard role="tok" span={4} light={L_CACHE} q={t("beta.cache.q")} scope={rangeName} foot={<Rich text={foot} />}>
      <div className="mt-4 flex items-center gap-5">
        <div className="relative size-[128px] shrink-0">
          <span
            className="ccp-ring-arc absolute inset-0 rounded-full"
            style={
              {
                "--ring-l": p,
                background: "conic-gradient(var(--c) calc(var(--ring-l) * 1turn), var(--bx-track) 0)",
                mask: "radial-gradient(closest-side, transparent calc(100% - 11px), #000 calc(100% - 10.4px), #000 calc(100% - .6px), transparent)",
              } as CSSProperties
            }
          />
          <span className="absolute inset-0 flex flex-col items-center justify-center">
            <span className="num font-display text-[26px] leading-none text-ink">{hit == null ? "—" : `${(hit * 100).toFixed(1)}%`}</span>
            <span className="mt-1.5 text-[11px] text-ink-2">{t("beta.cache.hit")}</span>
          </span>
        </div>
        <div className="min-w-0">
          <div className="text-[12px] text-ink-2">{t("beta.cache.saved")}</div>
          {saved == null ? <div className="bx-big mt-1 text-[32px]">—</div> : <Money v={saved} className="mt-1" style={{ fontSize: 32 }} />}
          {saved != null && <div className="bx-delta mt-1.5">{t("beta.cache.without", { v: usd(series.totals.costUsd + saved) })}</div>}
        </div>
      </div>
    </BxCard>
  );
});

/* ---------- 一周里什么时候最花钱 ---------- */

export const BxHeatCard = memo(function BxHeatCard({ scope }: { scope: DeviceScope | null }) {
  const { t } = useTranslation();
  const day0 = startOfDay(Date.now());
  const range = useMemo(() => lastDays(7, day0), [day0]);
  const s = useSeries(range, { bucket: "hour", scope }).data;
  const host = useRef<HTMLDivElement>(null);
  const view = useMemo(() => {
    if (!s) return null;
    const now = Date.now();
    const cells = s.points.map((p, k) => ({ k, p, d: Math.round((startOfDay(p.startMs) - range.fromMs) / DAY), h: reportDate(p.startMs).getHours(), fut: p.startMs > now, cur: p.startMs <= now && now < p.startMs + 3600_000 }));
    const max = Math.max(...s.points.map((p) => p.costUsd), 0);
    const total = s.points.reduce((a, p) => a + p.costUsd, 0);
    const best = cells.reduce<(typeof cells)[number] | null>((a, c) => (c.p.costUsd > (a?.p.costUsd ?? 0) ? c : a), null);
    // the busiest 4-hour stretch of the day over the week
    const byHour = Array.from({ length: 24 }, (_, h) => cells.filter((c) => c.h === h).reduce((a, c) => a + c.p.costUsd, 0));
    let w = 0;
    for (let h = 1; h <= 20; h++) if (byHour.slice(h, h + 4).reduce((a, b) => a + b, 0) > byHour.slice(w, w + 4).reduce((a, b) => a + b, 0)) w = h;
    const wShare = total > 0 ? byHour.slice(w, w + 4).reduce((a, b) => a + b, 0) / total : 0;
    const days = Array.from({ length: 7 }, (_, d) => reportDate(range.fromMs + d * DAY + 12 * 3600_000).toLocaleDateString(locale(), { weekday: "narrow" }));
    const grid: ((typeof cells)[number] | undefined)[] = [];
    for (const c of cells) if (c.d >= 0 && c.d < 7) grid[c.d * 24 + c.h] = c;
    return { cells, grid, max, total, best, w, wShare, days };
  }, [s, range]);
  const tipRef = useCellTip(host, (k) => {
    const c = view?.cells[k];
    if (!c || c.fut) return null;
    const d = reportDate(c.p.startMs);
    return {
      title: `${d.toLocaleDateString(locale(), { month: "short", day: "numeric", weekday: "short" })} ${bucketTitle(c.p.startMs, "hour")}`,
      rows: [
        { color: "var(--c)", label: t("beta.cost.series"), value: usd(c.p.costUsd) },
        { label: `${tokens(tokensOf(c.p))} tok · ${int(c.p.requests)} ${t("std.kpi.req")}`, value: "", muted: true },
      ],
    };
  });
  if (!view) return <CardSkeleton span={6} role="cost" light={L_HEAT} />;
  const fill = (c: (typeof view.cells)[number]) => {
    if (c.fut) return { background: "transparent", boxShadow: "inset 0 0 0 1px var(--bx-track)" };
    if (c.cur) return { background: "var(--bx-hi)" };
    const v = view.max > 0 ? c.p.costUsd / view.max : 0;
    return { background: v < 0.04 ? "var(--bx-track)" : `color-mix(in oklab, var(--c) ${Math.round(18 + v * 82)}%, transparent)` };
  };
  const foot =
    view.total <= 0 || !view.best
      ? t("beta.heat.footNone")
      : t("beta.heat.foot", {
          when: `${reportDate(view.best.p.startMs).toLocaleDateString(locale(), { weekday: "short" })} ${t("beta.at.hour", { h: view.best.h })}`,
          v: usd(view.best.p.costUsd),
          from: view.w,
          to: view.w + 4,
          p: Math.round(view.wShare * 100),
        });
  return (
    <BxCard role="cost" span={6} light={L_HEAT} q={t("beta.heat.q")} scope={t("beta.heat.scope")} foot={<Rich text={foot} />}>
      <div ref={host} className="relative mt-4">
        <div className="bx-cells grid items-center gap-[3px]" style={{ gridTemplateColumns: "20px repeat(24, minmax(0, 1fr))" }}>
          {view.days.map((d, di) => [
            <span key={`d${di}`} className="bx-meta">
              {d}
            </span>,
            ...Array.from({ length: 24 }, (_, h) => {
              const c = view.grid[di * 24 + h];
              return c ? <i key={`${di}-${h}`} data-k={c.k} className="block aspect-square rounded-[3px]" style={fill(c)} /> : <i key={`${di}-${h}`} className="block aspect-square" />;
            }),
          ])}
        </div>
        <div className="bx-meta mt-1.5 grid" style={{ gridTemplateColumns: "20px repeat(4, minmax(0, 1fr))" }}>
          <span />
          <span>{t("beta.at.hour", { h: 0 })}</span>
          <span>6</span>
          <span>12</span>
          <span>18</span>
        </div>
        <div ref={tipRef} role="tooltip" className="ccp-tip" />
      </div>
    </BxCard>
  );
});
