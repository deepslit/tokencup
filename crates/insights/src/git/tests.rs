use tokencup_model::Harness;

use super::*;

fn usage(branch: Option<&str>, ts_ms: i64, cost_usd: f64, session: &str) -> Usage {
    Usage {
        ts_ms,
        branch: branch.map(str::to_owned),
        harness: Harness::Codex,
        session: session.into(),
        cost_usd,
        tokens: TokenCounts {
            output: 5,
            ..Default::default()
        },
    }
}

fn commit(hash: &str, parent: Option<&str>, ts_ms: i64, mine: bool) -> Commit {
    Commit {
        hash: hash.into(),
        first_parent: parent.map(str::to_owned),
        ts_ms,
        mine,
        files: 1,
        added: 2,
        ..Default::default()
    }
}

fn fixture() -> (RepoHistory, Vec<Usage>) {
    let mut merge = commit("merge", Some("other"), 30, true);
    merge.second_parent = Some("feature".into());
    merge.subject = "Merge pull request #7 from org/pr-7".into();
    merge.pr_number = Some(7);
    let mut squash = commit("squash", Some("merge"), 60, true);
    squash.subject = "Squash this (#8)".into();
    squash.pr_number = Some(8);
    let mut feature = commit("squashed", Some("merge"), 50, true);
    feature.subject = "Squash this".into();
    let repo = RepoHistory {
        tips: BTreeMap::from([
            ("main".into(), "squash".into()),
            ("pr-8".into(), "squashed".into()),
        ]),
        commits: vec![
            commit("base", None, 10, true),
            commit("other", Some("base"), 20, false),
            commit("feature", Some("base"), 22, true),
            merge,
            feature,
            squash,
        ],
        pr_members: BTreeMap::from([("merge".into(), vec!["feature".into()])]),
    };
    let events = vec![
        usage(None, 10, 1.0, "a"),
        usage(Some("main"), 11, 2.0, "a"),
        usage(Some("pr-7"), 20, 4.0, "b"),
        usage(None, 21, 8.0, "c"),
        usage(Some("main"), 30, 16.0, "d"),
        usage(Some("pr-8"), 50, 32.0, "e"),
        usage(Some("pr-8"), 55, 64.0, "e"),
        usage(Some("main"), 60, 128.0, "h"),
        usage(Some("main"), 61, 256.0, "h"),
        usage(Some("unknown"), 20, 512.0, "unknown"),
    ];
    (repo, events)
}

#[test]
fn attribution_honors_branch_windows_pr_members_and_open_usage() {
    let (repo, events) = fixture();
    let result = attribution::attribute(&repo, &events);
    assert_eq!(
        result.branches,
        vec![
            Some("main"),
            Some("main"),
            Some("pr-7"),
            Some("main"),
            Some("pr-8"),
            Some("main")
        ]
    );
    assert_eq!(
        result.starts,
        vec![None, Some(10), Some(10), Some(20), Some(30), Some(30)]
    );
    assert_eq!(
        result.events,
        vec![vec![0], vec![], vec![2, 3], vec![3, 4], vec![5], vec![7]]
    );
    assert_eq!(result.prs[&3].commits, vec![2]);
    assert_eq!(result.prs[&3].events, vec![2, 3]);
    assert_eq!(result.prs[&5].events, vec![5, 6, 7]);
    assert_eq!(result.open, vec![8, 9]);
}

#[test]
fn view_sums_distinct_usage_and_pages_by_cursor() {
    let (repo, events) = fixture();
    let mut view = GitView::default();
    let range = TimeRange {
        from_ms: 0,
        to_ms: 100,
    };
    add_project(
        &mut view,
        &mut BTreeMap::new(),
        &ProjectSource {
            id: "fixture".into(),
            name: "Fixture".into(),
            root: "fixture".into(),
            repo: Some("fixture".into()),
        },
        &repo,
        &events,
        range,
        false,
    );
    assert_eq!((view.summary.commits, view.summary.prs), (5, 2));
    assert_eq!(view.summary.committed_cost_usd, 253.0);
    assert_eq!(view.summary.uncommitted_cost_usd, 768.0);
    let mut query = CommitQuery {
        range,
        prs_only: true,
        include_others: false,
        sort: Some(CommitSort::CostDesc),
        limit: 1,
        cursor: None,
    };
    let first = view.commits(&query);
    assert_eq!(first.total, 2);
    assert_eq!(
        (first.rows[0].hash.as_str(), first.rows[0].cost_usd),
        ("squash", 224.0)
    );
    assert_eq!((first.rows[0].requests, first.rows[0].sessions), (3, 2));
    query.cursor = first.next_cursor;
    let second = view.commits(&query);
    assert_eq!(
        (second.rows[0].hash.as_str(), second.rows[0].cost_usd),
        ("merge", 12.0)
    );
    assert!(second.next_cursor.is_none());
    query.prs_only = false;
    query.include_others = true;
    query.limit = 10;
    query.cursor = None;
    query.sort = Some(CommitSort::LinesDesc);
    let ordinary = view.commits(&query);
    assert_eq!(ordinary.total, 6);
    assert_eq!(
        ordinary
            .rows
            .iter()
            .find(|row| row.hash == "other")
            .unwrap()
            .requests,
        0
    );
    assert_eq!(
        ordinary
            .rows
            .iter()
            .find(|row| row.hash == "merge")
            .unwrap()
            .cost_usd,
        24.0
    );
}

#[test]
fn pr_includes_own_commits_when_someone_else_merges_them() {
    let (mut repo, events) = fixture();
    repo.commits[3].mine = false;
    let range = TimeRange {
        from_ms: 30,
        to_ms: 31,
    };
    let mut view = GitView::default();
    add_project(
        &mut view,
        &mut BTreeMap::new(),
        &ProjectSource {
            id: "fixture".into(),
            name: "Fixture".into(),
            root: "fixture".into(),
            repo: Some("fixture".into()),
        },
        &repo,
        &events,
        range,
        false,
    );
    let mut query = CommitQuery {
        range,
        prs_only: true,
        include_others: false,
        sort: None,
        limit: 10,
        cursor: None,
    };
    assert_eq!(view.summary.prs, 1);
    assert_eq!(view.summary.commits, 0);
    assert_eq!(view.commits(&query).rows[0].cost_usd, 12.0);
    query.prs_only = false;
    assert_eq!(view.commits(&query).total, 0);
    query.include_others = true;
    assert_eq!(view.commits(&query).rows[0].cost_usd, 0.0);
}

#[test]
fn new_or_legacy_settings_are_off() -> Result<()> {
    let mut store = tokencup_store::Store::open_in_memory()?;
    assert!(enabled_projects(&crate::settings::load(&store)?).is_empty());
    store.kv_set("settings", &serde_json::json!({"language": "en"}))?;
    assert!(enabled_projects(&crate::settings::load(&store)?).is_empty());
    Ok(())
}
