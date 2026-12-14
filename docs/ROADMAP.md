# Roadmap

| Milestone | Scope | Owner | Status |
|---|---|---|---|
| **M0 Scaffold** | Monorepo, Tauri shell, `crates/model` contract, docs, CI, license | maintainer | done |
| **M1 Data core** | B1 store · B2 pricing · B3 collector Claude+Codex · B4 collector Antigravity+Kimi · B5 quota | backend | in progress |
| **M1-UI** | Design system, main window pages on mock data, floating widget | frontend | in progress |
| **M2 App layer** | B6 insights · B7 Tauri shell (commands, watcher, tray, widget window, hotkey, notifications) · B8 CLI statusline · switch UI to real data | Codex + frontend | – |
| **M3 Delight** | B9 recap data (any window) · recap story UI + PNG export (year-end Wrapped skin) · subscription ROI by billing cycle · budgets & alerts · heatmap / rhythm · Ctrl+K palette | Codex + frontend | target 2026-12-20 |
| **M4 Release v0.1** | Final name, GitHub repo, signed installers (Win/mac/Linux), README media | maintainer | – |
| **M5 Multi-device** | P1 LAN discovery + pairing + summary sync + device filter · P2 headless `tokencup agent` · P3 shared-folder transport (docs/design/MULTI-DEVICE.md) | Codex + frontend | after design review |

Later: weekly recap notification (Monday morning) and monthly recap at cycle end, user-defined project grouping/aliases in Settings (for folders that are not git repos), Gemini CLI / OpenCode / Copilot collectors, optional local proxy for exact TTFT, i18n beyond zh/en.

## Known issues
- store: after `prune_events_older_than`, re-ingesting a pruned event id (e.g. an old log file re-parsed after a rewrite) adds it to `daily_rollups` again. Until fixed (tombstone table of pruned ids), B7 must not schedule pruning. Database size (2026-12-08): a heavy user's database reaches several hundred MB. About 30 % of it grows with requests: events, capture, request index. Cursors take about 16 % (~40 KB per file, kept for deleted files). History candidates take about 17 % (one-time import). Free pages take about 12 % (auto_vacuum off). Proposed: 400-day detail retention with permanent daily rollups, cursor slimming, candidate cleanup, incremental vacuum. **Decided 2026-12-08: no cleanup for now.** Nothing is deleted until that decision changes.
- pricing: DeepSeek Harness reports routed model ids such as `global:deepseek-flash`; `pricing` should strip the route prefix when looking up rates (keep the native id on the event). Until then those events are unpriced.
- collectors without real-data validation (B10–B12: Gemini, OpenCode, ZCode, Copilot, Grok Build, Qoder, CodeBuddy ×2, WorkBuddy, Pi, Oh My Pi, MCode, DeepSeek Harness): verified only against synthetic fixtures ported from cc-switch's parsers; ask users of those harnesses to compare with cc-switch before v0.1.
- Pi: a parent-session projection can overlap child usage if the child log appears after the projection was imported. Gemini rewinds keep already imported usage (sink is upsert-only).
- insights: a year `recap` takes ~0.8 s in release on 1 year × 300 events/day (target 0.3 s). It is user-triggered, so acceptable for M2. Fix: a store query that picks the longest session in SQL, and a narrower event read path for recap fields (follow-up task).
- cli: `crates/cli/src/db.rs` queries the store schema with its own SQL for speed (34 ms cold start). Any store migration must update it too; long term, move these fast paths into `tokencup-store` as read-only query functions.
