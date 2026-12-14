import type { Subscription } from "@tokencup/contract";
import { ArrowUpRight } from "lucide-react";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { Card } from "@/components/ui/Card";
import { HarnessStack } from "@/components/ui/HarnessLogo";
import { Skeleton } from "@/components/ui/misc";
import { useSubscriptionHistory } from "@/data/queries";
import { usePlanName } from "@/components/ui/SubscriptionFilter";
import { cn } from "@/lib/cn";
import { useDeviceScope } from "@/lib/devices";
import { usd } from "@/lib/format";
import { isDetected } from "@/lib/plans";

/** Same cycle count as 订阅回本, so both pages share one cached read. */
const CYCLES = 12;

/**
 * Top of the Overview filtered to one subscription (SUBSCRIPTION-VIEW.md): its name and payback line
 * ("本周期 API 等价 $X · N× 月费", from get_subscription_history like 订阅回本). The page's quota card shows its
 * account (subscriptionViews).
 */
export function SubscriptionFocus({ id, sub }: { id: string; sub: Subscription | null | undefined }) {
  const { t } = useTranslation();
  const name = usePlanName(sub);
  const history = useSubscriptionHistory(CYCLES, useDeviceScope());
  const cycle = useMemo(
    () =>
      (history.data ?? [])
        .filter((r) => r.subscription.id === id)
        .sort((a, b) => a.range.fromMs - b.range.fromMs)
        .at(-1),
    [history.data, id],
  );
  if (sub === null)
    return (
      <Card className="col-span-12">
        <p className="text-[13px] text-ink-3">{t("subView.unknown")}</p>
      </Card>
    );

  return (
    <Card className="col-span-12" padded={false} glow={[{ tone: "violet", className: "-right-16 -top-24", size: 240 }]}>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2 px-5 py-3.5">
        {!sub ? (
          <Skeleton className="h-6 w-64" />
        ) : (
          <>
            <span className="flex min-w-0 items-center gap-2.5">
              <HarnessStack harnesses={sub.harnesses} size={22} />
              <span className="hud shrink-0">{t("subView.hud")}</span>
              <span className="truncate font-display text-[16px] text-ink" title={name}>{name}</span>
              {isDetected(sub) && <span className="shrink-0 rounded-full bg-accent-soft px-2 py-0.5 text-[10.5px] text-accent">{t("settings.autoDetected")}</span>}
            </span>
            <span className="num text-[13px] text-ink-2">
              {cycle ? (
                <>
                  {t("subView.payback", { api: usd(cycle.apiEquivalentUsd, { decimals: 0 }) })}
                  {cycle.priceUsd > 0 && (
                    <span className={cn("ml-1.5", cycle.multiple >= 1 ? "text-good" : "text-ink-3")}>· {t("subView.multiple", { x: cycle.multiple.toFixed(1) })}</span>
                  )}
                </>
              ) : history.isLoading ? (
                <Skeleton className="h-4 w-48" />
              ) : (
                <span className="text-ink-3">{t("payback.noCycles")}</span>
              )}
            </span>
            <Link to="/payback" className="ml-auto inline-flex items-center gap-1 text-[12px] text-ink-3 hover:text-ink">
              {t("subView.toPayback")} <ArrowUpRight size={12} />
            </Link>
          </>
        )}
      </div>
    </Card>
  );
}
