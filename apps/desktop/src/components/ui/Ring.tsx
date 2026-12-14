import { useId, useMemo, type ReactNode } from "react";
import { quotaColor } from "@/lib/harness";
import { sparkle, tuned } from "@/lib/tone";

/** Keep the major/minor marks and their two opacities in two SVG paths. */
function Ticks({ radius, fraction }: { radius: number; fraction: number }) {
  const segments = useMemo(() => Array.from({ length: 40 }, (_, i) => {
    const a = (i / 40) * Math.PI * 2;
    const at = (r: number) => `${radius + Math.cos(a) * r} ${radius + Math.sin(a) * r}`;
    return `M${at(radius - 1)}L${at(radius - (i % 5 === 0 ? 4.5 : 2.5))}`;
  }), [radius]);
  const off = segments.findIndex((_, i) => i / segments.length >= fraction);
  const lit = off < 0 ? segments.length : off;
  return (
    <g fill="none" stroke="var(--ink-4)" strokeWidth={1}>
      {lit > 0 && <path d={segments.slice(0, lit).join("")} strokeOpacity={0.55} />}
      {lit < segments.length && <path d={segments.slice(lit).join("")} strokeOpacity={0.18} />}
    </g>
  );
}

/**
 * Ring: thin track, rounded arc from 12 o'clock clockwise, optional HUD tick marks.
 * `value` is 0..100; for a quota it is what is LEFT (lib/quotaLeft), and 0 draws no arc at all (an empty ring).
 * Colour follows the usage ramp unless `color` is given. The Google family's arc runs through its sparkle stops
 * (lib/tone). `label`: the ring's accessible name ("Claude Max 5 小时剩 43%").
 */
export function Ring({
  value,
  size = 96,
  stroke = 8,
  color,
  ticks = false,
  label,
  children,
}: {
  value: number;
  size?: number;
  stroke?: number;
  color?: string;
  ticks?: boolean;
  label?: string;
  children?: ReactNode;
}) {
  const r = (size - stroke) / 2 - (ticks ? 5 : 0);
  const c = size / 2;
  const v = Math.max(0, Math.min(100, value)) / 100;
  const col = tuned(color ?? quotaColor(value));
  const sp = color ? sparkle(color) : null;
  const gid = `ring-sp-${useId().replace(/:/g, "")}`;
  // the track is the arc's own colour at 14 % (not grey), ticks lighter, no drop-shadow filter (a static
  // glow at the arc's end instead), 0.8× stroke so the ring reads as a line rather than a band
  const sw = Math.max(2, Math.round(stroke * 0.8));
  return (
    <div className={`relative shrink-0${sp ? " ccp-sparkle" : ""}`} style={{ width: size, height: size }} role={label ? "img" : undefined} aria-label={label}>
      <svg width={size} height={size} viewBox={`0 0 ${size} ${size}`} className="-rotate-90" aria-hidden>
        {sp && (
          // the svg is turned -90°: right → left here is 12 o'clock → 6 o'clock on screen, the arc's first half
          // (stop colours go through style: they hold var(), which presentation attributes don't resolve)
          <defs>
            <linearGradient id={gid} x1="1" y1="0.2" x2="0" y2="0.8">
              <stop offset="0" style={{ stopColor: sp[0] }} />
              <stop offset="0.55" style={{ stopColor: sp[1] }} />
              <stop offset="1" style={{ stopColor: sp[2] }} />
            </linearGradient>
          </defs>
        )}
        {ticks && <Ticks radius={c} fraction={v} />}
        <circle cx={c} cy={c} r={r} fill="none" stroke={`color-mix(in oklab, ${col} 14%, transparent)`} strokeWidth={sw} />
        <circle
          className="ccp-ring-fill pl-ring-in"
          cx={c}
          cy={c}
          r={r}
          fill="none"
          stroke={sp ? `url(#${gid})` : col}
          strokeWidth={sw}
          strokeLinecap="round"
          // nothing left: no arc (a 0-length round-capped path would still draw a dot)
          opacity={v > 0.002 ? 1 : 0}
          pathLength={1}
          strokeDasharray="1 1"
          strokeDashoffset={1 - Math.max(v, 0.004)}
        />
        {v > 0.02 && (
          // CSS rotation about the ring centre (view-box origin); fades in once the arc has drawn
          <g className="pl-ring-tip pl-ring-tip-in" style={{ transform: `rotate(${v * 360}deg)`, transformOrigin: `${c}px ${c}px` }}>
            <circle cx={c + r} cy={c} r={sw * 1.05} fill={col} style={sp ? { fill: sp[2] } : undefined} opacity={0.3} />
            <circle cx={c + r} cy={c} r={Math.max(1, sw * 0.22)} fill="white" opacity={0.9} />
          </g>
        )}
      </svg>
      {children && <div className="absolute inset-0 flex flex-col items-center justify-center">{children}</div>}
    </div>
  );
}
