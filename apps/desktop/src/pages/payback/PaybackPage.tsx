import type { Subscription, SubscriptionRoi } from "@tokencup/contract";
import { ArrowUpRight, Check, ChevronDown, LayoutDashboard, Pencil, PiggyBank, Plus, Sparkles } from "lucide-react";
import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { PageHeader } from "@/components/layout/PageHeader";
import { DeviceFilter } from "@/components/ui/DeviceFilter";
import { useDeviceScope } from "@/lib/devices";
import { StackBar } from "@/components/charts/BarList";
import { Card, CardHeader } from "@/components/ui/Card";
import { HarnessStack, HarnessLogo } from "@/components/ui/HarnessLogo";
import { Skeleton, Stat } from "@/components/ui/misc";
import { BILLING_DAYS, Select } from "@/components/ui/Select";
import { RollingNumber } from "@/components/ui/RollingNumber";
import { CycleQuota } from "./CycleQuota";
import { useDetectedPlans, useQuotas, useSettings, useSubscriptionHistory, useUpdateSettings } from "@/data/queries";
import { useHour } from "@/hooks";
import { cn } from "@/lib/cn";
import { overviewFor } from "@/lib/subscriptionView";
import { planLabel, rowsOfVisible, splitSubscriptions, subscriptionState, subscriptionTags } from "@/lib/visibleSubs";
import { isDetected, planPatch } from "@/lib/plans";
import { BillingDate, MonthlyPrice } from "@/components/ui/BillingFields";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { RowCost } from "@/components/ui/Cost";
import { int, shortModel, tokens, totalTokens, usd } from "@/lib/format";
import { harnessMeta, modelColor } from "@/lib/harness";
import { addSums } from "@/lib/price";
import { CycleBars } from "./CycleBars";
import { sparkle, tuned } from "@/lib/tone";
import { useRouteReady } from "@/perf/marks";

const CYCLES = 12;

/** "订阅回本": per billing cycle, plan price vs. what the same usage costs at API rates. */
export function PaybackPage() {
  const { t } = useTranslation();
  const settings = useSettings();
  const history = useSubscriptionHistory(CYCLES, useDeviceScope());
  const quotas = useQuotas();
  // the accounts decide which cards are hidden or folded: wait for them (or their failure) so no card jumps
  const views = quotas.data;
  const ready = !!history.data && !!settings.data && (!!views || quotas.isError);
  const failed = (settings.isError && !settings.data) || (history.isError && !history.data);
  useRouteReady(ready || failed);
  const [showStale, setShowStale] = useState(false);

  const bySub = useMemo(() => {
    const m = new Map<string, SubscriptionRoi[]>();
    for (const r of history.data ?? []) m.set(r.subscription.id, [...(m.get(r.subscription.id) ?? []), r]);
    for (const v of m.values()) v.sort((a, b) => a.range.fromMs - b.range.fromMs);
    return m;
  }, [history.data]);

  // subscriptions whose account is hidden on 订阅 are left out; "已失效" ones (0.25.0) fold below, their past cycles
  // still there. The totals sum the cards shown (visibleSubs.ts)
  const all = settings.data?.subscriptions ?? [];
  const { shown: subs, stale } = splitSubscriptions(all, { hidden: settings.data?.hiddenAccounts, views });
  const tags = subscriptionTags(all, views, settings.data?.accountLabels, (x) => t("share.account", { x }));
  const current = subs.map((s) => bySub.get(s.id)?.at(-1)).filter((x): x is SubscriptionRoi => !!x);

  return (
    <div className="px-2 pb-6">
      <PageHeader title={t("nav.payback")} subtitle={t("payback.subtitle")}>
        <DeviceFilter />
      </PageHeader>
      <DetectedBanner />
      {failed ? (
        <ReadFailed busy={settings.isFetching || history.isFetching} retry={() => {
          if (settings.isError) void settings.refetch();
          if (history.isError) void history.refetch();
        }} />
      ) : !ready || !history.data ? (
        <div className="grid grid-cols-12 gap-4">
          <Card className="col-span-12">
            <Skeleton className="h-[180px]" />
          </Card>
          <Card className="col-span-12">
            <Skeleton className="h-[260px]" />
          </Card>
        </div>
      ) : subs.length + stale.length === 0 ? (
        <Empty allHidden={all.length > 0} />
      ) : (
        <div className="grid grid-cols-12 gap-4">
          {subs.length > 0 && <Totals current={current} history={rowsOfVisible(history.data, subs)} />}
          {subs.map((s, i) => (
            <SubscriptionCard key={s.id} displayName={planLabel(s, tags)} index={i + 1} sub={s} cycles={bySub.get(s.id) ?? []} />
          ))}
          {stale.length > 0 && (
            <button
              type="button"
              onClick={() => setShowStale((x) => !x)}
              aria-expanded={showStale}
              title={t("quotas.staleHint")}
              className="col-span-12 mt-1 inline-flex items-center gap-1.5 justify-self-start px-1 text-[12.5px] text-ink-3 hover:text-ink"
            >
              <ChevronDown size={14} className={cn("transition-transform", showStale && "rotate-180")} />
              {t("quotas.staleSection", { count: stale.length })}
            </button>
          )}
          {showStale && stale.map((s, i) => <SubscriptionCard key={s.id} displayName={planLabel(s, tags)} index={subs.length + i + 1} sub={s} cycles={bySub.get(s.id) ?? []} />)}
        </div>
      )}
    </div>
  );
}

function Totals({ current, history }: { current: SubscriptionRoi[]; history: SubscriptionRoi[] }) {
  const { t } = useTranslation();
  const price = current.reduce((s, r) => s + r.priceUsd, 0);
  const api = current.reduce((s, r) => s + r.apiEquivalentUsd, 0);
  const projected = current.reduce((s, r) => s + (r.projectedApiEquivalentUsd ?? r.apiEquivalentUsd), 0);
  const lifetimePrice = history.reduce((s, r) => s + r.priceUsd, 0);
  const lifetimeApi = history.reduce((s, r) => s + r.apiEquivalentUsd, 0);
  const multiple = price > 0 ? api / price : 0;
  return (
    <Card
      index={0}
      className="col-span-12"
      padded={false}
      glow={[
        { tone: "amber", className: "-top-28 -left-10", size: 340 },
        { tone: "violet", className: "-right-16 -bottom-32", size: 380 },
      ]}
    >
      <div className="flex flex-wrap items-end justify-between gap-6 p-6">
        <div>
          <div className="flex items-center gap-2 text-[12.5px] font-medium text-ink-2">
            <PiggyBank size={15} className="text-accent" />
            {t("payback.thisCycle")}
          </div>
          <div className="mt-3 flex items-end gap-4">
            <RollingNumber value={api} format={(v) => usd(v, { decimals: 0 })} className="text-[64px] font-extralight text-ink" />
            <div className="mb-3 flex flex-col">
              <span className="text-[12px] text-ink-3">{t("payback.paid", { price: usd(price, { decimals: 0 }) })}</span>
              <span className={cn("num text-[22px] font-light", multiple >= 1 ? "text-good" : "text-ink-2")}>{multiple.toFixed(1)}×</span>
            </div>
          </div>
          <p className="mt-2 max-w-[520px] text-[12.5px] leading-relaxed text-ink-3">{t("payback.heroLine", { projected: usd(projected, { decimals: 0 }), x: price > 0 ? (projected / price).toFixed(1) : "—" })}</p>
        </div>
        <div className="grid grid-cols-2 gap-x-10 gap-y-4 sm:grid-cols-3">
          <Stat label={t("payback.projected")} value={usd(projected, { decimals: 0 })} sub={t("payback.atPace")} />
          <Stat label={t("payback.lifetime", { n: CYCLES })} value={usd(lifetimeApi, { compact: true, decimals: 0 })} sub={t("payback.lifetimeSub", { price: usd(lifetimePrice, { decimals: 0 }) })} />
          <Stat label={t("payback.saved")} value={<span className={lifetimeApi >= lifetimePrice ? "text-good" : ""}>{usd(lifetimeApi - lifetimePrice, { compact: true, decimals: 0 })}</span>} sub={t("payback.savedSub")} />
        </div>
      </div>
    </Card>
  );
}

export function SubscriptionCard({ sub, cycles, index, displayName }: { sub: Subscription; displayName: string; cycles: SubscriptionRoi[]; index: number }) {
  const { t, i18n } = useTranslation();
  const scope = useDeviceScope();
  const [sel, setSel] = useState<number | null>(null);
  const i = sel ?? cycles.length - 1;
  const c = cycles[i];
  const fmt = (ms: number) => new Date(ms).toLocaleDateString(i18n.language, { month: "short", day: "numeric" });
  const tint = harnessMeta(sub.harnesses[0]).color;
  const gpt = sub.harnesses.includes("codex");
  // price, billing day and start date are edited here, where the user reads them (same patch as Settings)
  const [editing, setEditing] = useState(false);
  const noPrice = !(sub.monthlyUsd > 0);
  return (
    <Card index={index} className="col-span-12" glow={[{ tone: index % 2 ? "coral" : "cyan", className: "-top-24 right-1/4", size: 300 }]}>
      <CardHeader
        hud={
          <span className="flex items-center gap-1.5">
            {sub.harnesses.map((h) => harnessMeta(h).short).join(" · ")}
            {sub.modelPrefixes.length > 0 && <span className="font-mono normal-case">· {sub.modelPrefixes.join(", ")}*</span>}
          </span>
        }
        title={
          <span className="flex items-center gap-2.5">
            <HarnessStack harnesses={sub.harnesses} size={24} />
            <span className="min-w-0 truncate" title={displayName}>{displayName}</span>
          </span>
        }
        extra={
          <span className="num flex items-center gap-1.5 text-[12px] text-ink-3">
            {noPrice ? (
              <PriceInline sub={sub} />
            ) : (
              <span>
                {usd(sub.monthlyUsd, { decimals: sub.monthlyUsd % 1 ? 2 : 0 })}
                {t("settings.perMonth")}
              </span>
            )}
            · <span>{t("payback.renews", { day: sub.billingDay })}</span>
            {isDetected(sub) && (
              <span className="rounded-full bg-accent-soft px-2 py-0.5 text-[10.5px] text-accent" title={t("settings.autoDetectedHint")}>
                {t("settings.autoDetected")}
              </span>
            )}
            <Link
              to={overviewFor(sub.id)}
              title={t("subView.open")}
              aria-label={t("subView.open")}
              aria-description={displayName}
              className="grid size-7 place-items-center rounded-full text-ink-3 hover:bg-accent-soft hover:text-ink"
            >
              <LayoutDashboard size={13} />
            </Link>
            <button
              type="button"
              onClick={() => setEditing((v) => !v)}
              aria-expanded={editing}
              title={t("payback.edit")}
              aria-label={t("payback.edit")}
              aria-description={displayName}
              className={cn("grid size-7 place-items-center rounded-full hover:bg-accent-soft hover:text-ink", editing ? "bg-accent-soft text-ink" : "text-ink-3")}
            >
              <Pencil size={13} />
            </button>
          </span>
        }
      />
      {editing && <PlanEditor sub={sub} onDone={() => setEditing(false)} />}
      {!c ? (
        <div className="py-10 text-center text-[12.5px] text-ink-3">{t("payback.noCycles")}</div>
      ) : (
        <div className="grid grid-cols-12 gap-6">
          <div className="col-span-12 lg:col-span-4">
            <div className="hud">
              {fmt(c.range.fromMs)} – {fmt(c.range.toMs - 1)}
              {c.inProgress && <span className="ml-1.5 text-accent">· {t("payback.inProgress")}</span>}
            </div>
            {c.planChangedMs != null && c.plan && (
              <div className="num mt-1 text-[11.5px] text-ink-3">
                {cycles[i - 1]?.plan && cycles[i - 1]?.plan !== c.plan ? `${planName(cycles[i - 1]?.plan ?? "", gpt)} ` : ""}→ {planName(c.plan, gpt)} ·{" "}
                {fmt(c.planChangedMs)}
              </div>
            )}
            <div className="mt-2 flex items-end gap-3">
              <span className="num text-[44px] leading-none font-extralight text-ink">
                <CapUnit text={usd(c.apiEquivalentUsd, { decimals: 0 })} />
              </span>
              <span className={cn("num mb-1 rounded-full px-2 py-0.5 text-[13px]", c.multiple >= 1 ? "bg-[color-mix(in_oklab,var(--good)_14%,transparent)] text-good" : "sunken text-ink-3")}>
                {c.multiple.toFixed(1)}×
              </span>
            </div>
            <PaybackMeter roi={c} tint={tint} />
            <div className="mt-4 grid grid-cols-2 gap-3">
              <Stat label={t("overview.tokens")} value={tokens(totalTokens(c.tokens))} />
              <Stat label={t("overview.requests")} value={int(c.requests)} />
            </div>
          </div>
          <div className="col-span-12 lg:col-span-5">
            <div className="hud mb-1">{t("payback.cycles")}</div>
            <CycleBars cycles={cycles} selected={i} onSelect={setSel} tint={tint} />
          </div>
          <div className="col-span-12 lg:col-span-3">
            <div className="hud mb-2">{t("payback.byModel")}</div>
            <StackBar parts={c.byModel.map((m) => ({ key: m.key, value: m.costUsd, color: modelColor(m.key) }))} height={10} />
            <ul className="mt-3 flex flex-col gap-1.5">
              {c.byModel.slice(0, 5).map((m) => (
                <li key={m.key} className="flex items-center gap-2 text-[12.5px]">
                  <span className="size-2 rounded-full" style={{ background: modelColor(m.key) }} />
                  <span className="min-w-0 flex-1 truncate text-ink">{shortModel(m.key)}</span>
                  <span className="num text-ink-2"><RowCost row={m} decimals={0} /></span>
                </li>
              ))}
              {c.byModel.length > 5 && (
                <li className="flex items-center gap-2 text-[12.5px] text-ink-3">
                  <span className="size-2 rounded-full bg-[var(--ring-track)]" />
                  <span className="min-w-0 flex-1 truncate">{t("common.other")} ({c.byModel.length - 5})</span>
                  <span className="num"><RowCost row={addSums(c.byModel.slice(5))} decimals={0} /></span>
                </li>
              )}
              {c.byModel.length === 0 && <li className="text-[12px] text-ink-4">{t("payback.noUsage")}</li>}
            </ul>
          </div>
          <CycleQuota sub={sub} range={c.range} scope={scope} />
        </div>
      )}
    </Card>
  );
}

/** Plan keys from the vendor's login (contract 0.12.1, `SubscriptionRoi.plan`) → display names. */
const PLAN_NAMES: Record<string, string> = {
  pro: "Pro",
  max_5x: "Max 5x",
  max_20x: "Max 20x",
  plus: "Plus",
  prolite: "Pro 100",
  promax: "Pro 500",
};
/** "pro" is Claude's $20 tier but ChatGPT's $200 one: the subscription's harness decides. */
const planName = (k: string, chatgpt: boolean) => (chatgpt && k === "pro" ? "Pro 200" : (PLAN_NAMES[k] ?? k));

/** A leading currency sign at 0.58em, hung from the cap line ("$668" → small "$" + 668). */
function CapUnit({ text }: { text: string }) {
  const m = /^([^\d-]+)(.*)$/.exec(text);
  if (!m) return <>{text}</>;
  return (
    <>
      <span className="pl-unit pl-unit-cap">{m[1]}</span>
      {m[2]}
    </>
  );
}

/** Patch one subscription the way Settings does: a detected plan whose dates are edited becomes `manual`. */
function usePatchPlan() {
  const settings = useSettings().data;
  const update = useUpdateSettings();
  return (id: string, p: Partial<Subscription>) => {
    if (!settings) return;
    update({ subscriptions: settings.subscriptions.map((x) => (x.id === id ? { ...x, ...planPatch(x, p) } : x)) });
  };
}

/**
 * Billing day saves on select. Price and date commit on Enter or blur
 * (each save refetches payback). The 自动获取 badge stays until a date is edited.
 */
function PlanEditor({ sub, onDone }: { sub: Subscription; onDone: () => void }) {
  const { t } = useTranslation();
  const patch = usePatchPlan();
  const field = "num h-7 rounded-full bg-surface-strong px-2 text-[12px] text-ink shadow-pill outline-none";
  return (
    <div className="sunken -mt-1 mb-4 flex flex-wrap items-center gap-x-4 gap-y-2 rounded-[18px] px-3.5 py-2.5 text-[11.5px] text-ink-3">
      <label className="flex items-center gap-1.5">
        {t("payback.price")}
        <MonthlyPrice label={t("payback.price")} value={sub.monthlyUsd} onSave={(monthlyUsd) => patch(sub.id, { monthlyUsd })} />
      </label>
      <span className="flex items-center gap-1.5">
        {t("settings.billingDay")}
        <Select trigger="field" value={String(sub.billingDay)} options={BILLING_DAYS} onChange={(v) => patch(sub.id, { billingDay: Number(v) })} label={t("settings.billingDay")} />
      </span>
      <label className="flex items-center gap-1.5">
        {t("settings.since")}
        <BillingDate sinceMs={sub.sinceMs} onSave={(sinceMs) => patch(sub.id, { sinceMs })} className={field} />
      </label>
      {isDetected(sub) && <span className="min-w-0 flex-1 text-[11px] text-ink-4">{t("payback.editHint")}</span>}
      <button
        type="button"
        onClick={(event) => {
          const invalid = event.currentTarget.parentElement?.querySelector<HTMLInputElement>('input[aria-invalid="true"]');
          if (invalid) invalid.focus();
          else onDone();
        }}
        className="ml-auto inline-flex h-7 items-center gap-1 rounded-full bg-capsule px-3 text-[12px] text-on-ink shadow-pill"
      >
        <Check size={12} />
        {t("payback.editDone")}
      </button>
    </div>
  );
}

/**
 * "填写价格 $[   ]/月": no price is known (a detected plan the backend can't price, e.g. Codex `prolite`, or a $0
 * entry such as "Antigravity 订阅"), so the price is asked right on the card. Saved on Enter / blur.
 */
function PriceInline({ sub }: { sub: Subscription }) {
  const { t } = useTranslation();
  const patch = usePatchPlan();
  return (
    <label className="inline-flex items-center gap-1.5 text-warn" title={t("settings.pricePrompt")}>
      {t("payback.setPrice")}
      <MonthlyPrice label={t("payback.setPrice")} value={sub.monthlyUsd} prompt onSave={(monthlyUsd) => patch(sub.id, { monthlyUsd })} />
    </label>
  );
}

/** Horizontal meter: fill = API-equivalent, tick = plan price, ghost = projection. */
function PaybackMeter({ roi, tint }: { roi: SubscriptionRoi; tint: string }) {
  const { t } = useTranslation();
  // elapsed share of the cycle: an hourly step is plenty
  const now = useHour();
  const proj = roi.projectedApiEquivalentUsd ?? roi.apiEquivalentUsd;
  const max = Math.max(roi.priceUsd * 1.15, proj, roi.apiEquivalentUsd) || 1;
  const p = (v: number) => `${Math.min(100, (v / max) * 100)}%`;
  const elapsed = roi.inProgress ? (now - roi.range.fromMs) / (roi.range.toMs - roi.range.fromMs) : 1;
  const c = tuned(tint);
  const sp = sparkle(tint); // Google family: the sparkle stops (lib/tone)
  const f = Math.min(100, (roi.apiEquivalentUsd / max) * 100);
  return (
    <div className="mt-4">
      <div className="relative h-2">
        <div className="absolute inset-0 overflow-hidden rounded-full" style={{ background: `color-mix(in oklab, ${c} 14%, transparent)` }}>
          {roi.inProgress && <div className="absolute inset-y-0 left-0 rounded-full opacity-30" style={{ width: p(proj), background: `repeating-linear-gradient(135deg, ${c} 0 3px, transparent 3px 6px)` }} />}
          <div className="pl-bar-fill pl-bar-in absolute inset-0 rounded-full" style={{ background: sp ? `linear-gradient(90deg, ${sp.join(", ")})` : `linear-gradient(90deg, color-mix(in oklab, ${c} 55%, white), ${c})`, transform: `translateX(${f - 100}%)` }} />
        </div>
        <div className="absolute -top-[3px] -bottom-[3px] w-px bg-ink" style={{ left: p(roi.priceUsd) }} title={t("payback.breakEven")} />
      </div>
      <div className="mt-2 flex justify-between text-[11px] text-ink-3">
        <span>{roi.inProgress ? t("payback.cycleElapsed", { pct: Math.round(elapsed * 100) }) : t("payback.closed")}</span>
        <span className="num">
          {t("payback.breakEven")} <span className="text-ink-2">{usd(roi.priceUsd, { decimals: 0 })}</span>
          {roi.inProgress && roi.projectedApiEquivalentUsd != null && <> · {t("payback.projShort", { v: usd(roi.projectedApiEquivalentUsd, { decimals: 0 }) })}</>}
        </span>
      </div>
    </div>
  );
}

function DetectedBanner() {
  const { t } = useTranslation();
  const plans = useDetectedPlans();
  const settings = useSettings();
  const update = useUpdateSettings();
  const subs = settings.data?.subscriptions ?? [];
  const views = useQuotas().data;
  // no suggestion for an account the user hid, or one that is "已失效"
  const ctx = { hidden: settings.data?.hiddenAccounts, views };
  const list = (plans.data ?? []).filter((p) => !p.alreadyConfigured && !subs.some((s) => s.id === p.suggestion.id) && subscriptionState(p.suggestion.id, ctx) === "shown");
  if (!settings.data || !list.length) return null;
  return (
    <Card index={0} variant="ink" className="mb-4" padded={false}>
      <div className="flex flex-wrap items-center gap-3 p-3 pl-4">
        <Sparkles size={15} className="text-accent" />
        <span className="text-[12.5px]">{t("payback.detected")}</span>
        {list.map((p) => (
          <button
            key={p.suggestion.id}
            type="button"
            onClick={() => update({ subscriptions: [...subs, p.suggestion] })}
            className="inline-flex h-8 items-center gap-2 rounded-full bg-white/10 py-1 pr-3 pl-1 text-[12px] ring-1 ring-white/10 transition hover:bg-white/15 active:scale-[0.97]"
          >
            <HarnessLogo harness={p.harness} size={22} />
            {p.suggestion.label}
            {p.suggestion.monthlyUsd > 0 && <span className="num opacity-60">{usd(p.suggestion.monthlyUsd)}</span>}
            <Plus size={12} />
          </button>
        ))}
      </div>
    </Card>
  );
}

/** No subscription configured; or all of them hidden on 订阅 (`allHidden`), then it points there. */
function Empty({ allHidden = false }: { allHidden?: boolean }) {
  const { t } = useTranslation();
  return (
    <Card className="flex min-h-[320px] items-center justify-center" glow={[{ tone: "amber", className: "-top-20 left-1/3", size: 380 }]}>
      <div className="flex flex-col items-center gap-3 py-16 text-center">
        <span className="sunken flex size-14 items-center justify-center rounded-full text-ink-3">
          <PiggyBank size={22} />
        </span>
        <div className="font-display text-[18px] font-light text-ink">{t(allHidden ? "payback.allHiddenTitle" : "payback.emptyTitle")}</div>
        <p className="max-w-[360px] text-[12.5px] text-ink-3">{t(allHidden ? "payback.allHiddenDesc" : "payback.emptyDesc")}</p>
        <Link to={allHidden ? "/quotas" : "/settings"} className="mt-1 inline-flex h-9 items-center gap-1 rounded-full bg-capsule px-4 text-[12.5px] text-on-ink shadow-pill">
          {t(allHidden ? "payback.goQuotas" : "payback.goSettings")} <ArrowUpRight size={13} />
        </Link>
      </div>
    </Card>
  );
}
