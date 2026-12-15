//! A single sleeping worker owns the schedule. The dashboard only reads snapshots.
use crate::state::{now_ms, AppState};
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
        Mutex, RwLock,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager, Runtime, State};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::{Update, UpdaterExt};
use tokencup_model::{
    AppSettings, UpdateError as Error, UpdateState as Phase, UpdateStatus as Status,
};
use tokencup_net::proxy::ProxySettings;
use tokio::sync::oneshot;

const HOUR: i64 = 3_600_000;
const KEY: &str = "updates:schedule";
// Sites are numbered by their position in plugins.updater.endpoints.
pub(crate) const GITHUB: usize = 0;
const GITEE: usize = 1;
const PAGES: [&str; 2] = [
    "https://github.com/deepslit/tokencup/releases/latest",
    "https://gitee.com/deepslit/tokencup/releases",
];
type Result<T> = std::result::Result<T, Error>;

#[derive(Default, Serialize, Deserialize)]
struct Schedule {
    attempt: Option<i64>,
    checked: Option<i64>,
    failures: u8,
    jitter: i64,
    skipped: Option<String>,
    notified: Option<String>,
    offer: Option<Offer>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Offer {
    version: String,
    notes: BTreeMap<String, String>,
    published: Option<i64>,
}

impl Schedule {
    fn wait(&self, now: i64, start: i64, enabled: bool) -> Option<Duration> {
        if !enabled {
            return None;
        }
        let delay = match self.failures {
            1 => HOUR,
            2 => 4 * HOUR,
            _ => 24 * HOUR + self.jitter.clamp(0, HOUR),
        };
        let due = self
            .attempt
            .filter(|&last| last <= now)
            .map(|last| last.saturating_add(delay))
            .unwrap_or(start)
            .max(start.saturating_add(60_000));
        Some(Duration::from_millis(
            due.saturating_sub(now).clamp(0, HOUR) as u64,
        ))
    }
    fn status(&self, enabled: bool, install: bool) -> Status {
        let offer = self.offer.as_ref().filter(|_| enabled);
        let version = offer.map(|o| o.version.clone());
        Status {
            state: if !enabled {
                Phase::Unavailable
            } else if offer.is_some() {
                Phase::Available
            } else {
                Phase::Idle
            },
            current_version: env!("CARGO_PKG_VERSION").into(),
            skipped: version.is_some() && version == self.skipped,
            version,
            notes: offer.map(|o| o.notes.clone()),
            published_ms: offer.and_then(|o| o.published),
            checked_ms: self.checked,
            progress: None,
            error: None,
            can_install: enabled && install,
        }
    }
    // A manual check also exposes a skipped offer to its caller. Keep it
    // hidden on the rail and in the tray until a different version appears.
    fn found(&mut self, offer: Option<Offer>, now: i64) -> bool {
        self.offer = offer;
        self.checked = Some(now);
        self.failures = 0;
        let Some(version) = self.offer.as_ref().map(|o| &o.version) else {
            return false;
        };
        if Some(version) == self.skipped.as_ref() || Some(version) == self.notified.as_ref() {
            return false;
        }
        self.notified = Some(version.clone());
        true
    }

    /// A mirror that hasn't caught up must not withdraw a newer offer.
    fn lags(&self, found: Option<&Offer>) -> bool {
        let parse = |o: &Offer| o.version.parse::<semver::Version>().ok();
        match (self.offer.as_ref().and_then(parse), found.and_then(parse)) {
            (Some(known), Some(found)) => found.cmp_precedence(&known).is_lt(),
            (Some(_), None) => true,
            _ => false,
        }
    }

    fn skip(&mut self, version: String) -> Result<()> {
        if self.offer.as_ref().is_none_or(|o| o.version != version) {
            return Err(Error::Invalid);
        }
        self.skipped = Some(version);
        Ok(())
    }
}

fn offer(update: &Update) -> Offer {
    let mut notes = BTreeMap::new();
    let mut left = 20 * 1024;
    for lang in ["en", "zh-CN"] {
        if let Some(text) = update.raw_json["notesByLanguage"][lang]
            .as_str()
            .or_else(|| {
                if lang == "en" {
                    update.body.as_deref()
                } else {
                    None
                }
            })
        {
            let end = text.floor_char_boundary(left.min(text.len()));
            if end > 0 {
                notes.insert(lang.to_string(), text[..end].to_string());
                left -= end;
            }
        }
    }
    Offer {
        version: update.version.clone(),
        notes,
        published: update
            .date
            .map(|d| (d.unix_timestamp_nanos() / 1_000_000) as i64),
    }
}

/// What this run knows about the download sites. Never stored, so a restart
/// begins with GitHub again.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sites {
    /// The site of the last successful check, where the download starts.
    /// Checks always begin with GitHub.
    preferred: usize,
    answered: usize,
    github_failed: bool,
}

impl Sites {
    fn order(self, count: usize) -> Vec<usize> {
        let mut order: Vec<_> = (0..count).collect();
        order.sort_by_key(|&site| site != self.preferred);
        order
    }
    fn answer(&mut self, site: usize) {
        self.answered = site;
        if site == GITHUB {
            self.github_failed = false;
        }
    }
    fn fail(&mut self, site: usize) {
        if site == GITHUB {
            self.github_failed = true;
        }
    }
    fn page(self, zh: bool) -> usize {
        if zh && self.github_failed {
            GITEE
        } else {
            self.answered
        }
    }
}

#[derive(Clone, Copy)]
struct Limits {
    check_connect: Duration,
    check: Duration,
    connect: Duration,
    read: Duration,
    /// A site is too slow when fewer than `slow_bytes` arrived after `slow`.
    /// Only applies while there is another one to try.
    slow: Duration,
    slow_bytes: u64,
    newer: fn(&str) -> bool,
}

const LIMITS: Limits = Limits {
    check_connect: Duration::from_secs(10),
    check: Duration::from_secs(15),
    connect: Duration::from_secs(30),
    read: Duration::from_secs(60),
    slow: Duration::from_secs(20),
    slow_bytes: 1 << 20,
    newer,
};

fn can_install(
    debug: bool,
    windows_x64: bool,
    uninstaller: bool,
    appimage: bool,
    mac_app: bool,
) -> bool {
    !debug && (windows_x64 && uninstaller || appimage || mac_app)
}

/// A macOS app bundle the updater can replace: the program is in
/// `<name>.app/Contents/MacOS`, and macOS hasn't moved the app to a read-only
/// copy (App Translocation, for a downloaded app opened where it was saved).
/// A bundle on a read-only disk image fails before anything is moved.
fn replaceable_bundle(exe: &std::path::Path) -> bool {
    let mut parents = exe.ancestors().skip(1);
    let (Some(macos), Some(contents), Some(bundle)) =
        (parents.next(), parents.next(), parents.next())
    else {
        return false;
    };
    macos.file_name() == Some("MacOS".as_ref())
        && contents.file_name() == Some("Contents".as_ref())
        && bundle.extension() == Some("app".as_ref())
        && !exe.iter().any(|part| part == "AppTranslocation")
}

fn installed() -> bool {
    use tauri::utils::{config::BundleType, platform::bundle_type};
    let kind = bundle_type();
    can_install(
        cfg!(debug_assertions),
        cfg!(all(windows, target_arch = "x86_64")) && matches!(kind, Some(BundleType::Nsis)),
        std::env::current_exe().is_ok_and(|e| e.with_file_name("uninstall.exe").is_file()),
        cfg!(target_os = "linux")
            && matches!(kind, Some(BundleType::AppImage))
            && std::env::var_os("APPIMAGE").is_some_and(|p| std::path::Path::new(&p).is_file()),
        cfg!(target_os = "macos") && std::env::current_exe().is_ok_and(|e| replaceable_bundle(&e)),
    )
}

fn progress(elapsed: Duration, bytes: u64, total: Option<u64>) -> Option<Option<f64>> {
    (elapsed >= Duration::from_millis(200)).then(|| {
        total
            .filter(|&n| n > 0)
            .map(|n| (bytes as f64 / n as f64).min(1.))
    })
}

enum Action {
    Check,
    Skip(String),
    Install(String),
}
enum Request {
    Run(Action, oneshot::Sender<Result<Status>>),
    Wake,
    Stop,
}
pub(crate) struct Updates {
    status: RwLock<Status>,
    tx: mpsc::Sender<Request>,
    busy: AtomicBool,
    enabled: AtomicBool,
    zh: AtomicBool,
    stopped: AtomicBool,
    sites: Mutex<Sites>,
}
impl Updates {
    pub fn configure(&self, prefs: &AppSettings) {
        self.zh
            .store(prefs.language.starts_with("zh"), Ordering::Release);
        let enabled = prefs.update_check.unwrap_or(true);
        if self.enabled.swap(enabled, Ordering::AcqRel) != enabled {
            let _ = self.tx.send(Request::Wake);
        }
    }
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.tx.send(Request::Stop);
    }
    fn read(&self) -> Result<Status> {
        self.status
            .read()
            .map(|s| s.clone())
            .map_err(|_| Error::Busy)
    }
    fn publish<R: Runtime>(&self, app: &AppHandle<R>, s: &Status) {
        if let Ok(mut status) = self.status.write() {
            status.clone_from(s);
        }
        let _ = app.emit_to("main", "update://changed", s);
    }
    async fn request(&self, action: Action) -> Result<Status> {
        if self.stopped.load(Ordering::Acquire) || self.read()?.state == Phase::Unavailable {
            return Err(Error::Invalid);
        }
        if self.busy.swap(true, Ordering::AcqRel) {
            return Err(Error::Busy);
        }
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(Request::Run(action, tx))
            .map_err(|_| Error::Busy)?;
        rx.await.map_err(|_| Error::Busy)?
    }
}

pub(crate) fn start(
    app: &AppHandle,
    prefs: &AppSettings,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let keyed = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|c| c["pubkey"].as_str())
        .is_some_and(|k| !k.trim().is_empty());
    let mut schedule = Schedule::default();
    if keyed {
        app.plugin(tauri_plugin_updater::Builder::new().build())?;
        let state = app.state::<AppState>();
        schedule = state
            .lock_writer()?
            .kv_get(KEY)
            .ok()
            .flatten()
            .unwrap_or_default();
        if schedule.offer.as_ref().is_some_and(|o| !newer(&o.version)) {
            schedule.offer = None;
        }
    }
    let (tx, rx) = mpsc::channel();
    let install = keyed && installed();
    app.manage(Updates {
        status: RwLock::new(schedule.status(keyed, install)),
        tx,
        busy: AtomicBool::new(false),
        enabled: AtomicBool::new(prefs.update_check.unwrap_or(true)),
        zh: AtomicBool::new(prefs.language.starts_with("zh")),
        stopped: AtomicBool::new(false),
        sites: Mutex::default(),
    });
    if keyed {
        let app = app.clone();
        std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || run(app, rx, schedule, install))?;
    }
    Ok(())
}

fn newer(version: &str) -> bool {
    let parse = |s: &str| s.parse::<semver::Version>();
    matches!(
        (parse(version), parse(env!("CARGO_PKG_VERSION"))),
        (Ok(v), Ok(current)) if v.pre.is_empty() && v.cmp_precedence(&current).is_gt()
    )
}

fn save(app: &AppHandle, schedule: &Schedule) -> Result<()> {
    app.state::<AppState>()
        .lock_writer()
        .map_err(|_| Error::Busy)?
        .kv_set(KEY, schedule)
        .map_err(|_| Error::Busy)
}

fn line(app: &AppHandle, updates: &Updates, status: &Status, notify: bool) {
    let label = status
        .version
        .as_ref()
        .filter(|_| !status.skipped)
        .map(|v| {
            if updates.zh.load(Ordering::Acquire) {
                format!("Tokencup {v} 可更新")
            } else {
                format!("Tokencup {v} available")
            }
        });
    if notify {
        if let Some(text) = &label {
            let _ = app
                .notification()
                .builder()
                .title("Tokencup")
                .body(text)
                .show();
        }
    }
    crate::windows::update_line(app, label.as_deref());
}

fn run(app: AppHandle, rx: Receiver<Request>, mut schedule: Schedule, install: bool) {
    let updates = app.state::<Updates>();
    let mut start = now_ms();
    let mut sites = Sites::default();
    line(&app, &updates, &schedule.status(true, install), false);
    loop {
        let now = now_ms();
        start = start.min(now);
        let request = match schedule.wait(now, start, updates.enabled.load(Ordering::Acquire)) {
            Some(delay) => rx.recv_timeout(delay),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let (action, reply) = match request {
            Ok(Request::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(Request::Wake) => continue,
            Ok(Request::Run(action, tx)) => (action, Some(tx)),
            Err(RecvTimeoutError::Timeout) => {
                if schedule.wait(now_ms(), start, updates.enabled.load(Ordering::Acquire))
                    != Some(Duration::ZERO)
                    || updates.busy.swap(true, Ordering::AcqRel)
                {
                    continue;
                }
                (Action::Check, None)
            }
        };
        let manual = reply.is_some();
        let mut status = schedule.status(true, install);
        let mut notify = false;
        let result = match action {
            Action::Skip(version) => {
                let previous = schedule.skipped.clone();
                schedule.skip(version).and_then(|()| {
                    save(&app, &schedule).inspect_err(|_| schedule.skipped = previous)
                })
            }
            Action::Install(version) => {
                if !install || status.version.as_ref() != Some(&version) {
                    Err(Error::Invalid)
                } else {
                    tauri::async_runtime::block_on(install_version(
                        &app,
                        &updates,
                        &mut sites,
                        &mut status,
                        &version,
                    ))
                }
            }
            Action::Check => {
                status.state = Phase::Checking;
                updates.publish(&app, &status);
                let ms = now_ms();
                schedule.attempt = Some(ms);
                schedule.jitter = chrono::Utc::now().timestamp_subsec_nanos() as i64 % HOUR;
                let _ = save(&app, &schedule);
                let check = tauri::async_runtime::block_on(check(&app, &mut sites, LIMITS));
                match &check {
                    Ok(found) => {
                        let mut found = found.as_ref().map(offer);
                        if sites.answered != GITHUB && schedule.lags(found.as_ref()) {
                            found = schedule.offer.clone();
                            sites.preferred = GITHUB;
                        }
                        notify = schedule.found(found, now_ms())
                            && updates.enabled.load(Ordering::Acquire);
                    }
                    Err(_) => schedule.failures = schedule.failures.saturating_add(1),
                }
                if save(&app, &schedule).is_err() {
                    // Keep the in-memory notification decision even if a restart
                    // could now announce the same release a second time.
                    log::warn!("Could not save the update schedule");
                }
                check.map(|_| ())
            }
        };
        if let Ok(mut shared) = updates.sites.lock() {
            *shared = sites;
        }
        let mut status = schedule.status(true, install);
        if manual {
            status.error = result.err();
        }
        updates.publish(&app, &status);
        line(&app, &updates, &status, notify);
        updates.busy.store(false, Ordering::Release);
        if let Some(tx) = reply {
            let _ = tx.send(result.map(|()| status));
        }
    }
}

fn classify(error: tauri_plugin_updater::Error) -> Error {
    use tauri_plugin_updater::Error::*;
    match error {
        SignedVersionMismatch { .. }
        | MissingSignedVersion
        | Minisign(_)
        | Base64(_)
        | SignatureUtf8(_) => Error::Signature,
        Reqwest(_) | Network(_) | ReleaseNotFound => Error::Network,
        _ => Error::Invalid,
    }
}

fn endpoints<R: Runtime>(app: &AppHandle<R>) -> Vec<reqwest::Url> {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|c| c["endpoints"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|url| url.as_str()?.parse().ok())
        .collect()
}

/// Asks the sites in order. The first valid manifest decides, also when it
/// has nothing new.
async fn check<R: Runtime>(
    app: &AppHandle<R>,
    sites: &mut Sites,
    limits: Limits,
) -> Result<Option<Update>> {
    let endpoints = endpoints(app);
    let mut error = Error::Invalid;
    for (site, endpoint) in endpoints.iter().enumerate() {
        match manifest(app, endpoint, limits).await {
            Ok(found) => {
                sites.answer(site);
                sites.preferred = site;
                return Ok(found);
            }
            Err(e) => {
                sites.fail(site);
                error = e;
            }
        }
    }
    Err(error)
}

/// Reads the manifest of one site. The result downloads from that site too.
async fn manifest<R: Runtime>(
    app: &AppHandle<R>,
    endpoint: &reqwest::Url,
    limits: Limits,
) -> Result<Option<Update>> {
    let app_exit = app.clone();
    let builder = app
        .updater_builder()
        .endpoints(vec![endpoint.clone()])
        .map_err(classify)?
        .timeout(limits.check)
        .version_comparator(move |_, release| (limits.newer)(&release.version.to_string()))
        .restart_after_install(true)
        .on_before_exit(move || crate::prepare_install(&app_exit));
    // A copy that can't install (a deb package, a development build) still
    // shows what's new: every manifest has the Windows entry. Installable
    // copies look up their own platform (`darwin-*`, `linux-x86_64`).
    let builder = if cfg!(all(windows, target_arch = "x86_64")) || installed() {
        builder
    } else {
        builder.target("windows-x86_64")
    };
    let local = cfg!(all(test, debug_assertions)) && endpoint.host_str() == Some("127.0.0.1");
    // The plugin configures one client for the manifest and then one per download.
    let checked = AtomicBool::new(false);
    let updater = builder
        .configure_client(move |client| {
            let client = client
                .connect_timeout(if checked.swap(true, Ordering::AcqRel) {
                    limits.connect
                } else {
                    limits.check_connect
                })
                .read_timeout(limits.read);
            if local {
                return client
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .user_agent("tokencup-updater");
            }
            let proxy = ProxySettings::default().resolved();
            let client = client
                .no_proxy()
                .https_only(true)
                .user_agent("tokencup-updater");
            match proxy.https.and_then(|url| reqwest::Proxy::https(url).ok()) {
                Some(p) => client.proxy(p.no_proxy(reqwest::NoProxy::from_string(
                    proxy.bypass.as_deref().unwrap_or_default(),
                ))),
                None => client,
            }
        })
        .build()
        .map_err(classify)?;
    let mut update = updater.check().await.map_err(classify)?;
    // Only the manifest has a total deadline. A slow installer can keep
    // downloading as long as bytes are still arriving.
    if let Some(package) = &mut update {
        package.timeout = None;
    }
    if update.as_ref().is_some_and(|u| {
        u.download_url.scheme() != "https"
            && !(local
                && u.download_url.scheme() == "http"
                && u.download_url.host_str() == Some("127.0.0.1"))
    }) {
        return Err(Error::Invalid);
    }
    Ok(update)
}

/// Downloads `version` from the first site that delivers it with a valid
/// signature. `report` gets the progress, again from 0 for each site.
async fn obtain<R: Runtime>(
    app: &AppHandle<R>,
    sites: &mut Sites,
    limits: Limits,
    version: &str,
    mut report: impl FnMut(Option<f64>),
) -> Result<(Update, Vec<u8>)> {
    let endpoints = endpoints(app);
    let order = sites.order(endpoints.len());
    let mut error = Error::Invalid;
    for (i, &site) in order.iter().enumerate() {
        report(Some(0.));
        let result = match manifest(app, &endpoints[site], limits).await {
            Ok(found) => {
                sites.answer(site);
                let Some(update) = found.filter(|u| u.version == version) else {
                    // The site the offer came from has moved on. The user
                    // has to see the new offer first.
                    if i == 0 {
                        return Err(Error::Invalid);
                    }
                    if error != Error::Signature {
                        error = Error::Invalid;
                    }
                    continue;
                };
                let last = i + 1 == order.len();
                transfer(&update, limits, last, &mut report)
                    .await
                    .map(|data| (update, data))
            }
            Err(e) => Err(e),
        };
        match result {
            Ok(done) => return Ok(done),
            Err(e) => {
                sites.fail(site);
                if error != Error::Signature {
                    error = e;
                }
            }
        }
    }
    Err(error)
}

async fn transfer(
    update: &Update,
    limits: Limits,
    last: bool,
    report: &mut impl FnMut(Option<f64>),
) -> Result<Vec<u8>> {
    let bytes = Cell::new(0);
    let mut shown = Instant::now();
    let mut work = std::pin::pin!(update.download(
        |size, total| {
            bytes.set(bytes.get() + size as u64);
            if let Some(value) = progress(shown.elapsed(), bytes.get(), total) {
                report(value);
                shown = Instant::now();
            }
        },
        || {},
    ));
    if !last {
        match tokio::time::timeout(limits.slow, work.as_mut()).await {
            Ok(done) => return done.map_err(classify),
            Err(_) if bytes.get() < limits.slow_bytes => return Err(Error::Network),
            Err(_) => {}
        }
    }
    work.await.map_err(classify)
}

async fn install_version(
    app: &AppHandle,
    updates: &Updates,
    sites: &mut Sites,
    status: &mut Status,
    version: &str,
) -> Result<()> {
    status.state = Phase::Downloading;
    let (update, data) = obtain(app, sites, LIMITS, version, |value| {
        status.progress = value;
        updates.publish(app, status);
    })
    .await?;
    if updates.stopped.load(Ordering::Acquire) {
        return Err(Error::Busy);
    }
    status.state = Phase::Installing;
    status.progress = None;
    updates.publish(app, status);
    // The plugin runs on_before_exit only on Windows, after extraction.
    #[cfg(not(windows))]
    crate::prepare_install(app);
    if update.install(data).is_err() {
        if updates.stopped.load(Ordering::Acquire) {
            // A launch failure after shutdown needs fresh workers and a new instance lock.
            use tauri_plugin_dialog::DialogExt;
            let handle = app.clone();
            app.dialog().message("Could not install the update. Tokencup will reopen.\n更新安装失败，Tokencup 将重新打开。")
                .title("Tokencup").show(move |_| handle.restart());
        }
        return Err(Error::Install);
    }
    app.restart()
}

#[tauri::command]
pub fn get_update_status(state: State<'_, Updates>) -> Result<Status> {
    state.read()
}
#[tauri::command]
pub async fn check_for_update(state: State<'_, Updates>) -> Result<Status> {
    state.request(Action::Check).await
}
#[tauri::command]
pub async fn install_update(state: State<'_, Updates>, version: String) -> Result<Status> {
    state.request(Action::Install(version)).await
}
#[tauri::command]
pub async fn skip_update(state: State<'_, Updates>, version: String) -> Result<Status> {
    state.request(Action::Skip(version)).await
}

#[tauri::command]
pub fn open_release_page(state: State<'_, Updates>) -> Result<()> {
    let sites = state.sites.lock().map(|s| *s).unwrap_or_default();
    open_page(sites.page(state.zh.load(Ordering::Acquire)))
}

// Takes a site, not an address, so nothing from a manifest can be opened.
pub(crate) fn open_page(site: usize) -> Result<()> {
    let page = PAGES.get(site).ok_or(Error::Invalid)?;
    #[cfg(windows)]
    let mut command = std::process::Command::new("explorer.exe");
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = std::process::Command::new("xdg-open");
    command.arg(page).spawn().map_err(|_| Error::Install)?;
    Ok(())
}

#[cfg(test)]
mod tests;
