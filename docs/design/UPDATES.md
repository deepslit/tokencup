# Versions, releases and in-app updates

Status: approved 2026-12-14. Contract 0.31.0. Backend and UI B102.

## Goal
When a new version is published, every user hears about it once and can install it with one click. An update never
loses data, never interrupts work without asking, and can't be forged.

## Versions
- [SemVer](https://semver.org). While the major version is 0, a minor bump may change stored data or drop a feature,
  a patch bump only fixes.
- The version is set in one step by `pnpm release:version <x.y.z>`: workspace `Cargo.toml`, `Cargo.lock`,
  `tauri.conf.json`, every `package.json`. A test fails when they differ.
- `CHANGELOG.md` (English) and `CHANGELOG.zh-CN.md` hold one `## x.y.z - YYYY-MM-DD` section per release, written for
  users. Both are required, and the app shows the one in the user's language.
- A release is the git tag `v<x.y.z>` on `main`. Published tags and their files are never replaced. A bad release is
  fixed by a higher version.

## What the user sees
1. Tokencup checks once a day. When there is a newer version: one system notification for that version, a line in the
   tray menu, and a small entry in the sidebar that stays until the update is installed or skipped.
2. The entry opens a dialog: the version, what's new in the user's language, and "Update now", "Later",
   "Skip this version".
3. "Update now" downloads with progress, checks the signature, closes the app, installs and opens it again. Nothing is
   downloaded before this click.
4. Settings → About & updates: current version, last check, "Check now", a switch for the daily check (on by default),
   and a link to the release page. A manual check also finds a skipped version.
5. Where Tokencup can't install by itself, "Update now" becomes "Open download page". That is any copy that wasn't
   installed by our installer: a bare exe, a development build, a Linux package other than AppImage, a Mac app that
   isn't a `.app` bundle or that macOS runs from a read-only copy (App Translocation). See [Platforms](#platforms).

Later closes the dialog and nothing more: no second notification for the same version.

## Where updates come from
- Two sources, in this order. Each manifest names an installer on its own site. Drafts and prereleases never appear in
  either.
  1. GitHub: `https://github.com/deepslit/tokencup/releases/latest/download/latest.json`
  2. Gitee, for users who can't reach GitHub: `https://gitee.com/deepslit/tokencup/raw/master/latest.json`. The
     repository there holds only the manifest, a short README and the installers. A file Gitee can't hold (over
     100 MB, or past the 1 GB of all releases) stays on GitHub, and Gitee's manifest names its GitHub address.
- **Check:** the first source that answers with a valid manifest decides, also when it has nothing new. Each gets 10 s to
  connect and 15 s in total. Every check begins with GitHub. Gitee may lag behind: when it offers less than a newer
  version already found on GitHub, the known offer stays.
- **Download:** the source of the last successful check first (GitHub after a restart). The other one is used when connecting or reading fails, the
  HTTP status is an error, the content or the signature is wrong, or less than 1 MiB arrived in the first 20 s. The last
  source has no speed limit: it ends after 30 s without a connection or 60 s without a byte. Progress starts again
  from 0. The second source must offer exactly the version the user chose. If the first source offers another version
  by now, nothing is downloaded and the second one isn't asked.
- **Errors:** the one of the last source tried, except that a wrong signature from either source is always shown.
- **Release page:** the site that answered last, GitHub by default. With a Chinese UI it is Gitee when GitHub failed in
  the last attempt. The addresses are fixed in the app and never come from a manifest.
- The request carries nothing about the user: a fixed `User-Agent: tokencup-updater`, no version, no id, no cookies.
  The site that is asked sees the IP address, as with any download. The proxy rules are those of price and quota
  requests (`crates/net`).
- `latest.json` is Tauri's static format plus `notesByLanguage: { "en": "…", "zh-CN": "…" }`. Notes are shown as plain
  text with simple lists, never as HTML, and at most 20 KB of them are used.
- Trust: every installer is signed with the project's update key, and the app holds the public key. The signature also
  covers the version (`requireSignedVersion`), so a forged `latest.json` can't offer an old build as a new one. Plain
  HTTP is refused. Only a version higher than the running one counts.
- Without a public key in the build (forks, development) the whole feature is off and the settings card says so.

## Schedule and cost
- First check 60 s after start, then every 24 h plus up to 1 h of jitter. The last attempt is stored, so restarting
  does not check again. After a failure: 1 h, 4 h, then the daily rhythm. Failures stay silent except for a manual
  check.
- It runs with hidden windows too (the app lives in the tray), as one sleeping timer. It wakes at most once an hour to
  notice that the computer was asleep. Budget: no measurable idle CPU, and one request of a few KB per day.
- `get_update_status` answers from memory in < 1 ms.

## Installing safely
- Before the installer starts: stop the workers, finish the current write, checkpoint the database, release the
  single-instance lock. If the download or the check fails, the app goes on as before and says why.
- The installer runs per user, without administrator rights, with only a progress bar.
- **Database backup.** When a new version has to change the database layout, it first writes a copy next to it:
  `<name>.before-v<old layout>.bak`. It is written under a temporary name and renamed when complete. Only the newest
  copy is kept. A new or empty database gets none. If the disk is too full, Tokencup logs it and goes on: every layout
  step is a transaction and rolls back by itself.
- An older Tokencup never opens a database from a newer one. It tells the user to install the newer version and offers
  the download page.

## Contract 0.31.0
```ts
type UpdateState = "unavailable" | "idle" | "checking" | "available" | "downloading" | "installing";
type UpdateError = "network" | "signature" | "invalid" | "install" | "busy";
interface UpdateStatus {
  state: UpdateState;
  currentVersion: string;
  version?: string | null;         // the newer version, when there is one
  notes?: Record<string, string>;  // by language tag
  publishedMs?: number | null;
  skipped: boolean;                // the user skipped `version`
  canInstall: boolean;             // false: open the release page instead
  progress?: number | null;        // 0..1 while downloading, null when the size is unknown
  checkedMs?: number | null;       // last successful check
  error?: UpdateError | null;      // last manual check or install
}
```
Commands: `get_update_status`, `check_for_update`, `install_update { version }`, `skip_update { version }`,
`open_release_page`. Event: `update://changed` with `UpdateStatus`, progress at most 5 times per second.
Setting: `AppSettings.updateCheck?: boolean | null` (null = on).

`install_update` takes the version the user saw, and fails with `invalid` if another one is offered by now. The
commands belong to the main window only, not the widget.

## Publishing a release
| Step | Who | What |
|---|---|---|
| 1 | maintainer | `pnpm release:version 0.2.0`, write both changelogs, commit, merge |
| 2 | maintainer | push the tag `v0.2.0` |
| 3 | GitHub Actions (`release.yml`) | check versions and changelogs, run the tests, build and sign Windows, macOS and Linux, start each package once, create a **draft** release with every file, the signatures, `latest.json` and `SHA256SUMS` |
| 4 | maintainer | install the draft's installer, look at it, press **Publish** (a normal release, never a prerelease) |
| 5 | GitHub Actions (`mirror.yml`) | copy the published release to Gitee |

Users hear about the release only after step 4. `pnpm release:build` does step 3's Windows build on a local machine if
Actions is not available; macOS and Linux are built only by Actions.

**Mirror.** `pnpm release:mirror [vX.Y.Z]` does step 5 by hand. It checks `SHA256SUMS` and the signature of the published
files of every platform, creates the Gitee release, uploads each installer and update file (updates first), downloads
each again without a token and compares it. Only then does it write `latest.json` and the README, so clients never see
a version whose installer is missing. Running it again continues where it stopped. It never lowers the version and
never changes an installer that is already offered. The token comes from the secret `GITEE_TOKEN`; without it the
workflow only leaves a notice.

After publishing and reading back the new feed, the normal mirror run keeps packages for the three highest
stable GitHub versions, ordered numerically. Only recognized installers and update packages from older stable
versions are eligible. Each public Gitee download must match the size and SHA-256 of its GitHub asset before
cleanup. GitHub files, Gitee release records, tags, notes and other attachments remain untouched. Local mode
and retries of an older version never prune history.

**Keys.** `pnpm release:key` is run once by the maintainer. It asks for a password, writes the private key to a folder
outside the repository, and puts the public key into `tauri.conf.json`. The private key and its password go into the
repository secrets `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`. Keep a second copy offline:
**without this key no installed copy can ever be updated again**, and whoever has it can ship an update to everyone.

The update key is not a Windows code-signing certificate or an Apple Developer ID: SmartScreen still warns on the
first install, and macOS asks for **Open Anyway** ([INSTALL-macOS.md](../INSTALL-macOS.md)).

## Platforms
Status: Windows stable, macOS and Linux **preview** since 0.1.3. A preview is built, signed and started by the same
workflow as Windows, and ships in the same normal release: a prerelease would never reach the update feeds. The release
notes, the download site and the READMEs mark it as a preview. Nobody has used it day to day yet
([PLATFORMS.md](../PLATFORMS.md)).

| Platform | Downloads | Installs updates by itself | Update file | `latest.json` keys |
|---|---|---|---|---|
| Windows 10 / 11, x64 | `Tokencup_<v>_x64-setup.exe` | yes, the per-user installer runs passively | the installer | `windows-x86_64` |
| macOS, Apple silicon and Intel (preview) | `Tokencup_<v>_universal.dmg` | yes: the `.app` bundle is replaced in place and reopened. An administrator password when its folder isn't writable. Not a copy run from the disk image or translocated by macOS: moving it to Applications fixes both | `Tokencup_<v>_universal.app.tar.gz` | `darwin-aarch64`, `darwin-x86_64` |
| Linux, x86_64 (preview) | `Tokencup_<v>_amd64.AppImage`, `Tokencup_<v>_amd64.deb` | the AppImage only: the file is replaced. The deb opens the download page | the AppImage | `linux-x86_64` |

- One universal Mac build: one download for every Mac, and both darwin keys name the same file.
- Linux is built on Ubuntu 22.04, the oldest supported, for the oldest glibc. The AppImage needs FUSE 2
  ([INSTALL-linux.md](../INSTALL-linux.md)).
- Each copy learns its package type from a mark the bundler writes into the program. A copy that can't install looks
  up the Windows entry, which every manifest has, only for the notes.
- **Old clients.** Every released 0.1.x uses `tauri-plugin-updater` 2.14.1. An installed Windows copy looks up
  `windows-x86_64-nsis`, then `windows-x86_64`. The Windows entry keeps its exact shape and file name, and no
  `windows-*` key is ever added, so these copies update as before. Tested in `scripts/release/core.test.mjs` and
  `updates/tests.rs`.
- **Dry run.** `gh workflow run release.yml --ref <branch>` builds, tests and signs everything and keeps it as the
  workflow artifact `tokencup-release`, without a release.
