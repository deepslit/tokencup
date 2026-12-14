import { ArrowDownRight, ArrowUpRight, Minus } from "lucide-react";
import type { ButtonHTMLAttributes, ReactNode } from "react";
import { cn } from "@/lib/cn";
import { signedPct, tokens } from "@/lib/format";

/** Change chip. For costs, up is "bad" (coral), down is "good". */
export function Delta({ pct, invert = false, className }: { pct: number | null | undefined; invert?: boolean; className?: string }) {
  if (pct == null || !Number.isFinite(pct))
    return <span className={cn("text-[12px] text-ink-4", className)}>—</span>;
  const up = pct > 0.5;
  const down = pct < -0.5;
  const bad = invert ? down : up;
  const Icon = up ? ArrowUpRight : down ? ArrowDownRight : Minus;
  return (
    <span
      className={cn(
        "num inline-flex items-center gap-0.5 rounded-full px-2 py-0.5 text-[12px] font-medium",
        bad ? "bg-accent-soft text-accent-ink" : up || down ? "bg-[color-mix(in_oklab,var(--good)_14%,transparent)] text-good" : "sunken text-ink-3",
        className,
      )}
    >
      <Icon size={12} strokeWidth={2.4} />
      {Math.abs(pct) >= 100_000 ? <span title={signedPct(pct)}>{pct > 0 ? "+" : "−"}{tokens(Math.abs(pct))}%</span> : signedPct(pct)}
    </span>
  );
}

export function IconButton({ className, children, small = false, ...rest }: ButtonHTMLAttributes<HTMLButtonElement> & { children: ReactNode; small?: boolean }) {
  return (
    <button
      type="button"
      className={cn(
        "glass-strong inline-flex items-center justify-center rounded-full text-ink-2 transition hover:text-ink active:scale-95 disabled:opacity-50",
        small ? "size-8" : "size-9",
        className,
      )}
      {...rest}
    >
      {children}
    </button>
  );
}

export function Dot({ color, className }: { color: string; className?: string }) {
  return <span className={cn("glow-dot inline-block size-2 shrink-0 rounded-full", className)} style={{ background: color, color }} />;
}

export function Skeleton({ className }: { className?: string }) {
  return <div className={cn("skeleton", className)} />;
}

/** Pulsing "live" dot. The ping is CSS and pauses with the window. */
export function LiveDot({ active = true, color = "var(--good)" }: { active?: boolean; color?: string }) {
  return (
    <span className="relative inline-flex size-2">
      {active && <span className="live-ping absolute inset-0 rounded-full" style={{ background: color }} />}
      <span className="relative inline-flex size-2 rounded-full" style={{ background: active ? color : "var(--ink-4)" }} />
    </span>
  );
}

export function Stat({ label, value, sub, className }: { label: ReactNode; value: ReactNode; sub?: ReactNode; className?: string }) {
  return (
    <div className={cn("min-w-0", className)}>
      <div className="mb-1 text-[11.5px] font-medium text-ink-3">{label}</div>
      <div className="num text-[22px] font-light leading-none text-ink">{value}</div>
      {sub && <div className="mt-1.5 truncate text-[11.5px] text-ink-3">{sub}</div>}
    </div>
  );
}
