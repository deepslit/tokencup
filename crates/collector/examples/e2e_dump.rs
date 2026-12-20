//! Reads one harness's logs the way the app does and prints what it found as JSON.
//! Used by the harness end-to-end workflow (`tests/harness-e2e`), which runs real
//! harness CLIs against a fake model server in a throwaway HOME.
//!
//! `cargo run -p tokencup-collector --example e2e_dump -- <harness> [--state FILE]`
//!
//! Sources are detected from the process environment (HOME and each harness's own
//! override variables), exactly as in the desktop app. With `--state`, cursors,
//! events and sessions are loaded from FILE before the sync and written back after
//! it, so a second call reads incrementally from where the first one stopped. The
//! output always also holds a fresh full read with no stored state, so callers can
//! check that incremental and full reads agree.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use tokencup_collector::default_sources;
use tokencup_model::{
    FileCursor, Harness, MemorySink, SessionMeta, SyncStats, UsageEvent, UsageSource,
};

#[derive(Default, Serialize, Deserialize)]
struct State {
    cursors: Vec<FileCursor>,
    events: Vec<UsageEvent>,
    sessions: Vec<SessionMeta>,
}

impl State {
    fn into_sink(self) -> MemorySink {
        MemorySink {
            cursors: self
                .cursors
                .into_iter()
                .map(|cursor| (cursor.key.clone(), cursor))
                .collect(),
            events: self
                .events
                .into_iter()
                .map(|event| (event.id.clone(), event))
                .collect(),
            sessions: self
                .sessions
                .into_iter()
                .map(|session| ((session.harness, session.session_id.clone()), session))
                .collect::<HashMap<_, _>>(),
            ..Default::default()
        }
    }

    fn from_sink(sink: MemorySink) -> Self {
        let mut cursors: Vec<_> = sink.cursors.into_values().collect();
        cursors.sort_by(|a, b| a.key.cmp(&b.key));
        let mut events: Vec<_> = sink.events.into_values().collect();
        events.sort_by(|a, b| a.ts_ms.cmp(&b.ts_ms).then_with(|| a.id.cmp(&b.id)));
        let mut sessions: Vec<_> = sink.sessions.into_values().collect();
        sessions.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        Self {
            cursors,
            events,
            sessions,
        }
    }
}

#[derive(Serialize)]
struct Stats {
    files_scanned: usize,
    files_changed: usize,
    events_inserted: usize,
    sessions_upserted: usize,
    errors: Vec<String>,
}

impl From<SyncStats> for Stats {
    fn from(stats: SyncStats) -> Self {
        Self {
            files_scanned: stats.files_scanned,
            files_changed: stats.files_changed,
            events_inserted: stats.events_inserted,
            sessions_upserted: stats.sessions_upserted,
            errors: stats.errors,
        }
    }
}

#[derive(Serialize)]
struct Read {
    /// The sync that read new data, then a second one that must find nothing.
    syncs: [Stats; 2],
    events: Vec<UsageEvent>,
    sessions: Vec<SessionMeta>,
}

#[derive(Serialize)]
struct Output {
    harness: &'static str,
    watch_roots: Vec<String>,
    incremental: Read,
    fresh: Read,
}

fn read(source: &dyn UsageSource, sink: MemorySink) -> (Read, MemorySink) {
    let mut sink = sink;
    let first = source.sync(&mut sink).into();
    let second = source.sync(&mut sink).into();
    let state = State::from_sink(sink);
    let read = Read {
        syncs: [first, second],
        events: state.events.clone(),
        sessions: state.sessions.clone(),
    };
    (read, state.into_sink())
}

fn load(path: &Path) -> Result<State, String> {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("bad state file: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(e) => Err(format!("cannot read state file: {e}")),
    }
}

fn main() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let mut harness = None;
    let mut state_path = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--state" => state_path = Some(args.next().ok_or("--state requires a file")?),
            id if harness.is_none() => harness = Some(Harness::parse(id)),
            _ => return Err("usage: e2e_dump <harness> [--state FILE]".into()),
        }
    }
    let harness = harness
        .filter(|harness| *harness != Harness::Unknown)
        .ok_or("usage: e2e_dump <harness> [--state FILE]")?;
    let sources = default_sources();
    let source = sources
        .iter()
        .find(|source| source.harness() == harness)
        .ok_or_else(|| format!("{} was not detected", harness.as_str()))?;

    let stored = match &state_path {
        Some(path) => load(Path::new(path))?,
        None => State::default(),
    };
    let (incremental, sink) = read(source.as_ref(), stored.into_sink());
    if let Some(path) = &state_path {
        let bytes = serde_json::to_vec(&State::from_sink(sink))
            .map_err(|e| format!("cannot encode state: {e}"))?;
        std::fs::write(path, bytes).map_err(|e| format!("cannot write state file: {e}"))?;
    }
    let (fresh, _) = read(source.as_ref(), MemorySink::default());
    let output = Output {
        harness: harness.as_str(),
        watch_roots: source
            .watch_roots()
            .iter()
            .map(|root| root.display().to_string())
            .collect(),
        incremental,
        fresh,
    };
    let json =
        serde_json::to_string_pretty(&output).map_err(|e| format!("cannot encode output: {e}"))?;
    println!("{json}");
    Ok(())
}
