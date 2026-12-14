// Technique adapted from remocn `rolling-number` / `number-wheel`
// (https://github.com/remocn, MIT). Each digit is one multiline text run.
// Changes only translate the strip, without layout or a JS animation loop.
import { memo } from "react";
import { useReducedMotion } from "@/hooks";
import { cn } from "@/lib/cn";

const DIGITS = "0\n1\n2\n3\n4\n5\n6\n7\n8\n9";

const Column = memo(function Column({ digit, instant }: { digit: number; instant: boolean }) {
  return (
    <span className="relative inline-block h-[1em] w-[0.6em] overflow-hidden align-baseline" style={{ lineHeight: 1 }}>
      <span
        className="absolute inset-x-0 top-0 text-center leading-none whitespace-pre"
        aria-hidden
        style={{
          transform: `translateY(-${digit * 10}%)`,
          transition: instant ? undefined : "transform 260ms cubic-bezier(0.2,0.8,0.2,1)",
        }}
      >
        {DIGITS}
      </span>
    </span>
  );
});

/**
 * A number whose digits roll on change. `format` produces the display string; digit columns are keyed from the
 * right, and re-mount when the length changes (no sideways slide, no layout shift).
 */
export function RollingNumber({
  value,
  format,
  className,
}: {
  value: number;
  format: (v: number) => string;
  className?: string;
}) {
  const reduced = useReducedMotion();
  const text = format(value);
  const chars = [...text];
  // currency / unit glyphs drop to ~0.55em in ink-3 and decimals to 0.7em, so the integer part carries the number
  const dot = text.indexOf(".");
  const tone = (ch: string, i: number) => {
    if (/[$¥€£]/.test(ch) && i === 0) return "pl-unit pl-unit-lead";
    if (/[$¥€£%×]/.test(ch)) return "pl-unit";
    if (/[KMB]/.test(ch)) return "pl-unit pl-unit-suffix";
    if (dot >= 0 && i >= dot) return /\d/.test(ch) ? "pl-dec pl-dec-d" : "pl-dec";
    return /\d/.test(ch) ? undefined : "pl-sep";
  };
  return (
    <span className={cn("pl-roll num inline-flex items-baseline whitespace-nowrap", className)} role="img" aria-label={text}>
      {chars.map((ch, i) => {
        // keyed from the right, and by length: when the length changes (a range switch, $189 → $1,234) the glyphs
        // mount fresh instead of sliding sideways, which would be a layout shift (CLS); same length = they roll
        const key = `${chars.length}-${chars.length - i}`;
        const cls = tone(ch, i);
        if (cls && /\d/.test(ch))
          return (
            <span key={`d${key}`} className={cls}>
              <Column digit={Number(ch)} instant={reduced} />
            </span>
          );
        return /\d/.test(ch) ? (
          <Column key={`d${key}`} digit={Number(ch)} instant={reduced} />
        ) : (
          <span key={`s${key}-${ch}`} className={cn("inline-block leading-none", cls)} aria-hidden>
            {ch}
          </span>
        );
      })}
    </span>
  );
}
