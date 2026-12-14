use std::fs;
use std::path::Path;

use chrono::Utc;
use tokencup_collector::project::ProjectResolver;
use tokencup_model::{MergeSignal, ProjectSuggestionKind, TokenCounts};

use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn session(id: &str, cwd: &Path, start: i64, end: i64, branch: &str) -> SessionMeta {
    SessionMeta {
        harness: Harness::Codex,
        session_id: id.into(),
        project_id: None,
        cwd: Some(normalize_cwd(&cwd.to_string_lossy()).unwrap()),
        git_branch: Some(branch.into()),
        title: None,
        started_ms: start,
        last_active_ms: end,
        source_path: None,
    }
}

fn cost(store: &mut Store, session: &SessionMeta, amount: f64, ts_ms: i64) -> TestResult {
    store.insert_events(vec![UsageEvent {
        id: format!("cost-{}", session.session_id),
        harness: session.harness,
        session_id: session.session_id.clone(),
        cwd: session.cwd.clone(),
        project_id: None,
        git_branch: session.git_branch.clone(),
        cost_usd: Some(amount),
        model: "synthetic".into(),
        ts_ms,
        tokens: TokenCounts::default(),
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: false,
        tool_calls: 0,
        tool_names: Vec::new(),
        is_error: false,
        capture: Default::default(),
        is_subagent: false,
    }])?;
    Ok(())
}

#[test]
fn recorded_remote_merges_missing_checkout_into_the_verified_id() -> TestResult {
    let temp = tempfile::tempdir()?;
    let main = temp.path().join("render-cli");
    let missing = temp.path().join("render-worktrees/issue-101");
    let archived = temp.path().join("codex/archived_sessions");
    fs::create_dir(missing.parent().unwrap())?;
    fs::create_dir_all(&archived)?;

    let mut store = Store::open_in_memory()?;
    store.resolver = Some(ProjectResolver::with_dirs(None, None, &[]));
    let now = Utc::now().timestamp_millis();
    let mut worker = session("deleted-worktree", &missing, now, now + 3, "issue-101");
    let filename = "rollout-deleted-worktree.jsonl";
    worker.source_path = Some(
        temp.path()
            .join("codex/sessions")
            .join(filename)
            .to_string_lossy()
            .into(),
    );
    fs::write(
        archived.join(filename),
        include_str!("../../../fixtures/codex/project-git.jsonl")
            .replace("${WORKTREE}", worker.cwd.as_deref().unwrap()),
    )?;
    store.write_session(worker.clone())?;
    cost(&mut store, &worker, 1.0, now)?;
    let old_id = store.project_records()?[0].id.clone();

    // Simulate an already-ingested session with no queue entry.
    store.conn.execute("DELETE FROM project_git_pending", [])?;
    let codex = CodexSource::new(temp.path().join("codex"));
    store.refresh_project_git(Some(&codex))?;
    assert!(!project_git::backlog(&store.conn)?);
    assert_eq!(store.project_records()?.len(), 1);

    fs::create_dir_all(main.join(".git"))?;
    fs::write(
        main.join(".git/config"),
        "[remote \"origin\"]\nurl = git@github.com:synthetic/render-cli.git\n",
    )?;
    let main_session = session("main-checkout", &main, now, now + 9, "main");
    store.write_session(main_session)?;
    let records = store.project_records()?;
    assert_eq!(records.len(), 1);
    assert_ne!(records[0].id, old_id);
    assert_eq!(records[0].paths.len(), 2);
    assert_eq!(
        store.canonical_project_id(&old_id)?,
        Some(records[0].id.clone())
    );
    assert_eq!(
        store
            .get_session(Harness::Codex, &worker.session_id)?
            .unwrap()
            .project_id,
        Some(records[0].id.clone())
    );
    let rollups = store.rollup_groups("2000-01-01", "2100-01-01", Default::default())?;
    assert_eq!(rollups[0].project_id, records[0].id);

    // New observations are queued even after the one-time backfill marker.
    let second = session(
        "fresh-worktree",
        &temp.path().join("fresh"),
        now,
        now + 1,
        "main",
    );
    store.write_session(second.clone())?;
    let mut second = second;
    second.source_path = Some(archived.join("fresh.jsonl").to_string_lossy().into());
    fs::write(
        second.source_path.as_deref().unwrap(),
        include_str!("../../../fixtures/codex/project-git.jsonl")
            .replace("deleted-worktree", &second.session_id)
            .replace("${WORKTREE}", second.cwd.as_deref().unwrap()),
    )?;
    store.write_session(second)?;
    assert!(project_git::backlog(&store.conn)?);
    store.refresh_project_git(Some(&codex))?;
    assert_eq!(store.project_records()?[0].paths.len(), 3);
    assert!(!project_git::backlog(&store.conn)?);
    Ok(())
}

#[test]
fn a_seen_worktree_keeps_its_checkout_after_deletion() -> TestResult {
    let temp = tempfile::tempdir()?;
    let main = temp.path().join("render-cli");
    let worktree = temp.path().join("render-worktrees/issue-101");
    let admin = main.join(".git/worktrees/issue-101");
    fs::create_dir_all(&worktree)?;
    fs::create_dir_all(&admin)?;
    fs::write(admin.join("commondir"), "../..")?;
    fs::write(
        main.join(".git/config"),
        "[remote \"origin\"]\nurl = https://github.com/synthetic/render-cli.git\n",
    )?;
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}", admin.display()),
    )?;
    let mut store = Store::open_in_memory()?;
    store.resolver = Some(ProjectResolver::with_dirs(None, None, &[]));
    store.write_session(session("main", &main, 0, 10, "main"))?;
    store.write_session(session("worktree", &worktree, 1, 3, "issue-101"))?;
    let main_id = store.project_records()?[0].id.clone();
    fs::remove_file(worktree.join(".git"))?;
    fs::remove_dir(&worktree)?;
    fs::remove_file(admin.join("commondir"))?;
    fs::remove_dir(&admin)?;

    store.refresh_missing_projects()?;
    let child = session("later", &worktree.join("src"), 2, 3, "issue-101");
    store.write_session(child)?;
    let records = store.project_records()?;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].id, main_id);
    assert_eq!(records[0].paths.len(), 3);
    assert_eq!(
        records[0].remote.as_deref(),
        Some("github.com/synthetic/render-cli")
    );
    Ok(())
}

// Stored records let these fixtures exercise the read APIs with arbitrary
// paths, including OS containers, without resolving any of them on disk.
fn project(store: &Store, id: &str, root: &str, remote: Option<&str>) -> TestResult {
    store.conn.execute(
        "INSERT INTO projects (id, root_path, base_name, name, remote) VALUES (?1, ?2, ?3, ?3, ?4)",
        params![id, root, file_name(root), remote],
    )?;
    Ok(())
}

fn hide_project(store: &Store, id: &str) -> TestResult {
    store
        .conn
        .execute("UPDATE projects SET hidden = 1 WHERE id = ?", [id])?;
    Ok(())
}

fn observed(store: &Store, id: &str, index: i64, start: i64, end: i64, branch: &str) -> TestResult {
    store.conn.execute(
        "INSERT INTO sessions (harness, session_id, project_id, started_ms, last_active_ms, git_branch)
         VALUES ('codex', ?, ?, ?, ?, ?)",
        params![format!("{id}-{index}"), id, start, end, branch],
    )?;
    Ok(())
}

fn rollup(store: &Store, id: &str, days_ago: u64, cost: f64) -> TestResult {
    let date = chrono::Local::now().date_naive() - chrono::Days::new(days_ago);
    store.conn.execute(
        "INSERT INTO daily_rollups
         (local_date, harness, cwd, model, requests, errors, input, output, cache_read, cache_write,
          cache_write_1h, reasoning, cost_usd, cache_savings_usd, sessions, project_id)
         VALUES (?, 'codex', ?, 'fixture', 1, 0, 0, 0, 0, 0, 0, 0, ?, 0, 1, ?)",
        params![date.to_string(), id, cost, id],
    )?;
    Ok(())
}

fn cached_path(store: &Store, id: &str, cwd: &str, facts: Option<ProjectFacts>) -> TestResult {
    let facts = facts.unwrap_or_else(|| ProjectFacts {
        root: cwd.into(),
        keys: Vec::new(),
        remote: None,
        name_hint: file_name(cwd).into(),
        method: ProjectMethod::Missing,
        linked_worktree: None,
    });
    store.conn.execute(
        "INSERT INTO cwd_map (cwd, canonical, facts, missing, project_id) VALUES (?1, ?1, ?2, ?3, ?4)",
        params![cwd, serde_json::to_string(&facts)?, facts.method == ProjectMethod::Missing, id],
    )?;
    Ok(())
}

fn assert_no_suggestions(store: &Store, ids: &[&str]) -> TestResult {
    assert!(store.project_suggestions()?.is_empty());
    for id in ids {
        assert!(store.project_merge_candidates(id)?.is_empty());
    }
    Ok(())
}

#[test]
fn round_two_merge_precision_regressions() -> TestResult {
    let store = Store::open_in_memory()?;
    let temp = std::env::temp_dir();
    let temp_key = normalize_cwd(&temp.to_string_lossy()).unwrap_or_default();
    let drive = if path_key(&temp_key).starts_with("b:/") {
        "z"
    } else {
        "b"
    };
    let projects: Vec<(String, String)> =
        serde_json::from_str(include_str!("../../../fixtures/project-merge/round-2.json"))?;
    for (id, root) in &projects {
        project(&store, id, &root.replace("${DRIVE}", drive), None)?;
    }
    rollup(&store, "child", 0, 10.0)?;
    rollup(&store, "generic-left", 0, 1.0)?;
    observed(&store, "child", 0, 0, 10, "feature-module")?;
    observed(&store, "leaf", 0, 20, 30, "feature-module")?;
    observed(&store, "overlap", 0, 100, 200, "main")?;
    observed(&store, "branch", 0, 100, 100, "feature-observer")?;
    observed(&store, "observer", 0, 110, 110, "feature-observer")?;
    observed(&store, "observer", 1, 120, 120, "main")?;
    rollup(&store, "overlap", 0, 1.0)?;
    rollup(&store, "branch", 0, 1.0)?;

    for id in [
        "scratch-r1",
        "scratch-r2",
        "scratch-solo",
        "temp-tool-child",
        "generic-right",
    ] {
        assert!(store.project_merge_candidates(id)?.is_empty(), "{id}");
    }

    let suggestions = store.project_suggestions()?;
    assert_eq!(suggestions.len(), 2);
    let group = &suggestions[0];
    assert_eq!(group.kind, ProjectSuggestionKind::LikelyPart);
    assert_eq!(group.target_id.as_deref(), Some("parent"));
    assert_eq!(group.project_ids, ["parent", "child", "leaf"]);
    assert_eq!(group.score, Some(0.6));
    assert_eq!(
        group.signals.as_deref(),
        Some([MergeSignal::Nested].as_slice())
    );
    let same_name = &suggestions[1];
    assert_eq!(same_name.kind, ProjectSuggestionKind::SameName);
    assert_eq!(same_name.project_ids, ["named-left", "named-right"]);

    let candidates = store.project_merge_candidates("observer")?;
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].signals, [MergeSignal::SharedBranch]);
    assert_eq!(candidates[1].signals, [MergeSignal::ConcurrentSessions]);
    assert_eq!(candidates[1].project_id, "overlap");
    assert!((candidates[1].score - 0.35).abs() < 1e-9);
    Ok(())
}

#[test]
fn ranking_uses_recent_cost_and_filters_hidden_and_aliased_projects() -> TestResult {
    let temp = tempfile::tempdir()?;
    let db = temp.path().join("ranking.db");
    let store = Store::open(&db)?;
    let issue = "b:/fixture/atlas-worktrees/issue-101";
    project(&store, "main", "b:/fixture/atlas-cli", None)?;
    project(&store, "worker", issue, None)?;
    project(&store, "control", "b:/fixture/control", None)?;
    project(&store, "alias", "b:/fixture/alias", None)?;
    cached_path(&store, "worker", issue, None)?;
    observed(&store, "main", 0, 0, 1_000, "refs/remotes/origin/feature-x")?;
    observed(&store, "worker", 0, 25, 30, "refs/heads/feature-x")?;
    observed(&store, "worker", 1, 35, 55, "feature-x")?;
    observed(&store, "control", 0, 0, 1_000, "feature-y")?;
    observed(&store, "alias", 0, 0, 1_000, "feature-x")?;
    rollup(&store, "main", 0, 5.0)?;
    rollup(&store, "control", 0, 2.0)?;
    rollup(&store, "worker", 100, 100.0)?;
    store.conn.execute(
        "UPDATE projects SET alias_of = 'main' WHERE id = 'alias'",
        [],
    )?;

    let reader = Store::open_read_only(&db)?;
    let initial = reader.project_merge_candidates("worker")?;
    assert_eq!(initial.len(), 2);
    assert_eq!(initial[0].project_id, "main");
    assert_eq!(initial[1].project_id, "control");
    assert_eq!(
        initial[0].signals,
        [
            MergeSignal::WorktreeFolder,
            MergeSignal::SharedBranch,
            MergeSignal::ConcurrentSessions,
            MergeSignal::FolderGone,
        ]
    );
    assert!((initial[0].score - 0.8479).abs() < 1e-9);
    assert!(reader.project_merge_candidates("alias")?.is_empty());
    assert!(reader.project_merge_candidates("main")?.is_empty());
    let groups = reader.project_suggestions()?;
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].project_ids, ["main", "worker"]);
    assert_eq!(groups[0].signals, Some(initial[0].signals.clone()));

    hide_project(&store, "control")?;
    assert_eq!(reader.project_merge_candidates("worker")?.len(), 1);
    assert!(reader.project_merge_candidates("control")?.is_empty());
    rollup(&store, "worker", 0, 10.0)?;
    assert!(reader.project_merge_candidates("worker")?.is_empty());
    assert_eq!(
        reader.project_merge_candidates("main")?[0].project_id,
        "worker"
    );
    Ok(())
}

#[test]
fn default_and_detached_branches_are_never_shared_evidence() -> TestResult {
    for branch in [
        "main",
        "master",
        "develop",
        "dev",
        "trunk",
        "HEAD",
        "gh-pages",
        "release",
        " ",
        "refs/heads/MaIn",
        "refs/remotes/origin/HEAD",
        "(no branch)",
        "detached HEAD",
        "(HEAD detached at ab12cd3)",
        "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef",
    ] {
        let store = Store::open_in_memory()?;
        project(&store, "target", "b:/fixture/aster", None)?;
        project(&store, "source", "b:/fixture/birch", None)?;
        observed(&store, "target", 0, 0, 10, branch)?;
        observed(&store, "source", 0, 20, 30, branch)?;
        assert_no_suggestions(&store, &["source", "target"])?;
    }
    Ok(())
}

#[test]
fn branch_rarity_counts_projects_instead_of_sessions() -> TestResult {
    let store = Store::open_in_memory()?;
    for (i, id) in ["aster", "birch", "cedar"].into_iter().enumerate() {
        project(&store, id, &format!("b:/fixture/{id}"), None)?;
        for j in 0..3 {
            let start = i as i64 * 100 + j;
            observed(&store, id, j, start, start, "feature-x")?;
        }
    }
    hide_project(&store, "cedar")?;
    assert_no_suggestions(&store, &["aster", "birch", "cedar"])?;
    store.conn.execute(
        "UPDATE sessions SET git_branch = 'feature-y' WHERE project_id = 'cedar'",
        [],
    )?;
    assert_eq!(
        store.project_merge_candidates("birch")?[0].signals,
        [MergeSignal::SharedBranch]
    );
    assert!(store.project_suggestions()?.is_empty());
    Ok(())
}

#[test]
fn concurrency_requires_two_sessions_sixty_percent_and_at_most_two_overlaps() -> TestResult {
    let store = Store::open_in_memory()?;
    for id in ["aster", "birch", "cedar", "dahlia"] {
        project(&store, id, &format!("b:/fixture/{id}"), None)?;
        rollup(&store, id, 0, 1.0)?;
        observed(&store, id, 0, 0, 100, "main")?;
    }
    for id in ["worker", "single"] {
        project(&store, id, &format!("b:/fixture/{id}"), None)?;
    }
    for (i, start) in [10, 20, 30, 110, 120].into_iter().enumerate() {
        observed(&store, "worker", i as i64, start, start, "main")?;
    }
    observed(&store, "single", 0, 50, 60, "main")?;
    assert_no_suggestions(&store, &["worker", "single"])?;

    hide_project(&store, "dahlia")?;
    hide_project(&store, "cedar")?;
    assert_no_suggestions(&store, &["worker", "single"])?;
    store.conn.execute(
        "DELETE FROM sessions WHERE project_id IN ('cedar', 'dahlia')",
        [],
    )?;
    let candidates = store.project_merge_candidates("worker")?;
    assert_eq!(candidates.len(), 2);
    assert!(candidates
        .iter()
        .all(|item| item.signals == [MergeSignal::ConcurrentSessions]));
    assert!(store.project_merge_candidates("single")?.is_empty());
    assert!(store.project_suggestions()?.is_empty());
    store.conn.execute(
        "UPDATE sessions SET started_ms = 130 WHERE session_id = 'worker-2'",
        [],
    )?;
    assert_no_suggestions(&store, &["worker"])?;
    Ok(())
}

#[test]
fn container_roots_do_not_take_nested_children() -> TestResult {
    let home = tokencup_collector::common::home_dir().unwrap();
    let temp = std::env::temp_dir();
    let home = normalize_cwd(&home.to_string_lossy()).unwrap();
    let temp = normalize_cwd(&temp.to_string_lossy()).unwrap();
    for root in [
        &home,
        &temp,
        "b:/",
        "b:/fixture/AppData",
        "b:/fixture/Desktop",
        "b:/fixture/Documents",
        "b:/fixture/Downloads",
    ] {
        let store = Store::open_in_memory()?;
        let child = format!("{}/work", root.trim_end_matches('/'));
        let child = if cfg!(windows) {
            child.to_ascii_uppercase()
        } else {
            child
        };
        project(&store, "container", root, None)?;
        project(&store, "child", &child, None)?;
        rollup(&store, "child", 0, 10.0)?;
        observed(&store, "container", 0, 0, 10, "feature-x")?;
        observed(&store, "child", 0, 20, 30, "feature-x")?;
        assert_no_suggestions(&store, &["container", "child"])?;
    }
    Ok(())
}

#[test]
fn scratch_projects_only_get_structural_candidates_and_never_lead_or_join_a_group() -> TestResult {
    let temp = std::env::temp_dir().join("b44/scratch-20261128-album");
    let temp = normalize_cwd(&temp.to_string_lossy()).unwrap();
    for root in [
        temp.as_str(),
        "b:/fixture/AppData/Local/Temp/claude/123/scratchpad/scratch-20261128-album",
        "b:/fixture/AppData/Roaming/Claude/scratch-workspaces/123/scratch-20261128-album",
        "b:/fixture/side-session-notes/scratch-20261128-album",
    ] {
        let store = Store::open_in_memory()?;
        project(&store, "scratch", root, None)?;
        project(
            &store,
            "main",
            "b:/fixture/checkout/scratch-20261128-album",
            None,
        )?;
        rollup(&store, "main", 0, 1.0)?;
        assert_no_suggestions(&store, &["scratch", "main"])?;

        store.conn.execute(
            "UPDATE projects SET remote = 'github.com/fixture/album'",
            [],
        )?;
        assert_eq!(
            store.project_merge_candidates("scratch")?[0].signals,
            [MergeSignal::SameRemote, MergeSignal::SameName]
        );
        assert!(store.project_suggestions()?.is_empty());
        rollup(&store, "scratch", 0, 2.0)?;
        assert_no_suggestions(&store, &["scratch", "main"])?;
    }
    Ok(())
}

#[test]
fn date_and_hash_stamps_do_not_supply_similar_name_evidence() -> TestResult {
    let store = Store::open_in_memory()?;
    project(&store, "main", "b:/fixture/studio-tools", None)?;
    rollup(&store, "main", 0, 1.0)?;
    for (id, root) in [
        ("date", "b:/fixture/studio-2026-11-27"),
        ("hash", "b:/fixture/studio-8b5635"),
        ("both", "b:/fixture/studio-2026-11-27-8b5635"),
        ("app", "b:/fixture/app-demo"),
        ("app-copy", "b:/fixture/app-tools"),
    ] {
        project(&store, id, root, None)?;
        cached_path(&store, id, root, None)?;
    }
    assert_no_suggestions(&store, &["date", "hash", "both", "app", "app-copy"])?;
    Ok(())
}

#[test]
fn nested_direction_ignores_cost_and_deduplicates_legacy_pairs() -> TestResult {
    let store = Store::open_in_memory()?;
    project(&store, "child", "b:/fixture/libra/app", None)?;
    project(&store, "parent", "b:/fixture/libra", None)?;
    project(&store, "sibling", "b:/fixture/libra/src/app", None)?;
    rollup(&store, "child", 0, 10.0)?;
    assert_eq!(
        store.project_merge_candidates("child")?[0].project_id,
        "parent"
    );
    assert!(store.project_merge_candidates("parent")?.is_empty());
    let suggestions = store.project_suggestions()?;
    assert_eq!(suggestions.len(), 1);
    assert_eq!(suggestions[0].kind, ProjectSuggestionKind::LikelyPart);
    assert_eq!(suggestions[0].target_id.as_deref(), Some("parent"));
    assert_eq!(suggestions[0].project_ids, ["parent", "child", "sibling"]);
    assert_eq!(suggestions[0].score, Some(0.6));

    observed(&store, "parent", 0, 0, 10, "feature-x")?;
    observed(&store, "parent", 1, 20, 30, "feature-y")?;
    observed(&store, "child", 0, 40, 50, "feature-x")?;
    observed(&store, "sibling", 0, 60, 70, "feature-y")?;
    let suggestions = store.project_suggestions()?;
    assert_eq!(suggestions.len(), 1);
    assert_eq!(suggestions[0].kind, ProjectSuggestionKind::LikelyPart);
    assert_eq!(suggestions[0].target_id.as_deref(), Some("parent"));
    assert_eq!(suggestions[0].project_ids, ["parent", "child", "sibling"]);
    assert_eq!(
        suggestions[0].signals,
        Some(vec![MergeSignal::Nested, MergeSignal::SharedBranch])
    );
    Ok(())
}

#[test]
fn groups_claim_the_best_available_target_without_chains() -> TestResult {
    let store = Store::open_in_memory()?;
    let remote = "github.com/fixture/atlas";
    project(&store, "main", "b:/fixture/atlas", Some(remote))?;
    project(&store, "secondary", "b:/fixture/checkout", Some(remote))?;
    project(&store, "other", "b:/fixture/orion", None)?;
    project(&store, "child", "b:/fixture/checkout/worker", None)?;
    observed(&store, "secondary", 0, 0, 10, "feature-x")?;
    observed(&store, "child", 0, 20, 30, "feature-x")?;
    cached_path(&store, "child", "b:/fixture/orion-worktrees/worker", None)?;
    rollup(&store, "main", 0, 10.0)?;
    rollup(&store, "other", 0, 5.0)?;
    assert_eq!(
        store
            .project_merge_candidates("child")?
            .iter()
            .map(|item| item.project_id.as_str())
            .collect::<Vec<_>>(),
        ["secondary", "other"]
    );
    let groups: Vec<_> = store
        .project_suggestions()?
        .into_iter()
        .filter(|item| item.kind == ProjectSuggestionKind::LikelyPart)
        .collect();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].project_ids, ["main", "secondary"]);
    assert_eq!(groups[1].project_ids, ["other", "child"]);
    assert_eq!(
        groups[0].signals,
        Some(vec![MergeSignal::SameRemote, MergeSignal::SimilarName])
    );
    assert_eq!(
        groups[1].signals,
        Some(vec![MergeSignal::WorktreeFolder, MergeSignal::FolderGone])
    );
    Ok(())
}

#[test]
fn linked_worktrees_are_structural_evidence() -> TestResult {
    let store = Store::open_in_memory()?;
    for (id, root, linked_worktree) in [
        ("main", "b:/fixture/atlas", None),
        (
            "worker",
            "b:/fixture/worker",
            Some("b:/fixture/worker".into()),
        ),
    ] {
        project(&store, id, root, None)?;
        cached_path(
            &store,
            id,
            root,
            Some(ProjectFacts {
                root: "b:/fixture/atlas".into(),
                keys: vec!["git:b:/fixture/atlas/.git".into()],
                remote: None,
                name_hint: "atlas".into(),
                method: ProjectMethod::Git,
                linked_worktree,
            }),
        )?;
    }
    let candidates = store.project_merge_candidates("worker")?;
    assert_eq!(candidates[0].signals, [MergeSignal::LinkedWorktree]);
    assert_eq!(
        store.project_suggestions()?[0].project_ids,
        ["main", "worker"]
    );
    Ok(())
}

#[test]
fn worktree_container_alone_meets_the_banner_threshold() -> TestResult {
    let store = Store::open_in_memory()?;
    project(&store, "main", "b:/fixture/atlas-cli", None)?;
    project(
        &store,
        "worker",
        "b:/fixture/atlas-worktrees/issue-123",
        None,
    )?;
    let suggestions = store.project_suggestions()?;
    assert_eq!(suggestions.len(), 1);
    assert_eq!(suggestions[0].score, Some(0.6));
    assert_eq!(
        suggestions[0].signals,
        Some(vec![MergeSignal::WorktreeFolder])
    );
    assert_eq!(suggestions[0].project_ids, ["main", "worker"]);
    Ok(())
}

#[test]
fn candidates_prioritize_structural_evidence_and_are_limited_to_five() -> TestResult {
    let store = Store::open_in_memory()?;
    let remote = "github.com/fixture/atlas";
    project(&store, "named", "b:/fixture/atlas", None)?;
    project(&store, "rare", "b:/fixture/birch", None)?;
    project(&store, "similar", "b:/fixture/atlas-tools", None)?;
    project(&store, "worker", "b:/fixture/copy/atlas", Some(remote))?;
    for id in ["named", "rare", "similar"] {
        rollup(&store, id, 0, 1.0)?;
    }
    observed(&store, "named", 0, 0, 100, "main")?;
    observed(&store, "rare", 0, 0, 0, "feature-x")?;
    observed(&store, "worker", 0, 10, 10, "feature-x")?;
    observed(&store, "worker", 1, 20, 20, "main")?;
    let candidates = store.project_merge_candidates("worker")?;
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].project_id, "rare");
    assert_eq!(candidates[1].project_id, "named");
    assert!(candidates[0].score < candidates[1].score);
    assert!(store
        .project_suggestions()?
        .iter()
        .all(|item| item.kind != ProjectSuggestionKind::LikelyPart));
    for i in 0..6 {
        let id = format!("checkout-{i}");
        project(&store, &id, &format!("b:/fixture/{id}"), Some(remote))?;
        rollup(&store, &id, 0, 2.0)?;
    }
    let candidates = store.project_merge_candidates("worker")?;
    assert_eq!(candidates.len(), 5);
    assert!(candidates
        .iter()
        .all(|item| item.signals.first() == Some(&MergeSignal::SameRemote)));
    Ok(())
}
