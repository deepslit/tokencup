import { useId, type CSSProperties, type ReactNode } from "react";
import { fillOf, isLowSlot, lighter, svgId, tint, type LabSlot } from "./data";

/**
 * Candidate replacements for the widget's double ring (QuotaRings). All show what is LEFT, like today.
 * Every one is static SVG / DOM: nothing runs while the value doesn't change. A change eases once via a
 * CSS transition on `transform` / `opacity` (compositor) or `stroke-dashoffset` (one 400 ms repaint).
 * Glow is a wider low-alpha stroke or a box-shadow on the marker — never an animated `filter`.
 */

const EASE = "400ms cubic-bezier(0.2, 0.8, 0.2, 1)";

/* ───────────── A. segmented tick ring (ref: "Espresso" ticks, Apple Watch activity ticks) ───────────── */

/**
 * 42 px chip: 24 radial ticks on a 300° sweep (gap at the bottom) = the 5h slot; ticks that the burn
 * forecast will use up before the reset are dimmed ("ghost" ticks). A hairline arc inside = weekly.
 * Reads as one gauge with a footnote, not two competing rings.
 */
export function TickRing({ five, week, color, size = 42, children }: { five: LabSlot; week: LabSlot; color: string; size?: number; children?: ReactNode }) {
  const N = 24;
  const SWEEP = 300;
  const start = 90 + (360 - SWEEP) / 2;
  const c = size / 2;
  const r1 = c - 1;
  const r2 = r1 - size * 0.11;
  const lit = Math.round((five.left / 100) * N);
  const solid = Math.round((Math.max(0, five.forecastLeft) / 100) * N);
  const fill = fillOf(five, color);
  const wr = r2 - 3.2;
  const wlen = 2 * Math.PI * wr;
  const warc = (wlen * SWEEP) / 360;
  return (
    <span className="relative grid shrink-0 place-items-center" style={{ width: size, height: size }}>
      <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} className="absolute inset-0 overflow-visible" aria-hidden>
        {Array.from({ length: N }, (_, i) => {
          const a = ((start + ((i + 0.5) * SWEEP) / N) * Math.PI) / 180;
          const on = i < lit;
          return (
            <line
              key={i}
              x1={c + r2 * Math.cos(a)}
              y1={c + r2 * Math.sin(a)}
              x2={c + r1 * Math.cos(a)}
              y2={c + r1 * Math.sin(a)}
              stroke={on ? fill : tint(color, 22)}
              strokeOpacity={on && i >= solid ? 0.42 : 1}
              strokeWidth={1.7}
              strokeLinecap="round"
            />
          );
        })}
        <g transform={`rotate(${start} ${c} ${c})`}>
          <circle cx={c} cy={c} r={wr} fill="none" stroke={tint(color, 16)} strokeWidth={1.4} strokeDasharray={`${warc} ${wlen}`} strokeLinecap="round" />
          <circle
            cx={c}
            cy={c}
            r={wr}
            fill="none"
            stroke={fillOf(week, color)}
            strokeOpacity={0.8}
            strokeWidth={1.4}
            strokeLinecap="round"
            strokeDasharray={`${(warc * week.left) / 100} ${wlen}`}
            style={{ transition: `stroke-dasharray ${EASE}` }}
          />
        </g>
      </svg>
      <span className="relative">{children}</span>
    </span>
  );
}

/** Standard-row version: a row of ticks (fill = left, ghost = forecast), like the Espresso timer strip. */
export function TickRow({ slot, color, n = 16, width = 56, height = 9 }: { slot: LabSlot; color: string; n?: number; width?: number; height?: number }) {
  const lit = Math.round((slot.left / 100) * n);
  const solid = Math.round((Math.max(0, slot.forecastLeft) / 100) * n);
  const fill = fillOf(slot, color);
  const step = width / n;
  return (
    <svg width={width} height={height} viewBox={`0 0 ${width} ${height}`} className="block shrink-0" aria-hidden>
      {Array.from({ length: n }, (_, i) => {
        const on = i < lit;
        // ticks brighten towards the "now" end, like the reference's orange → amber run
        const op = on ? (i >= solid ? 0.42 : 0.55 + (0.45 * (i + 1)) / Math.max(1, solid)) : 1;
        return <rect key={i} x={i * step + step * 0.2} y={0} width={step * 0.6} height={height} rx={step * 0.3} fill={on ? fill : tint(color, 20)} fillOpacity={Math.min(1, op)} />;
      })}
    </svg>
  );
}

/* ───────────── B. glowing pill bar with marker (ref: "SFO → YEG", "Harajuku → Shibuya") ───────────── */

/**
 * Track = vendor colour at 18 %; fill = gradient lighter → vendor colour; a round marker with a soft halo
 * sits at the fill's head. A thin tick on the track marks where the forecast says the reset will land.
 * Fill and marker move with `transform: translateX` only (the track clips the fill).
 */
export function PillBar({ slot, color, width = 56, height = 5, marker = true, forecast = true }: { slot: LabSlot; color: string; width?: number; height?: number; marker?: boolean; forecast?: boolean }) {
  const fill = fillOf(slot, color);
  const low = isLowSlot(slot);
  const shift = `translateX(${slot.left - 100}%)`;
  const dot = Math.max(height + 3, 7);
  return (
    <span className="relative block shrink-0" style={{ width, height: Math.max(height, dot) }}>
      <span className="absolute inset-x-0 top-1/2 block -translate-y-1/2 overflow-hidden rounded-full" style={{ height, background: tint(color, 18) }}>
        <span
          className="absolute inset-0 block rounded-full"
          style={{ background: low ? fill : `linear-gradient(90deg, ${lighter(color, 45)}, ${color})`, transform: shift, transition: `transform ${EASE}` }}
        />
      </span>
      {forecast && slot.forecastLeft > 0 && slot.forecastLeft < slot.left && (
        <span className="absolute top-1/2 block w-px -translate-y-1/2 rounded-full" style={{ left: `${slot.forecastLeft}%`, height: height + 2, background: tint(color, 70) }} />
      )}
      {marker && (
        <span className="pointer-events-none absolute inset-0 block" style={{ transform: shift, transition: `transform ${EASE}` }}>
          <span
            className="absolute top-1/2 right-0 block -translate-y-1/2 translate-x-1/2 rounded-full"
            style={{ width: dot, height: dot, background: "#fff", boxShadow: `0 0 0 1.5px ${fill}, 0 0 8px 1px ${tint(low ? "#ff5d62" : color, 70)}` }}
          />
        </span>
      )}
    </span>
  );
}

/* ───────────── C. arc gauge (ref: "ISS Flyover" glowing arc) ───────────── */

/**
 * 240° arc open at the bottom. Fill = 5h left as a gradient stroke with a wide low-alpha "glow" stroke under
 * it and a white end marker; a hairline inner arc = weekly. At 42 px the mark sits in the middle; at 16 px
 * (Standard rows) it is a single-slot dial without the inner arc.
 */
export function ArcGauge({ slot, week, color, size = 42, stroke = 3.4, children }: { slot: LabSlot; week?: LabSlot; color: string; size?: number; stroke?: number; children?: ReactNode }) {
  const id = svgId(useId());
  const SWEEP = 240;
  const start = 90 + (360 - SWEEP) / 2;
  const c = size / 2;
  const r = c - stroke / 2 - (size >= 30 ? 2 : 0.5);
  const len = 2 * Math.PI * r;
  const arc = (len * SWEEP) / 360;
  const left = slot.left / 100;
  const fill = fillOf(slot, color);
  const a = ((start + SWEEP * left) * Math.PI) / 180;
  const wr = r - stroke / 2 - 3;
  const wlen = 2 * Math.PI * wr;
  const warc = (wlen * SWEEP) / 360;
  const dash: CSSProperties = { transition: `stroke-dasharray ${EASE}` };
  return (
    <span className="relative grid shrink-0 place-items-center" style={{ width: size, height: size }}>
      <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} className="absolute inset-0 overflow-visible" aria-hidden>
        <defs>
          <linearGradient id={id} x1="0" y1="0" x2={size} y2="0" gradientUnits="userSpaceOnUse">
            <stop offset="0" stopColor={isLowSlot(slot) ? fill : lighter(color, 50)} />
            <stop offset="1" stopColor={fill} />
          </linearGradient>
        </defs>
        <g transform={`rotate(${start} ${c} ${c})`} fill="none" strokeLinecap="round">
          <circle cx={c} cy={c} r={r} stroke={tint(color, 18)} strokeWidth={stroke} strokeDasharray={`${arc} ${len}`} />
          {size >= 30 && <circle cx={c} cy={c} r={r} stroke={tint(fill, 22)} strokeWidth={stroke + 4} strokeDasharray={`${arc * left} ${len}`} style={dash} />}
          <circle cx={c} cy={c} r={r} stroke={`url(#${id})`} strokeWidth={stroke} strokeDasharray={`${arc * left} ${len}`} style={dash} />
          {week && size >= 30 && (
            <>
              <circle cx={c} cy={c} r={wr} stroke={tint(color, 14)} strokeWidth={1.3} strokeDasharray={`${warc} ${wlen}`} />
              <circle cx={c} cy={c} r={wr} stroke={fillOf(week, color)} strokeOpacity={0.75} strokeWidth={1.3} strokeDasharray={`${(warc * week.left) / 100} ${wlen}`} style={dash} />
            </>
          )}
        </g>
        {size >= 30 && left > 0 && <circle cx={c + r * Math.cos(a)} cy={c + r * Math.sin(a)} r={stroke * 0.62} fill="#fff" stroke={fill} strokeWidth={1} />}
      </svg>
      <span className="relative" style={{ marginTop: size >= 30 ? -2 : 0 }}>
        {children}
      </span>
    </span>
  );
}

/* ───────────── D. dense bar strip (ref: "7.2 mmol/L" glucose bars, run-pace bars) ───────────── */

/**
 * The 5h window as 30 ten-minute buckets: past buckets are bars (height = how much was burnt), future
 * buckets are dots on the baseline; a dashed line = the sustainable pace (what is left ÷ buckets to go).
 * Shows WHY a quota is draining, not just how much is left. Needs per-bucket usage (not in the contract).
 */
export function BarStrip({ slot, color, width = 64, height = 18, buckets = 30 }: { slot: LabSlot; color: string; width?: number; height?: number; buckets?: number }) {
  const id = svgId(useId());
  const step = width / buckets;
  const bw = Math.max(1, step * 0.62);
  const past = slot.burn.slice(-buckets);
  const togo = buckets - past.length;
  const avg = past.reduce((s, v) => s + v, 0) / Math.max(1, past.length);
  // sustainable pace relative to the average bucket: left% spread over the buckets to go
  const used = 100 - slot.left;
  const pace = togo > 0 && used > 0 ? Math.min(1, (avg * (slot.left / used) * past.length) / togo) : null;
  const low = isLowSlot(slot);
  return (
    <svg width={width} height={height} viewBox={`0 0 ${width} ${height}`} className="block shrink-0 overflow-visible" aria-hidden>
      <defs>
        <linearGradient id={id} x1="0" y1="0" x2={width} y2="0" gradientUnits="userSpaceOnUse">
          <stop offset="0" stopColor={lighter(color, 40)} stopOpacity={0.7} />
          <stop offset="1" stopColor={low ? "var(--bad)" : color} />
        </linearGradient>
      </defs>
      {past.map((v, i) => {
        const h = Math.max(1.5, v * (height - 1));
        return <rect key={i} x={i * step + (step - bw) / 2} y={height - h} width={bw} height={h} rx={bw / 2} fill={`url(#${id})`} />;
      })}
      {Array.from({ length: togo }, (_, j) => (
        <circle key={j} cx={(past.length + j) * step + step / 2} cy={height - 0.8} r={0.75} fill={tint(color, 45)} />
      ))}
      {pace != null && (
        <line x1={0} x2={width} y1={height - pace * (height - 1)} y2={height - pace * (height - 1)} stroke="var(--ink-3)" strokeWidth={0.75} strokeDasharray="2 2" />
      )}
    </svg>
  );
}

/* ───────────── today's double ring, for side-by-side comparison ───────────── */

export function DoubleRing({ five, week, color, size = 42, children }: { five: LabSlot; week: LabSlot; color: string; size?: number; children?: ReactNode }) {
  const STROKE = 3;
  const GAP = 2;
  const c = size / 2;
  return (
    <span className="relative grid shrink-0 place-items-center" style={{ width: size, height: size }}>
      <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} className="absolute inset-0 -rotate-90" aria-hidden>
        {[five, week].map((f, i) => {
          const r = c - STROKE / 2 - i * (STROKE + GAP);
          const len = 2 * Math.PI * r;
          return (
            <g key={i}>
              <circle cx={c} cy={c} r={r} fill="none" stroke={tint(color, 20)} strokeWidth={STROKE} />
              <circle cx={c} cy={c} r={r} fill="none" stroke={fillOf(f, color)} strokeWidth={STROKE} strokeLinecap="round" strokeDasharray={len} strokeDashoffset={len * (1 - f.left / 100)} />
            </g>
          );
        })}
      </svg>
      <span className="relative">{children}</span>
    </span>
  );
}
