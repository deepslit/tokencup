use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokencup_model::{DeviceKind, Harness, Pricer, QuotaSnapshot, TokenCounts};
use tokencup_pricing::PriceTable;

use crate::plans::{PlanPoint, PlanSource};
use crate::{decode_json, Store, StoreError, StoreResult};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceMeta {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub time_zone: String,
    pub app_version: String,
    pub generated_ms: i64,
    pub last_event_ms: BTreeMap<Harness, i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(rename = "t")]
    pub tokens: [u64; 6],
    #[serde(rename = "c")]
    pub cost_usd: f64,
    #[serde(rename = "r")]
    pub requests: u64,
    #[serde(rename = "m")]
    pub active_minutes: u64,
    #[serde(rename = "e", default, skip_serializing_if = "zero_cost")]
    pub estimated_cost_usd: f64,
    #[serde(rename = "u", default, skip_serializing_if = "zero_requests")]
    pub unpriced_requests: u64,
}

fn zero_cost(value: &f64) -> bool {
    *value == 0.0
}

fn zero_requests(value: &u64) -> bool {
    *value == 0
}

impl Usage {
    pub fn token_counts(self) -> TokenCounts {
        let [input, output, cache_read, cache_write, cache_write_1h, reasoning] = self.tokens;
        TokenCounts {
            input,
            output,
            cache_read,
            cache_write,
            cache_write_1h,
            reasoning,
        }
    }

    pub fn add(&mut self, other: Self) {
        for (total, count) in self.tokens.iter_mut().zip(other.tokens) {
            *total = total.saturating_add(count);
        }
        self.cost_usd += other.cost_usd;
        self.requests = self.requests.saturating_add(other.requests);
        self.active_minutes = self.active_minutes.saturating_add(other.active_minutes);
        self.estimated_cost_usd += other.estimated_cost_usd;
        self.unpriced_requests = self
            .unpriced_requests
            .saturating_add(other.unpriced_requests);
    }
}

/// Per-session allocations within a rollup allow exact overlap removal by bucket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Allocation(pub Option<String>, pub Usage);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Daily {
    pub date: String,
    pub harness: Harness,
    pub model: String,
    pub project_id: Option<String>,
    pub account_key: Option<String>,
    pub usage: Vec<Allocation>,
    #[serde(skip)]
    pub total: Usage,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hourly {
    pub start_ms: i64,
    pub harness: Harness,
    pub model: String,
    pub account_key: Option<String>,
    pub usage: Vec<Allocation>,
    #[serde(skip)]
    pub total: Usage,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub hash: String,
    pub harness: Harness,
    pub project_id: Option<String>,
    pub models: Vec<String>,
    pub started_ms: i64,
    pub last_active_ms: i64,
    pub usage: Usage,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SummaryRow {
    Day(Daily),
    Hour(Hourly),
    Session(Session),
    Project {
        id: String,
        label: String,
    },
    Quota(QuotaSnapshot),
    Plan {
        harness: Harness,
        account_key: String,
        point: PlanPoint,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub key: String,
    pub rev: u64,
    pub row: Option<SummaryRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Delta {
    pub proto: u32,
    pub device: DeviceMeta,
    pub from_rev: u64,
    pub to_rev: u64,
    pub full: bool,
    pub changes: Vec<Change>,
    #[serde(
        default,
        rename = "priceSnapshot",
        skip_serializing_if = "Option::is_none"
    )]
    pub price_snapshot: Option<tokencup_pricing::PriceSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Applied {
    pub revision: u64,
    pub changed_rows: usize,
    pub duplicate: bool,
    pub price_only: bool,
}

#[derive(Debug, Default)]
pub struct Peer {
    pub days: Vec<Daily>,
    pub hours: Vec<Hourly>,
    pub sessions: Vec<Session>,
    pub projects: HashMap<String, String>,
    pub quotas: Vec<QuotaSnapshot>,
    pub plans: Vec<(Harness, String, PlanPoint)>,
    pub meta: Option<DeviceMeta>,
    pub revision: u64,
}

impl Peer {
    pub fn summary_hashes(&self) -> impl Iterator<Item = &str> {
        self.sessions
            .iter()
            .map(|session| session.hash.as_str())
            .chain(
                self.days
                    .iter()
                    .map(|row| &row.usage)
                    .chain(self.hours.iter().map(|row| &row.usage))
                    .flatten()
                    .filter_map(|Allocation(hash, _)| hash.as_deref()),
            )
    }
}

type Partition = (String, String, String, String);
type Dimensions = (Option<String>, Option<String>);
type ProjectedRow = (Dimensions, SummaryRow);
type PeerMap = Arc<BTreeMap<String, Peer>>;

fn digest(input: &str, bytes: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let hash = Sha256::digest(input.as_bytes());
    let mut result = String::with_capacity(bytes * 2);
    for &byte in &hash[..bytes] {
        result.push(char::from(HEX[usize::from(byte >> 4)]));
        result.push(char::from(HEX[usize::from(byte & 0xf)]));
    }
    result
}

pub fn session_hash(harness: Harness, id: &str) -> String {
    digest(&format!("{}:{id}", harness.as_str()), 8)
}

pub fn host_name() -> &'static str {
    static HOST: OnceLock<String> = OnceLock::new();
    HOST.get_or_init(read_host_name)
}

#[cfg(unix)]
fn read_host_name() -> String {
    let mut name = [0u8; 256];
    // gethostname copies local kernel metadata into the supplied buffer.
    let status = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) };
    if status == 0 {
        let end = name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(name.len());
        let result = String::from_utf8_lossy(&name[..end]);
        if !result.is_empty() {
            return result.into_owned();
        }
    }
    "Tokencup".into()
}

#[cfg(not(unix))]
fn read_host_name() -> String {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Tokencup".into())
}

pub fn account_key_for_sync(key: &str) -> std::borrow::Cow<'_, str> {
    if key == "default" || (key.len() == 16 && key.bytes().all(|byte| byte.is_ascii_hexdigit())) {
        std::borrow::Cow::Borrowed(key)
    } else {
        std::borrow::Cow::Owned(digest(key, 8))
    }
}

pub fn private_project_id(id: &str) -> String {
    digest(id, 32)
}

fn refresh(conn: &Connection, now_ms: i64) -> StoreResult<()> {
    // Leave a buffer beyond the windows applied when exporting the snapshot.
    let (today, first_day): (String, String) = conn
        .prepare_cached(
            "SELECT date(?1, 'unixepoch', 'localtime'),
                    date(?1, 'unixepoch', 'localtime', '-370 days')",
        )?
        .query_row([now_ms.div_euclid(1000)], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let first_hour_ms = now_ms.saturating_sub(49 * 3_600_000);
    let first_hour = format!("{first_hour_ms:018}");
    let first_session = now_ms.saturating_sub(31 * 86_400_000);

    // Seed the first snapshot from existing history, including data imported
    // before v6. Later refreshes visit only the partitions marked by writers.
    let (seeded, price_provenance): (bool, bool) =
        conn.query_row("SELECT seeded, price_provenance FROM sync_clock", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    if !seeded {
        conn.execute(
            "INSERT OR IGNORE INTO sync_dirty
                 SELECT 'day', local_date, harness, model FROM daily_rollups
                 WHERE local_date >= ?",
            [&first_day],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO sync_dirty
                 SELECT 'hour', printf('%018d', ts_ms - ((ts_ms % 3600000 + 3600000) % 3600000)), harness, model
                 FROM events WHERE ts_ms >= ?",
            [first_hour_ms],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO sync_dirty
                 SELECT 'session', harness, session_id, '' FROM sessions WHERE last_active_ms >= ?",
            [first_session],
        )?;
        conn.execute(
            "INSERT OR IGNORE INTO sync_dirty
                 SELECT 'session', harness, session_id, '' FROM events WHERE ts_ms >= ?",
            [first_session],
        )?;
        conn.execute_batch(
            "INSERT OR IGNORE INTO sync_dirty SELECT 'project', id, '', '' FROM projects;
             INSERT OR IGNORE INTO sync_dirty SELECT 'quota', harness, account_key, '' FROM quota_snapshots;
             INSERT OR IGNORE INTO sync_dirty
                 SELECT 'plan', harness, account_key, CAST(at_ms AS TEXT) FROM plan_history;
             UPDATE sync_clock SET seeded = 1;",
        )?;
    }
    if !price_provenance {
        if seeded {
            conn.execute(
                "INSERT OR IGNORE INTO sync_dirty
                 SELECT 'day', local_date, harness, model FROM daily_rollups
                 WHERE local_date >= ? AND (estimated_requests > 0 OR unpriced_requests > 0)",
                [&first_day],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO sync_dirty
                 SELECT 'hour', printf('%018d', hour_ms), harness, model FROM read_hours
                 WHERE hour_ms >= ? AND (estimated_requests > 0 OR unpriced_requests > 0)",
                [first_hour_ms],
            )?;
            conn.execute(
                "INSERT OR IGNORE INTO sync_dirty
                 SELECT 'session', e.harness, e.session_id, ''
                 FROM price_seen p CROSS JOIN events e INDEXED BY events_model_ts
                 ON (e.model, e.harness) = (p.model, p.harness)
                 WHERE p.requests > 0 AND e.ts_ms >= ? AND e.price_source IN (0, 2)",
                [first_session],
            )?;
        }
        conn.execute("UPDATE sync_clock SET price_provenance = 1", [])?;
    }
    conn.prepare_cached(
        "WITH current(policy) AS (
             SELECT json_array(COALESCE(json_extract(value, '$.sync.shareProjectNames'), 1),
                               json_extract(value, '$.sync.deviceName'))
             FROM kv WHERE key = 'settings'
         )
         UPDATE sync_clock SET rev = rev + 1, full_rev = rev + 1,
             policy = COALESCE((SELECT policy FROM current), '[1,null]')
         WHERE policy IS NOT COALESCE((SELECT policy FROM current), '[1,null]')",
    )?
    .execute([])?;
    if conn
        .prepare_cached("UPDATE sync_clock SET pruned_on = ?1 WHERE pruned_on IS NOT ?1")?
        .execute([today])?
        != 0
    {
        conn.prepare_cached(
            "DELETE FROM sync_rows WHERE (kind = 'day' AND a < ?)
               OR (kind = 'hour' AND a < ?)
               OR (kind = 'session' AND payload IS NOT NULL
                   AND json_extract(payload, '$.last_active_ms') < ?)",
        )?
        .execute(params![first_day, first_hour, first_session])?;
    }
    // An observed login may change attribution for events already committed.
    conn.prepare_cached(
        "INSERT OR IGNORE INTO sync_dirty
             SELECT 'day', e.local_date, e.harness, e.model
             FROM sync_login_dirty l CROSS JOIN events e INDEXED BY events_ts
             ON e.ts_ms >= l.since_ms AND e.harness = l.harness",
    )?
    .execute([])?;
    conn.prepare_cached(
        "INSERT OR IGNORE INTO sync_dirty
             SELECT 'hour', printf('%018d', e.ts_ms - ((e.ts_ms % 3600000 + 3600000) % 3600000)), e.harness, e.model
             FROM sync_login_dirty l CROSS JOIN events e INDEXED BY events_ts
             ON e.ts_ms >= l.since_ms AND e.harness = l.harness",
    )?.execute([])?;
    conn.prepare_cached("DELETE FROM sync_login_dirty")?
        .execute([])?;
    let mut read = conn.prepare_cached(
        "SELECT kind, a, b, c FROM sync_dirty
         WHERE (kind <> 'day' OR a >= ?)
           AND (kind <> 'hour' OR a >= ?)",
    )?;
    let dirty = read
        .query_map(params![first_day, first_hour], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<Partition>>>()?;
    let mut upsert = conn.prepare_cached(
        "INSERT INTO sync_rows (kind, a, b, c, row_key, payload) VALUES (?, ?, ?, ?, ?, ?)
         ON CONFLICT DO UPDATE SET payload = excluded.payload
         WHERE sync_rows.payload IS NOT excluded.payload",
    )?;
    let mut existing = conn.prepare_cached(
        "SELECT row_key FROM sync_rows WHERE (kind, a, b, c) = (?, ?, ?, ?) AND payload IS NOT NULL",
    )?;
    let mut remove = conn.prepare_cached(
        "UPDATE sync_rows SET payload = NULL WHERE (kind, a, b, c, row_key) = (?, ?, ?, ?, ?)",
    )?;
    for (kind, a, b, c) in dirty {
        let rows = partition_rows(conn, &kind, &a, &b, &c)?;
        let mut missing = existing
            .query_map(params![kind, a, b, c], |r| r.get(0))?
            .collect::<rusqlite::Result<HashSet<String>>>()?;
        for (dimensions, row) in rows {
            let key = digest(
                &serde_json::to_string(&(&kind, &a, &b, &c, dimensions))?,
                16,
            );
            missing.remove(&key);
            upsert.execute(params![kind, a, b, c, key, serde_json::to_string(&row)?])?;
        }
        for key in missing {
            remove.execute(params![kind, a, b, c, key])?;
        }
    }
    conn.execute("DELETE FROM sync_dirty", [])?;
    Ok(())
}

fn partition_rows(
    conn: &Connection,
    kind: &str,
    a: &str,
    b: &str,
    c: &str,
) -> StoreResult<Vec<ProjectedRow>> {
    let harness = Harness::parse(b);
    match kind {
        "day" => Ok(daily(conn, a, b, c)?
            .into_iter()
            .map(|((project_id, account_key), usage)| {
                (
                    (project_id.clone(), account_key.clone()),
                    SummaryRow::Day(Daily {
                        date: a.into(),
                        harness,
                        model: c.into(),
                        project_id,
                        account_key,
                        usage,
                        total: Usage::default(),
                    }),
                )
            })
            .collect()),
        "hour" => {
            let start_ms = a
                .parse()
                .map_err(|_| StoreError::DeviceSummary("invalid hour"))?;
            Ok(hourly(conn, start_ms, b, c)?
                .into_iter()
                .map(|(account_key, usage)| {
                    (
                        (None, account_key.clone()),
                        SummaryRow::Hour(Hourly {
                            start_ms,
                            harness,
                            model: c.into(),
                            account_key,
                            usage,
                            total: Usage::default(),
                        }),
                    )
                })
                .collect())
        }
        "session" => Ok(session(conn, a, b)?
            .map(|s| ((None, None), SummaryRow::Session(s)))
            .into_iter()
            .collect()),
        "project" => {
            let label = conn
                .prepare_cached("SELECT COALESCE(base_name, name) FROM projects WHERE id = ?")?
                .query_row([a], |r| r.get::<_, Option<String>>(0))
                .optional()?
                .flatten();
            Ok(label
                .map(|label| {
                    (
                        (None, None),
                        SummaryRow::Project {
                            id: a.into(),
                            label,
                        },
                    )
                })
                .into_iter()
                .collect())
        }
        "quota" => {
            if a == "codex"
                && b == "default"
                && crate::read_kv(conn, crate::plans::CODEX_ROLLOUT_REPAIR)?.unwrap_or(false)
            {
                return Ok(Vec::new());
            }
            let snapshot: Option<QuotaSnapshot> = conn
                .prepare_cached(
                    "SELECT payload FROM quota_snapshots WHERE harness = ? AND account_key = ?
                 ORDER BY fetched_ms DESC, id DESC LIMIT 1",
                )?
                .query_row(params![a, b], |r| decode_json(r, 0))
                .optional()?;
            Ok(snapshot
                .map(|mut q| {
                    // Local account labels, provider IDs and error bodies can contain private text.
                    q.account_label = None;
                    q.provider_id = None;
                    q.error = q.error.map(|_| "Quota fetch failed".into());
                    ((None, None), SummaryRow::Quota(q))
                })
                .into_iter()
                .collect())
        }
        "plan" => {
            if a == "codex"
                && b == "default"
                && crate::read_kv(conn, crate::plans::CODEX_ROLLOUT_REPAIR)?.unwrap_or(false)
            {
                return Ok(Vec::new());
            }
            let point = conn
                .prepare_cached(
                    "SELECT vendor, from_plan, to_plan, at_ms, source FROM plan_history
                 WHERE harness = ? AND account_key = ? AND at_ms = ?",
                )?
                .query_row(params![a, b, c], |r| {
                    Ok(PlanPoint {
                        vendor: r.get(0)?,
                        from_plan: r.get(1)?,
                        to_plan: r.get(2)?,
                        at_ms: r.get(3)?,
                        source: PlanSource::read(r.get(4)?)?,
                    })
                })
                .optional()?;
            Ok(point
                .map(|point| {
                    (
                        (None, None),
                        SummaryRow::Plan {
                            harness: Harness::parse(a),
                            account_key: b.into(),
                            point,
                        },
                    )
                })
                .into_iter()
                .collect())
        }
        _ => Err(StoreError::DeviceSummary("unknown local projection")),
    }
}

const ACCOUNT: &str =
    "(SELECT CASE WHEN l.to_ms IS NULL OR e.ts_ms < l.to_ms THEN l.account_key END
    FROM account_logins l WHERE l.harness = e.harness AND l.from_ms <= e.ts_ms
    ORDER BY l.from_ms DESC, l.id DESC LIMIT 1)";
const SUMS: &str = "SUM(input), SUM(output), SUM(cache_read), SUM(cache_write),
    SUM(cache_write_1h), SUM(reasoning), COALESCE(SUM(cost_usd), 0.0), COUNT(*),
    COUNT(DISTINCT ts_ms / 60000),
    TOTAL(CASE WHEN price_source = 2 THEN cost_usd END),
    SUM(COALESCE(price_source, priced) = 0)";

fn read_usage(row: &Row<'_>, col: usize) -> rusqlite::Result<Usage> {
    Ok(Usage {
        tokens: [
            row.get(col)?,
            row.get(col + 1)?,
            row.get(col + 2)?,
            row.get(col + 3)?,
            row.get(col + 4)?,
            row.get(col + 5)?,
        ],
        cost_usd: row.get(col + 6)?,
        requests: row.get(col + 7)?,
        active_minutes: row.get(col + 8)?,
        estimated_cost_usd: row.get(col + 9)?,
        unpriced_requests: row.get(col + 10)?,
    })
}

type DailyGroups = BTreeMap<(Option<String>, Option<String>), Vec<Allocation>>;
type HourlyGroups = BTreeMap<Option<String>, Vec<Allocation>>;

fn daily(conn: &Connection, date: &str, harness: &str, model: &str) -> StoreResult<DailyGroups> {
    let mut result: DailyGroups = BTreeMap::new();
    let sql = format!(
        "SELECT project_id, {ACCOUNT} AS account, session_id, {SUMS}
         FROM events e WHERE local_date = ?1 AND harness = ?2 AND model = ?3
         GROUP BY project_id, account, session_id ORDER BY project_id, account, session_id"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params![date, harness, model])?;
    let mut retained = BTreeMap::<Option<String>, Usage>::new();
    while let Some(row) = rows.next()? {
        let project: Option<String> = row.get(0)?;
        let usage = read_usage(row, 3)?;
        retained.entry(project.clone()).or_default().add(usage);
        let hash = session_hash(
            Harness::parse(harness),
            row.get_ref(2)?.as_str().map_err(|_| {
                rusqlite::Error::InvalidColumnType(
                    2,
                    "session_id".into(),
                    rusqlite::types::Type::Text,
                )
            })?,
        );
        result
            .entry((project, row.get(1)?))
            .or_default()
            .push(Allocation(Some(hash), usage));
    }
    // A retention setting can remove detail before the 370-day sync window.
    // Preserve the daily amount the local store still knows; attribution is unavailable.
    let mut stmt = conn.prepare_cached(
        "SELECT project_id, SUM(input), SUM(output), SUM(cache_read), SUM(cache_write),
                SUM(cache_write_1h), SUM(reasoning), SUM(cost_usd), SUM(requests), 0,
                TOTAL(estimated_cost_usd), SUM(unpriced_requests)
         FROM daily_rollups WHERE local_date = ?1 AND harness = ?2 AND model = ?3
         GROUP BY project_id",
    )?;
    let mut rows = stmt.query(params![date, harness, model])?;
    while let Some(row) = rows.next()? {
        let project: Option<String> = row.get(0)?;
        let mut total = read_usage(row, 1)?;
        let detail = retained.remove(&project).unwrap_or_default();
        if total.requests > detail.requests {
            for (total, detail) in total.tokens.iter_mut().zip(detail.tokens) {
                *total = total.saturating_sub(detail);
            }
            total.requests -= detail.requests;
            total.cost_usd = (total.cost_usd - detail.cost_usd).max(0.0);
            total.estimated_cost_usd =
                (total.estimated_cost_usd - detail.estimated_cost_usd).max(0.0);
            total.unpriced_requests = total
                .unpriced_requests
                .saturating_sub(detail.unpriced_requests);
            result
                .entry((project, None))
                .or_default()
                .push(Allocation(None, total));
        }
    }
    Ok(result)
}

fn hourly(
    conn: &Connection,
    start_ms: i64,
    harness: &str,
    model: &str,
) -> StoreResult<HourlyGroups> {
    let sql = format!(
        "SELECT {ACCOUNT} AS account, session_id, {SUMS} FROM events e
         WHERE ts_ms >= ?1 AND ts_ms < ?1 + 3600000 AND harness = ?2 AND model = ?3
         GROUP BY account, session_id ORDER BY account, session_id",
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(params![start_ms, harness, model])?;
    let mut result: HourlyGroups = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(1)?;
        result.entry(row.get(0)?).or_default().push(Allocation(
            Some(session_hash(Harness::parse(harness), &id)),
            read_usage(row, 2)?,
        ));
    }
    Ok(result)
}

fn session(conn: &Connection, harness: &str, id: &str) -> StoreResult<Option<Session>> {
    let sql = format!(
        "SELECT MIN(ts_ms), MAX(ts_ms), json_group_array(DISTINCT model), {SUMS}
         FROM events WHERE harness = ?1 AND session_id = ?2 HAVING COUNT(*) > 0"
    );
    let activity: Option<(i64, i64, Vec<String>, Usage)> = conn
        .prepare_cached(&sql)?
        .query_row(params![harness, id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                decode_json(row, 2)?,
                read_usage(row, 3)?,
            ))
        })
        .optional()?;
    let (mut started_ms, mut last_active_ms, mut models, usage) =
        activity.unwrap_or((i64::MAX, i64::MIN, Vec::new(), Usage::default()));
    let meta: Option<(i64, i64, Option<String>)> = conn.prepare_cached(
        "SELECT started_ms, last_active_ms, project_id FROM sessions WHERE harness = ? AND session_id = ?",
    )?.query_row(params![harness, id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).optional()?;
    if usage.requests == 0 && meta.is_none() {
        return Ok(None);
    }
    let mut project_id = None;
    if let Some((start, end, project)) = meta {
        started_ms = started_ms.min(start);
        last_active_ms = last_active_ms.max(end);
        project_id = project;
    }
    if project_id.is_none() {
        project_id = conn.prepare_cached(
            "SELECT project_id FROM events WHERE harness = ? AND session_id = ? AND project_id IS NOT NULL
             ORDER BY ts_ms DESC, rowid DESC LIMIT 1",
        )?.query_row(params![harness, id], |r| r.get(0)).optional()?;
    }
    models.sort_unstable();
    Ok(Some(Session {
        hash: session_hash(Harness::parse(harness), id),
        harness: Harness::parse(harness),
        project_id,
        models,
        started_ms,
        last_active_ms,
        usage,
    }))
}

static PEER_PRICES: OnceLock<PriceTable> = OnceLock::new();
struct PeerCache {
    committed: Option<(String, PeerMap)>,
    loaded: Option<(String, PeerMap)>,
}
static PEER_CACHE: Mutex<PeerCache> = Mutex::new(PeerCache {
    committed: None,
    loaded: None,
});

impl Store {
    pub fn local_device_id(&self) -> StoreResult<String> {
        self.kv_get("device:id")?
            .ok_or(StoreError::DeviceSummary("local device ID is missing"))
    }

    /// Refresh and read from the same snapshot so concurrent ingest or settings
    /// writes cannot race the revision advertised to a peer.
    pub fn with_local_summary<T>(&self, read: impl FnOnce() -> StoreResult<T>) -> StoreResult<T> {
        self.with_local_summary_at(|| Ok((Utc::now().timestamp_millis(), ())), |()| read())
    }

    /// Load the refresh time and any read options inside the same transaction.
    pub fn with_local_summary_at<T, O>(
        &self,
        options: impl FnOnce() -> StoreResult<(i64, O)>,
        read: impl FnOnce(O) -> StoreResult<T>,
    ) -> StoreResult<T> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let (now_ms, options) = options()?;
        refresh(&tx, now_ms)?;
        let result = read(options)?;
        tx.commit()?;
        Ok(result)
    }

    pub fn local_summary_revision(&self) -> StoreResult<u64> {
        self.with_local_summary(|| {
            Ok(self
                .conn
                .prepare_cached("SELECT rev FROM sync_clock")?
                .query_row([], |r| r.get(0))?)
        })
    }

    pub fn last_summary_event_times(&self) -> StoreResult<BTreeMap<Harness, i64>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT harness, MAX(ts_ms) FROM events GROUP BY harness")?;
        let rows = stmt.query_map([], |r| Ok((crate::read_harness(r, 0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn local_summary_changes(
        &self,
        since: u64,
        first_day: &str,
        first_hour: i64,
        first_session: i64,
    ) -> StoreResult<(u64, bool, Vec<Change>)> {
        let (rev, full_rev): (u64, u64) = self
            .conn
            .prepare_cached("SELECT rev, full_rev FROM sync_clock")?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let full = since == 0 || since > rev || since < full_rev;
        let sql = if full {
            "SELECT kind, row_key, rev, payload FROM sync_rows
             WHERE payload IS NOT NULL AND (kind <> 'day' OR a >= ?1)
               AND (kind <> 'hour' OR a >= ?2) AND ?3 = 0"
        } else {
            "SELECT kind, row_key, rev, payload FROM sync_rows
             WHERE rev > ?3 AND (kind <> 'day' OR a >= ?1) AND (kind <> 'hour' OR a >= ?2)"
        };
        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(params![
            first_day,
            format!("{first_hour:018}"),
            if full { 0 } else { since }
        ])?;
        let mut changes = Vec::new();
        while let Some(row) = rows.next()? {
            let payload: Option<SummaryRow> = match row.get_ref(3)? {
                rusqlite::types::ValueRef::Null => None,
                _ => Some(decode_json(row, 3)?),
            };
            if matches!(&payload, Some(SummaryRow::Session(s)) if s.last_active_ms < first_session)
            {
                continue;
            }
            changes.push(Change {
                key: row.get(1)?,
                rev: row.get(2)?,
                row: payload,
            });
        }
        Ok((rev, full, changes))
    }

    pub fn local_project_change(&self, id: &str) -> StoreResult<Option<Change>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT row_key, rev, payload FROM sync_rows
             WHERE (kind, a, b, c) = ('project', ?1, '', '') AND payload IS NOT NULL",
            )?
            .query_row([id], |r| {
                Ok(Change {
                    key: r.get(0)?,
                    rev: r.get(1)?,
                    row: Some(decode_json(r, 2)?),
                })
            })
            .optional()?)
    }

    pub fn local_project_in_summary_window(
        &self,
        id: &str,
        first_day: &str,
        first_session: i64,
        known_by_rev: u64,
    ) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT 1 FROM sync_rows WHERE json_extract(payload, '$.project_id') = ?1 AND created_rev <= ?4 AND
              ((kind = 'day' AND a >= ?2) OR
               (kind = 'session' AND json_extract(payload, '$.last_active_ms') >= ?3)) LIMIT 1",
            )?
            .exists(params![id, first_day, first_session, known_by_rev])?)
    }

    pub fn peer_revision(&self, id: &str) -> StoreResult<Option<u64>> {
        Ok(self
            .conn
            .prepare_cached("SELECT rev FROM sync_peers WHERE device_id = ?")?
            .query_row([id], |r| r.get(0))
            .optional()?)
    }

    pub fn store_peer_delta(&mut self, delta: Delta, first_day: &str) -> StoreResult<Applied> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let id = &delta.device.id;
        let previous: Option<u64> = tx
            .query_row(
                "SELECT rev FROM sync_peers WHERE device_id = ?",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        if previous.is_some_and(|rev| rev >= delta.to_rev) {
            return Ok(Applied {
                revision: previous.unwrap_or_default(),
                changed_rows: 0,
                duplicate: true,
                price_only: false,
            });
        }
        if !delta.full && (previous.is_none() || previous.is_some_and(|rev| delta.from_rev > rev)) {
            return Err(StoreError::DeviceSummary(
                "revision gap; request a full snapshot",
            ));
        }
        let price_only =
            if !delta.full && delta.changes.is_empty() && delta.price_snapshot.is_some() {
                let mut previous_meta: DeviceMeta = tx.query_row(
                    "SELECT meta FROM sync_peers WHERE device_id = ?",
                    [id],
                    |row| decode_json(row, 0),
                )?;
                previous_meta.generated_ms = delta.device.generated_ms;
                previous_meta == delta.device
            } else {
                false
            };
        tx.execute(
            "INSERT INTO sync_peers (device_id, rev, meta) VALUES (?, ?, ?)
             ON CONFLICT DO UPDATE SET rev = excluded.rev, meta = excluded.meta",
            params![id, delta.to_rev, serde_json::to_string(&delta.device)?],
        )?;
        if delta.full {
            tx.execute("DELETE FROM sync_peer_rows WHERE device_id = ?", [id])?;
        }
        let mut changed_rows = 0;
        {
            let mut upsert = tx.prepare_cached(
                "INSERT INTO sync_peer_rows VALUES (?, ?, ?)
                 ON CONFLICT DO UPDATE SET payload = excluded.payload
                 WHERE sync_peer_rows.payload IS NOT excluded.payload",
            )?;
            let mut delete = tx
                .prepare_cached("DELETE FROM sync_peer_rows WHERE device_id = ? AND row_key = ?")?;
            for change in delta.changes {
                if !delta.full && change.rev <= previous.unwrap_or_default() {
                    continue;
                }
                changed_rows += if let Some(row) = change.row {
                    upsert.execute(params![id, change.key, serde_json::to_string(&row)?])?
                } else {
                    delete.execute(params![id, change.key])?
                };
            }
        }
        // Trim obsolete intervals during receive. Reads also apply these cutoffs
        // for peers that remain offline indefinitely.
        let removed = tx.execute(
            "DELETE FROM sync_peer_rows WHERE device_id = ?1 AND CASE json_extract(payload, '$.kind')
             WHEN 'day' THEN json_extract(payload, '$.date') < ?2
             WHEN 'hour' THEN json_extract(payload, '$.start_ms') < ?3
             WHEN 'session' THEN json_extract(payload, '$.last_active_ms') < ?4 ELSE 0 END",
            params![id, first_day, delta.device.generated_ms.saturating_sub(49 * 3_600_000),
                delta.device.generated_ms.saturating_sub(30 * 86_400_000)],
        )?;
        if let Some(snapshot) = &delta.price_snapshot {
            crate::prices::receive_snapshot(&tx, snapshot)?;
        }
        let peers = commit_peer_update(tx)?;
        PEER_PRICES.get_or_init(PriceTable::bundled);
        let _ = self.local_peer_overlaps(&peers);
        Ok(Applied {
            revision: delta.to_rev,
            changed_rows,
            duplicate: false,
            price_only: price_only && removed == 0,
        })
    }

    pub fn forget_peer(&mut self, id: &str) -> StoreResult<()> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = tx.execute("DELETE FROM sync_peers WHERE device_id = ?", [id])? != 0;
        if removed {
            let peers = commit_peer_update(tx)?;
            let _ = self.local_peer_overlaps(&peers);
        } else {
            tx.commit()?;
        }
        Ok(())
    }

    pub fn peer_summary_version(&self) -> StoreResult<String> {
        peer_version(&self.conn)
    }

    pub(crate) fn warm_peer_cache(&self) -> StoreResult<()> {
        self.read_snapshot(|| {
            if self
                .conn
                .prepare_cached("SELECT 1 FROM sync_peers LIMIT 1")?
                .exists([])?
            {
                let peers = self.peer_summaries()?;
                self.local_peer_overlaps(&peers)?;
                PEER_PRICES.get_or_init(PriceTable::bundled);
            }
            Ok(())
        })
    }

    pub fn peer_summaries(&self) -> StoreResult<Arc<BTreeMap<String, Peer>>> {
        self.read_snapshot(|| {
            let version = self.peer_summary_version()?;
            if let Some(peers) = PEER_CACHE.lock().ok().and_then(|cache| {
                [&cache.committed, &cache.loaded]
                    .into_iter()
                    .flatten()
                    .find(|(current, _)| *current == version)
                    .map(|(_, peers)| Arc::clone(peers))
            }) {
                return Ok(peers);
            }
            let peers = load_peers(&self.conn)?;
            if let Ok(mut cache) = PEER_CACHE.lock() {
                // Older SQLite snapshots may load their version, but cannot
                // displace the snapshot published by the latest writer.
                cache.loaded = Some((version, Arc::clone(&peers)));
            }
            Ok(peers)
        })
    }
}

fn load_peers(conn: &Connection) -> StoreResult<PeerMap> {
    let mut peers = BTreeMap::new();
    let mut stmt = conn.prepare_cached("SELECT device_id, rev, meta FROM sync_peers")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        peers.insert(
            row.get(0)?,
            Peer {
                revision: row.get(1)?,
                meta: Some(decode_json(row, 2)?),
                ..Peer::default()
            },
        );
    }
    let mut stmt = conn.prepare_cached("SELECT device_id, payload FROM sync_peer_rows")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let Some(peer) = peers.get_mut(&id) else {
            continue;
        };
        match decode_json(row, 1)? {
            SummaryRow::Day(mut row) => {
                row.total = total_usage(&row.usage);
                peer.days.push(row);
            }
            SummaryRow::Hour(mut row) => {
                row.total = total_usage(&row.usage);
                peer.hours.push(row);
            }
            SummaryRow::Session(row) => peer.sessions.push(row),
            SummaryRow::Project { id, label } => {
                peer.projects.insert(id, label);
            }
            SummaryRow::Quota(row) => peer.quotas.push(row),
            SummaryRow::Plan {
                harness,
                account_key,
                point,
            } => peer.plans.push((harness, account_key, point)),
        }
    }
    for peer in peers.values_mut() {
        peer.days.sort_unstable_by(|a, b| a.date.cmp(&b.date));
        peer.hours.sort_unstable_by_key(|row| row.start_ms);
        peer.sessions.sort_unstable_by(|a, b| {
            b.last_active_ms
                .cmp(&a.last_active_ms)
                .then_with(|| a.harness.as_str().cmp(b.harness.as_str()))
                .then_with(|| a.hash.cmp(&b.hash))
        });
    }
    Ok(Arc::new(peers))
}

fn total_usage(allocations: &[Allocation]) -> Usage {
    let mut usage = Usage::default();
    for allocation in allocations {
        usage.add(allocation.1);
    }
    usage
}

pub(crate) fn peer_version(conn: &Connection) -> StoreResult<String> {
    Ok(conn
        .prepare_cached("SELECT version FROM sync_peer_version")?
        .query_row([], |r| r.get(0))?)
}

fn commit_peer_update(tx: Transaction<'_>) -> StoreResult<PeerMap> {
    tx.execute(
        "UPDATE sync_peer_version SET version = lower(hex(randomblob(16)))",
        [],
    )?;
    let version = peer_version(&tx)?;
    let peers = load_peers(&tx)?;
    // A reader that observes the committed version waits only for publication.
    let mut cache = PEER_CACHE.lock().ok();
    tx.commit()?;
    if let Some(cache) = cache.as_mut() {
        cache.committed = Some((version, Arc::clone(&peers)));
        cache.loaded = None;
    }
    Ok(peers)
}

/// Quotas are deduplicated across peers before the insights state groups them.
pub fn peer_quotas(store: &Store) -> StoreResult<Vec<QuotaSnapshot>> {
    let peers = store.peer_summaries()?;
    let mut quotas = BTreeMap::<(Harness, &str), &QuotaSnapshot>::new();
    for peer in peers.values() {
        for quota in &peer.quotas {
            let winner = quotas
                .entry((quota.harness, &quota.account_key))
                .or_insert(quota);
            if winner.fetched_ms < quota.fetched_ms {
                *winner = quota;
            }
        }
    }
    Ok(quotas.into_values().cloned().collect())
}
pub(crate) struct OverlapCache {
    data_version: i64,
    changes: u64,
    peers: PeerMap,
    hashes: Arc<HashSet<String>>,
}

impl Store {
    pub fn local_peer_overlaps(
        &self,
        peers: &Arc<BTreeMap<String, Peer>>,
    ) -> StoreResult<Arc<HashSet<String>>> {
        if peers.is_empty() {
            return Ok(Arc::default());
        }
        self.read_snapshot(|| {
            let data_version = self
                .conn
                .prepare_cached("PRAGMA data_version")?
                .query_row([], |r| r.get(0))?;
            let changes = self.conn.total_changes();
            if let Some(overlap) = self.overlap_cache.borrow().as_ref().filter(|cached| {
                cached.data_version == data_version
                    && cached.changes == changes
                    && Arc::ptr_eq(&cached.peers, peers)
            }) {
                return Ok(Arc::clone(&overlap.hashes));
            }
            let hashes: HashSet<&str> = peers.values().flat_map(Peer::summary_hashes).collect();
            let mut stmt = self.conn.prepare_cached(
                "WITH rollup_ids AS (
                     SELECT DISTINCT harness, session_id FROM rollup_sessions
                 )
                 SELECT harness, session_id FROM sessions
                 UNION ALL SELECT r.harness, r.session_id FROM rollup_ids r
                 WHERE NOT EXISTS (SELECT 1 FROM sessions m
                         WHERE (m.harness, m.session_id) = (r.harness, r.session_id))
                   AND EXISTS (SELECT 1 FROM events e
                         WHERE (e.harness, e.session_id) = (r.harness, r.session_id))",
            )?;
            let mut rows = stmt.query([])?;
            let mut found = HashSet::new();
            while let Some(row) = rows.next()? {
                let hash = session_hash(
                    crate::read_harness(row, 0)?,
                    row.get_ref(1)?.as_str().map_err(|_| {
                        rusqlite::Error::InvalidColumnType(
                            1,
                            "session_id".into(),
                            rusqlite::types::Type::Text,
                        )
                    })?,
                );
                if hashes.contains(hash.as_str()) {
                    found.insert(hash);
                }
            }
            let hashes = Arc::new(found);
            self.overlap_cache.replace(Some(OverlapCache {
                data_version,
                changes,
                peers: Arc::clone(peers),
                hashes: Arc::clone(&hashes),
            }));
            Ok(hashes)
        })
    }

    pub fn overlapping_peer_sessions(&self, now_ms: i64) -> StoreResult<BTreeMap<String, u32>> {
        self.read_snapshot(|| {
            let peers = self.peer_summaries()?;
            let local = self.local_peer_overlaps(&peers)?;
            let cutoff = now_ms.saturating_sub(30 * 86_400_000);
            let mut counts = HashMap::<&str, u32>::new();
            for peer in peers.values() {
                for session in peer
                    .sessions
                    .iter()
                    .take_while(|s| s.last_active_ms >= cutoff)
                {
                    *counts.entry(&session.hash).or_default() += 1;
                }
            }
            Ok(peers
                .iter()
                .map(|(id, peer)| {
                    let overlapping = peer
                        .sessions
                        .iter()
                        .take_while(|s| s.last_active_ms >= cutoff)
                        .filter(|s| {
                            local.contains(&s.hash)
                                || counts.get(s.hash.as_str()).copied().unwrap_or(0) > 1
                        })
                        .count();
                    (id.clone(), u32::try_from(overlapping).unwrap_or(u32::MAX))
                })
                .collect())
        })
    }

    pub fn peer_cache_savings(
        &self,
        harness: Harness,
        model: &str,
        tokens: &TokenCounts,
    ) -> Option<f64> {
        self.pricer
            .as_ref()
            .and_then(|pricer| pricer.cache_savings_usd(harness, model, tokens))
            .or_else(|| {
                PEER_PRICES
                    .get_or_init(PriceTable::bundled)
                    .cache_savings_usd(harness, model, tokens)
            })
    }
}
