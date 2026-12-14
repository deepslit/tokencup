use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{mpsc, RwLock};
use std::time::Instant;

use tokencup_collector::live::{claude_sessions_dir, probe_file, recent_files, Probe};
use tokencup_insights::live_sessions::{
    derive, ActivityFacts, END_AFTER_IDLE_MS, IDLE_AFTER_MS, KEEP_ENDED_MS, SEED_AGE_MS,
};
use tokencup_model::{
    FileCursor, Harness, ModelResult, SessionActivity, SessionMeta, TimeRange, UsageEvent,
    UsageSink,
};
use tokencup_store::Store;

use crate::state::now_ms;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
type Key = (Harness, String);

/// Opt-in, numeric-only audit. Supply an isolated copy of the development
/// database via B26_DB_COPY. The test opens the copy read-only.
#[test]
#[ignore = "reads real harness tails and a private database copy"]
fn real_live_detail_counts_and_p95() {
    let copy = std::env::var_os("B26_DB_COPY").expect("database copy required");
    let copy = Path::new(&copy);
    let now = now_ms();
    let sources = tokencup_collector::default_sources();
    let mut tracker = super::tracker::Tracker::default();
    for (harness, path) in recent_files(&sources, now - SEED_AGE_MS) {
        tracker.read_file(harness, path, now);
    }
    if let Some(root) = claude_sessions_dir() {
        let mut files = super::claude::SessionFiles::default();
        let mut paths = std::collections::BTreeSet::new();
        let (updates, _receive) = mpsc::channel();
        files.seed(&root, &mut paths);
        for path in paths {
            files.read(&path, now, &updates);
        }
        tracker.set_claude(files.snapshot(now));
    }
    let store = Store::open_read_only(copy).expect("database copy must open");
    let since = now - IDLE_AFTER_MS - END_AFTER_IDLE_MS - KEEP_ENDED_MS;
    tracker.set_metadata(
        store
            .recent_live_metadata(since)
            .expect("metadata query failed"),
    );
    tracker.update(now);
    let cached = RwLock::new(tracker.rows().to_vec());
    let mut counts = BTreeMap::<Harness, [usize; 4]>::new();
    for row in tracker.rows().iter().filter(|row| row.ended_ms.is_none()) {
        let count = counts.entry(row.harness).or_default();
        count[0] += 1;
        count[1] += usize::from(row.activity_exact == Some(true));
        count[2] += usize::from(row.context_tokens.is_some() && row.context_window.is_some());
        count[3] += usize::from(row.reasoning_effort.is_some());
    }
    // Harness enum position, live count, exact state, context %, effort.
    for harness in Harness::ALL {
        let [live, exact, context, effort] = counts.get(&harness).copied().unwrap_or_default();
        println!("{} {live} {exact} {context} {effort}", harness as u8);
    }

    let offset = i64::from(chrono::Local::now().offset().local_minus_utc()) * 1_000;
    let midnight = (now + offset).div_euclid(DAY_MS) * DAY_MS - offset;
    let week = TimeRange {
        from_ms: midnight - 6 * DAY_MS,
        to_ms: midnight + DAY_MS,
    };
    let command = |range| {
        crate::state::read_ctx(copy, |ctx| tokencup_insights::overview(ctx, range))
            .expect("overview query failed")
    };
    std::hint::black_box(command(week));
    let live_read = p95_ns(500, || {
        let rows = cached.read().unwrap();
        std::hint::black_box(super::current_rows(&rows, now_ms()));
    });
    let overview_read = p95_ns(60, || {
        std::hint::black_box(command(week));
    });
    let rolling = TimeRange {
        from_ms: now - 7 * DAY_MS,
        to_ms: now,
    };
    let rolling_read = p95_ns(60, || {
        std::hint::black_box(command(rolling));
    });
    println!("{live_read} {overview_read} {rolling_read}");
}

fn p95_ns(samples: usize, mut read: impl FnMut()) -> u128 {
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let started = Instant::now();
        read();
        times.push(started.elapsed().as_nanos());
    }
    times.sort_unstable();
    times[(95 * samples).div_ceil(100) - 1]
}

#[derive(Default)]
struct AuditSink {
    cursors: HashMap<String, FileCursor>,
    sessions: BTreeMap<Key, (i64, i64)>,
    outputs: BTreeMap<Key, i64>,
    totals: BTreeMap<Key, (u64, u64)>,
    submitted_events: usize,
}

impl UsageSink for AuditSink {
    fn get_cursor(&self, key: &str) -> ModelResult<Option<FileCursor>> {
        Ok(self.cursors.get(key).cloned())
    }

    fn set_cursor(&mut self, cursor: FileCursor) -> ModelResult<()> {
        self.cursors.insert(cursor.key.clone(), cursor);
        Ok(())
    }

    fn upsert_session(&mut self, meta: SessionMeta) -> ModelResult<()> {
        let (start, last) = self
            .sessions
            .entry((meta.harness, meta.session_id))
            .or_insert((meta.started_ms, meta.last_active_ms));
        *start = (*start).min(meta.started_ms);
        *last = (*last).max(meta.last_active_ms);
        Ok(())
    }

    fn insert_events(&mut self, events: Vec<UsageEvent>) -> ModelResult<usize> {
        self.submitted_events += events.len();
        for event in events {
            if !event.is_subagent {
                let last = self
                    .outputs
                    .entry((event.harness, event.session_id))
                    .or_insert(event.ts_ms);
                *last = (*last).max(event.ts_ms);
            }
        }
        Ok(0)
    }

    fn record_turns(
        &mut self,
        harness: Harness,
        session_id: &str,
        totals: Option<(u64, u64)>,
    ) -> ModelResult<()> {
        let key = (harness, session_id.to_owned());
        if let Some(totals) = totals {
            self.totals.insert(key, totals);
        } else {
            self.totals.remove(&key);
        }
        Ok(())
    }
}

/// Headless CLI example. Opt in with:
/// cargo test -p tokencup-desktop --lib real_live_session_counts -- --ignored --nocapture
/// No real paths, log text, models, IDs or raw error messages are printed or written.
#[test]
#[ignore = "reads real harness logs and prints aggregate numbers only"]
fn real_live_session_counts() {
    let sources = tokencup_collector::default_sources();
    let now = now_ms();
    let since = now - DAY_MS;
    let mut sink = AuditSink::default();
    let mut probes = BTreeMap::<Key, Probe>::new();
    let started = Instant::now();
    for (harness, path) in recent_files(&sources, since) {
        if let Some(probe) = probe_file(harness, &path).filter(|probe| !probe.child) {
            let key = (harness, probe.session_id.clone());
            let entry = probes.entry(key);
            match entry {
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    if probe.last_event_ms > entry.get().last_event_ms {
                        entry.insert(probe);
                    }
                }
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(probe);
                }
            }
        }
    }
    println!("tail_probe_ms={}", started.elapsed().as_millis());
    let mut tracker = super::tracker::Tracker::default();
    for (index, probe) in probes.values().enumerate() {
        tracker.observe(index.to_string().into(), probe.clone(), now);
    }
    tracker.update(now);
    let ticks = 100_000;
    let started = Instant::now();
    for _ in 0..ticks {
        std::hint::black_box(tracker.update(std::hint::black_box(now)));
    }
    println!("unchanged_tick_ns={}", started.elapsed().as_nanos() / ticks);

    for source in &sources {
        let now = Instant::now();
        let stats = source.sync(&mut sink);
        println!(
            "initial {} files={} errors={} ms={}",
            source.harness().as_str(),
            stats.files_scanned,
            stats.errors.len(),
            now.elapsed().as_millis()
        );
    }
    for ((harness, id), &(start, last)) in &sink.sessions {
        if last >= since {
            let key = (*harness, id.clone());
            probes.entry(key.clone()).or_insert_with(|| {
                let mut probe = Probe::new(*harness, id.clone(), start, last);
                probe.assistant_ms = sink.outputs.get(&key).copied();
                probe
            });
        }
    }

    let initial_totals = sink.totals.clone();
    // Model a pre-B16 cursor, preserving the original offset and usage state.
    for cursor in sink.cursors.values_mut() {
        if let Some(json) = cursor.parser_state.as_mut() {
            if let Ok(serde_json::Value::Object(mut fields)) = serde_json::from_str(json) {
                if fields.remove("turns").is_some() {
                    *json = serde_json::Value::Object(fields).to_string();
                }
            }
        }
    }
    sink.totals.clear();
    let started = Instant::now();
    for source in &sources {
        let before = sink.submitted_events;
        let start = Instant::now();
        let stats = source.sync(&mut sink);
        println!(
            "backfill {} files={} changed={} errors={} usage_rows={} ms={}",
            source.harness().as_str(),
            stats.files_scanned,
            stats.files_changed,
            stats.errors.len(),
            sink.submitted_events - before,
            start.elapsed().as_millis()
        );
    }
    let matched = initial_totals
        .iter()
        .filter(|(key, totals)| sink.totals.get(*key) == Some(totals))
        .count();
    println!(
        "backfill_ms={} totals_before={} totals_after={} matching={}",
        started.elapsed().as_millis(),
        initial_totals.len(),
        sink.totals.len(),
        matched
    );

    let mut counts = BTreeMap::<Harness, [usize; 5]>::new();
    for probe in probes.values().filter(|probe| probe.last_event_ms >= since) {
        let activity = derive(
            ActivityFacts {
                started_ms: probe.started_ms,
                last_event_ms: probe.last_event_ms,
                last_turn_end_ms: probe.last_turn_end_ms,
                pending_tool_since_ms: probe.pending_tool_since_ms,
                approval_since_ms: probe.approval_since_ms,
                assistant_ms: probe.assistant_ms,
                turn_started_ms: probe.turn_started_ms,
                running_since_ms: probe.running_since_ms,
                ended_ms: probe.ended_ms,
            },
            now,
        )
        .activity;
        let column = match activity {
            SessionActivity::Running => 0,
            SessionActivity::WaitingInput => 1,
            SessionActivity::WaitingApproval => 2,
            SessionActivity::Idle => 3,
            SessionActivity::Ended => 4,
        };
        counts.entry(probe.harness).or_default()[column] += 1;
    }
    println!("state columns running waiting_input waiting_approval idle ended");
    println!("duration columns count minimum p50 p90 maximum in ms");
    for source in &sources {
        let harness = source.harness();
        let states = counts.get(&harness).copied().unwrap_or_default();
        println!(
            "states {} {} {} {} {} {}",
            harness.as_str(),
            states[0],
            states[1],
            states[2],
            states[3],
            states[4]
        );
        let totals = sink.totals.iter().filter(|(key, _)| {
            key.0 == harness
                && sink
                    .sessions
                    .get(*key)
                    .is_some_and(|(_, last)| *last >= since)
        });
        let (busy, waiting): (Vec<_>, Vec<_>) = totals.map(|(_, &totals)| totals).unzip();
        for (metric, mut values) in [("busy", busy), ("awaiting", waiting)] {
            values.sort_unstable();
            if let Some(&maximum) = values.last() {
                let last = values.len() - 1;
                println!(
                    "{} {} {} {} {} {} {}",
                    metric,
                    harness.as_str(),
                    values.len(),
                    values[0],
                    values[last / 2],
                    values[last * 9 / 10],
                    maximum
                );
            }
        }
    }
}
