import type { KeyboardEvent, ReactNode } from "react";
import { cn } from "@/lib/cn";
import { useFieldLabel } from "./form";

interface Option<T extends string> {
  value: T;
  label: ReactNode;
}

/** A single tab stop per group. No shared-layout animation or layout reads during mount. */
export function Segmented<T extends string>({
  options,
  value,
  onChange,
  size = "md",
  className,
  label,
}: {
  options: Option<T>[];
  value: T | null;
  onChange: (v: T) => void;
  size?: "sm" | "md" | "lg";
  className?: string;
  label?: string;
}) {
  const field = useFieldLabel();
  const tab = Math.max(0, options.findIndex((o) => o.value === value));
  const onKey = (e: KeyboardEvent<HTMLButtonElement>, index: number) => {
    if (e.nativeEvent.isComposing || e.metaKey || e.ctrlKey || e.altKey) return;
    const n = options.length;
    let next = index;
    if (e.key === "ArrowRight" || e.key === "ArrowDown") next = (index + 1) % n;
    else if (e.key === "ArrowLeft" || e.key === "ArrowUp") next = (index - 1 + n) % n;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = n - 1;
    else return;
    e.preventDefault();
    e.stopPropagation();
    e.currentTarget.parentElement?.querySelectorAll<HTMLButtonElement>('[role="tab"]')[next]?.focus({ preventScroll: true });
    if (options[next].value !== value) onChange(options[next].value);
  };
  return (
    <div
      role="tablist"
      aria-labelledby={label ? undefined : field}
      aria-label={label ?? (field ? undefined : options.map((o) => typeof o.label === "string" ? o.label : o.value).join(" / "))}
      className={cn("sunken relative inline-flex items-center gap-0.5 rounded-full p-[3px]", className)}
    >
      {options.map((o, i) => (
        <button
          key={o.value}
          role="tab"
          type="button"
          tabIndex={i === tab ? 0 : -1}
          aria-selected={o.value === value}
          onClick={() => onChange(o.value)}
          onKeyDown={(e) => onKey(e, i)}
          className={cn(
            "rounded-full font-medium leading-none whitespace-nowrap transition-colors duration-150",
            size === "sm" ? "min-h-7 px-2.5 text-[12px]" : size === "lg" ? "min-h-[30px] px-3.5 text-[13px]" : "min-h-[30px] px-3 text-[12.5px]",
            o.value === value ? "bg-capsule text-on-ink shadow-pill" : "text-ink-2 hover:text-ink",
          )}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}
