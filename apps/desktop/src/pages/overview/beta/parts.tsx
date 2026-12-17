import { Fragment, useEffect, useRef, type CSSProperties, type ReactNode, type RefObject } from "react";
import { useTranslation } from "react-i18next";
import { writeTip, type TipContent } from "@/components/charts/bucketTip";
import { cn } from "@/lib/cn";
import { tokens, usd } from "@/lib/format";
import type { RangeKey } from "@/lib/range";

/* Shared parts of the Beta cards: the light-through shell and the skeleton pieces (question, big number,
   comparison, conclusion). Styles in beta.css. */

export type Role = "cost" | "tok" | "quota" | "req" | "speed" | "neu";

/** Where the card's light sits: the hot core, the partner light, the dark hole behind the content. */
export interface Light {
  at: string;
  at2?: string;
  hp: string;
}

const SPAN: Record<3 | 4 | 6 | 8, string> = {
  3: "col-span-12 md:col-span-6 xl:col-span-3",
  4: "col-span-12 xl:col-span-4",
  6: "col-span-12 xl:col-span-6",
  8: "col-span-12 xl:col-span-8",
};

export function BxCard({ role, span, light, q, scope, children, foot, className }: { role: Role; span: 3 | 4 | 6 | 8; light: Light; q: string; scope?: ReactNode; children: ReactNode; foot?: ReactNode; className?: string }) {
  const style = { "--at": light.at, "--hp": light.hp, ...(light.at2 ? { "--at2": light.at2 } : {}) } as CSSProperties;
  return (
    <section className={cn("ccp-card bx-card pl-enter", `bx-${role}`, SPAN[span], className)} style={style}>
      <span aria-hidden="true" className="tc-rim hidden" />
      <div className="flex min-h-[24px] items-center justify-between gap-3">
        <h2 className="bx-q">{q}</h2>
        {scope != null && (typeof scope === "string" ? <span className="bx-scope">{scope}</span> : scope)}
      </div>
      {children}
      {foot != null && (
        <p className="bx-foot">
          <span>{foot}</span>
        </p>
      )}
    </section>
  );
}

/** "$24.86" as the big number: "$" small and raised, the cents small. */
export function Money({ v, lead, className, style }: { v: number; /** in front of the sign, e.g. "≈" */ lead?: string; className?: string; style?: CSSProperties }) {
  const s = usd(v, { decimals: Math.abs(v) >= 1000 ? 0 : 2 });
  const dot = s.indexOf(".");
  const whole = (dot < 0 ? s : s.slice(0, dot)).replace("$", "");
  return (
    <div className={cn("bx-big", className)} style={style}>
      <span className="bx-cur">{`${lead ?? ""}${v < 0 ? "-$" : "$"}`}</span>
      {whole.replace("-", "")}
      {dot >= 0 && <small>{s.slice(dot)}</small>}
    </div>
  );
}

/** Token count as the big number: "24.2" then the unit small ("M"). */
export function TokenBig({ v, className }: { v: number; className?: string }) {
  const s = tokens(v);
  const m = /^([\d.,]+)(\D*)$/.exec(s);
  return (
    <div className={cn("bx-big", className)}>
      {m ? m[1] : s}
      {m?.[2] && <small>{m[2]}</small>}
    </div>
  );
}

/** A translated line with `<b>…</b>` parts made bold. Values go in as text nodes, never as HTML. */
export function Rich({ text, bClass }: { text: string; bClass?: string }) {
  const parts = text.split(/<b>(.*?)<\/b>/g);
  return (
    <>
      {parts.map((p, i) => (i % 2 ? <b key={i} className={bClass}>{p}</b> : <Fragment key={i}>{p}</Fragment>))}
    </>
  );
}

/** "今天" / "近 7 天" / "近 30 天" / "这段时间". */
export function useRangeName(key: RangeKey): string {
  const { t } = useTranslation();
  return t(`beta.range.${key}`);
}

/** Up / down tone for an amount that costs money: more is `bx-up` (bad), less `bx-down` (good). */
export const upDown = (d: number) => (d > 0 ? "bx-up" : d < 0 ? "bx-down" : undefined);

/**
 * Tooltip for a grid of cells (`[data-k]` children): one element per grid, written to on pointer move, content
 * rebuilt only when the hovered cell changes. The highlight is CSS (`.bx-cells`).
 */
export function useCellTip(host: RefObject<HTMLElement | null>, content: (k: number) => TipContent | null) {
  const tip = useRef<HTMLDivElement>(null);
  const latest = useRef(content);
  latest.current = content;
  useEffect(() => {
    const el = host.current;
    if (!el) return;
    let shown = -1;
    const hide = () => {
      shown = -1;
      if (tip.current) tip.current.style.opacity = "0";
    };
    const move = (e: PointerEvent) => {
      const t = tip.current;
      const cell = (e.target as Element | null)?.closest?.("[data-k]") as HTMLElement | null;
      if (!t || !cell || !el.contains(cell)) return hide();
      const k = Number(cell.dataset.k);
      if (k !== shown) {
        const data = latest.current(k);
        if (!data) return hide();
        shown = k;
        writeTip(t, data);
      }
      const box = el.getBoundingClientRect();
      const c = cell.getBoundingClientRect();
      const w = t.offsetWidth;
      const x = c.left - box.left + c.width / 2 - w / 2;
      t.style.transform = `translate(${Math.max(0, Math.min(box.width - w, x))}px, ${c.bottom - box.top + 6}px)`;
      t.style.opacity = "1";
    };
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerleave", hide);
    return () => {
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerleave", hide);
    };
  }, [host]);
  return tip;
}

export function Legend({ items }: { items: { color: string; label: string; value?: string; dashed?: boolean }[] }) {
  return (
    <div className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[12px]">
      {items.map((x) => (
        <span key={x.label} className="flex items-center gap-1.5">
          <i className={cn("block size-[9px] rounded-[3px]", x.dashed && "border border-dashed border-[var(--ink-3)]")} style={x.dashed ? undefined : { background: x.color }} />
          <span className="text-ink-2">{x.label}</span>
          {x.value != null && <span className="num text-ink">{x.value}</span>}
        </span>
      ))}
    </div>
  );
}

export function CardSkeleton({ span, role, light }: { span: 3 | 4 | 6 | 8; role: Role; light: Light }) {
  return (
    <BxCard role={role} span={span} light={light} q="">
      <div className="skeleton mt-4 h-10 w-40" />
      <div className="skeleton mt-4 h-[120px]" />
    </BxCard>
  );
}
