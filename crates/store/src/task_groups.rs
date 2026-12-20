use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use chrono::{Offset, Utc};
use rusqlite::{named_params, params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use tokencup_collector::codex::{
    inspect_rollout_lineage_verified, merge_effort_csv, read_state_db_lineages,
    VerifiedRolloutLineage,
};
use tokencup_model::{
    EventAgentAttribution, Harness, ProjectActivityBucket, ProjectHarnessCount, ProjectLongestItem,
    ProjectTaskStats, ServiceTier, SessionAgentBreakdown, SessionKind, SessionLineage, SessionMeta,
    SessionQuery, SessionSort, SpawnClaim, TimeRange, TokenCounts,
};

use crate::sync::{thread_cpu_time, SharedReplayBudget};
use crate::{
    decode_json, events, heavy_reads, projects, read_harness, rollups::read_tokens, SessionRow,
    Store, StoreResult, SyncStorage, UsageFilter, UsagePeriod, UNKNOWN_PROJECT,
};

mod ranking;

pub const CODEX_LINEAGE_BACKFILL_KEY: &str = "upgrade.codex_lineage_v27";
const DEFAULT_BACKFILL_BATCH_SIZE: usize = 16;
const STATE_DB_WRITE_BATCH_SIZE: usize = 64;
const SUBTREE_CLOSURE_MAX_KEYS: usize = 2_048;

type SessionAgentBreakdownResult = (Vec<SessionAgentBreakdown>, Option<Vec<String>>);

pub(crate) type ScopedBreakdownFilter<'a> =
    (Option<&'a [UsagePeriod]>, &'a [String], UsageFilter<'a>);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageBackfillProgress {
    pub after_session_id: String,
    #[serde(default)]
    pub state_db_done: bool,
    pub done: bool,
    #[serde(default)]
    pub scanned: u64,
    #[serde(default)]
    pub updated: u64,
    #[serde(default)]
    pub skipped_invalid_path: u64,
    #[serde(default)]
    pub skipped_missing: u64,
    #[serde(default)]
    pub skipped_id_mismatch: u64,
    #[serde(default)]
    pub batches_committed: u64,
    #[serde(default)]
    pub wall_ms: u64,
    #[serde(default)]
    pub cpu_ms: u64,
}

pub struct LineageBackfillOptions<'a> {
    pub batch_size: usize,
    pub max_sessions: usize,
    pub throttle: bool,
    pub core_divisor: u32,
    pub pause: Option<&'a AtomicBool>,
}

impl Default for LineageBackfillOptions<'_> {
    fn default() -> Self {
        Self {
            batch_size: DEFAULT_BACKFILL_BATCH_SIZE,
            max_sessions: usize::MAX,
            throttle: true,
            core_divisor: 64,
            pause: None,
        }
    }
}

impl LineageBackfillOptions<'_> {
    fn is_paused(&self) -> bool {
        self.pause.is_some_and(|flag| flag.load(Ordering::Acquire))
            || tokencup_collector::common::interrupt_requested()
    }
}

#[derive(Debug, Clone, Default)]
pub struct LineageBackfillStepReport {
    pub pending: bool,
    pub changed: bool,
    pub scanned_in_pass: usize,
    pub updated_in_pass: usize,
    pub max_write_lock: Duration,
    pub total_write_lock: Duration,
    pub wall: Duration,
    pub cpu: Duration,
    pub progress: LineageBackfillProgress,
}

#[derive(Clone)]
pub(crate) struct CandidateNode {
    pub row: SessionRow,
    pub active_in_range: bool,
    pub extra_search_match: bool,
}

/// Queue asynchronous Codex lineage backfill during v26 -> v27 schema migration
/// using purely in-database SQL (zero disk file reads inside the migration transaction).
pub(crate) fn enqueue_codex_lineage_backfill(tx: &Connection) -> StoreResult<()> {
    let has_codex: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE harness = 'codex')",
        [],
        |row| row.get(0),
    )?;
    if has_codex {
        let state = LineageBackfillProgress::default();
        crate::write_kv(tx, CODEX_LINEAGE_BACKFILL_KEY, &state)?;
    }
    Ok(())
}

pub(crate) fn upsert_session_lineage_conn(
    conn: &Connection,
    harness: Harness,
    session_id: &str,
    lineage: &SessionLineage,
) -> StoreResult<()> {
    if lineage.is_empty() {
        return Ok(());
    }
    let parent = lineage
        .parent_session_id
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != session_id);
    let parent_call = lineage
        .parent_call_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let role = lineage
        .agent_role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let path = lineage
        .agent_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let kind = lineage.session_kind.map(SessionKind::as_str);
    let effort = lineage
        .effort
        .as_deref()
        .and_then(|e| merge_effort_csv(None, Some(e)));
    if parent.is_none()
        && parent_call.is_none()
        && role.is_none()
        && path.is_none()
        && kind.is_none()
        && effort.is_none()
    {
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO session_lineages (harness, session_id, parent_session_id, parent_call_id, agent_role, agent_path, session_kind, effort)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (harness, session_id) DO UPDATE SET
           parent_session_id = COALESCE(excluded.parent_session_id, session_lineages.parent_session_id),
           parent_call_id = COALESCE(excluded.parent_call_id, session_lineages.parent_call_id),
           agent_role = COALESCE(excluded.agent_role, session_lineages.agent_role),
           agent_path = COALESCE(excluded.agent_path, session_lineages.agent_path),
           session_kind = CASE
               WHEN excluded.session_kind IN ('guardian', 'subagent') THEN excluded.session_kind
               ELSE COALESCE(session_lineages.session_kind, excluded.session_kind)
           END,
           effort = tokencup_merge_efforts(session_lineages.effort, excluded.effort)",
    )?
    .execute(params![
        harness.as_str(),
        session_id,
        parent,
        parent_call,
        role,
        path,
        kind,
        effort
    ])?;
    Ok(())
}

/// Run a pausable, CPU-throttled, resumable background pass of Codex lineage backfill
/// outside of schema migration transactions.
pub fn run_codex_lineage_backfill_pass(
    storage: &mut impl SyncStorage,
    allowed_homes: &[PathBuf],
    options: LineageBackfillOptions<'_>,
) -> StoreResult<LineageBackfillStepReport> {
    let pass_started = Instant::now();
    let cpu_before = thread_cpu_time();

    let Some(mut progress) = storage
        .reader()
        .kv_get::<LineageBackfillProgress>(CODEX_LINEAGE_BACKFILL_KEY)?
    else {
        return Ok(LineageBackfillStepReport::default());
    };
    if progress.done {
        return Ok(LineageBackfillStepReport {
            progress,
            ..LineageBackfillStepReport::default()
        });
    }
    if options.is_paused() || options.max_sessions == 0 {
        return Ok(LineageBackfillStepReport {
            pending: true,
            progress,
            ..LineageBackfillStepReport::default()
        });
    }

    let divisor = options.core_divisor.max(1);
    let Some(mut budget) = SharedReplayBudget::start(options.throttle, divisor) else {
        return Ok(LineageBackfillStepReport {
            pending: true,
            progress,
            ..LineageBackfillStepReport::default()
        });
    };

    let mut max_write_lock = Duration::ZERO;
    let mut total_write_lock = Duration::ZERO;
    let mut scanned_in_pass = 0_usize;
    let mut updated_in_pass = 0_usize;
    let mut changed = false;
    let mut prev_wall_ms = 0_u64;
    let mut prev_cpu_ms = 0_u64;
    let record_timing = |prog: &mut LineageBackfillProgress, prev_w: &mut u64, prev_c: &mut u64| {
        let now_w = pass_started.elapsed().as_millis() as u64;
        let delta_w = now_w.saturating_sub(*prev_w);
        *prev_w = now_w;
        prog.wall_ms = prog.wall_ms.saturating_add(delta_w);

        let now_c = cpu_before
            .zip(thread_cpu_time())
            .map_or(0_u64, |(a, b)| b.saturating_sub(a).as_millis() as u64);
        let delta_c = now_c.saturating_sub(*prev_c);
        *prev_c = now_c;
        prog.cpu_ms = prog.cpu_ms.saturating_add(delta_c);
    };

    // Step 0: Once per upgrade, inspect closed/admitted `state_*.sqlite` inside allowed Codex homes
    // in read-only mode (`tokencup_sqlite_ro`) outside any write lock, then commit matching
    // existing sessions in short micro-batches.
    if !progress.state_db_done && !options.is_paused() {
        let mut merged_db: HashMap<String, SessionLineage> = HashMap::new();
        for home in allowed_homes {
            if options.is_paused() {
                break;
            }
            if let Ok(entries) = read_state_db_lineages(home) {
                for (sid, lin) in entries {
                    let slot = merged_db.entry(sid).or_default();
                    if slot.parent_session_id.is_none() {
                        slot.parent_session_id = lin.parent_session_id;
                    }
                    if slot.agent_role.is_none() {
                        slot.agent_role = lin.agent_role;
                    }
                    if slot.agent_path.is_none() {
                        slot.agent_path = lin.agent_path;
                    }
                    if slot.session_kind.is_none() {
                        slot.session_kind = lin.session_kind;
                    }
                    slot.effort = merge_effort_csv(slot.effort.as_deref(), lin.effort.as_deref());
                }
            }
        }

        if !options.is_paused() {
            let mut valid_pairs: Vec<(String, SessionLineage)> = Vec::new();
            if !merged_db.is_empty() {
                let reader = storage.reader();
                let mut exists_stmt = reader.conn.prepare_cached(
                    "SELECT 1 FROM sessions WHERE harness = 'codex' AND session_id = ?1",
                )?;
                let mut keys: Vec<String> = merged_db.keys().cloned().collect();
                keys.sort_unstable();
                for sid in keys {
                    let exists = exists_stmt
                        .query_row([sid.as_str()], |_| Ok(true))
                        .optional()?
                        .unwrap_or(false);
                    if exists {
                        if let Some(lin) = merged_db.remove(&sid) {
                            valid_pairs.push((sid, lin));
                        }
                    }
                }
            }

            let mut all_chunks_written = true;
            for chunk in valid_pairs.chunks(STATE_DB_WRITE_BATCH_SIZE) {
                if options.is_paused() {
                    all_chunks_written = false;
                    break;
                }
                let lock_t0 = Instant::now();
                storage.write(|store| -> StoreResult<()> {
                    let tx = store
                        .conn
                        .transaction_with_behavior(TransactionBehavior::Immediate)?;
                    for (sid, lin) in chunk {
                        upsert_session_lineage_conn(&tx, Harness::Codex, sid, lin)?;
                    }
                    tx.commit()?;
                    Ok(())
                })?;
                let lock_dur = lock_t0.elapsed();
                max_write_lock = max_write_lock.max(lock_dur);
                total_write_lock += lock_dur;
                changed = true;
                budget.pace();
            }

            if all_chunks_written && !options.is_paused() {
                progress.state_db_done = true;
                let lock_t0 = Instant::now();
                storage.write(|store| store.kv_set(CODEX_LINEAGE_BACKFILL_KEY, &progress))?;
                let lock_dur = lock_t0.elapsed();
                max_write_lock = max_write_lock.max(lock_dur);
                total_write_lock += lock_dur;
            }
        }
    }

    let batch_cap = options.batch_size.max(1);
    while !progress.done && !options.is_paused() && scanned_in_pass < options.max_sessions {
        let remaining_allowance = options.max_sessions - scanned_in_pass;
        let fetch_limit = batch_cap.min(remaining_allowance);

        let batch: Vec<(String, Option<String>, bool)> = {
            let reader = storage.reader();
            let mut stmt = reader.conn.prepare_cached(
                "SELECT s.session_id, s.source_path,
                        (l.parent_session_id IS NOT NULL AND l.effort IS NOT NULL)
                 FROM sessions s
                 LEFT JOIN session_lineages l
                   ON l.harness = s.harness AND l.session_id = s.session_id
                 WHERE s.harness = 'codex' AND s.session_id > ?1
                 ORDER BY s.session_id ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(
                params![progress.after_session_id, fetch_limit as i64],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            rows.collect::<rusqlite::Result<_>>()?
        };

        if batch.is_empty() {
            progress.done = true;
            record_timing(&mut progress, &mut prev_wall_ms, &mut prev_cpu_ms);
            let lock_t0 = Instant::now();
            storage.write(|store| store.kv_set(CODEX_LINEAGE_BACKFILL_KEY, &progress))?;
            let lock_dur = lock_t0.elapsed();
            max_write_lock = max_write_lock.max(lock_dur);
            total_write_lock += lock_dur;
            break;
        }

        let fetched_len = batch.len();
        let mut completed_in_batch = 0_usize;
        let mut last_id: Option<String> = None;
        let mut writes: Vec<(String, SessionLineage)> = Vec::with_capacity(fetched_len);

        // Read and verify rollout headers strictly outside any SQLite write transaction.
        for (session_id, source_path, already_complete) in batch {
            if options.is_paused() {
                break;
            }
            completed_in_batch += 1;
            scanned_in_pass += 1;
            progress.scanned += 1;

            if !already_complete {
                match source_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    None => {
                        progress.skipped_missing += 1;
                    }
                    Some(raw_path) => match inspect_rollout_lineage_verified(
                        Path::new(raw_path),
                        allowed_homes,
                        &session_id,
                    ) {
                        VerifiedRolloutLineage::Matched(lin) => {
                            if !lin.is_empty() {
                                writes.push((session_id.clone(), lin));
                                progress.updated += 1;
                                updated_in_pass += 1;
                            }
                        }
                        VerifiedRolloutLineage::SkippedOutsideAllowedDir => {
                            progress.skipped_invalid_path += 1;
                        }
                        VerifiedRolloutLineage::SkippedMissingFile => {
                            progress.skipped_missing += 1;
                        }
                        VerifiedRolloutLineage::SkippedMissingSessionId
                        | VerifiedRolloutLineage::SkippedSessionIdMismatch { .. } => {
                            progress.skipped_id_mismatch += 1;
                        }
                    },
                }
            }
            last_id = Some(session_id);
            budget.checkpoint();
        }

        if let Some(cursor_id) = last_id {
            progress.after_session_id = cursor_id;
            progress.batches_committed += 1;
            if completed_in_batch == fetched_len
                && fetched_len < fetch_limit
                && !options.is_paused()
            {
                progress.done = true;
            }
            record_timing(&mut progress, &mut prev_wall_ms, &mut prev_cpu_ms);
            let batch_changed = !writes.is_empty();
            let lock_t0 = Instant::now();
            storage.write(|store| -> StoreResult<()> {
                let tx = store
                    .conn
                    .transaction_with_behavior(TransactionBehavior::Immediate)?;
                for (sid, lin) in &writes {
                    upsert_session_lineage_conn(&tx, Harness::Codex, sid, lin)?;
                }
                crate::write_kv(&tx, CODEX_LINEAGE_BACKFILL_KEY, &progress)?;
                tx.commit()?;
                Ok(())
            })?;
            let lock_dur = lock_t0.elapsed();
            max_write_lock = max_write_lock.max(lock_dur);
            total_write_lock += lock_dur;
            changed |= batch_changed;
            budget.pace();
        } else {
            break;
        }
    }

    let wall = pass_started.elapsed();
    let cpu = cpu_before
        .zip(thread_cpu_time())
        .map_or(wall, |(a, b)| b.saturating_sub(a));

    Ok(LineageBackfillStepReport {
        pending: !progress.done,
        changed,
        scanned_in_pass,
        updated_in_pass,
        max_write_lock,
        total_write_lock,
        wall,
        cpu,
        progress,
    })
}

fn split_efforts(csv: Option<String>) -> Vec<String> {
    let Some(raw) = csv else {
        return Vec::new();
    };
    let mut out: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Whether `search` (already trimmed & lowercased) only contains characters whose
/// Unicode case-folding equals SQLite's built-in ASCII `lower()` (true for all ASCII
/// and all caseless scripts such as CJK).
fn is_caseless_search(search: &str) -> bool {
    search.chars().all(|c| {
        !c.is_alphabetic()
            || (c.to_lowercase().eq(std::iter::once(c)) && c.to_uppercase().eq(std::iter::once(c)))
    })
}

fn can_use_ascii_lower(search: &str) -> bool {
    search.chars().all(|c| {
        c.is_ascii()
            || !c.is_alphabetic()
            || (c.to_lowercase().eq(std::iter::once(c)) && c.to_uppercase().eq(std::iter::once(c)))
    })
}

fn escape_sqlite_like(search: &str) -> String {
    let mut out = String::with_capacity(search.len() + 4);
    out.push('%');
    for ch in search.chars() {
        if matches!(ch, '%' | '_' | '!') {
            out.push('!');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

/// `capture::effort` only ever stores short ASCII effort keywords or `<digits>[k]`.
/// Non-ASCII queries (e.g. CJK) or strings with spaces/punctuation can never match `events.effort`.
pub(crate) fn is_possible_effort_query(search: &str) -> bool {
    const KNOWN_EFFORTS: &[&str] = &[
        "none",
        "off",
        "minimal",
        "low",
        "medium",
        "high",
        "xhigh",
        "extra_high",
        "max",
        "maximum",
        "auto",
        "adaptive",
        "enabled",
        "disabled",
        "thinking",
    ];
    if search.is_empty() || !search.is_ascii() {
        return false;
    }
    KNOWN_EFFORTS.iter().any(|kw| kw.contains(search))
        || search.bytes().all(|b| b.is_ascii_digit() || b == b'k')
}

fn is_possible_session_kind_query(search: &str) -> bool {
    const KNOWN_KINDS: &[&str] = &["main", "subagent", "guardian"];
    !search.is_empty() && search.is_ascii() && KNOWN_KINDS.iter().any(|kw| kw.contains(search))
}

type LoadedCandidates = (Vec<CandidateNode>, HashSet<(Harness, String)>);

enum SearchPlan {
    Exact(LoadedCandidates),
    Window,
    // Count only complete candidate sets, never a prefix cut off by a limit.
    WindowWithHits(usize),
}

type SpawnClaimMap = HashMap<(Harness, String, String), String>;

#[derive(Default, Clone)]
struct StreamingUsageAcc {
    has_rows: bool,
    first_ms: Option<i64>,
    last_ms: Option<i64>,
    event_project_id: Option<String>,
    cost_usd: f64,
    tokens: TokenCounts,
    requests: u64,
    tool_calls: u64,
    estimated_cost_usd: f64,
    unpriced_requests: u64,
    models: Vec<String>,
    efforts: Vec<String>,
}

pub(crate) fn write_event_agents_conn(
    conn: &rusqlite::Connection,
    harness: Harness,
    session_id: &str,
    entries: &[EventAgentAttribution],
) -> StoreResult<()> {
    let session_id = session_id.trim();
    if session_id.is_empty() || entries.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "INSERT INTO event_agents (event_id, harness, session_id, agent_id, parent_agent_id, agent_role, agent_path)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (event_id) DO UPDATE SET
           harness = excluded.harness,
           session_id = excluded.session_id,
           agent_id = excluded.agent_id,
           parent_agent_id = COALESCE(excluded.parent_agent_id, event_agents.parent_agent_id),
           agent_role = COALESCE(excluded.agent_role, event_agents.agent_role),
           agent_path = COALESCE(excluded.agent_path, event_agents.agent_path)",
    )?;
    let mut collapsed_agents = BTreeSet::new();
    for entry in entries {
        let event_id = entry.event_id.trim();
        let agent_id = entry.agent_id.trim();
        if event_id.is_empty() || agent_id.is_empty() {
            continue;
        }
        if agent_id != session_id && agent_id != "main" {
            collapsed_agents.insert(agent_id);
        }
        let parent_agent_id = entry
            .parent_agent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != agent_id);
        let agent_role = entry
            .agent_role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let agent_path = entry
            .agent_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        stmt.execute(params![
            event_id,
            harness.as_str(),
            session_id,
            agent_id,
            parent_agent_id,
            agent_role,
            agent_path,
        ])?;
    }
    if !collapsed_agents.is_empty() {
        let mut cleanup = conn.prepare_cached(
            "DELETE FROM sessions
             WHERE harness = ?1 AND session_id = ?2
               AND NOT EXISTS (
                   SELECT 1 FROM events WHERE harness = ?1 AND session_id = ?2
               )",
        )?;
        for agent_id in collapsed_agents {
            cleanup.execute(params![harness.as_str(), agent_id])?;
        }
    }
    Ok(())
}

pub(crate) fn write_spawn_claims_conn(
    conn: &rusqlite::Connection,
    harness: Harness,
    parent_session_id: &str,
    claims: &[SpawnClaim],
) -> StoreResult<()> {
    let parent_id = parent_session_id.trim();
    if parent_id.is_empty() || claims.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare_cached(
        "INSERT INTO session_spawn_claims (harness, parent_session_id, call_id, child_session_id)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (harness, parent_session_id, call_id) DO UPDATE SET
           child_session_id = excluded.child_session_id",
    )?;
    for claim in claims {
        let call_id = claim.call_id.trim();
        let child_id = claim.child_session_id.trim();
        if call_id.is_empty() || child_id.is_empty() {
            continue;
        }
        stmt.execute(params![harness.as_str(), parent_id, call_id, child_id])?;
    }
    Ok(())
}

impl Store {
    pub fn codex_lineage_backfill_pending(&self) -> StoreResult<bool> {
        Ok(self
            .kv_get::<LineageBackfillProgress>(CODEX_LINEAGE_BACKFILL_KEY)?
            .is_some_and(|p| !p.done))
    }

    pub fn codex_lineage_backfill_progress(&self) -> StoreResult<Option<LineageBackfillProgress>> {
        self.kv_get::<LineageBackfillProgress>(CODEX_LINEAGE_BACKFILL_KEY)
    }

    pub(crate) fn write_session_lineage(
        &mut self,
        harness: Harness,
        session_id: &str,
        lineage: SessionLineage,
    ) -> StoreResult<()> {
        upsert_session_lineage_conn(&self.conn, harness, session_id, &lineage)
    }

    pub(crate) fn write_event_agents(
        &mut self,
        harness: Harness,
        session_id: &str,
        entries: &[EventAgentAttribution],
    ) -> StoreResult<()> {
        write_event_agents_conn(&self.conn, harness, session_id, entries)
    }

    pub(crate) fn write_spawn_claims(
        &mut self,
        harness: Harness,
        parent_session_id: &str,
        claims: &[SpawnClaim],
    ) -> StoreResult<()> {
        write_spawn_claims_conn(&self.conn, harness, parent_session_id, claims)
    }

    pub(crate) fn has_any_event_agents(&self) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM event_agents)")?
            .query_row([], |r| r.get(0))?)
    }

    fn has_any_spawn_claims(&self) -> StoreResult<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM session_spawn_claims)")?
            .query_row([], |r| r.get(0))?)
    }

    fn load_spawn_claims(&self) -> StoreResult<SpawnClaimMap> {
        if !self.has_any_spawn_claims()? {
            return Ok(HashMap::new());
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT harness, parent_session_id, call_id, child_session_id
             FROM session_spawn_claims",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                (
                    read_harness(r, 0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ),
                r.get::<_, String>(3)?,
            ))
        })?;
        let mut map = HashMap::new();
        for item in rows {
            let (k, v) = item?;
            map.insert(k, v);
        }
        Ok(map)
    }

    /// Find `(harness, session_id)` keys with an in-range reasoning effort matching `search`
    /// (already trimmed & lowercased). Uses `read_session_hours[_routes].efforts` for full hours
    /// (falling back to `events INDEXED BY events_session` only for pre-v28 NULL rows and partial
    /// boundary hours) plus `session_lineages.effort` ONLY for sessions that have no per-event
    /// `events.effort` anywhere in the database and are active in `[from_ms, to_ms]`.
    fn find_matching_effort_sessions(
        &self,
        harness: Option<Harness>,
        canonical_project: Option<&str>,
        search: &str,
        (from_ms, to_ms): (i64, i64),
        max_keys: Option<usize>,
    ) -> StoreResult<Option<HashSet<(Harness, String)>>> {
        let mut out = HashSet::new();
        if search.is_empty() || !is_possible_effort_query(search) {
            return Ok(Some(out));
        }
        let full_start = if from_ms == i64::MIN {
            i64::MIN
        } else {
            heavy_reads::hour_ceiling(from_ms)
        };
        let full_end = if to_ms == i64::MAX {
            i64::MAX
        } else {
            heavy_reads::hour_floor(to_ms.saturating_add(1))
        };
        let has_legacy_hours = self.has_legacy_session_hours()?;
        let has_edge_hours = from_ms < full_start || to_ms.saturating_add(1) > full_end;

        let mut e_stmt = self.conn.prepare_cached(
            "WITH edge(from_ms, to_ms) AS (
                 VALUES (:from_ms, MIN(:full_start - 1, :to_ms)),
                        (MAX(:full_start, :full_end), :to_ms)
             )
             SELECT DISTINCT harness, session_id FROM (
                 SELECT s.harness, s.session_id
                 FROM read_session_hours s
                 WHERE :has_legacy_hours != 0
                   AND s.hour_ms >= :full_start AND s.hour_ms < :full_end
                   AND (:harness IS NULL OR s.harness = :harness)
                   AND (:project_id IS NULL OR COALESCE(NULLIF(s.project_key, ''), '__unknown__') = :project_id)
                   AND ((s.efforts IS NOT NULL AND s.efforts != '' AND instr(lower(s.efforts), :search) > 0)
                        OR (s.efforts IS NULL AND EXISTS (
                            SELECT 1 FROM events e INDEXED BY events_session
                            WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                              AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                              AND e.effort IS NOT NULL AND e.effort != ''
                              AND instr(lower(e.effort), :search) > 0
                        )))
                 UNION ALL
                 SELECT s.harness, s.session_id
                 FROM read_session_hours_routes s
                 WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
                   AND (:harness IS NULL OR s.harness = :harness)
                   AND (:project_id IS NULL OR COALESCE(NULLIF(s.project_key, ''), '__unknown__') = :project_id)
                   AND ((s.efforts IS NOT NULL AND s.efforts != '' AND instr(lower(s.efforts), :search) > 0)
                        OR (s.efforts IS NULL AND EXISTS (
                            SELECT 1 FROM events e INDEXED BY events_session
                            WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                              AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                              AND e.effort IS NOT NULL AND e.effort != ''
                              AND instr(lower(e.effort), :search) > 0
                        )))
                 UNION ALL
                 SELECT e.harness, e.session_id
                 FROM edge b CROSS JOIN events e INDEXED BY events_ts
                 WHERE :has_edge_hours != 0 AND b.from_ms <= b.to_ms
                   AND e.ts_ms BETWEEN b.from_ms AND b.to_ms
                   AND (:harness IS NULL OR e.harness = :harness)
                   AND (:project_id IS NULL OR COALESCE(e.project_id, '__unknown__') = :project_id)
                   AND e.effort IS NOT NULL AND e.effort != ''
                   AND instr(lower(e.effort), :search) > 0
             )",
        )?;
        let e_rows = e_stmt.query_map(
            named_params! {
                ":from_ms": from_ms,
                ":to_ms": to_ms,
                ":full_start": full_start,
                ":full_end": full_end,
                ":has_legacy_hours": i32::from(has_legacy_hours),
                ":has_edge_hours": i32::from(has_edge_hours),
                ":harness": harness.map(Harness::as_str),
                ":project_id": canonical_project,
                ":search": search,
            },
            |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
        )?;
        for item in e_rows {
            out.insert(item?);
            if max_keys.is_some_and(|cap| out.len() > cap) {
                return Ok(None);
            }
        }

        // Legacy fallback: sessions whose `session_lineages.effort` was backfilled from
        // rollout/state DBs while `events.effort` is NULL across all retained events.
        let mut l_stmt = self.conn.prepare_cached(
            "SELECT l.harness, l.session_id
             FROM session_lineages l
             WHERE (:harness IS NULL OR l.harness = :harness)
               AND l.effort IS NOT NULL AND l.effort != ''
               AND instr(lower(l.effort), :search) > 0
               AND NOT EXISTS (
                   SELECT 1 FROM events e INDEXED BY events_session
                   WHERE e.harness = l.harness AND e.session_id = l.session_id
                     AND e.effort IS NOT NULL AND e.effort != ''
               )
               AND EXISTS (
                   SELECT 1 FROM events e INDEXED BY events_session
                   WHERE e.harness = l.harness AND e.session_id = l.session_id
                     AND e.ts_ms BETWEEN :from_ms AND :to_ms
                     AND (:project_id IS NULL OR COALESCE(e.project_id, '__unknown__') = :project_id)
               )",
        )?;
        let l_rows = l_stmt.query_map(
            named_params! {
                ":harness": harness.map(Harness::as_str),
                ":search": search,
                ":from_ms": from_ms,
                ":to_ms": to_ms,
                ":project_id": canonical_project,
            },
            |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
        )?;
        for item in l_rows {
            out.insert(item?);
            if max_keys.is_some_and(|cap| out.len() > cap) {
                return Ok(None);
            }
        }
        Ok(Some(out))
    }

    /// Find `(harness, session_id)` keys with an in-range same-session sub-agent
    /// (`event_agents`) whose `agent_id`, `agent_role`, or `agent_path` matches `search`.
    fn find_matching_agent_sessions(
        &self,
        harness: Option<Harness>,
        canonical_project: Option<&str>,
        search: &str,
        (from_ms, to_ms): (i64, i64),
        max_keys: Option<usize>,
    ) -> StoreResult<Option<HashSet<(Harness, String)>>> {
        let mut out = HashSet::new();
        if search.is_empty() || !self.has_any_event_agents()? {
            return Ok(Some(out));
        }
        let mut stmt = self.conn.prepare_cached(
            "SELECT DISTINCT ea.harness, ea.session_id
             FROM event_agents ea
             JOIN events e ON e.id = ea.event_id
             WHERE e.ts_ms BETWEEN :from_ms AND :to_ms
               AND (:harness IS NULL OR ea.harness = :harness)
               AND (:project_id IS NULL OR COALESCE(e.project_id, '__unknown__') = :project_id)
               AND (e.project_id IS NULL OR e.project_id NOT IN (SELECT id FROM projects WHERE hidden))
               AND (instr(tokencup_lower(ea.agent_id), :search) > 0
                    OR instr(tokencup_lower(COALESCE(ea.agent_role, '')), :search) > 0
                    OR instr(tokencup_lower(COALESCE(ea.agent_path, '')), :search) > 0)",
        )?;
        let rows = stmt.query_map(
            named_params! {
                ":from_ms": from_ms,
                ":to_ms": to_ms,
                ":harness": harness.map(Harness::as_str),
                ":project_id": canonical_project,
                ":search": search,
            },
            |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
        )?;
        for item in rows {
            out.insert(item?);
            if max_keys.is_some_and(|cap| out.len() > cap) {
                return Ok(None);
            }
        }
        Ok(Some(out))
    }

    /// Hydrate `agent_breakdown` and `matched_agent_ids` for the paginated rows when
    /// `event_agents` has any rows. Computes exact per-agent totals by grouping each
    /// session's filtered unique events (`events LEFT JOIN event_agents`), guaranteeing
    /// zero double-counting.
    pub(crate) fn hydrate_agent_breakdowns_for_rows(
        &self,
        rows: &mut [SessionRow],
        from_ms: i64,
        to_ms: i64,
        search: &str,
        scoped_filter: Option<ScopedBreakdownFilter<'_>>,
    ) -> StoreResult<()> {
        if rows.is_empty() || !self.has_any_event_agents()? {
            return Ok(());
        }
        let mut has_agent_stmt = self.conn.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM event_agents WHERE harness = ?1 AND session_id = ?2)",
        )?;

        fn hydrate_one(
            store: &Store,
            row: &mut SessionRow,
            from_ms: i64,
            to_ms: i64,
            search: &str,
            scoped_filter: Option<ScopedBreakdownFilter<'_>>,
            has_agent_stmt: &mut rusqlite::CachedStatement<'_>,
        ) -> StoreResult<()> {
            if let Some(own) = row.own.as_deref_mut() {
                hydrate_one(
                    store,
                    own,
                    from_ms,
                    to_ms,
                    search,
                    scoped_filter,
                    has_agent_stmt,
                )?;
            }
            if let Some(children) = row.children.as_mut() {
                for child in children {
                    hydrate_one(
                        store,
                        child,
                        from_ms,
                        to_ms,
                        search,
                        scoped_filter,
                        has_agent_stmt,
                    )?;
                }
            }
            if row.own.is_some() || row.requests == 0 {
                return Ok(());
            }
            let h = row.meta.harness.as_str();
            let sid = row.meta.session_id.as_str();
            let exists: bool = has_agent_stmt.query_row(params![h, sid], |r| r.get(0))?;
            if !exists {
                return Ok(());
            }
            let Some((breakdown, matched)) = store.load_session_agent_breakdown(
                row.meta.harness,
                sid,
                from_ms,
                to_ms,
                search,
                scoped_filter,
            )?
            else {
                return Ok(());
            };
            row.agent_breakdown = Some(breakdown);
            row.matched_agent_ids = matched;
            Ok(())
        }

        for row in rows {
            hydrate_one(
                self,
                row,
                from_ms,
                to_ms,
                search,
                scoped_filter,
                &mut has_agent_stmt,
            )?;
        }
        Ok(())
    }

    fn load_session_agent_breakdown(
        &self,
        harness: Harness,
        session_id: &str,
        from_ms: i64,
        to_ms: i64,
        search: &str,
        scoped_filter: Option<ScopedBreakdownFilter<'_>>,
    ) -> StoreResult<Option<SessionAgentBreakdownResult>> {
        #[derive(Default)]
        struct Acc {
            is_main: bool,
            parent_agent_id: Option<String>,
            agent_role: Option<String>,
            agent_path: Option<String>,
            started_ms: i64,
            last_active_ms: i64,
            cost_usd: f64,
            estimated_cost_usd: f64,
            unpriced_requests: u64,
            tokens: TokenCounts,
            requests: u64,
            tool_calls: u64,
            models: BTreeSet<String>,
            efforts: BTreeSet<String>,
        }

        let mut parts: Vec<String> = Vec::new();
        let mut values: Vec<rusqlite::types::Value> = Vec::new();
        let exclusive_to = to_ms.saturating_add(1);

        if let Some((periods, prefixes, scope)) = scoped_filter {
            let mut add = |range: TimeRange, filter: crate::UsageFilter<'_>| -> StoreResult<()> {
                if range.from_ms >= range.to_ms {
                    return Ok(());
                }
                let mut sql = String::from(
                    "SELECT id, ts_ms, model, effort, cost_usd, input, output, cache_read,
                            cache_write, cache_write_1h, reasoning, tool_calls,
                            CASE WHEN price_source = 2 THEN COALESCE(cost_usd, 0.0) ELSE 0.0 END,
                            COALESCE(price_source, priced) = 0
                     FROM routed_events
                     WHERE harness = ? AND session_id = ? AND ts_ms >= ? AND ts_ms < ?",
                );
                values.extend([
                    harness.as_str().to_owned().into(),
                    session_id.to_owned().into(),
                    range.from_ms.into(),
                    range.to_ms.into(),
                ]);
                filter.append(&mut sql, &mut values, &self.conn)?;
                parts.push(sql);
                Ok(())
            };
            if let Some(periods) = periods {
                for period in periods
                    .iter()
                    .filter(|p| p.harness.is_none_or(|h| h == harness))
                {
                    let r = TimeRange {
                        from_ms: from_ms.max(period.range.from_ms),
                        to_ms: exclusive_to.min(period.range.to_ms),
                    };
                    add(
                        r,
                        period.filter(
                            prefixes,
                            crate::UsageFilter {
                                harness: Some(harness),
                                ..scope
                            },
                        ),
                    )?;
                }
            } else {
                add(
                    TimeRange {
                        from_ms,
                        to_ms: exclusive_to,
                    },
                    crate::UsageFilter {
                        harness: Some(harness),
                        ..scope
                    },
                )?;
            }
            if parts.is_empty() {
                return Ok(None);
            }
        }

        let sql = if parts.is_empty() {
            "SELECT COALESCE(ea.agent_id, ''), ea.parent_agent_id, ea.agent_role, ea.agent_path,
                    e.ts_ms, e.model, e.effort, COALESCE(e.cost_usd, 0.0),
                    e.input, e.output, e.cache_read, e.cache_write, e.cache_write_1h, e.reasoning,
                    e.tool_calls,
                    CASE WHEN e.price_source = 2 THEN COALESCE(e.cost_usd, 0.0) ELSE 0.0 END,
                    COALESCE(e.price_source, e.priced) = 0
             FROM events e INDEXED BY events_session
             LEFT JOIN event_agents ea ON ea.event_id = e.id
             WHERE e.harness = ?1 AND e.session_id = ?2 AND e.ts_ms BETWEEN ?3 AND ?4
               AND (e.project_id IS NULL OR e.project_id NOT IN (SELECT id FROM projects WHERE hidden))"
                .to_owned()
        } else {
            format!(
                "WITH filtered(id, ts_ms, model, effort, cost_usd, input, output, cache_read,
                     cache_write, cache_write_1h, reasoning, tool_calls, est_cost, unpriced) AS ({})
                 SELECT COALESCE(ea.agent_id, ''), ea.parent_agent_id, ea.agent_role, ea.agent_path,
                        f.ts_ms, f.model, f.effort, COALESCE(f.cost_usd, 0.0),
                        f.input, f.output, f.cache_read, f.cache_write, f.cache_write_1h, f.reasoning,
                        f.tool_calls, f.est_cost, f.unpriced
                 FROM (SELECT * FROM filtered GROUP BY id) f
                 LEFT JOIN event_agents ea ON ea.event_id = f.id",
                parts.join(" UNION ALL ")
            )
        };

        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut by_agent: HashMap<String, Acc> = HashMap::new();
        let mut has_non_main = false;

        let mut consume = |row: &rusqlite::Row<'_>| -> rusqlite::Result<()> {
            let raw_agent: String = row.get(0)?;
            let is_main = raw_agent.is_empty();
            let key = if is_main {
                "main".to_owned()
            } else {
                has_non_main = true;
                raw_agent
            };
            let parent_agent_id: Option<String> = row.get(1)?;
            let agent_role: Option<String> = row.get(2)?;
            let agent_path: Option<String> = row.get(3)?;
            let ts_ms: i64 = row.get(4)?;
            let raw_model: String = row.get(5)?;
            let effort: Option<String> = row.get(6)?;
            let cost_usd: f64 = row.get(7)?;
            let tokens = read_tokens(row, 8)?;
            let tool_calls: u64 = row.get(14)?;
            let est_cost: f64 = row.get(15)?;
            let unpriced: bool = row.get(16)?;

            let entry = by_agent.entry(key).or_insert_with(|| Acc {
                is_main,
                started_ms: ts_ms,
                last_active_ms: ts_ms,
                ..Acc::default()
            });
            entry.started_ms = entry.started_ms.min(ts_ms);
            entry.last_active_ms = entry.last_active_ms.max(ts_ms);
            entry.cost_usd += cost_usd;
            entry.estimated_cost_usd += est_cost;
            if unpriced {
                entry.unpriced_requests += 1;
            }
            entry.tokens.add(&tokens);
            entry.requests += 1;
            entry.tool_calls += tool_calls;
            if entry.parent_agent_id.is_none() {
                entry.parent_agent_id = parent_agent_id;
            }
            if entry.agent_role.is_none() {
                entry.agent_role = agent_role;
            }
            if entry.agent_path.is_none() {
                entry.agent_path = agent_path;
            }
            let model = if raw_model.ends_with(']') {
                ServiceTier::identity(&raw_model).into_owned()
            } else {
                raw_model
            };
            if !model.is_empty() {
                entry.models.insert(model);
            }
            if let Some(eff) = effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                entry.efforts.insert(eff.to_owned());
            }
            Ok(())
        };

        if parts.is_empty() {
            let mut rows = stmt.query(params![harness.as_str(), session_id, from_ms, to_ms])?;
            while let Some(row) = rows.next()? {
                consume(row)?;
            }
        } else {
            let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
            while let Some(row) = rows.next()? {
                consume(row)?;
            }
        }

        if !has_non_main {
            return Ok(None);
        }

        let mut slices: Vec<SessionAgentBreakdown> = by_agent
            .into_iter()
            .map(|(agent_id, acc)| {
                let efforts_vec: Vec<String> = acc.efforts.into_iter().collect();
                SessionAgentBreakdown {
                    agent_id,
                    is_main: acc.is_main,
                    parent_agent_id: acc.parent_agent_id,
                    agent_role: acc.agent_role,
                    agent_path: acc.agent_path,
                    started_ms: acc.started_ms,
                    last_active_ms: acc.last_active_ms,
                    cost_usd: acc.cost_usd,
                    estimated_cost_usd: (acc.estimated_cost_usd > 0.0)
                        .then_some(acc.estimated_cost_usd),
                    unpriced_requests: (acc.unpriced_requests > 0).then_some(acc.unpriced_requests),
                    tokens: acc.tokens,
                    requests: acc.requests,
                    tool_calls: acc.tool_calls.min(u64::from(u32::MAX)) as u32,
                    models: acc.models.into_iter().collect(),
                    efforts: (!efforts_vec.is_empty()).then_some(efforts_vec),
                }
            })
            .collect();

        slices.sort_unstable_by(|a, b| {
            b.is_main
                .cmp(&a.is_main)
                .then_with(|| a.started_ms.cmp(&b.started_ms))
                .then_with(|| a.agent_id.cmp(&b.agent_id))
        });

        let matched = if search.is_empty() {
            None
        } else {
            let ids: Vec<String> = slices
                .iter()
                .filter(|s| !s.is_main && agent_slice_matches_query(s, search))
                .map(|s| s.agent_id.clone())
                .collect();
            (!ids.is_empty()).then_some(ids)
        };

        Ok(Some((slices, matched)))
    }

    /// Query sessions grouped by verified same-project root task, then filter by
    /// search / exact session_id, sort by `query.sort`, and paginate by root task.
    pub(crate) fn sessions_grouped(
        &self,
        query: &SessionQuery,
        min_last_active_ms: i64,
    ) -> StoreResult<Vec<SessionRow>> {
        if query.limit == 0
            || query
                .range
                .is_some_and(|range| range.from_ms >= range.to_ms)
        {
            return Ok(Vec::new());
        }
        let (from_ms, to_ms) = query.range.map_or((i64::MIN, i64::MAX), |range| {
            (range.from_ms, range.to_ms - 1)
        });
        let full_start = heavy_reads::hour_ceiling(from_ms);
        let full_end = heavy_reads::hour_floor(query.range.map_or(i64::MAX, |range| range.to_ms));
        let project_id = match query.project_id.as_deref() {
            Some(id) => {
                Some(projects::canonical_id(&self.conn, id)?.unwrap_or_else(|| id.to_owned()))
            }
            None => None,
        };
        let search = query
            .search
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let has_range = query.range.is_some();
        let sort = query.sort.unwrap_or_default();

        // Path 1: Targeted exact-session lookup or Subtree-Closure Search.
        let mut hit_count = None;
        if query.session_id.is_some() || !search.is_empty() {
            match self.try_load_search_closure_candidates(
                query,
                project_id.as_deref(),
                &search,
                (from_ms, to_ms),
                (full_start, full_end),
                has_range,
            )? {
                SearchPlan::Window => {}
                SearchPlan::WindowWithHits(n) => hit_count = Some(n),
                SearchPlan::Exact((candidates, extra_matches)) => {
                    return self.finish_grouped_with_matches(
                        candidates,
                        extra_matches,
                        query,
                        project_id.as_deref(),
                        &search,
                        (from_ms, to_ms),
                        (full_start, full_end),
                        min_last_active_ms,
                        None,
                        true,
                    )
                }
            }
        }

        // Path 2: Bounded Activity-Window Closure for time-sorted pages (`offset + limit <= 500`).
        // Also handles high-hit global/project searches where Path 1 exceeded its seed/closure cap:
        // because `group.last_active_ms = MAX(member.last_active_ms)`, every root task with
        // `last_active_ms >= floor_ms` has at least one member in `[floor_ms, to_ms]` and is pulled
        // in with its entire undirected lineage closure.
        let wanted = query.offset.saturating_add(query.limit);
        if query.session_id.is_none() && sort == SessionSort::Time && wanted <= 500 {
            if let Some(page) = self.try_sessions_grouped_windowed(
                query,
                project_id.as_deref(),
                &search,
                (from_ms, to_ms),
                (full_start, full_end),
                has_range,
                min_last_active_ms,
                hit_count,
            )? {
                return Ok(page);
            }
        }

        // Path 3: Fast Full-Scope Numeric Scan (no per-session JSON aggregation until page slice).
        let (candidates, extra_matches) = self.load_full_scope_candidates(
            query.harness,
            project_id.as_deref(),
            &search,
            (from_ms, to_ms),
            (full_start, full_end),
            has_range,
        )?;
        self.finish_grouped_with_matches(
            candidates,
            extra_matches,
            query,
            project_id.as_deref(),
            &search,
            (from_ms, to_ms),
            (full_start, full_end),
            min_last_active_ms,
            None,
            false,
        )
    }

    /// Raw session pagination when `query.sort` is `Cost` or `Duration` (requires
    /// aggregating in-range cost / span before sorting and `LIMIT/OFFSET`).
    pub(crate) fn sessions_raw_sorted(
        &self,
        query: &SessionQuery,
        min_last_active_ms: i64,
    ) -> StoreResult<Vec<SessionRow>> {
        if query.limit == 0
            || query
                .range
                .is_some_and(|range| range.from_ms >= range.to_ms)
        {
            return Ok(Vec::new());
        }
        let (from_ms, to_ms) = query.range.map_or((i64::MIN, i64::MAX), |range| {
            (range.from_ms, range.to_ms - 1)
        });
        let full_start = heavy_reads::hour_ceiling(from_ms);
        let full_end = heavy_reads::hour_floor(query.range.map_or(i64::MAX, |range| range.to_ms));
        let project_id = match query.project_id.as_deref() {
            Some(id) => {
                Some(projects::canonical_id(&self.conn, id)?.unwrap_or_else(|| id.to_owned()))
            }
            None => None,
        };
        let search = query
            .search
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let has_range = query.range.is_some();

        let (candidates, extra_matches) = self.load_full_scope_candidates(
            query.harness,
            project_id.as_deref(),
            &search,
            (from_ms, to_ms),
            (full_start, full_end),
            has_range,
        )?;
        let target_id = query.session_id.as_deref();
        let mut rows: Vec<SessionRow> = candidates
            .into_iter()
            .filter_map(|c| {
                if !c.active_in_range || c.row.meta.last_active_ms < min_last_active_ms {
                    return None;
                }
                if target_id.is_some_and(|tid| c.row.meta.session_id != tid) {
                    return None;
                }
                if !search.is_empty()
                    && !c.extra_search_match
                    && !extra_matches.contains(&(c.row.meta.harness, c.row.meta.session_id.clone()))
                    && !node_matches_text(&c.row, &search)
                {
                    return None;
                }
                Some(c.row)
            })
            .collect();

        sort_session_rows(&mut rows, query.sort.unwrap_or_default());
        let mut page: Vec<SessionRow> = rows
            .into_iter()
            .skip(query.offset as usize)
            .take(query.limit as usize)
            .collect();
        self.populate_models_and_hydrate(
            &mut page, from_ms, to_ms, full_start, full_end, &search, None, false,
        )?;
        Ok(page)
    }

    /// Compute full-range grouped-task and raw-session statistics for `get_project(id, range)`
    /// in a single numeric pass without loading all rows to the frontend.
    pub fn project_task_stats(
        &self,
        project_id: &str,
        range: TimeRange,
        bucket_ms: i64,
        bucket_starts: &[i64],
    ) -> StoreResult<ProjectTaskStats> {
        if range.from_ms >= range.to_ms {
            return Ok(empty_project_task_stats(bucket_ms, bucket_starts));
        }
        let canonical = projects::canonical_id(&self.conn, project_id)?
            .unwrap_or_else(|| project_id.to_owned());
        let from_ms = range.from_ms;
        let to_ms = range.to_ms - 1;
        let full_start = heavy_reads::hour_ceiling(from_ms);
        let full_end = heavy_reads::hour_floor(range.to_ms);

        if canonical == UNKNOWN_PROJECT {
            let (mut candidates, _) = self.load_full_scope_candidates(
                None,
                Some(canonical.as_str()),
                "",
                (from_ms, to_ms),
                (full_start, full_end),
                true,
            )?;
            return compute_project_task_stats_from_candidates(
                self,
                &mut candidates,
                Some(canonical.as_str()),
                range,
                bucket_ms,
                bucket_starts,
            );
        }

        let has_legacy_hours = self.has_legacy_session_hours()?;
        let has_edge_hours = range.from_ms < full_start || range.to_ms > full_end;
        let mut nodes = if !has_legacy_hours && !has_edge_hours {
            self.load_project_stat_nodes_fast(
                canonical.as_str(),
                (from_ms, to_ms),
                (full_start, full_end),
            )?
        } else {
            self.load_project_stat_nodes_general(
                canonical.as_str(),
                (from_ms, to_ms),
                (full_start, full_end),
                has_legacy_hours,
                has_edge_hours,
            )?
        };

        compute_project_task_stats_from_stat_nodes(
            self,
            &mut nodes,
            canonical.as_str(),
            range,
            bucket_ms,
            bucket_starts,
        )
    }

    fn load_project_stat_nodes_fast(
        &self,
        canonical_project: &str,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
    ) -> StoreResult<Vec<StatNode>> {
        // Nested-loop join driving from `sessions_project_active` into `session_lineages`
        // and `read_session_hours_routes` PK: zero temp B-trees, zero GROUP BY, zero
        // automatic covering indexes. Consecutive rows for the same session are merged in O(1).
        let sql = "
            SELECT m.harness, m.session_id, m.title, m.started_ms, m.last_active_ms,
                   m.busy_ms, m.awaiting_user_ms, l.parent_session_id, l.parent_call_id,
                   s.first_ms, s.last_ms
            FROM sessions m INDEXED BY sessions_project_active
            JOIN projects p ON p.id = m.project_id
            LEFT JOIN session_lineages l USING (harness, session_id)
            LEFT JOIN read_session_hours_routes s
              ON s.harness = m.harness AND s.session_id = m.session_id
             AND s.hour_ms >= :full_start AND s.hour_ms < :full_end
             AND s.project_key IN (:project_id, '')
            WHERE m.project_id = :project_id AND COALESCE(p.hidden, 0) = 0";

        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(named_params! {
            ":project_id": canonical_project,
            ":full_start": full_start,
            ":full_end": full_end,
        })?;

        type StatAcc = (StatNode, Option<(i64, i64)>, i64, i64);
        let mut out: Vec<StatNode> = Vec::new();
        let mut cur: Option<StatAcc> = None;

        let flush = |slot: &mut Option<StatAcc>, out: &mut Vec<StatNode>| {
            if let Some((mut node, span, meta_start, meta_last)) = slot.take() {
                if let Some((u_first, u_last)) = span {
                    node.started_ms = u_first;
                    node.last_active_ms = u_last;
                    out.push(node);
                } else if meta_last >= from_ms && meta_last <= to_ms {
                    node.started_ms = meta_start;
                    node.last_active_ms = meta_last;
                    out.push(node);
                }
            }
        };

        while let Some(row) = rows.next()? {
            let harness = read_harness(row, 0)?;
            let sid_ref = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            let s_first: Option<i64> = row.get(9)?;
            let s_last: Option<i64> = row.get(10)?;

            if let Some((ref node, ref mut span, _, _)) = cur {
                if node.harness == harness && node.session_id == sid_ref {
                    if let (Some(f), Some(l)) = (s_first, s_last) {
                        match span {
                            Some((cf, cl)) => {
                                *cf = (*cf).min(f);
                                *cl = (*cl).max(l);
                            }
                            None => *span = Some((f, l)),
                        }
                    }
                    continue;
                }
            }

            flush(&mut cur, &mut out);

            let session_id = sid_ref.to_owned();
            let parent_session_id = row
                .get::<_, Option<String>>(7)?
                .filter(|p| !p.is_empty() && p != &session_id);
            let parent_call_id = row
                .get::<_, Option<String>>(8)?
                .filter(|c| !c.trim().is_empty());
            let meta_start: i64 = row.get::<_, Option<i64>>(3)?.unwrap_or(0);
            let meta_last: i64 = row.get::<_, Option<i64>>(4)?.unwrap_or(0);
            let span = s_first.zip(s_last);
            cur = Some((
                StatNode {
                    harness,
                    session_id,
                    title: row.get(2)?,
                    started_ms: meta_start,
                    last_active_ms: meta_last,
                    busy_ms: row.get(5)?,
                    awaiting_user_ms: row.get(6)?,
                    parent_session_id,
                    parent_call_id,
                    active_in_range: true,
                },
                span,
                meta_start,
                meta_last,
            ));
        }
        flush(&mut cur, &mut out);
        Ok(out)
    }

    fn load_project_stat_nodes_general(
        &self,
        canonical_project: &str,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        has_legacy_hours: bool,
        has_edge_hours: bool,
    ) -> StoreResult<Vec<StatNode>> {
        let sql = "
            WITH proj_sessions AS MATERIALIZED (
                SELECT m.harness, m.session_id, m.title, m.started_ms, m.last_active_ms,
                       m.busy_ms, m.awaiting_user_ms
                FROM sessions m INDEXED BY sessions_project_active
                JOIN projects p ON p.id = m.project_id
                WHERE m.project_id = :project_id AND COALESCE(p.hidden, 0) = 0
            ),
            edge(from_ms, to_ms) AS (
                VALUES (:from_ms, MIN(:full_start - 1, :to_ms)), (MAX(:full_start, :full_end), :to_ms)
            ),
            spans AS (
                SELECT s.harness, s.session_id, MIN(s.first_ms) AS first_ms, MAX(s.last_ms) AS last_ms
                FROM proj_sessions t CROSS JOIN read_session_hours s
                  ON (s.harness, s.session_id) = (t.harness, t.session_id)
                WHERE :has_legacy_hours != 0 AND s.hour_ms >= :full_start AND s.hour_ms < :full_end
                  AND s.project_key IN (:project_id, '')
                GROUP BY s.harness, s.session_id
                UNION ALL
                SELECT s.harness, s.session_id, MIN(s.first_ms) AS first_ms, MAX(s.last_ms) AS last_ms
                FROM proj_sessions t CROSS JOIN read_session_hours_routes s
                  ON (s.harness, s.session_id) = (t.harness, t.session_id)
                WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
                  AND s.project_key IN (:project_id, '')
                GROUP BY s.harness, s.session_id
                UNION ALL
                SELECT e.harness, e.session_id, MIN(e.ts_ms) AS first_ms, MAX(e.ts_ms) AS last_ms
                FROM proj_sessions t CROSS JOIN edge b CROSS JOIN events e INDEXED BY events_session
                  ON (e.harness, e.session_id) = (t.harness, t.session_id)
                WHERE :has_edge_hours != 0 AND b.from_ms <= b.to_ms AND e.ts_ms BETWEEN b.from_ms AND b.to_ms
                  AND (e.project_id IS NULL OR e.project_id = :project_id)
                GROUP BY e.harness, e.session_id
            ),
            merged_spans AS (
                SELECT harness, session_id, MIN(first_ms) AS first_ms, MAX(last_ms) AS last_ms
                FROM spans
                GROUP BY harness, session_id
            )
            SELECT t.harness, t.session_id, t.title,
                   COALESCE(u.first_ms, t.started_ms, 0) AS started_ms,
                   COALESCE(u.last_ms, t.last_active_ms, 0) AS last_active_ms,
                   t.busy_ms, t.awaiting_user_ms,
                   l.parent_session_id, l.parent_call_id
            FROM proj_sessions t
            LEFT JOIN merged_spans u USING (harness, session_id)
            LEFT JOIN session_lineages l USING (harness, session_id)
            WHERE u.session_id IS NOT NULL OR t.last_active_ms BETWEEN :from_ms AND :to_ms";

        let mut stmt = self.conn.prepare_cached(sql)?;
        let rows = stmt.query_map(
            named_params! {
                ":project_id": canonical_project,
                ":from_ms": from_ms,
                ":to_ms": to_ms,
                ":full_start": full_start,
                ":full_end": full_end,
                ":has_legacy_hours": i32::from(has_legacy_hours),
                ":has_edge_hours": i32::from(has_edge_hours),
            },
            |row| {
                let harness = read_harness(row, 0)?;
                let session_id: String = row.get(1)?;
                let parent_session_id = row
                    .get::<_, Option<String>>(7)?
                    .filter(|p| !p.is_empty() && p != &session_id);
                let parent_call_id = row
                    .get::<_, Option<String>>(8)?
                    .filter(|c| !c.trim().is_empty());
                Ok(StatNode {
                    harness,
                    session_id,
                    title: row.get(2)?,
                    started_ms: row.get(3)?,
                    last_active_ms: row.get(4)?,
                    busy_ms: row.get(5)?,
                    awaiting_user_ms: row.get(6)?,
                    parent_session_id,
                    parent_call_id,
                    active_in_range: true,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn project_task_stats_from_filtered_rows(
        &self,
        rows: Vec<SessionRow>,
        canonical_project: Option<&str>,
        range: TimeRange,
        bucket_ms: i64,
        bucket_starts: &[i64],
    ) -> StoreResult<ProjectTaskStats> {
        let mut candidates: Vec<CandidateNode> = rows
            .into_iter()
            .map(|row| CandidateNode {
                row,
                active_in_range: true,
                extra_search_match: false,
            })
            .collect();
        compute_project_task_stats_from_candidates(
            self,
            &mut candidates,
            canonical_project,
            range,
            bucket_ms,
            bucket_starts,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn finish_grouped_sessions(
        &self,
        candidates: Vec<CandidateNode>,
        query: &SessionQuery,
        canonical_project: Option<&str>,
        search: &str,
        (from_ms, to_ms): (i64, i64),
        min_last_active_ms: i64,
        scoped_filter: Option<ScopedBreakdownFilter<'_>>,
    ) -> StoreResult<Vec<SessionRow>> {
        let mut extra_matches: HashSet<(Harness, String)> = candidates
            .iter()
            .filter(|c| c.extra_search_match)
            .map(|c| (c.row.meta.harness, c.row.meta.session_id.clone()))
            .collect();
        if !search.is_empty() {
            if let Some(effort_hits) = self.find_matching_effort_sessions(
                query.harness,
                canonical_project,
                search,
                (from_ms, to_ms),
                None,
            )? {
                extra_matches.extend(effort_hits);
            }
            if let Some(agent_hits) = self.find_matching_agent_sessions(
                query.harness,
                canonical_project,
                search,
                (from_ms, to_ms),
                None,
            )? {
                extra_matches.extend(agent_hits);
            }
        }
        let full_start = heavy_reads::hour_ceiling(from_ms);
        let full_end = heavy_reads::hour_floor(to_ms.saturating_add(1));
        self.finish_grouped_with_matches(
            candidates,
            extra_matches,
            query,
            canonical_project,
            search,
            (from_ms, to_ms),
            (full_start, full_end),
            min_last_active_ms,
            scoped_filter,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_grouped_with_matches(
        &self,
        mut candidates: Vec<CandidateNode>,
        extra_matches: HashSet<(Harness, String)>,
        query: &SessionQuery,
        canonical_project: Option<&str>,
        search: &str,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        min_last_active_ms: i64,
        scoped_filter: Option<ScopedBreakdownFilter<'_>>,
        preloaded_models_efforts: bool,
    ) -> StoreResult<Vec<SessionRow>> {
        self.pull_inactive_ancestors(&mut candidates, canonical_project)?;
        let has_parent_calls = candidates.iter().any(|c| c.row.parent_call_id.is_some());
        let spawn_claims = if has_parent_calls {
            self.load_spawn_claims()?
        } else {
            HashMap::new()
        };
        let mut tasks = build_task_forest(candidates, &spawn_claims);

        let target_id = query.session_id.as_deref();
        tasks.retain_mut(|task| {
            if task.meta.last_active_ms < min_last_active_ms {
                return false;
            }
            if let Some(tid) = target_id {
                if !filter_task_by_target_id(task, tid) {
                    return false;
                }
            }
            search.is_empty() || filter_task_by_search(task, search, &extra_matches)
        });

        sort_session_rows(&mut tasks, query.sort.unwrap_or_default());

        let mut page: Vec<SessionRow> = tasks
            .into_iter()
            .skip(query.offset as usize)
            .take(query.limit as usize)
            .collect();

        self.populate_models_and_hydrate(
            &mut page,
            from_ms,
            to_ms,
            full_start,
            full_end,
            search,
            scoped_filter,
            preloaded_models_efforts,
        )?;
        Ok(page)
    }

    fn distinct_matching_models(&self, search: &str) -> StoreResult<Vec<String>> {
        if search.is_empty() {
            return Ok(Vec::new());
        }
        let mut stmt = self
            .conn
            .prepare_cached("SELECT DISTINCT model FROM daily_rollups")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut matched = Vec::new();
        for m in rows {
            let m = m?;
            let clean = ServiceTier::identity(&m);
            if m.to_lowercase().contains(search) || clean.to_lowercase().contains(search) {
                matched.push(m);
            }
        }
        Ok(matched)
    }

    pub(crate) fn search_matches_any_model(&self, search: &str) -> StoreResult<bool> {
        Ok(!self.distinct_matching_models(search)?.is_empty())
    }

    /// Collect project visibility and name-match metadata from the small `projects` table once.
    fn search_project_flags(
        &self,
        search: &str,
    ) -> StoreResult<(bool, HashSet<String>, Vec<String>)> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id, name, COALESCE(hidden, 0) FROM projects")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, bool>(2)?,
            ))
        })?;
        let mut has_hidden = false;
        let mut hidden_ids = HashSet::new();
        let mut matching_ids = Vec::new();
        for item in rows {
            let (id, name, hidden) = item?;
            if hidden {
                has_hidden = true;
                hidden_ids.insert(id);
            } else if !search.is_empty()
                && name
                    .as_deref()
                    .is_some_and(|n| n.to_lowercase().contains(search))
            {
                matching_ids.push(id);
            }
        }
        Ok((has_hidden, hidden_ids, matching_ids))
    }

    /// Fast seed-first raw session search (`group_by_task != true && !search.is_empty()`).
    /// Scans `sessions` + `session_lineages` with native SQLite `instr`/`LIKE` instead of
    /// materializing `events` timestamps and running per-column Rust UDFs over every session,
    /// then delegates exact attribution, usage totals, and final predicate verification to
    /// `query_sessions.sql` restricted to ONLY the matched seed keys.
    pub(crate) fn try_sessions_raw_search_fast(
        &self,
        query: &SessionQuery,
        min_last_active_ms: i64,
        search_trimmed: &str,
    ) -> StoreResult<Option<Vec<SessionRow>>> {
        const RAW_SEARCH_FAST_MAX_KEYS: usize = 512;
        const DAY: i64 = 86_400_000;

        // Small DBs execute `query_sessions.sql` in < 1 ms directly.
        let session_count: i64 = self
            .conn
            .prepare_cached("SELECT COUNT(*) FROM sessions")?
            .query_row([], |r| r.get(0))?;
        if session_count < 512 {
            return Ok(None);
        }
        // If unrefreshed events exist in `read_pending`, fall back so `query_sessions.sql`
        // sees them directly without relying on `event_only_sessions`.
        let has_pending: bool = self
            .conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM read_pending)")?
            .query_row([], |r| r.get(0))?;
        if has_pending {
            return Ok(None);
        }

        let search = search_trimmed.to_lowercase();
        let (from_ms, to_ms) = query.range.map_or((i64::MIN, i64::MAX), |range| {
            (range.from_ms, range.to_ms - 1)
        });
        let canonical_project = match query.project_id.as_deref() {
            Some(id) => {
                Some(projects::canonical_id(&self.conn, id)?.unwrap_or_else(|| id.to_owned()))
            }
            None => None,
        };
        let (has_hidden, hidden_ids, matching_proj_ids) = self.search_project_flags(&search)?;
        let use_proj_idx = canonical_project
            .as_deref()
            .is_some_and(|p| p != UNKNOWN_PROJECT);
        if let Some(pid) = canonical_project.as_deref().filter(|_| use_proj_idx) {
            if hidden_ids.contains(pid) {
                return Ok(Some(Vec::new()));
            }
            if matching_proj_ids.iter().any(|m| m == pid) {
                // Project name itself matches: every session in this project matches.
                return Ok(None);
            }
        }
        if !use_proj_idx && !matching_proj_ids.is_empty() {
            // A visible project name matches in global scope; fall back so all its sessions are included.
            return Ok(None);
        }

        let matching_models = self.distinct_matching_models(&search)?;
        if !matching_models.is_empty() {
            if let Some(page) =
                self.try_recent_raw_page(query, min_last_active_ms, (from_ms, to_ms))?
            {
                return Ok(Some(page));
            }
        }

        let caseless = is_caseless_search(&search);
        let ascii_fast = !caseless && can_use_ascii_lower(&search);
        let like_pat = if ascii_fast {
            escape_sqlite_like(&search)
        } else {
            String::new()
        };
        let pat = if ascii_fast {
            like_pat.as_str()
        } else {
            search.as_str()
        };
        let check_kind = is_possible_session_kind_query(&search);

        let mut seeds: HashSet<(Harness, String)> = HashSet::new();

        // Include any event-only sessions (no `sessions` row) so `query_sessions.sql`
        // evaluates their event-level `cwd`, `git_branch`, `project_id`, and visibility directly.
        {
            let mut eos_stmt = self.conn.prepare_cached(
                "SELECT harness, session_id FROM event_only_sessions
                 WHERE (:harness IS NULL OR harness = :harness)
                 LIMIT 257",
            )?;
            let eos_rows = eos_stmt.query_map(
                named_params! { ":harness": query.harness.map(Harness::as_str) },
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            let mut eos_count = 0usize;
            for item in eos_rows {
                eos_count += 1;
                if eos_count > 256 {
                    return Ok(None);
                }
                seeds.insert(item?);
            }
        }

        if use_proj_idx {
            let sql_proj = if caseless {
                if check_kind {
                    "SELECT m.harness, m.session_id
                     FROM sessions m INDEXED BY sessions_project_active
                     LEFT JOIN session_lineages l USING (harness, session_id)
                     WHERE m.project_id = :project_id
                       AND (:harness IS NULL OR m.harness = :harness)
                       AND (instr(m.session_id, :pat) > 0
                            OR instr(COALESCE(m.title, ''), :pat) > 0
                            OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                            OR instr(COALESCE(l.agent_path, ''), :pat) > 0
                            OR instr(COALESCE(l.session_kind, ''), :pat) > 0
                            OR instr(COALESCE(m.cwd, ''), :pat) > 0
                            OR instr(COALESCE(m.git_branch, ''), :pat) > 0
                            OR (m.cwd IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.cwd IS NOT NULL
                                  AND instr(b.cwd, :pat) > 0
                            ))
                            OR (m.git_branch IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.git_branch IS NOT NULL
                                  AND instr(b.git_branch, :pat) > 0
                            )))"
                } else {
                    "SELECT m.harness, m.session_id
                     FROM sessions m INDEXED BY sessions_project_active
                     LEFT JOIN session_lineages l USING (harness, session_id)
                     WHERE m.project_id = :project_id
                       AND (:harness IS NULL OR m.harness = :harness)
                       AND (instr(m.session_id, :pat) > 0
                            OR instr(COALESCE(m.title, ''), :pat) > 0
                            OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                            OR instr(COALESCE(l.agent_path, ''), :pat) > 0
                            OR instr(COALESCE(m.cwd, ''), :pat) > 0
                            OR instr(COALESCE(m.git_branch, ''), :pat) > 0
                            OR (m.cwd IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.cwd IS NOT NULL
                                  AND instr(b.cwd, :pat) > 0
                            ))
                            OR (m.git_branch IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.git_branch IS NOT NULL
                                  AND instr(b.git_branch, :pat) > 0
                            )))"
                }
            } else if ascii_fast {
                "SELECT m.harness, m.session_id
                 FROM sessions m INDEXED BY sessions_project_active
                 LEFT JOIN session_lineages l USING (harness, session_id)
                 WHERE m.project_id = :project_id
                   AND (:harness IS NULL OR m.harness = :harness)
                   AND (m.session_id LIKE :pat ESCAPE '!'
                        OR COALESCE(m.title, '') LIKE :pat ESCAPE '!'
                        OR COALESCE(l.agent_role, '') LIKE :pat ESCAPE '!'
                        OR COALESCE(l.agent_path, '') LIKE :pat ESCAPE '!'
                        OR COALESCE(l.session_kind, '') LIKE :pat ESCAPE '!'
                        OR COALESCE(m.cwd, '') LIKE :pat ESCAPE '!'
                        OR COALESCE(m.git_branch, '') LIKE :pat ESCAPE '!'
                        OR (m.cwd IS NULL AND EXISTS (
                            SELECT 1 FROM events b INDEXED BY events_session
                            WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                              AND b.ts_ms BETWEEN :from_ms AND :to_ms
                              AND b.cwd IS NOT NULL
                              AND b.cwd LIKE :pat ESCAPE '!'
                        ))
                        OR (m.git_branch IS NULL AND EXISTS (
                            SELECT 1 FROM events b INDEXED BY events_session
                            WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                              AND b.ts_ms BETWEEN :from_ms AND :to_ms
                              AND b.git_branch IS NOT NULL
                              AND b.git_branch LIKE :pat ESCAPE '!'
                        )))"
            } else {
                "SELECT m.harness, m.session_id
                 FROM sessions m INDEXED BY sessions_project_active
                 LEFT JOIN session_lineages l USING (harness, session_id)
                 WHERE m.project_id = :project_id
                   AND (:harness IS NULL OR m.harness = :harness)
                   AND (instr(tokencup_lower(m.session_id), :pat) > 0
                        OR instr(tokencup_lower(COALESCE(m.title, '')), :pat) > 0
                        OR instr(tokencup_lower(COALESCE(l.agent_role, '')), :pat) > 0
                        OR instr(tokencup_lower(COALESCE(l.agent_path, '')), :pat) > 0
                        OR instr(tokencup_lower(COALESCE(l.session_kind, '')), :pat) > 0
                        OR instr(tokencup_lower(COALESCE(m.cwd, '')), :pat) > 0
                        OR instr(tokencup_lower(COALESCE(m.git_branch, '')), :pat) > 0
                        OR (m.cwd IS NULL AND EXISTS (
                            SELECT 1 FROM events b INDEXED BY events_session
                            WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                              AND b.ts_ms BETWEEN :from_ms AND :to_ms
                              AND b.cwd IS NOT NULL
                              AND instr(tokencup_lower(b.cwd), :pat) > 0
                        ))
                        OR (m.git_branch IS NULL AND EXISTS (
                            SELECT 1 FROM events b INDEXED BY events_session
                            WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                              AND b.ts_ms BETWEEN :from_ms AND :to_ms
                              AND b.git_branch IS NOT NULL
                              AND instr(tokencup_lower(b.git_branch), :pat) > 0
                        )))"
            };
            let mut stmt = self.conn.prepare_cached(sql_proj)?;
            let rows = stmt.query_map(
                named_params! {
                    ":project_id": canonical_project.as_deref(),
                    ":harness": query.harness.map(Harness::as_str),
                    ":pat": pat,
                    ":from_ms": from_ms,
                    ":to_ms": to_ms,
                },
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            for item in rows {
                seeds.insert(item?);
                if seeds.len() > RAW_SEARCH_FAST_MAX_KEYS {
                    return Ok(None);
                }
            }

            // Sessions with `m.cwd IS NULL` resolve their effective project from `events.project_id`,
            // so `m.project_id = :project_id` alone would skip them. Use `sessions_null_cwd` (O(1)
            // when empty) and let `query_sessions.sql` check their event project and search match.
            let mut null_cwd_stmt = self.conn.prepare_cached(
                "SELECT harness, session_id FROM sessions
                 WHERE cwd IS NULL AND (:harness IS NULL OR harness = :harness)
                 LIMIT 257",
            )?;
            let null_cwd_rows = null_cwd_stmt.query_map(
                named_params! { ":harness": query.harness.map(Harness::as_str) },
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            let mut null_cwd_count = 0usize;
            for item in null_cwd_rows {
                null_cwd_count += 1;
                if null_cwd_count > 256 {
                    return Ok(None);
                }
                seeds.insert(item?);
                if seeds.len() > RAW_SEARCH_FAST_MAX_KEYS {
                    return Ok(None);
                }
            }
        } else {
            let hidden_clause = if has_hidden {
                "AND (m.cwd IS NULL OR m.project_id IS NULL OR m.project_id NOT IN (SELECT id FROM projects WHERE hidden))"
            } else {
                ""
            };
            let sql_sess = if caseless {
                format!(
                    "SELECT m.harness, m.session_id
                     FROM sessions m
                     WHERE (:harness IS NULL OR m.harness = :harness)
                       AND (:project_id IS NULL OR m.cwd IS NULL OR COALESCE(m.project_id, '__unknown__') = :project_id)
                       {hidden_clause}
                       AND (instr(COALESCE(m.title, ''), :pat) > 0
                            OR instr(m.session_id, :pat) > 0
                            OR instr(COALESCE(m.cwd, ''), :pat) > 0
                            OR instr(COALESCE(m.git_branch, ''), :pat) > 0
                            OR (m.cwd IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.cwd IS NOT NULL
                                  AND instr(b.cwd, :pat) > 0
                            ))
                            OR (m.git_branch IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.git_branch IS NOT NULL
                                  AND instr(b.git_branch, :pat) > 0
                            )))"
                )
            } else if ascii_fast {
                format!(
                    "SELECT m.harness, m.session_id
                     FROM sessions m
                     WHERE (:harness IS NULL OR m.harness = :harness)
                       AND (:project_id IS NULL OR m.cwd IS NULL OR COALESCE(m.project_id, '__unknown__') = :project_id)
                       {hidden_clause}
                       AND (COALESCE(m.title, '') LIKE :pat ESCAPE '!'
                            OR m.session_id LIKE :pat ESCAPE '!'
                            OR COALESCE(m.cwd, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(m.git_branch, '') LIKE :pat ESCAPE '!'
                            OR (m.cwd IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.cwd IS NOT NULL
                                  AND b.cwd LIKE :pat ESCAPE '!'
                            ))
                            OR (m.git_branch IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.git_branch IS NOT NULL
                                  AND b.git_branch LIKE :pat ESCAPE '!'
                            )))"
                )
            } else {
                format!(
                    "SELECT m.harness, m.session_id
                     FROM sessions m
                     WHERE (:harness IS NULL OR m.harness = :harness)
                       AND (:project_id IS NULL OR m.cwd IS NULL OR COALESCE(m.project_id, '__unknown__') = :project_id)
                       {hidden_clause}
                       AND (instr(tokencup_lower(COALESCE(m.title, '')), :pat) > 0
                            OR instr(tokencup_lower(m.session_id), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(m.cwd, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(m.git_branch, '')), :pat) > 0
                            OR (m.cwd IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.cwd IS NOT NULL
                                  AND instr(tokencup_lower(b.cwd), :pat) > 0
                            ))
                            OR (m.git_branch IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.git_branch IS NOT NULL
                                  AND instr(tokencup_lower(b.git_branch), :pat) > 0
                            )))"
                )
            };
            let mut stmt = self.conn.prepare_cached(&sql_sess)?;
            let rows = stmt.query_map(
                named_params! {
                    ":project_id": canonical_project.as_deref(),
                    ":harness": query.harness.map(Harness::as_str),
                    ":pat": pat,
                    ":from_ms": from_ms,
                    ":to_ms": to_ms,
                },
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            for item in rows {
                seeds.insert(item?);
                if seeds.len() > RAW_SEARCH_FAST_MAX_KEYS {
                    return Ok(None);
                }
            }

            let sql_lin = if caseless {
                if check_kind {
                    "SELECT l.harness, l.session_id
                     FROM session_lineages l
                     WHERE (:harness IS NULL OR l.harness = :harness)
                       AND (instr(l.session_id, :pat) > 0
                            OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                            OR instr(COALESCE(l.agent_path, ''), :pat) > 0
                            OR instr(COALESCE(l.session_kind, ''), :pat) > 0)"
                } else {
                    "SELECT l.harness, l.session_id
                     FROM session_lineages l
                     WHERE (:harness IS NULL OR l.harness = :harness)
                       AND (instr(l.session_id, :pat) > 0
                            OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                            OR instr(COALESCE(l.agent_path, ''), :pat) > 0)"
                }
            } else if ascii_fast {
                if check_kind {
                    "SELECT l.harness, l.session_id
                     FROM session_lineages l
                     WHERE (:harness IS NULL OR l.harness = :harness)
                       AND (l.session_id LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_role, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_path, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.session_kind, '') LIKE :pat ESCAPE '!')"
                } else {
                    "SELECT l.harness, l.session_id
                     FROM session_lineages l
                     WHERE (:harness IS NULL OR l.harness = :harness)
                       AND (l.session_id LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_role, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_path, '') LIKE :pat ESCAPE '!')"
                }
            } else {
                "SELECT l.harness, l.session_id
                 FROM session_lineages l
                 WHERE (:harness IS NULL OR l.harness = :harness)
                   AND (instr(tokencup_lower(l.session_id), :pat) > 0
                        OR instr(tokencup_lower(COALESCE(l.agent_role, '')), :pat) > 0
                        OR instr(tokencup_lower(COALESCE(l.agent_path, '')), :pat) > 0
                        OR instr(tokencup_lower(COALESCE(l.session_kind, '')), :pat) > 0)"
            };
            let mut lin_stmt = self.conn.prepare_cached(sql_lin)?;
            let lin_rows = lin_stmt.query_map(
                named_params! {
                    ":harness": query.harness.map(Harness::as_str),
                    ":pat": pat,
                },
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            for item in lin_rows {
                seeds.insert(item?);
                if seeds.len() > RAW_SEARCH_FAST_MAX_KEYS {
                    return Ok(None);
                }
            }
        }

        // Model matches via compact `daily_rollups` -> `rollup_sessions`.
        let utc_date = |ts| {
            events::local_time(ts, Utc.fix())
                .ok()
                .map(|t| t.date().to_string())
        };
        let first_date = utc_date(from_ms.saturating_sub(DAY)).unwrap_or_default();
        let last_date = utc_date(to_ms.saturating_add(DAY)).unwrap_or_else(|| "z".into());
        if !matching_models.is_empty() {
            let models_json = serde_json::to_string(&matching_models)?;
            let mut m_stmt = self.conn.prepare_cached(
                "SELECT DISTINCT s.harness, s.session_id
                 FROM daily_rollups b
                 JOIN rollup_sessions s USING (local_date, harness, cwd, model)
                 WHERE b.local_date BETWEEN :first_date AND :last_date
                   AND (:harness IS NULL OR b.harness = :harness)
                   AND (:project_id IS NULL OR COALESCE(b.project_id, '__unknown__') = :project_id)
                   AND b.model IN (SELECT value FROM json_each(:models_json))",
            )?;
            let m_rows = m_stmt.query_map(
                named_params! {
                    ":first_date": first_date,
                    ":last_date": last_date,
                    ":harness": query.harness.map(Harness::as_str),
                    ":project_id": canonical_project.as_deref(),
                    ":models_json": models_json,
                },
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            for item in m_rows {
                seeds.insert(item?);
                if seeds.len() > RAW_SEARCH_FAST_MAX_KEYS {
                    return Ok(None);
                }
            }
        }

        // Range-scoped reasoning effort search.
        if let Some(effort_hits) = self.find_matching_effort_sessions(
            query.harness,
            canonical_project.as_deref(),
            &search,
            (from_ms, to_ms),
            Some(RAW_SEARCH_FAST_MAX_KEYS),
        )? {
            for key in effort_hits {
                seeds.insert(key);
                if seeds.len() > RAW_SEARCH_FAST_MAX_KEYS {
                    return Ok(None);
                }
            }
        } else {
            return Ok(None);
        }

        // Same-session sub-agent matches (`event_agents`).
        if let Some(agent_hits) = self.find_matching_agent_sessions(
            query.harness,
            canonical_project.as_deref(),
            &search,
            (from_ms, to_ms),
            Some(RAW_SEARCH_FAST_MAX_KEYS),
        )? {
            for key in agent_hits {
                seeds.insert(key);
                if seeds.len() > RAW_SEARCH_FAST_MAX_KEYS {
                    return Ok(None);
                }
            }
        } else {
            return Ok(None);
        }

        if seeds.is_empty() {
            return Ok(Some(Vec::new()));
        }

        let pairs: Vec<(&str, &str)> = seeds
            .iter()
            .map(|(h, id)| (h.as_str(), id.as_str()))
            .collect();
        let seeds_json = serde_json::to_string(&pairs)?;
        let rows = self.session_rows(
            query,
            min_last_active_ms,
            query.range.map_or(min_last_active_ms, |_| from_ms),
            None,
            Some(&seeds_json),
        )?;
        Ok(Some(rows))
    }

    /// Path 1: Find seed `(harness, session_id)` rows matching `session_id` or `search`,
    /// compute their complete ancestor+descendant lineage closure, and load usage by PK.
    /// If the complete closure would be too large, let the caller try an activity window.
    fn try_load_search_closure_candidates(
        &self,
        query: &SessionQuery,
        canonical_project: Option<&str>,
        search: &str,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        has_range: bool,
    ) -> StoreResult<SearchPlan> {
        let mut seeds: HashSet<(Harness, String)> = HashSet::new();
        let mut extra_matches: HashSet<(Harness, String)> = HashSet::new();

        if let Some(tid) = query.session_id.as_deref() {
            let mut stmt = self.conn.prepare_cached(
                "SELECT harness, session_id FROM sessions
                 WHERE session_id = ?1 AND (?2 IS NULL OR harness = ?2)
                 UNION
                 SELECT harness, session_id FROM session_lineages
                 WHERE session_id = ?1 AND (?2 IS NULL OR harness = ?2)
                 UNION
                 SELECT DISTINCT harness, session_id FROM events INDEXED BY events_ts
                 WHERE ts_ms BETWEEN ?3 AND ?4 AND session_id = ?1 AND (?2 IS NULL OR harness = ?2)",
            )?;
            let rows = stmt.query_map(
                params![tid, query.harness.map(Harness::as_str), from_ms, to_ms],
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            for item in rows {
                seeds.insert(item?);
            }
        } else {
            let has_pending: bool = self
                .conn
                .prepare_cached("SELECT EXISTS(SELECT 1 FROM read_pending)")?
                .query_row([], |r| r.get(0))?;
            if has_pending {
                return Ok(SearchPlan::Window);
            }
            const DAY: i64 = 86_400_000;
            let utc_date = |ts| {
                events::local_time(ts, Utc.fix())
                    .ok()
                    .map(|t| t.date().to_string())
            };
            let first_date = utc_date(from_ms.saturating_sub(DAY)).unwrap_or_default();
            let last_date = utc_date(to_ms.saturating_add(DAY)).unwrap_or_else(|| "z".into());
            let (has_hidden, hidden_ids, matching_proj_ids) = self.search_project_flags(search)?;
            let caseless = is_caseless_search(search);
            let ascii_fast = !caseless && can_use_ascii_lower(search);
            let like_pat = if ascii_fast {
                escape_sqlite_like(search)
            } else {
                String::new()
            };
            let pat = if ascii_fast {
                like_pat.as_str()
            } else {
                search
            };
            let check_kind = is_possible_session_kind_query(search);
            let use_proj_idx = canonical_project.is_some_and(|p| p != UNKNOWN_PROJECT);

            // Check event-only sessions (empty on normal DBs -> O(1)) for session_id / event cwd /
            // event git_branch / project name matches so grouped search never drops them.
            {
                let eos_sql = if caseless {
                    "SELECT e.harness, e.session_id
                     FROM event_only_sessions e
                     WHERE (:harness IS NULL OR e.harness = :harness)
                       AND (instr(e.session_id, :pat) > 0
                            OR EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                LEFT JOIN projects p ON p.id = b.project_id
                                WHERE (b.harness, b.session_id) = (e.harness, e.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND COALESCE(p.hidden, 0) = 0
                                  AND (:project_id IS NULL OR COALESCE(b.project_id, '__unknown__') = :project_id)
                                  AND (instr(COALESCE(b.cwd, ''), :pat) > 0
                                       OR instr(COALESCE(b.git_branch, ''), :pat) > 0
                                       OR instr(COALESCE(p.name, ''), :pat) > 0)
                            ))"
                } else if ascii_fast {
                    "SELECT e.harness, e.session_id
                     FROM event_only_sessions e
                     WHERE (:harness IS NULL OR e.harness = :harness)
                       AND (e.session_id LIKE :pat ESCAPE '!'
                            OR EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                LEFT JOIN projects p ON p.id = b.project_id
                                WHERE (b.harness, b.session_id) = (e.harness, e.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND COALESCE(p.hidden, 0) = 0
                                  AND (:project_id IS NULL OR COALESCE(b.project_id, '__unknown__') = :project_id)
                                  AND (COALESCE(b.cwd, '') LIKE :pat ESCAPE '!'
                                       OR COALESCE(b.git_branch, '') LIKE :pat ESCAPE '!'
                                       OR COALESCE(p.name, '') LIKE :pat ESCAPE '!')
                            ))"
                } else {
                    "SELECT e.harness, e.session_id
                     FROM event_only_sessions e
                     WHERE (:harness IS NULL OR e.harness = :harness)
                       AND (instr(tokencup_lower(e.session_id), :pat) > 0
                            OR EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                LEFT JOIN projects p ON p.id = b.project_id
                                WHERE (b.harness, b.session_id) = (e.harness, e.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND COALESCE(p.hidden, 0) = 0
                                  AND (:project_id IS NULL OR COALESCE(b.project_id, '__unknown__') = :project_id)
                                  AND (instr(tokencup_lower(COALESCE(b.cwd, '')), :pat) > 0
                                       OR instr(tokencup_lower(COALESCE(b.git_branch, '')), :pat) > 0
                                       OR instr(tokencup_lower(COALESCE(p.name, '')), :pat) > 0)
                            ))"
                };
                let mut eos_stmt = self.conn.prepare_cached(eos_sql)?;
                let eos_rows = eos_stmt.query_map(
                    named_params! {
                        ":harness": query.harness.map(Harness::as_str),
                        ":project_id": canonical_project,
                        ":pat": pat,
                        ":from_ms": from_ms,
                        ":to_ms": to_ms,
                    },
                    |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
                )?;
                for item in eos_rows {
                    let key = item?;
                    extra_matches.insert(key.clone());
                    seeds.insert(key);
                    if seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(SearchPlan::Window);
                    }
                }
            }

            if use_proj_idx {
                if let Some(pid) = canonical_project {
                    if hidden_ids.contains(pid) {
                        return Ok(SearchPlan::Exact((Vec::new(), extra_matches)));
                    }
                    if matching_proj_ids.iter().any(|m| m == pid) {
                        return Ok(SearchPlan::Window);
                    }
                    if let Some(fast) = self.try_project_search_closure_fast(
                        pid,
                        query.harness,
                        search,
                        &hidden_ids,
                        (from_ms, to_ms),
                        (full_start, full_end),
                        has_range,
                    )? {
                        return Ok(SearchPlan::Exact(fast));
                    }
                }
                let sql_proj = if caseless {
                    if check_kind {
                        "SELECT m.harness, m.session_id,
                                COALESCE((m.cwd IS NULL OR m.git_branch IS NULL), 0) AS via_event
                         FROM sessions m INDEXED BY sessions_project_active
                         LEFT JOIN session_lineages l USING (harness, session_id)
                         WHERE m.project_id = :project_id
                           AND (:harness IS NULL OR m.harness = :harness)
                           AND (instr(m.session_id, :pat) > 0
                                OR instr(COALESCE(m.title, ''), :pat) > 0
                                OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                                OR instr(COALESCE(l.agent_path, ''), :pat) > 0
                                OR instr(COALESCE(l.session_kind, ''), :pat) > 0
                                OR instr(COALESCE(m.cwd, ''), :pat) > 0
                                OR instr(COALESCE(m.git_branch, ''), :pat) > 0
                                OR (m.cwd IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.cwd IS NOT NULL
                                      AND instr(b.cwd, :pat) > 0
                                ))
                                OR (m.git_branch IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.git_branch IS NOT NULL
                                      AND instr(b.git_branch, :pat) > 0
                                )))"
                    } else {
                        "SELECT m.harness, m.session_id,
                                COALESCE((m.cwd IS NULL OR m.git_branch IS NULL), 0) AS via_event
                         FROM sessions m INDEXED BY sessions_project_active
                         LEFT JOIN session_lineages l USING (harness, session_id)
                         WHERE m.project_id = :project_id
                           AND (:harness IS NULL OR m.harness = :harness)
                           AND (instr(m.session_id, :pat) > 0
                                OR instr(COALESCE(m.title, ''), :pat) > 0
                                OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                                OR instr(COALESCE(l.agent_path, ''), :pat) > 0
                                OR instr(COALESCE(m.cwd, ''), :pat) > 0
                                OR instr(COALESCE(m.git_branch, ''), :pat) > 0
                                OR (m.cwd IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.cwd IS NOT NULL
                                      AND instr(b.cwd, :pat) > 0
                                ))
                                OR (m.git_branch IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.git_branch IS NOT NULL
                                      AND instr(b.git_branch, :pat) > 0
                                )))"
                    }
                } else if ascii_fast {
                    "SELECT m.harness, m.session_id,
                            COALESCE((m.cwd IS NULL OR m.git_branch IS NULL), 0) AS via_event
                     FROM sessions m INDEXED BY sessions_project_active
                     LEFT JOIN session_lineages l USING (harness, session_id)
                     WHERE m.project_id = :project_id
                       AND (:harness IS NULL OR m.harness = :harness)
                       AND (m.session_id LIKE :pat ESCAPE '!'
                            OR COALESCE(m.title, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_role, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_path, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.session_kind, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(m.cwd, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(m.git_branch, '') LIKE :pat ESCAPE '!'
                            OR (m.cwd IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.cwd IS NOT NULL
                                  AND b.cwd LIKE :pat ESCAPE '!'
                            ))
                            OR (m.git_branch IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.git_branch IS NOT NULL
                                  AND b.git_branch LIKE :pat ESCAPE '!'
                            )))"
                } else {
                    "SELECT m.harness, m.session_id,
                            COALESCE((m.cwd IS NULL OR m.git_branch IS NULL), 0) AS via_event
                     FROM sessions m INDEXED BY sessions_project_active
                     LEFT JOIN session_lineages l USING (harness, session_id)
                     WHERE m.project_id = :project_id
                       AND (:harness IS NULL OR m.harness = :harness)
                       AND (instr(tokencup_lower(m.session_id), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(m.title, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.agent_role, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.agent_path, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.session_kind, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(m.cwd, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(m.git_branch, '')), :pat) > 0
                            OR (m.cwd IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.cwd IS NOT NULL
                                  AND instr(tokencup_lower(b.cwd), :pat) > 0
                            ))
                            OR (m.git_branch IS NULL AND EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND b.git_branch IS NOT NULL
                                  AND instr(tokencup_lower(b.git_branch), :pat) > 0
                            )))"
                };
                let mut stmt = self.conn.prepare_cached(sql_proj)?;
                let rows = stmt.query_map(
                    named_params! {
                        ":project_id": canonical_project,
                        ":harness": query.harness.map(Harness::as_str),
                        ":pat": pat,
                        ":from_ms": from_ms,
                        ":to_ms": to_ms,
                    },
                    |r| {
                        Ok((
                            read_harness(r, 0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, bool>(2)?,
                        ))
                    },
                )?;
                for item in rows {
                    let (h, sid, via_event) = item?;
                    if via_event {
                        extra_matches.insert((h, sid.clone()));
                    }
                    seeds.insert((h, sid));
                    if seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(SearchPlan::Window);
                    }
                }

                // Project-scoped `m.cwd IS NULL` sessions (empty on normal DBs via `sessions_null_cwd`).
                let null_cwd_sql = if caseless {
                    "SELECT m.harness, m.session_id
                     FROM sessions m
                     LEFT JOIN session_lineages l USING (harness, session_id)
                     WHERE m.cwd IS NULL
                       AND (:harness IS NULL OR m.harness = :harness)
                       AND EXISTS (
                           SELECT 1 FROM events b INDEXED BY events_session
                           WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                             AND b.ts_ms BETWEEN :from_ms AND :to_ms
                             AND b.project_id = :project_id
                       )
                       AND (instr(m.session_id, :pat) > 0
                            OR instr(COALESCE(m.title, ''), :pat) > 0
                            OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                            OR instr(COALESCE(l.agent_path, ''), :pat) > 0
                            OR instr(COALESCE(l.session_kind, ''), :pat) > 0
                            OR instr(COALESCE(m.git_branch, ''), :pat) > 0
                            OR EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND (instr(COALESCE(b.cwd, ''), :pat) > 0
                                       OR (m.git_branch IS NULL AND instr(COALESCE(b.git_branch, ''), :pat) > 0))
                            ))"
                } else if ascii_fast {
                    "SELECT m.harness, m.session_id
                     FROM sessions m
                     LEFT JOIN session_lineages l USING (harness, session_id)
                     WHERE m.cwd IS NULL
                       AND (:harness IS NULL OR m.harness = :harness)
                       AND EXISTS (
                           SELECT 1 FROM events b INDEXED BY events_session
                           WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                             AND b.ts_ms BETWEEN :from_ms AND :to_ms
                             AND b.project_id = :project_id
                       )
                       AND (m.session_id LIKE :pat ESCAPE '!'
                            OR COALESCE(m.title, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_role, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_path, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.session_kind, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(m.git_branch, '') LIKE :pat ESCAPE '!'
                            OR EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND (COALESCE(b.cwd, '') LIKE :pat ESCAPE '!'
                                       OR (m.git_branch IS NULL AND COALESCE(b.git_branch, '') LIKE :pat ESCAPE '!'))
                            ))"
                } else {
                    "SELECT m.harness, m.session_id
                     FROM sessions m
                     LEFT JOIN session_lineages l USING (harness, session_id)
                     WHERE m.cwd IS NULL
                       AND (:harness IS NULL OR m.harness = :harness)
                       AND EXISTS (
                           SELECT 1 FROM events b INDEXED BY events_session
                           WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                             AND b.ts_ms BETWEEN :from_ms AND :to_ms
                             AND b.project_id = :project_id
                       )
                       AND (instr(tokencup_lower(m.session_id), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(m.title, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.agent_role, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.agent_path, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.session_kind, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(m.git_branch, '')), :pat) > 0
                            OR EXISTS (
                                SELECT 1 FROM events b INDEXED BY events_session
                                WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                  AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                  AND (instr(tokencup_lower(COALESCE(b.cwd, '')), :pat) > 0
                                       OR (m.git_branch IS NULL AND instr(tokencup_lower(COALESCE(b.git_branch, '')), :pat) > 0))
                            ))"
                };
                let mut nc_stmt = self.conn.prepare_cached(null_cwd_sql)?;
                let nc_rows = nc_stmt.query_map(
                    named_params! {
                        ":project_id": canonical_project,
                        ":harness": query.harness.map(Harness::as_str),
                        ":pat": pat,
                        ":from_ms": from_ms,
                        ":to_ms": to_ms,
                    },
                    |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
                )?;
                for item in nc_rows {
                    let key = item?;
                    extra_matches.insert(key.clone());
                    seeds.insert(key);
                    if seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(SearchPlan::Window);
                    }
                }

                // Project-scoped orphan lineage rows via `event_only_sessions` (O(1) when empty).
                let lin_orphan_sql = if caseless {
                    "SELECT l.harness, l.session_id
                     FROM event_only_sessions e
                     JOIN session_lineages l USING (harness, session_id)
                     WHERE (:harness IS NULL OR l.harness = :harness)
                       AND (instr(l.session_id, :pat) > 0
                            OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                            OR instr(COALESCE(l.agent_path, ''), :pat) > 0
                            OR instr(COALESCE(l.session_kind, ''), :pat) > 0)"
                } else if ascii_fast {
                    "SELECT l.harness, l.session_id
                     FROM event_only_sessions e
                     JOIN session_lineages l USING (harness, session_id)
                     WHERE (:harness IS NULL OR l.harness = :harness)
                       AND (l.session_id LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_role, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.agent_path, '') LIKE :pat ESCAPE '!'
                            OR COALESCE(l.session_kind, '') LIKE :pat ESCAPE '!')"
                } else {
                    "SELECT l.harness, l.session_id
                     FROM event_only_sessions e
                     JOIN session_lineages l USING (harness, session_id)
                     WHERE (:harness IS NULL OR l.harness = :harness)
                       AND (instr(tokencup_lower(l.session_id), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.agent_role, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.agent_path, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.session_kind, '')), :pat) > 0)"
                };
                let mut lin_stmt = self.conn.prepare_cached(lin_orphan_sql)?;
                let lin_rows = lin_stmt.query_map(
                    named_params! {
                        ":harness": query.harness.map(Harness::as_str),
                        ":pat": pat,
                    },
                    |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
                )?;
                for item in lin_rows {
                    seeds.insert(item?);
                    if seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(SearchPlan::Window);
                    }
                }
            } else {
                // Global or `__unknown__` search: decouple `sessions` sequential scan from `session_lineages`
                // sequential scan to eliminate 20,000 per-row B-tree join probes across tables.
                let hidden_clause = if has_hidden {
                    "AND (m.cwd IS NULL OR m.project_id IS NULL OR m.project_id NOT IN (SELECT id FROM projects WHERE hidden))"
                } else {
                    ""
                };
                let proj_match_clause = if matching_proj_ids.is_empty() {
                    ""
                } else {
                    "OR m.project_id IN (SELECT id FROM projects WHERE NOT hidden AND instr(tokencup_lower(COALESCE(name, '')), :search_lc) > 0)"
                };
                let sql_sess_global = if caseless {
                    format!(
                        "SELECT m.harness, m.session_id,
                                COALESCE((m.cwd IS NULL OR m.git_branch IS NULL), 0) AS via_event
                         FROM sessions m
                         WHERE (:harness IS NULL OR m.harness = :harness)
                           AND (:project_id IS NULL OR m.cwd IS NULL OR COALESCE(m.project_id, '__unknown__') = :project_id)
                           {hidden_clause}
                           AND (instr(COALESCE(m.title, ''), :pat) > 0
                                OR instr(m.session_id, :pat) > 0
                                OR instr(COALESCE(m.cwd, ''), :pat) > 0
                                OR instr(COALESCE(m.git_branch, ''), :pat) > 0
                                OR (m.cwd IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.cwd IS NOT NULL
                                      AND instr(b.cwd, :pat) > 0
                                ))
                                OR (m.git_branch IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.git_branch IS NOT NULL
                                      AND instr(b.git_branch, :pat) > 0
                                ))
                                {proj_match_clause})"
                    )
                } else if ascii_fast {
                    format!(
                        "SELECT m.harness, m.session_id,
                                COALESCE((m.cwd IS NULL OR m.git_branch IS NULL), 0) AS via_event
                         FROM sessions m
                         WHERE (:harness IS NULL OR m.harness = :harness)
                           AND (:project_id IS NULL OR m.cwd IS NULL OR COALESCE(m.project_id, '__unknown__') = :project_id)
                           {hidden_clause}
                           AND (COALESCE(m.title, '') LIKE :pat ESCAPE '!'
                                OR m.session_id LIKE :pat ESCAPE '!'
                                OR COALESCE(m.cwd, '') LIKE :pat ESCAPE '!'
                                OR COALESCE(m.git_branch, '') LIKE :pat ESCAPE '!'
                                OR (m.cwd IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.cwd IS NOT NULL
                                      AND b.cwd LIKE :pat ESCAPE '!'
                                ))
                                OR (m.git_branch IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.git_branch IS NOT NULL
                                      AND b.git_branch LIKE :pat ESCAPE '!'
                                ))
                                {proj_match_clause})"
                    )
                } else {
                    format!(
                        "SELECT m.harness, m.session_id,
                                COALESCE((m.cwd IS NULL OR m.git_branch IS NULL), 0) AS via_event
                         FROM sessions m
                         WHERE (:harness IS NULL OR m.harness = :harness)
                           AND (:project_id IS NULL OR m.cwd IS NULL OR COALESCE(m.project_id, '__unknown__') = :project_id)
                           {hidden_clause}
                           AND (instr(tokencup_lower(COALESCE(m.title, '')), :pat) > 0
                                OR instr(tokencup_lower(m.session_id), :pat) > 0
                                OR instr(tokencup_lower(COALESCE(m.cwd, '')), :pat) > 0
                                OR instr(tokencup_lower(COALESCE(m.git_branch, '')), :pat) > 0
                                OR (m.cwd IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.cwd IS NOT NULL
                                      AND instr(tokencup_lower(b.cwd), :pat) > 0
                                ))
                                OR (m.git_branch IS NULL AND EXISTS (
                                    SELECT 1 FROM events b INDEXED BY events_session
                                    WHERE (b.harness, b.session_id) = (m.harness, m.session_id)
                                      AND b.ts_ms BETWEEN :from_ms AND :to_ms
                                      AND b.git_branch IS NOT NULL
                                      AND instr(tokencup_lower(b.git_branch), :pat) > 0
                                ))
                                {proj_match_clause})"
                    )
                };
                let mut stmt = self.conn.prepare_cached(&sql_sess_global)?;
                let map_key = |r: &rusqlite::Row<'_>| {
                    Ok((
                        read_harness(r, 0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, bool>(2)?,
                    ))
                };
                let rows = if matching_proj_ids.is_empty() {
                    stmt.query_map(
                        named_params! {
                            ":project_id": canonical_project,
                            ":harness": query.harness.map(Harness::as_str),
                            ":pat": pat,
                            ":from_ms": from_ms,
                            ":to_ms": to_ms,
                        },
                        map_key,
                    )?
                } else {
                    stmt.query_map(
                        named_params! {
                            ":project_id": canonical_project,
                            ":harness": query.harness.map(Harness::as_str),
                            ":pat": pat,
                            ":from_ms": from_ms,
                            ":to_ms": to_ms,
                            ":search_lc": search,
                        },
                        map_key,
                    )?
                };
                for item in rows {
                    let (h, sid, via_event) = item?;
                    if via_event {
                        extra_matches.insert((h, sid.clone()));
                    }
                    seeds.insert((h, sid));
                    if seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(SearchPlan::Window);
                    }
                }

                let sql_lin_global = if caseless {
                    if check_kind {
                        "SELECT l.harness, l.session_id
                         FROM session_lineages l
                         WHERE (:harness IS NULL OR l.harness = :harness)
                           AND (instr(l.session_id, :pat) > 0
                                OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                                OR instr(COALESCE(l.agent_path, ''), :pat) > 0
                                OR instr(COALESCE(l.session_kind, ''), :pat) > 0)"
                    } else {
                        "SELECT l.harness, l.session_id
                         FROM session_lineages l
                         WHERE (:harness IS NULL OR l.harness = :harness)
                           AND (instr(l.session_id, :pat) > 0
                                OR instr(COALESCE(l.agent_role, ''), :pat) > 0
                                OR instr(COALESCE(l.agent_path, ''), :pat) > 0)"
                    }
                } else if ascii_fast {
                    if check_kind {
                        "SELECT l.harness, l.session_id
                         FROM session_lineages l
                         WHERE (:harness IS NULL OR l.harness = :harness)
                           AND (l.session_id LIKE :pat ESCAPE '!'
                                OR COALESCE(l.agent_role, '') LIKE :pat ESCAPE '!'
                                OR COALESCE(l.agent_path, '') LIKE :pat ESCAPE '!'
                                OR COALESCE(l.session_kind, '') LIKE :pat ESCAPE '!')"
                    } else {
                        "SELECT l.harness, l.session_id
                         FROM session_lineages l
                         WHERE (:harness IS NULL OR l.harness = :harness)
                           AND (l.session_id LIKE :pat ESCAPE '!'
                                OR COALESCE(l.agent_role, '') LIKE :pat ESCAPE '!'
                                OR COALESCE(l.agent_path, '') LIKE :pat ESCAPE '!')"
                    }
                } else {
                    "SELECT l.harness, l.session_id
                     FROM session_lineages l
                     WHERE (:harness IS NULL OR l.harness = :harness)
                       AND (instr(tokencup_lower(l.session_id), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.agent_role, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.agent_path, '')), :pat) > 0
                            OR instr(tokencup_lower(COALESCE(l.session_kind, '')), :pat) > 0)"
                };
                let mut lin_stmt = self.conn.prepare_cached(sql_lin_global)?;
                let lin_rows = lin_stmt.query_map(
                    named_params! {
                        ":harness": query.harness.map(Harness::as_str),
                        ":pat": pat,
                    },
                    |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
                )?;
                for item in lin_rows {
                    seeds.insert(item?);
                    if seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(SearchPlan::Window);
                    }
                }
            }

            // Model matches: check distinct models in `daily_rollups` first (O(distinct models)).
            let matching_models = self.distinct_matching_models(search)?;
            if !matching_models.is_empty() {
                let models_json = serde_json::to_string(&matching_models)?;
                let mut m_stmt = self.conn.prepare_cached(
                    "SELECT DISTINCT s.harness, s.session_id
                     FROM daily_rollups b
                     JOIN rollup_sessions s USING (local_date, harness, cwd, model)
                     WHERE b.local_date BETWEEN :first_date AND :last_date
                       AND (:harness IS NULL OR b.harness = :harness)
                       AND (:project_id IS NULL OR COALESCE(b.project_id, '__unknown__') = :project_id)
                       AND b.model IN (SELECT value FROM json_each(:models_json))",
                )?;
                let m_rows = m_stmt.query_map(
                    named_params! {
                        ":first_date": first_date,
                        ":last_date": last_date,
                        ":harness": query.harness.map(Harness::as_str),
                        ":project_id": canonical_project,
                        ":models_json": models_json,
                    },
                    |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
                )?;
                for item in m_rows {
                    let key = item?;
                    seeds.insert(key);
                    if seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(SearchPlan::Window);
                    }
                }
            }

            // Range-scoped reasoning effort search (with legacy `session_lineages.effort`
            // fallback only for sessions that have no per-event `events.effort` anywhere).
            if let Some(effort_hits) = self.find_matching_effort_sessions(
                query.harness,
                canonical_project,
                search,
                (from_ms, to_ms),
                Some(SUBTREE_CLOSURE_MAX_KEYS),
            )? {
                for key in effort_hits {
                    extra_matches.insert(key.clone());
                    seeds.insert(key);
                    if seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(SearchPlan::Window);
                    }
                }
            } else {
                return Ok(SearchPlan::Window);
            }

            // Same-session sub-agent matches (`event_agents`: agent_id / agent_role / agent_path).
            if let Some(agent_hits) = self.find_matching_agent_sessions(
                query.harness,
                canonical_project,
                search,
                (from_ms, to_ms),
                Some(SUBTREE_CLOSURE_MAX_KEYS),
            )? {
                for key in agent_hits {
                    extra_matches.insert(key.clone());
                    seeds.insert(key);
                    if seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(SearchPlan::Window);
                    }
                }
            } else {
                return Ok(SearchPlan::Window);
            }

            if canonical_project.is_none()
                && matching_proj_ids.is_empty()
                && query.session_id.is_none()
                && query.sort.unwrap_or_default() == SessionSort::Time
                && query.offset.saturating_add(query.limit) <= 500
                && seeds.len() > 800
            {
                return Ok(SearchPlan::WindowWithHits(seeds.len()));
            }
        }

        if seeds.is_empty() {
            return Ok(SearchPlan::Exact((Vec::new(), extra_matches)));
        }

        let Some(candidates) = self.load_closure_candidates_for_seeds(
            seeds,
            SUBTREE_CLOSURE_MAX_KEYS,
            canonical_project,
            (from_ms, to_ms),
            (full_start, full_end),
            has_range,
            true,
        )?
        else {
            return Ok(SearchPlan::Window);
        };
        Ok(SearchPlan::Exact((candidates, extra_matches)))
    }

    /// Fast single-scan project-scoped grouped search: loads all `(sessions LEFT JOIN session_lineages)`
    /// for a concrete project (<= 4096 sessions) once, computes exact text/event/model/effort/agent
    /// matches and exact parent-child lineage closure in Rust (eliminating the recursive SQLite CTE
    /// and duplicate `sessions`/`session_lineages` lookups), and streams hourly usage ONLY for the
    /// closed candidate keys without SQLite temp B-trees.
    #[allow(clippy::too_many_arguments)]
    fn try_project_search_closure_fast(
        &self,
        pid: &str,
        harness: Option<Harness>,
        search: &str,
        hidden_ids: &HashSet<String>,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        has_range: bool,
    ) -> StoreResult<Option<LoadedCandidates>> {
        const PROJECT_FAST_MAX_SESSIONS: usize = 4_096;
        const DAY: i64 = 86_400_000;

        let has_special: bool = self
            .conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM event_only_sessions)
                     OR EXISTS(SELECT 1 FROM sessions WHERE cwd IS NULL)",
            )?
            .query_row([], |r| r.get(0))?;
        if has_special {
            return Ok(None);
        }

        let project_name: Option<String> = self
            .conn
            .prepare_cached("SELECT name FROM projects WHERE id = ?1")?
            .query_row([pid], |r| r.get(0))
            .optional()?
            .flatten();

        struct ProjMetaRow {
            meta: SessionMeta,
            rating: Option<i8>,
            busy_ms: Option<u64>,
            awaiting_user_ms: Option<u64>,
            parent_session_id: Option<String>,
            agent_role: Option<String>,
            agent_path: Option<String>,
            session_kind: Option<SessionKind>,
            lineage_effort: Option<String>,
            parent_call_id: Option<String>,
        }

        let mut stmt = self.conn.prepare_cached(
            "SELECT m.harness, m.session_id, m.cwd, m.git_branch, m.title,
                    m.started_ms, m.last_active_ms, m.source_path, m.project_id, m.rating,
                    m.busy_ms, m.awaiting_user_ms,
                    l.parent_session_id, l.agent_role, l.agent_path, l.session_kind,
                    l.effort, l.parent_call_id
             FROM sessions m INDEXED BY sessions_project_active
             LEFT JOIN session_lineages l USING (harness, session_id)
             WHERE m.project_id = :project_id
               AND (:harness IS NULL OR m.harness = :harness)
             LIMIT 4097",
        )?;
        let rows = stmt.query_map(
            named_params! {
                ":project_id": pid,
                ":harness": harness.map(Harness::as_str),
            },
            |row| {
                let h = read_harness(row, 0)?;
                let sid: String = row.get(1)?;
                let parent_session_id = row
                    .get::<_, Option<String>>(12)?
                    .map(|p| p.trim().to_owned())
                    .filter(|p| !p.is_empty() && p != &sid);
                let session_kind = row
                    .get::<_, Option<String>>(15)?
                    .as_deref()
                    .and_then(SessionKind::parse);
                let lineage_effort = row
                    .get::<_, Option<String>>(16)?
                    .filter(|s| !s.trim().is_empty());
                let parent_call_id = row
                    .get::<_, Option<String>>(17)?
                    .filter(|c| !c.trim().is_empty());
                Ok(ProjMetaRow {
                    meta: SessionMeta {
                        harness: h,
                        session_id: sid,
                        cwd: row.get(2)?,
                        git_branch: row.get(3)?,
                        title: row.get(4)?,
                        started_ms: row.get(5)?,
                        last_active_ms: row.get(6)?,
                        source_path: row.get(7)?,
                        project_id: row.get(8)?,
                    },
                    rating: row.get(9)?,
                    busy_ms: row.get(10)?,
                    awaiting_user_ms: row.get(11)?,
                    parent_session_id,
                    agent_role: row.get(13)?,
                    agent_path: row.get(14)?,
                    session_kind,
                    lineage_effort,
                    parent_call_id,
                })
            },
        )?;
        let mut all_rows: Vec<ProjMetaRow> = Vec::new();
        for item in rows {
            all_rows.push(item?);
            if all_rows.len() > PROJECT_FAST_MAX_SESSIONS {
                return Ok(None);
            }
        }
        if all_rows.is_empty() {
            return Ok(Some((Vec::new(), HashSet::new())));
        }

        let n = all_rows.len();
        let mut key_to_idx: HashMap<(Harness, String), usize> = HashMap::with_capacity(n);
        for (i, r) in all_rows.iter().enumerate() {
            key_to_idx.insert((r.meta.harness, r.meta.session_id.clone()), i);
        }

        let contains_ci = |opt: Option<&str>| -> bool {
            opt.is_some_and(|s| {
                if search.is_ascii() && s.is_ascii() {
                    let sb = s.as_bytes();
                    let qb = search.as_bytes();
                    sb.len() >= qb.len() && sb.windows(qb.len()).any(|w| w.eq_ignore_ascii_case(qb))
                } else {
                    s.to_lowercase().contains(search)
                }
            })
        };

        let mut extra_matches: HashSet<(Harness, String)> = HashSet::new();
        let mut seed_indices: Vec<usize> = Vec::new();
        let mut is_seed = vec![false; n];
        let mut null_branch_indices: Vec<usize> = Vec::new();

        for (i, r) in all_rows.iter().enumerate() {
            let text_hit = contains_ci(Some(r.meta.session_id.as_str()))
                || contains_ci(r.meta.title.as_deref())
                || contains_ci(r.agent_role.as_deref())
                || contains_ci(r.agent_path.as_deref())
                || r.session_kind.is_some_and(|k| k.as_str().contains(search))
                || contains_ci(r.meta.cwd.as_deref())
                || contains_ci(r.meta.git_branch.as_deref());
            if text_hit {
                is_seed[i] = true;
                seed_indices.push(i);
            } else if r.meta.git_branch.is_none() {
                null_branch_indices.push(i);
            }
        }

        if !null_branch_indices.is_empty() {
            let mut br_stmt = self.conn.prepare_cached(
                "SELECT 1 FROM events INDEXED BY events_session
                 WHERE harness = ?1 AND session_id = ?2
                   AND ts_ms BETWEEN ?3 AND ?4
                   AND git_branch IS NOT NULL
                   AND instr(tokencup_lower(git_branch), ?5) > 0
                 LIMIT 1",
            )?;
            for i in null_branch_indices {
                let r = &all_rows[i];
                let hit = br_stmt
                    .query_row(
                        params![
                            r.meta.harness.as_str(),
                            r.meta.session_id.as_str(),
                            from_ms,
                            to_ms,
                            search
                        ],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some();
                if hit {
                    is_seed[i] = true;
                    seed_indices.push(i);
                    extra_matches.insert((r.meta.harness, r.meta.session_id.clone()));
                }
            }
        }

        // Model matches via compact `daily_rollups` -> `rollup_sessions`.
        let matching_models = self.distinct_matching_models(search)?;
        if !matching_models.is_empty() {
            let utc_date = |ts| {
                events::local_time(ts, Utc.fix())
                    .ok()
                    .map(|t| t.date().to_string())
            };
            let first_date = utc_date(from_ms.saturating_sub(DAY)).unwrap_or_default();
            let last_date = utc_date(to_ms.saturating_add(DAY)).unwrap_or_else(|| "z".into());
            let models_json = serde_json::to_string(&matching_models)?;
            let mut m_stmt = self.conn.prepare_cached(
                "SELECT DISTINCT s.harness, s.session_id
                 FROM daily_rollups b
                 JOIN rollup_sessions s USING (local_date, harness, cwd, model)
                 WHERE b.local_date BETWEEN :first_date AND :last_date
                   AND b.project_id = :project_id
                   AND (:harness IS NULL OR b.harness = :harness)
                   AND b.model IN (SELECT value FROM json_each(:models_json))",
            )?;
            let m_rows = m_stmt.query_map(
                named_params! {
                    ":first_date": first_date,
                    ":last_date": last_date,
                    ":project_id": pid,
                    ":harness": harness.map(Harness::as_str),
                    ":models_json": models_json,
                },
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            for item in m_rows {
                let key = item?;
                if let Some(&idx) = key_to_idx.get(&key) {
                    if !is_seed[idx] {
                        is_seed[idx] = true;
                        seed_indices.push(idx);
                    }
                }
            }
        }

        if let Some(effort_hits) = self.find_matching_effort_sessions(
            harness,
            Some(pid),
            search,
            (from_ms, to_ms),
            Some(SUBTREE_CLOSURE_MAX_KEYS),
        )? {
            for key in effort_hits {
                extra_matches.insert(key.clone());
                if let Some(&idx) = key_to_idx.get(&key) {
                    if !is_seed[idx] {
                        is_seed[idx] = true;
                        seed_indices.push(idx);
                    }
                }
            }
        } else {
            return Ok(None);
        }

        if let Some(agent_hits) = self.find_matching_agent_sessions(
            harness,
            Some(pid),
            search,
            (from_ms, to_ms),
            Some(SUBTREE_CLOSURE_MAX_KEYS),
        )? {
            for key in agent_hits {
                extra_matches.insert(key.clone());
                if let Some(&idx) = key_to_idx.get(&key) {
                    if !is_seed[idx] {
                        is_seed[idx] = true;
                        seed_indices.push(idx);
                    }
                }
            }
        } else {
            return Ok(None);
        }

        if seed_indices.is_empty() {
            return Ok(Some((Vec::new(), extra_matches)));
        }

        // Exact undirected parent+child closure within the project in Rust (~0.05 ms vs ~10 ms SQL CTE).
        let mut parent_of: Vec<Option<usize>> = vec![None; n];
        let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (i, r) in all_rows.iter().enumerate() {
            if let Some(parent_id) = r.parent_session_id.as_deref() {
                if let Some(&p_idx) = key_to_idx.get(&(r.meta.harness, parent_id.to_owned())) {
                    parent_of[i] = Some(p_idx);
                    children_of[p_idx].push(i);
                }
            }
        }

        let mut in_closure = vec![false; n];
        let mut closed_indices: Vec<usize> = Vec::with_capacity(seed_indices.len());
        let mut q_head = 0usize;
        for idx in seed_indices {
            if !in_closure[idx] {
                in_closure[idx] = true;
                closed_indices.push(idx);
            }
        }
        while q_head < closed_indices.len() {
            let u = closed_indices[q_head];
            q_head += 1;
            if let Some(p) = parent_of[u] {
                if !in_closure[p] {
                    in_closure[p] = true;
                    closed_indices.push(p);
                    if closed_indices.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(None);
                    }
                }
            }
            for &c in &children_of[u] {
                if !in_closure[c] {
                    in_closure[c] = true;
                    closed_indices.push(c);
                    if closed_indices.len() > SUBTREE_CLOSURE_MAX_KEYS {
                        return Ok(None);
                    }
                }
            }
        }

        closed_indices.sort_unstable_by(|&a, &b| {
            all_rows[a]
                .meta
                .harness
                .as_str()
                .cmp(all_rows[b].meta.harness.as_str())
                .then_with(|| {
                    all_rows[a]
                        .meta
                        .session_id
                        .cmp(&all_rows[b].meta.session_id)
                })
        });

        let pairs: Vec<(&str, &str)> = closed_indices
            .iter()
            .map(|&idx| {
                (
                    all_rows[idx].meta.harness.as_str(),
                    all_rows[idx].meta.session_id.as_str(),
                )
            })
            .collect();
        let keys_json = serde_json::to_string(&pairs)?;
        let mut closed_key_map: HashMap<(Harness, String), usize> =
            HashMap::with_capacity(closed_indices.len());
        let mut slots: Vec<Option<ProjMetaRow>> = all_rows.into_iter().map(Some).collect();
        let mut meta_rows: Vec<ProjMetaRow> = Vec::with_capacity(closed_indices.len());
        for (pos, &idx) in closed_indices.iter().enumerate() {
            if let Some(row) = slots[idx].take() {
                closed_key_map.insert((row.meta.harness, row.meta.session_id.clone()), pos);
                meta_rows.push(row);
            }
        }

        let mut accs = vec![StreamingUsageAcc::default(); meta_rows.len()];
        self.load_hours_streaming(
            &keys_json,
            &closed_key_map,
            &mut accs,
            hidden_ids,
            (from_ms, to_ms),
            (full_start, full_end),
            true,
        )?;

        let mut candidates = Vec::with_capacity(meta_rows.len());
        let mut legacy_effort_stmt: Option<rusqlite::CachedStatement<'_>> = None;
        for (row, mut acc) in meta_rows.into_iter().zip(accs) {
            let (started_ms, last_active_ms) = if has_range {
                (
                    acc.first_ms.unwrap_or(row.meta.started_ms),
                    acc.last_ms.unwrap_or(row.meta.last_active_ms),
                )
            } else {
                (
                    acc.first_ms
                        .map_or(row.meta.started_ms, |f| f.min(row.meta.started_ms)),
                    acc.last_ms
                        .map_or(row.meta.last_active_ms, |l| l.max(row.meta.last_active_ms)),
                )
            };
            let active_in_range = acc.has_rows
                || (row.meta.last_active_ms >= from_ms && row.meta.last_active_ms <= to_ms);
            if acc.requests > 0 && acc.efforts.is_empty() {
                if let Some(leg) = row.lineage_effort.as_deref() {
                    let stmt = match legacy_effort_stmt.as_mut() {
                        Some(s) => s,
                        None => legacy_effort_stmt.insert(self.conn.prepare_cached(
                            "SELECT EXISTS(
                                 SELECT 1 FROM events e INDEXED BY events_session
                                 WHERE (e.harness, e.session_id) = (?1, ?2)
                                   AND e.effort IS NOT NULL AND e.effort != ''
                             )",
                        )?),
                    };
                    let has_ev_effort: bool = stmt.query_row(
                        params![row.meta.harness.as_str(), row.meta.session_id.as_str()],
                        |r| r.get(0),
                    )?;
                    if !has_ev_effort {
                        for part in leg.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            acc.efforts.push(part.to_owned());
                        }
                    }
                }
            }
            acc.models.sort_unstable();
            acc.models.dedup();
            acc.efforts.sort_unstable();
            acc.efforts.dedup();
            let mut meta = row.meta;
            meta.started_ms = started_ms;
            meta.last_active_ms = last_active_ms;
            candidates.push(CandidateNode {
                row: SessionRow {
                    meta,
                    rating: row.rating,
                    cost_usd: acc.cost_usd,
                    tokens: acc.tokens,
                    requests: acc.requests,
                    tool_calls: acc.tool_calls,
                    models: acc.models,
                    efforts: acc.efforts,
                    project_name: project_name.clone(),
                    busy_ms: row.busy_ms,
                    awaiting_user_ms: row.awaiting_user_ms,
                    imported_from: None,
                    estimated_cost_usd: acc.estimated_cost_usd,
                    unpriced_requests: acc.unpriced_requests,
                    parent_session_id: row.parent_session_id,
                    parent_call_id: row.parent_call_id,
                    agent_role: row.agent_role,
                    agent_path: row.agent_path,
                    session_kind: row.session_kind,
                    child_count: None,
                    own: None,
                    children: None,
                    matched_child_ids: None,
                    agent_breakdown: None,
                    matched_agent_ids: None,
                },
                active_in_range,
                extra_search_match: false,
            });
        }
        Ok(Some((candidates, extra_matches)))
    }

    /// Path 2: Bounded Activity-Window Closure for `sort == Time` (`offset + limit <= 500`).
    #[allow(clippy::too_many_arguments)]
    fn try_sessions_grouped_windowed(
        &self,
        query: &SessionQuery,
        canonical_project: Option<&str>,
        search: &str,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        has_range: bool,
        min_last_active_ms: i64,
        hit_count: Option<usize>,
    ) -> StoreResult<Option<Vec<SessionRow>>> {
        let wanted = query.offset.saturating_add(query.limit) as usize;
        let seek_offset = if search.is_empty() {
            (wanted * 4).max(200) as i64
        } else if let Some(hits) = hit_count {
            // Several hits may belong to one root, or be outside the selected range.
            // Allow 50% extra rows, bounded by the closure limit. Density
            // only affects cost: the trusted-root check below still guards pagination.
            let total: usize = self
                .conn
                .prepare_cached("SELECT COUNT(*) FROM sessions")?
                .query_row([], |row| row.get(0))?;
            let estimate = total
                .saturating_mul(wanted + wanted.div_ceil(2))
                .div_ceil(hits);
            estimate.clamp(600, SUBTREE_CLOSURE_MAX_KEYS - 1) as i64
        } else {
            (wanted * 12).max(600) as i64
        };
        let base_floor = from_ms.max(min_last_active_ms);
        let has_legacy_hours = self.has_legacy_session_hours()?;

        let floor_candidate: Option<i64> =
            if let Some(pid) = canonical_project.filter(|p| *p != UNKNOWN_PROJECT) {
                self.conn
                    .prepare_cached(
                        "SELECT last_active_ms FROM sessions INDEXED BY sessions_project_active
                         WHERE project_id = ?1 AND last_active_ms BETWEEN ?2 AND ?3
                         ORDER BY last_active_ms DESC LIMIT 1 OFFSET ?4",
                    )?
                    .query_row(params![pid, base_floor, to_ms, seek_offset], |r| r.get(0))
                    .optional()?
            } else if canonical_project.is_none() {
                self.conn
                    .prepare_cached(
                        "SELECT last_active_ms FROM sessions
                         WHERE last_active_ms BETWEEN ?1 AND ?2
                           AND (?3 IS NULL OR harness = ?3)
                         ORDER BY last_active_ms DESC LIMIT 1 OFFSET ?4",
                    )?
                    .query_row(
                        params![
                            base_floor,
                            to_ms,
                            query.harness.map(Harness::as_str),
                            seek_offset
                        ],
                        |r| r.get(0),
                    )
                    .optional()?
            } else {
                None
            };

        let Some(floor_ms) = floor_candidate.filter(|&f| f > base_floor) else {
            return Ok(None);
        };

        let floor_hour = heavy_reads::hour_floor(floor_ms).max(full_start);
        let mut active_seeds: HashSet<(Harness, String)> = HashSet::new();

        // 1. Metadata sessions with `last_active_ms in [floor_ms, to_ms]`.
        if let Some(pid) = canonical_project.filter(|p| *p != UNKNOWN_PROJECT) {
            let mut stmt = self.conn.prepare_cached(
                "SELECT harness, session_id FROM sessions INDEXED BY sessions_project_active
                 WHERE project_id = ?1 AND last_active_ms BETWEEN ?2 AND ?3
                   AND (?4 IS NULL OR harness = ?4)",
            )?;
            let rows = stmt.query_map(
                params![pid, floor_ms, to_ms, query.harness.map(Harness::as_str)],
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            for item in rows {
                active_seeds.insert(item?);
            }
        } else {
            let mut stmt = self.conn.prepare_cached(
                "SELECT harness, session_id FROM sessions
                 WHERE last_active_ms BETWEEN ?1 AND ?2
                   AND (?3 IS NULL OR harness = ?3)
                   AND (?4 IS NULL OR COALESCE(project_id, '__unknown__') = ?4)",
            )?;
            let rows = stmt.query_map(
                params![
                    floor_ms,
                    to_ms,
                    query.harness.map(Harness::as_str),
                    canonical_project
                ],
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            for item in rows {
                active_seeds.insert(item?);
            }
        }

        // 2. Hourly rollups active in `[floor_ms, to_ms]` (catches sessions whose latest
        // activity is > to_ms, stale `sessions.last_active_ms`, or event-only sessions).
        if floor_hour < full_end {
            let sql_hours = if has_legacy_hours {
                "SELECT harness, session_id FROM read_session_hours
                 WHERE hour_ms >= :floor_hour AND hour_ms < :full_end AND last_ms >= :floor_ms
                   AND (:harness IS NULL OR harness = :harness)
                   AND (:project_id IS NULL OR project_key IN (:project_id, ''))
                 UNION
                 SELECT harness, session_id FROM read_session_hours_routes
                 WHERE hour_ms >= :floor_hour AND hour_ms < :full_end AND last_ms >= :floor_ms
                   AND (:harness IS NULL OR harness = :harness)
                   AND (:project_id IS NULL OR project_key IN (:project_id, ''))"
            } else {
                "SELECT harness, session_id FROM read_session_hours_routes
                 WHERE hour_ms >= :floor_hour AND hour_ms < :full_end AND last_ms >= :floor_ms
                   AND (:harness IS NULL OR harness = :harness)
                   AND (:project_id IS NULL OR project_key IN (:project_id, ''))"
            };
            let mut h_stmt = self.conn.prepare_cached(sql_hours)?;
            let rows = h_stmt.query_map(
                named_params! {
                    ":floor_hour": floor_hour,
                    ":full_end": full_end,
                    ":floor_ms": floor_ms,
                    ":harness": query.harness.map(Harness::as_str),
                    ":project_id": canonical_project,
                },
                |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
            )?;
            for item in rows {
                active_seeds.insert(item?);
                if active_seeds.len() > SUBTREE_CLOSURE_MAX_KEYS {
                    return Ok(None);
                }
            }
        }

        // 3. Partial boundary hours intersecting `[floor_ms, to_ms]`.
        for (b_from, b_to) in [
            (from_ms.max(floor_ms), (full_start - 1).min(to_ms)),
            (full_start.max(full_end).max(floor_ms), to_ms),
        ] {
            if b_from <= b_to {
                let mut e_stmt = self.conn.prepare_cached(
                    "SELECT DISTINCT harness, session_id FROM events INDEXED BY events_ts
                     WHERE ts_ms BETWEEN ?1 AND ?2
                       AND (?3 IS NULL OR harness = ?3)
                       AND (?4 IS NULL OR project_id IS NULL OR project_id = ?4)",
                )?;
                let rows = e_stmt.query_map(
                    params![
                        b_from,
                        b_to,
                        query.harness.map(Harness::as_str),
                        canonical_project
                    ],
                    |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
                )?;
                for item in rows {
                    active_seeds.insert(item?);
                }
            }
        }

        if active_seeds.is_empty() {
            return Ok(None);
        }

        let Some(mut candidates) = self.load_closure_candidates_for_seeds(
            active_seeds,
            SUBTREE_CLOSURE_MAX_KEYS,
            canonical_project,
            (from_ms, to_ms),
            (full_start, full_end),
            has_range,
            true,
        )?
        else {
            return Ok(None);
        };
        let mut extra_matches = HashSet::new();
        if !search.is_empty() {
            if let Some(effort_hits) = self.find_matching_effort_sessions(
                query.harness,
                canonical_project,
                search,
                (from_ms, to_ms),
                None,
            )? {
                extra_matches.extend(effort_hits);
            }
            if let Some(agent_hits) = self.find_matching_agent_sessions(
                query.harness,
                canonical_project,
                search,
                (from_ms, to_ms),
                None,
            )? {
                extra_matches.extend(agent_hits);
            }
        }
        self.pull_inactive_ancestors(&mut candidates, canonical_project)?;
        let has_parent_calls = candidates.iter().any(|c| c.row.parent_call_id.is_some());
        let spawn_claims = if has_parent_calls {
            self.load_spawn_claims()?
        } else {
            HashMap::new()
        };
        let mut tasks = build_task_forest(candidates, &spawn_claims);
        tasks.retain_mut(|t| {
            t.meta.last_active_ms >= min_last_active_ms
                && (search.is_empty() || filter_task_by_search(t, search, &extra_matches))
        });

        let trusted = tasks
            .iter()
            .filter(|t| t.meta.last_active_ms >= floor_ms)
            .count();
        if trusted < wanted {
            return Ok(None);
        }

        sort_session_rows(&mut tasks, SessionSort::Time);
        let mut page: Vec<SessionRow> = tasks
            .into_iter()
            .skip(query.offset as usize)
            .take(query.limit as usize)
            .collect();
        self.populate_models_and_hydrate(
            &mut page, from_ms, to_ms, full_start, full_end, search, None, true,
        )?;
        Ok(Some(page))
    }

    /// Expand lineage closure for `seeds` and load candidates in a single streaming SQL query
    /// when no legacy or partial-edge hours exist (eliminates intermediate JSON round-trip),
    /// falling back to `expand_lineage_closure` + `load_candidates_for_keys` otherwise.
    #[allow(clippy::too_many_arguments)]
    fn load_closure_candidates_for_seeds(
        &self,
        seeds: HashSet<(Harness, String)>,
        max_keys: usize,
        canonical_project: Option<&str>,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        has_range: bool,
        include_models: bool,
    ) -> StoreResult<Option<Vec<CandidateNode>>> {
        if seeds.is_empty() {
            return Ok(Some(Vec::new()));
        }
        if seeds.len() > max_keys {
            return Ok(None);
        }
        let has_legacy_hours = self.has_legacy_session_hours()?;
        let has_edge_hours = from_ms < full_start || to_ms.saturating_add(1) > full_end;
        if !has_legacy_hours && !has_edge_hours && full_start < full_end {
            let pairs: Vec<(&str, &str)> = seeds
                .iter()
                .map(|(h, id)| (h.as_str(), id.as_str()))
                .collect();
            let seeds_json = serde_json::to_string(&pairs)?;
            return self.load_candidates_single_pass_sql(
                &seeds_json,
                true,
                Some(max_keys),
                canonical_project,
                (from_ms, to_ms),
                (full_start, full_end),
                has_range,
                include_models,
            );
        }
        let Some(closed) = self.expand_lineage_closure(seeds, max_keys)? else {
            return Ok(None);
        };
        let candidates = self.load_candidates_for_keys(
            &closed,
            canonical_project,
            (from_ms, to_ms),
            (full_start, full_end),
            has_range,
            include_models,
        )?;
        Ok(Some(candidates))
    }

    /// Walk UP `session_lineages` (`parent_session_id`) to reach every ancestor and
    /// walk DOWN `session_lineages_parent` to collect every descendant of touched trees
    /// in a single SQLite `WITH RECURSIVE` CTE (eliminates hundreds of per-key round-trips).
    fn expand_lineage_closure(
        &self,
        seeds: HashSet<(Harness, String)>,
        max_keys: usize,
    ) -> StoreResult<Option<Vec<(Harness, String)>>> {
        if seeds.is_empty() {
            return Ok(Some(Vec::new()));
        }
        if seeds.len() > max_keys {
            return Ok(None);
        }
        let pairs: Vec<(&str, &str)> = seeds
            .iter()
            .map(|(h, id)| (h.as_str(), id.as_str()))
            .collect();
        let seeds_json = serde_json::to_string(&pairs)?;
        let limit = (max_keys as i64).saturating_add(1);
        let mut stmt = self.conn.prepare_cached(
            "WITH RECURSIVE
             seed(harness, session_id) AS MATERIALIZED (
                 SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]')
                 FROM json_each(:seeds_json)
             ),
             up(harness, session_id) AS (
                 SELECT harness, session_id FROM seed
                 UNION
                 SELECT l.harness, l.parent_session_id
                 FROM up u
                 JOIN session_lineages l
                   ON l.harness = u.harness AND l.session_id = u.session_id
                 WHERE l.parent_session_id IS NOT NULL
                   AND l.parent_session_id != ''
                   AND l.parent_session_id != u.session_id
             ),
             down(harness, session_id) AS (
                 SELECT harness, session_id FROM up
                 UNION
                 SELECT l.harness, l.session_id
                 FROM down d
                 JOIN session_lineages l INDEXED BY session_lineages_parent
                   ON l.harness = d.harness AND l.parent_session_id = d.session_id
             )
             SELECT harness, session_id FROM down LIMIT :limit",
        )?;
        let rows = stmt.query_map(
            named_params! {
                ":seeds_json": seeds_json,
                ":limit": limit,
            },
            |r| Ok((read_harness(r, 0)?, r.get::<_, String>(1)?)),
        )?;
        let mut sorted = Vec::with_capacity(seeds.len());
        for item in rows {
            sorted.push(item?);
            if sorted.len() > max_keys {
                return Ok(None);
            }
        }
        sorted.sort_unstable_by(|a, b| a.0.as_str().cmp(b.0.as_str()).then_with(|| a.1.cmp(&b.1)));
        Ok(Some(sorted))
    }

    /// Stream hourly/edge usage for `keys_json` directly into per-key Rust accumulators with
    /// zero SQLite `GROUP BY` / `json_group_array(DISTINCT)` / automatic-index temp B-trees.
    #[allow(clippy::too_many_arguments)]
    fn load_hours_streaming(
        &self,
        keys_json: &str,
        key_map: &HashMap<(Harness, String), usize>,
        accs: &mut [StreamingUsageAcc],
        hidden_ids: &HashSet<String>,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        include_models: bool,
    ) -> StoreResult<()> {
        let has_legacy_hours = self.has_legacy_session_hours()?;
        let has_edge_hours = from_ms < full_start || to_ms.saturating_add(1) > full_end;

        // Helper closure to fold one hour row into `accs[idx]`.
        let fold_hour = |conn: &rusqlite::Connection,
                         acc: &mut StreamingUsageAcc,
                         h: Harness,
                         sid: &str,
                         model: &str,
                         proj_key: &str,
                         first_ms: i64,
                         last_ms: i64,
                         cost_usd: f64,
                         tokens: TokenCounts,
                         requests: u64,
                         tool_calls: u64,
                         est_opt: Option<f64>,
                         unp_opt: Option<u64>,
                         efforts_opt: Option<String>,
                         hour_ms: i64,
                         local_date: &str,
                         route: Option<&str>|
         -> StoreResult<()> {
            acc.has_rows = true;
            acc.first_ms = Some(acc.first_ms.map_or(first_ms, |f| f.min(first_ms)));
            acc.last_ms = Some(acc.last_ms.map_or(last_ms, |l| l.max(last_ms)));
            if !proj_key.is_empty() {
                match acc.event_project_id.as_deref() {
                    Some(cur) if cur >= proj_key => {}
                    _ => acc.event_project_id = Some(proj_key.to_owned()),
                }
            }
            acc.cost_usd += cost_usd;
            acc.tokens.add(&tokens);
            acc.requests += requests;
            acc.tool_calls += tool_calls;
            if include_models {
                let clean = if model.ends_with(']') {
                    ServiceTier::identity(model)
                } else {
                    std::borrow::Cow::Borrowed(model)
                };
                if !acc.models.iter().any(|m| m == clean.as_ref()) {
                    acc.models.push(clean.into_owned());
                }
            }
            let (est, unp) = if let (Some(e), Some(u)) = (est_opt, unp_opt) {
                (e, u)
            } else {
                let mut stmt = conn.prepare_cached(
                    "SELECT TOTAL(CASE WHEN e.price_source = 2 THEN e.cost_usd ELSE 0.0 END),
                            SUM(COALESCE(e.price_source, e.priced) = 0)
                     FROM routed_events e
                     WHERE (e.harness, e.session_id) = (?1, ?2)
                       AND e.ts_ms >= ?3 AND e.ts_ms < ?4
                       AND e.local_date = ?5 AND e.model = ?6
                       AND COALESCE(e.project_id, '') = ?7
                       AND (?8 IS NULL OR e.route = ?8)",
                )?;
                let (e_fb, u_fb): (f64, i64) = stmt.query_row(
                    params![
                        h.as_str(),
                        sid,
                        hour_ms,
                        hour_ms + 3_600_000,
                        local_date,
                        model,
                        proj_key,
                        route
                    ],
                    |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0))),
                )?;
                (
                    est_opt.unwrap_or(e_fb),
                    unp_opt.unwrap_or(u_fb.max(0) as u64),
                )
            };
            acc.estimated_cost_usd += est;
            acc.unpriced_requests += unp;

            let eff_csv = match efforts_opt {
                Some(s) => s,
                None => {
                    let mut stmt = conn.prepare_cached(
                        "SELECT COALESCE(group_concat(DISTINCT NULLIF(e.effort, '')), '')
                         FROM events e INDEXED BY events_session
                         WHERE (e.harness, e.session_id) = (?1, ?2)
                           AND e.ts_ms >= ?3 AND e.ts_ms < ?4
                           AND e.local_date = ?5 AND e.model = ?6
                           AND COALESCE(e.project_id, '') = ?7",
                    )?;
                    stmt.query_row(
                        params![
                            h.as_str(),
                            sid,
                            hour_ms,
                            hour_ms + 3_600_000,
                            local_date,
                            model,
                            proj_key
                        ],
                        |r| r.get::<_, String>(0),
                    )?
                }
            };
            if !eff_csv.is_empty() {
                for part in eff_csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if !acc.efforts.iter().any(|e| e == part) {
                        acc.efforts.push(part.to_owned());
                    }
                }
            }
            Ok(())
        };

        // 1. Primary routed hourly rollups (PK `(harness, session_id, hour_ms, ...)`).
        if full_start < full_end {
            let mut stmt = self.conn.prepare_cached(
                "WITH target(harness, session_id) AS (
                     SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]')
                     FROM json_each(:keys_json)
                 )
                 SELECT s.harness, s.session_id, s.model, s.first_ms, s.last_ms,
                        s.cost_usd, s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning,
                        s.requests, s.tool_calls, s.estimated_cost_usd, s.unpriced_requests,
                        s.project_key, s.efforts, s.hour_ms, s.local_date, s.route
                 FROM target t CROSS JOIN read_session_hours_routes s
                   ON (s.harness, s.session_id) = (t.harness, t.session_id)
                 WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end",
            )?;
            let mut rows = stmt.query(named_params! {
                ":keys_json": keys_json,
                ":full_start": full_start,
                ":full_end": full_end,
            })?;
            let mut key_buf = String::new();
            let mut prev_h: Option<Harness> = None;
            let mut prev_idx: Option<usize> = None;
            while let Some(row) = rows.next()? {
                let proj_key = row.get_ref(16)?.as_str().map_err(rusqlite::Error::from)?;
                if !proj_key.is_empty() && !hidden_ids.is_empty() && hidden_ids.contains(proj_key) {
                    continue;
                }
                let h = read_harness(row, 0)?;
                let sid = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
                let idx = if prev_h == Some(h) && key_buf == sid {
                    match prev_idx {
                        Some(i) => i,
                        None => continue,
                    }
                } else {
                    prev_h = Some(h);
                    key_buf.clear();
                    key_buf.push_str(sid);
                    prev_idx = key_map.get(&(h, key_buf.clone())).copied();
                    match prev_idx {
                        Some(i) => i,
                        None => continue,
                    }
                };
                let model = row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?;
                let local_date = row.get_ref(19)?.as_str().map_err(rusqlite::Error::from)?;
                let route = row.get_ref(20)?.as_str().map_err(rusqlite::Error::from)?;
                fold_hour(
                    &self.conn,
                    &mut accs[idx],
                    h,
                    sid,
                    model,
                    proj_key,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    read_tokens(row, 6)?,
                    row.get(12)?,
                    row.get(13)?,
                    row.get(14)?,
                    row.get(15)?,
                    row.get(17)?,
                    row.get(18)?,
                    local_date,
                    Some(route),
                )?;
            }

            // 2. Legacy pre-route hourly rollups (skipped in O(1) when empty).
            if has_legacy_hours {
                let mut l_stmt = self.conn.prepare_cached(
                    "WITH target(harness, session_id) AS (
                         SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]')
                         FROM json_each(:keys_json)
                     )
                     SELECT s.harness, s.session_id, s.model, s.first_ms, s.last_ms,
                            s.cost_usd, s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning,
                            s.requests, s.tool_calls, s.estimated_cost_usd, s.unpriced_requests,
                            s.project_key, s.efforts, s.hour_ms, s.local_date
                     FROM target t CROSS JOIN read_session_hours s
                       ON (s.harness, s.session_id) = (t.harness, t.session_id)
                     WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end",
                )?;
                let mut rows = l_stmt.query(named_params! {
                    ":keys_json": keys_json,
                    ":full_start": full_start,
                    ":full_end": full_end,
                })?;
                while let Some(row) = rows.next()? {
                    let proj_key = row.get_ref(16)?.as_str().map_err(rusqlite::Error::from)?;
                    if !proj_key.is_empty()
                        && !hidden_ids.is_empty()
                        && hidden_ids.contains(proj_key)
                    {
                        continue;
                    }
                    let h = read_harness(row, 0)?;
                    let sid: String = row.get(1)?;
                    let Some(&idx) = key_map.get(&(h, sid.clone())) else {
                        continue;
                    };
                    let model = row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?;
                    let local_date = row.get_ref(19)?.as_str().map_err(rusqlite::Error::from)?;
                    fold_hour(
                        &self.conn,
                        &mut accs[idx],
                        h,
                        &sid,
                        model,
                        proj_key,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        read_tokens(row, 6)?,
                        row.get(12)?,
                        row.get(13)?,
                        row.get(14)?,
                        row.get(15)?,
                        row.get(17)?,
                        row.get(18)?,
                        local_date,
                        None,
                    )?;
                }
            }
        }

        // 3. Partial boundary hours (skipped when range is aligned to full hours / unbounded).
        if has_edge_hours {
            let mut e_stmt = self.conn.prepare_cached(
                "WITH target(harness, session_id) AS (
                     SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]')
                     FROM json_each(:keys_json)
                 ),
                 edge(from_ms, to_ms) AS (
                     VALUES (:from_ms, MIN(:full_start - 1, :to_ms)),
                            (MAX(:full_start, :full_end), :to_ms)
                 )
                 SELECT e.harness, e.session_id, e.model, e.ts_ms,
                        COALESCE(e.cost_usd, 0.0), e.input, e.output, e.cache_read, e.cache_write,
                        e.cache_write_1h, e.reasoning, e.tool_calls,
                        CASE WHEN e.price_source = 2 THEN COALESCE(e.cost_usd, 0.0) ELSE 0.0 END,
                        COALESCE(e.price_source, e.priced) = 0,
                        COALESCE(e.project_id, ''),
                        COALESCE(e.effort, '')
                 FROM target t CROSS JOIN edge b CROSS JOIN events e INDEXED BY events_session
                   ON (e.harness, e.session_id) = (t.harness, t.session_id)
                 WHERE b.from_ms <= b.to_ms AND e.ts_ms BETWEEN b.from_ms AND b.to_ms",
            )?;
            let mut rows = e_stmt.query(named_params! {
                ":keys_json": keys_json,
                ":from_ms": from_ms,
                ":to_ms": to_ms,
                ":full_start": full_start,
                ":full_end": full_end,
            })?;
            while let Some(row) = rows.next()? {
                let proj_key = row.get_ref(14)?.as_str().map_err(rusqlite::Error::from)?;
                if !proj_key.is_empty() && !hidden_ids.is_empty() && hidden_ids.contains(proj_key) {
                    continue;
                }
                let h = read_harness(row, 0)?;
                let sid: String = row.get(1)?;
                let Some(&idx) = key_map.get(&(h, sid)) else {
                    continue;
                };
                let acc = &mut accs[idx];
                let ts: i64 = row.get(3)?;
                let cost_usd: f64 = row.get(4)?;
                let tokens = read_tokens(row, 5)?;
                let tool_calls: u64 = row.get(11)?;
                let est_cost: f64 = row.get(12)?;
                let unpriced: bool = row.get(13)?;
                let model = row.get_ref(2)?.as_str().map_err(rusqlite::Error::from)?;
                let effort = row.get_ref(15)?.as_str().map_err(rusqlite::Error::from)?;

                acc.has_rows = true;
                acc.first_ms = Some(acc.first_ms.map_or(ts, |f| f.min(ts)));
                acc.last_ms = Some(acc.last_ms.map_or(ts, |l| l.max(ts)));
                if !proj_key.is_empty() {
                    match acc.event_project_id.as_deref() {
                        Some(cur) if cur >= proj_key => {}
                        _ => acc.event_project_id = Some(proj_key.to_owned()),
                    }
                }
                acc.cost_usd += cost_usd;
                acc.tokens.add(&tokens);
                acc.requests += 1;
                acc.tool_calls += tool_calls;
                acc.estimated_cost_usd += est_cost;
                if unpriced {
                    acc.unpriced_requests += 1;
                }
                if include_models {
                    let clean = if model.ends_with(']') {
                        ServiceTier::identity(model)
                    } else {
                        std::borrow::Cow::Borrowed(model)
                    };
                    if !acc.models.iter().any(|m| m == clean.as_ref()) {
                        acc.models.push(clean.into_owned());
                    }
                }
                let eff = effort.trim();
                if !eff.is_empty() && !acc.efforts.iter().any(|e| e == eff) {
                    acc.efforts.push(eff.to_owned());
                }
            }
        }

        Ok(())
    }

    /// Single-pass streaming SQL query that optionally expands the lineage closure CTE and
    /// streams `(sessions LEFT JOIN session_lineages LEFT JOIN read_session_hours_routes)`
    /// directly into Rust without temp B-trees or intermediate JSON round-trips.
    #[allow(clippy::too_many_arguments)]
    fn load_candidates_single_pass_sql(
        &self,
        keys_json: &str,
        expand_closure: bool,
        max_keys: Option<usize>,
        canonical_project: Option<&str>,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        has_range: bool,
        include_models: bool,
    ) -> StoreResult<Option<Vec<CandidateNode>>> {
        let mut hidden_ids: HashSet<String> = HashSet::new();
        let mut proj_names: HashMap<String, Option<String>> = HashMap::new();
        {
            let mut p_stmt = self
                .conn
                .prepare_cached("SELECT id, name, COALESCE(hidden, 0) FROM projects")?;
            let p_rows = p_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })?;
            for item in p_rows {
                let (id, name, hidden) = item?;
                if hidden {
                    hidden_ids.insert(id.clone());
                }
                proj_names.insert(id, name);
            }
        }

        let sql = if expand_closure {
            "WITH RECURSIVE
             seed(harness, session_id) AS MATERIALIZED (
                 SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]')
                 FROM json_each(:keys_json)
             ),
             up(harness, session_id) AS (
                 SELECT harness, session_id FROM seed
                 UNION
                 SELECT l.harness, l.parent_session_id
                 FROM up u
                 JOIN session_lineages l
                   ON l.harness = u.harness AND l.session_id = u.session_id
                 WHERE l.parent_session_id IS NOT NULL
                   AND l.parent_session_id != ''
                   AND l.parent_session_id != u.session_id
             ),
             target(harness, session_id) AS (
                 SELECT harness, session_id FROM up
                 UNION
                 SELECT l.harness, l.session_id
                 FROM target d
                 JOIN session_lineages l INDEXED BY session_lineages_parent
                   ON l.harness = d.harness AND l.parent_session_id = d.session_id
             )
             SELECT t.harness, t.session_id,
                    m.session_id IS NOT NULL,
                    m.cwd, m.git_branch, m.title, m.started_ms, m.last_active_ms,
                    m.source_path, m.project_id, m.rating, m.busy_ms, m.awaiting_user_ms,
                    l.parent_session_id, l.agent_role, l.agent_path, l.session_kind,
                    l.effort, l.parent_call_id,
                    s.model, s.first_ms, s.last_ms,
                    s.cost_usd, s.input, s.output, s.cache_read, s.cache_write,
                    s.cache_write_1h, s.reasoning, s.requests, s.tool_calls,
                    s.estimated_cost_usd, s.unpriced_requests,
                    s.project_key, s.efforts, s.hour_ms, s.local_date, s.route
             FROM target t
             LEFT JOIN sessions m USING (harness, session_id)
             LEFT JOIN session_lineages l USING (harness, session_id)
             LEFT JOIN read_session_hours_routes s
               ON (s.harness, s.session_id) = (t.harness, t.session_id)
               AND s.hour_ms >= :full_start AND s.hour_ms < :full_end"
        } else {
            "WITH target(harness, session_id) AS (
                 SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]')
                 FROM json_each(:keys_json)
             )
             SELECT t.harness, t.session_id,
                    m.session_id IS NOT NULL,
                    m.cwd, m.git_branch, m.title, m.started_ms, m.last_active_ms,
                    m.source_path, m.project_id, m.rating, m.busy_ms, m.awaiting_user_ms,
                    l.parent_session_id, l.agent_role, l.agent_path, l.session_kind,
                    l.effort, l.parent_call_id,
                    s.model, s.first_ms, s.last_ms,
                    s.cost_usd, s.input, s.output, s.cache_read, s.cache_write,
                    s.cache_write_1h, s.reasoning, s.requests, s.tool_calls,
                    s.estimated_cost_usd, s.unpriced_requests,
                    s.project_key, s.efforts, s.hour_ms, s.local_date, s.route
             FROM target t
             LEFT JOIN sessions m USING (harness, session_id)
             LEFT JOIN session_lineages l USING (harness, session_id)
             LEFT JOIN read_session_hours_routes s
               ON (s.harness, s.session_id) = (t.harness, t.session_id)
               AND s.hour_ms >= :full_start AND s.hour_ms < :full_end"
        };

        let mut stmt = self.conn.prepare_cached(sql)?;
        let mut rows = stmt.query(named_params! {
            ":keys_json": keys_json,
            ":full_start": full_start,
            ":full_end": full_end,
        })?;

        struct PendingCand {
            harness: Harness,
            session_id: String,
            has_meta: bool,
            cwd: Option<String>,
            git_branch: Option<String>,
            title: Option<String>,
            meta_started: Option<i64>,
            meta_last: Option<i64>,
            source_path: Option<String>,
            meta_project_id: Option<String>,
            rating: Option<i8>,
            busy_ms: Option<u64>,
            awaiting_user_ms: Option<u64>,
            parent_session_id: Option<String>,
            agent_role: Option<String>,
            agent_path: Option<String>,
            session_kind: Option<SessionKind>,
            lineage_effort: Option<String>,
            parent_call_id: Option<String>,
            acc: StreamingUsageAcc,
        }

        let mut out = Vec::new();
        let mut cur: Option<PendingCand> = None;
        let mut unique_keys = 0usize;

        let flush = |slot: &mut Option<PendingCand>,
                     conn: &rusqlite::Connection,
                     out: &mut Vec<CandidateNode>|
         -> StoreResult<()> {
            let Some(mut p) = slot.take() else {
                return Ok(());
            };
            if !p.acc.has_rows && !p.has_meta {
                return Ok(());
            }
            let eff_project_id = if p.cwd.is_some() {
                p.meta_project_id
            } else {
                p.acc.event_project_id
            };
            if let Some(ref pid) = eff_project_id {
                if hidden_ids.contains(pid) {
                    return Ok(());
                }
            }
            if let Some(req_pid) = canonical_project {
                let eff_str = eff_project_id.as_deref().unwrap_or(UNKNOWN_PROJECT);
                if eff_str != req_pid {
                    return Ok(());
                }
            }
            let (started_ms, last_active_ms) = if has_range {
                (
                    p.acc.first_ms.or(p.meta_started).unwrap_or(0),
                    p.acc.last_ms.or(p.meta_last).unwrap_or(0),
                )
            } else {
                let s = match (p.meta_started, p.acc.first_ms) {
                    (Some(a), Some(b)) => a.min(b),
                    (Some(a), None) | (None, Some(a)) => a,
                    (None, None) => 0,
                };
                let l = match (p.meta_last, p.acc.last_ms) {
                    (Some(a), Some(b)) => a.max(b),
                    (Some(a), None) | (None, Some(a)) => a,
                    (None, None) => 0,
                };
                (s, l)
            };
            let active_in_range = p.acc.has_rows
                || (p.has_meta && p.meta_last.is_some_and(|ml| ml >= from_ms && ml <= to_ms));
            p.acc.models.sort_unstable();
            p.acc.models.dedup();
            if p.acc.requests > 0 && p.acc.efforts.is_empty() {
                if let Some(leg) = p.lineage_effort.as_deref() {
                    let mut stmt = conn.prepare_cached(
                        "SELECT EXISTS(
                             SELECT 1 FROM events e INDEXED BY events_session
                             WHERE (e.harness, e.session_id) = (?1, ?2)
                               AND e.effort IS NOT NULL AND e.effort != ''
                         )",
                    )?;
                    let has_ev_effort: bool = stmt
                        .query_row(params![p.harness.as_str(), p.session_id.as_str()], |r| {
                            r.get(0)
                        })?;
                    if !has_ev_effort {
                        for part in leg.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            p.acc.efforts.push(part.to_owned());
                        }
                    }
                }
            }
            p.acc.efforts.sort_unstable();
            p.acc.efforts.dedup();
            let project_name = eff_project_id
                .as_deref()
                .and_then(|pid| proj_names.get(pid))
                .cloned()
                .flatten();
            out.push(CandidateNode {
                row: SessionRow {
                    meta: SessionMeta {
                        harness: p.harness,
                        session_id: p.session_id,
                        cwd: p.cwd,
                        git_branch: p.git_branch,
                        title: p.title,
                        started_ms,
                        last_active_ms,
                        source_path: p.source_path,
                        project_id: eff_project_id,
                    },
                    rating: p.rating,
                    cost_usd: p.acc.cost_usd,
                    tokens: p.acc.tokens,
                    requests: p.acc.requests,
                    tool_calls: p.acc.tool_calls,
                    models: p.acc.models,
                    efforts: p.acc.efforts,
                    project_name,
                    busy_ms: p.busy_ms,
                    awaiting_user_ms: p.awaiting_user_ms,
                    imported_from: None,
                    estimated_cost_usd: p.acc.estimated_cost_usd,
                    unpriced_requests: p.acc.unpriced_requests,
                    parent_session_id: p.parent_session_id,
                    parent_call_id: p.parent_call_id,
                    agent_role: p.agent_role,
                    agent_path: p.agent_path,
                    session_kind: p.session_kind,
                    child_count: None,
                    own: None,
                    children: None,
                    matched_child_ids: None,
                    agent_breakdown: None,
                    matched_agent_ids: None,
                },
                active_in_range,
                extra_search_match: false,
            });
            Ok(())
        };

        while let Some(row) = rows.next()? {
            let h = read_harness(row, 0)?;
            let sid_ref = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            let same = cur
                .as_ref()
                .is_some_and(|p| p.harness == h && p.session_id == sid_ref);
            if !same {
                flush(&mut cur, &self.conn, &mut out)?;
                unique_keys += 1;
                if max_keys.is_some_and(|cap| unique_keys > cap) {
                    return Ok(None);
                }
                let sid = sid_ref.to_owned();
                let parent_session_id = row
                    .get::<_, Option<String>>(13)?
                    .map(|p| p.trim().to_owned())
                    .filter(|p| !p.is_empty() && p != &sid);
                let session_kind = row
                    .get::<_, Option<String>>(16)?
                    .as_deref()
                    .and_then(SessionKind::parse);
                let lineage_effort = row
                    .get::<_, Option<String>>(17)?
                    .filter(|s| !s.trim().is_empty());
                let parent_call_id = row
                    .get::<_, Option<String>>(18)?
                    .filter(|c| !c.trim().is_empty());
                cur = Some(PendingCand {
                    harness: h,
                    session_id: sid,
                    has_meta: row.get(2)?,
                    cwd: row.get(3)?,
                    git_branch: row.get(4)?,
                    title: row.get(5)?,
                    meta_started: row.get(6)?,
                    meta_last: row.get(7)?,
                    source_path: row.get(8)?,
                    meta_project_id: row.get(9)?,
                    rating: row.get(10)?,
                    busy_ms: row.get(11)?,
                    awaiting_user_ms: row.get(12)?,
                    parent_session_id,
                    agent_role: row.get(14)?,
                    agent_path: row.get(15)?,
                    session_kind,
                    lineage_effort,
                    parent_call_id,
                    acc: StreamingUsageAcc::default(),
                });
            }

            if let Some(model) = row
                .get_ref(19)?
                .as_str_or_null()
                .map_err(rusqlite::Error::from)?
            {
                let proj_key = row.get_ref(33)?.as_str().map_err(rusqlite::Error::from)?;
                if !proj_key.is_empty() && !hidden_ids.is_empty() && hidden_ids.contains(proj_key) {
                    continue;
                }
                let Some(p) = cur.as_mut() else {
                    continue;
                };
                let first_ms: i64 = row.get(20)?;
                let last_ms: i64 = row.get(21)?;
                let cost_usd: f64 = row.get(22)?;
                let tokens = read_tokens(row, 23)?;
                let requests: u64 = row.get(29)?;
                let tool_calls: u64 = row.get(30)?;
                let est_opt: Option<f64> = row.get(31)?;
                let unp_opt: Option<u64> = row.get(32)?;
                let efforts_opt: Option<String> = row.get(34)?;

                p.acc.has_rows = true;
                p.acc.first_ms = Some(p.acc.first_ms.map_or(first_ms, |f| f.min(first_ms)));
                p.acc.last_ms = Some(p.acc.last_ms.map_or(last_ms, |l| l.max(last_ms)));
                if !proj_key.is_empty() {
                    match p.acc.event_project_id.as_deref() {
                        Some(cur_p) if cur_p >= proj_key => {}
                        _ => p.acc.event_project_id = Some(proj_key.to_owned()),
                    }
                }
                p.acc.cost_usd += cost_usd;
                p.acc.tokens.add(&tokens);
                p.acc.requests += requests;
                p.acc.tool_calls += tool_calls;
                if include_models {
                    let clean = if model.ends_with(']') {
                        ServiceTier::identity(model)
                    } else {
                        std::borrow::Cow::Borrowed(model)
                    };
                    if !p.acc.models.iter().any(|m| m == clean.as_ref()) {
                        p.acc.models.push(clean.into_owned());
                    }
                }
                let (est, unp) = if let (Some(e), Some(u)) = (est_opt, unp_opt) {
                    (e, u)
                } else {
                    let hour_ms: i64 = row.get(35)?;
                    let local_date = row.get_ref(36)?.as_str().map_err(rusqlite::Error::from)?;
                    let route = row.get_ref(37)?.as_str().map_err(rusqlite::Error::from)?;
                    let mut fb_stmt = self.conn.prepare_cached(
                        "SELECT TOTAL(CASE WHEN e.price_source = 2 THEN e.cost_usd ELSE 0.0 END),
                                SUM(COALESCE(e.price_source, e.priced) = 0)
                         FROM routed_events e
                         WHERE (e.harness, e.session_id) = (?1, ?2)
                           AND e.ts_ms >= ?3 AND e.ts_ms < ?4
                           AND e.local_date = ?5 AND e.model = ?6
                           AND COALESCE(e.project_id, '') = ?7
                           AND e.route = ?8",
                    )?;
                    let (e_fb, u_fb): (f64, i64) = fb_stmt.query_row(
                        params![
                            h.as_str(),
                            p.session_id.as_str(),
                            hour_ms,
                            hour_ms + 3_600_000,
                            local_date,
                            model,
                            proj_key,
                            route
                        ],
                        |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0))),
                    )?;
                    (
                        est_opt.unwrap_or(e_fb),
                        unp_opt.unwrap_or(u_fb.max(0) as u64),
                    )
                };
                p.acc.estimated_cost_usd += est;
                p.acc.unpriced_requests += unp;

                let eff_csv = match efforts_opt {
                    Some(s) => s,
                    None => {
                        let hour_ms: i64 = row.get(35)?;
                        let local_date =
                            row.get_ref(36)?.as_str().map_err(rusqlite::Error::from)?;
                        let mut ef_stmt = self.conn.prepare_cached(
                            "SELECT COALESCE(group_concat(DISTINCT NULLIF(e.effort, '')), '')
                             FROM events e INDEXED BY events_session
                             WHERE (e.harness, e.session_id) = (?1, ?2)
                               AND e.ts_ms >= ?3 AND e.ts_ms < ?4
                               AND e.local_date = ?5 AND e.model = ?6
                               AND COALESCE(e.project_id, '') = ?7",
                        )?;
                        ef_stmt.query_row(
                            params![
                                h.as_str(),
                                p.session_id.as_str(),
                                hour_ms,
                                hour_ms + 3_600_000,
                                local_date,
                                model,
                                proj_key
                            ],
                            |r| r.get::<_, String>(0),
                        )?
                    }
                };
                if !eff_csv.is_empty() {
                    for part in eff_csv.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if !p.acc.efforts.iter().any(|e| e == part) {
                            p.acc.efforts.push(part.to_owned());
                        }
                    }
                }
            }
        }
        flush(&mut cur, &self.conn, &mut out)?;
        Ok(Some(out))
    }

    /// Load exact `[from_ms, to_ms]` usage, models, efforts, and metadata for an explicit list of
    /// `(Harness, session_id)` keys by streaming primary-key joins into Rust without SQLite
    /// `GROUP BY` / `json_group_array(DISTINCT)` / automatic-index temp B-trees.
    fn load_candidates_for_keys(
        &self,
        keys: &[(Harness, String)],
        canonical_project: Option<&str>,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        has_range: bool,
        include_models: bool,
    ) -> StoreResult<Vec<CandidateNode>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let pairs: Vec<(&str, &str)> = keys
            .iter()
            .map(|(h, id)| (h.as_str(), id.as_str()))
            .collect();
        let keys_json = serde_json::to_string(&pairs)?;

        let has_legacy_hours = self.has_legacy_session_hours()?;
        let has_edge_hours = from_ms < full_start || to_ms.saturating_add(1) > full_end;

        if !has_legacy_hours && !has_edge_hours && full_start < full_end {
            if let Some(out) = self.load_candidates_single_pass_sql(
                &keys_json,
                false,
                None,
                canonical_project,
                (from_ms, to_ms),
                (full_start, full_end),
                has_range,
                include_models,
            )? {
                return Ok(out);
            }
        }

        let mut hidden_ids: HashSet<String> = HashSet::new();
        let mut proj_names: HashMap<String, Option<String>> = HashMap::new();
        {
            let mut p_stmt = self
                .conn
                .prepare_cached("SELECT id, name, COALESCE(hidden, 0) FROM projects")?;
            let p_rows = p_stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, bool>(2)?,
                ))
            })?;
            for item in p_rows {
                let (id, name, hidden) = item?;
                if hidden {
                    hidden_ids.insert(id.clone());
                }
                proj_names.insert(id, name);
            }
        }

        let mut key_map: HashMap<(Harness, String), usize> = HashMap::with_capacity(keys.len());
        for (i, k) in keys.iter().enumerate() {
            key_map.insert(k.clone(), i);
        }

        let mut accs = vec![StreamingUsageAcc::default(); keys.len()];
        self.load_hours_streaming(
            &keys_json,
            &key_map,
            &mut accs,
            &hidden_ids,
            (from_ms, to_ms),
            (full_start, full_end),
            include_models,
        )?;

        let mut meta_stmt = self.conn.prepare_cached(
            "WITH target(harness, session_id) AS (
                 SELECT json_extract(value, '$[0]'), json_extract(value, '$[1]')
                 FROM json_each(:keys_json)
             )
             SELECT t.harness, t.session_id,
                    m.session_id IS NOT NULL AS has_meta,
                    m.cwd, m.git_branch, m.title, m.started_ms, m.last_active_ms,
                    m.source_path, m.project_id, m.rating, m.busy_ms, m.awaiting_user_ms,
                    l.parent_session_id, l.agent_role, l.agent_path, l.session_kind,
                    l.effort, l.parent_call_id
             FROM target t
             LEFT JOIN sessions m USING (harness, session_id)
             LEFT JOIN session_lineages l USING (harness, session_id)",
        )?;
        let mut rows = meta_stmt.query(named_params! { ":keys_json": keys_json })?;
        let mut legacy_effort_stmt: Option<rusqlite::CachedStatement<'_>> = None;
        let mut out = Vec::with_capacity(keys.len());

        while let Some(row) = rows.next()? {
            let h = read_harness(row, 0)?;
            let sid: String = row.get(1)?;
            let Some(&idx) = key_map.get(&(h, sid.clone())) else {
                continue;
            };
            let has_meta: bool = row.get(2)?;
            let acc = std::mem::take(&mut accs[idx]);
            if !acc.has_rows && !has_meta {
                continue;
            }
            let cwd: Option<String> = row.get(3)?;
            let meta_project_id: Option<String> = row.get(9)?;
            let eff_project_id = if cwd.is_some() {
                meta_project_id
            } else {
                acc.event_project_id
            };
            if let Some(ref pid) = eff_project_id {
                if hidden_ids.contains(pid) {
                    continue;
                }
            }
            if let Some(req_pid) = canonical_project {
                let eff_str = eff_project_id.as_deref().unwrap_or(UNKNOWN_PROJECT);
                if eff_str != req_pid {
                    continue;
                }
            }
            let meta_started: Option<i64> = row.get(6)?;
            let meta_last: Option<i64> = row.get(7)?;
            let (started_ms, last_active_ms) = if has_range {
                (
                    acc.first_ms.or(meta_started).unwrap_or(0),
                    acc.last_ms.or(meta_last).unwrap_or(0),
                )
            } else {
                let s = match (meta_started, acc.first_ms) {
                    (Some(a), Some(b)) => a.min(b),
                    (Some(a), None) | (None, Some(a)) => a,
                    (None, None) => 0,
                };
                let l = match (meta_last, acc.last_ms) {
                    (Some(a), Some(b)) => a.max(b),
                    (Some(a), None) | (None, Some(a)) => a,
                    (None, None) => 0,
                };
                (s, l)
            };
            let active_in_range = acc.has_rows
                || (has_meta && meta_last.is_some_and(|ml| ml >= from_ms && ml <= to_ms));

            let parent_session_id = row
                .get::<_, Option<String>>(13)?
                .map(|p| p.trim().to_owned())
                .filter(|p| !p.is_empty() && p != &sid);
            let session_kind = row
                .get::<_, Option<String>>(16)?
                .as_deref()
                .and_then(SessionKind::parse);
            let lineage_effort = row
                .get::<_, Option<String>>(17)?
                .filter(|s| !s.trim().is_empty());
            let parent_call_id = row
                .get::<_, Option<String>>(18)?
                .filter(|c| !c.trim().is_empty());

            let mut models = acc.models;
            models.sort_unstable();
            models.dedup();
            let mut efforts = acc.efforts;
            if acc.requests > 0 && efforts.is_empty() {
                if let Some(leg) = lineage_effort.as_deref() {
                    let stmt = match legacy_effort_stmt.as_mut() {
                        Some(s) => s,
                        None => legacy_effort_stmt.insert(self.conn.prepare_cached(
                            "SELECT EXISTS(
                                 SELECT 1 FROM events e INDEXED BY events_session
                                 WHERE (e.harness, e.session_id) = (?1, ?2)
                                   AND e.effort IS NOT NULL AND e.effort != ''
                             )",
                        )?),
                    };
                    let has_ev_effort: bool =
                        stmt.query_row(params![h.as_str(), sid.as_str()], |r| r.get(0))?;
                    if !has_ev_effort {
                        for part in leg.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            efforts.push(part.to_owned());
                        }
                    }
                }
            }
            efforts.sort_unstable();
            efforts.dedup();

            let project_name = eff_project_id
                .as_deref()
                .and_then(|pid| proj_names.get(pid))
                .cloned()
                .flatten();

            out.push(CandidateNode {
                row: SessionRow {
                    meta: SessionMeta {
                        harness: h,
                        session_id: sid,
                        cwd,
                        git_branch: row.get(4)?,
                        title: row.get(5)?,
                        started_ms,
                        last_active_ms,
                        source_path: row.get(8)?,
                        project_id: eff_project_id,
                    },
                    rating: row.get(10)?,
                    cost_usd: acc.cost_usd,
                    tokens: acc.tokens,
                    requests: acc.requests,
                    tool_calls: acc.tool_calls,
                    models,
                    efforts,
                    project_name,
                    busy_ms: row.get(11)?,
                    awaiting_user_ms: row.get(12)?,
                    imported_from: None,
                    estimated_cost_usd: acc.estimated_cost_usd,
                    unpriced_requests: acc.unpriced_requests,
                    parent_session_id,
                    parent_call_id,
                    agent_role: row.get(14)?,
                    agent_path: row.get(15)?,
                    session_kind,
                    child_count: None,
                    own: None,
                    children: None,
                    matched_child_ids: None,
                    agent_breakdown: None,
                    matched_agent_ids: None,
                },
                active_in_range,
                extra_search_match: false,
            });
        }
        Ok(out)
    }

    /// Path 3: Fast Full-Scope Numeric Scan.
    /// - When `canonical_project` is a concrete project ID, drives via `sessions_project_active` + `rollup_sessions`
    ///   and `CROSS JOIN`s `read_session_hours[_routes]` by primary key `(harness, session_id)`.
    /// - Defer per-session `models` JSON array construction until the 50-item page slice unless `search` needs it.
    fn load_full_scope_candidates(
        &self,
        harness: Option<Harness>,
        canonical_project: Option<&str>,
        search: &str,
        (from_ms, to_ms): (i64, i64),
        (full_start, full_end): (i64, i64),
        has_range: bool,
    ) -> StoreResult<LoadedCandidates> {
        let include_models = !search.is_empty() && self.search_matches_any_model(search)?;
        let mut extra_matches = HashSet::new();
        if !search.is_empty() {
            if let Some(effort_hits) = self.find_matching_effort_sessions(
                harness,
                canonical_project,
                search,
                (from_ms, to_ms),
                None,
            )? {
                extra_matches.extend(effort_hits);
            }
            if let Some(agent_hits) = self.find_matching_agent_sessions(
                harness,
                canonical_project,
                search,
                (from_ms, to_ms),
                None,
            )? {
                extra_matches.extend(agent_hits);
            }
        }

        if let Some(pid) = canonical_project.filter(|p| *p != UNKNOWN_PROJECT) {
            const DAY: i64 = 86_400_000;
            let utc_date = |ts| {
                events::local_time(ts, Utc.fix())
                    .ok()
                    .map(|t| t.date().to_string())
            };
            let first_date = utc_date(from_ms.saturating_sub(DAY)).unwrap_or_default();
            let last_date = utc_date(to_ms.saturating_add(DAY)).unwrap_or_else(|| "z".into());

            let sql = "
                WITH proj_ids(harness, session_id) AS MATERIALIZED (
                    SELECT harness, session_id FROM sessions INDEXED BY sessions_project_active
                    WHERE project_id = :project_id AND (:harness IS NULL OR harness = :harness)
                    UNION
                    SELECT s.harness, s.session_id
                    FROM daily_rollups b
                    JOIN rollup_sessions s USING (local_date, harness, cwd, model)
                    WHERE b.local_date BETWEEN :first_date AND :last_date
                      AND b.project_id = :project_id
                      AND (:harness IS NULL OR b.harness = :harness)
                ),
                edge(from_ms, to_ms) AS (
                    VALUES (:from_ms, MIN(:full_start - 1, :to_ms)), (MAX(:full_start, :full_end), :to_ms)
                ),
                raw_hours AS (
                    SELECT s.harness, s.session_id, s.model, s.first_ms, s.last_ms,
                           s.cost_usd, s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning,
                           s.requests, s.tool_calls,
                           COALESCE(s.estimated_cost_usd, (
                               SELECT TOTAL(e.cost_usd) FROM routed_events e
                               WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                                 AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                                 AND e.local_date = s.local_date AND e.model = s.model
                                 AND COALESCE(e.project_id, '') = s.project_key AND e.price_source = 2
                           )) AS estimated_cost_usd,
                           COALESCE(s.unpriced_requests, (
                               SELECT COUNT(*) FROM routed_events e
                               WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                                 AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                                 AND e.local_date = s.local_date AND e.model = s.model
                                 AND COALESCE(e.project_id, '') = s.project_key AND COALESCE(e.price_source, e.priced) = 0
                           )) AS unpriced_requests,
                           NULLIF(s.project_key, '') AS project_id
                    FROM proj_ids t CROSS JOIN read_session_hours s
                      ON (s.harness, s.session_id) = (t.harness, t.session_id)
                    WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
                      AND s.project_key IN (:project_id, '')
                    UNION ALL
                    SELECT s.harness, s.session_id, s.model, s.first_ms, s.last_ms,
                           s.cost_usd, s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning,
                           s.requests, s.tool_calls,
                           COALESCE(s.estimated_cost_usd, (
                               SELECT TOTAL(e.cost_usd) FROM routed_events e
                               WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                                 AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                                 AND e.local_date = s.local_date AND e.model = s.model
                                 AND COALESCE(e.project_id, '') = s.project_key
                                 AND e.route = s.route AND e.price_source = 2
                           )) AS estimated_cost_usd,
                           COALESCE(s.unpriced_requests, (
                               SELECT COUNT(*) FROM routed_events e
                               WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                                 AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                                 AND e.local_date = s.local_date AND e.model = s.model
                                 AND COALESCE(e.project_id, '') = s.project_key
                                 AND e.route = s.route AND COALESCE(e.price_source, e.priced) = 0
                           )) AS unpriced_requests,
                           NULLIF(s.project_key, '') AS project_id
                    FROM proj_ids t CROSS JOIN read_session_hours_routes s
                      ON (s.harness, s.session_id) = (t.harness, t.session_id)
                    WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
                      AND s.project_key IN (:project_id, '')
                    UNION ALL
                    SELECT e.harness, e.session_id, e.model, e.ts_ms, e.ts_ms,
                           COALESCE(e.cost_usd, 0.0), e.input, e.output, e.cache_read, e.cache_write, e.cache_write_1h, e.reasoning,
                           1, e.tool_calls,
                           CASE WHEN e.price_source = 2 THEN COALESCE(e.cost_usd, 0.0) ELSE 0.0 END,
                           COALESCE(e.price_source, e.priced) = 0,
                           e.project_id
                    FROM proj_ids t CROSS JOIN edge b CROSS JOIN events e INDEXED BY events_session
                      ON (e.harness, e.session_id) = (t.harness, t.session_id)
                    WHERE b.from_ms <= b.to_ms AND e.ts_ms BETWEEN b.from_ms AND b.to_ms
                      AND (e.project_id IS NULL OR e.project_id = :project_id)
                ),
                usage_totals AS (
                    SELECT harness, session_id,
                           MIN(first_ms) AS first_ms, MAX(last_ms) AS last_ms,
                           MAX(project_id) AS event_project_id,
                           SUM(cost_usd) AS cost_usd, SUM(input) AS input, SUM(output) AS output,
                           SUM(cache_read) AS cache_read, SUM(cache_write) AS cache_write,
                           SUM(cache_write_1h) AS cache_write_1h, SUM(reasoning) AS reasoning,
                           SUM(requests) AS requests, SUM(tool_calls) AS tool_calls,
                           CASE WHEN :include_models != 0 THEN json_group_array(DISTINCT model) ELSE '[]' END AS models,
                           TOTAL(estimated_cost_usd) AS estimated_cost_usd, SUM(unpriced_requests) AS unpriced_requests
                    FROM raw_hours
                    GROUP BY harness, session_id
                )
                SELECT t.harness, t.session_id,
                       m.cwd, m.git_branch, m.title,
                       CASE
                           WHEN :has_range != 0 THEN COALESCE(u.first_ms, m.started_ms, 0)
                           ELSE MIN(COALESCE(m.started_ms, u.first_ms, 0), COALESCE(u.first_ms, m.started_ms, 0))
                       END AS started_ms,
                       CASE
                           WHEN :has_range != 0 THEN COALESCE(u.last_ms, m.last_active_ms, 0)
                           ELSE MAX(COALESCE(m.last_active_ms, u.last_ms, 0), COALESCE(u.last_ms, m.last_active_ms, 0))
                       END AS last_active_ms,
                       m.source_path,
                       CASE WHEN m.cwd IS NOT NULL THEN m.project_id ELSE u.event_project_id END AS eff_project_id,
                       m.rating,
                       COALESCE(u.cost_usd, 0.0),
                       COALESCE(u.input, 0), COALESCE(u.output, 0), COALESCE(u.cache_read, 0),
                       COALESCE(u.cache_write, 0), COALESCE(u.cache_write_1h, 0), COALESCE(u.reasoning, 0),
                       COALESCE(u.requests, 0), COALESCE(u.tool_calls, 0),
                       COALESCE(u.models, '[]'),
                       p.name,
                       m.busy_ms, m.awaiting_user_ms,
                       COALESCE(u.estimated_cost_usd, 0.0),
                       COALESCE(u.unpriced_requests, 0),
                       l.parent_session_id, l.agent_role, l.agent_path, l.session_kind, l.effort,
                       1 AS is_active,
                       l.parent_call_id
                FROM proj_ids t
                LEFT JOIN usage_totals u USING (harness, session_id)
                LEFT JOIN sessions m USING (harness, session_id)
                LEFT JOIN session_lineages l USING (harness, session_id)
                LEFT JOIN projects p ON p.id = :project_id
                WHERE COALESCE(p.hidden, 0) = 0
                  AND (u.session_id IS NOT NULL OR (m.session_id IS NOT NULL AND m.last_active_ms BETWEEN :from_ms AND :to_ms))
                  AND COALESCE(CASE WHEN m.cwd IS NOT NULL THEN m.project_id ELSE u.event_project_id END, '__unknown__') = :project_id";

            let mut stmt = self.conn.prepare_cached(sql)?;
            let rows = stmt.query_map(
                named_params! {
                    ":project_id": pid,
                    ":harness": harness.map(Harness::as_str),
                    ":first_date": first_date,
                    ":last_date": last_date,
                    ":from_ms": from_ms,
                    ":to_ms": to_ms,
                    ":full_start": full_start,
                    ":full_end": full_end,
                    ":has_range": i64::from(has_range),
                    ":include_models": i64::from(include_models),
                },
                |row| read_candidate_row(row, include_models, false),
            )?;
            let out: Vec<CandidateNode> = rows.collect::<rusqlite::Result<_>>()?;
            return Ok((out, extra_matches));
        }

        // Global / `__unknown__` full scan (walks `read_session_hours[_routes]` without `events` scan).
        let sql = "
            WITH edge(from_ms, to_ms) AS (
                VALUES (:from_ms, MIN(:full_start - 1, :to_ms)), (MAX(:full_start, :full_end), :to_ms)
            ),
            raw_hours AS (
                SELECT s.harness, s.session_id, s.model, s.first_ms, s.last_ms,
                       s.cost_usd, s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning,
                       s.requests, s.tool_calls,
                       COALESCE(s.estimated_cost_usd, (
                           SELECT TOTAL(e.cost_usd) FROM routed_events e
                           WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                             AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                             AND e.local_date = s.local_date AND e.model = s.model
                             AND COALESCE(e.project_id, '') = s.project_key AND e.price_source = 2
                       )) AS estimated_cost_usd,
                       COALESCE(s.unpriced_requests, (
                           SELECT COUNT(*) FROM routed_events e
                           WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                             AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                             AND e.local_date = s.local_date AND e.model = s.model
                             AND COALESCE(e.project_id, '') = s.project_key AND COALESCE(e.price_source, e.priced) = 0
                       )) AS unpriced_requests,
                       NULLIF(s.project_key, '') AS project_id
                FROM read_session_hours s
                WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
                  AND (:harness IS NULL OR s.harness = :harness)
                  AND (:project_id IS NULL OR s.project_key IN (:project_id, ''))
                  AND s.project_key NOT IN (SELECT id FROM projects WHERE hidden)
                UNION ALL
                SELECT s.harness, s.session_id, s.model, s.first_ms, s.last_ms,
                       s.cost_usd, s.input, s.output, s.cache_read, s.cache_write, s.cache_write_1h, s.reasoning,
                       s.requests, s.tool_calls,
                       COALESCE(s.estimated_cost_usd, (
                           SELECT TOTAL(e.cost_usd) FROM routed_events e
                           WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                             AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                             AND e.local_date = s.local_date AND e.model = s.model
                             AND COALESCE(e.project_id, '') = s.project_key
                             AND e.route = s.route AND e.price_source = 2
                       )) AS estimated_cost_usd,
                       COALESCE(s.unpriced_requests, (
                           SELECT COUNT(*) FROM routed_events e
                           WHERE (e.harness, e.session_id) = (s.harness, s.session_id)
                             AND e.ts_ms >= s.hour_ms AND e.ts_ms < s.hour_ms + 3600000
                             AND e.local_date = s.local_date AND e.model = s.model
                             AND COALESCE(e.project_id, '') = s.project_key
                             AND e.route = s.route AND COALESCE(e.price_source, e.priced) = 0
                       )) AS unpriced_requests,
                       NULLIF(s.project_key, '') AS project_id
                FROM read_session_hours_routes s
                WHERE s.hour_ms >= :full_start AND s.hour_ms < :full_end
                  AND (:harness IS NULL OR s.harness = :harness)
                  AND (:project_id IS NULL OR s.project_key IN (:project_id, ''))
                  AND s.project_key NOT IN (SELECT id FROM projects WHERE hidden)
                UNION ALL
                SELECT e.harness, e.session_id, e.model, e.ts_ms, e.ts_ms,
                       COALESCE(e.cost_usd, 0.0), e.input, e.output, e.cache_read, e.cache_write, e.cache_write_1h, e.reasoning,
                       1, e.tool_calls,
                       CASE WHEN e.price_source = 2 THEN COALESCE(e.cost_usd, 0.0) ELSE 0.0 END,
                       COALESCE(e.price_source, e.priced) = 0,
                       e.project_id
                FROM edge b CROSS JOIN events e
                WHERE b.from_ms <= b.to_ms AND e.ts_ms BETWEEN b.from_ms AND b.to_ms
                  AND (:harness IS NULL OR e.harness = :harness)
                  AND (:project_id IS NULL OR e.project_id IS NULL OR e.project_id = :project_id)
                  AND (e.project_id IS NULL OR e.project_id NOT IN (SELECT id FROM projects WHERE hidden))
            ),
            usage_totals AS (
                SELECT harness, session_id,
                       MIN(first_ms) AS first_ms, MAX(last_ms) AS last_ms,
                       MAX(project_id) AS event_project_id,
                       SUM(cost_usd) AS cost_usd, SUM(input) AS input, SUM(output) AS output,
                       SUM(cache_read) AS cache_read, SUM(cache_write) AS cache_write,
                       SUM(cache_write_1h) AS cache_write_1h, SUM(reasoning) AS reasoning,
                       SUM(requests) AS requests, SUM(tool_calls) AS tool_calls,
                       CASE WHEN :include_models != 0 THEN json_group_array(DISTINCT model) ELSE '[]' END AS models,
                       TOTAL(estimated_cost_usd) AS estimated_cost_usd, SUM(unpriced_requests) AS unpriced_requests
                FROM raw_hours
                GROUP BY harness, session_id
            ),
            candidate_ids AS (
                SELECT harness, session_id FROM usage_totals
                UNION
                SELECT harness, session_id FROM sessions
                WHERE last_active_ms BETWEEN :from_ms AND :to_ms
                  AND (:harness IS NULL OR harness = :harness)
                  AND (:project_id IS NULL OR COALESCE(project_id, '__unknown__') = :project_id)
                  AND (cwd IS NULL OR project_id IS NULL OR project_id NOT IN (SELECT id FROM projects WHERE hidden))
            )
            SELECT c.harness, c.session_id,
                   m.cwd, m.git_branch, m.title,
                   CASE
                       WHEN :has_range != 0 THEN COALESCE(u.first_ms, m.started_ms, 0)
                       ELSE MIN(COALESCE(m.started_ms, u.first_ms, 0), COALESCE(u.first_ms, m.started_ms, 0))
                   END AS started_ms,
                   CASE
                       WHEN :has_range != 0 THEN COALESCE(u.last_ms, m.last_active_ms, 0)
                       ELSE MAX(COALESCE(m.last_active_ms, u.last_ms, 0), COALESCE(u.last_ms, m.last_active_ms, 0))
                   END AS last_active_ms,
                   m.source_path,
                   CASE WHEN m.cwd IS NOT NULL THEN m.project_id ELSE u.event_project_id END AS eff_project_id,
                   m.rating,
                   COALESCE(u.cost_usd, 0.0),
                   COALESCE(u.input, 0), COALESCE(u.output, 0), COALESCE(u.cache_read, 0),
                   COALESCE(u.cache_write, 0), COALESCE(u.cache_write_1h, 0), COALESCE(u.reasoning, 0),
                   COALESCE(u.requests, 0), COALESCE(u.tool_calls, 0),
                   COALESCE(u.models, '[]'),
                   p.name,
                   m.busy_ms, m.awaiting_user_ms,
                   COALESCE(u.estimated_cost_usd, 0.0),
                   COALESCE(u.unpriced_requests, 0),
                   l.parent_session_id, l.agent_role, l.agent_path, l.session_kind, l.effort,
                   1 AS is_active,
                   l.parent_call_id
            FROM candidate_ids c
            LEFT JOIN usage_totals u USING (harness, session_id)
            LEFT JOIN sessions m USING (harness, session_id)
            LEFT JOIN session_lineages l USING (harness, session_id)
            LEFT JOIN projects p ON p.id = CASE WHEN m.cwd IS NOT NULL THEN m.project_id ELSE u.event_project_id END
            WHERE COALESCE(p.hidden, 0) = 0
              AND (:project_id IS NULL OR COALESCE(CASE WHEN m.cwd IS NOT NULL THEN m.project_id ELSE u.event_project_id END, '__unknown__') = :project_id)";

        let mut stmt = self.conn.prepare_cached(sql)?;
        let rows = stmt.query_map(
            named_params! {
                ":from_ms": from_ms,
                ":to_ms": to_ms,
                ":full_start": full_start,
                ":full_end": full_end,
                ":harness": harness.map(Harness::as_str),
                ":project_id": canonical_project,
                ":has_range": i64::from(has_range),
                ":include_models": i64::from(include_models),
            },
            |row| read_candidate_row(row, include_models, false),
        )?;
        let out: Vec<CandidateNode> = rows.collect::<rusqlite::Result<_>>()?;
        Ok((out, extra_matches))
    }

    /// Pull ancestor `sessions` rows whose own activity fell outside `[from_ms, to_ms]`
    /// so active child sessions still group under their verified same-project root task.
    fn pull_inactive_ancestors(
        &self,
        candidates: &mut Vec<CandidateNode>,
        canonical_project: Option<&str>,
    ) -> StoreResult<()> {
        let mut known: HashSet<(Harness, String)> = HashSet::with_capacity(candidates.len());
        let mut any_missing_parent = false;
        for c in candidates.iter() {
            known.insert((c.row.meta.harness, c.row.meta.session_id.clone()));
        }
        for c in candidates.iter() {
            if let Some(pid) = c.row.parent_session_id.as_deref() {
                if !known.contains(&(c.row.meta.harness, pid.to_owned())) {
                    any_missing_parent = true;
                    break;
                }
            }
        }
        if !any_missing_parent {
            return Ok(());
        }
        let mut checked: HashSet<(Harness, String)> = HashSet::new();
        let mut cursor = 0;

        let mut stmt = self.conn.prepare_cached(
            "SELECT m.harness, m.session_id, m.cwd, m.git_branch, m.title,
                    m.started_ms, m.last_active_ms, m.source_path, m.project_id, m.rating,
                    p.name, COALESCE(p.hidden, 0),
                    l.parent_session_id, l.agent_role, l.agent_path, l.session_kind, l.parent_call_id
             FROM sessions m
             LEFT JOIN projects p ON p.id = m.project_id
             LEFT JOIN session_lineages l USING (harness, session_id)
             WHERE m.harness = ?1 AND m.session_id = ?2",
        )?;

        while cursor < candidates.len() {
            let harness = candidates[cursor].row.meta.harness;
            let child_project = candidates[cursor].row.meta.project_id.clone();
            let maybe_parent = candidates[cursor].row.parent_session_id.clone();
            cursor += 1;

            let Some(parent_id) = maybe_parent else {
                continue;
            };
            let key = (harness, parent_id.clone());
            if known.contains(&key) || !checked.insert(key.clone()) {
                continue;
            }

            let found = stmt
                .query_row(params![harness.as_str(), parent_id], |row| {
                    let hidden: bool = row.get(11)?;
                    let meta = SessionMeta {
                        harness: read_harness(row, 0)?,
                        session_id: row.get(1)?,
                        cwd: row.get(2)?,
                        git_branch: row.get(3)?,
                        title: row.get(4)?,
                        started_ms: row.get(5)?,
                        last_active_ms: row.get(6)?,
                        source_path: row.get(7)?,
                        project_id: row.get(8)?,
                    };
                    let parent_of_parent = row
                        .get::<_, Option<String>>(12)?
                        .filter(|p| !p.is_empty() && p != &meta.session_id);
                    let session_kind = row
                        .get::<_, Option<String>>(15)?
                        .as_deref()
                        .and_then(SessionKind::parse);
                    let parent_call_id = row
                        .get::<_, Option<String>>(16)?
                        .filter(|c| !c.trim().is_empty());
                    Ok((
                        hidden,
                        CandidateNode {
                            row: SessionRow {
                                meta,
                                rating: row.get(9)?,
                                imported_from: None,
                                project_name: row.get(10)?,
                                cost_usd: 0.0,
                                estimated_cost_usd: 0.0,
                                unpriced_requests: 0,
                                tokens: TokenCounts::default(),
                                requests: 0,
                                models: Vec::new(),
                                efforts: Vec::new(),
                                tool_calls: 0,
                                busy_ms: None,
                                awaiting_user_ms: None,
                                parent_session_id: parent_of_parent,
                                parent_call_id,
                                agent_role: row.get(13)?,
                                agent_path: row.get(14)?,
                                session_kind,
                                child_count: None,
                                own: None,
                                children: None,
                                matched_child_ids: None,
                                agent_breakdown: None,
                                matched_agent_ids: None,
                            },
                            active_in_range: false,
                            extra_search_match: false,
                        },
                    ))
                })
                .optional()?;

            if let Some((hidden, ancestor)) = found {
                if hidden || ancestor.row.meta.project_id != child_project {
                    continue;
                }
                if let Some(proj_filter) = canonical_project {
                    let eff_proj = ancestor
                        .row
                        .meta
                        .project_id
                        .as_deref()
                        .unwrap_or(UNKNOWN_PROJECT);
                    if eff_proj != proj_filter {
                        continue;
                    }
                }
                known.insert(key);
                candidates.push(ancestor);
            }
        }
        Ok(())
    }

    /// Populate per-session `models`, range-scoped `efforts`, missing `cwd`/`git_branch`/`imported_from`,
    /// and same-session `agent_breakdown` ONLY for the paginated slice.
    /// When `preloaded_models_efforts == true`, `load_candidates_for_keys` already populated exact
    /// in-range `models` and `efforts` (and `build_task_forest` already rolled them up), so zero
    /// per-leaf SQLite queries run unless a leaf actually lacks `cwd`/`git_branch` or imported events exist.
    #[allow(clippy::too_many_arguments)]
    fn populate_models_and_hydrate(
        &self,
        page: &mut [SessionRow],
        from_ms: i64,
        to_ms: i64,
        full_start: i64,
        full_end: i64,
        search: &str,
        scoped_filter: Option<ScopedBreakdownFilter<'_>>,
        preloaded_models_efforts: bool,
    ) -> StoreResult<()> {
        if page.is_empty() {
            return Ok(());
        }
        let has_any_imported = self.has_any_imported_events()?;

        if preloaded_models_efforts {
            fn needs_fallback_or_import(node: &SessionRow, has_any_imported: bool) -> bool {
                let leaf = node.own.as_deref().unwrap_or(node);
                if ((leaf.meta.cwd.is_none() || leaf.meta.git_branch.is_none())
                    && leaf.requests > 0)
                    || (has_any_imported && leaf.imported_from.is_none())
                {
                    return true;
                }
                node.children.as_deref().is_some_and(|kids| {
                    kids.iter()
                        .any(|k| needs_fallback_or_import(k, has_any_imported))
                })
            }
            if page
                .iter()
                .any(|root| needs_fallback_or_import(root, has_any_imported))
            {
                let mut fallback_stmt = self.conn.prepare_cached(
                    "SELECT cwd, git_branch FROM events INDEXED BY events_session
                     WHERE harness = ?1 AND session_id = ?2 AND ts_ms BETWEEN ?3 AND ?4
                       AND (cwd IS NOT NULL OR git_branch IS NOT NULL)
                     ORDER BY ts_ms DESC, rowid DESC LIMIT 1",
                )?;
                let mut imported_stmt = self.conn.prepare_cached(
                    "SELECT history_source FROM events INDEXED BY events_imported_session
                     WHERE harness = ?1 AND session_id = ?2 AND imported = 1 LIMIT 1",
                )?;
                fn hydrate_light_leaf(
                    leaf: &mut SessionRow,
                    from_ms: i64,
                    to_ms: i64,
                    has_any_imported: bool,
                    fallback_stmt: &mut rusqlite::CachedStatement<'_>,
                    imported_stmt: &mut rusqlite::CachedStatement<'_>,
                ) -> rusqlite::Result<()> {
                    let h = leaf.meta.harness.as_str();
                    let id = leaf.meta.session_id.as_str();
                    if (leaf.meta.cwd.is_none() || leaf.meta.git_branch.is_none())
                        && leaf.requests > 0
                    {
                        if let Some((cwd, branch)) = fallback_stmt
                            .query_row(params![h, id, from_ms, to_ms], |r| {
                                Ok((
                                    r.get::<_, Option<String>>(0)?,
                                    r.get::<_, Option<String>>(1)?,
                                ))
                            })
                            .optional()?
                        {
                            if leaf.meta.cwd.is_none() {
                                leaf.meta.cwd = cwd;
                            }
                            if leaf.meta.git_branch.is_none() {
                                leaf.meta.git_branch = branch;
                            }
                        }
                    }
                    if has_any_imported && leaf.imported_from.is_none() {
                        leaf.imported_from = imported_stmt
                            .query_row(params![h, id], |r| r.get::<_, Option<String>>(0))
                            .optional()?
                            .flatten();
                    }
                    Ok(())
                }
                fn hydrate_light_node(
                    node: &mut SessionRow,
                    from_ms: i64,
                    to_ms: i64,
                    has_any_imported: bool,
                    fallback_stmt: &mut rusqlite::CachedStatement<'_>,
                    imported_stmt: &mut rusqlite::CachedStatement<'_>,
                ) -> rusqlite::Result<()> {
                    if let Some(own) = node.own.as_deref_mut() {
                        hydrate_light_leaf(
                            own,
                            from_ms,
                            to_ms,
                            has_any_imported,
                            fallback_stmt,
                            imported_stmt,
                        )?;
                        if node.meta.cwd.is_none() {
                            node.meta.cwd.clone_from(&own.meta.cwd);
                        }
                        if node.meta.git_branch.is_none() {
                            node.meta.git_branch.clone_from(&own.meta.git_branch);
                        }
                        if node.imported_from.is_none() {
                            node.imported_from.clone_from(&own.imported_from);
                        }
                    } else {
                        hydrate_light_leaf(
                            node,
                            from_ms,
                            to_ms,
                            has_any_imported,
                            fallback_stmt,
                            imported_stmt,
                        )?;
                    }
                    if let Some(children) = node.children.as_mut() {
                        for child in children {
                            hydrate_light_node(
                                child,
                                from_ms,
                                to_ms,
                                has_any_imported,
                                fallback_stmt,
                                imported_stmt,
                            )?;
                        }
                    }
                    Ok(())
                }
                for root in page.iter_mut() {
                    hydrate_light_node(
                        root,
                        from_ms,
                        to_ms,
                        has_any_imported,
                        &mut fallback_stmt,
                        &mut imported_stmt,
                    )?;
                }
            }
            self.hydrate_agent_breakdowns_for_rows(page, from_ms, to_ms, search, scoped_filter)?;
            return Ok(());
        }

        let has_legacy_hours = self.has_legacy_session_hours()?;
        let mut model_stmt = self.conn.prepare_cached(
            "WITH edge(from_ms, to_ms) AS (
                 VALUES (?3, MIN(?5 - 1, ?4)), (MAX(?5, ?6), ?4)
             )
             SELECT DISTINCT model FROM (
                 SELECT model FROM read_session_hours
                 WHERE ?7 != 0 AND harness = ?1 AND session_id = ?2 AND hour_ms >= ?5 AND hour_ms < ?6
                 UNION ALL
                 SELECT model FROM read_session_hours_routes
                 WHERE harness = ?1 AND session_id = ?2 AND hour_ms >= ?5 AND hour_ms < ?6
                 UNION ALL
                 SELECT e.model FROM edge b CROSS JOIN events e INDEXED BY events_session
                 WHERE b.from_ms <= b.to_ms AND e.harness = ?1 AND e.session_id = ?2
                   AND e.ts_ms BETWEEN b.from_ms AND b.to_ms
             )",
        )?;
        let mut effort_stmt = self.conn.prepare_cached(
            "SELECT DISTINCT effort FROM events INDEXED BY events_session
             WHERE harness = ?1 AND session_id = ?2 AND ts_ms BETWEEN ?3 AND ?4
               AND effort IS NOT NULL AND effort != ''
             ORDER BY effort",
        )?;
        let mut legacy_effort_stmt = self.conn.prepare_cached(
            "SELECT l.effort FROM session_lineages l
             WHERE l.harness = ?1 AND l.session_id = ?2
               AND l.effort IS NOT NULL AND l.effort != ''
               AND NOT EXISTS (
                   SELECT 1 FROM events e INDEXED BY events_session
                   WHERE e.harness = l.harness AND e.session_id = l.session_id
                     AND e.effort IS NOT NULL AND e.effort != ''
               )",
        )?;
        let mut fallback_stmt = self.conn.prepare_cached(
            "SELECT cwd, git_branch FROM events INDEXED BY events_session
             WHERE harness = ?1 AND session_id = ?2 AND ts_ms BETWEEN ?3 AND ?4
               AND (cwd IS NOT NULL OR git_branch IS NOT NULL)
             ORDER BY ts_ms DESC, rowid DESC LIMIT 1",
        )?;
        let mut imported_stmt = self.conn.prepare_cached(
            "SELECT history_source FROM events INDEXED BY events_imported_session
             WHERE harness = ?1 AND session_id = ?2 AND imported = 1 LIMIT 1",
        )?;

        struct HydrateCtx<'a, 'conn> {
            from_ms: i64,
            to_ms: i64,
            full_start: i64,
            full_end: i64,
            has_legacy_hours: i32,
            has_any_imported: bool,
            model_stmt: &'a mut rusqlite::CachedStatement<'conn>,
            effort_stmt: &'a mut rusqlite::CachedStatement<'conn>,
            legacy_effort_stmt: &'a mut rusqlite::CachedStatement<'conn>,
            fallback_stmt: &'a mut rusqlite::CachedStatement<'conn>,
            imported_stmt: &'a mut rusqlite::CachedStatement<'conn>,
        }

        fn hydrate_leaf(
            leaf: &mut SessionRow,
            ctx: &mut HydrateCtx<'_, '_>,
        ) -> rusqlite::Result<(BTreeSet<String>, BTreeSet<String>)> {
            let h = leaf.meta.harness.as_str();
            let id = leaf.meta.session_id.as_str();

            if leaf.models.is_empty() && leaf.requests > 0 {
                let found = ctx.model_stmt.query_map(
                    params![
                        h,
                        id,
                        ctx.from_ms,
                        ctx.to_ms,
                        ctx.full_start,
                        ctx.full_end,
                        ctx.has_legacy_hours
                    ],
                    |r| r.get::<_, String>(0),
                )?;
                let mut mset = BTreeSet::new();
                for m in found {
                    let mut m = m?;
                    if m.ends_with(']') {
                        m = ServiceTier::identity(&m).into_owned();
                    }
                    mset.insert(m);
                }
                leaf.models = mset.into_iter().collect();
            }

            let mut eff_set: BTreeSet<String> = leaf.efforts.iter().cloned().collect();
            if eff_set.is_empty() && leaf.requests > 0 {
                let found = ctx
                    .effort_stmt
                    .query_map(params![h, id, ctx.from_ms, ctx.to_ms], |r| {
                        r.get::<_, String>(0)
                    })?;
                for eff in found {
                    let eff = eff?;
                    if !eff.trim().is_empty() {
                        eff_set.insert(eff);
                    }
                }
                if eff_set.is_empty() {
                    if let Some(legacy_csv) = ctx
                        .legacy_effort_stmt
                        .query_row(params![h, id], |r| r.get::<_, Option<String>>(0))
                        .optional()?
                        .flatten()
                    {
                        for eff in split_efforts(Some(legacy_csv)) {
                            eff_set.insert(eff);
                        }
                    }
                }
                leaf.efforts = eff_set.iter().cloned().collect();
            }

            if (leaf.meta.cwd.is_none() || leaf.meta.git_branch.is_none()) && leaf.requests > 0 {
                if let Some((cwd, branch)) = ctx
                    .fallback_stmt
                    .query_row(params![h, id, ctx.from_ms, ctx.to_ms], |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                        ))
                    })
                    .optional()?
                {
                    if leaf.meta.cwd.is_none() {
                        leaf.meta.cwd = cwd;
                    }
                    if leaf.meta.git_branch.is_none() {
                        leaf.meta.git_branch = branch;
                    }
                }
            }
            if ctx.has_any_imported && leaf.imported_from.is_none() {
                leaf.imported_from = ctx
                    .imported_stmt
                    .query_row(params![h, id], |r| r.get::<_, Option<String>>(0))
                    .optional()?
                    .flatten();
            }
            let model_set: BTreeSet<String> = leaf.models.iter().cloned().collect();
            Ok((model_set, eff_set))
        }

        fn hydrate_node(
            node: &mut SessionRow,
            ctx: &mut HydrateCtx<'_, '_>,
        ) -> rusqlite::Result<(BTreeSet<String>, BTreeSet<String>)> {
            if let Some(own) = node.own.as_deref_mut() {
                let (mut models, mut efforts) = hydrate_leaf(own, ctx)?;
                if node.meta.cwd.is_none() {
                    node.meta.cwd.clone_from(&own.meta.cwd);
                }
                if node.meta.git_branch.is_none() {
                    node.meta.git_branch.clone_from(&own.meta.git_branch);
                }
                if node.imported_from.is_none() {
                    node.imported_from.clone_from(&own.imported_from);
                }
                if let Some(children) = node.children.as_mut() {
                    for child in children {
                        let (cm, ce) = hydrate_node(child, ctx)?;
                        models.extend(cm);
                        efforts.extend(ce);
                    }
                }
                node.models = models.iter().cloned().collect();
                node.efforts = efforts.iter().cloned().collect();
                Ok((models, efforts))
            } else {
                let (mut models, mut efforts) = hydrate_leaf(node, ctx)?;
                if let Some(children) = node.children.as_mut() {
                    for child in children {
                        let (cm, ce) = hydrate_node(child, ctx)?;
                        models.extend(cm);
                        efforts.extend(ce);
                    }
                }
                Ok((models, efforts))
            }
        }

        {
            let mut ctx = HydrateCtx {
                from_ms,
                to_ms,
                full_start,
                full_end,
                has_legacy_hours: i32::from(has_legacy_hours),
                has_any_imported,
                model_stmt: &mut model_stmt,
                effort_stmt: &mut effort_stmt,
                legacy_effort_stmt: &mut legacy_effort_stmt,
                fallback_stmt: &mut fallback_stmt,
                imported_stmt: &mut imported_stmt,
            };
            for root in page.iter_mut() {
                hydrate_node(root, &mut ctx)?;
            }
        }
        self.hydrate_agent_breakdowns_for_rows(page, from_ms, to_ms, search, scoped_filter)?;
        Ok(())
    }
}

fn read_candidate_row(
    row: &rusqlite::Row<'_>,
    include_models: bool,
    include_efforts: bool,
) -> rusqlite::Result<CandidateNode> {
    let mut models: Vec<String> = if include_models {
        decode_json(row, 19)?
    } else {
        Vec::new()
    };
    for model in &mut models {
        if model.ends_with(']') {
            *model = ServiceTier::identity(model).into_owned();
        }
    }
    models.sort_unstable();
    models.dedup();

    let meta = SessionMeta {
        harness: read_harness(row, 0)?,
        session_id: row.get(1)?,
        cwd: row.get(2)?,
        git_branch: row.get(3)?,
        title: row.get(4)?,
        started_ms: row.get(5)?,
        last_active_ms: row.get(6)?,
        source_path: row.get(7)?,
        project_id: row.get(8)?,
    };
    let parent_session_id = row
        .get::<_, Option<String>>(25)?
        .filter(|p| !p.is_empty() && p != &meta.session_id);
    let session_kind = row
        .get::<_, Option<String>>(28)?
        .as_deref()
        .and_then(SessionKind::parse);
    let efforts = if include_efforts {
        split_efforts(row.get::<_, Option<String>>(29)?)
    } else {
        Vec::new()
    };
    let active_in_range = row.get::<_, bool>(30)?;
    let parent_call_id = row
        .get::<_, Option<String>>(31)?
        .filter(|c| !c.trim().is_empty());

    Ok(CandidateNode {
        row: SessionRow {
            meta,
            rating: row.get(9)?,
            cost_usd: row.get(10)?,
            tokens: read_tokens(row, 11)?,
            requests: row.get(17)?,
            tool_calls: row.get(18)?,
            models,
            efforts,
            project_name: row.get(20)?,
            busy_ms: row.get(21)?,
            awaiting_user_ms: row.get(22)?,
            imported_from: None,
            estimated_cost_usd: row.get(23)?,
            unpriced_requests: row.get(24)?,
            parent_session_id,
            parent_call_id,
            agent_role: row.get(26)?,
            agent_path: row.get(27)?,
            session_kind,
            child_count: None,
            own: None,
            children: None,
            matched_child_ids: None,
            agent_breakdown: None,
            matched_agent_ids: None,
        },
        active_in_range,
        extra_search_match: false,
    })
}

pub(crate) fn sort_session_rows(rows: &mut [SessionRow], sort: SessionSort) {
    let span = |r: &SessionRow| {
        r.meta
            .last_active_ms
            .saturating_sub(r.meta.started_ms)
            .max(0)
    };
    match sort {
        SessionSort::Time => rows.sort_unstable_by(|a, b| {
            b.meta
                .last_active_ms
                .cmp(&a.meta.last_active_ms)
                .then_with(|| a.meta.harness.as_str().cmp(b.meta.harness.as_str()))
                .then_with(|| a.meta.session_id.cmp(&b.meta.session_id))
        }),
        SessionSort::Cost => rows.sort_unstable_by(|a, b| {
            b.cost_usd
                .total_cmp(&a.cost_usd)
                .then_with(|| b.meta.last_active_ms.cmp(&a.meta.last_active_ms))
                .then_with(|| a.meta.harness.as_str().cmp(b.meta.harness.as_str()))
                .then_with(|| a.meta.session_id.cmp(&b.meta.session_id))
        }),
        SessionSort::Duration => rows.sort_unstable_by(|a, b| {
            span(b)
                .cmp(&span(a))
                .then_with(|| b.meta.last_active_ms.cmp(&a.meta.last_active_ms))
                .then_with(|| a.meta.harness.as_str().cmp(b.meta.harness.as_str()))
                .then_with(|| a.meta.session_id.cmp(&b.meta.session_id))
        }),
    }
}

fn empty_project_task_stats(bucket_ms: i64, bucket_starts: &[i64]) -> ProjectTaskStats {
    ProjectTaskStats {
        root_tasks: 0,
        raw_sessions: 0,
        avg_task_duration_ms: 0.0,
        avg_session_duration_ms: 0.0,
        longest_task: None,
        longest_session: None,
        busy_ms: None,
        awaiting_user_ms: None,
        bucket_ms,
        buckets: bucket_starts
            .iter()
            .map(|&ts_ms| ProjectActivityBucket {
                ts_ms,
                tasks: 0,
                sessions: 0,
            })
            .collect(),
        by_harness_counts: Vec::new(),
    }
}

fn bucket_index_of(
    started_ms: i64,
    range_from_ms: i64,
    bucket_starts: &[i64],
    bucket_ms: i64,
) -> Option<usize> {
    if bucket_starts.is_empty() || bucket_ms <= 0 {
        return None;
    }
    let clamped = started_ms.max(range_from_ms);
    let pos = bucket_starts.partition_point(|&b_start| b_start <= clamped);
    let idx = pos.saturating_sub(1);
    (idx < bucket_starts.len()).then_some(idx)
}

/// Compact node representation for `project_task_stats` — avoids allocating full `SessionRow`
/// structs, `TokenCounts`, `BTreeSet`s, or cloning `own` subtrees just to compute counts,
/// duration averages, activity buckets, and longest-item metadata.
struct StatNode {
    harness: Harness,
    session_id: String,
    title: Option<String>,
    started_ms: i64,
    last_active_ms: i64,
    busy_ms: Option<u64>,
    awaiting_user_ms: Option<u64>,
    parent_session_id: Option<String>,
    parent_call_id: Option<String>,
    active_in_range: bool,
}

fn compute_project_task_stats_from_stat_nodes(
    store: &Store,
    nodes: &mut Vec<StatNode>,
    canonical_project: &str,
    range: TimeRange,
    bucket_ms: i64,
    bucket_starts: &[i64],
) -> StoreResult<ProjectTaskStats> {
    let mut buckets: Vec<ProjectActivityBucket> = bucket_starts
        .iter()
        .map(|&ts_ms| ProjectActivityBucket {
            ts_ms,
            tasks: 0,
            sessions: 0,
        })
        .collect();
    let mut harness_counts: BTreeMap<Harness, (u32, u32)> = BTreeMap::new();

    let mut raw_count = 0_u32;
    let mut raw_total_dur = 0_f64;
    let mut longest_raw: Option<ProjectLongestItem> = None;
    let mut busy_ms: Option<u64> = None;
    let mut awaiting_ms: Option<u64> = None;

    for c in nodes.iter().filter(|c| c.active_in_range) {
        raw_count = raw_count.saturating_add(1);
        let dur = c.last_active_ms.saturating_sub(c.started_ms).max(0);
        raw_total_dur += dur as f64;
        if longest_raw.as_ref().is_none_or(|cur| dur > cur.duration_ms) {
            longest_raw = Some(ProjectLongestItem {
                harness: c.harness,
                session_id: c.session_id.clone(),
                title: c.title.clone(),
                duration_ms: dur,
            });
        }
        if let Some(b) = c.busy_ms {
            busy_ms = Some(busy_ms.unwrap_or(0).saturating_add(b));
        }
        if let Some(a) = c.awaiting_user_ms {
            awaiting_ms = Some(awaiting_ms.unwrap_or(0).saturating_add(a));
        }
        harness_counts.entry(c.harness).or_default().1 += 1;
        if let Some(idx) = bucket_index_of(c.started_ms, range.from_ms, bucket_starts, bucket_ms) {
            buckets[idx].sessions += 1;
        }
    }

    // Pull inactive same-project ancestors if any parent is missing.
    let mut known: HashSet<(Harness, String)> = HashSet::with_capacity(nodes.len());
    for n in nodes.iter() {
        known.insert((n.harness, n.session_id.clone()));
    }
    let any_missing = nodes.iter().any(|n| {
        n.parent_session_id
            .as_deref()
            .is_some_and(|p| !known.contains(&(n.harness, p.to_owned())))
    });
    if any_missing {
        let mut checked: HashSet<(Harness, String)> = HashSet::new();
        let mut cursor = 0;
        let mut stmt = store.conn.prepare_cached(
            "SELECT m.harness, m.session_id, m.title, m.started_ms, m.last_active_ms,
                    m.project_id, COALESCE(p.hidden, 0), l.parent_session_id, l.parent_call_id
             FROM sessions m
             LEFT JOIN projects p ON p.id = m.project_id
             LEFT JOIN session_lineages l USING (harness, session_id)
             WHERE m.harness = ?1 AND m.session_id = ?2",
        )?;
        while cursor < nodes.len() {
            let harness = nodes[cursor].harness;
            let maybe_parent = nodes[cursor].parent_session_id.clone();
            cursor += 1;
            let Some(parent_id) = maybe_parent else {
                continue;
            };
            let key = (harness, parent_id.clone());
            if known.contains(&key) || !checked.insert(key.clone()) {
                continue;
            }
            let found = stmt
                .query_row(params![harness.as_str(), parent_id], |row| {
                    let h = read_harness(row, 0)?;
                    let sid: String = row.get(1)?;
                    let proj: Option<String> = row.get(5)?;
                    let hidden: bool = row.get(6)?;
                    let p_of_p = row
                        .get::<_, Option<String>>(7)?
                        .filter(|p| !p.is_empty() && p != &sid);
                    let p_call = row
                        .get::<_, Option<String>>(8)?
                        .filter(|c| !c.trim().is_empty());
                    Ok((
                        hidden,
                        proj,
                        StatNode {
                            harness: h,
                            session_id: sid,
                            title: row.get(2)?,
                            started_ms: row.get(3)?,
                            last_active_ms: row.get(4)?,
                            busy_ms: None,
                            awaiting_user_ms: None,
                            parent_session_id: p_of_p,
                            parent_call_id: p_call,
                            active_in_range: false,
                        },
                    ))
                })
                .optional()?;
            if let Some((hidden, proj, ancestor)) = found {
                if !hidden && proj.as_deref() == Some(canonical_project) {
                    known.insert(key);
                    nodes.push(ancestor);
                }
            }
        }
    }

    let has_parent_calls = nodes.iter().any(|n| n.parent_call_id.is_some());
    let spawn_claims = if has_parent_calls {
        store.load_spawn_claims()?
    } else {
        HashMap::new()
    };

    if nodes.is_empty() {
        return Ok(ProjectTaskStats {
            root_tasks: 0,
            raw_sessions: raw_count,
            avg_task_duration_ms: 0.0,
            avg_session_duration_ms: 0.0,
            longest_task: None,
            longest_session: longest_raw,
            busy_ms,
            awaiting_user_ms: awaiting_ms,
            bucket_ms,
            buckets,
            by_harness_counts: Vec::new(),
        });
    }

    nodes.sort_unstable_by(|a, b| {
        a.started_ms
            .cmp(&b.started_ms)
            .then_with(|| a.harness.as_str().cmp(b.harness.as_str()))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    let n = nodes.len();
    let mut index_by_key: HashMap<(Harness, &str), usize> = HashMap::with_capacity(n);
    for (idx, node) in nodes.iter().enumerate() {
        index_by_key.insert((node.harness, node.session_id.as_str()), idx);
    }
    let mut parent_idx: Vec<Option<usize>> = vec![None; n];
    for i in 0..n {
        let Some(parent_id) = nodes[i].parent_session_id.as_deref() else {
            continue;
        };
        if parent_id == nodes[i].session_id {
            continue;
        }
        let Some(&p_idx) = index_by_key.get(&(nodes[i].harness, parent_id)) else {
            continue;
        };
        if !spawn_claims.is_empty() {
            if let Some(call_id) = nodes[i].parent_call_id.as_deref() {
                if let Some(claimed_child) =
                    spawn_claims.get(&(nodes[i].harness, parent_id.to_owned(), call_id.to_owned()))
                {
                    if claimed_child != &nodes[i].session_id {
                        continue;
                    }
                }
            }
        }
        parent_idx[i] = Some(p_idx);
    }
    drop(index_by_key);

    // Identical deterministic cycle breaking to `build_task_forest`.
    let mut state = vec![0u8; n];
    let mut chain = Vec::new();
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        chain.clear();
        let mut cur = Some(start);
        while let Some(u) = cur {
            if state[u] == 0 {
                state[u] = 1;
                chain.push(u);
                cur = parent_idx[u];
            } else {
                if state[u] == 1 {
                    if let Some(pos) = chain.iter().position(|&x| x == u) {
                        let cycle = &chain[pos..];
                        if let Some(&root_in_cycle) = cycle.iter().min_by(|&&a, &&b| {
                            nodes[a]
                                .started_ms
                                .cmp(&nodes[b].started_ms)
                                .then_with(|| nodes[a].session_id.cmp(&nodes[b].session_id))
                        }) {
                            parent_idx[root_in_cycle] = None;
                        }
                    }
                }
                break;
            }
        }
        for &u in &chain {
            state[u] = 2;
        }
    }

    // Aggregate `(min_started, max_last, has_active)` directly onto each node's root in O(N).
    let mut root_of: Vec<usize> = vec![usize::MAX; n];
    for i in 0..n {
        if root_of[i] != usize::MAX {
            continue;
        }
        chain.clear();
        let mut cur = i;
        while let Some(p) = parent_idx[cur] {
            if root_of[cur] != usize::MAX {
                cur = root_of[cur];
                break;
            }
            chain.push(cur);
            cur = p;
        }
        let r = if root_of[cur] != usize::MAX {
            root_of[cur]
        } else {
            root_of[cur] = cur;
            cur
        };
        for &u in &chain {
            root_of[u] = r;
        }
    }

    let mut span_by_root: Vec<Option<(i64, i64)>> = vec![None; n];
    for i in 0..n {
        if !nodes[i].active_in_range {
            continue;
        }
        let r = root_of[i];
        let s = nodes[i].started_ms;
        let e = nodes[i].last_active_ms;
        match &mut span_by_root[r] {
            Some((ms, me)) => {
                *ms = (*ms).min(s);
                *me = (*me).max(e);
            }
            None => span_by_root[r] = Some((s, e)),
        }
    }

    let mut root_count = 0_u32;
    let mut task_total_dur = 0_f64;
    let mut longest_task: Option<ProjectLongestItem> = None;
    for r in 0..n {
        if parent_idx[r].is_some() {
            continue;
        }
        let Some((min_s, max_e)) = span_by_root[r] else {
            continue;
        };
        root_count = root_count.saturating_add(1);
        let dur = max_e.saturating_sub(min_s).max(0);
        task_total_dur += dur as f64;
        if longest_task
            .as_ref()
            .is_none_or(|cur| dur > cur.duration_ms)
        {
            longest_task = Some(ProjectLongestItem {
                harness: nodes[r].harness,
                session_id: nodes[r].session_id.clone(),
                title: nodes[r].title.clone(),
                duration_ms: dur,
            });
        }
        harness_counts.entry(nodes[r].harness).or_default().0 += 1;
        if let Some(idx) = bucket_index_of(min_s, range.from_ms, bucket_starts, bucket_ms) {
            buckets[idx].tasks += 1;
        }
    }

    let by_harness_counts = harness_counts
        .into_iter()
        .map(|(harness, (tasks, sessions))| ProjectHarnessCount {
            harness,
            tasks,
            sessions,
        })
        .collect();

    Ok(ProjectTaskStats {
        root_tasks: root_count,
        raw_sessions: raw_count,
        avg_task_duration_ms: if root_count > 0 {
            task_total_dur / f64::from(root_count)
        } else {
            0.0
        },
        avg_session_duration_ms: if raw_count > 0 {
            raw_total_dur / f64::from(raw_count)
        } else {
            0.0
        },
        longest_task,
        longest_session: longest_raw,
        busy_ms,
        awaiting_user_ms: awaiting_ms,
        bucket_ms,
        buckets,
        by_harness_counts,
    })
}

fn compute_project_task_stats_from_candidates(
    store: &Store,
    candidates: &mut Vec<CandidateNode>,
    canonical_project: Option<&str>,
    range: TimeRange,
    bucket_ms: i64,
    bucket_starts: &[i64],
) -> StoreResult<ProjectTaskStats> {
    let mut buckets: Vec<ProjectActivityBucket> = bucket_starts
        .iter()
        .map(|&ts_ms| ProjectActivityBucket {
            ts_ms,
            tasks: 0,
            sessions: 0,
        })
        .collect();
    let mut harness_counts: BTreeMap<Harness, (u32, u32)> = BTreeMap::new();

    let mut raw_count = 0_u32;
    let mut raw_total_dur = 0_f64;
    let mut longest_raw: Option<ProjectLongestItem> = None;
    let mut busy_ms: Option<u64> = None;
    let mut awaiting_ms: Option<u64> = None;

    for c in candidates.iter().filter(|c| c.active_in_range) {
        raw_count = raw_count.saturating_add(1);
        let dur = c
            .row
            .meta
            .last_active_ms
            .saturating_sub(c.row.meta.started_ms)
            .max(0);
        raw_total_dur += dur as f64;
        if longest_raw.as_ref().is_none_or(|cur| dur > cur.duration_ms) {
            longest_raw = Some(ProjectLongestItem {
                harness: c.row.meta.harness,
                session_id: c.row.meta.session_id.clone(),
                title: c.row.meta.title.clone(),
                duration_ms: dur,
            });
        }
        if let Some(b) = c.row.busy_ms {
            busy_ms = Some(busy_ms.unwrap_or(0).saturating_add(b));
        }
        if let Some(a) = c.row.awaiting_user_ms {
            awaiting_ms = Some(awaiting_ms.unwrap_or(0).saturating_add(a));
        }
        harness_counts.entry(c.row.meta.harness).or_default().1 += 1;
        if let Some(idx) = bucket_index_of(
            c.row.meta.started_ms,
            range.from_ms,
            bucket_starts,
            bucket_ms,
        ) {
            buckets[idx].sessions += 1;
        }
    }

    store.pull_inactive_ancestors(candidates, canonical_project)?;
    let spawn_claims = store.load_spawn_claims()?;
    let tasks = build_task_forest(std::mem::take(candidates), &spawn_claims);
    let root_count = tasks.len() as u32;
    let mut task_total_dur = 0_f64;
    let mut longest_task: Option<ProjectLongestItem> = None;

    for t in &tasks {
        let dur = t
            .meta
            .last_active_ms
            .saturating_sub(t.meta.started_ms)
            .max(0);
        task_total_dur += dur as f64;
        if longest_task
            .as_ref()
            .is_none_or(|cur| dur > cur.duration_ms)
        {
            longest_task = Some(ProjectLongestItem {
                harness: t.meta.harness,
                session_id: t.meta.session_id.clone(),
                title: t.meta.title.clone(),
                duration_ms: dur,
            });
        }
        harness_counts.entry(t.meta.harness).or_default().0 += 1;
        if let Some(idx) =
            bucket_index_of(t.meta.started_ms, range.from_ms, bucket_starts, bucket_ms)
        {
            buckets[idx].tasks += 1;
        }
    }

    let by_harness_counts = harness_counts
        .into_iter()
        .map(|(harness, (tasks, sessions))| ProjectHarnessCount {
            harness,
            tasks,
            sessions,
        })
        .collect();

    Ok(ProjectTaskStats {
        root_tasks: root_count,
        raw_sessions: raw_count,
        avg_task_duration_ms: if root_count > 0 {
            task_total_dur / f64::from(root_count)
        } else {
            0.0
        },
        avg_session_duration_ms: if raw_count > 0 {
            raw_total_dur / f64::from(raw_count)
        } else {
            0.0
        },
        longest_task,
        longest_session: longest_raw,
        busy_ms,
        awaiting_user_ms: awaiting_ms,
        bucket_ms,
        buckets,
        by_harness_counts,
    })
}

struct SubtreeRollup {
    cost_usd: f64,
    estimated_cost_usd: f64,
    unpriced_requests: u64,
    tokens: TokenCounts,
    requests: u64,
    tool_calls: u64,
    min_started_ms: Option<i64>,
    max_last_active_ms: Option<i64>,
    models: BTreeSet<String>,
    efforts: BTreeSet<String>,
    descendant_count: u32,
}

struct TaskLink<'a> {
    harness: Harness,
    session_id: &'a str,
    project_id: Option<&'a str>,
    started_ms: i64,
    parent_session_id: Option<&'a str>,
    parent_call_id: Option<&'a str>,
}

// Ranking and display must use identical project, spawn, cycle and child ordering rules.
fn task_edges(
    nodes: &[TaskLink<'_>],
    spawn_claims: &SpawnClaimMap,
) -> (Vec<usize>, Vec<Vec<usize>>) {
    let n = nodes.len();

    let mut index_by_key: HashMap<(Harness, &str), usize> = HashMap::with_capacity(n);
    for (idx, node) in nodes.iter().enumerate() {
        index_by_key.insert((node.harness, node.session_id), idx);
    }

    let mut parent_idx: Vec<Option<usize>> = vec![None; n];
    for i in 0..n {
        let Some(parent_id) = nodes[i].parent_session_id else {
            continue;
        };
        if parent_id == nodes[i].session_id {
            continue;
        }
        let Some(&p_idx) = index_by_key.get(&(nodes[i].harness, parent_id)) else {
            continue;
        };
        if nodes[p_idx].project_id != nodes[i].project_id {
            continue;
        }
        if !spawn_claims.is_empty() {
            if let Some(call_id) = nodes[i].parent_call_id {
                if let Some(claimed_child) =
                    spawn_claims.get(&(nodes[i].harness, parent_id.to_owned(), call_id.to_owned()))
                {
                    if claimed_child != nodes[i].session_id {
                        continue;
                    }
                }
            }
        }
        parent_idx[i] = Some(p_idx);
    }
    drop(index_by_key);

    // Deterministic cycle detection & breaking (0 = unvisited, 1 = visiting, 2 = done).
    let mut state = vec![0u8; n];
    let mut chain = Vec::new();
    for start in 0..n {
        if state[start] != 0 {
            continue;
        }
        chain.clear();
        let mut cur = Some(start);
        while let Some(u) = cur {
            if state[u] == 0 {
                state[u] = 1;
                chain.push(u);
                cur = parent_idx[u];
            } else {
                if state[u] == 1 {
                    if let Some(pos) = chain.iter().position(|&x| x == u) {
                        let cycle = &chain[pos..];
                        if let Some(&root_in_cycle) = cycle.iter().min_by(|&&a, &&b| {
                            nodes[a]
                                .started_ms
                                .cmp(&nodes[b].started_ms)
                                .then_with(|| nodes[a].session_id.cmp(nodes[b].session_id))
                        }) {
                            parent_idx[root_in_cycle] = None;
                        }
                    }
                }
                break;
            }
        }
        for &u in &chain {
            state[u] = 2;
        }
    }

    let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut roots = Vec::new();
    for (i, parent) in parent_idx.iter().enumerate() {
        if let Some(p) = *parent {
            children_of[p].push(i);
        } else {
            roots.push(i);
        }
    }
    for kids in &mut children_of {
        if kids.len() > 1 {
            kids.sort_unstable_by(|&a, &b| {
                nodes[a]
                    .started_ms
                    .cmp(&nodes[b].started_ms)
                    .then_with(|| nodes[a].session_id.cmp(nodes[b].session_id))
            });
        }
    }

    (roots, children_of)
}

/// Pure, deterministic O(N) forest builder:
/// 1. Merges only on explicit `parent_session_id` within the exact same `(harness, project_id)`.
/// 2. Rejects any child link whose `parent_call_id` conflicts with a recorded parent `SpawnClaim`
///    pointing to a different `child_session_id`.
/// 3. Breaks any parent-chain cycles deterministically at the earliest `(started_ms, session_id)` node.
/// 4. Preserves each child node's own usage while rolling up task totals to the root task.
pub(crate) fn build_task_forest(
    mut nodes: Vec<CandidateNode>,
    spawn_claims: &SpawnClaimMap,
) -> Vec<SessionRow> {
    if nodes.is_empty() {
        return Vec::new();
    }
    nodes.sort_unstable_by(|a, b| {
        a.row
            .meta
            .started_ms
            .cmp(&b.row.meta.started_ms)
            .then_with(|| a.row.meta.harness.as_str().cmp(b.row.meta.harness.as_str()))
            .then_with(|| a.row.meta.session_id.cmp(&b.row.meta.session_id))
    });

    let links = nodes
        .iter()
        .map(|n| TaskLink {
            harness: n.row.meta.harness,
            session_id: &n.row.meta.session_id,
            project_id: n.row.meta.project_id.as_deref(),
            started_ms: n.row.meta.started_ms,
            parent_session_id: n.row.parent_session_id.as_deref(),
            parent_call_id: n.row.parent_call_id.as_deref(),
        })
        .collect::<Vec<_>>();
    let (roots, children_of) = task_edges(&links, spawn_claims);
    drop(links);
    let mut slots: Vec<Option<CandidateNode>> = nodes.into_iter().map(Some).collect();

    fn assemble(
        u: usize,
        is_root: bool,
        slots: &mut [Option<CandidateNode>],
        children_of: &[Vec<usize>],
    ) -> Option<(SessionRow, SubtreeRollup)> {
        let node = slots[u].take()?;
        let mut child_rows = Vec::with_capacity(children_of[u].len());
        let mut rollup = SubtreeRollup {
            cost_usd: node.row.cost_usd,
            estimated_cost_usd: node.row.estimated_cost_usd,
            unpriced_requests: node.row.unpriced_requests,
            tokens: node.row.tokens,
            requests: node.row.requests,
            tool_calls: node.row.tool_calls,
            min_started_ms: node.active_in_range.then_some(node.row.meta.started_ms),
            max_last_active_ms: node.active_in_range.then_some(node.row.meta.last_active_ms),
            models: node.row.models.iter().cloned().collect(),
            efforts: node.row.efforts.iter().cloned().collect(),
            descendant_count: 0,
        };

        for &c in &children_of[u] {
            if let Some((child_row, child_rollup)) = assemble(c, false, slots, children_of) {
                rollup.cost_usd += child_rollup.cost_usd;
                rollup.estimated_cost_usd += child_rollup.estimated_cost_usd;
                rollup.unpriced_requests += child_rollup.unpriced_requests;
                rollup.tokens.add(&child_rollup.tokens);
                rollup.requests += child_rollup.requests;
                rollup.tool_calls += child_rollup.tool_calls;
                if let Some(s) = child_rollup.min_started_ms {
                    rollup.min_started_ms = Some(rollup.min_started_ms.map_or(s, |cur| cur.min(s)));
                }
                if let Some(e) = child_rollup.max_last_active_ms {
                    rollup.max_last_active_ms =
                        Some(rollup.max_last_active_ms.map_or(e, |cur| cur.max(e)));
                }
                rollup.models.extend(child_rollup.models);
                rollup.efforts.extend(child_rollup.efforts);
                rollup.descendant_count = rollup
                    .descendant_count
                    .saturating_add(1)
                    .saturating_add(child_rollup.descendant_count);
                child_rows.push(child_row);
            }
        }

        if !node.active_in_range && child_rows.is_empty() {
            return None;
        }

        let mut out = node.row;
        if is_root {
            if !child_rows.is_empty() {
                let mut own_self = out.clone();
                if !node.active_in_range {
                    if let Some(s) = rollup.min_started_ms {
                        own_self.meta.started_ms = s;
                        own_self.meta.last_active_ms = s;
                    }
                }
                out.own = Some(Box::new(own_self));
                out.cost_usd = rollup.cost_usd;
                out.estimated_cost_usd = rollup.estimated_cost_usd;
                out.unpriced_requests = rollup.unpriced_requests;
                out.tokens = rollup.tokens;
                out.requests = rollup.requests;
                out.tool_calls = rollup.tool_calls;
                if let Some(s) = rollup.min_started_ms {
                    out.meta.started_ms = s;
                }
                if let Some(e) = rollup.max_last_active_ms {
                    out.meta.last_active_ms = e;
                }
                out.models = rollup.models.iter().cloned().collect();
                out.efforts = rollup.efforts.iter().cloned().collect();
                out.child_count = Some(rollup.descendant_count);
                out.children = Some(child_rows);
            }
        } else if !child_rows.is_empty() {
            out.child_count = Some(rollup.descendant_count);
            out.children = Some(child_rows);
        }

        Some((out, rollup))
    }

    let mut out_roots = Vec::with_capacity(roots.len());
    for r in roots {
        if let Some((task, _)) = assemble(r, true, &mut slots, &children_of) {
            out_roots.push(task);
        }
    }
    out_roots
}

fn agent_slice_matches_query(slice: &SessionAgentBreakdown, q: &str) -> bool {
    slice.agent_id.to_lowercase().contains(q)
        || slice
            .agent_role
            .as_deref()
            .is_some_and(|r| r.to_lowercase().contains(q))
        || slice
            .agent_path
            .as_deref()
            .is_some_and(|p| p.to_lowercase().contains(q))
        || slice.models.iter().any(|m| m.to_lowercase().contains(q))
        || slice
            .efforts
            .as_deref()
            .is_some_and(|es| es.iter().any(|e| e.to_lowercase().contains(q)))
}

fn node_matches_text(row: &SessionRow, q: &str) -> bool {
    row.meta.session_id.to_lowercase().contains(q)
        || row
            .meta
            .title
            .as_deref()
            .is_some_and(|t| t.to_lowercase().contains(q))
        || row
            .meta
            .cwd
            .as_deref()
            .is_some_and(|c| c.to_lowercase().contains(q))
        || row
            .meta
            .git_branch
            .as_deref()
            .is_some_and(|b| b.to_lowercase().contains(q))
        || row
            .project_name
            .as_deref()
            .is_some_and(|p| p.to_lowercase().contains(q))
        || row
            .agent_role
            .as_deref()
            .is_some_and(|r| r.to_lowercase().contains(q))
        || row
            .agent_path
            .as_deref()
            .is_some_and(|p| p.to_lowercase().contains(q))
        || row.session_kind.is_some_and(|k| k.as_str().contains(q))
        || row.models.iter().any(|m| m.to_lowercase().contains(q))
        || row.efforts.iter().any(|e| e.to_lowercase().contains(q))
}

fn collect_matching_descendants(
    children: &[SessionRow],
    pred: &impl Fn(&SessionRow) -> bool,
    out: &mut Vec<String>,
) {
    for child in children {
        if pred(child) {
            out.push(child.meta.session_id.clone());
        }
        if let Some(grand) = child.children.as_deref() {
            collect_matching_descendants(grand, pred, out);
        }
    }
}

fn filter_task_by_target_id(task: &mut SessionRow, target_id: &str) -> bool {
    let root_matches = task.meta.session_id == target_id;
    let mut matched = Vec::new();
    if let Some(children) = task.children.as_deref() {
        collect_matching_descendants(children, &|r| r.meta.session_id == target_id, &mut matched);
    }
    if !matched.is_empty() {
        merge_matched_ids(&mut task.matched_child_ids, matched);
        return true;
    }
    root_matches
}

fn filter_task_by_search(
    task: &mut SessionRow,
    q: &str,
    extra_matches: &HashSet<(Harness, String)>,
) -> bool {
    let matches_one = |r: &SessionRow| {
        extra_matches.contains(&(r.meta.harness, r.meta.session_id.clone()))
            || node_matches_text(r, q)
    };
    let root_self = task.own.as_deref().unwrap_or(task);
    let root_matches = matches_one(root_self);
    let mut matched = Vec::new();
    if let Some(children) = task.children.as_deref() {
        collect_matching_descendants(children, &matches_one, &mut matched);
    }
    if !matched.is_empty() {
        merge_matched_ids(&mut task.matched_child_ids, matched);
        return true;
    }
    root_matches
}

fn merge_matched_ids(slot: &mut Option<Vec<String>>, incoming: Vec<String>) {
    let target = slot.get_or_insert_with(Vec::new);
    for id in incoming {
        if !target.contains(&id) {
            target.push(id);
        }
    }
}
