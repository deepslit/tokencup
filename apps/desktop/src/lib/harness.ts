import type { Harness } from "@tokencup/contract";
import { tierShade } from "./modelTier";

export interface HarnessMeta {
  id: Harness;
  name: string;
  /** Chart colour: brand-adjacent, readable on porcelain and slate. */
  color: string;
  short: string;
}

const m = (id: Harness, name: string, short: string, color: string): HarnessMeta => ({ id, name, short, color });

export const HARNESS: Record<Harness, HarnessMeta> = {
  claude: m("claude", "Claude Code", "Claude", "#d97757"),
  codex: m("codex", "Codex", "Codex", "#5a6bff"),
  antigravity: m("antigravity", "Antigravity", "Antigravity", "#c06fe6"),
  kimi: m("kimi", "Kimi Code", "Kimi", "#1783ff"),
  gemini: m("gemini", "Gemini CLI", "Gemini", "#8e6cf6"),
  opencode: m("opencode", "OpenCode", "OpenCode", "#8a929e"),
  copilot: m("copilot", "Copilot CLI", "Copilot", "#8957e5"),
  qoder: m("qoder", "Qoder", "Qoder", "#22c55e"),
  zcode: m("zcode", "ZCode", "ZCode", "#4f5d75"),
  codebuddy: m("codebuddy", "CodeBuddy Code", "CodeBuddy", "#6c4dff"),
  codebuddy_ide: m("codebuddy_ide", "CodeBuddy IDE", "CodeBuddy IDE", "#2ea99d"),
  workbuddy: m("workbuddy", "WorkBuddy", "WorkBuddy", "#0ec8a9"),
  grokbuild: m("grokbuild", "Grok Build", "Grok", "#2b2f36"),
  mcode: m("mcode", "MCode", "MCode", "#e0603a"),
  pi: m("pi", "Pi", "Pi", "#5c6370"),
  omp: m("omp", "Oh My Pi", "OMP", "#b2477d"),
  dsh: m("dsh", "DeepSeek Harness", "DSH", "#4d6bfe"),
  unknown: m("unknown", "Other", "Other", "#9aa3ae"),
};

/** Every harness in display order (for filters, settings, palettes). */
export const ALL_HARNESSES = Object.keys(HARNESS).filter((h) => h !== "unknown") as Harness[];

export const harnessMeta = (h: Harness | null | undefined): HarnessMeta => HARNESS[h ?? "unknown"] ?? HARNESS.unknown;

/** Stable colour for a model id (by family). Its Fast row gets a tint of the same colour. */
export const modelColor = (model: string) => tierShade(familyColor(model), model);

function familyColor(model: string): string {
  if (model.includes("opus")) return "#d97757";
  if (model.includes("sonnet")) return "#e9a07a";
  if (model.includes("haiku")) return "#f1c3a6";
  if (model.startsWith("gpt") || model.includes("codex")) return model.includes("mini") ? "#9fb0ff" : "#5a6bff";
  if (model.includes("gemini")) return model.includes("flash") ? "#b9a6fa" : "#8e6cf6";
  if (model.includes("kimi")) return model.includes("turbo") ? "#7db7ff" : "#1783ff";
  if (model.includes("glm")) return "#4f5d75";
  if (model.includes("deepseek")) return "#4d6bfe";
  if (model.includes("grok")) return "#6b7280";
  if (model.includes("qwen")) return "#7c5cff";
  return "#9aa3ae";
}

/** Colour ramp for quota usage. */
export function quotaColor(usedPct: number): string {
  if (usedPct >= 90) return "var(--bad)";
  if (usedPct >= 70) return "var(--accent)";
  if (usedPct >= 45) return "var(--warn)";
  return "var(--ink)";
}
