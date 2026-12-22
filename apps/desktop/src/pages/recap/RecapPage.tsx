import { reportDate } from "../../lib/reportTime.ts";
import type { RecapPeriod, RecapReport, SeriesPoint, TimeRange } from "@tokencup/contract";
import { ChevronLeft, ChevronRight, Clock3, Flame, Moon, Share2, Sparkles, Trophy, Zap } from "lucide-react";
import { useMemo, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { AreaChart } from "@/components/charts/AreaChart";
import { BarList } from "@/components/charts/BarList";
import { PageHeader } from "@/components/layout/PageHeader";
import { Card, CardHeader } from "@/components/ui/Card";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Delta, IconButton, Skeleton, Stat } from "@/components/ui/misc";
import { RollingNumber } from "@/components/ui/RollingNumber";
import { Units } from "@/components/ui/Units";
import { Segmented } from "@/components/ui/Segmented";
import { useQuotaShares, useRecap } from "@/data/queries";
import { poolLabel, ShareChips, useShareView } from "@/components/quota/QuotaShare";
import { cn } from "@/lib/cn";
import { RowCost } from "@/components/ui/Cost";
import { costKind, recapMix } from "@/lib/price";
import { hourlyCoverage } from "@/lib/periodComparison";
import { clock, duration, int, shortModel, tokens, totalTokens, usd } from "@/lib/format";
import { harnessMeta, modelColor } from "@/lib/harness";
import { calendarRange, DAY, HOUR, lastDays } from "@/lib/range";
import { useToday } from "@/hooks";
import { personaText, tokenEquivalenceText } from "@/lib/recapText";
import { fromDateInput, periodLabel, periodRange, toDateInput } from "./period";
import { ShareDialog } from "./ShareDialog";
import { useRouteReady } from "@/perf/marks";

const PERIODS: RecapPeriod[] = ["day", "week", "month", "quarter", "year", "custom"];

export function RecapPage() {
  const { t, i18n } = useTranslation();
  const today = useToday();
  const [period, setPeriod] = useState<RecapPeriod>(() => PERIODS.find((p) => p === sessionStorage.getItem("ccp.recap.period")) ?? "day");
  const [offset, setOffset] = useState(0);
  const [custom, setCustom] = useState<TimeRange | null>(null);
  // Export the report the user saw, even if an update arrives while the dialog is open.
  const [sharing, setSharing] = useState<RecapReport | null>(null);

  const range = useMemo(
    () => period === "custom" ? custom ?? lastDays(14, today) : periodRange(period, offset, today),
    [period, offset, custom, today],
  );
  const report = useRecap(range, period);
  const data = report.data?.period === period && report.data.range.fromMs === range.fromMs && report.data.range.toMs === range.toMs ? report.data : undefined;
  const shareable = data && totalTokens(data.tokens) > 0 && !report.isError;
  useRouteReady(!!data);
  const festive = period === "year";
  const label = periodLabel(period, range, i18n.language);

  const pick = (p: RecapPeriod) => {
    sessionStorage.setItem("ccp.recap.period", p);
    setPeriod(p);
    setOffset(0);
  };

  return (
    <div className="px-2 pb-6">
      <PageHeader title={festive ? t("recap.wrappedTitle", { year: reportDate(range.fromMs).getFullYear() }) : t("nav.recap")} subtitle={t("recap.subtitle")}>
        <div className="flex flex-wrap items-center gap-2">
          <Segmented size="sm" value={period} onChange={pick} options={PERIODS.map((p) => ({ value: p, label: t(`recap.periods.${p}`) }))} />
          <button
            type="button"
            onClick={() => data && setSharing(data)}
            disabled={!shareable}
            className="inline-flex h-9 items-center gap-1.5 rounded-full bg-capsule px-4 text-[12.5px] text-on-ink shadow-pill active:scale-[0.97] disabled:opacity-50"
          >
            <Share2 size={13} /> {t("recap.share")}
          </button>
        </div>
      </PageHeader>

      <div className="mb-4 flex items-center gap-2 px-2">
        {period === "custom" ? (
          <div className="flex items-center gap-2 text-[12.5px] text-ink-3">
            <input
              type="date"
              aria-label={t("recap.fromDate")}
              className="sunken h-8 rounded-full px-3 text-ink outline-none"
              value={toDateInput(range.fromMs)}
              max={toDateInput(range.toMs - 1)}
              onChange={(e) => {
                const start = fromDateInput(e.target.value);
                if (Number.isFinite(start) && start < range.toMs) setCustom(calendarRange(start, range.toMs - 1));
              }}
            />
            –
            <input
              type="date"
              aria-label={t("recap.toDate")}
              className="sunken h-8 rounded-full px-3 text-ink outline-none"
              value={toDateInput(range.toMs - 1)}
              min={toDateInput(range.fromMs)}
              max={toDateInput(today)}
              onChange={(e) => {
                const end = fromDateInput(e.target.value);
                if (end >= range.fromMs && end <= today) setCustom(calendarRange(range.fromMs, end));
              }}
            />
          </div>
        ) : (
          <>
            <IconButton aria-label={period === "day" ? t("recap.prevDay") : t("recap.prev")} title={period === "day" ? t("recap.prevDay") : t("recap.prev")} onClick={() => setOffset((o) => o + 1)}>
              <ChevronLeft size={15} />
            </IconButton>
            <span className="num min-w-[120px] text-center font-display text-[15px] text-ink">
              {period === "day" && offset < 2 && <span className="mr-1.5 text-accent">{offset === 0 ? t("recap.today") : t("recap.yesterday")}</span>}
              {label}
            </span>
            <IconButton aria-label={period === "day" ? t("recap.nextDay") : t("recap.next")} title={period === "day" ? t("recap.nextDay") : t("recap.next")} disabled={offset === 0} onClick={() => setOffset((o) => Math.max(0, o - 1))} className="disabled:opacity-30">
              <ChevronRight size={15} />
            </IconButton>
            {offset > 1 && (
              <button type="button" onClick={() => setOffset(0)} className="glass-strong ml-1 h-8 rounded-full px-3 text-[12px] text-ink-2 hover:text-ink">
                {period === "day" ? t("recap.today") : t("recap.latest")}
              </button>
            )}
            {offset === 0 && range.toMs > Date.now() && <span className="ml-1 rounded-full bg-accent-soft px-2 py-0.5 text-[11px] text-accent">{t("recap.soFar")}</span>}
          </>
        )}
      </div>

      {!data ? (
        <div className="grid grid-cols-12 gap-4">
          <Card className="col-span-12 xl:col-span-8"><Skeleton className="h-[220px]" /></Card>
          <Card className="col-span-12 xl:col-span-4"><Skeleton className="h-[220px]" /></Card>
          <Card className="col-span-12"><Skeleton className="h-[200px]" /></Card>
        </div>
      ) : totalTokens(data.tokens) === 0 ? (
        <Card className="flex min-h-[300px] items-center justify-center">
          <div className="text-center">
            <div className="font-display text-[18px] font-light text-ink">{t("recap.emptyTitle")}</div>
            <p className="mt-1 text-[12.5px] text-ink-3">{t("recap.emptyDesc")}</p>
          </div>
        </Card>
      ) : (
        <RecapBody r={data} festive={festive} label={label} />
      )}
      {sharing && <ShareDialog report={sharing} onClose={() => setSharing(null)} />}
    </div>
  );
}

function RecapBody({ r, festive, label }: { r: RecapReport; festive: boolean; label: string }) {
  const { t, i18n } = useTranslation();
  const share = useShareView(useQuotaShares(r.range, "total").data);
  const top = share?.rows.get("")?.[0];
  const tot = totalTokens(r.tokens);
  const persona = personaText(r.persona, t);
  const equiv = tokenEquivalenceText(r, t);
  const step = r.series.length > 1 ? r.series[1].tsMs - r.series[0].tsMs : DAY;
  const monthly = step > 20 * DAY;
  const hourly = step <= 2 * HOUR;
  const daily = r.period === "day";
  const lang = i18n.language;
  const hh = (ms: number) => `${String(reportDate(ms).getHours()).padStart(2, "0")}:00`;
  const coverage = hourlyCoverage(r);
  const busiestHour = hourly && coverage === "complete" ? [...r.series].sort((a, b) => b.tokens - a.tokens)[0] : undefined;
  const formatX = (ms: number, i: number) => {
    const d = reportDate(ms);
    if (hourly) return i % 3 === 0 ? hh(ms) : null;
    if (monthly) return d.toLocaleDateString(lang, { month: "short" });
    const n = r.series.length;
    const every = n > 45 ? 14 : n > 20 ? 5 : 1;
    return i % every === 0 ? `${d.getMonth() + 1}/${d.getDate()}` : null;
  };
  return (
    <div className="grid grid-cols-12 gap-4">
      {/* hero */}
      <Card
        index={0}
        variant={festive ? "ink" : "glass"}
        className="col-span-12 xl:col-span-8"
        padded={false}
        glow={
          festive
            ? [
                { tone: "coral", className: "-top-24 -left-10", size: 360 },
                { tone: "violet", className: "-right-10 -bottom-36", size: 420 },
                { tone: "amber", className: "top-6 right-1/3", size: 220 },
              ]
            : [
                { tone: "violet", className: "-top-24 -left-16", size: 320 },
                { tone: "amber", className: "-right-20 -bottom-28", size: 340 },
              ]
        }
      >
        <div className="flex h-full flex-col justify-between gap-6 p-6">
          <div>
            <div className={cn("hud flex items-center gap-1.5", festive && "!text-[#ffd58a]")}>
              {festive && <Sparkles size={12} />}
              {festive ? `Wrapped · ${label}` : label}
            </div>
            <div className={cn("mt-3 flex gap-3", !festive ? "items-baseline" : "items-end")}>
              {festive ? (
                // gradient numerals can't roll (background-clip spans the digit columns), so the festive skin is static
                <span className="num festive-text text-[76px] leading-none font-extralight">{tokens(tot, 2)}</span>
              ) : (
                <RollingNumber value={tot} format={(v) => tokens(v, 2)} className="text-[76px] font-extralight text-ink" />
              )}
              {/* on the digits' glyph baseline (the roll's flex baseline is the column bottom, 0.13em = 10px lower) */}
              <span className={cn("text-[14px]", !festive ? "relative -top-[10px]" : "mb-3", festive ? "text-white/60" : "text-ink-3")}>tokens</span>
            </div>
            {equiv && <div className={cn("mt-1 text-[13px]", festive ? "text-white/70" : "text-ink-2")}>{equiv}</div>}
          </div>
          <div className={cn("grid gap-4 border-t pt-4", top ? "grid-cols-4" : "grid-cols-3", festive ? "border-white/10" : "border-hairline-2")}>
            <HeroStat festive={festive} label={t("recap.apiValue")} value={costKind(recapMix(r)) === "none" ? t("prices.none") : usd(r.costUsd, { compact: true, decimals: 0 })} delta={r.vsPrevious?.costPct} />
            {/* 额度 beside the money (0.27.0): the top pool, every pool on hover */}
            {top && share && (
              <HeroStat
                festive={festive}
                label={t("share.hud")}
                value={<ShareChips view={share} rowKey="" />}
                sub={poolLabel(t, share.pools.get(top.poolId))}
              />
            )}
            <HeroStat festive={festive} label={t("recap.subscription")} value={usd(r.subscriptionUsd, { decimals: 0 })} sub={r.subscriptionUsd > 0 ? t("recap.multiple", { x: (r.costUsd / r.subscriptionUsd).toFixed(1) }) : undefined} />
            <HeroStat festive={festive} label={t("overview.requests")} value={int(r.requests)} delta={r.vsPrevious?.requestsPct} />
          </div>
        </div>
      </Card>

      {/* persona */}
      <Card index={1} className="col-span-12 xl:col-span-4" glow={[{ tone: "amber", className: "-top-16 -right-10", size: 260 }]}>
        <div className="flex h-full flex-col">
          <div className="hud">{t("recap.persona")}</div>
          <Sparkles size={20} className="mt-4 text-accent" />
          <div className="mt-2 font-display text-[30px] leading-tight font-light text-ink">{persona.title}</div>
          <p className="mt-2 text-[13px] leading-relaxed text-ink-2">{persona.description}</p>
          <div className="mt-auto grid grid-cols-2 gap-4 pt-5">
            {daily ? (
              <>
                <Stat label={t("recap.firstEvent")} value={r.firstEventMs ? clock(r.firstEventMs) : "—"} />
                <Stat label={t("recap.busiestHour")} value={busiestHour && busiestHour.tokens > 0 ? hh(busiestHour.tsMs) : "—"} />
              </>
            ) : (
              <>
                <Stat label={t("recap.activeDays")} value={int(r.activeDays)} />
                <Stat label={t("recap.streak")} value={t("recap.days", { n: r.longestStreakDays })} />
              </>
            )}
            <Stat label={t("common.sessions")} value={int(r.sessions)} />
            <Stat label={t("common.projects")} value={int(r.projects)} />
          </div>
        </div>
      </Card>

      {/* series */}
      <Card index={2} className="col-span-12 xl:col-span-8">
        <CardHeader hud={hourly ? t("recap.byHour") : monthly ? t("recap.byMonth") : t("recap.byDay")} title={t("recap.trend")} extra={<Delta pct={r.vsPrevious?.tokensPct} />} />
        {coverage === "partial" && (
          <p className="mb-2 text-[12px] text-ink-2">{t("overview.partialHours")}</p>
        )}
        {coverage === "missing" ? (
          <p className="flex min-h-[190px] items-center justify-center text-center text-[13px] text-ink-2">{t("overview.missingHours")}</p>
        ) : (
          <AreaChart<SeriesPoint>
            data={r.series}
            label={t("recap.trend")}
            describe={(p) => `${int(p.tokens)} ${t("common.tokens")} · ${usd(p.costUsd)}`}
            height={190}
            value={(p) => p.tokens}
            nowMs={Date.now()}
            formatX={formatX}
            formatY={(v) => tokens(v, 0)}
            tooltip={(p) => (
              <div className="w-[130px]">
                <div className="text-[11px] text-ink-3">{hourly ? `${hh(p.tsMs)} – ${hh(p.tsMs + HOUR)}` : reportDate(p.tsMs).toLocaleDateString(lang, monthly ? { year: "numeric", month: "long" } : { month: "short", day: "numeric", weekday: "short" })}</div>
                <div className="num mt-0.5 text-[16px] text-ink">{tokens(p.tokens)}</div>
                <div className="num text-[11px] text-ink-3">{usd(p.costUsd)} · {int(p.requests)} req</div>
              </div>
            )}
          />
        )}
      </Card>

      {/* rhythm */}
      <Card index={3} className="col-span-12 xl:col-span-4">
        <CardHeader hud={t("recap.rhythmHint")} title={t("recap.rhythm")} />
        <RhythmGrid r={r} />
      </Card>

      {/* moments */}
      <Card index={4} className="col-span-12 lg:col-span-6">
        <CardHeader title={t("recap.moments")} />
        <ul className="flex flex-col">
          {r.busiestDay && (
            <Moment icon={<Flame size={15} />} label={t("recap.busiestDay")} value={reportDate(r.busiestDay.date + "T00:00:00").toLocaleDateString(lang, { month: "long", day: "numeric", weekday: "short" })} sub={`${tokens(r.busiestDay.tokens)} tok · ${usd(r.busiestDay.costUsd, { decimals: 0 })}`} />
          )}
          {r.latestNightMs && <Moment icon={<Moon size={15} />} label={t("recap.latestNight")} value={clock(r.latestNightMs)} sub={r.latestNightProject ?? undefined} />}
          {r.longestSession && <Moment icon={<Clock3 size={15} />} label={t("recap.longestSession")} value={duration(r.longestSession.lastActiveMs - r.longestSession.startedMs)} sub={r.longestSession.title ?? r.longestSession.projectName ?? undefined} />}
          {r.topProject && <Moment icon={<Trophy size={15} />} label={t("recap.topProject")} value={r.topProject.name} sub={<>{tokens(totalTokens(r.topProject.tokens))} tok · <RowCost row={r.topProject} decimals={0} /></>} />}
          {r.fastestModel && <Moment icon={<Zap size={15} />} label={t("recap.fastestModel")} value={shortModel(r.fastestModel)} />}
        </ul>
      </Card>

      {/* models + harnesses */}
      <Card index={5} className="col-span-12 lg:col-span-6">
        <CardHeader title={t("recap.models")} hud={r.favoriteModel ? t("recap.favorite", { m: shortModel(r.favoriteModel) }) : undefined} />
        <BarList
          rows={r.byModel.slice(0, 5).map((m) => ({ key: m.key, label: shortModel(m.key), value: totalTokens(m.tokens), display: tokens(totalTokens(m.tokens)), color: modelColor(m.key), sub: <RowCost row={m} decimals={0} /> }))}
        />
        <div className="mt-4 flex flex-wrap gap-2 border-t border-hairline-2 pt-4">
          {r.byHarness.map((h) => (
            <span key={h.key} className="sunken inline-flex h-8 items-center gap-2 rounded-full py-1 pr-3 pl-1 text-[12px] text-ink">
              <HarnessLogo harness={h.harness} size={24} />
              {harnessMeta(h.harness).short}
              <span className="num text-ink-3">
                <Units text={`${Math.round((totalTokens(h.tokens) / Math.max(1, tot)) * 100)}%`} />
              </span>
            </span>
          ))}
        </div>
      </Card>

      {/* tools */}
      {r.topTools.length > 0 && (
        <Card index={6} className="col-span-12">
          <CardHeader title={t("recap.tools")} />
          <div className="flex flex-wrap gap-2">
            {r.topTools.map((x, i) => (
              <span key={x.name} className={cn("inline-flex h-8 items-center gap-2 rounded-full px-3 text-[12.5px]", i === 0 ? "bg-capsule text-on-ink" : "sunken text-ink")}>
                <span className="font-mono">{x.name}</span>
                <span className={cn("num", i === 0 ? "opacity-60" : "text-ink-3")}>{int(x.count)}</span>
              </span>
            ))}
          </div>
        </Card>
      )}
    </div>
  );
}

function HeroStat({ label, value, delta, sub, festive }: { label: string; value: ReactNode; delta?: number | null; sub?: string; festive: boolean }) {
  return (
    <div className="min-w-0">
      <div className={cn("mb-1 text-[11.5px] font-medium", festive ? "text-white/50" : "text-ink-3")}>{label}</div>
      <div className={cn("num text-[24px] leading-none font-light", festive ? "text-white" : "text-ink")}>{typeof value === "string" ? <Units text={value} lg /> : value}</div>
      <div className="mt-1.5">{delta !== undefined ? <Delta pct={delta} className="!px-1.5 !py-0 !text-[11px]" /> : sub ? <span className={cn("text-[11.5px]", festive ? "text-white/60" : "text-ink-3")}>{sub}</span> : null}</div>
    </div>
  );
}

function Moment({ icon, label, value, sub }: { icon: ReactNode; label: string; value: ReactNode; sub?: ReactNode }) {
  return (
    <li className="flex items-center gap-3 border-b border-hairline-2 py-2.5 last:border-0">
      <span className="sunken flex size-8 shrink-0 items-center justify-center rounded-full text-accent">{icon}</span>
      <span className="w-[88px] shrink-0 text-[12px] text-ink-3">{label}</span>
      <span className="min-w-0 flex-1 truncate text-[13.5px] text-ink">{value}</span>
      {sub && <span className="num hidden max-w-[45%] truncate text-[11.5px] text-ink-3 sm:inline">{sub}</span>}
    </li>
  );
}

/** 7 × 24 dots, size/opacity by request count. */
function RhythmGrid({ r }: { r: RecapReport }) {
  const { t } = useTranslation();
  const max = Math.max(1, ...r.rhythm.map((c) => c.requests));
  const at = (w: number, h: number) => r.rhythm.find((c) => c.weekday === w && c.hour === h)?.requests ?? 0;
  const days = t("recap.weekdays").split(",");
  // five steps (like a contribution graph) instead of a continuous ramp — levels read, 12 % vs 17 % doesn't
  const fill = (v: number) =>
    v <= 0 ? "var(--hairline-2)" : `color-mix(in oklab, var(--accent) ${[22, 42, 62, 82, 100][Math.min(4, Math.floor(v * 5))]}%, transparent)`;
  return (
    <div className="flex flex-col gap-[3px]">
      {Array.from({ length: 7 }, (_, w) => (
        <div key={w} className="flex items-center gap-[3px]">
          <span className="w-5 text-[10px] text-ink-4">{days[w]}</span>
          {Array.from({ length: 24 }, (_, h) => {
            const v = at(w, h) / max;
            return <span key={h} className="aspect-square flex-1 rounded-[3px]" style={{ background: fill(v) }} title={`${days[w]} ${h}:00 · ${int(at(w, h))}`} />;
          })}
        </div>
      ))}
      <div className="mt-1 flex justify-between pl-6 text-[10px] text-ink-4">
        <span>0</span>
        <span>6</span>
        <span>12</span>
        <span>18</span>
        <span>23</span>
      </div>
    </div>
  );
}
