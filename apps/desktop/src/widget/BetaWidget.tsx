import type { WidgetSize } from "@tokencup/contract";
import { memo, useMemo, useState, type CSSProperties, type ReactNode } from "react";
import { MiniBars } from "@/components/charts/Bars";
import { HarnessLogo } from "@/components/ui/HarnessLogo";
import { leftOf, lowTone, QuotaRings } from "@/components/ui/SlotRings";
import { VendorMark } from "@/components/ui/VendorMark";
import { useSeries } from "@/data/queries";
import { accountId } from "@/lib/accounts";
import { cn } from "@/lib/cn";
import { useWidgetScope } from "@/lib/devices";
import { shortModel } from "@/lib/format";
import { ACTIVITY_COLOR, isActive, rateText, timer, timerStart } from "@/lib/live";
import { shortLeft, windowLabel, type Sub } from "@/lib/quotaSubs";
import { lastDays, startOfDay, startOfHour } from "@/lib/range";
import { nowIndex } from "@/pages/overview/standard/buckets";
import { Money } from "@/pages/overview/beta/parts";
import "@/pages/overview/beta/beta.css";
import { DayHero, ResetTag, ResourcesLine, subTitle, useVsYesterday, useWeek, useWeekShare, WeekBars, WeekShare, type DayPoint, type TierProps } from "./WidgetPage";

/*
 * Beta widget (WidgetSettings.variant = "beta", lazy chunk): one light-through tile per question, on the widget's
 * own plate (opaque without an OS backdrop, glass with one). Same data and update rule as the standard widget: the
 * tiles re-render only when a live value changes; the cost tile's bars follow the usage invalidation.
 * Sizes keep the window sizes (240×80, 320×168, 380×360); the window height still follows the content.
 */

type Role = "cost" | "quota" | "speed" | "neu";

/** A tile. Passive: a press drags the widget; the corner ↗ is the one click target. */
function Tile({ role, light, className, style, title, children }: { role: Role; light: [string, string, string]; className?: string; style?: CSSProperties; title?: string; children: ReactNode }) {
  const css = { "--at": light[0], "--at2": light[1], "--hp": light[2], ...style } as CSSProperties;
  return (
    <div data-tauri-drag-region className={cn("bx-card bx-tile pointer-events-auto text-left", `bx-${role}`, className)} style={css} title={title}>
      {children}
    </div>
  );
}

const L_SPEED: [string, string, string] = ["100% 100%", "0% 0%", "40% 40%"];
const L_COST: [string, string, string] = ["100% 0%", "0% 100%", "40% 70%"];
const L_QUOTA: [string, string, string] = ["100% 0%", "0% 120%", "40% 50%"];
const L_NEU: [string, string, string] = ["100% 50%", "0% 0%", "40% 50%"];

export default function BetaWidget({ size, p }: { size: WidgetSize; p: TierProps }) {
  const { show, subs } = p;
  const quota = show("quota");
  const chart = size === "expanded" && show("chart");
  const week = useWeek(p.now, p.active && chart);
  const [day, setDay] = useState<DayPoint | null>(null);
  if (size === "compact") {
    const s = subs[0];
    return (
      <div data-tauri-drag-region className="flex h-[78px] gap-1.5 p-1.5">
        {show("speed") ? <SpeedTile p={p} compact /> : show("sessions") && (
          <Tile role="neu" light={L_NEU} className="flex min-w-0 flex-1 flex-col justify-center gap-1">
            <span className="truncate text-[10.5px] text-ink-2">{p.t("widget.sessions")}</span>
            <span className="truncate text-[12px]">{p.sessionStatus}</span>
          </Tile>
        )}
        {quota && (s ? <RingTile t={p.t} s={s} now={p.now} ring={38} wide /> : <NoQuota p={p} />)}
      </div>
    );
  }
  const top = (show("speed") || show("cost")) && (
    <div data-tauri-drag-region className="flex h-[68px] shrink-0 gap-1.5">
      {show("speed") && <SpeedTile p={p} />}
      {show("cost") && <CostTile p={p} />}
    </div>
  );
  if (size === "regular")
    return (
      <div data-tauri-drag-region className="flex flex-col gap-1.5 p-1.5">
        {top}
        {quota && (subs.length ? (
          <div data-tauri-drag-region className="flex gap-1.5">
            {subs.slice(0, 3).map((s) => (
              <RingTile key={accountId(s.view.snapshot)} t={p.t} s={s} now={p.now} ring={30} />
            ))}
          </div>
        ) : (
          <NoQuota p={p} />
        ))}
      </div>
    );
  // Each block contributes its height plus a 6 px gap. Include the surface border,
  // the outer padding and a single gap credit before fitting whole account rows.
  const used = 8 + (top ? 74 : 0) + (show("resources") ? 22 : 0) + (chart ? 76 : 0) + (show("sessions") ? 52 : 0);
  const rows = subs.slice(0, Math.min(3, Math.floor((360 - used) / 64)));
  const more = subs.length - rows.length + p.others;
  return (
    <div data-tauri-drag-region className="flex flex-col gap-1.5 p-1.5">
      {top && (
        <div data-tauri-drag-region className="relative">
          <div className={day && chart ? "invisible" : undefined}>{top}</div>
          {day && chart && (
            <div className="absolute inset-0 flex items-center px-1"><DayHero t={p.t} d={day} /></div>
          )}
        </div>
      )}
      {show("resources") && <ResourcesLine t={p.t} />}
      {chart && <WeekBars t={p.t} days={week} active={day?.tsMs ?? null} onHover={setDay} />}
      {quota &&
        (rows.length ? (
          rows.map((s, i) => <SubTile key={accountId(s.view.snapshot)} p={p} s={s} more={i === rows.length - 1 ? more : 0} />)
        ) : (
          <NoQuota p={p} />
        ))}
      {show("sessions") && <SessionTile p={p} />}
    </div>
  );
}

function NoQuota({ p }: { p: TierProps }) {
  return (
    <Tile role="quota" light={L_QUOTA} className="flex min-h-9 flex-1 items-center">
      <span className="text-[11px] leading-tight text-ink-2">{p.emptyQuota}</span>
    </Tile>
  );
}

/* ---------- 现在多快 ---------- */

const SpeedTile = memo(function SpeedTile({ p, compact = false }: { p: TierProps; compact?: boolean }) {
  const { t, tps, speedTitle, speedNote, show } = p;
  const split = compact ? show("quota") : show("cost");
  const number = rateText(tps);
  const scale = Math.min(compact ? 22 : 24, Math.floor((compact ? 80 : 102) / (number.length * 0.62 + 1.2)));
  return (
    <Tile role="speed" light={L_SPEED} className={cn("flex min-w-0 flex-col justify-between", !split ? "flex-1" : compact ? "w-[102px] shrink-0" : "w-[40%] shrink-0")} title={speedTitle}>
      <span className="flex justify-between gap-2 text-[11px] leading-[13px] text-ink-2">
        <span className="truncate">{t("widget.beta.speed")}</span>
      </span>
      <span className="bx-big whitespace-nowrap" style={{ fontSize: scale, marginTop: 0 }}>
        {number}
        <small> tok/s</small>
      </span>
      <span className="truncate text-[10.5px] leading-[13px] text-ink-2">{compact && show("sessions") ? p.sessionStatus : speedNote}</span>
    </Tile>
  );
});

/* ---------- 今天花了 ---------- */

/** Today's $ per hour for the tile's bars (a separate read, refetched with usage). */
function useTodayBars(now: number, enabled: boolean) {
  const day0 = startOfDay(now);
  const hour = startOfHour(now);
  const range = useMemo(() => lastDays(1, day0), [day0]);
  const s = useSeries(range, { bucket: "hour", scope: useWidgetScope(enabled), enabled }).data;
  return useMemo(() => (s ? { values: s.points.map((x) => x.costUsd), nowIdx: nowIndex(s.points, "hour", hour) } : null), [s, hour]);
}

const CostTile = memo(function CostTile({ p }: { p: TierProps }) {
  const { t, now, costUsd, costKind } = p;
  const enabled = p.active && p.costReady;
  const vs = useVsYesterday(now, enabled && costKind !== "none");
  const share = useWeekShare(now, enabled);
  const bars = useTodayBars(now, enabled);
  return (
    <Tile role="cost" light={L_COST} className="flex min-w-0 flex-1 flex-col justify-between">
      {/* pr-3: room for the corner ↗ over the tile's top right */}
      <span className="flex items-center justify-between gap-1 pr-3 text-[11px] leading-[14px] whitespace-nowrap text-ink-2">
        <span className="flex min-w-0 items-baseline gap-1.5 overflow-hidden">
          <span className="shrink-0">{t("widget.today")}</span>
          <WeekShare t={t} view={share} short />
        </span>
        {vs != null && <span className={cn("bx-pill shrink-0", vs > 0 ? "bx-pill-up" : "bx-pill-down")}>{`${vs > 0 ? "↑" : "↓"} ${Math.round(Math.abs(vs))}%`}</span>}
      </span>
      <span className="flex items-end justify-between gap-2.5">
        {!p.costReady ? <span title={p.speedTitle} className="text-[21px]">—</span> : costKind === "none" ? (
          <div className="bx-big" style={{ fontSize: 20, marginTop: 0 }}>{t("prices.none")}</div>
        ) : (
          <Money className="tc-widget-cost" v={costUsd} lead={costKind === "listed" ? undefined : "≈"} style={{ fontSize: costUsd >= 100000 ? 18 : 24, marginTop: 0 }} />
        )}
        {bars && p.costReady && (
          <span className="mb-1 w-[46%] min-w-0">
            <MiniBars values={bars.values} nowIdx={bars.nowIdx} height={24} color="var(--c)" nowColor="var(--bx-hi)" />
          </span>
        )}
      </span>
    </Tile>
  );
});

/* ---------- 额度 ---------- */

/**
 * Rings and the window that binds: the one whose reset the subscription shows (lib/quotaLeft resetToShow), as
 * "5h 43%" with its "⟳1h47m" right under it — the tile names one window, so its reset can only be that one's.
 * `wide`: the text beside the ring.
 */
const RingTile = memo(function RingTile({ t, s, now, ring, wide = false }: { t: TierProps["t"]; s: Sub; now: number; ring: number; wide?: boolean }) {
  const f = s.reset ?? s.tight;
  const reset = s.reset?.win.resetsAtMs ?? null;
  const pct = (
    <span className="num flex items-baseline gap-1 leading-none whitespace-nowrap">
      <span className="text-[10.5px] text-ink-2">{windowLabel(t, { ...f.win, scope: null })}</span>
      <span className={cn("font-display", wide ? "text-[18px]" : "text-[15px]")} style={{ color: lowTone(f) ?? "var(--ink)" }}>
        {Math.round(leftOf(f))}
        <small className="text-[0.6em]">%</small>
      </span>
    </span>
  );
  const note = reset != null ? <span className="bx-meta max-w-full truncate">⟳{shortLeft(reset - now)}</span> : null;
  return (
    <Tile role="quota" light={L_QUOTA} title={subTitle(t, s, now)}
      style={wide ? { padding: "5px 7px" } : { padding: "5px 6px" }}
      className={cn("min-w-0 flex-1", wide ? "flex flex-row items-center justify-center gap-2" : "flex h-[76px] flex-col items-center justify-center gap-0.5")}>
      <QuotaRings slots={s.slots} color={s.color} stale={s.stale} size={ring}>
        <VendorMark vendor={s.vendor} size={Math.round(ring * 0.36)} />
      </QuotaRings>
      {wide ? (
        <span className="pointer-events-none flex min-w-0 flex-col gap-1.5">
          {pct}
          {note}
        </span>
      ) : (
        <>
          {pct}
          {note}
        </>
      )}
    </Tile>
  );
});

/** Expanded: one wide tile per subscription: rings · name over "5h 43%   周 55% ⟳2d7h" (the one reset after its window). */
const SubTile = memo(function SubTile({ p, s, more }: { p: TierProps; s: Sub; more: number }) {
  const { t, now } = p;
  return (
    <Tile role="quota" light={L_QUOTA} title={subTitle(t, s, now)} className="flex flex-row items-center gap-3">
      <QuotaRings slots={s.slots} color={s.color} stale={s.stale} size={44}>
        <VendorMark vendor={s.vendor} size={16} />
      </QuotaRings>
      <span className="pointer-events-none min-w-0 flex-1 leading-[1.35]">
        <span className="block truncate text-[12px]">{s.name}</span>
        <span className="num flex items-baseline gap-3.5 text-[12.5px] whitespace-nowrap">
          {s.slots.slice(0, 2).map((f, i) => (
            <span key={i} className="flex items-baseline">
              <span className="text-[10.5px] text-ink-2">{windowLabel(t, { ...f.win, scope: null })}</span>
              <span className="ml-1" style={{ color: lowTone(f) ?? "var(--ink)" }}>
                {Math.round(leftOf(f))}%
              </span>
              <ResetTag f={f} s={s} now={now} className="bx-meta ml-1.5" />
            </span>
          ))}
        </span>
      </span>
      {more > 0 && <span className="bx-meta pointer-events-none shrink-0 self-end">{t("widget.beta.more", { n: more })}</span>}
    </Tile>
  );
});

/* ---------- 正在跑 ---------- */

const SessionTile = memo(function SessionTile({ p }: { p: TierProps }) {
  const { t, focus: s, now, sum } = p;
  if (!s) {
    return (
      <Tile role="neu" light={L_NEU}>
        <span className="text-[11px] text-ink-2">{p.sessionStatus}</span>
      </Tile>
    );
  }
  const active = isActive(s.activity);
  const others = Math.max(0, sum.running - (active ? 1 : 0));
  return (
    <Tile role="neu" light={L_NEU} title={s.title ?? s.projectName ?? s.sessionId} className="flex h-[46px] flex-row items-center gap-2.5">
      <HarnessLogo harness={s.harness} size={16} />
      <span className="min-w-0 flex-1 leading-[1.35]">
        <span className="block truncate text-[12px]">{s.title ?? s.projectName ?? "—"}</span>
        <span className="bx-meta flex items-center gap-1.5">
          <i className="block size-1.5 rounded-full" style={{ background: ACTIVITY_COLOR[s.activity] }} />
          {t(`live.${s.activity}`)}
          {s.model && <span className="truncate">· {shortModel(s.model)}</span>}
          {others > 0 && <span>· {t("widget.moreRunning", { n: others })}</span>}
        </span>
      </span>
      <span className="num shrink-0 text-[13px]">{active ? timer(now - timerStart(s)) : ""}</span>
    </Tile>
  );
});
