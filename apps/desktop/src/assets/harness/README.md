# Harness marks

SVG marks vendored from **Lobe Icons** `@lobehub/icons-static-svg` 1.107.0
(https://github.com/lobehub/lobe-icons, MIT License). Changes: `width/height/style/title` stripped.
Marks are drawn bare on a transparent background (no tile, 2026-12):
- ink glyphs use `currentColor` and are rendered inline so they follow the theme
  (codex, copilot, grokbuild, opencode, zcode, kimi's K, qoder's dark half);
- marks that shipped their own rounded tile had it removed: codebuddy and
  workbuddy (gradient tile dropped, the white glyph takes the brand gradient); workbuddy's decorative yellow
  blur went with its tile.

| File | Source icon |
|---|---|
| claude.svg | claude-color |
| codex.svg | openai (Codex is drawn with the OpenAI / ChatGPT knot, not the Codex app icon) |
| antigravity.svg | antigravity-color |
| kimi.svg | kimi-color |
| gemini.svg | gemini-color, unchanged (Gemini CLI is drawn with the Gemini four-point star, not the CLI's terminal icon) |
| qoder.svg | qoder-color |
| codebuddy.svg | codebuddy-color (also used for CodeBuddy IDE) |
| workbuddy.svg | workbuddy-color |
| dsh.svg | deepseek-color (DeepSeek Harness) |
| opencode.svg | opencode |
| copilot.svg | githubcopilot |
| zcode.svg | zai |
| grokbuild.svg | grok |

The logos themselves are trademarks of their respective owners and are used only to identify
which tool produced the usage. Pi, Oh My Pi and MCode have no mark here; Tokencup draws
monograms for them (`HarnessLogo.tsx`).
