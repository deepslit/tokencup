use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tauri::{AppHandle, Emitter, Runtime};
use tokencup_model::{AppSettings, Harness, ProviderConfig, ProviderInput, ProviderOrigin};
use tokencup_quota::providers::{
    AccountMatch, FetchMode, OsKeychain, ProviderCatalog, ProviderData, ProviderSources, QuotaHttp,
    SecretChange, SecretStore, MANUAL_KEY, STATE_KEY,
};
use tokencup_quota::QuotaAttempt;
use tokencup_store::{Store, StoreResult};

use crate::quota::Request;
use crate::state::{
    lock_with_timeout, on_worker, read_with_state, store_error, AppState, CommandResult,
    QUOTA_UPDATED,
};

type DiscoveryQueues = (Sender<Request>, Sender<crate::sync::Request>);

pub struct ProviderRuntime {
    operation: Mutex<()>,
    sources: Arc<ProviderSources>,
    secrets: Box<dyn SecretStore>,
    http: Option<Box<dyn QuotaHttp>>,
    discovery_changed: Arc<AtomicBool>,
    read_cc_switch: Arc<AtomicBool>,
    discovery_queue: Arc<OnceLock<DiscoveryQueues>>,
    _watcher: Option<ConfigWatch>,
}

impl Default for ProviderRuntime {
    fn default() -> Self {
        let sources = if cfg!(test) {
            ProviderSources::default()
        } else {
            ProviderSources::local()
        };
        sources.refresh_discovery(false);
        let mut runtime = Self {
            operation: Mutex::new(()),
            sources: Arc::new(sources),
            secrets: Box::new(OsKeychain),
            http: None,
            discovery_changed: Arc::new(AtomicBool::new(true)),
            read_cc_switch: Arc::new(AtomicBool::new(false)),
            discovery_queue: Arc::new(OnceLock::new()),
            _watcher: None,
        };
        if !cfg!(test) {
            runtime._watcher = runtime.watch_configs();
        }
        runtime
    }
}

impl ProviderRuntime {
    #[cfg(test)]
    pub fn for_test(secrets: impl SecretStore + 'static, http: impl QuotaHttp + 'static) -> Self {
        Self {
            secrets: Box::new(secrets),
            http: Some(Box::new(http)),
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub fn with_test_sources(mut self, sources: ProviderSources) -> Self {
        self.sources = Arc::new(sources);
        self
    }

    #[cfg(test)]
    pub(crate) fn set_test_secrets(&mut self, secrets: impl SecretStore + 'static) {
        self.secrets = Box::new(secrets);
    }

    fn prepare_discovery(
        &self,
        state: &AppState,
        read_cc_switch: bool,
        check_changes: bool,
    ) -> bool {
        let previous = self.read_cc_switch.swap(read_cc_switch, Ordering::Relaxed);
        let first_load = self.discovery_queue.get().is_none()
            && self
                .discovery_queue
                .set((state.quota.clone(), state.sync.clone()))
                .is_ok();
        let refresh = first_load || check_changes || previous != read_cc_switch;
        let changed = (refresh && self.sources.refresh_discovery(read_cc_switch))
            || previous != read_cc_switch;
        if changed {
            self.discovery_changed.store(true, Ordering::Release);
            let _ = state.sync.send(crate::sync::Request::ProviderConfigChanged);
        }
        changed
    }

    fn watch_configs(&self) -> Option<ConfigWatch> {
        let targets: Vec<_> = self
            .sources
            .discovery_paths(true)
            .into_iter()
            .filter_map(|path| std::path::absolute(path).ok())
            .collect();
        let sources = Arc::clone(&self.sources);
        let dirty = Arc::clone(&self.discovery_changed);
        let read_cc_switch = Arc::clone(&self.read_cc_switch);
        let queues = Arc::clone(&self.discovery_queue);
        ConfigWatch::start(targets, move || {
            if sources.refresh_discovery(read_cc_switch.load(Ordering::Relaxed)) {
                dirty.store(true, Ordering::Release);
                if let Some((quota, sync)) = queues.get() {
                    let _ = quota.send(Request::SettingsChanged);
                    let _ = sync.send(crate::sync::Request::ProviderConfigChanged);
                }
            }
        })
    }

    fn catalog(&self, read_cc_switch: bool) -> ProviderCatalog<'_> {
        ProviderCatalog::new(&self.sources, self.secrets.as_ref(), read_cc_switch).cached()
    }
}

struct ConfigWatch(tauri::async_runtime::JoinHandle<()>);

impl ConfigWatch {
    fn start(targets: Vec<PathBuf>, refresh: impl Fn() + Send + 'static) -> Option<Self> {
        if targets.is_empty() {
            return None;
        }
        // Coalesce activity while metadata is checked. The task sleeps until a
        // relevant filesystem event arrives, including creation of a config root.
        let (changed, mut events) = tokio::sync::mpsc::channel(1);
        let paths = Arc::new(Mutex::new(Vec::new()));
        let known = paths.clone();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            let Ok(event) = event else { return };
            let Ok(known) = known.lock() else { return };
            if event.need_rescan()
                || (!matches!(event.kind, EventKind::Access(_))
                    && event.paths.iter().any(|path| {
                        known
                            .iter()
                            .any(|target: &PathBuf| target.starts_with(path))
                    }))
            {
                let _ = changed.try_send(());
            }
        })
        .ok()?;
        Some(Self(tauri::async_runtime::spawn(async move {
            let mut registered = BTreeSet::new();
            loop {
                if let Ok(mut paths) = paths.lock() {
                    *paths = event_paths(&targets);
                }
                update_watch_roots(&mut watcher, &targets, &mut registered);
                refresh();
                if events.recv().await.is_none() {
                    break;
                }
            }
        })))
    }
}

impl Drop for ConfigWatch {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The spellings in which events can name the targets: macOS reports the real path,
/// also when the target was reached through a link.
fn event_paths(targets: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = targets.to_vec();
    if cfg!(target_os = "macos") {
        paths.extend(targets.iter().filter_map(|target| {
            let (folder, real) = target
                .ancestors()
                .skip(1)
                .find_map(|folder| Some((folder, folder.canonicalize().ok()?)))?;
            Some(real.join(target.strip_prefix(folder).ok()?))
        }));
    }
    paths
}

fn update_watch_roots(
    watcher: &mut RecommendedWatcher,
    targets: &[PathBuf],
    registered: &mut BTreeSet<PathBuf>,
) {
    let wanted: BTreeSet<_> = targets
        .iter()
        .flat_map(|target| {
            let mut parents = target.ancestors().skip(1).filter(|path| path.is_dir());
            // Watching the parent also catches replacement of the config directory itself.
            parents
                .by_ref()
                .take(2)
                .map(Path::to_owned)
                .collect::<Vec<_>>()
        })
        .collect();
    for stale in registered.difference(&wanted) {
        let _ = watcher.unwatch(stale);
    }
    registered.retain(|root| wanted.contains(root));
    for root in wanted {
        if !registered.contains(&root) && watcher.watch(&root, RecursiveMode::NonRecursive).is_ok()
        {
            registered.insert(root);
        }
    }
}

fn load(store: &Store) -> CommandResult<(AppSettings, ProviderData)> {
    let prefs = tokencup_insights::settings::load(store).map_err(store_error)?;
    let data = load_data(store, &prefs).map_err(store_error)?;
    Ok((prefs, data))
}

fn load_data(store: &Store, prefs: &AppSettings) -> StoreResult<ProviderData> {
    store.read_snapshot(|| {
        Ok(ProviderData {
            manual: store.kv_get(MANUAL_KEY)?.unwrap_or_default(),
            states: store.kv_get(STATE_KEY)?.unwrap_or_default(),
            auto_domestic: prefs.quota_network_auto,
        })
    })
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_providers<R: Runtime>(app: AppHandle<R>) -> CommandResult<Vec<ProviderConfig>> {
    read_with_state(app, "get_providers", |state, ctx| {
        let _operation = lock_with_timeout(&state.providers.operation)
            .ok_or("Provider state unavailable or busy")?;
        let prefs = ctx.settings;
        let data = load_data(ctx.store, prefs).map_err(store_error)?;
        if state
            .providers
            .prepare_discovery(state, prefs.read_cc_switch, true)
        {
            let _ = state.quota.send(Request::SettingsChanged);
        }
        Ok(configs(state, prefs, &data))
    })
    .await
}

fn save_provider_accounts(writer: &mut Store, configs: &[ProviderConfig]) -> bool {
    match tokencup_insights::publish_provider_accounts(writer, configs) {
        Ok(changed) => changed,
        Err(_) => {
            log::warn!("Could not save provider accounts for usage attribution");
            false
        }
    }
}

fn publish_catalog<R: Runtime>(app: &AppHandle<R>, state: &AppState, configs: &[ProviderConfig]) {
    let changed = state
        .lock_writer()
        .is_ok_and(|mut writer| save_provider_accounts(&mut writer, configs));
    if changed {
        state.git.cache.invalidate();
        state.invalidate_peer_usage();
        let _ = app.emit(QUOTA_UPDATED, ());
    }
}

fn change_manual<R: Runtime, T>(
    app: &AppHandle<R>,
    state: &AppState,
    change: impl FnOnce(&ProviderCatalog<'_>, &mut ProviderData) -> Result<SecretChange, &'static str>,
    result: impl FnOnce(Vec<ProviderConfig>, &str) -> CommandResult<T>,
) -> CommandResult<T> {
    let _operation = lock_with_timeout(&state.providers.operation)
        .ok_or("Provider state unavailable or busy")?;
    let (prefs, old) = load(&Store::open_read_only(&state.db).map_err(store_error)?)?;
    state
        .providers
        .prepare_discovery(state, prefs.read_cc_switch, true);
    let catalog = state.providers.catalog(prefs.read_cc_switch);
    let mut data = ProviderData {
        manual: old.manual.clone(),
        states: old.states.clone(),
        auto_domestic: old.auto_domestic,
    };
    let credential = change(&catalog, &mut data)?;
    {
        let mut writer = state.lock_writer()?;
        writer
            .kv_set(STATE_KEY, &data.states)
            .map_err(store_error)?;
        if let Err(error) = writer.kv_set(MANUAL_KEY, &data.manual) {
            writer.kv_set(STATE_KEY, &old.states).map_err(store_error)?;
            return Err(store_error(error));
        }
    }
    let id = credential.id().to_owned();
    if let Err(error) = credential.apply(state.providers.secrets.as_ref()) {
        let mut writer = state.lock_writer()?;
        writer
            .kv_set(MANUAL_KEY, &old.manual)
            .map_err(store_error)?;
        writer.kv_set(STATE_KEY, &old.states).map_err(store_error)?;
        return Err(error.into());
    }
    let configs = configs(state, &prefs, &data);
    publish_catalog(app, state, &configs);
    let _ = state.quota.send(Request::SettingsChanged);
    let _ = state.sync.send(crate::sync::Request::ProviderConfigChanged);
    result(configs, &id)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn save_provider<R: Runtime>(
    app: AppHandle<R>,
    provider: ProviderInput,
) -> CommandResult<ProviderConfig> {
    on_worker(app, move |app, state| {
        change_manual(
            app,
            state,
            |catalog, data| catalog.save(data, provider),
            |configs, id| {
                configs
                    .into_iter()
                    .find(|provider| provider.id == id)
                    .ok_or_else(|| "Saved provider is unavailable".into())
            },
        )
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn delete_provider<R: Runtime>(app: AppHandle<R>, id: String) -> CommandResult<()> {
    on_worker(app, move |app, state| {
        change_manual(
            app,
            state,
            |catalog, data| catalog.delete(data, id),
            |_, _| Ok(()),
        )
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn set_provider_quota<R: Runtime>(
    app: AppHandle<R>,
    id: String,
    enabled: bool,
) -> CommandResult<ProviderConfig> {
    on_worker(app, move |app, state| {
        let _operation = lock_with_timeout(&state.providers.operation)
            .ok_or("Provider state unavailable or busy")?;
        let (prefs, mut data) = load(&Store::open_read_only(&state.db).map_err(store_error)?)?;
        state
            .providers
            .prepare_discovery(state, prefs.read_cc_switch, true);
        let catalog = state.providers.catalog(prefs.read_cc_switch);
        catalog.set_quota(&mut data, &id, enabled)?;
        state
            .lock_writer()?
            .kv_set(STATE_KEY, &data.states)
            .map_err(store_error)?;
        let configs = configs(state, &prefs, &data);
        publish_catalog(app, state, &configs);
        let _ = state.quota.send(Request::SettingsChanged);
        configs
            .into_iter()
            .find(|config| config.id == id)
            .ok_or_else(|| "Provider not found".into())
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn sync_providers<R: Runtime>(
    app: AppHandle<R>,
    ids: Option<Vec<String>>,
) -> CommandResult<Vec<ProviderConfig>> {
    let (reply, response) = tokio::sync::oneshot::channel();
    use tauri::Manager;
    app.state::<AppState>()
        .quota
        .send(Request::SyncProviders(ids, reply))
        .map_err(|_| "Quota worker unavailable")?;
    tokio::time::timeout(std::time::Duration::from_secs(120), response)
        .await
        .map_err(|_| "Provider quota refresh timed out")?
        .map_err(|_| "Quota worker stopped")?
}

pub(super) fn load_for_poll(
    state: &AppState,
    reader: &Store,
) -> CommandResult<(AppSettings, ProviderData)> {
    let _operation = lock_with_timeout(&state.providers.operation)
        .ok_or("Provider state unavailable or busy")?;
    load(reader)
}

pub(super) fn fetch(
    state: &AppState,
    prefs: &AppSettings,
    data: &mut ProviderData,
    mode: FetchMode<'_>,
    select: impl FnMut(&str, bool, AccountMatch) -> bool,
) -> Vec<QuotaAttempt> {
    state
        .providers
        .prepare_discovery(state, prefs.read_cc_switch, !mode.automatic());
    state
        .providers
        .catalog(prefs.read_cc_switch)
        .fetch_scheduled(data, mode, state.providers.http.as_deref(), select)
}

pub(super) fn configs(
    state: &AppState,
    prefs: &AppSettings,
    data: &ProviderData,
) -> Vec<ProviderConfig> {
    let mut configs = state.providers.catalog(prefs.read_cc_switch).list(data);
    for config in &mut configs {
        if config.has_key && data.manual.contains_key(&config.id) {
            config.has_key = state
                .providers
                .secrets
                .get(&config.id)
                .ok()
                .flatten()
                .is_some_and(|key| !key.trim().is_empty());
        }
    }
    let name = if prefs.language.to_ascii_lowercase().starts_with("zh") {
        "????"
    } else {
        "Official login"
    };
    // Preserve the official refresh targets without offering a switching action.
    for app in [Harness::Claude, Harness::Codex, Harness::Gemini] {
        if configs.iter().any(|config| {
            config.app == Some(app) && config.kind.as_deref() == Some("official_login")
        }) {
            continue;
        }
        let active = !configs
            .iter()
            .any(|config| config.app == Some(app) && config.active_in_harness);
        configs.push(ProviderConfig {
            id: format!("official:{}", app.as_str()),
            name: name.into(),
            origin: ProviderOrigin::Manual,
            app: Some(app),
            base_url: None,
            kind: Some("official_login".into()),
            quota_supported: false,
            has_key: false,
            account_key: None,
            quota_enabled: false,
            active_in_harness: active,
            last_sync_ms: None,
            last_error: None,
            model: None,
            fast_model: None,
            switchable: false,
            switch_blocked: None,
        });
    }
    configs
}

pub(super) fn save_refresh<R: Runtime>(
    app: &AppHandle<R>,
    state: &AppState,
    reader: &Store,
    before: &ProviderData,
    fetched: ProviderData,
    return_configs: bool,
) -> CommandResult<Vec<ProviderConfig>> {
    if before.states == fetched.states
        && !return_configs
        && !state.providers.discovery_changed.load(Ordering::Acquire)
    {
        return Ok(Vec::new());
    }
    let _operation = lock_with_timeout(&state.providers.operation)
        .ok_or("Provider state unavailable or busy")?;
    let (prefs, mut current) = load(reader)?;
    let mut changed = false;
    for (id, updated) in fetched.states {
        // Another command can edit settings or rotate a key while the request is in flight.
        // Keep that edit and discard the old entry's state update.
        if before.states.get(&id) != Some(&updated)
            && current.states.get(&id) == before.states.get(&id)
            && current.manual.get(&id) == before.manual.get(&id)
        {
            current.states.insert(id, updated);
            changed = true;
        }
    }
    if changed {
        state
            .lock_writer()?
            .kv_set(STATE_KEY, &current.states)
            .map_err(store_error)?;
    }
    let discovery_changed = state
        .providers
        .discovery_changed
        .swap(false, Ordering::AcqRel);
    let configs = configs(state, &prefs, &current);
    if changed || discovery_changed {
        publish_catalog(app, state, &configs);
    }
    Ok(configs)
}

#[cfg(test)]
pub fn poll<R: Runtime>(app: &AppHandle<R>, state: &AppState) -> CommandResult<()> {
    let reader = Store::open_read_only(&state.db).map_err(store_error)?;
    crate::quota::Scheduler::default()
        .refresh(app, state, &reader, FetchMode::Poll)
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use tauri::test::{mock_builder, mock_context, noop_assets};
    use tauri::Manager;
    use tokencup_quota::providers::{Secret, SecretResult};

    use super::*;

    struct PendingKeychain {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl SecretStore for PendingKeychain {
        fn get(&self, _: &str) -> SecretResult<Option<Secret>> {
            Ok(None)
        }
        fn set(&self, _: &str, _: &str) -> SecretResult<()> {
            self.entered.send(()).map_err(|_| "Fixture stopped")?;
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| "Fixture timed out")
        }
        fn delete(&self, _: &str) -> SecretResult<()> {
            Ok(())
        }
    }

    #[test]
    fn watcher_observes_changes_inside_new_config_directories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("config");
        let path = root.join("settings.json");
        let mut sources = ProviderSources::default();
        sources.claude_settings.push(path.clone());
        let (updated, events) = mpsc::channel();
        let _watcher = ConfigWatch::start(vec![path.clone()], move || {
            if sources.refresh_discovery(false) {
                let _ = updated.send(());
            }
        })
        .unwrap();
        let wait = || events.recv_timeout(Duration::from_secs(5)).unwrap();
        wait();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(&path, "{}").unwrap();
        wait();
        std::fs::write(&path, r#"{"env":{}}"#).unwrap();
        wait();
    }

    #[test]
    #[ignore = "headless provider command latency measurement"]
    fn provider_command_latency() {
        use std::time::Instant;

        let dir = tempfile::tempdir().unwrap();
        let (mut state, _, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"env":{
            "ANTHROPIC_BASE_URL":"https://api.kimi.com/coding/v1",
            "ANTHROPIC_API_KEY":"synthetic-value"
        }}"#,
        )
        .unwrap();
        let mut sources = ProviderSources::default();
        sources.claude_settings.push(path);
        sources.refresh_discovery(true);
        state.providers = state.providers.with_test_sources(sources);
        let app = mock_builder()
            .manage(state)
            .build(mock_context(noop_assets()))
            .unwrap();
        tauri::async_runtime::block_on(async {
            let call = || get_providers(app.handle().clone());
            // Measure an uncached catalog with the desktop executor already handling commands.
            on_worker(app.handle().clone(), |_, _| Ok(()))
                .await
                .unwrap();
            let start = Instant::now();
            assert_eq!(call().await.unwrap().len(), 4);
            let cold_us = start.elapsed().as_micros();
            let mut elapsed = [0; 100];
            for sample in &mut elapsed {
                let start = Instant::now();
                call().await.unwrap();
                *sample = start.elapsed().as_micros();
            }
            elapsed.sort_unstable();
            println!("get_providers cold us {cold_us}");
            println!("get_providers p95 us {}", elapsed[94]);
            assert!(elapsed[94] < 20_000);
        });
    }

    #[test]
    fn a_pending_keychain_write_leaves_usage_storage_available() {
        let dir = tempfile::tempdir().unwrap();
        let (mut state, _workers, _) = AppState::open(dir.path().join("fixture.db")).unwrap();
        let (entered, waiting) = mpsc::channel();
        let (release, pending) = mpsc::channel();
        state.providers.secrets = Box::new(PendingKeychain {
            entered,
            release: Mutex::new(pending),
        });
        let app = mock_builder()
            .manage(state)
            .build(mock_context(noop_assets()))
            .unwrap();
        let app = app.handle();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                change_manual(
                    app,
                    &app.state::<AppState>(),
                    |catalog, data| {
                        catalog.save(
                            data,
                            ProviderInput {
                                id: None,
                                name: "Fixture".into(),
                                base_url: "https://example.invalid".into(),
                                api_key: Some("synthetic-value".into()),
                                app: None,
                                model: None,
                                fast_model: None,
                            },
                        )
                    },
                    |_, _| Ok(()),
                )
            });
            waiting.recv_timeout(Duration::from_secs(5)).unwrap();
            let available = app.state::<AppState>().writer.try_lock().is_ok();
            release.send(()).unwrap();
            worker.join().unwrap().unwrap();
            assert!(available);
        });
    }
}
