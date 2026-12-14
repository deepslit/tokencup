use tauri::{AppHandle, Runtime, State};
use tokencup_collector::history::SOURCES;
use tokencup_insights::{history, settings};
use tokencup_model::{HistorySource, HistorySourceStatus};
use tokencup_store::{Store, StoreResult};

use crate::state::{self, AppState, CommandResult};
use crate::sync::Request;

pub(crate) fn initial(store: &Store) -> StoreResult<Vec<HistorySource>> {
    let enabled = history::preferences(store)?;
    Ok(SOURCES
        .iter()
        .map(|source| {
            history::initial(
                source.id,
                source.name,
                source.rank,
                enabled.get(source.id).copied().unwrap_or(true),
            )
        })
        .collect())
}

pub(crate) fn cached(state: &AppState) -> CommandResult<Vec<HistorySource>> {
    state
        .history
        .read()
        .map(|sources| sources.clone())
        .map_err(|_| "History status unavailable".into())
}

#[tauri::command]
pub fn get_history_sources(state: State<'_, AppState>) -> CommandResult<Vec<HistorySource>> {
    let _cpu = crate::cpu::measure("get_history_sources");
    cached(&state)
}

#[tauri::command]
pub async fn set_history_source_enabled<R: Runtime>(
    app: AppHandle<R>,
    id: String,
    enabled: bool,
) -> CommandResult<Vec<HistorySource>> {
    if !SOURCES.iter().any(|source| source.id == id) {
        return Err("Unknown history source".into());
    }
    state::on_worker(app, move |app, state| {
        let mut store = state.lock_writer()?;
        let changes = history::set_enabled(&mut store, &id, enabled).map_err(state::store_error)?;
        let settings = settings::load(&store).map_err(state::store_error)?;
        let revision = state.next_settings_revision();
        let mut sources = cached(state)?;
        if let Some(source) = sources.iter_mut().find(|source| source.id == id) {
            source.enabled = enabled;
            source.status = if !enabled {
                HistorySourceStatus::Off
            } else if !source.detected {
                HistorySourceStatus::NothingToImport
            } else if source.imported_events > 0 {
                HistorySourceStatus::Imported
            } else {
                HistorySourceStatus::Importing
            };
            source.note = None;
            if !enabled {
                source.last_read_ms = None;
            }
        }
        for source in &mut sources {
            history::update_usage(&store, source).map_err(state::store_error)?;
        }
        if let Ok(mut cache) = state.history.write() {
            *cache = sources.clone();
        }
        drop(store);
        state::publish_settings(app, state, settings, revision);
        if changes.changed() {
            state.invalidate_usage();
            let _ = state
                .sync
                .send(Request::HistoryUsageChanged(changes.inserted));
        }
        let _ = state.sync.send(Request::CheckHistory);
        Ok(sources)
    })
    .await
}
#[test]
fn cached_history_read_budget() -> Result<(), Box<dyn std::error::Error>> {
    use std::hint::black_box;
    use std::time::Instant;

    let dir = tempfile::tempdir()?;
    let (state, _, _) = AppState::open(dir.path().join("history-cache.db"))?;
    let start = Instant::now();
    for _ in 0..10_000 {
        assert_eq!(black_box(cached(&state)?).len(), SOURCES.len());
    }
    println!(
        "Cached history read: {:.3} us per call",
        start.elapsed().as_secs_f64() * 100.0
    );
    Ok(())
}
#[test]
fn imported_history_reaches_peer_summaries_once() -> Result<(), Box<dyn std::error::Error>> {
    use tokencup_collector::history::{Cursor, SOURCES};
    use tokencup_model::Harness;
    use tokencup_peerdata::{apply_delta, build_delta, BuildOptions};
    use tokencup_store::Store;

    let dir = tempfile::tempdir()?;
    let fixture = dir.path().join("usage.jsonl");
    let body = include_str!("../../../../fixtures/history/magpie.jsonl");
    std::fs::write(&fixture, body)?;
    let adapter = SOURCES[1].adapter_at(&fixture);
    let found = adapter.detect()?;
    let cursor = Cursor::default();
    let mut local = Store::open_in_memory()?;
    for page in adapter.read_since(&found, &cursor)? {
        local.apply_history_page("magpie", page?, &cursor)?;
    }

    let now_ms = chrono::DateTime::parse_from_rfc3339("2026-10-15T10:01:00Z")?.timestamp_millis();
    let delta = build_delta(
        &local,
        0,
        BuildOptions {
            now_ms,
            share_project_names: false,
        },
    )?;
    let key = local.local_device_id()?;
    let mut peer = Store::open_in_memory()?;
    apply_delta(&mut peer, &key, &delta)?;
    let totals = || {
        tokencup_insights::peer_today(&peer, now_ms).map(|today| today.usage.token_counts().total())
    };
    assert_eq!(totals()?, 140);
    apply_delta(&mut peer, &key, &delta)?;
    assert_eq!(
        tokencup_insights::peer_today(&peer, now_ms)?
            .usage
            .token_counts()
            .total(),
        140
    );
    assert!(local
        .history_source_usage("magpie")?
        .harnesses
        .contains(&Harness::Codex));
    Ok(())
}
