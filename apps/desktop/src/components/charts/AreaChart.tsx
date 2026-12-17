import { area, curveMonotoneX, line } from "d3-shape";
import { AnimatePresence, motion } from "motion/react";
import { useId, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent, type ReactNode } from "react";
import type { SeriesPoint } from "@tokencup/contract";
import { useElementSize } from "./useElementSize";
import { useTranslation } from "react-i18next";
import { chartMoment } from "@/lib/format";
import { useReducedMotion } from "@/hooks";

/**
 * Smooth area chart in the "mono rounded" style: one thin line, a soft fill
 * fading to nothing, dotted grid, a halo on the latest point and a glass
 * tooltip on hover. Buckets after `nowMs` are drawn as a dashed baseline.
 */
export function AreaChart<T extends { tsMs: number } = SeriesPoint>({
  data,
  label,
  describe,
  height: minHeight = 160,
  fill = false,
  value = (p) => (p as unknown as SeriesPoint).costUsd,
  formatX,
  formatY,
  tooltip,
  nowMs,
  max: top,
  dashedBefore,
}: {
  data: T[];
  label: string;
  describe?: (p: T) => string;
  height?: number;
  /** grow with the container; `height` is then the minimum */
  fill?: boolean;
  value?: (p: T) => number;
  formatX: (ms: number, i: number) => string | null;
  formatY: (v: number) => string;
  tooltip?: (p: T) => ReactNode;
  nowMs: number;
  /** a fixed top for the y scale (a percentage: 100); default: the data's own maximum */
  max?: number;
  /** points before this time are drawn dashed and lighter (quota share: 推算, extrapolated before the first reading) */
  dashedBefore?: number | null;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const { width, height: panelHeight } = useElementSize(ref);
  const height = fill ? Math.max(minHeight, Math.floor(panelHeight)) : minHeight;
  const { t } = useTranslation();
  const [selected, setSelected] = useState<{ i: number; ts: number } | null>(null);
  const gid = useId();
  const reduced = useReducedMotion();

  const geo = useMemo(() => {
    const live = data.filter((p) => p.tsMs <= nowMs);
    const peak = top ?? live.reduce((max, p) => Math.max(max, value(p)), 0);
    const max = Math.max(1e-9, peak) * 1.15;
    const padT = 12, h = height - padT - 24;
    const y = (v: number) => padT + h - (v / max) * h;
    // Only the baseline carries a label when all values are zero.
    const ticks = peak > 0 ? [peak / 3, peak * 2 / 3, peak] : [0];
    const grid = ticks.map((v) => ({ y: y(v), label: formatY(v) }))
      .filter((g, i, all) => g.label !== all[i + 1]?.label);
    const padL = Math.max(35, ...grid.map((g) => 8 + g.label.length * 6.8));
    const w = Math.max(0, width - padL - 12);
    const step = data.length > 1 ? w / (data.length - 1) : w;
    const x = (i: number) => padL + i * step;
    const pts = live.map((p, i) => [x(i), y(value(p))] as [number, number]);
    const ln = line().curve(curveMonotoneX)(pts) ?? "";
    const ar = area().curve(curveMonotoneX).y0(padT + h)(pts) ?? "";
    const firstSolid = dashedBefore == null ? 0 : live.findIndex((p) => p.tsMs >= dashedBefore);
    const split = firstSolid === 0 ? null : firstSolid < 0 ? width : x(firstSolid);

    // Account for adjacent labels at month boundaries and in long custom ranges.
    const labels: { label: string; x: number }[] = [];
    let right = -1;
    data.forEach((p, i) => {
      const label = formatX(p.tsMs, i);
      if (!label) return;
      const half = label.length * 3.5;
      const center = Math.min(x(i), width - half);
      if (center - half < right) return;
      labels.push({ label, x: center });
      right = center + half + 10;
    });
    return { x, y, padL, padT, h, w, pts, ln, ar, grid, labels, step, liveCount: live.length, split };
  }, [data, value, width, height, nowMs, top, dashedBefore, formatX, formatY]);

  const { padL, padT, h, w } = geo;
  const last = geo.pts.at(-1);
  const hover = selected && selected.i < geo.liveCount && data[selected.i]?.tsMs === selected.ts ? selected.i : null;
  const hp = hover != null ? data[hover] : null;
  const index = hover ?? geo.liveCount - 1;
  const focusable = !!tooltip && index >= 0 && width > 0;
  const point = data[index];
  const detail = focusable ? [chartMoment(point.tsMs), describe ? describe(point) : formatY(value(point))].join(" · ") : undefined;
  const select = (i: number) => {
    if (i < 0 || i >= geo.liveCount || !Number.isFinite(i)) return setSelected(null);
    if (hover !== i) setSelected({ i, ts: data[i].tsMs });
  };
  const onKey = (event: KeyboardEvent<HTMLDivElement>) => {
    const k = event.key;
    if (k === "ArrowLeft" || k === "ArrowDown") select(Math.max(0, index - 1));
    else if (k === "ArrowRight" || k === "ArrowUp") select(Math.min(geo.liveCount - 1, index + 1));
    else if (k === "Home") select(0);
    else if (k === "End") select(geo.liveCount - 1);
    else if (k === "Escape") setSelected(null);
    else return;
    event.preventDefault();
    event.stopPropagation();
  };
  const move = (event: PointerEvent<SVGSVGElement>) => {
    if (!focusable) return;
    const pos = event.clientX - event.currentTarget.getBoundingClientRect().left - padL;
    select(data.length === 1 ? 0 : Math.round(pos / geo.step));
  };

  return (
    <div ref={ref} className={`tc-area-chart relative w-full rounded-lg select-none${fill ? " tc-area-fill" : ""}`} style={fill ? { minHeight } : { height }}
      role={focusable ? "slider" : "img"} tabIndex={focusable ? 0 : undefined}
      aria-label={label} aria-valuemin={focusable ? 1 : undefined} aria-valuemax={focusable ? geo.liveCount : undefined}
      aria-valuenow={focusable ? index + 1 : undefined} aria-valuetext={detail}
      aria-description={focusable ? t("common.chartKeys") : undefined}
      onFocus={(e) => { if (focusable && e.currentTarget.matches(":focus-visible")) select(index); }}
      onBlur={() => setSelected(null)} onKeyDown={focusable ? onKey : undefined}>
      {width > 0 && (
        <svg width={width} height={height} className={fill ? "absolute inset-0 overflow-visible" : "overflow-visible"} aria-hidden
          onPointerMove={move} onPointerDown={move}
          onPointerLeave={(e) => { if (e.pointerType !== "touch") setSelected(null); }}
        >
          <defs>
            <linearGradient id={`${gid}-fill`} x1="0" x2="0" y1="0" y2="1">
              <stop offset="0" stopColor="var(--chart-fill-top)" />
              <stop offset="1" stopColor="var(--chart-fill-bottom)" />
            </linearGradient>
            {geo.split != null && (
              <>
                <clipPath id={`${gid}-before`}>
                  <rect x={0} y={0} width={geo.split} height={height} />
                </clipPath>
                <clipPath id={`${gid}-after`}>
                  <rect x={geo.split} y={0} width={Math.max(0, width - geo.split)} height={height} />
                </clipPath>
              </>
            )}
          </defs>
          {geo.grid.map((g, i) => (
            <g key={i}>
              {/* solid hairline on the pixel grid; labels in a left gutter, centred on their line, where the eye starts */}
              <line x1={padL} x2={padL + w} y1={Math.round(g.y) + 0.5} y2={Math.round(g.y) + 0.5} stroke="var(--chart-grid)" shapeRendering="crispEdges" />
              <text x={padL - 8} y={g.y + 3.5} textAnchor="end" className="fill-ink-4 text-[11px] num">
                {g.label}
              </text>
            </g>
          ))}
          {/* future: dashed baseline */}
          {geo.liveCount < data.length && (
            <line
              x1={geo.x(Math.max(0, geo.liveCount - 1))}
              x2={padL + w}
              y1={padT + h}
              y2={padT + h}
              stroke="var(--ink-4)"
              strokeOpacity={0.5}
              strokeDasharray="1 5"
              strokeLinecap="round"
            />
          )}
          <motion.path
            d={geo.ar}
            fill={`url(#${gid}-fill)`}
            clipPath={geo.split != null ? `url(#${gid}-after)` : undefined}
            initial={reduced ? false : { opacity: 0 }}
            animate={{ opacity: 1 }}
            transition={{ duration: 0.8 }}
          />
          {geo.split != null && (
            <g clipPath={`url(#${gid}-before)`}>
              <path d={geo.ar} fill={`url(#${gid}-fill)`} opacity={0.4} />
              <path d={geo.ln} fill="none" stroke="var(--chart-line)" strokeOpacity={0.6} strokeWidth={1.5} strokeDasharray="3 4" strokeLinecap="round" />
            </g>
          )}
          {/* a static wide underlay instead of a per-frame drop-shadow filter */}
          <g clipPath={geo.split != null ? `url(#${gid}-after)` : undefined}>
          <path d={geo.ln} fill="none" stroke="var(--chart-line)" strokeWidth={6} strokeOpacity={0.1} strokeLinecap="round" strokeLinejoin="round" />
          <motion.path
            className="tc-line"
            d={geo.ln}
            fill="none"
            stroke="var(--chart-line)"
            strokeWidth={1.75}
            strokeLinecap="round"
            strokeLinejoin="round"
            initial={reduced ? false : { pathLength: 0 }}
            animate={{ pathLength: 1 }}
            transition={{ duration: 1.1, ease: [0.16, 1, 0.3, 1] }}
          />
          </g>
          {last && (
            <g>
              <circle cx={last[0]} cy={last[1]} r={8} fill="var(--chart-line)" opacity={0.12} />
              <circle cx={last[0]} cy={last[1]} r={3} fill="var(--chart-line)" stroke="var(--surface-strong)" strokeWidth={2} />
            </g>
          )}
          {geo.labels.map((g, i) => (
            <text key={i} x={g.x} y={height - 4} textAnchor="middle" className="fill-ink-4 text-[11px] num">
              {g.label}
            </text>
          ))}
          {hp && hover != null && (
            <g>
              <line x1={geo.x(hover)} x2={geo.x(hover)} y1={padT} y2={padT + h} stroke="var(--ink-3)" strokeOpacity={0.4} />
              <circle cx={geo.x(hover)} cy={geo.y(value(hp))} r={4} fill="var(--surface-strong)" stroke="var(--chart-line)" strokeWidth={1.5} />
            </g>
          )}
        </svg>
      )}
      <AnimatePresence>
        {hp && hover != null && tooltip && (
          <motion.div
            key="tip"
            initial={reduced ? false : { opacity: 0, y: 4 }}
            animate={{ opacity: 1, y: 0 }}
            exit={{ opacity: 0 }}
            transition={{ duration: reduced ? 0 : 0.12 }}
            role="tooltip"
            className="glass-strong pointer-events-none absolute top-0 z-10 overflow-hidden rounded-2xl px-3 py-2 text-[12px] shadow-float"
            style={{
              left: geo.x(hover),
              translate: `${(-100 * geo.x(hover)) / width}%`,
              maxWidth: "100%",
            }}
          >
            {tooltip(hp)}
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}
