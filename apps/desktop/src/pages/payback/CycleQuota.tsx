import type { DeviceScope, Subscription, TimeRange } from "@tokencup/contract";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { extrapolatedHint, fmtShare, isReady, PoolDot, poolLabel, useShareView } from "@/components/quota/QuotaShare";
import { useProjects, useQuotaShares } from "@/data/queries";
import { cn } from "@/lib/cn";

/**
 * One billing cycle's quota split by project (0.28.0, QUOTA-SHARE.md "Where it shows"): per pool of this
 * subscription, the projects that used it, as percent of a weekly window (a cycle spans several, so it adds up past
 * 100 %). Pools are never added together. Hidden without quota share for this subscription.
 */
export function CycleQuota({ sub, range, scope }: { sub: Subscription; range: TimeRange; scope: DeviceScope | null }) {
  const { t } = useTranslation();
  const view = useShareView(useQuotaShares(range, "project", { scope }).data);
  const pools = useMemo(() => (view ? [...view.pools.values()].filter((p) => p.subscriptionId === sub.id && isReady(p)) : []), [view, sub.id]);
  const names = useProjects(range, scope).data;
  const nameOf = useMemo(() => new Map((names ?? []).map((p) => [p.id, p.name])), [names]);
  if (!view || !pools.length) return null;
  const perPool = pools
    .map((p) => {
      const rows = [...view.rows.entries()]
        .map(([key, shares]) => ({ key, s: shares.find((x) => x.poolId === p.id) }))
        .filter((r): r is { key: string; s: NonNullable<typeof r.s> } => !!r.s)
        .sort((a, b) => b.s.percent - a.s.percent);
      return { p, rows };
    })
    .filter((x) => x.rows.length);
  if (!perPool.length) return null;
  return (
    <div className="col-span-12 border-t border-hairline-2 pt-4">
      <div className="hud mb-2" title={t("share.rangeHint")}>
        {t("payback.quotaByProject")}
      </div>
      <div className="grid gap-5 md:grid-cols-2">
        {perPool.map(({ p, rows }) => {
          const top = Math.max(...rows.map((r) => r.s.percent), 1e-9);
          return (
            <div key={p.id} className="min-w-0">
              <div className="mb-1.5 flex items-center gap-1.5 text-[12px] text-ink-2">
                <PoolDot pool={p} />
                {poolLabel(t, p)}
              </div>
              <ul className="flex flex-col gap-1">
                {rows.slice(0, 6).map(({ key, s }) => (
                  <li key={key} className="flex items-center gap-2 text-[12.5px]" title={s.extrapolated ? extrapolatedHint(t, p) : undefined}>
                    <span className="min-w-0 flex-1 truncate text-ink">{nameOf.get(key) ?? key}</span>
                    <span className="h-1 w-24 shrink-0 overflow-hidden rounded-full bg-[var(--ring-track)]">
                      <span className="block h-full rounded-full" style={{ width: `${(s.percent / top) * 100}%`, background: "var(--chart-line)", opacity: s.extrapolated ? 0.5 : 1 }} />
                    </span>
                    <span className={cn("num w-14 text-right text-ink-2", s.extrapolated && "opacity-55")}>{fmtShare(s.percent)}</span>
                  </li>
                ))}
              </ul>
            </div>
          );
        })}
      </div>
    </div>
  );
}
