use std::time::{Duration, Instant};

use chrono::{Datelike, Timelike};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use tokencup_collector::claude::{ClaudeSource, IndexedCheckpoint, IndexedSink};
use tokencup_model::{
    FileCursor, Harness, ModelError, ModelResult, SessionMeta, SyncStats, UsageEvent, UsageSink,
    UsageSource,
};

use crate::events::{current_offset, local_time, read_previous, PREVIOUS_COLUMNS};
use crate::rollups::{Bucket, Contribution, RollupWriter};
use crate::{read_kv, write_kv, ProjectIdentitySink, Store, StoreError, StoreResult};

mod replay_budget;
mod scoped;
pub(crate) use replay_budget::thread_cpu_time;
use replay_budget::ReplayBudget;
pub(crate) use replay_budget::ReplayBudget as SharedReplayBudget;
pub use scoped::{prepare_replays, run_replay, ReplayJob, ReplayReport};

fn key(name: &str, harness: Harness) -> String {
    format!("sync.{name}.{}", harness.as_str())
}

fn cursor_bounds(harness: Harness) -> (String, String) {
    let name = harness.as_str();
    (format!("{name}:"), format!("{name};"))
}

const REPLAY_PREFIX: &str = "sync.replay.";
const EVENT_CHUNK_ROWS: usize = 256;
const CURSOR_CHUNK_ROWS: usize = 8;
const CHUNK_TIME: Duration = Duration::from_millis(80);

#[derive(Default, Deserialize, Serialize)]
struct ParserProgress {
    version: u32,
    replay_pending: bool,
    #[serde(default)]
    replay_parsed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stalled_since_ms: Option<i64>,
}

/// How long a replay may end every complete pass with only deferred or failed inputs and no
/// progress before it stops waiting for them. Longer than any designed wait (the hourly
/// snapshot copy budget), so it only ends replays that would otherwise never finish.
const REPLAY_STALL_LIMIT_MS: i64 = 2 * 60 * 60 * 1000;

/// Track a replay pass that could not finish. Returns `Some(give_up)` when the stored state
/// changed. Progress resets the clock; only complete passes without progress advance it.
pub(crate) fn replay_stall(
    stalled_since_ms: &mut Option<i64>,
    progressed: bool,
    complete: bool,
    now_ms: i64,
) -> Option<bool> {
    match *stalled_since_ms {
        Some(_) if progressed => {
            *stalled_since_ms = None;
            Some(false)
        }
        None if complete && !progressed => {
            *stalled_since_ms = Some(now_ms);
            Some(false)
        }
        Some(since) if complete && now_ms.saturating_sub(since) >= REPLAY_STALL_LIMIT_MS => {
            *stalled_since_ms = None;
            Some(true)
        }
        _ => None,
    }
}

pub(crate) fn epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as i64)
}

/// Access to committed cursors and to short, serialized sync writes. The sync
/// caller serializes collection passes, while other writers can run between writes.
pub trait SyncStorage {
    fn reader(&self) -> &Store;
    fn throttles_parser_replay(&self) -> bool {
        false
    }
    fn parser_replay_core_divisor(&self) -> u32 {
        64
    }
    fn tracks_usage_projects(&self) -> bool {
        false
    }
    fn usage_projects_seen(&mut self, _ids: std::collections::BTreeSet<String>) {}
    fn refresh_projects(&mut self) -> StoreResult<()> {
        self.write(|store| ProjectIdentitySink::new(store).map(|_| ()))
    }
    fn write<T, E: From<StoreError>>(
        &mut self,
        operation: impl FnOnce(&mut Store) -> Result<T, E>,
    ) -> Result<T, E>;
}

impl SyncStorage for Store {
    fn reader(&self) -> &Store {
        self
    }

    fn write<T, E: From<StoreError>>(
        &mut self,
        operation: impl FnOnce(&mut Store) -> Result<T, E>,
    ) -> Result<T, E> {
        operation(self)
    }
}

/// Catch up normally, then replay timing data if the parser version changed.
/// A failed write leaves its file cursor at the previous checkpoint.
pub fn sync_usage_source(
    storage: &mut impl SyncStorage,
    source: &dyn UsageSource,
    version: u32,
) -> StoreResult<SyncStats> {
    let legacy_key = key("parser_version", source.harness());
    if version > 0
        && storage
            .reader()
            .kv_get::<ParserProgress>(&legacy_key)?
            .is_none()
        && !scoped::has_history(storage.reader(), source.harness())?
    {
        storage.write(|store| {
            store.kv_set(
                &legacy_key,
                &ParserProgress {
                    version,
                    ..ParserProgress::default()
                },
            )
        })?;
    }
    let mut stats = sync_live_source(storage, source)?;
    let replay = run_legacy_replay(storage, source, version)?;
    stats.events_inserted += replay.events_inserted;
    stats.files_scanned += replay.files_scanned;
    stats.files_changed += replay.files_changed;
    stats.sessions_upserted += replay.sessions_upserted;
    stats.errors.extend(replay.errors);
    Ok(stats)
}

pub fn sync_live_source(
    storage: &mut impl SyncStorage,
    source: &dyn UsageSource,
) -> StoreResult<SyncStats> {
    storage.refresh_projects()?;
    let mut sink = SourceSink::new(storage, None, None);
    let mut stats = source.sync(&mut sink);
    if let Err(err) = sink.flush() {
        stats.errors.push(err.to_string());
    }
    stats.events_inserted = sink.events_inserted;
    Ok(stats)
}

fn run_legacy_replay(
    storage: &mut impl SyncStorage,
    source: &dyn UsageSource,
    version: u32,
) -> StoreResult<SyncStats> {
    let harness = source.harness();
    let mut progress: ParserProgress = storage
        .reader()
        .kv_get(&key("parser_version", harness))?
        .unwrap_or_default();
    let mut stats = SyncStats::default();
    if progress.version > version || (progress.version == version && !progress.replay_pending) {
        return Ok(stats);
    }
    let Some(mut budget) = ReplayBudget::start(
        storage.throttles_parser_replay(),
        storage.parser_replay_core_divisor(),
    ) else {
        return Ok(stats);
    };
    while progress.version < version && !tokencup_collector::common::interrupt_requested() {
        if let Some(prepared) =
            storage.write(|store| store.prepare_source_parser_chunk(harness, version))?
        {
            progress = prepared;
        }
        budget.checkpoint();
    }
    if progress.replay_pending
        && !progress.replay_parsed
        && !tokencup_collector::common::interrupt_requested()
    {
        let mut sink = SourceSink::new(
            storage,
            Some(Replay::new(source)),
            Some(std::cell::RefCell::new(budget)),
        );
        stats = tokencup_collector::common::with_parser_replay(version, || source.sync(&mut sink));
        stats.events_inserted = sink.events_inserted;
        budget = sink
            .replay_budget
            .take()
            .ok_or(StoreError::WriterUnavailable)?
            .into_inner();
        let complete = !tokencup_collector::common::interrupt_requested();
        budget.pace();
        if stats.errors.is_empty()
            && !tokencup_collector::common::has_deferred_reads()
            && !tokencup_collector::common::interrupt_requested()
        {
            progress.replay_parsed = true;
            progress.stalled_since_ms = None;
            storage.write(|store| store.kv_set(&key("parser_version", harness), &progress))?;
        } else if let Some(give_up) = replay_stall(
            &mut progress.stalled_since_ms,
            stats.files_changed != 0 || stats.events_inserted != 0,
            complete,
            epoch_ms(),
        ) {
            if give_up {
                log::warn!(
                    "Parser replay {} stopped waiting for inputs that stayed unavailable ({} errors)",
                    harness.display_name(),
                    stats.errors.len()
                );
                progress.replay_parsed = true;
            }
            storage.write(|store| store.kv_set(&key("parser_version", harness), &progress))?;
        }
    }
    if progress.replay_parsed {
        finish_replay(storage, harness, version, &mut budget)?;
    }
    Ok(stats)
}

/// Ingest Claude transcripts without expanding the persisted response index.
pub fn sync_indexed_claude(
    storage: &mut impl SyncStorage,
    source: &ClaudeSource,
) -> StoreResult<SyncStats> {
    storage.refresh_projects()?;
    let mut sink = SourceSink::new(storage, None, None);
    let mut stats = source.sync_indexed(&mut sink);
    if let Err(err) = sink.flush() {
        stats.errors.push(err.to_string());
    }
    stats.events_inserted = sink.events_inserted;
    Ok(stats)
}

fn finish_replay(
    storage: &mut impl SyncStorage,
    harness: Harness,
    version: u32,
    budget: &mut ReplayBudget,
) -> StoreResult<()> {
    while !tokencup_collector::common::interrupt_requested() {
        let finished = storage.write(|store| {
            let finished = store.finish_source_replay_chunk(harness, version)?;
            if finished {
                let _ = store.release_cached_pages();
            }
            Ok::<_, StoreError>(finished)
        })?;
        if finished {
            budget.pace();
            tokencup_collector::common::clear_parser_replay_checkpoints();
            break;
        }
        budget.checkpoint();
    }
    Ok(())
}

impl Store {
    pub fn needs_timing_replay(&self, harness: Harness, version: u32) -> StoreResult<bool> {
        let progress: ParserProgress = self
            .kv_get(&key("parser_version", harness))?
            .unwrap_or_default();
        Ok(progress.version < version || progress.replay_pending)
    }

    pub fn last_source_sync_ms(&self, harness: Harness) -> StoreResult<Option<i64>> {
        if let Some(time) = self.kv_get(&key("last_success", harness))? {
            return Ok(Some(time));
        }
        imported_at(&self.conn, harness)
    }

    pub fn record_source_sync(&mut self, harness: Harness, time_ms: i64) -> StoreResult<()> {
        self.kv_set(&key("last_success", harness), &time_ms)
    }

    /// Catch up normally, then replay from freshly reset cursors when upgrading
    /// the timing parser. Both cursor sets can resume after interruption.
    pub fn sync_usage_source(
        &mut self,
        source: &dyn UsageSource,
        version: u32,
    ) -> StoreResult<SyncStats> {
        sync_usage_source(self, source, version)
    }

    fn prepare_source_parser_chunk(
        &mut self,
        harness: Harness,
        version: u32,
    ) -> StoreResult<Option<ParserProgress>> {
        let version_key = key("parser_version", harness);
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut current: ParserProgress = read_kv(&tx, &version_key)?.unwrap_or_default();
        if current.version < version {
            if !clear_replay_cursors_chunk(&tx, harness)? {
                tx.commit()?;
                return Ok(None);
            }
            let (start, end) = cursor_bounds(harness);
            current = ParserProgress {
                version,
                replay_pending: tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM cursors WHERE key >= ?1 AND key < ?2)
                         OR EXISTS(SELECT 1 FROM events WHERE harness = ?3)",
                    params![start, end, harness.as_str()],
                    |row| row.get(0),
                )?,
                ..ParserProgress::default()
            };
            write_kv(&tx, &version_key, &current)?;
        }
        tx.commit()?;
        Ok(Some(current))
    }

    fn finish_source_replay_chunk(&mut self, harness: Harness, version: u32) -> StoreResult<bool> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version_key = key("parser_version", harness);
        let current: ParserProgress = read_kv(&tx, &version_key)?.unwrap_or_default();
        if current.version != version || !current.replay_parsed {
            return Ok(true);
        }
        let cursors = replay_cursor_keys(&tx, harness)?;
        // Promote parser state only where both passes consumed the same bytes.
        // The ingest cursors remain the authority on which events were imported.
        if cursors.is_empty() {
            write_kv(
                &tx,
                &version_key,
                &ParserProgress {
                    version,
                    ..ParserProgress::default()
                },
            )?;
            tx.commit()?;
            return Ok(true);
        }
        {
            let deadline = Instant::now() + CHUNK_TIME;
            let mut promote = tx.prepare_cached(
                "UPDATE cursors AS live SET parser_state = replay.parser_state
                 FROM cursors AS replay WHERE live.key = ?1 AND replay.key = ?2
                   AND replay.byte_offset = live.byte_offset AND replay.mtime_ms = live.mtime_ms
                   AND replay.tail_fingerprint = live.tail_fingerprint",
            )?;
            let mut delete = tx.prepare_cached("DELETE FROM cursors WHERE key = ?")?;
            for cursor in cursors {
                let live = &cursor[REPLAY_PREFIX.len()..];
                if promote.execute(params![live, &cursor])? > 0 && harness == Harness::Claude {
                    crate::claude_cursor::clear(&tx, live)?;
                }
                delete.execute([cursor])?;
                if Instant::now() >= deadline {
                    break;
                }
            }
        }
        tx.commit()?;
        Ok(false)
    }
}

fn replay_cursor_keys(conn: &Connection, harness: Harness) -> StoreResult<Vec<String>> {
    let (start, end) = cursor_bounds(harness);
    let mut select = conn.prepare_cached(
        "SELECT key FROM cursors WHERE key >= ?1 || ?2 AND key < ?1 || ?3
         ORDER BY key LIMIT ?4",
    )?;
    let rows = select.query_map(
        params![REPLAY_PREFIX, start, end, CURSOR_CHUNK_ROWS],
        |row| row.get(0),
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn clear_replay_cursors_chunk(conn: &Connection, harness: Harness) -> StoreResult<bool> {
    let cursors = replay_cursor_keys(conn, harness)?;
    if cursors.is_empty() {
        return Ok(true);
    }
    let deadline = Instant::now() + CHUNK_TIME;
    let mut delete = conn.prepare_cached("DELETE FROM cursors WHERE key = ?")?;
    for cursor in cursors {
        delete.execute([cursor])?;
        if Instant::now() >= deadline {
            break;
        }
    }
    Ok(false)
}

struct Replay {
    harness: Harness,
    title_cursors: Option<[String; 2]>,
}

impl Replay {
    fn new(source: &dyn UsageSource) -> Self {
        let harness = source.harness();
        let title_cursors = if harness == Harness::Codex {
            // Codex watches the sessions and archived_sessions directories under its home.
            source
                .watch_roots()
                .first()
                .and_then(|root| root.parent())
                .map(tokencup_collector::codex::title_cursor_keys)
        } else {
            None
        };
        Self {
            harness,
            title_cursors,
        }
    }

    fn is_title_cursor(&self, key: &str) -> bool {
        self.title_cursors
            .as_ref()
            .is_some_and(|keys| keys.iter().any(|title_key| title_key == key))
    }
}

struct SourceSink<'a, S> {
    storage: &'a mut S,
    replay: Option<Replay>,
    replay_budget: Option<std::cell::RefCell<ReplayBudget>>,
    events_inserted: usize,
    pending: Vec<crate::events::PendingSyncOp>,
    pending_events: usize,
    pending_cursors: std::collections::HashMap<String, FileCursor>,
}

impl<'a, S> SourceSink<'a, S> {
    fn new(
        storage: &'a mut S,
        replay: Option<Replay>,
        replay_budget: Option<std::cell::RefCell<ReplayBudget>>,
    ) -> Self {
        Self {
            storage,
            replay,
            replay_budget,
            events_inserted: 0,
            pending: Vec::new(),
            pending_events: 0,
            pending_cursors: std::collections::HashMap::new(),
        }
    }

    fn pace_replay(&mut self) {
        if let Some(budget) = &mut self.replay_budget {
            budget.get_mut().pace();
        }
    }

    fn replay_checkpoint(&mut self) {
        if let Some(budget) = &mut self.replay_budget {
            budget.get_mut().checkpoint();
        }
    }
}

impl<S: SyncStorage> SourceSink<'_, S> {
    const MAX_PENDING_OPS: usize = 128;

    fn flush(&mut self) -> ModelResult<usize> {
        if self.pending.is_empty() {
            return Ok(0);
        }
        let ops = std::mem::take(&mut self.pending);
        self.pending_events = 0;
        self.pending_cursors.clear();
        let offset = current_offset();
        let mut projects = self
            .storage
            .tracks_usage_projects()
            .then(std::collections::BTreeSet::new);
        let count = self
            .storage
            .write(|store| store.apply_sync_batch(ops, offset, projects.as_mut()))?;
        if let Some(projects) = projects {
            self.storage.usage_projects_seen(projects);
        }
        self.events_inserted += count;
        Ok(count)
    }

    fn maybe_flush(&mut self) -> ModelResult<()> {
        if self.pending_events >= EVENT_CHUNK_ROWS || self.pending.len() >= Self::MAX_PENDING_OPS {
            self.flush()?;
        }
        Ok(())
    }
}

impl<S: SyncStorage> UsageSink for SourceSink<'_, S> {
    fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        if let Some(budget) = &self.replay_budget {
            budget.borrow_mut().checkpoint();
            if tokencup_collector::common::interrupt_requested() {
                return Err(ModelError::Io("parser replay paused".into()));
            }
        }
        if self.replay.is_none() {
            if let Some(cursor) = self.pending_cursors.get(key) {
                return Ok(Some(cursor.clone()));
            }
        }
        let reader = self.storage.reader();
        // The normal pass already collected the title metadata. Only rollouts replay from zero.
        let Some(replay) = self
            .replay
            .as_ref()
            .filter(|replay| !replay.is_title_cursor(key))
        else {
            return reader.get_cursor(key);
        };
        Ok(reader
            .get_cursor(&format!("{REPLAY_PREFIX}{key}"))?
            .filter(|cursor| {
                // A timing-only Claude replay cursor predates title parsing. Rebuild it in
                // the forward replay pass without another legacy names scan.
                replay.harness != Harness::Claude
                    || !tokencup_collector::claude::cursor_needs_names_backfill(cursor)
            })
            .map(|mut cursor| {
                cursor.key = key.to_owned();
                cursor
            }))
    }

    fn set_cursor(&mut self, mut cursor: FileCursor) -> ModelResult<()> {
        if let Some(replay) = &self.replay {
            if replay.is_title_cursor(&cursor.key) {
                // Leave any new title metadata for the next normal pass to commit.
                return Ok(());
            }
            cursor.key.insert_str(0, REPLAY_PREFIX);
            self.storage.write(|store| store.set_cursor(cursor))?;
            self.replay_checkpoint();
            return Ok(());
        }
        self.pending_cursors
            .insert(cursor.key.clone(), cursor.clone());
        self.pending
            .push(crate::events::PendingSyncOp::SetCursor(cursor));
        self.maybe_flush()
    }

    fn record_capture(
        &mut self,
        harness: Harness,
        session_id: &str,
        source_id: &str,
        batch: tokencup_model::CaptureBatch,
    ) -> ModelResult<()> {
        if self.replay.is_some() {
            self.storage.write(|store| {
                store.write_capture(None, harness, session_id, source_id, batch, true)
            })?;
            self.pace_replay();
            return Ok(());
        }
        self.pending.push(crate::events::PendingSyncOp::Capture {
            cursor: None,
            harness,
            session_id: session_id.to_owned(),
            source_id: source_id.to_owned(),
            batch,
        });
        self.maybe_flush()
    }

    fn commit_capture(
        &mut self,
        mut cursor: FileCursor,
        harness: Harness,
        session_id: &str,
        source_id: &str,
        batch: tokencup_model::CaptureBatch,
    ) -> ModelResult<()> {
        if self.replay.is_some() {
            cursor.key.insert_str(0, REPLAY_PREFIX);
            self.storage.write(|store| {
                store.write_capture(Some(cursor), harness, session_id, source_id, batch, true)
            })?;
            self.replay_checkpoint();
            return Ok(());
        }
        self.pending_cursors
            .insert(cursor.key.clone(), cursor.clone());
        self.pending.push(crate::events::PendingSyncOp::Capture {
            cursor: Some(cursor),
            harness,
            session_id: session_id.to_owned(),
            source_id: source_id.to_owned(),
            batch,
        });
        self.maybe_flush()
    }

    fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()> {
        if self.replay.is_none() {
            self.pending
                .push(crate::events::PendingSyncOp::UpsertSession(session));
            return self.maybe_flush();
        }
        if let Some(title) = session.title {
            self.storage.write(|store| -> StoreResult<()> {
                store
                    .conn
                    .prepare_cached(
                        "UPDATE sessions SET title = ?1
                         WHERE harness = ?2 AND session_id = ?3 AND title IS NOT ?1",
                    )?
                    .execute(params![title, session.harness.as_str(), session.session_id])?;
                Ok(())
            })?;
        }
        Ok(())
    }

    fn record_session_lineage(
        &mut self,
        harness: Harness,
        session_id: &str,
        lineage: tokencup_model::SessionLineage,
    ) -> ModelResult<()> {
        if self.replay.is_none() {
            self.pending.push(crate::events::PendingSyncOp::Lineage {
                harness,
                session_id: session_id.to_owned(),
                lineage,
            });
            return self.maybe_flush();
        }
        self.storage
            .write(|store| store.record_session_lineage(harness, session_id, lineage))
    }

    fn record_event_agents(
        &mut self,
        harness: Harness,
        session_id: &str,
        attributions: Vec<tokencup_model::EventAgentAttribution>,
    ) -> ModelResult<()> {
        if self.replay.is_none() {
            self.pending
                .push(crate::events::PendingSyncOp::EventAgents {
                    harness,
                    session_id: session_id.to_owned(),
                    entries: attributions,
                });
            return self.maybe_flush();
        }
        self.storage
            .write(|store| store.record_event_agents(harness, session_id, attributions))
    }

    fn record_spawn_claims(
        &mut self,
        harness: Harness,
        parent_session_id: &str,
        claims: Vec<tokencup_model::SpawnClaim>,
    ) -> ModelResult<()> {
        if self.replay.is_none() {
            self.pending
                .push(crate::events::PendingSyncOp::SpawnClaims {
                    harness,
                    parent_session_id: parent_session_id.to_owned(),
                    claims,
                });
            return self.maybe_flush();
        }
        self.storage
            .write(|store| store.record_spawn_claims(harness, parent_session_id, claims))
    }

    fn record_turns(
        &mut self,
        harness: Harness,
        session_id: &str,
        totals_ms: Option<(u64, u64)>,
    ) -> ModelResult<()> {
        if self.replay.is_none() {
            self.pending.push(crate::events::PendingSyncOp::Turns {
                harness,
                session_id: session_id.to_owned(),
                totals_ms,
            });
            return self.maybe_flush();
        }
        Ok(())
    }

    fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
        if self.replay.is_none() && events.len() < EVENT_CHUNK_ROWS {
            if events.is_empty() {
                return Ok(0);
            }
            self.pending_events += events.len();
            self.pending
                .push(crate::events::PendingSyncOp::Events(events));
            if self.pending_events >= EVENT_CHUNK_ROWS {
                return self.flush();
            }
            return Ok(0);
        }
        if self.replay.is_none() {
            self.flush()?;
        }
        let mut events = events.into_iter();
        let mut inserted = 0;
        let offset = current_offset();
        while events.len() > 0 {
            let mut projects = self
                .storage
                .tracks_usage_projects()
                .then(std::collections::BTreeSet::new);
            let count = self.storage.write(|store| {
                let deadline = Instant::now() + CHUNK_TIME;
                if self.replay.is_some() {
                    store.update_event_timing_chunk(&mut events, offset, deadline)
                } else {
                    store.write_event_chunk(
                        &mut events,
                        offset,
                        EVENT_CHUNK_ROWS,
                        Some(deadline),
                        projects.as_mut(),
                        true,
                    )
                }
            })?;
            if let Some(projects) = projects {
                self.storage.usage_projects_seen(projects);
            }
            self.events_inserted += count;
            inserted += count;
            self.pace_replay();
        }
        Ok(inserted)
    }
}

impl<S: SyncStorage> IndexedSink for SourceSink<'_, S> {
    fn compact_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        Ok(self.storage.reader().compact_cursor(key)?)
    }

    fn response(
        &self,
        key: &str,
        id: &str,
    ) -> ModelResult<Option<Box<serde_json::value::RawValue>>> {
        Ok(self.storage.reader().claude_response(key, id)?)
    }

    fn commit_indexed(&mut self, update: IndexedCheckpoint) -> ModelResult<()> {
        self.flush()?;
        self.storage
            .write(|store| store.commit_claude_checkpoint(update))?;
        Ok(())
    }
}

impl Store {
    fn update_event_timing_chunk(
        &mut self,
        events: &mut std::vec::IntoIter<UsageEvent>,
        offset: chrono::FixedOffset,
        deadline: Instant,
    ) -> StoreResult<usize> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut inserted = 0;
        {
            let mut previous = tx.prepare_cached(&format!(
                "SELECT {PREVIOUS_COLUMNS} FROM events WHERE id = ?1
                   AND ((?3 AND ts_ms IS NOT ?2) OR (?4 AND NOT is_error))"
            ))?;
            let mut move_completion = tx.prepare_cached(
                "UPDATE events SET ts_ms = ?1, local_date = ?2, local_hour = ?3, weekday = ?4,
                    is_error = is_error OR ?5
                 WHERE id = ?6",
            )?;
            let mut rollups = RollupWriter::new(&tx)?;
            let mut stmt = tx.prepare_cached(
                "UPDATE events SET latency_ms = ?1, ttft_ms = ?2, timing_estimated = ?3
                 WHERE id = ?4 AND (latency_ms IS NOT ?1 OR ttft_ms IS NOT ?2
                   OR timing_estimated IS NOT ?3)",
            )?;
            let mut capture = tx.prepare_cached(
                "UPDATE events SET capture_observed = 1,
                    error_kind = CASE WHEN is_error THEN COALESCE(?1, error_kind) END, effort = COALESCE(?2, effort)
                 WHERE id = ?3 AND (capture_observed IS NOT 1
                   OR (is_error AND ?1 IS NOT NULL AND error_kind IS NOT ?1)
                   OR (?2 IS NOT NULL AND effort IS NOT ?2))",
            )?;
            let mut samples = crate::capture::SessionModels::default();
            for event in events.take(EVENT_CHUNK_ROWS) {
                let move_time = matches!(
                    event.harness,
                    Harness::Codex | Harness::Kimi | Harness::Copilot
                );
                let repair_error = event.is_error && event.capture.error_kind.is_some();
                if repair_error
                    && event.tokens == Default::default()
                    && insert_retained_error(&tx, &mut rollups, &event, offset)?
                {
                    inserted += 1;
                }
                if move_time || repair_error {
                    if let Some((mut contribution, old_ts, old_hour, old_weekday)) = previous
                        .query_row(
                            params![event.id, event.ts_ms, move_time, repair_error],
                            read_previous,
                        )
                        .optional()?
                    {
                        let (ts, date, hour, weekday) = if move_time && old_ts != event.ts_ms {
                            let time = local_time(event.ts_ms, offset)?;
                            (
                                event.ts_ms,
                                time.date().to_string(),
                                time.hour(),
                                time.weekday().num_days_from_monday(),
                            )
                        } else {
                            (
                                old_ts,
                                contribution.bucket.local_date.clone(),
                                old_hour,
                                old_weekday,
                            )
                        };
                        move_completion.execute(params![
                            ts,
                            date,
                            hour,
                            weekday,
                            repair_error,
                            event.id
                        ])?;
                        let is_error = contribution.is_error || repair_error;
                        if date != contribution.bucket.local_date
                            || is_error != contribution.is_error
                        {
                            rollups.remove(&contribution)?;
                            contribution.bucket.local_date = date;
                            contribution.is_error = is_error;
                            rollups.add(&contribution)?;
                        }
                    }
                }
                stmt.execute(params![
                    event.latency_ms,
                    event.ttft_ms,
                    event.timing_estimated,
                    event.id
                ])?;
                if event.capture.observed {
                    capture.execute(params![
                        event.capture.error_kind.map(crate::capture::error_code),
                        event.capture.effort,
                        event.id
                    ])?;
                    samples.observe(&event);
                }
                if Instant::now() >= deadline {
                    break;
                }
            }
            samples.write(&tx)?;
        }
        crate::heavy_reads::refresh(&tx)?;
        tx.commit()?;
        Ok(inserted)
    }
}

/// Legacy collectors could omit failed requests whose logs contained no usage.
/// Restrict replay inserts to sessions and timestamps still represented in detail.
fn insert_retained_error(
    conn: &Connection,
    rollups: &mut RollupWriter<'_>,
    event: &UsageEvent,
    offset: chrono::FixedOffset,
) -> StoreResult<bool> {
    let time = local_time(event.ts_ms, offset)?;
    let date = time.date().to_string();
    let cwd: Option<Option<String>> = conn.prepare_cached(
        "INSERT INTO events (id, harness, session_id, cwd, project_id, git_branch, model, ts_ms,
            input, output, cache_read, cache_write, cache_write_1h, reasoning, timing_estimated,
            tool_calls, tool_names, is_error, is_subagent, local_date, local_hour, weekday,
            cache_savings_usd, priced, imported, capture_observed, error_kind, effort, price_source)
         SELECT ?1, ?2, ?3, COALESCE(?4, s.cwd), COALESCE(p.project_id, s.project_id), ?5, ?6, ?7,
            0, 0, 0, 0, 0, 0, 0, ?8, ?9, 1, ?10, ?11, ?12, ?13, 0.0, 0, 0, 1, ?14, ?15, 0
         FROM sessions s LEFT JOIN cwd_map p ON p.cwd = ?4
         WHERE s.harness = ?2 AND s.session_id = ?3
           AND NOT EXISTS (SELECT 1 FROM events WHERE id = ?1)
           AND EXISTS (SELECT 1 FROM events WHERE harness = ?2 AND session_id = ?3 AND imported = 0)
           AND ?7 >= (SELECT MIN(ts_ms) FROM events WHERE harness = ?2 AND imported = 0)
         ON CONFLICT DO NOTHING RETURNING cwd",
    )?.query_row(params![
        event.id, event.harness.as_str(), event.session_id, event.cwd, event.git_branch,
        event.model, event.ts_ms, event.tool_calls, serde_json::to_string(&event.tool_names)?,
        event.is_subagent, date, time.hour(), time.weekday().num_days_from_monday(),
        event.capture.error_kind.map(crate::capture::error_code), event.capture.effort,
    ], |row| row.get(0)).optional()?;
    if let Some(cwd) = cwd {
        rollups.add(&Contribution {
            bucket: Bucket {
                local_date: date,
                harness: event.harness,
                cwd: cwd.unwrap_or_else(|| crate::UNKNOWN_PROJECT.to_owned()),
                model: event.model.clone(),
            },
            session_id: event.session_id.clone(),
            tokens: event.tokens,
            is_error: true,
            cost: 0.0,
            savings: 0.0,
            price_source: Some(tokencup_model::PriceSource::None),
        })?;
        return Ok(true);
    }
    Ok(false)
}

fn imported_at(conn: &Connection, harness: Harness) -> StoreResult<Option<i64>> {
    let (start, end) = cursor_bounds(harness);
    let time: Option<i64> = conn.query_row(
        "SELECT MAX(time) FROM (
           SELECT MAX(mtime_ms) AS time FROM cursors WHERE key >= ?1 AND key < ?2
           UNION ALL SELECT MAX(ts_ms) FROM events WHERE harness = ?3
         )",
        params![start, end, harness.as_str()],
        |row| row.get(0),
    )?;
    // Legacy cursors can use zero for snapshot sources without a file timestamp.
    Ok(time.map(|time| time.max(1)))
}

#[cfg(test)]
mod tests {
    use tokencup_collector::{claude::ClaudeSource, codex::CodexSource};

    use super::*;

    #[test]
    fn a_replay_that_only_waits_stops_waiting_after_the_limit() {
        let mut since = None;
        let start = 1_000_000;
        // Paused or interrupted passes don't start the clock; progress resets it.
        assert_eq!(replay_stall(&mut since, false, false, start), None);
        assert_eq!(replay_stall(&mut since, false, true, start), Some(false));
        assert_eq!(since, Some(start));
        assert_eq!(replay_stall(&mut since, false, true, start + 1_000), None);
        assert_eq!(
            replay_stall(&mut since, true, false, start + 2_000),
            Some(false)
        );
        assert_eq!(since, None);
        assert_eq!(replay_stall(&mut since, false, true, start), Some(false));
        let limit = start + REPLAY_STALL_LIMIT_MS;
        assert_eq!(replay_stall(&mut since, false, false, limit), None);
        assert_eq!(replay_stall(&mut since, false, true, limit - 1), None);
        assert_eq!(replay_stall(&mut since, false, true, limit), Some(true));
        assert_eq!(since, None);
    }

    #[test]
    fn b60_replay_preserves_a_title_after_the_prompt_is_removed() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("projects").join("fixture");
        std::fs::create_dir_all(&project)?;
        let transcript = project.join("fixture.jsonl");
        let mut fixture =
            include_str!("../../../fixtures/claude/capture.jsonl").split_inclusive('\n');
        let prompt = fixture.next().expect("fixture prompt");
        let reply = fixture.next().expect("fixture reply");
        std::fs::write(&transcript, format!("{prompt}{reply}"))?;

        let source = ClaudeSource::new(dir.path());
        let version = tokencup_collector::legacy_parser_version(source.harness());
        let mut store = Store::open_in_memory()?;
        let original = store.sync_usage_source(&source, version - 1)?;
        assert!(original.errors.is_empty());
        assert!(original.events_inserted > 0);
        let title = |store: &Store| -> StoreResult<Option<String>> {
            Ok(store
                .get_session(source.harness(), "private-claude")?
                .and_then(|session| session.title))
        };
        let expected = "capture-private-prompt ?";
        assert_eq!(title(&store)?.as_deref(), Some(expected));

        std::fs::write(&transcript, reply)?;
        let replay = store.sync_usage_source(&source, version)?;
        assert!(replay.errors.is_empty());
        // The rewritten file is processed once by normal sync and once by replay.
        assert_eq!(replay.sessions_upserted, 2);
        assert!(!store.needs_timing_replay(source.harness(), version)?);
        assert_eq!(title(&store)?.as_deref(), Some(expected));
        Ok(())
    }

    #[test]
    fn parser_upgrade_resumes_and_preserves_retention_and_totals(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("projects").join("fixture");
        std::fs::create_dir_all(&project)?;
        let fixture = include_str!("../../../fixtures/claude/request-timing.jsonl");
        let rename =
            r#"{"type":"custom-title","sessionId":"timing","customTitle":"Synthetic rename"}"#;
        let transcript = project.join("fixture.jsonl");
        std::fs::write(&transcript, format!("{fixture}{rename}\n"))?;
        let source = ClaudeSource::new(dir.path());
        let harness = source.harness();
        let path = dir.path().join("usage.db");
        let mut store = Store::open(&path)?;
        assert_eq!(store.last_source_sync_ms(harness)?, None);
        let original = store.sync_usage_source(&source, 0)?;
        assert!(original.errors.is_empty());
        assert!(original.events_inserted > 1);
        assert!(store.last_source_sync_ms(harness)?.is_some());
        store.conn.execute_batch(
            "UPDATE events SET latency_ms = NULL, ttft_ms = NULL, timing_estimated = 0;
             UPDATE sessions SET title = 'Stale title';
             DELETE FROM events WHERE id = (
                 SELECT id FROM events ORDER BY id DESC LIMIT 1
             );",
        )?;
        let counts = store.event_count_by_harness()?;
        let rollups =
            store.rollups_by_local_date("0000-01-01", "9999-12-31", Default::default())?;
        assert!(
            store
                .prepare_source_parser_chunk(harness, 1)?
                .expect("parser metadata")
                .replay_pending
        );
        let cursor_key = tokencup_collector::common::cursor_key(harness, &transcript);
        let mut old_replay = store.get_cursor(&cursor_key)?.expect("ingested cursor");
        old_replay.key.insert_str(0, REPLAY_PREFIX);
        let old_state = old_replay.parser_state.as_deref().expect("parser state");
        let mut old_state: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(old_state)?;
        old_state.remove("names");
        old_replay.parser_state = Some(serde_json::to_string(&old_state)?);
        store.set_cursor(old_replay)?;
        let partial = source.sync(&mut SourceSink::new(
            &mut store,
            Some(Replay::new(&source)),
            None,
        ));
        assert!(partial.errors.is_empty());
        assert_eq!(partial.files_changed, 1);
        assert_eq!(partial.events_inserted, 0);
        drop(store);

        let mut store = Store::open(path)?;
        assert!(store.last_source_sync_ms(harness)?.is_some());
        let resumed = store.sync_usage_source(&source, 1)?;
        assert!(resumed.errors.is_empty());
        assert_eq!(resumed.files_changed, 0);
        assert_eq!(counts, store.event_count_by_harness()?);
        assert_eq!(
            rollups,
            store.rollups_by_local_date("0000-01-01", "9999-12-31", Default::default())?
        );
        let timed: u64 = store.conn.query_row(
            "SELECT COUNT(*) FROM events WHERE latency_ms IS NOT NULL",
            [],
            |row| row.get(0),
        )?;
        assert!(timed > 0);
        let title: String = store
            .conn
            .query_row("SELECT title FROM sessions", [], |row| row.get(0))?;
        assert_eq!(title, "Synthetic rename");
        let regular = store.sync_usage_source(&source, 1)?;
        assert_eq!(regular.files_scanned, 1);
        assert_eq!(regular.files_changed, 0);
        assert_eq!(regular.events_inserted, 0);
        assert_eq!(regular.sessions_upserted, 0);
        Ok(())
    }

    #[test]
    fn resumes_cursor_promotion_after_a_partial_commit() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("usage.db");
        let source = ClaudeSource::new(dir.path());
        let harness = source.harness();
        let mut store = Store::open(&path)?;
        for index in 0..=CURSOR_CHUNK_ROWS {
            let mut live = FileCursor {
                key: format!("claude:fixture-{index}"),
                byte_offset: 42,
                mtime_ms: 123,
                tail_fingerprint: 456,
                parser_state: Some("old".into()),
            };
            store.set_cursor(live.clone())?;
            live.key.insert_str(0, REPLAY_PREFIX);
            live.parser_state = Some("new".into());
            store.set_cursor(live)?;
        }
        store.kv_set(
            &key("parser_version", harness),
            &ParserProgress {
                version: 1,
                replay_pending: true,
                replay_parsed: true,
                ..ParserProgress::default()
            },
        )?;
        assert!(!store.finish_source_replay_chunk(harness, 1)?);
        assert!(!replay_cursor_keys(&store.conn, harness)?.is_empty());
        drop(store);

        let mut store = Store::open(&path)?;
        let resumed = store.sync_usage_source(&source, 1)?;
        assert!(resumed.errors.is_empty());
        assert!(replay_cursor_keys(&store.conn, harness)?.is_empty());
        let progress: ParserProgress = store
            .kv_get(&key("parser_version", harness))?
            .expect("parser progress");
        assert!(!progress.replay_pending && !progress.replay_parsed);
        for index in 0..=CURSOR_CHUNK_ROWS {
            let live = store
                .get_cursor(&format!("claude:fixture-{index}"))?
                .expect("live cursor");
            assert_eq!(live.parser_state.as_deref(), Some("new"));
        }
        Ok(())
    }

    #[test]
    fn codex_replay_uses_the_live_title_watermark() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let sessions = dir.path().join("sessions");
        std::fs::create_dir(&sessions)?;
        std::fs::write(
            sessions.join("rollout-demo.jsonl"),
            include_bytes!("../../../fixtures/codex/counters-and-tools.jsonl"),
        )?;
        let title_db = Connection::open(dir.path().join("state_10.sqlite"))?;
        title_db.execute_batch(include_str!("../../../fixtures/codex/thread-titles.sql"))?;
        let mut store = Store::open(dir.path().join("usage.db"))?;
        let source = CodexSource::new(dir.path());
        let original = store.sync_usage_source(&source, 0)?;
        assert!(original.errors.is_empty());
        assert!(original.events_inserted > 0);
        title_db.execute(
            "UPDATE threads SET title = 'Older title', updated_at_ms = updated_at_ms - 1",
            [],
        )?;
        store
            .conn
            .execute("UPDATE sessions SET title = 'Stale title'", [])?;
        let replay = store.sync_usage_source(&source, 1)?;
        assert!(replay.errors.is_empty());
        assert_eq!(replay.files_changed, 1);
        assert_eq!(replay.sessions_upserted, 1);
        assert_eq!(replay.events_inserted, 0);
        let title: String = store
            .conn
            .query_row("SELECT title FROM sessions", [], |row| row.get(0))?;
        assert_eq!(title, "Generated thread title");
        Ok(())
    }

    #[test]
    fn codex_speed_replay_updates_existing_histograms_once() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let sessions = dir.path().join("sessions");
        std::fs::create_dir(&sessions)?;
        let path = sessions.join("rollout-timing.jsonl");
        std::fs::write(
            &path,
            include_bytes!("../../../fixtures/codex/delayed-token-count.jsonl"),
        )?;
        let mut store = Store::open_in_memory()?;
        let source = CodexSource::new(dir.path());
        assert_eq!(store.sync_usage_source(&source, 1)?.events_inserted, 2);
        let read_timing = |store: &Store| -> StoreResult<(i64, i64)> {
            Ok(store.conn.query_row(
                "SELECT ts_ms, latency_ms FROM events WHERE output = 1146",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        };
        let expected = read_timing(&store)?;
        store.conn.execute(
            "UPDATE events SET ts_ms = ts_ms + 380, latency_ms = 280 WHERE output = 1146",
            [],
        )?;
        crate::heavy_reads::refresh(&store.conn)?;
        let outcome = store.sync_usage_source(&source, 2)?;
        assert!(outcome.errors.is_empty());
        assert_eq!(outcome.events_inserted, 0);
        assert_eq!(read_timing(&store)?, expected);
        let hour = crate::heavy_reads::hour_floor(expected.0);
        let mut speeds = Vec::new();
        store.timing_histograms(
            tokencup_model::TimeRange {
                from_ms: hour,
                to_ms: hour + 3_600_000,
            },
            Default::default(),
            |_, _, samples| speeds.extend(samples.iter().filter_map(|sample| sample.speed)),
        )?;
        // The 100-token call has no first-token time and is too short to time.
        assert_eq!(speeds.len(), 1);
        assert!(speeds.iter().any(|&speed| (speed - 47.0).abs() < 0.01));
        let replay = store.sync_usage_source(&source, 2)?;
        assert_eq!(replay.files_changed, 0);
        assert_eq!(store.event_count_by_harness()?[&Harness::Codex], 2);
        assert_eq!(read_timing(&store)?, expected);
        Ok(())
    }

    #[test]
    fn speed_histogram_repair_replaces_legacy_samples_and_counts_rejections() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let sessions = dir.path().join("sessions");
        std::fs::create_dir(&sessions)?;
        std::fs::write(
            sessions.join("rollout-delayed.jsonl"),
            include_bytes!("../../../fixtures/codex/delayed-token-count.jsonl"),
        )?;
        let mut store = Store::open_in_memory()?;
        let source = CodexSource::new(dir.path());
        assert_eq!(store.sync_usage_source(&source, 2)?.events_inserted, 2);
        store
            .conn
            .execute("UPDATE events SET latency_ms = 280 WHERE output = 1146", [])?;
        crate::heavy_reads::refresh(&store.conn)?;
        let mut old_sample = vec![4_u8];
        old_sample.extend(0_i64.to_le_bytes());
        old_sample.extend((1146_f64 / 0.28).to_bits().to_le_bytes());
        old_sample.extend(1_u64.to_le_bytes());
        store.conn.execute(
            "UPDATE read_timing_chunks_routes SET samples = ?",
            [old_sample],
        )?;
        let hour: i64 =
            store
                .conn
                .query_row("SELECT MIN(hour_ms) FROM read_timings", [], |row| {
                    row.get(0)
                })?;
        let read_samples = |store: &Store| -> StoreResult<(u64, u64)> {
            let (mut accepted, mut rejected) = (0, 0);
            store.timing_histograms(
                tokencup_model::TimeRange {
                    from_ms: hour,
                    to_ms: hour + 3_600_000,
                },
                Default::default(),
                |_, _, samples| {
                    for sample in samples {
                        accepted += u64::from(sample.speed.is_some()) * sample.count;
                        rejected += u64::from(sample.rejected_speed) * sample.count;
                    }
                },
            )?;
            Ok((accepted, rejected))
        };
        assert_eq!(read_samples(&store)?, (0, 0));
        assert!(!store.rebuild_speed_histograms_day()?);
        // The 1146-token call fails the guard; the 100-token call has no
        // first-token time, so it is untimed rather than rejected.
        assert_eq!(read_samples(&store)?, (0, 1));
        assert!(store.rebuild_speed_histograms_day()?);
        assert!(store.speed_histograms_ready()?);
        assert!(store.rebuild_speed_histograms_day()?);
        Ok(())
    }

    #[test]
    fn first_token_rule_repair_replaces_untimed_speeds_and_keeps_timed_ones() -> StoreResult<()> {
        let dir = tempfile::tempdir()?;
        let sessions = dir.path().join("sessions");
        std::fs::create_dir(&sessions)?;
        std::fs::write(
            sessions.join("rollout-delayed.jsonl"),
            include_bytes!("../../../fixtures/codex/delayed-token-count.jsonl"),
        )?;
        let mut store = Store::open_in_memory()?;
        let source = CodexSource::new(dir.path());
        assert_eq!(store.sync_usage_source(&source, 2)?.events_inserted, 2);
        crate::heavy_reads::refresh(&store.conn)?;
        let hour: i64 =
            store
                .conn
                .query_row("SELECT MIN(hour_ms) FROM read_timings", [], |row| {
                    row.get(0)
                })?;
        let read_speeds = |store: &Store| -> StoreResult<Vec<(Option<i64>, f64)>> {
            let mut speeds = Vec::new();
            store.timing_histograms(
                tokencup_model::TimeRange {
                    from_ms: hour,
                    to_ms: hour + 3_600_000,
                },
                Default::default(),
                |_, _, samples| {
                    for sample in samples {
                        assert!(!sample.rejected_speed);
                        if let Some(speed) = sample.speed {
                            speeds.push((sample.ttft_ms, (speed * 10.0).round() / 10.0));
                        }
                    }
                },
            )?;
            speeds.sort_by(|a, b| a.1.total_cmp(&b.1));
            Ok(speeds)
        };
        // Fresh chunks follow the rule: only the 1146-token call is timed.
        assert_eq!(read_speeds(&store)?, [(None, 47.0)]);

        // Chunks packed by the v2 guard: an untimed short reply with its
        // wait counted as generation, and a request with a first-token time.
        let record = |flags: u8, ttft: i64, speed: f64| {
            let mut bytes = vec![flags];
            bytes.extend(ttft.to_le_bytes());
            bytes.extend(speed.to_bits().to_le_bytes());
            bytes.extend(1_u64.to_le_bytes());
            bytes
        };
        let mut v2 = record(16 | 4 | 1, 0, 25.0);
        v2.extend(record(16 | 4 | 2 | 1, 500, 120.0));
        store
            .conn
            .execute("UPDATE read_timing_chunks_routes SET samples = ?", [v2])?;
        store
            .conn
            .execute("DELETE FROM kv WHERE key = 'read.speed_histogram_v3'", [])?;
        assert!(!store.speed_histograms_ready()?);
        // During the repair the untimed speed is ignored; the timed one stays.
        assert_eq!(read_speeds(&store)?, [(Some(500), 120.0)]);
        assert!(!store.rebuild_speed_histograms_day()?);
        assert_eq!(read_speeds(&store)?, [(None, 47.0)]);
        assert!(store.rebuild_speed_histograms_day()?);
        assert!(store.speed_histograms_ready()?);
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod b78_bench;

#[cfg(test)]
mod replay_cost_bench;
