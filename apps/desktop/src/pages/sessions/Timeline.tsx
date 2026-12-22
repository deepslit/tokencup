import { reportDate } from "../../lib/reportTime.ts";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { useScope } from "@/lib/subscriptionView";
import type { SessionSummary } from "@tokencup/contract";
import { useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { useElementSize } from "@/components/charts/useElementSize";
import { Card, CardHeader } from "@/components/ui/Card";
import { useQuotaShares, useSessions } from "@/data/queries";
import { ShareChips, useShareView } from "@/components/quota/QuotaShare";
import { useNow, usePanelActive } from "@/hooks";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { sessionKey } from "@/lib/sessionList";
import { RowCost } from "@/components/ui/Cost";
import { clock, duration } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { HOUR, startOfHour } from "@/lib/range";
import { cn } from "@/lib/cn";
import { tuned } from "@/lib/tone";

/** Gantt of the last 24 h: one bar per session, greedy lane packing. */
export function Timeline() {
  const { t } = useTranslation();
  const [panel, active] = usePanelActive();
  const now = useNow(60_000, active);
  const to = startOfHour(now) + HOUR;
  const from = to - 24 * HOUR;
  const result = useSessions({ range: { fromMs: from, toMs: to }, harness: null, projectId: null, search: null, limit: 501, offset: 0 }, useScope(), active);
  const data = useMemo(() => result.data?.slice(0, 500), [result.data]);
  const ref = useRef<HTMLDivElement>(null);
  const { width } = useElementSize(ref);
  const [hover, setHover] = useState<SessionSummary | null>(null);
  // 额度 only on hover (0.27.0): read once the pointer is on a bar, then cached for the hour
  const range = useMemo(() => ({ fromMs: from, toMs: to }), [from, to]);
  const [wantShare, setWantShare] = useState(false);
  if (hover && !wantShare) setWantShare(true);
  const share = useShareView(useQuotaShares(range, "session", { scope: useScope(), enabled: active && wantShare }).data);

  const lanes = useMemo(() => {
    const rows = [...(data ?? [])].sort((a, b) => a.startedMs - b.startedMs);
    const ends: number[] = [];
    return rows.map((s) => {
      let lane = ends.findIndex((e) => e < s.startedMs - 6 * 60_000);
      if (lane === -1) lane = ends.length;
      ends[lane] = Math.max(s.lastActiveMs, s.startedMs + 10 * 60_000);
      return { s, lane };
    });
  }, [data]);
  const laneCount = Math.max(3, ...lanes.map((l) => l.lane + 1));
  const x = (ms: number) => ((ms - from) / (to - from)) * width;
  const rowH = 12;
  const height = laneCount * (rowH + 5) + 22;
  const maxCost = Math.max(1e-9, ...lanes.map((l) => l.s.costUsd));

  return (
    <Card ref={panel} index={0} glow={[{ tone: "cyan", className: "-top-24 right-1/4", size: 300 }]}>
      <CardHeader
        hud={t("sessions.timelineHint") + ((result.data?.length ?? 0) > 500 ? " · " + t("sessions.recentOnly", { count: 500 }) : "")}
        title={t("sessions.timeline")}
        extra={
          <div className="flex max-w-[70%] flex-wrap items-center justify-end gap-x-3 gap-y-1 text-[11.5px] text-ink-3">
            {[...new Set((data ?? []).map((x) => x.harness))].map((h) => (
              <span key={h} className="flex items-center gap-1.5">
                <HarnessLogo harness={h} size={14} />
                {harnessMeta(h).short}
              </span>
            ))}
          </div>
        }
      />
      {result.isError && <ReadFailed retry={result.refetch} busy={result.isFetching} />}
      <div ref={ref} className="relative w-full" style={{ height }} onMouseLeave={() => setHover(null)}>
        {width > 0 && (
          <svg width={width} height={height} className="overflow-visible">
            {Array.from({ length: 25 }, (_, i) => {
              const tx = (i / 24) * width;
              const d = reportDate(from + i * HOUR);
              return (
                <g key={i}>
                  {/* solid 1px lines every 3 h only, on the pixel grid (no dotted hourly lines) */}
                  {i % 3 === 0 && <line x1={Math.round(tx) + 0.5} x2={Math.round(tx) + 0.5} y1={0} y2={height - 18} stroke="var(--chart-grid)" />}
                  {i % 3 === 0 && (
                    <text x={tx} y={height - 4} textAnchor="middle" className="num fill-ink-4 text-[10px]">
                      {String(d.getHours()).padStart(2, "0")}
                    </text>
                  )}
                </g>
              );
            })}
            {lanes.map(({ s, lane }, i) => {
              const x0 = Math.max(0, x(s.startedMs));
              const w = Math.max(4, x(Math.max(s.lastActiveMs, s.startedMs + 4 * 60_000)) - x0);
              const col = harnessMeta(s.harness).color;
              const on = hover === s;
              // static geometry, one CSS scaleX entrance (no per-frame width springs); hover dims the others
              return (
                <rect
                  key={sessionKey(s)}
                  x={x0}
                  y={lane * (rowH + 5)}
                  width={w}
                  height={rowH}
                  rx={rowH / 2}
                  fill={tuned(col)}
                  fillOpacity={(0.4 + 0.6 * Math.sqrt(s.costUsd / maxCost)) * (hover && !on ? 0.45 : 1)}
                  onMouseEnter={() => setHover(s)}
                  className="pl-grow pl-tl-bar cursor-default"
                  style={{ animationDelay: `${Math.min(i, 30) * 15}ms` }}
                />
              );
            })}
            <line x1={Math.round(x(now)) + 0.5} x2={Math.round(x(now)) + 0.5} y1={-4} y2={height - 18} stroke="var(--accent)" strokeWidth={1} />
            <circle cx={Math.round(x(now)) + 0.5} cy={-4} r={5.5} fill="var(--accent)" fillOpacity={0.18} />
            <circle cx={Math.round(x(now)) + 0.5} cy={-4} r={2.5} fill="var(--accent)" />
          </svg>
        )}
        {hover && (
          <div
            className={cn("glass-strong pointer-events-none absolute z-10 w-[240px] rounded-2xl px-3 py-2 text-[12px] shadow-float pl-tip")}
            style={{ left: Math.min(Math.max(0, x(hover.startedMs)), width - 240), bottom: 0 }}
          >
            <div className="truncate text-ink">{hover.title ?? hover.projectName ?? hover.sessionId}</div>
            <div className="num mt-0.5 text-[11px] text-ink-3">
              {clock(hover.startedMs)} · {duration(hover.lastActiveMs - hover.startedMs)} · <span className="mr-1"><RowCost row={hover} /></span>
              {share?.rows.get(`${hover.harness}:${hover.sessionId}`) && (
                <>
                  {" · "}
                  <ShareChips view={share} rowKey={`${hover.harness}:${hover.sessionId}`} />
                </>
              )}
            </div>
          </div>
        )}
      </div>
    </Card>
  );
}
