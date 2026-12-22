import { reportDate } from "../../lib/reportTime.ts";
import { CalendarDays } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import type { TimeRange } from "@tokencup/contract";
import type { RangeState } from "@/hooks/useRange";
import { cn } from "@/lib/cn";
import { RANGE_KEYS, type RangeKey } from "@/lib/range";
import { RangeCalendar } from "./RangeCalendar";
import { Segmented } from "./Segmented";

/** "12/8", "12/2–12/8", "2025/12/1–1/8": the days a range covers, compact. */
function daysLabel(r: TimeRange): string {
  const a = reportDate(r.fromMs);
  const b = reportDate(r.toMs - 1);
  const year = reportDate().getFullYear();
  const md = (d: Date, y: boolean) => `${y ? `${d.getFullYear()}/` : ""}${d.getMonth() + 1}/${d.getDate()}`;
  const first = md(a, a.getFullYear() !== year);
  if (a.toDateString() === b.toDateString()) return first;
  return `${first}–${md(b, b.getFullYear() !== a.getFullYear())}`;
}

/**
 * The top bar's range control, its main element: the presets as one segmented control (今天 / 24 小时 / 7 天 /
 * 30 天), a small calendar button for any other days, and the days the range covers ("12/2–12/8"). That date
 * label is always there, quiet for a preset and in ink for custom days, so nothing in the bar appears, disappears
 * or changes width when the range changes (the shift the old inline date block caused). The calendar is a popover
 * over the page, out of the layout: opening and closing it moves nothing either.
 */
export function RangePicker({ state, custom = true }: { state: RangeState; custom?: boolean }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const root = useRef<HTMLDivElement>(null);
  const id = useId();
  const btn = useRef<HTMLButtonElement>(null);
  const pop = useRef<HTMLDivElement>(null);
  // right-aligned under the calendar button; in a window too narrow for that it would run off the left edge, so
  // it opens left-aligned instead (decided before the first paint, so it never visibly moves)
  const [alignLeft, setAlignLeft] = useState(false);
  useLayoutEffect(() => {
    if (!open) return setAlignLeft(false);
    const r = pop.current?.getBoundingClientRect();
    if (r && r.left < (root.current?.closest("main")?.getBoundingClientRect().left ?? 0) + 4) setAlignLeft(true);
    pop.current?.querySelector<HTMLButtonElement>('button[data-day][tabindex="0"]')?.focus({ preventScroll: true });
  }, [open]);
  const { range, key } = state;
  const isCustom = key === "custom";
  const label = daysLabel(range);

  // close on a press outside or Escape; listeners only while open
  useEffect(() => {
    if (!open) return;
    const down = (e: Event) => {
      if (!root.current?.contains(e.target as Node)) setOpen(false);
    };
    const esc = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      setOpen(false);
      btn.current?.focus();
    };
    document.addEventListener("pointerdown", down);
    document.addEventListener("focusin", down);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("pointerdown", down);
      document.removeEventListener("focusin", down);
      document.removeEventListener("keydown", esc);
    };
  }, [open]);

  return (
    <div ref={root} className="tc-range relative ml-auto flex items-center gap-1.5">
      <Segmented<RangeKey>
        label={t("rangePicker.title")}
        size="lg"
        value={isCustom ? null : key}
        onChange={state.setKey}
        options={RANGE_KEYS.map((k) => ({ value: k, label: t(`range.${k}`) }))}
      />
      {custom && (
        <>
          <button
            ref={btn}
            type="button"
            aria-haspopup="dialog"
            aria-expanded={open}
            aria-controls={open ? id : undefined}
            onClick={() => setOpen((o) => !o)}
            title={t("rangePicker.calendar")}
            aria-label={t("rangePicker.calendar")}
            className={cn(
              "grid size-8 shrink-0 place-items-center rounded-full transition-colors",
              isCustom ? "bg-capsule text-on-ink shadow-pill" : "sunken text-ink-2 hover:text-ink",
              open && !isCustom && "text-ink",
            )}
          >
            <CalendarDays size={14} />
          </button>
          <button
            type="button"
            tabIndex={-1}
            onClick={() => setOpen((o) => !o)}
            title={`${t("rangePicker.title")}: ${label}`}
            className={cn("num w-[76px] truncate text-left text-[12px] transition-colors", isCustom ? "font-medium text-ink" : "text-ink-2 hover:text-ink")}
          >
            {label}
          </button>
        </>
      )}
      {open && (
        <div
          ref={pop}
          id={id}
          role="dialog"
          aria-label={t("rangePicker.title")}
          className={cn("ccp-pop glass-strong absolute top-[calc(100%+10px)] z-50 rounded-[20px] !bg-[var(--widget-bg)] p-3", alignLeft ? "left-0" : "right-0")}
          style={alignLeft ? { transformOrigin: "top left" } : undefined}
        >
          <RangeCalendar
            range={range}
            onApply={(from, to) => {
              state.setCustom(from, to);
              setOpen(false);
              btn.current?.focus({ preventScroll: true });
            }}
            onCancel={() => { setOpen(false); btn.current?.focus({ preventScroll: true }); }}
          />
        </div>
      )}
    </div>
  );
}
