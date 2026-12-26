import { reportDate } from "../../lib/reportTime.ts";
import { Suspense } from "react";
import { useTranslation } from "react-i18next";
import type { DashboardVariant } from "@tokencup/contract";
import { PageHeader } from "@/components/layout/PageHeader";
import { DeviceFilter } from "@/components/ui/DeviceFilter";
import { RangePicker } from "@/components/ui/RangePicker";
import { Segmented } from "@/components/ui/Segmented";
import { SubscriptionFilter } from "@/components/ui/SubscriptionFilter";
import { useDevices, useOverview, useQuotas, useSeries, useSettings, useUpdateSettings } from "@/data/queries";
import { useRange } from "@/hooks/useRange";
import { pairedDevices } from "@/lib/devices";
import { useScope, useSelectedSub } from "@/lib/subscriptionView";
import { subscriptionViews } from "@/lib/visibleSubs";
import { useRouteReady } from "@/perf/marks";
import { StandardOverview } from "./standard/StandardOverview";
import { ModelTokens } from "./ModelTokens";
// the Beta chunk (cards + beta.css) loads only when Beta is picked
import { BetaOverview } from "./betaChunk";

function greetingKey(h: number) {
  if (h < 5) return "night";
  if (h < 11) return "morning";
  if (h < 13) return "noon";
  if (h < 18) return "afternoon";
  if (h < 23) return "evening";
  return "night";
}

export function OverviewPage() {
  const { t, i18n } = useTranslation();
  const rs = useRange("today");
  const { key, range } = rs;
  const scope = useScope();
  const overview = useOverview(range, { scope });
  // 0.19.0 series: the redesigned layout needs it; an older backend (null) keeps the previous layout
  const series = useSeries(range, { scope });
  useRouteReady(!!overview.data && series.data !== undefined);
  // get_live's today $ has the peers only while sync is on with 浮窗显示所有设备 (0.13.1); otherwise 全部设备
  // would show this device's $ only, so the Hero reads the overview instead
  const settings = useSettings().data;
  const sync = settings?.sync;
  const variant: DashboardVariant = settings?.dashboardVariant ?? "standard";
  const update = useUpdateSettings();
  const liveHasAll = !pairedDevices(useDevices().data).length || (!!sync?.enabled && (sync.widgetAllDevices ?? true));
  const quotas = useQuotas();
  // 0.17.0: ?sub= filters every read on the page to that subscription's usage, and the quota card to its account
  const picked = useSelectedSub();
  const d = overview.data;
  const date = reportDate().toLocaleDateString(i18n.language.startsWith("zh") ? "zh-CN" : "en-US", {
    month: "long",
    day: "numeric",
    weekday: "long",
  });

  // only one variant is mounted; both read the same query cache, so switching re-queries nothing
  const selectedViews = picked.id ? subscriptionViews(quotas.data, picked.sub) : undefined;
  // In the compact cards undefined means "all accounts". Never show those
  // while a selected account is resolving.
  const props = { range, rangeKey: key, scope, overview: d, series: series.data ?? undefined, live: !scope && liveHasAll, views: picked.id ? selectedViews ?? [] : undefined, pickedId: picked.id, pickedSub: picked.sub };

  return (
    <div className="px-2 pb-6">
      <PageHeader
        title={t(`overview.greeting.${greetingKey(reportDate().getHours())}`)}
        subtitle={
          <>
            {date}
            {d && (
              <span className="text-ink-4">
                {"  ·  "}
                {t("overview.subtitle", { harnesses: d.byHarness.length, sessions: d.sessions, projects: d.activeProjects })}
              </span>
            )}
          </>
        }
      >
        {series.data !== null && (
          <Segmented<DashboardVariant>
            label={t("nav.layout")}
            size="sm"
            value={variant}
            onChange={(v) => update({ dashboardVariant: v === "standard" ? null : v })}
            options={(["standard", "beta"] as const).map((v) => ({ value: v, label: t(`beta.variant.${v}`) }))}
          />
        )}
        <SubscriptionFilter />
        <DeviceFilter />
        <RangePicker state={rs} />
      </PageHeader>

      <ModelTokens overview={d} range={range} rangeKey={key} scope={scope} />
      {variant === "beta" && series.data !== null ? (
        <Suspense fallback={<div className="skeleton h-[480px] rounded-[26px]" />}>
          <BetaOverview {...props} />
        </Suspense>
      ) : (
        <StandardOverview
          range={range}
          rangeKey={key}
          scope={scope}
          overview={d}
          series={props.series}
          live={props.live}
          quotaFailed={quotas.isError}
          quotaViews={picked.id ? selectedViews : quotas.data}
          pickedId={picked.id}
          pickedSub={picked.sub}
          tables={series.data !== null}
        />
      )}
    </div>
  );
}
