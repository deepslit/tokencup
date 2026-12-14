import type { ReactNode } from "react";
import { cn } from "@/lib/cn";
import { LAB_SUBS, LAB_TPS, fillOf, shortLeft, type LabSlot, type LabSub } from "./data";
import { ArcGauge, BarStrip, DoubleRing, PillBar, TickRing, TickRow } from "./marks";
import { LabMark } from "./vendors";

/** Widget sizes — WIDGET_SIZE in widget/WidgetPage.tsx (compact 240×80, regular 320×168). */
export const MINI = { w: 240, h: 80 };
export const STANDARD = { w: 320, h: 168 };

export type Candidate = "ring" | "ticks" | "pill" | "arc" | "strip";

export function WidgetFrame({ w, h, children, className }: { w: number; h: number; children: ReactNode; className?: string }) {
  return (
    <div className={cn("widget-surface widget-native relative shrink-0 overflow-hidden rounded-[12px] select-none", className)} style={{ width: w, height: h, ["--wo" as string]: 0.92 }}>
      {children}
    </div>
  );
}

const Num = ({ v, className, style }: { v: string; className?: string; style?: React.CSSProperties }) => (
  <span className={cn("num leading-none", className)} style={style}>
    {v}
  </span>
);

/* ───────────── Mini 240×80 ───────────── */

function MiniHero({ avail }: { avail: number }) {
  return (
    <div className="flex min-w-0 flex-1 flex-col justify-center gap-1.5" style={{ maxWidth: avail }}>
      <span className="flex items-baseline gap-1 whitespace-nowrap">
        <Num v="1,284" className="font-light text-ink" style={{ fontSize: avail < 90 ? 24 : 30 }} />
        {avail >= 90 && <span className="text-[10.5px] text-ink-3">tok/s</span>}
      </span>
      <span className="flex items-center gap-1.5 text-[10.5px] whitespace-nowrap text-ink-3">
        <span className="size-1.5 shrink-0 rounded-full bg-good" />
        {avail < 90 ? "tok/s · 3 在跑" : "3 个在跑"}
      </span>
    </div>
  );
}

export function MiniWidget({ kind }: { kind: Candidate }) {
  const subs = LAB_SUBS;
  let right: ReactNode;
  let width: number;
  if (kind === "ring" || kind === "ticks" || kind === "arc") {
    width = 3 * 42 + 2 * 6;
    right = (
      <div className="flex shrink-0 items-center gap-1.5">
        {subs.map((s) => {
          const mark = <LabMark vendor={s.vendor} size={16} />;
          return (
            <span key={s.id} className="lab-chip grid place-items-center" style={{ ["--chip" as string]: s.color }}>
              {kind === "ring" ? (
                <DoubleRing five={s.slots[0]} week={s.slots[1]} color={s.color}>
                  {mark}
                </DoubleRing>
              ) : kind === "ticks" ? (
                <TickRing five={s.slots[0]} week={s.slots[1]} color={s.color}>
                  {mark}
                </TickRing>
              ) : (
                <ArcGauge slot={s.slots[0]} week={s.slots[1]} color={s.color}>
                  {mark}
                </ArcGauge>
              )}
            </span>
          );
        })}
      </div>
    );
  } else {
    // stacked list: mark + bar(s); the hero keeps ~120 px instead of ~80
    width = kind === "pill" ? 84 : 86;
    right = (
      <div className="flex shrink-0 flex-col justify-center gap-[7px]" style={{ width }}>
        {subs.map((s) => (
          <span key={s.id} className="lab-chip flex items-center gap-1.5" style={{ ["--chip" as string]: s.color }}>
            <LabMark vendor={s.vendor} size={14} />
            {kind === "pill" ? (
              <span className="flex flex-1 flex-col gap-[3px]">
                <PillBar slot={s.slots[0]} color={s.color} width={62} height={4} forecast={false} />
                <PillBar slot={s.slots[1]} color={s.color} width={62} height={2} marker={false} forecast={false} />
              </span>
            ) : (
              <BarStrip slot={s.slots[0]} color={s.color} width={64} height={14} buckets={24} />
            )}
          </span>
        ))}
      </div>
    );
  }
  return (
    <WidgetFrame {...MINI}>
      <div className="flex h-full items-center gap-2.5 px-3">
        <MiniHero avail={216 - width - 10} />
        {right}
      </div>
    </WidgetFrame>
  );
}

/* ───────────── Standard 320×168 ───────────── */

function HeroBars() {
  const max = Math.max(...LAB_TPS);
  return (
    <span className="flex h-[28px] min-w-0 flex-1 items-end gap-[2px] pb-[3px]">
      {LAB_TPS.map((v, i) => (
        <span key={i} className="block flex-1 rounded-[1.5px]" style={{ height: `${Math.max(8, (v / max) * 100)}%`, background: i === LAB_TPS.length - 1 ? "var(--accent)" : "color-mix(in oklab, var(--accent) 38%, transparent)" }} />
      ))}
    </span>
  );
}

function SlotCell({ kind, s, slot, i }: { kind: Candidate; s: LabSub; slot: LabSlot; i: number }) {
  const pct = (
    <Num v={`${Math.round(slot.left)}%`} className="w-[25px] shrink-0 text-right text-[11px]" style={{ color: slot.left < 20 || slot.forecastLeft < 0 ? "var(--bad)" : "var(--ink)" }} />
  );
  const label = <span className="w-[12px] shrink-0 text-[10px] text-ink-3">{slot.label}</span>;
  let mark: ReactNode;
  if (kind === "ticks") mark = <TickRow slot={slot} color={s.color} n={12} width={28} height={8} />;
  else if (kind === "pill") mark = <PillBar slot={slot} color={s.color} width={26} height={4} />;
  else if (kind === "arc") mark = <ArcGauge slot={slot} color={s.color} size={14} stroke={2.2} />;
  else if (kind === "strip") mark = i === 0 ? <BarStrip slot={slot} color={s.color} width={28} height={12} buckets={16} /> : <PillBar slot={slot} color={s.color} width={26} height={3} marker={false} forecast={false} />;
  else
    mark = (
      <span className="block h-[3px] w-[26px] overflow-hidden rounded-full" style={{ background: `color-mix(in oklab, ${s.color} 20%, transparent)` }}>
        <span className="block h-full rounded-full" style={{ width: `${slot.left}%`, background: fillOf(slot, s.color) }} />
      </span>
    );
  return (
    <span className="flex min-w-0 items-center gap-[3px]">
      {label}
      {mark}
      {pct}
    </span>
  );
}

export function StandardWidget({ kind }: { kind: Candidate }) {
  return (
    <WidgetFrame {...STANDARD}>
      <div className="flex h-full flex-col gap-1.5 px-3.5 py-2.5">
        <div className="flex h-[40px] shrink-0 items-end gap-3">
          <span className="flex items-baseline gap-1">
            <Num v="1,284" className="text-[34px] font-light text-ink" />
            <span className="text-[10.5px] text-ink-3">tok/s</span>
          </span>
          <HeroBars />
        </div>
        <div className="flex h-4 items-center gap-2 text-[11px]">
          <span className="text-ink-2">
            今日 <Num v="$12.40" className="text-ink" />
            <span className="ml-1.5 text-good">↓18%</span>
          </span>
          <span className="ml-auto flex items-center gap-1.5 text-ink-3">
            <span className="size-1.5 rounded-full bg-good" />3 个在跑
          </span>
        </div>
        <div className="mt-auto flex flex-col gap-[3px] border-t border-hairline-2 pt-1.5">
          {LAB_SUBS.map((s) => (
            <div key={s.id} className="grid h-4 grid-cols-[14px_minmax(0,1fr)_auto_auto_48px] items-center gap-1.5 text-[11px]">
              <LabMark vendor={s.vendor} size={14} />
              <span className="truncate text-ink-2">{s.name}</span>
              {s.slots.map((slot, i) => (
                <SlotCell key={i} kind={kind} s={s} slot={slot} i={i} />
              ))}
              <span className="num truncate text-right text-[10.5px]" style={{ color: s.runOutIn != null ? "var(--bad)" : "var(--ink-3)" }}>
                {s.runOutIn != null ? `${shortLeft(s.runOutIn)}用完` : `⟳${shortLeft(s.slots[0].resetIn)}`}
              </span>
            </div>
          ))}
        </div>
      </div>
    </WidgetFrame>
  );
}
