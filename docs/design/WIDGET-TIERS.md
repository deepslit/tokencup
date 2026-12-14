# Floating widget: tiers and content

Status: approved direction (2026-12-05). UI by the frontend; window sizes and native menu by the
backend. Goal: each size shows **more**, not the same thing bigger. Glanceable, never in the way, cheap to render.

Revised 2026-12-05. The widget answers "how busy are my agents, and will my subscriptions last".
Only pinned + frequent subscriptions appear (docs/design/SUBSCRIPTIONS.md), at most 3, each reduced to its
two overview slots (SUBSCRIPTIONS.md, "Overview card").

| Tier | Window (logical px) | Content |
|---|---|---|
| **Mini** (`compact`) | 240 × 80 | **tok/s large** + "3 个在跑" · one row of up to 3 subscription chips (pinned + frequent, `get_quotas` order). Each chip is a **double ring** ("Rings" below) with the vendor mark in the middle. |
| **Standard** (`regular`) | 320 × 168 | tok/s + 10-minute sparkline · today's API-equivalent $ and vs yesterday · up to 3 frequent subscriptions, each one row with **both slots**: "5h 38% · 周 26%" (two thin bars), then reset / "2d8h 用完" |
| **Large** (`expanded`) | 380 × 360 | everything above · **now row**: the running session (else the latest finished): title · model · effort · context % (`contextTokens / contextWindow`) · cache countdown ("缓存 3:12", warning under 1 min) · turn duration; "+N 在跑" for the rest · **7-day stacked bars** by harness (`Overview.seriesByHarness`), hover a day to swap the big numbers to that day · "本月已回本 N 倍月费" |

**Forecast rule:** show "按现在速度 16:40 用完" only when `BurnForecast.hitsLimitAtMs` is set, i.e. the
window will run out before it resets. Otherwise show nothing: no "重置前用不完", no placeholder text.

## Rings (2026-12-06)
The rings should look clear and light. Modelled on token-monitor's dock ring (MIT; we take the visual rules, not
code):
- **Geometry:** 42 px chip. Outer ring = short slot (5h), inner ring = long slot (weekly). Round line caps; stroke
  3–4 px; a 2–3 px gap between the rings so both read as separate. No borders, no outer shadow at rest.
- **Fill = what is left** (a full ring is a fresh quota, like a battery). Starts at 12 o'clock, clockwise.
- **Colour:** the vendor colour at full strength for the fill. The track is the same colour at about 20 % alpha
  (not grey), which is what makes it look light and see-through on the glass card.
  - Below 20 % left, or the forecast runs out before reset: the fill turns red.
  - Stale / failed (`lastError` with an older good snapshot): fill opacity 0.35.
  - No data: track only.
- **Hover** (revised 2026-12-06: numbers inside a 26 px hole were unreadable). Nothing is ever written inside a
  ring; the vendor mark stays in the centre, and the ring gets a soft `drop-shadow` glow in the vendor colour.
  - Mini: hovering a chip swaps the left area (tok/s + 在跑) to that subscription while the pointer stays on the
    chips. The swap shows:
    - account name · 剩余;
    - "5h" and "周" stacked, numbers 20 px tabular in their ring's colour;
    - the reset ("5h ⟳1h47m") or "2d8h 用完".
  - Standard / Large: numbers sit beside the bars at ≥ 11 px.
  - No tooltip with vendor, plan or account.
- **Glass:** when the window has a native backdrop (`data-backdrop` other than `none`, set by the backend, B33), the
  card is a ~55 % tint × the opacity setting, with a 1 px hairline and a top rim highlight. Never use CSS
  `backdrop-filter`.
- **Motion:** the fill eases once when the value changes (≈400 ms); nothing loops.

## User choices
Available from the native right-click menu and from Settings → Widget:
- Size.
- Opacity: menu steps 100/90/80/70 %, or a slider in Settings. Applied in CSS to the card background only.
- Theme: follow app / light / dark.
- Always on top, click-through, hide in fullscreen apps.
- Modules: per size, see "Modules per size".

## Modules per size (0.15.0)
Each size has its own module set, stored in `WidgetSettings.hiddenModulesBySize` (hidden ids per size; null =
defaults). The old `hiddenModules` only ever applied to the expanded size; while `hiddenModulesBySize` is null it
is read as the expanded size's hidden list.

| Size | Modules it can show (default: all on) |
|---|---|
| `compact` | `speed` (tok/s), `sessions` ("3 个在跑"), `quota` (ring chips) |
| `regular` | `speed` (tok/s + sparkline), `cost` (today $ + vs yesterday), `quota` (two-slot rows) |
| `expanded` | `speed`, `cost`, `quota`, `sessions` (now row), `chart` (7-day bars), `resources` (agent CPU · memory line, 0.8.1) |

- Settings → 浮窗 → "显示的模块" edits the size selected above it and lists only that size's modules. Modules are
  edited there only; the native right-click menu stays short (size, toggles, open, settings, hide, quit).
- Regular shows local sessions with output recorded in the same 60 seconds as tok/s. It does not subscribe to the running session list. Compact and expanded show live status only with the sessions module enabled.
- At least one module stays on: the last one that is on cannot be switched off (disabled chip, tip
  "至少保留一个").
- **No blank board:** the window height follows the visible content. The widget measures its content and calls
  `fit_widget({ height })` when the visible modules or the content height change (ResizeObserver, debounced,
  never per frame). The size's height in the table above is the maximum; width stays fixed per size.

## Rules
- Tabular numbers. Long values shrink or truncate, never overlap: test `$1,234.56`, `1,234 tok/s`, `100%`.
- No animation while idle. Value changes animate once. Nothing re-renders per drag frame. Drag via
  `data-tauri-drag-region`.
- A session that starts waiting for the user pulses once (no looping). An ended session fades out after
  2 minutes (`LiveSession.endedMs`).
- Click a session row to open the main window on that session. Click a quota to open the Quotas page.
