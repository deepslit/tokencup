import type { AppSettings, Harness, QuotaSnapshot } from "@tokencup/contract";
import { useQueryClient } from "@tanstack/react-query";
import { ChevronDown } from "lucide-react";
import { useEffect, useState } from "react";
import { useLocation } from "react-router";
import { useTranslation } from "react-i18next";
import { Card, CardHeader } from "@/components/ui/Card";
import { Field, Slider, Toggle } from "@/components/ui/form";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Segmented } from "@/components/ui/Segmented";
import { qk, useQuotas, useSyncStatus } from "@/data/queries";
import { relative } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { cn } from "@/lib/cn";
import { OFFICIAL_DEFAULT, officialMode, setOfficialMode, type QuotaMode } from "@/lib/quotaMode";
import { ManualAdd } from "./ManualAdd";

type P = { s: AppSettings; update: (p: Partial<AppSettings>) => void; index: number };

/**
 * Settings → 配额联网 (docs/design/PROVIDERS.md, ACCOUNTS.md). How Tokencup may contact each official
 * login's quota API (automatic / on refresh / off; Claude automatic by default since 0.10.0) and how
 * often. Accounts live on 订阅; the one manual step, adding an API key, is "高级 · 手动添加" here.
 */
export function QuotaNetworkSettings({ s, update, index }: P) {
  const { t } = useTranslation();
  return (
    <Card index={index} id="quota">
      <span id="providers" className="block -translate-y-4" />
      <CardHeader title={t("settings.quotaNetwork")} />
      <p className="-mt-1 mb-2 text-[12px] leading-relaxed text-ink-3">{t("settings.quotaNetworkDesc")}</p>
      <OfficialLogins s={s} update={update} />
      <Field label={t("settings.pollMinutes")}>
        <Slider value={s.quotaPollMinutes} min={1} max={30} onChange={(v) => update({ quotaPollMinutes: v })} format={(v) => `${v} min`} />
      </Field>
      <Advanced />
    </Card>
  );
}

/* ───────────────────── 1. official logins: network mode ───────────────────── */

function OfficialLogins({ s, update }: Omit<P, "index">) {
  const { t } = useTranslation();
  const qc = useQueryClient();
  const quotas = useQuotas();
  const sync = useSyncStatus();
  const detected = new Set(sync.data?.sources.filter((x) => x.detected).map((x) => x.harness) ?? []);
  const shown = (Object.keys(OFFICIAL_DEFAULT) as Harness[]).filter((h) => ["claude", "codex", "antigravity", "kimi"].includes(h) || detected.has(h));
  const set = (patch: Partial<AppSettings>) => {
    update(patch);
    // the backend re-polls on settings change; refresh our view shortly after
    setTimeout(() => void qc.invalidateQueries({ queryKey: qk.quotas }), 400);
  };
  const status = (h: Harness) =>
    quotas.data
      ?.filter((v) => v.snapshot.harness === h && !v.snapshot.providerId)
      .sort((a, b) => b.snapshot.fetchedMs - a.snapshot.fetchedMs)[0]?.snapshot;

  return (
    <>
      <Field label={t("settings.quotaAuto")} desc={t("providers.autoDesc")}>
        <Toggle checked={s.quotaNetworkAuto} onChange={(v) => set({ quotaNetworkAuto: v })} label={t("settings.quotaAuto")} />
      </Field>
      {shown.map((h) => {
        const mode = officialMode(h, s);
        const snap = status(h);
        const name = (
          <span className="flex items-center gap-2.5">
            <HarnessLogo harness={h} size={24} />
            {harnessMeta(h).name}
          </span>
        );
        const domestic = OFFICIAL_DEFAULT[h] === "auto";
        const options: QuotaMode[] = domestic ? ["auto", "off"] : ["auto", "refresh", "off"];
        return (
          <Field key={h} label={name} desc={mode === "off" ? t("settings.quotaOff") : <SnapStatus snap={snap} mode={mode} />}>
            <Segmented<QuotaMode>
              size="sm"
              value={mode}
              onChange={(m) => set(setOfficialMode(h, m, s))}
              options={options.map((m) => ({ value: m, label: t(`providers.mode.${m}`) }))}
            />
          </Field>
        );
      })}
    </>
  );
}

/** 高级 · 手动添加: an API key / coding plan. Folded: zero-config needs nothing here (ACCOUNTS.md §5). */
function Advanced() {
  const { t } = useTranslation();
  const { hash } = useLocation();
  const [open, setOpen] = useState(hash === "#manual-add");
  useEffect(() => { if (hash === "#manual-add") setOpen(true); }, [hash]);
  return (
    <div id="manual-add" className="mt-3 border-t border-hairline-2 pt-3">
      <button
        type="button"
        onClick={() => setOpen((x) => !x)}
        aria-expanded={open}
        className="inline-flex items-center gap-1.5 text-[12.5px] text-ink-2 hover:text-ink"
      >
        <ChevronDown size={14} className={cn("transition-transform", open && "rotate-180")} />
        {t("settings.manualAdd")}
      </button>
      {open && <ManualAdd onDone={() => setOpen(false)} />}
    </div>
  );
}

function SnapStatus({ snap, mode }: { snap: QuotaSnapshot | undefined; mode?: QuotaMode }) {
  const { t } = useTranslation();
  if (snap?.error) return <span className="text-bad">{snap.error}</span>;
  if (!snap) return <>{mode === "refresh" ? t("providers.refreshPending") : t("settings.quotaNotFound")}</>;
  return <>{mode === "refresh" ? t("providers.refreshOk", { time: relative(snap.fetchedMs) }) : t("settings.quotaOk", { time: relative(snap.fetchedMs) })}</>;
}
