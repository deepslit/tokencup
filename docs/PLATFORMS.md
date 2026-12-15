# Platforms

Tokencup was built and used on Windows first. This page says, for each system, what runs automatically, what still
needs a person in front of a real desktop, and what is known not to work.

State in December 2026: all runs below are green for 0.1.0. They use sample data on a machine without a user. Nobody has
used Tokencup on macOS or Linux day to day, and the rows marked "Needs a person" are still open.

## What runs automatically

| Where | Systems | What it does |
|---|---|---|
| `ci.yml`, every push and pull request | Windows, macOS (Apple silicon), Ubuntu 22.04 | Formatting, lints and all Rust tests |
| `platforms.yml`, pushes to `main` that touch code, or started by hand | macOS (Apple silicon and Intel), Ubuntu 22.04 and 24.04 | Builds the real packages and runs the smoke test on the packaged program |

The smoke test (`scripts/ci/smoke.mjs`) uses an empty home folder with made-up harness logs from `fixtures/`. It checks
that the app:

- starts, imports every made-up event with the right totals, and stays up for a quiet minute;
- does not run twice when it is started a second time;
- writes no errors to its log;
- ends when the system asks it to, with an intact database, and still has the data after the next start.

It also reports idle CPU and memory of the app and its web view, the windows it opened, and screenshots. These are for
reading, not pass or fail. Memory is the sum over all processes, and shared memory counts once per process, so the real
use is lower.

**When a run fails:** the job summary names the failed step or check and shows the end of its log. The packages, logs
and screenshots are attached to the run for 7 days. One failed check does not stop the others.

`node scripts/ci/smoke.mjs --self-test` tests the script itself on any system, without starting Tokencup.

## Windows

| | |
|---|---|
| Automatic | All Rust and frontend tests. The release workflow builds and checks the installer. |
| Needs a person | Installing and updating, tray, widget, sleep and wake, several screens with different scaling. |
| Known limits | None that are specific to Windows. |

## macOS

| | |
|---|---|
| Automatic | Everything in the two workflows above, for the app and the disk image. |
| Needs a person | Opening a **downloaded** copy (see the first limit). |
| | Menu bar icon in light and dark, its menu, and the cost next to it. |
| | Widget: transparent background, staying on top, all Spaces and full-screen apps, click-through and the keys that turn it off. |
| | Closing the window, opening it again from the Dock, Cmd+Q. |
| | The global shortcut, start at login, notifications. |
| | System questions: Keychain access for Claude's quota, access to Documents or Desktop when a project is there, local network for device sync. |
| | Quotas with Claude Code and Antigravity installed in different ways, with Tokencup opened from the Finder. |
| | CPU and memory over a working day. |
| Known limits | Packages are signed ad hoc, not with a Developer ID. A downloaded copy needs **Open Anyway** once ([INSTALL-macOS.md](INSTALL-macOS.md)). |
| | Programs opened from the Finder do not see variables set in the shell, such as `CODEX_HOME` or `CLAUDE_CONFIG_DIR`. |
| | With the Git option on and no Apple command line tools, macOS may offer to install them. |
| | Two users logged in at the same time: the second one's Tokencup has no protection against running twice. |

## Linux

| | |
|---|---|
| Automatic | Everything in the two workflows above, for the deb package and the AppImage, on a virtual X11 screen without a tray or a key store. |
| Needs a person | GNOME and KDE, each with Wayland and X11. |
| | Tray icon and menu on each desktop, and GNOME with and without the AppIndicator extension. |
| | Widget: transparency, staying on top, changing its size, click-through. |
| | Starting the AppImage by double click, and updating it. |
| | Start at login, notifications, the key store locked and unlocked. |
| | An NVIDIA card, where the web view is known to show a blank window on some systems. |
| | CPU and memory over a working day. |
| Known limits | Wayland: the global shortcut does not work, and the settings say so. Clear the shortcut to hide the notice. |
| | Wayland: the system decides where the widget goes and whether it stays on top. |
| | A click on the tray icon does not open the window. Today's cost is the first line of the tray menu, and next to the icon only where the desktop shows tray labels (KDE, GNOME with the AppIndicator extension). |
| | Without a tray, a closed window comes back by starting Tokencup again. Quitting needs the tray menu. |
| | Click-through can only be turned off in the tray menu or the settings, not by holding a key. |
| | Keys for manually added providers need a running, unlocked Secret Service (GNOME Keyring, KWallet). Without one they can't be saved, and the form says so. |
| | Proxy settings of the desktop are not used. The usual proxy variables are. |
| | Without a D-Bus session there is no protection against running twice. |
| | Background imports run at nice 10 and keep it while they write, because Linux doesn't let a thread lower it again. |
