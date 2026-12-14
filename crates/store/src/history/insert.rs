use std::collections::{BTreeMap, BTreeSet};

use chrono::{Datelike, Timelike};
use rusqlite::{params, params_from_iter, Connection, ToSql};
use tokencup_model::{Pricer, TokenCounts};

use crate::events::{current_offset, local_time, price};
use crate::projects;
use crate::rollups::{Bucket, Contribution, RollupAddition, RollupWriter};
use crate::{StoreResult, UNKNOWN_PROJECT};

use super::Active;

#[derive(Default)]
pub(crate) struct HistoryInsertions {
    days: BTreeMap<String, (u64, i64, i64)>,
    dirty: BTreeSet<(&'static str, String, String, String)>,
}

struct HistoryInsert {
    source: String,
    provider_id: Option<String>,
    rank: u8,
    message: Option<String>,
    cwd: Option<String>,
    project: Option<String>,
    pub id: String,
    pub harness: &'static str,
    pub session: String,
    pub model: String,
    pub time_ms: i64,
    pub tokens: TokenCounts,
    pub cost: Option<f64>,
    pub savings: f64,
    pub is_error: bool,
    pub price_source: u8,
    pub price_from: Option<String>,
    pub day: String,
    pub hour: u32,
    pub weekday: u32,
}

impl HistoryInsert {
    pub(crate) fn write_page(conn: &Connection, events: &[Self]) -> StoreResult<()> {
        const INSERT: &str =
            "INSERT INTO events (id, harness, session_id, model, ts_ms, input, output,
                cache_read, cache_write, cache_write_1h, reasoning, cost_usd, cache_savings_usd,
                is_error, local_date, local_hour, weekday, timing_estimated, tool_calls,
                tool_names, is_subagent, priced, imported, history_source, history_rank, history_message, cwd, project_id, imported_route, price_source, price_from) VALUES ";
        const VALUES: &str =
            "(?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 0, '[]', 0, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?)";
        // Bound the statement size while amortizing SQLite's write setup.
        const CHUNK: usize = 128;
        for chunk in events.chunks(CHUNK) {
            let mut sql = String::with_capacity(INSERT.len() + (VALUES.len() + 1) * chunk.len());
            sql.push_str(INSERT);
            for index in 0..chunk.len() {
                if index != 0 {
                    sql.push(',');
                }
                sql.push_str(VALUES);
            }
            let params = params_from_iter(chunk.iter().flat_map(|event| {
                let t = &event.tokens;
                let priced = if event.cost.is_some() { &true } else { &false };
                let values: [&dyn ToSql; 26] = [
                    &event.id,
                    &event.harness,
                    &event.session,
                    &event.model,
                    &event.time_ms,
                    &t.input,
                    &t.output,
                    &t.cache_read,
                    &t.cache_write,
                    &t.cache_write_1h,
                    &t.reasoning,
                    &event.cost,
                    &event.savings,
                    &event.is_error,
                    &event.day,
                    &event.hour,
                    &event.weekday,
                    priced,
                    &event.source,
                    &event.rank,
                    &event.message,
                    &event.cwd,
                    &event.project,
                    &event.provider_id,
                    &event.price_source,
                    &event.price_from,
                ];
                values
            }));
            if chunk.len() == CHUNK {
                conn.prepare_cached(&sql)?.execute(params)?;
            } else {
                conn.execute(&sql, params)?;
            }
        }
        Ok(())
    }
}

impl HistoryInsertions {
    pub(crate) fn note(&mut self, event: &Contribution, time_ms: i64) {
        let bucket = &event.bucket;
        let (count, first, last) = self
            .days
            .entry(bucket.local_date.clone())
            .or_insert((0, time_ms, time_ms));
        *count += 1;
        *first = (*first).min(time_ms);
        *last = (*last).max(time_ms);
        let harness = bucket.harness.as_str();
        let hour = time_ms.div_euclid(3_600_000) * 3_600_000;
        self.dirty.insert((
            "day",
            bucket.local_date.clone(),
            harness.into(),
            bucket.model.clone(),
        ));
        self.dirty.insert((
            "hour",
            format!("{hour:018}"),
            harness.into(),
            bucket.model.clone(),
        ));
        self.dirty.insert((
            "session",
            harness.into(),
            event.session_id.clone(),
            String::new(),
        ));
    }

    pub(crate) fn flush(self, conn: &Connection) -> StoreResult<()> {
        let mut bounds = conn.prepare_cached(
            "INSERT INTO retained_day_bounds VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (local_date) DO UPDATE SET
               event_count = retained_day_bounds.event_count + excluded.event_count,
               first_ms = MIN(retained_day_bounds.first_ms, excluded.first_ms),
               last_ms = MAX(retained_day_bounds.last_ms, excluded.last_ms)",
        )?;
        for (day, (count, first, last)) in self.days {
            bounds.execute(params![day, count, first, last])?;
        }
        let mut dirty =
            conn.prepare_cached("INSERT OR IGNORE INTO sync_dirty VALUES (?1, ?2, ?3, ?4)")?;
        for (kind, a, b, c) in self.dirty {
            dirty.execute(params![kind, a, b, c])?;
        }
        Ok(())
    }
}

pub(super) fn insert(
    conn: &Connection,
    resolver: &mut Option<tokencup_collector::project::ProjectResolver>,
    pricer: Option<&dyn Pricer>,
    events: Vec<Active>,
) -> StoreResult<usize> {
    if events.is_empty() {
        return Ok(0);
    }
    let project_ids = projects::ensure_cwds(
        conn,
        resolver,
        events.iter().filter_map(|row| row.event.cwd.as_deref()),
    )?;
    let offset = current_offset();
    let mut batch = Vec::with_capacity(events.len());
    let mut insertions = HistoryInsertions::default();
    let mut groups = std::collections::HashMap::<(Bucket, String), RollupAddition>::new();
    for Active {
        source,
        provider_id,
        rank,
        message,
        local_date,
        event,
    } in events
    {
        let time = local_time(event.ts_ms, offset)?;
        let date = local_date.unwrap_or_else(|| time.date());
        let day = date.to_string();
        let (cost, savings, source_of_price, price_from) =
            price(pricer, event.harness, &event.model, &event.tokens, None)?;
        let project = event
            .cwd
            .as_ref()
            .and_then(|cwd| project_ids.get(cwd))
            .cloned()
            .flatten();
        let contribution = Contribution {
            bucket: Bucket {
                local_date: day.clone(),
                harness: event.harness,
                model: event.model.clone(),
                cwd: event
                    .cwd
                    .clone()
                    .unwrap_or_else(|| UNKNOWN_PROJECT.to_owned()),
            },
            session_id: event.session_id.clone(),
            tokens: event.tokens,
            cost: cost.unwrap_or_default(),
            price_source: Some(source_of_price),
            savings,
            is_error: event.is_error,
        };
        insertions.note(&contribution, event.ts_ms);
        groups
            .entry((contribution.bucket.clone(), contribution.session_id.clone()))
            .or_default()
            .add(&contribution);
        batch.push(HistoryInsert {
            source,
            provider_id,
            rank,
            message,
            id: event.id,
            harness: event.harness.as_str(),
            session: event.session_id,
            cwd: event.cwd,
            project,
            model: event.model,
            time_ms: event.ts_ms,
            tokens: event.tokens,
            cost,
            savings,
            is_error: event.is_error,
            price_source: crate::prices::source_code(source_of_price),
            price_from,
            day,
            hour: local_date.map_or_else(|| time.hour(), |_| 0),
            weekday: date.weekday().num_days_from_monday(),
        });
    }
    batch.sort_unstable_by_key(|event| event.time_ms);
    HistoryInsert::write_page(conn, &batch)?;
    let mut rollups = RollupWriter::new(conn)?;
    for ((bucket, session), total) in groups {
        rollups.add_group(&bucket, &session, &total)?;
    }
    insertions.flush(conn)?;
    Ok(batch.len())
}
