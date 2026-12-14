import type { LiveStats } from "@tokencup/contract";
import { ChevronRight } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Sparkline } from "@/components/charts/Sparkline";
import { Card } from "@/components/ui/Card";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Dot } from "@/components/ui/misc";
import { RollingNumber } from "@/components/ui/RollingNumber";
import { Sheet } from "@/components/ui/Sheet";
import { useLiveStats } from "@/data/queries";
import { usePanelActive } from "@/hooks";
import { int } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { liveSpeed, outputSessions, rateText, requestMedianSpeed } from "@/lib/live";

/** The numerator uses the full-precision rate, before the speedometer rounds it. */
const amount = (rate: number) => rateText(rate * 60, int);

function OutputDetail({ data, onClose }: { data: LiveStats; onClose: () => void }) {
  const { t } = useTranslation();
  const rows = [...(data.outputByHarness ?? [])].sort((a, b) => b.outputTokens - a.outputTokens);
  const speed = liveSpeed(data);
  const median = requestMedianSpeed(data);
  return (
    <Sheet open onClose={onClose} title={t("live.detail")} label={t("common.close")} width={440}>
      <div className="space-y-4 px-2 pt-2 pb-4 text-[12px] leading-relaxed text-ink-2">
        <div className="rounded-2xl bg-[var(--hairline-2)] px-4 py-3">
          <div className="flex flex-wrap items-baseline justify-between gap-x-3">
            <span className="text-[13px] font-medium text-ink">{t("overview.liveTps")}</span>
            <span className="num text-[18px] font-semibold text-ink">{rateText(speed)} tok/s</span>
          </div>
          <p className="mt-1">{t("live.speedHint")}</p>
        </div>
        {rows.length > 0 && (
          <section>
            <h3 className="mb-2 font-medium text-ink">{t("live.byTool")}</h3>
            <ul className="space-y-3">
              {rows.map((row) => {
                const meta = harnessMeta(row.harness);
                return (
                  <li key={row.harness} className="flex items-center gap-2.5">
                    <HarnessLogo harness={row.harness} size={20} />
                    <div className="min-w-0 flex-1">
                      <div className="flex items-baseline justify-between gap-2">
                        <span className="truncate text-[13px] font-medium text-ink">{meta.name}</span>
                        <span className="num shrink-0 font-medium text-ink">{rateText(row.outputTokens / 60)} tok/s</span>
                      </div>
                      <div className="my-1 h-1 overflow-hidden rounded-full bg-[var(--hairline-2)]">
                        <div className="h-full rounded-full" style={{ width: `${Math.min(100, (row.outputTokens / (data.outputTokensPerSec * 60)) * 100)}%`, background: meta.color }} />
                      </div>
                      <div className="num flex flex-wrap justify-between gap-x-2 text-[11.5px] text-ink-3">
                        <span>{t("live.output", { count: row.sessions })}</span>
                        <span>{t("live.amount", { n: rateText(row.outputTokens, int) })}</span>
                      </div>
                    </div>
                  </li>
                );
              })}
            </ul>
          </section>
        )}
        <div className="border-t border-hairline pt-3">
          <div className="flex flex-wrap justify-between gap-x-3 font-medium text-ink">
            <span>{data.activeSessions ? t("overview.activeSessions", { count: data.activeSessions }) : t("overview.idle")}</span>
            <span className="num">{median == null ? t("live.noTiming") : t("live.median", { n: rateText(median) })}</span>
          </div>
          <p className="mt-1">{t("live.recentHint")} {t("live.medianHint")}</p>
        </div>
        <p className="text-[11.5px] text-ink-3">{t("live.detailsScope")}</p>
      </div>
    </Sheet>
  );
}

/** One local window per reading. The details use the same snapshot, with no additional IPC. */
export function LiveCard() {
  const { t } = useTranslation();
  const [observe, active] = usePanelActive();
  const [open, setOpen] = useState(false);
  const query = useLiveStats(active);
  const data = query.data;
  const hist = data?.tokensPerSecSeries ?? [];
  const speed = liveSpeed(data);
  const median = requestMedianSpeed(data);
  const contributors = outputSessions(data);
  const last = data?.outputByHarness?.reduce((ms, r) => Math.max(ms, r.lastOutputMs), 0);
  const seconds = last && data ? Math.max(0, Math.floor((data.tsMs - last) / 1000)) : null;
  const status = query.isError ? t("pageStatus.retry") : !data ? t("live.loading")
    : speed ? contributors ? t("live.output", { count: contributors }) : t("live.recorded") : t("live.quiet");
  const recent = !data ? "—" : data.activeSessions ? t("overview.activeSessions", { count: data.activeSessions }) : t("overview.idle");
  return (
    <>
      <Card index={2} variant="ink" className="col-span-12 md:col-span-6 xl:col-span-4" glow={[{ tone: "coral", className: "-right-16 -bottom-24", size: 260 }]}>
        <div ref={observe} className="flex h-full flex-col">
          <div className="flex flex-wrap items-center justify-between gap-x-2">
            <h2 className="text-[12px] font-medium opacity-90" title={t("live.speedHint")}>{t("overview.liveTps")}</h2>
            <button
              type="button"
              className="-my-1.5 -mr-2 inline-flex min-h-8 items-center gap-1.5 rounded-full px-2 text-[11.5px] hover:bg-white/10"
              aria-label={query.isError ? t("pageStatus.retry") : `${t("live.detail")} · ${status}`}
              aria-haspopup={query.isError ? undefined : "dialog"}
              title={query.isError ? t("pageStatus.retry") : t("live.detail")}
              disabled={query.isError ? query.isFetching : !data}
              onClick={() => { if (query.isError) void query.refetch(); else setOpen(true); }}
            >
              <Dot color={speed && !query.isError ? "var(--accent)" : "#979ea6"} />
              {status}
              <ChevronRight aria-hidden size={13} className="-ml-1 opacity-75" />
            </button>
          </div>
          <div className="mt-4 flex items-end gap-2" title={t("live.speedHint")}>
            {speed == null || query.isError ? (
              <span className="num text-[56px] leading-none font-extralight">—</span>
            ) : (
              <RollingNumber value={speed} format={rateText} className={speed >= 100000 ? "text-[36px] font-extralight" : "text-[56px] font-extralight"} />
            )}
            <span className="mb-2 text-[13px] opacity-75">tok/s</span>
          </div>
          <div className="num mt-1.5 text-[12px] opacity-85">
            {query.isError ? t("live.failed") : speed ? <>
              {t("live.amount", { n: amount(speed) })}
              {seconds != null && <> · {seconds < 5 ? t("live.latest") : t("live.last", { n: seconds })}</>}
            </> : data ? t("live.wait") : " "}
          </div>
          <div className="mt-auto flex items-end justify-between gap-3 pt-4">
            <div className="flex shrink-0 flex-col gap-0.5 text-[11.5px]">
              <span className="opacity-85">{recent}</span>
              <span className="num" title={t("live.medianHint")}>
                {median != null ? t("live.median", { n: rateText(median) }) : t("live.noTiming")}
              </span>
            </div>
            <span className="min-w-0 max-w-[43%] flex-1 [&>svg]:w-full" title={t("widget.series")} role="img" aria-label={t("widget.series")}>
              <span className="mb-1 block text-right text-[10.5px] opacity-75">{t("live.trend")}</span>
              <Sparkline values={hist.length > 1 ? hist : [0, 0]} width={130} height={40} color="var(--accent)" min={0} />
            </span>
          </div>
        </div>
      </Card>
      {open && data && <OutputDetail data={data} onClose={() => setOpen(false)} />}
    </>
  );
}
