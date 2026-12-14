import type { SeriesBucket, TimeRange, UsagePoint } from "@tokencup/contract";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { StackedBars, type StackSeries } from "@/components/charts/Bars";
import type { TipContent, TipRow } from "@/components/charts/bucketTip";
import { EmptyState } from "@/components/ui/EmptyState";
import { Skeleton } from "@/components/ui/misc";
import { Segmented } from "@/components/ui/Segmented";
import { useSeries } from "@/data/queries";
import { shortModel, tokens, usd } from "@/lib/format";
import { modelCats } from "@/lib/palette";
import { useScope } from "@/lib/subscriptionView";
import {
  bucketTitle,
  nowIndex,
  tokensOf,
  xLabeler,
} from "../overview/standard/buckets";
import { BarChart3 } from "lucide-react";

type Bucket = Exclude<SeriesBucket, "auto">;
type Metric = "cost" | "tokens";

/**
 * 钱花在哪: cost (or tokens) per model over the page's range, stacked, in the `auto` bucket (hour ≤ 2 days, day ≤ 90
 * days, else week). One get_series call grouped by model (top 8 by cost + other, which sum to the totals), in the
 * page's subscription / device scope. The vendor / harness chips do not apply, so the stack sums to the totals.
 */
export function CostByModel({ range }: { range: TimeRange }) {
  const { t } = useTranslation();
  const scope = useScope();
  const { data } = useSeries(range, { groupBy: "model", scope });
  const [metric, setMetric] = useState<Metric>("cost");

  const view = useMemo(() => {
    if (!data) return null;
    const bucket = data.bucket as Bucket;
    const val = metric === "cost" ? (p: UsagePoint) => p.costUsd : tokensOf;
    const groups = data.groups?.length
      ? data.groups
      : [{ key: "all", label: t("common.cost"), points: data.points }];
    const colors = modelCats(groups.map((g) => g.key));
    const stacks: StackSeries[] = groups.map((g, k) => ({
      key: g.key,
      label:
        g.key === "other"
          ? t("std.other")
          : g.key === "all"
            ? g.label
            : shortModel(g.label),
      color: colors[k],
      values: g.points.map(val),
    }));
    const sums = stacks.map((s) => s.values.reduce((a, v) => a + v, 0));
    const nowIdx = nowIndex(data.points, bucket, Date.now());
    return {
      bucket,
      val,
      stacks,
      sums,
      nowIdx,
      xLabel: xLabeler(data.points, bucket, nowIdx, t("std.now")),
    };
  }, [data, metric, t]);

  const fmt = (v: number) =>
    metric === "cost"
      ? usd(v, { decimals: v >= 10 || v === 0 ? 0 : 2 })
      : tokens(v);

  if (data === undefined)
    return <Skeleton className="h-[340px] rounded-[16px]" />;
  if (data === null || !view)
    return (
      <EmptyState icon={<BarChart3 size={16} />} text={t("models.noSeries")} />
    );
  if (!view.sums.some((s) => s > 0))
    return (
      <EmptyState icon={<BarChart3 size={16} />} text={t("models.noCost")} />
    );

  const tip = (i: number): TipContent => {
    const rows: TipRow[] = view.stacks
      .map((s) => ({ color: s.color, label: s.label, v: s.values[i] ?? 0 }))
      .filter((r) => r.v > 0)
      .sort((a, b) => b.v - a.v)
      .slice(0, 6)
      .map((r) => ({ color: r.color, label: r.label, value: fmt(r.v) }));
    rows.push({
      label: t("std.total"),
      value: fmt(view.val(data.points[i])),
      muted: true,
    });
    return { title: bucketTitle(data.points[i].startMs, view.bucket), rows };
  };

  return (
    <div>
      <StackedBars
        series={view.stacks}
        height={280}
        nowIdx={view.nowIdx}
        xLabel={view.xLabel}
        yLabel={fmt}
        tip={tip}
      />
      <div className="mt-3 flex items-start gap-3">
        <ul className="flex min-w-0 flex-1 flex-wrap gap-x-4 gap-y-1.5 text-[11.5px]">
          {view.stacks.map((s, k) =>
            view.sums[k] > 0 ? (
              <li key={s.key} className="flex items-center gap-1.5">
                <span
                  className="size-2 shrink-0 rounded-full"
                  style={{ background: s.color }}
                />
                <span className="font-mono text-ink-2">{s.label}</span>
                <span className="num text-ink-3">{fmt(view.sums[k])}</span>
              </li>
            ) : null,
          )}
        </ul>
        <Segmented
          size="sm"
          value={metric}
          onChange={setMetric}
          options={[
            { value: "cost", label: t("common.cost") },
            { value: "tokens", label: t("common.tokens") },
          ]}
        />
      </div>
    </div>
  );
}
