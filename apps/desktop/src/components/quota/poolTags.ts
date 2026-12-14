import type { QuotaSharePool, QuotaView } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { useQuotas, useSettings } from "@/data/queries";
import { accountTags } from "@/lib/visibleSubs";

/**
 * Account tags for pools that would read the same (two Antigravity logins both "Antigravity 订阅 · Gemini · 周"):
 * poolId → a short tag, only for pools whose label and window another pool of a different subscription shares.
 * The tag is the account's name as the Quotas page shows it (the user's own label, else the account's), when every
 * subscription of the group has one and they differ; otherwise "账号 A" / "账号 B" by subscriptionId order, so the
 * same account keeps its letter. A pool's subscriptionId is "<harness>:<accountKey>" for detected accounts.
 */
export function usePoolTags(pools: readonly QuotaSharePool[] | undefined): Map<string, string> {
  const { t } = useTranslation();
  const quotas = useQuotas().data;
  const labels = useSettings().data?.accountLabels;
  return useMemo(() => poolTags(t, pools ?? [], quotas ?? [], labels ?? undefined), [t, pools, quotas, labels]);
}

export function poolTags(t: TFunction, pools: readonly QuotaSharePool[], views: readonly QuotaView[], labels: Readonly<Record<string, string | undefined>> | undefined): Map<string, string> {
  const out = new Map<string, string>();
  const groups = new Map<string, QuotaSharePool[]>();
  for (const p of pools) {
    const k = `${p.label}\n${p.windowKind}`;
    groups.set(k, [...(groups.get(k) ?? []), p]);
  }
  for (const group of groups.values()) {
    const tag = accountTags(group.map((p) => p.subscriptionId), views, labels, (x) => t("share.account", { x }));
    if (!tag.size) continue;
    for (const p of group) out.set(p.id, tag.get(p.subscriptionId)!);
  }
  return out;
}
