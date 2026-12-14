use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use chrono::DateTime;
use rusqlite::{Connection, Result};
use tokencup_collector::{common::dir_from_env_or_home, default_sources};
use tokencup_model::{Harness, QuotaSnapshot};

use crate::{db, status::single_line, MISSING_DB};

pub(crate) fn report(path: Option<&Path>, now_ms: i64) -> String {
    let mut lines = vec![format!(
        "Database: {}",
        path.map(|path| single_line(&path.to_string_lossy()))
            .unwrap_or_else(|| "app data directory unavailable".into())
    )];
    let conn = path.and_then(|path| db::open(path).ok());
    let schema = match conn.as_ref().map(tokencup_store::schema_version) {
        Some(Err(error @ tokencup_store::StoreError::NewerSchema(_))) => return error.to_string(),
        Some(Ok(version)) => Some(version),
        _ => None,
    };
    lines.push(format!(
        "Schema version: {}",
        schema.map_or_else(|| "unavailable".into(), |version| version.to_string())
    ));
    let data = conn.as_ref().and_then(|conn| read(conn, now_ms).ok());
    if data.is_none() {
        if path.is_none_or(|path| matches!(path.try_exists(), Ok(false))) {
            lines.push(MISSING_DB.into());
        } else {
            lines.push("tokencup: could not read usage data".into());
        }
    }
    let last = data
        .as_ref()
        .and_then(|data| data.last_event_ms)
        .and_then(DateTime::from_timestamp_millis)
        .map(|ts| ts.to_rfc3339())
        .unwrap_or_else(|| {
            if data.is_some() {
                "none"
            } else {
                "unavailable"
            }
            .into()
        });
    lines.push(format!("Last event: {last}"));

    let detected: BTreeSet<_> = default_sources()
        .into_iter()
        .filter(|source| source.watch_roots().iter().any(|root| root.is_dir()))
        .map(|source| source.harness())
        .collect();
    lines.push("Sources (detected / data directory / retained events)".into());
    for harness in Harness::ALL {
        let found = detected.contains(&harness);
        let directory = found || sqlite_data_dir(harness).is_some_and(|path| path.is_dir());
        let events = data.as_ref().map_or_else(
            || "unavailable".into(),
            |data| {
                data.counts
                    .get(&harness)
                    .copied()
                    .unwrap_or_default()
                    .to_string()
            },
        );
        lines.push(format!(
            "  {}: {} / {} / {events}",
            harness.as_str(),
            if found { "yes" } else { "no" },
            if directory { "present" } else { "missing" },
        ));
    }

    lines.push("Latest quota snapshot ages".into());
    match data {
        Some(data) if !data.quotas.is_empty() => {
            let mut accounts = BTreeMap::<Harness, usize>::new();
            for snapshot in data.quotas {
                // Account keys and labels can identify a person. An ordinal
                // still distinguishes multiple accounts for each harness.
                let ordinal = accounts.entry(snapshot.harness).or_default();
                *ordinal += 1;
                let age = now_ms.saturating_sub(snapshot.fetched_ms).max(0) / 1000;
                lines.push(format!(
                    "  {} account {ordinal}: {}h {}m {}s ago",
                    snapshot.harness.as_str(),
                    age / 3600,
                    (age / 60) % 60,
                    age % 60,
                ));
            }
        }
        Some(_) => lines.push("  none".into()),
        None => lines.push("  unavailable".into()),
    }
    lines.join("\n")
}

struct Diagnostics {
    last_event_ms: Option<i64>,
    counts: BTreeMap<Harness, u64>,
    quotas: Vec<QuotaSnapshot>,
}

fn read(conn: &Connection, now_ms: i64) -> Result<Diagnostics> {
    let tx = conn.unchecked_transaction()?;
    let last_event_ms = tx.query_row("SELECT MAX(ts_ms) FROM events", [], |row| row.get(0))?;
    let quotas = db::latest_snapshots(&tx, now_ms)?;
    let mut counts = BTreeMap::new();
    {
        let mut stmt = tx.prepare("SELECT harness, COUNT(*) FROM events GROUP BY harness")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let harness = Harness::parse(row.get_ref(0)?.as_str()?);
            *counts.entry(harness).or_default() += row.get::<_, u64>(1)?;
        }
    }
    tx.commit()?;
    Ok(Diagnostics {
        last_event_ms,
        counts,
        quotas,
    })
}

// These detectors require a database file, so check for the parent
// separately when the directory exists and the file is still missing.
fn sqlite_data_dir(harness: Harness) -> Option<PathBuf> {
    match harness {
        Harness::Mcode => {
            let root = ["MINIMAX_DATA_DIR", "MAVIS_DATA_DIR"]
                .into_iter()
                .filter_map(|var| std::env::var(var).ok())
                .map(|value| value.trim().to_owned())
                .find(|value| !value.is_empty())
                .map(PathBuf::from)
                .or_else(|| {
                    tokencup_collector::common::home_dir().map(|home| home.join(".minimax"))
                })?;
            Some(root.join("v2/sqlite"))
        }
        Harness::Opencode => {
            let db = std::env::var_os("OPENCODE_DB")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| "opencode.db".into());
            let db = if db.is_absolute() {
                db
            } else {
                dir_from_env_or_home("XDG_DATA_HOME", ".local/share")?
                    .join("opencode")
                    .join(db)
            };
            db.parent().map(Path::to_path_buf)
        }
        Harness::Zcode => Some(dir_from_env_or_home("ZCODE_HOME", ".zcode")?.join("cli/db")),
        _ => None,
    }
}
