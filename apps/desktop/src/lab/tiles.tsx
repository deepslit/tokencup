import { useId, type ReactNode } from "react";
import { cn } from "@/lib/cn";
import { LAB_HOURLY, LAB_MODELS, LAB_SUBS, fillOf, isLowSlot, lighter, shortLeft, svgId, tint, type LabSub } from "./data";
import { ArcGauge, BarStrip, PillBar, TickRow } from "./marks";
import { LabMark } from "./vendors";

/**
 * One quota card and one overview stat tile, each in three directions:
 *   1 "Porcelain+" — today's tokens, sharper lines (pill + marker, forecast tick)
 *   2 "HUD tile"    — the Live-Activity look: a black tile in both themes, big light numerals, one accent
 *   3 "Ticks"       — segmented ticks with forecast ghosts (ref "Espresso"), denser and more technical
 */

const SUB: LabSub = LAB_SUBS[1]; // ChatGPT Pro: low 5h, runs out before the reset
const SUB_OK: LabSub = LAB_SUBS[0];

function Porcelain({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn("lab-lift relative w-[300px] rounded-[22px] border border-hairline bg-surface p-4 shadow-[var(--shadow-card)]", className)}>{children}</div>;
}

/** The HUD tile is dark in both themes (Live-Activity style): its own fixed palette, not the theme tokens. */
function Hud({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <div
      data-theme="dark"
      className={cn("lab-lift relative w-[300px] rounded-[24px] p-4 text-[#eef1f4]", className)}
      style={{ background: "linear-gradient(180deg, #121519, #0a0c0f)", boxShadow: "inset 0 1px 0 rgb(255 255 255 / 0.06), 0 18px 40px -22px rgb(0 0 0 / 0.6)", ["--ink-3" as string]: "#8b939c", ["--logo-ink" as string]: "var(--ink)" }}
    >
      {children}
    </div>
  );
}

const Head = ({ s, extra }: { s: LabSub; extra?: ReactNode }) => (
  <div className="mb-3 flex items-center gap-2">
    <LabMark vendor={s.vendor} size={18} />
    <span className="text-[13px] font-semibold text-ink">{s.name}</span>
    <span className="ml-auto text-[11px] text-ink-3">{extra}</span>
  </div>
);

/* ───────────── quota card ───────────── */

export function QuotaCardPorcelain({ s = SUB }: { s?: LabSub }) {
  return (
    <Porcelain>
      <Head s={s} extra="Pro · 已同步 2m" />
      {s.slots.map((slot) => (
        <div key={slot.label} className="mb-2.5 grid grid-cols-[22px_1fr_40px] items-center gap-2.5">
          <span className="text-[11.5px] text-ink-3">{slot.label}</span>
          <PillBar slot={slot} color={s.color} width={188} height={6} />
          <span className="num text-right text-[15px]" style={{ color: isLowSlot(slot) ? "var(--bad)" : "var(--ink)" }}>
            {slot.left}
            <span className="text-[0.65em] text-ink-3">%</span>
          </span>
        </div>
      ))}
      <div className="mt-3 flex items-center justify-between border-t border-hairline-2 pt-2.5 text-[11.5px]">
        <span className="text-ink-3">5h 重置 ⟳ {shortLeft(s.slots[0].resetIn)}</span>
        {s.runOutIn != null ? <span className="font-medium text-bad">按当前速度 {shortLeft(s.runOutIn)} 后用完</span> : <span className="text-ink-3">够用到重置</span>}
      </div>
    </Porcelain>
  );
}

export function QuotaCardHud({ s = SUB }: { s?: LabSub }) {
  const five = s.slots[0];
  const accent = fillOf(five, s.color);
  return (
    <Hud>
      <div className="flex items-start gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-1.5 text-[11.5px] text-[#8b939c]">
            <LabMark vendor={s.vendor} size={14} />
            {s.name}
          </div>
          <div className="num mt-2 text-[44px] leading-none font-extralight" style={{ color: accent }}>
            {five.left}
            <span className="text-[0.45em] text-[#8b939c]">%</span>
          </div>
          <div className="mt-1 text-[11px] text-[#8b939c]">5h 剩余 · ⟳ {shortLeft(five.resetIn)}</div>
        </div>
        <ArcGauge slot={five} week={s.slots[1]} color={s.color} size={84} stroke={6}>
          <span className="num text-[13px] text-[#eef1f4]">{s.runOutIn != null ? shortLeft(s.runOutIn) : "OK"}</span>
        </ArcGauge>
      </div>
      <div className="mt-3 flex items-center gap-2 text-[11px]">
        <span className="w-[18px] text-[#8b939c]">周</span>
        <TickRow slot={s.slots[1]} color={s.color} n={30} width={196} height={10} />
        <span className="num ml-auto text-[#eef1f4]">{s.slots[1].left}%</span>
      </div>
      {s.runOutIn != null && (
        <div className="mt-3 flex items-center gap-2 rounded-full px-3 py-1.5 text-[11.5px]" style={{ background: tint("#ff5d62", 16), color: "#ff8a8d" }}>
          <span className="size-1.5 rounded-full bg-[#ff5d62]" />按当前速度 {shortLeft(s.runOutIn)} 后用完，早于重置
        </div>
      )}
    </Hud>
  );
}

export function QuotaCardTicks({ s = SUB }: { s?: LabSub }) {
  return (
    <Porcelain>
      <Head s={s} extra={`⟳ ${shortLeft(s.slots[0].resetIn)}`} />
      {s.slots.map((slot) => (
        <div key={slot.label} className="mb-3">
          <div className="mb-1.5 flex items-baseline justify-between">
            <span className="hud">{slot.label === "5h" ? "5 小时" : "本周"}</span>
            <span className="num text-[20px] leading-none font-light" style={{ color: isLowSlot(slot) ? "var(--bad)" : "var(--ink)" }}>
              {slot.left}
              <span className="text-[0.55em] text-ink-3">% 剩</span>
            </span>
          </div>
          <TickRow slot={slot} color={s.color} n={36} width={268} height={14} />
          <div className="mt-1 flex justify-between text-[10px] text-ink-4">
            <span>0</span>
            <span>{slot.forecastLeft < 0 ? "预计重置前用完" : `预计重置时剩 ${slot.forecastLeft}%`}</span>
            <span>100</span>
          </div>
        </div>
      ))}
    </Porcelain>
  );
}

/* ───────────── overview stat tile: cost today ───────────── */

function Spark({ values, w, h, color }: { values: number[]; w: number; h: number; color: string }) {
  const id = svgId(useId());
  const max = Math.max(...values);
  const pts = values.map((v, i) => [(i / (values.length - 1)) * w, h - (v / max) * (h - 4) - 2] as const);
  const line = pts.map(([x, y], i) => `${i ? "L" : "M"}${x.toFixed(1)} ${y.toFixed(1)}`).join(" ");
  return (
    <svg width={w} height={h} viewBox={`0 0 ${w} ${h}`} className="block overflow-visible" aria-hidden>
      <defs>
        <linearGradient id={id} x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stopColor={color} stopOpacity={0.28} />
          <stop offset="1" stopColor={color} stopOpacity={0} />
        </linearGradient>
      </defs>
      <path d={`${line} L${w} ${h} L0 ${h} Z`} fill={`url(#${id})`} />
      <path d={line} fill="none" stroke={color} strokeWidth={1.6} strokeLinejoin="round" />
      <circle cx={pts[pts.length - 1][0]} cy={pts[pts.length - 1][1]} r={3} fill={color} className="glow-dot" style={{ color }} />
    </svg>
  );
}

export function StatTileArea() {
  return (
    <Porcelain className="w-[260px]">
      <div className="hud">今日花费 · API 等价</div>
      <div className="mt-2 flex items-baseline gap-2">
        <span className="num text-[36px] leading-none font-light text-ink">$12.40</span>
        <span className="text-[12px] font-medium text-good">↓ 18%</span>
      </div>
      <div className="mt-3">
        <Spark values={LAB_HOURLY} w={228} h={46} color="var(--accent)" />
      </div>
    </Porcelain>
  );
}

export function StatTileHud() {
  const id = svgId(useId());
  const max = Math.max(...LAB_HOURLY);
  const W = 228;
  const Hh = 64;
  const step = W / LAB_HOURLY.length;
  return (
    <Hud className="w-[260px]">
      <div className="flex items-baseline justify-between">
        <span className="num text-[22px] leading-none font-light">
          $12.40 <span className="text-[11px] text-[#8b939c]">今日</span>
        </span>
        <span className="num text-[12px] text-[#8b939c]">比昨天 ↓ $2.60</span>
      </div>
      <svg width={W} height={Hh} viewBox={`0 0 ${W} ${Hh}`} className="mt-3 block" aria-hidden>
        <defs>
          <linearGradient id={id} x1="0" y1="1" x2="0" y2="0">
            <stop offset="0" stopColor="#7b6cf6" />
            <stop offset="1" stopColor="#ff6fb1" />
          </linearGradient>
        </defs>
        {LAB_HOURLY.map((v, i) => {
          const h = Math.max(3, (v / max) * (Hh - 4));
          return <rect key={i} x={i * step + step * 0.22} y={(Hh - h) / 2} width={step * 0.56} height={h} rx={step * 0.28} fill={`url(#${id})`} opacity={i === LAB_HOURLY.length - 1 ? 1 : 0.85} />;
        })}
      </svg>
      <div className="mt-1.5 flex justify-between text-[10px] text-[#8b939c]">
        <span>0 时</span>
        <span>12 时</span>
        <span>现在</span>
      </div>
    </Hud>
  );
}

export function StatTileModels() {
  const total = LAB_MODELS.reduce((s, m) => s + m.usd, 0);
  return (
    <Porcelain className="w-[260px]">
      <div className="flex items-baseline justify-between">
        <span className="hud">今日花费</span>
        <span className="text-[11px] text-ink-3">比昨天 ↓ 18%</span>
      </div>
      <div className="num mt-2 text-[36px] leading-none font-light text-ink">$12.40</div>
      <div className="mt-3 flex h-[8px] gap-[3px]">
        {LAB_MODELS.map((m) => (
          <span key={m.name} className="block h-full rounded-full" style={{ flex: m.usd / total, background: `linear-gradient(90deg, ${lighter(m.color, 70)}, ${m.color})` }} />
        ))}
      </div>
      <ul className="mt-3 grid grid-cols-2 gap-x-3 gap-y-1 text-[11px]">
        {LAB_MODELS.map((m) => (
          <li key={m.name} className="flex items-center gap-1.5">
            <span className="size-[7px] rounded-full" style={{ background: m.color }} />
            <span className="truncate text-ink-2">{m.name}</span>
            <span className="num ml-auto text-ink">${m.usd.toFixed(2)}</span>
          </li>
        ))}
      </ul>
    </Porcelain>
  );
}

/** Burn-history row reused on the quota card (strip direction). */
export function QuotaCardStrip({ s = SUB_OK }: { s?: LabSub }) {
  return (
    <Porcelain>
      <Head s={s} extra={`⟳ ${shortLeft(s.slots[0].resetIn)}`} />
      <div className="flex items-end gap-3">
        <BarStrip slot={s.slots[0]} color={s.color} width={196} height={40} />
        <span className="num text-[26px] leading-none font-light text-ink">
          {s.slots[0].left}
          <span className="text-[0.5em] text-ink-3">%</span>
        </span>
      </div>
      <div className="mt-1.5 flex justify-between text-[10px] text-ink-4">
        <span>5h 窗口开始</span>
        <span>- - 可持续速度</span>
        <span>重置</span>
      </div>
    </Porcelain>
  );
}
