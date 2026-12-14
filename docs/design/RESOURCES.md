# Harness resource usage (CPU / memory)

Status: approved (2026-12-05). Backend B19; UI by the frontend. Contract 0.8.1.
**Budget (product rule "performance first", AGENTS.md):**
- Tokencup's sampling cost ≤ 0.3 % CPU of one core while visible, and exactly 0 while nothing is shown.
- No database writes, no history.

## What the user sees
- Per harness: CPU and memory of the harness itself, plus a second figure for the commands it started (builds,
  shells, MCP servers, language servers), e.g. "Claude Code 1.2 % · 它跑的命令 35 %".
- A total "所有 harness 合计" line, plus Tokencup's own usage for transparency.
- Large widget: one line "agent 合计 CPU 38 % · 内存 2.1 GB" (module `resources`, hideable).
- Several windows or instances of one harness are merged into one row.

## Memory metric (B58, 2026-12-07)
"Memory" is the **private working set**: the pages only that process uses, resident in RAM. It is what Task Manager's
"内存" column and Activity Monitor's "Memory" column show, so Tokencup's figures match what the user checks there.
- Windows: `PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize` (Windows 10 1809+). Fallback on older systems:
  working set minus shareable pages, from `QueryWorkingSetEx` only if cheap, else `PrivateUsage`, marked as a fallback
  in code.
- macOS: `phys_footprint` (`proc_pid_rusage`, `RUSAGE_INFO_V2`).
- Linux: `Private_Clean + Private_Dirty` from `/proc/<pid>/smaps_rollup`; fallback RSS minus shared from `statm`.
- Never the plain working set / RSS: it counts shared pages once per process, so summing a process tree (Tokencup plus
  its WebView2 children, a harness plus its node workers) counts the same DLLs and shared memory many times. Before
  this rule, Tokencup showed 868 MB for itself while Task Manager said 99.7 MB.

## How (pull-based, cheap)
- No background thread. `get_resources` samples on demand:
  - returns the cached snapshot if it is < 5 s old;
  - otherwise refreshes CPU and memory of the **known PIDs only**.
- Process discovery: a full process-list scan at most every 30 s, and only during calls. Command lines are read
  only for new `node` / `bun` / `deno` / `python` PIDs, to tell Claude Code / Gemini CLI / others apart; cache per
  PID.
- Identification table (one place, unit-tested):
  - Claude Code: `node` + `@anthropic-ai/claude-code` / `claude` entry, or the native `claude` binary.
  - Claude desktop app: variant "Claude 桌面版".
  - Codex: `codex`.
  - Antigravity: `agy` / Antigravity app.
  - Kimi: `kimi`.
  - Gemini CLI: `node` + `@google/gemini-cli`.
  - OpenCode, Copilot CLI, Qoder, CodeBuddy … where identifiable.
- Children: descendants by parent PID, excluding processes that are themselves another harness.
- Percentages are of the whole machine (0–100, normalised by logical CPUs).
- When nobody calls for 60 s, drop the process table (memory back to baseline).
- Crate: `sysinfo` with only the refresh kinds needed: no disk, no network, no environment, no users.

## Not included
- Per-session split (would need per-process cwd matching; more cost).
- GPU, disk and network I/O.
- Remote or cloud agents.
