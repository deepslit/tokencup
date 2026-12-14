import type { DeviceScope, Overview, QuotaView, Subscription, TimeRange, UsageSeries } from "@tokencup/contract";
import { useShareView } from "@/components/quota/QuotaShare";
import { useQuotaShares, useSeries, useSettings } from "@/data/queries";
import type { RangeKey } from "@/lib/range";
import { HistoryDiscovery } from "../HistoryDiscovery";
import { DevicesCard } from "../Panels";
import { SubscriptionFocus } from "../SubscriptionFocus";
import { BxQuotaCard, BxSpeedCard, BxSubsCard } from "./LiveCards";
import { BxCacheCard, BxCostCard, BxHeatCard, BxTokCard } from "./MoneyCards";
import { BxHealthCard, BxModelCard } from "./ReqCards";
import { BxShareCard } from "./ShareCard";
import { useRangeName } from "./parts";
import "./beta.css";

/**
 * Beta dashboard (lazy chunk): the same data as 正式版, as nine light-through cards that each answer one question
 * (beta-design.md). Every card reads the shared query cache and is memoised; only the speed card follows the live
 * poll (and the cost card's live today $, as in 正式版).
 */
export default function BetaOverview({
  range,
  rangeKey,
  scope,
  overview,
  series,
  live,
  views,
  pickedId,
  pickedSub,
}: {
  range: TimeRange;
  rangeKey: RangeKey;
  scope: DeviceScope | null;
  overview: Overview | undefined;
  series: UsageSeries | undefined;
  live: boolean;
  views: QuotaView[] | undefined;
  pickedId: string | null;
  pickedSub: Subscription | null | undefined;
}) {
  // the conclusion lines name a model / harness per bucket
  const dailyBudget = useSettings().data?.budgetDailyUsd;
  const byModel = useSeries(range, { groupBy: "model", scope }).data;
  const byHarness = useSeries(range, { groupBy: "harness", scope }).data;
  // 额度 beside the cost card at the same width (0.27.0); without quota share the grid stays as it was
  const share = useShareView(useQuotaShares(range, "total", { scope }).data);
  const rangeName = useRangeName(rangeKey);
  return (
    <div className="grid grid-cols-12 gap-4">
      <HistoryDiscovery />
      {pickedId && <SubscriptionFocus id={pickedId} sub={pickedSub} />}
      <BxCostCard budget={scope ? null : dailyBudget} series={series} overview={overview} byModel={byModel} rangeKey={rangeKey} live={live} />
      {share && <BxShareCard view={share} rangeName={rangeName} />}
      <BxQuotaCard views={views} />
      <BxSpeedCard />
      {/* with the share card the row of two 3-wide cards takes the health card along, so no row is left half empty */}
      {share && <BxHealthCard series={series} byHarness={byHarness} rangeKey={rangeKey} />}
      <BxTokCard series={series} byModel={byModel} rangeKey={rangeKey} />
      <BxCacheCard series={series} overview={overview} rangeKey={rangeKey} />
      {!share && <BxHealthCard series={series} byHarness={byHarness} rangeKey={rangeKey} />}
      <BxModelCard range={range} scope={scope} rangeKey={rangeKey} />
      <BxHeatCard scope={scope} />
      <BxSubsCard views={views} />
      <DevicesCard data={overview} />
    </div>
  );
}
