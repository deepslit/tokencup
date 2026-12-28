mod analytics;
mod commands;
mod cpu;
mod devices;
mod git;
mod history;
mod language;
mod legacy;
mod live_sessions;
mod metrics;
mod otel;
mod platform;
mod prices;
mod providers;
mod quota;
mod state;
mod sync;
mod updates;
mod watch_set;
mod windows;
mod wrapped;

use std::{
    sync::{mpsc, Mutex},
    thread,
    time::{Duration, Instant},
};

use tauri::{ipc::Invoke, Manager, Runtime};
use tauri_plugin_log::{Target, TargetKind};

use crate::state::AppState;
use crate::windows::LaunchMode;

const AUTOSTART_ARG: &str = "--autostart";

// A completion channel lets installation wait on a single deadline even
// when several workers are blocked in unrelated network calls.
struct WorkerThreads {
    pending: Vec<&'static str>,
    done: mpsc::Sender<&'static str>,
    finished: mpsc::Receiver<&'static str>,
}

impl WorkerThreads {
    fn new() -> Self {
        let (done, finished) = mpsc::channel();
        Self {
            pending: Vec::new(),
            done,
            finished,
        }
    }

    fn spawn(
        &mut self,
        name: &'static str,
        work: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<()> {
        struct Completion(&'static str, mpsc::Sender<&'static str>);
        impl Drop for Completion {
            fn drop(&mut self) {
                let _ = self.1.send(self.0);
            }
        }
        let done = self.done.clone();
        thread::Builder::new().name(name.into()).spawn(move || {
            let _finished = Completion(name, done);
            work();
        })?;
        self.pending.push(name);
        Ok(())
    }

    fn wait_until(&mut self, deadline: Instant) -> &[&'static str] {
        while !self.pending.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Ok(name) = self.finished.recv_timeout(remaining) else {
                break;
            };
            self.pending.retain(|&pending| pending != name);
        }
        &self.pending
    }
}

fn command_handler<R: Runtime>() -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static {
    use commands::*;
    use devices::*;
    use history::{get_history_sources, set_history_source_enabled};
    use live_sessions::*;
    use otel::{
        get_claude_collection, get_codex_collection, set_claude_collection, set_codex_collection,
    };
    use prices::{get_price_status, refresh_prices, set_manual_price};
    use providers::*;
    use updates::*;
    use windows::{fit_widget, widget_frame_ready};
    use wrapped::*;

    tauri::generate_handler![
        get_overview,
        get_projects,
        get_project,
        get_git_projects,
        get_commits,
        get_git_summary,
        merge_projects,
        split_project,
        rename_project,
        set_project_hidden,
        get_project_rules,
        delete_project_rule,
        get_project_suggestions,
        get_merge_candidates,
        get_sessions,
        rate_session,
        get_model_stats,
        get_requests,
        get_breakdown,
        get_series,
        get_quotas,
        get_quota_shares,
        get_quota_weights,
        quotas_page_opened,
        refresh_quotas,
        get_providers,
        save_provider,
        delete_provider,
        set_provider_quota,
        sync_providers,
        get_live,
        get_live_sessions,
        get_resources,
        get_heatmap,
        get_rhythm,
        get_subscription_roi,
        get_subscription_history,
        get_detected_plans,
        get_recap,
        get_year_wrapped,
        get_wrapped_agent_prompt,
        import_wrapped_agent,
        clear_year_wrapped,
        get_sync_status,
        sync_now,
        get_settings,
        get_history_sources,
        get_claude_collection,
        set_claude_collection,
        get_codex_collection,
        set_codex_collection,
        set_history_source_enabled,
        set_settings,
        get_desktop_status,
        retry_desktop_settings,
        get_update_status,
        check_for_update,
        install_update,
        skip_update,
        open_release_page,
        get_price_status,
        refresh_prices,
        set_manual_price,
        get_devices,
        start_pairing,
        cancel_pairing,
        pair_device,
        unpair_device,
        add_device_address,
        show_widget,
        hide_widget,
        widget_frame_ready,
        fit_widget,
        show_widget_menu,
        open_main_window,
        save_png,
    ]
}

pub fn run() {
    // All app data (DB, price cache, logs, WebView profile) lives in one folder,
    // relocatable with TOKENCUP_DATA_DIR (see docs/DEV-ENVIRONMENT.md).
    let Some(paths) = tokencup_store::data_paths() else {
        eprintln!("Could not locate the application data directory.");
        std::process::exit(1);
    };
    tokencup_insights::settings::set_default_language(language::system_is_chinese());
    let log_dir = paths.dir.join("logs");
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if LaunchMode::from_args(args) == LaunchMode::Tray {
                return;
            }
            windows::dispatch(app, |app| {
                let _ = windows::open_main(app);
            });
        }))
        .plugin(
            tauri_plugin_log::Builder::new()
                .targets([
                    Target::new(TargetKind::Stdout),
                    Target::new(TargetKind::Folder {
                        path: log_dir,
                        file_name: Some("tokencup".into()),
                    }),
                ])
                .filter(|metadata| metadata.target().starts_with(module_path!()) || metadata.target() == "tokencup_store::backup")
                .level(log::LevelFilter::Info)
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_autostart::Builder::new().app_name("tokencup").arg(AUTOSTART_ARG).build())
        .invoke_handler(command_handler())
        .on_window_event(windows::on_window_event)
        .setup(move |app| {
            if paths.is_legacy_db() && !matches!(legacy::available(&paths.db), Ok(true)) {
                use tauri_plugin_dialog::DialogExt;
                let message = "Close ccpulse before starting Tokencup. Its database is in use or inaccessible.\n旧数据库正在使用或无法访问。请退出 ccpulse 后再启动 Tokencup。";
                eprintln!("{message}");
                let handle = app.handle().clone();
                app.dialog().message(message).title("Tokencup").show(move |_| handle.exit(1));
                return Ok(());
            }
            let data_dir = paths.dir;
            let db = paths.db;
            let (state, workers, settings) =
                match AppState::open_workers(db, tokencup_quota::ClaudeApi::configured()) {
                    Ok(opened) => opened,
                    Err(error @ tokencup_store::StoreError::NewerSchema(_)) => {
                        use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
                        let handle = app.handle().clone();
                        app.dialog().message(format!("{error}\n数据库由新版 Tokencup 创建，请下载并安装最新版本。"))
                            .title("Tokencup")
                            .buttons(MessageDialogButtons::OkCancelCustom("Download / 下载".into(),"Close / 关闭".into()))
                            .show(move |open| {
                                if open {
                                    let _ = updates::open_page(updates::GITHUB);
                                }
                                handle.exit(1)
                            });
                        return Ok(());
                    }
                    Err(error) => return Err(state::store_error(error).into()),
                };
            app.manage(state);
            let handle = app.handle();
            otel::startup(handle);
            let launch = LaunchMode::from_args(std::env::args_os());
            let window_work = windows::setup(handle, &settings, &data_dir, launch)?;
            if let Some(prefs) = settings.sync.filter(|prefs| prefs.enabled) {
                let app = handle.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let state = app.state::<AppState>();
                    state.devices.apply_settings(&app, &state.db, prefs, 0);
                });
            }
            let mut threads = WorkerThreads::new();
            let worker = handle.clone();
            threads.spawn("live-sessions", move || live_sessions::run(worker, workers.live_sessions))?;
            let worker = handle.clone();
            threads.spawn("usage-sync", move || sync::run(worker, workers.sync))?;
            let worker = handle.clone();
            threads.spawn("git-analytics", move || git::run(worker, workers.git))?;
            let worker = handle.clone();
            threads.spawn("quota-poll", move || quota::run(worker, workers.quota))?;
            let worker = handle.clone();
            threads.spawn("live-metrics", move || metrics::run(worker, workers.metrics))?;
            let worker = handle.clone();
            threads.spawn("price-refresh", move || prices::run(worker, workers.prices))?;
            let worker = handle.clone();
            threads.spawn("widget-poll", move || windows::poll(worker, window_work))?;
            app.manage(Mutex::new(threads));
            Ok(())
        })
        .build(tauri::generate_context!());

    match app {
        Ok(app) => app.run(handle_run_event),
        Err(_) => {
            log::error!("Could not start the desktop application");
            eprintln!("Could not start Tokencup.");
            std::process::exit(1);
        }
    }
}

fn stop_workers<R: Runtime>(app: &tauri::AppHandle<R>, state: &AppState) {
    if let Some(updates) = app.try_state::<updates::Updates>() {
        updates.stop();
    }
    state
        .metrics_stopped
        .store(true, std::sync::atomic::Ordering::Release);
    state.invalidate_live();
    let _ = state.quota.send(quota::Request::Shutdown);
    let _ = state
        .live_session_updates
        .send(live_sessions::Request::Shutdown);
    windows::stop_poll(app);
    if let Ok(mut wrapped) = state.wrapped.lock() {
        wrapped.shutdown();
    }
    state.claude_otel.shutdown();
    state.codex_otel.shutdown();
    let _ = state.sync.send(sync::Request::Shutdown);
    state.prices.stop();
    state.devices.shutdown();
    state.git.shutdown();
}

fn prepare_install<R: Runtime>(app: &tauri::AppHandle<R>) {
    let state = app.state::<AppState>();
    let deadline = Instant::now() + Duration::from_secs(10);
    let workers = app.state::<Mutex<WorkerThreads>>();
    let mut threads = workers.lock().unwrap_or_else(|e| e.into_inner());
    let handle = app.clone();
    // Shutdown itself can wait for a device session. Include it in the budget.
    if threads
        .spawn("shutdown", move || {
            stop_workers(&handle, &handle.state::<AppState>())
        })
        .is_err()
    {
        log::warn!("Could not start the shutdown worker");
    }
    for name in threads.wait_until(deadline) {
        log::warn!("Worker still running at update deadline: {name}");
    }
    drop(threads);
    match state.lock_writer() {
        Ok(writer) if writer.checkpoint().is_ok() => {}
        Ok(_) => log::warn!("Update checkpoint incomplete"),
        Err(_) => log::warn!("Writer unavailable for update checkpoint"),
    }
    // Windows owns the single-instance mutex and window on the event thread.
    let handle = app.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    if app
        .run_on_main_thread(move || {
            tauri_plugin_single_instance::destroy(&handle);
            let _ = tx.send(());
        })
        .is_err()
        || rx.recv_timeout(Duration::from_secs(5)).is_err()
    {
        log::warn!("Single-instance lock release not confirmed");
    }
}

fn handle_run_event<R: Runtime>(app: &tauri::AppHandle<R>, event: tauri::RunEvent) {
    match event {
        tauri::RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            // The runtime requests exit when the last webview closes into the tray.
            if let Some(state) = app.try_state::<AppState>() {
                api.prevent_exit();
                state.set_usage_visible(false);
            }
        }
        tauri::RunEvent::Exit => {
            // The legacy database warning runs without opening any app state.
            let Some(state) = app.try_state::<AppState>() else {
                return;
            };
            stop_workers(app, &state);
        }
        #[cfg(target_os = "macos")]
        tauri::RunEvent::Reopen { .. } => windows::dispatch(app, |app| {
            let _ = windows::open_main(app);
        }),
        _ => {}
    }
}

#[cfg(test)]
mod analytics_bench;
#[cfg(test)]
mod contract_tests;
#[cfg(test)]
mod perf_replay;
