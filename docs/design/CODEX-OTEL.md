# Enhanced Codex CLI collection

Settings → Data sources → Enhanced Codex CLI collection. Off by default. Start a new Codex
process after switching. The main use case is an agent that calls `codex exec --ephemeral`.
Tokencup must be running. Calls made with `--ignore-user-config`, an unrelated `CODEX_HOME`,
an overriding policy, or while the receiver was absent may be missed. This cannot reconstruct
older calls that left no record.

## Local configuration

The main window switch manages the user-level `[otel]` section of `$CODEX_HOME/config.toml`
(default `~/.codex/config.toml`). The caller cannot supply a file or destination. The parent
directory must already exist. Windows profile directories can be junctions to local fixed drives.
On macOS and Linux a directory symlink is allowed if the current user owns both link and target
directory, and the directory has no group or other write bits.
Tokencup binds ownership to the resolved path, checks it again before replacing the file, and
aborts if the link changed. The file itself cannot be a symlink or reparse point.
Tokencup refuses invalid TOML, oversized files,
existing telemetry in user or profile tables, and known inherited telemetry conflicts.
It adds one OTLP/HTTP JSON exporter to IPv4 loopback with a random route. It explicitly disables
prompt, final answer, Guardian assessment and successful stream delta logging. It leaves the
model provider, authentication, analytics, metrics, agent scripts and project files alone.

The same-directory replacement checks for concurrent edits before committing. Only the
registration metadata and fingerprints go into local settings storage. Startup verifies
ownership without repairing the file. Disable removes the unchanged block byte-for-byte or
uses a TOML editor to preserve unrelated additions. A changed exporter destination is left
alone. If removal fails, the listener stops and the pending cleanup flag blocks reactivation
until the user retries. Disabling retains previously counted usage.

## Data and privacy

[Codex observability settings](https://developers.openai.com/codex/config-advanced#observability-and-telemetry)
cover the entire Codex process, including ordinary sessions. Logs can contain identity metadata,
tool information and snippets of output. Tokencup discards unrelated events, never logs the
payload and stores only usage, time, model, session ID and a deduplication hash. Existing
opt-in device sync uses the normal summaries.

Use only on a trusted personal computer. Managed settings and per-process overrides can change
where Codex exports. Loopback HTTP does not authenticate the receiving process. Other processes
with access to user settings may learn the route, and another program could bind the port after
exit. Disable before uninstalling or changing profiles.

## Accounting and performance

On Codex CLI 0.177.3 both HTTP streaming and WebSocket report `codex.sse_event` with
`event.kind = response.completed`. Only nonzero usage from a completed response is eligible.
The WebSocket warmup and tool totals are ignored. Cached input and cache writes are subtracted
from total input. Reasoning is a subset of output. The ordinary local price table applies.

This exporter omits a request ID and sets `timeUnixNano` to zero. Use the first available
nonzero event or observation timestamp, falling back to `event.timestamp`. Hash the original
timestamp, conversation ID, model and counters. Replaying the same export is idempotent.
Different responses with the same counts and distinct observation times remain distinct.
The native rollout takes priority over the entire telemetry session in one transaction, even
when read later. This avoids doubling ordinary sessions. A partial native log can undercount
a mixed session. Telemetry-only events carry no inferred project or title.

The [Claude receiver](CLAUDE-OTEL.md) and Codex share a single listener with separate paths,
queues and enablement. No polling. Codex batches can include many unrelated events, so its
body limit is 1 MiB. The target for local acknowledgement is under 5 ms on normal batches.
SQLite work is queued separately. Bounded queues, process exits and write failures can cause
gaps. The final switch releases the listener.

## Validation

Use synthetic fixtures for both routes. With a local stub Responses API and isolated Codex home,
run four concurrent ephemeral sessions and one ordinary session for each transport. Check that
the collector initially receives five sessions and that native sync leaves four telemetry
sessions and one native session. Confirm the original TOML bytes after disable.
