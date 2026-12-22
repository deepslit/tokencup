import { reportDate } from "../../lib/reportTime.ts";
import type { SubscriptionRoi } from "@tokencup/contract";
import { useRef } from "react";
import { useTranslation } from "react-i18next";
import { useElementSize } from "@/components/charts/useElementSize";
import { usd } from "@/lib/format";
import { sparkle, tuned } from "@/lib/tone";

/**
 * One rounded bar per billing cycle (API-equivalent usage), a short dashed
 * tick per cycle at the plan price, the multiple above each bar and — for the
 * running cycle — a hatched ghost up to the projection. Click to select.
 */
export function CycleBars({ cycles, selected, onSelect, tint: raw, height = 168 }: { cycles: SubscriptionRoi[]; selected: number; onSelect: (i: number) => void; tint: string; height?: number }) {
  const tint = tuned(raw);
  // Google family: the bars rise through the sparkle stops (lib/tone)
  const sp = sparkle(raw);
  const { i18n } = useTranslation();
  const ref = useRef<HTMLDivElement>(null);
  const { width } = useElementSize(ref);
  const padT = 22,
    padB = 22;
  const n = Math.max(cycles.length, 1);
  const slot = width / n;
  const bw = Math.min(30, slot * 0.58);
  const max = Math.max(1, ...cycles.map((c) => Math.max(c.apiEquivalentUsd, c.projectedApiEquivalentUsd ?? 0, c.priceUsd))) * 1.08;
  const y = (v: number) => padT + (1 - v / max) * (height - padT - padB);
  const base = height - padB;
  const month = (ms: number) => reportDate(ms).toLocaleDateString(i18n.language, { month: "short" });
  const hatch = `hatch-${raw.replace(/[^a-z0-9]/gi, "")}`;

  return (
    <div ref={ref} className="relative w-full" style={{ height }}>
      {width > 0 && (
        <svg width={width} height={height} className="overflow-visible">
          <defs>
            <pattern id={hatch} width="6" height="6" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
              <rect width="2.5" height="6" fill={tint} opacity="0.35" />
            </pattern>
            {sp && (
              <linearGradient id={`${hatch}-sp`} x1="0" y1="1" x2="0" y2="0">
                <stop offset="0" style={{ stopColor: sp[0] }} />
                <stop offset="0.5" style={{ stopColor: sp[1] }} />
                <stop offset="1" style={{ stopColor: sp[2] }} />
              </linearGradient>
            )}
          </defs>
          <line x1={0} x2={width} y1={base + 0.5} y2={base + 0.5} stroke="var(--hairline)" />
          {cycles.map((c, i) => {
            const cx = slot * i + slot / 2;
            const x = cx - bw / 2;
            const h = Math.max(2, base - y(c.apiEquivalentUsd));
            const sel = i === selected;
            const win = c.multiple >= 1;
            const proj = c.inProgress ? c.projectedApiEquivalentUsd : null;
            return (
              <g key={c.range.fromMs} onClick={() => onSelect(i)} className="cursor-pointer">
                <rect x={slot * i} y={0} width={slot} height={height} fill="transparent" />
                {proj != null && proj > c.apiEquivalentUsd && <rect x={x} y={y(proj)} width={bw} height={base - y(proj)} rx={Math.min(10, bw / 2)} fill={`url(#${hatch})`} />}
                {/* static geometry; one scaleY rise from the baseline (transform only) */}
                <rect
                  x={x}
                  y={base - h}
                  width={bw}
                  height={h}
                  rx={Math.min(8, bw / 2)}
                  fill={win ? (sp ? `url(#${hatch}-sp)` : tint) : "var(--ink-4)"}
                  opacity={sel ? 1 : 0.5}
                  className="pl-rise"
                  style={{ animationDelay: `${i * 30}ms` }}
                />
                <line x1={cx - slot * 0.4} x2={cx + slot * 0.4} y1={Math.round(y(c.priceUsd)) + 0.5} y2={Math.round(y(c.priceUsd)) + 0.5} stroke="var(--ink)" strokeOpacity={0.45} strokeDasharray="0.1 3.5" strokeWidth={1.5} strokeLinecap="round" />
                <text x={cx} y={Math.min(y(proj ?? c.apiEquivalentUsd), y(c.priceUsd)) - 7} textAnchor="middle" className="num" fontSize={10.5} fill={win ? "var(--ink)" : "var(--ink-3)"}>
                  {c.multiple.toFixed(1)}×
                </text>
                <text x={cx} y={height - 6} textAnchor="middle" fontSize={10.5} fill={sel ? "var(--ink)" : "var(--ink-4)"}>
                  {month(c.range.fromMs)}
                </text>
                <title>{`${month(c.range.fromMs)} · ${usd(c.apiEquivalentUsd, { decimals: 0 })} / ${usd(c.priceUsd, { decimals: 0 })}`}</title>
              </g>
            );
          })}
        </svg>
      )}
    </div>
  );
}
