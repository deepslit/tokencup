import type { DeviceScope, QuotaShare, QuotaSharePool, TimeRange } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import { Skeleton } from "@/components/ui/misc";
import { Card, CardHeader } from "@/components/ui/Card";
import { extrapolatedHint, fmtShare, learningPools, learningText, uncertaintyHint, useShareView, type SharePool } from "@/components/quota/QuotaShare";
import { useQuotaShares } from "@/data/queries";
import { cn } from "@/lib/cn";
import { harnessMeta } from "@/lib/harness";
import type { RangeKey } from "@/lib/range";

/**
 * "今天用掉的周额度" (0.28.0, QUOTA-SHARE.md "Where it shows"; layout approved by the user 2026-12-10): a full-width row
 * under 今日花费 / 订阅配额, so its height never stretches them. Ready pools as fixed-height tiles, highest first, four
 * to a row and wrapping; pools still learning folded into one line at the bottom. Two pools with the same label get an
 * account tag (useShareView, which also leaves out hidden accounts). Hidden when the backend has no quota share or there are no pools.
 */
export function QuotaShareCard({ range, rangeKey, scope, index = 1 }: { range: TimeRange; rangeKey: RangeKey; scope: DeviceScope | null; index?: number }) {
  const { t } = useTranslation();
  const q = useQuotaShares(range, "total", { scope });
  const view = useShareView(q.data);
  if (q.isLoading) return (
    <Card eager index={index} className="col-span-12" aria-busy>
      <Skeleton className="h-4 w-40" />
      <Skeleton className="mt-5 h-[104px]" />
    </Card>
  );
  if (!view) return null;
  const shares = view.rows.get("") ?? [];
  const learning = learningPools(view);
  const name = (p: SharePool) => (p.tag ? `${p.label}（${p.tag}）` : p.label);
  return (
    <Card eager index={index} className="col-span-12">
      <CardHeader
        hud={t("share.hud")}
        title={<span title={t("share.rangeHint")}>{t("share.titleRange", { range: t(`beta.range.${rangeKey}`) })}</span>}
        extra={
          <span className="text-[11px] text-ink-4" title={view.data.recalculating ? t("share.recalculatingHint") : t("share.rangeHint")}>
            {view.data.recalculating ? t("share.recalculating") : t("share.estimate")}
          </span>
        }
      />
      {shares.length > 0 && (
        <div className="grid grid-cols-[repeat(auto-fill,minmax(min(100%,232px),1fr))] gap-2.5">
          {shares.map((s) => {
            const p = view.pools.get(s.poolId);
            return p ? <Tile key={p.id} t={t} pool={p} s={s} tag={p.tag} /> : null;
          })}
        </div>
      )}
      {learning.length > 0 && (
        <div className={cn("text-[11.5px] text-ink-3", shares.length > 0 && "mt-3 border-t border-hairline-2 pt-2.5")} title={learning.map((p) => `${name(p)}：${learningText(t, p)}`).join("\n")}>
          {learningLine(t, learning.map(name), learning)}
        </div>
      )}
      {!shares.length && !learning.length && <div className="text-[12.5px] text-ink-3">{t("share.none")}</div>}
    </Card>
  );
}

/** Only give a group ETA when it applies to every named pool. */
function learningLine(t: TFunction, names: string[], pools: SharePool[]): string {
  const need = pools.map((p) => p.rate.needDays).filter((d): d is number => d != null);
  const list = names.join(t("share.listSep"));
  return need.length === pools.length && need.length > 0
    ? t("share.learningSome", { n: pools.length, names: list, days: Math.max(1, Math.ceil(Math.max(...need))) })
    : t("share.learningSomeMore", { n: pools.length, names: list });
}

/** "±4" in percentage points (relative uncertainty × percent), the relative number on hover. */
function pm(p: QuotaSharePool, percent: number): string | null {
  const u = p.rate.uncertainty;
  if (u == null || u <= 0) return null;
  const d = percent * u;
  return `±${d < 1 ? d.toFixed(1) : Math.round(d)}`;
}

/** "本周 估 13 · 官 12" (either side alone when the other is missing). */
function weekShort(t: TFunction, p: QuotaSharePool): string | null {
  const est = p.estimatePercentNow;
  const used = p.usedPercentNow;
  const parts = [est != null && t("share.estShort", { v: Math.round(est) }), used != null && t("share.usedShort", { v: Math.round(used) })].filter(Boolean);
  return parts.length ? `${t("share.thisWeek")} ${parts.join(" · ")}` : null;
}

function Tile({ t, pool: p, s, tag }: { t: TFunction; pool: QuotaSharePool; s: QuotaShare; tag: string | undefined }) {
  const color = harnessMeta(p.harness).color;
  const plusMinus = pm(p, s.percent);
  const week = weekShort(t, p);
  const both = p.estimatePercentNow != null && p.usedPercentNow != null;
  return (
    <div className="sunken flex h-[104px] min-w-0 flex-col rounded-[16px] px-3 pt-2.5 pb-2" title={s.extrapolated ? extrapolatedHint(t, p) : undefined}>
      <div className="flex min-w-0 items-center gap-1.5 text-[11.5px] text-ink-3">
        <span className="size-1.5 shrink-0 rounded-full" style={{ background: color }} />
        <span className="truncate">{p.label}</span>
        {tag && <span className="shrink-0 rounded-full border border-hairline-2 px-1.5 text-[10px] leading-[15px] text-ink-3">{tag}</span>}
      </div>
      <div className="mt-1 flex items-baseline gap-1">
        <span className={cn("num text-[26px] leading-none font-light text-ink", s.extrapolated && "opacity-55")}>{fmtShare(s.percent)}</span>
        {plusMinus && (
          <span className="num text-[11px] text-ink-4" title={uncertaintyHint(t, p)}>
            {plusMinus}
          </span>
        )}
      </div>
      <div className="mt-auto h-[3px] overflow-hidden rounded-full bg-[var(--ring-track)]">
        <div className="h-full rounded-full" style={{ width: `${Math.min(100, s.percent)}%`, background: color, opacity: s.extrapolated ? 0.5 : 1 }} />
      </div>
      {week && (
        <div className={cn("mt-1.5 truncate text-[11px] text-ink-4", both && "cursor-help")} title={both ? t("share.gapHint") : undefined}>
          {week}
        </div>
      )}
    </div>
  );
}
