#![allow(clippy::collapsible_if, clippy::too_many_arguments)]
//! Regression tests for TC-001-R03:
//! 1. Raw & grouped session search consistency across Time / Cost / Duration sorts,
//!    pagination (50/page), project / global, and subscription/device-scoped paths.
//! 2. Time-range-scoped reasoning effort (`efforts`) matching and display across
//!    parents, children, cross-day ranges, case-insensitivity, and empty efforts.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{TimeZone, Utc};
use tempfile::{Builder, TempDir};
use tokencup_insights::{project, projects, sessions, sessions_scoped, settings, Ctx};
use tokencup_model::{
    DeviceScope, Harness, RequestCapture, SessionKind, SessionLineage, SessionMeta, SessionQuery,
    SessionSort, Subscription, TimeRange, TokenCounts, UsageEvent, UsageSink,
};
use tokencup_pricing::PriceTable;
use tokencup_store::Store;

fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9,
        "expected {expected:.9}, got {actual:.9}"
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
    std::fs::create_dir_all(&base).expect("ensure non-tmp base dir");
    Builder::new()
        .prefix("tokencup-r03-test-")
        .tempdir_in(base)
        .expect("create non-tmp tempdir")
}

fn open_priced_store() -> Store {
    let mut store = Store::open_in_memory().expect("open store in memory");
    store.set_pricer(Arc::new(PriceTable::bundled()));
    store
}

fn collect_all_paged_ids(
    ctx: &Ctx<'_>,
    base: &SessionQuery,
    scope: Option<&DeviceScope>,
    page_size: u32,
) -> Vec<String> {
    let mut all = Vec::new();
    let mut offset = 0_u32;
    loop {
        let mut q = base.clone();
        q.limit = page_size;
        q.offset = offset;
        let page = sessions_scoped(ctx, &q, scope).expect("sessions_scoped");
        let n = page.len() as u32;
        for row in page {
            all.push(row.session_id);
        }
        if n < page_size {
            break;
        }
        offset += page_size;
        assert!(offset < 10_000, "pagination loop guard triggered");
    }
    all
}

fn assert_unique_set(ids: &[String], label: &str) -> BTreeSet<String> {
    let set: BTreeSet<String> = ids.iter().cloned().collect();
    assert_eq!(
        set.len(),
        ids.len(),
        "{label}: pagination returned duplicate IDs (total={}, unique={})",
        ids.len(),
        set.len()
    );
    set
}

fn make_gpt54_event(
    id: &str,
    session_id: &str,
    cwd: &str,
    branch: Option<&str>,
    ts_ms: i64,
    effort: Option<&str>,
    is_subagent: bool,
) -> UsageEvent {
    UsageEvent {
        id: id.into(),
        harness: Harness::Codex,
        session_id: session_id.into(),
        cwd: Some(cwd.into()),
        project_id: None,
        git_branch: branch.map(str::to_owned),
        model: "gpt-5.4".into(),
        ts_ms,
        // Bundled gpt-5.4: 100k * $2.50/1M + 50k * $15.00/1M = $1.00 exact
        tokens: TokenCounts {
            input: 100_000,
            output: 50_000,
            ..Default::default()
        },
        cost_usd: None,
        latency_ms: Some(400),
        ttft_ms: Some(70),
        timing_estimated: false,
        tool_calls: 1,
        tool_names: vec![],
        is_error: false,
        capture: RequestCapture {
            observed: true,
            error_kind: None,
            effort: effort.map(str::to_owned),
        },
        is_subagent,
    }
}

#[test]
fn r03_raw_and_grouped_search_consistent_across_sorts_scopes_and_pagination() {
    let tmp = new_workspace_tmp();
    let proj_dir = tmp.path().join("r03_2001_repo");
    std::fs::create_dir_all(proj_dir.join(".git")).unwrap();
    let cwd = proj_dir.to_string_lossy().into_owned();

    let mut store = open_priced_store();
    let newest_ms = Utc
        .with_ymd_and_hms(2026, 12, 15, 20, 0, 0)
        .unwrap()
        .timestamp_millis();
    let step_ms = 60_000_i64;

    let mut events_batch = Vec::with_capacity(2002);
    for i in 1..=2001_u32 {
        let sid = format!("R{i}");
        let ts = newest_ms - i64::from(i - 1) * step_ms;
        store
            .upsert_session(SessionMeta {
                harness: Harness::Codex,
                session_id: sid.clone(),
                cwd: Some(cwd.clone()),
                git_branch: Some("wip-branch-only".into()),
                title: Some(format!("Root Task R{i}")),
                started_ms: ts - 10_000,
                last_active_ms: ts,
                source_path: None,
                project_id: None,
            })
            .unwrap();
        store
            .record_session_lineage(
                Harness::Codex,
                &sid,
                SessionLineage {
                    session_kind: Some(SessionKind::Main),
                    effort: Some("medium".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        events_batch.push(make_gpt54_event(
            &format!("codex:{sid}:1"),
            &sid,
            &cwd,
            Some("wip-branch-only"),
            ts,
            Some("medium"),
            false,
        ));
    }

    let r2001_ts = newest_ms - 2000 * step_ms;
    let child_ts = r2001_ts - 30_000;
    let child_id = "R2001-child-unique";
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: child_id.into(),
            cwd: Some(cwd.clone()),
            git_branch: Some("wip-branch-only".into()),
            title: Some("Root Task R2001".into()),
            started_ms: child_ts - 5_000,
            last_active_ms: child_ts,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .record_session_lineage(
            Harness::Codex,
            child_id,
            SessionLineage {
                parent_session_id: Some("R2001".into()),
                parent_call_id: None,
                agent_role: Some("unique-marker".into()),
                agent_path: Some("/root/unique-marker".into()),
                session_kind: Some(SessionKind::Subagent),
                effort: Some("high".into()),
            },
        )
        .unwrap();
    events_batch.push(make_gpt54_event(
        &format!("codex:{child_id}:1"),
        child_id,
        &cwd,
        Some("wip-branch-only"),
        child_ts,
        Some("high"),
        true,
    ));
    assert_eq!(store.insert_events(events_batch).unwrap(), 2002);

    let mut app_settings = settings::defaults();
    app_settings.subscriptions.push(Subscription {
        id: "chatgpt-pro".into(),
        label: "ChatGPT Pro".into(),
        harnesses: vec![Harness::Codex],
        model_prefixes: vec![],
        monthly_usd: 200.0,
        billing_day: 1,
        since_ms: None,
        billing_source: None,
    });
    let range = TimeRange {
        from_ms: Utc
            .with_ymd_and_hms(2026, 12, 10, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
        to_ms: Utc
            .with_ymd_and_hms(2026, 12, 16, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
    };
    let ctx = Ctx {
        store: &store,
        now_ms: range.to_ms,
        settings: &app_settings,
    };

    let pid = projects(&ctx, range).unwrap()[0].id.clone();
    let proj_summary = project(&ctx, &pid, range).unwrap().unwrap();
    close(proj_summary.cost_usd, 2002.0);
    assert_eq!(proj_summary.requests, 2002);

    let expected_all_raw: BTreeSet<String> = (1..=2001_u32)
        .map(|i| format!("R{i}"))
        .chain(std::iter::once(child_id.to_owned()))
        .collect();
    let expected_medium_raw: BTreeSet<String> = (1..=2001_u32).map(|i| format!("R{i}")).collect();
    let expected_all_roots: BTreeSet<String> = (1..=2001_u32).map(|i| format!("R{i}")).collect();

    let scopes: [(&str, Option<DeviceScope>); 3] = [
        ("unscoped", None),
        (
            "subscription",
            Some(DeviceScope {
                devices: vec![],
                subscription: Some("chatgpt-pro".into()),
                model: None,
                project_id: None,
            }),
        ),
        (
            "model_filter",
            Some(DeviceScope {
                devices: vec![],
                subscription: None,
                model: Some("gpt-5.4".into()),
                project_id: None,
            }),
        ),
    ];

    for (scope_name, scope) in &scopes {
        for (proj_label, proj_opt) in [("project", Some(pid.clone())), ("global", None)] {
            for sort in [SessionSort::Time, SessionSort::Cost, SessionSort::Duration] {
                let full_traverse = (*scope_name == "unscoped" && proj_label == "project")
                    || (sort == SessionSort::Time
                        && (proj_label == "project" || *scope_name == "unscoped"));

                // 1. Raw branch search: 2,002 hits.
                let q_branch_raw = SessionQuery {
                    range: Some(range),
                    project_id: proj_opt.clone(),
                    search: Some("wip-branch-only".into()),
                    group_by_task: Some(false),
                    sort: Some(sort),
                    ..Default::default()
                };
                if full_traverse {
                    let branch_raw = collect_all_paged_ids(&ctx, &q_branch_raw, scope.as_ref(), 50);
                    let branch_raw_set = assert_unique_set(
                        &branch_raw,
                        &format!("{scope_name}/{proj_label}/raw/branch/{sort:?}"),
                    );
                    assert_eq!(
                        branch_raw_set,
                        expected_all_raw,
                        "{scope_name}/{proj_label}/raw/branch/{sort:?} expected 2,002 hits, got {}",
                        branch_raw_set.len()
                    );
                } else {
                    for (offset, expected_len) in [(0, 50), (1000, 50), (2000, 2), (2050, 0)] {
                        let mut q = q_branch_raw.clone();
                        q.limit = 50;
                        q.offset = offset;
                        let page =
                            sessions_scoped(&ctx, &q, scope.as_ref()).expect("sessions_scoped");
                        assert_eq!(
                            page.len(),
                            expected_len,
                            "{scope_name}/{proj_label}/raw/branch/{sort:?} offset={offset}"
                        );
                    }
                }

                // 2. Raw effort search ("medium"): 2,001 hits.
                let q_medium_raw = SessionQuery {
                    range: Some(range),
                    project_id: proj_opt.clone(),
                    search: Some("medium".into()),
                    group_by_task: Some(false),
                    sort: Some(sort),
                    ..Default::default()
                };
                if full_traverse {
                    let medium_raw = collect_all_paged_ids(&ctx, &q_medium_raw, scope.as_ref(), 50);
                    let medium_raw_set = assert_unique_set(
                        &medium_raw,
                        &format!("{scope_name}/{proj_label}/raw/medium/{sort:?}"),
                    );
                    assert_eq!(
                        medium_raw_set,
                        expected_medium_raw,
                        "{scope_name}/{proj_label}/raw/medium/{sort:?} expected 2,001 hits, got {}",
                        medium_raw_set.len()
                    );
                } else {
                    for (offset, expected_len) in [(0, 50), (1000, 50), (2000, 1), (2050, 0)] {
                        let mut q = q_medium_raw.clone();
                        q.limit = 50;
                        q.offset = offset;
                        let page =
                            sessions_scoped(&ctx, &q, scope.as_ref()).expect("sessions_scoped");
                        assert_eq!(
                            page.len(),
                            expected_len,
                            "{scope_name}/{proj_label}/raw/medium/{sort:?} offset={offset}"
                        );
                    }
                }

                // 3. Grouped branch & medium search: 2,001 root tasks.
                for search_term in ["wip-branch-only", "medium"] {
                    let q_grp = SessionQuery {
                        range: Some(range),
                        project_id: proj_opt.clone(),
                        search: Some(search_term.into()),
                        group_by_task: Some(true),
                        sort: Some(sort),
                        ..Default::default()
                    };
                    if full_traverse {
                        let grp_ids = collect_all_paged_ids(&ctx, &q_grp, scope.as_ref(), 50);
                        let grp_set = assert_unique_set(
                            &grp_ids,
                            &format!("{scope_name}/{proj_label}/grouped/{search_term}/{sort:?}"),
                        );
                        assert_eq!(
                            grp_set, expected_all_roots,
                            "{scope_name}/{proj_label}/grouped/{search_term}/{sort:?} expected 2,001 hits, got {}",
                            grp_set.len()
                        );
                    } else {
                        for (offset, expected_len) in [(0, 50), (1000, 50), (2000, 1), (2050, 0)] {
                            let mut q = q_grp.clone();
                            q.limit = 50;
                            q.offset = offset;
                            let page =
                                sessions_scoped(&ctx, &q, scope.as_ref()).expect("sessions_scoped");
                            assert_eq!(
                                page.len(),
                                expected_len,
                                "{scope_name}/{proj_label}/grouped/{search_term}/{sort:?} offset={offset}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn r03_effort_range_scoping_display_search_case_children_and_empty() {
    let tmp = new_workspace_tmp();
    let proj_dir = tmp.path().join("r03_effort_repo");
    std::fs::create_dir_all(proj_dir.join(".git")).unwrap();
    let cwd = proj_dir.to_string_lossy().into_owned();

    let mut store = open_priced_store();
    let early_ms = Utc
        .with_ymd_and_hms(2026, 12, 10, 10, 0, 0)
        .unwrap()
        .timestamp_millis();
    let current_ms = Utc
        .with_ymd_and_hms(2026, 12, 15, 10, 0, 0)
        .unwrap()
        .timestamp_millis();

    // R1: early xhigh ($1) + current medium ($1)
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "R1".into(),
            cwd: Some(cwd.clone()),
            git_branch: Some("main".into()),
            title: Some("Effort Scoped Task R1".into()),
            started_ms: early_ms,
            last_active_ms: current_ms,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .record_session_lineage(
            Harness::Codex,
            "R1",
            SessionLineage {
                session_kind: Some(SessionKind::Main),
                effort: Some("medium,xhigh".into()),
                ..Default::default()
            },
        )
        .unwrap();

    // R1-child: early XHIGH (uppercase!) ($1) + current None/empty ($1)
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "R1-child".into(),
            cwd: Some(cwd.clone()),
            git_branch: Some("main".into()),
            title: Some("Effort Scoped Task R1".into()),
            started_ms: early_ms + 60_000,
            last_active_ms: current_ms + 60_000,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .record_session_lineage(
            Harness::Codex,
            "R1-child",
            SessionLineage {
                parent_session_id: Some("R1".into()),
                agent_role: Some("worker".into()),
                session_kind: Some(SessionKind::Subagent),
                effort: Some("XHIGH".into()),
                ..Default::default()
            },
        )
        .unwrap();

    // R2: parent active ONLY in early day (xhigh, $1); child active ONLY in current day (low, $1).
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "R2".into(),
            cwd: Some(cwd.clone()),
            git_branch: Some("main".into()),
            title: Some("Cross Day Parent R2".into()),
            started_ms: early_ms + 120_000,
            last_active_ms: early_ms + 120_000,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .record_session_lineage(
            Harness::Codex,
            "R2",
            SessionLineage {
                session_kind: Some(SessionKind::Main),
                effort: Some("xhigh".into()),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "R2-child".into(),
            cwd: Some(cwd.clone()),
            git_branch: Some("main".into()),
            title: Some("Cross Day Parent R2".into()),
            started_ms: current_ms + 120_000,
            last_active_ms: current_ms + 120_000,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .record_session_lineage(
            Harness::Codex,
            "R2-child",
            SessionLineage {
                parent_session_id: Some("R2".into()),
                agent_role: Some("sub-low".into()),
                session_kind: Some(SessionKind::Subagent),
                effort: Some("low".into()),
                ..Default::default()
            },
        )
        .unwrap();

    // R3: early high ($1) + current empty effort ($1)
    store
        .upsert_session(SessionMeta {
            harness: Harness::Codex,
            session_id: "R3".into(),
            cwd: Some(cwd.clone()),
            git_branch: Some("main".into()),
            title: Some("Empty Effort Current R3".into()),
            started_ms: early_ms + 180_000,
            last_active_ms: current_ms + 180_000,
            source_path: None,
            project_id: None,
        })
        .unwrap();
    store
        .record_session_lineage(
            Harness::Codex,
            "R3",
            SessionLineage {
                session_kind: Some(SessionKind::Main),
                effort: Some("high".into()),
                ..Default::default()
            },
        )
        .unwrap();

    let events = vec![
        make_gpt54_event(
            "e:r1:early",
            "R1",
            &cwd,
            Some("main"),
            early_ms,
            Some("xhigh"),
            false,
        ),
        make_gpt54_event(
            "e:r1:cur",
            "R1",
            &cwd,
            Some("main"),
            current_ms,
            Some("medium"),
            false,
        ),
        make_gpt54_event(
            "e:r1c:early",
            "R1-child",
            &cwd,
            Some("main"),
            early_ms + 60_000,
            Some("XHIGH"),
            true,
        ),
        make_gpt54_event(
            "e:r1c:cur",
            "R1-child",
            &cwd,
            Some("main"),
            current_ms + 60_000,
            None,
            true,
        ),
        make_gpt54_event(
            "e:r2:early",
            "R2",
            &cwd,
            Some("main"),
            early_ms + 120_000,
            Some("xhigh"),
            false,
        ),
        make_gpt54_event(
            "e:r2c:cur",
            "R2-child",
            &cwd,
            Some("main"),
            current_ms + 120_000,
            Some("low"),
            true,
        ),
        make_gpt54_event(
            "e:r3:early",
            "R3",
            &cwd,
            Some("main"),
            early_ms + 180_000,
            Some("high"),
            false,
        ),
        make_gpt54_event(
            "e:r3:cur",
            "R3",
            &cwd,
            Some("main"),
            current_ms + 180_000,
            None,
            false,
        ),
    ];
    assert_eq!(store.insert_events(events).unwrap(), 8);

    let mut app_settings = settings::defaults();
    app_settings.subscriptions.push(Subscription {
        id: "chatgpt-pro".into(),
        label: "ChatGPT Pro".into(),
        harnesses: vec![Harness::Codex],
        model_prefixes: vec![],
        monthly_usd: 200.0,
        billing_day: 1,
        since_ms: None,
        billing_source: None,
    });
    let current_range = TimeRange {
        from_ms: Utc
            .with_ymd_and_hms(2026, 12, 15, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
        to_ms: Utc
            .with_ymd_and_hms(2026, 12, 16, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
    };
    let full_range = TimeRange {
        from_ms: Utc
            .with_ymd_and_hms(2026, 12, 9, 0, 0, 0)
            .unwrap()
            .timestamp_millis(),
        to_ms: current_range.to_ms,
    };
    let ctx = Ctx {
        store: &store,
        now_ms: full_range.to_ms,
        settings: &app_settings,
    };
    let pid = projects(&ctx, full_range).unwrap()[0].id.clone();

    let sub_scope = DeviceScope {
        devices: vec![],
        subscription: Some("chatgpt-pro".into()),
        model: None,
        project_id: None,
    };

    // --- Current range assertions ---
    for scope in [None, Some(&sub_scope)] {
        for grouped in [false, true] {
            for sort in [SessionSort::Time, SessionSort::Cost, SessionSort::Duration] {
                for q_term in ["xhigh", "XHIGH", "high", "HIGH"] {
                    let hits = sessions_scoped(
                        &ctx,
                        &SessionQuery {
                            range: Some(current_range),
                            project_id: Some(pid.clone()),
                            search: Some(q_term.into()),
                            group_by_task: Some(grouped),
                            sort: Some(sort),
                            limit: 50,
                            offset: 0,
                            ..Default::default()
                        },
                        scope,
                    )
                    .unwrap();
                    assert!(
                        hits.is_empty(),
                        "current range search '{q_term}' (grouped={grouped}, sort={sort:?}, scoped={}) must be 0, got {:?}",
                        scope.is_some(),
                        hits.iter().map(|h| &h.session_id).collect::<Vec<_>>()
                    );
                }
            }
        }
    }

    // Current range display check (grouped & raw) + unchanged cost & requests ($4.00 / 4 reqs)
    let cur_grouped = sessions(
        &ctx,
        &SessionQuery {
            range: Some(current_range),
            project_id: Some(pid.clone()),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cur_grouped.len(), 3);
    close(cur_grouped.iter().map(|r| r.cost_usd).sum(), 4.0);
    assert_eq!(cur_grouped.iter().map(|r| r.requests).sum::<u64>(), 4);

    let r1_cur = cur_grouped.iter().find(|r| r.session_id == "R1").unwrap();
    assert_eq!(r1_cur.efforts.as_deref(), Some(&["medium".to_string()][..]));
    assert_eq!(
        r1_cur.own.as_ref().unwrap().efforts.as_deref(),
        Some(&["medium".to_string()][..])
    );
    assert_eq!(r1_cur.children.as_ref().unwrap()[0].efforts, None);
    close(r1_cur.cost_usd, 2.0);
    assert_eq!(r1_cur.requests, 2);

    let r2_cur = cur_grouped.iter().find(|r| r.session_id == "R2").unwrap();
    assert_eq!(
        r2_cur.efforts.as_deref(),
        Some(&["low".to_string()][..]),
        "inactive parent R2's out-of-range xhigh must NOT pollute current range"
    );
    assert_eq!(r2_cur.own.as_ref().unwrap().efforts, None);
    close(r2_cur.cost_usd, 1.0);
    assert_eq!(r2_cur.requests, 1);

    let r3_cur = cur_grouped.iter().find(|r| r.session_id == "R3").unwrap();
    assert_eq!(
        r3_cur.efforts, None,
        "R3 with empty effort in current range must NOT display out-of-range high"
    );
    close(r3_cur.cost_usd, 1.0);
    assert_eq!(r3_cur.requests, 1);

    let cur_raw = sessions(
        &ctx,
        &SessionQuery {
            range: Some(current_range),
            project_id: Some(pid.clone()),
            group_by_task: Some(false),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cur_raw.len(), 4);
    assert_eq!(
        cur_raw
            .iter()
            .find(|r| r.session_id == "R1")
            .unwrap()
            .efforts
            .as_deref(),
        Some(&["medium".to_string()][..])
    );
    assert_eq!(
        cur_raw
            .iter()
            .find(|r| r.session_id == "R3")
            .unwrap()
            .efforts,
        None
    );

    // --- Expanded full range assertions ---
    let full_grouped = sessions(
        &ctx,
        &SessionQuery {
            range: Some(full_range),
            project_id: Some(pid.clone()),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    close(full_grouped.iter().map(|r| r.cost_usd).sum(), 8.0);
    assert_eq!(full_grouped.iter().map(|r| r.requests).sum::<u64>(), 8);

    let r1_full = full_grouped.iter().find(|r| r.session_id == "R1").unwrap();
    let r1_effs: BTreeSet<String> = r1_full
        .efforts
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.to_lowercase())
        .collect();
    assert_eq!(
        r1_effs,
        BTreeSet::from(["medium".to_string(), "xhigh".to_string()])
    );

    let xhigh_hits = sessions(
        &ctx,
        &SessionQuery {
            range: Some(full_range),
            project_id: Some(pid),
            search: Some("xhigh".into()),
            group_by_task: Some(true),
            limit: 50,
            offset: 0,
            ..Default::default()
        },
    )
    .unwrap();
    let xhigh_ids: BTreeSet<String> = xhigh_hits.into_iter().map(|r| r.session_id).collect();
    assert_eq!(
        xhigh_ids,
        BTreeSet::from(["R1".to_string(), "R2".to_string()])
    );
}
