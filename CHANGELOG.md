# Release notes

## 0.1.15 - 2026-12-28

- Fixed a settings error when enabling enhanced Claude CLI or Codex CLI collection after moving the profile directory. Tokencup now supports Windows junctions to local fixed drives and macOS or Linux directory symlinks owned by you that point to your own directory with no group or other write access. The settings file itself must be a regular file.
- If you saw this error, retry the switch under Settings → Data sources and start a new CLI process. Both switches remain off by default.

## 0.1.14 - 2026-12-28

- When Tokencup starts at login, it now opens in the system tray. Usage collection and alerts keep running, and the dashboard loads when you open it.
- Search by model in Overview to see token totals for the selected period. Hover over an abbreviated total in a model table to see the exact count.
- Settings → Data sources now has separate switches for Claude CLI and Codex CLI sessions that leave no local log. Both are off by default. Each switch manages local telemetry settings in that CLI’s user configuration. Keep Tokencup running and start a new CLI process after switching. Native logs take priority to prevent double counting. Turn the switches off before uninstalling.

## 0.1.13 - 2026-12-25

- Fixed a Windows file watcher leak that could cause rising CPU and memory use during long sessions. Tokencup reuses watches across usage, live session and provider configuration refreshes, and reconnects when a directory is replaced.

## 0.1.12 - 2026-12-22

- Choose Beijing or another time zone under Settings → Appearance → Statistics time zone. Reports follow the system by default. Changing the zone preserves original records and quota reset times. Archived and synced daily totals keep their recorded dates.
- Overview quota cards keep the estimate and progress bar for the selected period and drop the weekly comparison with the provider total.
- Claude subscription checks use Anthropic’s usage API again. Tokencup may check the account with Anthropic when identity is unclear and ask the official Claude Code CLI to renew an expired or expiring login. Network checks can be turned off in Settings.
- Tokencup checks proxy settings separately for each Claude login. Invalid or conflicting settings, or a missing previously configured Claude proxy, pause checks even after a restart.
- Fixed Claude Max upgrades that could still appear as Pro. Tokencup preserves the earlier plan history and avoids unnecessary quota share recalculations when account details change.

## 0.1.11 - 2026-12-21

- Tokencup now checks official Claude quotas exclusively through Claude Code's /usage command. It still detects accounts, plans and billing dates locally and no longer calls Anthropic's usage or profile API directly.
- Quota checks require Claude Code 2.1.178 or later. If a check fails, Tokencup shows the error alongside the last successful reading when available. Automatic checks pause while windows are hidden and run at most once every five minutes per account.

## 0.1.10 - 2026-12-21

- Codex quota estimates now account for new input, cache reads and output by plan, model and mode. Tokencup uses the new calculation only when it performs better on historical data held out for validation. With limited data, it keeps the cost-based estimate.
- Fixed incorrect weights for the default mode and newly seen models. Tokencup recalculates quota shares from saved history in the background after you update. Recorded token counts and costs stay unchanged.

## 0.1.9 - 2026-12-20

- In Sessions and project details, switch between tasks and individual sessions. Expand a task to see the models, reasoning effort, request counts and estimated costs for the main session and each subagent.
- Project details show task and session counts for the selected period. Sort by time, cost or duration. When subagents run in parallel, task duration spans the earliest start to the latest finish.
- Overview, subscription usage, request lists and recaps load faster. Filtering requests by model and sorting sessions by cost or duration are also faster on large histories.

## 0.1.8 - 2026-12-20

- Fixed quota usage estimates across supported providers. A temporary zero or a refund followed by a rebound could count the same usage twice. Closely spaced resets could also hide new usage.
- Tokencup recalculates estimates from saved quota history in the background after the update. Five-hour and weekly windows are handled separately.

## 0.1.7 - 2026-12-20

- You can now select a hidden account in Overview to see its past usage and expand its billing history in Payback. Hidden accounts stay out of the widget and Payback totals.

## 0.1.6 - 2026-12-19

- Year in Review compares your coding tools and models, tells the stories behind your longest sessions, and includes illustrated Tokencup cards to share. Music is optional and remembers your choice.
- Follow scan progress while using the dashboard. The report reuses completed files after a restart and opens when its pages are ready. Large histories take less time to summarize.
- Added Gemini Helium pricing, including Antigravity effort levels. Price refreshes now check a fallback source for missing launch-day rates.

## 0.1.5 - 2026-12-17

- The dashboard has a new glass finish with the same layout. A subtle highlight follows the pointer along card edges and turns off with reduced motion.
- Weekly quota estimates stay visible while Tokencup recalculates rates after an upgrade. New usage counts at the last valid rates until the new ones are ready, even if you close and reopen the app.
- If a newer version comes out while the update dialog is open, clicking Update refreshes the version and release notes. Click again to install the new version.

## 0.1.4 - 2026-12-16

- Antigravity: a conversation copied from another one (a fork) no longer counts the original's usage a second time, and new long conversations show up within seconds instead of many minutes later. Tokencup also checks you are signed in before asking Antigravity for your quota, and says so when the Enterprise Gateway is on, instead of waiting on it.
- WorkBuddy's international edition (WorkBuddy AI Global) is now read, next to the China edition.
- ZCode subagent usage is added to the session that started it, instead of showing up as many small sessions. Records you already have are corrected in the background after the update.
- Model quota weights: a vendor ending a quota window early no longer throws off the estimate (this is why some models suddenly showed too little data), and hidden accounts no longer show up there. Two accounts with the same name are told apart.
- "Faster or slower than usual" now follows the time range you pick: it compares that range with the same length of time just before it.
- Shorter, plainer text across the app. Explanations written for testing are gone or moved into hover hints.

## 0.1.3 - 2026-12-16

- macOS and Linux previews. macOS (Apple silicon and Intel) and Linux (AppImage and deb) builds are now part of every release and update themselves, except the deb. They have only been tested on cloud machines so far, so please report anything that looks wrong. On a Mac, the first open needs **Open Anyway** in System Settings → Privacy & Security.
- Grok Build 2 usage shows up again. Grok moved its sessions to a new folder.
- Kimi Code shows the real model name instead of an internal alias.
- Pi's one-hour cache writes are priced correctly, and Oh My Pi replies are no longer counted twice. Records you already have for Kimi Code, Pi and Oh My Pi are corrected in the background after the update.
- Every command-line tool Tokencup supports is now checked each week against its newest release, so format changes are caught early.

## 0.1.2 - 2026-12-15

- Rereads after an update now finish even when Tokencup stays in the tray. They keep going slowly in the background with the window closed, using under 1% of one CPU core, and pause while your computer is busy.

## 0.1.1 - 2026-12-15

- Antigravity usage is recorded again. 0.1.0 could stop reading it while it reread older conversations; usage missed in that time is filled in after the update.
- New usage never waits for a reread after an update, for any tool, and every reread finishes.
- Request speeds are more accurate. Requests whose logs have no first-token time, such as Codex, count only when the reply is long, so the waiting time no longer drags the median down.
- Tokencup never creates or changes files in other apps' folders when it reads their databases, including when importing history from cc-switch or Token Monitor.
- OpenCode, ZCode and MCode usage shows up within seconds, not only after the tool has been quiet for a minute.
- Preparations for macOS and Linux: Mac shortcut symbols, the Linux tray shows today's cost, Linux keeps provider keys in the system keyring, and more.

## 0.1.0 - 2026-12-14

First public release.

- See Claude Code, Codex, Antigravity, Kimi Code and 13 other tools in one dashboard.
- Check when each account’s five-hour and weekly limits reset.
- Get a warning if you’re likely to run out before a reset.
- See how much of your weekly limit each project, session and model used.
- Keep an eye on usage while you work with the floating widget.
- Compare your subscription fee with the value of your usage.
- Look back on your coding year.
