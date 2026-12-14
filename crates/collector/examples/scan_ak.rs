//! Compare both collectors with cc-switch over a rolling seven-day window.
//! Run `cargo run -p tokencup-collector --release --example scan_ak`.
//! An optional RFC 3339 argument sets the end of a historical window.

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fs::File;
use std::io;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, Utc};
use rusqlite::{config::DbConfig, Connection, OpenFlags};
use tokencup_collector::{antigravity::AntigravitySource, common, kimi::KimiSource};
use tokencup_model::{Harness, MemorySink, TokenCounts, UsageSource};
use url::Url;

type Daily = BTreeMap<String, Totals>;

#[derive(Clone, Copy, Default)]
struct Totals {
    requests: u64,
    tokens: TokenCounts,
}

impl Totals {
    fn add(&mut self, other: Self) {
        self.requests += other.requests;
        self.tokens.add(&other.tokens);
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let end = std::env::args()
        .nth(1)
        .map(|end| DateTime::parse_from_rfc3339(&end).map(|time| time.to_utc()))
        .transpose()?
        .unwrap_or_else(Utc::now)
        .timestamp();
    let start = end - 7 * 86_400;
    let baseline = cc_switch_totals(start, end)?;
    let mut sink = MemorySink::default();
    let sources: [Option<Box<dyn UsageSource>>; 2] = [
        AntigravitySource::detect().map(|source| Box::new(source) as Box<dyn UsageSource>),
        KimiSource::detect().map(|source| Box::new(source) as Box<dyn UsageSource>),
    ];
    println!("Window: [{start}, {end}) UTC epoch seconds; daily rows use local time.");
    let mut sync_failed = false;
    for source in sources.into_iter().flatten() {
        let timer = Instant::now();
        let scan = source.sync(&mut sink);
        let first_ms = timer.elapsed().as_millis();
        let timer = Instant::now();
        let repeat = source.sync(&mut sink);
        let repeat_ms = timer.elapsed().as_millis();
        let harness = source.harness();
        println!(
            "\n{}: {} file sets, {} total event IDs, {first_ms} ms first scan; {} new IDs, {repeat_ms} ms rescan",
            harness.as_str(), scan.files_scanned, sink.events.values().filter(|event| event.harness == harness).count(),
            repeat.events_inserted
        );
        if !scan.errors.is_empty() || !repeat.errors.is_empty() {
            eprintln!(
                "{} sync errors: {} on first scan, {} on rescan",
                harness.as_str(),
                scan.errors.len(),
                repeat.errors.len()
            );
            sync_failed = true;
        }
        let mut days = Daily::new();
        let mut projects = HashMap::<_, Totals>::new();
        for event in sink
            .events
            .values()
            .filter(|event| event.harness == harness)
        {
            if !(start * 1000..end * 1000).contains(&event.ts_ms) {
                continue;
            }
            let Some(time) = DateTime::from_timestamp_millis(event.ts_ms) else {
                continue;
            };
            let day = time.with_timezone(&Local).format("%Y-%m-%d").to_string();
            let total = Totals {
                requests: 1,
                tokens: event.tokens,
            };
            days.entry(day).or_default().add(total);
            projects.entry(event.cwd.as_deref()).or_default().add(total);
        }
        let reference = baseline.get(&harness).cloned().unwrap_or_default();
        comparison(&days, &reference);
        let mut projects: Vec<_> = projects.into_iter().collect();
        projects.sort_by_key(|(path, totals)| (std::cmp::Reverse(totals.requests), *path));
        for (path, totals) in projects.into_iter().take(10) {
            // Keep user-specific paths out of shareable comparison output.
            let label = path.map_or_else(
                || "__unknown__".to_owned(),
                |path| format!("project:{:016x}", common::fnv1a64(path.as_bytes())),
            );
            println!(
                "  {label}: {} requests, {} output",
                totals.requests, totals.tokens.output
            );
        }
    }
    if sync_failed {
        return Err("collector sync reported errors".into());
    }
    Ok(())
}

fn comparison(collected: &Daily, reference: &Daily) {
    let keys: std::collections::BTreeSet<_> = collected.keys().chain(reference.keys()).collect();
    println!(
        "day         source      requests        input       output   cache read  cache write"
    );
    let mut ours = Totals::default();
    let mut theirs = Totals::default();
    for key in keys {
        let left = collected.get(key).copied().unwrap_or_default();
        let right = reference.get(key).copied().unwrap_or_default();
        ours.add(left);
        theirs.add(right);
        print_row(key, "Tokencup", left);
        print_row(key, "cc-switch", right);
    }
    print_row("total", "Tokencup", ours);
    print_row("total", "cc-switch", theirs);
    println!(
        "request delta {}, output delta {}",
        delta(ours.requests, theirs.requests),
        delta(ours.tokens.output, theirs.tokens.output)
    );
}

fn print_row(day: &str, label: &str, totals: Totals) {
    let tokens = totals.tokens;
    println!(
        "{day:11} {label:9} {:>10} {:>12} {:>12} {:>12} {:>12}",
        totals.requests, tokens.input, tokens.output, tokens.cache_read, tokens.cache_write
    );
}

fn delta(ours: u64, reference: u64) -> String {
    if reference == 0 {
        "n/a (zero baseline)".to_owned()
    } else {
        format!(
            "{:+.2}%",
            (ours as f64 - reference as f64) * 100.0 / reference as f64
        )
    }
}

fn cc_switch_totals(start: i64, end: i64) -> Result<HashMap<Harness, Daily>, Box<dyn Error>> {
    let path = common::home_dir()
        .ok_or("could not find home directory")?
        .join(".cc-switch/cc-switch.db");
    let mut uri = Url::from_file_path(std::path::absolute(&path)?)
        .map_err(|_| "invalid cc-switch database path")?;
    let wal = path.with_extension("db-wal");
    let active_wal = match wal.metadata() {
        Ok(metadata) => metadata.len() != 0,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let _shm_guard = if active_wal {
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0x1 | 0x2);
        }
        uri.set_query(Some("mode=ro&readonly_shm=1"));
        Some(options.open(path.with_extension("db-shm"))?)
    } else {
        uri.set_query(Some("mode=ro&immutable=1"));
        None
    };
    let db = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )?;
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.busy_timeout(Duration::ZERO)?;
    let mut query = db.prepare(
        "SELECT app_type, date(created_at, 'unixepoch', 'localtime'), COUNT(*),
                SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens), SUM(cache_creation_tokens)
         FROM proxy_request_logs
         WHERE app_type IN ('agy', 'kimi') AND created_at >= ?1 AND created_at < ?2
         GROUP BY 1, 2 ORDER BY 1, 2",
    )?;
    let mut rows = query.query([start, end])?;
    let mut result = HashMap::<Harness, Daily>::new();
    while let Some(row) = rows.next()? {
        let day = row.get(1)?;
        let count = |index| -> Result<u64, Box<dyn Error>> {
            Ok(u64::try_from(
                row.get::<_, Option<i64>>(index)?.unwrap_or_default(),
            )?)
        };
        let totals = Totals {
            requests: count(2)?,
            tokens: TokenCounts {
                input: count(3)?,
                output: count(4)?,
                cache_read: count(5)?,
                cache_write: count(6)?,
                ..TokenCounts::default()
            },
        };
        result
            .entry(Harness::parse(row.get_ref(0)?.as_str()?))
            .or_default()
            .insert(day, totals);
    }
    Ok(result)
}
