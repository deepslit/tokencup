use std::cell::RefCell;

use tokencup_collector::{legacy_parser_version, ReplayScope, ReplayVersions};
use tokencup_model::CaptureBatch;

use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayJob {
    Legacy(u32),
    Scoped(ReplayScope, u32),
    LineageBackfill,
}

impl ReplayJob {
    pub fn scope(self) -> &'static str {
        match self {
            Self::Legacy(_) => "legacy",
            Self::Scoped(scope, _) => scope.as_str(),
            Self::LineageBackfill => "lineage",
        }
    }

    pub fn affects_usage(self) -> bool {
        !matches!(self, Self::Scoped(ReplayScope::Capture, _))
    }

    fn prefix(self) -> String {
        let version = match self {
            Self::Legacy(version) | Self::Scoped(_, version) => version,
            Self::LineageBackfill => 27,
        };
        format!("{REPLAY_PREFIX}{}.{version}.", self.scope())
    }

    fn bounds(self, harness: Harness) -> (String, String) {
        let (start, end) = cursor_bounds(harness);
        let prefix = self.prefix();
        (format!("{prefix}{start}"), format!("{prefix}{end}"))
    }

    /// `kv` keys under which a usage replay marks the rows it produced:
    /// prefix + session id + `MARK_SEPARATOR` + event id.
    fn marks(self, harness: Harness) -> (String, String) {
        let prefix = format!("{}seen.{}", self.prefix(), harness.as_str());
        (format!("{prefix}."), format!("{prefix}/"))
    }
}

/// Sorts below every character of a session id.
const MARK_SEPARATOR: char = '\u{1f}';
/// Just above `MARK_SEPARATOR`: the end of one session's marks.
const MARK_SESSION_END: char = '\u{20}';

impl Store {
    /// Whether retained usage of this tool still waits for its parser replay,
    /// including one this build has not prepared yet.
    pub fn usage_replay_pending(&self, harness: Harness) -> StoreResult<bool> {
        let version = tokencup_collector::replay_versions(harness).usage;
        if version == 0 {
            return Ok(false);
        }
        match self.kv_get::<Progress>(&progress_key(harness, ReplayScope::Usage))? {
            Some(progress) if progress.version >= version => Ok(progress.pending),
            _ => has_history(self, harness),
        }
    }

    pub fn replay_checkpoint_count(&self, harness: Harness, job: ReplayJob) -> StoreResult<u64> {
        if matches!(job, ReplayJob::LineageBackfill) {
            return Ok(self
                .codex_lineage_backfill_progress()?
                .map_or(0, |p| p.scanned));
        }
        let (start, end) = if matches!(job, ReplayJob::Legacy(_)) {
            let (start, end) = cursor_bounds(harness);
            (
                format!("{REPLAY_PREFIX}{start}"),
                format!("{REPLAY_PREFIX}{end}"),
            )
        } else {
            job.bounds(harness)
        };
        Ok(self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM cursors WHERE key >= ? AND key < ?")?
            .query_row([start, end], |row| row.get(0))?)
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Progress {
    version: u32,
    pending: bool,
    #[serde(default)]
    parsed: bool,
    #[serde(default)]
    wall_ms: u64,
    #[serde(default)]
    cpu_ms: u64,
    #[serde(default)]
    files: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stalled_since_ms: Option<i64>,
    /// When this version was prepared. Rows from then on may come from live reads.
    #[serde(default)]
    started_ms: i64,
    /// Rows the replay did not produce again have been removed.
    #[serde(default)]
    pruned: bool,
    /// The last session checked for such rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pruned_through: Option<String>,
}

#[derive(Default)]
pub struct ReplayReport {
    pub pending: bool,
    pub changed: bool,
    pub files: usize,
    pub wall: Duration,
    pub cpu: Duration,
}

fn progress_key(harness: Harness, scope: ReplayScope) -> String {
    key(&format!("parser.{}", scope.as_str()), harness)
}

pub(super) fn has_history(store: &Store, harness: Harness) -> StoreResult<bool> {
    let (start, end) = cursor_bounds(harness);
    Ok(store
        .conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM cursors WHERE key >= ?1 AND key < ?2)
             OR EXISTS(SELECT 1 FROM events WHERE harness = ?3)",
        )?
        .query_row(params![start, end, harness.as_str()], |row| row.get(0))?)
}

/// Decide what needs replay before ingest creates this installation's first cursors.
/// Current legacy versions migrate without a scoped replay.
pub fn prepare_replays(
    storage: &mut impl SyncStorage,
    harness: Harness,
    versions: ReplayVersions,
) -> StoreResult<Vec<ReplayJob>> {
    let mut jobs = Vec::new();
    let legacy_version = legacy_parser_version(harness);
    let legacy_key = key("parser_version", harness);
    let legacy: Option<ParserProgress> = storage.reader().kv_get(&legacy_key)?;
    if legacy.is_none() && legacy_version > 0 && !has_history(storage.reader(), harness)? {
        storage.write(|store| {
            store.kv_set(
                &legacy_key,
                &ParserProgress {
                    version: legacy_version,
                    ..ParserProgress::default()
                },
            )
        })?;
    } else if legacy_version > 0
        && legacy.is_none_or(|state| {
            state.version < legacy_version
                || (state.version == legacy_version && state.replay_pending)
        })
    {
        jobs.push(ReplayJob::Legacy(legacy_version));
    }

    for scope in ReplayScope::ALL {
        let version = versions.version(scope);
        if version == 0 {
            continue;
        }
        let key = progress_key(harness, scope);
        let mut progress: Progress = storage.reader().kv_get(&key)?.unwrap_or_default();
        if progress.version < version {
            let previous = ReplayJob::Scoped(scope, progress.version);
            progress = Progress {
                version,
                pending: has_history(storage.reader(), harness)?,
                started_ms: super::epoch_ms(),
                ..Progress::default()
            };
            storage.write(|store| -> StoreResult<()> {
                let tx = store
                    .conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                if previous != ReplayJob::Scoped(scope, 0) {
                    // An unfinished older version is replaced by this one.
                    let (start, end) = previous.bounds(harness);
                    tx.prepare_cached("DELETE FROM cursors WHERE key >= ? AND key < ?")?
                        .execute([start, end])?;
                    let (start, end) = previous.marks(harness);
                    tx.prepare_cached("DELETE FROM kv WHERE key >= ? AND key < ?")?
                        .execute([start, end])?;
                }
                crate::write_kv(&tx, &key, &progress)?;
                Ok(tx.commit()?)
            })?;
        }
        if progress.version == version && progress.pending {
            jobs.push(ReplayJob::Scoped(scope, version));
        }
    }
    if harness == Harness::Codex && storage.reader().codex_lineage_backfill_pending()? {
        jobs.push(ReplayJob::LineageBackfill);
    }
    Ok(jobs)
}

/// Run only replay work. The caller schedules it behind all live ingest.
pub fn run_replay(
    storage: &mut impl SyncStorage,
    source: &dyn UsageSource,
    job: ReplayJob,
) -> StoreResult<ReplayReport> {
    tokencup_collector::common::ReadControl::run_if_needed(|| replay_pass(storage, source, job))
}

fn replay_pass(
    storage: &mut impl SyncStorage,
    source: &dyn UsageSource,
    job: ReplayJob,
) -> StoreResult<ReplayReport> {
    let started = Instant::now();
    let cpu_before = replay_budget::thread_cpu_time();
    let harness = source.harness();
    let (mut progress, metrics_key, changed) = match job {
        ReplayJob::LineageBackfill => {
            if harness != Harness::Codex || !storage.reader().codex_lineage_backfill_pending()? {
                return Ok(ReplayReport::default());
            }
            let mut homes: Vec<std::path::PathBuf> = Vec::new();
            for root in source.watch_roots() {
                if let Some(parent) = root.parent() {
                    let p = parent.to_path_buf();
                    if !homes.contains(&p) {
                        homes.push(p);
                    }
                }
            }
            let step = crate::task_groups::run_codex_lineage_backfill_pass(
                storage,
                &homes,
                crate::task_groups::LineageBackfillOptions {
                    throttle: storage.throttles_parser_replay(),
                    core_divisor: storage.parser_replay_core_divisor(),
                    ..Default::default()
                },
            )?;
            return Ok(ReplayReport {
                pending: step.pending,
                changed: step.changed,
                files: step.progress.scanned as usize,
                wall: Duration::from_millis(step.progress.wall_ms),
                cpu: Duration::from_millis(step.progress.cpu_ms),
            });
        }
        ReplayJob::Legacy(version) => {
            let metrics_key = key("parser.legacy.metrics", harness);
            let mut progress: Progress = storage.reader().kv_get(&metrics_key)?.unwrap_or_default();
            if progress.version != version {
                progress = Progress {
                    version,
                    ..Progress::default()
                };
            }
            let stats = run_legacy_replay(storage, source, version)?;
            progress.pending = storage.reader().needs_timing_replay(harness, version)?;
            progress.files += stats.files_changed;
            (progress, metrics_key, stats.files_changed != 0)
        }
        ReplayJob::Scoped(scope, version) => {
            let metrics_key = progress_key(harness, scope);
            let mut progress: Progress = storage.reader().kv_get(&metrics_key)?.unwrap_or_default();
            if progress.version != version || !progress.pending {
                return Ok(ReplayReport::default());
            }
            if scope == ReplayScope::Capture
                && !matches!(
                    harness,
                    Harness::Claude | Harness::Codex | Harness::Antigravity
                )
            {
                return Err(StoreError::UnsupportedReplay);
            }
            let Some(budget) = ReplayBudget::start(
                storage.throttles_parser_replay(),
                storage.parser_replay_core_divisor(),
            ) else {
                return Ok(ReplayReport {
                    pending: true,
                    files: progress.files,
                    wall: Duration::from_millis(progress.wall_ms),
                    cpu: Duration::from_millis(progress.cpu_ms),
                    changed: false,
                });
            };
            let mut budget = budget;
            let (start, end) = job.bounds(harness);
            let mut changed = false;
            let prune = scope == ReplayScope::Usage
                && tokencup_collector::replay_prunes_usage(harness)
                && progress.started_ms > 0;
            let (marks_start, marks_end) = job.marks(harness);
            if !progress.parsed {
                let mut sink = ScopedSink {
                    storage,
                    scope,
                    prefix: job.prefix(),
                    marks: prune.then(|| marks_start.clone()),
                    budget: RefCell::new(budget),
                };
                let stats =
                    tokencup_collector::common::with_replay_scope(scope, || source.sync(&mut sink));
                changed = stats.files_changed != 0;
                let complete = !tokencup_collector::common::interrupt_requested();
                budget = sink.budget.into_inner();
                budget.pace();
                progress.parsed = stats.errors.is_empty()
                    && !tokencup_collector::common::has_deferred_reads()
                    && !tokencup_collector::common::interrupt_requested();
                if progress.parsed {
                    progress.stalled_since_ms = None;
                } else if super::replay_stall(
                    &mut progress.stalled_since_ms,
                    changed || stats.events_inserted != 0,
                    complete,
                    super::epoch_ms(),
                ) == Some(true)
                {
                    log::warn!(
                        "Parser replay {} {} stopped waiting for inputs that stayed unavailable",
                        harness.display_name(),
                        scope.as_str()
                    );
                    progress.parsed = true;
                }
                progress.files = storage
                    .reader()
                    .conn
                    .prepare_cached("SELECT COUNT(*) FROM cursors WHERE key >= ? AND key < ?")?
                    .query_row([&start, &end], |row| row.get(0))?;
                if progress.parsed {
                    // Commit the phase before dropping any checkpoints.
                    storage.write(|store| store.kv_set(&metrics_key, &progress))?;
                }
            }
            if progress.parsed && !progress.pruned {
                if prune {
                    changed |= prune_unproduced(
                        storage,
                        harness,
                        &mut progress,
                        &marks_start,
                        &marks_end,
                        &mut budget,
                    )?;
                } else {
                    progress.pruned = true;
                }
                if progress.pruned {
                    // Commit the phase before dropping any marks.
                    storage.write(|store| store.kv_set(&metrics_key, &progress))?;
                }
            }
            if progress.parsed && progress.pruned {
                let ranges = [
                    ("cursors", &start, &end, CURSOR_CHUNK_ROWS),
                    ("kv", &marks_start, &marks_end, EVENT_CHUNK_ROWS),
                ];
                while !tokencup_collector::common::interrupt_requested() {
                    let removed = storage.write(|store| -> StoreResult<_> {
                        let mut removed = 0;
                        for (table, start, end, rows) in ranges {
                            removed += store
                                .conn
                                .prepare_cached(&format!(
                                    "DELETE FROM {table} WHERE key IN (
                                       SELECT key FROM {table} WHERE key >= ? AND key < ? LIMIT ?
                                     )"
                                ))?
                                .execute(params![start, end, rows])?;
                        }
                        Ok(removed)
                    })?;
                    budget.checkpoint();
                    if removed == 0 {
                        progress.pending = false;
                        break;
                    }
                }
                if !progress.pending && scope == ReplayScope::Usage {
                    if tokencup_collector::replay_drops_empty_sessions(harness) {
                        let dropped = storage.write(|store| store.drop_empty_sessions(harness))?;
                        changed |= dropped != 0;
                    }
                    storage.write(|store| {
                        crate::wrapped::advance_usage_replay_revision(&store.conn)
                    })?;
                }
                budget.pace();
            }
            (progress, metrics_key, changed)
        }
    };
    let wall = started.elapsed();
    let cpu = cpu_before
        .zip(replay_budget::thread_cpu_time())
        .map_or(wall, |(before, after)| after.saturating_sub(before));
    progress.wall_ms += wall.as_millis() as u64;
    progress.cpu_ms += cpu.as_millis() as u64;
    storage.write(|store| store.kv_set(&metrics_key, &progress))?;
    Ok(ReplayReport {
        pending: progress.pending,
        changed,
        files: progress.files,
        wall: Duration::from_millis(progress.wall_ms),
        cpu: Duration::from_millis(progress.cpu_ms),
    })
}

/// Remove, session by session, rows of the sessions this replay produced rows for that
/// it did not produce again. Returns whether any were removed. Sets `progress.pruned`
/// when every session was checked.
fn prune_unproduced(
    storage: &mut impl SyncStorage,
    harness: Harness,
    progress: &mut Progress,
    marks_start: &str,
    marks_end: &str,
    budget: &mut ReplayBudget,
) -> StoreResult<bool> {
    let mut changed = false;
    while !tokencup_collector::common::interrupt_requested() {
        let from = match &progress.pruned_through {
            Some(session) => format!("{marks_start}{session}{MARK_SESSION_END}"),
            None => marks_start.to_owned(),
        };
        let next: Option<String> = storage
            .reader()
            .conn
            .prepare_cached("SELECT key FROM kv WHERE key >= ? AND key < ? ORDER BY key LIMIT 1")?
            .query_row([&from, &marks_end.to_owned()], |row| row.get(0))
            .optional()?;
        let Some(session) = next.as_deref().and_then(|key| {
            key.strip_prefix(marks_start)?
                .split_once(MARK_SEPARATOR)
                .map(|(session, _)| session.to_owned())
        }) else {
            progress.pruned = true;
            break;
        };
        let marks = format!("{marks_start}{session}{MARK_SEPARATOR}");
        let removed = storage.write(|store| {
            store.prune_unproduced_events(harness, &session, &marks, progress.started_ms)
        })?;
        changed |= removed != 0;
        progress.pruned_through = Some(session);
        budget.checkpoint();
    }
    Ok(changed)
}

struct ScopedSink<'a, S> {
    storage: &'a mut S,
    scope: ReplayScope,
    prefix: String,
    /// Where to mark produced rows, for a replay that removes the rest.
    marks: Option<String>,
    budget: RefCell<ReplayBudget>,
}

impl<S: SyncStorage> ScopedSink<'_, S> {
    fn save(
        &mut self,
        mut cursor: FileCursor,
        capture: Option<(Harness, &str, &str, CaptureBatch)>,
    ) -> ModelResult<()> {
        let live = cursor.key.clone();
        cursor.key.insert_str(0, &self.prefix);
        self.storage.write(|store| match capture {
            Some((harness, session, source, batch)) if self.scope == ReplayScope::Capture => store
                .write_capture_checkpoint(harness, session, source, batch, true, |conn| {
                    promote_capture_state(conn, harness, &live, &cursor)?;
                    crate::write_cursor(conn, cursor)
                }),
            _ if self.scope == ReplayScope::Usage => {
                let tx = store
                    .conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                promote_usage_state(&tx, &live, &cursor)?;
                crate::write_cursor(&tx, cursor)?;
                Ok(tx.commit()?)
            }
            _ => crate::write_cursor(&store.conn, cursor),
        })?;
        self.budget.get_mut().checkpoint();
        Ok(())
    }
}

fn promote_usage_state(conn: &Connection, live: &str, replay: &FileCursor) -> StoreResult<()> {
    let (claude, fields) = if live.starts_with("claude:") {
        (true, ["$.last_prompt_id", "$.last_answer"])
    } else if live.starts_with("codex:") {
        (false, ["$.prompt_source", "$.recent_compaction"])
    } else {
        if live.starts_with("omp:") {
            // Later lines of this session need the setting found by the replay.
            conn.prepare_cached(
                "UPDATE cursors SET parser_state = json_set(parser_state, '$.tiers', json_extract(?1, '$.tiers'))
                 WHERE key = ?2 AND byte_offset = ?3 AND mtime_ms = ?4 AND tail_fingerprint = ?5
                   AND json_valid(parser_state) AND json_valid(?1)",
            )?
            .execute(params![
                replay.parser_state,
                live,
                replay.byte_offset as i64,
                replay.mtime_ms,
                replay.tail_fingerprint as i64,
            ])?;
        }
        return Ok(());
    };
    let changed = conn
        .prepare_cached(
            "UPDATE cursors SET parser_state = json_replace(?1,
             '$.capture', json_extract(parser_state, '$.capture'),
             '$.title', json_extract(parser_state, '$.title'),
             ?2, json_extract(parser_state, ?2), ?3, json_extract(parser_state, ?3))
         WHERE key = ?4 AND byte_offset = ?5 AND mtime_ms = ?6 AND tail_fingerprint = ?7
           AND json_valid(parser_state) AND json_valid(?1)",
        )?
        .execute(params![
            replay.parser_state,
            fields[0],
            fields[1],
            live,
            replay.byte_offset as i64,
            replay.mtime_ms,
            replay.tail_fingerprint as i64,
        ])?;
    if changed > 0 && claude {
        crate::claude_cursor::clear(conn, live)?;
    }
    Ok(())
}

fn promote_capture_state(
    conn: &Connection,
    harness: Harness,
    live: &str,
    replay: &FileCursor,
) -> StoreResult<()> {
    let fields = match harness {
        Harness::Claude => ["last_prompt_id", "last_answer"],
        Harness::Codex => ["prompt_source", "recent_compaction"],
        _ => return Ok(()),
    };
    // Leave live counters, response indexes and byte annotations in place.
    conn.prepare_cached(
        "UPDATE cursors SET parser_state = json_replace(parser_state,
             '$.capture', json_extract(?1, '$.capture'),
             ?2, json_extract(?1, ?2), ?3, json_extract(?1, ?3))
         WHERE key = ?4 AND byte_offset = ?5 AND mtime_ms = ?6 AND tail_fingerprint = ?7
           AND json_valid(parser_state)",
    )?
    .execute(params![
        replay.parser_state,
        format!("$.{}", fields[0]),
        format!("$.{}", fields[1]),
        live,
        replay.byte_offset as i64,
        replay.mtime_ms,
        replay.tail_fingerprint as i64,
    ])?;
    Ok(())
}

impl<S: SyncStorage> UsageSink for ScopedSink<'_, S> {
    fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        self.budget.borrow_mut().checkpoint();
        if tokencup_collector::common::interrupt_requested() {
            return Err(ModelError::Io("parser replay paused".into()));
        }
        if self.scope == ReplayScope::Capture && key.starts_with("antigravity:") {
            if let Some(live) = key.strip_suffix("#capture-context") {
                return Ok(self.storage.reader().compact_cursor(live)?);
            }
        }
        let mut cursor = self
            .storage
            .reader()
            .compact_cursor(&format!("{}{key}", self.prefix))?;
        if let Some(cursor) = &mut cursor {
            cursor.key = key.to_owned();
        }
        Ok(cursor)
    }

    fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()> {
        self.save(cursor, None)
    }

    fn commit_capture(
        &mut self,
        cursor: FileCursor,
        harness: Harness,
        session: &str,
        source: &str,
        batch: CaptureBatch,
    ) -> ModelResult<()> {
        self.save(cursor, Some((harness, session, source, batch)))
    }

    fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()> {
        // A session the replay read but produced no rows for is checked as well: all
        // of its stored rows are ones the parser no longer produces.
        if let Some(marks) = self.marks.as_deref() {
            self.storage.write(|store| -> StoreResult<()> {
                store
                    .conn
                    .prepare_cached("INSERT OR IGNORE INTO kv (key, value) VALUES (?, '')")?
                    .execute([format!("{marks}{}{MARK_SEPARATOR}", session.session_id)])?;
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
        if self.scope == ReplayScope::Usage {
            self.storage
                .write(|store| store.record_session_lineage(harness, session_id, lineage))?;
        }
        Ok(())
    }

    fn record_event_agents(
        &mut self,
        harness: Harness,
        session_id: &str,
        attributions: Vec<tokencup_model::EventAgentAttribution>,
    ) -> ModelResult<()> {
        if self.scope == ReplayScope::Usage && !attributions.is_empty() {
            self.storage
                .write(|store| store.record_event_agents(harness, session_id, attributions))?;
        }
        Ok(())
    }

    fn record_spawn_claims(
        &mut self,
        harness: Harness,
        parent_session_id: &str,
        claims: Vec<tokencup_model::SpawnClaim>,
    ) -> ModelResult<()> {
        if self.scope == ReplayScope::Usage && !claims.is_empty() {
            self.storage
                .write(|store| store.record_spawn_claims(harness, parent_session_id, claims))?;
        }
        Ok(())
    }

    fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
        if self.scope != ReplayScope::Usage || events.is_empty() {
            return Ok(0);
        }
        let mut events = events.into_iter();
        let mut inserted = 0;
        while events.len() != 0 {
            let retained = {
                // Repair rows with retained detail, even if the parser moves
                // their timestamp earlier. Leave pruned rollups intact.
                let mut retained = Vec::new();
                let mut eligible = self
                    .storage
                    .reader()
                    .conn
                    .prepare_cached(
                        "SELECT EXISTS(SELECT 1 FROM events WHERE id = ?1)
                        OR COALESCE(?2 >= (
                            SELECT MIN(ts_ms) FROM events WHERE harness = ?3 AND session_id = ?4
                        ), 0)",
                    )
                    .map_err(StoreError::from)?;
                for event in events.by_ref().take(EVENT_CHUNK_ROWS) {
                    let allowed: bool = eligible
                        .query_row(
                            params![
                                event.id,
                                event.ts_ms,
                                event.harness.as_str(),
                                &event.session_id
                            ],
                            |row| row.get(0),
                        )
                        .map_err(StoreError::from)?;
                    if allowed {
                        retained.push(event);
                    }
                }
                retained
            };
            if let Some(marks) = self.marks.as_deref().filter(|_| !retained.is_empty()) {
                self.storage.write(|store| -> StoreResult<()> {
                    let tx = store
                        .conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    {
                        let mut mark = tx.prepare_cached(
                            "INSERT OR IGNORE INTO kv (key, value) VALUES (?, '')",
                        )?;
                        for event in &retained {
                            mark.execute([format!(
                                "{marks}{}{MARK_SEPARATOR}{}",
                                event.session_id, event.id
                            )])?;
                        }
                    }
                    Ok(tx.commit()?)
                })?;
            }
            let mut retained = retained.into_iter();
            while retained.len() != 0 {
                if tokencup_collector::common::interrupt_requested() {
                    return Err(ModelError::Io("parser replay paused".into()));
                }
                inserted += self.storage.write(|store| {
                    let deadline = Instant::now() + CHUNK_TIME;
                    store.write_event_chunk(
                        &mut retained,
                        current_offset(),
                        EVENT_CHUNK_ROWS,
                        Some(deadline),
                        None,
                        false,
                    )
                })?;
                self.budget.get_mut().checkpoint();
            }
            self.budget.get_mut().pace();
        }
        Ok(inserted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeSet, path::PathBuf};
    use tokencup_collector::common::ReadControl;

    const HARNESS: Harness = Harness::Claude;
    const CAPTURE: ReplayVersions = ReplayVersions {
        usage: 0,
        capture: 1,
    };

    struct Interrupted {
        source: ClaudeSource,
        control: ReadControl,
    }

    impl UsageSource for Interrupted {
        fn harness(&self) -> Harness {
            HARNESS
        }

        fn watch_roots(&self) -> Vec<PathBuf> {
            self.source.watch_roots()
        }

        fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
            let stats = self.source.sync(sink);
            self.control.interrupt();
            stats
        }
    }

    #[test]
    fn capture_only_replay_is_scoped_and_resumes_after_reopen() -> StoreResult<()> {
        let root = tempfile::tempdir()?;
        let projects = root.path().join("projects");
        let fixture = include_str!("../../../../fixtures/claude/capture.jsonl");
        for project in ["one", "two"] {
            std::fs::create_dir_all(projects.join(project))?;
            std::fs::write(projects.join(project).join("session.jsonl"), fixture)?;
        }
        std::fs::create_dir_all(projects.join("two/other/nested"))?;
        std::fs::write(projects.join("two/other/nested/ineligible.jsonl"), fixture)?;
        let db = root.path().join("usage.db");
        let source = ClaudeSource::new(root.path());
        let mut store = Store::open(&db)?;
        assert!(prepare_replays(&mut store, HARNESS, ReplayVersions::default())?.is_empty());
        let stats = sync_live_source(&mut store, &source)?;
        assert!(stats.events_inserted > 0 && stats.errors.is_empty());
        assert!(prepare_replays(&mut store, HARNESS, ReplayVersions::default())?.is_empty());
        store.conn.execute_batch(
            "DELETE FROM captured_tools;
             CREATE TRIGGER forbid_event_update BEFORE UPDATE ON events
             BEGIN SELECT RAISE(ABORT, 'capture replay updated an event'); END;
             CREATE TRIGGER forbid_event_insert BEFORE INSERT ON events
             BEGIN SELECT RAISE(ABORT, 'capture replay inserted an event'); END;",
        )?;
        let jobs = prepare_replays(&mut store, HARNESS, CAPTURE)?;
        assert_eq!(jobs, [ReplayJob::Scoped(ReplayScope::Capture, 1)]);
        let job = jobs[0];
        let control = ReadControl::default();
        let partial = Interrupted {
            source: ClaudeSource::changed_transcripts(
                projects,
                BTreeSet::from([PathBuf::from("one").join("session.jsonl")]),
            ),
            control: control.clone(),
        };
        let (report, _) = control.run(|| run_replay(&mut store, &partial, job));
        let report = report?;
        assert!(report.pending);
        assert_eq!(report.files, 1);
        drop(store);

        let mut store = Store::open(db)?;
        assert_eq!(prepare_replays(&mut store, HARNESS, CAPTURE)?, [job]);
        let (report, _) = ReadControl::default().run(|| run_replay(&mut store, &source, job));
        let report = report?;
        assert!(!report.pending);
        assert_eq!(report.files, 2);
        let captured: u64 =
            store
                .conn
                .query_row("SELECT COUNT(*) FROM captured_tools", [], |row| row.get(0))?;
        assert!(captured > 0);
        assert!(prepare_replays(&mut store, HARNESS, CAPTURE)?.is_empty());
        Ok(())
    }

    #[test]
    fn usage_replay_repairs_rows_without_rebuilding_capture() -> StoreResult<()> {
        let root = tempfile::tempdir()?;
        let project = root.path().join("projects/fixture");
        std::fs::create_dir_all(&project)?;
        std::fs::write(
            project.join("session.jsonl"),
            include_str!("../../../../fixtures/claude/capture.jsonl"),
        )?;
        let source = ClaudeSource::new(root.path());
        let mut store = Store::open_in_memory()?;
        prepare_replays(&mut store, HARNESS, ReplayVersions::default())?;
        let original = sync_live_source(&mut store, &source)?;
        assert!(original.events_inserted > 0);
        store.conn.execute_batch(
            "UPDATE events SET latency_ms = -1;
             CREATE TRIGGER forbid_tool_rebuild BEFORE INSERT ON captured_tools
             BEGIN SELECT RAISE(ABORT, 'usage replay rebuilt captured tools'); END;",
        )?;
        let versions = ReplayVersions {
            usage: 1,
            capture: 0,
        };
        let jobs = prepare_replays(&mut store, HARNESS, versions)?;
        assert_eq!(jobs, [ReplayJob::Scoped(ReplayScope::Usage, 1)]);
        let (report, _) = ReadControl::default().run(|| run_replay(&mut store, &source, jobs[0]));
        let report = report?;
        assert!(!report.pending);
        assert_eq!(report.files, 1);
        let stale: u64 = store.conn.query_row(
            "SELECT COUNT(*) FROM events WHERE latency_ms = -1",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(stale, 0);
        assert!(prepare_replays(&mut store, HARNESS, versions)?.is_empty());
        assert_eq!(sync_live_source(&mut store, &source)?.files_changed, 0);
        Ok(())
    }

    #[test]
    fn tier_replay_marks_old_codex_requests_once_and_resumes() -> StoreResult<()> {
        use tokencup_collector::codex::CodexSource;
        use tokencup_model::ServiceTier;
        const TIERS: &str = include_str!("../../../../fixtures/codex/service-tiers.jsonl");
        let root = tempfile::tempdir()?;
        let sessions = root.path().join("sessions");
        std::fs::create_dir(&sessions)?;
        for name in ["one", "two", "gone"] {
            let text = TIERS
                .replace("fictional-speed", name)
                .replace("gpt-demo", "gpt-7-demo");
            std::fs::write(sessions.join(format!("rollout-{name}.jsonl")), text)?;
        }
        let plain = include_str!("../../../../fixtures/codex/counters-and-tools.jsonl");
        std::fs::write(sessions.join("rollout-plain.jsonl"), plain)?;
        let db = root.path().join("usage.db");
        let source = CodexSource::new(root.path());
        let mut store = Store::open(&db)?;
        let prices = include_bytes!("../../../../fixtures/pricing/service-tiers.json");
        store.set_price_table(
            tokencup_pricing::PriceTable::from_models_dev(prices.as_slice()).unwrap(),
        );
        // A new installation has nothing to replay.
        let versions = tokencup_collector::replay_versions(Harness::Codex);
        assert!(prepare_replays(&mut store, Harness::Codex, versions)?.is_empty());
        assert!(!store.usage_replay_pending(Harness::Codex)?);
        assert!(sync_live_source(&mut store, &source)?.errors.is_empty());
        type Row = (String, String, u64, Option<f64>, Option<i64>);
        let rows = |store: &Store| -> StoreResult<Vec<Row>> {
            Ok(store
                .conn
                .prepare(
                    "SELECT id, model, input + output + cache_read + cache_write, cost_usd, ttft_ms
                     FROM events ORDER BY id",
                )?
                .query_map([], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
                })?
                .collect::<rusqlite::Result<_>>()?)
        };
        let expected = rows(&store)?;

        // Rewrite the rows and checkpoints as a build without tiers left them.
        #[derive(Default)]
        struct Events(Vec<UsageEvent>);
        impl UsageSink for Events {
            fn get_cursor(&self, _: &str) -> ModelResult<Option<FileCursor>> {
                Ok(None)
            }
            fn set_cursor(&mut self, _: FileCursor) -> ModelResult<()> {
                Ok(())
            }
            fn upsert_session(&mut self, _: SessionMeta) -> ModelResult<()> {
                Ok(())
            }
            fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
                self.0.extend(events);
                Ok(0)
            }
        }
        let mut old = Events::default();
        assert!(source.sync(&mut old).errors.is_empty());
        for event in &mut old.0 {
            event.model = ServiceTier::base_key(&event.model);
        }
        store.insert_events(old.0).unwrap();
        store.conn.execute_batch(
            "DELETE FROM kv WHERE key = 'sync.parser.usage.codex';
             UPDATE cursors SET parser_state = json_remove(parser_state, '$.thread_tier', '$.requested_tier')
             WHERE key GLOB 'codex:*' AND json_valid(parser_state);",
        )?;
        std::fs::remove_file(sessions.join("rollout-gone.jsonl"))?;
        let unmarked = rows(&store)?;
        assert!(store.usage_replay_pending(Harness::Codex)?);
        let job = ReplayJob::Scoped(ReplayScope::Usage, 1);
        assert_eq!(
            prepare_replays(&mut store, Harness::Codex, versions)?,
            [job]
        );

        struct Partial(CodexSource, ReadControl);
        impl UsageSource for Partial {
            fn harness(&self) -> Harness {
                Harness::Codex
            }
            fn watch_roots(&self) -> Vec<PathBuf> {
                self.0.watch_roots()
            }
            fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
                let stats = self.0.sync(sink);
                self.1.interrupt();
                stats
            }
        }
        let control = ReadControl::default();
        let first = BTreeSet::from([PathBuf::from("sessions").join("rollout-one.jsonl")]);
        let partial = Partial(
            CodexSource::changed_rollouts(root.path(), first),
            control.clone(),
        );
        let revision = store.quota_rate_revision()?.usage;
        assert!(
            control
                .run(|| run_replay(&mut store, &partial, job))
                .0?
                .pending
        );
        assert!(store.quota_rate_revision()?.usage > revision);
        drop(store);

        let mut store = Store::open(&db)?;
        store.set_price_table(
            tokencup_pricing::PriceTable::from_models_dev(prices.as_slice()).unwrap(),
        );
        assert_eq!(
            prepare_replays(&mut store, Harness::Codex, versions)?,
            [job]
        );
        let report = ReadControl::default()
            .run(|| run_replay(&mut store, &source, job))
            .0?;
        assert!(!report.pending);
        // One, two and plain. The second pass resumes the first file.
        assert_eq!(report.files, 3);
        assert!(!store.usage_replay_pending(Harness::Codex)?);

        let marked = rows(&store)?;
        assert_eq!(marked.len(), expected.len());
        for ((new, old), full) in marked.iter().zip(&unmarked).zip(&expected) {
            // A deleted file leaves its requests as they are.
            let source = if new.0.contains(":gone:") { old } else { full };
            assert_eq!(new, source);
            assert_eq!((&new.0, new.2), (&old.0, old.2));
        }
        // Rollups and read models follow the new key.
        for table in ["daily_rollups", "read_hours"] {
            let totals = |sql: &str| -> StoreResult<Vec<(String, u64)>> {
                Ok(store
                    .conn
                    .prepare(sql)?
                    .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            };
            assert_eq!(
                totals(&format!(
                    "SELECT model, SUM(requests) FROM {table} GROUP BY 1 HAVING SUM(requests) > 0 ORDER BY 1"
                ))?,
                totals("SELECT model, COUNT(*) FROM events GROUP BY 1 ORDER BY 1")?,
                "{table}"
            );
        }
        let dirty: u64 = store.conn.query_row(
            "SELECT COUNT(*) FROM sync_dirty WHERE kind = 'day' AND c LIKE '% [Fast?]'",
            [],
            |row| row.get(0),
        )?;
        assert!(dirty > 0);
        // Nothing is left to read, and new lines continue with the setting.
        assert_eq!(sync_live_source(&mut store, &source)?.files_changed, 0);
        assert!(prepare_replays(&mut store, Harness::Codex, versions)?.is_empty());
        assert_eq!(rows(&store)?, marked);
        Ok(())
    }

    #[test]
    fn tier_replay_marks_oh_my_pi_requests_and_keeps_the_setting() -> StoreResult<()> {
        use tokencup_collector::omp::OmpSource;
        use tokencup_model::ServiceTier;
        const TIERS: &str = include_str!("../../../../fixtures/omp/service-tiers.jsonl");
        let root = tempfile::tempdir()?;
        let path = root.path().join("session.jsonl");
        // End while Fast is the setting.
        let text = TIERS.split_inclusive('\n').take(5).collect::<String>();
        std::fs::write(&path, &text)?;
        let source = OmpSource::new(root.path());
        let mut store = Store::open_in_memory()?;
        let versions = tokencup_collector::replay_versions(Harness::Omp);
        assert!(prepare_replays(&mut store, Harness::Omp, versions)?.is_empty());
        assert!(sync_live_source(&mut store, &source)?.errors.is_empty());
        let models = |store: &Store| -> StoreResult<Vec<String>> {
            Ok(store
                .conn
                .prepare("SELECT model FROM events ORDER BY ts_ms")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        };
        let expected = models(&store)?;
        assert_eq!(expected, ["gpt-demo", "gpt-demo [Fast?]"]);

        // The rows and the checkpoint of a build that ignored tiers.
        struct Unmarked<'a>(&'a mut Store);
        impl UsageSink for Unmarked<'_> {
            fn get_cursor(&self, _: &str) -> ModelResult<Option<FileCursor>> {
                Ok(None)
            }
            fn set_cursor(&mut self, _: FileCursor) -> ModelResult<()> {
                Ok(())
            }
            fn upsert_session(&mut self, _: SessionMeta) -> ModelResult<()> {
                Ok(())
            }
            fn insert_events(&mut self, mut events: Vec<UsageEvent>) -> ModelResult<usize> {
                for event in &mut events {
                    event.model = ServiceTier::base_key(&event.model);
                }
                self.0.insert_events(events)
            }
        }
        assert!(source.sync(&mut Unmarked(&mut store)).errors.is_empty());
        store.conn.execute_batch(
            "DELETE FROM kv WHERE key = 'sync.parser.usage.omp';
             UPDATE cursors SET parser_state = json_remove(parser_state, '$.tiers')
             WHERE key GLOB 'omp:*';",
        )?;
        assert_eq!(models(&store)?, ["gpt-demo", "gpt-demo"]);
        let jobs = prepare_replays(&mut store, Harness::Omp, versions)?;
        assert_eq!(
            jobs,
            [ReplayJob::Scoped(ReplayScope::Usage, versions.usage)]
        );
        let (report, _) = ReadControl::default().run(|| run_replay(&mut store, &source, jobs[0]));
        assert!(!report?.pending);
        assert_eq!(models(&store)?, expected);

        // New lines continue with the setting.
        let next = r#"{"type":"message","id":"next","timestamp":"2026-11-26T10:01:00Z","message":{"role":"assistant","model":"gpt-demo","usage":{"input":10,"output":5}}}"#;
        std::fs::write(&path, format!("{text}{next}\n"))?;
        assert!(sync_live_source(&mut store, &source)?.errors.is_empty());
        assert_eq!(models(&store)?[2], "gpt-demo [Fast?]");
        Ok(())
    }

    /// Model, requests and tokens.
    type ModelTotals = Vec<(String, i64, i64)>;

    /// Totals by model from the detail rows and from the rollups.
    fn totals(store: &Store) -> StoreResult<(ModelTotals, ModelTotals)> {
        let read = |sql: &str| -> StoreResult<ModelTotals> {
            Ok(store
                .conn
                .prepare(sql)?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?)
        };
        Ok((
            read("SELECT model, COUNT(*), SUM(input + output) FROM events GROUP BY model ORDER BY model")?,
            read(
                "SELECT model, SUM(requests), SUM(input + output) FROM daily_rollups
                 GROUP BY model ORDER BY model",
            )?,
        ))
    }

    fn leftovers(store: &Store) -> StoreResult<i64> {
        Ok(store.conn.query_row(
            "SELECT (SELECT COUNT(*) FROM cursors WHERE key GLOB 'sync.replay.*')
                  + (SELECT COUNT(*) FROM kv WHERE key GLOB 'sync.replay.*')",
            [],
            |row| row.get(0),
        )?)
    }

    /// 0.1.2 stored an Oh My Pi response that the log repeats twice. The 0.1.3 replay
    /// removes the second row, keeps rows of sessions it did not read and rows that
    /// arrived after the update, and resumes after an interruption.
    #[test]
    fn usage_replay_removes_a_repeated_oh_my_pi_response_already_stored() -> StoreResult<()> {
        use tokencup_collector::omp::OmpSource;
        const LOG: &str = include_str!("../../../../fixtures/omp/repeated-response.jsonl");
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("session.jsonl"), LOG)?;
        let source = OmpSource::new(root.path());
        let mut store = Store::open_in_memory()?;
        let versions = tokencup_collector::replay_versions(Harness::Omp);
        assert!(prepare_replays(&mut store, Harness::Omp, versions)?.is_empty());
        assert!(sync_live_source(&mut store, &source)?.errors.is_empty());
        let expected = totals(&store)?;
        assert_eq!(expected.0, [("demo-model".to_owned(), 2, 260)]);
        assert_eq!(expected.0, expected.1);

        // What 0.1.2 stored: the repeat as its own row, and a session whose log is gone.
        let first =
            store
                .conn
                .query_row("SELECT id FROM events ORDER BY ts_ms LIMIT 1", [], |row| {
                    row.get::<_, String>(0)
                })?;
        let mut repeat = None;
        let mut gone = None;
        struct Capture<'a>(
            &'a mut Option<UsageEvent>,
            &'a mut Option<UsageEvent>,
            &'a str,
        );
        impl UsageSink for Capture<'_> {
            fn get_cursor(&self, _: &str) -> ModelResult<Option<FileCursor>> {
                Ok(None)
            }
            fn set_cursor(&mut self, _: FileCursor) -> ModelResult<()> {
                Ok(())
            }
            fn upsert_session(&mut self, _: SessionMeta) -> ModelResult<()> {
                Ok(())
            }
            fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
                if let Some(event) = events.into_iter().find(|event| event.id == self.2) {
                    let mut copy = event.clone();
                    copy.id = event.id.replace(":a1", ":a2");
                    copy.ts_ms += 7;
                    *self.0 = Some(copy);
                    let mut other = event;
                    other.id = "omp:assistant:1:gone".into();
                    other.session_id = "omp-gone".into();
                    *self.1 = Some(other);
                }
                Ok(0)
            }
        }
        assert!(source
            .sync(&mut Capture(&mut repeat, &mut gone, &first))
            .errors
            .is_empty());
        let (Some(repeat), Some(gone)) = (repeat, gone) else {
            panic!("no first response");
        };
        let mut late = repeat.clone();
        late.id = "omp:assistant:late:a9".into();
        late.ts_ms = super::super::epoch_ms() + 3_600_000;
        assert_eq!(store.insert_events(vec![repeat, gone, late]).ok(), Some(3));
        store
            .conn
            .execute("DELETE FROM kv WHERE key = 'sync.parser.usage.omp'", [])?;
        let stored = totals(&store)?;
        assert_eq!(stored.0, [("demo-model".to_owned(), 5, 620)]);
        assert_eq!(stored.0, stored.1);

        let jobs = prepare_replays(&mut store, Harness::Omp, versions)?;
        assert_eq!(
            jobs,
            [ReplayJob::Scoped(ReplayScope::Usage, versions.usage)]
        );
        // Interrupted after reading the log: the next pass reads nothing again and
        // still knows which rows the log produced.
        struct InterruptAfter<'a>(&'a OmpSource, ReadControl);
        impl UsageSource for InterruptAfter<'_> {
            fn harness(&self) -> Harness {
                Harness::Omp
            }
            fn watch_roots(&self) -> Vec<PathBuf> {
                self.0.watch_roots()
            }
            fn sync(&self, sink: &mut dyn UsageSink) -> SyncStats {
                let stats = self.0.sync(sink);
                self.1.interrupt();
                stats
            }
        }
        let control = ReadControl::default();
        let interrupted = InterruptAfter(&source, control.clone());
        let (report, _) = control.run(|| run_replay(&mut store, &interrupted, jobs[0]));
        assert!(report?.pending);
        assert_eq!(totals(&store)?.0, stored.0);
        let (report, _) = ReadControl::default().run(|| run_replay(&mut store, &source, jobs[0]));
        assert!(!report?.pending);
        // Counted once: the repeat is gone; the other session and the late row stay.
        let after = totals(&store)?;
        assert_eq!(after.0, [("demo-model".to_owned(), 4, 500)]);
        assert_eq!(after.0, after.1);
        let ids: BTreeSet<String> = store
            .conn
            .prepare("SELECT id FROM events")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert!(!ids.iter().any(|id| id.ends_with(":a2")), "{ids:?}");
        assert!(ids.contains("omp:assistant:1:gone") && ids.contains("omp:assistant:late:a9"));
        assert_eq!(leftovers(&store)?, 0);
        Ok(())
    }

    /// 0.1.2 stored Kimi Code requests under the model alias. The replay moves them, and
    /// their rollups, to the provider model.
    #[test]
    fn usage_replay_gives_stored_kimi_requests_the_provider_model() -> StoreResult<()> {
        use tokencup_collector::kimi::KimiSource;
        let home = tempfile::tempdir()?;
        let wire = home.path().join("sessions/ws/steps/agents/main/wire.jsonl");
        std::fs::create_dir_all(wire.parent().unwrap_or(home.path()))?;
        std::fs::write(
            &wire,
            include_str!("../../../../fixtures/kimi/model-steps.jsonl"),
        )?;
        let source = KimiSource::new(home.path());
        let mut store = Store::open_in_memory()?;
        let versions = tokencup_collector::replay_versions(Harness::Kimi);
        assert!(prepare_replays(&mut store, Harness::Kimi, versions)?.is_empty());

        // The rows of a build that kept the alias.
        struct Aliased<'a>(&'a mut Store);
        impl UsageSink for Aliased<'_> {
            fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
                self.0.get_cursor(key)
            }
            fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()> {
                self.0.set_cursor(cursor)
            }
            fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()> {
                self.0.upsert_session(session)
            }
            fn insert_events(&mut self, mut events: Vec<UsageEvent>) -> ModelResult<usize> {
                for event in &mut events {
                    event.model = "__kimi_env_model__".into();
                }
                self.0.insert_events(events)
            }
        }
        assert!(source.sync(&mut Aliased(&mut store)).errors.is_empty());
        store
            .conn
            .execute("DELETE FROM kv WHERE key = 'sync.parser.usage.kimi'", [])?;
        let stored = totals(&store)?;
        assert_eq!(stored.0.len(), 1);
        assert_eq!(stored.0[0].0, "__kimi_env_model__");
        assert_eq!(stored.0, stored.1);

        let jobs = prepare_replays(&mut store, Harness::Kimi, versions)?;
        assert_eq!(jobs, [ReplayJob::Scoped(ReplayScope::Usage, 1)]);
        assert_eq!(store.wrapped_usage_replay_revision()?, 0);
        let (report, _) = ReadControl::default().run(|| run_replay(&mut store, &source, jobs[0]));
        let report = report?;
        assert!(!report.pending && report.changed);
        let after = totals(&store)?;
        assert_eq!(
            after.0,
            [(
                "demo-provider-model".to_owned(),
                stored.0[0].1,
                stored.0[0].2
            )]
        );
        assert_eq!(after.0, after.1);
        assert_eq!(leftovers(&store)?, 0);
        // The year in review is built again.
        assert_eq!(store.wrapped_usage_replay_revision()?, 1);
        Ok(())
    }

    /// 0.1.3 stored ZCode subagent requests under the child session and made a session
    /// row for it. The replay moves them to the parent and drops the empty child row.
    #[test]
    fn usage_replay_moves_zcode_subagent_requests_to_the_parent() -> StoreResult<()> {
        use tokencup_collector::zcode::ZCodeSource;
        fn meta(harness: Harness, id: &str) -> SessionMeta {
            SessionMeta {
                harness,
                session_id: id.into(),
                cwd: None,
                project_id: None,
                git_branch: None,
                title: None,
                started_ms: 1_700_000_000_000,
                last_active_ms: 1_700_000_000_000,
                source_path: None,
            }
        }
        let home = tempfile::tempdir()?;
        let database = home.path().join("cli/db/db.sqlite");
        std::fs::create_dir_all(database.parent().unwrap_or(home.path()))?;
        rusqlite::Connection::open(&database)?
            .execute_batch(include_str!("../../../../fixtures/zcode/usage.sql"))?;
        let source = ZCodeSource::new(home.path());
        let mut store = Store::open_in_memory()?;
        let versions = tokencup_collector::replay_versions(Harness::Zcode);
        assert!(prepare_replays(&mut store, Harness::Zcode, versions)?.is_empty());

        // The rows of a build that kept the child session.
        struct Child<'a>(&'a mut Store);
        impl UsageSink for Child<'_> {
            fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
                self.0.get_cursor(key)
            }
            fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()> {
                self.0.set_cursor(cursor)
            }
            fn upsert_session(&mut self, session: SessionMeta) -> ModelResult<()> {
                self.0.upsert_session(session)
            }
            fn insert_events(&mut self, mut events: Vec<UsageEvent>) -> ModelResult<usize> {
                for event in &mut events {
                    if event.is_subagent && event.session_id == "s1" {
                        event.session_id = "s2".into();
                        event.cwd = None;
                        self.0.upsert_session(SessionMeta {
                            title: Some("Worker".into()),
                            ..meta(Harness::Zcode, "s2")
                        })?;
                    }
                }
                self.0.insert_events(events)
            }
        }
        assert!(source.sync(&mut Child(&mut store)).errors.is_empty());
        // A rated session without requests and another tool's empty session stay.
        store.write_session(meta(Harness::Zcode, "rated"))?;
        store.conn.execute(
            "UPDATE sessions SET rating = 1 WHERE session_id = 'rated'",
            [],
        )?;
        store.write_session(meta(Harness::Kimi, "other"))?;
        store
            .conn
            .execute("DELETE FROM kv WHERE key = 'sync.parser.usage.zcode'", [])?;
        let session_of = |store: &Store, id: &str| -> StoreResult<String> {
            Ok(store
                .conn
                .query_row("SELECT session_id FROM events WHERE id = ?", [id], |row| {
                    row.get(0)
                })?)
        };
        let sessions = |store: &Store| -> StoreResult<Vec<String>> {
            let mut query = store
                .conn
                .prepare("SELECT harness || ':' || session_id FROM sessions ORDER BY 1")?;
            let rows = query.query_map([], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        assert_eq!(session_of(&store, "zcode:error")?, "s2");
        assert!(sessions(&store)?.contains(&"zcode:s2".to_owned()));
        let before = totals(&store)?;

        let jobs = prepare_replays(&mut store, Harness::Zcode, versions)?;
        assert_eq!(jobs, [ReplayJob::Scoped(ReplayScope::Usage, 1)]);
        let (report, _) = ReadControl::default().run(|| run_replay(&mut store, &source, jobs[0]));
        let report = report?;
        assert!(!report.pending && report.changed);
        assert_eq!(session_of(&store, "zcode:error")?, "s1");
        assert_eq!(
            sessions(&store)?,
            [
                "kimi:other",
                "zcode:rated",
                "zcode:request:nil",
                "zcode:s1",
                "zcode:s3"
            ]
        );
        let after = totals(&store)?;
        assert_eq!(after.0, before.0);
        assert_eq!(after.0, after.1);
        let child_rollups: i64 = store.conn.query_row(
            "SELECT COUNT(*) FROM rollup_sessions WHERE harness = 'zcode' AND session_id = 's2'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(child_rollups, 0);
        assert_eq!(leftovers(&store)?, 0);
        Ok(())
    }
}
