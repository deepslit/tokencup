import { reportDate } from "../lib/reportTime.ts";
import { motion } from "motion/react";
import { useId, useMemo } from "react";
import { useTranslation } from "react-i18next";
import { cliffs, downsample, isNightHour, rayAngle, ringColor } from "./model";
import { lang } from "./ui";

/**
 * The three data-drawn visuals of Year Wrapped (docs/design/YEAR-WRAPPED.md "Art (decided 2026-12-09)"). Each is an
 * SVG drawn once from the user's own data: static, no infinite animation (one finite fade-in at most).
 */

/** 开场: the year as a ring, one ray per day, length by tokens (sqrt scale). */
export function YearRing({ rays, year, selected, className }: { rays: number[]; year: number; selected?: string; className?: string }) {
  const n = rays.length;
  const active = selected ? (Date.parse(selected) - Date.UTC(year, 0, 1)) / 86_400_000 : -1;
  const C = 200;
  const r0 = 74;
  const R = 188;
  const selectedY = C - r0 - (rays[active] > 0 ? 6 + rays[active] * (R - r0 - 6) : 2);
  const months = useMemo(() => Array.from({ length: 12 }, (_, m) => ({ m, i: Math.round((reportDate(year, m, 1).getTime() - reportDate(year, 0, 1).getTime()) / 86_400_000) })), [year]);
  const label = (m: number) => reportDate(year, m, 1).toLocaleDateString(lang(), { month: "narrow" });
  return (
    <motion.svg viewBox="0 0 400 400" className={className} aria-hidden initial={{ opacity: 0, scale: 0.92, rotate: -8 }} animate={{ opacity: 1, scale: 1, rotate: 0 }} transition={{ duration: 0.65, ease: [0.16, 1, 0.3, 1] }}>
      <circle cx={C} cy={C} r={r0 - 6} fill="none" stroke="rgba(255,255,255,0.08)" />
      {rays.map((v, i) => {
        const a = rayAngle(i, n);
        const len = v > 0 ? 6 + v * (R - r0 - 6) : 2;
        const x0 = C + Math.cos(a) * r0;
        const y0 = C + Math.sin(a) * r0;
        return <line key={i} x1={x0} y1={y0} x2={C + Math.cos(a) * (r0 + len)} y2={C + Math.sin(a) * (r0 + len)} stroke={ringColor(i / n, v > 0 ? 0.35 + 0.65 * v : 0.14)} strokeWidth={1.7} strokeLinecap="round" />;
      })}
      {active >= 0 && active < n && (
        <g transform={`rotate(${(active / n) * 360} ${C} ${C})`}>
          <line x1={C} x2={C} y1={C - r0} y2={selectedY} stroke="#fff1b8" strokeWidth={1.8} />
          <circle cx={C} cy={selectedY - 3} r={4} fill="#fff1b8" stroke="#3b2249" strokeWidth={1.5} />
        </g>
      )}
      {months.map(({ m, i }) => {
        const a = rayAngle(i, n);
        return (
          <text key={m} x={C + Math.cos(a) * (r0 - 18)} y={C + Math.sin(a) * (r0 - 18) + 3.5} textAnchor="middle" fontSize={10} fill="rgba(255,255,255,0.42)">
            {label(m)}
          </text>
        );
      })}
    </motion.svg>
  );
}

/** 作息: the 7×24 rhythm as stars; brightness by activity, night hours glow cool. */
export function StarField({ grid, className }: { grid: number[][]; className?: string }) {
  const { t } = useTranslation();
  const id = useId();
  const S = 26;
  const L = 34;
  const W = L + 24 * S;
  const H = 7 * S + 22;
  const days = t("wrapped.v2.rhythm.days", { returnObjects: true }) as string[];
  const stars = grid.flatMap((row, w) => row.map((v, h) => ({ v, w, h, night: isNightHour(h) })));
  return (
    <motion.svg viewBox={`0 0 ${W} ${H}`} className={className} aria-hidden initial={{ opacity: 0 }} animate={{ opacity: 1 }} transition={{ duration: 0.36 }}>
      <defs>
        <filter id={`${id}g`} x="-100%" y="-100%" width="300%" height="300%">
          <feGaussianBlur stdDeviation={4} />
        </filter>
        <linearGradient id={`${id}n`} x1="0" x2="0" y1="0" y2="1">
          <stop offset="0" stopColor="#6c5cff" stopOpacity={0.16} />
          <stop offset="1" stopColor="#4fd8eb" stopOpacity={0.05} />
        </linearGradient>
      </defs>
      {/* the night band: 22:00–06:00 */}
      <rect x={L + 22 * S} y={0} width={2 * S} height={7 * S} rx={10} fill={`url(#${id}n)`} />
      <rect x={L} y={0} width={6 * S} height={7 * S} rx={10} fill={`url(#${id}n)`} />
      <g filter={`url(#${id}g)`}>
        {stars
          .filter((s) => s.night && s.v > 0.15)
          .map((s) => (
            <circle key={`g${s.w}-${s.h}`} cx={L + (s.h + 0.5) * S} cy={(s.w + 0.5) * S} r={3 + s.v * 9} fill="#8fd8ff" opacity={0.25 + 0.6 * s.v} />
          ))}
      </g>
      {stars.map((s) => (
        <circle key={`${s.w}-${s.h}`} cx={L + (s.h + 0.5) * S} cy={(s.w + 0.5) * S} r={s.v > 0 ? 1.2 + s.v * 4.6 : 0.9} fill={s.night ? "#dff4ff" : "#ffe3bd"} opacity={s.v > 0 ? 0.25 + 0.75 * s.v : 0.12} />
      ))}
      {days.map((d, w) => (
        <text key={d} x={L - 10} y={(w + 0.5) * S + 3.5} textAnchor="end" fontSize={10.5} fill="rgba(255,255,255,0.45)">
          {d}
        </text>
      ))}
      {[0, 6, 12, 18, 23].map((h) => (
        <text key={h} x={L + (h + 0.5) * S} y={7 * S + 16} textAnchor="middle" fontSize={10.5} fill="rgba(255,255,255,0.45)">
          {String(h).padStart(2, "0")}
        </text>
      ))}
    </motion.svg>
  );
}

/** 屎山: context per request as a mountain ridge; a compaction is a cliff. `points` are [tsMs, contextTokens]. */
export function Ridge({ points, className }: { points: [number, number][]; className?: string }) {
  const id = useId();
  const W = 600;
  const H = 260;
  const top = 26;
  const pts = useMemo(() => downsample(points, 400), [points]);
  const drops = useMemo(() => cliffs(pts), [pts]);
  const x0 = pts[0][0];
  const span = Math.max(1, pts[pts.length - 1][0] - x0);
  const max = Math.max(1, ...pts.map((p) => p[1]));
  const X = (ms: number) => ((ms - x0) / span) * W;
  const Y = (v: number) => H - (v / max) * (H - top);
  // a cliff drops straight down: the height before it is carried to the cliff's x, then falls
  const cut = new Set(drops);
  const line = pts
    .map((p, i) => {
      const x = X(p[0]).toFixed(1);
      if (!i) return `M${x} ${Y(p[1]).toFixed(1)}`;
      return `${cut.has(i) ? `L${x} ${Y(pts[i - 1][1]).toFixed(1)} ` : ""}L${x} ${Y(p[1]).toFixed(1)}`;
    })
    .join(" ");
  const area = `${line} L${W} ${H} L0 ${H} Z`;
  return (
    <motion.svg viewBox={`0 0 ${W} ${H}`} className={className} preserveAspectRatio="none" aria-hidden initial={{ opacity: 0, y: 16 }} animate={{ opacity: 1, y: 0 }} transition={{ duration: 0.42, ease: [0.16, 1, 0.3, 1] }}>
      <defs>
        <linearGradient id={`${id}f`} x1="0" x2="0" y1="0" y2="1">
          <stop offset="0" stopColor="#ffb06b" stopOpacity={0.85} />
          <stop offset="0.55" stopColor="#a3582a" stopOpacity={0.75} />
          <stop offset="1" stopColor="#3b1d0c" stopOpacity={0.4} />
        </linearGradient>
      </defs>
      <path d={area} fill={`url(#${id}f)`} />
      <path d={line} fill="none" stroke="#ffe0b8" strokeWidth={1.6} strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
      {drops.map((i) => (
        <line key={i} x1={X(pts[i][0])} x2={X(pts[i][0])} y1={Y(pts[i - 1][1]) - 10} y2={Y(pts[i - 1][1]) - 3} stroke="#fff3e0" strokeOpacity={0.7} strokeWidth={1.5} vectorEffect="non-scaling-stroke" />
      ))}
    </motion.svg>
  );
}
