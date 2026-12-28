//! Opt-in local fallback for CLI sessions without usage logs.
mod config;
mod parse;
mod receiver;
pub(crate) use receiver::Hub;

use crate::{
    state::{self, AppState, CommandResult},
    sync,
};
use config::{Registration, Settings};
use serde::Serialize;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tauri::{AppHandle, Manager, Runtime, WebviewWindow};
use tokencup_store::{Store, StoreResult};
use tokio::sync::mpsc;

type Result<T> = std::result::Result<T, &'static str>;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Source {
    Claude,
    Codex,
}
impl Source {
    fn key(self) -> &'static str {
        match self {
            Self::Claude => "claude-otel:v1",
            Self::Codex => "codex-otel:v1",
        }
    }
}

#[derive(Serialize, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Off,
    On,
    Blocked,
    Degraded,
}

pub(crate) struct Control(Mutex<Inner>);
struct Inner {
    // Resolve once per application instance. The webview can only pass a
    // boolean and cannot choose a file to read or rewrite.
    source: Source,
    profile: Result<PathBuf>,
    registration: Option<Registration>,
    stop: Option<receiver::Subscription>,
    drained: Option<std::sync::mpsc::Receiver<()>>,
    failed: Arc<AtomicBool>,
}
impl Control {
    pub fn new(store: &Store, source: Source) -> StoreResult<Self> {
        Ok(Self(Mutex::new(Inner {
            source,
            profile: settings_path(source),
            registration: store
                .kv_get::<serde_json::Value>(source.key())?
                .and_then(|v| serde_json::from_value(v).ok()),
            stop: None,
            drained: None,
            failed: Arc::default(),
        })))
    }
    pub fn shutdown(&self) {
        if let Ok(mut inner) = self.0.lock() {
            inner.stop_and_drain();
        }
    }
}

fn settings_path(source: Source) -> Result<PathBuf> {
    let (env, dir, file) = match source {
        Source::Claude => ("CLAUDE_CONFIG_DIR", ".claude", "settings.json"),
        Source::Codex => ("CODEX_HOME", ".codex", "config.toml"),
    };
    tokencup_collector::common::dir_from_env_or_home(env, dir)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(file))
        .ok_or("profile")
}

impl Inner {
    fn stop_and_drain(&mut self) {
        self.stop.take();
        if let Some(done) = self.drained.take() {
            // Never hang the exit path on a busy SQLite writer.
            let _ = done.recv_timeout(Duration::from_millis(600));
        }
    }

    fn status(&self) -> Status {
        if self.registration.is_none() {
            Status::Off
        } else if self.stop.as_ref().is_none_or(|s| s.is_closed()) {
            Status::Blocked
        } else if self.failed.load(Ordering::Relaxed) {
            Status::Degraded
        } else {
            Status::On
        }
    }

    fn start<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        server: Arc<receiver::Server>,
        path: String,
    ) -> Result<()> {
        let (tx, mut rx) = mpsc::channel::<receiver::Batch>(32);
        let (finished, drained) = std::sync::mpsc::channel();
        self.drained = Some(drained);

        let failed = Arc::new(AtomicBool::new(false));
        self.failed = failed.clone();
        self.stop = Some(server.subscribe(path, self.source, tx, failed.clone())?);
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(mut batch) = rx.recv().await {
                // Only wake on input. Combine bursts without holding up exporters.
                tokio::time::sleep(Duration::from_millis(150)).await;
                while batch.len() < 512 {
                    let Ok(next) = rx.try_recv() else { break };
                    batch.extend(next);
                }
                let app = app.clone();
                let write = tauri::async_runtime::spawn_blocking(move || {
                    let state = app.state::<AppState>();
                    let changes = state
                        .writer
                        .lock()
                        .map_err(|_| ())?
                        .record_otel(&batch)
                        .map_err(|_| ())?;
                    if changes.changed() {
                        state.invalidate_usage();
                        let _ = state
                            .sync
                            .send(sync::Request::HistoryUsageChanged(changes.inserted));
                    }
                    Ok::<_, ()>(())
                })
                .await;
                if !matches!(write, Ok(Ok(()))) {
                    failed.store(true, Ordering::Relaxed);
                }
            }
            let _ = finished.send(());
        });
        Ok(())
    }

    fn restore<R: Runtime>(&mut self, app: &AppHandle<R>) -> Result<()> {
        let Some(r) = &self.registration else {
            return Ok(());
        };
        if r.cleanup_pending || self.stop.is_some() || config::inherited_conflict() {
            return Err("conflict");
        }
        let path = Settings::load(self.source, self.profile.clone()?)?.active_path(r)?;
        let server = app.state::<AppState>().otel_hub.reserve(r.port)?;
        self.start(app, server, path)
    }

    fn change<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        state: &AppState,
        enabled: bool,
    ) -> Result<Status> {
        if enabled == self.registration.is_some() {
            return Ok(self.status());
        }
        if !enabled {
            // Even when a profile becomes unreadable, stop accepting data.
            // Retain ownership until cleanup succeeds, so the user can retry.
            self.stop_and_drain();
        }
        let key = self.source.key();
        let persist = |r: Option<&Registration>| {
            state
                .lock_writer()
                .map_err(|_| "database")?
                .kv_set(key, &r)
                .map_err(|_| "database")
        };
        if let Some(r) = &mut self.registration {
            // A failed cleanup must not silently re-enable collection on restart.
            r.cleanup_pending = true;
            persist(Some(r))?;
            Settings::load(self.source, self.profile.clone()?)?.uninstall(r)?;
            persist(None)?;
            self.registration = None;
        } else {
            if config::inherited_conflict() {
                return Err("conflict");
            }
            let mut config = Settings::load(self.source, self.profile.clone()?)?;
            let server = state.otel_hub.reserve(0)?;
            let port = server.port;
            let path = format!("/tokencup/{}/v1/logs", uuid::Uuid::new_v4().simple());
            let r = config.install(port, &path)?;
            // Reserve the port and commit ownership before publishing the URL.
            persist(Some(&r))?;
            if let Err(e) = config.save(&r) {
                persist(None)?;
                return Err(e);
            }
            self.registration = Some(r);
            self.start(app, server, path)?;
        }
        Ok(self.status())
    }
}

pub(super) fn startup<R: Runtime>(app: &AppHandle<R>) {
    let state = app.state::<AppState>();
    for control in [&state.claude_otel, &state.codex_otel] {
        if let Ok(mut inner) = control.0.lock() {
            let _ = inner.restore(app);
        }
    }
}

#[tauri::command]
pub fn get_claude_collection(state: tauri::State<'_, AppState>) -> CommandResult<Status> {
    status(&state.claude_otel)
}

#[tauri::command]
pub fn get_codex_collection(state: tauri::State<'_, AppState>) -> CommandResult<Status> {
    status(&state.codex_otel)
}

fn status(control: &Control) -> CommandResult<Status> {
    control
        .0
        .try_lock()
        .map(|c| c.status())
        .map_err(|_| "busy".into())
}

#[tauri::command]
pub async fn set_claude_collection<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    enabled: bool,
) -> CommandResult<Status> {
    set_collection(app, window, enabled, Source::Claude).await
}

#[tauri::command]
pub async fn set_codex_collection<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    enabled: bool,
) -> CommandResult<Status> {
    set_collection(app, window, enabled, Source::Codex).await
}

async fn set_collection<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    enabled: bool,
    source: Source,
) -> CommandResult<Status> {
    if window.label() != "main" {
        return Err("window".into());
    }
    state::on_worker(app, move |app, state| {
        let control = match source {
            Source::Claude => &state.claude_otel,
            Source::Codex => &state.codex_otel,
        };
        let mut c = control.0.lock().map_err(|_| "busy")?;
        c.change(app, state, enabled).map_err(String::from)
    })
    .await
}

#[cfg(test)]
mod codex_tests;
#[cfg(test)]
mod tests;
