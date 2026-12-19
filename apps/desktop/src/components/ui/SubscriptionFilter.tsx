import type { Subscription } from "@tokencup/contract";
import { CreditCard, X } from "lucide-react";
import { useTranslation } from "react-i18next";
import { useQuotas, useSettings } from "@/data/queries";
import { cn } from "@/lib/cn";
import { useSelectedSub, useSetSub } from "@/lib/subscriptionView";
import { planLabel, subscriptionTags, usageSubscriptions } from "@/lib/visibleSubs";
import { HarnessLogo } from "./HarnessLogo";
import { Select, type SelectOption } from "./Select";

/**
 * Overview header: "全部订阅 / Claude Max 5x / …" (contract 0.17.0, SUBSCRIPTION-VIEW.md). Writes `?sub=`.
 * Hidden accounts remain selectable for history without enabling their live quota cards.
 */
export function SubscriptionFilter() {
  const { t } = useTranslation();
  const settings = useSettings().data;
  const { id, sub } = useSelectedSub();
  const views = useQuotas().data;
  const tags = subscriptionTags(settings?.subscriptions ?? [], views, settings?.accountLabels, (x) => t("share.account", { x }));
  const subs = usageSubscriptions(settings?.subscriptions ?? [], { hidden: settings?.hiddenAccounts, views }, id);
  const setSub = useSetSub();
  if (!subs.length && !id) return null;
  const options: SelectOption<string>[] = [
    { value: "", label: t("subView.all"), icon: <CreditCard size={13} /> },
    ...subs.map(({ sub: s, state }) => ({
      value: s.id,
      label: state === "hidden" ? `${planLabel(s, tags)} · ${t("settings.hiddenSub")}` : planLabel(s, tags),
      icon: s.harnesses[0] ? <HarnessLogo harness={s.harnesses[0]} size={16} /> : <CreditCard size={13} />,
    })),
    ...(id && !sub ? [{ value: id, label: t(sub === undefined ? "subView.hud" : "subView.unavailable"), icon: <CreditCard size={13} /> }] : []),
  ];
  return <Select value={id ?? ""} options={options} onChange={(v) => setSub(v || null)} label={t("subView.label")} className={cn("tc-subscription-filter max-w-[170px]", id && "text-ink")} />;
}

/** Projects / Sessions / 模型榜: "订阅：Claude Max 5x ×" while the view is filtered; × clears it. */
export function SubscriptionChip() {
  const { id, sub } = useSelectedSub();
  const setSub = useSetSub();
  if (!id) return null;
  return <ActiveChip sub={sub} clear={() => setSub(null)} />;
}

export function usePlanName(sub: Subscription | null | undefined) {
  const { t } = useTranslation();
  const settings = useSettings().data;
  const views = useQuotas().data;
  if (!sub) return t(sub === undefined ? "subView.hud" : "subView.unavailable");
  return planLabel(sub, subscriptionTags(settings?.subscriptions ?? [], views, settings?.accountLabels, (x) => t("share.account", { x })));
}

function ActiveChip({ sub, clear }: { sub: Subscription | null | undefined; clear: () => void }) {
  const { t } = useTranslation();
  const name = usePlanName(sub);
  return (
    <span className="inline-flex h-9 max-w-[210px] items-center gap-1.5 rounded-full bg-accent-soft pr-1.5 pl-3 text-[12.5px] text-accent">
      <CreditCard size={13} />
      <span className="max-w-[14rem] truncate" title={name}>{t("subView.chip", { name })}</span>
      <button
        type="button"
        onClick={clear}
        title={t("subView.clear")}
        aria-label={t("subView.clear")}
        className="grid size-6 shrink-0 place-items-center rounded-full hover:bg-[color-mix(in_oklab,var(--accent)_18%,transparent)]"
      >
        <X size={12} />
      </button>
    </span>
  );
}
