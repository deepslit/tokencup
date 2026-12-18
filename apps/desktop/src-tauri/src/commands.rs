use std::io::{Cursor, Write};
use std::time::Instant;

use base64::{prelude::BASE64_STANDARD, Engine};
use tauri::{AppHandle, Manager, Runtime, State, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tokencup_insights as insights;
use tokencup_model::{
    AppSettings, BreakdownBy, CommitPage, CommitQuery, DetectedPlan, DeviceScope, GitProject,
    GitSummary, Harness, HeatmapCell, LiveStats, MergeCandidate, ProjectRule, ProjectSuggestion,
    ProjectSummary, QuotaModelWeight, QuotaShareGroup, QuotaView, QuotaWindowKind, RecapPeriod,
    RecapReport, RequestQuery, ResourceSnapshot, RhythmCell, SeriesBucket, SessionQuery,
    SubscriptionRoi, SyncStatus, TimeRange,
};
use tokio::sync::oneshot;

use crate::analytics::{self, AnalyticsQuery};
use crate::state::{self, AppState, CommandResult};
use crate::{quota, sync, windows};

#[tauri::command(rename_all = "camelCase")]
pub async fn get_overview<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    scope: Option<DeviceScope>,
) -> CommandResult<tauri::ipc::InvokeResponseBody> {
    state::read_with_state(app, "get_overview", move |state, ctx| {
        analytics::overview(&state.overview, ctx, range, scope.as_ref())
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_projects<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    scope: Option<DeviceScope>,
) -> CommandResult<tauri::ipc::InvokeResponseBody> {
    analytics::read(app, "get_projects", AnalyticsQuery::Projects(range), scope).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_project<R: Runtime>(
    app: AppHandle<R>,
    id: String,
    range: TimeRange,
    scope: Option<DeviceScope>,
) -> CommandResult<Option<ProjectSummary>> {
    state::read(app, "get_project", move |ctx| {
        insights::project_scoped(ctx, &id, range, scope.as_ref())
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_git_projects<R: Runtime>(app: AppHandle<R>) -> CommandResult<Vec<GitProject>> {
    state::read_with_state(app, "get_git_projects", |state, ctx| {
        let enabled = tokencup_store::git::enabled_projects(ctx.settings);
        let mut projects = ctx
            .store
            .git_project_statuses(enabled)
            .map_err(state::store_error)?;
        state.git.statuses(&mut projects);
        if !enabled.is_empty() {
            state.git.request(None, true);
        }
        Ok(projects)
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_commits<R: Runtime>(
    app: AppHandle<R>,
    query: CommitQuery,
    scope: Option<DeviceScope>,
) -> CommandResult<CommitPage> {
    state::read_with_state(app, "get_commits", move |state, ctx| {
        let view = state
            .git
            .cache
            .read(ctx, query.range, scope.as_ref())
            .map_err(state::store_error)?;
        if view.summary().enabled {
            request_git(state, scope.as_ref());
        }
        Ok(view.commits(&query))
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_git_summary<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    scope: Option<DeviceScope>,
) -> CommandResult<GitSummary> {
    state::read_with_state(app, "get_git_summary", move |state, ctx| {
        let view = state
            .git
            .cache
            .read(ctx, range, scope.as_ref())
            .map_err(state::store_error)?;
        if view.summary().enabled {
            request_git(state, scope.as_ref());
        }
        Ok(view.summary().clone())
    })
    .await
}

fn request_git(state: &AppState, scope: Option<&DeviceScope>) {
    state.git.request(
        scope
            .and_then(|scope| scope.project_id.as_ref())
            .map(std::slice::from_ref),
        true,
    );
}

#[tauri::command(rename_all = "camelCase")]
pub async fn merge_projects<R: Runtime>(
    app: AppHandle<R>,
    ids: Vec<String>,
    name: Option<String>,
) -> CommandResult<ProjectRule> {
    state::write_project(app, move |store| store.merge_projects(&ids, name)).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn split_project<R: Runtime>(
    app: AppHandle<R>,
    path: String,
) -> CommandResult<ProjectRule> {
    state::write_project(app, move |store| store.split_project(&path)).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn rename_project<R: Runtime>(
    app: AppHandle<R>,
    id: String,
    name: String,
) -> CommandResult<ProjectRule> {
    state::write_project(app, move |store| store.rename_project(&id, &name)).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn set_project_hidden<R: Runtime>(
    app: AppHandle<R>,
    id: String,
    hidden: bool,
) -> CommandResult<ProjectRule> {
    state::write_project(app, move |store| store.set_project_hidden(&id, hidden)).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_project_rules<R: Runtime>(app: AppHandle<R>) -> CommandResult<Vec<ProjectRule>> {
    state::read(app, "get_project_rules", |ctx| ctx.store.project_rules()).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn delete_project_rule<R: Runtime>(app: AppHandle<R>, id: String) -> CommandResult<bool> {
    state::write_project(app, move |store| store.delete_project_rule(&id)).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_project_suggestions<R: Runtime>(
    app: AppHandle<R>,
) -> CommandResult<Vec<ProjectSuggestion>> {
    state::read(
        app,
        "get_project_suggestions",
        insights::project_suggestions,
    )
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_merge_candidates<R: Runtime>(
    app: AppHandle<R>,
    project_id: String,
) -> CommandResult<Vec<MergeCandidate>> {
    state::read(app, "get_merge_candidates", move |ctx| {
        ctx.store.project_merge_candidates(&project_id)
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_sessions<R: Runtime>(
    app: AppHandle<R>,
    query: SessionQuery,
    scope: Option<DeviceScope>,
) -> CommandResult<tauri::ipc::InvokeResponseBody> {
    analytics::read(app, "get_sessions", AnalyticsQuery::Sessions(query), scope).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn rate_session<R: Runtime>(
    app: AppHandle<R>,
    harness: Harness,
    session_id: String,
    rating: Option<i8>,
) -> CommandResult<()> {
    if rating.is_some_and(|rating| !matches!(rating, -1 | 1)) {
        return Err("Rating must be 1, -1, or null".into());
    }
    let updated = state::write(app, move |store| {
        store.set_session_rating(harness, &session_id, rating)
    })
    .await?;
    if !updated {
        return Err("session_not_found".into());
    }
    Ok(())
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_model_stats<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    scope: Option<DeviceScope>,
) -> CommandResult<tauri::ipc::InvokeResponseBody> {
    analytics::read(app, "get_model_stats", AnalyticsQuery::Models(range), scope).await
}

// Keep cache keys identical across click order and duplicate inputs.
fn exclusions(harnesses: Option<Vec<Harness>>) -> Vec<Harness> {
    let mut result = harnesses.unwrap_or_default();
    result.sort_unstable();
    result.dedup();
    result
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_requests<R: Runtime>(
    app: AppHandle<R>,
    mut query: RequestQuery,
    scope: Option<DeviceScope>,
    exclude_harnesses: Option<Vec<Harness>>,
) -> CommandResult<tauri::ipc::InvokeResponseBody> {
    query.limit = query.limit.min(500);
    query.sort = Some(query.sort.unwrap_or_default());
    analytics::read(
        app,
        "get_requests",
        AnalyticsQuery::Requests(query, exclusions(exclude_harnesses)),
        scope,
    )
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_breakdown<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    by: BreakdownBy,
    scope: Option<DeviceScope>,
    exclude_harnesses: Option<Vec<Harness>>,
) -> CommandResult<tauri::ipc::InvokeResponseBody> {
    analytics::read(
        app,
        "get_breakdown",
        AnalyticsQuery::Breakdown(range, by, exclusions(exclude_harnesses)),
        scope,
    )
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_series<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    bucket: Option<SeriesBucket>,
    group_by: Option<BreakdownBy>,
    scope: Option<DeviceScope>,
) -> CommandResult<tauri::ipc::InvokeResponseBody> {
    analytics::read(
        app,
        "get_series",
        AnalyticsQuery::Series(range, bucket.unwrap_or_default(), group_by),
        scope,
    )
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_quotas<R: Runtime>(
    app: AppHandle<R>,
) -> CommandResult<tauri::ipc::InvokeResponseBody> {
    state::read_with_state(app, "get_quotas", |state, ctx| {
        let views = state
            .subscription_usage
            .quotas(ctx)
            .map_err(state::store_error)?;
        state.encode_quotas(views)
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_quota_shares<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    group: QuotaShareGroup,
    window: Option<QuotaWindowKind>,
    scope: Option<DeviceScope>,
) -> CommandResult<tauri::ipc::InvokeResponseBody> {
    state::read_with_state(app, "get_quota_shares", move |state, ctx| {
        let shares = state
            .quota_shares
            .read(ctx, range, group, window, scope.as_ref())
            .map_err(state::store_error)?;
        state.encode_shares(shares)
    })
    .await
}

#[tauri::command]
pub async fn get_quota_weights<R: Runtime>(
    app: AppHandle<R>,
) -> CommandResult<Vec<QuotaModelWeight>> {
    state::read(app, "get_quota_weights", |ctx| {
        insights::quota_share::weights(ctx.store)
    })
    .await
}

/// Notify the quota scheduler when the dashboard mounts the Quotas page.
#[tauri::command]
pub fn quotas_page_opened(state: State<'_, AppState>) {
    let _ = state.quota.send(quota::Request::QuotasPageOpened);
}

#[tauri::command(rename_all = "camelCase")]
pub async fn refresh_quotas<R: Runtime>(app: AppHandle<R>) -> CommandResult<Vec<QuotaView>> {
    let (reply, response) = oneshot::channel();
    app.state::<AppState>()
        .quota
        .send(quota::Request::Refresh(reply))
        .map_err(|_| "Quota worker unavailable")?;
    tokio::time::timeout(std::time::Duration::from_secs(120), response)
        .await
        .map_err(|_| "Quota refresh timed out")?
        .map_err(|_| "Quota worker stopped")?
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_live<R: Runtime>(app: AppHandle<R>) -> CommandResult<LiveStats> {
    let start = Instant::now();
    let cached = {
        let _cpu = crate::cpu::measure("get_live");
        app.state::<AppState>().immediate_live(state::now_ms())?
    };
    if let Some(live) = cached {
        state::warn_if_slow_read("get_live", start);
        return Ok(live);
    }
    state::on_read_worker(app, "get_live", AppState::live_stats).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_resources<R: Runtime>(app: AppHandle<R>) -> CommandResult<ResourceSnapshot> {
    state::on_read_worker(app, "get_resources", |state| {
        let mut sampler = state
            .resources
            .lock()
            .map_err(|_| "Resource sampler unavailable")?;
        Ok(sampler.sample().0)
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_heatmap<R: Runtime>(
    app: AppHandle<R>,
    year: i32,
    scope: Option<DeviceScope>,
) -> CommandResult<Vec<HeatmapCell>> {
    state::read(app, "get_heatmap", move |ctx| {
        insights::heatmap_scoped(ctx, year, scope.as_ref())
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_rhythm<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    scope: Option<DeviceScope>,
) -> CommandResult<Vec<RhythmCell>> {
    state::read(app, "get_rhythm", move |ctx| {
        insights::rhythm_scoped(ctx, range, scope.as_ref())
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_subscription_roi<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    scope: Option<DeviceScope>,
) -> CommandResult<Vec<SubscriptionRoi>> {
    state::read(app, "get_subscription_roi", move |ctx| {
        insights::subscription_roi_scoped(ctx, range, scope.as_ref())
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_subscription_history<R: Runtime>(
    app: AppHandle<R>,
    cycles: u32,
    scope: Option<DeviceScope>,
) -> CommandResult<Vec<SubscriptionRoi>> {
    state::read(app, "get_subscription_history", move |ctx| {
        insights::subscription_history_scoped(ctx, cycles, scope.as_ref())
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_detected_plans<R: Runtime>(app: AppHandle<R>) -> CommandResult<Vec<DetectedPlan>> {
    state::read(app, "get_detected_plans", insights::detected_plans).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_recap<R: Runtime>(
    app: AppHandle<R>,
    range: TimeRange,
    period: RecapPeriod,
    scope: Option<DeviceScope>,
) -> CommandResult<RecapReport> {
    state::read(app, "get_recap", move |ctx| {
        insights::recap_scoped(ctx, range, period, scope.as_ref())
    })
    .await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_sync_status<R: Runtime>(app: AppHandle<R>) -> CommandResult<SyncStatus> {
    state::read_with_state(app, "get_sync_status", AppState::read_sync_status).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn sync_now<R: Runtime>(app: AppHandle<R>) -> CommandResult<SyncStatus> {
    let (reply, response) = oneshot::channel();
    app.state::<AppState>()
        .sync
        .send(sync::Request::Full(Some(reply)))
        .map_err(|_| "Usage sync worker unavailable")?;
    tokio::time::timeout(std::time::Duration::from_secs(120), response)
        .await
        .map_err(|_| "Usage sync timed out")?
        .map_err(|_| "Usage sync worker stopped")?
}

#[tauri::command(rename_all = "camelCase")]
pub async fn get_settings<R: Runtime>(app: AppHandle<R>) -> CommandResult<AppSettings> {
    state::read(app, "get_settings", |ctx| Ok(ctx.settings.clone())).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn set_settings<R: Runtime>(
    app: AppHandle<R>,
    settings: AppSettings,
    base: Option<AppSettings>,
) -> CommandResult<AppSettings> {
    state::on_worker(app, move |app, _| {
        state::update_settings_if_current(app, base.as_ref(), |current| *current = settings)
    })
    .await
}

#[tauri::command]
pub fn get_desktop_status<R: Runtime>(
    app: AppHandle<R>,
) -> CommandResult<tokencup_model::DesktopStatus> {
    windows::desktop_status(&app)
}

#[tauri::command]
pub async fn retry_desktop_settings<R: Runtime>(app: AppHandle<R>) -> CommandResult<()> {
    windows::command_on_main(app, windows::retry_desktop_settings).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn show_widget<R: Runtime>(app: AppHandle<R>) -> CommandResult<()> {
    windows::widget_command(app, true).await
}

#[tauri::command(rename_all = "camelCase")]
pub async fn hide_widget<R: Runtime>(app: AppHandle<R>) -> CommandResult<()> {
    windows::widget_command(app, false).await
}

#[tauri::command(rename_all = "camelCase")]
pub fn show_widget_menu<R: Runtime>(app: AppHandle<R>) -> CommandResult<()> {
    windows::show_widget_menu(&app)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn open_main_window<R: Runtime>(
    app: AppHandle<R>,
    path: Option<String>,
) -> CommandResult<()> {
    windows::command_on_main(app, move |app| {
        windows::open_main_at(app, path.filter(|path| path.starts_with('/')))
    })
    .await
}

fn decode_png(data_url: &str) -> CommandResult<Vec<u8>> {
    let encoded = data_url
        .strip_prefix("data:image/png;base64,")
        .ok_or("Expected a base64 PNG data URL")?;
    let bytes = BASE64_STANDARD
        .decode(encoded)
        .map_err(|_| "Invalid base64 PNG data")?;
    let mut image = png::Decoder::new(Cursor::new(&bytes))
        .read_info()
        .map_err(|_| "Invalid PNG image")?;
    image.finish().map_err(|_| "Invalid PNG image")?;
    Ok(bytes)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn save_png<R: Runtime>(
    window: WebviewWindow<R>,
    data_url: String,
    suggested_name: String,
) -> CommandResult<Option<String>> {
    let bytes = tauri::async_runtime::spawn_blocking(move || decode_png(&data_url))
        .await
        .map_err(|_| "PNG validation stopped")??;
    let name = suggested_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();
    let name = if name.is_empty() {
        "tokencup-recap.png"
    } else {
        name
    };
    let (reply, response) = oneshot::channel();
    window
        .dialog()
        .file()
        .set_parent(&window)
        .set_title("Save Tokencup card")
        .set_file_name(name)
        .add_filter("PNG image", &["png"])
        .save_file(move |path| {
            let _ = reply.send(path);
        });
    let Some(path) = response.await.map_err(|_| "Save dialog stopped")? else {
        return Ok(None);
    };
    let path = path
        .into_path()
        .map_err(|_| "Choose a local file for the PNG")?;
    tauri::async_runtime::spawn_blocking(move || {
        let parent = path.parent().ok_or("Choose a valid location for the PNG")?;
        let mut file =
            tempfile::NamedTempFile::new_in(parent).map_err(|_| "Could not create the PNG file")?;
        file.write_all(&bytes)
            .and_then(|()| file.as_file().sync_all())
            .map_err(|_| "Could not write the PNG file")?;
        file.persist(&path)
            .map_err(|_| "Could not save the PNG file")?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|_| "PNG save stopped")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accepts_complete_base64_png_data_urls() {
        let mut bytes = Vec::new();
        {
            let encoder = png::Encoder::new(&mut bytes, 1, 1);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[0])
                .unwrap();
        }
        let prefix = "data:image/png;base64,";
        let encoded = BASE64_STANDARD.encode(&bytes);
        assert_eq!(decode_png(&format!("{prefix}{encoded}")).unwrap(), bytes);
        for invalid in [
            format!("data:image/jpeg;base64,{encoded}"),
            format!("data:image/png;charset=utf-8;base64,{encoded}"),
            format!("{prefix}*"),
            format!("{prefix}{}", BASE64_STANDARD.encode(b"just text")),
            format!(
                "{prefix}{}",
                BASE64_STANDARD.encode(&bytes[..bytes.len() - 12])
            ),
        ] {
            assert!(decode_png(&invalid).is_err(), "{invalid}");
        }
    }
}
