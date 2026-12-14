import type { Breakdown, Harness, ModelStats, ProviderConfig, QuotaView, ResourceSnapshot } from "@tokencup/contract";
import { useMemo } from "react";
import { useTranslation } from "react-i18next";
import { PageHeader } from "@/components/layout/PageHeader";
import { Card } from "@/components/ui/Card";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Skeleton } from "@/components/ui/misc";
import { useModelStats, useOverview, useProviders, useQuotas, useResources, useSettings, useSyncStatus } from "@/data/queries";
import { useToday, useWindowActive } from "@/hooks";
import { accountName, kindInfo, vendorMeta } from "@/lib/accounts";
import { bytes, cpuPct, int, shortModel, tokens, totalTokens } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { rangeFor } from "@/lib/range";
import { isOfficialLike } from "@/lib/switching";
import { CcSwitchTag } from "@/pages/quotas/KeyAccounts";
import { useRouteReady } from "@/perf/marks";

/**
 * Harness (read-only since 0.10.0, ACCOUNTS.md): one card per harness that has provider entries or usage.
 * It says what the harness uses (the entry with `activeInHarness`, else its official login), its main
 * model today, today's requests / tokens, tok/s and CPU / memory. Tokencup never switches anything.
 * CPU / memory come from `get_resources`, polled only while this window is visible.
 */
export function ToolsPage() {
  const { t } = useTranslation();
  const providers = useProviders();
  const quotas = useQuotas();
  const settings = useSettings().data;
  const sync = useSyncStatus();
  const active = useWindowActive();
  const resources = useResources(active).data;
  const day = useToday();
  const today = useMemo(() => rangeFor("today", day), [day]);
  const overview = useOverview(today).data;
  useRouteReady(!!quotas.data && !!overview);
  const models = useModelStats(today).data;

  const harnesses = useMemo(() => {
    const hs = new Set<Harness>();
    for (const p of providers.data ?? []) if (p.app) hs.add(p.app);
    for (const s of sync.data?.sources ?? []) if (s.detected) hs.add(s.harness);
    for (const b of overview?.byHarness ?? []) if (b.harness && b.requests > 0) hs.add(b.harness);
    // most used today first, then by name
    const req = (h: Harness) => overview?.byHarness.find((b) => b.harness === h)?.requests ?? 0;
    return [...hs].filter((h) => h !== "unknown").sort((a, b) => req(b) - req(a) || harnessMeta(a).name.localeCompare(harnessMeta(b).name));
  }, [providers.data, sync.data, overview]);

  const loading = !providers.data || !sync.data;
  return (
    <div className="px-2 pb-6">
      <PageHeader title={t("nav.tools")} subtitle={t("tools.subtitle")} />
      <div className="grid grid-cols-12 gap-4">
        {loading
          ? [0, 1, 2].map((k) => (
              <Card key={k} index={k} className="col-span-12 lg:col-span-6">
                <Skeleton className="h-[180px]" />
              </Card>
            ))
          : harnesses.map((h, i) => (
              <ToolCard
                key={h}
                h={h}
                index={i}
                entries={(providers.data ?? []).filter((p) => p.app === h)}
                official={officialAccount(quotas.data, h, settings)}
                today={overview?.byHarness.find((b) => b.harness === h)}
                model={mainModel(models, h)}
                tps={speedOf(models, h)}
                res={resources}
              />
            ))}
        {!loading && harnesses.length === 0 && <p className="col-span-12 px-1 text-[13px] text-ink-3">{t("tools.none")}</p>}
      </div>
    </div>
  );
}

/** The official login's account name for a harness ("Claude Max"), from its quota snapshot. */
function officialAccount(views: QuotaView[] | undefined, h: Harness, settings: Parameters<typeof accountName>[1]): string | null {
  const v = views?.filter((x) => x.snapshot.harness === h && !x.snapshot.providerId).sort((a, b) => b.snapshot.fetchedMs - a.snapshot.fetchedMs)[0];
  return v ? accountName(v.snapshot, settings, undefined, v.aliases) : null;
}

/** Today's output tok/s for a harness: request-weighted over its models that have timing. */
function speedOf(models: ModelStats[] | undefined, h: Harness): number | null {
  const rows = (models ?? []).filter((m) => m.harness === h && (m.outputTokensPerSec ?? 0) > 0);
  const n = rows.reduce((s, m) => s + m.requests, 0);
  return n > 0 ? rows.reduce((s, m) => s + (m.outputTokensPerSec ?? 0) * m.requests, 0) / n : null;
}

/** The model a harness used most today. */
function mainModel(models: ModelStats[] | undefined, h: Harness): string | null {
  return (models ?? []).filter((m) => m.harness === h).sort((a, b) => b.requests - a.requests)[0]?.model ?? null;
}

function ToolCard({
  h,
  index,
  entries,
  official,
  today,
  model,
  tps,
  res,
}: {
  h: Harness;
  index: number;
  entries: ProviderConfig[];
  official: string | null;
  today: Breakdown | undefined;
  model: string | null;
  tps: number | null;
  res: ResourceSnapshot | undefined;
}) {
  const { t } = useTranslation();
  const meta = harnessMeta(h);
  const current = entries.find((p) => p.activeInHarness) ?? null;

  /** "Kimi · 账号 2": platform · account; the official login when no entry is active */
  const describe = (p: ProviderConfig | null) => {
    if (!p || isOfficialLike(p)) return [t("providers.officialLogin"), official].filter(Boolean).join(" · ");
    const info = kindInfo(p.kind);
    const platform = info ? vendorMeta(info.vendor).name : null;
    return [...new Set([platform, p.name].filter(Boolean))].join(" · ");
  };

  const mine = res?.harnesses.filter((r) => r.harness === h) ?? [];
  const cpu = mine.reduce((s, r) => s + r.cpuPercent + r.childCpuPercent, 0);
  const mem = mine.reduce((s, r) => s + r.memoryBytes + r.childMemoryBytes, 0);

  return (
    <Card index={index} className="col-span-12 lg:col-span-6">
      <header className="flex items-start gap-3">
        <HarnessLogo harness={h} size={40} />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-baseline gap-x-2">
            <span className="font-display text-[17px] text-ink">{meta.name}</span>
            {h === "claude" && <span className="text-[11.5px] text-ink-3">{t("providers.alsoDesktop")}</span>}
          </div>
          <div className="mt-1 flex min-w-0 items-center gap-1.5 text-[13px]">
            <span className="shrink-0 text-ink-3">{t("tools.current")}</span>
            <span className="truncate text-ink">{describe(current)}</span>
            {current?.origin === "cc_switch" && <CcSwitchTag />}
          </div>
          {model && (
            <div className="mt-0.5 flex min-w-0 items-center gap-1.5 text-[12.5px]">
              <span className="shrink-0 text-ink-3">{t("tools.model")}</span>
              <span className="truncate font-mono text-[12px] text-ink-2" title={model}>
                {shortModel(model)}
              </span>
            </div>
          )}
        </div>
      </header>

      <div className="pl-stats num mt-3 flex flex-wrap gap-x-4 gap-y-1 border-t border-hairline-2 pt-2.5 text-[12px] text-ink-3">
        <span>{t("tools.requestsToday", { n: int(today?.requests ?? 0) })}</span>
        <span>{t("tools.tokensToday", { n: tokens(today ? totalTokens(today.tokens) : 0) })}</span>
        <span>{tps != null ? `${Math.round(tps)} tok/s` : "— tok/s"}</span>
        {mine.length > 0 && (
          <span title={t("tools.resourcesHint")}>
            {t("tools.resources", { cpu: res?.cpuReady ? cpuPct(cpu) : "—", mem: bytes(mem) })}
          </span>
        )}
      </div>
    </Card>
  );
}
