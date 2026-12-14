// Timings and choreography from Remocn (https://github.com/Remocn/remocn), Copyright (c) 2026 Remocn, MIT License.
// See THIRD_PARTY_NOTICES.md. No Remocn code is copied: every Remocn component drives Remotion frames
// (useCurrentFrame / spring / interpolate). These are CSS-keyframe and motion re-implementations of the
// timings of: live-dashboard (Rolling, +amount chip, fresh row), stat-sequence (SlotText), diminuendo,
// compact-stat, animated-bar-chart, sparkline-thread, contribution-heatmap, boss-bar, activity-rings,
// year-in-review, push-through, focus-pull, slide-swap, mask-reveal-up, skeleton. Dev-only /lab gallery.
import { AnimatePresence, motion } from "motion/react";
import { Check } from "lucide-react";
import { useId, useState, type CSSProperties, type ReactNode } from "react";
import { RollingNumber } from "@/components/ui/RollingNumber";
import { cn } from "@/lib/cn";
import { LAB_HOURLY, LAB_SUBS, svgId, tint } from "./data";
import { DoubleRing, PillBar } from "./marks";

const v = (o: Record<string, string | number>) => o as CSSProperties;
const usd = (x: number) => `$${x.toFixed(2)}`;
const card = "rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]";
const btn = "rounded-full bg-capsule px-3 py-1.5 text-[11.5px] text-on-ink";

/** React's "adjust state when a prop changes" pattern: remembers the previous value and counts changes. */
function useChange<T>(value: T) {
  const [st, setSt] = useState({ to: value, from: value, gen: 0 });
  if (st.to !== value) setSt({ to: value, from: st.to, gen: st.gen + 1 });
  return st;
}

/* ───────────── numbers ───────────── */

/**
 * live-dashboard `Rolling`: only the glyphs that changed swap (old up and out, new up and in), 267 ms, ones digit
 * first (33 ms per place). Different lengths crossfade instead. CSS animations, restarted by key.
 */
export function LiveNumber({ value, format, className }: { value: number; format: (v: number) => string; className?: string }) {
  const st = useChange(value);
  const a = format(st.from);
  const b = format(st.to);
  if (st.gen === 0) return <span className={cn("num", className)}>{b}</span>;
  if (a.length !== b.length)
    return (
      <span key={st.gen} className={cn("num rm-fade inline-block", className)}>
        {b}
      </span>
    );
  return (
    <span className={cn("num inline-flex whitespace-pre", className)}>
      {[...b].map((ch, i) =>
        a[i] === ch ? (
          <span key={i}>{ch}</span>
        ) : (
          <span key={`${i}-${st.gen}`} className="rm-cell" style={v({ "--d": `${(b.length - 1 - i) * 33}ms` })}>
            <span className="rm-old">{a[i]}</span>
            <span className="rm-new">{ch}</span>
          </span>
        ),
      )}
    </span>
  );
}

const STEPS = [0.42, 1.18, 0.07, 3.6, 0.86];
const FEED = ["Opus 4.7 · tokencup", "Sonnet 4.6 · api", "GPT-5.5 · codex", "Kimi K3 · scratch"];

export function LiveBoard() {
  const [n, setN] = useState(0);
  const total = Array.from({ length: n }, (_, k) => STEPS[k % STEPS.length]).reduce((s, x) => s + x, 12.4);
  const step = n ? STEPS[(n - 1) % STEPS.length] : 0;
  const rows = Array.from({ length: 4 }, (_, i) => n - i).filter((k) => k > 0);
  return (
    <div className="flex flex-wrap items-start gap-4">
      <div className={cn(card, "w-[210px]")}>
        <div className="hud">现在 · RollingNumber</div>
        <div className="mt-2 text-[34px] leading-none font-light text-ink">
          <RollingNumber value={total} format={usd} />
        </div>
        <div className="mt-2 text-[10.5px] text-ink-3">每位都是 0–9 一整列，变化时整列弹簧滚动（motion JS 帧约 0.6s）</div>
      </div>
      <div className={cn(card, "relative w-[210px]")}>
        <div className="hud">提议 · 只换变了的位 + 金额气泡</div>
        <div className="relative mt-2 text-[34px] leading-none font-light text-ink">
          <LiveNumber value={total} format={usd} />
          {n > 0 && (
            <span key={n} className="rm-chip absolute -top-5 right-0 rounded-full bg-good/15 px-1.5 py-0.5 text-[10.5px] font-medium text-good">
              +{usd(step)}
            </span>
          )}
        </div>
        <div className="mt-2 text-[10.5px] text-ink-3">267ms，个位先动；气泡弹出 400ms、停 70ms、上浮消失（CSS，一次）</div>
      </div>
      <div className={cn(card, "w-[250px] p-2")}>
        <div className="hud px-2 pt-1 pb-1">最新一行亮 1.2 秒</div>
        <ul>
          {rows.map((k) => (
            <li key={k} className="relative grid h-8 grid-cols-[1fr_auto] items-center gap-2 overflow-hidden rounded-[10px] px-2 text-[11.5px]">
              {k === n && <span className="rm-fresh absolute inset-0 bg-accent/15" />}
              <span className="relative truncate text-ink-2">{FEED[(k - 1) % FEED.length]}</span>
              <span className="num relative text-ink">+{usd(STEPS[(k - 1) % STEPS.length])}</span>
            </li>
          ))}
          {!rows.length && <li className="px-2 py-2 text-[11px] text-ink-3">点“新增一笔”</li>}
        </ul>
      </div>
      <button type="button" onClick={() => setN((x) => x + 1)} className={btn}>
        新增一笔
      </button>
    </div>
  );
}

/** stat-sequence `SlotText`: each glyph rises out of a line mask, 400 ms with a small overshoot, 53 ms apart. */
export function SlotText({ text, blur, className, delay = 0 }: { text: string; blur?: boolean; className?: string; delay?: number }) {
  return (
    <span className={cn("rm-slot-line num", className)} aria-label={text}>
      {[...text].map((ch, i) => (
        <span key={i} aria-hidden className={cn("rm-slot", blur && "rm-slot-blur")} style={v({ "--i": i, "--d0": `${delay}ms` })}>
          {ch === " " ? " " : ch}
        </span>
      ))}
    </span>
  );
}

/** diminuendo: each lower group of three digits is smaller (×0.8) and dimmer. Static. */
export function Diminuendo({ n, className }: { n: number; className?: string }) {
  const groups = n.toLocaleString("en-US").split(",");
  const mix = [100, 74, 54, 40];
  return (
    <span className={cn("num inline-flex items-baseline", className)}>
      {groups.map((g, p) => (
        <span
          key={p}
          style={{
            fontSize: `${0.8 ** p}em`,
            color: `color-mix(in oklab, var(--ink) ${mix[Math.min(p, 3)]}%, var(--bg))`,
          }}
        >
          {p > 0 && <span className="opacity-50">,</span>}
          {g}
        </span>
      ))}
    </span>
  );
}

/** compact-stat: when a total crosses a magnitude, the K/M suffix springs in from behind the digits, gradient text. */
function Compact({ n }: { n: number }) {
  const [num, suf] = n >= 1e6 ? [(n / 1e6).toFixed(2), "M"] : [(n / 1e3).toFixed(1), "K"];
  return (
    <span className="num inline-flex items-baseline overflow-hidden">
      <LiveNumber value={+num} format={(x) => (suf === "M" ? x.toFixed(2) : x.toFixed(1))} />
      <AnimatePresence mode="popLayout" initial={false}>
        <motion.span
          key={suf}
          className="ml-0.5 bg-[linear-gradient(120deg,var(--accent),var(--violet))] bg-clip-text font-medium text-transparent"
          initial={{ x: "-0.7em", opacity: 0 }}
          animate={{ x: 0, opacity: 1 }}
          exit={{ opacity: 0 }}
          transition={{
            type: "spring",
            mass: 0.9,
            damping: 18,
            stiffness: 120,
          }}
        >
          {suf}
        </motion.span>
      </AnimatePresence>
    </span>
  );
}

export function NumberTypeBoard() {
  const [k, setK] = useState(0);
  const [tok, setTok] = useState(999_412);
  return (
    <div className="flex flex-wrap items-start gap-4">
      <div className={cn(card, "w-[250px]")}>
        <div className="hud">SlotText · 年度回顾 / 首次显示</div>
        <div className="mt-3 text-[34px] leading-none font-light text-ink">
          <SlotText key={k} text="$1,284.50" />
        </div>
        <div className="mt-3 flex items-center gap-2">
          <button type="button" onClick={() => setK((x) => x + 1)} className={btn}>
            重播
          </button>
          <span className="text-[10.5px] text-ink-3">400ms/字，间隔 53ms</span>
        </div>
      </div>
      <div className={cn(card, "w-[250px]")}>
        <div className="hud">token 总数：现在 vs diminuendo</div>
        <div className="mt-3 flex flex-col gap-2">
          <span className="num text-[22px] font-light text-ink">12,483,920</span>
          <Diminuendo n={12_483_920} className="text-[26px] font-light" />
        </div>
        <div className="mt-2 text-[10.5px] text-ink-3">纯样式：低位一组比一组小、淡。适合表格和提示里的精确数。</div>
      </div>
      <div className={cn(card, "w-[220px]")}>
        <div className="hud">compact-stat · 跨量级</div>
        <div className="mt-3 text-[30px] leading-none font-light text-ink">
          <Compact n={tok} />
        </div>
        <div className="mt-3 flex items-center gap-2">
          <button type="button" onClick={() => setTok((t) => (t < 1e6 ? 1_004_310 : 999_412))} className={btn}>
            {tok < 1e6 ? "→ 1.00M" : "→ 999.4K"}
          </button>
          <span className="text-[10.5px] text-ink-3">单位弹入，渐变字</span>
        </div>
      </div>
    </div>
  );
}

/* ───────────── charts ───────────── */

/** animated-bar-chart: staggered scaleY rise on mount (25 ms apart, ~6 % overshoot); a later change only moves that bar. */
export function SpringBars({ data, color = "var(--accent)", h = 64, run }: { data: number[]; color?: string; h?: number; run: number }) {
  const max = Math.max(...data);
  return (
    <div key={run} className="flex items-end gap-[3px]" style={{ height: h }}>
      {data.map((x, i) => (
        <span
          key={i}
          className="block h-full flex-1 origin-bottom"
          style={{
            transform: `scaleY(${Math.max(0.03, x / max)})`,
            transition: "transform 333ms cubic-bezier(.22,1,.36,1)",
          }}
        >
          <span className={cn("block h-full w-full rounded-t-[3px]", run > 0 && "rm-bar")} style={v({ background: color, "--i": i })} />
        </span>
      ))}
    </div>
  );
}

/** sparkline-thread: the line draws once (700 ms), the area fades in after it, the end dot blooms on a new sample. */
function Sparkline({ data, run, sample }: { data: number[]; run: number; sample: number }) {
  const W = 200;
  const H = 54;
  const max = Math.max(...data);
  const pts = data.map((y, i) => [(i / (data.length - 1)) * W, H - 4 - (y / max) * (H - 10)] as const);
  const d = pts.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(1)} ${y.toFixed(1)}`).join(" ");
  const [ex, ey] = pts[pts.length - 1];
  const gid = svgId(useId());
  return (
    <svg key={run} width={W + 8} height={H} className="block overflow-visible" aria-hidden>
      <defs>
        <linearGradient id={gid} x1="0" x2="0" y1="0" y2="1">
          <stop offset="0" style={{ stopColor: "var(--accent)" }} stopOpacity="0.28" />
          <stop offset="1" style={{ stopColor: "var(--accent)" }} stopOpacity="0" />
        </linearGradient>
      </defs>
      <path d={`${d} L${W} ${H} L0 ${H} Z`} fill={`url(#${gid})`} className="rm-area" />
      <path d={d} pathLength={1} fill="none" stroke="var(--accent)" strokeWidth={2} strokeLinejoin="round" strokeLinecap="round" className="rm-draw" />
      <g transform={`translate(${ex} ${ey})`}>
        <circle key={`h${sample}`} r={4} fill="none" stroke="var(--accent)" strokeWidth={1.5} className={sample ? "rm-halo" : "opacity-0"} />
        <circle key={`d${sample}`} r={3.5} fill="var(--accent)" stroke="var(--surface-strong)" strokeWidth={1.5} className="rm-dot" />
      </g>
    </svg>
  );
}

export function ChartBoard() {
  const [run, setRun] = useState(1);
  const [sample, setSample] = useState(0);
  const [data, setData] = useState(LAB_HOURLY);
  const spark = data.map((_, i) => data.slice(0, i + 1).reduce((s, x) => s + x, 0));
  const newSample = () => {
    setSample((s) => s + 1);
    setData((d) => d.map((x, i) => (i === d.length - 1 ? x + 0.9 : x)));
  };
  return (
    <div className="flex flex-col gap-3">
      <div className="flex flex-wrap items-start gap-4">
        <div className={cn(card, "w-[300px]")}>
          <div className="hud">每小时花费 · 现在（静态）</div>
          <div className="mt-3">
            <SpringBars data={data} run={0} />
          </div>
        </div>
        <div className={cn(card, "w-[300px]")}>
          <div className="hud">animated-bar-chart · 首次挂载弹起</div>
          <div className="mt-3">
            <SpringBars data={data} run={run} />
          </div>
        </div>
        <div className={cn(card, "w-[250px]")}>
          <div className="hud">sparkline-thread · 今日累计</div>
          <div className="mt-1 flex items-baseline gap-2">
            <LiveNumber value={spark[spark.length - 1]} format={usd} className="text-[26px] font-light text-ink" />
            <span className="text-[11px] text-good">+18%</span>
          </div>
          <div className="mt-2">
            <Sparkline data={spark} run={run} sample={sample} />
          </div>
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        <button type="button" onClick={() => setRun((r) => r + 1)} className={btn}>
          重播挂载
        </button>
        <button type="button" onClick={newSample} className={btn}>
          新样本（只动最后一根柱 + 端点绽放）
        </button>
        <span className="text-[10.5px] text-ink-3">
          柱：scaleY，弹簧近似 cubic-bezier(.34,1.25,.64,1) 550ms；线：stroke-dashoffset 700ms（重绘，但只一次、面积很小）
        </span>
      </div>
    </div>
  );
}

/** contribution-heatmap: one SVG, cells pop along a diagonal sweep (scale .66→1 + opacity). Mount / slide enter only. */
export function PopHeatmap({
  run,
  spread = 600,
  weeks = 53,
  cell = 9,
  gap = 2,
  color = "var(--good)",
}: {
  run: number;
  spread?: number;
  weeks?: number;
  cell?: number;
  gap?: number;
  color?: string;
}) {
  let x = 3;
  const r = () => ((x = (x * 9301 + 49297) % 233280), x / 233280);
  const span = weeks + 6 * 0.6;
  const step = cell + gap;
  return (
    <svg key={run} width={weeks * step} height={7 * step} className="block" aria-hidden>
      {Array.from({ length: weeks * 7 }, (_, i) => {
        const w = Math.floor(i / 7);
        const d = i % 7;
        const lv = r() < 0.2 ? 0 : Math.ceil(r() * 4);
        return (
          <rect
            key={i}
            x={w * step}
            y={d * step}
            width={cell}
            height={cell}
            rx={cell / 4}
            fill={lv === 0 ? "var(--ring-track)" : `color-mix(in oklab, ${color} ${[0, 30, 55, 78, 100][lv]}%, transparent)`}
            className={run > 0 ? "rm-pop" : undefined}
            style={v({
              "--d": `${Math.round(((w + d * 0.6) / span) * spread)}ms`,
            })}
          />
        );
      })}
    </svg>
  );
}

export function HeatmapBoard() {
  const [run, setRun] = useState(1);
  const [slow, setSlow] = useState(false);
  return (
    <div className={cn(card, "flex flex-col gap-3")}>
      <div className="flex items-baseline gap-2">
        <span className="hud">contribution-heatmap · 对角线扫入</span>
        <span className="text-[10.5px] text-ink-3">{slow ? "年度回顾：1.5s 扫完" : "概览：0.6s 扫完"} · 每格 333ms</span>
      </div>
      <PopHeatmap run={run} spread={slow ? 1500 : 600} />
      <div className="flex items-center gap-2">
        <button type="button" onClick={() => setRun((r) => r + 1)} className={btn}>
          重播
        </button>
        <label className="flex items-center gap-1.5 text-[11px] text-ink-2">
          <input type="checkbox" checked={slow} onChange={(e) => setSlow(e.target.checked)} />
          回顾节奏
        </label>
      </div>
    </div>
  );
}

/* ───────────── quota ───────────── */

/**
 * boss-bar, reversed for usage: the light "ghost" jumps to the new usage at once, the solid fill follows after a
 * 233 ms hold over 333 ms. A step that lands at ≥ 80 % flashes once. A reset (usage goes down) just slides.
 */
export function TrailBar({ used, color, width = 260 }: { used: number; color: string; width?: number }) {
  const st = useChange(used);
  const up = st.to > st.from;
  const hot = st.to >= 80;
  const c = hot ? "var(--bad)" : color;
  const f = Math.min(100, st.to) / 100;
  return (
    <div className="relative h-3 overflow-hidden rounded-full" style={{ width, background: tint(color, 16) }}>
      <span
        className="absolute inset-0 origin-left rounded-full"
        style={{
          background: tint(c, 38),
          transform: `scaleX(${f})`,
          transition: up ? "none" : "transform 300ms ease",
        }}
      />
      <span
        className="absolute inset-0 origin-left rounded-full"
        style={{
          background: c,
          transform: `scaleX(${f})`,
          transition: up ? "transform 333ms cubic-bezier(.65,0,.25,1) 233ms" : "transform 300ms ease",
        }}
      />
      {up && hot && <span key={st.gen} className="rm-flash absolute inset-0 rounded-full bg-white" />}
    </div>
  );
}

export function QuotaTrailBoard() {
  const s = LAB_SUBS[0];
  const [used, setUsed] = useState(100 - s.slots[0].left);
  const bump = () => setUsed((u) => (u >= 96 ? 22 : Math.min(100, u + 13)));
  const slot = { ...s.slots[0], left: 100 - used, forecastLeft: 100 - used };
  return (
    <div className="flex flex-wrap items-start gap-4">
      <div className={cn(card, "flex w-[320px] flex-col gap-3")}>
        <div className="flex items-baseline justify-between">
          <span className="hud">Claude Max · 5 小时</span>
          <span className="num text-[12px] text-ink">已用 {used}%</span>
        </div>
        <div className="flex flex-col gap-1">
          <span className="text-[10.5px] text-ink-3">现在：胶囊直接过渡（剩余）</span>
          <PillBar slot={slot} color={s.color} width={288} height={8} forecast={false} />
        </div>
        <div className="flex flex-col gap-1">
          <span className="text-[10.5px] text-ink-3">boss-bar 拖尾：浅色先到，实色停 233ms 再追（已用）</span>
          <TrailBar used={used} color={s.color} width={288} />
        </div>
        <button type="button" onClick={bump} className={cn(btn, "self-start")}>
          {used >= 96 ? "重置窗口" : "+13% 用量"}
        </button>
      </div>
    </div>
  );
}

/** activity-rings: concentric "used" rings, staggered 133 ms; past 100 % a lighter lap stroke and a check pop once. */
export function LapRings({ p, size = 120 }: { p: number[]; size?: number }) {
  const colors = ["#d97757", "#5a6bff", "#8b7cf6"];
  const sw = size * 0.1;
  const gap = size * 0.03;
  const over = p.some((x) => x >= 1);
  const st = useChange(over);
  return (
    <span className={cn("relative grid place-items-center", over && st.gen > 0 && "rm-bump")} style={{ width: size, height: size }}>
      <svg width={size} height={size} className="-rotate-90" aria-hidden>
        {p.map((x, i) => {
          const r = size / 2 - sw / 2 - i * (sw + gap);
          const base = Math.min(x, 1);
          const lap = Math.max(0, x - 1);
          const t = `stroke-dasharray 600ms cubic-bezier(.55,0,.18,1) ${i * 133}ms`;
          return (
            <g key={i}>
              <circle cx={size / 2} cy={size / 2} r={r} fill="none" stroke={tint(colors[i], 18)} strokeWidth={sw} />
              <circle
                cx={size / 2}
                cy={size / 2}
                r={r}
                fill="none"
                pathLength={1}
                stroke={colors[i]}
                strokeWidth={sw}
                strokeLinecap={base >= 1 ? "butt" : "round"}
                strokeDasharray={`${base} 1`}
                style={{ transition: t }}
              />
              <circle
                cx={size / 2}
                cy={size / 2}
                r={r}
                fill="none"
                pathLength={1}
                stroke={`color-mix(in oklab, ${colors[i]} 55%, white)`}
                strokeWidth={sw}
                strokeLinecap="round"
                strokeDasharray={`${lap} 1`}
                style={{
                  transition: `stroke-dasharray 500ms cubic-bezier(.22,1,.36,1) ${600 + i * 133}ms`,
                  opacity: lap > 0 ? 1 : 0,
                }}
              />
            </g>
          );
        })}
      </svg>
      {over && (
        <span key={st.gen} className="rm-check absolute grid size-6 place-items-center rounded-full bg-good text-white">
          <Check size={14} strokeWidth={3} />
        </span>
      )}
    </span>
  );
}

const RING_STEPS = [
  [0.62, 0.29, 0.45],
  [0.88, 0.46, 0.71],
  [1.14, 0.58, 0.97],
];

export function RingsBoard() {
  const [k, setK] = useState(0);
  const p = RING_STEPS[k];
  const s = LAB_SUBS[0];
  const slot = (x: number, i: number) => ({
    ...s.slots[i === 0 ? 0 : 1],
    left: Math.max(0, Math.round((1 - x) * 100)),
    forecastLeft: 50,
  });
  return (
    <div className="flex flex-wrap items-center gap-4">
      <div className={cn(card, "flex w-[200px] flex-col items-center gap-2")}>
        <span className="hud self-start">现在 · 双环（剩余）</span>
        <DoubleRing five={slot(p[0], 0)} week={slot(p[1], 1)} color={s.color} size={96}>
          <span className="num text-[15px] text-ink">{Math.max(0, Math.round((1 - p[0]) * 100))}%</span>
        </DoubleRing>
      </div>
      <div className={cn(card, "flex w-[240px] flex-col items-center gap-2")}>
        <span className="hud self-start">activity-rings · 5h / 每周 / Opus 周限（已用）</span>
        <LapRings p={p} />
        <span className="text-[10.5px] text-ink-3">超过 100%：浅色再绕一圈 + 勾弹出一次</span>
      </div>
      <button type="button" onClick={() => setK((x) => (x + 1) % RING_STEPS.length)} className={btn}>
        {k === RING_STEPS.length - 1 ? "回到开始" : "用量增加"}
      </button>
    </div>
  );
}

/* ───────────── Wrapped: slides, rail, transitions ───────────── */

type Trans = "push" | "focus" | "swap" | "fade";
const TRANS: [Trans, string][] = [
  ["push", "push-through（冲进下一页）"],
  ["focus", "focus-pull（失焦换页）"],
  ["swap", "slide-swap（横移）"],
  ["fade", "现在：背景淡入 + 内容横移 70px"],
];
const OUT_MS: Record<Trans, number> = {
  push: 800,
  focus: 700,
  swap: 520,
  fade: 600,
};

/** mask-reveal-up: each line rises 30 px out of its own mask while it fades and un-blurs, 100 ms apart. */
function Lines({ lines, className, delay = 250 }: { lines: string[]; className?: string; delay?: number }) {
  return (
    <span className={cn("flex flex-col", className)}>
      {lines.map((l, i) => (
        <span key={i} className="overflow-hidden pb-[0.08em]">
          <span className="rm-mask block" style={v({ "--i": i, "--d0": `${delay}ms` })}>
            {l}
          </span>
        </span>
      ))}
    </span>
  );
}

const SLIDES: {
  bg: string;
  ink: string;
  body: (slam: boolean) => ReactNode;
}[] = [
  {
    bg: "#121212",
    ink: "#F6F1E7",
    body: () => (
      <div className="flex h-full flex-col justify-end gap-3 p-7">
        <span className="text-[13px] tracking-[0.2em] text-[#CDF564] uppercase">Tokencup · 2026</span>
        <Lines lines={["你和 AI 一起", "写代码的", "这一年"]} className="font-display text-[34px] leading-[1.08] font-semibold" />
      </div>
    ),
  },
  {
    bg: "#CDF564",
    ink: "#121212",
    body: (slam) => (
      <div className="flex h-full flex-col justify-center gap-2 p-7">
        <Lines lines={["今年一共花了"]} className="text-[18px] font-medium" />
        <span className="text-[52px] leading-none font-semibold">
          {slam ? <span className="rm-slam inline-block num">$1,284.50</span> : <SlotText text="$1,284.50" delay={350} />}
        </span>
        <Lines lines={["比 4,612 小时的人工便宜得多"]} className="text-[13px] opacity-70" delay={900} />
      </div>
    ),
  },
  {
    bg: "#FF9BDB",
    ink: "#121212",
    body: () => (
      <div className="flex h-full flex-col justify-center gap-2 p-7">
        <Lines lines={["最常陪你的模型"]} className="text-[18px] font-medium" />
        <span className="rm-shake inline-block">
          <span className="rm-slam font-display inline-block text-[46px] leading-none font-semibold">Opus 4.7</span>
        </span>
        <Lines lines={["62% 的 token · 1,912 次会话"]} className="text-[13px] opacity-75" delay={800} />
      </div>
    ),
  },
  {
    bg: "#121212",
    ink: "#F6F1E7",
    body: () => (
      <div className="flex h-full flex-col justify-center gap-4 p-6">
        <Lines lines={["287 天在用", "最长连续 41 天"]} className="font-display text-[26px] leading-tight font-semibold" />
        <PopHeatmap run={1} spread={1500} weeks={24} cell={8} gap={2} color="#CDF564" />
      </div>
    ),
  },
  {
    bg: "#FF6B35",
    ink: "#121212",
    body: () => (
      <div className="flex h-full flex-col items-center justify-center gap-3 p-7 text-center">
        <Lines lines={["分享你的一年"]} className="font-display text-[30px] font-semibold" />
        <span className="rounded-full bg-[#121212] px-4 py-2 text-[13px] text-[#F6F1E7]">保存图片</span>
      </div>
    ),
  },
];

export function WrappedBoard() {
  const [nav, setNav] = useState({ cur: 0, prev: -1, gen: 0, prevGen: 0 });
  const [kind, setKind] = useState<Trans>("push");
  const [play, setPlay] = useState(false);
  const [slam, setSlam] = useState(false);
  const go = (to: number) => setNav((n) => (to === n.cur || to < 0 || to >= SLIDES.length ? n : { cur: to, prev: n.cur, gen: n.gen + 1, prevGen: n.gen }));
  const next = () => (nav.cur === SLIDES.length - 1 ? setPlay(false) : go(nav.cur + 1));
  const layer = (i: number, role: "in" | "out") => {
    const s = SLIDES[i];
    return (
      <div
        key={`s${i}-${role === "in" ? nav.gen : nav.prevGen}`}
        className={cn("absolute inset-0", nav.gen > 0 && `rm-${role}-${kind}`)}
        style={{
          background: s.bg,
          color: s.ink,
          zIndex: role === "in" ? 2 : 1,
        }}
        onAnimationEnd={role === "out" ? (e) => e.target === e.currentTarget && setNav((n) => ({ ...n, prev: -1 })) : undefined}
      >
        {s.body(slam)}
      </div>
    );
  };
  return (
    <div className="flex flex-wrap items-start gap-5">
      <div
        className="lab-wrapped relative h-[440px] w-[300px] overflow-hidden rounded-[26px] bg-[#121212] shadow-[var(--shadow-float)]"
        data-playing={play ? "" : undefined}
      >
        {nav.prev >= 0 && layer(nav.prev, "out")}
        {layer(nav.cur, "in")}
        <div className="absolute inset-x-4 top-4 z-10 flex gap-1">
          {SLIDES.map((_, i) => (
            <span
              key={i}
              className="h-[3px] flex-1 overflow-hidden rounded-full"
              style={{
                background: SLIDES[nav.cur].ink === "#121212" ? "rgba(18,18,18,.22)" : "rgba(255,255,255,.3)",
              }}
            >
              <span
                key={i === nav.cur ? `r${nav.gen}-${play}` : i}
                className={cn("block h-full origin-left rounded-full", i === nav.cur && play && "rm-rail")}
                style={{
                  background: SLIDES[nav.cur].ink,
                  transform: i < nav.cur || (i === nav.cur && !play) ? "scaleX(1)" : i === nav.cur ? undefined : "scaleX(0)",
                }}
                onAnimationEnd={i === nav.cur ? next : undefined}
              />
            </span>
          ))}
        </div>
        <button type="button" aria-label="上一页" className="absolute inset-y-0 left-0 z-10 w-1/3" onClick={() => go(nav.cur - 1)} />
        <button type="button" aria-label="下一页" className="absolute inset-y-0 right-0 z-10 w-2/3" onClick={() => go(nav.cur + 1)} />
      </div>
      <div className="flex w-[300px] flex-col gap-2 text-[11.5px] text-ink-2">
        <span className="hud">换页方式</span>
        {TRANS.map(([k, label]) => (
          <label key={k} className="flex items-center gap-2">
            <input type="radio" name="rm-trans" checked={kind === k} onChange={() => setKind(k)} />
            {label}
            <span className="text-ink-4">{OUT_MS[k]}ms</span>
          </label>
        ))}
        <label className="mt-1 flex items-center gap-2">
          <input type="checkbox" checked={slam} onChange={(e) => setSlam(e.target.checked)} />第 2 页数字用“砸入”（slam）代替 SlotText
        </label>
        <label className="flex items-center gap-2">
          <input type="checkbox" checked={play} onChange={(e) => setPlay(e.target.checked)} />
          自动播放（进度条 5s/页；悬停暂停；窗口隐藏时暂停）
        </label>
        <div className="mt-1 flex gap-2">
          <button type="button" className={btn} onClick={() => go(nav.cur - 1)}>
            上一页
          </button>
          <button type="button" className={btn} onClick={() => go(nav.cur + 1)}>
            下一页
          </button>
          <button
            type="button"
            className={btn}
            onClick={() =>
              setNav((n) => ({
                cur: 0,
                prev: -1,
                gen: n.gen + 1,
                prevGen: n.gen,
              }))
            }
          >
            回到第 1 页
          </button>
        </div>
        <p className="mt-1 text-[10.5px] leading-relaxed text-ink-3">
          配色（墨黑 / 奶油 / 青柠 / 粉 / 橙）和五页结构来自 year-in-review，只作参考。标题是 mask-reveal-up；第 3 页是 slam + 衰减抖动（≤2.8px）。 模糊上限
          8px，只在回顾页用；减少动态效果时只保留淡入。
        </p>
      </div>
    </div>
  );
}

/** slide-swap scaled down for sidebar pages: in = 24 px + opacity on an overdamped curve, out = opacity only. */
export function PageSwapBoard() {
  const tabs = ["概览", "项目", "会话"];
  const [t, setT] = useState(0);
  return (
    <div className={cn(card, "flex w-[360px] flex-col gap-3")}>
      <div className="flex gap-1">
        {tabs.map((x, i) => (
          <button
            key={x}
            type="button"
            onClick={() => setT(i)}
            className={cn("rounded-full px-3 py-1 text-[12px]", i === t ? "bg-capsule text-on-ink" : "text-ink-2")}
          >
            {x}
          </button>
        ))}
      </div>
      <div className="relative h-[88px] overflow-hidden">
        <div key={t} className="rm-page absolute inset-0 flex flex-col gap-2">
          <span className="font-display text-[18px] font-semibold text-ink">{tabs[t]}</span>
          <span className="h-3 w-4/5 rounded-full bg-[var(--surface-sunken)]" />
          <span className="h-3 w-3/5 rounded-full bg-[var(--surface-sunken)]" />
          <span className="h-3 w-2/3 rounded-full bg-[var(--surface-sunken)]" />
        </div>
      </div>
      <span className="text-[10.5px] text-ink-3">侧边栏换页：进 24px + 淡入 220ms，无回弹；不做模糊。</span>
    </div>
  );
}

/* ───────────── loading ───────────── */

/** remocn-ui skeleton contract: skeleton and content both rendered in one grid cell (no jump), 400 ms crossfade. */
function SkelTile({ fade, loading, gone, onGone }: { fade: boolean; loading: boolean; gone: boolean; onGone: () => void }) {
  const t = fade ? "transition-opacity duration-[400ms] ease-out" : "";
  const bar = loading ? "lab-skel" : "bg-[var(--surface-sunken)]";
  return (
    <div className={cn(card, "grid w-[240px]")}>
      <div className={cn("col-start-1 row-start-1 flex flex-col gap-2", t)} style={{ opacity: loading ? 0 : 1 }}>
        <span className="hud">今日花费</span>
        <span className="num text-[30px] leading-none font-light text-ink">$12.40</span>
        <span className="text-[11px] text-ink-3">比昨天 +18%</span>
      </div>
      {(fade ? !gone : loading) && (
        <div className={cn("col-start-1 row-start-1 flex flex-col gap-2", t)} style={{ opacity: loading ? 1 : 0 }} onTransitionEnd={() => !loading && onGone()}>
          <span className={cn("h-3 w-16 rounded-full", bar)} />
          <span className={cn("h-[30px] w-28 rounded-[8px]", bar)} />
          <span className={cn("h-3 w-24 rounded-full", bar)} />
        </div>
      )}
    </div>
  );
}

export function SkeletonSwapBoard() {
  const [loading, setLoading] = useState(false);
  const [gone, setGone] = useState(true);
  const reload = () => {
    setGone(false);
    setLoading(true);
    setTimeout(() => setLoading(false), 1400);
  };
  return (
    <div className="flex flex-wrap items-start gap-4">
      <div className="flex flex-col gap-1">
        <span className="text-[10.5px] text-ink-3">现在：直接替换</span>
        <SkelTile fade={false} loading={loading} gone={gone} onGone={() => setGone(true)} />
      </div>
      <div className="flex flex-col gap-1">
        <span className="text-[10.5px] text-ink-3">提议：同一格叠放，400ms 交叉淡化，之后卸载骨架</span>
        <SkelTile fade loading={loading} gone={gone} onGone={() => setGone(true)} />
      </div>
      <button type="button" onClick={reload} className={cn(btn, "self-center")}>
        重新加载（1.4s）
      </button>
    </div>
  );
}
