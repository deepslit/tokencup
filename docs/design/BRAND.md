# Name and logo

Decided on 2026-12-12: the project is called **Tokencup** (it was ccpulse), with the "water level" logo.

## Name
- In running text and UI: `Tokencup`. In commands, files, packages and identifiers: `tokencup`.
- The name contains "token", so people may take it for a crypto project. Public pages always pair it with one line that
  says what it is: "See how much of your AI coding limits is left."
- Before the first public release: check trademark registers (only web, GitHub, npm, crates.io and domain lookups were
  done) and reserve the GitHub, npm and crates.io names.

## Logo
A cup seen from above: the rim is the limit, the coral liquid is what is left.
- Masters: `assets/brand/tokencup.svg`, and `tokencup-small.svg` for 32 px and below (thicker rim).
- `python assets/brand/build_icons.py` rebuilds every file in `apps/desktop/src-tauri/icons`. Never edit those by hand.
- Colours: tile `#1d1f24`, rim `#f4f1ec`, liquid `#f0643c`. Flat, no gradients.

## Data from the old name
Rule: **old data is used where it is, never moved, renamed or deleted.** A failed move of a large database is a worse
outcome than an old file name, and the previous build must still open the same data.

| Item | New install | When old data exists |
|---|---|---|
| Data directory | OS data dir + `dev.tokencup.app` | `dev.ccpulse.app` is used if it holds an app database and the new one holds none |
| Override variable | `TOKENCUP_DATA_DIR` | `CCPULSE_DATA_DIR` still works; the new one wins when both are set |
| Database | `tokencup.db` | `ccpulse.db` is used if `tokencup.db` is absent in that directory |
| Provider keys, device key | service `dev.tokencup.app` | Read new, then old. New values go to the new entry. Deleting removes both |
| Start with the system | entry `tokencup` | The app's own old `ccpulse` entry is removed whenever the setting is applied |
| UI preferences in the web view | `tokencup.*` keys | Old `ccpulse.*` keys are copied once |

The desktop app, the CLI and the Claude quota probe resolve the directory and database through one shared function.

Old and new builds may run at the same time only if they use different databases: the new build must not open a
database that a running old build has open for writing.

## Between devices
The LAN service name and the pairing labels change to the new name. No version was ever released, so there is no
compatibility mode: devices find each other again once both run the new build. Existing pairings stay valid, because
they are tied to device keys, which do not change.
