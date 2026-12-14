//! Seams between crates. Collectors and quota clients only know these traits,
//! so `collector`, `quota` and `store` can be built in parallel and tested with
//! in-memory fakes ([`MemorySink`]).

use std::collections::HashMap;
use std::path::PathBuf;

use crate::{
    CaptureBatch, FileCursor, Harness, ModelResult, QuotaSnapshot, SessionMeta, UsageEvent,
};

/// Where collectors write. Implemented by `tokencup-store` (SQLite) and by
/// [`MemorySink`] for tests.
pub trait UsageSink {
    fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>>;
    fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()>;
    /// Insert-or-merge a session (later `last_active_ms`, non-null fields win).
    fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()>;
    /// Upsert events by `id`: a later event with an existing id **replaces**
    /// the stored one (streaming partials are superseded by the final entry;
    /// re-parsing a file yields identical rows). Returns the number of ids
    /// that did not exist before.
    fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize>;
    /// Replace facts from a log source that refreshes complete session snapshots.
    fn record_capture(
        &mut self,
        _harness: Harness,
        _session_id: &str,
        _source_id: &str,
        _batch: CaptureBatch,
    ) -> ModelResult<()> {
        Ok(())
    }

    /// Persist local analytics and advance the matching file cursor together.
    /// Capture identities are scoped to a harness, session and transcript.
    fn commit_capture(
        &mut self,
        cursor: FileCursor,
        harness: Harness,
        session_id: &str,
        source_id: &str,
        batch: CaptureBatch,
    ) -> ModelResult<()> {
        self.record_capture(harness, session_id, source_id, batch)?;
        self.set_cursor(cursor)
    }

    /// Replace the session's replayable busy and awaiting-user totals in milliseconds.
    /// None means the session has no usable turn markers. Implementations must
    /// accept the same totals again if writing the file cursor needs a retry.
    fn record_turns(
        &mut self,
        _harness: Harness,
        _session_id: &str,
        _totals_ms: Option<(u64, u64)>,
    ) -> ModelResult<()> {
        Ok(())
    }
}

/// Where quota clients write.
pub trait QuotaSink {
    fn record_quota(&mut self, snapshot: QuotaSnapshot) -> ModelResult<()>;
}

/// Prices tokens. Implemented by `tokencup-pricing`; the store calls it when
/// inserting events whose `cost_usd` is `None`, so `store` and `pricing`
/// stay independent.
pub trait Pricer: Send + Sync {
    /// Identification of the rates used to price a request. The store falls back
    /// to the observed cost for implementations that don't expose provenance.
    fn price_source(
        &self,
        _harness: Harness,
        _model: &str,
    ) -> Option<(crate::PriceSource, Option<String>)> {
        None
    }

    /// USD cost, or `None` when the model has no known price.
    fn cost_usd(&self, harness: Harness, model: &str, tokens: &crate::TokenCounts) -> Option<f64>;
    /// What the cache reads would have cost at full input price minus what
    /// they did cost (for "cache savings").
    fn cache_savings_usd(
        &self,
        harness: Harness,
        model: &str,
        tokens: &crate::TokenCounts,
    ) -> Option<f64>;
}

/// Result of one sync pass of one source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub files_scanned: usize,
    pub files_changed: usize,
    pub events_inserted: usize,
    pub sessions_upserted: usize,
    pub errors: Vec<String>,
}

/// A log-based usage source for one harness (implemented in `tokencup-collector`).
pub trait UsageSource: Send + Sync {
    fn harness(&self) -> Harness;
    /// Root directories to watch for changes (fed to the file watcher).
    fn watch_roots(&self) -> Vec<PathBuf>;
    /// Incrementally ingest everything new since the stored cursors.
    /// Must be idempotent: running twice inserts nothing the second time.
    fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats;
}

/// A quota provider (implemented in `tokencup-quota`). Blocking API on purpose:
/// the app runs it on a background thread; implementations may use a
/// blocking HTTP client or an internal runtime.
pub trait QuotaProvider: Send + Sync {
    fn harness(&self) -> Harness;
    /// Cheap check: are local credentials / logs present for this provider?
    fn is_available(&self) -> bool;
    /// True when `fetch` makes network calls (UI shows a per-provider opt-in).
    fn uses_network(&self) -> bool;
    fn fetch(&self) -> ModelResult<Vec<QuotaSnapshot>>;
}

/// In-memory sink for unit tests in any crate.
#[derive(Debug, Default)]
pub struct MemorySink {
    pub cursors: HashMap<String, FileCursor>,
    pub sessions: HashMap<(Harness, String), SessionMeta>,
    pub events: HashMap<String, UsageEvent>,
    pub quotas: Vec<QuotaSnapshot>,
}

impl UsageSink for MemorySink {
    fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        Ok(self.cursors.get(key).cloned())
    }

    fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()> {
        self.cursors.insert(cursor.key.clone(), cursor);
        Ok(())
    }

    fn upsert_session(&mut self, s: SessionMeta) -> ModelResult<()> {
        let key = (s.harness, s.session_id.clone());
        match self.sessions.get_mut(&key) {
            Some(cur) => {
                cur.started_ms = cur.started_ms.min(s.started_ms);
                cur.last_active_ms = cur.last_active_ms.max(s.last_active_ms);
                if s.cwd.is_some() {
                    cur.cwd = s.cwd;
                    cur.project_id = s.project_id;
                }
                if s.git_branch.is_some() {
                    cur.git_branch = s.git_branch;
                }
                if s.title.is_some() {
                    cur.title = s.title;
                }
                if s.source_path.is_some() {
                    cur.source_path = s.source_path;
                }
            }
            None => {
                self.sessions.insert(key, s);
            }
        }
        Ok(())
    }

    fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
        let mut n = 0;
        for e in events {
            if self.events.insert(e.id.clone(), e).is_none() {
                n += 1;
            }
        }
        Ok(n)
    }
}

impl QuotaSink for MemorySink {
    fn record_quota(&mut self, snapshot: QuotaSnapshot) -> ModelResult<()> {
        self.quotas.push(snapshot);
        Ok(())
    }
}
