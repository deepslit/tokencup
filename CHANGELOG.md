# Release notes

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
