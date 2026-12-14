import type { ModelStats } from "@tokencup/contract";
import { useScope } from "@/lib/subscriptionView";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { HarnessStack } from "@/components/ui/HarnessLogo";
import { Skeleton } from "@/components/ui/misc";
import { cn } from "@/lib/cn";
import { useModelStats } from "@/data/queries";
import { shortModel } from "@/lib/format";
import { groupModels } from "@/lib/modelFamily";
import { useHour } from "@/hooks";
import { BillingModel } from "@/components/ui/BillingModel";
import { DAY, HOUR } from "@/lib/range";

const ROWS = 8;
/** fewer timed requests than this in the last 24 h: too noisy to compare, listed apart in grey */
const MIN_SAMPLES = 5;

/**
 * "比平时快还是慢": per model family, output tok/s over the last 24 h (rolling, so it works just after
 * midnight) against the 7 days before that. Two get_model_stats calls, no new data. The page's vendor /
 * harness filter applies (`keep`). Families with fewer than MIN_SAMPLES requests in the 24 h are listed
 * apart as "样本太少"; a model without speed is left out; no baseline → "之前 7 天没有数据".
 * (`requests` stands in for the sample count: ModelStats has no separate count of timed requests.)
 */
export function SpeedVsUsual({ keep }: { keep: (m: ModelStats) => boolean }) {
  const { t } = useTranslation();
  // hour-stable keys: one fetch per hour per range, not per render
  const hour = useHour();
  const { recent, usual } = useMemo(() => {
    const end = hour + HOUR;
    return { recent: { fromMs: end - DAY, toMs: end }, usual: { fromMs: end - 8 * DAY, toMs: end - DAY } };
  }, [hour]);
  const scope = useScope();
  const now = useModelStats(recent, scope).data;
  const base = useModelStats(usual, scope).data;

  const rows = useMemo(() => {
    if (!now || !base) return null;
    const todayRows = now.filter(keep);
    const usualBy = new Map(groupModels(base.filter(keep), true).map((g) => [g.key, g.stats.outputTokensPerSec]));
    const timed = groupModels(todayRows, true)
      .filter((g) => (g.stats.outputTokensPerSec ?? 0) > 0)
      .sort((a, b) => b.stats.requests - a.stats.requests);
    return {
      used: todayRows.length > 0,
      few: timed.filter((g) => g.stats.requests < MIN_SAMPLES),
      list: timed
        .filter((g) => g.stats.requests >= MIN_SAMPLES)
        .slice(0, ROWS)
        .map((g) => {
          const tps = g.stats.outputTokensPerSec ?? 0;
          const was = usualBy.get(g.key) ?? null;
          return { g, tps, was, delta: was && was > 0 ? tps / was - 1 : null, est: g.stats.timingEstimated };
        }),
    };
  }, [now, base, keep]);

  if (!rows) return <Skeleton className="h-[340px]" />;
  if (rows.list.length === 0 && rows.few.length === 0)
    return <div className="flex h-[340px] items-center justify-center text-[13px] text-ink-3">{rows.used ? t("models.noSpeed") : t("models.noToday")}</div>;

  return (
    <div className="flex min-h-[340px] flex-col">
      <div className="grid grid-cols-[minmax(0,180px)_minmax(0,1fr)_118px] items-center gap-3 px-1 pb-2 text-[11px] text-ink-4">
        <span />
        <span className="flex justify-between">
          <span>← {t("models.slower")}</span>
          <span>{t("models.faster")} →</span>
        </span>
        <span className="text-right">{t("models.todayVsUsual")}</span>
      </div>
      <ul className="flex flex-col gap-1">
        {rows.list.map(({ g, tps, was, delta, est }) => {
          const pct = delta == null ? 0 : Math.round(delta * 100);
          const color = delta == null || pct === 0 ? "var(--ink-3)" : pct > 0 ? "var(--good)" : "var(--bad)";
          // ±50 % fills one side
          const w = delta == null ? 0 : Math.min(1, Math.abs(delta) / 0.5) * 50;
          return (
            <li key={g.key} className="pl-row grid grid-cols-[minmax(0,180px)_minmax(0,1fr)_118px] items-center gap-3 rounded-[12px] px-1 py-1.5 text-[12.5px]">
              <span className="flex min-w-0 items-center gap-2">
                <HarnessStack harnesses={g.harnesses} size={16} />
                <BillingModel model={g.key} className="font-mono text-ink" />
              </span>
              {/* a 6px track, a hairline centre, the bar grows out of the centre once (scaleX): square at the
                 centre, round at the tip, so it reads as "from the usual speed, this far" */}
              <span className="relative h-1.5 rounded-full bg-[var(--hairline-2)]">
                {delta != null && (
                  <span
                    className={cn("pl-grow absolute top-0 h-full", delta >= 0 ? "rounded-r-full" : "rounded-l-full")}
                    style={{
                      width: `${Math.max(w, 1)}%`,
                      left: delta >= 0 ? "50%" : `${50 - Math.max(w, 1)}%`,
                      transformOrigin: delta >= 0 ? "left center" : "right center",
                      background: color,
                    }}
                  />
                )}
                <span className="absolute top-[-4px] bottom-[-4px] left-1/2 w-px bg-[color-mix(in_oklab,var(--ink)_28%,transparent)]" />
              </span>
              <span className="num text-right" title={t("models.vsUsual", { today: Math.round(tps), usual: was != null ? Math.round(was) : "—" })}>
                {delta == null ? (
                  <span className="text-[11.5px] text-ink-4">{t("models.noBaseline")}</span>
                ) : (
                  <>
                    <span style={{ color }}>
                      {`${pct > 0 ? "+" : pct < 0 ? "−" : "±"}${Math.abs(pct)}`}
                      <span className="pl-u-tail !text-current opacity-70">%</span>
                    </span>
                    <span className="ml-1.5 text-[11px] text-ink-3">
                      {est && "≈"}
                      {Math.round(tps)}/{Math.round(was ?? 0)}
                    </span>
                  </>
                )}
              </span>
            </li>
          );
        })}
      </ul>
      {rows.few.length > 0 && (
        <p className="mt-2 px-1 text-[11.5px] leading-relaxed text-ink-4" title={t("models.fewSamplesHint", { n: MIN_SAMPLES })}>
          {t("models.fewSamples", { n: MIN_SAMPLES })}
          {rows.few.map((g) => `${shortModel(g.key)} ${g.stats.requests}`).join(" · ")}
        </p>
      )}
      <p className="mt-auto pt-3 text-[11.5px] text-ink-4">{t("models.speedHint")}</p>
    </div>
  );
}
