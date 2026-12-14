import { area, curveMonotoneX, line } from "d3-shape";
import { useId, useMemo } from "react";

/** Tiny inline trend. Pass raw values; scales to the box. */
export function Sparkline({
  values,
  width = 96,
  height = 28,
  color = "var(--chart-line)",
  fill = true,
  min,
  max,
  strokeWidth = 1.4,
}: {
  values: number[];
  width?: number;
  height?: number;
  color?: string;
  fill?: boolean;
  min?: number;
  max?: number;
  strokeWidth?: number;
}) {
  const gid = useId();
  const { ln, ar, last } = useMemo(() => {
    const lo = min ?? Math.min(...values);
    const hi = max ?? Math.max(...values);
    const span = hi - lo || 1;
    const pts = values.map((v, i) => [(i / Math.max(1, values.length - 1)) * (width - 4) + 2, height - 3 - ((v - lo) / span) * (height - 6)] as [number, number]);
    return {
      ln: line().curve(curveMonotoneX)(pts) ?? "",
      ar: fill ? area().curve(curveMonotoneX).y0(height)(pts) : null,
      last: pts[pts.length - 1],
    };
  }, [values, width, height, min, max, fill]);
  if (values.length < 2) return <svg width={width} height={height} aria-hidden />;
  return (
    <svg width={width} height={height} className="overflow-visible" aria-hidden>
      {ar && (
        <>
          <defs>
            <linearGradient id={gid} x1="0" x2="0" y1="0" y2="1">
              <stop offset="0" stopColor={color} stopOpacity={0.22} />
              <stop offset="1" stopColor={color} stopOpacity={0} />
            </linearGradient>
          </defs>
          <path d={ar} fill={`url(#${gid})`} />
        </>
      )}
      <path d={ln} fill="none" stroke={color} strokeWidth={strokeWidth} strokeLinecap="round" strokeLinejoin="round" />
      {last && (
        <>
          <circle cx={last[0]} cy={last[1]} r={4.5} fill={color} opacity={0.16} />
          <circle cx={last[0]} cy={last[1]} r={2} fill={color} stroke="var(--surface-strong)" strokeWidth={1} />
        </>
      )}
    </svg>
  );
}

/** Tiny bars for a short series (fewer than 3 non-empty buckets): one path, a faint baseline, no line between points. */
export function SparkBars({ values, width = 96, height = 28, color = "var(--chart-line)" }: { values: number[]; width?: number; height?: number; color?: string }) {
  const d = useMemo(() => {
    const n = values.length;
    if (!n) return "";
    const max = Math.max(...values, 1e-9);
    const step = width / n;
    const bw = Math.max(2, Math.min(step * 0.6, 8));
    let p = "";
    for (let i = 0; i < n; i++) {
      if (!(values[i] > 0)) continue;
      const h = Math.max(2, (values[i] / max) * (height - 3));
      p += `M${(i * step + (step - bw) / 2).toFixed(1)},${height}v${(-h).toFixed(1)}h${bw.toFixed(1)}v${h.toFixed(1)}z`;
    }
    return p;
  }, [values, width, height]);
  return (
    <svg width={width} height={height} aria-hidden>
      <line x1={0} x2={width} y1={height - 0.5} y2={height - 0.5} stroke={color} strokeOpacity={0.25} />
      <path d={d} fill={color} />
    </svg>
  );
}
