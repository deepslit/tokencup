# Vendor marks

SVG marks vendored from **Lobe Icons** `@lobehub/icons-static-svg` 1.107.0
(https://github.com/lobehub/lobe-icons, MIT License, © 2023 LobeHub). Changes: `width/height/style/title`
stripped; nothing else yet. `<key>.svg` = mono glyph (`currentColor`), `<key>-color.svg` = brand colours.

Shipped (2026-12, `components/ui/VendorMark.tsx` `LOBE_KEY`): openai, google-color, zhipu-color, minimax-color,
volcengine-color, openrouter, stepfun-color, siliconflow-color, ollama, deepseek-color, xai, mimo-color. The rest are
used by the dev-only `/lab`.

**MiMo** (Xiaomi MiMo, `xiaomimimo` in Lobe Icons): Xiaomi publishes no standalone MiMo symbol; its own favicon and
avatars use the stacked "Xiaomi / MiMo" wordmark, white on a black tile. `mimo.svg` is that wordmark from Lobe
Icons, unchanged (mono, `currentColor`). `mimo-color.svg` is Tokencup's own composition after the official favicon:
the same paths in white at 70 % scale, centred on a black rounded square (rx 5.5 / 24), identical in both themes —
the app draws this one. MiMo and Xiaomi are trademarks of Xiaomi.

| File key | Lobe icon |
|---|---|
| anthropic, claude, openai, codex, google, gemini, kimi, moonshot, deepseek, xai, zhipu, zai, minimax, volcengine, doubao, openrouter, stepfun, ollama, qwen, bailian, hunyuan, longcat, modelscope, qoder, codebuddy, cursor, trae, kiro, mistral, perplexity, groq, bedrock, azure | same name |
| mimo, mimo-color (tile composed here) | xiaomimimo |
| siliconflow | siliconcloud |
| copilot | githubcopilot |

The logos are trademarks of their respective owners and are used only to identify the vendor whose
quota or usage is shown. Some need a tone / no-tile
treatment before they ship (kimi, qoder, openrouter, cursor, codex, kiro, trae).
