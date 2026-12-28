# Enhanced Claude CLI collection

Settings → Data sources → Enhanced Claude CLI collection. Off by default, local to this installation.
Use this for agents that run `claude -p --no-session-persistence`. Start a **new** CLI process after
changing the setting. A caller that ignores user settings or disables telemetry can still leave gaps.
There is no retroactive recovery for calls that left no record.

## Consent and ownership

Only the main window's explicit toggle can edit Claude user settings. No changes to agent scripts,
system environment, project settings, logs, login, proxy or API endpoint. The target is
`$CLAUDE_CONFIG_DIR/settings.json` or `~/.claude/settings.json`. The profile directory must already exist.
On Windows it can be a directory junction to a local fixed drive. On macOS and Linux it can be a
symlink if the current user owns both link and target directory, and the directory has no group
or other write bits. Tokencup binds ownership to the resolved path and checks the link again
before replacing the file. Changing the target during
a toggle aborts the write. The settings file itself cannot be a symlink or reparse point.
Tokencup refuses unreadable, oversized or ambiguous JSON and conflicts in user settings or
the environment it sees. Changes use a same-directory temporary file and a final content check before
atomic replacement. A new settings file can remain as an empty object after disabling.

Enabling binds a random IPv4 loopback port before publishing a random per-enablement path.
The local DB stores the port, profile and endpoint fingerprints, whether an env object already
existed and whether cleanup is pending. No profile backup, endpoint path or telemetry body goes into the DB or IPC.
Startup only reads and checks ownership. It never repairs settings or takes over an occupied port.
Turning off closes the listener and removes matching entries only. Other edits survive. If cleanup
fails, the saved cleanup flag blocks automatic restart until the user retries turning it off.
Earlier usage is retained.

## Privacy and limits

[Claude Code monitoring](https://code.claude.com/docs/en/monitoring-usage) exports batches of events.
The configured destination is loopback HTTP/JSON. Metrics, traces, prompt and reply text, raw bodies
and tool details are disabled. Claude can still send metadata such as email and organization ID.
The receiver discards those fields. The raw batch is transient. Existing opt-in device sync continues
to use the normal summaries.

Use on a trusted machine. The random route and Host check reject unsolicited submissions from
callers without the route. A process that can read the profile can learn the route. Loopback HTTP
does not authenticate the receiving process. When Tokencup exits, Claude settings stay in place.
A local process occupying the same port could receive events while Tokencup is absent.
Disable before uninstalling or changing profiles. Managed settings, a corporate collector, or the
launching agent's environment may override local settings. Avoid enabling on such systems.
An absent receiver cannot recover missed usage. Already running CLIs may retain their old settings.

## Counting and performance

Accept successful `api_request` events from `sdk` and `agent:*` calls with a session UUID, model,
recent timestamp and stable request ID (client request ID as fallback). Ignore failed, cancelled,
unidentified and background probe events. Split one-hour cache writes out of the total.
Tokencup uses the same local pricing and rollups as other history sources. There is no inferred
project, title or transcript for a telemetry-only session.

Retries reuse a hash of the request ID. A session has one winning source. The first native usage row
supersedes the entire telemetry session in the same transaction, including rollups. Existing
session import priorities still apply. Partial native transcripts can therefore undercount mixed
sessions. The existing collector uses message IDs while the exporter provides request IDs.
The UI marks telemetry-only sessions with OTel.

No polling or dedicated server process. The listener only accepts local POST requests, up to
16 concurrent connections, 128 admissions per second, 8 KiB headers, 256 KiB bodies and one
second per connection. A bounded 32-batch queue isolates SQLite from HTTP. The response budget
is 5 ms under normal local load. The worker batches writes for 150 ms after the first event and
uses normal usage cache invalidation. Acknowledgement means queued. Saturation, a crash or a write
failure can lose samples. Disabling or quitting allows up to 600 ms for queued writes to finish.
The status query reads cached state without file or database I/O.
