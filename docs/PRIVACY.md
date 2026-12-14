# Privacy

- **Local only.** Tokencup reads harness logs on your machine and stores derived numbers in a local SQLite file. No telemetry, no accounts, no cloud.
- **Multi-device sync (off by default).** When you turn it on and pair your own devices, each sends the others usage summaries only: daily totals by tool, model and project, session totals for 30 days (no titles or prompts), quota snapshots keyed by hashed account ids. Devices talk directly over your LAN (or a VPN such as Tailscale you add yourself), encrypted and authenticated with keys made at pairing; no Tokencup server is involved. Project names can be withheld (setting "同步项目名称"). Unpairing deletes that device's data on this side. Spec: `docs/design/MULTI-DEVICE.md`.
- **What is stored:** per-response token counts, model id, timestamps, cost, session id, working-directory path, git branch, tool names, the name of each command (not its arguments), paths of files the AI edited with line counts, a session title (first prompt, truncated). For projects where you turn on Git stats: commit hash, time, branch and subject line. Not stored in the database: prompt/response bodies, file contents, credentials.
- **Year review by your own agent (optional):** if you choose "Create the prompt" in Wrapped, Tokencup writes a digest file in its data folder with yearly totals and a sample of your own prompts (shortened, with keys, tokens and emails masked). It goes nowhere unless you give it to your agent. You can delete it on the last Wrapped page.
- **Credentials:** quota features reuse the login your harness already has (e.g. `~/.claude/.credentials.json`, `~/.codex/auth.json`). Tokencup reads them only to call that vendor's own usage endpoint, never stores or forwards them. Google logins (Antigravity, Gemini CLI) are the exception: their file is opened only to identify the account, and no Google token is ever sent anywhere. Their quota comes from Google's own `agy usage` command and local files. Official logins are queried automatically (each can be switched off).
- **API-key plans (MiMo, Kimi, GLM, MiniMax …):** if cc-switch is installed, Tokencup reads its provider list
  read-only (can be turned off). Keys you add yourself are saved in the OS credential store (Windows Credential
  Manager / macOS Keychain), not in Tokencup's files. Nothing is sent to these providers until you click **Sync**;
  after that their quotas refresh with the normal poll, and each can be switched off.
- **Unofficial endpoints:** some quota endpoints are not publicly documented and may change or be rate-limited. Offline sources (e.g. Codex `rate_limits` in session logs) are preferred when available.
- **Price tables:** once a day, and sooner when a new model shows up, Tokencup downloads a public price table whole (models.dev, else LiteLLM's table via jsDelivr or GitHub). It sends nothing about you or the models you use. Settings can turn this off; bundled prices, manual prices and family estimates still work. Spec: `docs/design/PRICES.md`.
- **Read-only:** Tokencup never modifies harness files or other apps' data.
- **Sharing:** Wrapped cards are rendered locally; project names can be hidden before export.

## App updates

Builds with the official update key ask GitHub for a small file with the latest version and release notes about once a day. Gitee is asked only when GitHub doesn't answer. The installer comes from the same site, or from the other one if that download fails. The site that is asked sees your IP address and nothing else about you: Tokencup sends no device ID, installed version, cookies or usage data. Turn off **Check daily for updates** in **Settings → About & updates** to check only when you choose. The installer downloads only after you select **Update now**.
