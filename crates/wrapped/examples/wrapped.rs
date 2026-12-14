//! Print only numerical scan results and harness IDs for headless validation.

use std::env;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{anyhow, Result};
use tokencup_insights::{settings, Ctx};
use tokencup_store::Store;

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let year = args
        .next()
        .and_then(|arg| arg.to_str()?.parse().ok())
        .ok_or_else(|| anyhow!("Usage: wrapped YEAR [TOKENCUP_DB]"))?;
    let db = args
        .next()
        .map(PathBuf::from)
        .or_else(tokencup_store::default_db_path)
        .ok_or_else(|| anyhow!("No Tokencup database path"))?;
    let store = Store::open_read_only(db)?;
    let settings = settings::load(&store)?;
    let ctx = Ctx {
        store: &store,
        settings: &settings,
        now_ms: chrono::Utc::now().timestamp_millis(),
    };
    let start = Instant::now();
    let report = tokencup_wrapped::scan(year, &ctx)?;
    let elapsed = start.elapsed();
    let longest = report.longest_sessions.first();
    println!("year={} scan_ms={}", report.year, elapsed.as_millis());
    println!(
        "harnesses={}",
        report
            .scanned_harnesses
            .iter()
            .map(|h| h.as_str())
            .collect::<Vec<_>>()
            .join(",")
    );
    println!(
        "longest_duration_ms={} longest_compactions={} total_compactions={}",
        longest.map_or(0, |s| s.duration_ms),
        longest.map_or(0, |s| s.compactions),
        report.total_compactions
    );
    println!(
        "prompts={} top_phrase_count={} swear_total={} recap_requests={}",
        report.prompts,
        report.top_phrases.len(),
        report.swearing.total,
        report.recap.requests
    );
    Ok(())
}
