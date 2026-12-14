import type { TFunction } from "i18next";
import { useTranslation } from "react-i18next";
import { Units } from "@/components/ui/Units";
import { cn } from "@/lib/cn";
import { int, usd } from "@/lib/format";
import { costKind, mixOfSum, type CostMix, type CostSum } from "@/lib/price";

/* Costs that say where their price comes from (0.29.0, docs/design/PRICES.md): never $0 for a missing price. */

/** "按 gpt-6.2-astra 估算，联网查到真实价格后自动更新" */
export const estimateHint = (t: TFunction, from: string | null | undefined) => (from ? t("prices.estimatedFrom", { model: from }) : t("prices.estimatedHint"));

/** "含估算 $1.20 · 3 条无价格"; null when every price is a real one. */
export function mixNote(t: TFunction, m: CostMix): string | null {
  const parts = [m.estimatedUsd > 0 && t("prices.inclEstimated", { v: usd(m.estimatedUsd) }), m.unpriced > 0 && t("prices.unpricedN", { n: int(m.unpriced) })].filter(Boolean);
  return parts.length ? parts.join(" · ") : null;
}

/**
 * A cost in a table: the amount; with a small "估算价" when all of it is estimated, "*" (the note on hover) when part of
 * it is estimated or has no price; "无价格" instead of $0 when nothing has one. `text` formats the amount. The mark
 * stands before the amount, or after it in a left-aligned column (`left`), so the amounts stay in line. `compact`: no room for it, so "*" there too.
 */
export function Cost({ mix, text, units = false, left = false, compact = false }: { mix: CostMix; text?: string; units?: boolean; left?: boolean; compact?: boolean }) {
  const { t } = useTranslation();
  const kind = costKind(mix);
  if (kind === "none")
    return (
      <span className="text-[0.92em] text-ink-4" title={t("prices.noneHint")}>
        {t("prices.none")}
      </span>
    );
  const s = text ?? usd(mix.costUsd);
  const value = units ? <Units text={s} /> : s;
  if (kind === "listed") return <>{value}</>;
  const mark = kind === "estimated" && !compact && <span className="rounded-full border border-hairline-2 px-1.5 text-[10px] leading-[15px] text-ink-3">{t("prices.estimated")}</span>;
  return (
    <span className="relative inline-flex items-baseline gap-1 whitespace-nowrap" title={kind === "estimated" ? estimateHint(t, mix.from) : (mixNote(t, mix) ?? undefined)}>
      {!left && mark}
      <span>{value}</span>
      {left && mark}
      {/* hangs past the amount, so a column of amounts stays in line */}
      {!mark && <span className="absolute left-full pl-px text-ink-3">*</span>}
    </span>
  );
}

/** The cost of a session, project, breakdown or any row with `costUsd` and the 0.29.0 fields, for tight columns. */
export function RowCost({ row, decimals, units = false }: { row: CostSum; decimals?: number; units?: boolean }) {
  return <Cost mix={mixOfSum(row.costUsd, row)} text={usd(row.costUsd, { decimals })} units={units} compact />;
}

/** The quiet note under a big total. Nothing when every price is a real one. */
export function CostNote({ mix, className }: { mix: CostMix; className?: string }) {
  const { t } = useTranslation();
  const note = mixNote(t, mix);
  return note ? (
    <span className={cn("font-medium text-ink-2", className)} title={mix.estimatedUsd > 0 ? t("prices.estimatedHint") : t("prices.noneHint")}>
      {note}
    </span>
  ) : null;
}
