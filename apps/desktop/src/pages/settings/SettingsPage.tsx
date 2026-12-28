import { reportDate, availableZones } from "../../lib/reportTime.ts";
import type { AppSettings, Harness, MotionPref, Subscription, ThemePref, WidgetSize } from "@tokencup/contract";
import { ArrowUpRight, Check, Plus, RefreshCw, Trash2, X } from "lucide-react";
import { Link, useLocation } from "react-router";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useState, useSyncExternalStore, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { PageHeader } from "@/components/layout/PageHeader";
import { Card, CardHeader } from "@/components/ui/Card";
import { DesktopWarning } from "./DesktopWarning";
import { EditField } from "./EditField";
import { Chip, Field, Slider, Toggle } from "@/components/ui/form";
import { SIZE_MODULES, toggleModule, visibleModules } from "@/widget/modules";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { Segmented } from "@/components/ui/Segmented";
import { BILLING_DAYS, Select } from "@/components/ui/Select";
import { Skeleton } from "@/components/ui/misc";
import { useEnhancedCollection, useDetectedPlans, useHistorySources, useQuotas, useRoi, useSettings, useSyncNow, useUpdateSettings, useWidgetVisibility } from "@/data/queries";
import { DEFAULT_PALETTE, PALETTE_SWATCHES, PALETTES, paletteOf, type PaletteId } from "@/lib/palette";
import { useOsReducedMotion } from "@/lib/motionPref";
import { cn } from "@/lib/cn";
import { shortcutKeys } from "@/lib/shortcuts";
import { int, relative, usd } from "@/lib/format";
import { ALL_HARNESSES, HARNESS, harnessMeta } from "@/lib/harness";
import { accountPlan, isDetected, needsPrice, planPatch, removePlan } from "@/lib/plans";
import { BillingDate } from "@/components/ui/BillingFields";
import { ConfirmAction } from "@/components/ui/ConfirmAction";
import { ReadFailed } from "@/components/ui/ReadFailed";
import { rangeFor } from "@/lib/range";
import { planLabel, subscriptionState, subscriptionTags } from "@/lib/visibleSubs";
import { spring } from "@/lib/motion";
import { DeviceSyncSettings } from "./DeviceSyncSettings";
import { HistorySources } from "./HistorySources";
import { PriceSettings } from "./PriceSettings";
import { UpdateSettings } from "@/components/layout/Updates";
import { ProjectsSettings } from "./ProjectsSettings";
import { QuotaNetworkSettings } from "./QuotaNetworkSettings";
import { StatuslineSettings } from "./StatuslineSettings";
import { useRouteReady } from "@/perf/marks";
import { PageAgain, usePageShown } from "@/components/layout/pageReady";
import { categoryFor, SettingsIndex } from "./SettingsIndex";
import "@/styles/settings.css";

export function SettingsPage() {
  const { t } = useTranslation();
  const settings = useSettings();
  const { data } = settings;
  const { hash } = useLocation();
  const active = categoryFor(hash);
  useRouteReady(!!data || settings.isError);
  const update = useUpdateSettings();

  return (
    <div className="px-2 pb-6">
      <HashScroll ready={!!data} />
      <PageHeader title={t("nav.settings")} />
      <div className="tc-settings-grid">
        <SettingsIndex active={active} />
        <div id="settings-content" className="tc-settings-content flex min-w-0 flex-col gap-4">
          <PageAgain.Provider value>
            {!data ? <Card>{settings.isError
              ? <ReadFailed busy={settings.isFetching} retry={() => settings.refetch()} />
              : <Skeleton className="h-[440px]" />}</Card> : (
              <>
                {active === "appearance" && <><Appearance s={data} update={update} /><General s={data} update={update} /></>}
                {active === "widget" && <WidgetSettings s={data} update={update} />}
                {active === "subscriptions" && <Subscriptions s={data} update={update} />}
                {active === "budget" && <Budget s={data} update={update} />}
                {active === "quota" && <QuotaNetworkSettings s={data} update={update} index={4} />}
                {active === "prices" && <PriceSettings s={data} update={update} index={5} />}
                {active === "updates" && <UpdateSettings s={data} update={update} />}
                {active === "projects" && <ProjectsSettings s={data} update={update} index={2} />}
                {active === "sources" && <Sources s={data} update={update} />}
                {active === "devices" && <DeviceSyncSettings s={data} update={update} index={6} />}
                {active === "statusline" && <StatuslineSettings index={7} />}
              </>
            )}
          </PageAgain.Provider>
        </div>
      </div>
    </div>
  );
}

/** Existing links may address an individual field or a subsection that appears after its read completes. */
function HashScroll({ ready }: { ready: boolean }) {
  const { hash } = useLocation();
  const shown = usePageShown();
  useEffect(() => {
    if (!ready || !shown) return;
    const main = document.querySelector("main");
    const id = hash.slice(1);
    if (!main) return;
    main.scrollTop = 0;
    if (!["manual-add", "general", "desktop-hotkey", "desktop-startup"].includes(id)) return;
    const target = document.getElementById(id);
    if (!target) return;
    const f = requestAnimationFrame(() => target.scrollIntoView({ block: "nearest" }));
    return () => cancelAnimationFrame(f);
  }, [ready, shown, hash]);
  return null;
}

type P = { s: AppSettings; update: (p: Partial<AppSettings>) => void };

function Section({ index, hud, title, desc, children, id }: { index: number; hud?: string; title: string; desc?: ReactNode; children: ReactNode; id?: string }) {
  return (
    <Card index={index} id={id}>
      <CardHeader hud={hud} title={title} />
      {desc && <p className="-mt-1 mb-2 text-[12px] leading-relaxed text-ink-3">{desc}</p>}
      {children}
    </Card>
  );
}

function StatisticsZone({ s, update }: P) {
  const { t } = useTranslation();
  const [search, setSearch] = useState("");
  const value = s.statisticsTimeZone ?? "";
  const zones = [...new Set([...(value ? [value] : []), ...availableZones()])];
  const options = [{ value: "", label: t("settings.systemZone") }, ...zones.map((id) => ({
    value: id, label: id === "Asia/Shanghai" ? t("settings.beijingZone") : id.replaceAll("_", " "),
  }))];
  const term = search.trim().toLowerCase();
  const matches = options.filter((o) => !term || (o.label + " " + o.value).toLowerCase().includes(term));
  return (
    <Field label={t("settings.statisticsZone")} desc={t("settings.statisticsZoneDesc")}>
      <div className="flex w-52 flex-col gap-1.5">
        <input type="search" aria-label={t("settings.findZone")} placeholder={t("settings.findZone")}
          className="rounded-lg border border-line bg-transparent px-2.5 py-1.5 text-[12px] text-ink outline-none focus:border-accent"
          value={search} onChange={(e) => setSearch(e.target.value)} />
        {matches.length ? <Select value={value} label={t("settings.statisticsZone")} trigger="field" align="end"
          shown={options.find((o) => o.value === value)?.label} options={matches}
          onChange={(id) => { setSearch(""); update({ statisticsTimeZone: id || null }); }} />
          : <span className="text-xs text-ink-3">{t("settings.noZone")}</span>}
      </div>
    </Field>
  );
}

function Appearance({ s, update }: P) {
  const { t } = useTranslation();
  const osReduced = useOsReducedMotion();
  const motion = s.motion ?? "system";
  return (
    <Section index={0} id="appearance" title={t("settings.appearance")}>
      <Field label={t("settings.theme")}>
        <Segmented<ThemePref>
          size="sm"
          value={s.theme}
          onChange={(v) => update({ theme: v })}
          options={(["system", "light", "dark"] as const).map((v) => ({ value: v, label: t(`theme.${v}`) }))}
        />
      </Field>
      <Field label={t("settings.palette")} desc={t("settings.paletteDesc")}>
        <Segmented<PaletteId>
          size="sm"
          value={paletteOf(s.palette)}
          onChange={(v) => update({ palette: v === DEFAULT_PALETTE ? null : v })}
          options={PALETTES.map((v) => ({
            value: v,
            label: (
              <span className="inline-flex items-center gap-1.5">
                <span className="inline-flex -space-x-0.5" aria-hidden>
                  {PALETTE_SWATCHES[v].slice(0, 4).map((c) => (
                    <span key={c} className="size-2 rounded-full ring-1 ring-black/20" style={{ background: c }} />
                  ))}
                </span>
                {t(`paletteName.${v}`)}
              </span>
            ),
          }))}
        />
      </Field>
      <Field label={t("settings.motion")} desc={motion === "system" && osReduced ? t("settings.motionOsReduced") : undefined}>
        <Segmented<MotionPref>
          size="sm"
          value={motion}
          onChange={(v) => update({ motion: v })}
          options={(["system", "always", "off"] as const).map((v) => ({ value: v, label: t(`motion.${v}`) }))}
        />
      </Field>
      <Field label={t("settings.language")}>
        <Segmented
          size="sm"
          value={s.language.startsWith("zh") ? "zh-CN" : "en"}
          onChange={(v) => update({ language: v })}
          options={[
            { value: "zh-CN", label: "简体中文" },
            { value: "en", label: "English" },
          ]}
        />
      </Field>
      <StatisticsZone s={s} update={update} />
    </Section>
  );
}

function Subscriptions({ s, update }: P) {
  const { t } = useTranslation();
  const range = rangeFor("30d");
  const roi = useRoi(range);
  const plans = useDetectedPlans();
  const views = useQuotas().data;
  const tags = subscriptionTags(s.subscriptions, views, s.accountLabels, (x) => t("share.account", { x }));
  const [removeId, setRemoveId] = useState<string | null>(null);
  const [resume, setResume] = useState(false);
  const [undo, setUndo] = useState<{ plan: Subscription; displayName: string; index: number; wasDismissed: boolean } | null>(null);
  const removed = undo && !s.subscriptions.some((sub) => sub.id === undo.plan.id) ? undo : null;
  const dismissed = s.dismissedPlans ?? [];
  const removing = s.subscriptions.find((sub) => sub.id === removeId);
  const restore = () => {
    if (!removed) return;
    const subscriptions = [...s.subscriptions];
    subscriptions.splice(removed.index, 0, removed.plan);
    update({ subscriptions, dismissedPlans: removed.wasDismissed ? dismissed : dismissed.filter((id) => id !== removed.plan.id) });
    setUndo(null);
  };
  const set = (subs: Subscription[]) => update({ subscriptions: subs });
  // editing a detected plan's billing day / start date makes it manual (planPatch)
  const patch = (id: string, p: Partial<Subscription>) => set(s.subscriptions.map((x) => (x.id === id ? { ...x, ...planPatch(x, p) } : x)));
  const suggestions = (plans.data ?? []).filter((p) => !p.alreadyConfigured && !s.subscriptions.some((x) => x.id === p.suggestion.id));
  return (
    <Section index={1} id="subscriptions" title={t("settings.subscriptions")} desc={t("settings.subscriptionsDesc")}>
      {removing && (
        <ConfirmAction title={t("settings.removeSubscription", { name: planLabel(removing, tags) })} confirm={t("settings.remove")}
          onCancel={() => setRemoveId(null)}
          onConfirm={() => {
            setRemoveId(null);
            setUndo({ plan: removing, displayName: planLabel(removing, tags), index: s.subscriptions.indexOf(removing), wasDismissed: dismissed.includes(removing.id) });
            update(removePlan(s, removing.id));
          }}>
          {t(accountPlan(removing) ? "settings.removeAccount" : "settings.removeManual")}
        </ConfirmAction>
      )}
      {resume && (
        <ConfirmAction title={t("settings.resumePlans", { n: dismissed.length })} confirm={t("settings.resumeConfirm")}
          onCancel={() => setResume(false)}
          onConfirm={() => { setResume(false); update({ dismissedPlans: [] }); }}>
          {t("settings.resumePlansDetail")}
        </ConfirmAction>
      )}
      {removed && (
        <div role="status" className="mb-3 flex max-w-full rounded-[14px] bg-accent-soft px-3 py-2 text-xs">
          <button type="button" className="min-w-0 truncate font-medium text-ink underline underline-offset-2" onClick={restore}>
            {t("settings.undoPlan", { name: removed.displayName })}
          </button>
        </div>
      )}
      {suggestions.map((p) => (
        <div key={p.suggestion.id} className="mb-2 flex items-center gap-3 rounded-[18px] bg-accent-soft p-2.5 pl-3 text-[12.5px] text-ink-2">
          <HarnessLogo harness={p.harness} size={26} />
          <span className="min-w-0 flex-1">{t("settings.detectedPlan", { label: p.suggestion.label, harness: harnessMeta(p.harness).name })}</span>
          <button
            type="button"
            onClick={() => set([...s.subscriptions, p.suggestion])}
            className="inline-flex h-8 items-center gap-1 rounded-full bg-capsule px-3 text-[12px] text-on-ink shadow-pill active:scale-[0.97]"
          >
            <Plus size={13} /> {t("settings.addPlan")}
          </button>
        </div>
      ))}
      <ul className="flex flex-col gap-2">
        <AnimatePresence initial={false}>
          {s.subscriptions.map((sub) => {
            const r = roi.data?.find((x) => x.subscription.id === sub.id);
            const name = planLabel(sub, tags);
            const detected = isDetected(sub);
            // its account hidden on 订阅, or "已失效": still managed here, marked (the browsing views leave it out,
            // visibleSubs.ts)
            const state = subscriptionState(sub.id, { hidden: s.hiddenAccounts, views });
            const hidden = state !== "shown";
            const askPrice = needsPrice(sub);
            return (
              <motion.li
                key={sub.id}
                layout
                initial={{ opacity: 0, height: 0 }}
                animate={{ opacity: 1, height: "auto" }}
                exit={{ opacity: 0, height: 0 }}
                transition={spring.smooth}
                className="sunken flex flex-col gap-2 rounded-[22px] p-2.5 pl-3.5"
              >
                <div className="flex items-center gap-3">
                  <EditField
                    className="flex-1"
                    plain
                    label={tags.has(sub.id) ? `${t("settings.planName")} · ${name}` : t("settings.planName")}
                    value={sub.label}
                    onCommit={(label) => patch(sub.id, { label })}
                  />
                  {tags.has(sub.id) && (
                    <span className="max-w-[20%] truncate rounded-full bg-accent-soft px-2 py-0.5 text-[11px] text-ink-2" title={tags.get(sub.id)}>
                      {tags.get(sub.id)}
                    </span>
                  )}
                  {r && (
                    <span className="hidden flex-col items-end text-right md:flex" title={t("settings.roiDesc", { api: usd(r.apiEquivalentUsd), sub: usd(r.priceUsd) })}>
                      <span className={cn("num text-[13px]", r.multiple >= 1 ? "text-good" : "text-ink-3")}>{r.multiple.toFixed(1)}×</span>
                      <span className="num text-[10.5px] text-ink-4">{usd(r.apiEquivalentUsd, { compact: true })}</span>
                    </span>
                  )}
                  <EditField
                    className={cn("w-[128px] shrink-0 rounded-full", askPrice && "ring-2 ring-[color-mix(in_oklab,var(--warn)_60%,transparent)]")}
                    label={t("settings.planPrice", { name })}
                    money
                    suffix={t("settings.perMonth")}
                    value={String(sub.monthlyUsd)}
                    onCommit={(v) => patch(sub.id, { monthlyUsd: Number(v) })}
                  />
                  <button
                    type="button"
                    aria-label={t("settings.removeSubscription", { name })}
                    onClick={() => setRemoveId(sub.id)}
                    className="flex size-8 items-center justify-center rounded-full text-ink-4 hover:bg-accent-soft hover:text-bad"
                  >
                    <Trash2 size={14} />
                  </button>
                </div>
                {askPrice && <p className="pl-prompt -mt-1 pr-1 text-right text-[11.5px] text-warn">{t("settings.pricePrompt")}</p>}
                <div className="flex flex-wrap items-center gap-x-4 gap-y-2 pr-1">
                  <HarnessPicker value={sub.harnesses} onChange={(harnesses) => patch(sub.id, { harnesses })} />
                  <PrefixField value={sub.modelPrefixes} onChange={(modelPrefixes) => patch(sub.id, { modelPrefixes })} />
                  {hidden && (
                    <span className="ml-auto rounded-full bg-[var(--surface-sunken)] px-2 py-0.5 text-[10.5px] text-ink-3" title={t(state === "stale" ? "quotas.staleHint" : "settings.hiddenSubHint")}>
                      {t(state === "stale" ? "settings.staleSub" : "settings.hiddenSub")}
                    </span>
                  )}
                  {detected && (
                    <span
                      className={cn("pl-badge rounded-full bg-accent-soft px-2 py-0.5 text-[10.5px] text-accent", !hidden && "ml-auto")}
                      style={{ ["--badge" as string]: "var(--ink-2)" }}
                      title={t("settings.autoDetectedHint")}
                    >
                      {t("settings.autoDetected")}
                    </span>
                  )}
                  <label className={cn("flex items-center gap-1.5 text-[11.5px] text-ink-3", !detected && !hidden && "ml-auto")}>
                    {t("settings.since")}
                    <BillingDate
                      sinceMs={sub.sinceMs}
                      onSave={(sinceMs) => patch(sub.id, { sinceMs })}
                      className="num h-7 rounded-full bg-surface-strong px-2 text-[12px] text-ink shadow-pill outline-none"
                    />
                  </label>
                  <span className="flex items-center gap-1.5 text-[11.5px] text-ink-3">
                    {t("settings.billingDay")}
                    <Select trigger="field" value={String(sub.billingDay)} options={BILLING_DAYS} onChange={(v) => patch(sub.id, { billingDay: Number(v) })} label={t("settings.billingDay")} />
                  </span>
                </div>
              </motion.li>
            );
          })}
        </AnimatePresence>
      </ul>
      <div className="mt-3 flex flex-wrap items-center gap-2">
        <button
          type="button"
          onClick={() =>
            set([
              ...s.subscriptions,
              { id: newId(), harnesses: ["claude"], modelPrefixes: ["claude-"], label: "Claude Pro", monthlyUsd: 20, billingDay: Math.min(28, reportDate().getDate()), sinceMs: Date.now() },
            ])
          }
          className="inline-flex h-9 items-center gap-1.5 rounded-full px-3 text-[12.5px] text-ink-2 hover:bg-[var(--hairline-2)] hover:text-ink"
        >
          <Plus size={14} /> {t("settings.add")}
        </button>
        {dismissed.length > 0 && (
          <button type="button" className="rounded-full px-2 py-1.5 text-left text-[12px] text-ink-2 hover:bg-accent-soft" onClick={() => setResume(true)}>
            {t("settings.resumePlans", { n: dismissed.length })}
          </button>
        )}
        <Link to="/payback" className="ml-auto inline-flex h-9 items-center gap-1 rounded-full px-3 text-[12.5px] text-ink-2 hover:bg-[var(--hairline-2)] hover:text-ink">
          {t("settings.openPayback")} <ArrowUpRight size={13} />
        </Link>
      </div>
    </Section>
  );
}

const newId = () => (typeof crypto !== "undefined" && "randomUUID" in crypto ? crypto.randomUUID() : `sub-${Date.now().toString(36)}`);

/** Selected harness marks as removable chips + a "+" select for the rest. */
function HarnessPicker({ value, onChange }: { value: Harness[]; onChange: (h: Harness[]) => void }) {
  const { t } = useTranslation();
  const rest = ALL_HARNESSES.filter((h) => !value.includes(h));
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      {value.map((h) => (
        <span key={h} className="inline-flex h-7 items-center gap-1.5 rounded-full bg-surface-strong py-0.5 pr-1 pl-0.5 text-[12px] text-ink shadow-pill">
          <HarnessLogo harness={h} size={22} />
          {harnessMeta(h).short}
          <button
            type="button"
            aria-label={t("settings.removeHarness", { name: harnessMeta(h).name })}
            disabled={value.length <= 1}
            onClick={() => onChange(value.filter((x) => x !== h))}
            className="flex size-5 items-center justify-center rounded-full text-ink-4 hover:text-bad disabled:opacity-0"
          >
            <X size={11} />
          </button>
        </span>
      ))}
      {rest.length > 0 && (
        <Select<Harness>
          value={null}
          options={rest.map((h) => ({ value: h, label: HARNESS[h].name, icon: <HarnessLogo harness={h} size={16} /> }))}
          onChange={(h) => onChange([...value, h])}
          label={t("settings.addHarness")}
          trigger={<Plus size={14} />}
          className="inline-flex size-7 items-center justify-center rounded-full text-ink-3 hover:bg-[var(--hairline-2)] hover:text-ink"
        />
      )}
    </div>
  );
}

/** Model-id prefixes, comma separated; empty = every model of the harness. */
function PrefixField({ value, onChange }: { value: string[]; onChange: (v: string[]) => void }) {
  const { t } = useTranslation();
  return (
    <div className="flex items-center gap-1.5 text-[11.5px] text-ink-3" title={t("settings.modelPrefixesHint")}>
      {t("settings.modelPrefixes")}
      <EditField
        label={t("settings.modelPrefixes")}
        plain
        allowEmpty
        className="w-[140px] rounded-lg bg-surface-strong px-1"
        value={value.join(", ")}
        placeholder={t("settings.allModels")}
        onCommit={(text) => onChange([...new Set(text.split(/[,，\s]+/).filter(Boolean))])}
      />
    </div>
  );
}

function Budget({ s, update }: P) {
  const { t } = useTranslation();
  return (
    <Section index={2} id="budget" title={t("settings.budget")} desc={t("settings.budgetDesc")}>
      <Field label={t("settings.budgetDaily")}>
        <EditField label={t("settings.budgetDaily")} className="w-[150px]" money allowEmpty value={String(s.budgetDailyUsd ?? "")} onCommit={(v) => update({ budgetDailyUsd: v ? Number(v) : null })} placeholder="—" />
      </Field>
      <Field label={t("settings.budgetMonthly")}>
        <EditField label={t("settings.budgetMonthly")} className="w-[150px]" money allowEmpty value={String(s.budgetMonthlyUsd ?? "")} onCommit={(v) => update({ budgetMonthlyUsd: v ? Number(v) : null })} placeholder="—" />
      </Field>
      <Field label={t("settings.alertPercent")} desc={t("settings.alertPercentDesc")}>
        {/* shown as what is left (lib/quotaLeft); the contract keeps "used ≥ X %": left ≤ 100 − X */}
        <Slider value={100 - s.quotaAlertPercent} min={0} max={50} step={5} onChange={(v) => update({ quotaAlertPercent: 100 - v })} format={(v) => `${v}%`} />
      </Field>
    </Section>
  );
}

function WidgetSettings({ s, update }: P) {
  const { t } = useTranslation();
  const visibility = useWidgetVisibility();
  const w = s.widget;
  const set = (p: Partial<AppSettings["widget"]>) => update({ widget: { ...w, ...p } });
  const solid = useOsNoTransparency();
  const shown = visibleModules(w, w.size);
  return (
    <Section index={4} id="widget" title={t("settings.widget")}>
      <Field label={t("settings.widgetEnabled")}>
        <Toggle checked={w.enabled} disabled={visibility.busy} onChange={visibility.setVisible} />
      </Field>
      <DesktopWarning kind="hotkey" />
      <Field label={t("settings.hotkey")} desc={t("settings.hotkeyDesc")}>
        <HotkeyInput value={s.widgetHotkey} onChange={(v) => update({ widgetHotkey: v })} />
      </Field>
      <Field label={t("settings.widgetSize")}>
        <Segmented<WidgetSize> size="sm" value={w.size} onChange={(v) => set({ size: v })} options={(["compact", "regular", "expanded"] as const).map((v) => ({ value: v, label: t(`widget.sizes.${v}`) }))} />
      </Field>
      <Field label={t("settings.widgetVariant")} desc={t("settings.widgetVariantDesc")}>
        <Segmented<"standard" | "beta"> size="sm" value={w.variant ?? "standard"} onChange={(v) => set({ variant: v === "standard" ? null : v })} options={(["standard", "beta"] as const).map((v) => ({ value: v, label: t(`beta.variant.${v}`) }))} />
      </Field>
      <Field label={t("settings.alwaysOnTop")}>
        <Toggle checked={w.alwaysOnTop} onChange={(v) => set({ alwaysOnTop: v })} />
      </Field>
      <Field label={t("settings.clickThrough")} desc={t("settings.clickThroughDesc")}>
        <Toggle checked={w.clickThrough} onChange={(v) => set({ clickThrough: v })} />
      </Field>
      <Field label={t("settings.hideOnFullscreen")}>
        <Toggle checked={w.hideOnFullscreen} onChange={(v) => set({ hideOnFullscreen: v })} />
      </Field>
      {/* edits the size picked in 尺寸 above: each size has its own modules (WIDGET-TIERS.md "Modules per size") */}
      <Field stacked label={t("settings.widgetModulesFor", { size: t(`widget.sizes.${w.size}`) })} desc={t("settings.widgetModulesDesc")}>
        <div className="flex flex-wrap gap-1.5">
          {SIZE_MODULES[w.size].map((m) => {
            const on = shown.includes(m);
            const last = on && shown.length === 1;
            return (
              <span key={m} title={last ? t("widget.keepOne") : undefined}>
                <Chip active={on} disabled={last} onClick={() => {
                  const p = toggleModule(w, w.size, m);
                  if (p) set(p);
                }}>
                  {t(`widget.modules.${m}`)}
                </Chip>
              </span>
            );
          })}
        </div>
      </Field>
      <Field label={t("settings.opacity")} desc={t("settings.opacitySolid")}>
        <Slider value={Math.round(w.opacity * 100)} min={30} max={100} step={5} disabled={solid} onChange={(v) => set({ opacity: v / 100 })} format={(v) => `${v}%`} />
      </Field>
    </Section>
  );
}

/* Windows "透明效果" off → no OS backdrop, the widget card is solid (index.css .widget-window) and its opacity
   setting does nothing. WebView2 reports that switch as prefers-reduced-transparency; elsewhere it never matches. */
const NO_GLASS = "(prefers-reduced-transparency: reduce)";
const subscribeGlass = (cb: () => void) => {
  const m = matchMedia(NO_GLASS);
  m.addEventListener("change", cb);
  return () => m.removeEventListener("change", cb);
};
const useOsNoTransparency = () => useSyncExternalStore(subscribeGlass, () => matchMedia(NO_GLASS).matches);

/** Records a combo as a Tauri accelerator string, e.g. "CmdOrCtrl+Shift+U". */
function HotkeyInput({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  const { t } = useTranslation();
  const [rec, setRec] = useState(false);
  const shown = usePageShown();
  useEffect(() => {
    if (!rec || !shown) {
      if (!shown) setRec(false);
      return;
    }
    const cancel = () => setRec(false);
    window.addEventListener("blur", cancel);
    return () => window.removeEventListener("blur", cancel);
  }, [rec, shown]);
  return (
    <button
      type="button"
      aria-label={t("settings.hotkey") + " · " + (rec ? t("settings.hotkeyRecording") : value || t("settings.noHotkey"))}
      aria-pressed={rec}
      onBlur={() => setRec(false)}
      onClick={() => setRec(!rec)}
      onKeyDown={(e) => {
        if (!rec || !shown || e.key === "Tab") return;
        e.stopPropagation();
        e.preventDefault();
        if (e.repeat || e.nativeEvent.isComposing) return;
        if (e.key === "Escape") return setRec(false);
        if (e.key === "Backspace" || e.key === "Delete") {
          onChange("");
          return setRec(false);
        }
        if (["Control", "Shift", "Alt", "Meta"].includes(e.key)) return;
        const parts = [];
        if (e.ctrlKey || e.metaKey) parts.push("CmdOrCtrl");
        if (e.altKey) parts.push("Alt");
        if (e.shiftKey) parts.push("Shift");
        if (!parts.length || !e.code || e.code === "Unidentified") return;
        const key = e.code.startsWith("Key") ? e.code.slice(3) : e.code.startsWith("Digit") ? e.code.slice(5) : e.code;
        onChange([...parts, key].join("+"));
        setRec(false);
      }}
      className={cn("flex h-9 items-center gap-1 rounded-full px-2 text-[12px] transition", rec ? "bg-accent-soft text-accent" : "sunken text-ink")}
    >
      {rec
        ? <span className="px-1.5">{t("settings.hotkeyRecording")}</span>
        : !value ? t("settings.noHotkey") : shortcutKeys(value).map((k) => (
            <kbd key={k} className="rounded-[8px] bg-surface-strong px-1.5 py-0.5 font-mono text-[11px] shadow-pill">
              {k}
            </kbd>
          ))}
    </button>
  );
}

function General({ s, update }: P) {
  const { t } = useTranslation();
  return (
    <Section index={5} id="general" title={t("settings.general")}>
      <DesktopWarning kind="startup" />
      <Field label={t("settings.launchOnStartup")}>
        <Toggle checked={s.launchOnStartup} onChange={(v) => update({ launchOnStartup: v })} />
      </Field>
      <Field label={t("settings.redact")} desc={t("settings.redactDesc")}>
        <Toggle checked={s.redactProjectsInShare} onChange={(v) => update({ redactProjectsInShare: v })} />
      </Field>
    </Section>
  );
}

function CollectionSetting({ tool }: { tool: "claude" | "codex" }) {
  const { t } = useTranslation();
  const { status, change, busy } = useEnhancedCollection(tool);
  if (status.data === null || status.isPending) return null;
  const label = t(`settings.${tool}Collection`);
  const error = change.isError ? String(change.error) : "";
  const message = error === "conflict" ? "conflict" : error === "profile" ? (tool === "codex" ? "codexProfile" : "profile")
    : error || status.isError ? "failed" : status.data === "blocked" || status.data === "degraded" ? status.data : null;
  return (
    <div className="mt-3 border-t border-hairline-2 pt-1">
      <Field label={label} desc={<>
        {t(`settings.${tool}CollectionDesc`)}
        <details className="mt-1 max-w-[70ch]">
          <summary className="cursor-pointer text-ink-2">{t("settings.collectionPrivacy")}</summary>
          <p className="mt-1">{t(tool === "codex" ? "settings.codexPrivacyDesc" : "settings.collectionPrivacyDesc")}</p>
        </details>
      </>}>
        <Toggle checked={!!status.data && status.data !== "off"} disabled={busy || !status.data}
          onChange={(enabled) => change.mutate(enabled)} label={label} />
      </Field>
      {message && <p role="alert" className="pb-1 text-[12px] text-bad">{t(`settings.collectionNotice.${message}`)}</p>}
    </div>
  );
}

function Sources({ s, update }: P) {
  const { t } = useTranslation();
  const sync = useSyncNow();
  const { data } = sync;
  const history = useHistorySources();
  const visible = data?.sources.filter((src) => src.detected || src.lastError) ?? [];
  const missing = data?.sources.filter((src) => !src.detected && !src.lastError) ?? [];
  return (
    <Section index={6} id="sources" title={t("settings.sources")}>
      <div className="mb-2 flex flex-wrap items-center justify-between gap-2">
        <p className="flex-1 text-[12px] leading-relaxed text-ink-3">{t("settings.sourcesDesc")}</p>
        <button type="button" disabled={sync.isPending} aria-busy={sync.isPending} onClick={() => void sync.mutate()}
          className="inline-flex h-9 items-center gap-1.5 rounded-full bg-capsule px-4 text-[12.5px] text-on-ink shadow-pill active:scale-[0.97] disabled:opacity-60">
          <RefreshCw size={13} className={sync.isPending ? "ccp-spin" : ""} /> {t(sync.isPending ? "common.syncing" : "settings.syncNow")}
        </button>
      </div>
      {sync.isError && <div role="alert" className="pt-2 text-[13px] text-bad">{t("sync.manualError")}</div>}
      {!data && !sync.isError && <Skeleton className="h-24" />}
      <ul className="flex flex-col">
        {visible.map((src) => (
          <li key={src.harness} className="flex items-center gap-3 border-b border-hairline-2 py-2 last:border-0">
            <HarnessLogo harness={src.harness} size={28} />
            <div className="min-w-0 flex-1">
              <div className="text-[13px] text-ink">{harnessMeta(src.harness).name}</div>
              <div className="num text-[11px] text-ink-3">
                {src.detected ? `${t("settings.events", { count: int(src.eventsTotal) as unknown as number })}${src.lastSyncMs ? " · " + relative(src.lastSyncMs) : ""}` : t("settings.notDetected")}
              </div>
            </div>
            {src.lastError ? (
              <span className="max-w-[50%] text-right text-[12px] text-bad">
                {t(src.lastError.includes("time budget") ? "sync.timeout" : src.lastError.includes("storage") ? "sync.storage" : "sync.import")}
              </span>
            ) : (
              <span className="inline-flex items-center gap-1 rounded-full bg-[color-mix(in_oklab,var(--good)_14%,transparent)] px-2 py-0.5 text-[11px] text-good">
                <Check size={11} /> {t("settings.detected")}
              </span>
            )}
          </li>
        ))}
      </ul>
      {missing.length > 0 && (
        <details className="mt-1 rounded-xl bg-sunken px-3 py-2">
          <summary className="cursor-pointer text-[12.5px] font-medium text-ink-2">{t("settings.undetected", { n: missing.length })}</summary>
          <ul className="mt-2 grid grid-cols-2 gap-2.5 text-[12px] text-ink-2">
            {missing.map((src) => (
              <li key={src.harness} className="flex items-center gap-2">
                <HarnessLogo harness={src.harness} size={18} /> {harnessMeta(src.harness).name}
              </li>
            ))}
          </ul>
        </details>
      )}
      <CollectionSetting tool="claude" />
      <CollectionSetting tool="codex" />
      {history.data && <HistorySources list={history.data} />}
      {/* with history sources (0.16.0), cc-switch's row is this switch (readCcSwitch kept in step by the backend) */}
      {history.isSuccess && !history.data?.some((x) => x.id === "cc-switch") && (
        <Field label={t("settings.readCcSwitch")} desc={t("settings.readCcSwitchDesc")}>
          <Toggle checked={s.readCcSwitch} onChange={(readCcSwitch) => update({ readCcSwitch })} label={t("settings.readCcSwitch")} />
        </Field>
      )}
    </Section>
  );
}
