//! Run with `cargo run --release -p tokencup-collector --example scan -- all`.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use chrono::{DateTime, Local, NaiveDate, Utc};
use tokencup_collector::{common::fnv1a64, default_sources};
use tokencup_model::{Harness, MemorySink, TokenCounts, UsageEvent, UsageSource};

#[derive(Default)]
struct Totals {
    requests: u64,
    tokens: TokenCounts,
}

impl Totals {
    fn add(&mut self, event: &UsageEvent) {
        self.requests += 1;
        self.tokens.add(&event.tokens);
    }

    fn print(&self, label: &str) {
        println!(
            "{label}\t{}\t{}\t{}\t{}\t{}",
            self.requests,
            self.tokens.input,
            self.tokens.output,
            self.tokens.cache_read,
            self.tokens.cache_write + self.tokens.cache_write_1h
        );
    }
}

fn scan(source: &dyn UsageSource, window_s: std::ops::Range<i64>, redact_projects: bool) -> bool {
    let mut sink = MemorySink::default();
    let start = Instant::now();
    let first = source.sync(&mut sink);
    let scan_ms = start.elapsed().as_millis();
    let start = Instant::now();
    let second = source.sync(&mut sink);
    let resync_ms = start.elapsed().as_millis();
    println!(
        "{}: files={} events={} errors={} first_ms={scan_ms} resync_ms={resync_ms} resync_new={}",
        source.harness().as_str(),
        first.files_scanned,
        first.events_inserted,
        first.errors.len() + second.errors.len(),
        second.events_inserted
    );

    let mut days = BTreeMap::<NaiveDate, Totals>::new();
    let mut projects = HashMap::<&str, Totals>::new();
    let window_ms = window_s.start * 1000..window_s.end * 1000;
    for event in sink
        .events
        .values()
        .filter(|e| window_ms.contains(&e.ts_ms))
    {
        if let Some(ts) = DateTime::from_timestamp_millis(event.ts_ms) {
            days.entry(ts.with_timezone(&Local).date_naive())
                .or_default()
                .add(event);
        }
        projects
            .entry(event.cwd.as_deref().unwrap_or("__unknown__"))
            .or_default()
            .add(event);
    }

    println!("day\trequests\tinput\toutput\tcache_read\tcache_write");
    for (day, totals) in days {
        totals.print(&day.to_string());
    }
    let mut projects: Vec<_> = projects.into_iter().collect();
    projects.sort_unstable_by(|(path_a, a), (path_b, b)| {
        b.requests.cmp(&a.requests).then_with(|| path_a.cmp(path_b))
    });
    println!("project\trequests\tinput\toutput\tcache_read\tcache_write");
    for (project, totals) in projects.into_iter().take(10) {
        if redact_projects {
            totals.print(&format!("project-{:016x}", fnv1a64(project.as_bytes())));
        } else {
            totals.print(project);
        }
    }
    first.errors.is_empty() && second.errors.is_empty()
}

fn main() -> Result<(), String> {
    // Every known harness; ones without a collector report "logs unavailable".
    let scan_ids: Vec<Harness> = Harness::ALL
        .into_iter()
        .filter(|harness| *harness != Harness::Unknown)
        .collect();
    let mut selection = None;
    let mut redact_projects = false;
    let mut until_s = Utc::now().timestamp();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--redact-projects" => redact_projects = true,
            "--until-epoch-s" => {
                until_s = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .filter(|ts| DateTime::from_timestamp(*ts, 0).is_some())
                    .ok_or("--until-epoch-s requires a Unix timestamp in seconds")?;
            }
            id if selection.is_none()
                && (id == "all" || scan_ids.iter().any(|harness| harness.as_str() == id)) =>
            {
                selection = Some(arg)
            }
            _ => {
                let ids = scan_ids
                    .iter()
                    .map(|harness| harness.as_str())
                    .collect::<Vec<_>>()
                    .join("|");
                return Err(format!(
                    "usage: scan [{ids}|all] [--redact-projects] [--until-epoch-s SECONDS]"
                ));
            }
        }
    }
    let since_s = until_s - 7 * 24 * 60 * 60;
    println!("since_epoch_s={since_s} until_epoch_s={until_s}");
    let selection = selection.as_deref().unwrap_or("all");
    let mut ok = true;
    let sources = default_sources();
    for harness in scan_ids
        .iter()
        .filter(|harness| selection == "all" || harness.as_str() == selection)
    {
        if let Some(source) = sources.iter().find(|source| source.harness() == *harness) {
            ok &= scan(source.as_ref(), since_s..until_s, redact_projects);
        } else {
            println!("{} logs unavailable", harness.as_str());
            ok &= selection == "all";
        }
    }
    ok.then_some(()).ok_or_else(|| "scan failed".into())
}
