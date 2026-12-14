import { useEffect, useRef, type RefObject } from "react";

/** One tooltip row: swatch, name, value. */
export interface TipRow {
  color?: string;
  label: string;
  value: string;
  /** a total / comparison row: no swatch, muted */
  muted?: boolean;
}
export interface TipContent {
  title: string;
  rows: TipRow[];
}

/**
 * Hover tooltip for bucketed charts (one column per bucket), without React state: one tooltip element and one
 * highlight band per chart, written to directly on pointer move. The content only rebuilds when the hovered
 * bucket changes. `content` may change every render; the listener reads the latest through a ref.
 */
export function useBucketTip(
  host: RefObject<HTMLElement | null>,
  geom: { n: number; left: number; width: number; top: number; height: number },
  content: (i: number) => TipContent | null,
) {
  const tip = useRef<HTMLDivElement>(null);
  const band = useRef<HTMLDivElement>(null);
  const latest = useRef({ geom, content });
  latest.current = { geom, content };
  useEffect(() => {
    const el = host.current;
    if (!el) return;
    let shown = -1;
    const hide = () => {
      shown = -1;
      if (tip.current) tip.current.style.opacity = "0";
      if (band.current) band.current.style.opacity = "0";
    };
    const move = (e: PointerEvent) => {
      const { geom: g, content: c } = latest.current;
      const t = tip.current;
      const b = band.current;
      if (!t || !b || g.n === 0 || g.width <= 0) return;
      const box = el.getBoundingClientRect();
      const x = e.clientX - box.left;
      const step = g.width / g.n;
      const i = Math.floor((x - g.left) / step);
      if (i < 0 || i >= g.n) return hide();
      if (i !== shown) {
        const data = c(i);
        if (!data) return hide();
        shown = i;
        writeTip(t, data);
        b.style.width = `${step}px`;
        b.style.transform = `translateX(${g.left + i * step}px)`;
        b.style.opacity = "1";
      }
      // keep inside the host: flip to the left of the pointer past the middle
      const w = t.offsetWidth;
      const left = x > box.width / 2 ? x - w - 12 : x + 12;
      t.style.transform = `translate(${Math.max(0, Math.min(box.width - w, left))}px, ${g.top}px)`;
      t.style.opacity = "1";
    };
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerleave", hide);
    return () => {
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerleave", hide);
    };
  }, [host]);
  return { tip, band };
}

/** Writes the tooltip with text nodes only (labels can be project names). */
export function writeTip(t: HTMLDivElement, data: TipContent) {
  t.replaceChildren();
  const head = document.createElement("div");
  head.className = "ccp-tip-title";
  head.textContent = data.title;
  t.appendChild(head);
  for (const r of data.rows) {
    const row = document.createElement("div");
    row.className = r.muted ? "ccp-tip-row ccp-tip-muted" : "ccp-tip-row";
    const sw = document.createElement("i");
    if (r.color) sw.style.background = r.color;
    const name = document.createElement("span");
    name.textContent = r.label;
    const val = document.createElement("b");
    val.textContent = r.value;
    row.append(sw, name, val);
    t.appendChild(row);
  }
}

/** The tooltip and band elements, placed inside a `relative` host. */
export function BucketTipLayer({ tip, band, top, height }: { tip: RefObject<HTMLDivElement | null>; band: RefObject<HTMLDivElement | null>; top: number; height: number }) {
  return (
    <>
      <div ref={band} aria-hidden className="ccp-tip-band" style={{ top, height }} />
      <div ref={tip} role="tooltip" className="ccp-tip" />
    </>
  );
}
