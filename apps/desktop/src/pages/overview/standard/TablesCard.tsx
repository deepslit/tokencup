import { reportDate } from "../../../lib/reportTime.ts";
import type { BreakdownBy, BreakdownRow, DeviceScope, Harness, RequestRow, RequestStatus, TimeRange } from "@tokencup/contract";
import { memo, useMemo, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { Sparkline } from "@/components/charts/Sparkline";
import { Card } from "@/components/ui/Card";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Cost } from "@/components/ui/Cost";
import { ModelTokens } from "../ModelTokens";
import type { RangeKey } from "@/lib/range";
import { Pager } from "@/components/ui/Pager";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { Skeleton } from "@/components/ui/misc";
import { Segmented } from "@/components/ui/Segmented";
import { TokenTotal } from "@/components/ui/TokenTotal";
import { useBreakdown, useQuotaShares, useRequests } from "@/data/queries";
import { ShareCell, ShareHead, useShareView } from "@/components/quota/QuotaShare";
import { cn } from "@/lib/cn";
import { contextOf, effortOf, errorKindOf } from "@/lib/errors";
import { BillingModel } from "@/components/ui/BillingModel";
import { int, pct, tokens, totalTokens, usd } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { role } from "@/lib/palette";
import { mixOfRows, mixOfSum } from "@/lib/price";

type Tab = "model" | "harness" | "requests" | "project";
const TABS: Tab[] = ["model", "harness", "requests", "project"];

/**
 * Harnesses switched off in the tables' filter, kept for the app session (module state: survives page switches,
 * not a restart). Stored as the ones OFF, so a harness that shows up later starts on.
 */
let offStored: Harness[] = [];

const PAGE = 50;

/**
 * 正式版 tables (s12): 模型 · 供应商 (= harness, 0.22.0) · 请求日志 · 项目. Only the open tab reads; the others read when
 * picked (and stay cached). A harness filter (one toggle per harness in the range) narrows every tab; the body
 * scrolls inside the card past ~12 rows.
 */
export const TablesCard = memo(function TablesCard({ range, rangeKey, scope }: { range: TimeRange; rangeKey: RangeKey; scope: DeviceScope | null }) {
  const { t } = useTranslation();
  const [tab, setTab] = useState<Tab>("model");
  const [offList, setOffList] = useState<Harness[]>(offStored);
  // the harnesses in the range, biggest first (the 供应商 tab's read, shared with it)
  const present = useBreakdown(range, "harness", { scope });
  const harnesses = useMemo(() => (present.data ?? []).map((r) => r.key as Harness), [present.data]);
  const excluded = useMemo(() => {
    const hidden = offList.filter((h) => harnesses.includes(h));
    return hidden.length === harnesses.length ? [] : hidden.sort();
  }, [offList, harnesses]);
  const view = JSON.stringify([tab, range.fromMs, range.toMs, scope, excluded]);
  const toggle = (h: Harness) =>
    setOffList((prev) => {
      const next = new Set(prev);
      if (next.has(h)) next.delete(h);
      else next.add(h);
      // switching the last one off means "all" again, never an empty table
      const list = harnesses.every((x) => next.has(x)) ? [] : [...next];
      offStored = list;
      return list;
    });
  return (
    <Card index={4} className="col-span-12" padded={false}>
      <div className="flex flex-wrap items-center justify-between gap-3 px-5 pt-4">
        <div role="tablist" aria-label={t("std.details")} className="tc-tabs flex flex-wrap gap-1">
          {TABS.map((k) => (
            <button
              key={k}
              type="button"
              role="tab"
              aria-selected={tab === k}
              onClick={() => setTab(k)}
              className={cn("rounded-full px-3 py-1.5 text-[12.5px] font-medium transition-colors", tab === k ? "bg-capsule text-on-ink" : "text-ink-3 hover:text-ink")}
            >
              {t(`std.tabs.${k}`)}
            </button>
          ))}
        </div>
        {harnesses.length > 1 && (
          <div role="group" aria-label={t("std.filter.label")} className="sunken flex flex-wrap items-center gap-0.5 rounded-[18px] p-1">
            {harnesses.map((h) => {
              const on = !excluded.includes(h);
              return (
                <button
                  key={h}
                  type="button"
                  aria-pressed={on}
                  aria-label={harnessMeta(h).name}
                  title={`${harnessMeta(h).name} · ${on ? t("std.filter.on") : t("std.filter.off")}`}
                  onClick={() => toggle(h)}
                  className={cn("grid size-7 place-items-center rounded-full transition-[opacity,background-color]", on ? "bg-[var(--surface-strong)] opacity-100" : "opacity-35 grayscale hover:opacity-70")}
                >
                  <HarnessLogo harness={h} size={16} />
                </button>
              );
            })}
          </div>
        )}
      </div>
      <div className="mx-2 mt-2 mb-3">
        {present.isError && !present.data ? <ReadFailed retry={() => present.refetch()} busy={present.isFetching} /> :
          offList.length && present.isPending ? <TableSkeleton /> :
          tab === "requests" ? <RequestLog key={view} range={range} scope={scope} excluded={excluded} harnesses={harnesses} /> :
            <Breakdown key={view} by={tab} rangeKey={rangeKey} range={range} scope={scope} excluded={excluded} clear={() => { offStored = []; setOffList([]); }} />}
      </div>
    </Card>
  );
});

const th = "sticky top-0 z-[1] bg-[var(--widget-bg)] px-3 py-2 font-medium";
const td = "border-t border-hairline-2 px-3 py-2";

function Breakdown({ by, range, rangeKey, scope, excluded, clear }: { rangeKey: RangeKey; by: Exclude<Tab, "requests">; range: TimeRange; scope: DeviceScope | null; excluded: Harness[]; clear: () => void }) {
  const { t } = useTranslation();
  const [requested, setPage] = useState(0);
  const q = useBreakdown(range, by as BreakdownBy, { scope, excludeHarnesses: excluded });
  // The quota API can't split a shared model/project by harness.
  const wantShare = !excluded.length || by === "harness";
  const sq = useQuotaShares(range, by, { scope, enabled: wantShare });
  const share = useShareView(wantShare ? sq.data : null);
  const rows = q.data;
  if (q.isError && rows === undefined) return <ReadFailed retry={() => q.refetch()} busy={q.isFetching} />;
  if (rows === undefined) return <TableSkeleton />;
  if (!rows || rows.length === 0) return <Empty text={t("std.empty")} />;
  if (excluded.length && rows.some((r) => r.harnesses.some((h) => excluded.includes(h)))) {
    return <Empty text={<>{t("std.filterUnsupported")} <button className="text-accent" onClick={clear}>{t("std.clear")}</button></>} />;
  }
  const top = rows.reduce((m, r) => Math.max(m, r.costUsd), 1e-9);
  const page = Math.min(requested, Math.ceil(rows.length / PAGE) - 1);
  const isProject = by === "project";
  return (
    <>
      {rows.length > PAGE && (
        <div className="flex justify-end px-3 pb-1">
          <Pager page={page} total={rows.length} onFirst={() => setPage(0)} onPrev={() => setPage(page - 1)}
            onNext={() => setPage(page + 1)} hasNext={(page + 1) * PAGE < rows.length} />
        </div>
      )}
      <div key={page} className="max-h-[520px] overflow-auto">
        <table className="w-full min-w-[860px] border-separate border-spacing-0 text-[12.5px]">
          <thead>
            <tr className="text-left text-[11px] whitespace-nowrap text-ink-3">
              <th className={th}>{t(`std.col.${by}`)}</th>
              {by === "model" && <th className={cn(th, "text-right")}><ModelTokens rows={rows} rangeKey={rangeKey} /></th>}
              <th className={cn(th, "text-right")}>{t("std.col.requests")}</th>
              <th className={th}>{t("std.col.cost")}</th>
              {share && <ShareHead className={cn(th, "text-right")} />}
              {isProject ? <th className={cn(th, "text-right")}>{t("std.col.tokens")}</th> : <th className={cn(th, "text-right")}>{t("std.col.speed")}</th>}
              {isProject ? <th className={cn(th, "text-right")}>{t("std.col.cacheHit")}</th> : <th className={cn(th, "text-right")}>{t("std.col.ttft")}</th>}
              <th className={cn(th, "text-right")}>{t("std.col.success")}</th>
              <th className={th}>{t("std.col.trend")}</th>
            </tr>
          </thead>
          <tbody>
            {rows.slice(page * PAGE, (page + 1) * PAGE).map((r) => (
              <tr key={r.key} className="pl-row whitespace-nowrap">
                <td className={td}>
                  <Name by={by} r={r} />
                </td>
                {by === "model" && <td className={cn(td, "num text-right")}><TokenTotal counts={r.tokens} /></td>}
                <td className={cn(td, "num text-right")}>{int(r.requests)}</td>
                <td className={cn(td, "relative min-w-[140px]")}>
                  <i
                    className="pl-stack-in absolute top-[9px] bottom-[9px] left-3 block rounded-[6px]"
                    style={{ width: `calc((100% - 24px) * ${r.costUsd / top})`, background: `linear-gradient(90deg, color-mix(in oklab, ${role("cost")} 30%, transparent), color-mix(in oklab, ${role("cost")} 6%, transparent))` }}
                  />
                  <span className="num relative pl-1.5">
                    <Cost mix={mixOfSum(r.costUsd, r)} left />
                  </span>
                </td>
                {share && (
                  <td className={cn(td, "text-right")}>
                    <ShareCell view={share} rowKey={r.key} />
                  </td>
                )}
                {isProject ? (
                  <td className={cn(td, "num text-right")}>{tokens(totalTokens(r.tokens))}</td>
                ) : (
                  <td className={cn(td, "num text-right")} title={r.speedP90 != null ? `p90 ${Math.round(r.speedP90)} tok/s` : undefined}>
                    {r.speed == null ? "—" : `${r.timingEstimated ? "≈" : ""}${Math.round(r.speed)}`} <span className="text-ink-4">tok/s</span>
                  </td>
                )}
                {isProject ? (
                  <td className={cn(td, "num text-right")}>{r.cacheHitRate == null ? "—" : pct(r.cacheHitRate, 1)}</td>
                ) : (
                  <td className={cn(td, "num text-right")} title={r.ttftP90Ms != null ? `p90 ${(r.ttftP90Ms / 1000).toFixed(1)}s` : undefined}>
                    {r.ttftMs == null ? "—" : `${(r.ttftMs / 1000).toFixed(1)}s`}
                  </td>
                )}
                <td className={cn(td, "num text-right")}>
                  <SuccessRate rate={r.successRate} />
                </td>
                <td className={cn(td, "w-[92px]")}>
                  <Sparkline values={r.trendCost} width={80} height={18} fill={false} color={role("cost")} strokeWidth={1.2} />
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </>
  );
}

function Name({ by, r }: { by: Exclude<Tab, "requests">; r: BreakdownRow }) {
  if (by === "harness") {
    const h = r.key as Harness;
    return (
      <span className="flex items-center gap-2">
        <HarnessLogo harness={h} size={16} />
        <span className="text-ink">{harnessMeta(h).name}</span>
      </span>
    );
  }
  if (by === "project")
    return (
      <Link to={`/projects/${encodeURIComponent(r.key)}/sessions`} title={r.label} className="flex max-w-[260px] items-center gap-2 truncate text-ink hover:text-accent">
        {r.label}
      </Link>
    );
  return (
    <span className="flex items-center gap-2">
      <span className="flex -space-x-1">
        {r.harnesses.slice(0, 3).map((h) => (
          <HarnessLogo key={h} harness={h} size={14} />
        ))}
      </span>
      <BillingModel model={r.label} className="max-w-[240px] text-ink" />
    </span>
  );
}

function SuccessRate({ rate }: { rate: number | null }) {
  if (rate == null) return <span className="text-ink-4">—</span>;
  const color = rate >= 0.99 ? "var(--good)" : rate >= 0.975 ? "var(--warn)" : "var(--bad)";
  return (
    <span className="inline-flex items-center gap-1.5">
      <i className="block size-1.5 rounded-full" style={{ background: color }} />
      {pct(rate, 1)}
    </span>
  );
}

/** Request log: newest first, 50 per page, 全部 / 失败. Rows show the B60 error kind when the backend sends one. */
function RequestLog({ range, scope, excluded, harnesses }: { range: TimeRange; scope: DeviceScope | null; excluded: Harness[]; harnesses: Harness[] }) {
  const { t } = useTranslation();
  const [status, setStatus] = useState<RequestStatus | "all">("all");
  const [cursors, setCursors] = useState<string[]>([]);
  const on = harnesses.filter((h) => !excluded.includes(h));
  const only = excluded.length && on.length === 1 ? on[0] : null;
  const cursor = cursors.at(-1) ?? null;
  const q = useRequests({ range, harness: only, status: status === "all" ? null : status, sort: "newest", limit: PAGE, offset: 0, cursor },
    { scope, excludeHarnesses: only ? undefined : excluded });
  const result = q.data;
  const next = result?.nextCursor;
  // Older binaries may ignore excludeHarnesses. Keep pagination reachable even
  // if every row on the current page was excluded, and never label that total as filtered.
  const rows = result?.rows.filter((r) => !excluded.includes(r.harness)) ?? [];
  const total = rows.length === result?.rows.length ? result.total : undefined;
  const day = range.toMs - range.fromMs <= 86_400_000 + 3_600_000;
  return (
    <div>
      <div className="flex items-center justify-between gap-3 px-3 pb-1.5">
        <Segmented<RequestStatus | "all">
          size="sm"
          value={status}
          onChange={(value) => { setStatus(value); setCursors([]); }}
          options={[
            { value: "all", label: t("std.log.all") },
            { value: "error", label: t("std.log.failed") },
          ]}
        />
        {(!!next || cursors.length > 0) ? (
          <Pager page={cursors.length} total={total} busy={q.isPending}
            onFirst={() => setCursors([])} onPrev={() => setCursors(cursors.slice(0, -1))}
            hasNext={!!next} onNext={() => next && setCursors([...cursors, next])} />
        ) : total != null && <span className="num text-[12px] text-ink-3">{t("std.log.count", { n: int(total) })}</span>}
      </div>
      {q.isError && !result ? (
        <ReadFailed retry={() => q.refetch()} busy={q.isFetching} />
      ) : result === undefined ? (
        <TableSkeleton />
      ) : result === null ? (
        <Empty text={t("std.log.unsupported")} />
      ) : rows.length === 0 ? (
        <Empty text={t(next || cursor ? "std.noPage" : "std.log.empty")} />
      ) : (
        <div key={cursor} className="max-h-[520px] overflow-auto">
          <table className="w-full min-w-[920px] border-separate border-spacing-0 text-[12.5px]">
            <thead>
              <tr className="text-left text-[11px] whitespace-nowrap text-ink-3">
                <th className={th}>{t("std.col.time")}</th>
                <th className={th}>{t("std.col.model")}</th>
                <th className={th}>{t("std.col.project")}</th>
                <th className={cn(th, "text-right")}>{t("std.col.inOut")}</th>
                <th className={cn(th, "text-right")}>{t("std.col.cost")}</th>
                <th className={cn(th, "text-right")}>{t("std.col.speedOne")}</th>
                <th className={cn(th, "text-right")}>{t("std.col.latency")}</th>
                <th className={th}>{t("std.col.status")}</th>
              </tr>
            </thead>
            <tbody>
              {rows.map((r) => (
                <LogRow key={r.id} r={r} day={day} />
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}

const pad = (n: number) => String(n).padStart(2, "0");
function stamp(ms: number, day: boolean): string {
  const d = reportDate(ms);
  const time = `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  return day ? time : `${d.getMonth() + 1}/${d.getDate()} ${time.slice(0, 5)}`;
}

const LogRow = memo(function LogRow({ r, day }: { r: RequestRow; day: boolean }) {
  const { t } = useTranslation();
  const kind = errorKindOf(r);
  const effort = effortOf(r);
  return (
    <tr className="pl-row whitespace-nowrap">
      <td className={cn(td, "num text-ink-2")}>{stamp(r.tsMs, day)}</td>
      <td className={td}>
        <span className="flex items-center gap-2">
          <HarnessLogo harness={r.harness} size={14} />
          <BillingModel model={r.model} className="max-w-[225px] text-ink" />
          {effort && <span className="sunken rounded-full px-1.5 text-[10.5px] text-ink-3">{effort}</span>}
        </span>
      </td>
      <td className={cn(td, "max-w-[180px] truncate text-ink-2")}>{r.projectName ?? "—"}</td>
      <td className={cn(td, "num text-right text-ink-2")}>
        {tokens(contextOf(r))} <span className="text-ink-4">/</span> <span className="text-ink">{tokens(r.tokens.output)}</span>
      </td>
      <td className={cn(td, "num text-right")}>
        <Cost mix={mixOfRows([{ ...r, requests: 1 }])} text={usd(r.costUsd, { decimals: r.costUsd < 0.1 ? 3 : 2 })} />
      </td>
      <td className={cn(td, "num text-right")}>
        {r.speed == null ? <span className="text-ink-4">—</span> : `${r.timingEstimated ? "≈" : ""}${Math.round(r.speed)}`}
      </td>
      <td className={cn(td, "num text-right text-ink-2")}>{r.latencyMs == null ? "—" : `${(r.latencyMs / 1000).toFixed(1)}s`}</td>
      <td className={td}>
        {r.status === "ok" ? (
          <span className="inline-flex items-center gap-1.5 text-ink-3">
            <i className="block size-1.5 rounded-full bg-[var(--good)]" />
            {t("std.log.ok")}
          </span>
        ) : (
          <span className="inline-flex items-center gap-1.5 text-[var(--bad)]">
            <i className="block size-1.5 rounded-full bg-[var(--bad)]" />
            {kind ? t(`std.log.kinds.${kind}`) : t("std.log.error")}
          </span>
        )}
      </td>
    </tr>
  );
});

function TableSkeleton() {
  return (
    <div className="flex flex-col gap-2 px-3 py-2">
      {[0, 1, 2, 3, 4].map((i) => (
        <Skeleton key={i} className="h-7" />
      ))}
    </div>
  );
}

function Empty({ text }: { text: ReactNode }) {
  return <div className="px-3 py-10 text-center text-[12.5px] text-ink-3">{text}</div>;
}
