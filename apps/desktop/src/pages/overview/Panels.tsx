import { HarnessLogo } from "@/components/ui/HarnessLogo";
import type { Breakdown, Overview } from "@tokencup/contract";
import { useTranslation } from "react-i18next";
import { BarList, StackBar } from "@/components/charts/BarList";
import { Card, CardHeader } from "@/components/ui/Card";
import { RowCost } from "@/components/ui/Cost";
import { Dot, Skeleton } from "@/components/ui/misc";
import { Ring } from "@/components/ui/Ring";
import { useDevices } from "@/data/queries";
import { DeviceIcon } from "@/components/ui/DeviceFilter";
import { deviceColor, localDevice } from "@/lib/devices";
import { int, pct, relative, shortModel, tokens, totalTokens, usd } from "@/lib/format";
import { addSums } from "@/lib/price";
import { harnessMeta, modelColor } from "@/lib/harness";
import { countModels } from "@/lib/modelTier";

/** Token composition + cache efficiency. */
export function TokenMixCard({ data }: { data: Overview | undefined }) {
  const { t } = useTranslation();
  if (!data) return <SkeletonCard index={3} className="col-span-12 md:col-span-6 xl:col-span-4" />;
  const tk = data.tokens;
  const parts = [
    { key: "cacheRead", value: tk.cacheRead, color: "var(--cyan)", label: t("overview.cacheRead") },
    { key: "cacheWrite", value: tk.cacheWrite + tk.cacheWrite1h, color: "var(--violet)", label: t("overview.cacheWrite") },
    { key: "input", value: tk.input, color: "var(--ink-3)", label: t("overview.input") },
    { key: "output", value: tk.output, color: "var(--accent)", label: t("overview.output") },
  ];
  const total = totalTokens(tk) || 1;
  return (
    <Card index={3} className="col-span-12 md:col-span-6 xl:col-span-4">
      <CardHeader hud={t("overview.tokenMix")} title={`${tokens(totalTokens(tk))} tokens`} />
      <div className="flex items-center gap-4">
        <Ring value={data.cacheHitRate * 100} size={72} stroke={6} color="var(--cyan)">
          <span className="num text-[14px] text-ink">{pct(data.cacheHitRate)}</span>
        </Ring>
        <div className="min-w-0 flex-1">
          <div className="text-[12px] text-ink-3">{t("overview.cacheHit")}</div>
          <div className="num mt-0.5 text-[18px] font-light text-good">{t("overview.cacheSaved", { amount: usd(data.cacheSavingsUsd) })}</div>
        </div>
      </div>
      <div className="mt-4">
        <StackBar parts={parts} height={8} />
        <div className="tc-mix mt-3 grid grid-cols-2 gap-x-4 gap-y-1.5">
          {parts.map((p) => (
            <div key={p.key} className="flex items-center gap-2 text-[12px]">
              <Dot color={p.color} />
              <span className="flex-1 text-ink-3">{p.label}</span>
              <span className="num text-ink">{tokens(p.value)}</span>
              <span className="num w-9 text-right text-[11px] text-ink-4">{pct(p.value / total)}</span>
            </div>
          ))}
        </div>
      </div>
    </Card>
  );
}

export function HarnessCard({ data }: { data: Overview | undefined }) {
  const { t } = useTranslation();
  if (!data) return <SkeletonCard index={4} className="col-span-12 xl:col-span-4" />;
  const total = data.byHarness.reduce((s, b) => s + b.costUsd, 0) || 1;
  return (
    <Card index={4} className="col-span-12 xl:col-span-4">
      <CardHeader hud={t("overview.byHarness")} title={`${data.byHarness.length} harness`} />
      <StackBar parts={data.byHarness.map((b) => ({ key: b.key, value: b.costUsd, color: harnessMeta(b.harness).color }))} />
      <ul className="mt-4 flex flex-col gap-2.5">
        {data.byHarness.map((b) => {
          const h = harnessMeta(b.harness);
          return (
            <li key={b.key} className="flex items-center gap-2.5 text-[13px]">
              <HarnessLogo harness={b.harness} size={22} />
              <span className="flex-1 text-ink">{h.name}</span>
              <span className="num text-[11.5px] text-ink-3">{tokens(totalTokens(b.tokens))}</span>
              <span className="num w-16 text-right text-ink">
                <RowCost row={b} />
              </span>
              <span className="num w-10 text-right text-[11.5px] text-ink-4">{pct(b.costUsd / total)}</span>
            </li>
          );
        })}
      </ul>
    </Card>
  );
}

export function ProjectsCard({ data }: { data: Overview | undefined }) {
  const { t } = useTranslation();
  if (!data) return <SkeletonCard index={5} className="col-span-12 lg:col-span-6" />;
  return (
    <Card index={5} className="col-span-12 lg:col-span-6">
      <CardHeader hud={t("overview.byProject")} title={`${data.activeProjects} ${t("common.projects")}`} />
      <BarList
        rows={data.byProject.slice(0, 6).map((b) => ({
          key: b.key,
          label: b.key === "__other__" ? t("common.other") : b.label,
          value: b.costUsd,
          display: <RowCost row={b} />,
          sub: `${b.sessions} ${t("common.sessions")}`,
          color: "var(--accent)",
        }))}
      />
    </Card>
  );
}

export function ModelsCard({ data }: { data: Overview | undefined }) {
  const { t } = useTranslation();
  if (!data) return <SkeletonCard index={6} className="col-span-12 lg:col-span-6" />;
  return (
    <Card index={6} className="col-span-12 lg:col-span-6">
      <CardHeader hud={t("overview.byModel")} title={`${countModels(data.byModel.map((b) => b.key))} models`} />
      <BarList
        rows={data.byModel.slice(0, 6).map((b: Breakdown) => ({
          key: b.key,
          label: <span className="font-mono text-[12.5px]">{b.key === "__other__" ? t("common.other") : shortModel(b.label)}</span>,
          value: b.costUsd,
          display: <RowCost row={b} />,
          sub: `${int(b.requests)} req`,
          color: modelColor(b.key),
          leading: <Dot color={modelColor(b.key)} className="relative" />,
        }))}
      />
    </Card>
  );
}

/**
 * 按设备 (multi-device sync, MULTI-DEVICE.md §7): shown when `byDevice` has more than one entry. One capsule
 * split by device, then a row per device. This device is always first and keeps the accent colour.
 */
export function DevicesCard({ data }: { data: Overview | undefined }) {
  const { t } = useTranslation();
  const devices = useDevices().data;
  const rows = data?.byDevice;
  if (!rows || rows.length < 2) return null;
  const me = localDevice(devices)?.id;
  const sorted = [...rows].sort((a, b) => (a.key === me ? -1 : b.key === me ? 1 : b.costUsd - a.costUsd));
  const sum = sorted.reduce((s, b) => s + b.costUsd, 0);
  const total = sum || 1;
  const info = (id: string) => devices?.find((d) => d.id === id);
  return (
    <Card index={5} className="col-span-12">
      <CardHeader
        hud={t("devices.byDevice")}
        title={t("devices.count", { count: sorted.length })}
        // the combined figure the split adds up to (byDevice sums to the all-devices total)
        extra={
          <span className="num shrink-0 text-[12.5px] text-ink-3">
            {t("devices.filterAll")} <span className="mr-1.5 text-ink"><RowCost row={addSums(sorted)} /></span>
          </span>
        }
      />
      <StackBar parts={sorted.map((b, i) => ({ key: b.key, value: b.costUsd, color: deviceColor(i) }))} />
      <ul className="mt-4 grid grid-cols-1 gap-x-8 gap-y-2.5 xl:grid-cols-2">
        {sorted.map((b, i) => {
          const d = info(b.key);
          return (
            <li key={b.key} className="flex items-center gap-2.5 text-[13px]">
              <span className="sunken flex size-7 shrink-0 items-center justify-center rounded-full" style={{ color: deviceColor(i) }}>
                <DeviceIcon kind={d?.kind} size={14} />
              </span>
              <span className="min-w-0 flex-1 truncate text-ink">
                {b.label}
                {b.key === me && <span className="ml-1.5 text-[11.5px] text-ink-4">{t("devices.filterLocal")}</span>}
                {d && d.link === "paired" && d.lastSyncMs && (
                  <span className="ml-1.5 text-[11.5px] text-ink-4">· {t("devices.lastSync", { time: relative(d.lastSyncMs) })}</span>
                )}
              </span>
              <span className="num text-[11.5px] text-ink-3">{b.sessions} {t("common.sessions")}</span>
              <span className="num w-16 text-right text-ink">
                <RowCost row={b} />
              </span>
              <span className="num w-10 text-right text-[11.5px] text-ink-4">{pct(b.costUsd / total)}</span>
            </li>
          );
        })}
      </ul>
    </Card>
  );
}

function SkeletonCard({ index, className }: { index: number; className: string }) {
  return (
    <Card index={index} className={className}>
      <div className="flex flex-col gap-3">
        <Skeleton className="h-3 w-20" />
        <Skeleton className="h-5 w-32" />
        <Skeleton className="h-24" />
      </div>
    </Card>
  );
}
