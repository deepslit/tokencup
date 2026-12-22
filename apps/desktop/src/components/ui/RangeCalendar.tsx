import { reportDate, reportFormatter } from "../../lib/reportTime.ts";
import { Check, ChevronLeft, ChevronRight } from "lucide-react";
import { memo, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import type { TimeRange } from "@tokencup/contract";
import { cn } from "@/lib/cn";
import { locale } from "@/lib/format";
import { useToday } from "@/hooks";
import { RANGE_SHORTCUTS, shiftMonth, shortcutDays, startOfDay, type RangeShortcut } from "@/lib/range";

/** Day `n` days after the day `ms` (calendar arithmetic, so DST days stay whole). */
const addDays = (ms: number, n: number) => {
  const d = reportDate(ms);
  d.setDate(d.getDate() + n);
  return d.getTime();
};
const monthOf = (ms: number) => {
  const d = reportDate(ms);
  return reportDate(d.getFullYear(), d.getMonth(), 1).getTime();
};
const addMonths = (month: number, n: number) => {
  const d = reportDate(month);
  return reportDate(d.getFullYear(), d.getMonth() + n, 1).getTime();
};
/** Whole days from `a` to `b`, both included. */
export const dayCount = (a: number, b: number) => Math.round((b - a) / 86_400_000) + 1;

/** The 42 days (6 weeks, so the height never changes) shown for a month, from its first week's start. */
function gridOf(month: number, weekStart: 0 | 1): number[] {
  const d = reportDate(month);
  const offset = (d.getDay() - weekStart + 7) % 7;
  return Array.from({ length: 42 }, (_, i) => reportDate(d.getFullYear(), d.getMonth(), 1 - offset + i).getTime());
}

type Phase = "done" | "picking";

/**
 * Two months side by side (last month · this month by default), the shortcuts on the left, the chosen days and
 * 取消 / 应用 at the bottom. First click: the start; moving the pointer previews the band; second click: the end
 * (a day before the start becomes the new start; the same day twice is one day). The range applies on 应用 (or
 * Enter, which lands on 应用 after the end is picked), not on the second click: every page re-reads its data when
 * the range changes, so a range is applied once, after it is checked, and a wrong end is fixed by clicking again.
 * A shortcut is a whole choice in one click and applies at once. Future days are off; the right month never goes
 * past this one. Keys: arrows move the day (±1, ±7), PageUp / PageDown a month, Enter / Space pick, Esc closes.
 */
export const RangeCalendar = memo(function RangeCalendar({
  range,
  onApply,
  onCancel,
}: {
  range: TimeRange;
  /** inclusive first and last day (starts of day) */
  onApply: (from: number, to: number) => void;
  onCancel: () => void;
}) {
  const { t, i18n } = useTranslation();
  const weekStart: 0 | 1 = i18n.language.startsWith("zh") ? 1 : 0;
  const today = useToday();
  const thisMonth = monthOf(today);
  const [right, setRight] = useState(() => Math.min(thisMonth, monthOf(range.toMs - 1)));
  const [a, setA] = useState<number | null>(() => startOfDay(range.fromMs));
  const [b, setB] = useState<number | null>(() => Math.min(today, startOfDay(range.toMs - 1)));
  const [phase, setPhase] = useState<Phase>("done");
  const [hover, setHover] = useState<number | null>(null);
  const [focus, setFocus] = useState(() => Math.min(today, startOfDay(range.toMs - 1)));
  const grid = useRef<HTMLDivElement>(null);
  const apply = useRef<HTMLButtonElement>(null);
  const kbd = useRef(false);

  // what is drawn: the picked range, or start → the hovered day while picking
  const lo = a;
  const hi = phase === "picking" ? (hover != null && a != null && hover >= a ? hover : a) : b;

  const pick = (d: number) => {
    if (d > today) return;
    if (phase === "done" || a == null) {
      setA(d);
      setB(null);
      setPhase("picking");
    } else if (d < a) {
      setA(d);
    } else {
      setB(d);
      setPhase("done");
      setHover(null);
      // Enter now applies
      requestAnimationFrame(() => apply.current?.focus());
    }
    setFocus(d);
  };

  // keyboard focus follows `focus`, and the months follow it
  useEffect(() => {
    if (!kbd.current) return;
    kbd.current = false;
    grid.current?.querySelector<HTMLButtonElement>(`[data-day="${focus}"]`)?.focus();
  }, [focus, right]);
  const move = (to: number) => {
    const next = Math.min(today, to);
    const m = monthOf(next);
    if (m > right) setRight(Math.min(thisMonth, m));
    else if (m < addMonths(right, -1)) setRight(addMonths(m, 1));
    kbd.current = true;
    setFocus(next);
    if (phase === "picking") setHover(next);
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.nativeEvent.isComposing || !(e.target as HTMLElement).hasAttribute("data-day")) return;
    const k = e.key;
    if (k === "ArrowLeft") move(addDays(focus, -1));
    else if (k === "ArrowRight") move(addDays(focus, 1));
    else if (k === "ArrowUp") move(addDays(focus, -7));
    else if (k === "ArrowDown") move(addDays(focus, 7));
    else if (k === "PageUp") move(shiftMonth(focus, -1));
    else if (k === "PageDown") move(shiftMonth(focus, 1));
    else if (k === "Enter" || k === " ") pick(focus);
    else return;
    e.preventDefault();
  };

  const monthStep = (delta: -1 | 1) => {
    const next = Math.min(thisMonth, addMonths(right, delta));
    if (next === right) return;
    setRight(next);
    setHover(null);
    setFocus(Math.min(today, shiftMonth(focus, delta)));
    kbd.current = true;
  };
  const shortcut = (k: RangeShortcut) => {
    const [from, to] = shortcutDays(k, today, weekStart);
    onApply(from, to);
  };
  const activeShortcut = useMemo(() => {
    if (phase !== "done" || a == null || b == null) return null;
    return RANGE_SHORTCUTS.find((k) => {
      const [f, l] = shortcutDays(k, today, weekStart);
      return f === a && l === b;
    });
  }, [phase, a, b, today, weekStart]);

  const fmt = (ms: number) => reportDate(ms).toLocaleDateString(locale(), { month: weekStart ? "long" : "short", day: "numeric" });
  const summary =
    phase === "picking"
      ? t("rangePicker.pickEnd")
      : a != null && b != null
        ? `${a === b ? fmt(a) : `${fmt(a)} – ${fmt(b)}`} · ${t("rangePicker.days", { count: dayCount(a, b) })}`
        : t("rangePicker.pickStart");

  return (
    <div className="flex">
      <ul className="flex w-[108px] shrink-0 flex-col gap-0.5 border-r border-hairline-2 py-1 pr-2">
        {RANGE_SHORTCUTS.map((k) => (
          <li key={k}>
            <button
              type="button"
              onClick={() => shortcut(k)}
              className={cn("flex h-8 w-full items-center justify-between rounded-[10px] px-2.5 text-left text-[12.5px] hover:bg-[var(--surface-sunken)]", activeShortcut === k ? "text-ink" : "text-ink-2")}
            >
              {t(`rangePicker.shortcuts.${k}`)}
              {activeShortcut === k && <Check size={13} className="text-accent" />}
            </button>
          </li>
        ))}
      </ul>
      <div className="flex min-w-0 flex-col pl-3">
        <div ref={grid} role="group" aria-label={t("rangePicker.calendar")} onKeyDown={onKey} onPointerLeave={() => setHover(null)} className="flex gap-5">
          {[addMonths(right, -1), right].map((m, side) => (
            <Month
              key={m}
              month={m}
              weekStart={weekStart}
              today={today}
              lo={lo}
              hi={hi}
              preview={phase === "picking"}
              focus={focus}
              onPick={pick}
              onFocusDay={setFocus}
              onHover={phase === "picking" ? setHover : undefined}
              nav={
                side === 0 ? (
                  <NavButton dir="prev" label={t("rangePicker.prev")} onClick={() => monthStep(-1)} />
                ) : (
                  <NavButton dir="next" label={t("rangePicker.next")} disabled={right >= thisMonth} onClick={() => monthStep(1)} />
                )
              }
              navSide={side === 0 ? "start" : "end"}
            />
          ))}
        </div>
        <div className="mt-2 flex items-center gap-2 border-t border-hairline-2 pt-2.5">
          <span className="num min-w-0 flex-1 truncate text-[12px] text-ink-2" aria-live="polite">
            {summary}
          </span>
          <button type="button" onClick={onCancel} className="h-8 rounded-full px-3 text-[12.5px] text-ink-2 hover:bg-[var(--surface-sunken)] hover:text-ink">
            {t("rangePicker.cancel")}
          </button>
          <button
            ref={apply}
            type="button"
            disabled={phase !== "done" || a == null || b == null}
            onClick={() => a != null && b != null && onApply(a, b)}
            className="h-8 rounded-full bg-capsule px-4 text-[12.5px] font-medium text-on-ink shadow-pill disabled:opacity-40"
          >
            {t("rangePicker.apply")}
          </button>
        </div>
      </div>
    </div>
  );
});

function NavButton({ dir, label, disabled, onClick }: { dir: "prev" | "next"; label: string; disabled?: boolean; onClick: () => void }) {
  const Icon = dir === "prev" ? ChevronLeft : ChevronRight;
  return (
    <button type="button" onClick={onClick} disabled={disabled} aria-label={label} title={label} className="grid size-7 place-items-center rounded-full text-ink-3 hover:bg-[var(--surface-sunken)] hover:text-ink disabled:opacity-25 disabled:hover:bg-transparent">
      <Icon size={15} />
    </button>
  );
}

const CELL = 36;

/**
 * One month: its name between the outer arrow and nothing, the weekday initials, 6 weeks of days. The band is
 * drawn under the days, flush from cell to cell (so it runs on across weeks and, through the other month's days
 * kept as blank cells, across months); the start and end are solid rounded blocks; today has a dot.
 */
const Month = memo(function Month({
  month,
  weekStart,
  today,
  lo,
  hi,
  preview,
  focus,
  onPick,
  onFocusDay,
  onHover,
  nav,
  navSide,
}: {
  month: number;
  weekStart: 0 | 1;
  today: number;
  lo: number | null;
  hi: number | null;
  preview: boolean;
  focus: number;
  onPick: (d: number) => void;
  /** a day got DOM focus (Tab, a click): the keys move from it */
  onFocusDay: (d: number) => void;
  onHover?: (d: number) => void;
  nav: React.ReactNode;
  navSide: "start" | "end";
}) {
  const days = useMemo(() => gridOf(month, weekStart), [month, weekStart]);
  const m = reportDate(month).getMonth();
  const title = reportDate(month).toLocaleDateString(locale(), { year: "numeric", month: "long" });
  const weekdays = useMemo(() => days.slice(0, 7).map((d) => reportDate(d).toLocaleDateString(locale(), { weekday: "narrow" })), [days]);
  const lang = locale();
  const full = useMemo(() => reportFormatter(lang, { year: "numeric", month: "long", day: "numeric", weekday: "short" }).format, [lang]);
  return (
    <div style={{ width: CELL * 7 }}>
      <div className={cn("flex h-8 items-center", navSide === "end" && "flex-row-reverse")}>
        {nav}
        <span className="flex-1 text-center text-[12.5px] font-medium text-ink">{title}</span>
        <span className="size-7" />
      </div>
      <div className="mt-1 grid grid-cols-7 text-center text-[10.5px] text-ink-4">
        {weekdays.map((w, i) => (
          <span key={i} className="leading-6">
            {w}
          </span>
        ))}
      </div>
      <div className="grid grid-cols-7" role="group" aria-label={title}>
        {days.map((d) => {
          const own = reportDate(d).getMonth() === m;
          const has = lo != null && hi != null && d >= lo && d <= hi;
          const isLo = d === lo;
          const isHi = d === hi;
          const single = lo === hi;
          // the band: full in between, half from the start / to the end
          const band = has && !single ? (isLo ? "left-1/2 right-0" : isHi ? "left-0 right-1/2" : "inset-x-0") : null;
          if (!own)
            return (
              <span key={d} aria-hidden className="relative" style={{ height: CELL }}>
                {band && !isLo && !isHi && <span className={cn("ccp-band absolute inset-y-[3px]", band)} />}
              </span>
            );
          const future = d > today;
          const end = isLo || isHi;
          return (
            <span key={d} className="relative grid place-items-center" style={{ height: CELL }}>
              {band && <span className={cn("ccp-band absolute inset-y-[3px]", band)} />}
              <button
                type="button"
                data-day={d}
                tabIndex={d === focus ? 0 : -1}
                disabled={future}
                aria-label={full(d)}
                aria-pressed={end}
                aria-current={d === today ? "date" : undefined}
                onClick={() => onPick(d)}
                onFocus={() => d !== focus && onFocusDay(d)}
                onPointerEnter={onHover && !future ? () => onHover(d) : undefined}
                className={cn(
                  "num relative grid size-[30px] place-items-center rounded-[9px] text-[12.5px] outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]",
                  future ? "cursor-default text-ink-4 opacity-45" : "text-ink hover:bg-[var(--surface-sunken)]",
                  end && (preview && isHi && !isLo ? "ring-[1.5px] ring-[var(--ink-3)] ring-inset" : "bg-capsule !text-on-ink shadow-pill hover:!bg-capsule"),
                )}
              >
                {reportDate(d).getDate()}
                {d === today && <span className={cn("absolute bottom-[3px] left-1/2 size-[3px] -translate-x-1/2 rounded-full", end ? "bg-[var(--on-ink)]" : "bg-[var(--accent)]")} />}
              </button>
            </span>
          );
        })}
      </div>
    </div>
  );
});
