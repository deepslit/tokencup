import type { Harness } from "@tokencup/contract";
import type { CSSProperties } from "react";
import { cn } from "@/lib/cn";
import { harnessMeta } from "@/lib/harness";
import antigravity from "@/assets/harness/antigravity.svg";
import claude from "@/assets/harness/claude.svg";
import codebuddy from "@/assets/harness/codebuddy.svg";
import codex from "@/assets/harness/codex.svg?raw";
import copilot from "@/assets/harness/copilot.svg?raw";
import dsh from "@/assets/harness/dsh.svg";
import gemini from "@/assets/harness/gemini.svg";
import grokbuild from "@/assets/harness/grokbuild.svg?raw";
import kimi from "@/assets/harness/kimi.svg?raw";
import opencode from "@/assets/harness/opencode.svg?raw";
import qoder from "@/assets/harness/qoder.svg?raw";
import workbuddy from "@/assets/harness/workbuddy.svg";
import zcode from "@/assets/harness/zcode.svg?raw";

/**
 * Harness marks = the vendor's real logo (Lobe Icons, MIT — see assets/harness/README.md), bare on a
 * transparent background: no tile, bloom, sheen or rim.
 *   - "color": a mark with brand colours, drawn as an <img> (cached raster, nothing to theme)
 *   - "tone":  a mark whose glyph is ink — inline SVG with `currentColor`, so it is dark in the light theme
 *              and near-white in the dark one (`--logo-ink`; dark capsules set it to their own text colour).
 *              Brand-coloured parts (kimi's dot, qoder's green) keep their colour.
 *   - "mono":  no published mark — the monogram letter in the brand colour, no tile
 * Inside the glass widget a faint halo keeps thin glyphs readable (`.ccp-mark`, index.css).
 */
type Mark =
  | { kind: "color"; src: string; pad?: number }
  | { kind: "tone"; svg: string; pad?: number }
  | { kind: "mono"; text: string; tint: string };

const MARKS: Record<Harness, Mark> = {
  claude: { kind: "color", src: claude },
  codex: { kind: "tone", svg: codex }, // the OpenAI knot, not the Codex app tile
  antigravity: { kind: "color", src: antigravity },
  kimi: { kind: "tone", svg: kimi },
  gemini: { kind: "color", src: gemini }, // the Gemini star, not the CLI terminal icon
  opencode: { kind: "tone", svg: opencode, pad: 0.1 },
  copilot: { kind: "tone", svg: copilot },
  qoder: { kind: "tone", svg: qoder },
  zcode: { kind: "tone", svg: zcode, pad: 0.08 },
  codebuddy: { kind: "color", src: codebuddy },
  codebuddy_ide: { kind: "color", src: codebuddy },
  workbuddy: { kind: "color", src: workbuddy },
  grokbuild: { kind: "tone", svg: grokbuild },
  mcode: { kind: "mono", text: "M", tint: "#e0603a" },
  pi: { kind: "mono", text: "π", tint: "var(--logo-ink)" },
  omp: { kind: "mono", text: "π", tint: "#b2477d" },
  dsh: { kind: "color", src: dsh },
  unknown: { kind: "mono", text: "?", tint: "var(--ink-3)" },
};

export function HarnessLogo({ harness, size = 24, className, title }: { harness: Harness | null | undefined; size?: number; className?: string; title?: string }) {
  const h = harness ?? "unknown";
  const m = MARKS[h] ?? MARKS.unknown;
  const pad = m.kind === "mono" ? 0 : (m.pad ?? 0.04) * size;
  const inner = size - pad * 2;
  const box: CSSProperties = { width: size, height: size };
  return (
    <span
      role="img"
      aria-label={title ?? harnessMeta(h).name}
      title={title}
      className={cn("ccp-mark relative inline-flex shrink-0 items-center justify-center", className)}
      style={box}
    >
      {m.kind === "color" ? (
        <img src={m.src} alt="" draggable={false} className="block select-none" style={{ width: inner, height: inner }} />
      ) : m.kind === "tone" ? (
        <span aria-hidden className="ccp-mark-svg block text-[var(--logo-ink)]" style={{ width: inner, height: inner }} dangerouslySetInnerHTML={{ __html: m.svg }} />
      ) : (
        <MonoLetter text={m.text} tint={m.tint} size={size} />
      )}
      {h === "omp" && <span className="absolute rounded-full" style={{ width: size * 0.16, height: size * 0.16, top: size * 0.08, right: size * 0.06, background: m.kind === "mono" ? m.tint : undefined }} />}
      {h === "codebuddy_ide" && size >= 18 && (
        <span className="absolute -right-[2px] -bottom-[2px] font-mono leading-none font-bold text-[#2EA99D]" style={{ fontSize: Math.max(5, size * 0.22) }}>
          IDE
        </span>
      )}
    </span>
  );
}

/** A coloured monogram letter, no tile (harnesses and platforms without a published mark). */
export function MonoLetter({ text, tint, size }: { text: string; tint: string; size: number }) {
  return (
    <span aria-hidden className="font-display leading-none font-bold" style={{ fontSize: size * 0.78, color: tint }}>
      {text}
    </span>
  );
}

/** Harness marks side by side (projects that use several): bare glyphs don't overlap well, so a small gap. */
export function HarnessStack({ harnesses, size = 16 }: { harnesses: Harness[]; size?: number }) {
  return (
    <span className="inline-flex items-center" style={{ gap: Math.max(2, size * 0.15) }}>
      {harnesses.map((h) => (
        <HarnessLogo key={h} harness={h} size={size} />
      ))}
    </span>
  );
}
