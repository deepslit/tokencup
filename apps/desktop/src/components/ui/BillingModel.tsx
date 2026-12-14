import { Zap } from "lucide-react";
import { useTranslation } from "react-i18next";
import { cn } from "@/lib/cn";
import { shortModel } from "@/lib/format";
import { requestedOnly, splitModelTier, tierName } from "@/lib/modelTier";

/** Keep the tier legible even when the model name needs to be clipped. */
export function BillingModel({ model, full, className }: { model: string; full?: boolean; className?: string }) {
  const { t } = useTranslation();
  const { base, tier } = splitModelTier(model);
  const name = tier && (tier === "standard" ? t("tier.standard") : tierName(tier));
  const fast = !!tier && tier !== "standard" && tier !== "flex";
  // a row can hold both: its key does not tell whether the log had the setting or the tier served
  const hint = tier && t(requestedOnly(tier) ? "tier.requestHint" : fast ? "tier.fastHint" : "tier.actualHint");
  return (
    <span className={cn("inline-flex min-w-0 items-center gap-1.5", className)} title={name ? `${base} ${name} · ${hint}` : base}>
      <span className="min-w-0 truncate">{full ? base : shortModel(base)}</span>
      {name && (
        <span className={cn("inline-flex shrink-0 items-center gap-0.5 whitespace-nowrap rounded-md px-1.5 py-0.5 font-sans text-[10.5px] font-medium leading-tight",
          fast ? "bg-accent-soft text-accent-ink" : "bg-[var(--ring-track)] text-ink-2")}>
          {fast && <Zap aria-hidden size={11} />}
          {name}
          <span className="sr-only"> · {hint}</span>
        </span>
      )}
    </span>
  );
}
