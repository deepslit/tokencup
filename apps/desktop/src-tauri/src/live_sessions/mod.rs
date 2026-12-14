use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokencup_collector::live::{claude_sessions_dir, claude_settings_use_1m, recent_files};
use tokencup_insights::live_sessions::{
    END_AFTER_IDLE_MS, IDLE_AFTER_MS, KEEP_ENDED_MS, SEED_AGE_MS,
};
use tokencup_model::{Harness, LiveSession};
use tokencup_store::Store;

use crate::state::{now_ms, AppState, CommandResult};

mod claude;
mod process;
mod tracker;

#[cfg(test)]
mod validate;

pub const SESSIONS_LIVE: &str = "sessions://live";
pub enum Request {
    Shutdown,
    Changed(Vec<(Harness, PathBuf)>),
    ClaudeChanged(Vec<PathBuf>),
    ClaudeSettingsChanged,
    ClaudeExit(u32, String),
    ClaudeSeed,
    Refresh,
    Seed,
    VisibilityChanged,
}

#[tauri::command]
pub fn get_live_sessions<R: Runtime>(app: AppHandle<R>) -> CommandResult<Vec<LiveSession>> {
    let _cpu = crate::cpu::measure("get_live_sessions");
    let state = app.state::<AppState>();
    let rows = state
        .live_sessions
        .read()
        .map_err(|_| "Live sessions unavailable")?;
    Ok(current_rows(&rows, now_ms()))
}

fn current_rows(rows: &[LiveSession], now: i64) -> Vec<LiveSession> {
    rows.iter()
        .filter(|row| {
            row.ended_ms
                .is_none_or(|end| now.saturating_sub(end) < KEEP_ENDED_MS)
        })
        .cloned()
        .collect()
}

pub fn run(app: AppHandle, requests: Receiver<Request>) {
    let state = app.state::<AppState>();
    let mut tracker = tracker::Tracker::default();
    let mut seed = true;
    let mut refresh = true;
    let mut reader = None;
    let mut paths = BTreeSet::new();
    let claude_dir = claude_sessions_dir();
    let mut claude_watch = None;
    let mut visible_before = false;
    let mut claude_files = claude::SessionFiles::default();
    let mut claude_paths = BTreeSet::new();
    let mut claude_seed = true;
    let mut claude_changed = false;
    let mut claude_settings_changed = false;
    loop {
        if !state.is_usage_visible() {
            if visible_before {
                visible_before = false;
                claude_watch = None;
                claude_files = claude::SessionFiles::default();
                tracker = tracker::Tracker::default();
                reader = None;
                paths.clear();
                claude_paths.clear();
            }
            if matches!(requests.recv(), Err(_) | Ok(Request::Shutdown)) {
                break;
            }
            continue;
        }
        if !visible_before {
            visible_before = true;
            seed = true;
            refresh = true;
            claude_seed = true;
            claude_changed = true;
            claude_watch = claude_dir.as_ref().and_then(|root| {
                claude::DirectoryWatch::new(root.clone(), state.live_session_updates.clone())
            });
        }
        let cpu = crate::cpu::measure("live_tracker");
        let now = now_ms();
        if seed {
            paths.extend(recent_files(
                &tokencup_collector::default_sources(),
                now - SEED_AGE_MS,
            ));
            seed = false;
        }
        for (harness, path) in std::mem::take(&mut paths) {
            tracker.read_file(harness, path, now);
        }
        if claude_seed {
            if let Some(watcher) = &mut claude_watch {
                watcher.register();
            }
            if let Some(root) = &claude_dir {
                claude_files.seed(root, &mut claude_paths);
            }
            claude_seed = false;
            claude_settings_changed = true;
        }
        if std::mem::take(&mut claude_settings_changed) {
            tracker.set_claude_settings(claude_settings_use_1m());
        }
        for path in std::mem::take(&mut claude_paths) {
            claude_changed |= claude_files.read(&path, now, &state.live_session_updates);
        }
        if claude_changed {
            tracker.set_claude(claude_files.snapshot(now));
            claude_changed = false;
        }
        if refresh {
            let since = now - IDLE_AFTER_MS - END_AFTER_IDLE_MS - KEEP_ENDED_MS;
            if reader.is_none() {
                reader = Store::open_read_only(&state.db).ok();
            }
            if let Some(store) = &reader {
                if let Ok(metadata) = store.recent_live_metadata(since) {
                    tracker.set_metadata(metadata);
                }
            }
            refresh = false;
        }
        if tracker.update(now)
            || state
                .live_sessions
                .read()
                .is_ok_and(|rows| rows.as_slice() != tracker.rows())
        {
            if let Ok(mut rows) = state.live_sessions.write() {
                *rows = tracker.rows().to_vec();
            }
        }

        let instant = Instant::now();
        if let Some(rows) = tracker.take_event(instant) {
            let _cpu = crate::cpu::measure("event_emit");
            let _ = app.emit(SESSIONS_LIVE, rows);
        }
        let transition = tracker
            .next_transition_ms()
            .map(|ts| instant + Duration::from_millis(ts.saturating_sub(now_ms()).max(0) as u64));
        let deadline = tracker.emit_at(instant).into_iter().chain(transition).min();
        drop(cpu);
        let request = if let Some(deadline) = deadline {
            match requests.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(request) => Some(request),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match requests.recv() {
                Ok(request) => Some(request),
                Err(_) => break,
            }
        };
        for request in request.into_iter().chain(requests.try_iter()).take(256) {
            match request {
                Request::Changed(changed) => paths.extend(changed),
                Request::ClaudeChanged(changed) => claude_paths.extend(changed),
                Request::ClaudeSettingsChanged => claude_settings_changed = true,
                Request::ClaudeExit(pid, start) => {
                    claude_changed |= claude_files.exit(pid, &start, now_ms());
                }
                Request::ClaudeSeed => claude_seed = true,
                Request::Refresh => refresh = true,
                Request::Seed => {
                    seed = true;
                    refresh = true;
                    claude_seed = true;
                }
                Request::Shutdown => return,
                Request::VisibilityChanged => {}
            }
        }
    }
}
