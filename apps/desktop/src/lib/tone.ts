/**
 * Brand colours that would collide once moved into one lightness band get their own hue step and lightness step,
 * so any two that can sit in one breakdown chart are told apart. Blues / violets alternate light and dark along
 * the hue (StepFun teal-light, 火山 azure-dark, Kimi sky-light, DeepSeek blue-dark, OpenAI indigo-light…); the
 * greys (Ollama, xAI / Grok, ZCode / GLM, Pi, OpenCode) are spread by lightness only.
 * Checked on the rendered colours (canvas sRGB → OKLab, both themes): the closest pair across families is
 * ΔE ≥ 0.079 for vendors, harnesses and models (raw colours: 0.015); the Google family (Gemini violet, Antigravity
 * orchid) ≥ 0.083 from every other colour and from each other.
 * Shades inside one family stay closer on purpose (Sonnet / Haiku 0.061, GPT / GPT mini 0.068).
 * Value: [oklch hue, lightness offset from the band].
 */
const HUE: Record<string, [number, number]> = {
  "#0a7cff": [196, 0.06], // StepFun
  "#1664ff": [224, -0.1], // 火山方舟
  "#1783ff": [240, 0.07], // Kimi
  "#7db7ff": [236, 0.15], // Kimi turbo
  "#4d6bfe": [264, -0.03], // DeepSeek / DSH
  "#5a6bff": [278, 0.05], // OpenAI / Codex / GPT
  "#9fb0ff": [276, 0.11], // GPT mini
  "#3859ff": [296, -0.09], // 智谱
  "#6467f2": [308, 0.14], // OpenRouter (vs Google violet)
  "#7c3aed": [328, -0.06], // SiliconFlow
  "#8957e5": [298, -0.05], // Copilot
  "#8e6cf6": [316, 0.04], // Gemini CLI / Gemini / Google (vs Codex indigo, Copilot violet)
  "#b9a6fa": [318, 0.15], // Gemini flash
  "#c06fe6": [338, 0.12], // Antigravity (Google orchid, lighter than Gemini)
  "#7c5cff": [296, -0.04], // Qwen
  "#6c4dff": [292, 0.14], // CodeBuddy
  "#ff6900": [68, 0.07], // 小米 MiMo (vs Claude orange)
  "#e0603a": [26, -0.07], // MCode (vs Claude orange)
  "#e2425c": [358, -0.02], // MiniMax (vs Claude orange)
  "#22c55e": [138, -0.06], // Qoder (vs WorkBuddy / CodeBuddy IDE teal)
  "#2ea99d": [196, -0.06], // CodeBuddy IDE
  "#0ec8a9": [172, 0.09], // WorkBuddy
  "#222": [260, -0.14], // Ollama
  "#2b2f36": [255, 0.13], // xAI / Grok Build
  "#4f5d75": [255, -0.14], // ZCode / GLM
  "#5c6370": [260, -0.05], // Pi
  "#8a929e": [255, 0.04], // OpenCode
  "#6b7280": [255, 0.04], // Grok model
};

/**
 * A brand colour moved into one lightness / chroma band per theme (CSS relative colour, resolved by the browser),
 * so vendors stop fighting each other (neon OpenAI blue vs muted Claude orange). The band comes from `--tone-l` /
 * `--tone-c` (styles/index.css, per theme). Shades of one family (Opus / Sonnet / Haiku) keep 60 % of their
 * lightness differences. Colliding hues are spread (HUE above). Non-hex values (CSS variables) pass through.
 */
export const tuned = (c: string): string => {
  // a tint of a brand colour (the Fast row of a model): tune the colour inside
  if (c.startsWith("color-mix(")) return c.replace(/#[0-9a-f]+/i, (hex) => tuned(hex));
  if (!c.startsWith("#")) return c;
  const spread = HUE[c.toLowerCase()];
  if (spread) return `oklch(from ${c} calc(var(--tone-l, 0.64) + ${spread[1]}) min(c, var(--tone-c, 0.15)) ${spread[0]})`;
  return `oklch(from ${c} calc(var(--tone-l, 0.64) + (l - 0.62) * 0.6) min(c, var(--tone-c, 0.15)) h)`;
};

/** Hue steps before / after the brand colour for the Google family's sparkle (below). */
const SPARKLE: Record<string, [number, number]> = {
  "#8e6cf6": [-46, 38], // Gemini violet: blue → violet → pink
  "#c06fe6": [-40, 30], // Antigravity orchid: violet → orchid → coral pink
};

/**
 * Google family sparkle (Gemini CLI, Gemini models, Google accounts, Antigravity): large areas (rings, tall bars) run
 * blue-violet → the brand colour → pink, after the colours of Gemini's sparkle (our own values, no Google marks).
 * Lines, dots and thin bars keep the solid colour (`tuned`), which is the middle stop. Same band as `tuned`, so it
 * follows the theme. Null for every other colour.
 */
export function sparkle(c: string): [string, string, string] | null {
  const k = c.toLowerCase();
  const s = SPARKLE[k];
  const h = HUE[k];
  if (!s || !h) return null;
  const at = (dh: number, dl: number) => `oklch(from ${c} calc(var(--tone-l, 0.64) + ${+(h[1] + dl).toFixed(3)}) min(c, var(--tone-c, 0.15)) ${h[0] + dh})`;
  return [at(s[0], -0.03), tuned(c), at(s[1], 0.03)];
}
