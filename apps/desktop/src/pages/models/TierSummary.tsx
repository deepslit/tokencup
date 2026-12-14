import type { ModelStats } from "@tokencup/contract";
import { ChevronDown } from "lucide-react";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { int } from "@/lib/format";
import { tierCounts } from "@/lib/modelTier";

/** Counts include rare requests even when the ranking hides low-volume rows. */
export function TierSummary({ rows }: { rows: ModelStats[] }) {
  const { t } = useTranslation();
  const counts = useMemo(() => tierCounts(rows), [rows]);
  if (!rows.length) return null;
  const labels = {
    standard: t("tier.standard"), fast: "Fast", ultrafast: "Ultrafast", flex: "Flex", unknown: t("tier.unknown"),
  };
  return (
    <details className="group col-span-12 rounded-[20px] border border-hairline-2 bg-[var(--surface)] text-[12.5px] text-ink-2">
      <summary className="flex cursor-pointer list-none flex-wrap items-center gap-x-5 gap-y-1 rounded-[20px] px-5 py-3 hover:text-ink">
        <span className="font-medium text-ink">{t("tier.title")}</span>
        {(Object.keys(labels) as (keyof typeof labels)[]).map((key) => counts[key] > 0 && (
          <span className="inline-flex items-baseline gap-1.5" key={key}>
            {labels[key]} <strong className="num font-medium text-ink">{int(counts[key])}</strong>
          </span>
        ))}
        <ChevronDown size={14} className="ml-auto group-open:rotate-180" />
      </summary>
      <div className="flex flex-col gap-1 px-5 pb-4 leading-relaxed">
        <p>{t("tier.counts")} {counts.unknown > 0 && t("tier.unknownHint")} {counts.fast + counts.ultrafast > 0 && t("tier.fastHint")}</p>
        <p>{t("tier.explain")} {t("tier.claude")}</p>
        <Link to="/settings#prices" className="w-fit underline underline-offset-4 hover:text-accent">{t("tier.prices")}</Link>
      </div>
    </details>
  );
}
