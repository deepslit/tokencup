<div align="center">

<img src="assets/brand/tokencup.svg" width="88" alt="Tokencup logo">

# Tokencup

**Which project ate your weekly limit?**

See how much of your AI coding limits is left, what used it up, and whether the plan pays for itself.<br>
A desktop dashboard and floating widget for Claude Code, Codex, Antigravity, Kimi Code and 13 more tools.

**12.8 MB Windows installer (v0.1.15) · 0.1% of one CPU core when idle · 30 days of usage in 8 ms**

[![MIT](https://img.shields.io/badge/license-MIT-f0643c)](LICENSE) ![Windows 10 / 11](https://img.shields.io/badge/Windows-10%20%2F%2011-3d8bff) ![macOS preview](https://img.shields.io/badge/macOS-preview-e8a33d?logo=apple) ![Linux preview](https://img.shields.io/badge/Linux-preview-e8a33d?logo=linux&logoColor=white) ![Rust](https://img.shields.io/badge/engine-Rust-1d1f24?logo=rust) ![Tauri 2](https://img.shields.io/badge/app-Tauri%202-1d1f24?logo=tauri)

English · [简体中文](README.zh-CN.md)

[Install](#install) · [Features](#everything-in-one-place) · [Performance](#performance) · [Supported tools](#supported-tools) · [Privacy](#privacy) · [FAQ](#faq)

</div>

![Tokencup overview with the floating widget](docs/images/hero-en.webp)

<p align="center"><sub>All screenshots use sample data.</sub></p>

On a subscription, the number that matters is the limit. Your tools tell you that 70% of the week is gone, but not where it went. Tokencup reads the logs already on your machine and tells you.

## Everything in one place

| Feature&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp; | What you get |
|:--|:--|
| **Usage and cost** | Cost, tokens, requests, cache hits and error rate. Today, 24 hours, 7 or 30 days or any dates, compared with the period before |
| **Projects** | Cost, tokens, trend and models for each project, across all your tools. Git worktrees count toward their repository, and you can merge, rename or hide projects |
| **Sessions** | Search by title, project or model. See a timeline, the tokens used, and how long the agent worked or waited for you |
| **Live activity** | Output speed, running sessions, context used, time left on the cache, and how much CPU and memory each tool takes |
| **Models** | Compare cost, output speed, time to first token, cache hits and error rate, and see whether a model is slower than last week |
| **Limits and balances** | 5-hour, weekly and per-model limits for several accounts, with reset countdowns, plus API-key plans and balances |
| **Budgets and alerts** | Daily and monthly budgets, and a notification when a limit runs low |
| **Prices** | A public price table, checked daily. Set your own prices for relays and private models |
| **Widget and tray** | Always on top, three sizes, adjustable opacity, click-through, a hotkey, and it hides over full-screen apps |
| **Terminal** | Today's cost and limits in Claude Code's status line, tmux or your prompt |
| **Several computers** | Pair with a 6-digit code. They sync summaries directly over your own network, encrypted, without a server |
| **Your earlier history** | Imports records from cc-switch, Token Monitor, TokenTracker, codeburn, magpie and Claude-Code-Usage-Monitor, and counts nothing twice |
| **Recaps** | A summary and share card for any day, week, month, quarter or year |
| **Looks** | Light and dark themes, three palettes, English and Chinese, and `Ctrl+K` to jump anywhere |

## Performance

A usage tracker runs all day next to your agents, so it should take almost nothing from them. The engine is written in Rust and reads only what your tools just added to their logs. The interface uses the web view built into Windows, so the installer doesn't bring its own browser.

The comparison below used Tokencup v0.1.0 on Windows. For current downloads, see [Releases](https://github.com/deepslit/tokencup/releases/latest).

![Tokencup next to four other trackers. Installer: Tokencup v0.1.0 8.7 MB, cc-switch 21.9, TokenTracker 84.0, Token Monitor 122.0, CodeBurn 129.8. Memory when idle: Tokencup 51 MB, cc-switch 60, Token Monitor 85, CodeBurn 150, TokenTracker 234. CPU when idle, share of one core: Tokencup 0.1%, Token Monitor 0.4%, cc-switch 1.3%, CodeBurn 1.6%, TokenTracker 11.5%. CPU while 12 sessions write: cc-switch 1.3%, reading every 10 minutes; CodeBurn 3.0%, every minute; Tokencup 3.1%, within 5 seconds; Token Monitor 9.1%, within seconds; TokenTracker 11.0%, every 5 minutes. Tokencup queries a 30-day overview in 8 ms and prints the status line in 29 ms.](docs/images/performance-en.webp)

We ran all five apps on the same machine with the same logs. Tokencup had the smallest installer and used the least CPU and memory when idle. While 12 sessions write at once, cc-switch uses less CPU and memory, but it reads new usage every 10 minutes; Tokencup shows it within 5 seconds. CodeBurn uses about the same CPU as Tokencup and reads every minute.

When you close both windows, the web view exits and Tokencup carries on from the tray.

<details>
<summary><b>All results and how we measured</b></summary>

| | Tokencup v0.1.0 | cc-switch | CodeBurn | Token Monitor | TokenTracker |
|---|--:|--:|--:|--:|--:|
| Installer, MB | **8.7** | 21.9 | 129.8 | 122.0 | 84.0 |
| Installed, MB | **26** | 57 | 427 | 365 | 313 |
| First import, CPU seconds | **10.4** | 11.1 | 35.2 | 11.4 | 70.9 |
| CPU when idle | **0.1%** | 1.3% | 1.6% | 0.4% | 11.5% |
| CPU while 12 sessions write | 3.1% | **1.3%** | 3.0% | 9.1% | 11.0% |
| New usage is read | within 5 s | every 10 min | every minute | within seconds | every 5 min |
| Memory when idle, MB | **51** | 60 | 150 | 85 | 234 |
| Memory while writing, MB | 82 | **56** | 137 | 197 | 209 |
| Highest memory, MB | **121** | 150 | 473 | 350 | 465 |

- **Machines:** three GitHub cloud machines with Windows Server 2025, an EPYC 9V74 and 4 threads, on 14 December 2026. The order of the apps was different on each one. The table shows the median.
- **Logs:** sample data with 230 sessions and 23,000 requests from Claude Code and Codex. The apps had 5 minutes to import them and 5 minutes of rest. Then 6 Claude Code and 6 Codex sessions each added a request every 5 seconds for 11 minutes.
- **Apps:** Tokencup 0.1.0, [cc-switch](https://github.com/farion1231/cc-switch/releases) 4.0.54, [CodeBurn](https://github.com/getagentseal/codeburn/releases) 0.9.28, [Token Monitor](https://github.com/Javis603/token-monitor/releases) 0.109.0, [TokenTracker](https://github.com/xiufengsun/TokenTracker/releases) 1.5.55, as installed, with default settings and the window they open on first start.
- **Numbers:** CPU is a share of one core and, like memory (private working set), includes every process the app starts. 1 MB = 1,048,576 bytes. How soon new usage is read comes from each app's source code.
- **Scope:** the projects do different things: cc-switch, for example, also switches providers. Newer versions may give other results.

The [script](scripts/bench/compare.ps1) and its [workflow](.github/workflows/compare.yml) are in this repository.

More figures for Tokencup alone, on Windows 10 with a Ryzen 7 9800X3D. A slower computer will take longer.

| Figure | How |
|---|---|
| 8 ms | 30-day overview, sample data, database query only, without drawing the page. `year_of_usage_performance` |
| 29 ms | Terminal status line, sample data, median of 11 runs, process start included. `year_of_usage_status_performance` |
| 1.7% of one core, 200 MB | One PC with real logs during a normal day, 11.4 hours, web view included, with a build from before the last CPU improvements |

The names in code style are benchmarks: `cargo test --release --workspace <name> -- --ignored --nocapture`.

</details>

## Where Tokencup goes further

### See what used up your limit

Next to the dollar cost, Tokencup shows the **share of your weekly limit** each project, session and model used: "this project took about 29% of my Claude week".

![Share of the weekly limit for each project](docs/images/projects-en.webp)

A dollar of one model can use up far more of your plan than a dollar of another. Tokencup learns those weights from your own usage and keeps Fast mode in its own row. These are estimates, so each one comes with its margin of error, and when there isn't enough data yet it says so.

### Know before you run out

Your 5-hour and weekly windows for every account sit in one place, with reset countdowns. If the current pace will empty a window before it resets, you see the time it runs out, and you can get a notification first.

![Remaining quota with a forecast, and how fast each model uses quota](docs/images/quota-en.webp)

### Keep an eye on it while you work

The floating widget stays on top in three sizes: live output speed, running sessions, what is left on each plan and today's cost. `Ctrl+Shift+U` shows or hides it. There is also a tray icon, and a [status line command](crates/cli/README.md) for your terminal.

![The floating widget in three sizes](docs/images/widget-en.webp)

### Find out if the plan pays off

Each billing cycle compares what you paid with what the same usage would cost at API prices.

![Payback for each billing cycle](docs/images/payback-en.webp)

### Look back on your year

Make a shareable card for any week, month or custom range. From December 1 to January 31, Vibecoding Wrapped turns your year into a story, with one of 16 coder types and a poster. You can hide amounts and project names before sharing.

![Four pages of Vibecoding Wrapped](docs/images/wrapped-en.webp)

## Install

Download v0.1.15 below or visit the [download page](https://tokencup.seekseed.site/#download) for available mirrors.

**Windows 10 / 11 (x64)** · [Download the installer](https://github.com/deepslit/tokencup/releases/download/v0.1.15/Tokencup_0.1.15_x64-setup.exe) (12.8 MB). Windows SmartScreen may warn you because the installer is not code-signed.

**macOS (Apple silicon and Intel, preview)** · [Download the universal .dmg](https://github.com/deepslit/tokencup/releases/download/v0.1.15/Tokencup_0.1.15_universal.dmg) (32.3 MB). The app is not notarized by Apple. See [Installing on macOS](docs/INSTALL-macOS.md) for first-launch instructions.

**Linux (x86_64, preview)** · [Download the AppImage](https://github.com/deepslit/tokencup/releases/download/v0.1.15/Tokencup_0.1.15_amd64.AppImage) (92.7 MB) or [get the .deb for Debian and Ubuntu](https://github.com/deepslit/tokencup/releases/download/v0.1.15/Tokencup_0.1.15_amd64.deb) (19.2 MB). The AppImage needs `libfuse2` and supports in-app updates. Update the .deb manually. See [Installing on Linux](docs/INSTALL-linux.md).

Preview means that the automated tests pass on these systems, but nobody has used Tokencup there day to day yet. [Reporting what breaks](https://github.com/deepslit/tokencup/issues) is a real help. [What is tested and what is known not to work](docs/PLATFORMS.md).

<details>
<summary><b>Build from source</b></summary>

You need stable Rust, Node 22.12+, pnpm 10 and the [Tauri prerequisites](https://tauri.app/start/prerequisites/).

```bash
git clone https://github.com/deepslit/tokencup.git
cd tokencup
pnpm install
pnpm tauri build
```

The installers end up in `target/release/bundle/`.

</details>

On first start Tokencup finds your tools, logins and older trackers by itself. There is no account to create.

## Supported tools

| | Tools |
|---|---|
| **Tested with real usage** | Claude Code, Codex, Antigravity, Kimi Code |
| **Tested with synthetic logs only** | Gemini CLI, OpenCode, GitHub Copilot CLI, Grok Build, Qoder, ZCode, CodeBuddy Code, CodeBuddy IDE, WorkBuddy, Pi, Oh My Pi, MCode (MiniMax), DeepSeek Harness |

If you use a tool from the second row, please [tell us](https://github.com/deepslit/tokencup/issues) whether the numbers look right.

**Limits and balances:** Claude, ChatGPT / Codex and Antigravity plans, plus API-key plans and balances from Kimi, GLM, MiniMax, MiMo, DeepSeek, OpenRouter, SiliconFlow and others. The share of your limit is available where the vendor reports a used percentage.

## Privacy

- **It stays on your machine.** Tokencup sends no usage telemetry to its developers. No account or cloud required.
- **Replies and file contents are never stored.** Tokencup does keep each session's title (the start of your first prompt), its folder and git branch, the paths of files the AI edited and the names of commands it ran.
- **Other apps' files are read-only by default.** The optional enhanced collection switches for [Claude](docs/design/CLAUDE-OTEL.md) and [Codex](docs/design/CODEX-OTEL.md) add or remove only Tokencup's local telemetry settings in each CLI's user configuration. Turn them off before uninstalling.
- **Claude Code** subscriptions are detected locally. Online checks use your login with Anthropic's OAuth usage API and may query its profile endpoint to resolve conflicting identities. Claude Code may run `/usage` to renew an expired login. Third-party use can carry account risk. Turn Claude off under quota network settings to keep discovery local.
- **Your logins go only to their own vendor**, to ask how much quota is left. Tokencup never uses your Google access: it opens that login file only to tell which account it is.
- **Downloads** include a public price table and a small daily check for new releases on GitHub. Gitee is asked only when GitHub doesn't answer; it sees your IP address and nothing else. You can turn off each in Settings. The installer downloads only when you choose **Update now**.

Details: [docs/PRIVACY.md](docs/PRIVACY.md).

## FAQ

**Why doesn't the percentage match my vendor's exactly?**<br>
Vendors publish only a total. Tokencup estimates how it splits across your work and shows the vendor's total next to its own estimate.

**I pay for a subscription. Why do I see dollars?**<br>
That is what the same usage would cost at API prices. You are not billed for it.

## Contributing

```bash
pnpm dev                  # interface only, with sample data
pnpm tauri dev            # full app
cargo test --workspace
```

Start with [CONTRIBUTING.md](CONTRIBUTING.md) and [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Credits

Tokencup includes MIT-licensed code from [cc-switch](https://github.com/farion1231/cc-switch) and other projects, listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). It is not affiliated with Anthropic, OpenAI, Google or any other vendor named here.

[MIT](LICENSE)
