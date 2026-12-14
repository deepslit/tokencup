import { createContext, useContext, useId, useRef, useState, type InputHTMLAttributes, type ReactNode, type Ref } from "react";
import { cn } from "@/lib/cn";

const FieldLabel = createContext<string | undefined>(undefined);
export const useFieldLabel = () => useContext(FieldLabel);

/** Pill switch with a sliding knob. */
export function Toggle({ checked, onChange, disabled, label }: { checked: boolean; onChange: (v: boolean) => void; disabled?: boolean; label?: string }) {
  const field = useFieldLabel();
  return (
    <button
      type="button"
      role="switch"
      aria-labelledby={label ? undefined : field}
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={cn(
        "pl-switch relative inline-flex h-[26px] w-[46px] shrink-0 items-center rounded-full p-[3px] transition-colors duration-200 disabled:opacity-40",
        checked ? "bg-capsule" : "sunken",
      )}
    >
      {/* the knob slides with transform (no layout animation) */}
      <span
        className={cn("pl-knob h-5 w-5 rounded-full shadow-pill", checked ? "bg-[var(--accent)]" : "bg-surface-strong")}
        style={{ transform: checked ? "translateX(20px)" : undefined }}
      />
    </button>
  );
}

export function TextField({ className, icon, suffix, ...rest }: InputHTMLAttributes<HTMLInputElement> & { ref?: Ref<HTMLInputElement>; icon?: ReactNode; suffix?: ReactNode }) {
  const field = useFieldLabel();
  return (
    <label className={cn("sunken flex h-9 items-center gap-1.5 rounded-full px-3.5 text-[13px] text-ink focus-within:ring-2 focus-within:ring-[var(--accent-soft)]", className)}>
      {icon && <span className="text-ink-3">{icon}</span>}
      <input aria-labelledby={rest["aria-label"] ? undefined : field} className="num min-w-0 flex-1 bg-transparent outline-none placeholder:text-ink-4" {...rest} />
      {suffix && <span className="text-[12px] text-ink-3">{suffix}</span>}
    </label>
  );
}

export function Slider({
  value,
  min,
  max,
  step = 1,
  onChange,
  format,
  disabled,
}: {
  value: number;
  min: number;
  max: number;
  step?: number;
  onChange: (v: number) => void;
  format?: (v: number) => string;
  disabled?: boolean;
}) {
  const field = useFieldLabel();
  const [draft, setDraft] = useState<number | null>(null);
  const dragging = useRef(false);
  const shown = draft ?? value;
  const p = ((shown - min) / (max - min)) * 100;
  const finish = (e: React.SyntheticEvent<HTMLInputElement>) => {
    if (!dragging.current) return;
    dragging.current = false;
    const next = Number(e.currentTarget.value);
    setDraft(null);
    if (next !== value) onChange(next);
  };
  return (
    <div className={cn("flex items-center gap-3", disabled && "opacity-45")}>
      <input
        type="range"
        aria-labelledby={field}
        aria-valuetext={format?.(shown)}
        disabled={disabled}
        min={min}
        max={max}
        step={step}
        value={shown}
        onPointerDown={(e) => {
          dragging.current = true;
          e.currentTarget.setPointerCapture(e.pointerId);
        }}
        onLostPointerCapture={finish}
        onPointerUp={finish}
        onBlur={finish}
        onChange={(e) => dragging.current ? setDraft(Number(e.target.value)) : onChange(Number(e.target.value))}
        className="ccp-range h-1.5 w-40 cursor-pointer appearance-none rounded-full disabled:cursor-not-allowed"
        style={{ background: `linear-gradient(90deg, var(--accent) ${p}%, var(--ring-track) ${p}%)` }}
      />
      {format && <span className="num w-12 text-right text-[12.5px] text-ink">{format(shown)}</span>}
    </div>
  );
}

/** A settings row: label + description on the left, control on the right. */
/**
 * A settings row: label (+ hint) left, control right. The label keeps at least 10rem — when the control
 * is wider than what is left, it wraps below instead of squeezing the label to one character per line.
 * `stacked`: label above, control full width (chip groups that need to wrap).
 */
export function Field({ label, desc, children, stacked = false }: { label: ReactNode; desc?: ReactNode; children: ReactNode; stacked?: boolean }) {
  const id = useId();
  return (
    <div
      className={cn(
        "flex border-b border-hairline-2 py-3.5 last:border-b-0",
        stacked ? "flex-col gap-2.5" : "flex-wrap items-center justify-between gap-x-6 gap-y-2.5",
      )}
    >
      <div className={stacked ? "min-w-0" : "min-w-[10rem] flex-1 basis-[10rem]"}>
        <div id={id} className="text-[13.5px] text-ink">{label}</div>
        {desc && <div className="mt-0.5 text-[12px] leading-relaxed text-ink-3">{desc}</div>}
      </div>
      <div className={stacked ? "min-w-0" : "max-w-full shrink-0"}>
        <FieldLabel.Provider value={id}>{children}</FieldLabel.Provider>
      </div>
    </div>
  );
}

export function Chip({ active, onClick, children, color, icon, disabled }: { active?: boolean; onClick?: () => void; children: ReactNode; color?: string; icon?: ReactNode; disabled?: boolean }) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      aria-disabled={disabled}
      aria-pressed={active}
      className={cn(
        "inline-flex h-8 items-center gap-1.5 rounded-full px-3 text-[12.5px] transition active:scale-[0.97] disabled:cursor-not-allowed disabled:opacity-60 disabled:active:scale-100",
        active ? "bg-capsule text-on-ink shadow-pill" : "glass-strong text-ink-2 hover:text-ink",
      )}
    >
      {icon && <span className={cn("-ml-1.5 flex", active && "ring-0")}>{icon}</span>}
      {color && <span className="size-2 rounded-full" style={{ background: color }} />}
      {children}
    </button>
  );
}
