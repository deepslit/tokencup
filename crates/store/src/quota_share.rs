use std::time::{Duration, Instant};

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, OptionalExtension, Transaction, TransactionBehavior};
use serde::{de::DeserializeOwned, Serialize};
use tokencup_model::{QuotaShareGroup, QuotaSnapshot, QuotaWindowKind, TimeRange};

use crate::{decode_json, Store, StoreResult, UsageFilter};

const PLAN_FITS: &str = "quota_rate:plan_fits";
const PREVIOUS: &str = "quota_rate:previous";

pub fn kind_name(kind: &QuotaWindowKind) -> &'static str {
    match kind {
        QuotaWindowKind::FiveHour => "five_hour",
        QuotaWindowKind::Weekly => "weekly",
        QuotaWindowKind::WeeklyOpus => "weekly_opus",
        QuotaWindowKind::WeeklySonnet => "weekly_sonnet",
        QuotaWindowKind::Daily => "daily",
        QuotaWindowKind::Monthly => "monthly",
        QuotaWindowKind::Other => "other",
    }
}

pub fn thread_cpu_time() -> Option<Duration> {
    crate::sync::thread_cpu_time()
}

/// Share the parser replay's CPU allowance and return a wake time if another
/// batch owns the slot. No pacing sleep holds the SQLite writer.
pub fn with_replay_budget<T>(
    core_divisor: u32,
    step: impl FnOnce() -> T,
) -> (Option<T>, Option<Instant>) {
    let (result, outcome) = tokencup_collector::common::ReadControl::default().run(|| {
        let _budget = crate::sync::SharedReplayBudget::start(true, core_divisor)?;
        Some(step())
    });
    (result, outcome.retry_at)
}

pub type SnapshotRow = (i64, i64, Option<QuotaSnapshot>);

#[derive(Clone, Copy, Debug)]
pub struct Rise {
    pub from_ms: i64,
    pub through_ms: i64,
    pub window_ms: i64,
    pub percent: f64,
}

#[derive(Clone, Copy, Serialize, serde::Deserialize)]
pub struct ClosedWindow {
    pub range: TimeRange,
    pub used: f64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareRevision {
    pub usage: i64,
    pub fit: i64,
    pub reading: i64,
    pub attribution: i64,
    pub snapshot_edits: i64,
    plans: Option<String>,
    pub routes: i64,
    pub peers: String,
    database: Vec<u8>,
    projects: i64,
}

impl ShareRevision {
    pub fn differs_only_in_usage(&self, old: &Self) -> bool {
        self.usage >= old.usage
            && self.fit == old.fit
            && self.reading == old.reading
            && self.attribution == old.attribution
            && self.snapshot_edits == old.snapshot_edits
            && self.plans == old.plans
            && self.routes == old.routes
            && self.peers == old.peers
            && self.database == old.database
            && self.projects == old.projects
    }
}

pub const CLAUDE_EDITS: &str = "quota-rate:claude-edits";

impl Store {
    pub fn quota_rate_revision(&self) -> StoreResult<ShareRevision> {
        let mut revision = self
            .conn
            .prepare_cached(
                "SELECT usage, fit, reading, attribution, routes, database_id, revision, snapshot_edits,
                   (SELECT value FROM kv WHERE key = 'subscription:plan-version')
             FROM quota_rate_revision, subscription_usage_revision, project_merge_revision
             WHERE quota_rate_revision.id = 1 AND subscription_usage_revision.id = 1",
            )?
            .query_row([], |row| {
                Ok(ShareRevision {
                    usage: row.get(0)?,
                    fit: row.get(1)?,
                    reading: row.get(2)?,
                    attribution: row.get(3)?,
                    routes: row.get(4)?,
                    database: row.get(5)?,
                    projects: row.get(6)?,
                    snapshot_edits: row.get(7)?,
                    plans: row.get(8)?,
                    peers: String::new(),
                })
            })?;
        revision.peers = crate::devices::peer_version(&self.conn)?;
        Ok(revision)
    }

    pub fn quota_rate_usage_changes(
        &self,
        after: i64,
        mut matches: impl FnMut(i64, tokencup_model::Harness, &str, &str) -> bool,
    ) -> StoreResult<bool> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT hour_ms, harness, model, route FROM quota_rate_usage_changes
             WHERE revision > ? AND route IN ('unknown', 'official')",
        )?;
        let mut rows = stmt.query([after])?;
        while let Some(row) = rows.next()? {
            if matches(
                row.get(0)?,
                crate::read_harness(row, 1)?,
                row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?,
                row.get_ref(3)?.as_str().map_err(rusqlite::Error::from)?,
            ) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn quota_rate_dirty_hour(
        &self,
        after: i64,
        from: i64,
        to: i64,
    ) -> StoreResult<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT MIN(hour_ms) FROM quota_rate_usage_changes
             WHERE revision > ? AND hour_ms >= ? AND hour_ms <= ?
               AND route IN ('unknown', 'official')",
            )?
            .query_row(params![after, from, to], |row| row.get(0))?)
    }

    pub fn quota_rate_evidence<T: DeserializeOwned>(
        &self,
        pool: &str,
        plan: &str,
    ) -> StoreResult<Option<T>> {
        Ok(self
            .conn
            .prepare_cached("SELECT history FROM quota_rate_evidence WHERE pool = ? AND plan = ?")?
            .query_row(params![pool, plan], |row| decode_json(row, 0))
            .optional()?)
    }

    pub fn save_quota_rate_evidence<T: Serialize>(
        &self,
        pool: &str,
        plan: &str,
        history: &T,
    ) -> StoreResult<()> {
        let history = serde_json::to_string(history)?;
        self.conn
            .prepare_cached(
                "INSERT INTO quota_rate_evidence VALUES (?, ?, ?)
             ON CONFLICT(pool, plan) DO UPDATE SET history = excluded.history",
            )?
            .execute(params![pool, plan, history])?;
        Ok(())
    }

    pub fn quota_rate_transaction<T>(
        &self,
        work: impl FnOnce() -> StoreResult<T>,
    ) -> StoreResult<T> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let result = work()?;
        tx.commit()?;
        Ok(result)
    }

    pub fn set_quota_rate_cursor<T: Serialize>(&self, key: &str, cursor: &T) -> StoreResult<()> {
        crate::write_kv(&self.conn, key, cursor)
    }

    pub fn quota_rate_plan_fits<T: DeserializeOwned>(&self) -> StoreResult<Option<T>> {
        self.kv_get(PLAN_FITS)
    }

    pub fn save_quota_rate_plan_fits<T: Serialize>(&self, fits: &T) -> StoreResult<()> {
        crate::write_kv(&self.conn, PLAN_FITS, fits)
    }

    pub fn previous_quota_rates<T: DeserializeOwned>(&self) -> StoreResult<Option<T>> {
        self.kv_get(PREVIOUS)
    }

    pub fn save_previous_quota_rates<T: Serialize>(&self, rates: &T) -> StoreResult<()> {
        crate::write_kv(&self.conn, PREVIOUS, rates)
    }

    pub fn discard_previous_quota_rates(&self) -> StoreResult<()> {
        self.conn
            .execute("DELETE FROM kv WHERE key = ?", [PREVIOUS])?;
        Ok(())
    }

    pub fn clear_quota_rate_pool(&self, id: &str) -> StoreResult<()> {
        for sql in [
            "DELETE FROM quota_rate_evidence WHERE pool = ?",
            "DELETE FROM quota_rate_rises WHERE pool = ?",
            "DELETE FROM quota_rate_closed_windows WHERE pool = ?",
            "DELETE FROM quota_rate_pools WHERE id = ?",
        ] {
            self.conn.prepare_cached(sql)?.execute([id])?;
        }
        Ok(())
    }

    pub fn clear_quota_rate_evidence(&self) -> StoreResult<()> {
        self.discard_previous_quota_rates()?;
        self.conn.execute_batch(
            "DELETE FROM quota_rate_evidence;
             DELETE FROM quota_rate_rises;
             DELETE FROM quota_rate_closed_windows;
             DELETE FROM quota_rate_pools;",
        )?;
        self.conn
            .execute("DELETE FROM kv WHERE key = ?", [PLAN_FITS])?;
        self.bump_quota_rate_revision(true, true)
    }

    pub fn quota_rate_snapshot_head(&self) -> StoreResult<i64> {
        Ok(self
            .conn
            .prepare_cached("SELECT COALESCE(MAX(id), 0) FROM quota_snapshots")?
            .query_row([], |row| row.get(0))?)
    }

    pub fn quota_rate_snapshot_page(
        &self,
        head: i64,
        position: (i64, i64),
        live: bool,
        claude_only: bool,
        limit: u32,
    ) -> StoreResult<Vec<SnapshotRow>> {
        let (sql, values) = if live {
            ("SELECT id, fetched_ms, payload FROM quota_snapshots WHERE id > ?1 ORDER BY id LIMIT ?4",
             [position.1, 0, 0, i64::from(limit)])
        } else if claude_only {
            (
                "SELECT id, fetched_ms, payload FROM quota_snapshots INDEXED BY quota_snapshot_time
                 WHERE harness = 'claude' AND id <= ?1 AND (fetched_ms, id) > (?2, ?3)
                 ORDER BY fetched_ms, id LIMIT ?4",
                [head, position.0, position.1, i64::from(limit)],
            )
        } else {
            (
                "SELECT id, fetched_ms, payload FROM quota_snapshots INDEXED BY quota_snapshot_time
              WHERE id <= ?1 AND (fetched_ms, id) > (?2, ?3)
              ORDER BY fetched_ms, id LIMIT ?4",
                [head, position.0, position.1, i64::from(limit)],
            )
        };
        let mut stmt = self.conn.prepare_cached(sql)?;
        let rows = stmt.query_map(values, |row| {
            Ok((row.get(0)?, row.get(1)?, decode_json(row, 2).ok()))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn quota_rate_pools<T: DeserializeOwned>(&self) -> StoreResult<Vec<T>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT state FROM quota_rate_pools ORDER BY id")?;
        let rows = stmt.query_map([], |row| decode_json(row, 0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_quota_rate_pool<T: Serialize>(&self, id: &str, state: &T) -> StoreResult<()> {
        let state = serde_json::to_string(state)?;
        self.conn
            .prepare_cached(
                "INSERT INTO quota_rate_pools VALUES (?, ?)
             ON CONFLICT(id) DO UPDATE SET state = excluded.state",
            )?
            .execute(params![id, state])?;
        Ok(())
    }

    pub fn record_quota_rate_closed_window(
        &self,
        pool: &str,
        window: ClosedWindow,
    ) -> StoreResult<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO quota_rate_closed_windows VALUES (?, ?, ?, ?)
                 ON CONFLICT(pool, end_ms) DO UPDATE SET used = MAX(used, excluded.used)",
            )?
            .execute(params![
                pool,
                window.range.to_ms,
                window.range.from_ms,
                window.used
            ])?;
        Ok(())
    }

    pub fn quota_rate_closed_windows(
        &self,
        pool: &str,
        range: TimeRange,
    ) -> StoreResult<Vec<ClosedWindow>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT start_ms, end_ms, used FROM quota_rate_closed_windows
             WHERE pool = ? AND end_ms > ? AND start_ms < ? ORDER BY end_ms",
        )?;
        let rows = stmt.query_map(params![pool, range.from_ms, range.to_ms], |row| {
            Ok(ClosedWindow {
                range: TimeRange {
                    from_ms: row.get(0)?,
                    to_ms: row.get(1)?,
                },
                used: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn quota_rate_add_rise(
        &self,
        pool: &str,
        plan: &str,
        ordinal: i64,
        rise: Rise,
    ) -> StoreResult<()> {
        self.conn
            .prepare_cached("INSERT OR IGNORE INTO quota_rate_rises VALUES (?, ?, ?, ?, ?, ?, ?)")?
            .execute(params![
                pool,
                plan,
                rise.through_ms,
                ordinal,
                rise.from_ms,
                rise.window_ms,
                rise.percent
            ])?;
        Ok(())
    }

    pub fn quota_rate_rises(&self, pool: &str, plan: &str, since: i64) -> StoreResult<Vec<Rise>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT from_ms, through_ms, window_ms, percent FROM quota_rate_rises
             WHERE pool = ? AND plan = ? AND through_ms >= ? ORDER BY through_ms, ordinal",
        )?;
        let rows = stmt.query_map(params![pool, plan, since], |row| {
            Ok(Rise {
                from_ms: row.get(0)?,
                through_ms: row.get(1)?,
                window_ms: row.get(2)?,
                percent: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn quota_rate_adopt_plan(&self, pool: &str, plan: &str) -> StoreResult<bool> {
        let rises = self
            .conn
            .prepare_cached("UPDATE quota_rate_rises SET plan = ? WHERE pool = ? AND plan = ''")?
            .execute(params![plan, pool])?;
        self.conn
            .prepare_cached("UPDATE quota_rate_evidence SET plan = ? WHERE pool = ? AND plan = ''")?
            .execute(params![plan, pool])?;
        Ok(rises > 0)
    }

    pub fn bump_quota_rate_revision(&self, fit: bool, reading: bool) -> StoreResult<()> {
        if fit || reading {
            self.conn.prepare_cached(
                "UPDATE quota_rate_revision SET fit = fit + ?, reading = reading + ? WHERE id = 1",
            )?.execute(params![fit, reading])?;
        }
        Ok(())
    }

    /// Resolve subscription and plan time ranges before reading. Full hours
    /// use the incrementally maintained routed session rollups. SQLite sums
    /// the fragments at range or attribution boundaries at exact timestamps.
    pub fn quota_rate_costs(
        &self,
        range: TimeRange,
        group: QuotaShareGroup,
        filter: UsageFilter<'_>,
        with_tokens: bool,
        mut visit: impl FnMut(&str, &str, f64, [f64; 3]),
    ) -> StoreResult<()> {
        let mut indexed = None;
        for (part, full) in crate::heavy_reads::hour_ranges(range) {
            let (source, timestamp) = if full {
                let source = if group == QuotaShareGroup::Session {
                    "read_sessions_hours"
                } else {
                    "read_hours"
                };
                (source, "hour_ms")
            } else {
                let ready = !with_tokens
                    && group != QuotaShareGroup::Day
                    && match indexed {
                        Some(ready) => ready,
                        None => {
                            let ready = self.request_index_ready()?;
                            indexed = Some(ready);
                            ready
                        }
                    };
                (
                    if ready {
                        "read_request_index"
                    } else {
                        "routed_events"
                    },
                    "ts_ms",
                )
            };
            let key = match group {
                QuotaShareGroup::Total => "''",
                QuotaShareGroup::Harness => "harness",
                QuotaShareGroup::Model => "model",
                QuotaShareGroup::Project => "COALESCE(project_id, '__unknown__')",
                QuotaShareGroup::Session => "harness || ':' || session_id",
                QuotaShareGroup::Day => "local_date",
                QuotaShareGroup::Hour if full => "CAST(hour_ms AS TEXT)",
                QuotaShareGroup::Hour => {
                    "CAST(ts_ms - ((ts_ms % 3600000 + 3600000) % 3600000) AS TEXT)"
                }
            };
            let tokens = if with_tokens {
                ", TOTAL(input), TOTAL(cache_read), TOTAL(output)"
            } else {
                ""
            };
            let mut sql = format!(
                "SELECT {key}, model, TOTAL(cost_usd){tokens} FROM {source}
                 WHERE {timestamp} >= ? AND {timestamp} < ? AND cost_usd > 0
                 AND route IN ('unknown', 'official')"
            );
            let mut values: Vec<Value> = vec![part.from_ms.into(), part.to_ms.into()];
            filter.append(&mut sql, &mut values, &self.conn)?;
            sql.push_str(
                if group == QuotaShareGroup::Total || group == QuotaShareGroup::Model {
                    " GROUP BY model"
                } else {
                    " GROUP BY 1, 2"
                },
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(values))?;
            while let Some(row) = rows.next()? {
                visit(
                    row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?,
                    row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?,
                    row.get(2)?,
                    if with_tokens {
                        [row.get(3)?, row.get(4)?, row.get(5)?]
                    } else {
                        [0.; 3]
                    },
                );
            }
        }
        Ok(())
    }

    /// Stop at the first attributed request. Codex sums costs and counts
    /// from hourly rollups, but still needs to exclude unmatched rises.
    pub fn quota_rate_has_usage(
        &self,
        range: TimeRange,
        filter: UsageFilter<'_>,
        accepts: impl Fn(&str) -> bool,
    ) -> StoreResult<bool> {
        let source = if self.request_index_ready()? {
            "read_request_index"
        } else {
            "routed_events"
        };
        let mut sql = format!(
            "SELECT model FROM {source}
            WHERE ts_ms >= ? AND ts_ms < ? AND cost_usd > 0 AND route IN ('unknown','official')"
        );
        let mut values = vec![range.from_ms.into(), range.to_ms.into()];
        filter.append(&mut sql, &mut values, &self.conn)?;
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            if accepts(row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Load only timestamp, model and cost for learning. Each row is consumed in
    /// a single pass over the consecutive observed-rise intervals.
    pub fn quota_rate_evidence_costs(
        &self,
        range: TimeRange,
        periods: &[crate::UsagePeriod],
        prefixes: &[String],
        mut visit: impl FnMut(i64, &str, f64),
    ) -> StoreResult<()> {
        let source = if self.request_index_ready()? {
            "read_request_index"
        } else {
            "routed_events"
        };
        let mut sql = format!(
            "SELECT ts_ms, model, cost_usd FROM {source}
             WHERE ts_ms >= ? AND ts_ms < ? AND cost_usd > 0
               AND route IN ('unknown', 'official')",
        );
        let mut values = vec![range.from_ms.into(), range.to_ms.into()];
        // Make the common single-harness scan eligible for the narrow index.
        // The attribution disjunction below still applies each route and period.
        if let Some(harness) = periods.first().and_then(|period| period.harness) {
            if periods.iter().all(|period| period.harness == Some(harness)) {
                sql.push_str(" AND harness = ?");
                values.push(harness.as_str().to_owned().into());
            }
        }
        crate::append_subscription_periods(
            &mut sql,
            &mut values,
            &self.conn,
            periods,
            prefixes,
            range,
        )?;
        sql.push_str(" ORDER BY ts_ms");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut rows = stmt.query(params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            visit(
                row.get(0)?,
                row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?,
                row.get(2)?,
            );
        }
        Ok(())
    }

    pub fn legacy_quota_rates_pending(&self) -> StoreResult<bool> {
        Ok(self.kv_get::<bool>("quota_rate:cleanup_done")? != Some(true))
    }

    /// One small transaction per step. Deleted rows and dropped tables are the
    /// durable cursor. Drop children before their foreign-key parents.
    pub fn cleanup_legacy_quota_rates(&self, limit: u32) -> StoreResult<bool> {
        const TABLES: &[(&str, &str)] = &[
            (
                "quota_share_hours",
                "(kind, ts_ms, pool, session, project, model, day, hour_ms, harness)",
            ),
            ("quota_share_allocations", "rowid"),
            ("quota_share_intervals", "id"),
            ("quota_share_windows", "id"),
            ("quota_share_pools", "id"),
        ];
        self.quota_rate_transaction(|| {
            for &(table, key) in TABLES {
                if !self.conn.prepare_cached(
                    "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?",
                )?.exists([table])? {
                    continue;
                }
                let columns = key.trim_matches(['(', ')']);
                let deleted = self.conn.execute(
                    &format!("DELETE FROM {table} WHERE {key} IN (SELECT {columns} FROM {table} LIMIT ?)"),
                    [limit],
                )?;
                if deleted == 0 {
                    self.conn.execute_batch(&format!("DROP TABLE {table}"))?;
                }
                return Ok(true);
            }
            self.conn.execute("DELETE FROM kv WHERE key GLOB 'quota_share:*'", [])?;
            crate::write_kv(&self.conn, "quota_rate:cleanup_done", &true)?;
            Ok(false)
        })
    }
}

#[cfg(test)]
pub(crate) const DROP_SHARE_SCHEMA: &str = "
DROP TRIGGER quota_rate_usage_insert;
DROP TRIGGER quota_rate_usage_delete;
DROP TRIGGER quota_rate_usage_edit;
DROP TRIGGER quota_rate_login_insert;
DROP TRIGGER quota_rate_login_update;
DROP TRIGGER quota_rate_login_delete;
DROP TRIGGER quota_rate_snapshot_edit;
DROP TRIGGER quota_rate_snapshot_delete;
DROP TABLE quota_rate_usage_changes;
DROP TABLE quota_rate_evidence;
DROP TABLE quota_rate_rises;
DROP TABLE quota_rate_pools;
DROP TABLE quota_rate_revision;
DROP TABLE IF EXISTS quota_rate_closed_windows;
DROP TABLE IF EXISTS quota_share_hours;
DROP TABLE IF EXISTS quota_share_allocations;
DROP TABLE IF EXISTS quota_share_intervals;
DROP TABLE IF EXISTS quota_share_windows;
DROP TABLE IF EXISTS quota_share_pools;";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_cleanup_deletes_bounded_pages_and_resumes() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("cleanup.db");
        let store = Store::open(&db)?;
        store.conn.execute_batch(
            "INSERT INTO quota_share_pools VALUES ('fixture', '', '', '{}', '{}');
             INSERT INTO quota_share_windows (id, pool, from_ms) VALUES (1, 'fixture', 0);
             INSERT INTO quota_share_intervals (id, window_id, from_ms, through_ms, estimated,
               percent, other, peer_percent, costs) VALUES (1, 1, 0, 1, 0, 1, 0, 0, '{}');
             INSERT INTO quota_share_hours VALUES ('weekly', 0, 'fixture', '', '', '', '', 0, '', 1, 0, 1),
               ('weekly', 1, 'fixture', '', '', '', '', 1, '', 1, 0, 1);",
        )?;
        assert!(store.cleanup_legacy_quota_rates(1)?);
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM quota_share_hours", [], |row| row
                    .get::<_, i64>(0))?,
            1
        );
        drop(store);
        let store = Store::open(&db)?;
        for _ in 0..16 {
            if !store.cleanup_legacy_quota_rates(1)? {
                assert!(!store.legacy_quota_rates_pending()?);
                assert!(store
                    .conn
                    .prepare("PRAGMA foreign_key_check")?
                    .query([])?
                    .next()?
                    .is_none());
                return Ok(());
            }
        }
        panic!("legacy cleanup stalled");
    }
}
