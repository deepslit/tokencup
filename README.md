<div align="center">

<img src="assets/brand/tokencup.svg" width="88" alt="Tokencup logo">

# Tokencup

**Which project ate your weekly limit?**

See how much of your AI coding limits is left, what used it up, and whether the plan pays for itself.<br>
A desktop dashboard and floating widget for Claude Code, Codex, Antigravity, Kimi Code and 13 more tools.

English · [简体中文](README.zh-CN.md)

[Install](#install) · [Supported tools](#supported-tools) · [Privacy](#privacy) · [FAQ](#faq)

</div>

![Tokencup overview with the floating widget](docs/images/hero-en.webp)

<p align="center"><sub>All screenshots use sample data.</sub></p>

On a subscription, the number that matters is the limit. Your tools tell you that 70% of the week is gone, but not where it went. Tokencup reads the logs already on your machine and tells you.

## What you get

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

### And also

- **Keep your history.** Tokencup imports what cc-switch, Token Monitor, TokenTracker, codeburn, magpie and Claude-Code-Usage-Monitor recorded, and counts nothing twice.
- **All your machines, no server.** Pair your computers with a 6-digit code. They sync usage summaries directly over your own network, encrypted.
- **Spot a slow day.** Each model's speed is compared with its own past week.
- **See cost per commit and PR.** Optional, per project, off by default.
- **Light enough to leave on.** On one Windows PC it measured about 1% of one CPU core and 150 MB of memory, and 2–3% of a core with a dozen sessions writing at once. With the windows hidden and nothing new to read, CPU use is close to zero.

## Install

**Windows 10 / 11 (x64):** get the installer from [Releases](https://github.com/deepslit/tokencup/releases). It isn't code-signed yet, so Windows SmartScreen will warn you. If no release is listed yet, build from source.

**macOS and Linux:** there is no download yet. Automated tests build the app, start it and import sample data on both systems, but nobody has used it there day to day. Building from source and [reporting what breaks](https://github.com/deepslit/tokencup/issues) is a real help. [What is tested and what is known not to work](docs/PLATFORMS.md).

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

- **It stays on your machine.** No telemetry, no account, no cloud.
- **Replies and file contents are never stored.** Tokencup does keep each session's title (the start of your first prompt), its folder and git branch, the paths of files the AI edited and the names of commands it ran.
- **Other apps' files are never changed.** Tokencup only reads them.
- **Your logins go only to their own vendor**, to ask how much quota is left. Tokencup never uses your Google access: it opens that login file only to tell which account it is.
- **Downloads** include a public price table and a small daily check for new releases on GitHub. Gitee is asked only when GitHub doesn't answer; it sees your IP address and nothing else. You can turn off each in Settings. The installer downloads only when you choose **Update now**.

Details: [docs/PRIVACY.md](docs/PRIVACY.md).

## FAQ

**Why doesn't the percentage match my vendor's exactly?**<br>
Vendors publish only a total. Tokencup estimates how it splits across your work and shows the vendor's total next to its own estimate.

**I pay for a subscription. Why do I see dollars?**<br>
That is what the same usage would cost at API prices. You are not billed for it.

**Are there other good tools?**<br>
Yes. For reports in the terminal, try [ccusage](https://github.com/ryoppippi/ccusage). For limits in the macOS menu bar, try [CodexBar](https://github.com/steipete/CodexBar). Tokencup is for seeing where a limit went.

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
