//! Per-file Wrapped aggregates. Never store message text, samples or paths.
//! Only an explicit year scan opens this journal. Existing reports bypass it.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde::Serialize;
use tokencup_model::{Harness, NamedCount, TimeRange};
use tokencup_store::Store;

use crate::{logs, phrase_id, read_cache, text, top_counts, Deadline, Input, Logs, Session};

pub(super) struct Observer {
    pub db: PathBuf,
    pub emit: Box<dyn Fn(ScanProgress) + Send + Sync>,
}

#[derive(Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanProgress {
    pub year: i32,
    pub generated_ms: i64,
    pub total_files: usize,
    pub done_files: usize,
    pub reused_files: usize,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub remaining_ms: Option<u64>,
}

#[derive(Default)]
pub(super) struct Resume {
    conn: Option<Connection>,
    cached: BTreeMap<usize, Vec<Session>>,
    pending: Vec<(String, String, Harness)>,
    obsolete: Vec<String>,
    progress: ScanProgress,
    started: Option<Instant>,
    last_emit: Option<Instant>,
    last_write: Option<Instant>,
    reused_bytes: u64,
    salt: u64,
    paused_ms: u64,
    high_water: u64,
}

fn bytes(input: &Input) -> u64 {
    input.stamps.iter().flatten().map(|s| s.0).sum()
}

fn key(year: i32, input: &Input) -> String {
    format!("wrapped:{year}:part:{:016x}", input.source_key())
}

fn stamp(input: &Input, salt: u64) -> Option<u64> {
    // OpenCode can change in a WAL without changing the main database file.
    if input.harness == Harness::Opencode
        || input.stamps.is_empty()
        || input.stamps.iter().any(Option::is_none)
    {
        return None;
    }
    let mut h = DefaultHasher::new();
    (salt, &input.fallback, &input.stamps).hash(&mut h);
    Some(h.finish())
}

impl Resume {
    pub fn new(
        year: i32,
        generated_ms: i64,
        range: TimeRange,
        logs: &Logs,
        deadline: Deadline<'_>,
    ) -> Self {
        let Some(control) = deadline.background else {
            return Self::default();
        };
        let Some(observer) = &control.observer else {
            return Self::default();
        };
        let mut hash = DefaultHasher::new();
        ("session-v1", range.from_ms, range.to_ms).hash(&mut hash);
        if let Some(cal) = deadline.calendar {
            cal.time_zone().iana_name().hash(&mut hash);
        }
        let mut this = Self {
            progress: ScanProgress {
                year,
                generated_ms,
                total_files: logs.0.len(),
                total_bytes: logs.0.iter().map(bytes).sum(),
                ..Default::default()
            },
            salt: hash.finish(),
            ..Default::default()
        };
        if let Ok(conn) =
            Connection::open_with_flags(&observer.db, OpenFlags::SQLITE_OPEN_READ_WRITE)
        {
            let _ = conn.busy_timeout(Duration::from_millis(150));
            let _ = this.restore(&conn, logs, deadline);
            this.conn = Some(conn);
        }
        this.reused_bytes = this.progress.done_bytes;
        this.progress.reused_files = this.progress.done_files;
        this.paused_ms = control.visibility.paused_ms();
        this.started = Some(Instant::now());
        this.last_write = this.started;
        this.emit(deadline, true);
        this
    }

    fn restore(
        &mut self,
        conn: &Connection,
        logs: &Logs,
        deadline: Deadline<'_>,
    ) -> rusqlite::Result<()> {
        let year = self.progress.year;
        let lookup: HashMap<_, _> = logs
            .0
            .iter()
            .enumerate()
            .map(|(i, input)| (key(year, input), i))
            .collect();
        let mut stmt = conn.prepare("SELECT key,value FROM kv WHERE key GLOB ?")?;
        let mut rows = stmt.query([format!("wrapped:{year}:part:*")])?;
        while let Some(row) = rows.next()? {
            // Drop the read transaction instead of waiting on visibility with a WAL snapshot.
            if deadline.background.is_some_and(|c| {
                c.is_cancelled()
                    || c.visibility
                        .hidden
                        .load(std::sync::atomic::Ordering::Acquire)
            }) {
                break;
            }
            let id: String = row.get(0)?;
            let Some(&index) = lookup.get(&id) else {
                self.obsolete.push(id);
                continue;
            };
            let input = &logs.0[index];
            let Some(expected) = stamp(input, self.salt) else {
                continue;
            };
            let Ok(raw) = row.get_ref(1)?.as_str() else {
                continue;
            };
            let Ok((saved, sessions, offsets)) =
                serde_json::from_str::<(u64, Vec<Session>, Option<Vec<u64>>)>(raw)
            else {
                continue;
            };
            if saved != expected || sessions.iter().any(|s| s.stats.is_none()) {
                continue;
            }
            if let Some(offsets) = offsets {
                input.restore_offsets(offsets);
            }
            self.cached.insert(index, sessions);
            self.progress.done_files += 1;
            self.progress.done_bytes += bytes(input);
        }
        Ok(())
    }

    pub fn take_cached(&mut self) -> BTreeMap<usize, Vec<Session>> {
        std::mem::take(&mut self.cached)
    }
    pub fn reused(&self) -> bool {
        self.progress.reused_files != 0
    }

    pub fn completed(
        &mut self,
        input: &Input,
        sessions: Option<&[Session]>,
        deadline: Deadline<'_>,
    ) {
        if self.started.is_none() {
            return;
        }
        if let (Some(sessions), Some(signature)) = (sessions, stamp(input, self.salt)) {
            if self.conn.is_some()
                && sessions.iter().all(|s| {
                    s.stats.is_some()
                        && s.id.len() <= 512
                        && !s.id.contains(['/', '\\'])
                        && text::mask_secrets(&s.id) == s.id
                })
            {
                if deadline.expired() {
                    return;
                }
                // The original stamp guards the next read even if a writer
                // appends while we are scanning. Never adopt a newer stamp.
                if let Ok(json) =
                    serde_json::to_string(&(signature, sessions, input.checkpoint_offsets()))
                {
                    if json.len() <= 1024 * 1024 {
                        self.pending
                            .push((key(self.progress.year, input), json, input.harness));
                    }
                }
            }
        }
        self.progress.done_files += 1;
        self.progress.done_bytes += bytes(input);
        if self.pending.len() >= 128
            || self
                .last_write
                .is_some_and(|i| i.elapsed() >= Duration::from_secs(2))
        {
            self.flush(deadline);
        }
        self.emit(deadline, false);
    }

    fn flush(&mut self, deadline: Deadline<'_>) {
        let Some(conn) = &mut self.conn else { return };
        let pending = std::mem::take(&mut self.pending);
        let obsolete = std::mem::take(&mut self.obsolete);
        self.last_write = Some(Instant::now());
        if pending.is_empty() && obsolete.is_empty() {
            return;
        }
        // Best effort only. Disk pressure must never lose the completed report.
        let write = || -> rusqlite::Result<()> {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            // Check under the write lock so deletion cannot race a late checkpoint.
            if deadline.background.is_some_and(|c| c.is_cancelled()) {
                return Ok(());
            }
            {
                let mut delete = tx.prepare_cached("DELETE FROM kv WHERE key=?")?;
                for id in obsolete {
                    delete.execute([id])?;
                }
                let mut put=tx.prepare_cached("INSERT INTO kv(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value")?;
                // Check membership in the same write transaction as the insert.
                // A project may have been hidden after this batch was read.
                let hidden: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM projects WHERE hidden)",
                    [],
                    |r| r.get(0),
                )?;
                let mut excluded=tx.prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM json_each(?1,'$[1]') part
                     JOIN sessions s ON s.harness=?2 AND s.session_id=json_extract(part.value,'$.id')
                     JOIN projects p ON p.id=s.project_id WHERE p.hidden)")?;
                for (id, json, harness) in pending {
                    if hidden
                        && excluded
                            .query_row(params![json, harness.as_str()], |r| r.get::<_, bool>(0))?
                    {
                        delete.execute([id])?;
                        continue;
                    }
                    put.execute(params![id, json])?;
                }
            }
            tx.commit()
        };
        if write().is_err() {
            log_checkpoint_failure();
        }
    }

    pub fn tick(&mut self, inputs: &[Input], deadline: Deadline<'_>) {
        if self.started.is_none() {
            return;
        }
        let active: u64 = inputs
            .iter()
            .map(|i| {
                i.position
                    .load(std::sync::atomic::Ordering::Relaxed)
                    .min(bytes(i))
            })
            .sum();
        self.high_water = self.high_water.max(self.progress.done_bytes + active);
        if !self.pending.is_empty()
            && self
                .last_write
                .is_some_and(|i| i.elapsed() >= Duration::from_secs(2))
        {
            self.flush(deadline);
        }
        self.emit(deadline, false);
    }

    fn emit(&mut self, deadline: Deadline<'_>, force: bool) {
        let Some(control) = deadline.background else {
            return;
        };
        let Some(observer) = &control.observer else {
            return;
        };
        if control.is_cancelled()
            || (!force
                && self
                    .last_emit
                    .is_some_and(|i| i.elapsed() < Duration::from_millis(350)))
        {
            return;
        }
        let Some(start) = self.started else { return };
        let elapsed = (start.elapsed().as_millis() as u64).saturating_sub(
            control
                .visibility
                .paused_ms()
                .saturating_sub(self.paused_ms),
        );
        let mut p = self.progress;
        p.done_bytes = p.done_bytes.max(self.high_water).min(p.total_bytes);
        let done = p.done_files - p.reused_files;
        // Weigh bytes plus a small fixed open/close cost per input. Reused
        // inputs never inflate measured throughput.
        let work = (p.done_bytes - self.reused_bytes) as f64 + done as f64 * 65536.;
        let left =
            (p.total_bytes - p.done_bytes) as f64 + (p.total_files - p.done_files) as f64 * 65536.;
        p.remaining_ms = if work > 0. && elapsed >= 1000 && left > 0. {
            Some((elapsed as f64 * left / work).ceil() as u64)
        } else {
            None
        };
        self.last_emit = Some(Instant::now());
        (observer.emit)(p);
    }
    pub fn finish(&mut self, deadline: Deadline<'_>) {
        self.flush(deadline);
        self.emit(deadline, true);
    }
}

fn log_checkpoint_failure() {
    // The journal is optional. Never log a path or a SQLite value here.
    #[cfg(debug_assertions)]
    eprintln!("Wrapped checkpoint write skipped");
}

// Keep only hashes of short phrases in the journal. Resolve names from the
// previous top ten, fresh sessions, or one source per newly eligible phrase.
// Include ties at the cutoff to keep lexical ordering identical on resume.
pub(super) fn top_phrases(
    counts: HashMap<u64, u64>,
    mut names: HashMap<u64, String>,
    origins: HashMap<u64, u64>,
    store: &Store,
    year: i32,
    logs: &Logs,
    deadline: Deadline<'_>,
) -> Result<Vec<NamedCount>> {
    let mut freq: Vec<_> = counts.values().copied().filter(|&n| n >= 3).collect();
    freq.sort_unstable_by(|a, b| b.cmp(a));
    let cutoff = freq.get(9).copied().unwrap_or(3);
    let mut missing: HashSet<_> = counts
        .iter()
        .filter_map(|(&id, &n)| (n >= cutoff && !names.contains_key(&id)).then_some(id))
        .collect();
    if !missing.is_empty() {
        if let Ok(Some(cached)) = read_cache(store, year) {
            for phrase in cached.report.top_phrases {
                let id = phrase_id(&phrase.name);
                if missing.remove(&id) {
                    names.insert(id, phrase.name);
                }
            }
        }
    }
    if !missing.is_empty() {
        let sources: HashSet<_> = missing
            .iter()
            .filter_map(|id| origins.get(id))
            .copied()
            .collect();
        let range = super::reporting_year(
            year,
            tokencup_insights::settings::load(store)?
                .statistics_time_zone
                .as_deref(),
        )?;
        for source in &logs.0 {
            deadline.check()?;
            if missing.is_empty() {
                break;
            }
            if !sources.contains(&source.source_key()) {
                continue;
            }
            if let Ok(sessions) = logs::read(source, range, deadline) {
                for session in sessions {
                    for (_, prompt) in session.prompts {
                        let name = text::mask_swears(&text::fold(&text::normalize(&prompt)));
                        let id = phrase_id(&name);
                        if missing.remove(&id) {
                            names.insert(id, name);
                        }
                    }
                }
            }
        }
    }
    Ok(top_counts(
        counts
            .into_iter()
            .filter_map(|(id, n)| Some((names.remove(&id)?, n)))
            .collect(),
        3,
        10,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ScanControl;
    use std::sync::mpsc;

    #[test]
    fn estimate_ignores_reuse_and_time_spent_hidden() {
        let (tx, rx) = mpsc::channel();
        let control =
            ScanControl::new(|| {}).with_checkpoints(PathBuf::new(), move |p| tx.send(p).unwrap());
        let deadline = Deadline {
            calendar: None,
            until: None,
            background: Some(&control),
        };
        let mut resume = Resume {
            progress: ScanProgress {
                total_files: 100,
                reused_files: 80,
                done_files: 80,
                total_bytes: 100_000_000,
                done_bytes: 80_000_000,
                ..Default::default()
            },
            started: Some(Instant::now() - Duration::from_secs(12)),
            reused_bytes: 80_000_000,
            ..Default::default()
        };
        resume.emit(deadline, true);
        assert_eq!(rx.recv().unwrap().remaining_ms, None);
        control.visibility.paused.lock().unwrap().1 = 10_000;
        resume.progress.done_files = 90;
        resume.progress.done_bytes = 90_000_000;
        resume.emit(deadline, true);
        assert!((2000..4000).contains(&rx.recv().unwrap().remaining_ms.unwrap()));
        resume.progress.done_files = 100;
        resume.progress.done_bytes = 100_000_000;
        resume.emit(deadline, true);
        assert_eq!(rx.recv().unwrap().remaining_ms, None);
    }
}
