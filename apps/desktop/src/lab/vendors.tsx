import type { CSSProperties } from "react";
import { HarnessLogo } from "@/components/ui/HarnessLogo";

/**
 * Proposed vendor icon set (visual pass, 2026-12): Lobe Icons `@lobehub/icons-static-svg` 1.107.0, MIT
 * (https://github.com/lobehub/lobe-icons, © 2023 LobeHub), vendored in `assets/vendor/` with width / height /
 * style / title stripped. The marks are trademarks of their owners, used only to identify the vendor.
 *
 *   `<key>.svg`        mono glyph (fill = currentColor) → drawn as a CSS mask, so any colour works:
 *                      `--logo-ink` (theme ink) or the brand colour
 *   `<key>-color.svg`  brand colours, transparent background → <img>
 */
const FILES = import.meta.glob<string>("../assets/vendor/*.svg", { eager: true, query: "?url", import: "default" });
const url = (name: string): string | undefined => FILES[`../assets/vendor/${name}.svg`];

export type Status = "ok" | "wrong" | "missing" | "new";

export interface LabVendor {
  key: string;
  name: string;
  color: string;
  /** What Tokencup draws today. */
  now: string;
  status: Status;
  note?: string;
}

/** Harness enum + quota vendors (lib/accounts.ts VENDOR_META) + vendors users are likely to add next. */
export const LAB_VENDORS: LabVendor[] = [
  // ── harnesses whose mark is in question
  { key: "openai", name: "OpenAI / Codex", color: "#5a6bff", now: "Codex glyph", status: "wrong", note: "Codex 与 openai 账号都应用 OpenAI 花形标" },
  { key: "codex", name: "Codex (glyph)", color: "#5a6bff", now: "harness 用这个", status: "ok", note: "备选：保留给 Codex CLI 的小标" },
  { key: "claude", name: "Claude", color: "#d97757", now: "Claude 星芒", status: "ok" },
  { key: "anthropic", name: "Anthropic", color: "#d97757", now: "Claude 星芒", status: "ok", note: "A\\ 单色可作账号标" },
  { key: "google", name: "Google", color: "#4285f4", now: "Antigravity 标", status: "wrong", note: "Google 账号用 G；Antigravity harness 保持" },
  { key: "gemini", name: "Gemini", color: "#3186ff", now: "Gemini CLI 标", status: "ok" },
  { key: "kimi", name: "Kimi", color: "#1783ff", now: "Kimi 标", status: "ok" },
  { key: "moonshot", name: "Moonshot", color: "#16191e", now: "Kimi 标", status: "ok", note: "月之暗面单色标" },
  { key: "deepseek", name: "DeepSeek", color: "#4d6bfe", now: "DeepSeek 鲸鱼", status: "ok" },
  { key: "xai", name: "xAI / Grok", color: "#2b2f36", now: "Grok 标", status: "ok" },
  { key: "copilot", name: "GitHub Copilot", color: "#6e40c9", now: "Copilot 标", status: "ok" },
  { key: "qoder", name: "Qoder", color: "#2adb5c", now: "Qoder 标", status: "ok" },
  { key: "codebuddy", name: "CodeBuddy", color: "#6c5cff", now: "CodeBuddy 标", status: "ok" },
  // ── quota vendors drawn as a letter today
  { key: "zhipu", name: "智谱 GLM", color: "#3859ff", now: "字母 智", status: "missing" },
  { key: "zai", name: "Z.ai", color: "#2d2d2d", now: "字母（Z Code 用此标）", status: "missing", note: "GLM Coding Plan 国际版" },
  { key: "minimax", name: "MiniMax", color: "#e2425c", now: "字母 M", status: "missing" },
  { key: "mimo", name: "小米 MiMo", color: "#ff6900", now: "字母 小", status: "missing", note: "只有单色标，用品牌橙着色" },
  { key: "volcengine", name: "火山方舟", color: "#1664ff", now: "字母 火", status: "missing" },
  { key: "doubao", name: "豆包", color: "#1e37fc", now: "—", status: "new" },
  { key: "openrouter", name: "OpenRouter", color: "#6467f2", now: "字母 O", status: "missing" },
  { key: "stepfun", name: "StepFun", color: "#0a7cff", now: "字母 S", status: "missing" },
  { key: "siliconflow", name: "SiliconFlow", color: "#7c3aed", now: "字母 S", status: "missing" },
  { key: "ollama", name: "Ollama", color: "#222222", now: "字母 O", status: "missing" },
  // ── likely next (coding plans / harnesses), not in VENDOR_META yet
  { key: "qwen", name: "通义千问", color: "#615ced", now: "—", status: "new" },
  { key: "bailian", name: "阿里云百炼", color: "#ff6a00", now: "—", status: "new" },
  { key: "hunyuan", name: "腾讯混元", color: "#0055e9", now: "—", status: "new" },
  { key: "longcat", name: "LongCat", color: "#29e154", now: "—", status: "new" },
  { key: "modelscope", name: "ModelScope", color: "#624aff", now: "—", status: "new" },
  { key: "cursor", name: "Cursor", color: "#16191e", now: "—", status: "new" },
  { key: "trae", name: "Trae", color: "#ff4b3e", now: "—", status: "new" },
  { key: "kiro", name: "Kiro", color: "#9046ff", now: "—", status: "new" },
  { key: "mistral", name: "Mistral", color: "#fa520f", now: "—", status: "new" },
  { key: "perplexity", name: "Perplexity", color: "#22b8cd", now: "—", status: "new" },
  { key: "groq", name: "Groq", color: "#f55036", now: "—", status: "new" },
  { key: "bedrock", name: "AWS Bedrock", color: "#01a88d", now: "—", status: "new" },
  { key: "azure", name: "Azure", color: "#0078d4", now: "—", status: "new" },
];

export const hasColor = (key: string) => url(`${key}-color`) != null;

/**
 * One vendor mark from the proposed set.
 *  - "color": brand colours (falls back to the mono glyph in the brand colour when there is no colour file)
 *  - "ink":   mono glyph in the theme ink (`--logo-ink`)
 *  - "brand": mono glyph in the brand colour
 */
export function VendorIcon({ k, size = 20, variant = "color", color }: { k: string; size?: number; variant?: "color" | "ink" | "brand"; color?: string }) {
  const v = LAB_VENDORS.find((x) => x.key === k);
  const c = url(`${k}-color`);
  if (variant === "color" && c) {
    return <img src={c} alt={v?.name ?? k} draggable={false} className="block shrink-0 select-none" style={{ width: size, height: size }} />;
  }
  const mono = url(k) ?? c;
  if (!mono) return <span style={{ width: size, height: size }} className="inline-block shrink-0" />;
  const paint = variant === "ink" ? "var(--logo-ink)" : (color ?? v?.color ?? "var(--logo-ink)");
  const mask = `url("${mono}") center / contain no-repeat`;
  const style: CSSProperties = { width: size, height: size, background: readable(paint), WebkitMask: mask, mask };
  return <span role="img" aria-label={v?.name ?? k} className="inline-block shrink-0" style={style} />;
}

/** Near-black brand colours (Ollama, xAI, Cursor) vanish on dark: they take the theme ink instead. */
function readable(c: string): string {
  const m = /^#([0-9a-f]{6})$/i.exec(c);
  if (!m) return c;
  const [r, g, b] = [0, 2, 4].map((i) => parseInt(m[1].slice(i, i + 2), 16) / 255);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b < 0.2 ? "var(--logo-ink)" : c;
}

/** Vendor key → proposed mark for the lab widgets ("openai" = the OpenAI blossom, ink). */
export function LabMark({ vendor, size = 16 }: { vendor: string; size?: number }) {
  // kimi-color draws the K in black: keep today's tone mark (K in ink, blue dot)
  if (vendor === "kimi" || vendor === "moonshot") return <HarnessLogo harness="kimi" size={size} />;
  const k = vendor === "anthropic" ? "claude" : vendor;
  const inkOnly = k === "openai" || k === "xai" || k === "ollama" || k === "cursor";
  return <VendorIcon k={k} size={size} variant={inkOnly ? "ink" : "color"} />;
}
