import type { QuotaModelWeight } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { Scale } from "lucide-react";
import { useTranslation } from "react-i18next";
import { BillingModel } from "@/components/ui/BillingModel";
import { modelIdentity, requestedOnly, splitModelTier } from "@/lib/modelTier";
import { Card } from "@/components/ui/Card";
import { PoolDot, isReady, poolLabel, type ShareView } from "@/components/quota/QuotaShare";
import { useQuotaWeights } from "@/data/queries";
import { shortModel } from "@/lib/format";

/** Quota a Fast request uses, relative to the same request at Standard. A confirmed Fast key has a price of its own,
 * so its weight is no such ratio. */
function timesStandard(t: TFunction, w: QuotaModelWeight, pool: QuotaModelWeight[]): string | null {
  const { base, tier } = splitModelTier(w.model);
  if (!requestedOnly(tier)) return null;
  const standard = pool.find((x) => modelIdentity(x.model) === base && x.confidence !== "default");
  const x = w.confidence === "default" ? w.officialMultiple : w.weight / (standard?.weight ?? 1);
  return x ? t("tier.timesStandard", { x: Number(x.toFixed(2)) }) : null;
}

/** Compare learned weights within a single ready pool, never across subscriptions.
 * A requested tier stays out of headlines because the actual service is unknown.
 */
export function QuotaWeightsCard({ view, index }: { view: ShareView | null; index: number }) {
  const { t } = useTranslation();
  const weights = useQuotaWeights(!!view).data;
  if (!view || !weights?.length) return null;
  const byPool = new Map<string, QuotaModelWeight[]>();
  for (const w of weights) {
    if (!Number.isFinite(w.weight) || w.weight <= 0) continue;
    const group = byPool.get(w.poolId);
    if (group) group.push(w);
    else byPool.set(w.poolId, [w]);
  }
  const lines = [...byPool.entries()]
    .flatMap(([poolId, ws]) => {
      const pool = view.pools.get(poolId);
      if (!pool || !isReady(pool)) return [];
      const sorted = ws.sort((a, b) => b.weight - a.weight);
      const learned = sorted.filter((w) => w.confidence !== "default" && !requestedOnly(splitModelTier(w.model).tier));
      if (learned.length < 2 && !ws.some((w) => splitModelTier(w.model).tier)) return [];
      const a = learned[0];
      const b = learned[learned.length - 1];
      const compare = learned.length >= 2;
      const x = compare ? a.weight / b.weight : 0;
      const conf = !compare ? "default" : [a, b].some((w) => w.confidence === "low") ? "low" : [a, b].some((w) => w.confidence === "medium") ? "medium" : "high";
      return [{ pool, a, b, x, conf, sorted }];
    })
    .sort((p, q) => q.x - p.x);
  if (!lines.length) return null;
  return (
    <Card index={index} className="col-span-2 !p-4 xl:col-span-1" glow={[{ tone: "amber", className: "-right-12 -top-16", size: 180 }]}>
      <div className="flex items-center gap-1.5 text-[11.5px] text-ink-3" title={t("share.weights.hint")}>
        <Scale size={14} />
        {t("share.weights.title")}
      </div>
      <ul className="mt-2 flex flex-col gap-2">
        {lines.map((l) => (
          <li key={l.pool.id} className="text-[12.5px] leading-snug text-ink">
            <span className="inline-flex items-baseline gap-1.5">
              <PoolDot pool={l.pool} />
              <span>
                {!l.x ? poolLabel(t, l.pool) : l.x >= 1.15
                  ? t("share.weights.faster", { pool: poolLabel(t, l.pool), a: shortModel(l.a.model), b: shortModel(l.b.model), x: Number(l.x.toFixed(2)) })
                  : t("share.weights.same", { pool: poolLabel(t, l.pool) })}
              </span>
            </span>
            <span className="ml-3 text-[11px] text-ink-4">{l.x ? t(`share.weights.confidence.${l.conf}`) : t("tier.noEvidence")}</span>
            <details className="mt-1 text-[12px] text-ink-2">
              <summary className="cursor-pointer py-1 hover:text-ink">{t("tier.detail")}</summary>
              <p className="mb-2 text-[11.5px] leading-relaxed text-ink-3">{t("tier.unit")}</p>
              <ul className="max-h-56 space-y-2 overflow-y-auto overscroll-contain pr-1">
                {l.sorted.map((w) => (
                  <li key={w.model} className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
                    <BillingModel model={w.model} full className="max-w-full" />
                    <span className="ml-auto inline-flex items-baseline gap-2">
                      {w.reference && <span className="text-ink-3">{t("tier.reference")}</span>}
                      {w.confidence === "default" && !w.officialMultiple ? (
                        <span className="cursor-help" title={t("tier.noEvidenceHint", { x: Number(w.evidencePercent.toFixed(1)) })}>
                          {t("tier.noEvidence")}
                        </span>
                      ) : (
                        <>
                          <span className="num font-medium text-ink">≈{Number(w.weight.toFixed(2))}×</span>
                          <span className="text-ink-3">
                            {[timesStandard(t, w, l.sorted), w.officialMultiple && w.confidence === "default" ? t("tier.official") : t(`share.weights.confidence.${w.confidence}`)].filter(Boolean).join(" · ")}
                          </span>
                        </>
                      )}
                    </span>
                  </li>
                ))}
              </ul>
            </details>
          </li>
        ))}
      </ul>
    </Card>
  );
}
