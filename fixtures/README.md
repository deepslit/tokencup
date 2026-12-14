# fixtures

Small, **synthetic** session logs used by parser tests, one folder per harness
(`claude/`, `codex/`, `antigravity/`, `kimi/`).

Rules:
- Never copy real logs verbatim. Copy the *shape* of real lines, then replace
  prompts, outputs, file contents, paths, emails, account ids and tokens with
  fake values (`C:/work/demo-app`, `user@example.com`, `sk-test-...`).
- Keep each file small (< 50 lines) and name it after the case it covers,
  e.g. `claude/duplicate-message-id.jsonl`, `codex/rate-limits.jsonl`.
- Cover edge cases: duplicated message ids / streaming partials, truncated last
  line, file rewritten (shorter than cursor), subagent files, missing cwd,
  model switch mid-session, error responses.
