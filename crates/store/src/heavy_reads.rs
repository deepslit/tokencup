use std::collections::HashMap;

use rusqlite::functions::{Aggregate, Context, FunctionFlags};
use rusqlite::{params_from_iter, Connection, OptionalExtension, Row};
use tokencup_model::{Harness, TimeRange, TokenCounts};

use crate::rollups::read_tokens;
use crate::{read_harness, Store, StoreResult, UsageFilter};

const HOUR: i64 = 3_600_000;
const SAMPLE_BYTES: usize = 25;
const REJECTED_SPEED: u8 = 8;
const GUARDED_SPEED: u8 = 16;
/// Packed with the first-token rule ([`UNTIMED_MIN_OUTPUT`]). Older records
/// without a TTFT carry speeds that counted the wait as generation; they are
/// ignored until the repair below rebuilds their day.
const FIRST_TOKEN_RULE: u8 = 32;
const SPEED_HISTOGRAM_PROGRESS: &str = "read.speed_histogram_v3";

/// Without a time to first token, the timing window also holds the wait
/// before output starts (queueing, prompt processing, thinking that is not
/// streamed). For a short reply that wait dominates: Codex replies under 200
/// tokens measured a median of 24 tok/s against 46 for replies of 1000 or
/// more. Only long outputs keep the wait a small share of the window, so a
/// request without TTFT counts toward speed only from this many output tokens.
/// Shorter ones have no reliable timing; they are not timing errors.
pub const UNTIMED_MIN_OUTPUT: u64 = 1_000;

fn pending_changes(conn: &Connection) -> StoreResult<(bool, bool, bool)> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM read_pending),
                    EXISTS(SELECT 1 FROM read_dirty_days),
                    EXISTS(SELECT 1 FROM read_dirty_hours)",
        )?
        .query_row([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?)
}

pub(crate) fn hours_current(conn: &Connection) -> StoreResult<bool> {
    Ok(pending_changes(conn)? == (false, false, false))
}

pub(crate) fn refresh(conn: &Connection) -> StoreResult<()> {
    let (has_pending, has_dirty_days, has_dirty_hours) = pending_changes(conn)?;
    if !has_pending && !has_dirty_days && !has_dirty_hours {
        return Ok(());
    }
    for sql in include_str!("refresh_routed_reads.sql").split_terminator(';') {
        let sql = sql.trim();
        if sql.is_empty() {
            continue;
        }
        if !has_dirty_days && sql.contains("read_dirty_days") {
            continue;
        }
        if !has_dirty_hours && sql.contains("read_dirty_hours") {
            continue;
        }
        if !has_pending && sql == "DELETE FROM read_pending" {
            continue;
        }
        conn.prepare_cached(sql)?.execute([])?;
    }
    Ok(())
}

pub(crate) fn refresh_legacy(conn: &Connection) -> StoreResult<()> {
    refresh_with(
        conn,
        "SELECT EXISTS(SELECT 1 FROM read_pending) OR EXISTS(SELECT 1 FROM read_dirty_days)",
        include_str!("refresh_heavy_reads.sql"),
    )
}

fn refresh_with(conn: &Connection, has_work: &str, statements: &str) -> StoreResult<()> {
    let pending = conn
        .prepare_cached(has_work)?
        .query_row([], |row| row.get::<_, bool>(0))?;
    if pending {
        for sql in statements.split_terminator(';') {
            let sql = sql.trim();
            if !sql.is_empty() {
                conn.prepare_cached(sql)?.execute([])?;
            }
        }
    }
    Ok(())
}

struct AggEfforts;

impl Aggregate<Vec<String>, String> for AggEfforts {
    fn init(&self, _ctx: &mut Context<'_>) -> rusqlite::Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn step(&self, ctx: &mut Context<'_>, acc: &mut Vec<String>) -> rusqlite::Result<()> {
        if let Some(raw) = ctx.get::<Option<String>>(0)? {
            for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !acc.iter().any(|existing| existing == part) {
                    acc.push(part.to_owned());
                }
            }
        }
        Ok(())
    }

    fn finalize(
        &self,
        _ctx: &mut Context<'_>,
        acc: Option<Vec<String>>,
    ) -> rusqlite::Result<String> {
        let Some(mut vals) = acc else {
            return Ok(String::new());
        };
        if vals.is_empty() {
            return Ok(String::new());
        }
        if vals.len() == 1 {
            return Ok(vals.pop().unwrap_or_default());
        }
        vals.sort_unstable();
        Ok(vals.join(","))
    }
}

pub(crate) fn register(conn: &Connection) -> StoreResult<()> {
    conn.create_aggregate_function(
        "tokencup_timings",
        4,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        PackTimings,
    )?;
    conn.create_aggregate_function(
        "tokencup_agg_efforts",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        AggEfforts,
    )?;
    conn.create_scalar_function(
        "tokencup_event_order",
        2,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| {
            let sortable = |value: i64| ((value as u64) ^ (1 << 63)).to_be_bytes();
            let mut key = Vec::with_capacity(16);
            key.extend(sortable(ctx.get(0)?));
            key.extend(sortable(ctx.get(1)?));
            Ok(key)
        },
    )?;
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub struct TimingSample {
    pub ttft_ms: Option<i64>,
    pub speed: Option<f64>,
    pub rejected_speed: bool,
    pub estimated: bool,
    pub count: u64,
}

impl TimingSample {
    /// A TTFT counts as known whether a harness logged it or estimated it
    /// from log order (Claude Code, Antigravity): either way the wait is
    /// subtracted, so those requests keep the plain guard.
    pub fn new(
        output: u64,
        ttft_ms: Option<i64>,
        latency_ms: Option<i64>,
        estimated: bool,
    ) -> Self {
        let generation = latency_ms.and_then(|latency| latency.checked_sub(ttft_ms.unwrap_or(0)));
        let speed = generation
            .filter(|&ms| ms > 0)
            .map(|ms| output as f64 * 1_000.0 / ms as f64);
        let rejected_speed = generation.is_some_and(|ms| output >= 200 && ms < 1_000)
            || speed.is_some_and(|speed| speed > 1_500.0);
        // The guard runs first and is unchanged, so this rule never moves a
        // request into or out of the rejection count.
        let reliable = ttft_ms.is_some() || output >= UNTIMED_MIN_OUTPUT;
        let speed = speed.filter(|_| {
            reliable && !rejected_speed && output >= 50 && generation.is_some_and(|ms| ms >= 200)
        });
        Self {
            ttft_ms,
            speed,
            rejected_speed,
            estimated,
            count: 1,
        }
    }
}

struct PackTimings;
type Histogram = HashMap<(u8, i64, u64), u64>;

impl Aggregate<Histogram, Vec<u8>> for PackTimings {
    fn init(&self, _: &mut Context<'_>) -> rusqlite::Result<Histogram> {
        Ok(HashMap::new())
    }

    fn step(&self, ctx: &mut Context<'_>, histogram: &mut Histogram) -> rusqlite::Result<()> {
        let sample = TimingSample::new(ctx.get(2)?, ctx.get(0)?, ctx.get(1)?, ctx.get(3)?);
        let flags = GUARDED_SPEED
            | FIRST_TOKEN_RULE
            | u8::from(sample.estimated)
            | (u8::from(sample.ttft_ms.is_some()) << 1)
            | (u8::from(sample.speed.is_some()) << 2)
            | (u8::from(sample.rejected_speed) * REJECTED_SPEED);
        let key = (
            flags,
            sample.ttft_ms.unwrap_or_default(),
            sample.speed.unwrap_or_default().to_bits(),
        );
        *histogram.entry(key).or_default() += 1;
        Ok(())
    }

    fn finalize(
        &self,
        _: &mut Context<'_>,
        histogram: Option<Histogram>,
    ) -> rusqlite::Result<Vec<u8>> {
        let histogram = histogram.unwrap_or_default();
        let mut packed = Vec::with_capacity(histogram.len() * SAMPLE_BYTES);
        for ((flags, ttft, speed), count) in histogram {
            packed.push(flags);
            packed.extend(ttft.to_le_bytes());
            packed.extend(speed.to_le_bytes());
            packed.extend(count.to_le_bytes());
        }
        Ok(packed)
    }
}

pub struct HourUsage {
    pub hour_ms: i64,
    pub weekday: u8,
    pub local_hour: u8,
    pub first_ms: i64,
    pub last_ms: i64,
    pub requests: u64,
    pub cost_usd: f64,
    pub tokens: TokenCounts,
}

// A query may cut through two hours. For those fragments alone, consult
// retained detail. Partial local days can still use whole hours.
pub(crate) fn hour_floor(ts: i64) -> i64 {
    ts.saturating_sub(ts.rem_euclid(HOUR))
}

pub(crate) fn hour_ceiling(ts: i64) -> i64 {
    ts.saturating_add((HOUR - ts.rem_euclid(HOUR)) % HOUR)
}

pub(crate) fn hour_ranges(range: TimeRange) -> impl Iterator<Item = (TimeRange, bool)> {
    let start_full = hour_ceiling(range.from_ms);
    let end_full = hour_floor(range.to_ms);
    [
        (range.from_ms, start_full.min(range.to_ms), false),
        (start_full, end_full, true),
        (end_full.max(start_full), range.to_ms, false),
    ]
    .into_iter()
    .filter_map(|(from_ms, to_ms, full)| {
        (from_ms < to_ms).then_some((TimeRange { from_ms, to_ms }, full))
    })
}

impl Store {
    pub fn speed_histograms_ready(&self) -> StoreResult<bool> {
        Ok(matches!(
            self.kv_get::<Option<String>>(SPEED_HISTOGRAM_PROGRESS)?,
            Some(None)
        ))
    }

    /// Upgrade one retained date in a short transaction. New event writes and
    /// parser replays already pack guarded samples using the same function.
    /// v3 repacks every date once for the first-token rule; the progress key
    /// makes it resumable, and v2 stores need no separate pass first.
    pub fn rebuild_speed_histograms_day(&mut self) -> StoreResult<bool> {
        use rusqlite::TransactionBehavior;

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let progress = crate::read_kv::<Option<String>>(&tx, SPEED_HISTOGRAM_PROGRESS)?;
        if matches!(progress, Some(None)) {
            return Ok(true);
        }
        let next: Option<String> = tx.query_row(
            "SELECT MIN(local_date) FROM read_timings WHERE local_date > ?",
            [progress.flatten().unwrap_or_default()],
            |row| row.get(0),
        )?;
        if let Some(date) = &next {
            tx.execute(
                "DELETE FROM read_timing_chunks WHERE local_date = ?",
                [date],
            )?;
            tx.execute(
                "DELETE FROM read_timing_chunks_routes WHERE local_date = ?",
                [date],
            )?;
            tx.execute(
                "INSERT INTO read_timing_chunks_routes (hour_ms, local_date, harness, project_id, model, samples, route)
                 SELECT ts_ms - ((ts_ms % 3600000 + 3600000) % 3600000), local_date,
                        harness, project_id, model,
                        tokencup_timings(ttft_ms, latency_ms, output, timing_estimated), route
                 FROM routed_events WHERE local_date = ? AND (ttft_ms IS NOT NULL OR latency_ms IS NOT NULL)
                 GROUP BY 1, 2, 3, 4, 5, 7",
                [date],
            )?;
        }
        crate::write_kv(&tx, SPEED_HISTOGRAM_PROGRESS, &next)?;
        tx.commit()?;
        Ok(next.is_none())
    }

    pub fn hour_usage(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Vec<HourUsage>> {
        let mut hours = Vec::new();
        self.visit_hour_usage(range, filter, |hour| hours.push(hour))?;
        Ok(hours)
    }

    /// Stream retained hours without materializing a full year of summaries.
    pub fn visit_hour_usage(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        mut visit: impl FnMut(HourUsage),
    ) -> StoreResult<()> {
        for (range, full) in hour_ranges(range) {
            let mut sql = if full {
                String::from(
                    "SELECT hour_ms, weekday, local_hour, first_ms, last_ms, requests, cost_usd,
                            input, output, cache_read, cache_write, cache_write_1h, reasoning
                     FROM read_hours WHERE hour_ms >= ? AND hour_ms < ?",
                )
            } else {
                String::from(
                    "SELECT ts_ms - ((ts_ms % 3600000 + 3600000) % 3600000),
                            weekday, local_hour, MIN(ts_ms), MAX(ts_ms), COUNT(*),
                            COALESCE(SUM(cost_usd), 0.0), SUM(input), SUM(output), SUM(cache_read),
                            SUM(cache_write), SUM(cache_write_1h), SUM(reasoning)
                     FROM routed_events WHERE ts_ms >= ? AND ts_ms < ?",
                )
            };
            let mut values = vec![range.from_ms.into(), range.to_ms.into()];
            filter.append(&mut sql, &mut values, &self.conn)?;
            if !full {
                sql.push_str(" GROUP BY 1, 2, 3");
            }
            let mut stmt = self.conn.prepare_cached(&sql)?;
            for row in stmt.query_map(params_from_iter(values), read_hour)? {
                visit(row?);
            }
        }
        Ok(())
    }

    pub fn timing_histograms(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        mut visit: impl FnMut(Harness, &str, &[TimingSample]),
    ) -> StoreResult<()> {
        self.timing_histograms_by_project(range, filter, |harness, model, _, samples| {
            visit(harness, model, samples);
        })
    }

    pub fn timing_histograms_by_project(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        mut visit: impl FnMut(Harness, &str, Option<&str>, &[TimingSample]),
    ) -> StoreResult<()> {
        let mut samples = Vec::new();
        for (range, full) in hour_ranges(range) {
            let mut sql = String::from(if full {
                "SELECT harness, model, project_id, samples FROM read_timings WHERE hour_ms >= ? AND hour_ms < ?"
            } else {
                "SELECT harness, model, project_id, tokencup_timings(ttft_ms, latency_ms, output, timing_estimated)
                 FROM routed_events WHERE ts_ms >= ? AND ts_ms < ? AND (ttft_ms IS NOT NULL OR latency_ms IS NOT NULL)"
            });
            let mut values = vec![range.from_ms.into(), range.to_ms.into()];
            filter.append(&mut sql, &mut values, &self.conn)?;
            if !full {
                sql.push_str(" GROUP BY 1, 2, 3");
            }
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(values))?;
            while let Some(row) = rows.next()? {
                let harness = read_harness(row, 0)?;
                let model = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
                let project = row
                    .get_ref(2)?
                    .as_str_or_null()
                    .map_err(rusqlite::Error::from)?;
                let bytes = row.get_ref(3)?.as_blob().map_err(rusqlite::Error::from)?;
                let (records, remainder) = bytes.as_chunks::<SAMPLE_BYTES>();
                if !remainder.is_empty() {
                    return Err(crate::StoreError::Io(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "invalid timing histogram",
                    )));
                }
                samples.clear();
                for &[flags, payload @ ..] in records {
                    let (words, _) = payload.as_chunks::<8>();
                    let [ttft, speed, count] = words else {
                        unreachable!("a timing record has three fixed-width fields");
                    };
                    let has_ttft = flags & 2 != 0;
                    samples.push(TimingSample {
                        ttft_ms: has_ttft.then_some(i64::from_le_bytes(*ttft)),
                        // Legacy chunks lack the token and duration pair needed
                        // for the guard. Their TTFT remains readable during repair.
                        // The first-token rule only changed requests without a
                        // TTFT, so a timed record packed before it stays valid.
                        speed: (flags & (GUARDED_SPEED | 4) == (GUARDED_SPEED | 4)
                            && (has_ttft || flags & FIRST_TOKEN_RULE != 0))
                            .then_some(f64::from_le_bytes(*speed)),
                        rejected_speed: flags & REJECTED_SPEED != 0,
                        estimated: flags & 1 != 0,
                        count: u64::from_le_bytes(*count),
                    });
                }
                visit(harness, model, project, &samples);
            }
        }
        Ok(())
    }

    pub fn tool_counts(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        mut visit: impl FnMut(String, u64),
    ) -> StoreResult<()> {
        for (range, full) in hour_ranges(range) {
            let mut sql = if full {
                String::from(
                    "SELECT name, SUM(requests) FROM read_tools WHERE hour_ms >= ? AND hour_ms < ?",
                )
            } else {
                String::from(
                    "SELECT tool.value, COUNT(*) FROM routed_events CROSS JOIN json_each(tool_names) tool
                     WHERE ts_ms >= ? AND ts_ms < ? AND tool.type = 'text'",
                )
            };
            let mut values = vec![range.from_ms.into(), range.to_ms.into()];
            filter.append(&mut sql, &mut values, &self.conn)?;
            sql.push_str(" GROUP BY 1");
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(values))?;
            while let Some(row) = rows.next()? {
                visit(row.get(0)?, row.get(1)?);
            }
        }
        Ok(())
    }

    pub fn first_project_at(
        &self,
        ts: i64,
        local_hour: Option<u8>,
        filter: UsageFilter<'_>,
    ) -> StoreResult<Option<String>> {
        let mut sql = String::from("SELECT project_id FROM routed_events WHERE ts_ms = ?");
        let mut values = vec![ts.into()];
        if let Some(hour) = local_hour {
            sql.push_str(" AND local_hour = ?");
            values.push(i64::from(hour).into());
        }
        filter.append(&mut sql, &mut values, &self.conn)?;
        sql.push_str(" ORDER BY rowid LIMIT 1");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        Ok(stmt
            .query_row(params_from_iter(values), |row| row.get(0))
            .optional()?
            .flatten())
    }
}

fn read_hour(row: &Row<'_>) -> rusqlite::Result<HourUsage> {
    Ok(HourUsage {
        hour_ms: row.get(0)?,
        weekday: row.get(1)?,
        local_hour: row.get(2)?,
        first_ms: row.get(3)?,
        last_ms: row.get(4)?,
        requests: row.get(5)?,
        cost_usd: row.get(6)?,
        tokens: read_tokens(row, 7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speed(output: u64, ttft_ms: Option<i64>, latency_ms: i64) -> TimingSample {
        TimingSample::new(output, ttft_ms, Some(latency_ms), true)
    }

    #[test]
    fn requests_without_first_token_count_only_when_long() {
        // A short Codex-like reply: the wait before output dominates the window.
        let short = speed(150, None, 6_000);
        assert_eq!(short.speed, None);
        assert!(!short.rejected_speed);
        let below = speed(UNTIMED_MIN_OUTPUT - 1, None, 20_000);
        assert_eq!(below.speed, None);
        assert!(!below.rejected_speed);
        let long = speed(UNTIMED_MIN_OUTPUT, None, 20_000);
        assert_eq!(long.speed, Some(50.0));
    }

    #[test]
    fn requests_with_first_token_keep_the_plain_guard() {
        assert_eq!(speed(150, Some(1_000), 2_500).speed, Some(100.0));
        // Estimated TTFTs (log order) count as known as well.
        assert_eq!(
            TimingSample::new(60, Some(100), Some(400), true).speed,
            Some(200.0)
        );
        assert_eq!(speed(40, Some(100), 2_000).speed, None);
        assert!(speed(300, Some(100), 900).rejected_speed);
    }

    #[test]
    fn first_token_rule_leaves_rejections_unchanged() {
        // Timing errors stay timing errors, whatever the output length.
        let error = speed(300, None, 500);
        assert!(error.rejected_speed);
        assert_eq!(error.speed, None);
        let fast = speed(5_000, None, 2_000);
        assert!(fast.rejected_speed);
        assert_eq!(fast.speed, None);
    }
}
