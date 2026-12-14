// Portions derived from Amicro (https://github.com/Subhan-code/Amicro--Micro-transitions-),
// Copyright (c) 2026 Syed Subhan Uddin, MIT License. See THIRD_PARTY_NOTICES.md.
// Ported for the dev-only /lab gallery: MonoRoundedHeatmapChart, MonoActivityHeatmap (look), DitherPatternDefs,
// UptimeChart (single draw, no rAF), MonoRoundedBulletChart + progress-indicator (scaleX), SegmentedArcMeter,
// RadialProgressRing, AnimatedNumber, VerticalWheelCounter, SpotlightCard, card-hover, IconSwap, skeleton,
// smooth-ring / pulse-dot / text-shimmer. Changes: Tokencup tokens, controlled values, transform/opacity only,
// loops gated by an `active` prop, no mousemove outside a hovered card.
import { AnimatePresence, LayoutGroup, motion, useReducedMotion, useSpring, useTransform } from "motion/react";
import { Check, Copy, RefreshCw } from "lucide-react";
import { createContext, useContext, useEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { RollingNumber } from "@/components/ui/RollingNumber";
import { cn } from "@/lib/cn";
import { LAB_MODELS, LAB_SUBS, tint, type LabSlot } from "./data";
import { PillBar } from "./marks";

/* deterministic pseudo-random for stable screenshots */
function rng(seed: number) {
  let x = seed;
  return () => ((x = (x * 9301 + 49297) % 233280), x / 233280);
}

/* ───────────── dither patterns (static SVG <pattern>, mounted once) ───────────── */

/**
 * Pattern fills resolve their CSS variables where the <pattern> is defined, not where it is used, so each theme
 * pane mounts its own defs under its own prefix and charts read the prefix from this context.
 */
export const DitherId = createContext("lab");
const useDither = () => {
  const id = useContext(DitherId);
  return (name: string) => `url(#${id}-${name})`;
};

/** DitherPatternDefs: colours follow the theme through CSS variables (`style`, since attributes can't use var()). */
export function DitherDefs({ id = "lab" }: { id?: string }) {
  const ink = { fill: "var(--ink)" } as CSSProperties;
  const inkStroke = { stroke: "var(--ink)" } as CSSProperties;
  return (
    <svg className="pointer-events-none absolute size-0" aria-hidden>
      <defs>
        <pattern id={`${id}-dots`} width="6" height="6" patternUnits="userSpaceOnUse">
          <circle cx="2" cy="2" r="1" style={ink} fillOpacity="0.5" />
          <circle cx="5" cy="5" r="0.75" style={ink} fillOpacity="0.25" />
        </pattern>
        <pattern id={`${id}-hatch`} width="5" height="5" patternUnits="userSpaceOnUse" patternTransform="rotate(45)">
          <line x1="0" y1="0" x2="0" y2="5" style={inkStroke} strokeWidth="1.6" strokeOpacity="0.45" />
        </pattern>
        <pattern id={`${id}-duo`} width="4" height="4" patternUnits="userSpaceOnUse">
          <rect width="2" height="2" style={ink} fillOpacity="0.45" />
          <rect x="2" y="2" width="2" height="2" style={ink} fillOpacity="0.45" />
        </pattern>
        <pattern id={`${id}-stipple`} width="5" height="5" patternUnits="userSpaceOnUse">
          <circle cx="1.5" cy="1.5" r="0.8" style={ink} fillOpacity="0.55" />
          <circle cx="4" cy="4" r="0.6" style={ink} fillOpacity="0.3" />
        </pattern>
      </defs>
    </svg>
  );
}

/* ───────────── charts ───────────── */

const DAYS = ["一", "二", "三", "四", "五", "六", "日"];

/** MonoRoundedHeatmapChart → tokens by weekday × 2-hour slot. Hover a cell: it scales (transform) and the header shows it. */
export function HourHeatmap() {
  const r = rng(7);
  const data = DAYS.map((d, di) => ({
    d,
    v: Array.from({ length: 12 }, (_, h) => {
      const work = h >= 4 && h <= 11 ? 1 : 0.25;
      const weekend = di >= 5 ? 0.45 : 1;
      return Math.round(Math.min(100, (0.25 + r() * 0.75) * 100 * work * weekend));
    }),
  }));
  const [hover, setHover] = useState<{
    d: string;
    h: number;
    v: number;
  } | null>(null);
  return (
    <div className="lab-lift w-[330px] rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
      <div className="mb-2 flex items-baseline gap-2">
        <span className="num text-[24px] leading-none font-light text-ink">{hover ? `${hover.v}%` : "峰值 14–16 时"}</span>
        <span className="rounded-full border border-hairline-2 px-1.5 py-0.5 font-mono text-[9.5px] text-ink-3">
          {hover ? `周${hover.d} ${hover.h * 2}:00` : "近 4 周 · token"}
        </span>
      </div>
      <div className="sunken flex flex-col gap-[5px] rounded-[14px] p-2.5">
        {data.map((row) => (
          <div key={row.d} className="flex items-center gap-2">
            <span className="w-3 shrink-0 text-[10px] text-ink-3">{row.d}</span>
            <div className="flex flex-1 gap-[4px]">
              {row.v.map((v, h) => (
                <span
                  key={h}
                  onMouseEnter={() => setHover({ d: row.d, h, v })}
                  onMouseLeave={() => setHover(null)}
                  className="aspect-square flex-1 rounded-[4px] transition-transform duration-150 hover:scale-125"
                  style={{
                    background: `color-mix(in oklab, var(--accent) ${Math.max(8, v)}%, transparent)`,
                  }}
                />
              ))}
            </div>
          </div>
        ))}
        <div className="ml-5 flex justify-between text-[9.5px] text-ink-4">
          {["0", "6", "12", "18", "24"].map((t) => (
            <span key={t}>{t}</span>
          ))}
        </div>
      </div>
    </div>
  );
}

/** MonoActivityHeatmap look → the year as 53 × 7 day cells (recap / Wrapped). Static; future days dotted. */
export function YearHeatmap() {
  const fill = useDither();
  const r = rng(3);
  const weeks = 53;
  const today = 48 * 7 + 3;
  return (
    <div className="lab-lift rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
      <div className="mb-2 flex items-baseline gap-2">
        <span className="num text-[22px] leading-none font-light text-ink">287 天</span>
        <span className="text-[11px] text-ink-3">今年有 287 天在用 · 最长连续 41 天</span>
      </div>
      <svg width={weeks * 11} height={7 * 11} className="block" aria-hidden>
        {Array.from({ length: weeks * 7 }, (_, i) => {
          const w = Math.floor(i / 7);
          const d = i % 7;
          const future = i > today;
          const v = future ? 0 : r() < 0.2 ? 0 : Math.ceil(r() * 4);
          return (
            <rect
              key={i}
              x={w * 11}
              y={d * 11}
              width={9}
              height={9}
              rx={2.2}
              fill={future ? fill("stipple") : v === 0 ? "var(--ring-track)" : `color-mix(in oklab, var(--good) ${[0, 30, 55, 78, 100][v]}%, transparent)`}
              opacity={future ? 0.35 : 1}
            />
          );
        })}
      </svg>
    </div>
  );
}

/** UptimeChart (dither-uptime) without its rAF loop: 90 days drawn once as SVG; idle days hatched. */
export function UptimeStrip() {
  const fill = useDither();
  const r = rng(11);
  return (
    <div className="lab-lift w-[330px] rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
      <div className="mb-2 flex items-baseline justify-between">
        <span className="text-[12.5px] font-semibold text-ink">Claude Code · 90 天</span>
        <span className="num text-[12px] text-ink-3">在用 81 / 90</span>
      </div>
      <svg width={298} height={34} className="block" aria-hidden>
        {Array.from({ length: 90 }, (_, i) => {
          const v = r();
          const idle = v < 0.1;
          const h = idle ? 34 : 12 + v * 22;
          return (
            <rect
              key={i}
              x={i * 3.31}
              y={34 - h}
              width={2.3}
              height={h}
              rx={1}
              fill={idle ? fill("hatch") : `color-mix(in oklab, #d97757 ${40 + v * 60}%, transparent)`}
            />
          );
        })}
      </svg>
      <div className="mt-1 flex justify-between text-[9.5px] text-ink-4">
        <span>90 天前</span>
        <span>斜线 = 没用</span>
        <span>今天</span>
      </div>
    </div>
  );
}

/** Per-model share with dither fills (static): solid = input/output, dotted = cache reads, hatched = other models. */
export function DitherShare() {
  const fill = useDither();
  const total = LAB_MODELS.reduce((s, m) => s + m.usd, 0);
  return (
    <div className="lab-lift w-[330px] rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
      <div className="mb-2 text-[12.5px] font-semibold text-ink">今日按模型 · 抖动纹理</div>
      <svg width={298} height={86} className="block" aria-hidden>
        {LAB_MODELS.map((m, i) => {
          const w = (m.usd / total) * 298 * 1.15;
          const cache = w * 0.35;
          return (
            <g key={m.name} transform={`translate(0 ${i * 22})`}>
              <rect width={Math.min(298, w)} height={14} rx={7} fill={tint(m.color, 22)} />
              <rect width={Math.min(298, w - cache)} height={14} rx={7} fill={m.color} />
              <rect x={Math.min(298, w - cache)} width={cache} height={14} fill={fill("dots")} opacity={0.9} />
              <text x={Math.min(298, w) + 6} y={11} fontSize={10.5} style={{ fill: "var(--ink-2)" }}>
                {m.name}
              </text>
            </g>
          );
        })}
      </svg>
      <div className="mt-1 text-[10px] text-ink-4">实色 = 输入/输出 · 点阵 = 缓存读取</div>
    </div>
  );
}

/* ───────────── quota ───────────── */

/**
 * MonoRoundedBulletChart for a quota: solid = used now, hatched = what the burn forecast adds before the reset,
 * tick = the limit. Fill and forecast move with `transform: scaleX` (progress-indicator's technique) on change.
 */
export function QuotaBullet({ slot, color, width = 240 }: { slot: LabSlot; color: string; width?: number }) {
  const used = 100 - slot.left;
  const end = Math.min(100, 100 - slot.forecastLeft);
  const over = slot.forecastLeft < 0;
  const c = over ? "var(--bad)" : color;
  const ease = "transform 450ms cubic-bezier(0.16,1,0.3,1)";
  return (
    <div className="flex flex-col gap-1" style={{ width }}>
      <div className="flex items-baseline justify-between text-[11px]">
        <span className="text-ink-2">{slot.label === "5h" ? "5 小时" : "本周"}</span>
        <span className="num text-ink-3">
          已用 <span className="text-ink">{used}%</span> · 预计到重置{" "}
          <span style={{ color: over ? "var(--bad)" : "var(--ink)" }}>{over ? "超额" : `${end}%`}</span>
        </span>
      </div>
      <div className="relative h-3 overflow-hidden rounded-full" style={{ background: tint(color, 16) }}>
        <span
          className="absolute inset-0 origin-left rounded-full"
          style={{
            transform: `scaleX(${end / 100})`,
            transition: ease,
            background: `repeating-linear-gradient(-45deg, ${tint(c as string, 70)} 0 2px, transparent 2px 5px)`,
          }}
        />
        <span
          className="absolute inset-0 origin-left rounded-full"
          style={{
            transform: `scaleX(${used / 100})`,
            transition: ease,
            background: c,
          }}
        />
        <span className="absolute top-0 right-[1px] bottom-0 w-[2px] rounded-full bg-ink" />
      </div>
    </div>
  );
}

/** SegmentedArcMeter (4 → 10 segments) for the widget: quantised "left", controlled, CSS transform only. */
export function SegmentMeter({ slot, color, n = 10, h = 22 }: { slot: LabSlot; color: string; n?: number; h?: number }) {
  const lit = Math.round((slot.left / 100) * n);
  const low = slot.left < 20 || slot.forecastLeft < 0;
  return (
    <span className="flex items-end gap-[2px]" style={{ height: h }} role="meter" aria-valuenow={slot.left} aria-valuemin={0} aria-valuemax={100}>
      {Array.from({ length: n }, (_, i) => (
        <span
          key={i}
          className="block w-[4px] origin-bottom rounded-full"
          style={{
            height: h,
            background: i < lit ? (low ? "var(--bad)" : color) : tint(color, 18),
            transform: `scaleY(${i < lit ? 1 : 0.55})`,
            transition: "transform 250ms ease, background-color 250ms ease",
          }}
        />
      ))}
    </span>
  );
}

/** RadialProgressRing: one ring, % in the middle (the simplest replacement for the double ring). */
export function RadialRing({ slot, color, size = 42 }: { slot: LabSlot; color: string; size?: number }) {
  const r = 14;
  const len = 2 * Math.PI * r;
  const low = slot.left < 20 || slot.forecastLeft < 0;
  return (
    <span className="relative grid shrink-0 place-items-center" style={{ width: size, height: size }}>
      <svg viewBox="0 0 36 36" className="absolute inset-0 -rotate-90" aria-hidden>
        <circle cx="18" cy="18" r={r} fill="none" stroke={tint(color, 18)} strokeWidth="3.5" />
        <circle
          cx="18"
          cy="18"
          r={r}
          fill="none"
          stroke={low ? "var(--bad)" : color}
          strokeWidth="3.5"
          strokeLinecap="round"
          strokeDasharray={len}
          strokeDashoffset={len * (1 - slot.left / 100)}
          style={{ transition: "stroke-dashoffset 400ms ease" }}
        />
      </svg>
      <span className="num relative text-[10.5px] text-ink">{slot.left}</span>
    </span>
  );
}

export function QuotaBoard() {
  const s = LAB_SUBS[1];
  return (
    <div className="flex flex-wrap items-start gap-4">
      <div className="lab-lift flex w-[300px] flex-col gap-3 rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
        <div className="hud">子弹图 · 已用 + 预测 + 上限</div>
        {s.slots.map((sl) => (
          <QuotaBullet key={sl.label} slot={sl} color={s.color} width={268} />
        ))}
        <div className="hud mt-1">现在（LeftBar）</div>
        {s.slots.map((sl) => (
          <span key={sl.label} className="flex items-center gap-2 text-[11px]">
            <span className="w-5 text-ink-3">{sl.label}</span>
            <PillBar slot={sl} color={s.color} width={200} height={3} marker={false} forecast={false} />
            <span className="num">{sl.left}%</span>
          </span>
        ))}
      </div>
      <div className="lab-lift flex flex-col gap-3 rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
        <div className="hud">小组件用：分段条 · 单环</div>
        {LAB_SUBS.map((x) => (
          <div key={x.id} className="flex items-center gap-3">
            <span className="w-[86px] truncate text-[11.5px] text-ink-2">{x.name}</span>
            <SegmentMeter slot={x.slots[0]} color={x.color} />
            <RadialRing slot={x.slots[0]} color={x.color} size={34} />
          </div>
        ))}
      </div>
    </div>
  );
}

/* ───────────── numbers ───────────── */

/** AnimatedNumber: useSpring → useTransform → motion.span. No React render per frame; jumps under reduced motion. */
function SpringNumber({ value, format }: { value: number; format: (v: number) => string }) {
  const reduced = useReducedMotion();
  const spring = useSpring(value, { stiffness: 190, damping: 20, mass: 0.7 });
  const text = useTransform(spring, (v) => format(v));
  useEffect(() => {
    if (reduced) spring.jump(value);
    else spring.set(value);
  }, [value, spring, reduced]);
  return <motion.span className="num">{text}</motion.span>;
}

/** VerticalWheelCounter: only the digits that changed slide (y + opacity), keyed by position + digit. */
function WheelDigits({ text }: { text: string }) {
  return (
    <span className="num inline-flex">
      {[...text].map((ch, i) => (
        <span key={i} className="relative inline-block h-[1em] overflow-hidden leading-none" style={{ width: /\d/.test(ch) ? "0.6em" : undefined }}>
          <AnimatePresence initial={false} mode="popLayout">
            <motion.span
              key={`${i}-${ch}`}
              className="inline-block"
              initial={{ y: "70%", opacity: 0 }}
              animate={{ y: 0, opacity: 1 }}
              exit={{ y: "-70%", opacity: 0 }}
              transition={{ duration: 0.18 }}
            >
              {ch}
            </motion.span>
          </AnimatePresence>
        </span>
      ))}
    </span>
  );
}

export function NumberBoard() {
  const [v, setV] = useState(12.4);
  const usd = (x: number) => `$${x.toFixed(2)}`;
  const bump = () => setV((x) => (x > 40 ? 3.15 : +(x + 7.37).toFixed(2)));
  return (
    <div className="flex flex-wrap items-center gap-4">
      {[
        ["现在 · RollingNumber（整列滚动）", <RollingNumber key="a" value={v} format={usd} className="text-[34px] font-light text-ink" />],
        [
          "AnimatedNumber（弹簧数值）",
          <span key="b" className="text-[34px] font-light text-ink">
            <SpringNumber value={v} format={usd} />
          </span>,
        ],
        [
          "VerticalWheel（只换变了的位）",
          <span key="c" className="text-[34px] font-light text-ink">
            <WheelDigits text={usd(v)} />
          </span>,
        ],
      ].map(([label, node]) => (
        <div key={label as string} className="flex w-[200px] flex-col gap-2 rounded-[18px] border border-hairline-2 bg-surface p-3">
          <span className="text-[10.5px] text-ink-3">{label}</span>
          {node}
        </div>
      ))}
      <button type="button" onClick={bump} className="rounded-full bg-capsule px-3 py-1.5 text-[11.5px] text-on-ink">
        变化
      </button>
    </div>
  );
}

/* ───────────── hover & cards ───────────── */

/**
 * SpotlightCard: the sheen follows the pointer through CSS variables (no React render), the listener exists only
 * while hovered, and moves are coalesced to one rAF. Main window only; never in the widget.
 */
export function Spotlight({ children, className, color = "var(--accent)" }: { children: ReactNode; className?: string; color?: string }) {
  const ref = useRef<HTMLDivElement>(null);
  const frame = useRef(0);
  const pos = useRef({ x: 0, y: 0 });
  const move = (e: PointerEvent) => {
    pos.current = { x: e.clientX, y: e.clientY };
    if (frame.current) return;
    frame.current = requestAnimationFrame(() => {
      frame.current = 0;
      const el = ref.current;
      if (!el) return;
      const r = el.getBoundingClientRect();
      el.style.setProperty("--mx", `${pos.current.x - r.left}px`);
      el.style.setProperty("--my", `${pos.current.y - r.top}px`);
    });
  };
  return (
    <div
      ref={ref}
      onPointerEnter={() => ref.current?.addEventListener("pointermove", move)}
      onPointerLeave={() => {
        ref.current?.removeEventListener("pointermove", move);
        cancelAnimationFrame(frame.current);
        frame.current = 0;
      }}
      className={cn("lab-spot relative overflow-hidden", className)}
      style={{ ["--spot" as string]: color }}
    >
      <span className="lab-spot-sheen pointer-events-none absolute -inset-px rounded-[inherit]" />
      {children}
    </div>
  );
}

const ROWS = [
  { name: "Opus 4.7", v: "$7.85", d: "+12%" },
  { name: "Sonnet 4.6", v: "$2.40", d: "−4%" },
  { name: "GPT-5.5", v: "$1.62", d: "+31%" },
  { name: "Kimi K3", v: "$0.53", d: "—" },
];

/** card-hover: one highlight that slides between rows (layoutId), fades out on leave. */
function SlidingRows() {
  const [hover, setHover] = useState<number | null>(null);
  return (
    <LayoutGroup id="lab-rows">
      <ul className="w-[260px]" onMouseLeave={() => setHover(null)}>
        {ROWS.map((r, i) => (
          <li key={r.name} onMouseEnter={() => setHover(i)} className="relative grid h-9 grid-cols-[1fr_auto_44px] items-center gap-3 px-3 text-[12.5px]">
            <AnimatePresence>
              {hover === i && (
                <motion.span
                  layoutId="lab-row-hl"
                  className="absolute inset-0 -z-0 rounded-[12px] bg-[var(--surface-sunken)]"
                  initial={{ opacity: 0 }}
                  animate={{ opacity: 1, transition: { duration: 0.15 } }}
                  exit={{
                    opacity: 0,
                    transition: { duration: 0.15, delay: 0.08 },
                  }}
                />
              )}
            </AnimatePresence>
            <span className="relative text-ink-2">{r.name}</span>
            <span className="num relative text-ink">{r.v}</span>
            <span className="num relative text-right text-[11px] text-ink-3">{r.d}</span>
          </li>
        ))}
      </ul>
    </LayoutGroup>
  );
}

/** IconSwap: copy → check, refresh → check (scale + opacity; the source's 4 px blur dropped). */
function SwapButton({ kind }: { kind: "copy" | "refresh" }) {
  const [done, setDone] = useState(false);
  const Icon = kind === "copy" ? Copy : RefreshCw;
  return (
    <button
      type="button"
      onClick={() => {
        setDone(true);
        setTimeout(() => setDone(false), 1400);
      }}
      className="flex items-center gap-1.5 rounded-full border border-hairline-2 bg-surface-strong px-3 py-1.5 text-[11.5px] text-ink-2"
    >
      <span className="relative grid size-4 place-items-center">
        <AnimatePresence mode="popLayout" initial={false}>
          <motion.span
            key={done ? "ok" : kind}
            initial={{ opacity: 0, scale: 0.25 }}
            animate={{ opacity: 1, scale: 1 }}
            exit={{ opacity: 0, scale: 0.25 }}
            transition={{ type: "spring", duration: 0.25, bounce: 0 }}
            className="inline-flex"
          >
            {done ? <Check size={15} className="text-good" /> : <Icon size={15} />}
          </motion.span>
        </AnimatePresence>
      </span>
      {done ? (kind === "copy" ? "已复制" : "已刷新") : kind === "copy" ? "复制" : "刷新"}
    </button>
  );
}

export function HoverBoard() {
  return (
    <div className="flex flex-wrap items-start gap-4">
      <Spotlight className="w-[240px] rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
        <div className="hud">今日花费</div>
        <div className="num mt-2 text-[34px] leading-none font-light text-ink">$12.40</div>
        <div className="mt-2 text-[11px] text-ink-3">SpotlightCard：光斑跟着指针，只在悬停时</div>
      </Spotlight>
      <div className="rounded-[22px] border border-hairline bg-surface p-2 shadow-[var(--shadow-card)]">
        <div className="hud px-3 pt-1 pb-1">card-hover 滑动高亮</div>
        <SlidingRows />
      </div>
      <div className="flex flex-col gap-2 rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
        <div className="hud">IconSwap</div>
        <SwapButton kind="copy" />
        <SwapButton kind="refresh" />
      </div>
    </div>
  );
}

/* ───────────── loading & syncing (loops, gated by `active`) ───────────── */

export function LoadingBoard() {
  const [active, setActive] = useState(true);
  return (
    <div className="flex flex-col gap-3">
      <label className="flex items-center gap-2 text-[11.5px] text-ink-2">
        <input type="checkbox" checked={active} onChange={(e) => setActive(e.target.checked)} />
        active（正在同步 / 加载）— 关掉后所有循环卸载
      </label>
      <div className="flex flex-wrap items-start gap-4">
        <div className="w-[260px] rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
          <div className="hud mb-3">骨架屏（fluid-skeleton → CSS）</div>
          {active ? (
            <div className="flex flex-col gap-2.5">
              <span className="lab-skel h-7 w-28 rounded-[8px]" />
              <span className="lab-skel h-3 w-full rounded-full" />
              <span className="lab-skel h-3 w-4/5 rounded-full" />
              <span className="lab-skel h-14 w-full rounded-[12px]" />
            </div>
          ) : (
            <div className="num text-[28px] font-light text-ink">$12.40</div>
          )}
        </div>
        <div className="flex flex-col gap-3 rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]">
          <div className="hud">同步中指示</div>
          <span className="flex items-center gap-2 text-[12px] text-ink-2">
            {active && <span className="lab-ring size-3.5 rounded-full border-2 border-[var(--ring-track)] border-t-accent" />}
            smooth-ring（rotate）
          </span>
          <span className="flex items-center gap-2 text-[12px] text-ink-2">
            <span className="relative grid size-3 place-items-center">
              {active && <span className="lab-ping absolute inset-0 rounded-full bg-good/45" />}
              <span className="relative size-2 rounded-full bg-good" />
            </span>
            pulse-dot（scale + opacity）
          </span>
          <span className={cn("text-[12.5px] font-medium", active ? "lab-shimmer" : "text-ink-2")}>text-shimmer：正在同步配额…</span>
          <span className="relative block h-[2px] w-40 overflow-hidden rounded-full bg-[var(--ring-track)]">
            {active && <span className="lab-line absolute inset-y-0 w-1/3 rounded-full bg-accent" />}
          </span>
          <span className="text-[10.5px] text-ink-3">shimmer-line（translateX）</span>
        </div>
      </div>
    </div>
  );
}
