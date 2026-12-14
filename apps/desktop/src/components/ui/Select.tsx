import { Check, ChevronDown } from "lucide-react";
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { cn } from "@/lib/cn";

export interface SelectOption<T extends string> {
  value: T;
  label: string;
  /** a harness / vendor mark, a device icon… shown before the label in the list (and on the trigger) */
  icon?: ReactNode;
}

/**
 * The app's dropdown: a listbox in the same glass popover as the range calendar, in place of the system <select>
 * (white, square, system font). The current option is ticked, the pointer or ↑ ↓ moves the highlight, Enter or a
 * click picks, Esc / Tab / a press outside closes. The list is portalled to <body> at the trigger's place, so a card
 * that clips (overflow) never cuts it; it opens upward when there is no room below. Listeners only while open.
 *
 * `trigger`: "pill" (header filters), "field" (a small form field), or a custom node (e.g. a "+" button) drawn
 * inside the trigger button.
 */
export function Select<T extends string>({
  value,
  options,
  onChange,
  label,
  title,
  trigger = "pill",
  leading,
  shown,
  align = "start",
  className,
  listClassName,
}: {
  value: T | null;
  options: SelectOption<T>[];
  onChange: (v: T) => void;
  /** accessible name of the control */
  label: string;
  title?: string;
  trigger?: "pill" | "field" | ReactNode;
  /** pill: an icon before the text when the option has none */
  leading?: ReactNode;
  /** text on the trigger instead of the option's label */
  shown?: ReactNode;
  align?: "start" | "end";
  className?: string;
  listClassName?: string;
}) {
  const [open, setOpen] = useState(false);
  // Rows may re-order after a quota or device update. Never let Enter
  // select the account that happened to move into the previous position.
  const [highlight, setHighlight] = useState<T | null>(null);
  const active = open ? options.findIndex((o) => o.value === highlight) : -1;
  const lostHighlight = active < 0;
  const [pos, setPos] = useState<CSSProperties | null>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const id = useId();
  const cur = options.find((o) => o.value === value);
  const typeAhead = useRef({ text: "", time: 0 });

  const show = useCallback(
    (at?: number) => {
      if (!options.length) return;
      typeAhead.current.text = "";
      const i = options.findIndex((o) => o.value === value);
      setHighlight(options[at ?? Math.max(0, i)]?.value ?? null);
      setOpen(true);
    },
    [options, value],
  );
  const close = useCallback((refocus: boolean) => {
    setOpen(false);
    setPos(null);
    if (refocus) btn.current?.focus({ preventScroll: true });
  }, []);
  const pick = (i: number) => {
    const o = options[i];
    if (o) onChange(o.value);
    close(true);
  };

  // place the list at the trigger (once per open: the page doesn't scroll under an open list, see below)
  useLayoutEffect(() => {
    if (!open || !btn.current) return;
    if (lostHighlight) return close(true);
    const r = btn.current.getBoundingClientRect();
    const h = Math.min(320, options.length * 34 + 12);
    const lower = window.innerHeight - r.bottom - 14;
    const upper = r.top - 14;
    const below = lower >= h || lower >= upper;
    const min = Math.min(window.innerWidth - 16, Math.max(r.width, 168));
    const rightAligned = align === "end" ? r.right >= min + 8 : window.innerWidth - r.left < min + 8;
    setPos({
      position: "fixed",
      minWidth: min,
      width: "max-content",
      maxWidth: Math.min(420, rightAligned ? r.right - 8 : window.innerWidth - r.left - 8),
      maxHeight: Math.min(320, below ? lower : upper),
      ...(rightAligned ? { right: Math.max(8, window.innerWidth - r.right) } : { left: Math.max(8, r.left) }),
      ...(below ? { top: r.bottom + 6 } : { bottom: window.innerHeight - r.top + 6 }),
    });
  }, [open, align, options.length, lostHighlight, close]);

  useEffect(() => {
    if (!open) return;
    const down = (e: PointerEvent) => {
      const t = e.target as Node;
      if (!btn.current?.contains(t) && !list.current?.contains(t)) close(false);
    };
    // a scroll or resize would leave the fixed list behind: close instead of tracking it
    const away = (e: Event) => {
      if (!(e.target instanceof Node) || !list.current?.contains(e.target)) close(false);
    };
    document.addEventListener("pointerdown", down);
    window.addEventListener("scroll", away, true);
    window.addEventListener("resize", away);
    return () => {
      document.removeEventListener("pointerdown", down);
      window.removeEventListener("scroll", away, true);
      window.removeEventListener("resize", away);
    };
  }, [open, close]);

  // keys go to the list once it is placed
  const placed = open && pos != null;
  useEffect(() => {
    if (placed) list.current?.focus({ preventScroll: true });
  }, [placed]);
  // keep the highlighted option in view (long lists: billing day 1–28)
  useEffect(() => {
    if (placed) list.current?.querySelector<HTMLElement>(`[data-i="${active}"]`)?.scrollIntoView({ block: "nearest" });
  }, [placed, active]);

  const onTriggerKey = (e: KeyboardEvent) => {
    if (e.nativeEvent.isComposing) return;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      show();
    }
  };
  const onListKey = (e: KeyboardEvent) => {
    const n = options.length;
    if (!n || e.nativeEvent.isComposing) return;
    const setActive = (i: number) => setHighlight(options[i]?.value ?? null);
    if (e.key === "ArrowDown") setActive(Math.min(n - 1, active + 1));
    else if (e.key === "ArrowUp") setActive(Math.max(0, active - 1));
    else if (e.key === "Home") setActive(0);
    else if (e.key === "End") setActive(n - 1);
    else if (e.key === "Enter" || e.key === " ") pick(active);
    else if (e.key === "Escape") close(true);
    else if (e.key === "Tab") return close(true);
    else if (e.key.length === 1 && !e.ctrlKey && !e.metaKey && !e.altKey) {
      const time = performance.now();
      const text = (time - typeAhead.current.time < 600 ? typeAhead.current.text : "") + e.key.toLocaleLowerCase();
      typeAhead.current = { text, time };
      const i = options.findIndex((o) => o.label.toLocaleLowerCase().startsWith(text));
      if (i >= 0) setActive(i);
    } else return;
    e.preventDefault();
  };

  const custom = trigger !== "pill" && trigger !== "field";
  const icon = cur?.icon ?? leading;
  return (
    <>
      <button
        ref={btn}
        type="button"
        aria-haspopup="listbox"
        disabled={!options.length}
        aria-description={cur?.label}
        aria-expanded={open}
        aria-controls={open ? id : undefined}
        aria-label={label}
        title={title ?? (cur?.label ? label + " · " + cur.label : label)}
        onClick={() => (open ? close(false) : show())}
        onKeyDown={onTriggerKey}
        className={cn(
          trigger === "pill" && "glass-strong flex h-9 items-center gap-2 rounded-full pr-2.5 pl-3 text-[12.5px] text-ink-2 transition-colors hover:text-ink",
          trigger === "field" && "num flex h-7 items-center gap-1 rounded-full bg-surface-strong pr-1.5 pl-2.5 text-[12px] text-ink shadow-pill",
          className,
        )}
      >
        {custom ? (
          trigger
        ) : (
          <>
            {trigger === "pill" && icon && <span className="grid shrink-0 place-items-center">{icon}</span>}
            <span className="max-w-[12rem] truncate">{shown ?? cur?.label ?? ""}</span>
            <ChevronDown size={13} className={cn("shrink-0 text-ink-4 transition-transform", open && "rotate-180")} />
          </>
        )}
      </button>
      {open &&
        pos &&
        createPortal(
          <ul
            ref={list}
            id={id}
            role="listbox"
            tabIndex={-1}
            aria-label={label}
            aria-activedescendant={`${id}-${active}`}
            onKeyDown={onListKey}
            style={pos}
            className={cn("ccp-pop glass-strong z-[80] max-h-[320px] overflow-y-auto overscroll-contain rounded-[16px] !bg-[var(--widget-bg)] p-1.5 outline-none", listClassName)}
          >
            {options.map((o, i) => {
              const sel = o.value === value;
              return (
                <li
                  key={o.value}
                  id={`${id}-${i}`}
                  data-i={i}
                  role="option"
                  title={o.label}
                  aria-selected={sel}
                  onPointerMove={() => i !== active && setHighlight(o.value)}
                  onClick={() => pick(i)}
                  className={cn(
                    "flex h-8 cursor-pointer items-center gap-2.5 rounded-[10px] pr-2 pl-2.5 text-[12.5px] whitespace-nowrap select-none",
                    i === active && "bg-[var(--surface-sunken)]",
                    sel ? "text-ink" : "text-ink-2",
                  )}
                >
                  {o.icon && <span className="grid w-4 shrink-0 place-items-center">{o.icon}</span>}
                  <span className="num min-w-0 flex-1 truncate">{o.label}</span>
                  <Check size={13} className={cn("shrink-0 text-accent", !sel && "invisible")} />
                </li>
              );
            })}
          </ul>,
          btn.current?.closest("dialog[open]") ?? document.body,
        )}
    </>
  );
}

/** Billing day 1–28 (a month always has it). */
export const BILLING_DAYS: SelectOption<string>[] = Array.from({ length: 28 }, (_, i) => ({ value: String(i + 1), label: String(i + 1) }));
