//! Local Year Wrapped statistics and the optional agent handoff.

mod agent;
mod checkpoint;
mod logs;
mod text;
mod v2;

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use anyhow::{anyhow, Result};
use chrono::{Local, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use tokencup_insights::{settings, Ctx};
use tokencup_model::{
    DeviceScope, Harness, NamedCount, RecapPeriod, RecapReport, SessionSummary, Subscription,
    TimeRange, WrappedSession, WrappedSwearing, YearWrapped,
};
use tokencup_store::{wrapped::SessionKey, Store};

use crate::logs::{Input, Session};
use crate::text::{fold, habit_names, normalize, swear_words};

pub use agent::{
    clear_year_wrapped, get_collected_wrapped_agent_prompt, get_wrapped_agent_prompt,
    import_wrapped_agent, result_path, AgentCache, AgentRequest,
};

/// The current inventory of supported harness files. Discover on demand.
#[derive(Default)]
pub struct Logs(Vec<Input>);

impl Logs {
    pub fn discover() -> Self {
        Self(logs::discover(Deadline::default()))
    }

    pub fn discover_for_scan(control: &ScanControl) -> Self {
        Self(logs::discover(Deadline {
            calendar: None,
            until: None,
            background: Some(control),
        }))
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Fingerprint {
    #[serde(default)]
    zone: Option<String>,
    last_event_ms: Option<i64>,
    projects: u64,
    #[serde(default)]
    capture_revision: u64,
    #[serde(default)]
    subscriptions: u64,
    #[serde(default)]
    cursors: (u64, Option<i64>, i64),
    /// Finished usage replays, which can rename models or remove past requests.
    #[serde(default)]
    usage_replays: u64,
}

impl Fingerprint {
    fn project_stamp(store: &Store) -> Result<u64> {
        let mut stamp = DefaultHasher::new();
        for project in store.project_records()? {
            (project.id, project.name, project.hidden).hash(&mut stamp);
        }
        Ok(stamp.finish())
    }

    fn new(store: &Store, subscriptions: &[Subscription], zone: Option<String>) -> Result<Self> {
        let mut settings = DefaultHasher::new();
        serde_json::to_vec(subscriptions)?.hash(&mut settings);
        Ok(Self {
            zone,
            last_event_ms: store.last_event_ms()?,
            projects: Self::project_stamp(store)?,
            capture_revision: store.wrapped_capture_revision()?,
            subscriptions: settings.finish(),
            cursors: store.wrapped_cursor_stamp()?,
            usage_replays: store.wrapped_usage_replay_revision()?,
        })
    }
}

#[derive(Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
struct LogFingerprint {
    file_count: usize,
    hash: u64,
}

impl Logs {
    fn fingerprint(&self) -> LogFingerprint {
        let mut files = DefaultHasher::new();
        let mut file_count = 0;
        for input in &self.0 {
            (input.harness, &input.paths, &input.stamps).hash(&mut files);
            file_count += input.paths.len();
        }
        LogFingerprint {
            file_count,
            hash: files.finish(),
        }
    }
}

#[derive(Clone, Copy)]
enum LogInputs<'a> {
    Supplied(&'a Logs),
    Discover(fn() -> Logs),
    CachedOnly(fn() -> Logs),
}

#[derive(Serialize, Deserialize)]
struct Cached {
    #[serde(default)]
    version: u8,
    fingerprint: Fingerprint,
    #[serde(default)]
    logs: LogFingerprint,
    report: YearWrapped,
    sample_sources: Vec<(SessionKey, u64)>,
    #[serde(default)]
    native_time_axes: bool,
    local_recap: RecapReport,
    local_usage: v2::LocalUsage,
    peer_version: String,
}

const CACHE_VERSION: u8 = 6;

#[derive(Clone, Copy, Default)]
struct Deadline<'a> {
    calendar: Option<&'a tokencup_insights::ReportCalendar>,
    until: Option<Instant>,
    background: Option<&'a ScanControl>,
}

/// Shared only by the dedicated Wrapped workers and window event handler.
/// A floating usage widget does not count as a visible report window.
#[derive(Default)]
pub struct ScanVisibility {
    hidden: AtomicBool,
    lock: Mutex<()>,
    paused: Mutex<(Option<Instant>, u64)>,
    wake: Condvar,
}

impl ScanVisibility {
    pub fn set_visible(&self, visible: bool) {
        let mut pause = self.paused.lock().unwrap_or_else(|e| e.into_inner());
        if self.hidden.swap(!visible, Ordering::AcqRel) == !visible {
            return;
        }
        if visible {
            if let Some(start) = pause.0.take() {
                pause.1 += start.elapsed().as_millis() as u64;
            }
            self.notify();
        } else {
            pause.0 = Some(Instant::now());
        }
    }

    fn paused_ms(&self) -> u64 {
        let pause = self.paused.lock().unwrap_or_else(|e| e.into_inner());
        pause.1
            + pause
                .0
                .map_or(0, |start| start.elapsed().as_millis() as u64)
    }

    fn notify(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.wake.notify_all();
    }

    fn wait(&self, control: &ScanControl) {
        if !self.hidden.load(Ordering::Acquire) {
            return;
        }
        let guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let _guard = self
            .wake
            .wait_while(guard, |_| {
                self.hidden.load(Ordering::Acquire) && !control.is_cancelled()
            })
            .unwrap_or_else(|e| e.into_inner());
    }
}

/// Cooperative cancellation and thread priority for an on-demand transcript job.
pub struct ScanControl {
    cancelled: AtomicBool,
    visibility: Arc<ScanVisibility>,
    lower_priority: fn(),
    observer: Option<checkpoint::Observer>,
}
pub use checkpoint::ScanProgress;

impl ScanControl {
    pub fn new(lower_priority: fn()) -> Self {
        Self::with_visibility(lower_priority, Arc::default())
    }

    pub fn with_visibility(lower_priority: fn(), visibility: Arc<ScanVisibility>) -> Self {
        Self {
            visibility,
            cancelled: AtomicBool::new(false),
            lower_priority,
            observer: None,
        }
    }

    /// Opt into bounded checkpoints in Tokencup's database, only for this scan.
    pub fn with_checkpoints(
        mut self,
        db: std::path::PathBuf,
        emit: impl Fn(ScanProgress) + Send + Sync + 'static,
    ) -> Self {
        self.observer = Some(checkpoint::Observer {
            db,
            emit: Box::new(emit),
        });
        self
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.visibility.notify();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

impl Deadline<'_> {
    fn until(until: Instant) -> Self {
        Self {
            until: Some(until),
            ..Self::default()
        }
    }

    fn lower_priority(self) {
        if let Some(control) = self.background {
            (control.lower_priority)();
        }
    }

    fn yield_now(self) {
        if self.background.is_some() {
            std::thread::yield_now();
        }
    }

    fn check(self) -> Result<()> {
        if self.background.is_some_and(ScanControl::is_cancelled) {
            return Err(anyhow!("Wrapped scan cancelled"));
        }
        if self.expired() {
            return Err(anyhow!("Wrapped operation timed out"));
        }
        Ok(())
    }

    fn expired(self) -> bool {
        if let Some(control) = self.background {
            control.visibility.wait(control);
        }
        self.background.is_some_and(ScanControl::is_cancelled)
            || self.until.is_some_and(|until| Instant::now() >= until)
    }
}

fn cache_key(year: i32) -> String {
    format!("wrapped:{year}")
}

fn index_key(year: i32) -> String {
    format!("wrapped:{year}:offsets")
}

fn agent_key(year: i32) -> String {
    format!("wrapped:{year}:agent")
}

fn year_range(year: i32) -> Result<TimeRange> {
    reporting_year(year, None)
}

fn reporting_year(year: i32, zone: Option<&str>) -> Result<TimeRange> {
    if !(1..=9998).contains(&year) {
        return Err(anyhow!("Year is outside the supported calendar"));
    }
    let january = |year| {
        if zone.is_some() {
            let date = chrono::NaiveDate::from_ymd_opt(year, 1, 1)
                .ok_or_else(|| anyhow!("Invalid year"))?;
            return Ok(tokencup_insights::ReportCalendar::for_zone(zone).start_of_date(date));
        }
        Local
            .with_ymd_and_hms(year, 1, 1, 0, 0, 0)
            .earliest()
            .map(|date| date.timestamp_millis())
            .ok_or_else(|| anyhow!("Could not determine local year boundaries"))
    };
    Ok(TimeRange {
        from_ms: january(year)?,
        to_ms: january(year + 1)?,
    })
}

/// Scan the detected local harnesses without writing files or cache entries.
pub fn scan(year: i32, ctx: &Ctx<'_>) -> Result<YearWrapped> {
    let mut cache = database_report(year, ctx)?;
    attach_transcripts(
        ctx.store,
        &mut cache,
        &Logs::discover(),
        Deadline::default(),
    )?;
    let mut report = cache.report;
    load_display_fields(ctx.store, &mut report)?;
    Ok(report)
}

/// Return the cached report or refresh it from the current inputs.
pub fn get_year_wrapped(
    year: i32,
    store: &mut Store,
    logs: &Logs,
    now_ms: i64,
    refresh: bool,
) -> Result<YearWrapped> {
    let (report, _) = cached_report(
        year,
        store,
        LogInputs::Supplied(logs),
        now_ms,
        refresh,
        &mut AgentCache::default(),
        Deadline::default(),
    )?;
    Ok(report)
}

/// The desktop collector keeps file cursors current. Discover harness logs on
/// a cache miss or explicit refresh, when the legacy prompt pages need them.
pub fn get_collected_year_wrapped(
    year: i32,
    store: &mut Store,
    discover: fn() -> Logs,
    now_ms: i64,
    refresh: bool,
    agent: &mut AgentCache,
) -> Result<YearWrapped> {
    let (report, _) = cached_report(
        year,
        store,
        LogInputs::Discover(discover),
        now_ms,
        refresh,
        agent,
        Deadline::default(),
    )?;
    Ok(report)
}

fn merge_recap(ctx: &Ctx<'_>, report: &mut YearWrapped) -> tokencup_store::StoreResult<()> {
    if !ctx.store.peer_summaries()?.is_empty() {
        let mut recap = tokencup_insights::recap(ctx, report.recap.range, RecapPeriod::Year)?;
        let local = &mut report.recap;
        recap.latest_night_ms = local.latest_night_ms;
        recap.latest_night_project = local.latest_night_project.take();
        // Keep the all-device grid already computed by recap(). The local
        // grid remains in local_recap for the private agent digest.
        recap.longest_session = local.longest_session.take();
        report.recap = recap;
    }
    Ok(())
}

type SampleSources = BTreeMap<SessionKey, u64>;

fn cached_report(
    year: i32,
    store: &mut Store,
    logs: LogInputs<'_>,
    now_ms: i64,
    refresh: bool,
    agent: &mut AgentCache,
    deadline: Deadline,
) -> Result<(YearWrapped, AgentInput)> {
    deadline.check()?;
    let settings = settings::load(store)?;
    let range = reporting_year(year, settings.statistics_time_zone.as_deref())?;
    let fingerprint = Fingerprint::new(
        store,
        &settings.subscriptions,
        settings.statistics_time_zone.clone(),
    )?;
    let key = cache_key(year);
    let supplied_stamp = match logs {
        LogInputs::Supplied(logs) => Some(logs.fingerprint()),
        LogInputs::Discover(_) | LogInputs::CachedOnly(_) => None,
    };
    let cached = if refresh {
        None
    } else {
        read_cache(store, year)?
    };
    let ctx = Ctx {
        store,
        now_ms,
        settings: &settings,
    };
    let mut collected = None;
    let mut cache = match cached.filter(|cached| {
        cached.fingerprint == fingerprint
            && cached.report.recap.range == range
            && supplied_stamp.is_none_or(|stamp| stamp == cached.logs)
    }) {
        Some(mut cached) => {
            if refresh_cached(&ctx, &mut cached)? {
                store.kv_set(&key, &cached)?;
            }
            cached
        }
        None => {
            let discovered;
            let logs = match logs {
                LogInputs::Supplied(logs) => logs,
                LogInputs::Discover(discover) => {
                    discovered = discover();
                    &discovered
                }
                LogInputs::CachedOnly(_) => return Err(anyhow!(STILL_SCANNING)),
            };
            let mut cache = database_report(year, &ctx)?;
            collected = Some(attach_transcripts(store, &mut cache, logs, deadline)?);
            store.kv_set(&key, &cache)?;
            cache
        }
    };
    deadline.check()?;
    let input = cache.agent_input();
    if let Some(samples) = collected {
        agent.remember(&input, samples);
    }
    load_display_fields(store, &mut cache.report)?;
    Ok((cache.report, input))
}

fn read_cache(store: &Store, year: i32) -> Result<Option<Cached>> {
    // Read the version before deserializing the current cache schema.
    let value: Option<serde_json::Value> = store.kv_get(&cache_key(year))?;
    Ok(value
        .filter(|value| matches!(value["version"].as_u64(), Some(4..=6)))
        .map(serde_json::from_value)
        .transpose()?)
}

fn refresh_cached(ctx: &Ctx<'_>, cached: &mut Cached) -> Result<bool> {
    // Upgrade missing axes from the database once, keeping the expensive
    // transcript aggregates and the separate all-device recap intact.
    let upgrade = !cached.native_time_axes;
    if upgrade {
        if cached.report.concurrency.is_none() && cached.local_recap.requests > 0 {
            ctx.store
                .read_snapshot(|| v2::populate(ctx, &mut cached.report))?;
        }
        cached.native_time_axes = true;
    }
    let peers_changed = refresh_peers(ctx, cached)?;
    if upgrade && !peers_changed && cached.report.devices.is_some_and(|n| n > 1) {
        cached.report.recap.rhythm = tokencup_insights::rhythm(ctx, cached.report.recap.range)?;
    }
    Ok(peers_changed || upgrade)
}

fn refresh_peers(ctx: &Ctx<'_>, cached: &mut Cached) -> Result<bool> {
    Ok(ctx.store.read_snapshot(|| {
        let version = ctx.store.peer_summary_version()?;
        if cached.version < CACHE_VERSION {
            // Reuse the log-derived parts of an older report. Rebuild rankings
            // from aggregates, since they listed the modes of a model apart.
            let scope = DeviceScope {
                devices: vec![ctx.store.local_device_id()?],
                ..Default::default()
            };
            let recap = tokencup_insights::recap_scoped(
                ctx,
                cached.local_recap.range,
                RecapPeriod::Year,
                Some(&scope),
            )?;
            let local = &mut cached.local_recap;
            local.favorite_model = recap.favorite_model;
            local.fastest_model = recap.fastest_model;
            local.by_model = recap.by_model;
            local.top_project = recap.top_project;
            if let Some(session) = &mut local.longest_session {
                for key in &mut session.models {
                    *key = tokencup_model::ServiceTier::identity(key).into_owned();
                }
                session.models.sort_unstable();
                session.models.dedup();
            }
            let spans = &mut cached.local_usage.model_spans;
            for (key, (first, last)) in std::mem::take(spans) {
                let span = spans
                    .entry(tokencup_model::ServiceTier::base_key(&key))
                    .or_insert((first, last));
                span.0 = span.0.min(first);
                span.1 = span.1.max(last);
            }
            cached.version = CACHE_VERSION;
        } else if cached.peer_version == version {
            return Ok(false);
        }
        cached.report.recap = cached.local_recap.clone();
        merge_recap(ctx, &mut cached.report)?;
        v2::populate_scoped(ctx, &mut cached.report, &cached.local_usage)?;
        cached.peer_version = version;
        Ok(true)
    })?)
}

impl Cached {
    fn agent_input(&self) -> AgentInput {
        let mut report = self.report.clone();
        report.recap = self.local_recap.clone();
        AgentInput {
            report,
            sources: self.sample_sources.iter().cloned().collect(),
            fingerprint: self.fingerprint.clone(),
            logs: self.logs,
        }
    }
}

pub const STILL_SCANNING: &str =
    "Year Wrapped is still scanning transcripts. Try again when it finishes.";

/// Read the persisted report using collector cursors, without discovering transcripts.
pub fn load_collected_year(
    year: i32,
    store: &Store,
    now_ms: i64,
    open_writer: impl FnOnce() -> tokencup_store::StoreResult<Store>,
) -> Result<Option<YearWrapped>> {
    let Some(mut cached) = read_cache(store, year)? else {
        return Ok(None);
    };
    let settings = settings::load(store)?;
    let range = reporting_year(year, settings.statistics_time_zone.as_deref())?;
    if cached.fingerprint
        != Fingerprint::new(
            store,
            &settings.subscriptions,
            settings.statistics_time_zone.clone(),
        )?
        || cached.report.recap.range != range
    {
        return Ok(None);
    }
    if refresh_cached(
        &Ctx {
            store,
            now_ms,
            settings: &settings,
        },
        &mut cached,
    )? {
        open_writer()?.kv_set(&cache_key(year), &cached)?;
    }
    load_display_fields(store, &mut cached.report)?;
    Ok(Some(cached.report))
}

pub struct PendingYear(Cached);

impl PendingYear {
    /// Build the database-only report. Transcript-derived fields are `longest_sessions`,
    /// `most_compacted_sessions`, `total_compactions`, `prompts`, `prompt_chars`,
    /// `longest_prompt_chars`, `top_phrases`, `habits`, all of `swearing`,
    /// `latest_night_prompt_ms`, `peak_hour`, `scanned_harnesses`, and
    /// `recap.longest_session`. They are empty while `transcripts_pending` is true.
    pub fn prepare(year: i32, store: &Store, now_ms: i64) -> Result<Self> {
        let settings = settings::load(store)?;
        database_report(
            year,
            &Ctx {
                store,
                now_ms,
                settings: &settings,
            },
        )
        .map(Self)
    }

    pub fn report(&self, store: &Store) -> Result<YearWrapped> {
        let mut report = self.0.report.clone();
        load_display_fields(store, &mut report)?;
        Ok(report)
    }

    /// Run on a dedicated thread. The connection only reads during the scan.
    pub fn scan(
        mut self,
        store: &Store,
        discover: impl FnOnce() -> Logs,
        control: &ScanControl,
    ) -> Result<ScannedYear> {
        let deadline = Deadline {
            calendar: None,
            until: None,
            background: Some(control),
        };
        deadline.check()?;
        let logs = discover();
        deadline.check()?;
        // This separate key is never deserialized on a normal cache hit.
        if let Ok(Some(index)) = store.kv_get(&index_key(self.0.report.year)) {
            logs::restore_index(&logs.0, index);
        }
        let samples = attach_transcripts(store, &mut self.0, &logs, deadline)?;
        let mut agent = AgentCache::default();
        if !samples.is_empty() || self.0.sample_sources.is_empty() {
            agent.remember(&self.0.agent_input(), samples);
        }
        Ok(ScannedYear {
            index: logs::take_index(logs.0),
            cache: self.0,
            agent,
        })
    }
}

pub struct ScannedYear {
    index: logs::LineIndex,
    cache: Cached,
    agent: AgentCache,
}

impl ScannedYear {
    pub fn save(self, store: &mut Store, agent: &mut AgentCache) -> Result<YearWrapped> {
        let mut cache = self.cache;
        let settings = settings::load(store)?;
        if settings.statistics_time_zone != cache.fingerprint.zone {
            return Err(anyhow!("Wrapped time zone changed during scanning"));
        }
        // A project may have been hidden while its transcript was being read.
        if Fingerprint::project_stamp(store)? != cache.fingerprint.projects {
            return Err(anyhow!("Wrapped projects changed during scanning"));
        }
        refresh_peers(
            &Ctx {
                store,
                now_ms: cache.report.generated_ms,
                settings: &settings,
            },
            &mut cache,
        )?;
        let year = cache.report.year;
        store.kv_set(&cache_key(year), &cache)?;
        // A failed optimization must not discard the finished story.
        let _ = store.kv_set(&index_key(year), &self.index);
        load_display_fields(store, &mut cache.report)?;
        *agent = self.agent;
        Ok(cache.report)
    }
}

fn load_display_fields(store: &Store, report: &mut YearWrapped) -> Result<()> {
    for session in report
        .longest_sessions
        .iter_mut()
        .chain(&mut report.most_compacted_sessions)
        .chain(&mut report.swearing.angriest_session)
    {
        session.title = store
            .get_session(session.harness, &session.session_id)?
            .and_then(|row| row.title)
            .map(|title| text::mask_secrets(&title));
    }
    if let Some(session) = &mut report.recap.longest_session {
        session.title = report
            .longest_sessions
            .first()
            .and_then(|first| first.title.clone());
    }
    report.agent = store.kv_get(&agent_key(report.year))?;
    Ok(())
}

fn strip_titles(report: &mut YearWrapped) {
    // Collectors may derive a title from the first prompt.
    for session in report
        .longest_sessions
        .iter_mut()
        .chain(&mut report.most_compacted_sessions)
        .chain(&mut report.swearing.angriest_session)
    {
        session.title = None;
    }
    if let Some(session) = &mut report.recap.longest_session {
        session.title = None;
    }
}

struct AgentInput {
    report: YearWrapped,
    sources: SampleSources,
    fingerprint: Fingerprint,
    logs: LogFingerprint,
}

#[derive(Default)]
struct Aggregate {
    prompts: u64,
    prompt_chars: u64,
    longest_prompt_chars: u64,
    total_compactions: u64,
    phrases: HashMap<u64, u64>,
    names: HashMap<u64, String>,
    origins: HashMap<u64, u64>,
    habits: HashMap<String, u64>,
    swears: HashMap<String, u64>,
    swear_total: u64,
    swear_days: BTreeMap<String, u64>,
    night: Option<(u32, i64)>,
    hours: [u64; 24],
    sessions: BTreeMap<SessionKey, (WrappedSession, u64)>,
    sources: SampleSources,
    sampling: agent::Sampling,
    scanned: BTreeSet<Harness>,
}

// Numeric file summaries survive a restart. Message text, lexical samples
// and examples live only for the duration of this process.
#[derive(Default, Serialize, Deserialize)]
struct SessionStats {
    prompts: u64,
    prompt_chars: u64,
    longest_prompt_chars: u64,
    phrases: HashMap<u64, u64>,
    habits: HashMap<String, u64>,
    swears: HashMap<String, u64>,
    swear_total: u64,
    swear_days: BTreeMap<String, u64>,
    night: Option<(u32, i64)>,
    hours: [u64; 24],
    #[serde(skip)]
    names: HashMap<u64, String>,
    #[serde(skip)]
    samples: Vec<String>,
    #[serde(skip)]
    examples: Vec<String>,
}

fn phrase_id(name: &str) -> u64 {
    let mut h = DefaultHasher::new();
    name.hash(&mut h);
    h.finish()
}

impl SessionStats {
    fn collect(&mut self, raw: &mut Vec<(i64, String)>, deadline: Deadline<'_>) {
        let samples = &mut self.samples;
        let mut raw = std::mem::take(raw);
        raw.sort_by_key(|(ms, _)| *ms);
        for (ms, prompt) in raw {
            if deadline.expired() {
                return;
            }
            let local = match deadline.calendar {
                Some(calendar) => calendar.wall_time(ms),
                None => Local
                    .timestamp_millis_opt(ms)
                    .single()
                    .map(|t| t.naive_local()),
            };
            self.prompts += 1;
            if let Some(time) = local {
                self.hours[time.hour() as usize] += 1;
                let seconds = time.num_seconds_from_midnight();
                let night_order = if time.hour() < 6 {
                    seconds + 86_400
                } else {
                    seconds
                };
                if time.hour() >= 22 || time.hour() < 6 {
                    self.night = self.night.max(Some((night_order, ms)));
                }
            }
            let normalized = normalize(&prompt);
            let chars = normalized.chars().count() as u64;
            self.prompt_chars += chars;
            self.longest_prompt_chars = self.longest_prompt_chars.max(chars);
            // Long pasted text can contribute length, but isn't used for
            // catchphrases, habits, or lexical content analysis.
            if chars > 0 {
                samples.push(agent::sample_text(&normalized));
            }
            if chars == 0 || chars > 200 {
                continue;
            }
            let folded = fold(&normalized);
            if folded.chars().count() <= 20 && !folded.contains("[redacted]") {
                let name = text::mask_swears(&folded);
                let hash = phrase_id(&name);
                self.names.insert(hash, name);
                *self.phrases.entry(hash).or_default() += 1;
            }
            for name in habit_names(&folded) {
                *self.habits.entry(name.to_owned()).or_default() += 1;
            }
            let mut count = 0;
            for word in swear_words(&folded) {
                *self.swears.entry(word).or_default() += 1;
                count += 1;
            }
            if count > 0 {
                agent::record_example(&mut self.examples, &normalized);
                if let Some(time) = local {
                    *self.swear_days.entry(time.date().to_string()).or_default() += count;
                }
                self.swear_total += count;
            }
        }
        agent::bound_samples(samples);
    }
}

impl Aggregate {
    fn record(
        &mut self,
        harness: Harness,
        mut session: Session,
        source: u64,
        deadline: Deadline<'_>,
    ) {
        let (Some(started_ms), Some(ended_ms)) = (session.first, session.last) else {
            return;
        };
        if !session.in_year {
            return;
        }
        let user_turns = session.turn_count().try_into().unwrap_or(u32::MAX);
        let key = (harness, session.id);
        // Forked logs may start with the same native session ID. File readers
        // finish in arbitrary order, so rank a stable representative and
        // keep its sample source together with it. Count all records as before.
        let preferred = self.sessions.get(&key).is_none_or(|(old, _)| {
            (
                session.active_ms,
                session.compactions,
                user_turns,
                ended_ms,
                source,
            ) > (
                old.duration_ms,
                old.compactions,
                old.user_turns,
                old.ended_ms,
                self.sources[&key],
            )
        });
        let stats = session.stats.unwrap_or_else(|| {
            let mut stats = Box::<SessionStats>::default();
            stats.collect(&mut session.prompts, deadline);
            stats
        });
        let sample = preferred
            && self
                .sampling
                .rank(&key, session.active_ms, session.compactions);
        let prompts = sample.then_some(stats.samples);
        let examples = stats.examples;
        let swears = stats.swear_total;
        self.prompts += stats.prompts;
        self.prompt_chars += stats.prompt_chars;
        self.longest_prompt_chars = self.longest_prompt_chars.max(stats.longest_prompt_chars);
        self.night = self.night.max(stats.night);
        for (dst, n) in self.hours.iter_mut().zip(stats.hours) {
            *dst += n;
        }
        self.names.extend(stats.names);
        for (hash, count) in stats.phrases {
            *self.phrases.entry(hash).or_default() += count;
            self.origins.entry(hash).or_insert(source);
        }
        for (key, n) in stats.habits {
            *self.habits.entry(key).or_default() += n;
        }
        for (key, n) in stats.swears {
            *self.swears.entry(key).or_default() += n;
        }
        for (key, n) in stats.swear_days {
            *self.swear_days.entry(key).or_default() += n;
        }
        self.total_compactions += u64::from(session.compactions);
        self.swear_total += swears;
        if !preferred {
            return;
        }
        self.sampling.record(&key, swears, prompts, examples);
        self.sources.insert(key.clone(), source);
        self.sessions.insert(
            key.clone(),
            (
                WrappedSession {
                    harness,
                    session_id: key.1,
                    project_id: None,
                    project_name: None,
                    title: None,
                    started_ms,
                    ended_ms,
                    duration_ms: session.active_ms,
                    user_turns,
                    requests: 0,
                    tokens: 0,
                    cost_usd: 0.0,
                    compactions: session.compactions,
                },
                swears,
            ),
        );
    }
}

fn attach_transcripts(
    store: &Store,
    cache: &mut Cached,
    logs: &Logs,
    deadline: Deadline<'_>,
) -> Result<agent::Samples> {
    let calendar = tokencup_insights::ReportCalendar::for_zone(cache.fingerprint.zone.as_deref());
    let deadline = Deadline {
        calendar: Some(&calendar),
        ..deadline
    };
    let report = &mut cache.report;
    let range = report.recap.range;
    let mut aggregate = Aggregate::default();
    let hidden: BTreeSet<_> = store
        .project_records()?
        .into_iter()
        .filter(|project| project.hidden)
        .map(|project| project.id)
        .collect();
    let mut store_error = None;
    let sources: Vec<_> = logs.0.iter().map(Input::source_key).collect();
    let mut resume =
        checkpoint::Resume::new(report.year, report.generated_ms, range, logs, deadline);
    logs::visit(
        &logs.0,
        range,
        deadline,
        &mut resume,
        |index, harness, session| {
            aggregate.scanned.insert(harness);
            if !hidden.is_empty() {
                match store.get_session(harness, &session.id) {
                    Ok(meta)
                        if meta
                            .as_ref()
                            .and_then(|row| row.project_id.as_ref())
                            .is_some_and(|id| hidden.contains(id)) =>
                    {
                        return
                    }
                    Ok(_) => {}
                    Err(error) => {
                        store_error = Some(error);
                        return;
                    }
                }
            }
            aggregate.record(harness, session, sources[index], deadline);
        },
    );
    deadline.check()?;
    if let Some(error) = store_error {
        return Err(error.into());
    }

    let mut sessions: Vec<_> = aggregate
        .sessions
        .values()
        .map(|(session, _)| session)
        .collect();
    sessions.sort_by_key(|s| Reverse(s.duration_ms));
    let mut longest_sessions: Vec<WrappedSession> = sessions
        .iter()
        .take_while(|s| s.duration_ms > 0)
        .take(3)
        .map(|s| (*s).clone())
        .collect();
    sessions.sort_by_key(|s| Reverse(s.compactions));
    let mut most_compacted_sessions: Vec<WrappedSession> = sessions
        .into_iter()
        .filter(|s| s.compactions > 0)
        .take(3)
        .cloned()
        .collect();
    let (angriest_day, angriest_day_count) = aggregate
        .swear_days
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map_or((None, 0), |(day, count)| (Some(day), count));
    let mut angriest_session = aggregate
        .sessions
        .into_values()
        .filter(|(_, count)| *count > 0)
        .max_by_key(|(s, count)| (*count, Reverse(s.harness), Reverse(s.session_id.clone())))
        .map(|(session, _)| session);
    // Only the ranked local sessions are shown or sampled. Fetch usage with
    // the same query as the session view, without enumerating the entire year.
    let mut usage = BTreeMap::new();
    for session in longest_sessions
        .iter_mut()
        .chain(&mut most_compacted_sessions)
        .chain(&mut angriest_session)
    {
        let key = (session.harness, session.session_id.clone());
        if let std::collections::btree_map::Entry::Vacant(entry) = usage.entry(key.clone()) {
            entry.insert(store.wrapped_session_usage(range, key.0, &key.1)?);
        }
        if let Some(row) = &usage[&key] {
            session.requests = row.requests;
            session.tokens = row.tokens.total();
            session.cost_usd = row.cost_usd;
            session.project_id.clone_from(&row.meta.project_id);
            session.project_name = row.project_name.as_deref().map(text::mask_secrets);
            session.title = row.meta.title.as_deref().map(text::mask_secrets);
            session.started_ms = session.started_ms.min(row.meta.started_ms);
            session.ended_ms = session.ended_ms.max(row.meta.last_active_ms);
        }
    }
    let peak_hour = aggregate
        .hours
        .into_iter()
        .enumerate()
        .filter(|(_, count)| *count > 0)
        .max_by_key(|&(hour, count)| (count, Reverse(hour)))
        .map(|(hour, _)| hour as u8);
    report.recap.longest_session = longest_sessions.first().map(|session| {
        let usage = usage[&(session.harness, session.session_id.clone())].as_ref();
        SessionSummary {
            harness: session.harness,
            session_id: session.session_id.clone(),
            cwd: None,
            project_id: session.project_id.clone(),
            project_name: session.project_name.clone(),
            title: session.title.clone(),
            git_branch: usage.and_then(|row| row.meta.git_branch.clone()),
            started_ms: session.started_ms,
            last_active_ms: session.ended_ms,
            cost_usd: session.cost_usd,
            estimated_cost_usd: usage
                .map(|row| row.estimated_cost_usd)
                .filter(|cost| *cost > 0.0),
            unpriced_requests: usage
                .map(|row| row.unpriced_requests)
                .filter(|count| *count != 0),
            tokens: usage.map_or(Default::default(), |row| row.tokens),
            requests: session.requests,
            models: usage.map_or_else(Vec::new, |row| row.models.clone()),
            tool_calls: usage.map_or(0, |row| row.tool_calls.try_into().unwrap_or(u32::MAX)),
            rating: usage.and_then(|row| row.rating),
            busy_ms: usage.and_then(|row| row.busy_ms),
            awaiting_user_ms: usage.and_then(|row| row.awaiting_user_ms),
            device_id: None,
            imported_from: usage.and_then(|row| row.imported_from.clone()),
            parent_session_id: None,
            agent_role: None,
            agent_path: None,
            session_kind: None,
            efforts: None,
            child_count: None,
            own: None,
            children: None,
            matched_child_ids: None,
            agent_breakdown: None,
            matched_agent_ids: None,
        }
    });
    let sources: SampleSources = longest_sessions
        .iter()
        .chain(&most_compacted_sessions)
        .chain(&angriest_session)
        .filter_map(|session: &WrappedSession| {
            let key = (session.harness, session.session_id.clone());
            Some((key.clone(), *aggregate.sources.get(&key)?))
        })
        .collect();
    report.longest_sessions = longest_sessions;
    report.most_compacted_sessions = most_compacted_sessions;
    report.total_compactions = aggregate.total_compactions;
    report.prompts = aggregate.prompts;
    report.prompt_chars = aggregate.prompt_chars;
    report.longest_prompt_chars = aggregate.longest_prompt_chars;
    report.top_phrases = checkpoint::top_phrases(
        aggregate.phrases,
        aggregate.names,
        aggregate.origins,
        store,
        report.year,
        logs,
        deadline,
    )?;
    report.habits = top_counts(aggregate.habits, 1, 6);
    report.swearing = WrappedSwearing {
        total: aggregate.swear_total,
        top: top_counts(aggregate.swears, 1, 10),
        angriest_day,
        angriest_day_count,
        angriest_session,
    };
    report.latest_night_prompt_ms = aggregate.night.map(|(_, ms)| ms);
    report.peak_hour = peak_hour;
    report.scanned_harnesses = aggregate.scanned.into_iter().collect();
    report.transcripts_pending = None;
    cache
        .local_recap
        .longest_session
        .clone_from(&report.recap.longest_session);
    strip_titles(report);
    if let Some(session) = &mut cache.local_recap.longest_session {
        session.title = None;
    }
    let samples = if resume.reused() {
        // Rebuild only the winning examples if an agent digest is requested.
        agent::Samples::default()
    } else {
        aggregate
            .sampling
            .finish()
            .complete(report, &sources, logs, deadline)?
    };
    deadline.check()?;
    cache.sample_sources = sources.into_iter().collect();
    cache.logs = logs.fingerprint();
    Ok(samples)
}

fn database_report(year: i32, ctx: &Ctx<'_>) -> Result<Cached> {
    let range = reporting_year(year, ctx.settings.statistics_time_zone.as_deref())?;
    let store = ctx.store;
    let fingerprint = Fingerprint::new(
        store,
        &ctx.settings.subscriptions,
        ctx.settings.statistics_time_zone.clone(),
    )?;
    let (report, local_recap, local_usage, peer_version) = store.read_snapshot(|| {
        let scope = DeviceScope {
            devices: vec![store.local_device_id()?],
            ..DeviceScope::default()
        };
        let mut recap =
            tokencup_insights::recap_scoped(ctx, range, RecapPeriod::Year, Some(&scope))?;
        recap.longest_session = None;
        let mut report = YearWrapped {
            year,
            generated_ms: ctx.now_ms,
            recap,
            longest_sessions: Vec::new(),
            most_compacted_sessions: Vec::new(),
            total_compactions: 0,
            prompts: 0,
            prompt_chars: 0,
            longest_prompt_chars: 0,
            top_phrases: Vec::new(),
            habits: Vec::new(),
            swearing: WrappedSwearing {
                total: 0,
                top: Vec::new(),
                angriest_day: None,
                angriest_day_count: 0,
                angriest_session: None,
            },
            latest_night_prompt_ms: None,
            peak_hour: None,
            scanned_harnesses: Vec::new(),
            agent: None,
            capture_since_ms: None,
            persona_v2: None,
            money: None,
            models: None,
            concurrency: None,
            autonomy: None,
            tools: None,
            code: None,
            session_facts: None,
            waiting: None,
            busiest_week: None,
            weekend_share: None,
            months: None,
            devices: None,
            transcripts_pending: Some(true),
        };
        let local_usage = v2::populate(ctx, &mut report)?;
        let local_recap = report.recap.clone();
        merge_recap(ctx, &mut report)?;
        v2::populate_scoped(ctx, &mut report, &local_usage)?;
        Ok((
            report,
            local_recap,
            local_usage,
            store.peer_summary_version()?,
        ))
    })?;
    Ok(Cached {
        version: CACHE_VERSION,
        fingerprint,
        logs: LogFingerprint::default(),
        report,
        sample_sources: Vec::new(),
        native_time_axes: true,
        local_recap,
        local_usage,
        peer_version,
    })
}

fn top_counts(counts: HashMap<String, u64>, minimum: u64, limit: usize) -> Vec<NamedCount> {
    let mut counts: Vec<_> = counts
        .into_iter()
        .filter(|(_, count)| *count >= minimum)
        .map(|(name, count)| NamedCount { name, count })
        .collect();
    counts.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));
    counts.truncate(limit);
    counts
}

#[cfg(test)]
mod tests;
