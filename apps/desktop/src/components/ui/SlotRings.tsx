import type { CSSProperties, ReactNode } from "react";
import { leftOf as leftOfWindow, tensionColor } from "@/lib/quotaLeft";
import type { FlatWindow } from "@/lib/quotaWindows";
import { sparkle, tuned } from "@/lib/tone";

/**
 * Quota rings and bars (WIDGET-TIERS.md "Rings"; visual rules after token-monitor's dock ring, MIT, no code
 * taken). The rules are lib/quotaLeft's: the lit part is what is LEFT (a full ring is a fresh quota), from 12 o'clock
 * clockwise / left to right; the fill wears the vendor colour while there is plenty and the tension colour once low.
 */

/** % left of a slot. */
export const leftOf = (f: FlatWindow) => leftOfWindow(f.win);

/** Tension colour of a slot's number (and of its mark), or null while there is plenty. */
export const lowTone = (f: FlatWindow): string | null => tensionColor(leftOf(f));

/**
 * 双圈 2.0 geometry at 42 px (scaled for other sizes): 5h ring 3.2 px at r 19, weekly ring 1.6 px at r 13.2, so the
 * gap between them is ~3.4 px and the mark gets room.
 */
const geom = (size: number) => {
  const k = size / 42;
  return { k, outer: { r: 19 * k, w: 3.2 * k }, inner: { r: 13.2 * k, w: 1.6 * k } };
};
const mix = (c: string, pct: number) => `color-mix(in oklab, ${c} ${pct}%, transparent)`;

/**
 * One ring of 双圈 2.0, drawn as a few plain boxes (no SVG segments, cheap in numbers):
 *   - track: a 9 % tint border;
 *   - fill: one conic gradient masked to the ring, from `fade` at 12 o'clock up to the full colour at its end;
 *   - caps: a faint one at the start, and a full one at the end that rides in a box rotated to the end angle, with
 *     the white tip and a soft halo on the main ring.
 * Value changes ease ~400 ms (`--ring-l` and the rotation; none under reduced motion).
 * Google family (`sp`, lib/tone sparkle): the fill runs through the three sparkle stops instead of fade → colour, and
 * the caps take the start / end stops.
 */
function Ring({ c, r, w, left, color: track, fill: color, fade, tip, stale, sp }: { c: number; r: number; w: number; left: number; color: string; fill: string; fade: number; tip: boolean; stale: boolean; sp: [string, string, string] | null }) {
  const box = 2 * r + w;
  const at = c - r - w / 2;
  const cap = (d: number, bg: string, extra?: CSSProperties): CSSProperties => ({ position: "absolute", left: c - d / 2, top: c - r - d / 2, width: d, height: d, borderRadius: "50%", background: bg, ...extra });
  return (
    <>
      <span aria-hidden className="absolute rounded-full" style={{ left: at, top: at, width: box, height: box, border: `${w}px solid ${mix(track, 9)}` }} />
      {left > 0.004 && (
        <span aria-hidden className="absolute inset-0" style={{ opacity: stale ? 0.35 : 1 }}>
          <span
            className="ccp-ring-fill ccp-ring-arc absolute rounded-full"
            style={
              {
                left: at,
                top: at,
                width: box,
                height: box,
                "--ring-l": left,
                background: sp
                  ? `conic-gradient(${sp[0]} 0turn, ${sp[1]} calc(var(--ring-l) * 0.55turn), ${sp[2]} calc(var(--ring-l) * 1turn), transparent 0)`
                  : `conic-gradient(${mix(color, fade * 100)} 0turn, ${color} calc(var(--ring-l) * 1turn), transparent 0)`,
                mask: `radial-gradient(closest-side, transparent calc(100% - ${w}px - 0.6px), #000 calc(100% - ${w}px), #000 calc(100% - 0.6px), transparent)`,
              } as CSSProperties
            }
          />
          <span style={cap(w, sp ? sp[0] : mix(color, fade * 100))} />
          <span className="ccp-ring-fill pl-ring-tip absolute inset-0" style={{ transform: `rotate(${left * 360}deg)` }}>
            {tip && !stale && <span style={cap(w * 3.8, `radial-gradient(closest-side, ${mix(sp ? sp[2] : color, 55)}, transparent)`)} />}
            <span style={cap(w, sp ? sp[2] : color)} />
            {tip && !stale && <span style={cap(w * 0.84, "var(--ring-tip)")} />}
          </span>
        </span>
      )}
    </>
  );
}

/**
 * 双圈 2.0 (WIDGET-TIERS.md "Rings"; the redesign's ring): the short slot (5h) is the outer ring, the long slot
 * (weekly) the thinner inner one; one ring for a one-slot account; tracks only without data. Both show what is LEFT.
 * `stale` (the newest fetch failed): fill at 35 %, no tip. `children` (the mark) sits in the centre on a faint glow of
 * the same colour; no text inside the ring. Hover on a `.ccp-ring-chip` ancestor fades in a halo (opacity only).
 */
export function QuotaRings({ slots, color: raw, stale = false, size = 42, children }: { slots: FlatWindow[]; color: string; stale?: boolean; size?: number; children?: ReactNode }) {
  const color = tuned(raw);
  const sp = sparkle(raw);
  const c = size / 2;
  const { k, outer, inner } = geom(size);
  const rings = slots.length ? slots.slice(0, 2) : [null, null];
  const one = rings.length === 1;
  const core = one ? outer.r - outer.w - 1.5 * k : inner.r - inner.w - 1.5 * k;
  const halo = 8 * k;
  return (
    <span className={`ccp-ring relative grid shrink-0 place-items-center${sp ? " ccp-sparkle" : ""}`} style={{ width: size, height: size, ["--ring-color" as string]: color } as CSSProperties}>
      <span aria-hidden className="pointer-events-none absolute inset-0">
        <span className="pl-ring-halo absolute rounded-full" style={{ left: c - outer.r - halo / 2, top: c - outer.r - halo / 2, width: 2 * outer.r + halo, height: 2 * outer.r + halo, border: `${halo}px solid ${color}` }} />
        <span className="absolute rounded-full" style={{ left: c - core, top: c - core, width: 2 * core, height: 2 * core, background: `radial-gradient(closest-side, ${mix(color, 22)}, ${mix(color, 6)} 70%, transparent)` }} />
        {rings.map((f, i) => {
          const g = one || i === 0 ? outer : inner;
          // a low window's ring takes the tension colour (and drops the sparkle); the track stays the vendor's tint
          const tense = f ? lowTone(f) : null;
          return <Ring key={i} c={c} r={g.r} w={g.w} left={f ? leftOf(f) / 100 : 0} color={color} fill={tense ?? color} fade={i === 0 ? 0.28 : 0.4} tip={i === 0} stale={stale} sp={tense ? null : sp} />;
        })}
      </span>
      <span className="relative grid place-items-center" style={{ width: Math.round(size * (one ? 0.4 : 0.32)), height: Math.round(size * (one ? 0.4 : 0.32)) }}>
        {children}
      </span>
    </span>
  );
}

/** Thin bar in the same language as the rings: 4 px, fill = left from the left edge (vendor colour, tension colour once
 * low), track = the vendor's 9 % tint. The fill slides (translateX inside the clipped track), so its round end survives. */
export function LeftBar({ f, color, stale = false, className }: { f: FlatWindow; color: string; stale?: boolean; className?: string }) {
  const c = tuned(color);
  return (
    <span className={`relative block h-1 overflow-hidden rounded-full ${className ?? ""}`} style={{ background: `color-mix(in oklab, ${c} 9%, transparent)` }}>
      <span
        className="pl-bar-fill absolute inset-0 rounded-full"
        style={{ background: lowTone(f) ?? c, opacity: stale ? 0.35 : 1, transform: `translateX(${leftOf(f) - 100}%)` }}
      />
    </span>
  );
}
