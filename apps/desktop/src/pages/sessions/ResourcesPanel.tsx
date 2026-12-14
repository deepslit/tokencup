import type { HarnessResources, ResourceSnapshot } from "@tokencup/contract";
import { useTranslation } from "react-i18next";
import { Card, CardHeader } from "@/components/ui/Card";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Skeleton } from "@/components/ui/misc";
import { useResources } from "@/data/queries";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { usePanelActive } from "@/hooks";
import { bytes, cpuPct } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";

/**
 * "资源占用" — CPU / memory per harness (contract 0.8.1, docs/design/RESOURCES.md). Pull-based: polls
 * every 5 s only while this panel is on screen; the backend samples nothing
 * otherwise. The first sample after a pause has no CPU yet (`cpuReady` false) → "—", never 0 %.
 */
export function ResourcesPanel() {
  const { t } = useTranslation();
  const [panel, active] = usePanelActive();
  const { data, isError, refetch, isFetching } = useResources(active);
  const ready = data?.cpuReady ?? false;
  const cpu = (p: number) => (ready ? cpuPct(p) : "—");

  return (
    <Card ref={panel} index={0}>
      <CardHeader
        hud={t("resources.hud")}
        title={t("resources.title")}
        extra={
          data && !isError && (
            <span className="num text-[12px] text-ink-3" title={t("resources.totalHint")}>
              {t("resources.total", { cpu: cpu(data.totalCpuPercent), mem: bytes(data.totalMemoryBytes) })}
            </span>
          )
        }
      />
      {isError ? (
        <ReadFailed retry={refetch} busy={isFetching} />
      ) : !data ? (
        <Skeleton className="h-24" />
      ) : data.harnesses.length === 0 ? (
        <p className="text-[12.5px] text-ink-3">{t("resources.none")}</p>
      ) : (
        <ul className="-mx-2 flex flex-col">
          <li className="grid grid-cols-[22px_minmax(0,1fr)_150px_190px] items-center gap-3 px-2 pb-1 text-[11px] text-ink-4">
            <span />
            <span />
            <span className="text-right">{t("resources.self")}</span>
            <span className="text-right">{t("resources.children")}</span>
          </li>
          {data.harnesses.map((r) => (
            <Row key={`${r.harness}:${r.variant ?? ""}`} r={r} cpu={cpu} />
          ))}
        </ul>
      )}
      {data && !isError && <Footer data={data} cpu={cpu} />}
    </Card>
  );
}

function Row({ r, cpu }: { r: HarnessResources; cpu: (p: number) => string }) {
  const { t } = useTranslation();
  const name = r.variant ?? harnessMeta(r.harness).name;
  return (
    <li className="grid grid-cols-[22px_minmax(0,1fr)_150px_190px] items-center gap-3 rounded-[14px] px-2 py-1.5 text-[12.5px] hover:bg-[var(--hairline-2)]">
      <HarnessLogo harness={r.harness} size={22} />
      <span className="min-w-0 truncate text-ink">
        {name}
        {r.processes > 1 && <span className="ml-1.5 text-[11px] text-ink-3">{t("resources.processes", { n: r.processes })}</span>}
      </span>
      <span className="num text-right text-ink-2">
        <span className="text-ink">{cpu(r.cpuPercent)}</span> · {bytes(r.memoryBytes)}
      </span>
      <span className="num truncate text-right text-ink-3" title={t("resources.childrenHint")}>
        {r.childProcesses > 0 ? (
          <>
            <span className="text-ink-2">{cpu(r.childCpuPercent)}</span> · {bytes(r.childMemoryBytes)}
            <span className="ml-1.5 text-[11px]">{t("resources.commands", { n: r.childProcesses })}</span>
          </>
        ) : (
          "—"
        )}
      </span>
    </li>
  );
}

/** Tokencup's own usage, split (contract 0.24.0, PERF-10X.md): 后台 = its own process; 界面 = its WebView2 processes,
 *  already inside the Tokencup totals (Task Manager lists those as Microsoft Edge WebView2). */
function Footer({ data, cpu }: { data: ResourceSnapshot; cpu: (p: number) => string }) {
  const { t } = useTranslation();
  const ui = { cpu: data.appUiCpuPercent, mem: data.appUiMemoryBytes };
  return (
    <div className="num mt-2 flex flex-wrap items-center justify-between gap-x-4 gap-y-1 border-t border-hairline-2 pt-2.5 text-[11.5px] text-ink-3">
      <span title={t("resources.uiHint")}>
        {t("resources.appSplit", {
          bgCpu: cpu(Math.max(0, data.appCpuPercent - ui.cpu)),
          bgMem: bytes(Math.max(0, data.appMemoryBytes - ui.mem)),
          uiCpu: cpu(ui.cpu),
          uiMem: bytes(ui.mem),
        })}
      </span>
      <span>{t("resources.machine", { n: data.cpuCount })}</span>
      <span className="basis-full text-[11px] text-ink-4">{t("resources.uiNote")}</span>
    </div>
  );
}
