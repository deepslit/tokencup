import { reportDate, reportFormatter } from "../lib/reportTime.ts";
import type { DashboardVariant, Harness, LiveSession, WidgetSize } from "@tokencup/contract";
import { ArrowUpRight } from "lucide-react";
import { lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState, type MouseEvent, type RefObject } from "react";
import { useTranslation } from "react-i18next";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { useBackendEvents, useLiveSessions, useLiveStats, useOverview, useQuotaShares, useQuotas, useResources, useRoi, useSettings, useWeekOverview } from "@/data/queries";
import { fmtShare, shareTitle, useShareView, type ShareView } from "@/components/quota/QuotaShare";
import { rowsOfVisible, visibleSubscriptions } from "@/lib/visibleSubs";
import { openMainAt, source, sourceKind } from "@/data/source";
import { useTicker, useWindowActive } from "@/hooks";
import { useApplySettings } from "@/hooks/useApplySettings";
import { accountId } from "@/lib/accounts";
import { VendorMark } from "@/components/ui/VendorMark";
import { lowTone, leftOf, QuotaRings } from "@/components/ui/SlotRings";
import { cn } from "@/lib/cn";
import { preloadable } from "@/lib/preloadable";
import { budgetStatus, costKind, mixOfSum, type CostKind } from "@/lib/price";
import { bytes, clock, countdown, cpuPct, shortModel, tokens, usd } from "@/lib/format";
import { harnessMeta } from "@/lib/harness";
import { ACTIVITY_COLOR, cacheLeftMs, contextColor, contextPct, isActive, liveSpeed, outputSessions, rateText, sortLive, summarizeLive, tickUntil, timer, timerStart } from "@/lib/live";
import { DAY, dayStart, lastDays, startOfDay, startOfHour } from "@/lib/range";
import { useWidgetScope } from "@/lib/devices";
import { shortLeft, useSubs, windowLabel, type Sub } from "@/lib/quotaSubs";
import { resetToShow, type FlatWindow } from "@/lib/quotaWindows";
import { menuPoint } from "./menuPoint";
import { visibleModules, type WidgetModule } from "./modules";

const MockWidgetMenu = lazy(() => import("./MockWidgetMenu"));
// the Beta tiles (and beta.css) load only when the widget variant is Beta
/** The Beta tiles (lazy; WidgetRoot starts them at a cold open when the settings snapshot says Beta). */
export const BetaWidget = preloadable(() => import("./BetaWidget").then((m) => m.default));

/** Logical px — must match `size()` in src-tauri/src/windows.rs (contract 0.6.0, WIDGET-TIERS.md). */
export const WIDGET_SIZE: Record<WidgetSize, { w: number; h: number }> = {
  compact: { w: 240, h: 80 },
  regular: { w: 320, h: 168 },
  expanded: { w: 380, h: 360 },
};


const HINT_KEY = "tokencup.widget.menuHintSeen";

/**
 * `/widget` — the always-on-top floating window (docs/design/WIDGET-TIERS.md).
 * Each tier shows more, not the same thing bigger. One (semi-)opaque card — Win10
 * has no Mica, and `widget.opacity` fades only the card background (CSS). The card
 * is a `data-tauri-drag-region` (the OS moves the window; nothing runs per drag
 * frame); passive text is `pointer-events-none` so presses land on the region.
 * Right-click → native menu; its choices return as `settings://changed`.
 */
export function WidgetPage() {
  const { t } = useTranslation();
  useBackendEvents();
  useApplySettings();
  const settings = useSettings();
  const w = settings.data?.widget;
  const size = w?.size && Object.hasOwn(WIDGET_SIZE, w.size) ? w.size : "regular";
  const modules = useMemo(() => visibleModules(w, size), [w, size]);
  // A cold window has no snapshot. Avoid starting reads for the default
  // modules before we know which ones the user kept enabled.
  if (!w) return (
    <div data-tauri-drag-region className="widget-surface widget-window flex h-full items-center justify-center gap-2 text-xs text-ink-2">
      {settings.isError ? (
        <><span role="alert">{t("widget.readFailed")}</span>
          <button type="button" className="rounded px-2 py-1 underline" disabled={settings.isFetching} onClick={() => void settings.refetch()}>{t("pageStatus.retry")}</button>
        </>
      ) : <span role="status">{t("live.loading")}</span>}
    </div>
  );
  if (sourceKind === "mock") {
    if (!new URLSearchParams(location.search).has("preview")) return <WidgetPreviewStage />;
    return (
      <div className="grid h-full place-items-center overflow-auto p-2">
        <Widget size={size} variant={w?.variant ?? "standard"} opacity={w?.opacity ?? 0.92} modules={modules} />
        <Suspense fallback={null}><MockWidgetMenu /></Suspense>
      </div>
    );
  }
  return (
    <div className="h-full w-full">
      <Widget size={size} variant={w?.variant ?? "standard"} opacity={w?.opacity ?? 0.92} modules={modules} native />
    </div>
  );
}

/**
 * No blank board (WIDGET-TIERS.md "Modules per size"): the native window's height follows the content. Checks run
 * when the content box changes (ResizeObserver, never per frame), when the window is resized (a size change resets
 * it to the size's full height) and when it becomes visible, each debounced 120 ms. A check calls `fit_widget`
 * only when the window's height differs from what the content wants (56 px .. the size's max, as the backend
 * clamps), so nothing loops and nothing runs while the content stays put.
 * It compares with the window, not with the last call: the backend ignores `fit_widget` while the widget is
 * hidden (at startup, hidden by the user, or in a fullscreen app), and that call must be repeated once it shows.
 */
function useFitWindow(ref: RefObject<HTMLDivElement | null>, size: WidgetSize, enabled: boolean) {
  useEffect(() => {
    const el = ref.current;
    if (!enabled || !el || !source().fitWidget) return;
    const max = WIDGET_SIZE[size].h;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const check = () => {
      // dropped by the backend while hidden; visibilitychange checks again
      if (document.visibilityState !== "visible") return;
      // Include both one-pixel borders of the surrounding widget surface.
      const height = Math.ceil(el.getBoundingClientRect().height) + 2;
      if (height <= 2) return;
      const want = Math.min(max, Math.max(56, height));
      if (Math.abs(window.innerHeight - want) < 1) return;
      // an older backend has no fit_widget: the window just keeps its size
      source().fitWidget?.({ height })?.catch(() => {});
    };
    const later = () => {
      clearTimeout(timer);
      timer = setTimeout(check, 120);
    };
    const ro = new ResizeObserver(later);
    ro.observe(el);
    window.addEventListener("resize", later);
    document.addEventListener("visibilitychange", later);
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", later);
      document.removeEventListener("visibilitychange", later);
      clearTimeout(timer);
    };
  }, [ref, size, enabled]);
}

/** Font size so `text` fits `avail` px (tabular digits ≈ 0.6 em, separators narrower). */
function fit(text: string, avail: number, base: number, min = 12): number {
  let em = 0;
  for (const ch of text) em += /[\d$≈]/.test(ch) ? 0.6 : ch > "\u2e80" ? 1 : 0.3;
  return Math.max(min, Math.min(base, Math.floor(avail / Math.max(em, 1))));
}

const nf = new Intl.NumberFormat("en-US");

/** Preview-only lumpy shape for the stress check (× the forced tok/s). */
const STRESS_SERIES = [0.2, 0, 0.9, 0.4, 0, 0, 1, 0.6, 0.3, 0, 0.8, 0.5, 0, 0.7, 1, 0.2, 0, 0.6, 0.9, 1];

export interface WidgetOverride {
  costUsd: number;
  tps: number;
  todayTokens: number;
  /** used % forced on the first subscription's tighter slot (layout check for "100%") */
  usedPct?: number;
}

/** Preview stress check: the first subscription's tighter slot at `used` %. */
function forceUsed(subs: Sub[], used: number, now: number): Sub[] {
  const [s, ...rest] = subs;
  if (!s) return subs;
  const slots = s.slots.map((f) => (f === s.tight ? { ...f, win: { ...f.win, usedPercent: used } } : f));
  const pick = resetToShow(slots.map((f) => f.win), now);
  return [{ ...s, slots, tight: slots[s.slots.indexOf(s.tight)], reset: slots.find((f) => f.win === pick) ?? null }, ...rest];
}

/**
 * The session in focus (Large's now row): the running one with the latest activity (with dozens live, the
 * longest turn is more often a stale guess than what the user is watching), else the latest to finish.
 */
function focusSession(list: LiveSession[] | undefined): LiveSession | null {
  if (!list?.length) return null;
  const latest = (a: LiveSession, b: LiveSession) => b.lastEventMs - a.lastEventMs;
  return list.filter((s) => isActive(s.activity)).sort(latest)[0] ?? [...list].sort(latest)[0];
}

/**
 * `native`: the real widget window — fill it edge to edge, no shadow.
 * `override`: preview-only fixed values (long-number layout check).
 * `glass`: preview-only — the native card's glass rules (needs a `data-backdrop` ancestor) at preview size.
 */
export function Widget({
  size,
  variant = "standard",
  opacity = 0.92,
  modules,
  native = false,
  glass = false,
  override,
}: {
  size: WidgetSize;
  /** WidgetSettings.variant: the standard tiers or the Beta tiles */
  variant?: DashboardVariant;
  opacity?: number;
  /** the modules this size shows (`visibleModules`) */
  modules: WidgetModule[];
  native?: boolean;
  glass?: boolean;
  override?: WidgetOverride;
}) {
  const { t } = useTranslation();
  const active = useWindowActive();
  const settings = useSettings().data;
  const show = useCallback((m: WidgetModule) => modules.includes(m), [modules]);
  const content = useRef<HTMLDivElement>(null);
  useFitWindow(content, size, native);
  // event-driven (usage://updated) + a slow decay tick; no fixed 1 s poll
  const liveQuery = useLiveStats(active && (show("speed") || show("cost")));
  const live = liveQuery.isError ? undefined : liveQuery.data;
  const sessions = useLiveSessions(active && show("sessions"));
  const list = show("sessions") && !sessions.isError ? sessions.data : undefined;
  const focus = useMemo(() => focusSession(list), [list]);
  // 1 s ticks only in Large, while its now row shows a running timer or a cache countdown
  const until = size === "expanded" && show("sessions") && focus ? tickUntil([focus]) : 0;
  const now = useTicker(until, show("quota") || show("cost") || show("chart") || (size === "expanded" && show("sessions")));
  const picks = useSubs(settings, now, active && show("quota"));
  const forced = override?.usedPct;
  const subs = useMemo(() => (forced != null ? forceUsed(picks.subs, forced, now) : picks.subs), [picks.subs, forced, now]);
  const [hint, setHint] = useState(() => {
    try {
      return !localStorage.getItem(HINT_KEY);
    } catch {
      return false;
    }
  });

  const dims = WIDGET_SIZE[size];
  // get_live's today $ already follows 浮窗显示所有设备 (B39 adds the peers only when it is on)
  const costUsd = override?.costUsd ?? live?.todayCostUsd ?? 0;
  // 0.29.0: "≈$" when part of it is estimated or has no price (no hover here to explain a mark), 无价格 instead of $0
  const kind = override || !live ? "listed" : costKind(mixOfSum(costUsd, live));
  const costReady = !!override || !!live;
  const budget = show("cost") && costReady ? budgetStatus(costUsd, settings?.budgetDailyUsd, kind) : null;
  const costText = !costReady ? "—" : kind === "none" ? t("prices.none") : `${kind === "listed" ? "" : "≈"}${usd(costUsd, { decimals: 2 })}`;
  const sum = summarizeLive(list, now);

  const [unavailable, setUnavailable] = useState(false);
  useEffect(() => {
    if (!unavailable) return;
    const timeout = setTimeout(() => setUnavailable(false), 4500);
    return () => clearTimeout(timeout);
  }, [unavailable]);
  const openMain = useCallback(() => {
    void openMainAt("/").then(() => setUnavailable(false), () => setUnavailable(true));
  }, []);
  const onContextMenu = useCallback((e: MouseEvent) => {
    e.preventDefault();
    if (sourceKind === "mock") {
      menuPoint.x = e.clientX;
      menuPoint.y = e.clientY;
      menuPoint.pending = true;
    }
    void source().showWidgetMenu().then(() => {
      setUnavailable(false);
      setHint(false);
      try {
        localStorage.setItem(HINT_KEY, "1");
      } catch {
        /* private mode */
      }
    }, () => {
      menuPoint.pending = false;
      setUnavailable(true);
    });
  }, []);

  const speed = override ? override.tps : liveSpeed(live);
  const contributors = !override && outputSessions(live);
  const speedTitle = !override && !live ? (liveQuery.isError ? t("widget.readFailed") : t("live.loading"))
    : speed == null ? t("live.noSpeed") : t("live.speedHint");
  const speedNote = !override && !live ? speedTitle : contributors && speed ? t("live.output", { count: contributors })
    : speed ? t("live.recorded") : t("live.quiet");
  const props: TierProps = {
    t,
    active,
    costReady,
    speedTitle,
    speedNote,
    emptyQuota: picks.unavailable ? t("widget.readFailed") : picks.pending ? t("live.loading") : t("widget.noQuota"),
    sessionStatus: sessions.isError ? t("widget.readFailed") : !list ? t("live.loading")
      : sum.running ? t("widget.runningN", { n: sum.running }) : t("widget.noneRunning"),
    now,
    costUsd,
    costText,
    costKind: kind,
    tps: speed,
    series: override ? STRESS_SERIES.map((x) => x * override.tps) : (live?.tokensPerSecSeries ?? []),
    sum,
    subs,
    others: picks.others,
    hint,
    show,
    openMain,
    focus,
    sessions: list ?? NO_SESSIONS,
  };

  return (
    <div
      data-tauri-drag-region
      onContextMenu={onContextMenu}
      data-over-budget={budget?.over || undefined}
      title={budget?.over ? `${t("overview.over")} · ${t("overview.budget", { amount: usd(budget.limit) })}` : undefined}
      className={cn("widget-surface relative overflow-hidden select-none", native ? "widget-native widget-window rounded-[12px]" : "rounded-[18px]", glass && "widget-native")}
      // the preview card does what fit_widget does to the native window: content height, 56 px .. the size's max
      style={native ? { width: "100%", height: "100%", ["--wo" as string]: opacity } : { width: dims.w, minHeight: 56, maxHeight: dims.h, ["--wo" as string]: opacity }}
    >
      {budget?.over && <span className="sr-only">{t("overview.over")}</span>}
      {/* natural height (the tiers don't stretch to the window): what useFitWindow measures */}
      <div ref={content} data-tauri-drag-region>
        {variant === "beta" ? (
          <Suspense fallback={null}>
            <BetaWidget size={size} p={props} />
          </Suspense>
        ) : size === "compact" ? (
          <Mini {...props} />
        ) : size === "regular" ? (
          <Standard {...props} />
        ) : (
          <Large {...props} />
        )}
      </div>
      <OpenMain t={t} openMain={openMain} />
      {unavailable && (
        <div role="alert" className="pointer-events-none absolute inset-x-1 bottom-1 z-10 rounded-lg bg-[#222631] px-2 py-1 text-center text-[11px] leading-4 text-white shadow">
          {t("widget.unavailable")}
        </div>
      )}
    </div>
  );
}

type T = ReturnType<typeof useTranslation>["t"];

export interface TierProps {
  t: T;
  active: boolean;
  costReady: boolean;
  speedTitle: string;
  speedNote: string;
  emptyQuota: string;
  sessionStatus: string;
  now: number;
  /** today's API-equivalent $ (get_live) */
  costUsd: number;
  costText: string;
  costKind: CostKind;
  /** every session's output together, 60 s (liveSpeed); 0 while sessions run, null ("—") when none does */
  tps: number | null;
  /** throughput tok/s, 20 × 30 s, oldest first */
  series: number[];
  sum: ReturnType<typeof summarizeLive>;
  subs: Sub[];
  others: number;
  hint: boolean;
  show: (m: WidgetModule) => boolean;
  openMain: () => void;
  focus: LiveSession | null;
  sessions: LiveSession[];
}

const NO_SESSIONS: LiveSession[] = [];

const Dot = ({ color }: { color: string }) => <span className="inline-block size-1.5 shrink-0 rounded-full" style={{ background: color }} />;

/** "5h", "周", "Opus 周", the pool in front for agy ("Claude/GPT 周"), or the window's own label for `other`. */
const clampPct = (p: number) => Math.min(100, Math.max(0, p));

/** A thin bar. */
function Meter({ pct, color, className }: { pct: number; color: string; className?: string }) {
  return (
    <span className={cn("block h-[3px] overflow-hidden rounded-full bg-[var(--ring-track)]", className)}>
      <span className="block h-full rounded-full" style={{ width: `${clampPct(pct)}%`, background: color }} />
    </span>
  );
}

/* ───────────────────────── shared pieces ───────────────────────── */

/** Live speed, the hero of every tier: a speedometer, every session's output together over 60 s (SPEED.md "Live"). */
function Speed({ t, tps, speedTitle, base, avail }: Pick<TierProps, "t" | "tps" | "speedTitle"> & { base: number; avail: number }) {
  const text = rateText(tps, nf.format);
  return (
    <span data-tauri-drag-region className="inline-flex min-w-0 items-baseline gap-1 whitespace-nowrap [&>*]:pointer-events-none" title={speedTitle}>
      {/* the line box stays `base` tall whatever size fit() picks, so a longer number never changes the height */}
      <span className="num font-light text-ink" style={{ fontSize: fit(text, avail, base), lineHeight: `${base}px` }}>
        {text}
      </span>
      <span className="text-[11px] text-ink-3">{t("widget.tps")}</span>
    </span>
  );
}

/**
 * Last 10 minutes of throughput tok/s, every session together (`LiveStats.tokensPerSecSeries`, 20 × 30 s). Bars, not a curve: tokens are
 * counted when a response completes, so buckets are lumpy and a smoothed line would invent a trend.
 * Static SVG, no animation; stretches to its box.
 */
const TpsBars = memo(function TpsBars({ values, height, title }: { values: number[]; height: number; title?: string }) {
  const n = Math.max(1, values.length);
  const max = Math.max(1, ...values);
  const W = 200;
  const gap = 2.5;
  const bw = (W - gap * (n - 1)) / n;
  return (
    <svg viewBox={`0 0 ${W} ${height}`} preserveAspectRatio="none" width="100%" height={height} className="pointer-events-none block" aria-label={title}>
      {values.map((v, i) => {
        const h = v > 0 ? Math.max(2, (v / max) * height) : 1;
        return <rect key={i} x={i * (bw + gap)} y={height - h} width={bw} height={h} rx={1} fill={v > 0 ? "var(--accent)" : "var(--ink-4)"} opacity={i === n - 1 ? 1 : 0.3 + 0.45 * (i / n)} />;
      })}
    </svg>
  );
});

/** "3 个在跑" — turns that are still going (a finished turn is not counted). Passive: a press drags the widget. */
function Running({ label, n }: { label: string; n: number }) {
  return (
    <span className="num pointer-events-none inline-flex shrink-0 items-center gap-1 text-[11px] whitespace-nowrap text-ink-2">
      <Dot color={n > 0 ? "var(--good)" : "var(--ink-4)"} />
      {label}
    </span>
  );
}

/**
 * The widget's only click target (rings and rows are easily clicked by mistake): a small ↗ in the top
 * right corner that opens the dashboard on Overview. Faint until the pointer is over the widget (`.ccp-open`, a
 * hover transition only); the context menu's "打开 Tokencup" stays.
 */
const OpenMain = ({ t, openMain }: { t: T; openMain: () => void }) => (
  <button type="button" onClick={openMain} className="ccp-open absolute top-1 right-1 z-10 grid size-5 place-items-center rounded text-ink-2" title={t("widget.open")} aria-label={t("widget.open")}>
    <ArrowUpRight size={13} />
  </button>
);


/** "比昨天同期 ↓12%": today 00:00 → now vs yesterday 00:00 → the same time (5-min steps keep the key stable). */
export function useVsYesterday(now: number, enabled: boolean): number | null {
  const step = Math.floor(now / 300_000);
  const sofar = useMemo(() => ({ fromMs: startOfDay(step * 300_000), toMs: (step + 1) * 300_000 }), [step]);
  const delta = useOverview(sofar, { enabled, scope: useWidgetScope(enabled) }).data?.vsPrevious?.costPct;
  // Do not show stale comparisons when cost is unavailable, or a ↓0% badge.
  return enabled && delta != null && Number.isFinite(delta) && Math.abs(delta) >= 0.5 ? delta : null;
}

/**
 * "周额度 ≈3.1%" (0.27.0, QUOTA-SHARE.md): today's share of the top pool's weekly window, the rest on hover. Null
 * without quota share (older backend, API-key-only users). Same 5-minute key as useVsYesterday.
 */
export function useWeekShare(now: number, enabled: boolean): ShareView | null {
  const step = Math.floor(now / 300_000);
  const today = useMemo(() => ({ fromMs: startOfDay(step * 300_000), toMs: (step + 1) * 300_000 }), [step]);
  return useShareView(useQuotaShares(today, "total", { scope: useWidgetScope(enabled), enabled }).data);
}

/** The chip: top pool's percent ("≈" always, dimmer when extrapolated) and "+N"; hover lists every pool. */
export function WeekShare({ t, view, short = false }: { t: T; view: ShareView | null; short?: boolean }) {
  const shares = view?.rows.get("");
  if (!view || !shares?.length) return null;
  const top = shares[0];
  const v = fmtShare(top.percent);
  return (
    <span className="num whitespace-nowrap text-ink-3" title={shareTitle(t, shares, view)}>
      <span className={top.extrapolated ? "opacity-60" : undefined}>{short ? t("widget.weekShareShort", { v }) : t("widget.weekShare", { v })}</span>
      {shares.length > 1 && <span className="text-ink-4"> +{shares.length - 1}</span>}
    </span>
  );
}

/** "本月已回本 3.2 倍月费": API-equivalent $ this calendar month ÷ the plans' monthly fees. Null without plans.
 *  Over the subscriptions 订阅回本 shows (not hidden, not "已失效": lib/visibleSubs), so both agree. */
function useMonthRoi(now: number, enabled: boolean): number | null {
  const hour = startOfHour(now);
  const range = useMemo(() => {
    const d = reportDate(hour);
    return { fromMs: reportDate(d.getFullYear(), d.getMonth(), 1).getTime(), toMs: hour + 3_600_000 };
  }, [hour]);
  const all = useRoi(range, { enabled, scope: useWidgetScope(enabled) }).data;
  const settings = useSettings().data;
  const views = useQuotas(enabled).data;
  const roi = useMemo(
    () => (all ? rowsOfVisible(all, visibleSubscriptions(settings?.subscriptions ?? [], { hidden: settings?.hiddenAccounts, views })) : undefined),
    [all, settings, views],
  );
  const fee = roi?.reduce((s, r) => s + r.subscription.monthlyUsd, 0) ?? 0;
  if (!roi || fee <= 0) return null;
  return roi.reduce((s, r) => s + r.apiEquivalentUsd, 0) / fee;
}

/** "$9.24 今日 API 等价 · 比昨天同期 ↓12%"; with `bare` only the comparison (the $ is the hero). */
function CostLine({ t, costText, vs, bare = false }: { t: T; costText: string; vs: number | null; bare?: boolean }) {
  return (
    <span className="num pointer-events-none min-w-0 truncate text-ink-3">
      {!bare && (
        <>
          <span className="tc-widget-cost text-ink">{costText}</span> {t("widget.todayApi")}
        </>
      )}
      {vs != null && (
        <>
          {!bare && " · "}
          {t("widget.vsYesterday")} <span style={{ color: vs > 0 ? "var(--warn)" : "var(--good)" }}>{`${vs > 0 ? "↑" : "↓"}${Math.round(Math.abs(vs))}%`}</span>
        </>
      )}
    </span>
  );
}

/** Hover: "Claude Max · 5h 剩 62% · 周 剩 74% · 周 4天22小时后重置" — the words spelled out, the one reset shown. */
export function subTitle(t: T, s: Sub, now: number): string {
  const reset = s.reset?.win.resetsAtMs;
  return [
    s.name,
    ...s.slots.map((f) => t("widget.slotLeft", { slot: windowLabel(t, f.win), n: Math.round(leftOf(f)) })),
    s.reset && reset != null ? t("widget.slotReset", { slot: windowLabel(t, s.reset.win), time: countdown(reset - now) }) : null,
  ]
    .filter(Boolean)
    .join(" · ");
}

/** "⟳2d14h" after the window it belongs to; nothing for the other windows. */
export function ResetTag({ f, s, now, className }: { f: FlatWindow; s: Sub; now: number; className?: string }) {
  const at = f === s.reset ? f.win.resetsAtMs : null;
  if (at == null) return null;
  return <span className={cn("num whitespace-nowrap text-ink-3", className)}>⟳{shortLeft(at - now)}</span>;
}

/* ───────────────────────── Mini 240×80 ───────────────────────── */

const RING_CHIP = 40;
const MINI_H = WIDGET_SIZE.compact.h - 2;
const RING_GAP = 4;

/**
 * Always 80 px tall (MINI_H), whatever the values or the hover: the window must not resize while numbers change.
 * Left: tok/s large over "3 个在跑". Right: up to 3 quota rings (42 px, WIDGET-TIERS.md "Rings").
 * The rings don't fit under the hero in 80 px, so they sit beside it; the hero gets what they leave.
 * Nothing is written inside a ring (too small to read on a real screen): hovering a chip swaps the left
 * area to that subscription — the same pattern as Large's "hover a day" — and leaving swaps it back.
 */
function Mini(p: TierProps) {
  const { t, now, costText, tps, sum, hint, show, subs } = p;
  const chips = show("quota") ? subs.slice(0, 3) : [];
  const [peek, setPeek] = useState<string | null>(null);
  const peeked = peek == null ? null : (chips.find((c) => accountId(c.view.snapshot) === peek) ?? null);
  // 240 − 2 × 12 padding − rings − gap to the hero
  const avail = 214 - (chips.length ? chips.length * RING_CHIP + (chips.length - 1) * RING_GAP + 10 : show("quota") ? 99 : 0);
  return (
    <div data-tauri-drag-region className="flex items-center gap-2.5 overflow-hidden px-3 py-3" style={{ height: MINI_H }}>
      {peeked ? (
        <PeekLeft t={t} s={peeked} now={now} avail={avail} />
      ) : (
      <div data-tauri-drag-region className="flex min-w-0 flex-1 flex-col justify-center gap-1.5">
        {show("speed") ? (
          <Speed t={t} tps={tps} speedTitle={p.speedTitle} base={30} avail={avail - 26} />
        ) : show("cost") ? (
          <span className="tc-widget-cost num pointer-events-none font-light whitespace-nowrap text-ink" style={{ fontSize: fit(costText, avail, 28), lineHeight: "28px" }}>
            {costText}
          </span>
        ) : null}
        {hint && show("speed") && !show("sessions") ? (
          <span className="pointer-events-none truncate text-[10.5px] text-ink-3">{t("widget.menuHint")}</span>
        ) : (
          show("sessions") && (
            <span className="flex min-w-0">
              <Running label={p.sessionStatus} n={sum.running} />
            </span>
          )
        )}
      </div>
      )}
      {show("quota") &&
        (chips.length > 0 ? (
          // hover only: a press drags the widget (the ↗ is the one click target)
          <span data-tauri-drag-region onMouseLeave={() => setPeek(null)} className="flex shrink-0 items-center" style={{ gap: RING_GAP }}>
            {chips.map((c) => (
              <RingChip key={accountId(c.view.snapshot)} s={c} onPeek={setPeek} />
            ))}
          </span>
        ) : (
          <span className="pointer-events-none max-w-[89px] shrink-0 text-center text-[11px] text-ink-3">{p.emptyQuota}</span>
        ))}
    </div>
  );
}

/** One subscription's rings around its mark (always the mark). Hover: a glow, and Mini's left area peeks. */
function RingChip({ s, onPeek }: { s: Sub; onPeek: (id: string) => void }) {
  const id = accountId(s.view.snapshot);
  return (
    <span data-tauri-drag-region className="ccp-ring-chip grid place-items-center" onMouseEnter={() => onPeek(id)}>
      <QuotaRings slots={s.slots} color={s.color} stale={s.stale} size={RING_CHIP}>
        <VendorMark vendor={s.vendor} size={15} />
      </QuotaRings>
    </span>
  );
}

/**
 * Mini's left area while a ring is hovered: the account, then what is left per slot ("5h 83%" over "周 44% ⟳2d14h"),
 * the one reset at the end of its own line (lib/quotaLeft resetToShow). Numbers wear the ring's colour, or the
 * tension colour when low. Stacked, because three chips leave the left area ~78 px wide; the label column, the gaps and the line boxes
 * (14 + 2 × 19 = 52 px) leave air around the numbers and fit Mini's 56 px inner height with any values.
 */
function PeekLeft({ t, s, now, avail }: { t: T; s: Sub; now: number; avail: number }) {
  const resetText = s.reset?.win.resetsAtMs != null ? `⟳${shortLeft(s.reset.win.resetsAtMs - now)}` : "";
  // what the reset tag takes (measured: ⟳ ≈ 1 em, the rest ≈ 0.6 em at 9 px, + the gap), so the numbers shrink before it is cut
  const tag = resetText ? Math.ceil(resetText.length * 5.6) + 5 : 0;
  const longest = Math.max(...s.slots.map((f) => `${Math.round(leftOf(f))}%`.length));
  // label column 13 px + 3 px gap; both rows share one size so they line up
  const size = fit("0".repeat(longest), avail - 16 - tag, 15, 11);
  return (
    <div className="pointer-events-none flex min-w-0 flex-1 flex-col justify-center gap-0.5 overflow-hidden" title={subTitle(t, s, now)}>
      <span className="h-[14px] truncate text-[10.5px] leading-[14px] text-ink-2">{s.name}</span>
      {s.slots.map((f, i) => (
        <span key={i} className="flex h-[19px] items-baseline overflow-hidden whitespace-nowrap">
          <span className="w-[13px] shrink-0 text-[10px] leading-[19px] text-ink-3">{windowLabel(t, { ...f.win, scope: null })}</span>
          <span className="num ml-[3px] font-normal tracking-[0.01em]" style={{ fontSize: size, lineHeight: "19px", color: lowTone(f) ?? s.color }}>
            {Math.round(leftOf(f))}
            <span className="ml-px text-[0.62em]">%</span>
          </span>
          <ResetTag f={f} s={s} now={now} className="ml-[3px] text-[9px] leading-[19px] tracking-[-0.02em]" />
        </span>
      ))}
    </div>
  );
}

/* ───────────────────────── shared rows ───────────────────────── */

/** Hero row: tok/s over all sessions + the 10-minute throughput bars (or today's $ big when speed is hidden). */
function HeroRow({ t, tps, speedTitle, series, costText, show, height, base, padRight = 0 }: Pick<TierProps, "t" | "tps" | "speedTitle" | "series" | "costText" | "show"> & { height: number; base: number; padRight?: number }) {
  if (!show("speed") && !show("cost")) return null;
  return (
    <div data-tauri-drag-region className="flex min-w-0 shrink-0 items-end gap-3" style={{ height }}>
      {show("speed") ? (
        <>
          <Speed t={t} tps={tps} speedTitle={speedTitle} base={base} avail={120} />
          <div className="min-w-0 flex-1 pb-[3px]" title={t("widget.series")}>
            <TpsBars values={series} height={height - 12} title={t("widget.series")} />
          </div>
        </>
      ) : (
        <span className="tc-widget-cost num pointer-events-none min-w-0 flex-1 leading-none font-extralight whitespace-nowrap text-ink" style={{ fontSize: fit(costText, 240, base) }}>
          {costText}
        </span>
      )}
      {padRight > 0 && <span className="shrink-0" style={{ width: padRight }} />}
    </div>
  );
}

/**
 * One subscription as a 双圈 2.0 row: rings (outer = first slot, inner = second, both what is LEFT) around the mark ·
 * the name over what is left per slot, "5h 43%   周 55% ⟳2d7h": the one reset at the end of its own window
 * (lib/quotaLeft resetToShow). Passive (a press drags the widget); the hover spells it out. Fixed height, so the
 * window never resizes while numbers change.
 */
const RingRow = memo(function RingRow({ t, s, now, ring, height }: { t: T; s: Sub; now: number; ring: number; height: number }) {
  return (
    <div data-tauri-drag-region title={subTitle(t, s, now)} className="flex w-full shrink-0 items-center gap-2.5 border-t border-hairline-2 first:border-t-0" style={{ height }}>
      <QuotaRings slots={s.slots} color={s.color} stale={s.stale} size={ring}>
        <VendorMark vendor={s.vendor} size={Math.round(ring * 0.38)} />
      </QuotaRings>
      <span className="pointer-events-none min-w-0 flex-1">
        <span className="block truncate text-[12px] leading-[16px] text-ink">{s.name}</span>
        <span className="num flex h-[16px] items-baseline gap-3 overflow-hidden whitespace-nowrap">
          {s.slots.slice(0, 2).map((f, i) => (
            <span key={i} className="flex shrink-0 items-baseline">
              <span className="text-[10.5px] text-ink-3">{windowLabel(t, { ...f.win, scope: null })}</span>
              <span className="ml-1 text-[13px] leading-[16px]" style={{ color: lowTone(f) ?? "var(--ink)" }}>
                {Math.round(leftOf(f))}
                <span className="ml-px text-[0.7em]">%</span>
              </span>
              <ResetTag f={f} s={s} now={now} className="ml-1.5 text-[10.5px]" />
            </span>
          ))}
        </span>
      </span>
    </div>
  );
});

/**
 * The top of Standard shows the speed and the number of contributors in that interval, today’s cost and the change
 * against yesterday on the right. Without speed the $ takes the left; without cost the right is empty.
 */
function TopRow({ t, tps, speedNote, speedTitle, costText, vs, share, show, height, base }: Pick<TierProps, "t" | "tps" | "speedNote" | "speedTitle" | "costText" | "show"> & { vs: number | null; share: ShareView | null; height: number; base: number }) {
  const speed = show("speed");
  const cost = show("cost");
  const text = rateText(tps, nf.format);
  if (!speed && !cost) return null;
  return (
    <div data-tauri-drag-region className="flex min-w-0 shrink-0 items-end gap-3" style={{ height }}>
      {speed ? (
        <div className="flex min-w-0 flex-1 items-end gap-1.5" title={speedTitle}>
          <span className="num pointer-events-none font-light whitespace-nowrap text-ink" style={{ fontSize: fit(text, cost ? 120 : 180, base), lineHeight: `${base}px` }}>
            {text}
          </span>
          <span className="flex min-w-0 flex-col pb-[2px] text-[10.5px] leading-[13px]">
            <span className="num pointer-events-none truncate text-ink-3">
              {t("widget.tps")}
            </span>
            <span className="truncate text-ink-2" title={speedTitle}>{speedNote}</span>
          </span>
        </div>
      ) : (
        <div className="flex min-w-0 flex-1 items-baseline gap-2">
          <span className="tc-widget-cost num pointer-events-none font-light whitespace-nowrap text-ink" style={{ fontSize: fit(costText, 180, base), lineHeight: `${base}px` }}>
            {costText}
          </span>
          <span className="min-w-0 truncate text-[11px] text-ink-2">{t("widget.today")}</span>
        </div>
      )}
      {speed && cost && (
        <span className="pointer-events-none flex shrink-0 flex-col items-end pb-[2px] leading-[1.25]">
          <span className="num text-[10.5px] whitespace-nowrap text-ink-3">
            {t("widget.today")}
            {vs != null && (
              <span style={{ color: vs > 0 ? "var(--warn)" : "var(--good)" }}>{` ${vs > 0 ? "↑" : "↓"}${Math.round(Math.abs(vs))}%`}</span>
            )}
            {share?.rows.get("") && (
              <span className="pointer-events-auto">
                {" · "}
                <WeekShare t={t} view={share} short />
              </span>
            )}
          </span>
          <span className="tc-widget-cost num text-[18px] whitespace-nowrap text-ink">{costText}</span>
        </span>
      )}
      {/* room for the corner ↗ (Widget's OpenMain) */}
      <span className="w-3 shrink-0" />
    </div>
  );
}

/* ───────────────────────── Standard 320×168 ───────────────────────── */

/**
 * tok/s and today's $ on one row, then one 双圈 row per subscription (up to 3).
 * 168 px including the border. Padding 18, top 36, gap 6, rule 4 and 3 × 34.
 */
const STD_ROW = 34;
function Standard(p: TierProps) {
  const { now, show, subs } = p;
  const compare = p.active && p.costReady && show("cost") && show("speed");
  const vs = useVsYesterday(now, compare && p.costKind !== "none");
  const share = useWeekShare(now, compare);
  const rows = subs.slice(0, 3);
  return (
    <div data-tauri-drag-region className="flex flex-col gap-1.5 px-3.5 py-[9px]">
      <TopRow {...p} vs={vs} share={share} height={36} base={30} />
      {show("quota") && (
        <div data-tauri-drag-region className={cn("flex flex-col", (show("speed") || show("cost")) && "border-t border-hairline-2 pt-[3px]")}>
          {rows.length ? (
            rows.map((s) => <RingRow key={accountId(s.view.snapshot)} t={p.t} s={s} now={now} ring={30} height={STD_ROW} />)
          ) : (
            <span className="pointer-events-none flex items-center text-[11px] text-ink-3" style={{ height: STD_ROW }}>
              {p.emptyQuota}
            </span>
          )}
        </div>
      )}
    </div>
  );
}

/* ───────────────────────── Large 380×360 ───────────────────────── */

const LARGE = { pad: 22, hero: 44, line: 16, gap: 6, chart: 70, rule: 7, now: 38, acct: 40, more: 16, other: 18 };

/**
 * Everything above · subscriptions · 7-day bars by harness (hover a day: the hero shows that day) ·
 * the now row (running session, else the latest finished) · payback this month.
 */
function Large(p: TierProps) {
  const { t, now, show, subs, others, focus, sessions, hint, costText } = p;
  const compare = p.active && p.costReady && show("cost");
  const vs = useVsYesterday(now, compare && p.costKind !== "none");
  const roi = useMonthRoi(now, compare);
  const share = useWeekShare(now, compare);
  const week = useWeek(now, p.active && show("chart"));
  const [day, setDay] = useState<DayPoint | null>(null);
  const hero = show("speed") || show("cost");

  // fixed budget → the account list gets whole rows only, the rest becomes "还有 N 个"
  const L = LARGE;
  const taken =
    L.pad +
    (hero ? L.hero + L.gap : 0) +
    (show("cost") || hint ? L.line + L.gap : 0) +
    (show("resources") ? L.line + L.gap : 0) +
    (show("chart") ? L.chart + L.gap : 0) +
    (show("sessions") ? L.rule + L.now + L.gap : 0) +
    L.rule;
  const room = WIDGET_SIZE.expanded.h - 2 - taken;
  const fitsAll = others === 0 && Math.floor(room / L.acct) >= subs.length;
  const cap = show("quota") ? (fitsAll ? subs.length : Math.max(1, Math.floor((room - L.more) / L.acct))) : 0;
  const accounts = subs.slice(0, cap);
  const more = subs.length - accounts.length + others;
  // the other running sessions fill what the accounts leave, one 18 px row each; the rest stay "+N 在跑"
  const running = useMemo(() => sortLive(sessions).filter((s) => isActive(s.activity) && s.sessionId !== focus?.sessionId), [sessions, focus]);
  const spare = room - (show("quota") ? Math.max(1, accounts.length) * L.acct + (more > 0 ? L.more : 0) : 0);
  const otherRows = show("sessions") ? running.slice(0, Math.max(0, Math.floor(spare / L.other))) : [];
  const othersRunning = running.length - otherRows.length;

  return (
    <div data-tauri-drag-region className="relative flex h-full flex-col gap-1.5 px-3.5 py-[11px]">
      {day && hero && show("chart") ? <DayHero t={t} d={day} /> : <HeroRow {...p} height={44} base={40} padRight={16} />}
      {(show("cost") || hint) && (
        <div data-tauri-drag-region className="flex h-4 min-w-0 shrink-0 items-center gap-2 text-[11px]">
          <span className="flex min-w-0 flex-1">
            {show("cost") ? <CostLine t={t} costText={costText} vs={vs} bare={!show("speed")} /> : <span className="truncate text-ink-3">{t("widget.menuHint")}</span>}
          </span>
          {show("cost") && share?.rows.get("") && (
            <span className="shrink-0">
              <WeekShare t={t} view={share} />
            </span>
          )}
          {show("cost") && roi != null && (
            <span className="num pointer-events-none shrink-0 whitespace-nowrap text-ink-3" title={t("widget.roiHint")}>
              {t("widget.roi", { n: roi >= 10 ? Math.round(roi) : roi.toFixed(1) })}
            </span>
          )}
        </div>
      )}
      {show("resources") && <ResourcesLine t={t} />}
      {show("chart") && <WeekBars t={t} days={week} active={day?.tsMs ?? null} onHover={setDay} />}
      {show("quota") && (
        <div data-tauri-drag-region className="flex min-h-0 flex-col border-t border-hairline-2 pt-1.5">
          {accounts.length ? (
            accounts.map((s) => <RingRow key={accountId(s.view.snapshot)} t={t} s={s} now={now} ring={34} height={L.acct} />)
          ) : (
            <span className="pointer-events-none flex items-center text-[11px] text-ink-3" style={{ height: L.acct }}>{p.emptyQuota}</span>
          )}
          {more > 0 && <span className="pointer-events-none h-4 self-start text-[10.5px] leading-4 text-ink-3">{t("widget.moreAccounts", { n: more })}</span>}
        </div>
      )}
      {show("sessions") && (
        <div data-tauri-drag-region className="mt-auto border-t border-hairline-2 pt-1.5">
          <NowRow t={t} s={focus} status={p.sessionStatus} others={othersRunning} now={now} />
          {otherRows.map((s) => (
            <OtherRow key={s.sessionId} s={s} now={now} />
          ))}
        </div>
      )}
    </div>
  );
}

/**
 * "agent 合计 CPU 38 % · 内存 2.1 GB" (0.8.1). Mounted only in Large with the module on; polls every 5 s
 * only while the widget is visible, so the backend samples nothing otherwise. CPU "—" until it's ready.
 */
export function ResourcesLine({ t }: { t: T }) {
  const active = useWindowActive();
  const r = useResources(active).data;
  return (
    <span className="num pointer-events-none flex h-4 shrink-0 items-center gap-1.5 truncate text-[11px] text-ink-3" title={t("resources.totalHint")}>
      {r
        ? t("widget.resources", { cpu: r.cpuReady ? cpuPct(r.totalCpuPercent) : "—", mem: bytes(r.totalMemoryBytes) })
        : t("widget.resources", { cpu: "—", mem: "—" })}
    </span>
  );
}

export interface DayPoint {
  tsMs: number;
  costUsd: number;
  tokens: number;
  requests: number;
  /** per harness, largest overall first; empty until the backend sends `seriesByHarness` */
  parts: { harness: Harness; costUsd: number }[];
}

/**
 * The last 7 days (today last), from get_overview over 7 days (daily buckets). Its own query: refetched on
 * `usage://updated` at most once per 10 s (useWeekOverview). The range moves only at midnight.
 */
export function useWeek(now: number, enabled: boolean): DayPoint[] | null {
  const day = startOfDay(now);
  const range = useMemo(() => lastDays(7, day), [day]);
  const data = useWeekOverview(range, enabled, useWidgetScope(enabled)).data;
  return useMemo(() => {
    if (!data) return null;
    const days: DayPoint[] = Array.from({ length: 7 }, (_, i) => ({ tsMs: dayStart(range.fromMs, i), costUsd: 0, tokens: 0, requests: 0, parts: [] }));
    const at = (ts: number) => days[Math.round((startOfDay(ts) - range.fromMs) / DAY)];
    for (const x of data.series) {
      const d = at(x.tsMs);
      if (d) Object.assign(d, { costUsd: d.costUsd + x.costUsd, tokens: d.tokens + x.tokens, requests: d.requests + x.requests });
    }
    const total = (h: { points: { costUsd: number }[] }) => h.points.reduce((n, x) => n + x.costUsd, 0);
    for (const h of [...(data.seriesByHarness ?? [])].sort((a, b) => total(b) - total(a)))
      for (const x of h.points) if (x.costUsd > 0) at(x.tsMs)?.parts.push({ harness: h.harness, costUsd: x.costUsd });
    return days;
  }, [data, range]);
}

const WEEK_BAR_H = 56;

/**
 * 7 stacked day bars (API-equivalent $, coloured by harness; one accent bar per day until
 * `seriesByHarness` arrives). Static; hover only swaps which day the hero shows.
 */
export const WeekBars = memo(function WeekBars({ t, days, active, onHover }: { t: T; days: DayPoint[] | null; active: number | null; onHover: (d: DayPoint | null) => void }) {
  const { i18n } = useTranslation();
  const weekday = useMemo(() => reportFormatter(i18n.language, { weekday: "narrow" }), [i18n.language]);
  const list = days ?? [];
  const max = Math.max(0, ...list.map((d) => d.costUsd));
  return (
    <div data-tauri-drag-region className="grid h-[70px] shrink-0 grid-cols-7 gap-2" title={t("widget.chart")} onMouseLeave={() => onHover(null)}>
      {(days ?? Array.from({ length: 7 }, () => null)).map((d, i) => {
        const h = d && max > 0 && d.costUsd > 0 ? Math.max(2, (d.costUsd / max) * WEEK_BAR_H) : 0;
        const parts = d?.parts.length ? d.parts : d && d.costUsd > 0 ? [{ harness: null, costUsd: d.costUsd }] : [];
        const sum = parts.reduce((n, x) => n + x.costUsd, 0);
        const last = i === 6;
        return (
          <span key={d?.tsMs ?? i} data-tauri-drag-region className="flex min-w-0 flex-col gap-[3px]" onMouseEnter={d ? () => onHover(d) : undefined}>
            <span
              data-tauri-drag-region
              className="flex flex-col justify-end transition-opacity duration-150"
              style={{ height: WEEK_BAR_H, opacity: active == null || active === d?.tsMs ? 1 : 0.4 }}
            >
              {h > 0 ? (
                <span className="pointer-events-none flex flex-col-reverse overflow-hidden rounded-[3px]" style={{ height: h }}>
                  {parts.map((x) => (
                    <span key={x.harness ?? "all"} className="block shrink-0" style={{ height: `${(x.costUsd / sum) * 100}%`, background: x.harness ? harnessMeta(x.harness).color : "var(--accent)" }} />
                  ))}
                </span>
              ) : (
                <span className="pointer-events-none h-px bg-[var(--ink-4)]" />
              )}
            </span>
            <span className={cn("pointer-events-none text-center text-[9.5px] leading-[11px]", last ? "text-ink-2" : "text-ink-4")}>
              {last ? t("widget.today") : d ? weekday.format(d.tsMs) : ""}
            </span>
          </span>
        );
      })}
    </div>
  );
});

/** The hovered day in the hero's place: its $ big, then date · tokens · requests · per-harness split. */
export function DayHero({ t, d }: { t: T; d: DayPoint }) {
  const { i18n } = useTranslation();
  const date = reportFormatter(i18n.language, { month: "numeric", day: "numeric", weekday: "short" }).format(d.tsMs);
  const text = usd(d.costUsd, { decimals: 2 });
  return (
    <div data-tauri-drag-region className="pointer-events-none flex h-[44px] min-w-0 shrink-0 items-end gap-3 pr-4">
      <span className="num shrink-0 leading-none font-light text-ink" style={{ fontSize: fit(text, 150, 40) }}>
        {text}
      </span>
      <span className="flex min-w-0 flex-col pb-[2px] text-[11px] leading-[15px]">
        <span className="truncate text-ink-2">{date}</span>
        <span className="num truncate text-ink-3">{t("widget.dayHero", { tokens: tokens(d.tokens), n: nf.format(d.requests) })}</span>
      </span>
    </div>
  );
}

/** Another running session, one line: mark · title · turn timer. Passive: a press drags the widget. */
const OtherRow = memo(function OtherRow({ s, now }: { s: LiveSession; now: number }) {
  return (
    <div
      data-tauri-drag-region
      title={s.title ?? s.projectName ?? s.sessionId}
      className="-mx-1.5 grid h-[18px] w-[calc(100%+12px)] grid-cols-[14px_minmax(0,1fr)_auto] items-center gap-2 rounded-md px-1.5 text-left text-[11px] [&>*]:pointer-events-none"
    >
      <HarnessLogo harness={s.harness} size={12} />
      <span className="truncate text-ink-2">{s.title ?? s.projectName ?? "—"}</span>
      <span className="num text-[10.5px] text-ink-3">{timer(now - timerStart(s))}</span>
    </div>
  );
});

/** Solid: the harness reported this state itself (`activityExact`); ring: inferred from log timing. */
function StateDot({ color, exact }: { color: string; exact: boolean }) {
  return <span className="inline-block size-1.5 shrink-0 rounded-full" style={exact ? { background: color } : { boxShadow: `inset 0 0 0 1.25px ${color}` }} />;
}

/**
 * The session in focus, two lines:
 *   [logo] title · model · effort                         +2 在跑
 *          ● 运行中   上下文 ═ 42%   缓存 3:12              4:05
 * Context and cache appear only when the backend knows them (never a 0). The cache countdown turns
 * amber under a minute and disappears once expired.
 */
const NowRow = memo(function NowRow({ t, s, status, others, now }: { t: T; s: LiveSession | null; status: string; others: number; now: number }) {
  if (!s) return <span className="pointer-events-none flex h-[38px] items-center text-[11px] text-ink-3">{status}</span>;
  const active = isActive(s.activity);
  const ctx = contextPct(s);
  const cacheLeft = cacheLeftMs(s, now);
  const meta = [s.model ? shortModel(s.model) : null, s.reasoningEffort].filter(Boolean).join(" · ");
  const exact = s.activityExact === true;
  return (
    <div
      data-tauri-drag-region
      title={s.title ?? s.projectName ?? s.sessionId}
      className="-mx-1.5 flex h-[38px] w-[calc(100%+12px)] flex-col justify-center gap-[3px] rounded-md px-1.5 text-left"
    >
      <span className="flex h-4 w-full min-w-0 items-center gap-2 text-[11.5px]">
        <HarnessLogo harness={s.harness} size={14} />
        <span className="min-w-0 flex-1 truncate">
          <span className={active ? "text-ink" : "text-ink-2"}>{s.title ?? s.projectName ?? "—"}</span>
          {meta && <span className="text-ink-3"> · {meta}</span>}
        </span>
        {others > 0 && <span className="num shrink-0 text-[10.5px] text-ink-3">{t("widget.moreRunning", { n: others })}</span>}
      </span>
      <span className="num flex h-[14px] w-full min-w-0 items-center gap-2.5 pl-[22px] text-[10.5px] whitespace-nowrap text-ink-3">
        <span className="inline-flex shrink-0 items-center gap-1" title={exact ? t("widget.exact", { name: harnessMeta(s.harness).name }) : t("widget.inferred")}>
          <StateDot color={ACTIVITY_COLOR[s.activity]} exact={exact} />
          {t(`live.${s.activity}`)}
          {s.activity === "waiting_approval" && (
            // a guess, so just a small mark; the tooltip says what it means
            <span className="text-ink-4" title={t("live.guessNote")}>
              ?
            </span>
          )}
        </span>
        {ctx != null &&
          (ctx > 100 ? (
            // over the assumed window (a 1M session logged without "[1m]"): tokens, not a wrong %
            <span className="shrink-0" title={t("widget.contextOver", { used: tokens(s.contextTokens ?? 0), total: tokens(s.contextWindow ?? 0) })}>
              {t("widget.context")} {tokens(s.contextTokens ?? 0)}
            </span>
          ) : (
            <span className="inline-flex shrink-0 items-center gap-1" title={t("widget.contextHint", { used: tokens(s.contextTokens ?? 0), total: tokens(s.contextWindow ?? 0) })}>
              {t("widget.context")}
              <Meter pct={ctx} color={contextColor(ctx)} className="w-6" />
              <span style={{ color: ctx >= 75 ? contextColor(ctx) : undefined }}>{Math.round(ctx)}%</span>
            </span>
          ))}
        {cacheLeft > 0 && (
          <span className="shrink-0" style={{ color: cacheLeft < 60_000 ? "var(--warn)" : undefined }} title={t("widget.cacheHint")}>
            {t("widget.cache", { time: timer(cacheLeft) })}
          </span>
        )}
        <span className="ml-auto shrink-0">{active ? timer(now - timerStart(s)) : clock(s.activity === "ended" ? (s.endedMs ?? s.activitySinceMs) : s.activitySinceMs)}</span>
      </span>
    </div>
  );
});

/* ───────────────────────── browser preview ───────────────────────── */

/** Browser-only stage that shows all three tiers over a fake desktop. */
function WidgetPreviewStage() {
  const { t } = useTranslation();
  const settings = useSettings();
  const [stress, setStress] = useState(false);
  // the OS glass (B33 data-backdrop) over the fake desktop; off = the opaque card a "none" backdrop gets
  const [glass, setGlass] = useState(false);
  const w = settings.data?.widget;
  // the stage can flip the variant without touching the settings
  const [beta, setBeta] = useState<boolean | null>(null);
  const variant = (beta ?? w?.variant === "beta") ? "beta" : "standard";
  const modules = useMemo(() => ({ compact: visibleModules(w, "compact"), regular: visibleModules(w, "regular"), expanded: visibleModules(w, "expanded") }), [w]);
  const override = stress ? { costUsd: 1234.56, tps: 1234, todayTokens: 987_654_321, usedPct: 100 } : undefined;
  return (
    <div className="relative flex h-full flex-col items-center gap-6 overflow-auto bg-[linear-gradient(135deg,#9fb3c8,#d7c5b5_55%,#e9b8a0)] p-10 dark:bg-[linear-gradient(135deg,#0d1419,#1a2430_55%,#2a1c1a)]">
      <div className="flex flex-wrap items-center justify-center gap-2">
        <span className="rounded-full bg-black/25 px-3 py-1 text-[12px] text-white/90">{t("widget.preview")}</span>
        <button type="button" onClick={() => setStress((s) => !s)} className="rounded-full bg-black/25 px-3 py-1 text-[12px] text-white/90 hover:bg-black/35">
          {stress ? "✓ " : ""}$1,234.56 · 1,234 tok/s · 100%
        </button>
        <button type="button" onClick={() => setBeta(variant !== "beta")} className="rounded-full bg-black/25 px-3 py-1 text-[12px] text-white/90 hover:bg-black/35">
          {variant === "beta" ? "✓ " : ""}Beta
        </button>
        <button type="button" onClick={() => setGlass((g) => !g)} className="rounded-full bg-black/25 px-3 py-1 text-[12px] text-white/90 hover:bg-black/35">
          {glass ? "✓ " : ""}{t("widget.previewGlass")}
        </button>
      </div>
      <div className="my-auto flex flex-wrap items-start justify-center gap-8" data-backdrop={glass ? "acrylic" : undefined}>
        {(["compact", "regular", "expanded"] as const).map((s) => (
          <div key={s} className="flex flex-col items-center gap-2">
            <Widget size={s} variant={variant} opacity={w?.opacity ?? 0.92} modules={modules[s]} override={override} glass={glass} />
            <span className={cn("rounded-full px-2.5 py-0.5 text-[11px] text-white/85", w?.size === s ? "bg-black/45" : "bg-black/20")}>{t(`widget.sizes.${s}`)}</span>
          </div>
        ))}
      </div>
      <Suspense fallback={null}>
        <MockWidgetMenu />
      </Suspense>
    </div>
  );
}
