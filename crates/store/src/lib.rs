//! Blocking SQLite storage for usage, quotas, and application settings.
//!
//! See the crate README for retention, calendar bucketing, and query semantics.

mod account_logins;
mod analytics;
mod backup;
mod capture;
mod claude_cursor;
pub mod devices;
mod events;
pub mod git;
mod heavy_reads;
pub mod history;
mod live;
pub mod plans;
pub mod prices;
mod projects;
mod quota;
pub mod quota_display;
pub mod quota_merges;
pub mod quota_share;
mod rollups;
mod sessions;
mod sync;
mod task_groups;
pub mod wrapped;

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::{
    functions::FunctionFlags, params, Connection, OpenFlags, OptionalExtension, Row,
    TransactionBehavior,
};
use serde::{de::DeserializeOwned, Serialize};
use tokencup_model::{
    FileCursor, Harness, ModelError, ModelResult, Pricer, SessionMeta, TimeRange, UsageEvent,
    UsageSink,
};

pub use account_logins::{AccountLogin, CodexRolloutAccounts};
pub use routes::{model_vendor, timeline_vendor, SubscriptionRoute};
mod routes;
pub use events::{
    EventRow, EventTiming, ModelRangeUsage, SubscriptionCursor, SubscriptionUsageRow,
};
pub use heavy_reads::{HourUsage, TimingSample, UNTIMED_MIN_OUTPUT};
pub use live::{LiveEvent, LiveMetadata, LiveUsageTotals};
pub use projects::{ProjectGitObservation, ProjectIdentitySink, ProjectRecord};
pub use rollups::{DailyRollup, DailySession, RollupActivity};
pub use sessions::{ProjectActivityFast, SessionRow};
pub use sync::{
    prepare_replays, run_replay, sync_indexed_claude, sync_live_source, sync_usage_source,
    ReplayJob, ReplayReport, SyncStorage,
};
pub use task_groups::{
    run_codex_lineage_backfill_pass, LineageBackfillOptions, LineageBackfillProgress,
    LineageBackfillStepReport, CODEX_LINEAGE_BACKFILL_KEY,
};
pub use tokencup_model::SessionQuery;

// One event write runs about 50 statements. With fewer slots every one of them
// is compiled again on each write.
const STATEMENT_CACHE: usize = 96;

const MIGRATIONS: &[&str] = &[
    include_str!("migration_1.sql"),
    include_str!("migration_2.sql"),
    include_str!("migration_3.sql"),
    include_str!("migration_4.sql"),
    include_str!("migration_5.sql"),
    include_str!("migration_6.sql"),
    include_str!("migration_7.sql"),
    include_str!("migration_8.sql"),
    include_str!("migration_9.sql"),
    include_str!("migration_10.sql"),
    include_str!("migration_11.sql"),
    include_str!("migration_12.sql"),
    include_str!("migration_13.sql"),
    include_str!("migration_14.sql"),
    include_str!("migration_15.sql"),
    include_str!("migration_16.sql"),
    include_str!("migration_17.sql"),
    include_str!("migration_18.sql"),
    include_str!("migration_19.sql"),
    include_str!("migration_20.sql"),
    include_str!("migration_21.sql"),
    include_str!("migration_22.sql"),
    include_str!("migration_23.sql"),
    include_str!("migration_24.sql"),
    include_str!("migration_25.sql"),
    include_str!("migration_26.sql"),
    include_str!("migration_27.sql"),
    include_str!("migration_28.sql"),
];
const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;
const UNKNOWN_PROJECT: &str = "__unknown__";
const WAL_SIZE_LIMIT: u64 = 16 * 1024 * 1024;
const READER_CACHE_KIB: i64 = 2_048;
const WRITER_CACHE_KIB: i64 = 8_192;
const MMAP_BYTES: i64 = 32 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("Database layout {0} is newer than supported layout {SCHEMA_VERSION}. Install the latest Tokencup from https://github.com/deepslit/tokencup/releases/latest")]
    NewerSchema(u32),
    #[error("database must be initialized by a writable connection")]
    Uninitialized,
    #[error("database writer unavailable")]
    WriterUnavailable,
    #[error("the collector does not implement capture-only replay")]
    UnsupportedReplay,
    #[error("SQLite could not enable WAL (journal mode is {0})")]
    WalUnavailable(String),
    #[error("timestamp {0} is outside the supported local calendar")]
    Timestamp(i64),
    #[error("{0} must be finite")]
    NonFinite(&'static str),
    #[error("invalid device summary: {0}")]
    DeviceSummary(&'static str),
    #[error("{0}")]
    Price(&'static str),
    #[error("{0}")]
    ProjectRule(&'static str),
}

impl From<StoreError> for ModelError {
    fn from(error: StoreError) -> Self {
        Self::Storage(error.to_string())
    }
}

pub type StoreResult<T> = Result<T, StoreError>;

/// Optional exact-match filters shared by event scans and daily rollups.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageFilter<'a> {
    pub harness: Option<Harness>,
    pub project_id: Option<&'a str>,
    pub model: Option<&'a str>,
    pub subscription_route: Option<&'a SubscriptionRoute>,
    /// ASCII case-insensitive literal prefixes. An empty list matches every model.
    pub model_prefixes: &'a [String],
    /// Allow a direct lookup of a hidden project.
    pub include_hidden: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct UsagePeriod {
    pub harness: Option<Harness>,
    pub range: TimeRange,
    pub route: Option<SubscriptionRoute>,
}

impl UsagePeriod {
    pub fn filter<'a>(
        &'a self,
        prefixes: &'a [String],
        filter: UsageFilter<'a>,
    ) -> UsageFilter<'a> {
        UsageFilter {
            harness: self.harness.or(filter.harness),
            model_prefixes: if matches!(self.route, Some(SubscriptionRoute::Provider(_))) {
                &[]
            } else {
                prefixes
            },
            subscription_route: self.route.as_ref(),
            include_hidden: true,
            ..filter
        }
    }
}

fn append_subscription_periods(
    sql: &mut String,
    values: &mut Vec<rusqlite::types::Value>,
    conn: &Connection,
    periods: &[UsagePeriod],
    prefixes: &[String],
    range: TimeRange,
) -> StoreResult<()> {
    sql.push_str(" AND (0");
    for period in periods
        .iter()
        .filter(|period| period.range.from_ms < range.to_ms && period.range.to_ms > range.from_ms)
    {
        sql.push_str(" OR (1");
        if period.range.from_ms > range.from_ms {
            sql.push_str(" AND ts_ms >= ?");
            values.push(period.range.from_ms.into());
        }
        if period.range.to_ms < range.to_ms {
            sql.push_str(" AND ts_ms < ?");
            values.push(period.range.to_ms.into());
        }
        period
            .filter(prefixes, UsageFilter::default())
            .append(sql, values, conn)?;
        sql.push(')');
    }
    sql.push(')');
    Ok(())
}

impl UsageFilter<'_> {
    fn append(
        &self,
        sql: &mut String,
        values: &mut Vec<rusqlite::types::Value>,
        conn: &Connection,
    ) -> StoreResult<()> {
        if let Some(harness) = self.harness {
            sql.push_str(" AND harness = ?");
            values.push(harness.as_str().to_owned().into());
        }
        if let Some(project) = self.project_id {
            if project == UNKNOWN_PROJECT {
                sql.push_str(" AND project_id IS NULL");
            } else {
                sql.push_str(" AND project_id = ?");
                values.push(
                    projects::canonical_id(conn, project)?
                        .unwrap_or_else(|| project.to_owned())
                        .into(),
                );
            }
        }
        if !self.include_hidden {
            sql.push_str(" AND (project_id IS NULL OR project_id NOT IN (SELECT id FROM projects WHERE hidden))");
        }
        if let Some(model) = &self.model {
            append_models(sql, values, tokencup_model::ServiceTier::aliases(model));
        }
        if let Some(route) = self.subscription_route {
            route.append(sql, values);
        }
        append_model_prefixes(sql, values, self.model_prefixes);
        Ok(())
    }
}

// Keep the indexed column bare. No normalization function per event.
fn append_models(sql: &mut String, values: &mut Vec<rusqlite::types::Value>, keys: Vec<String>) {
    sql.push_str(" AND model IN (");
    for (i, key) in keys.into_iter().enumerate() {
        if i != 0 {
            sql.push(',');
        }
        sql.push('?');
        values.push(key.into());
    }
    sql.push(')');
}

fn append_model_prefixes(
    sql: &mut String,
    values: &mut Vec<rusqlite::types::Value>,
    prefixes: &[String],
) {
    if prefixes.is_empty() {
        return;
    }
    sql.push_str(" AND (");
    for (index, prefix) in prefixes.iter().enumerate() {
        if index != 0 {
            sql.push_str(" OR ");
        }
        sql.push_str("instr(lower(model), ?) = 1");
        values.push(prefix.to_ascii_lowercase().into());
    }
    sql.push(')');
}

pub struct Store {
    conn: Connection,
    migrations_applied: u32,
    collected_history_revision: u64,
    pricer: Option<Arc<dyn Pricer>>,
    resolver: Option<tokencup_collector::project::ProjectResolver>,
    last_missing_refresh: Option<Instant>,
    overlap_cache: RefCell<Option<devices::OverlapCache>>,
    pub(crate) peer_mask_dv: i64,
    pub(crate) known_remote_mask: u32,
    pub(crate) remote_harness_mask: u32,
    pub(crate) known_native_mask: u32,
    pub(crate) native_harness_mask: u32,
}

impl Store {
    /// Keep a stable SQLite view across the read queries that build one DTO.
    pub fn read_snapshot<T>(&self, read: impl FnOnce() -> StoreResult<T>) -> StoreResult<T> {
        if !self.conn.is_autocommit() {
            return read();
        }
        let snapshot = self.conn.unchecked_transaction()?;
        let result = read()?;
        snapshot.commit()?;
        Ok(result)
    }

    pub fn open(path: impl AsRef<Path>) -> StoreResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        Self::initialize(Connection::open(path)?, true, false)
    }

    pub fn open_in_memory() -> StoreResult<Self> {
        Self::initialize(Connection::open_in_memory()?, false, false)
    }

    pub fn open_read_only(path: impl AsRef<Path>) -> StoreResult<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Self::initialize(conn, false, true)
    }

    /// A reader for the foreground pool. Warm its pages on demand and return
    /// SQLite lock errors immediately so a request can be retried.
    pub fn open_pooled_reader(path: impl AsRef<Path>) -> StoreResult<Self> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(Duration::ZERO)?;
        conn.pragma_update(None, "query_only", true)?;
        Self::configure_memory(&conn, true)?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        Self::register_functions(&conn)?;
        if schema_version(&conn)? < SCHEMA_VERSION {
            return Err(StoreError::Uninitialized);
        }
        Ok(Self::from_connection(conn))
    }

    pub fn is_autocommit(&self) -> bool {
        self.conn.is_autocommit()
    }

    fn initialize(mut conn: Connection, enable_wal: bool, read_only: bool) -> StoreResult<Self> {
        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        Self::configure_memory(&conn, read_only)?;
        conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
        Self::register_functions(&conn)?;

        let initial_version = schema_version(&conn)?;
        let mut version = initial_version;
        let mut migrations_applied = 0;
        if read_only {
            if version < SCHEMA_VERSION {
                return Err(StoreError::Uninitialized);
            }
            conn.pragma_update(None, "query_only", true)?;
        } else {
            while version < SCHEMA_VERSION {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                // Another writer may have migrated while this connection waited.
                version = schema_version(&tx)?;
                // Hold the write reservation across the snapshot and first migration.
                if enable_wal && migrations_applied == 0 && (1..SCHEMA_VERSION).contains(&version) {
                    if let Some(path) = tx.path() {
                        if backup::snapshot(Path::new(path), version).is_err() {
                            log::warn!(target: "tokencup_store::backup", "Could not back up the database before migration");
                        }
                    }
                }
                if let Some(sql) = MIGRATIONS.get(version as usize) {
                    tx.execute_batch(sql)?;
                    if version == 1 {
                        projects::migrate(&tx)?;
                    }
                    if version == 5 {
                        write_kv(&tx, "device:id", &uuid::Uuid::new_v4().to_string())?;
                    }
                    if version == 9 {
                        heavy_reads::refresh_legacy(&tx)?;
                    }
                    if version == 26 {
                        task_groups::enqueue_codex_lineage_backfill(&tx)?;
                    }
                    if version == 27 {
                        let has_col: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('session_lineages') WHERE name = 'parent_call_id')",
                            [],
                            |r| r.get(0),
                        )?;
                        if !has_col {
                            tx.execute_batch(
                                "ALTER TABLE session_lineages ADD COLUMN parent_call_id TEXT;",
                            )?;
                        }
                        for tbl in ["read_session_hours", "read_session_hours_routes"] {
                            let has_efforts: bool = tx.query_row(
                                &format!(
                                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('{tbl}') WHERE name = 'efforts')"
                                ),
                                [],
                                |r| r.get(0),
                            )?;
                            if !has_efforts {
                                tx.execute_batch(&format!(
                                    "ALTER TABLE {tbl} ADD COLUMN efforts TEXT;"
                                ))?;
                            }
                        }
                        tx.execute_batch(
                            "DROP VIEW IF EXISTS read_sessions_hours;
                             CREATE VIEW read_sessions_hours AS
                             WITH hours AS (
                                 SELECT harness, session_id, hour_ms, local_date, project_key, model, first_ms, last_ms,
                                        first_event, requests, tool_calls, cost_usd, input, output, cache_read, cache_write,
                                        cache_write_1h, reasoning, 'unknown' AS route, estimated_cost_usd, unpriced_requests,
                                        estimated_requests, efforts, 0 AS routed FROM read_session_hours
                                 UNION ALL
                                 SELECT harness, session_id, hour_ms, local_date, project_key, model, first_ms, last_ms,
                                        first_event, requests, tool_calls, cost_usd, input, output, cache_read, cache_write,
                                        cache_write_1h, reasoning, route, estimated_cost_usd, unpriced_requests,
                                        estimated_requests, efforts, 1 AS routed FROM read_session_hours_routes
                             )
                             SELECT harness, session_id, hour_ms, local_date, project_key, model, first_ms, last_ms,
                                    first_event, requests, tool_calls, cost_usd, input, output, cache_read, cache_write,
                                    cache_write_1h, reasoning, route, NULLIF(project_key, '') AS project_id,
                                    COALESCE(s.estimated_cost_usd, (
                                        SELECT TOTAL(e.cost_usd) FROM routed_events e
                                        WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                                          AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                                          AND e.local_date = s.local_date AND e.model = s.model
                                          AND COALESCE(e.project_id, '') = s.project_key
                                          AND (NOT s.routed OR e.route = s.route) AND e.price_source = 2
                                    )) AS estimated_cost_usd,
                                    COALESCE(s.unpriced_requests, (
                                        SELECT COUNT(*) FROM routed_events e
                                        WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                                          AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                                          AND e.local_date = s.local_date AND e.model = s.model
                                          AND COALESCE(e.project_id, '') = s.project_key
                                          AND (NOT s.routed OR e.route = s.route) AND COALESCE(e.price_source, e.priced) = 0
                                    )) AS unpriced_requests,
                                    s.efforts
                             FROM hours s;
                             INSERT OR IGNORE INTO event_only_sessions (harness, session_id)
                             SELECT DISTINCT s.harness, s.session_id
                             FROM read_session_hours_routes s
                             WHERE NOT EXISTS (
                                 SELECT 1 FROM sessions m
                                 WHERE m.harness = s.harness AND m.session_id = s.session_id
                             );
                             INSERT OR IGNORE INTO event_only_sessions (harness, session_id)
                             SELECT DISTINCT s.harness, s.session_id
                             FROM read_session_hours s
                             WHERE NOT EXISTS (
                                 SELECT 1 FROM sessions m
                                 WHERE m.harness = s.harness AND m.session_id = s.session_id
                             );",
                        )?;
                    }
                    version += 1;
                    migrations_applied += 1;
                    tx.pragma_update(None, "user_version", version)?;
                }
                tx.commit()?;
            }
            if enable_wal {
                let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
                if mode != "wal" {
                    return Err(StoreError::WalUnavailable(mode));
                }
                conn.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT)?;
            }
        }
        let mut store = Self::from_connection(conn);
        store.migrations_applied = migrations_applied;
        if !read_only {
            let dv: i64 = store
                .conn
                .prepare_cached("PRAGMA data_version")?
                .query_row([], |r| r.get(0))?;
            if initial_version == 0 {
                store.peer_mask_dv = dv;
                store.known_remote_mask = u32::MAX;
                store.known_native_mask = u32::MAX;
            }
        }
        store.warm_peer_cache()?;
        Ok(store)
    }

    fn from_connection(conn: Connection) -> Self {
        Self {
            conn,
            migrations_applied: 0,
            collected_history_revision: 0,
            pricer: None,
            resolver: None,
            last_missing_refresh: None,
            overlap_cache: RefCell::default(),
            peer_mask_dv: -1,
            known_remote_mask: 0,
            remote_harness_mask: 0,
            known_native_mask: 0,
            native_harness_mask: 0,
        }
    }

    pub fn migrations_applied(&self) -> u32 {
        self.migrations_applied
    }

    fn configure_memory(conn: &Connection, read_only: bool) -> StoreResult<()> {
        let cache = if read_only {
            READER_CACHE_KIB
        } else {
            WRITER_CACHE_KIB
        };
        conn.pragma_update(None, "cache_size", -cache)?;
        conn.pragma_update(None, "mmap_size", if read_only { MMAP_BYTES } else { 0 })?;
        conn.pragma_update(None, "temp_store", "FILE")?;
        Ok(())
    }

    /// Discard pages warmed by one-off maintenance, keeping prepared statements.
    pub fn release_cached_pages(&self) -> StoreResult<()> {
        Ok(self.conn.release_memory()?)
    }

    /// SQLite heap allocations across this process, including its page caches.
    /// Memory-mapped pages are OS-managed and are outside this counter.
    pub fn sqlite_heap_bytes() -> Option<u64> {
        let mut current = 0;
        let mut peak = 0;
        // SAFETY: SQLite writes two integers to these valid, distinct outputs.
        let status = unsafe {
            rusqlite::ffi::sqlite3_status64(
                rusqlite::ffi::SQLITE_STATUS_MEMORY_USED,
                &mut current,
                &mut peak,
                0,
            )
        };
        (status == rusqlite::ffi::SQLITE_OK).then_some(current as u64)
    }

    fn register_functions(conn: &Connection) -> StoreResult<()> {
        conn.create_scalar_function(
            "tokencup_lower",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| Ok(ctx.get::<Option<String>>(0)?.map(|s| s.to_lowercase())),
        )?;
        conn.create_scalar_function(
            "tokencup_harness_rank",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| {
                let harness = Harness::parse(&ctx.get::<String>(0)?);
                Ok(harness as u8)
            },
        )?;
        conn.create_scalar_function(
            "tokencup_session_duration",
            2,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| Ok(ctx.get::<i64>(0)?.saturating_sub(ctx.get(1)?)),
        )?;
        // Other trackers report base-model totals. Count all receipts
        // against their coverage before importing any residual.
        conn.create_scalar_function(
            "tokencup_base_model",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| {
                Ok(tokencup_model::ServiceTier::split(ctx.get_raw(0).as_str()?)
                    .0
                    .to_owned())
            },
        )?;
        conn.create_scalar_function(
            "tokencup_official_model",
            2,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| {
                let harness = Harness::parse(ctx.get_raw(0).as_str()?);
                Ok(routes::official_model(harness, ctx.get_raw(1).as_str()?))
            },
        )?;
        conn.create_scalar_function(
            "tokencup_merge_efforts",
            2,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| {
                let a = ctx.get::<Option<String>>(0)?;
                let b = ctx.get::<Option<String>>(1)?;
                Ok(tokencup_collector::codex::merge_effort_csv(
                    a.as_deref(),
                    b.as_deref(),
                ))
            },
        )?;
        heavy_reads::register(conn)
    }

    /// Reclaim a large WAL after a bulk write. Run outside the writer mutex.
    /// A concurrent reader or writer can defer reclaiming the physical file.
    pub fn checkpoint_large_wal(path: &Path) -> StoreResult<()> {
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        match std::fs::metadata(wal) {
            Ok(metadata) if metadata.len() > WAL_SIZE_LIMIT => {}
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.busy_timeout(Duration::ZERO)?;
        let (frames, copied): (i64, i64) =
            conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                Ok((row.get(1)?, row.get(2)?))
            })?;
        if frames >= 0 && copied == frames {
            // PASSIVE backfills frames but keeps the file. Try shrinking it
            // now in case there is no subsequent write to reset the WAL.
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        }
        Ok(())
    }

    pub fn set_pricer(&mut self, pricer: Arc<dyn Pricer>) {
        self.pricer = Some(pricer);
    }

    /// Cache model resolution while using the catalog's ordinary per-request rates.
    pub fn set_price_table(&mut self, prices: tokencup_pricing::PriceTable) {
        self.set_pricer(Arc::new(tokencup_pricing::PriceBook::new(prices, &[])));
    }

    pub fn get_session(
        &self,
        harness: Harness,
        session_id: &str,
    ) -> StoreResult<Option<SessionMeta>> {
        let meta = self
            .conn
            .query_row(
                "SELECT harness, session_id, cwd, git_branch, title, started_ms,
                    last_active_ms, source_path, project_id
             FROM sessions WHERE harness = ? AND session_id = ?",
                params![harness.as_str(), session_id],
                sessions::read_meta,
            )
            .optional()?;
        Ok(meta)
    }

    pub fn kv_get<T: DeserializeOwned>(&self, key: &str) -> StoreResult<Option<T>> {
        read_kv(&self.conn, key)
    }

    /// The stored representation, for callers that cache a decoded value.
    pub fn kv_json(&self, key: &str) -> StoreResult<Option<String>> {
        read_kv_json(&self.conn, key)
    }

    pub fn kv_set<T: Serialize + ?Sized>(&mut self, key: &str, value: &T) -> StoreResult<()> {
        write_kv(&self.conn, key, value)
    }

    /// Flush committed WAL frames before handing off to an installer.
    pub fn checkpoint(&self) -> StoreResult<()> {
        let busy: i32 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(FULL)", [], |row| row.get(0))?;
        if busy != 0 {
            return Err(StoreError::WriterUnavailable);
        }
        Ok(())
    }

    pub fn vacuum(&mut self) -> StoreResult<()> {
        self.conn.execute_batch("VACUUM")?;
        Ok(())
    }
}

fn read_kv<T: DeserializeOwned>(conn: &Connection, key: &str) -> StoreResult<Option<T>> {
    let json = read_kv_json(conn, key)?;
    Ok(json.map(|s| serde_json::from_str(&s)).transpose()?)
}

fn read_kv_json(conn: &Connection, key: &str) -> StoreResult<Option<String>> {
    Ok(conn
        .prepare_cached("SELECT value FROM kv WHERE key = ?")?
        .query_row([key], |row| row.get(0))
        .optional()?)
}

fn write_kv<T: Serialize + ?Sized>(conn: &Connection, key: &str, value: &T) -> StoreResult<()> {
    let json = serde_json::to_string(value)?;
    conn.execute(
        "INSERT INTO kv (key, value) VALUES (?, ?)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![key, json],
    )?;
    Ok(())
}

pub use tokencup_paths::{data_paths, default_data_dir, default_db_path, DataPaths, DATA_DIR_ENV};

pub fn schema_version(conn: &Connection) -> StoreResult<u32> {
    let version = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(StoreError::NewerSchema(version));
    }
    Ok(version)
}

fn read_harness(row: &Row<'_>, column: usize) -> rusqlite::Result<Harness> {
    Ok(Harness::parse(row.get_ref(column)?.as_str()?))
}

fn decode_json<T: DeserializeOwned>(row: &Row<'_>, column: usize) -> rusqlite::Result<T> {
    let json = row.get_ref(column)?.as_str()?;
    serde_json::from_str(json).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn finite(value: f64, name: &'static str) -> StoreResult<f64> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(StoreError::NonFinite(name))
    }
}

fn write_cursor(conn: &Connection, cursor: FileCursor) -> StoreResult<()> {
    if cursor.key.starts_with("claude:") {
        claude_cursor::clear(conn, &cursor.key)?;
    }
    put_cursor(conn, cursor)
}

fn put_cursor(conn: &Connection, cursor: FileCursor) -> StoreResult<()> {
    conn.prepare_cached(
        "INSERT INTO cursors (key, byte_offset, mtime_ms, tail_fingerprint, parser_state)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (key) DO UPDATE SET byte_offset = excluded.byte_offset,
               mtime_ms = excluded.mtime_ms, tail_fingerprint = excluded.tail_fingerprint,
               parser_state = excluded.parser_state",
    )?
    .execute(params![
        cursor.key,
        cursor.byte_offset as i64,
        cursor.mtime_ms,
        cursor.tail_fingerprint as i64,
        cursor.parser_state,
    ])?;
    Ok(())
}

impl Store {
    fn compact_cursor(&self, key: &str) -> StoreResult<Option<FileCursor>> {
        let cursor = self
            .conn
            .prepare_cached(
                "SELECT key, byte_offset, mtime_ms, tail_fingerprint, parser_state
             FROM cursors WHERE key = ?",
            )
            .and_then(|mut stmt| {
                stmt.query_row([key], |row| {
                    // Opaque unsigned values preserve their bits in SQLite's signed integers.
                    Ok(FileCursor {
                        key: row.get(0)?,
                        byte_offset: row.get::<_, i64>(1)? as u64,
                        mtime_ms: row.get(2)?,
                        tail_fingerprint: row.get::<_, i64>(3)? as u64,
                        parser_state: row.get(4)?,
                    })
                })
            })
            .optional()
            .map_err(StoreError::from)?;
        Ok(cursor)
    }
}

impl UsageSink for Store {
    fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        if !key.starts_with("claude:") {
            return Ok(self.compact_cursor(key)?);
        }
        Ok(self.read_snapshot(|| {
            let mut cursor = self.compact_cursor(key)?;
            if let Some(cursor) = &mut cursor {
                claude_cursor::expand(&self.conn, cursor)?;
            }
            Ok(cursor)
        })?)
    }

    fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()> {
        if cursor.key.starts_with("claude:") {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(StoreError::from)?;
            write_cursor(&tx, cursor)?;
            return Ok(tx.commit().map_err(StoreError::from)?);
        }
        Ok(write_cursor(&self.conn, cursor)?)
    }

    fn record_capture(
        &mut self,
        harness: Harness,
        session_id: &str,
        source_id: &str,
        batch: tokencup_model::CaptureBatch,
    ) -> ModelResult<()> {
        Ok(self.write_capture(None, harness, session_id, source_id, batch, false)?)
    }

    fn commit_capture(
        &mut self,
        cursor: FileCursor,
        harness: Harness,
        session_id: &str,
        source_id: &str,
        batch: tokencup_model::CaptureBatch,
    ) -> ModelResult<()> {
        Ok(self.write_capture(Some(cursor), harness, session_id, source_id, batch, false)?)
    }

    fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()> {
        self.write_session(session)?;
        Ok(())
    }

    fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
        Ok(self.write_events(events)?)
    }

    fn record_session_lineage(
        &mut self,
        harness: Harness,
        session_id: &str,
        lineage: tokencup_model::SessionLineage,
    ) -> ModelResult<()> {
        self.write_session_lineage(harness, session_id, lineage)?;
        Ok(())
    }

    fn record_event_agents(
        &mut self,
        harness: Harness,
        session_id: &str,
        attributions: Vec<tokencup_model::EventAgentAttribution>,
    ) -> ModelResult<()> {
        self.write_event_agents(harness, session_id, &attributions)?;
        Ok(())
    }

    fn record_spawn_claims(
        &mut self,
        harness: Harness,
        parent_session_id: &str,
        claims: Vec<tokencup_model::SpawnClaim>,
    ) -> ModelResult<()> {
        self.write_spawn_claims(harness, parent_session_id, &claims)?;
        Ok(())
    }

    fn record_turns(
        &mut self,
        harness: Harness,
        session_id: &str,
        totals_ms: Option<(u64, u64)>,
    ) -> ModelResult<()> {
        write_turns_conn(&self.conn, harness, session_id, totals_ms)?;
        Ok(())
    }
}

pub(crate) fn write_turns_conn(
    conn: &Connection,
    harness: Harness,
    session_id: &str,
    totals_ms: Option<(u64, u64)>,
) -> StoreResult<()> {
    let (busy, awaiting) = totals_ms.unzip();
    conn.prepare_cached(
        "UPDATE sessions SET busy_ms = ?1, awaiting_user_ms = ?2
         WHERE harness = ?3 AND session_id = ?4
           AND (busy_ms IS NOT ?1 OR awaiting_user_ms IS NOT ?2)",
    )
    .and_then(|mut stmt| stmt.execute(params![busy, awaiting, harness.as_str(), session_id]))?;
    Ok(())
}

#[cfg(test)]
mod tests;
