import { memo, useMemo, useRef } from "react";
import { BucketTipLayer, useBucketTip, type TipContent } from "./bucketTip";
import { useElementSize } from "./useElementSize";

/**
 * Bucketed bar charts for the redesigned dashboard. Cheap by construction: each series is ONE <path> made of rect
 * sub-paths (memoised on its values and the width), the tooltip is one element moved by direct DOM writes, and the
 * only animation is a one-shot rise on mount (`pl-rise`, off on a kept page shown again and under reduced motion).
 */

/** Rounded-top rect as a sub-path (r clamps to the bar). */
function bar(x: number, y: number, w: number, h: number, r: number): string {
  if (h <= 0 || w <= 0) return "";
  const k = Math.min(r, w / 2, h);
  return `M${x},${y + h}V${y + k}Q${x},${y} ${x + k},${y}H${x + w - k}Q${x + w},${y} ${x + w},${y + k}V${y + h}Z`;
}

export interface StackSeries {
  key: string;
  label: string;
  color: string;
  values: number[];
}

interface Common {
  /** bucket count = values length */
  height: number;
  /** index of the bucket holding "now"; later buckets draw as a muted stub. null = all past */
  nowIdx: number | null;
  /** label under bucket i (null = none) */
  xLabel: (i: number) => string | null;
  tip?: (i: number) => TipContent | null;
  className?: string;
}

/** Nice upper bound for an axis: 1 / 2 / 2.5 / 5 × 10^n. */
export function niceMax(v: number): number {
  if (!(v > 0)) return 1;
  const p = 10 ** Math.floor(Math.log10(v));
  for (const m of [1, 2, 2.5, 5, 10]) if (v <= m * p) return m * p;
  return 10 * p;
}

/**
 * Stacked bars with an optional y axis and a previous-period ghost (dashed outline per bucket).
 * One series = plain bars.
 */
export const StackedBars = memo(function StackedBars({
  series,
  ghost,
  height,
  nowIdx,
  xLabel,
  yLabel,
  tip,
  nowColor,
  marks,
  className,
}: Common & {
  series: StackSeries[];
  ghost?: number[] | null;
  /** y axis tick label; omitted = no axis */
  yLabel?: (v: number) => string;
  /** fill of the "now" bucket (single series only) */
  nowColor?: string;
  /** labels above a bucket's bar ("现在", "最高 $3.10") */
  marks?: { i: number; label: string; strong?: boolean }[];
}) {
  const ref = useRef<HTMLDivElement>(null);
  const { width } = useElementSize(ref);
  const n = series[0]?.values.length ?? 0;
  const padL = yLabel ? 40 : 0;
  const padB = 18;
  const plotH = height - padB;
  // room above the tallest bar for its mark
  const head = marks?.length ? 14 : 0;
  const w = Math.max(0, width - padL);
  const geo = useMemo(() => {
    const totals = Array.from({ length: n }, (_, i) => series.reduce((s, x) => s + (x.values[i] ?? 0), 0));
    const max = niceMax(Math.max(...totals, ...(ghost ?? []), 0) * 1.05);
    const step = n ? w / n : 0;
    const bw = Math.max(1.5, step * 0.62);
    const off = (step - bw) / 2;
    const y = (v: number) => (v / max) * (plotH - 4 - head);
    const paths = series.map((s, k) => {
      let d = "";
      for (let i = 0; i < n; i++) {
        if (nowIdx != null && i > nowIdx) continue;
        const below = series.slice(0, k).reduce((acc, x) => acc + (x.values[i] ?? 0), 0);
        const h = y(s.values[i] ?? 0);
        const top = plotH - y(below) - h;
        // 1 px seam between stacked segments
        const seam = k > 0 && below > 0 ? 1 : 0;
        d += bar(padL + i * step + off, top, bw, h - seam, k === series.length - 1 || series.length === 1 ? Math.min(4, bw / 3) : 1.5);
      }
      return d;
    });
    let nowPath = "";
    if (series.length === 1 && nowIdx != null && nowColor) {
      const h = y(series[0].values[nowIdx] ?? 0);
      nowPath = bar(padL + nowIdx * step + off, plotH - h, bw, h, Math.min(4, bw / 3));
    }
    let future = "";
    if (nowIdx != null) for (let i = nowIdx + 1; i < n; i++) future += bar(padL + i * step + off, plotH - 3, bw, 3, 1.5);
    let ghostPath = "";
    if (ghost) for (let i = 0; i < n; i++) if (ghost[i] > 0) ghostPath += `M${padL + i * step + off + 0.5},${plotH}V${plotH - y(ghost[i])}H${padL + i * step + off + bw - 0.5}V${plotH}`;
    const ticks = yLabel ? [0, 0.5, 1].map((f) => ({ y: plotH - f * (plotH - 4 - head), v: max * f })) : [];
    const top = (i: number) => plotH - y(totals[i] ?? 0);
    return { paths, nowPath, future, ghostPath, ticks, step, top };
  }, [series, ghost, n, w, plotH, padL, nowIdx, nowColor, yLabel, head]);
  const { tip: tipRef, band } = useBucketTip(ref, { n, left: padL, width: w, top: 0, height: plotH }, tip ?? (() => null));
  return (
    <div ref={ref} className={`relative select-none ${className ?? ""}`} style={{ height }}>
      {width > 0 && (
        <svg width={width} height={height} className="absolute inset-0 overflow-visible" aria-hidden>
          {geo.ticks.map((t) => (
            <g key={t.v}>
              <line x1={padL} x2={width} y1={t.y} y2={t.y} stroke="var(--chart-grid)" />
              <text x={padL - 8} y={t.y + 3.5} textAnchor="end" className="num" fontSize={10} fill="var(--ink-3)">
                {yLabel!(t.v)}
              </text>
            </g>
          ))}
          {geo.future && <path d={geo.future} fill="color-mix(in oklab, var(--ink) 9%, transparent)" />}
          <g className="pl-rise">
            {geo.paths.map((d, k) => (
              <path key={series[k].key} d={d} fill={series[k].color} />
            ))}
            {geo.nowPath && <path d={geo.nowPath} fill={nowColor} />}
          </g>
          {geo.ghostPath && <path d={geo.ghostPath} fill="none" stroke="var(--ink-3)" strokeOpacity={0.6} strokeDasharray="2 3" />}
          {marks?.map((m) => (
            <text key={m.i + m.label} x={padL + m.i * geo.step + geo.step / 2} y={Math.max(10, geo.top(m.i) - 6)} textAnchor="middle" fontSize={10.5} fill={m.strong ? "var(--ink)" : "var(--ink-2)"} className="num">
              {m.label}
            </text>
          ))}
          {Array.from({ length: n }, (_, i) => {
            const l = xLabel(i);
            return l == null ? null : (
              <text key={i} x={padL + i * geo.step + geo.step / 2} y={height - 4} textAnchor="middle" fontSize={10} fill={i === nowIdx ? "var(--ink)" : "var(--ink-3)"} className="num">
                {l}
              </text>
            );
          })}
        </svg>
      )}
      {tip && <BucketTipLayer tip={tipRef} band={band} top={0} height={plotH} />}
    </div>
  );
});

/** Thin bars for a KPI cell: one muted path, the now bar in `nowColor`. No axis, no tooltip. */
export const MiniBars = memo(function MiniBars({ values, nowIdx, height = 18, color = "var(--ink-4)", nowColor = "var(--accent)" }: { values: number[]; nowIdx: number | null; height?: number; color?: string; nowColor?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const { width } = useElementSize(ref);
  const d = useMemo(() => {
    const n = values.length;
    if (!n || !width) return { past: "", now: "" };
    const max = Math.max(...values, 1e-9);
    const step = width / n;
    const bw = Math.max(1.5, step * 0.34);
    let past = "";
    let now = "";
    for (let i = 0; i < n; i++) {
      const future = nowIdx != null && i > nowIdx;
      const h = future ? 1.5 : Math.max(1.5, (values[i] / max) * height);
      const p = bar(i * step + (step - bw) / 2, height - h, bw, h, bw / 2);
      if (i === nowIdx) now = p;
      else past += p;
    }
    return { past, now };
  }, [values, nowIdx, width, height]);
  return (
    <div ref={ref} style={{ height }}>
      {width > 0 && (
        <svg width={width} height={height} aria-hidden className="block">
          <path d={d.past} fill={color} />
          <path d={d.now} fill={nowColor} />
        </svg>
      )}
    </div>
  );
});
