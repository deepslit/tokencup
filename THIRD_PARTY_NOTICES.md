# Third-party notices

Tokencup is MIT licensed. Parts of it are derived from the MIT-licensed
projects below. Each derived file carries a header naming its origin:

```rust
// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.
```

| Project | Used for | License |
|---|---|---|
| [cc-switch](https://github.com/farion1231/cc-switch) | Session-log parsers, cost calculation, model-id normalization, quota clients (`crates/collector`, `crates/pricing`, `crates/quota`) | MIT, Copyright (c) 2025 Jason Young |
| [Amicro](https://github.com/Subhan-code/Amicro--Micro-transitions-) | Motion presets and micro-interaction components (`apps/desktop/src`) | MIT, Copyright (c) 2026 SYED SUBHAN UDDIN |
| [remocn](https://github.com/Remocn/remocn) | Animation techniques ported from Remotion components (`apps/desktop/src`); the soft blur-in timing of the download site's headline and scroll reveals (`site/style.css`, `site/index.html`) | MIT, Copyright (c) 2026 Remocn |
| [Lobe Icons](https://github.com/lobehub/lobe-icons) (`@lobehub/icons-static-svg` 1.107.0) | Vendor and harness marks (`apps/desktop/src/assets/vendor/*.svg`, `apps/desktop/src/assets/harness/*.svg`); only `width` / `height` / `style` / `title` removed, `vendor/mimo-color.svg` assembled by Tokencup (the xiaomimimo paths in white at 70 % on a black rounded tile) | MIT, Copyright (c) 2023 LobeHub |
| [lucide-animated](https://github.com/pqoqubbw/icons) (commit 0f99209) | Animated icon components in the dev-only gallery (`apps/desktop/src/lab/anim-icons/*.tsx`, not in production builds); import path changed, `"use client"` removed | MIT, Copyright (c) 2024-2026 pqoqubbw |
| [Lucide](https://github.com/lucide-icons/lucide) | Icon paths used by lucide-animated, the `lucide-react` dependency, and the line icons inlined in the download site (`site/index.html`) | ISC, Copyright (c) 2026 Lucide Icons and Contributors; icons derived from Feather: MIT, Copyright (c) 2013-present Cole Bemis |

Vendor logos (Anthropic, OpenAI, Google, Xiaomi MiMo, …) are trademarks of their owners and are used only to identify
each vendor.

Not copied: Amicro's `DitherBook.tsx` (Apache-2.0 header) and anything referencing Skiper UI.

---

## MIT License text (applies to each MIT project above with its own copyright line)

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

---

## ISC License text (Lucide)

Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby
granted, provided that the above copyright notice and this permission notice appear in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS SOFTWARE INCLUDING ALL
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT,
INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN
AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR
PERFORMANCE OF THIS SOFTWARE.
