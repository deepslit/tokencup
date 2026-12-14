use std::collections::BTreeSet;
use std::path::Path;
use std::process::{Command, Output};

use tokencup_model::GitSettings;

use super::*;

fn git(dir: &Path, args: &[&str], author: Option<&str>) -> std::io::Result<Output> {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("empty-git-config"))
        .env(
            "GIT_AUTHOR_EMAIL",
            author.unwrap_or("worker@example.invalid"),
        )
        .env("GIT_COMMITTER_EMAIL", "worker@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .args(["-c", "user.name=Fixture", "-c", "commit.gpgSign=false"])
        .args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.output()
}

#[test]
fn empty_setting_has_no_reader_and_never_checks_spawn_permission() {
    let allowed = |_: &mut dyn FnMut()| panic!("off must never reach the subprocess gate");
    assert!(Reader::for_project(Path::new("fixture"), "one", &[], &allowed).is_none());
    assert!(Reader::for_project(Path::new("fixture"), "one", &["two".into()], &allowed).is_none());
}

#[test]
fn incremental_history_in_a_throwaway_repo() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    match git(dir, &["--version"], None) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        result => assert!(result?.status.success()),
    }
    let invoke = |args: &[&str], author| {
        let output = git(dir, args, author).unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    invoke(&["init", "-b", "main", "--template="], None);
    invoke(&["config", "user.email", "worker@example.invalid"], None);
    std::fs::write(dir.join("initial.rs"), "fn main() {}\n")?;
    invoke(&["add", "initial.rs"], None);
    invoke(&["commit", "-m", "initial"], None);
    let allowed = |operation: &mut dyn FnMut()| {
        operation();
        true
    };
    let enabled = ["fixture".to_owned()];
    let reader = Reader::for_project(dir, "fixture", &enabled, &allowed).unwrap();
    let repo_id = reader.probe()?;
    let now = 1_767_225_600_000;
    let initial = reader.refresh(&BTreeMap::new(), || Ok(BTreeSet::new()), now)?;
    assert_eq!(initial.commits.len(), 1);
    assert_eq!(initial.commits[0].added, 1);
    assert!(initial.commits[0].mine);
    let hashes = initial
        .commits
        .into_iter()
        .map(|commit| commit.hash)
        .collect();
    let start = reader.calls().len();
    assert!(reader
        .refresh(
            &initial.tips,
            || panic!("unchanged tips skip stored hashes"),
            now
        )?
        .commits
        .is_empty());
    assert_eq!(&reader.calls()[start..], &["for-each-ref"]);

    invoke(&["switch", "-c", "feature/7"], None);
    std::fs::write(dir.join("logo.bin"), [0_u8, 1, 2])?;
    invoke(&["mv", "initial.rs", "renamed.ts"], None);
    invoke(&["add", "logo.bin"], None);
    invoke(&["commit", "-m", "功能"], None);
    std::fs::write(dir.join("renamed.ts"), "let x = 1;\n")?;
    invoke(
        &["commit", "-am", "Other author"],
        Some("other@example.invalid"),
    );
    invoke(&["switch", "main"], None);
    invoke(
        &[
            "merge",
            "--no-ff",
            "-m",
            "Merge pull request #7 from fixture/feature/7",
            "feature/7",
        ],
        None,
    );
    let update = reader.refresh(&initial.tips, || Ok(hashes), now)?;
    assert_eq!(update.commits.len(), 3);
    let renamed = update.commits.iter().find(|c| c.subject == "功能").unwrap();
    assert_eq!((renamed.files, renamed.added, renamed.removed), (2, 0, 0));
    let other = update.commits.iter().find(|c| !c.mine).unwrap();
    assert_eq!(other.languages["TypeScript"].added, 1);
    let merge = update
        .commits
        .iter()
        .find(|c| c.pr_number == Some(7))
        .unwrap();
    assert_eq!(merge.files, 3);
    assert_eq!(update.pr_members[&merge.hash].len(), 2);
    assert!(update.pr_members[&merge.hash].contains(&other.hash));
    assert_eq!(reader.probe()?, repo_id);
    assert!(reader
        .refresh(
            &update.tips,
            || panic!("unchanged tips skip stored hashes"),
            now
        )?
        .commits
        .is_empty());
    let cancelled = |_: &mut dyn FnMut()| false;
    let reader = Reader::for_project(dir, "fixture", &enabled, &cancelled).unwrap();
    assert!(matches!(
        reader.refresh(
            &update.tips,
            || panic!("paused reader skips stored hashes"),
            now
        ),
        Err(ReadError::Paused)
    ));
    assert!(reader.calls().is_empty());
    Ok(())
}

#[test]
fn disabling_drops_history_and_a_late_refresh_cannot_resurrect_it() -> StoreResult<()> {
    let mut db = Store::open_in_memory()?;
    db.conn.execute(
        "INSERT INTO projects (id, root_path, name) VALUES ('a','fixture-a','a'), ('b','fixture-b','b')",
        [],
    )?;
    let settings = |ids: &[&str]| {
        serde_json::json!({
            "git": {"projectIds": ids},
        })
    };
    db.kv_set("settings", &settings(&["a", "b"]))?;
    let a = db.git_source("a")?.unwrap();
    let b = db.git_source("b")?.unwrap();
    let commit = Commit {
        hash: "example".into(),
        mine: true,
        ..Default::default()
    };
    let update = Refresh {
        tips: BTreeMap::from([("main".into(), commit.hash.clone())]),
        commits: vec![commit],
        ..Default::default()
    };
    assert!(db.save_git_refresh(&a, "fixture", 1, Some(&update))?);
    assert!(db.save_git_refresh(&b, "fixture", 2, None)?);
    assert_eq!(db.git_history("fixture")?.commits.len(), 1);
    let prefs: AppSettings = serde_json::from_value(serde_json::json!({
        "language": "en", "theme": "system", "currency": "USD",
        "subscriptions": [], "quotaNetworkEnabled": [], "quotaPollMinutes": 5,
        "quotaAlertPercent": 90, "launchOnStartup": false, "redactProjectsInShare": true,
        "widget": {"enabled": true, "size": "regular", "alwaysOnTop": true,
                   "clickThrough": false, "hideOnFullscreen": true, "opacity": 0.9},
        "widgetHotkey": "",
    }))?;
    let mut prefs = prefs;
    prefs.git = Some(GitSettings {
        project_ids: vec!["b".into()],
    });
    db.save_project_settings(&prefs)?;
    assert!(db.git_source("a")?.unwrap().repo.is_none());
    assert_eq!(
        db.git_source("b")?.unwrap().repo.as_deref(),
        Some("fixture")
    );
    assert!(!db.save_git_refresh(&a, "fixture", 3, Some(&update))?);
    prefs.git = None;
    db.save_project_settings(&prefs)?;
    assert!(db.git_repo_read_at("fixture")?.is_none());
    for table in [
        "git_branch_tips",
        "git_commits",
        "git_language_lines",
        "git_pr_members",
    ] {
        let count: u64 =
            db.conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })?;
        assert_eq!(count, 0);
    }
    Ok(())
}
