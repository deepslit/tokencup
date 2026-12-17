import { memo } from "react";
import { useTranslation } from "react-i18next";
import { extrapolatedHint, fmtPlusMinus, fmtShare, learningPools, learningText, PoolDot, poolLabel, uncertaintyHint, WeekLine, weekLine, type ShareView } from "@/components/quota/QuotaShare";
import { cn } from "@/lib/cn";
import { harnessMeta } from "@/lib/harness";
import { BxCard, Rich, type Light } from "./parts";

const L_SHARE: Light = { at: "0% 0%", at2: "100% 110%", hp: "55% 45%" };

/**
 * 用掉了多少订阅额度 (0.28.0, QUOTA-SHARE.md): beside the cost card at the same width, the top pool as the big number
 * (as large as the $) with "±", then every other pool on its own line, never added together, and pools still learning
 * their rate with their learning state. Not rendered without quota share.
 */
export const BxShareCard = memo(function BxShareCard({ view, rangeName }: { view: ShareView; rangeName: string }) {
  const { t } = useTranslation();
  const shares = view.rows.get("") ?? [];
  const top = shares[0];
  const topPool = top ? view.pools.get(top.poolId) : undefined;
  const learning = learningPools(view);
  let foot: string | null = null;
  if (top && topPool) {
    foot = t("beta.share.foot", { name: poolLabel(t, topPool), p: fmtShare(top.percent) });
    const week = weekLine(t, topPool);
    if (week) foot += t("beta.share.footWeek", { week });
    foot += t("beta.share.footEnd");
  } else if (learning[0]?.rate.needDays != null) foot = learningText(t, learning[0]);
  const big = top ? fmtShare(top.percent) : null;
  const pm = top ? fmtPlusMinus(topPool, top.percent) : null;
  const scope = view.data.recalculating
    ? <span className="bx-scope" title={t("share.recalculatingHint")}>{rangeName} · {t("share.recalculating")}</span>
    : `${rangeName} · ${t("share.window.weekly")}`;
  return (
    <BxCard role="quota" span={6} light={L_SHARE} q={t("beta.share.q")} scope={scope} foot={foot && <Rich text={foot} />}>
      {top && topPool && big ? (
        <>
          <div className={cn("bx-big", top.extrapolated && "opacity-60")} title={top.extrapolated ? extrapolatedHint(t, topPool) : undefined}>
            {big.replace("%", "")}
            <small>%</small>
            {pm && (
              <small className="ml-1.5 text-ink-4" title={uncertaintyHint(t, topPool)}>
                {pm}
              </small>
            )}
          </div>
          <div className="bx-delta flex items-center gap-1.5">
            <PoolDot pool={topPool} />
            {poolLabel(t, topPool)}
          </div>
          <WeekLine pool={topPool} className="mt-1 inline-block text-[11px] text-ink-4" />
        </>
      ) : (
        <div className="mt-4 text-[12.5px] text-ink-3">{learning.length ? t("share.learning") : t("share.none")}</div>
      )}
      {(shares.length > 1 || learning.length > 0) && (
        <ul className="mt-4 flex flex-col gap-2.5">
          {shares.slice(1).map((s) => {
            const p = view.pools.get(s.poolId);
            if (!p) return null;
            const spm = fmtPlusMinus(p, s.percent);
            return (
              <li key={p.id} className="text-[12.5px]" title={s.extrapolated ? extrapolatedHint(t, p) : (weekLine(t, p) ?? undefined)}>
                <div className="flex items-baseline gap-2">
                  <PoolDot pool={p} />
                  <span className="min-w-0 flex-1 truncate text-ink-2">{poolLabel(t, p)}</span>
                  <span className={cn("num text-ink", s.extrapolated && "opacity-55")}>{fmtShare(s.percent)}</span>
                  {spm && <span className="num text-[11px] text-ink-4">{spm}</span>}
                </div>
                <div className="mt-1 h-[3px] overflow-hidden rounded-full bg-[var(--ring-track)]">
                  <div className="h-full rounded-full" style={{ width: `${Math.min(100, s.percent)}%`, background: harnessMeta(p.harness).color, opacity: s.extrapolated ? 0.5 : 1 }} />
                </div>
              </li>
            );
          })}
          {learning.map((p) => (
              <li key={p.id} className="flex items-baseline gap-2 text-[12.5px]" title={learningText(t, p)}>
                <PoolDot pool={p} />
                <span className="min-w-0 flex-1 truncate text-ink-2">{poolLabel(t, p)}</span>
                <span className="text-[12px] text-ink-4">{t("share.learning")}</span>
              </li>
          ))}
        </ul>
      )}
    </BxCard>
  );
});
