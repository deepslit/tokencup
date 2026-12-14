use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tokencup_collector::{
    common::normalize_project_path,
    live::{FileProbe, Probe},
};
use tokencup_insights::live_sessions::{
    derive, ActivityFacts, DerivedActivity, END_AFTER_IDLE_MS, IDLE_AFTER_MS, KEEP_ENDED_MS,
};
use tokencup_model::{Harness, LiveSession, SessionActivity};
use tokencup_store::LiveMetadata;

use super::claude::ClaudeState;

const EMIT_INTERVAL: Duration = Duration::from_millis(500);
const ASSISTANT_QUIET_MS: i64 = 2 * 60 * 1000;
const RUNNING_QUIET_MS: i64 = 10 * 60 * 1000;
type SessionKey = (Harness, String);

#[derive(Default)]
pub(super) struct Tracker {
    files: BTreeMap<(Harness, PathBuf), (Probe, Probe)>,
    readers: HashMap<(Harness, PathBuf), FileProbe>,
    metadata: Vec<LiveMetadata>,
    claude: BTreeMap<String, ClaudeState>,
    claude_settings_1m: bool,
    rows: Vec<LiveSession>,
    next_transition_ms: Option<i64>,
    needs_rebuild: bool,
    emit_pending: bool,
    next_emit: Option<Instant>,
}

impl Tracker {
    pub(super) fn read_file(&mut self, harness: Harness, path: PathBuf, now: i64) {
        let key = (harness, path.clone());
        let reader = self.readers.entry(key.clone()).or_default();
        if let Some(probe) = reader.read(harness, &path) {
            self.observe(path, probe, now);
        } else if !self.files.contains_key(&key) {
            self.readers.remove(&key);
        }
    }

    pub(super) fn observe(&mut self, path: PathBuf, mut probe: Probe, now: i64) {
        let key = (probe.harness, path);
        if let Some((raw, previous)) = self.files.get(&key) {
            if raw == &probe {
                return;
            }
            if previous.session_id == probe.session_id {
                let raw = probe.clone();
                probe.started_ms = probe.started_ms.min(previous.started_ms);
                probe.cwd = probe.cwd.or_else(|| previous.cwd.clone());
                probe.title = probe.title.or_else(|| previous.title.clone());
                probe.model = probe.model.or_else(|| previous.model.clone());
                probe.clamp_to(now);
                self.files.insert(key, (raw, probe));
                self.needs_rebuild = true;
                return;
            }
        }
        let raw = probe.clone();
        probe.clamp_to(now);
        self.files.insert(key, (raw, probe));
        self.needs_rebuild = true;
    }

    pub(super) fn set_metadata(&mut self, metadata: Vec<LiveMetadata>) {
        self.metadata = metadata;
        self.needs_rebuild = true;
    }

    pub(super) fn set_claude(&mut self, claude: BTreeMap<String, ClaudeState>) {
        if self.claude != claude {
            self.claude = claude;
            self.needs_rebuild = true;
        }
    }

    pub(super) fn set_claude_settings(&mut self, use_1m: bool) {
        if self.claude_settings_1m != use_1m {
            self.claude_settings_1m = use_1m;
            self.needs_rebuild = true;
        }
    }

    pub(super) fn rows(&self) -> &[LiveSession] {
        &self.rows
    }

    pub(super) fn next_transition_ms(&self) -> Option<i64> {
        self.next_transition_ms
    }

    pub(super) fn emit_at(&self, now: Instant) -> Option<Instant> {
        self.emit_pending.then(|| self.next_emit.unwrap_or(now))
    }

    pub(super) fn take_event(&mut self, now: Instant) -> Option<&[LiveSession]> {
        if self.emit_at(now)? > now {
            return None;
        }
        self.emit_pending = false;
        self.next_emit = Some(now + EMIT_INTERVAL);
        Some(&self.rows)
    }

    pub(super) fn update(&mut self, now: i64) -> bool {
        if !self.needs_rebuild && self.next_transition_ms.is_none_or(|next| next > now) {
            return false;
        }
        self.needs_rebuild = false;
        self.next_transition_ms = None;
        let lifetime = IDLE_AFTER_MS + END_AFTER_IDLE_MS + KEEP_ENDED_MS;
        self.files.retain(|_, (_, probe)| {
            now.saturating_sub(probe.last_event_ms) < lifetime
                || (!probe.child
                    && probe.harness == Harness::Claude
                    && self
                        .claude
                        .get(&probe.session_id)
                        .is_some_and(|state| state.exact))
                || probe
                    .ended_ms
                    .is_some_and(|end| now.saturating_sub(end) < KEEP_ENDED_MS)
        });
        self.readers.retain(|key, _| self.files.contains_key(key));

        let mut paths = HashMap::new();
        let mut metadata = HashMap::new();
        for row in &self.metadata {
            let key = (row.session.harness, row.session.session_id.clone());
            if let Some(path) = row
                .session
                .source_path
                .as_deref()
                .and_then(normalize_project_path)
            {
                paths.insert((key.0, path), key.1.clone());
            }
            metadata.insert(key, row);
        }
        let mut parents = BTreeMap::<SessionKey, &Probe>::new();
        let mut children = HashMap::<SessionKey, &Probe>::new();
        for ((harness, path), (_, probe)) in &self.files {
            let id = if *harness == Harness::Gemini || *harness == Harness::Qoder {
                path.to_str()
                    .and_then(normalize_project_path)
                    .and_then(|path| paths.get(&(*harness, path)))
                    .unwrap_or(&probe.session_id)
            } else {
                &probe.session_id
            };
            let key = (*harness, id.clone());
            let entry = if probe.child {
                children.entry(key).or_insert(probe)
            } else {
                parents.entry(key).or_insert(probe)
            };
            if probe.last_event_ms > entry.last_event_ms {
                *entry = probe;
            }
        }

        let mut snapshot = Snapshot {
            claude_settings_1m: self.claude_settings_1m,
            ..Snapshot::default()
        };
        for (id, exact) in &self.claude {
            let key = (Harness::Claude, id.clone());
            let row = metadata.remove(&key);
            let child = children.remove(&key);
            let parent = parents.remove(&key);
            if exact.activity.is_none() && row.is_none() && parent.is_none() && child.is_none() {
                continue;
            }
            let mut fallback = Probe::new(
                Harness::Claude,
                id.clone(),
                exact.since_ms,
                exact.updated_ms,
            );
            if let Some(row) = row {
                fallback.started_ms = row.session.started_ms;
                fallback.last_event_ms = row.session.last_active_ms;
                fallback.assistant_ms = row.response_ms;
            }
            snapshot.push(
                key,
                parent.unwrap_or(&fallback),
                child,
                row,
                Some(exact),
                now,
            );
        }
        for (key, probe) in parents {
            let row = metadata.remove(&key);
            let child = children.remove(&key);
            snapshot.push(key, probe, child, row, None, now);
        }
        for (key, row) in metadata {
            let mut probe = Probe::new(
                key.0,
                key.1.clone(),
                row.session.started_ms,
                row.session.last_active_ms,
            );
            probe.assistant_ms = row.response_ms;
            let child = children.remove(&key);
            snapshot.push(key, &probe, child, Some(row), None, now);
        }
        for (key, child) in children {
            snapshot.push(key, child, None, None, None, now);
        }
        self.next_transition_ms = snapshot.next_transition_ms;
        let mut rows = snapshot.rows;
        rows.sort_unstable_by(|left, right| {
            rank(left.activity)
                .cmp(&rank(right.activity))
                .then_with(|| left.activity_since_ms.cmp(&right.activity_since_ms))
                .then_with(|| left.harness.cmp(&right.harness))
                .then_with(|| left.session_id.cmp(&right.session_id))
        });
        if self.rows == rows {
            return false;
        }
        self.rows = rows;
        self.emit_pending = true;
        true
    }
}

#[derive(Default)]
struct Snapshot {
    rows: Vec<LiveSession>,
    next_transition_ms: Option<i64>,
    claude_settings_1m: bool,
}

impl Snapshot {
    fn push(
        &mut self,
        (harness, id): SessionKey,
        probe: &Probe,
        child: Option<&Probe>,
        metadata: Option<&LiveMetadata>,
        claude: Option<&ClaudeState>,
        now: i64,
    ) {
        if metadata.is_some_and(|row| row.hidden) {
            return;
        }
        let started = metadata
            .map_or(probe.started_ms, |row| {
                if row.session.started_ms > 0 {
                    probe.started_ms.min(row.session.started_ms)
                } else {
                    probe.started_ms
                }
            })
            .min(now);
        let last = Some(probe.last_event_ms)
            .max(child.map(|child| child.last_event_ms))
            .max(
                claude
                    .filter(|state| state.activity.is_some())
                    .map(|state| state.updated_ms),
            )
            .unwrap_or(started)
            .min(now);
        let state = claude
            .and_then(|file| {
                let activity = file.activity?;
                let since_ms = file.since_ms.min(now);
                Some(DerivedActivity {
                    activity,
                    since_ms,
                    next_ms: (activity == SessionActivity::Ended)
                        .then(|| since_ms.saturating_add(KEEP_ENDED_MS)),
                })
            })
            .unwrap_or_else(|| {
                let last_write = probe
                    .last_write_ms
                    .max(child.and_then(|child| child.last_write_ms))
                    .unwrap_or(last)
                    .min(now)
                    .max(last);
                derive_log_activity(
                    ActivityFacts {
                        started_ms: started,
                        last_event_ms: last,
                        last_turn_end_ms: probe.last_turn_end_ms,
                        pending_tool_since_ms: probe.pending_tool_since_ms,
                        approval_since_ms: probe.approval_since_ms,
                        assistant_ms: probe.assistant_ms,
                        turn_started_ms: probe.turn_started_ms,
                        running_since_ms: probe.running_since_ms,
                        ended_ms: probe.ended_ms,
                    },
                    last_write,
                    now,
                )
            });
        let exact = claude.is_some_and(|file| file.exact);
        let turn_started = match (exact, state.activity) {
            (true, SessionActivity::WaitingInput) => None,
            (true, SessionActivity::Running) => probe.turn_started_ms.or(Some(state.since_ms)),
            _ => probe.turn_started_ms,
        };
        let ended = (state.activity == SessionActivity::Ended).then_some(state.since_ms);
        if ended.is_some_and(|end| now.saturating_sub(end) >= KEEP_ENDED_MS) {
            // An explicit end must suppress fallback metadata until the
            // corresponding session has also aged out of the fallback query.
            let cleanup = last.saturating_add(IDLE_AFTER_MS + END_AFTER_IDLE_MS + KEEP_ENDED_MS);
            self.schedule(cleanup, now);
            return;
        }
        if let Some(next) = state.next_ms {
            self.schedule(next, now);
        }
        let title = claude
            .and_then(|file| file.name.clone())
            .or_else(|| probe.title.clone())
            .or_else(|| metadata.and_then(|row| row.session.title.clone()));
        self.rows.push(LiveSession {
            harness,
            session_id: id,
            cwd: probe
                .cwd
                .clone()
                .or_else(|| metadata.and_then(|row| row.session.cwd.clone())),
            project_id: metadata.and_then(|row| row.session.project_id.clone()),
            project_name: metadata.and_then(|row| row.project_name.clone()),
            title,
            model: probe
                .model
                .clone()
                .or_else(|| metadata.and_then(|row| row.model.clone())),
            activity: state.activity,
            activity_since_ms: state.since_ms,
            started_ms: started,
            last_event_ms: last,
            turn_started_ms: turn_started.map(|time| time.min(now)),
            turn_output_tokens: probe.turn_output_tokens,
            ended_ms: ended,
            activity_exact: exact.then_some(true),
            context_tokens: probe.context_tokens,
            context_window: if harness == Harness::Claude && self.claude_settings_1m {
                probe.context_window.map(|_| 1_000_000)
            } else {
                probe.context_window
            },
            cache_expires_ms: probe.cache_expires_ms,
            reasoning_effort: probe.reasoning_effort.clone(),
        });
    }

    fn schedule(&mut self, next: i64, now: i64) {
        if next > now {
            self.next_transition_ms = Some(
                self.next_transition_ms
                    .map_or(next, |prior| prior.min(next)),
            );
        }
    }
}

fn derive_log_activity(facts: ActivityFacts, last_write: i64, now: i64) -> DerivedActivity {
    // Keep explicit turn ends and approval states. Quiet-time inference starts
    // at the latest write, which can contain records without activity markers.
    let mut state = derive(
        ActivityFacts {
            assistant_ms: None,
            ..facts
        },
        now,
    );
    if state.activity == SessionActivity::Running {
        let quiet = if facts.assistant_ms.is_some() && facts.pending_tool_since_ms.is_none() {
            ASSISTANT_QUIET_MS
        } else {
            RUNNING_QUIET_MS
        };
        let deadline = last_write.saturating_add(quiet);
        if now >= deadline {
            state.activity = SessionActivity::WaitingInput;
            state.since_ms = deadline;
        } else {
            state.next_ms = Some(state.next_ms.map_or(deadline, |next| next.min(deadline)));
        }
    }
    state
}

fn rank(activity: SessionActivity) -> u8 {
    match activity {
        SessionActivity::WaitingInput | SessionActivity::WaitingApproval => 0,
        SessionActivity::Running => 1,
        SessionActivity::Idle => 2,
        SessionActivity::Ended => 3,
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(id: &str, ended_turn: i64) -> Probe {
        let mut probe = Probe::new(Harness::Claude, id.into(), 0, ended_turn);
        probe.last_turn_end_ms = Some(ended_turn);
        probe
    }

    #[test]
    fn waits_sort_first_and_emissions_coalesce_on_a_fake_clock() {
        let mut tracker = Tracker::default();
        let clock = Instant::now();
        let mut running = Probe::new(Harness::Codex, "runner".into(), 1, 4_000);
        running.turn_started_ms = Some(3_000);
        tracker.observe("run".into(), running, 5_000);
        tracker.observe("wait1".into(), waiting("later", 2_000), 5_000);
        tracker.observe("wait2".into(), waiting("earlier", 1_000), 5_000);
        assert!(tracker.update(5_000));
        assert_eq!(
            tracker
                .take_event(clock)
                .unwrap()
                .iter()
                .map(|row| row.session_id.as_str())
                .collect::<Vec<_>>(),
            ["earlier", "later", "runner"]
        );
        tracker.observe("wait1".into(), waiting("later", 5_100), 5_100);
        assert!(tracker.update(5_100));
        assert!(tracker
            .take_event(clock + Duration::from_millis(100))
            .is_none());
        tracker.observe("wait2".into(), waiting("earlier", 5_200), 5_200);
        assert!(tracker.update(5_200));
        assert!(tracker
            .take_event(clock + Duration::from_millis(499))
            .is_none());
        let latest = tracker.take_event(clock + EMIT_INTERVAL).unwrap();
        assert_eq!(latest[0].activity_since_ms, 5_100);
        assert_eq!(latest[1].activity_since_ms, 5_200);
        assert!(tracker.take_event(clock + EMIT_INTERVAL * 2).is_none());
    }

    #[test]
    fn tick_derives_approval_idle_ended_and_expiry_with_no_io() {
        let mut tracker = Tracker::default();
        let mut probe = Probe::new(Harness::Claude, "pending".into(), 500, 1_000);
        probe.pending_tool_since_ms = Some(1_000);
        tracker.observe("fixture".into(), probe, 1_000);
        assert!(tracker.update(1_000));
        assert!(!tracker.update(15_999));
        assert!(tracker.update(16_000));
        assert_eq!(tracker.rows()[0].activity, SessionActivity::WaitingApproval);
        assert!(tracker.update(1_000 + IDLE_AFTER_MS));
        assert_eq!(tracker.rows()[0].activity, SessionActivity::Idle);
        let ended = 1_000 + IDLE_AFTER_MS + END_AFTER_IDLE_MS;
        assert!(tracker.update(ended));
        assert_eq!(tracker.rows()[0].ended_ms, Some(ended));
        assert!(!tracker.update(ended + KEEP_ENDED_MS - 1));
        assert!(tracker.update(ended + KEEP_ENDED_MS));
        assert!(tracker.rows().is_empty());
        assert!(!tracker.update(ended + KEEP_ENDED_MS + 5_000));
    }

    #[test]
    fn inferred_running_decays_from_the_last_log_write_on_the_fake_clock() {
        use std::fs::File;
        use std::io::Write;
        use std::time::UNIX_EPOCH;

        const LOG: &str =
            include_str!("../../../../../fixtures/live/claude-inferred-running.jsonl");
        const BASE: i64 = 1_778_407_200_000;
        let dir = tempfile::tempdir().unwrap();
        for (contents, quiet) in [
            (LOG.lines().next().unwrap(), RUNNING_QUIET_MS),
            (LOG, ASSISTANT_QUIET_MS),
        ] {
            let path = dir.path().join("fixture-quiet.jsonl");
            let mut file = File::create(&path).unwrap();
            writeln!(file, "{contents}").unwrap();
            let mut tracker = Tracker::default();
            let now = BASE + 2_000;
            file.set_modified(UNIX_EPOCH + Duration::from_millis(now as u64))
                .unwrap();
            drop(file);
            tracker.read_file(Harness::Claude, path.clone(), now);
            assert!(tracker.update(now));
            assert_eq!(tracker.rows()[0].activity, SessionActivity::Running);
            assert_eq!(tracker.rows()[0].activity_exact, None);
            assert_eq!(tracker.next_transition_ms(), Some(now + quiet));

            let last_write = now + 5_000;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap();
            writeln!(file, r#"{{"type":"summary"}}"#).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_millis(last_write as u64))
                .unwrap();
            drop(file);
            tracker.read_file(Harness::Claude, path, last_write);
            assert!(!tracker.update(last_write));
            let deadline = last_write + quiet;
            assert_eq!(tracker.next_transition_ms(), Some(deadline));
            assert!(!tracker.update(deadline - 1));
            assert!(tracker.update(deadline));
            assert_eq!(tracker.rows()[0].activity, SessionActivity::WaitingInput);
            assert_eq!(tracker.rows()[0].activity_since_ms, deadline);
            assert_eq!(tracker.rows()[0].activity_exact, None);
        }
    }

    #[test]
    fn exact_claude_activity_stays_running_and_settings_extend_its_context() {
        let mut tracker = Tracker::default();
        let mut probe = Probe::new(Harness::Claude, "fixture".into(), 500, 1_000);
        probe.context_tokens = Some(12);
        probe.context_window = Some(200_000);
        tracker.observe("fixture".into(), probe, 1_000);
        tracker.set_claude(BTreeMap::from([(
            "fixture".into(),
            ClaudeState {
                activity: Some(SessionActivity::Running),
                exact: true,
                since_ms: 1_000,
                updated_ms: 1_000,
                name: None,
            },
        )]));
        assert!(tracker.update(1_000));
        assert_eq!(tracker.rows()[0].context_window, Some(200_000));
        tracker.set_claude_settings(true);
        assert!(tracker.update(1_000));
        assert_eq!(tracker.rows()[0].context_window, Some(1_000_000));
        assert_eq!(tracker.next_transition_ms(), None);
        assert!(!tracker.update(1_000 + RUNNING_QUIET_MS));
        assert_eq!(tracker.rows()[0].activity, SessionActivity::Running);
        assert_eq!(tracker.rows()[0].activity_exact, Some(true));
    }

    #[test]
    fn keeps_parent_state_and_clamps_future_events_once() {
        let mut tracker = Tracker::default();
        let parent = waiting("parent", 60_000);
        tracker.observe("main".into(), parent.clone(), 1_000);
        let mut child = Probe::new(Harness::Claude, "parent".into(), 500, 1_050);
        child.child = true;
        tracker.observe("child".into(), child, 1_050);
        tracker.observe("main".into(), parent, 2_000);
        assert!(tracker.update(2_000));
        assert_eq!(tracker.rows().len(), 1);
        assert_eq!(tracker.rows()[0].activity, SessionActivity::WaitingInput);
        assert_eq!(tracker.rows()[0].activity_since_ms, 1_000);
        assert_eq!(tracker.rows()[0].last_event_ms, 1_050);
    }

    #[test]
    fn joins_store_project_identity_and_hides_hidden_projects() {
        use tokencup_model::{SessionMeta, UsageSink};
        use tokencup_store::Store;

        let mut store = Store::open_in_memory().unwrap();
        let cwd = "c:/synthetic/live-project";
        store.split_project(cwd).unwrap();
        store
            .upsert_session(SessionMeta {
                harness: Harness::Codex,
                session_id: "fixture".into(),
                cwd: Some(cwd.into()),
                project_id: None,
                git_branch: None,
                title: None,
                started_ms: 500,
                last_active_ms: 1_000,
                source_path: None,
            })
            .unwrap();
        let metadata = store.recent_live_metadata(0).unwrap();
        let project_id = metadata[0].session.project_id.clone().unwrap();
        store.rename_project(&project_id, "Live project").unwrap();
        let mut tracker = Tracker::default();
        tracker.observe(
            "fixture".into(),
            Probe::new(Harness::Codex, "fixture".into(), 500, 1_000),
            1_000,
        );
        tracker.set_metadata(store.recent_live_metadata(0).unwrap());
        assert!(tracker.update(1_000));
        assert_eq!(
            tracker.rows()[0].project_id.as_deref(),
            Some(project_id.as_str())
        );
        assert_eq!(
            tracker.rows()[0].project_name.as_deref(),
            Some("Live project")
        );
        store.set_project_hidden(&project_id, true).unwrap();
        tracker.set_metadata(store.recent_live_metadata(0).unwrap());
        assert!(tracker.update(1_000));
        assert!(tracker.rows().is_empty());
    }
}
