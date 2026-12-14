//! Run detected collectors into a disposable database and print project counts.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;

use tokencup_collector::project::{is_path_prefix, normalize_cwd, path_key};
use tokencup_model::{Harness, TimeRange};
use tokencup_store::{ProjectIdentitySink, Store, UsageFilter};

fn main() -> Result<(), Box<dyn Error>> {
    let directory = tempfile::tempdir()?;
    let mut store = Store::open(directory.path().join("validation.db"))?;
    let sources = tokencup_collector::default_sources();
    {
        let mut sink = ProjectIdentitySink::new(&mut store)?;
        for source in &sources {
            let stats = source.sync(&mut sink);
            println!(
                "{}\t{} files\t{} inserted\t{} errors",
                source.harness().as_str(),
                stats.files_scanned,
                stats.events_inserted,
                stats.errors.len()
            );
        }
    }
    {
        let mut sink = ProjectIdentitySink::new(&mut store)?;
        for source in &sources {
            let stats = source.sync(&mut sink);
            println!(
                "repeat {}\t{} changed\t{} inserted\t{} errors",
                source.harness().as_str(),
                stats.files_changed,
                stats.events_inserted,
                stats.errors.len()
            );
        }
    }

    let records = store.project_records()?;
    let roots: HashMap<_, _> = records
        .iter()
        .map(|project| (project.id.as_str(), path_key(&project.root_path)))
        .collect();
    let temp = normalize_cwd(&std::env::temp_dir().to_string_lossy())
        .map(|path| path_key(&path))
        .unwrap_or_default();
    let tokencup_root = "g:/harness\u{6570}\u{636e}\u{770b}\u{677f}";
    let mut tokencup = BTreeMap::<String, bool>::new();
    let mut app = BTreeMap::<String, bool>::new();
    let mut scratch = BTreeMap::<String, bool>::new();
    let mut counts = BTreeMap::<String, BTreeMap<Harness, u64>>::new();
    let mut unassigned = BTreeMap::<Harness, u64>::new();
    store.for_each_event_in_range(
        TimeRange {
            from_ms: i64::MIN,
            to_ms: i64::MAX,
        },
        UsageFilter::default(),
        |row| {
            let event = row.event;
            let root = if let Some(id) = event.project_id {
                *counts
                    .entry(id.clone())
                    .or_default()
                    .entry(event.harness)
                    .or_default() += 1;
                roots.get(id.as_str()).map(String::as_str)
            } else {
                *unassigned.entry(event.harness).or_default() += 1;
                None
            };
            if let Some(cwd) = event.cwd.as_deref().and_then(normalize_cwd) {
                let cwd = path_key(&cwd);
                if is_path_prefix("g:/tokencup-wt", &cwd)
                    || is_path_prefix(&format!("{tokencup_root}/.claude/worktrees"), &cwd)
                {
                    tokencup.insert(cwd.clone(), root == Some(tokencup_root));
                }
                if is_path_prefix("g:/sample-app/app-v2", &cwd) {
                    app.insert(cwd.clone(), root == Some("g:/sample-app/app"));
                }
                if is_path_prefix(&temp, &cwd) {
                    scratch.insert(cwd, root.is_none());
                }
            }
        },
    )?;
    for (label, paths) in [
        ("tokencup worktrees", tokencup),
        ("app-v2", app),
        ("temp", scratch),
    ] {
        let passed = paths.values().filter(|passed| **passed).count();
        println!("{label}\t{passed}/{} distinct cwds", paths.len());
    }
    let mixed = counts.values().filter(|counts| counts.len() >= 2).count();
    println!(
        "{} projects with requests, {mixed} with multiple harnesses",
        counts.len()
    );
    println!(
        "{} identities including session-only projects",
        records.len()
    );
    println!("Unassigned\t{}", breakdown(&unassigned));

    let mut ranking: Vec<_> = records
        .iter()
        .filter_map(|project| {
            let counts = counts.get(&project.id)?;
            Some((&project.name, counts.values().sum::<u64>(), counts))
        })
        .collect();
    ranking.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    for (name, total, counts) in ranking.into_iter().take(15) {
        let name = if name.contains('@') {
            "[redacted]"
        } else {
            name
        };
        println!("{name}\t{total}\t{}", breakdown(counts));
    }
    Ok(())
}

fn breakdown(counts: &BTreeMap<Harness, u64>) -> String {
    counts
        .iter()
        .map(|(harness, count)| format!("{}={count}", harness.as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}
