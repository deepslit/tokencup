import type { DeviceScope, Overview, QuotaView, Subscription, TimeRange, UsageSeries } from "@tokencup/contract";
import type { RangeKey } from "@/lib/range";
import { Hero } from "../Hero";
import { HistoryDiscovery } from "../HistoryDiscovery";
import { LiveCard } from "../LiveCard";
import { DevicesCard, HarnessCard, ModelsCard, ProjectsCard, TokenMixCard } from "../Panels";
import { QuotaPanel } from "../QuotaPanel";
import { QuotaShareCard } from "../QuotaShareCard";
import { SubscriptionFocus } from "../SubscriptionFocus";
import { TablesCard } from "./TablesCard";

/**
 * 正式版 (standard) dashboard: the previous Overview's cards as they were (今日花费 with its KPIs and hourly chart,
 * 订阅额度, 输出速度, Token 构成, 按 harness; user feedback 2026-12-07), then the 0.19–0.23 tables (模型 / 供应商 /
 * 请求日志 / 项目). An older backend without the new reads (`tables` false) gets the previous project and model cards.
 * Only the speed card and the live today $ follow the live poll.
 */
export function StandardOverview({
  range,
  rangeKey,
  scope,
  overview,
  series,
  live,
  quotaViews,
  quotaFailed,
  pickedId,
  pickedSub,
  tables,
}: {
  range: TimeRange;
  rangeKey: RangeKey;
  scope: DeviceScope | null;
  overview: Overview | undefined;
  series: UsageSeries | undefined;
  live: boolean;
  quotaViews: QuotaView[] | undefined;
  quotaFailed: boolean;
  pickedId: string | null;
  pickedSub: Subscription | null | undefined;
  tables: boolean;
}) {
  return (
    <div className="grid grid-cols-12 gap-4">
      <HistoryDiscovery />
      {pickedId && <SubscriptionFocus id={pickedId} sub={pickedSub} />}
      {/* 今日花费 and 订阅配额 side by side, each as tall as its own content (align-items: start), so neither
          stretches the other; live today $ covers every device, a device filter uses the scoped
          overview instead */}
      <div className="tc-overview-pair col-span-12 grid items-start gap-4 [&>*]:!col-span-1">
        <Hero data={overview} series={series} rangeKey={rangeKey} live={live} scope={scope} />
        <QuotaPanel views={quotaViews} failed={quotaFailed} />
      </div>
      {/* 用掉的周额度 on a row of its own: however many pools, it only grows downwards */}
      <QuotaShareCard range={range} rangeKey={rangeKey} scope={scope} />
      <LiveCard />
      <TokenMixCard data={overview} />
      <HarnessCard data={overview} />
      {tables ? <TablesCard range={range} rangeKey={rangeKey} scope={scope} /> : null}
      <DevicesCard data={overview} />
      {!tables && (
        <>
          <ProjectsCard data={overview} />
          <ModelsCard data={overview} />
        </>
      )}
    </div>
  );
}
