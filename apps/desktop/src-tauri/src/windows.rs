use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, SyncSender};
#[cfg(any(windows, target_os = "macos"))]
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
#[cfg(windows)]
use tauri::webview::PageLoadEvent;
#[cfg(windows)]
use tauri::window::Color;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, Monitor, PhysicalPosition, PhysicalSize, Runtime,
    Size, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Window, WindowEvent,
};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use tokencup_model::{
    AppSettings, DashboardVariant, DesktopStatus, ThemePref, TightestQuota, WidgetSettings,
    WidgetSize,
};
use tokencup_store::quota_display::remaining_percent;

use crate::platform;
use crate::state::{update_settings, AppState, CommandResult};
use crate::sync;

const TRAY: &str = "tokencup";
const MAIN: &str = "main";
const WIDGET: &str = "widget";
const NAVIGATE: &str = "app://navigate";
const POSITION_DEBOUNCE: Duration = Duration::from_millis(750);
const MODIFIER_INTERVAL: Duration = Duration::from_millis(100);
const FULLSCREEN_INTERVAL: Duration = Duration::from_secs(2);
const OPACITY_STEPS: [f64; 4] = [1.0, 0.9, 0.8, 0.7];
const POSITION_KEY: &str = "widget_pos";
const DASHBOARD_POSITION_KEY: &str = "main_bounds";
#[cfg(windows)]
const WIDGET_FRAME_TIMEOUT: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchMode {
    Dashboard,
    Tray,
}

impl LaunchMode {
    pub fn from_args(args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>) -> Self {
        if args
            .into_iter()
            .any(|arg| arg.as_ref() == crate::AUTOSTART_ARG)
        {
            Self::Tray
        } else {
            Self::Dashboard
        }
    }
}

pub struct WindowState {
    ui: Mutex<Widget>,
    dashboard: Mutex<Dashboard>,
    positions: Mutex<Positions>,
    webview_dir: std::path::PathBuf,
    wake: SyncSender<()>,
    #[cfg(any(windows, target_os = "macos"))]
    native_pending: std::sync::atomic::AtomicBool,
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Absent,
    Building,
    Open,
    Closing,
}

#[derive(Default)]
struct Dashboard {
    phase: Phase,
    pending: Option<MainRequest>,
    #[cfg(windows)]
    memory_low: Option<bool>,
}

struct MainRequest {
    path: Option<String>,
    started: Instant,
}

impl Dashboard {
    fn request(&mut self, request: MainRequest, exists: bool) -> Option<MainRequest> {
        if matches!(self.phase, Phase::Building | Phase::Closing) {
            // A focus-only request must not discard a queued navigation.
            if request.path.is_some() || self.pending.is_none() {
                self.pending = Some(request);
            }
            return None;
        }
        self.phase = if exists { Phase::Open } else { Phase::Building };
        Some(request)
    }
}

#[cfg(windows)]
struct WidgetAppearance {
    theme: ThemePref,
    card: Color,
    backdrop: platform::Backdrop,
    surface: Option<Color>,
}

#[cfg(windows)]
impl WidgetAppearance {
    fn new(theme: ThemePref) -> Self {
        Self {
            theme,
            card: platform::widget_card_color(theme),
            backdrop: platform::Backdrop::None,
            surface: None,
        }
    }

    fn set_surface<R: Runtime>(
        &mut self,
        window: &WebviewWindow<R>,
        visible: bool,
    ) -> tauri::Result<()> {
        let color = platform::widget_surface_color(self.backdrop, visible, self.card);
        if self.surface != Some(color) {
            // Tao uses this RGB for WM_ERASEBKGND, and WebView2 uses the full RGBA.
            window.set_background_color(Some(color))?;
            self.surface = Some(color);
        }
        Ok(())
    }

    fn on_native_event<R: Runtime>(
        &mut self,
        window: &WebviewWindow<R>,
        event: platform::BackdropEvent,
    ) {
        use platform::{Backdrop, BackdropEvent};

        let previous = self.backdrop;
        let desired = if event == BackdropEvent::Settings {
            self.card = platform::widget_card_color(self.theme);
            platform::widget_backdrop_choice().0
        } else {
            previous
        };
        let visible = match event {
            BackdropEvent::Show => true,
            BackdropEvent::Hide => false,
            _ => window.is_visible().unwrap_or(false),
        };
        // Cover the erase surface before removing the accent. A hidden widget also keeps this
        // cover until SWP_SHOWWINDOW reasserts the accent.
        if desired == Backdrop::None || !visible {
            let _ = self.set_surface(window, false);
        }
        self.backdrop = platform::refresh_widget_backdrop(window, previous, desired, event);
        let _ = self.set_surface(window, visible);
        if self.backdrop != previous {
            let _ = window.eval(backdrop_script(self.backdrop.name(), false));
        }
    }
}

type VisibilityReply = tokio::sync::oneshot::Sender<CommandResult<()>>;

struct VisibilitySave {
    version: u64,
    enabled: bool,
    reply: Option<VisibilityReply>,
}

struct VisibilityChange {
    version: u64,
    previous: bool,
    pending: Option<bool>,
}

impl Widget {
    // A tray launch defers the saved widget until the first dashboard open.
    // An explicit toggle (even one still being persisted) takes precedence.
    fn resume_saved_widget(&mut self) -> bool {
        if self.wanted || !self.prefs.enabled || self.pending_enabled.is_some() {
            return false;
        }
        self.wanted = true;
        self.fullscreen = self.prefs.hide_on_fullscreen && platform::fullscreen();
        true
    }

    fn begin_visibility(&mut self, visible: bool) -> VisibilityChange {
        self.visibility_version = self.visibility_version.wrapping_add(1);
        VisibilityChange {
            version: self.visibility_version,
            previous: std::mem::replace(&mut self.wanted, visible),
            pending: self.pending_enabled.replace(visible),
        }
    }

    fn finish_visibility(
        &mut self,
        change: &VisibilityChange,
        success: bool,
        reply: Option<VisibilityReply>,
    ) -> CommandResult<()> {
        if self.visibility_version != change.version {
            return Err("Widget visibility changed again".into());
        }
        if success {
            self.visibility_save = Some(VisibilitySave {
                version: change.version,
                enabled: self.wanted,
                reply,
            });
        } else {
            // The failed change was never queued. A previous save (possibly
            // already in flight) must still be able to clear its pending flag.
            self.visibility_version = self.visibility_version.wrapping_sub(1);
            self.pending_enabled = change.pending;
            self.wanted = change.previous;
        }
        Ok(())
    }

    fn revert_visibility(&mut self, version: u64, persisted: Option<bool>) -> bool {
        if self.visibility_version != version {
            return false;
        }
        self.pending_enabled = None;
        self.wanted = persisted.unwrap_or(self.prefs.enabled);
        true
    }
}

struct Widget {
    prefs: WidgetSettings,
    theme: ThemePref,
    wanted: bool,
    phase: Phase,
    generation: u32,
    visible: bool,
    pending_enabled: Option<bool>,
    visibility_version: u64,
    visibility_save: Option<VisibilitySave>,
    build_failed: bool,
    #[cfg(windows)]
    appearance: Option<Arc<Mutex<WidgetAppearance>>>,
    #[cfg(windows)]
    corners: Option<Arc<platform::WidgetCorners>>,
    readiness: WidgetReadiness,
    fullscreen: bool,
    ignores_cursor: Option<bool>,
    #[cfg(windows)]
    memory_low: Option<bool>,
    shortcut: Option<Shortcut>,
    shortcut_text: Option<String>,
    shortcut_pressed: bool,
    autostart: Option<bool>,
    desktop: DesktopStatus,
}

#[derive(PartialEq, Eq)]
enum WidgetReadiness {
    WaitingForPage,
    #[cfg(windows)]
    WaitingForFrame(Instant),
    Ready,
}

enum WidgetReadySignal {
    Frame,
    #[cfg(windows)]
    Fallback(Instant),
    #[cfg(target_os = "macos")]
    PageLoad,
}

impl WidgetReadiness {
    #[cfg(windows)]
    fn page_started(&mut self) {
        if matches!(self, Self::WaitingForFrame(_)) {
            *self = Self::WaitingForPage;
        }
    }

    #[cfg(windows)]
    fn arm_fallback(&mut self, deadline: Instant) -> bool {
        if *self == Self::Ready {
            return false;
        }
        *self = Self::WaitingForFrame(deadline);
        true
    }

    fn open(&mut self, signal: WidgetReadySignal) -> Option<&'static str> {
        let path = match (&*self, signal) {
            #[cfg(windows)]
            (Self::WaitingForFrame(_), WidgetReadySignal::Frame) => "frame",
            #[cfg(windows)]
            (Self::WaitingForFrame(armed), WidgetReadySignal::Fallback(deadline))
                if *armed == deadline =>
            {
                "fallback"
            }
            #[cfg(not(windows))]
            (Self::WaitingForPage, WidgetReadySignal::Frame) => "frame",
            #[cfg(target_os = "macos")]
            (Self::WaitingForPage, WidgetReadySignal::PageLoad) => "page load",
            _ => return None,
        };
        *self = Self::Ready;
        Some(path)
    }
}

pub(crate) fn update_line<R: Runtime>(app: &AppHandle<R>, label: Option<&str>) {
    let Some(tray) = app.try_state::<TrayMenu<R>>() else {
        return;
    };
    if let Some(old) = tray.menu.get("updates") {
        let _ = tray.menu.remove(&old);
    }
    if let Some(text) = label {
        if let Ok(item) = MenuItem::with_id(app, "updates", text, true, None::<&str>) {
            // Below "Open Tokencup", which follows the usage line where there is one.
            let _ = tray
                .menu
                .insert(&item, 1 + usize::from(tray.usage.is_some()));
        }
    }
}

struct TrayMenu<R: Runtime> {
    menu: Menu<R>,
    visibility: MenuItem<R>,
    click_through: CheckMenuItem<R>,
    /// Linux only: today's cost as the first, disabled menu line. Many Linux trays show
    /// no title next to the icon and none shows a tooltip, but all show the menu.
    usage: Option<MenuItem<R>>,
}

#[derive(Clone, Default, Deserialize, PartialEq, Serialize)]
struct SavedPositions {
    last_monitor: Option<String>,
    offsets: BTreeMap<String, [f64; 2]>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Serialize)]
struct DashboardBounds {
    position: PhysicalPosition<i32>,
    size: LogicalSize<f64>,
}

#[derive(Default)]
struct Positions {
    widget: SavedPositions,
    widget_due: Option<Instant>,
    dashboard: Option<DashboardBounds>,
    dashboard_due: Option<Instant>,
}

fn size(prefs: WidgetSize) -> LogicalSize<u32> {
    match prefs {
        WidgetSize::Compact => LogicalSize::new(240, 80),
        WidgetSize::Regular => LogicalSize::new(320, 168),
        WidgetSize::Expanded => LogicalSize::new(380, 360),
    }
}

fn clamp_position(
    position: PhysicalPosition<i32>,
    origin: PhysicalPosition<i32>,
    area: PhysicalSize<u32>,
    window: PhysicalSize<u32>,
) -> PhysicalPosition<i32> {
    let far_x = origin
        .x
        .saturating_add(area.width.saturating_sub(window.width).min(i32::MAX as u32) as i32);
    let far_y = origin.y.saturating_add(
        area.height
            .saturating_sub(window.height)
            .min(i32::MAX as u32) as i32,
    );
    PhysicalPosition::new(
        position.x.clamp(origin.x, far_x),
        position.y.clamp(origin.y, far_y),
    )
}

fn resize_widget<R: Runtime>(window: &WebviewWindow<R>, size: Size) -> tauri::Result<()> {
    let target = window.outer_position().ok().map(|position| {
        window
            .current_monitor()
            .ok()
            .flatten()
            .map_or(position, |monitor| {
                let area = monitor.work_area();
                clamp_position(
                    position,
                    area.position,
                    area.size,
                    size.to_physical(monitor.scale_factor()),
                )
            })
    });
    window.set_size(size)?;
    if let Some(target) = target {
        if window.outer_position()? != target {
            window.set_position(target)?;
        }
    }
    Ok(())
}

#[tauri::command]
pub fn fit_widget<R: Runtime>(window: WebviewWindow<R>, height: f64) -> CommandResult<()> {
    if window.label() != "widget" {
        return Err("Widget is unavailable".into());
    }
    fit_widget_content(&window, height).map_err(|_| "Could not fit the widget".into())
}

fn fit_widget_content<R: Runtime>(window: &WebviewWindow<R>, height: f64) -> tauri::Result<()> {
    if !window.is_visible()? || !height.is_finite() {
        return Ok(());
    }
    let Some(state) = window.try_state::<WindowState>() else {
        return Ok(());
    };
    let Ok(ui) = state.ui.lock() else {
        return Ok(());
    };
    let max_height = f64::from(size(ui.prefs.size).height);
    drop(ui);
    let current = window.inner_size()?;
    let target_height = height.clamp(56.0, max_height);
    let scale = window.scale_factor()?;
    let fitted = LogicalSize::new(0.0, target_height).to_physical::<u32>(scale);
    if current.height != fitted.height {
        resize_widget(
            window,
            PhysicalSize::new(current.width, fitted.height).into(),
        )?;
    }
    Ok(())
}

fn monitor_key(monitor: &Monitor, monitors: &[Monitor]) -> String {
    let name = monitor.name().map_or("Display", String::as_str);
    if monitor.name().is_some()
        && monitors
            .iter()
            .filter(|other| other.name() == monitor.name())
            .count()
            <= 1
    {
        name.to_owned()
    } else {
        format!("{name}@{},{}", monitor.position().x, monitor.position().y)
    }
}

fn restore_position<R: Runtime>(
    window: &WebviewWindow<R>,
    saved: &SavedPositions,
    logical_size: LogicalSize<u32>,
) {
    let monitors = window.available_monitors().unwrap_or_default();
    let target = saved
        .last_monitor
        .as_ref()
        .and_then(|key| {
            monitors
                .iter()
                .find(|monitor| monitor_key(monitor, &monitors) == *key)
                .cloned()
        })
        .or_else(|| window.primary_monitor().ok().flatten())
        .or_else(|| monitors.first().cloned());
    let Some(monitor) = target else { return };
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let widget = logical_size.to_physical::<u32>(scale);
    let [x, y] = saved
        .offsets
        .get(&monitor_key(&monitor, &monitors))
        .copied()
        .unwrap_or_else(|| {
            [
                f64::from(area.size.width.saturating_sub(widget.width)) / scale - 16.0,
                f64::from(area.size.height.saturating_sub(widget.height)) / scale - 16.0,
            ]
        });
    let position = PhysicalPosition::new(
        area.position.x.saturating_add((x * scale).round() as i32),
        area.position.y.saturating_add((y * scale).round() as i32),
    );
    let _ = window.set_position(clamp_position(position, area.position, area.size, widget));
}

pub fn on_window_event<R: Runtime>(window: &Window<R>, event: &WindowEvent) {
    let app = window.app_handle();
    let Some(state) = app.try_state::<WindowState>() else {
        return;
    };
    match (window.label(), event) {
        (MAIN, WindowEvent::CloseRequested { api, .. }) => {
            api.prevent_close();
            if let Some(window) = app.get_webview_window(MAIN) {
                close_main(&window);
            }
        }
        (WIDGET, WindowEvent::CloseRequested { api, .. }) => {
            api.prevent_close();
            let _ = show_widget(app, false);
        }
        (MAIN | WIDGET, WindowEvent::Destroyed) => on_destroyed(app, window.label()),
        (
            MAIN,
            WindowEvent::Moved(_)
            | WindowEvent::Resized(_)
            | WindowEvent::ScaleFactorChanged { .. },
        ) => {
            remember_dashboard_bounds(window, &state);
        }
        (
            WIDGET,
            WindowEvent::Moved(_)
            | WindowEvent::Resized(_)
            | WindowEvent::ScaleFactorChanged { .. },
        ) => {
            remember_widget_position(window, &state);
            #[cfg(windows)]
            if !matches!(event, WindowEvent::Moved(_)) {
                let scale = match event {
                    WindowEvent::ScaleFactorChanged { scale_factor, .. } => Ok(*scale_factor),
                    _ => window.scale_factor(),
                };
                let corners = state.ui.lock().ok().and_then(|ui| ui.corners.clone());
                if let (Some(corners), Ok(hwnd), Ok(scale)) = (corners, window.hwnd(), scale) {
                    corners.apply(hwnd, scale);
                }
            }
        }
        _ => {}
    }
    if matches!(
        event,
        WindowEvent::Destroyed | WindowEvent::Focused(_) | WindowEvent::Resized(_)
    ) {
        update_usage_visibility(app);
        #[cfg(windows)]
        update_memory_targets(app);
    }
    if matches!(event, WindowEvent::Focused(true)) {
        if let Some(state) = app.try_state::<AppState>() {
            let _ = state.sync.send(crate::sync::Request::CheckHistory);
        }
    }
}

fn remember_dashboard_bounds<R: Runtime>(window: &Window<R>, state: &WindowState) {
    if !window.is_visible().unwrap_or(false)
        || window.is_minimized().unwrap_or(true)
        || window.is_maximized().unwrap_or(true)
    {
        return;
    }
    let (Ok(position), Ok(size), Ok(scale)) = (
        window.outer_position(),
        window.inner_size(),
        window.scale_factor(),
    ) else {
        return;
    };
    let bounds = DashboardBounds {
        position,
        size: size.to_logical(scale),
    };
    if let Ok(mut positions) = state.positions.lock() {
        if positions.dashboard != Some(bounds) {
            positions.dashboard = Some(bounds);
            if positions
                .dashboard_due
                .replace(Instant::now() + POSITION_DEBOUNCE)
                .is_none()
            {
                let _ = state.wake.try_send(());
            }
        }
    }
}

fn remember_widget_position<R: Runtime>(window: &Window<R>, state: &WindowState) {
    if !window.is_visible().unwrap_or(false) {
        return;
    }
    let (Ok(position), Ok(Some(monitor))) = (window.outer_position(), window.current_monitor())
    else {
        return;
    };
    let monitors = window.available_monitors().unwrap_or_default();
    let origin = monitor.work_area().position;
    let scale = monitor.scale_factor();
    let key = monitor_key(&monitor, &monitors);
    let offset = [
        (f64::from(position.x) - f64::from(origin.x)) / scale,
        (f64::from(position.y) - f64::from(origin.y)) / scale,
    ];
    if let Ok(mut positions) = state.positions.lock() {
        let saved = &mut positions.widget;
        if saved.last_monitor.as_ref() != Some(&key) || saved.offsets.get(&key) != Some(&offset) {
            saved.last_monitor = Some(key.clone());
            saved.offsets.insert(key, offset);
            if positions
                .widget_due
                .replace(Instant::now() + POSITION_DEBOUNCE)
                .is_none()
            {
                let _ = state.wake.try_send(());
            }
        }
    }
}

fn save_positions(app: &AppHandle, force: bool) {
    let state = app.state::<WindowState>();
    let now = Instant::now();
    let due = |deadline: Option<Instant>| deadline.is_some_and(|due| force || due <= now);
    let (widget, dashboard) = {
        let Ok(positions) = state.positions.lock() else {
            return;
        };
        (
            due(positions.widget_due).then(|| positions.widget.clone()),
            positions.dashboard.filter(|_| due(positions.dashboard_due)),
        )
    };
    if widget.is_none() && dashboard.is_none() {
        return;
    }
    let db = app.state::<AppState>();
    let writer = if force {
        db.lock_writer().ok()
    } else {
        db.writer.try_lock().ok()
    };
    let (widget_saved, dashboard_saved) = if let Some(mut writer) = writer {
        (
            widget
                .as_ref()
                .is_some_and(|snapshot| writer.kv_set(POSITION_KEY, snapshot).is_ok()),
            dashboard
                .as_ref()
                .is_some_and(|bounds| writer.kv_set(DASHBOARD_POSITION_KEY, bounds).is_ok()),
        )
    } else {
        (false, false)
    };
    let retry = Instant::now() + FULLSCREEN_INTERVAL;
    let Ok(mut positions) = state.positions.lock() else {
        return;
    };
    if widget.as_ref() == Some(&positions.widget) {
        positions.widget_due = (!widget_saved).then_some(retry);
    }
    if dashboard.is_some() && dashboard == positions.dashboard {
        positions.dashboard_due = (!dashboard_saved).then_some(retry);
    }
}

pub fn open_main<R: Runtime>(app: &AppHandle<R>) -> CommandResult<()> {
    open_main_at(app, None)
}

pub fn open_main_at<R: Runtime>(app: &AppHandle<R>, path: Option<String>) -> CommandResult<()> {
    let request = MainRequest {
        path: path.map(validate_route).transpose()?,
        started: Instant::now(),
    };
    if let Some(state) = app.try_state::<WindowState>() {
        let request = state
            .dashboard
            .lock()
            .map_err(|_| "Dashboard state unavailable")?
            .request(request, app.get_webview_window(MAIN).is_some());
        request.map_or(Ok(()), |request| open_dashboard(app, &state, request))
    } else {
        // The command-contract fixture already owns a mock dashboard.
        let window = app
            .get_webview_window(MAIN)
            .ok_or("Dashboard window unavailable")?;
        show_main(&window, request.path.as_deref())
    }
}

fn validate_route(path: String) -> CommandResult<String> {
    if path.starts_with('/')
        && !path.starts_with("//")
        && !path
            .bytes()
            .any(|byte| byte == 92 || byte.is_ascii_control())
    {
        Ok(path)
    } else {
        Err("Invalid dashboard route".into())
    }
}

fn open_dashboard<R: Runtime>(
    app: &AppHandle<R>,
    state: &WindowState,
    request: MainRequest,
) -> CommandResult<()> {
    if let Some(window) = app.get_webview_window(MAIN) {
        return show_main(&window, request.path.as_deref());
    }
    let window = build_main(app, state, &request);
    let pending = {
        let mut dashboard = state
            .dashboard
            .lock()
            .map_err(|_| "Dashboard state unavailable")?;
        dashboard.phase = if window.is_ok() {
            Phase::Open
        } else {
            Phase::Absent
        };
        dashboard.pending.take()
    };
    let window = window.map_err(|_| "Could not create the dashboard window")?;
    show_main(
        &window,
        pending.as_ref().and_then(|request| request.path.as_deref()),
    )?;
    let resume = state.ui.lock().is_ok_and(|mut ui| ui.resume_saved_widget());
    if resume && reconcile_widget(app, Instant::now()).is_err() {
        log::warn!("Could not restore the widget after login");
    }
    Ok(())
}

fn build_main<R: Runtime>(
    app: &AppHandle<R>,
    state: &WindowState,
    request: &MainRequest,
) -> tauri::Result<WebviewWindow<R>> {
    let mut config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == MAIN)
        .cloned()
        .ok_or_else(|| tauri::Error::WindowNotFound)?;
    if let Some(route) = &request.path {
        config.url = WebviewUrl::App(route.into());
    }
    let bounds = state
        .positions
        .lock()
        .ok()
        .and_then(|positions| positions.dashboard);
    if let Some(bounds) = bounds {
        config.width = bounds.size.width;
        config.height = bounds.size.height;
    }
    let builder = WebviewWindowBuilder::from_config(app, &config)?
        .data_directory(state.webview_dir.clone())
        .visible(false);
    let window = platform::webview_args(builder).build()?;
    log::info!(
        "Dashboard request to WebView build: {} ms",
        request.started.elapsed().as_millis()
    );
    if let Some(bounds) = bounds {
        let visible_on_monitor =
            window
                .available_monitors()
                .unwrap_or_default()
                .iter()
                .any(|monitor| {
                    let area = monitor.work_area();
                    let x = i64::from(bounds.position.x) - i64::from(area.position.x);
                    let y = i64::from(bounds.position.y) - i64::from(area.position.y);
                    (0..i64::from(area.size.width)).contains(&x)
                        && (0..i64::from(area.size.height)).contains(&y)
                });
        if visible_on_monitor {
            let _ = window.set_position(bounds.position);
        }
    }
    Ok(window)
}

fn show_main<R: Runtime>(window: &WebviewWindow<R>, route: Option<&str>) -> CommandResult<()> {
    if let Some(route) = route {
        navigate_main(window, route)?;
    }
    window
        .show()
        .and_then(|()| window.unminimize())
        .and_then(|()| window.set_focus())
        .map_err(|_| "Could not open the dashboard window")?;
    update_usage_visibility(window.app_handle());
    #[cfg(windows)]
    if window.try_state::<WindowState>().is_some() {
        update_native_window_watch(window.app_handle());
    }
    Ok(())
}

fn navigate_main<R: Runtime>(window: &WebviewWindow<R>, route: &str) -> CommandResult<()> {
    let app = window.app_handle();
    let target = app_document_url(app, route).map_err(|_| "Invalid dashboard route")?;
    if window.url().is_ok_and(|url| {
        url.scheme() == target.scheme()
            && url.host() == target.host()
            && url.port() == target.port()
    }) {
        // Preserve in-app navigation for the mounted router. If it has not subscribed
        // yet, the following evaluation still takes the document to the requested route.
        let _ = app.emit_to(MAIN, NAVIGATE, route);
        let target =
            serde_json::to_string(target.as_str()).map_err(|_| "Invalid dashboard route")?;
        window
            .eval(format!(
                "if (location.href !== {target}) location.assign({target});"
            ))
            .map_err(|_| "Could not navigate the dashboard".into())
    } else {
        window
            .navigate(target)
            .map_err(|_| "Could not navigate the dashboard".into())
    }
}

fn close_main<R: Runtime>(window: &WebviewWindow<R>) {
    let app = window.app_handle();
    let state = app.state::<WindowState>();
    if let Ok(mut dashboard) = state.dashboard.lock() {
        dashboard.phase = Phase::Closing;
    }
    let _ = window.hide();
    if window.destroy().is_err() {
        if let Ok(mut dashboard) = state.dashboard.lock() {
            dashboard.phase = Phase::Open;
        }
        let _ = window.show();
        log::warn!("Could not destroy the dashboard window");
    }
    update_usage_visibility(app);
    #[cfg(any(windows, target_os = "macos"))]
    update_native_window_watch(app);
}

fn on_destroyed<R: Runtime>(app: &AppHandle<R>, label: &str) {
    let state = app.state::<WindowState>();
    if label == MAIN {
        let reopen = state.dashboard.lock().is_ok_and(|mut dashboard| {
            let reopen = dashboard.pending.is_some();
            dashboard.phase = if reopen {
                Phase::Building
            } else {
                Phase::Absent
            };
            #[cfg(windows)]
            {
                dashboard.memory_low = None;
            }
            reopen
        });
        if reopen {
            // Tauri is still purging listeners for the old label inside this callback.
            dispatch(app, move |app| {
                let state = app.state::<WindowState>();
                let pending = state
                    .dashboard
                    .lock()
                    .ok()
                    .and_then(|mut dashboard| dashboard.pending.take());
                if let Some(request) = pending {
                    let _ = open_dashboard(app, &state, request);
                }
            });
        }
    } else {
        let reopen = state.ui.lock().is_ok_and(|mut ui| {
            ui.phase = Phase::Absent;
            ui.visible = false;
            #[cfg(windows)]
            {
                ui.appearance = None;
                ui.corners = None;
            }
            !ui.build_failed && widget_action(&ui) == Some(true)
        });
        let _ = state.wake.try_send(());
        if reopen {
            dispatch(app, |app| {
                let _ = reconcile_widget(app, Instant::now());
            });
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    update_native_window_watch(app);
}

pub fn dispatch<R: Runtime>(app: &AppHandle<R>, f: impl FnOnce(&AppHandle<R>) + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || f(&handle));
    });
}

pub async fn command_on_main<R: Runtime>(
    app: AppHandle<R>,
    run: impl FnOnce(&AppHandle<R>) -> CommandResult<()> + Send + 'static,
) -> CommandResult<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        let _ = tx.send(run(&handle));
    })
    .map_err(|_| "Window event loop unavailable")?;
    rx.await.map_err(|_| "Window event loop unavailable")?
}

pub(super) fn update_usage_visibility<R: Runtime>(app: &AppHandle<R>) {
    if let Some(state) = app.try_state::<AppState>() {
        let windows = app.webview_windows();
        let shown = |window: &tauri::WebviewWindow<R>| {
            window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(false)
        };
        let main_visible = windows.get(MAIN).is_some_and(shown);
        state.wrapped_visibility.set_visible(main_visible);
        state.set_usage_visible(
            main_visible || windows.iter().any(|(label, w)| label != MAIN && shown(w)),
        );
    }
}

fn widget_action(ui: &Widget) -> Option<bool> {
    let should_exist = ui.wanted && !(ui.prefs.hide_on_fullscreen && ui.fullscreen);
    match (&ui.phase, should_exist) {
        (Phase::Absent, true) => Some(true),
        (Phase::Open, false) => Some(false),
        _ => None,
    }
}

fn reconcile_widget<R: Runtime>(app: &AppHandle<R>, started: Instant) -> CommandResult<()> {
    let state = app
        .try_state::<WindowState>()
        .ok_or("Widget is unavailable")?;
    let (action, wanted) = {
        let mut ui = state.ui.lock().map_err(|_| "Widget state unavailable")?;
        let action = widget_action(&ui);
        match action {
            Some(true) => {
                ui.phase = Phase::Building;
                ui.build_failed = false;
                ui.generation = ui.generation.wrapping_add(1);
                ui.readiness = if cfg!(any(windows, target_os = "macos")) {
                    WidgetReadiness::WaitingForPage
                } else {
                    WidgetReadiness::Ready
                };
                ui.ignores_cursor = None;
                #[cfg(windows)]
                {
                    ui.memory_low = None;
                }
            }
            Some(false) => ui.phase = Phase::Closing,
            None => {}
        }
        (action, ui.wanted)
    };
    if let Some(menu) = app.try_state::<TrayMenu<R>>() {
        let _ = menu
            .visibility
            .set_text(if wanted { "Hide widget" } else { "Show widget" });
    }
    if action == Some(true) {
        let result = build_widget(app, &state, started);
        let window = app.get_webview_window(WIDGET);
        {
            let mut ui = state.ui.lock().map_err(|_| "Widget state unavailable")?;
            ui.phase = if window.is_some() {
                Phase::Open
            } else {
                Phase::Absent
            };
        }
        if result.is_err() {
            if let Some(window) = window {
                if let Ok(mut ui) = state.ui.lock() {
                    ui.phase = Phase::Closing;
                    ui.build_failed = true;
                }
                if window.destroy().is_err() {
                    if let Ok(mut ui) = state.ui.lock() {
                        ui.phase = Phase::Open;
                    }
                }
            }
            return Err("Could not create the widget window".into());
        }
        // WebView2 creation can dispatch native events while building.
        if state
            .ui
            .lock()
            .is_ok_and(|ui| widget_action(&ui) == Some(false))
        {
            return reconcile_widget(app, started);
        }
    } else if action == Some(false) {
        if let Some(window) = app.get_webview_window(WIDGET) {
            let _ = window.hide();
            if window.destroy().is_err() {
                if let Ok(mut ui) = state.ui.lock() {
                    ui.phase = Phase::Open;
                }
                let _ = window.show();
                return Err("Could not destroy the widget window".into());
            }
        }
        if let Ok(mut ui) = state.ui.lock() {
            ui.visible = false;
        }
        update_usage_visibility(app);
    }
    let held = if state.ui.lock().is_ok_and(|ui| ui.prefs.click_through) {
        platform::modifiers()
    } else {
        Modifiers::empty()
    };
    refresh_widget(app, held)?;
    let _ = state.wake.try_send(());
    #[cfg(any(windows, target_os = "macos"))]
    update_native_window_watch(app);
    Ok(())
}

fn refresh_widget<R: Runtime>(app: &AppHandle<R>, held: Modifiers) -> CommandResult<()> {
    let state = app.state::<WindowState>();
    let (show, ignored, update_cursor) = {
        let mut ui = state.ui.lock().map_err(|_| "Widget state unavailable")?;
        if ui.phase != Phase::Open {
            return Ok(());
        }
        let modifiers = ui
            .shortcut
            .map_or(Modifiers::empty(), |shortcut| shortcut.mods);
        let ignored = ui.prefs.click_through && (modifiers.is_empty() || !held.contains(modifiers));
        let update_cursor = ui.ignores_cursor != Some(ignored);
        ui.ignores_cursor = Some(ignored);
        (
            ui.wanted && ui.readiness == WidgetReadiness::Ready && !ui.visible,
            ignored,
            update_cursor,
        )
    };
    let Some(window) = app.get_webview_window(WIDGET) else {
        return Ok(());
    };
    if update_cursor {
        window
            .set_ignore_cursor_events(ignored)
            .map_err(|_| "Could not apply widget click-through")?;
    }
    if show {
        window.show().map_err(|_| "Could not show the widget")?;
        if let Ok(mut ui) = state.ui.lock() {
            ui.visible = true;
        }
        update_usage_visibility(app);
        let _ = state.wake.try_send(());
        #[cfg(windows)]
        update_memory_targets(app);
    }
    Ok(())
}

pub async fn widget_command<R: Runtime>(app: AppHandle<R>, visible: bool) -> CommandResult<()> {
    let (reply, saved) = tokio::sync::oneshot::channel();
    command_on_main(app, move |app| request_widget(app, visible, Some(reply))).await?;
    tokio::time::timeout(Duration::from_secs(15), saved)
        .await
        .map_err(|_| "Widget preference is still pending")?
        .map_err(|_| "Widget visibility changed again")?
}

pub fn show_widget<R: Runtime>(app: &AppHandle<R>, visible: bool) -> CommandResult<()> {
    request_widget(app, visible, None)
}

fn request_widget<R: Runtime>(
    app: &AppHandle<R>,
    visible: bool,
    reply: Option<VisibilityReply>,
) -> CommandResult<()> {
    let state = app
        .try_state::<WindowState>()
        .ok_or("Widget is unavailable")?;
    let change = {
        let mut ui = state.ui.lock().map_err(|_| "Widget state unavailable")?;
        let change = ui.begin_visibility(visible);
        if visible && ui.phase == Phase::Absent {
            ui.fullscreen = ui.prefs.hide_on_fullscreen && platform::fullscreen();
        }
        change
    };
    // Native creation may re-enter the event loop. Publish a save only after
    // success and never overwrite a newer request made during this one.
    let result = reconcile_widget(app, Instant::now());
    {
        let mut ui = state.ui.lock().map_err(|_| "Widget state unavailable")?;
        ui.finish_visibility(&change, result.is_ok(), reply)?;
    }
    if result.is_err() && change.previous != visible {
        let _ = reconcile_widget(app, Instant::now());
    }
    let _ = state.wake.try_send(());
    result
}

fn toggle<R: Runtime>(app: &AppHandle<R>) {
    let Some(state) = app.try_state::<WindowState>() else {
        return;
    };
    let visible = state.ui.lock().is_ok_and(|ui| !ui.wanted);
    if show_widget(app, visible).is_err() {
        log::warn!("Could not toggle the widget");
    }
}

/// Register a replacement first. A refused or invalid shortcut leaves the old one active.
fn replace_shortcut(
    old: Option<Shortcut>,
    requested: &str,
    register: impl FnOnce(Shortcut) -> bool,
    unregister: impl Fn(Shortcut) -> bool,
) -> Result<Option<Shortcut>, ()> {
    let next = if requested.trim().is_empty() {
        None
    } else {
        Some(requested.parse::<Shortcut>().map_err(|_| ())?)
    };
    if next == old {
        return Ok(old);
    }
    if next.is_some_and(|key| !register(key)) {
        return Err(());
    }
    if old.is_some_and(|key| !unregister(key)) {
        if let Some(key) = next {
            unregister(key);
        }
        return Err(());
    }
    Ok(next)
}

/// The shortcut plugin grabs keys through X11. In a Wayland session the grab is lost or
/// accepted by XWayland without ever firing for other apps, and the plugin reports success.
fn shortcuts_available(linux: bool, wayland_display: Option<&std::ffi::OsStr>) -> bool {
    !linux || wayland_display.is_none_or(|display| display.is_empty())
}

fn session_shortcuts_available() -> bool {
    shortcuts_available(
        cfg!(target_os = "linux"),
        std::env::var_os("WAYLAND_DISPLAY").as_deref(),
    )
}

fn set_hotkey<R: Runtime>(
    app: &AppHandle<R>,
    old: Option<Shortcut>,
    requested: &str,
) -> Result<Option<Shortcut>, ()> {
    let shortcuts = app.global_shortcut();
    let available = session_shortcuts_available();
    replace_shortcut(
        old,
        requested,
        |next| {
            available
                && shortcuts
                    .on_shortcut(next, |app, shortcut, event| {
                        let handle = app.clone();
                        let shortcut = *shortcut;
                        let _ = app.run_on_main_thread(move || {
                            let Some(state) = handle.try_state::<WindowState>() else {
                                return;
                            };
                            let Ok(mut ui) = state.ui.lock() else { return };
                            if ui.shortcut != Some(shortcut) {
                                return;
                            }
                            let pressed = event.state == ShortcutState::Pressed;
                            let trigger = pressed && !ui.shortcut_pressed;
                            ui.shortcut_pressed = pressed;
                            drop(ui);
                            if trigger {
                                dispatch(&handle, toggle);
                            }
                        });
                    })
                    .is_ok()
        },
        |key| shortcuts.unregister(key).is_ok(),
    )
}

fn record_startup(
    status: &mut DesktopStatus,
    desired: bool,
    applied: bool,
    observed: Option<bool>,
) {
    status.active_startup = observed;
    status.startup_failed = !applied || observed != Some(desired);
}

fn apply_integrations<R: Runtime>(
    app: &AppHandle<R>,
    requested: &str,
    launch: bool,
    retry: bool,
) -> CommandResult<()> {
    let state = app
        .try_state::<WindowState>()
        .ok_or("Desktop unavailable")?;
    let (hotkey_changed, startup_changed, old) = {
        let mut ui = state.ui.lock().map_err(|_| "Desktop unavailable")?;
        let hotkey =
            ui.shortcut_text.as_deref() != Some(requested) || (retry && ui.desktop.hotkey_failed);
        let startup = ui.autostart != Some(launch) || (retry && ui.desktop.startup_failed);
        if hotkey {
            ui.shortcut_text = Some(requested.to_owned());
        }
        ui.autostart = Some(launch);
        (hotkey, startup, ui.shortcut)
    };
    // The platform plugins can re-enter the event loop. Never hold the UI lock here.
    if hotkey_changed {
        let result = set_hotkey(app, old, requested);
        let mut ui = state.ui.lock().map_err(|_| "Desktop unavailable")?;
        ui.desktop.hotkey_failed = result.is_err();
        ui.desktop.hotkey_unsupported = result.is_err() && !session_shortcuts_available();
        if let Ok(key) = result {
            ui.shortcut = key;
            ui.shortcut_pressed = false;
            ui.desktop.active_hotkey = key.map(|_| requested.to_owned());
        } else {
            log::warn!("Could not apply the widget shortcut");
        }
    }
    if startup_changed {
        let autostart = app.autolaunch();
        let result = if launch {
            autostart.enable()
        } else {
            autostart.disable()
        };
        let cleaned = crate::legacy::remove_autostart();
        let observed = autostart.is_enabled().ok();
        let mut ui = state.ui.lock().map_err(|_| "Desktop unavailable")?;
        record_startup(
            &mut ui.desktop,
            launch,
            result.is_ok() && cleaned.is_ok(),
            observed,
        );
        if ui.desktop.startup_failed {
            log::warn!("Could not verify launch-on-startup registration");
        }
    }
    Ok(())
}

pub fn desktop_status<R: Runtime>(app: &AppHandle<R>) -> CommandResult<DesktopStatus> {
    let state = app
        .try_state::<WindowState>()
        .ok_or("Desktop unavailable")?;
    let ui = state.ui.lock().map_err(|_| "Desktop unavailable")?;
    Ok(ui.desktop.clone())
}

pub fn retry_desktop_settings<R: Runtime>(app: &AppHandle<R>) -> CommandResult<()> {
    let state = app
        .try_state::<WindowState>()
        .ok_or("Desktop unavailable")?;
    let (hotkey, launch) = {
        let ui = state.ui.lock().map_err(|_| "Desktop unavailable")?;
        (
            ui.shortcut_text.clone().ok_or("Desktop unavailable")?,
            ui.autostart.ok_or("Desktop unavailable")?,
        )
    };
    apply_integrations(app, &hotkey, launch, true)?;
    let _ = state.wake.try_send(());
    Ok(())
}

pub fn apply_settings<R: Runtime>(app: &AppHandle<R>, settings: &AppSettings) {
    let state = app.state::<WindowState>();
    let Ok(mut ui) = state.ui.lock() else { return };
    let started = Instant::now();
    let resized = ui.prefs.size != settings.widget.size;
    let top_changed = ui.prefs.always_on_top != settings.widget.always_on_top;
    let opacity_changed = ui.prefs.opacity != settings.widget.opacity;
    if let Some(pending) = ui.pending_enabled {
        if pending == settings.widget.enabled {
            ui.pending_enabled = None;
        }
    } else if ui.prefs.enabled != settings.widget.enabled {
        ui.wanted = settings.widget.enabled;
    }
    if ui.wanted
        && (!ui.prefs.hide_on_fullscreen || ui.phase == Phase::Absent)
        && settings.widget.hide_on_fullscreen
    {
        ui.fullscreen = platform::fullscreen();
    }
    if !settings.widget.hide_on_fullscreen {
        ui.fullscreen = false;
    }
    ui.prefs = settings.widget.clone();
    ui.theme = settings.theme;
    #[cfg(windows)]
    let appearance = ui.appearance.clone();
    drop(ui);

    if let Some(window) = app.get_webview_window(WIDGET) {
        if opacity_changed {
            let _ = window.eval(widget_opacity_script(settings.widget.opacity));
        }
        #[cfg(windows)]
        if let Some(appearance) = appearance {
            if let Ok(mut appearance) = appearance.try_lock() {
                if appearance.theme != settings.theme {
                    appearance.theme = settings.theme;
                    appearance.card = platform::widget_card_color(settings.theme);
                    let _ = appearance.set_surface(&window, window.is_visible().unwrap_or(false));
                }
            }
        }
        if resized {
            let _ = resize_widget(&window, size(settings.widget.size).into());
        }
        if top_changed {
            let _ = window.set_always_on_top(settings.widget.always_on_top);
        }
    }
    if apply_integrations(
        app,
        &settings.widget_hotkey,
        settings.launch_on_startup,
        false,
    )
    .is_err()
    {
        log::warn!("Desktop settings unavailable");
    }
    let theme = match settings.theme {
        ThemePref::System => None,
        ThemePref::Light => Some(Theme::Light),
        ThemePref::Dark => Some(Theme::Dark),
    };
    app.set_theme(theme);
    if let Some(menu) = app.try_state::<TrayMenu<R>>() {
        let _ = menu
            .click_through
            .set_checked(settings.widget.click_through);
    }
    if reconcile_widget(app, started).is_err() {
        log::warn!("Could not apply widget settings");
    }
}

#[cfg(windows)]
fn build_prepared_widget<W, C, E>(
    build: impl FnOnce(bool) -> Result<W, E>,
    prepare_frame: impl FnOnce(&W) -> Result<C, E>,
) -> Result<(W, C), E> {
    let widget = build(false)?;
    let corners = prepare_frame(&widget)?;
    Ok((widget, corners))
}

#[cfg(any(windows, target_os = "macos"))]
const BACKDROP_PARAM: &str = "tokencupBackdrop";

fn app_document_url<R: Runtime>(
    app: &AppHandle<R>,
    path: &str,
) -> Result<tauri::Url, Box<dyn std::error::Error>> {
    use tauri::utils::config::FrontendDist;

    let build = &app.config().build;
    let base = if tauri::is_dev() {
        build.dev_url.as_ref()
    } else if let Some(FrontendDist::Url(url)) = &build.frontend_dist {
        Some(url)
    } else {
        None
    };
    if let Some(base) = base {
        return Ok(base.join(path)?);
    }
    // Wry maps Tauri's bundled asset protocol to an HTTP origin on Windows.
    let uri = if cfg!(windows) {
        "http://tauri.localhost/"
    } else {
        "tauri://localhost/"
    };
    Ok(tauri::Url::parse(uri)?.join(path)?)
}

#[cfg(any(windows, target_os = "macos"))]
fn backdrop_script(value: &str, initialization: bool) -> String {
    let value = if initialization {
        format!("url.searchParams.get('{BACKDROP_PARAM}') || '{value}'")
    } else {
        format!("'{value}'")
    };
    format!(
        "(() => {{
            if (location.pathname !== '/widget') return;
            const url = new URL(location.href);
            const value = {value};
            const apply = () => {{ document.documentElement.dataset.backdrop = value; }};
            if (document.documentElement) apply();
            else {{
                const pending = new MutationObserver(() => {{
                    if (document.documentElement) {{ pending.disconnect(); apply(); }}
                }});
                pending.observe(document, {{ childList: true }});
            }}
            if (url.searchParams.get('{BACKDROP_PARAM}') !== value) {{
                url.searchParams.set('{BACKDROP_PARAM}', value);
                history.replaceState(history.state, '', url);
            }}
        }})();"
    )
}

fn widget_opacity_script(opacity: f64) -> String {
    let opacity = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        0.92
    };
    // The existing --wo property fades the card surface without fading its contents.
    // Seed it before React's settings read can complete, and update it with settings.
    format!(
        "(() => {{
            if (location.pathname !== '/widget') return;
            const apply = () => {{
                let style = document.getElementById('tokencup-widget-opacity');
                if (!style) {{
                    style = document.createElement('style');
                    style.id = 'tokencup-widget-opacity';
                    document.documentElement.append(style);
                }}
                style.textContent = '.widget-window {{ --wo: {opacity} !important; }}';
            }};
            if (document.documentElement) apply();
            else {{
                const ready = new MutationObserver(() => {{
                    if (document.documentElement) {{ ready.disconnect(); apply(); }}
                }});
                ready.observe(document, {{ childList: true }});
            }}
        }})();"
    )
}

fn show_widget_when_ready<R: Runtime>(
    app: &AppHandle<R>,
    generation: u32,
    signal: WidgetReadySignal,
) {
    let Some(state) = app.try_state::<WindowState>() else {
        return;
    };
    let path = state.ui.lock().ok().and_then(|mut ui| {
        if ui.generation != generation || !matches!(ui.phase, Phase::Building | Phase::Open) {
            return None;
        }
        ui.readiness.open(signal)
    });
    if let Some(path) = path {
        log::debug!("Widget show gate opened by {path}");
        let _ = reconcile_widget(app, Instant::now());
    }
}

// This command is called by the Windows widget's injected page-load script.
#[tauri::command]
pub fn widget_frame_ready<R: Runtime>(
    window: WebviewWindow<R>,
    generation: u32,
) -> CommandResult<()> {
    if window.label() != WIDGET || !window.url().is_ok_and(|url| url.path() == "/widget") {
        return Err("Widget document unavailable".into());
    }
    show_widget_when_ready(window.app_handle(), generation, WidgetReadySignal::Frame);
    Ok(())
}

#[cfg(windows)]
fn on_widget_page_load<R: Runtime>(
    window: &WebviewWindow<R>,
    appearance: &Mutex<WidgetAppearance>,
    generation: u32,
    event: PageLoadEvent,
) {
    let app = window.app_handle();
    let Some(state) = app.try_state::<WindowState>() else {
        return;
    };
    let Ok(mut ui) = state.ui.lock() else { return };
    if ui.generation != generation || !matches!(ui.phase, Phase::Building | Phase::Open) {
        return;
    }
    match event {
        PageLoadEvent::Started => ui.readiness.page_started(),
        PageLoadEvent::Finished => {
            let deadline = Instant::now() + WIDGET_FRAME_TIMEOUT;
            let armed = ui.readiness.arm_fallback(deadline);
            drop(ui);

            if let Ok(appearance) = appearance.try_lock() {
                let _ = window.eval(backdrop_script(appearance.backdrop.name(), false));
            }
            if armed {
                // Animation frame callbacks run before paint. The second follows one rendering
                // opportunity, but WebView2 may suspend both while the widget is hidden.
                let _ = window.eval(format!(
                    "if (location.pathname === '/widget') {{
                        requestAnimationFrame(() => requestAnimationFrame(() => {{
                            void window.__TAURI_INTERNALS__.invoke('widget_frame_ready', {{ generation: {generation} }});
                        }}));
                    }}"
                ));
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep_until(deadline.into()).await;
                    let handle = app.clone();
                    let _ = app.run_on_main_thread(move || {
                        show_widget_when_ready(
                            &handle,
                            generation,
                            WidgetReadySignal::Fallback(deadline),
                        );
                    });
                });
            }
        }
    }
}

pub fn setup(
    app: &AppHandle,
    settings: &AppSettings,
    data_dir: &std::path::Path,
    launch: LaunchMode,
) -> Result<Receiver<()>, Box<dyn std::error::Error>> {
    let positions = {
        let state = app.state::<AppState>();
        let writer = state.lock_writer()?;
        Positions {
            widget: writer
                .kv_get(POSITION_KEY)
                .ok()
                .flatten()
                .unwrap_or_default(),
            dashboard: writer.kv_get(DASHBOARD_POSITION_KEY).ok().flatten(),
            ..Positions::default()
        }
    };
    let (wake, receiver) = mpsc::sync_channel(1);
    app.manage(WindowState {
        ui: Mutex::new(initial_widget(settings, launch)),
        dashboard: Mutex::default(),
        positions: Mutex::new(positions),
        webview_dir: data_dir.join("webview"),
        wake,
        #[cfg(any(windows, target_os = "macos"))]
        native_pending: Default::default(),
    });
    setup_tray(app)?;
    crate::updates::start(app, settings)?;
    if launch == LaunchMode::Dashboard {
        open_main(app)?;
    }
    apply_settings(app, settings);
    Ok(receiver)
}

fn initial_widget(settings: &AppSettings, launch: LaunchMode) -> Widget {
    Widget {
        prefs: settings.widget.clone(),
        theme: settings.theme,
        wanted: launch == LaunchMode::Dashboard && settings.widget.enabled,
        phase: Phase::Absent,
        generation: 0,
        visible: false,
        pending_enabled: None,
        visibility_version: 0,
        visibility_save: None,
        build_failed: false,
        #[cfg(windows)]
        appearance: None,
        #[cfg(windows)]
        corners: None,
        readiness: WidgetReadiness::WaitingForPage,
        fullscreen: false,
        ignores_cursor: None,
        #[cfg(windows)]
        memory_low: None,
        shortcut: None,
        shortcut_text: None,
        shortcut_pressed: false,
        autostart: None,
        desktop: DesktopStatus::default(),
    }
}

fn build_widget<R: Runtime>(
    app: &AppHandle<R>,
    state: &WindowState,
    started: Instant,
) -> Result<(), Box<dyn std::error::Error>> {
    let (prefs, _theme, _generation) = {
        let ui = state.ui.lock().map_err(|_| "Widget state unavailable")?;
        (ui.prefs.clone(), ui.theme, ui.generation)
    };
    let saved = state
        .positions
        .lock()
        .map_err(|_| "Widget position unavailable")?
        .widget
        .clone();
    let widget_size = size(prefs.size);
    let title = if cfg!(windows) { "" } else { "Tokencup widget" };
    // Keep the real document off the renderer until the hidden native window has an effect.
    #[cfg(any(windows, target_os = "macos"))]
    let initial_url = WebviewUrl::External(tauri::Url::parse("about:blank")?);
    #[cfg(not(any(windows, target_os = "macos")))]
    let initial_url = WebviewUrl::App("/widget".into());
    let builder = WebviewWindowBuilder::new(app, WIDGET, initial_url)
        .data_directory(state.webview_dir.clone())
        .always_on_top(prefs.always_on_top)
        .title(title)
        .inner_size(f64::from(widget_size.width), f64::from(widget_size.height))
        .transparent(true)
        .decorations(false)
        .shadow(false)
        .skip_taskbar(true)
        .resizable(false)
        .focused(false)
        .focusable(false)
        .visible_on_all_workspaces(true)
        .initialization_script(widget_opacity_script(prefs.opacity));
    let builder = platform::webview_args(builder);
    #[cfg(windows)]
    let (builder, appearance, desired, reason) = {
        let (desired, reason) = platform::widget_backdrop_choice();
        let initial = WidgetAppearance::new(_theme);
        let card = initial.card;
        let appearance = Arc::new(Mutex::new(initial));
        let page_appearance = Arc::clone(&appearance);
        let builder = builder
            .background_color(card)
            .initialization_script(backdrop_script(desired.name(), true))
            .on_page_load(move |window, payload| {
                if payload.url().path() == "/widget" {
                    on_widget_page_load(&window, &page_appearance, _generation, payload.event());
                }
            });
        (builder, appearance, desired, reason)
    };
    #[cfg(target_os = "macos")]
    let (builder, backdrop, desired, reason) = {
        use tauri::webview::PageLoadEvent;

        let (desired, reason) = platform::widget_backdrop_choice();
        let backdrop = Arc::new(Mutex::new(platform::Backdrop::None));
        let page_backdrop = Arc::clone(&backdrop);
        let builder = builder
            .initialization_script(backdrop_script(desired.name(), true))
            .on_page_load(move |window, payload| {
                if payload.event() == PageLoadEvent::Finished && payload.url().path() == "/widget" {
                    if let Ok(active) = page_backdrop.try_lock() {
                        let _ = window.eval(backdrop_script(active.name(), false));
                    }
                    show_widget_when_ready(
                        window.app_handle(),
                        _generation,
                        WidgetReadySignal::PageLoad,
                    );
                }
            });
        (builder, backdrop, desired, reason)
    };
    let build = |visible| {
        let widget = builder.visible(visible).build()?;
        log::info!(
            "Widget request to WebView build: {} ms",
            started.elapsed().as_millis()
        );
        Ok::<_, tauri::Error>(widget)
    };
    #[cfg(windows)]
    let (widget, corners) = build_prepared_widget(build, |widget| {
        let window = widget.clone();
        let appearance = Arc::clone(&appearance);
        Ok::<_, tauri::Error>(platform::WidgetCorners::prepare_hidden(
            widget.hwnd()?,
            move |event| {
                if let Ok(mut appearance) = appearance.try_lock() {
                    appearance.on_native_event(&window, event);
                }
            },
        ))
    })?;
    #[cfg(not(windows))]
    let widget = build(false)?;
    #[cfg(any(windows, target_os = "macos"))]
    let widget_document = {
        let active = {
            #[cfg(windows)]
            {
                let mut appearance = appearance
                    .lock()
                    .map_err(|_| "Widget backdrop unavailable")?;
                // Wry initially gives transparency priority over the builder's webview fill.
                // Set the opaque fill before navigating, while the native window is still hidden.
                appearance.set_surface(&widget, false)?;
                if corners.observes_backdrop_events {
                    appearance.backdrop =
                        platform::change_widget_backdrop(&widget, appearance.backdrop, desired);
                }
                appearance.backdrop
            }
            #[cfg(target_os = "macos")]
            {
                let mut active = backdrop.lock().map_err(|_| "Widget backdrop unavailable")?;
                *active = platform::apply_widget_backdrop(&widget, *active, desired);
                *active
            }
        };
        let reason = if active == platform::Backdrop::None && active != desired {
            "native effect unavailable"
        } else {
            reason
        };
        log::info!("Widget backdrop: {} ({reason})", active.name());
        let mut url = app_document_url(app, "/widget")?;
        url.query_pairs_mut()
            .append_pair(BACKDROP_PARAM, active.name());
        url
    };
    restore_position(&widget, &saved, widget_size);
    #[cfg(windows)]
    {
        if let (Ok(hwnd), Ok(scale)) = (widget.hwnd(), widget.scale_factor()) {
            corners.apply(hwnd, scale);
        }
        let mut ui = state.ui.lock().map_err(|_| "Widget state unavailable")?;
        ui.corners = Some(Arc::new(corners));
        ui.appearance = Some(appearance);
    }
    #[cfg(any(windows, target_os = "macos"))]
    widget.navigate(widget_document)?;
    Ok(())
}

fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Tokencup", true, None::<&str>)?;
    let visibility = MenuItem::with_id(app, "widget", "Show widget", true, None::<&str>)?;
    let click_through = CheckMenuItem::with_id(
        app,
        "click-through",
        "Click-through",
        true,
        false,
        None::<&str>,
    )?;
    let sync = MenuItem::with_id(app, "sync", "Sync now", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let usage = if cfg!(target_os = "linux") {
        Some(MenuItem::with_id(
            app,
            "usage",
            "Today",
            false,
            None::<&str>,
        )?)
    } else {
        None
    };
    let mut items: Vec<&dyn tauri::menu::IsMenuItem<tauri::Wry>> = Vec::new();
    if let Some(usage) = &usage {
        items.push(usage);
    }
    items.extend([
        &open as &dyn tauri::menu::IsMenuItem<tauri::Wry>,
        &visibility,
        &click_through,
        &sync,
        &separator,
        &quit,
    ]);
    let menu = Menu::with_items(app, &items)?;
    let mut tray = TrayIconBuilder::with_id(TRAY)
        .menu(&menu)
        .tooltip("Tokencup")
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => dispatch(app, |app| {
                let _ = open_main(app);
            }),
            "updates" => dispatch(app, |app| {
                let _ = open_main_at(app, Some("/settings#updates".into()));
            }),
            "widget" => dispatch(app, toggle),
            "click-through" => {
                let app = app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    if update_settings(&app, |settings| {
                        settings.widget.click_through = !settings.widget.click_through
                    })
                    .is_err()
                    {
                        log::warn!("Could not save the widget click-through setting");
                    }
                });
            }
            "sync" => {
                let _ = app.state::<AppState>().sync.send(sync::Request::Full(None));
            }
            "quit" => {
                let app = app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    save_positions(&app, true);
                    app.exit(0);
                });
            }
            id if id.starts_with("wm-") => on_widget_menu(app, &event),
            _ => {}
        })
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                dispatch(tray.app_handle(), |app| {
                    let _ = open_main(app);
                });
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    app.manage(TrayMenu {
        menu,
        visibility,
        click_through,
        usage,
    });
    Ok(())
}

pub fn tray_text(cost: f64, quota: Option<&TightestQuota>) -> String {
    if let Some(quota) = quota {
        format!(
            "${cost:.2} · {} {}%",
            quota.label,
            remaining_percent(quota.used_percent)
        )
    } else {
        format!("${cost:.2}")
    }
}

/// Called only when the text changed. macOS shows it next to the icon. Linux shows it there
/// on desktops whose tray supports a label (KDE, GNOME's AppIndicator extension), and
/// always as the first menu line. Windows shows it as the tooltip.
pub fn set_tray_text(app: &AppHandle, text: &str) {
    if let Some(tray) = app.tray_by_id(TRAY) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let _ = tray.set_title(Some(text));
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let _ = tray.set_tooltip(Some(text));
    }
    if let Some(menu) = app.try_state::<TrayMenu<tauri::Wry>>() {
        if let Some(usage) = &menu.usage {
            let _ = usage.set_text(usage_line(text));
        }
    }
}

fn usage_line(text: &str) -> String {
    format!("Today {text}")
}

fn poll_cadence(ui: &Widget) -> (bool, bool) {
    // Other platforms have constant modifiers() and fullscreen() stubs.
    let shown = cfg!(any(windows, target_os = "macos")) && ui.phase == Phase::Open && ui.visible;
    (
        shown
            && ui.prefs.click_through
            && ui
                .shortcut
                .is_some_and(|shortcut| !shortcut.mods.is_empty()),
        shown && ui.prefs.hide_on_fullscreen,
    )
}

fn wait_for_work(receiver: &Receiver<()>, deadline: Option<Instant>) -> bool {
    match deadline {
        Some(deadline) => !matches!(
            receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ),
        None => receiver.recv().is_ok(),
    }
}

pub(crate) fn stop_poll<R: Runtime>(app: &AppHandle<R>) {
    if let Some(state) = app.try_state::<WindowState>() {
        let _ = state.wake.try_send(());
    }
}

pub fn poll(app: AppHandle, receiver: Receiver<()>) {
    let state = app.state::<WindowState>();
    let mut last_modifiers = None;
    let mut next_modifier = None;
    let mut next_fullscreen = None;
    loop {
        if app
            .state::<AppState>()
            .metrics_stopped
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        let cpu = crate::cpu::measure("widget_poll");
        let (click_through, fullscreen, generation, enabled) = {
            let Ok(mut ui) = state.ui.lock() else { return };
            let (click_through, fullscreen) = poll_cadence(&ui);
            let enabled = ui.visibility_save.take();
            (click_through, fullscreen, ui.generation, enabled)
        };
        if let Some(enabled) = enabled {
            persist_widget_enabled(&app, &state, enabled);
        }
        let now = Instant::now();
        let position_due = || {
            state.positions.lock().ok().and_then(|positions| {
                positions
                    .widget_due
                    .into_iter()
                    .chain(positions.dashboard_due)
                    .min()
            })
        };
        if position_due().is_some_and(|due| due <= now) {
            save_positions(&app, false);
        }
        if click_through {
            next_modifier.get_or_insert(now);
        } else {
            next_modifier = None;
            last_modifiers = None;
        }
        if fullscreen {
            next_fullscreen.get_or_insert(now + FULLSCREEN_INTERVAL);
        } else {
            next_fullscreen = None;
        }
        let mut modifiers = None;
        if next_modifier.is_some_and(|due| due <= now) {
            let held = platform::modifiers();
            if last_modifiers != Some(held) {
                last_modifiers = Some(held);
                modifiers = Some(held);
            }
            next_modifier = Some(now + MODIFIER_INTERVAL);
        }
        let check_fullscreen = next_fullscreen.is_some_and(|due| due <= now);
        if check_fullscreen {
            next_fullscreen = Some(now + FULLSCREEN_INTERVAL);
        }
        if check_fullscreen || modifiers.is_some() {
            let handle = app.clone();
            if app
                .run_on_main_thread(move || {
                    let _cpu = crate::cpu::measure("widget_window_work");
                    let state = handle.state::<WindowState>();
                    let (mut rebuild, mut cursor) = (false, None);
                    if let Ok(mut ui) = state.ui.lock() {
                        if ui.generation == generation {
                            let (click_through, fullscreen) = poll_cadence(&ui);
                            if check_fullscreen && fullscreen && platform::fullscreen() {
                                ui.fullscreen = true;
                                rebuild = true;
                            }
                            cursor = modifiers.filter(|_| click_through);
                        }
                    }
                    if rebuild {
                        let _ = reconcile_widget(&handle, Instant::now());
                    } else if let Some(held) = cursor {
                        let _ = refresh_widget(&handle, held);
                    }
                })
                .is_err()
            {
                return;
            }
        }
        let deadline = [next_modifier, next_fullscreen, position_due()]
            .into_iter()
            .flatten()
            .min();
        drop(cpu);
        if !wait_for_work(&receiver, deadline) {
            return;
        }
    }
}

fn persist_widget_enabled(app: &AppHandle, state: &WindowState, request: VisibilitySave) {
    let VisibilitySave {
        enabled,
        version,
        reply,
    } = request;
    let db = app.state::<AppState>();
    let current = crate::state::read_ctx(&db.db, |ctx| Ok(ctx.settings.widget.enabled));
    let result = if current.as_ref().is_ok_and(|current| *current == enabled) {
        if let Ok(mut ui) = state.ui.lock() {
            if ui.visibility_version == version {
                ui.pending_enabled = None;
            }
        }
        Ok(())
    } else {
        update_settings(app, |settings| settings.widget.enabled = enabled).map(|_| ())
    };
    if result.is_err() {
        log::warn!("Could not save the widget visibility");
        dispatch(app, move |app| {
            let state = app.state::<WindowState>();
            let Ok(mut ui) = state.ui.lock() else { return };
            if !ui.revert_visibility(version, current.ok()) {
                return;
            }
            drop(ui);
            let _ = reconcile_widget(app, Instant::now());
        });
    }
    if let Some(reply) = reply {
        let _ = reply.send(result);
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn update_native_window_watch<R: Runtime>(app: &AppHandle<R>) {
    use std::sync::atomic::Ordering;
    let state = app.state::<WindowState>();
    let waiting = state
        .ui
        .lock()
        .is_ok_and(|ui| ui.wanted && ui.prefs.hide_on_fullscreen && ui.fullscreen);
    #[cfg(windows)]
    let waiting = waiting
        || app.get_webview_window(MAIN).is_some()
        || app.get_webview_window(WIDGET).is_some();
    if waiting {
        let app = app.clone();
        platform::watch_window_changes(true, move || {
            let state = app.state::<WindowState>();
            if state.native_pending.swap(true, Ordering::Relaxed) {
                return;
            }
            dispatch(&app, |app| {
                let state = app.state::<WindowState>();
                state.native_pending.store(false, Ordering::Relaxed);
                let restore = state.ui.lock().is_ok_and(|mut ui| {
                    if ui.wanted
                        && ui.prefs.hide_on_fullscreen
                        && ui.fullscreen
                        && !platform::fullscreen()
                    {
                        ui.fullscreen = false;
                        true
                    } else {
                        false
                    }
                });
                if restore {
                    let _ = reconcile_widget(app, Instant::now());
                }
                #[cfg(windows)]
                update_memory_targets(app);
            });
        });
    } else {
        platform::watch_window_changes(false, || {});
    }
    #[cfg(windows)]
    update_memory_targets(app);
}

#[cfg(windows)]
fn update_memory_targets<R: Runtime>(app: &AppHandle<R>) {
    let state = app.state::<WindowState>();
    for label in [MAIN, WIDGET] {
        let Some(window) = app.get_webview_window(label) else {
            continue;
        };
        let low = !window.is_visible().unwrap_or(false)
            || window.is_minimized().unwrap_or(false)
            || window.hwnd().is_ok_and(platform::is_occluded);
        let changed = if label == MAIN {
            state
                .dashboard
                .lock()
                .is_ok_and(|mut dashboard| dashboard.memory_low.replace(low) != Some(low))
        } else {
            state
                .ui
                .lock()
                .is_ok_and(|mut ui| ui.memory_low.replace(low) != Some(low))
        };
        if changed {
            platform::webview_memory_target(&window, low);
        }
    }
}

/// Native right-click menu for the widget (`show_widget_menu`). A page-drawn
/// menu cannot extend past the tiny widget window, so this one is native.
pub fn show_widget_menu<R: Runtime>(app: &AppHandle<R>) -> CommandResult<()> {
    let window = app
        .get_webview_window("widget")
        .ok_or("Widget window unavailable")?;
    let settings = {
        let state = app.state::<AppState>();
        crate::state::read_ctx(&state.db, |ctx| Ok(ctx.settings.clone()))?
    };
    let menu = widget_menu(app, &settings).map_err(|_| "Could not build the widget menu")?;
    window
        .popup_menu(&menu)
        .map_err(|_| "Could not open the widget menu".into())
}

fn widget_menu<R: Runtime>(app: &AppHandle<R>, settings: &AppSettings) -> tauri::Result<Menu<R>> {
    let zh = settings.language.starts_with("zh");
    let t = |zh_text: &'static str, en_text: &'static str| if zh { zh_text } else { en_text };
    let prefs = &settings.widget;
    let size_item = |id: &str, label: &str, size: WidgetSize| {
        CheckMenuItem::with_id(app, id, label, true, prefs.size == size, None::<&str>)
    };
    let sizes = Submenu::with_items(
        app,
        t("尺寸", "Size"),
        true,
        &[
            &size_item("wm-size-compact", t("紧凑", "Compact"), WidgetSize::Compact)?,
            &size_item("wm-size-regular", t("标准", "Regular"), WidgetSize::Regular)?,
            &size_item("wm-size-large", t("大", "Large"), WidgetSize::Expanded)?,
        ],
    )?;
    let check = |id: &str, label: &str, on: bool| {
        CheckMenuItem::with_id(app, id, label, true, on, None::<&str>)
    };
    let variant = prefs.variant.unwrap_or(DashboardVariant::Standard);
    let styles = Submenu::with_items(
        app,
        t("样式", "Style"),
        true,
        &[
            &check(
                "wm-variant-standard",
                t("正式版", "Standard"),
                variant == DashboardVariant::Standard,
            )?,
            &check("wm-variant-beta", "Beta", variant == DashboardVariant::Beta)?,
        ],
    )?;
    let opacity_items = OPACITY_STEPS
        .iter()
        .map(|step| {
            CheckMenuItem::with_id(
                app,
                format!("wm-opacity-{}", (step * 100.0).round() as u32),
                format!("{}%", (step * 100.0).round() as u32),
                true,
                (prefs.opacity - step).abs() < 0.05,
                None::<&str>,
            )
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let opacity_refs: Vec<&dyn tauri::menu::IsMenuItem<R>> = opacity_items
        .iter()
        .map(|item| item as &dyn tauri::menu::IsMenuItem<R>)
        .collect();
    let opacity = Submenu::with_items(app, t("不透明度", "Opacity"), true, &opacity_refs)?;
    Menu::with_items(
        app,
        &[
            &sizes,
            &styles,
            &opacity,
            &check(
                "wm-top",
                t("始终置顶", "Always on top"),
                prefs.always_on_top,
            )?,
            &check(
                "wm-click-through",
                t("鼠标穿透", "Click-through"),
                prefs.click_through,
            )?,
            &check(
                "wm-fullscreen",
                t("全屏时自动隐藏", "Hide in fullscreen apps"),
                prefs.hide_on_fullscreen,
            )?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(
                app,
                "wm-open",
                t("打开 Tokencup", "Open Tokencup"),
                true,
                None::<&str>,
            )?,
            &MenuItem::with_id(
                app,
                "wm-settings",
                t("设置…", "Settings…"),
                true,
                None::<&str>,
            )?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(
                app,
                "wm-hide",
                t("隐藏浮窗", "Hide widget"),
                true,
                None::<&str>,
            )?,
            &MenuItem::with_id(
                app,
                "wm-quit",
                t("退出 Tokencup", "Quit Tokencup"),
                true,
                None::<&str>,
            )?,
        ],
    )
}

/// Handles widget menu clicks through the app-lifetime tray menu handler.
fn on_widget_menu(app: &AppHandle, event: &MenuEvent) {
    let id = event.id().as_ref().to_owned();
    match id.as_str() {
        "wm-open" => dispatch(app, |app| {
            let _ = open_main(app);
        }),
        "wm-settings" => dispatch(app, |app| {
            let _ = open_main_at(app, Some("/settings".into()));
        }),
        "wm-hide" => {
            let _ = show_widget(app, false);
        }
        "wm-quit" => {
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                save_positions(&app, true);
                app.exit(0);
            });
        }
        _ => {
            let Some(change) = widget_menu_change(&id) else {
                return;
            };
            let app = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                if update_settings(&app, |settings| change(&mut settings.widget)).is_err() {
                    log::warn!("Could not save a widget menu setting");
                }
            });
        }
    }
}

type WidgetChange = Box<dyn FnOnce(&mut WidgetSettings) + Send>;

fn widget_menu_change(id: &str) -> Option<WidgetChange> {
    let change: WidgetChange = match id {
        "wm-size-compact" => Box::new(|w| w.size = WidgetSize::Compact),
        "wm-size-regular" => Box::new(|w| w.size = WidgetSize::Regular),
        "wm-size-large" => Box::new(|w| w.size = WidgetSize::Expanded),
        "wm-variant-standard" => Box::new(|w| w.variant = Some(DashboardVariant::Standard)),
        "wm-variant-beta" => Box::new(|w| w.variant = Some(DashboardVariant::Beta)),
        "wm-top" => Box::new(|w| w.always_on_top = !w.always_on_top),
        "wm-click-through" => Box::new(|w| w.click_through = !w.click_through),
        "wm-fullscreen" => Box::new(|w| w.hide_on_fullscreen = !w.hide_on_fullscreen),
        _ => {
            let percent: u32 = id.strip_prefix("wm-opacity-")?.parse().ok()?;
            let opacity = f64::from(percent) / 100.0;
            Box::new(move |w| w.opacity = opacity)
        }
    };
    Some(change)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_text_shows_rounded_remaining_quota() {
        let mut quota = TightestQuota {
            harness: tokencup_model::Harness::Claude,
            label: "5h".into(),
            used_percent: 91.6,
            resets_at_ms: None,
            vendor: None,
            account_label: None,
            scope: None,
        };
        assert_eq!(tray_text(2.0, Some(&quota)), "$2.00 · 5h 8%");
        quota.used_percent = 106.0;
        assert_eq!(tray_text(2.0, Some(&quota)), "$2.00 · 5h 0%");
        assert_eq!(tray_text(2.0, None), "$2.00");
        assert_eq!(usage_line(&tray_text(2.0, None)), "Today $2.00");
    }

    #[test]
    fn dashboard_keeps_route_while_the_main_label_is_closing() {
        let mut dashboard = Dashboard::default();
        let request = |route: Option<&str>| MainRequest {
            path: route.map(str::to_owned),
            started: Instant::now(),
        };
        assert!(dashboard.request(request(None), false).is_some());
        assert!(dashboard.phase == Phase::Building);
        dashboard.phase = Phase::Open;
        assert!(dashboard.request(request(None), true).is_some());
        dashboard.phase = Phase::Closing;
        assert!(dashboard
            .request(request(Some("/settings#projects")), true)
            .is_none());
        assert!(dashboard.request(request(None), true).is_none());
        let pending = dashboard.pending.take().unwrap();
        dashboard.phase = Phase::Absent;
        let reopen = dashboard.request(pending, false).unwrap();
        assert_eq!(reopen.path.as_deref(), Some("/settings#projects"));
        assert!(dashboard.phase == Phase::Building);
    }

    #[test]
    fn only_login_launches_stay_in_the_tray() {
        assert_eq!(LaunchMode::from_args(["tokencup"]), LaunchMode::Dashboard);
        assert_eq!(
            LaunchMode::from_args(["tokencup", "--autostart-off"]),
            LaunchMode::Dashboard
        );
        assert_eq!(
            LaunchMode::from_args(["tokencup", "--autostart"]),
            LaunchMode::Tray
        );
        assert_eq!(
            LaunchMode::from_args(vec![String::from("--autostart")]),
            LaunchMode::Tray
        );
    }

    #[test]
    fn tray_defers_saved_widget_and_respects_explicit_toggles() {
        let mut settings = tokencup_insights::settings::defaults();
        settings.widget.enabled = true;
        settings.widget.hide_on_fullscreen = false;
        let mut ui = initial_widget(&settings, LaunchMode::Tray);
        assert!(ui.prefs.enabled);
        assert_eq!(widget_action(&ui), None);
        assert_eq!(poll_cadence(&ui), (false, false));
        assert!(ui.resume_saved_widget());
        assert_eq!(widget_action(&ui), Some(true));
        assert!(!ui.resume_saved_widget());
        let _ = ui.begin_visibility(false);
        assert!(!ui.resume_saved_widget());
        assert_eq!(widget_action(&ui), None);
        assert!(initial_widget(&settings, LaunchMode::Dashboard).wanted);
        settings.widget.enabled = false;
        assert!(!initial_widget(&settings, LaunchMode::Tray).resume_saved_widget());
    }

    #[test]
    fn cold_dashboard_uses_its_config_label_and_initial_deep_link() {
        use tauri::test::{mock_builder, mock_context, noop_assets};

        let mut context = mock_context(noop_assets());
        context
            .config_mut()
            .app
            .windows
            .push(tauri::utils::config::WindowConfig {
                label: MAIN.into(),
                create: false,
                ..Default::default()
            });
        let app = mock_builder().build(context).unwrap();
        let settings = tokencup_insights::settings::defaults();
        let (wake, _) = mpsc::sync_channel(1);
        let state = WindowState {
            ui: Mutex::new(initial_widget(&settings, LaunchMode::Tray)),
            dashboard: Mutex::default(),
            positions: Mutex::default(),
            webview_dir: std::path::PathBuf::new(),
            wake,
            #[cfg(any(windows, target_os = "macos"))]
            native_pending: Default::default(),
        };
        assert!(app.get_webview_window(MAIN).is_none());
        assert!(app.get_webview_window(WIDGET).is_none());
        let started = Instant::now();
        let window = build_main(
            app.handle(),
            &state,
            &MainRequest {
                path: Some("/settings?tab=widget#appearance".into()),
                started,
            },
        )
        .unwrap();
        eprintln!("Mock dashboard build: {} us", started.elapsed().as_micros());
        let url = window.url().unwrap();
        assert_eq!(window.label(), MAIN);
        assert_eq!(url.path(), "/settings");
        assert_eq!(url.query(), Some("tab=widget"));
        assert_eq!(url.fragment(), Some("appearance"));
        assert!(app.get_webview_window(WIDGET).is_none());
        for path in ["//elsewhere", "/\\elsewhere", "/\t/elsewhere"] {
            assert!(validate_route(path.into()).is_err());
        }
    }

    #[test]
    fn shortcut_replacement_handles_failures_without_os_calls() {
        use std::cell::RefCell;
        let old = "Ctrl+Shift+U".parse::<Shortcut>().unwrap();
        let next = "Ctrl+Shift+J".parse::<Shortcut>().unwrap();
        let removed = RefCell::new(Vec::new());
        let unregister = |key| {
            removed.borrow_mut().push(key);
            key != old
        };
        assert!(replace_shortcut(Some(old), "Ctrl+Shift+J", |_| false, unregister).is_err());
        assert!(replace_shortcut(Some(old), "Ctrl+NotAKey", |_| true, unregister).is_err());
        assert!(removed.borrow().is_empty());
        assert!(replace_shortcut(Some(old), "Ctrl+Shift+J", |_| true, unregister).is_err());
        assert_eq!(removed.into_inner(), [old, next]);
        assert_eq!(
            replace_shortcut(Some(old), "Ctrl+Shift+J", |_| true, |_| true),
            Ok(Some(next))
        );
        assert_eq!(
            replace_shortcut(Some(old), "", |_| false, |_| true),
            Ok(None)
        );
    }

    #[test]
    fn wayland_sessions_report_the_shortcut_as_failed() {
        let display = Some(std::ffi::OsStr::new("wayland-0"));
        assert!(!shortcuts_available(true, display));
        assert!(shortcuts_available(true, None));
        assert!(shortcuts_available(true, Some("".as_ref())));
        assert!(shortcuts_available(false, display));
    }

    #[test]
    fn startup_requires_a_confirmed_os_state() {
        let mut status = DesktopStatus::default();
        for (accepted, observed) in [(false, Some(true)), (true, None), (true, Some(false))] {
            record_startup(&mut status, true, accepted, observed);
            assert!(status.startup_failed);
            assert_eq!(status.active_startup, observed);
        }
        record_startup(&mut status, true, true, Some(true));
        assert!(!status.startup_failed);
    }

    #[test]
    fn widget_visibility_commits_only_after_success_and_rejects_stale_rollbacks() {
        let mut settings = tokencup_insights::settings::defaults();
        settings.widget.enabled = false;
        let mut ui = initial_widget(&settings, LaunchMode::Dashboard);
        let failed = ui.begin_visibility(true);
        assert!(ui.visibility_save.is_none());
        ui.finish_visibility(&failed, false, None).unwrap();
        assert!(!ui.wanted);
        assert!(ui.pending_enabled.is_none());
        assert!(ui.visibility_save.is_none());

        let on = ui.begin_visibility(true);
        ui.finish_visibility(&on, true, None).unwrap();
        let save = ui.visibility_save.take().unwrap();
        assert!(save.enabled);
        let off = ui.begin_visibility(false);
        ui.finish_visibility(&off, false, None).unwrap();
        assert!(ui.wanted);
        assert_eq!(ui.pending_enabled, Some(true));
        assert!(ui.revert_visibility(save.version, Some(false)));
        assert!(!ui.wanted);
        assert!(ui.pending_enabled.is_none());

        let outer = ui.begin_visibility(true);
        let inner = ui.begin_visibility(false);
        ui.finish_visibility(&inner, true, None).unwrap();
        assert!(ui.finish_visibility(&outer, true, None).is_err());
        assert!(!ui.revert_visibility(outer.version, Some(true)));
        assert!(!ui.wanted);
        let save = ui.visibility_save.take().unwrap();
        assert_eq!(save.version, inner.version);
        assert!(!save.enabled);
    }

    #[test]
    fn widget_lifecycle_tracks_toggle_setting_and_fullscreen() {
        let mut settings = tokencup_insights::settings::defaults();
        settings.widget.enabled = false;
        let mut ui = initial_widget(&settings, LaunchMode::Dashboard);
        assert_eq!(widget_action(&ui), None);
        ui.wanted = !ui.wanted; // Hotkey toggles desired widget visibility.
        assert_eq!(widget_action(&ui), Some(true));
        ui.phase = Phase::Building;
        assert_eq!(widget_action(&ui), None);
        ui.phase = Phase::Open;
        assert_eq!(widget_action(&ui), None);
        ui.fullscreen = true;
        assert_eq!(widget_action(&ui), Some(false));
        ui.phase = Phase::Closing;
        ui.wanted = false;
        assert_eq!(widget_action(&ui), None);
        ui.phase = Phase::Absent;
        ui.fullscreen = false;
        assert_eq!(widget_action(&ui), None);
        ui.wanted = true;
        assert_eq!(widget_action(&ui), Some(true));
        ui.phase = Phase::Open;
        ui.wanted = settings.widget.enabled;
        assert_eq!(widget_action(&ui), Some(false));
    }

    #[test]
    fn widget_poller_parks_without_a_deadline() {
        let settings = tokencup_insights::settings::defaults();
        let mut ui = initial_widget(&settings, LaunchMode::Dashboard);
        ui.prefs.click_through = true;
        ui.prefs.hide_on_fullscreen = true;
        assert_eq!(poll_cadence(&ui), (false, false));
        ui.phase = Phase::Open;
        assert_eq!(poll_cadence(&ui), (false, false));
        ui.visible = true;
        let native = cfg!(any(windows, target_os = "macos"));
        assert_eq!(poll_cadence(&ui), (false, native));
        ui.shortcut = Some(settings.widget_hotkey.parse().unwrap());
        assert_eq!(poll_cadence(&ui), (native, native));
        ui.prefs.click_through = false;
        assert_eq!(poll_cadence(&ui), (false, native));
        ui.prefs.hide_on_fullscreen = false;
        assert_eq!(poll_cadence(&ui), (false, false));

        let (wake, receiver) = mpsc::sync_channel(1);
        let (done, observations) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            while wait_for_work(&receiver, None) {
                done.send(()).unwrap();
            }
        });
        assert_eq!(
            observations.recv_timeout(Duration::from_secs(1)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        wake.send(()).unwrap();
        observations.recv_timeout(Duration::from_secs(1)).unwrap();
        drop(wake);
        worker.join().unwrap();
    }

    #[test]
    fn widget_menu_changes_style() {
        let mut prefs = tokencup_insights::settings::defaults().widget;
        for (id, variant) in [
            ("wm-variant-beta", DashboardVariant::Beta),
            ("wm-variant-standard", DashboardVariant::Standard),
        ] {
            widget_menu_change(id).expect("widget style menu action")(&mut prefs);
            assert_eq!(prefs.variant, Some(variant));
        }
    }

    #[test]
    fn widget_menu_ignores_unknown_id() {
        assert!(widget_menu_change("wm-unknown").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn widget_show_gate_opens_once_from_either_signal() {
        let deadline = Instant::now() + WIDGET_FRAME_TIMEOUT;
        for (first, path, second) in [
            (
                WidgetReadySignal::Frame,
                "frame",
                WidgetReadySignal::Fallback(deadline),
            ),
            (
                WidgetReadySignal::Fallback(deadline),
                "fallback",
                WidgetReadySignal::Frame,
            ),
        ] {
            let mut readiness = WidgetReadiness::WaitingForPage;
            assert_eq!(readiness.open(WidgetReadySignal::Frame), None);
            assert!(readiness.arm_fallback(deadline));
            assert_eq!(readiness.open(first), Some(path));
            assert_eq!(readiness.open(second), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn widget_show_gate_rearms_only_while_waiting() {
        let mut readiness = WidgetReadiness::WaitingForPage;
        let first_deadline = Instant::now() + WIDGET_FRAME_TIMEOUT;
        assert!(readiness.arm_fallback(first_deadline));

        readiness.page_started();
        assert_eq!(readiness.open(WidgetReadySignal::Frame), None);
        assert_eq!(
            readiness.open(WidgetReadySignal::Fallback(first_deadline)),
            None
        );

        let second_deadline = first_deadline + Duration::from_millis(1);
        assert!(readiness.arm_fallback(second_deadline));
        assert_eq!(
            readiness.open(WidgetReadySignal::Fallback(first_deadline)),
            None
        );
        assert_eq!(
            readiness.open(WidgetReadySignal::Fallback(second_deadline)),
            Some("fallback")
        );

        readiness.page_started();
        assert!(!readiness.arm_fallback(second_deadline));
        assert_eq!(readiness.open(WidgetReadySignal::Frame), None);
    }

    #[cfg(windows)]
    #[test]
    fn strips_widget_frame_before_first_show() {
        use std::cell::Cell;

        // A fake records the native frame state without constructing a Tauri or Win32 window.
        let (widget, ()) = build_prepared_widget(
            |visible| {
                assert!(!visible);
                Ok::<_, ()>(Cell::new(true))
            },
            |has_frame| {
                assert!(has_frame.replace(false));
                Ok(())
            },
        )
        .unwrap();
        let show = |has_frame: Cell<bool>| assert!(!has_frame.get());
        show(widget);
    }

    #[test]
    fn clamps_widget_to_work_area_including_negative_monitor_coordinates() {
        let area = PhysicalSize::new(1920, 1040);
        let origin = PhysicalPosition::new(-1920, 20);
        let widget = PhysicalSize::new(300, 132);
        assert_eq!(
            clamp_position(PhysicalPosition::new(-2000, -50), origin, area, widget),
            origin
        );
        assert_eq!(
            clamp_position(PhysicalPosition::new(40, 1500), origin, area, widget),
            PhysicalPosition::new(-300, 928)
        );
        let inside = PhysicalPosition::new(-1400, 200);
        assert_eq!(clamp_position(inside, origin, area, widget), inside);
        assert_eq!(
            clamp_position(inside, origin, area, PhysicalSize::new(2200, 1300)),
            origin
        );
        assert_eq!(size(WidgetSize::Compact), LogicalSize::new(240, 80));
        assert_eq!(size(WidgetSize::Regular), LogicalSize::new(320, 168));
        assert_eq!(size(WidgetSize::Expanded), LogicalSize::new(380, 360));
    }
}
