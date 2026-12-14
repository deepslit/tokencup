//! The release-mode, headless half of tools/perf_replay.py.

use std::error::Error;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::Instant;

use chrono::{Datelike, Days, Local, Months, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
use tauri::{WebviewWindow, WebviewWindowBuilder};
use tokencup_insights::{history, settings, Ctx};
use tokencup_model::{
    BreakdownBy, BreakdownRow, Harness, ProjectRule, ProjectRuleAction, ProjectSummary,
    RequestQuery, RequestSort, RequestStatus, SeriesBucket, SessionQuery, TimeRange,
};
use tokencup_quota::providers::{Secret, SecretResult, SecretStore};

use crate::contract_tests::invoke_body;
use crate::state::AppState;

const HOUR: i64 = 3_600_000;
const DAY: i64 = 24 * HOUR;
const SAMPLES: usize = 5;
type Result<T> = std::result::Result<T, Box<dyn Error>>;

struct NoSecrets;

impl SecretStore for NoSecrets {
    fn get(&self, _: &str) -> SecretResult<Option<Secret>> {
        Ok(None)
    }

    fn set(&self, _: &str, _: &str) -> SecretResult<()> {
        Err("Read-only replay")
    }

    fn delete(&self, _: &str) -> SecretResult<()> {
        Err("Read-only replay")
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Replay {
    generated_ms: i64,
    entries: Vec<Entry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    command: &'static str,
    args: Value,
    response: Value,
    duration_ms: f64,
}

impl Replay {
    fn capture(
        &mut self,
        window: &WebviewWindow<MockRuntime>,
        command: &'static str,
        args: Value,
    ) -> Result<&Value> {
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.command == command && entry.args == args)
        {
            return Ok(&self.entries[index].response);
        }

        let invoke = |args| {
            invoke_body(window, command, args)
                .map_err(|_| format!("{command} failed during replay"))
        };
        invoke(args.clone())?;
        let mut samples = [0.0; SAMPLES];
        let mut response = Value::Null;
        for (index, sample) in samples.iter_mut().enumerate() {
            let payload = args.clone();
            let start = Instant::now();
            let body = invoke(payload)?;
            *sample = start.elapsed().as_secs_f64() * 1_000.0;
            // Time the command through IPC encoding. Decode the saved result outside the sample.
            if index == SAMPLES - 1 {
                response = body.deserialize()?;
            }
        }
        samples.sort_by(f64::total_cmp);
        self.entries.push(Entry {
            command,
            args,
            response,
            duration_ms: samples[SAMPLES / 2],
        });
        Ok(&self.entries[self.entries.len() - 1].response)
    }
}

fn range(from_ms: i64, to_ms: i64) -> TimeRange {
    TimeRange { from_ms, to_ms }
}

fn midnight(day: NaiveDate) -> Result<i64> {
    day.and_hms_opt(0, 0, 0)
        .and_then(|dt| dt.and_local_timezone(Local).earliest())
        .map(|dt| dt.timestamp_millis())
        .ok_or_else(|| "Could not resolve local midnight".into())
}

fn snapshot_state(snapshot: PathBuf, generated_ms: i64) -> Result<AppState> {
    let mut state = AppState::open_replay(snapshot)?;
    state.providers.set_test_secrets(NoSecrets);
    let reader = state.writer.get_mut().map_err(|_| "Database unavailable")?;
    for source in state.history.get_mut().map_err(|_| "History unavailable")? {
        history::update_usage(reader, source)?;
    }
    let status = state
        .status
        .get_mut()
        .map_err(|_| "Sync status unavailable")?;
    status.syncing = false;
    for source in &mut status.sources {
        source.detected = source.last_sync_ms.is_some();
    }
    let prefs = settings::load(reader)?;
    *state.live.get_mut().map_err(|_| "Live stats unavailable")? =
        state.subscription_usage.live_local_with_speeds(&Ctx {
            store: reader,
            now_ms: generated_ms,
            settings: &prefs,
        })?;
    Ok(state)
}

fn capture_analytics(
    replay: &mut Replay,
    window: &WebviewWindow<MockRuntime>,
    selected: TimeRange,
    previous: TimeRange,
) -> Result<()> {
    for (bucket, group_by) in [
        (SeriesBucket::Auto, None),
        (SeriesBucket::Auto, Some(BreakdownBy::Model)),
        (SeriesBucket::Auto, Some(BreakdownBy::Harness)),
        (SeriesBucket::Hour, None),
    ] {
        replay.capture(
            window,
            "get_series",
            json!({"range": selected, "bucket": bucket, "groupBy": group_by}),
        )?;
    }

    let harness_rows = Vec::<BreakdownRow>::deserialize(replay.capture(
        window,
        "get_breakdown",
        json!({"range": selected, "by": BreakdownBy::Harness}),
    )?)?;
    for (range, by) in [
        (selected, BreakdownBy::Model),
        (selected, BreakdownBy::Project),
        (previous, BreakdownBy::Model),
    ] {
        replay.capture(window, "get_breakdown", json!({"range": range, "by": by}))?;
    }

    let harness_filters = harness_rows
        .into_iter()
        .flat_map(|row| row.harnesses)
        .map(|harness| (Some(harness), None));
    for (harness, status) in [(None, None), (None, Some(RequestStatus::Error))]
        .into_iter()
        .chain(harness_filters)
    {
        let query = RequestQuery {
            range: selected,
            harness,
            model: None,
            project_id: None,
            session_id: None,
            status,
            sort: Some(RequestSort::Newest),
            limit: 50,
            offset: 0,
            cursor: None,
        };
        let Value::Object(mut query) = serde_json::to_value(query)? else {
            return Err("Expected a request query object".into());
        };
        // The dashboard omits these filters entirely and sends the other unset filters as null.
        for omitted in ["model", "projectId", "sessionId"] {
            query.remove(omitted);
        }
        replay.capture(window, "get_requests", json!({"query": query}))?;
    }
    Ok(())
}

fn capture_pages(window: &WebviewWindow<MockRuntime>, now: i64, day: NaiveDate) -> Result<Replay> {
    let mut replay = Replay {
        generated_ms: now,
        entries: Vec::new(),
    };
    for command in [
        "get_settings",
        "get_sync_status",
        "get_quotas",
        "get_live",
        "get_live_sessions",
        "get_resources",
        "get_providers",
        "get_devices",
        "get_history_sources",
        "get_project_suggestions",
        "get_detected_plans",
    ] {
        replay.capture(window, command, json!({}))?;
    }
    replay.capture(window, "get_subscription_history", json!({"cycles": 12}))?;

    // Match rangeFor, last90/lastYear, and the separate rolling year in ProjectsSettings.
    let end = midnight(day)? + DAY;
    let hour_end = (now.div_euclid(HOUR) + 1) * HOUR;
    for days in [1, 7, 30, 365] {
        let selected = range(end - days * DAY, end);
        let previous = range(selected.from_ms - days * DAY, selected.from_ms);
        capture_analytics(&mut replay, window, selected, previous)?;
        let args = json!({"range": selected});
        for command in ["get_overview", "get_model_stats", "get_subscription_roi"] {
            replay.capture(window, command, args.clone())?;
        }
        let projects: Vec<ProjectSummary> =
            serde_json::from_value(replay.capture(window, "get_projects", args)?.clone())?;
        // get_projects is already ranked in sidebar order. Include each preset's default selection.
        for project in projects.iter().take(20) {
            replay.capture(
                window,
                "get_project",
                json!({"id": project.id, "range": selected}),
            )?;
            for (query_range, limit) in [(None, 200), (Some(selected), 2_000)] {
                let query = SessionQuery {
                    range: query_range,
                    project_id: Some(project.id.clone()),
                    limit,
                    ..SessionQuery::default()
                };
                replay.capture(window, "get_sessions", json!({"query": query}))?;
            }
        }

        // SessionsPage expands the same query in 60-row steps, with offset always zero.
        for limit in [60, 120, 180] {
            let query = SessionQuery {
                range: Some(selected),
                limit,
                ..SessionQuery::default()
            };
            replay.capture(window, "get_sessions", json!({"query": query}))?;
        }
    }

    replay.capture(
        window,
        "get_projects",
        json!({"range": range(end - 90 * DAY, end)}),
    )?;
    let settings_year = range(now - 365 * DAY, now + DAY);
    replay.capture(window, "get_projects", json!({"range": settings_year}))?;
    let rules: Vec<ProjectRule> = serde_json::from_value(
        replay
            .capture(window, "get_project_rules", json!({}))?
            .clone(),
    )?;
    for rule in &rules {
        // Settings renders names for merged and hidden projects as the list loads.
        let id = match &rule.action {
            ProjectRuleAction::Merge { project_ids, .. } => project_ids.first(),
            ProjectRuleAction::Hide { project_id, .. } => Some(project_id),
            _ => None,
        };
        if let Some(id) = id {
            replay.capture(
                window,
                "get_project",
                json!({"id": id, "range": settings_year}),
            )?;
        }
    }
    let recent = range(hour_end - DAY, hour_end);
    replay.capture(
        window,
        "get_series",
        json!({"range": recent, "bucket": SeriesBucket::Hour, "groupBy": null}),
    )?;
    let query = SessionQuery {
        range: Some(recent),
        limit: 500,
        ..SessionQuery::default()
    };
    replay.capture(window, "get_sessions", json!({"query": query}))?;
    for harness in Harness::ALL {
        let query = SessionQuery {
            range: Some(range(end - 7 * DAY, end)),
            harness: Some(harness),
            limit: 60,
            ..SessionQuery::default()
        };
        replay.capture(window, "get_sessions", json!({"query": query}))?;
    }
    for range in [recent, range(hour_end - 8 * DAY, hour_end - DAY)] {
        replay.capture(window, "get_model_stats", json!({"range": range}))?;
    }

    // Recap uses local calendar boundaries, independent of the shared range picker.
    let monday = day - Days::new(u64::from(day.weekday().num_days_from_monday()));
    let month = day.with_day(1).ok_or("Could not resolve month start")?;
    let quarter = month - Months::new(month.month0() % 3);
    let year = month - Months::new(month.month0());
    for (period, from, to) in [
        ("day", day, day + Days::new(1)),
        ("week", monday, monday + Days::new(7)),
        ("month", month, month + Months::new(1)),
        ("quarter", quarter, quarter + Months::new(3)),
        ("year", year, year + Months::new(12)),
    ] {
        let window_range = range(midnight(from)?, midnight(to)?);
        replay.capture(
            window,
            "get_recap",
            json!({"range": window_range, "period": period}),
        )?;
    }
    Ok(replay)
}

#[test]
#[ignore = "run through tools/perf_replay.py with a local read-only backup"]
fn export() -> Result<()> {
    let temp = PathBuf::from(std::env::var_os("TOKENCUP_REPLAY_TEMP").ok_or("Missing backup dir")?)
        .canonicalize()?;
    let dev = temp.parent().ok_or("Missing .dev directory")?;
    if dev.file_name().is_none_or(|name| name != ".dev")
        || !temp
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("b53-replay-"))
    {
        return Err("Expected a b53-replay-* directory under .dev".into());
    }
    let perf = dev.join("perf");
    std::fs::create_dir_all(&perf)?;
    if perf.canonicalize()? != perf {
        return Err("Expected the output directory inside .dev".into());
    }

    let now = Local::now();
    let state = snapshot_state(temp.join("snapshot.db"), now.timestamp_millis())?;
    let app = mock_builder()
        .manage(state)
        .invoke_handler(crate::command_handler())
        .build(mock_context(noop_assets()))?;
    let window = WebviewWindowBuilder::new(&app, "main", Default::default()).build()?;
    let replay = capture_pages(&window, now.timestamp_millis(), now.date_naive())?;
    let mut file = tempfile::NamedTempFile::new_in(&perf)?;
    let mut writer = BufWriter::new(file.as_file_mut());
    serde_json::to_writer(&mut writer, &replay)?;
    writer.flush()?;
    drop(writer);
    let bytes = file.as_file().metadata()?.len();
    file.persist(perf.join("replay.json"))
        .map_err(|err| err.error)?;
    let slowest = replay
        .entries
        .iter()
        .map(|entry| entry.duration_ms)
        .fold(0.0, f64::max);
    println!(
        "replay.json: {bytes} bytes, {} entries, highest warm p50 {slowest:.2} ms",
        replay.entries.len()
    );
    for command in ["get_series", "get_breakdown", "get_requests"] {
        let entries = replay
            .entries
            .iter()
            .filter(|entry| entry.command == command);
        if let Some(slowest) = entries
            .clone()
            .max_by(|a, b| a.duration_ms.total_cmp(&b.duration_ms))
        {
            println!("{command}: highest warm p50 {:.2} ms", slowest.duration_ms);
        }
        for entry in entries.filter(|entry| entry.duration_ms > 20.0) {
            println!("{command}: {:.2} ms for {}", entry.duration_ms, entry.args);
        }
    }
    Ok(())
}
