#![allow(clippy::collapsible_if, clippy::too_many_arguments)]
//! Cross-tool multi-agent integration tests for TC-006-B:
//! - Unified fixed accounting sample (`R=$6, A=$3, B=$1, S=$7, U=unpriced` -> 5 req, $17 known, 1 unpriced)
//!   across Topology 1 (independent sub-sessions) and Topology 2 (same-session agent breakdown).
//! - Real collector end-to-end tests for Claude Code, OpenCode, Kimi Code, ZCode, and Gemini CLI.
//! - Conservative standalone fallback verification for non-grouped harnesses.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use rusqlite::Connection;
use serde_json::json;
use tempfile::{Builder, TempDir};
use tokencup_collector::claude::ClaudeSource;
use tokencup_collector::gemini::GeminiSource;
use tokencup_collector::kimi::KimiSource;
use tokencup_collector::opencode::OpenCodeSource;
use tokencup_collector::zcode::ZCodeSource;
use tokencup_insights::{overview, project, projects, sessions, settings, Ctx};
use tokencup_model::{
    Harness, RequestCapture, SessionMeta, SessionQuery, SessionSort, TimeRange, TokenCounts,
    UsageEvent, UsageSink,
};
use tokencup_pricing::PriceTable;
use tokencup_store::{sync_live_source, Store};

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-6,
        "expected {expected:.6}, got {actual:.6}"
    );
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn new_workspace_tmp() -> TempDir {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root().join("target"))
        .join("test-workspaces");
    fs::create_dir_all(&base).expect("ensure non-tmp base dir");
    Builder::new()
        .prefix("tokencup-xtool-")
        .tempdir_in(base)
        .expect("create non-tmp tempdir")
}

fn open_priced_store() -> Store {
    let mut store = Store::open_in_memory().expect("open store in memory");
    store.set_pricer(Arc::new(PriceTable::bundled()));
    store
}

fn test_range() -> TimeRange {
    let from_ms = Utc
        .with_ymd_and_hms(2026, 12, 1, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    let to_ms = Utc
        .with_ymd_and_hms(2026, 12, 31, 0, 0, 0)
        .unwrap()
        .timestamp_millis();
    TimeRange { from_ms, to_ms }
}

fn ts_ms(day: u32, hour: u32, min: u32, sec: u32) -> i64 {
    Utc.with_ymd_and_hms(2026, 12, day, hour, min, sec)
        .unwrap()
        .timestamp_millis()
}

/// Exact `gpt-5.4` token counts (below the 272k context tier) for deterministic USD costs:
///   input  = $2.50 / 1M
///   output = $15.00 / 1M
/// - $1.00: input=40_000 ($0.10) + output=60_000 ($0.90)
/// - $3.00: input=120_000 ($0.30) + output=180_000 ($2.70)
/// - $6.00: input=120_000 ($0.30) + output=380_000 ($5.70)
/// - $7.00: input=40_000 ($0.10) + output=460_000 ($6.90)
fn gpt54_tokens_for_usd(usd: u64) -> (u64, u64) {
    match usd {
        1 => (40_000, 60_000),
        3 => (120_000, 180_000),
        6 => (120_000, 380_000),
        7 => (40_000, 460_000),
        other => panic!("unsupported helper USD amount {other}"),
    }
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    if path.extension().is_some_and(|ext| ext == "jsonl") && !content.ends_with('\n') {
        let mut owned = content.to_owned();
        owned.push('\n');
        fs::write(path, owned).expect("write jsonl fixture file");
    } else {
        fs::write(path, content).expect("write fixture file");
    }
}

fn claude_jsonl_line(
    uuid: &str,
    session_id: &str,
    cwd: &str,
    timestamp: &str,
    model: &str,
    input_tokens: u64,
    output_tokens: u64,
    is_sidechain: bool,
    agent_id: Option<&str>,
) -> String {
    let mut obj = json!({
        "type": "assistant",
        "uuid": uuid,
        "sessionId": session_id,
        "cwd": cwd,
        "gitBranch": "main",
        "timestamp": timestamp,
        "isSidechain": is_sidechain,
        "message": {
            "id": format!("msg-{uuid}"),
            "model": model,
            "role": "assistant",
            "usage": {
                "input_tokens": input_tokens,
                "output_tokens": output_tokens,
            }
        }
    });
    if let Some(agent_id) = agent_id {
        obj["agentId"] = json!(agent_id);
    }
    obj.to_string()
}

fn claude_user_line(
    uuid: &str,
    session_id: &str,
    cwd: &str,
    timestamp: &str,
    text: &str,
) -> String {
    json!({
        "type": "user",
        "uuid": uuid,
        "sessionId": session_id,
        "cwd": cwd,
        "gitBranch": "main",
        "timestamp": timestamp,
        "message": {
            "role": "user",
            "content": text,
        }
    })
    .to_string()
}

/// Unified accounting sample (`R=$6, A=$3, B=$1, S=$7, U=unpriced`):
/// - Total = 5 requests, $17.00 known estimate, 1 unpriced (unpriced != $0)
/// - Verified end-to-end across BOTH Topology 1 (OpenCode) and Topology 2 (Claude Code)
///   with zero double-counting between overview, project, raw sessions, and grouped sessions.
#[test]
fn unified_accounting_sample_topology1_and_topology2_reconcile_without_double_counting() {
    let tmp = new_workspace_tmp();
    let proj_dir = tmp.path().join("unified-proj");
    fs::create_dir_all(&proj_dir).unwrap();
    let cwd = proj_dir.to_string_lossy().to_string();
    let range = test_range();

    let (r_in, r_out) = gpt54_tokens_for_usd(6);
    let (a_in, a_out) = gpt54_tokens_for_usd(3);
    let (b_in, b_out) = gpt54_tokens_for_usd(1);
    let (s_in, s_out) = gpt54_tokens_for_usd(7);

    // -------------------------------------------------------------------------
    // Topology 1: OpenCode (independent sub-sessions via parent_id)
    // -------------------------------------------------------------------------
    {
        let oc_root = tmp.path().join("opencode-unified");
        fs::create_dir_all(&oc_root).unwrap();
        let source = OpenCodeSource::new(&oc_root);
        let conn = Connection::open(oc_root.join("opencode.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (
                id TEXT PRIMARY KEY,
                project_id TEXT,
                title TEXT,
                directory TEXT,
                time_created INTEGER,
                time_updated INTEGER,
                parent_id TEXT,
                agent TEXT
             );
             CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                time_created INTEGER,
                time_updated INTEGER,
                data TEXT
             );",
        )
        .unwrap();

        let t0 = ts_ms(10, 10, 0, 0);
        conn.execute(
            "INSERT INTO session VALUES (?1,'proj-u','Build sample',?2,?3,?4,?5,?6)",
            rusqlite::params![
                "oc-r",
                &cwd,
                t0,
                t0 + 1000,
                Option::<String>::None,
                Option::<String>::None
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES (?1,'proj-u','Build sample',NULL,?2,?3,?4,?5)",
            rusqlite::params!["oc-a", t0 + 1000, t0 + 2000, Some("oc-r"), Some("explorer")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES (?1,'proj-u','Build sample',NULL,?2,?3,?4,?5)",
            rusqlite::params!["oc-b", t0 + 2000, t0 + 3000, Some("oc-r"), Some("reviewer")],
        )
        .unwrap();
        // Same title & same directory, independent root S ($7)
        conn.execute(
            "INSERT INTO session VALUES (?1,'proj-u','Build sample',?2,?3,?4,NULL,NULL)",
            rusqlite::params!["oc-s", &cwd, t0 + 4000, t0 + 5000],
        )
        .unwrap();
        // Standalone unpriced session U
        conn.execute(
            "INSERT INTO session VALUES (?1,'proj-u','Unpriced audit',?2,?3,?4,NULL,NULL)",
            rusqlite::params!["oc-u", &cwd, t0 + 6000, t0 + 7000],
        )
        .unwrap();

        let insert_msg = |id: &str, sid: &str, model: &str, inp: u64, out: u64, ts: i64| {
            let data = json!({
                "role": "assistant",
                "modelID": model,
                "tokens": { "input": inp, "output": out },
                "time": { "created": ts, "completed": ts + 500 }
            })
            .to_string();
            conn.execute(
                "INSERT INTO message VALUES (?1,?2,?3,?4,?5)",
                rusqlite::params![id, sid, ts, ts + 500, data],
            )
            .unwrap();
        };
        insert_msg("m-r", "oc-r", "gpt-5.4", r_in, r_out, t0);
        insert_msg("m-a", "oc-a", "gpt-5.4", a_in, a_out, t0 + 1000);
        insert_msg("m-b", "oc-b", "gpt-5.4", b_in, b_out, t0 + 2000);
        insert_msg("m-s", "oc-s", "gpt-5.4", s_in, s_out, t0 + 4000);
        insert_msg("m-u", "oc-u", "codex-auto-review", 10_000, 5_000, t0 + 6000);
        drop(conn);

        let mut store = open_priced_store();
        let stats = sync_live_source(&mut store, &source).expect("sync opencode unified");
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        assert_eq!(stats.events_inserted, 5);

        let loaded = settings::load(&store).unwrap();
        let ctx = Ctx {
            store: &store,
            now_ms: range.to_ms,
            settings: &loaded,
        };

        let ov = overview(&ctx, range).unwrap();
        assert_eq!(ov.requests, 5);
        close(ov.cost_usd, 17.0);
        assert_eq!(ov.unpriced_requests, Some(1));

        let projs = projects(&ctx, range).unwrap();
        assert_eq!(projs.len(), 1);
        let proj = project(&ctx, &projs[0].id, range)
            .unwrap()
            .expect("project summary");
        assert_eq!(proj.requests, 5);
        close(proj.cost_usd, 17.0);
        assert_eq!(proj.unpriced_requests, Some(1));

        let raw = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                project_id: Some(projs[0].id.clone()),
                sort: Some(SessionSort::Cost),
                group_by_task: Some(false),
                limit: 50,
                offset: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(raw.len(), 5);
        assert_eq!(raw.iter().map(|s| s.requests).sum::<u64>(), 5);
        let raw_known: f64 = raw.iter().map(|s| s.cost_usd).sum();
        close(raw_known, 17.0);
        assert_eq!(
            raw.iter()
                .map(|s| s.unpriced_requests.unwrap_or(0))
                .sum::<u64>(),
            1
        );

        let grouped = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                project_id: Some(projs[0].id.clone()),
                sort: Some(SessionSort::Cost),
                group_by_task: Some(true),
                limit: 50,
                offset: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(grouped.len(), 3);
        let grouped_reqs: u64 = grouped.iter().map(|s| s.requests).sum();
        let grouped_known: f64 = grouped.iter().map(|s| s.cost_usd).sum();
        let grouped_unpriced: u64 = grouped
            .iter()
            .map(|s| s.unpriced_requests.unwrap_or(0))
            .sum();
        assert_eq!(grouped_reqs, 5);
        close(grouped_known, 17.0);
        assert_eq!(grouped_unpriced, 1);

        let row_r = grouped
            .iter()
            .find(|s| s.session_id == "oc-r")
            .expect("grouped R");
        assert_eq!(row_r.requests, 3);
        close(row_r.cost_usd, 10.0);
        assert_eq!(row_r.unpriced_requests.unwrap_or(0), 0);
        assert_eq!(row_r.child_count, Some(2));
        let children = row_r.children.as_ref().expect("R children");
        assert_eq!(children.len(), 2);

        let row_s = grouped
            .iter()
            .find(|s| s.session_id == "oc-s")
            .expect("standalone S");
        assert_eq!(row_s.requests, 1);
        close(row_s.cost_usd, 7.0);
        assert_eq!(row_s.child_count, None);

        let row_u = grouped
            .iter()
            .find(|s| s.session_id == "oc-u")
            .expect("standalone U");
        assert_eq!(row_u.requests, 1);
        close(row_u.cost_usd, 0.0);
        assert_eq!(row_u.unpriced_requests, Some(1));
    }

    // -------------------------------------------------------------------------
    // Topology 2: Claude Code (same-session agent_breakdown, zero overlap)
    // -------------------------------------------------------------------------
    {
        let claude_root = tmp.path().join("claude-unified");
        let slug = claude_root.join("projects/unified-slug");

        // Root session R ($6)
        write_file(
            &slug.join("cc-r.jsonl"),
            &[
                claude_user_line("u-r", "cc-r", &cwd, "2026-12-10T10:00:00Z", "Build sample"),
                claude_jsonl_line(
                    "a-r",
                    "cc-r",
                    &cwd,
                    "2026-12-10T10:00:05Z",
                    "gpt-5.4",
                    r_in,
                    r_out,
                    false,
                    None,
                ),
            ]
            .join("\n"),
        );
        // Subagent A ($3) inside cc-r/subagents/
        write_file(
            &slug.join("cc-r/subagents/agent-a1.jsonl"),
            &claude_jsonl_line(
                "a-a",
                "cc-r",
                &cwd,
                "2026-12-10T10:01:00Z",
                "gpt-5.4",
                a_in,
                a_out,
                true,
                Some("a1"),
            ),
        );
        write_file(
            &slug.join("cc-r/subagents/agent-a1.meta.json"),
            r#"{"agentType":"Explore"}"#,
        );
        // Subagent B ($1) inside cc-r/subagents/
        write_file(
            &slug.join("cc-r/subagents/agent-b1.jsonl"),
            &claude_jsonl_line(
                "a-b",
                "cc-r",
                &cwd,
                "2026-12-10T10:02:00Z",
                "gpt-5.4",
                b_in,
                b_out,
                true,
                Some("b1"),
            ),
        );
        write_file(
            &slug.join("cc-r/subagents/agent-b1.meta.json"),
            r#"{"agentType":"Reviewer"}"#,
        );
        // Same-title independent session S ($7)
        write_file(
            &slug.join("cc-s.jsonl"),
            &[
                claude_user_line("u-s", "cc-s", &cwd, "2026-12-10T10:03:00Z", "Build sample"),
                claude_jsonl_line(
                    "a-s",
                    "cc-s",
                    &cwd,
                    "2026-12-10T10:03:05Z",
                    "gpt-5.4",
                    s_in,
                    s_out,
                    false,
                    None,
                ),
            ]
            .join("\n"),
        );
        // Standalone unpriced session U
        write_file(
            &slug.join("cc-u.jsonl"),
            &[
                claude_user_line(
                    "u-u",
                    "cc-u",
                    &cwd,
                    "2026-12-10T10:04:00Z",
                    "Unpriced audit",
                ),
                claude_jsonl_line(
                    "a-u",
                    "cc-u",
                    &cwd,
                    "2026-12-10T10:04:05Z",
                    "codex-auto-review",
                    10_000,
                    5_000,
                    false,
                    None,
                ),
            ]
            .join("\n"),
        );

        let mut store = open_priced_store();
        let stats = sync_live_source(&mut store, &ClaudeSource::new(&claude_root))
            .expect("sync claude unified");
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        assert_eq!(stats.events_inserted, 5);

        let loaded = settings::load(&store).unwrap();
        let ctx = Ctx {
            store: &store,
            now_ms: range.to_ms,
            settings: &loaded,
        };

        let ov = overview(&ctx, range).unwrap();
        assert_eq!(ov.requests, 5);
        close(ov.cost_usd, 17.0);
        assert_eq!(ov.unpriced_requests, Some(1));

        let projs = projects(&ctx, range).unwrap();
        assert_eq!(projs.len(), 1);
        let grouped = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                project_id: Some(projs[0].id.clone()),
                sort: Some(SessionSort::Cost),
                group_by_task: Some(true),
                limit: 50,
                offset: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped.iter().map(|s| s.requests).sum::<u64>(), 5);
        let grouped_known: f64 = grouped.iter().map(|s| s.cost_usd).sum();
        close(grouped_known, 17.0);
        assert_eq!(
            grouped
                .iter()
                .map(|s| s.unpriced_requests.unwrap_or(0))
                .sum::<u64>(),
            1
        );

        let row_r = grouped
            .iter()
            .find(|s| s.session_id == "cc-r")
            .expect("claude R");
        assert_eq!(row_r.requests, 3);
        close(row_r.cost_usd, 10.0);
        let breakdown = row_r
            .agent_breakdown
            .as_ref()
            .expect("same-session agent_breakdown");
        assert_eq!(breakdown.len(), 3);
        assert_eq!(breakdown.iter().map(|b| b.requests).sum::<u64>(), 3);
        let slice_sum: f64 = breakdown.iter().map(|b| b.cost_usd).sum();
        close(slice_sum, 10.0);
        let main_slice = breakdown.iter().find(|b| b.agent_id == "main").unwrap();
        close(main_slice.cost_usd, 6.0);
        let a_slice = breakdown.iter().find(|b| b.agent_id == "a1").unwrap();
        close(a_slice.cost_usd, 3.0);
        assert_eq!(a_slice.agent_role.as_deref(), Some("Explore"));
        let b_slice = breakdown.iter().find(|b| b.agent_id == "b1").unwrap();
        close(b_slice.cost_usd, 1.0);
        assert_eq!(b_slice.agent_role.as_deref(), Some("Reviewer"));

        let row_s = grouped
            .iter()
            .find(|s| s.session_id == "cc-s")
            .expect("claude S");
        assert_eq!(row_s.agent_breakdown, None);
        close(row_s.cost_usd, 7.0);

        let row_u = grouped
            .iter()
            .find(|s| s.session_id == "cc-u")
            .expect("claude U");
        assert_eq!(row_u.agent_breakdown, None);
        close(row_u.cost_usd, 0.0);
        assert_eq!(row_u.unpriced_requests, Some(1));
    }
}

#[test]
fn claude_same_session_agent_breakdown_meta_symlink_guard_and_search() {
    let tmp = new_workspace_tmp();
    let proj_dir = tmp.path().join("claude-proj");
    fs::create_dir_all(&proj_dir).unwrap();
    let cwd = proj_dir.to_string_lossy().to_string();
    let claude_root = tmp.path().join("claude-home");
    let slug = claude_root.join("projects/demo");

    let (r_in, r_out) = gpt54_tokens_for_usd(6);
    let (a_in, a_out) = gpt54_tokens_for_usd(3);
    let (b_in, b_out) = gpt54_tokens_for_usd(1);

    write_file(
        &slug.join("cc-main.jsonl"),
        &[
            claude_user_line(
                "u1",
                "cc-main",
                &cwd,
                "2026-12-11T08:00:00Z",
                "Ship feature",
            ),
            claude_jsonl_line(
                "m1",
                "cc-main",
                &cwd,
                "2026-12-11T08:00:05Z",
                "gpt-5.4",
                r_in,
                r_out,
                false,
                None,
            ),
        ]
        .join("\n"),
    );

    // Direct subagent with valid bounded .meta.json
    write_file(
        &slug.join("cc-main/subagents/agent-explore1.jsonl"),
        &claude_jsonl_line(
            "m2",
            "cc-main",
            &cwd,
            "2026-12-11T08:01:00Z",
            "gpt-5.4",
            a_in,
            a_out,
            true,
            Some("explore1"),
        ),
    );
    write_file(
        &slug.join("cc-main/subagents/agent-explore1.meta.json"),
        r#"{"agentType":"DeepExplorer"}"#,
    );

    // Nested workflow subagent with symlink .meta.json -> must NOT read symlink target
    let nested_jsonl = slug.join("cc-main/subagents/workflows/run-1/agent-review2.jsonl");
    write_file(
        &nested_jsonl,
        &claude_jsonl_line(
            "m3",
            "cc-main",
            &cwd,
            "2026-12-11T08:02:00Z",
            "gpt-5.4",
            b_in,
            b_out,
            true,
            Some("review2"),
        ),
    );
    let secret_outside = tmp.path().join("outside-meta.json");
    write_file(&secret_outside, r#"{"agentType":"ForbiddenSymlinkRole"}"#);
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        &secret_outside,
        slug.join("cc-main/subagents/workflows/run-1/agent-review2.meta.json"),
    )
    .expect("create symlink meta");

    // Split-pane teammate: top-level session with identical title & cwd -> must stay standalone
    write_file(
        &slug.join("cc-teammate.jsonl"),
        &[
            claude_user_line(
                "u-team",
                "cc-teammate",
                &cwd,
                "2026-12-11T08:03:00Z",
                "Ship feature",
            ),
            claude_jsonl_line(
                "m-team",
                "cc-teammate",
                &cwd,
                "2026-12-11T08:03:05Z",
                "gpt-5.4",
                b_in,
                b_out,
                false,
                None,
            ),
        ]
        .join("\n"),
    );

    let mut store = open_priced_store();
    let stats = sync_live_source(&mut store, &ClaudeSource::new(&claude_root)).unwrap();
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 4);

    let range = test_range();
    let loaded = settings::load(&store).unwrap();
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &loaded,
    };

    // Unfiltered grouped query: 2 sessions (cc-main with 3 slices, cc-teammate standalone)
    let page = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page.len(), 2);
    let main = page.iter().find(|s| s.session_id == "cc-main").unwrap();
    let breakdown = main.agent_breakdown.as_ref().expect("agent breakdown");
    assert_eq!(breakdown.len(), 3);
    let explore = breakdown.iter().find(|b| b.agent_id == "explore1").unwrap();
    assert_eq!(explore.agent_role.as_deref(), Some("DeepExplorer"));
    assert_eq!(explore.agent_path.as_deref(), Some("agent-explore1.jsonl"));
    let review = breakdown.iter().find(|b| b.agent_id == "review2").unwrap();
    assert_eq!(
        review.agent_role, None,
        "symlink .meta.json must be rejected"
    );
    assert_eq!(
        review.agent_path.as_deref(),
        Some("workflows/run-1/agent-review2.jsonl")
    );

    let teammate = page.iter().find(|s| s.session_id == "cc-teammate").unwrap();
    assert_eq!(teammate.agent_breakdown, None);
    assert_eq!(teammate.requests, 1);

    // Search by subagent role ("DeepExplorer") matches cc-main and populates matched_agent_ids
    let searched = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            search: Some("deepexplorer".into()),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(searched.len(), 1);
    assert_eq!(searched[0].session_id, "cc-main");
    assert_eq!(
        searched[0].matched_agent_ids.as_deref(),
        Some(&["explore1".to_string()][..])
    );
}

#[test]
fn opencode_v1_v2_lineage_null_directory_inheritance_cross_project_fork_and_cycle() {
    let tmp = new_workspace_tmp();
    let proj_a = tmp.path().join("oc-proj-a");
    let proj_b = tmp.path().join("oc-proj-b");
    fs::create_dir_all(proj_a.join(".git")).unwrap();
    fs::create_dir_all(proj_b.join(".git")).unwrap();
    let dir_a = proj_a.to_string_lossy().to_string();
    let dir_b = proj_b.to_string_lossy().to_string();

    let oc_root = tmp.path().join("opencode-home");
    fs::create_dir_all(&oc_root).unwrap();
    let source = OpenCodeSource::new(&oc_root);
    let conn = Connection::open(oc_root.join("opencode.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE session (
            id TEXT PRIMARY KEY,
            project_id TEXT,
            title TEXT,
            directory TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            parent_id TEXT,
            agent TEXT
         );
         CREATE TABLE message (
            id TEXT PRIMARY KEY,
            session_id TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            data TEXT
         );
         CREATE TABLE session_v2 (
            id TEXT PRIMARY KEY,
            project_id TEXT,
            title TEXT,
            directory TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            parent_id TEXT,
            fork_session_id TEXT,
            agent TEXT
         );
         CREATE TABLE session_message (
            id TEXT PRIMARY KEY,
            session_id TEXT,
            type TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            data TEXT
         );",
    )
    .unwrap();

    let t0 = ts_ms(12, 9, 0, 0);
    let (r_in, r_out) = gpt54_tokens_for_usd(6);
    let (a_in, a_out) = gpt54_tokens_for_usd(3);
    let (b_in, b_out) = gpt54_tokens_for_usd(1);

    // V1 root + V1 child with directory=NULL & same project_id -> inherits dir_a & merges
    conn.execute(
        "INSERT INTO session VALUES ('oc-root','pA','Refactor core',?1,?2,?3,NULL,NULL)",
        rusqlite::params![&dir_a, t0, t0 + 1000],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session VALUES ('oc-v1-child','pA','Refactor core',NULL,?1,?2,'oc-root','explore')",
        rusqlite::params![t0 + 1000, t0 + 2000],
    )
    .unwrap();
    // Explicit cross-project child -> must NOT merge into oc-root
    conn.execute(
        "INSERT INTO session VALUES ('oc-cross','pB','Cross project',?1,?2,?3,'oc-root','explore')",
        rusqlite::params![&dir_b, t0 + 2000, t0 + 3000],
    )
    .unwrap();
    // V1 2-cycle -> deterministic break, no hang
    conn.execute(
        "INSERT INTO session VALUES ('oc-cyc-1','pA','Cycle A',?1,?2,?3,'oc-cyc-2','loop')",
        rusqlite::params![&dir_a, t0 + 3000, t0 + 4000],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session VALUES ('oc-cyc-2','pA','Cycle B',?1,?2,?3,'oc-cyc-1','loop')",
        rusqlite::params![&dir_a, t0 + 3500, t0 + 4500],
    )
    .unwrap();

    // V2 child with role fallback in message data.agent
    conn.execute(
        "INSERT INTO session_v2 VALUES ('oc-v2-child','pA','Refactor core',?1,?2,?3,'oc-root',NULL,NULL)",
        rusqlite::params![&dir_a, t0 + 5000, t0 + 6000],
    )
    .unwrap();
    // V2 fork (fork_session_id set, parent_id NULL) -> stays standalone
    conn.execute(
        "INSERT INTO session_v2 VALUES ('oc-fork','pA','Refactor core',?1,?2,?3,NULL,'oc-root',NULL)",
        rusqlite::params![&dir_a, t0 + 7000, t0 + 8000],
    )
    .unwrap();

    let ins_v1 = |id: &str, sid: &str, inp: u64, out: u64, ts: i64| {
        let data = json!({
            "role": "assistant",
            "modelID": "gpt-5.4",
            "tokens": { "input": inp, "output": out },
            "time": { "created": ts, "completed": ts + 400 }
        })
        .to_string();
        conn.execute(
            "INSERT INTO message VALUES (?1,?2,?3,?4,?5)",
            rusqlite::params![id, sid, ts, ts + 400, data],
        )
        .unwrap();
    };
    ins_v1("mv-root", "oc-root", r_in, r_out, t0);
    ins_v1("mv-v1-child", "oc-v1-child", a_in, a_out, t0 + 1000);
    ins_v1("mv-cross", "oc-cross", b_in, b_out, t0 + 2000);
    ins_v1("mv-cyc-1", "oc-cyc-1", b_in, b_out, t0 + 3000);
    ins_v1("mv-cyc-2", "oc-cyc-2", b_in, b_out, t0 + 3500);

    let ins_v2 = |id: &str, sid: &str, agent: Option<&str>, inp: u64, out: u64, ts: i64| {
        let mut data = json!({
            "model": { "id": "gpt-5.4" },
            "tokens": { "input": inp, "output": out },
            "time": { "created": ts, "completed": ts + 400 }
        });
        if let Some(a) = agent {
            data["agent"] = json!(a);
        }
        conn.execute(
            "INSERT INTO session_message VALUES (?1,?2,'assistant',?3,?4,?5)",
            rusqlite::params![id, sid, ts, ts + 400, data.to_string()],
        )
        .unwrap();
    };
    ins_v2(
        "mv-v2-child",
        "oc-v2-child",
        Some("reviewer"),
        b_in,
        b_out,
        t0 + 5000,
    );
    ins_v2("mv-fork", "oc-fork", None, b_in, b_out, t0 + 7000);
    drop(conn);

    let mut store = open_priced_store();
    let stats = sync_live_source(&mut store, &source).unwrap();
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 7);

    let range = test_range();
    let loaded = settings::load(&store).unwrap();
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &loaded,
    };

    // Total cost = 6 + 3 + 1 + 1 + 1 + 1 + 1 = $14.00 across 7 requests
    let ov = overview(&ctx, range).unwrap();
    assert_eq!(ov.requests, 7);
    close(ov.cost_usd, 14.0);

    let grouped = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(grouped.iter().map(|s| s.requests).sum::<u64>(), 7);
    close(grouped.iter().map(|s| s.cost_usd).sum::<f64>(), 14.0);

    let root = grouped
        .iter()
        .find(|s| s.session_id == "oc-root")
        .expect("oc-root");
    assert_eq!(root.requests, 3);
    close(root.cost_usd, 10.0);
    assert_eq!(root.child_count, Some(2));
    let children = root.children.as_ref().expect("oc-root children");
    let v1_child = children
        .iter()
        .find(|c| c.session_id == "oc-v1-child")
        .unwrap();
    assert_eq!(v1_child.agent_role.as_deref(), Some("explore"));
    let v2_child = children
        .iter()
        .find(|c| c.session_id == "oc-v2-child")
        .unwrap();
    assert_eq!(v2_child.agent_role.as_deref(), Some("reviewer"));

    let cross = grouped
        .iter()
        .find(|s| s.session_id == "oc-cross")
        .expect("cross-project child must stay standalone");
    assert_eq!(cross.requests, 1);
    assert_eq!(cross.child_count, None);

    let fork = grouped
        .iter()
        .find(|s| s.session_id == "oc-fork")
        .expect("fork must stay standalone");
    assert_eq!(fork.requests, 1);
    assert_eq!(fork.child_count, None);
}

#[test]
fn kimi_multi_wire_nested_agent_breakdown_search_and_legacy_standalone() {
    let tmp = new_workspace_tmp();
    let proj_dir = tmp.path().join("kimi-proj");
    fs::create_dir_all(&proj_dir).unwrap();
    let cwd = proj_dir.to_string_lossy().to_string();
    let kimi_home = tmp.path().join("kimi-home");

    let (r_in, r_out) = gpt54_tokens_for_usd(6);
    let (a_in, a_out) = gpt54_tokens_for_usd(3);
    let (b_in, b_out) = gpt54_tokens_for_usd(1);
    let t0 = ts_ms(13, 10, 0, 0);

    let wire_step = |step_id: &str, msg_id: &str, agent: &str, ts: i64, inp: u64, out: u64| {
        [
            json!({
                "type": "context.append_loop_event",
                "agentId": agent,
                "time": ts,
                "event": { "type": "step.begin", "uuid": step_id }
            })
            .to_string(),
            json!({
                "type": "llm.request",
                "agentId": agent,
                "kind": "loop",
                "model": "gpt-5.4",
                "time": ts + 100
            })
            .to_string(),
            json!({
                "type": "context.append_loop_event",
                "agentId": agent,
                "time": ts + 500,
                "event": {
                    "type": "step.end",
                    "uuid": step_id,
                    "messageId": msg_id,
                    "usage": { "inputOther": inp, "output": out }
                }
            })
            .to_string(),
        ]
        .join("\n")
    };

    // Modern Kimi session with reverse-alphabetical nesting:
    // main spawns agent-z (profile.bind: "explore"), agent-z spawns agent-a (subagentType: "coder")
    let modern = kimi_home.join("sessions/ws1/kimi-modern");
    write_file(
        &modern.join("session-meta/state.json"),
        &json!({
            "title": "Kimi multi-agent run",
            "cwd": cwd,
            "createdAt": t0,
            "updatedAt": t0 + 10_000
        })
        .to_string(),
    );
    write_file(
        &modern.join("agents/main/wire.jsonl"),
        &[
            json!({
                "type": "agent.spawned",
                "agentId": "main",
                "childAgentId": "agent-z",
                "subagentType": "explore",
                "time": t0 + 50
            })
            .to_string(),
            wire_step("st-main", "msg-main", "main", t0, r_in, r_out),
        ]
        .join("\n"),
    );
    write_file(
        &modern.join("agents/agent-z/wire.jsonl"),
        &[
            json!({
                "type": "profile.bind",
                "agentId": "agent-z",
                "profileName": "explore",
                "time": t0 + 900
            })
            .to_string(),
            json!({
                "type": "agent.spawned",
                "agentId": "agent-z",
                "childAgentId": "agent-a",
                "subagentType": "coder",
                "time": t0 + 950
            })
            .to_string(),
            wire_step("st-z", "msg-z", "agent-z", t0 + 1000, a_in, a_out),
        ]
        .join("\n"),
    );
    write_file(
        &modern.join("agents/agent-a/wire.jsonl"),
        &wire_step("st-a", "msg-a", "agent-a", t0 + 2000, b_in, b_out),
    );

    // Legacy single-wire Kimi session -> standalone, agent_breakdown == None
    let legacy = kimi_home.join("sessions/ws1/kimi-legacy");
    write_file(
        &legacy.join("state.json"),
        &json!({
            "title": "Legacy single wire",
            "cwd": cwd,
            "createdAt": t0 + 5000,
            "updatedAt": t0 + 6000
        })
        .to_string(),
    );
    write_file(
        &legacy.join("wire.jsonl"),
        &wire_step("st-leg", "msg-leg", "main", t0 + 5000, b_in, b_out),
    );

    let mut store = open_priced_store();
    let stats = sync_live_source(&mut store, &KimiSource::new(&kimi_home)).unwrap();
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 4);

    let range = test_range();
    let loaded = settings::load(&store).unwrap();
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &loaded,
    };

    let ov = overview(&ctx, range).unwrap();
    assert_eq!(ov.requests, 4);
    close(ov.cost_usd, 11.0);

    let page = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page.len(), 2);

    let row_modern = page.iter().find(|s| s.session_id == "kimi-modern").unwrap();
    assert_eq!(row_modern.requests, 3);
    close(row_modern.cost_usd, 10.0);
    let breakdown = row_modern
        .agent_breakdown
        .as_ref()
        .expect("kimi agent breakdown");
    assert_eq!(breakdown.len(), 3);
    let slice_z = breakdown.iter().find(|b| b.agent_id == "agent-z").unwrap();
    assert_eq!(slice_z.parent_agent_id, None);
    assert_eq!(slice_z.agent_role.as_deref(), Some("explore"));
    close(slice_z.cost_usd, 3.0);

    let slice_a = breakdown.iter().find(|b| b.agent_id == "agent-a").unwrap();
    assert_eq!(slice_a.parent_agent_id.as_deref(), Some("agent-z"));
    assert_eq!(slice_a.agent_role.as_deref(), Some("coder"));
    close(slice_a.cost_usd, 1.0);

    let row_legacy = page.iter().find(|s| s.session_id == "kimi-legacy").unwrap();
    assert_eq!(row_legacy.agent_breakdown, None);
    assert_eq!(row_legacy.requests, 1);

    // Search by nested subagent role ("coder") hits kimi-modern and populates matched_agent_ids
    let searched = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            search: Some("coder".into()),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(searched.len(), 1);
    assert_eq!(searched[0].session_id, "kimi-modern");
    assert_eq!(
        searched[0].matched_agent_ids.as_deref(),
        Some(&["agent-a".to_string()][..])
    );
}

#[test]
fn zcode_same_session_nested_breakdown_workflow_fork_and_loop() {
    let tmp = new_workspace_tmp();
    let proj_dir = tmp.path().join("zcode-proj");
    fs::create_dir_all(&proj_dir).unwrap();
    let cwd = proj_dir.to_string_lossy().to_string();

    let zcode_root = tmp.path().join("zcode-home");
    let db_path = zcode_root.join("cli/db/db.sqlite");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE session (
            id TEXT PRIMARY KEY,
            title TEXT,
            directory TEXT,
            time_created INTEGER,
            time_updated INTEGER,
            task_type TEXT,
            parent_id TEXT
         );
         CREATE TABLE model_usage (
            id TEXT PRIMARY KEY,
            provider_id TEXT,
            model_id TEXT,
            input_tokens INTEGER,
            output_tokens INTEGER,
            reasoning_tokens INTEGER,
            cache_read_input_tokens INTEGER,
            cache_creation_input_tokens INTEGER,
            duration_ms INTEGER,
            time_to_first_token_ms INTEGER,
            status TEXT,
            started_at INTEGER,
            session_id TEXT
         );",
    )
    .unwrap();

    let t0 = ts_ms(14, 11, 0, 0);
    let (r_in, r_out) = gpt54_tokens_for_usd(6);
    let (a_in, a_out) = gpt54_tokens_for_usd(3);
    let (b_in, b_out) = gpt54_tokens_for_usd(1);

    // s1 -> s2 -> s4 nested subagents
    // w1 (workflow_parent) -> w2 (workflow_child)
    // f1 -> f2 (fork -> stays separate!)
    // l1 <-> l2 (loop -> stays separate!)
    for (id, title, dir, task_type, parent) in [
        (
            "s1",
            "Root interactive",
            Some(cwd.as_str()),
            "interactive",
            None,
        ),
        ("s2", "Child 1", None, "subagent", Some("s1")),
        ("s4", "Nested grandchild", None, "subagent", Some("s2")),
        (
            "w1",
            "Workflow root",
            Some(cwd.as_str()),
            "workflow_parent",
            None,
        ),
        ("w2", "Workflow step", None, "workflow_child", Some("w1")),
        ("f1", "Fork parent", Some(cwd.as_str()), "interactive", None),
        ("f2", "Fork child", Some(cwd.as_str()), "fork", Some("f1")),
        ("l1", "Loop A", Some(cwd.as_str()), "subagent", Some("l2")),
        ("l2", "Loop B", Some(cwd.as_str()), "subagent", Some("l1")),
    ] {
        conn.execute(
            "INSERT INTO session VALUES (?1,?2,?3,?4,?5,?6,?7)",
            rusqlite::params![id, title, dir, t0, t0 + 5000, task_type, parent],
        )
        .unwrap();
    }

    let ins_usage = |id: &str, sid: &str, inp: u64, out: u64, ts: i64| {
        conn.execute(
            "INSERT INTO model_usage VALUES (?1,'p','gpt-5.4',?2,?3,0,0,0,500,100,'completed',?4,?5)",
            rusqlite::params![id, inp as i64, out as i64, ts, sid],
        )
        .unwrap();
    };
    ins_usage("u-s1", "s1", r_in, r_out, t0);
    ins_usage("u-s2", "s2", a_in, a_out, t0 + 1000);
    ins_usage("u-s4", "s4", b_in, b_out, t0 + 2000);
    ins_usage("u-w1", "w1", a_in, a_out, t0 + 3000);
    ins_usage("u-w2", "w2", b_in, b_out, t0 + 4000);
    ins_usage("u-f1", "f1", b_in, b_out, t0 + 5000);
    ins_usage("u-f2", "f2", b_in, b_out, t0 + 6000);
    ins_usage("u-l1", "l1", b_in, b_out, t0 + 7000);
    ins_usage("u-l2", "l2", b_in, b_out, t0 + 8000);
    drop(conn);

    let mut store = open_priced_store();
    let stats = sync_live_source(&mut store, &ZCodeSource::new(&zcode_root)).unwrap();
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 9);

    let range = test_range();
    let loaded = settings::load(&store).unwrap();
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &loaded,
    };

    // Total = 6 + 3 + 1 + 3 + 1 + 1 + 1 + 1 + 1 = $18.00 across 9 requests
    let ov = overview(&ctx, range).unwrap();
    assert_eq!(ov.requests, 9);
    close(ov.cost_usd, 18.0);

    let page = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    // Sessions: s1 (rolled in s2+s4), w1 (rolled in w2), f1, f2, l1, l2 => 6 sessions
    assert_eq!(page.len(), 6);
    assert_eq!(page.iter().map(|s| s.requests).sum::<u64>(), 9);
    close(page.iter().map(|s| s.cost_usd).sum::<f64>(), 18.0);

    let s1 = page.iter().find(|s| s.session_id == "s1").unwrap();
    assert_eq!(s1.requests, 3);
    close(s1.cost_usd, 10.0);
    let s1_bd = s1.agent_breakdown.as_ref().expect("s1 agent breakdown");
    assert_eq!(s1_bd.len(), 3);
    let s2_slice = s1_bd.iter().find(|b| b.agent_id == "s2").unwrap();
    assert_eq!(s2_slice.parent_agent_id, None);
    assert_eq!(s2_slice.agent_role.as_deref(), Some("subagent"));
    let s4_slice = s1_bd.iter().find(|b| b.agent_id == "s4").unwrap();
    assert_eq!(s4_slice.parent_agent_id.as_deref(), Some("s2"));
    assert_eq!(s4_slice.agent_role.as_deref(), Some("subagent"));

    let w1 = page.iter().find(|s| s.session_id == "w1").unwrap();
    assert_eq!(w1.requests, 2);
    close(w1.cost_usd, 4.0);
    let w1_bd = w1.agent_breakdown.as_ref().expect("w1 agent breakdown");
    let w2_slice = w1_bd.iter().find(|b| b.agent_id == "w2").unwrap();
    assert_eq!(w2_slice.agent_role.as_deref(), Some("workflow_child"));

    let f2 = page.iter().find(|s| s.session_id == "f2").unwrap();
    assert_eq!(f2.agent_breakdown, None);
    assert_eq!(f2.requests, 1);

    let l1 = page.iter().find(|s| s.session_id == "l1").unwrap();
    assert_eq!(l1.agent_breakdown, None);
    let l2 = page.iter().find(|s| s.session_id == "l2").unwrap();
    assert_eq!(l2.agent_breakdown, None);
}

#[test]
fn gemini_verified_subagent_lineage_spawn_claim_conflict_and_out_of_order() {
    let tmp = new_workspace_tmp();
    let proj_dir = tmp.path().join("gemini-proj");
    fs::create_dir_all(&proj_dir).unwrap();
    let cwd = proj_dir.to_string_lossy().to_string();

    let gemini_root = tmp.path().join("gemini-home");
    let chats = gemini_root.join("tmp/proj/chats");
    fs::create_dir_all(&chats).unwrap();
    write_file(&gemini_root.join("tmp/proj/.project_root"), &cwd);

    let (r_in, r_out) = gpt54_tokens_for_usd(6);
    let (a_in, a_out) = gpt54_tokens_for_usd(3);
    let (b_in, b_out) = gpt54_tokens_for_usd(1);

    // Parent g-parent with two spawn claims: call-1 -> g-child-1, call-2 -> g-legit
    write_file(
        &chats.join("session-parent.jsonl"),
        &[
            json!({
                "sessionId": "g-parent",
                "kind": "main",
                "startTime": "2026-12-15T10:00:00Z",
                "directories": [cwd],
            })
            .to_string(),
            json!({
                "id": "u-p",
                "type": "user",
                "timestamp": "2026-12-15T10:00:01Z",
                "content": "Investigate module"
            })
            .to_string(),
            json!({
                "id": "g-p1",
                "type": "gemini",
                "model": "gpt-5.4",
                "timestamp": "2026-12-15T10:00:05Z",
                "tokens": { "input": r_in, "output": r_out },
                "toolCalls": [
                    { "id": "call-1", "name": "codebase_investigator", "agentId": "g-child-1" },
                    { "id": "call-2", "name": "codebase_investigator", "agentId": "g-legit" }
                ]
            })
            .to_string(),
        ]
        .join("\n"),
    );

    // Valid subagent g-child-1 matching call-1, followed by partial $set.subagentMetadata
    // (must NOT clobber parentSessionId/parentCallId/agentName!)
    write_file(
        &chats.join("session-child-1.jsonl"),
        &[
            json!({
                "sessionId": "g-child-1",
                "kind": "subagent",
                "startTime": "2026-12-15T10:00:10Z",
                "directories": [cwd],
            })
            .to_string(),
            json!({
                "$set": {
                    "subagentMetadata": {
                        "parentSessionId": "g-parent",
                        "parentCallId": "call-1",
                        "agentName": "codebase_investigator"
                    }
                }
            })
            .to_string(),
            json!({
                "id": "g-c1",
                "type": "gemini",
                "model": "gpt-5.4",
                "timestamp": "2026-12-15T10:00:15Z",
                "tokens": { "input": a_in, "output": a_out }
            })
            .to_string(),
            json!({
                "$set": {
                    "subagentMetadata": {
                        "terminateReason": "GOAL",
                        "turnCount": 1,
                        "durationMs": 5000
                    }
                }
            })
            .to_string(),
        ]
        .join("\n"),
    );

    // Anti-example 1: Conflicting agentId for call-2 (parent claims g-legit, this session is g-spoof)
    write_file(
        &chats.join("session-spoof.jsonl"),
        &[
            json!({
                "sessionId": "g-spoof",
                "kind": "subagent",
                "startTime": "2026-12-15T10:00:20Z",
                "directories": [cwd],
                "subagentMetadata": {
                    "parentSessionId": "g-parent",
                    "parentCallId": "call-2",
                    "agentName": "spoof_agent"
                }
            })
            .to_string(),
            json!({
                "id": "g-sp1",
                "type": "gemini",
                "model": "gpt-5.4",
                "timestamp": "2026-12-15T10:00:25Z",
                "tokens": { "input": b_in, "output": b_out }
            })
            .to_string(),
        ]
        .join("\n"),
    );

    // Anti-example 2: kind == "main" with same title -> stays standalone
    write_file(
        &chats.join("session-main-2.jsonl"),
        &[
            json!({
                "sessionId": "g-main-2",
                "kind": "main",
                "startTime": "2026-12-15T10:01:00Z",
                "directories": [cwd],
            })
            .to_string(),
            json!({
                "id": "u-m2",
                "type": "user",
                "timestamp": "2026-12-15T10:01:01Z",
                "content": "Investigate module"
            })
            .to_string(),
            json!({
                "id": "g-m2",
                "type": "gemini",
                "model": "gpt-5.4",
                "timestamp": "2026-12-15T10:01:05Z",
                "tokens": { "input": b_in, "output": b_out }
            })
            .to_string(),
        ]
        .join("\n"),
    );

    // Out-of-order child arriving BEFORE its parent exists
    write_file(
        &chats.join("session-late-child.jsonl"),
        &[
            json!({
                "sessionId": "g-late-child",
                "kind": "subagent",
                "startTime": "2026-12-15T10:02:10Z",
                "directories": [cwd],
                "subagentMetadata": {
                    "parentSessionId": "g-late-parent",
                    "parentCallId": "call-late",
                    "agentName": "late_worker"
                }
            })
            .to_string(),
            json!({
                "id": "g-lc1",
                "type": "gemini",
                "model": "gpt-5.4",
                "timestamp": "2026-12-15T10:02:15Z",
                "tokens": { "input": b_in, "output": b_out }
            })
            .to_string(),
        ]
        .join("\n"),
    );

    let mut store = open_priced_store();
    let source = GeminiSource::new(&gemini_root);
    let stats = sync_live_source(&mut store, &source).unwrap();
    assert!(stats.errors.is_empty(), "{:?}", stats.errors);
    assert_eq!(stats.events_inserted, 5);

    let range = test_range();
    let loaded = settings::load(&store).unwrap();
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &loaded,
    };

    let page = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    // Top-level before g-late-parent arrives:
    // - g-parent (merges g-child-1 -> $9, 2 reqs)
    // - g-spoof (rejected conflict -> standalone $1, 1 req)
    // - g-main-2 (kind=main -> standalone $1, 1 req)
    // - g-late-child (dangling parent -> standalone $1, 1 req)
    assert_eq!(page.len(), 4);
    assert_eq!(page.iter().map(|s| s.requests).sum::<u64>(), 5);
    close(page.iter().map(|s| s.cost_usd).sum::<f64>(), 12.0);

    let parent = page.iter().find(|s| s.session_id == "g-parent").unwrap();
    assert_eq!(parent.requests, 2);
    close(parent.cost_usd, 9.0);
    assert_eq!(parent.child_count, Some(1));
    let children = parent.children.as_ref().unwrap();
    assert_eq!(children[0].session_id, "g-child-1");
    assert_eq!(
        children[0].agent_role.as_deref(),
        Some("codebase_investigator")
    );

    assert!(
        page.iter()
            .any(|s| s.session_id == "g-spoof" && s.child_count.is_none()),
        "conflicting spawn claim must stay standalone"
    );
    assert!(
        page.iter()
            .any(|s| s.session_id == "g-main-2" && s.child_count.is_none()),
        "kind=main session must stay standalone"
    );
    assert!(
        page.iter()
            .any(|s| s.session_id == "g-late-child" && s.child_count.is_none()),
        "out-of-order child stays standalone until parent arrives"
    );

    // Now write g-late-parent with matching spawn claim and re-sync
    write_file(
        &chats.join("session-late-parent.jsonl"),
        &[
            json!({
                "sessionId": "g-late-parent",
                "kind": "main",
                "startTime": "2026-12-15T10:02:00Z",
                "directories": [cwd],
            })
            .to_string(),
            json!({
                "id": "g-lp1",
                "type": "gemini",
                "model": "gpt-5.4",
                "timestamp": "2026-12-15T10:02:05Z",
                "tokens": { "input": a_in, "output": a_out },
                "toolCalls": [
                    { "id": "call-late", "name": "late_worker", "agentId": "g-late-child" }
                ]
            })
            .to_string(),
        ]
        .join("\n"),
    );

    let stats2 = sync_live_source(&mut store, &source).unwrap();
    assert!(stats2.errors.is_empty(), "{:?}", stats2.errors);
    assert_eq!(stats2.events_inserted, 1);

    let loaded2 = settings::load(&store).unwrap();
    let ctx2 = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &loaded2,
    };
    let page2 = sessions(
        &ctx2,
        &SessionQuery {
            range: Some(range),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(page2.len(), 4);
    let late_parent = page2
        .iter()
        .find(|s| s.session_id == "g-late-parent")
        .expect("late parent");
    assert_eq!(late_parent.requests, 2);
    close(late_parent.cost_usd, 4.0);
    assert_eq!(late_parent.child_count, Some(1));
    assert_eq!(
        late_parent.children.as_ref().unwrap()[0].session_id,
        "g-late-child"
    );
}

#[test]
fn conservative_standalone_fallback_for_non_grouped_harnesses() {
    let tmp = new_workspace_tmp();
    let proj_dir = tmp.path().join("fallback-proj");
    fs::create_dir_all(&proj_dir).unwrap();
    let cwd = proj_dir.to_string_lossy().to_string();

    let mut store = open_priced_store();
    let (a_in, a_out) = gpt54_tokens_for_usd(3);
    let (b_in, b_out) = gpt54_tokens_for_usd(1);
    let t0 = ts_ms(16, 12, 0, 0);

    for (idx, harness) in [
        Harness::Antigravity,
        Harness::Grokbuild,
        Harness::Dsh,
        Harness::Pi,
    ]
    .into_iter()
    .enumerate()
    {
        let base_ts = t0 + (idx as i64) * 10_000;
        let main_id = format!("{harness:?}-main");
        let sub_id = format!("{harness:?}-sub");

        store
            .upsert_session(SessionMeta {
                harness,
                session_id: main_id.clone(),
                cwd: Some(cwd.clone()),
                project_id: None,
                git_branch: Some("main".into()),
                title: Some("Identical task title".into()),
                started_ms: base_ts,
                last_active_ms: base_ts + 1000,
                source_path: None,
            })
            .unwrap();
        store
            .upsert_session(SessionMeta {
                harness,
                session_id: sub_id.clone(),
                cwd: Some(cwd.clone()),
                project_id: None,
                git_branch: Some("main".into()),
                title: Some("Identical task title".into()),
                started_ms: base_ts + 200,
                last_active_ms: base_ts + 800,
                source_path: None,
            })
            .unwrap();
        store
            .insert_events(vec![
                UsageEvent {
                    id: format!("ev-{main_id}"),
                    harness,
                    session_id: main_id,
                    cwd: Some(cwd.clone()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    model: "gpt-5.4".into(),
                    ts_ms: base_ts + 500,
                    tokens: TokenCounts {
                        input: a_in,
                        output: a_out,
                        ..Default::default()
                    },
                    cost_usd: None,
                    latency_ms: Some(400),
                    ttft_ms: None,
                    timing_estimated: false,
                    tool_calls: 0,
                    tool_names: Vec::new(),
                    is_error: false,
                    capture: RequestCapture::default(),
                    is_subagent: false,
                },
                UsageEvent {
                    id: format!("ev-{sub_id}"),
                    harness,
                    session_id: sub_id,
                    cwd: Some(cwd.clone()),
                    project_id: None,
                    git_branch: Some("main".into()),
                    model: "gpt-5.4".into(),
                    ts_ms: base_ts + 600,
                    tokens: TokenCounts {
                        input: b_in,
                        output: b_out,
                        ..Default::default()
                    },
                    cost_usd: None,
                    latency_ms: Some(300),
                    ttft_ms: None,
                    timing_estimated: false,
                    tool_calls: 0,
                    tool_names: Vec::new(),
                    is_error: false,
                    capture: RequestCapture::default(),
                    is_subagent: true,
                },
            ])
            .unwrap();
    }

    let range = test_range();
    let loaded = settings::load(&store).unwrap();
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &loaded,
    };

    let raw = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            group_by_task: Some(false),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let grouped = sessions(
        &ctx,
        &SessionQuery {
            range: Some(range),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();

    // 4 harnesses * 2 sessions = 8 independent rows; zero heuristic merging!
    assert_eq!(raw.len(), 8);
    assert_eq!(grouped.len(), 8);
    close(grouped.iter().map(|s| s.cost_usd).sum::<f64>(), 16.0);
    for row in &grouped {
        assert_eq!(row.children, None);
        assert_eq!(row.child_count, None);
        assert_eq!(row.agent_breakdown, None);
        assert_eq!(row.requests, 1);
    }
}

/// Combined A+B reconciliation test:
/// 1. Gemini CLI nested `chats/<parent>/<agent>.jsonl` (Phase A) collapses verified subagents
///    into the parent session while Phase B emits zero-overlap `agent_breakdown`, and conflicting
///    or directory-only nested files stay standalone with zero double counting.
/// 2. OpenCode V2 fork cloned-message exclusion (Phase A) + subagent lineage (Phase B)
///    prevents pre-fork double billing while preserving authentic post-fork requests.
/// 3. ZCode missing-parent / cross-project rejection & lazy parent arrival (Phase A) +
///    same-session `agent_breakdown` (Phase B) reconciles costs with zero double counting.
#[test]
fn ab_reconciliation_collapsed_nested_gemini_opencode_v2_fork_and_zcode_lazy_arrival() {
    let tmp = new_workspace_tmp();
    let range = test_range();
    let (r_in, r_out) = gpt54_tokens_for_usd(6);
    let (a_in, a_out) = gpt54_tokens_for_usd(3);
    let (b_in, b_out) = gpt54_tokens_for_usd(1);

    // -------------------------------------------------------------------------
    // 1. Gemini nested subagents (Phase A collapse + Phase B event_agents)
    // -------------------------------------------------------------------------
    {
        let proj = tmp.path().join("gem-nested-proj");
        fs::create_dir_all(proj.join(".git")).unwrap();
        let cwd = proj.to_string_lossy().to_string();
        let gem_root = tmp.path().join("gem-nested-home");
        let chats = gem_root.join("tmp/p1/chats");
        fs::create_dir_all(&chats).unwrap();
        write_file(&gem_root.join("tmp/p1/.project_root"), &cwd);

        // Parent main session ($6)
        write_file(
            &chats.join("session-root.jsonl"),
            &[
                json!({
                    "sessionId": "g-nested-root",
                    "kind": "main",
                    "startTime": "2026-12-17T10:00:00Z",
                    "directories": [cwd],
                })
                .to_string(),
                json!({
                    "id": "u1",
                    "type": "user",
                    "timestamp": "2026-12-17T10:00:01Z",
                    "content": "Audit nested Gemini agents"
                })
                .to_string(),
                json!({
                    "id": "m-root",
                    "type": "gemini",
                    "model": "gpt-5.4",
                    "timestamp": "2026-12-17T10:00:05Z",
                    "tokens": { "input": r_in, "output": r_out },
                    "toolCalls": [
                        { "id": "call-n1", "name": "investigator", "agentId": "g-nested-sub1" },
                        { "id": "call-n2", "name": "investigator", "agentId": "g-other-agent" }
                    ]
                })
                .to_string(),
            ]
            .join("\n"),
        );

        // Verified nested subagent ($3) under chats/g-nested-root/agent-sub1.jsonl
        write_file(
            &chats.join("g-nested-root/agent-sub1.jsonl"),
            &[
                json!({
                    "sessionId": "g-nested-sub1",
                    "kind": "subagent",
                    "startTime": "2026-12-17T10:00:10Z",
                    "subagentMetadata": {
                        "parentSessionId": "g-nested-root",
                        "parentCallId": "call-n1",
                        "agentName": "investigator"
                    }
                })
                .to_string(),
                json!({
                    "id": "m-sub1",
                    "type": "gemini",
                    "model": "gpt-5.4",
                    "timestamp": "2026-12-17T10:00:15Z",
                    "tokens": { "input": a_in, "output": a_out }
                })
                .to_string(),
            ]
            .join("\n"),
        );

        // Conflicting nested subagent ($1): call-n2 belongs to g-other-agent
        write_file(
            &chats.join("g-nested-root/agent-conflict.jsonl"),
            &[
                json!({
                    "sessionId": "g-nested-conflict",
                    "kind": "subagent",
                    "startTime": "2026-12-17T10:00:20Z",
                    "subagentMetadata": {
                        "parentSessionId": "g-nested-root",
                        "parentCallId": "call-n2",
                        "agentName": "investigator"
                    }
                })
                .to_string(),
                json!({
                    "id": "m-conf",
                    "type": "gemini",
                    "model": "gpt-5.4",
                    "timestamp": "2026-12-17T10:00:25Z",
                    "tokens": { "input": b_in, "output": b_out }
                })
                .to_string(),
            ]
            .join("\n"),
        );

        // Directory-only nested kind=main ($1): must never collapse
        write_file(
            &chats.join("g-nested-root/agent-main.jsonl"),
            &[
                json!({
                    "sessionId": "g-nested-main-only",
                    "kind": "main",
                    "startTime": "2026-12-17T10:00:30Z",
                })
                .to_string(),
                json!({
                    "id": "m-main2",
                    "type": "gemini",
                    "model": "gpt-5.4",
                    "timestamp": "2026-12-17T10:00:35Z",
                    "tokens": { "input": b_in, "output": b_out }
                })
                .to_string(),
            ]
            .join("\n"),
        );

        let mut store = open_priced_store();
        let stats = sync_live_source(&mut store, &GeminiSource::new(&gem_root)).unwrap();
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        assert_eq!(stats.events_inserted, 4);

        let loaded = settings::load(&store).unwrap();
        let ctx = Ctx {
            store: &store,
            now_ms: range.to_ms,
            settings: &loaded,
        };

        // Total = $6 + $3 + $1 + $1 = $11.00 across 4 requests, zero double counting
        let ov = overview(&ctx, range).unwrap();
        assert_eq!(ov.requests, 4);
        close(ov.cost_usd, 11.0);

        let grouped = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                group_by_task: Some(true),
                limit: 50,
                offset: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(grouped.len(), 3);
        assert_eq!(grouped.iter().map(|s| s.requests).sum::<u64>(), 4);
        close(grouped.iter().map(|s| s.cost_usd).sum::<f64>(), 11.0);

        let root = grouped
            .iter()
            .find(|s| s.session_id == "g-nested-root")
            .expect("collapsed root");
        assert_eq!(root.requests, 2);
        close(root.cost_usd, 9.0);
        let bd = root
            .agent_breakdown
            .as_ref()
            .expect("collapsed nested Gemini agent_breakdown");
        assert_eq!(bd.len(), 2);
        close(bd.iter().map(|b| b.cost_usd).sum::<f64>(), 9.0);
        let main_slice = bd.iter().find(|b| b.agent_id == "main").unwrap();
        close(main_slice.cost_usd, 6.0);
        let sub_slice = bd.iter().find(|b| b.agent_id == "g-nested-sub1").unwrap();
        close(sub_slice.cost_usd, 3.0);
        assert_eq!(sub_slice.agent_role.as_deref(), Some("investigator"));
        assert_eq!(
            sub_slice.agent_path.as_deref(),
            Some("g-nested-root/agent-sub1.jsonl")
        );

        // Rejected conflict & directory-only main stay standalone with zero agent_breakdown
        let conf = grouped
            .iter()
            .find(|s| s.session_id == "g-nested-conflict")
            .expect("conflicting nested session stays standalone");
        assert_eq!(conf.requests, 1);
        close(conf.cost_usd, 1.0);
        assert_eq!(conf.agent_breakdown, None);

        let main2 = grouped
            .iter()
            .find(|s| s.session_id == "g-nested-main-only")
            .expect("directory-only kind=main stays standalone");
        assert_eq!(main2.requests, 1);
        close(main2.cost_usd, 1.0);
        assert_eq!(main2.agent_breakdown, None);

        // Search by collapsed nested agent role populates matched_agent_ids
        let searched = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                search: Some("investigator".into()),
                group_by_task: Some(true),
                limit: 50,
                offset: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].session_id, "g-nested-root");
        assert_eq!(
            searched[0].matched_agent_ids.as_deref(),
            Some(&["g-nested-sub1".to_string()][..])
        );
    }

    // -------------------------------------------------------------------------
    // 2. OpenCode V2 fork clone exclusion (Phase A) + subagent grouping (Phase B)
    // -------------------------------------------------------------------------
    {
        let proj = tmp.path().join("oc-v2-fork-proj");
        fs::create_dir_all(proj.join(".git")).unwrap();
        let cwd = proj.to_string_lossy().to_string();
        let oc_root = tmp.path().join("oc-v2-fork-home");
        fs::create_dir_all(&oc_root).unwrap();
        let source = OpenCodeSource::new(&oc_root);
        let conn = Connection::open(oc_root.join("opencode.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (
                id TEXT PRIMARY KEY,
                project_id TEXT,
                title TEXT,
                directory TEXT,
                time_created INTEGER,
                time_updated INTEGER,
                parent_id TEXT,
                fork_session_id TEXT,
                fork_seq INTEGER,
                agent TEXT
             );
             CREATE TABLE session_message (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                type TEXT,
                seq INTEGER,
                time_created INTEGER,
                time_updated INTEGER,
                data TEXT
             );",
        )
        .unwrap();
        let t0 = ts_ms(17, 11, 0, 0);
        conn.execute(
            "INSERT INTO session_v2 VALUES ('oc-p','p1','Main V2',?1,?2,?3,NULL,NULL,NULL,NULL)",
            rusqlite::params![&cwd, t0, t0 + 1000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_v2 VALUES ('oc-sub','p1','Sub V2',NULL,?1,?2,'oc-p',NULL,NULL,'explorer')",
            rusqlite::params![t0 + 1000, t0 + 2000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_v2 VALUES ('oc-fork-v2','p1','Main V2',?1,?2,?3,NULL,'oc-p',1,NULL)",
            rusqlite::params![&cwd, t0 + 2000, t0 + 4000],
        )
        .unwrap();
        let ins = |id: &str, sid: &str, seq: i64, inp: u64, out: u64, ts: i64| {
            let data = json!({
                "model": { "id": "gpt-5.4" },
                "tokens": { "input": inp, "output": out },
                "time": { "created": ts, "completed": ts + 300 }
            })
            .to_string();
            conn.execute(
                "INSERT INTO session_message VALUES (?1,?2,'assistant',?3,?4,?5,?6)",
                rusqlite::params![id, sid, seq, ts, ts + 300, data],
            )
            .unwrap();
        };
        ins("m-p-1", "oc-p", 1, r_in, r_out, t0);
        ins("m-sub-1", "oc-sub", 1, a_in, a_out, t0 + 1000);
        // Cloned pre-fork message (seq 1 <= fork_seq 1) must be excluded!
        ins("m-fork-clone", "oc-fork-v2", 1, r_in, r_out, t0);
        // Authentic post-fork message (seq 2 > fork_seq 1) must be kept!
        ins("m-fork-new", "oc-fork-v2", 2, b_in, b_out, t0 + 3000);
        drop(conn);

        let mut store = open_priced_store();
        let stats = sync_live_source(&mut store, &source).unwrap();
        assert!(stats.errors.is_empty(), "{:?}", stats.errors);
        assert_eq!(stats.events_inserted, 3, "cloned fork message excluded");

        let loaded = settings::load(&store).unwrap();
        let ctx = Ctx {
            store: &store,
            now_ms: range.to_ms,
            settings: &loaded,
        };
        // Total = $6 + $3 + $1 = $10.00 across 3 requests (NOT $16 / 4 req)
        let ov = overview(&ctx, range).unwrap();
        assert_eq!(ov.requests, 3);
        close(ov.cost_usd, 10.0);

        let grouped = sessions(
            &ctx,
            &SessionQuery {
                range: Some(range),
                group_by_task: Some(true),
                limit: 50,
                offset: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(grouped.len(), 2);
        let p = grouped.iter().find(|s| s.session_id == "oc-p").unwrap();
        assert_eq!(p.requests, 2);
        close(p.cost_usd, 9.0);
        assert_eq!(p.child_count, Some(1));
        let f = grouped
            .iter()
            .find(|s| s.session_id == "oc-fork-v2")
            .unwrap();
        assert_eq!(f.requests, 1);
        close(f.cost_usd, 1.0);
        assert_eq!(f.child_count, None);
    }

    // -------------------------------------------------------------------------
    // 3. ZCode missing/cross-project guards + lazy arrival (A) + agent_breakdown (B)
    // -------------------------------------------------------------------------
    {
        let proj_a = tmp.path().join("zc-ab-proj-a");
        let proj_b = tmp.path().join("zc-ab-proj-b");
        fs::create_dir_all(proj_a.join(".git")).unwrap();
        fs::create_dir_all(proj_b.join(".git")).unwrap();
        let dir_a = proj_a.to_string_lossy().to_string();
        let dir_b = proj_b.to_string_lossy().to_string();

        let zc_root = tmp.path().join("zc-ab-home");
        let db_path = zc_root.join("cli/db/db.sqlite");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (
                id TEXT PRIMARY KEY,
                title TEXT,
                directory TEXT,
                time_created INTEGER,
                time_updated INTEGER,
                task_type TEXT,
                parent_id TEXT
             );
             CREATE TABLE model_usage (
                id TEXT PRIMARY KEY,
                provider_id TEXT,
                model_id TEXT,
                input_tokens INTEGER,
                output_tokens INTEGER,
                reasoning_tokens INTEGER,
                cache_read_input_tokens INTEGER,
                cache_creation_input_tokens INTEGER,
                duration_ms INTEGER,
                time_to_first_token_ms INTEGER,
                status TEXT,
                started_at INTEGER,
                session_id TEXT
             );",
        )
        .unwrap();
        let t0 = ts_ms(17, 12, 0, 0);
        // Sync 1: d1 references missing parent d-root; x1 references cross-project root s-other
        conn.execute(
            "INSERT INTO session VALUES ('s-other','Other Root',?1,?2,?3,'interactive',NULL)",
            rusqlite::params![&dir_a, t0, t0 + 1000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('x1','Cross Child',?1,?2,?3,'subagent','s-other')",
            rusqlite::params![&dir_b, t0 + 1000, t0 + 2000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session VALUES ('d1','Dangling Child',?1,?2,?3,'subagent','d-root')",
            rusqlite::params![&dir_a, t0 + 2000, t0 + 3000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage VALUES ('mu-x1','p','gpt-5.4',?1,?2,0,0,0,500,100,'completed',?3,'x1')",
            rusqlite::params![b_in as i64, b_out as i64, t0 + 1000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage VALUES ('mu-d1','p','gpt-5.4',?1,?2,0,0,0,500,100,'completed',?3,'d1')",
            rusqlite::params![b_in as i64, b_out as i64, t0 + 2000],
        )
        .unwrap();

        let mut store = open_priced_store();
        let source = ZCodeSource::new(&zc_root);
        let s1 = sync_live_source(&mut store, &source).unwrap();
        assert!(s1.errors.is_empty(), "{:?}", s1.errors);
        assert_eq!(s1.events_inserted, 2);

        let loaded1 = settings::load(&store).unwrap();
        let ctx1 = Ctx {
            store: &store,
            now_ms: range.to_ms,
            settings: &loaded1,
        };
        let p1 = sessions(
            &ctx1,
            &SessionQuery {
                range: Some(range),
                group_by_task: Some(true),
                limit: 50,
                offset: 0,
                ..Default::default()
            },
        )
        .unwrap();
        // Both x1 (cross-project) and d1 (missing parent) remain standalone
        assert_eq!(p1.len(), 2);
        assert!(p1
            .iter()
            .any(|s| s.session_id == "x1" && s.agent_breakdown.is_none()));
        assert!(p1
            .iter()
            .any(|s| s.session_id == "d1" && s.agent_breakdown.is_none()));

        // Sync 2: d-root arrives with its own usage ($3) -> d1 lazily rolls into d-root with agent_breakdown
        conn.execute(
            "INSERT INTO session VALUES ('d-root','Lazy Root',?1,?2,?3,'interactive',NULL)",
            rusqlite::params![&dir_a, t0 + 1500, t0 + 4000],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage VALUES ('mu-droot','p','gpt-5.4',?1,?2,0,0,0,500,100,'completed',?3,'d-root')",
            rusqlite::params![a_in as i64, a_out as i64, t0 + 3500],
        )
        .unwrap();
        drop(conn);

        let s2 = sync_live_source(&mut store, &source).unwrap();
        assert!(s2.errors.is_empty(), "{:?}", s2.errors);

        let loaded2 = settings::load(&store).unwrap();
        let ctx2 = Ctx {
            store: &store,
            now_ms: range.to_ms,
            settings: &loaded2,
        };
        // Total = x1 ($1) + d-root ($3) + d1 ($1) = $5.00 across 3 requests, zero double counting
        let ov2 = overview(&ctx2, range).unwrap();
        assert_eq!(ov2.requests, 3);
        close(ov2.cost_usd, 5.0);

        let p2 = sessions(
            &ctx2,
            &SessionQuery {
                range: Some(range),
                group_by_task: Some(true),
                limit: 50,
                offset: 0,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(p2.len(), 2);
        let droot = p2
            .iter()
            .find(|s| s.session_id == "d-root")
            .expect("d-root present");
        assert_eq!(droot.requests, 2);
        close(droot.cost_usd, 4.0);
        let bd = droot
            .agent_breakdown
            .as_ref()
            .expect("d-root agent_breakdown after lazy arrival");
        assert_eq!(bd.len(), 2);
        close(bd.iter().map(|b| b.cost_usd).sum::<f64>(), 4.0);
        assert!(bd
            .iter()
            .any(|b| b.agent_id == "main" && (b.cost_usd - 3.0).abs() < 1e-6));
        assert!(bd
            .iter()
            .any(|b| b.agent_id == "d1" && (b.cost_usd - 1.0).abs() < 1e-6));

        let x1 = p2
            .iter()
            .find(|s| s.session_id == "x1")
            .expect("cross-project x1 still standalone");
        assert_eq!(x1.requests, 1);
        close(x1.cost_usd, 1.0);
        assert_eq!(x1.agent_breakdown, None);
    }
}
