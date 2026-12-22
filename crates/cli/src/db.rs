use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, FixedOffset};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, Result, Row};
use serde_json::Value;
use tokencup_collector::project::{is_path_prefix, normalize_cwd, path_key, ProjectResolver};
use tokencup_model::QuotaSnapshot;
use tokencup_store::quota_display::{display_order, reset_to_show};

use crate::status::{Project, Quota, Status};

const MINUTE_MS: i64 = 60_000;
const VISIBLE: &str =
    "imported = 0 AND (project_id IS NULL OR project_id NOT IN (SELECT id FROM projects WHERE hidden))";

pub(crate) fn open(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    conn.busy_timeout(Duration::from_millis(10))?;
    conn.pragma_update(None, "query_only", true)?;
    Ok(conn)
}

pub(crate) fn read_status(
    conn: &Connection,
    now: DateTime<FixedOffset>,
    cwd: Option<&str>,
) -> Result<Status> {
    let tx = conn.unchecked_transaction()?;
    let now_ms = now.timestamp_millis();
    // Use only the saved reporting zone and never change the shell environment.
    let zone = tx
        .query_row(
            "SELECT json_extract(value, '$.statisticsTimeZone') FROM kv
             WHERE key = 'settings' AND json_valid(value)",
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .and_then(|name| jiff::tz::TimeZone::get(&name).ok());
    let midnight = now.date_naive().and_time(chrono::NaiveTime::MIN);
    let midnight_ms = zone
        .and_then(|tz| {
            let stamp = jiff::Timestamp::from_millisecond(now_ms).ok()?;
            Some(
                stamp
                    .to_zoned(tz.clone())
                    .date()
                    .to_zoned(tz)
                    .ok()?
                    .timestamp()
                    .as_millisecond(),
            )
        })
        .unwrap_or_else(|| (midnight - *now.offset()).and_utc().timestamp_millis());
    let (today_cost_usd, today_tokens, has_today_cost) = tx.query_row(
        &format!(
            "SELECT TOTAL(cost_usd), COALESCE(SUM(input + output + cache_read + cache_write + cache_write_1h), 0),
                    COUNT(cost_usd) > 0
             FROM events WHERE ts_ms BETWEEN ?1 AND ?2 AND {VISIBLE}"
        ),
        params![midnight_ms, now_ms],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let output_tokens_per_sec = tx.query_row(
        &format!(
            "SELECT TOTAL(CASE WHEN latency_ms > 0
                THEN output * MIN(1.0, (ts_ms - ?1) * 1.0 / latency_ms)
                ELSE output END) / 60 FROM events
             WHERE ts_ms BETWEEN ?1 AND ?2 AND {VISIBLE}"
        ),
        params![now_ms - MINUTE_MS, now_ms],
        |row| row.get(0),
    )?;
    let active_sessions = tx.query_row(
        &format!(
            "SELECT COUNT(*) FROM (SELECT DISTINCT harness, session_id FROM events
             WHERE ts_ms BETWEEN ?1 AND ?2 AND {VISIBLE})"
        ),
        params![now_ms - 5 * MINUTE_MS, now_ms],
        |row| row.get(0),
    )?;
    let last_event_ms = last_event_ms(&tx)?;
    let quotas = latest_snapshots(&tx, now_ms)?
        .into_iter()
        .enumerate()
        .flat_map(|(subscription, snapshot)| {
            let reset_window = reset_to_show(&snapshot.windows, now_ms).and_then(|chosen| {
                snapshot
                    .windows
                    .iter()
                    .position(|window| std::ptr::eq(window, chosen))
            });
            snapshot
                .windows
                .into_iter()
                .enumerate()
                .filter_map(move |(index, window)| {
                    (window.resets_at_ms.is_none_or(|reset| reset >= now_ms)
                        && window.used_percent.is_finite())
                    .then(|| Quota {
                        order: display_order(&window),
                        subscription,
                        shows_reset: reset_window == Some(index),
                        harness: snapshot.harness,
                        kind: window.kind,
                        label: window.label,
                        used_percent: window.used_percent,
                        resets_at_ms: window.resets_at_ms,
                    })
                })
        })
        .collect();
    let project = match cwd {
        Some(cwd) => resolve_project(&tx, cwd)?,
        None => None,
    };
    let project = if let Some((id, name)) = project {
        let today_cost_usd = tx.query_row(
            "SELECT TOTAL(cost_usd) FROM events WHERE imported = 0 AND project_id = ?1 AND ts_ms BETWEEN ?2 AND ?3",
            params![id, midnight_ms, now_ms],
            |row| row.get(0),
        )?;
        Some(Project {
            id,
            name,
            today_cost_usd,
        })
    } else {
        None
    };
    tx.commit()?;
    Ok(Status {
        today_cost_usd,
        today_tokens,
        output_tokens_per_sec,
        active_sessions,
        project,
        quotas,
        last_event_ms,
        has_today_cost,
    })
}

fn last_event_ms(conn: &Connection) -> Result<Option<i64>> {
    conn.query_row(
        // Seek to the latest event per visible project, plus unattributed
        // usage. A long run of hidden events should cost no extra work.
        "SELECT MAX(latest) FROM (
            SELECT (SELECT ts_ms FROM events WHERE imported = 0 AND project_id IS NULL ORDER BY ts_ms DESC LIMIT 1) AS latest
            UNION ALL
            SELECT (SELECT ts_ms FROM events WHERE imported = 0 AND project_id = p.id ORDER BY ts_ms DESC LIMIT 1)
            FROM projects p WHERE NOT hidden AND alias_of IS NULL
        )",
        [],
        |row| row.get(0),
    )
}

pub(crate) fn latest_snapshots(conn: &Connection, now_ms: i64) -> Result<Vec<QuotaSnapshot>> {
    // Seek to the first index entry of each account instead of scanning all
    // snapshots for DISTINCT. Then seek to its newest snapshot at the clock.
    let mut stmt = conn.prepare(
        "WITH RECURSIVE accounts(harness, account_key) AS (
            SELECT harness, account_key FROM quota_snapshots WHERE id = (
                SELECT id FROM quota_snapshots ORDER BY harness, account_key LIMIT 1
            )
            UNION ALL
            SELECT q.harness, q.account_key FROM accounts a JOIN quota_snapshots q ON q.id = (
                SELECT id FROM quota_snapshots WHERE (harness, account_key) > (a.harness, a.account_key)
                ORDER BY harness, account_key LIMIT 1
            )
        )
        SELECT q.payload FROM accounts a JOIN quota_snapshots q ON q.id = (
            SELECT id FROM quota_snapshots
            WHERE harness = a.harness AND account_key = a.account_key AND fetched_ms <= ?
            ORDER BY fetched_ms DESC, id DESC LIMIT 1
        ) ORDER BY a.harness, a.account_key",
    )?;
    let payloads = stmt.query_map([now_ms], |row| row.get::<_, String>(0))?;
    let mut snapshots = Vec::new();
    for payload in payloads {
        // A malformed quota payload should leave usage available.
        if let Ok(snapshot) = serde_json::from_str(&payload?) {
            snapshots.push(snapshot);
        }
    }
    Ok(snapshots)
}

type Identity = (String, String);

fn resolve_project(conn: &Connection, cwd: &str) -> Result<Option<Identity>> {
    let mut exact = conn.prepare_cached(
        "SELECT p.id, p.name FROM cwd_map c LEFT JOIN projects p ON p.id = c.project_id WHERE c.cwd = ?",
    )?;
    if let Some(project) = exact.query_row([cwd], cached_identity).optional()? {
        return Ok(project);
    }
    let Some(mut normalized) = normalize_cwd(cwd) else {
        return Ok(None);
    };
    // Keep portable absolute spellings (including Windows logs on Unix) and
    // anchor a relative --cwd to this process's working directory.
    if !normalized.starts_with('/')
        && normalized.get(1..3) != Some(":/")
        && !Path::new(&normalized).is_absolute()
    {
        let Some(absolute) = std::path::absolute(normalized)
            .ok()
            .as_deref()
            .and_then(Path::to_str)
            .and_then(normalize_cwd)
        else {
            return Ok(None);
        };
        normalized = absolute;
    }
    if normalized != cwd {
        if let Some(project) = exact.query_row([&normalized], cached_identity).optional()? {
            return Ok(project);
        }
    }
    let spelling = path_key(&normalized);
    let mut canonical = conn.prepare_cached(
        "SELECT p.id, p.name FROM cwd_map c LEFT JOIN projects p ON p.id = c.project_id
         WHERE c.canonical = ? ORDER BY c.seq LIMIT 1",
    )?;
    if let Some(project) = canonical
        .query_row([&spelling], cached_identity)
        .optional()?
    {
        return Ok(project);
    }

    let mut roots = conn.prepare(
        "SELECT root_path FROM projects WHERE root_path IS NOT NULL AND split_path IS NULL AND alias_of IS NULL",
    )?;
    let roots = roots
        .query_map([], |row| row.get(0))?
        .collect::<Result<Vec<String>>>()?;
    let resolver = ProjectResolver::new(&workspace_roots(conn)?);
    let Some(resolved) = resolver.resolve_cwd(&normalized, &roots) else {
        return Ok(None);
    };
    if let Some(project) = split_project(conn, &spelling, &resolved.canonical)? {
        return Ok(Some(project));
    }
    if resolved.canonical != spelling {
        if let Some(project) = canonical
            .query_row([&resolved.canonical], cached_identity)
            .optional()?
        {
            return Ok(project);
        }
    }
    let Some(facts) = resolved.facts else {
        return Ok(None);
    };
    let mut keyed = conn.prepare_cached(
        "SELECT p.id, p.name FROM project_keys k JOIN projects owner ON owner.seq = k.project_seq
         JOIN projects p ON p.id = COALESCE(owner.alias_of, owner.id) WHERE k.key = ?",
    )?;
    for key in facts.keys {
        if let Some(Some(project)) = keyed.query_row([key], cached_identity).optional()? {
            return Ok(Some(project));
        }
    }
    Ok(None)
}

fn cached_identity(row: &Row<'_>) -> Result<Option<Identity>> {
    let id: Option<String> = row.get(0)?;
    let name: Option<String> = row.get(1)?;
    Ok(id.zip(name))
}

fn split_project(conn: &Connection, spelling: &str, canonical: &str) -> Result<Option<Identity>> {
    let mut stmt = conn.prepare(
        "SELECT split.split_path, p.id, p.name FROM project_rules r JOIN projects split
           ON split.split_path = json_extract(r.action, '$.path')
         JOIN projects p ON p.id = COALESCE(split.alias_of, split.id)
         WHERE json_extract(r.action, '$.kind') = 'split' AND p.name IS NOT NULL
         ORDER BY LENGTH(split.split_path) DESC, split.seq",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let key = path_key(&row.get::<_, String>(0)?);
        if is_path_prefix(&key, spelling) || is_path_prefix(&key, canonical) {
            return Ok(Some((row.get(1)?, row.get(2)?)));
        }
    }
    Ok(None)
}

fn workspace_roots(conn: &Connection) -> Result<Vec<String>> {
    let saved: Option<String> = conn
        .query_row("SELECT value FROM kv WHERE key = 'settings'", [], |row| {
            row.get(0)
        })
        .optional()?;
    let settings = saved.and_then(|saved| serde_json::from_str::<Value>(&saved).ok());
    Ok(settings
        .as_ref()
        .and_then(|settings| settings["workspaceRoots"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect())
}
