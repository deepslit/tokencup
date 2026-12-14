import type { Persona, RecapReport } from "@tokencup/contract";
import type { TFunction } from "i18next";
import { totalTokens } from "./format";

/** Persona title/description translated by id; unknown ids fall back to the backend's English text. */
export function personaText(p: Persona, t: TFunction): { title: string; description: string } {
  const key = `recap.personas.${p.id}`;
  return {
    title: t(`${key}.title`, { defaultValue: p.title }),
    description: t(`${key}.desc`, { defaultValue: p.description }),
  };
}

/**
 * Mirror of `TOKEN_EQUIVALENCES` in crates/insights/src/recap.rs (largest first),
 * so the equivalence can be localized instead of showing the backend's English string.
 */
const EQUIVALENCES: [number, string][] = [
  [1_400_000, "harryPotter"],
  [270_000, "threeBody"],
  [1_000, "wikipedia"],
];

export function tokenEquivalenceText(r: RecapReport, t: TFunction): string | null {
  const tokens = totalTokens(r.tokens);
  if (tokens <= 0) return null;
  for (const [size, key] of EQUIVALENCES) {
    if (tokens < size) continue;
    const count = tokens / size;
    const n = count < 10 ? count.toFixed(1) : Math.round(count).toLocaleString();
    return t(`recap.equiv.${key}`, { n });
  }
  return t("recap.equiv.tokens", { n: tokens });
}
