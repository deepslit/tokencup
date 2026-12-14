# Multi-device sync (approved 2026-12-06)

For people who use coding agents on more than one machine. The common case is two machines on the same LAN whose IP
addresses change (DHCP). On Windows they resolve by name through its own name services (NetBIOS and mDNS), so no
third-party tool is required. The design must also work for macOS, Linux, WSL and headless servers.

Reference: token-monitor (Javis603/token-monitor, README "多设备同步", `docs/headless-agent.md`, `docs/API.md`).
Every device collects locally and uploads a **summary** to a hub (a widget acting as hub, a Node hub, a Cloudflare
Worker, or iCloud Drive files). Totals add across devices; quotas dedupe by hashed account key; a device's "today" /
"month" expire at its own local midnight. Tokencup keeps those ideas and drops the hub: devices talk peer to peer.

## Goals
- See usage, cost and quotas of all my machines in every Tokencup, with zero addresses to type on a home / office LAN.
- Windows, macOS and Linux desktops run the same app. Machines without a GUI (servers, WSL, SSH hosts) run a
  headless `tokencup agent`.
- Same budgets as the rest of Tokencup: idle CPU ≈ 0, no polling loops, read commands < 20 ms with peer data.

## Non-goals
- No server run by Tokencup or cloud account. No telemetry.
- Raw logs, prompts, file contents and credentials never leave the device.
- No remote control of another device and no writes to another device's files.

## 1. Device identity
- At first run each install creates `device_id` (random UUID) and an Ed25519 key pair.
  - The private key goes to the OS credential store (`keyring`: Windows Credential Manager, macOS Keychain, Linux
    Secret Service). A headless Linux without a Secret Service stores it in the Tokencup data dir with mode 0600.
- Display name: the host name (editable). `deviceKind`: desktop / laptop / server / wsl (best effort, local).

## 2. Discovery
Off until the user turns on 设置 → 多设备同步.
- **LAN, automatic:** mDNS / DNS-SD service `_tokencup._tcp.local.` with TXT `id`, `name`, `v` (protocol version),
  `fp` (short key fingerprint). Built in on all three platforms: Windows 10 1803+ resolves mDNS natively, macOS has
  Bonjour, Linux has Avahi. Tokencup uses a pure-Rust responder (`mdns-sd` crate), so no system daemon is required.
  IP changes do not matter: peers are found by `id`, and addresses are refreshed from announcements.
- **Manual address:** host name or IP plus port, for networks that block multicast (some office Wi-Fi, VPNs), and
  for **Tailscale / ZeroTier** names or addresses when the devices are not on the same LAN.
- **Later (P3), shared folder:** the same snapshot files written to a folder synced by OneDrive, iCloud Drive,
  Syncthing or a NAS share, for devices that never share a network. No listening socket in that mode.

## 3. Pairing (once per pair of devices)
- Device A shows a 6-digit code (valid 2 min). Device B picks A from the discovered list (or types its address) and
  enters the code.
- The code runs a PAKE (SPAKE2); its shared secret authenticates the exchange of both public keys. A wrong code fails
  without revealing anything; 5 failures lock pairing for 10 min.
- After pairing, every connection is a mutually authenticated encrypted channel (Noise `IK` via `snow`) pinned to
  the peer's public key. No certificate authority, no passwords stored.
- Unpair on either side deletes the peer's key and data; the other side sees the peer as "未配对" and stops sending.
- Headless: `tokencup pair` prints a code, or `tokencup pair <code> --to <address>` joins.

## 4. What is exchanged
A per-device **summary snapshot**, versioned, never raw events:
- daily rollups for the last 370 days (from P1, filled on first full sync): date (device local) × harness × model ×
  project, with tokens by kind, cost, requests, active minutes. Hourly rollups for the last 48 h for the overview
  chart;
- session summaries for the last 30 days: hashed session id, harness, project, model, start / end, tokens, cost (no
  titles, no prompts). Used for the cross-device sessions list and to detect double counting;
- quota snapshots (latest per account) and the plan-change log, keyed by `accountKey` hashes as today;
- the latest fetched price table (rows, `fetchedMs`, source; no usage), so offline peers price new models too
  (docs/design/PRICES.md rule 6, B96). Older peers ignore it;
- device meta: name, kind, time zone, app version, `generatedMs`, per-harness last-event time.
- **Project names:** shared by default between the user's own devices; a toggle "同步项目名称" sends hashed
  ids with no labels instead.
- **Incremental:** every rollup row carries a revision. After the first full sync a device sends only rows changed
  since the peer's last acknowledged revision. The payload is zstd-compressed (already a dependency).

## 5. When data moves
- Push on change: after a local ingest or quota update, debounced to at most once per 60 s per peer.
- On (re)connect: exchange revisions, send what the peer lacks.
- Nothing is sent while nothing changed. mDNS announcements follow the RFC's low default rate.
- The listening socket exists only while sync is on. It accepts private LAN ranges and the Tailscale CGNAT range
  (100.64.0.0/10) by default; "允许任何网络" is an explicit opt-in.
- First start of the listener triggers the OS firewall prompt (Windows / macOS). Tokencup explains it before turning
  sync on.

## 6. Merging
- Peer data lives in its own tables keyed by `device_id`, never mixed into local events. Read models union local and
  peer rollups.
- **Usage:** totals add across devices. If the same hashed session id appears on two devices (e.g. Windows Tokencup
  and a WSL agent both reading one log dir), it counts once and the UI warns once about overlapping sources.
- **Quotas:** one account = one card, whichever device fetched it; the newest `fetchedMs` wins. A device may skip its
  own poll of an account a peer refreshed within its cadence (P3, fewer API calls).
- **Subscriptions / payback:** usage of an account counts from every device. The login timeline stays per device
  (each device's own logins); attribution unions them.
- **Offline peer:** its last snapshot stays, marked "上次同步 X 前". Its today / month numbers expire at the peer's
  own local midnight / month start (its time zone is in the meta), as in token-monitor.
- Settings, budgets, labels, hidden / pinned accounts stay per device (P1). Syncing settings is a later option.

## 7. UI (frontend)
- 设置 → 多设备同步: on / off, this device's name, discovered devices with a 配对 button, paired devices with last
  sync time, data sent / received, unpair; manual address; "同步项目名称"; the firewall note.
- A device filter (全部设备 / 本机 / each device) on Overview, Projects, Sessions, Models and Payback; default 全部.
  Rows and charts can split by device.
- Widget: totals across devices by default; one setting for "仅本机".
- A device badge on session rows from other devices.

## 8. Headless agent (P2)
`tokencup agent` in `crates/cli`: runs the collectors, the store and sync, with no UI and no quota polling unless
enabled. For servers, WSL, SSH hosts and macOS / Linux machines without the app. Docs give Task Scheduler, launchd and
systemd user-service examples (restart always). Pairing from the terminal (§3).

## 9. Security and privacy
- Only paired devices receive anything, only the summaries in §4, over an authenticated encrypted channel.
- Rule change needed in AGENTS.md: "Tokencup is read-only towards the outside world" becomes "…except summaries sent
  to the user's own paired devices (docs/design/MULTI-DEVICE.md)". PRIVACY.md gains a section. Both are changed when
  P1 starts.
- Pairing secrets and private keys only in the OS credential store; never in the DB, settings or logs.

## 10. Performance budget
- Sync off: no socket, no mDNS, no cost.
- Sync on and idle: one listening socket, mDNS responder; 0 % CPU between announcements, no timers besides the
  debounce.
- Snapshot build is incremental from rollups (< 20 ms per push); first full sync < 2 s for a year of data.
- `get_overview` etc. with 3 peers stay < 20 ms (peer rollups cached and invalidated on receive).

## Phases
- **P1:** device identity, mDNS discovery, manual address, pairing, incremental summary exchange, merged read
  models, device filter, settings UI. Windows, macOS and Linux desktop.
- **P2:** headless `tokencup agent` (servers, WSL, SSH hosts), terminal pairing, service docs.
- **P3:** shared-folder transport, quota poll sharing, optional settings sync.

## Decisions (2026-12-06)
1. Project names are shared between paired devices by default (toggle "同步项目名称" sends hashes only).
2. The widget shows all devices by default (setting "仅本机").
