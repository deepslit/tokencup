import type { ReactNode } from "react";
import { tuned } from "@/lib/tone";

export interface BarRow {
  key: string;
  label: ReactNode;
  value: number;
  display: ReactNode;
  sub?: ReactNode;
  color: string;
  leading?: ReactNode;
}

/** Ranked list with soft rounded bars behind each row (mono-rounded bar style). */
export function BarList({ rows, max }: { rows: BarRow[]; max?: number }) {
  const m = max ?? Math.max(1e-9, ...rows.map((r) => r.value));
  return (
    <ul className="flex flex-col gap-1">
      {rows.map((r, i) => {
        const c = tuned(r.color);
        return (
          <li key={r.key} className="pl-row relative flex h-9 items-center gap-2.5 overflow-hidden rounded-[12px] px-3">
            {/* full-width fill slid into place: transform only, compositor-friendly; one entrance on mount */}
            <span
              className="pl-bar-fill pl-bar-in absolute inset-0 rounded-[6px]"
              style={{
                background: `linear-gradient(90deg, color-mix(in oklab, ${c} 8%, transparent), color-mix(in oklab, ${c} 20%, transparent))`,
                transform: `translateX(${Math.max(4, (r.value / m) * 100) - 100}%)`,
                animationDelay: `${i * 40}ms`,
              }}
            />
            {r.leading}
            <span className="relative min-w-0 flex-1 truncate text-[13px] text-ink">{r.label}</span>
            {r.sub && <span className="relative hidden text-[11px] text-ink-3 sm:inline">{r.sub}</span>}
            <span className="num relative w-16 text-right text-[13px] font-medium text-ink">{r.display}</span>
          </li>
        );
      })}
    </ul>
  );
}

/** Horizontal 100% stacked capsule (harness split). */
export function StackBar({ parts, height = 12 }: { parts: { key: string; value: number; color: string }[]; height?: number }) {
  const total = parts.reduce((s, p) => s + p.value, 0) || 1;
  return (
    <div className="sunken flex w-full overflow-hidden rounded-full p-[3px]" style={{ height: height + 6 }}>
      {/* static widths (no layout animation), one scaleX entrance for the whole capsule, 2px gaps */}
      <div className="pl-stack-in flex h-full w-full gap-[2px]">
        {parts.map((p) => (
          <div
            key={p.key}
            className="h-full rounded-full first:rounded-l-full"
            style={{ flexGrow: p.value / total, flexBasis: 0, background: tuned(p.color) }}
          />
        ))}
      </div>
    </div>
  );
}
