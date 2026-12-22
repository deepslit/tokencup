//! Application preferences persisted in the store's settings key.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use chrono::{DateTime, Datelike, FixedOffset, Local};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokencup_model::{
    AppSettings, BillingSource, Harness, HistorySourcePref, ModelResult, QuotaSink, QuotaSnapshot,
    Subscription, ThemePref, WidgetSettings, WidgetSize,
};
use tokencup_store::plans::{default_vendor, PlanHistory, PlanObservation, PlanPoint, PlanSource};
use tokencup_store::{Store, StoreError};

use crate::subscription::{
    auto_subscription, official_quota_account, plan_id, plan_label, plan_price,
    subscription_account,
};
use crate::Result;

const KEY: &str = "settings";
const PLAN_DATES_KEY: &str = "subscription:plan-dates";

static ENGLISH: OnceLock<bool> = OnceLock::new();

/// The language until the user picks one. The app sets it from the system language
/// at startup, before it reads any settings.
pub fn set_default_language(chinese: bool) {
    let _ = ENGLISH.set(!chinese);
}

pub fn defaults() -> AppSettings {
    AppSettings {
        statistics_time_zone: None,
        prices_online: None,
        update_check: None,
        language: if ENGLISH.get() == Some(&true) {
            "en"
        } else {
            "zh-CN"
        }
        .into(),
        theme: ThemePref::System,
        currency: "USD".into(),
        budget_daily_usd: None,
        budget_monthly_usd: None,
        subscriptions: Vec::new(),
        dismissed_plans: None,
        quota_network_enabled: Vec::new(),
        quota_network_auto: true,
        quota_network_disabled: Vec::new(),
        quota_poll_minutes: 5,
        quota_alert_percent: 90,
        widget: WidgetSettings {
            enabled: true,
            size: WidgetSize::Regular,
            always_on_top: true,
            click_through: false,
            hide_on_fullscreen: true,
            opacity: 0.92,
            hidden_modules: Vec::new(),
            hidden_modules_by_size: None,
            variant: None,
        },
        widget_hotkey: "CmdOrCtrl+Shift+U".into(),
        launch_on_startup: false,
        redact_projects_in_share: true,
        workspace_roots: Vec::new(),
        account_labels: Default::default(),
        hidden_accounts: Vec::new(),
        pinned_accounts: Vec::new(),
        read_cc_switch: true,
        history_sources: None,
        discovery_seen: None,
        motion: None,
        sync: None,
        git: None,
        dashboard_variant: None,
        palette: None,
    }
}

/// Keep recognized fields even when other fields use a newer schema.
pub fn load(store: &Store) -> Result<AppSettings> {
    let saved = match store.kv_get::<Value>(KEY) {
        Ok(Some(saved)) => saved,
        Ok(None) | Err(StoreError::Json(_)) => return Ok(defaults()),
        Err(error) => return Err(error),
    };
    let base = defaults();
    let widget = &saved["widget"];
    let mut history_sources = history_source_prefs(&saved);
    let read_cc_switch = field(
        &saved,
        "readCcSwitch",
        history_sources
            .as_ref()
            .and_then(|sources| sources.get("cc-switch"))
            .map_or(base.read_cc_switch, |pref| pref.enabled),
    );
    if let Some(sources) = history_sources.as_mut() {
        sources.insert(
            "cc-switch".into(),
            HistorySourcePref {
                enabled: read_cc_switch,
            },
        );
    }
    // Older versions accepted negative prices and budgets. Repair only those
    // fields on read so a legacy value cannot block unrelated settings edits.
    let mut settings = AppSettings {
        statistics_time_zone: saved["statisticsTimeZone"]
            .as_str()
            .filter(|name| crate::ReportCalendar::valid_name(name))
            .map(str::to_owned),
        update_check: field(&saved, "updateCheck", base.update_check),
        prices_online: field(&saved, "pricesOnline", base.prices_online),
        language: field(&saved, "language", base.language),
        theme: field(&saved, "theme", base.theme),
        currency: field(&saved, "currency", base.currency),
        budget_daily_usd: field(&saved, "budgetDailyUsd", base.budget_daily_usd),
        budget_monthly_usd: field(&saved, "budgetMonthlyUsd", base.budget_monthly_usd),
        subscriptions: entries(&saved["subscriptions"]),
        dismissed_plans: field(&saved, "dismissedPlans", base.dismissed_plans),
        quota_network_enabled: entries(&saved["quotaNetworkEnabled"]),
        quota_network_auto: field(&saved, "quotaNetworkAuto", base.quota_network_auto),
        quota_network_disabled: entries(&saved["quotaNetworkDisabled"]),
        quota_poll_minutes: field(&saved, "quotaPollMinutes", base.quota_poll_minutes),
        quota_alert_percent: field(&saved, "quotaAlertPercent", base.quota_alert_percent),
        widget: WidgetSettings {
            enabled: field(widget, "enabled", base.widget.enabled),
            size: field(widget, "size", base.widget.size),
            always_on_top: field(widget, "alwaysOnTop", base.widget.always_on_top),
            click_through: field(widget, "clickThrough", base.widget.click_through),
            hide_on_fullscreen: field(widget, "hideOnFullscreen", base.widget.hide_on_fullscreen),
            opacity: field(widget, "opacity", base.widget.opacity),
            hidden_modules: entries(&widget["hiddenModules"]),
            variant: field(widget, "variant", base.widget.variant),
            hidden_modules_by_size: serde_json::from_value(widget["hiddenModulesBySize"].clone())
                .ok()
                .flatten(),
        },
        widget_hotkey: field(&saved, "widgetHotkey", base.widget_hotkey),
        launch_on_startup: field(&saved, "launchOnStartup", base.launch_on_startup),
        workspace_roots: entries(&saved["workspaceRoots"]),
        account_labels: field(&saved, "accountLabels", base.account_labels),
        hidden_accounts: entries(&saved["hiddenAccounts"]),
        pinned_accounts: entries(&saved["pinnedAccounts"]),
        read_cc_switch,
        history_sources,
        discovery_seen: field(&saved, "discoverySeen", base.discovery_seen),
        motion: field(&saved, "motion", base.motion),
        sync: field(&saved, "sync", base.sync),
        git: field(&saved, "git", base.git),
        dashboard_variant: field(&saved, "dashboardVariant", base.dashboard_variant),
        palette: field(&saved, "palette", base.palette),
        redact_projects_in_share: field(
            &saved,
            "redactProjectsInShare",
            base.redact_projects_in_share,
        ),
    };
    for sub in &mut settings.subscriptions {
        sub.monthly_usd = sub.monthly_usd.max(0.0);
        sub.billing_day = sub.billing_day.clamp(1, 28);
    }
    settings.budget_daily_usd = settings.budget_daily_usd.filter(|amount| *amount >= 0.0);
    settings.budget_monthly_usd = settings.budget_monthly_usd.filter(|amount| *amount >= 0.0);
    Ok(settings)
}

pub(crate) fn history_source_prefs(saved: &Value) -> Option<BTreeMap<String, HistorySourcePref>> {
    Some(
        saved["historySources"]
            .as_object()?
            .iter()
            .filter_map(|(id, value)| {
                Some((id.clone(), HistorySourcePref::deserialize(value).ok()?))
            })
            .collect(),
    )
}

pub fn save(store: &mut Store, settings: &AppSettings) -> Result<()> {
    store.save_project_settings(settings)
}

/// Account keys can be shared with peers or replaced after Claude verifies a token.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct AccountAliases {
    claude: BTreeMap<String, String>,
    defaults: BTreeMap<Harness, String>,
    merged: tokencup_store::quota_merges::MergeGroups,
}

impl AccountAliases {
    pub(crate) fn for_settings(store: &Store, prefs: &AppSettings) -> Result<Self> {
        Self::load(store, prefs, None)
    }

    fn load(store: &Store, prefs: &AppSettings, heads: Option<&[QuotaSnapshot]>) -> Result<Self> {
        let mut aliases = Self {
            claude: store.claude_account_aliases()?,
            defaults: BTreeMap::new(),
            merged: BTreeMap::new(),
        };
        let mut wanted: BTreeSet<_> = prefs
            .subscriptions
            .iter()
            .filter_map(subscription_account)
            .chain(
                prefs
                    .dismissed_plans
                    .iter()
                    .flatten()
                    .filter_map(|id| id.split_once(':'))
                    .map(|(harness, key)| (Harness::parse(harness), key)),
            )
            .filter_map(|(harness, key)| (key == "default").then_some(harness))
            .collect();
        if wanted.remove(&Harness::Codex) {
            if let Some(key) = store.codex_rollout_accounts()?.sole_key() {
                aliases.defaults.insert(Harness::Codex, key.to_owned());
            }
        }
        let groups = store.quota_merge_groups()?;
        let fetched;
        let heads = match heads {
            Some(heads) => heads,
            None if wanted.is_empty() && groups.is_empty() => &[],
            None => {
                fetched = store.latest_quota_per_account()?;
                &fetched
            }
        };
        for group in groups.into_values() {
            let copies = heads
                .iter()
                .filter(|head| {
                    head.provider_id.is_some()
                        && group.iter().any(|(_, key)| *key == head.account_key)
                })
                .map(|head| (head.harness, head.account_key.clone()));
            let normalized: BTreeSet<_> = group
                .iter()
                .cloned()
                .chain(copies)
                .filter_map(|(h, key)| aliases.unmerged_identity(h, &key))
                .collect();
            if let Some(first) = normalized.first().cloned() {
                aliases.merged.insert(first, normalized);
            }
        }
        if !wanted.is_empty() {
            let logins = store.account_logins()?;
            for harness in wanted {
                let mut accounts = BTreeMap::new();
                let keys = heads
                    .iter()
                    .filter(|head| head.harness == harness && official_quota_account(head))
                    .map(|head| head.account_key.as_str())
                    .chain(
                        logins
                            .iter()
                            .filter(|login| {
                                login.harness == harness
                                    && !heads.iter().any(|head| {
                                        head.harness == harness
                                            && head.account_key == login.account_key
                                            && !official_quota_account(head)
                                    })
                            })
                            .map(|login| login.account_key.as_str()),
                    );
                for key in keys {
                    if let Some(identity) = aliases.identity(harness, key) {
                        accounts
                            .entry(identity)
                            .or_insert_with(|| aliases.resolved_key(harness, key).to_owned());
                    }
                }
                if accounts.len() == 1 {
                    if let Some(key) = accounts.into_values().next() {
                        aliases.defaults.insert(harness, key);
                    }
                }
            }
        }
        Ok(aliases)
    }

    pub(crate) fn without_merges(mut self) -> Self {
        self.merged.clear();
        self
    }

    pub(crate) fn resolved_key<'a>(&'a self, harness: Harness, mut key: &'a str) -> &'a str {
        if key == "default" {
            key = self.defaults.get(&harness).map_or(key, String::as_str);
        }
        match harness {
            Harness::Claude => {
                for _ in 0..self.claude.len() {
                    let Some(next) = self.claude.get(key) else {
                        break;
                    };
                    key = next;
                }
                key
            }
            _ => key,
        }
    }

    pub(crate) fn unmerged_identity(
        &self,
        harness: Harness,
        key: &str,
    ) -> Option<(Harness, String)> {
        let key = self.resolved_key(harness, key);
        if key.trim().is_empty() || key == "default" {
            return None;
        }
        Some((
            harness,
            tokencup_store::devices::account_key_for_sync(key).into_owned(),
        ))
    }

    pub(crate) fn identity(&self, harness: Harness, key: &str) -> Option<(Harness, String)> {
        let identity = self.unmerged_identity(harness, key)?;
        Some(
            self.merged
                .iter()
                .find_map(|(first, group)| group.contains(&identity).then(|| first.clone()))
                .unwrap_or(identity),
        )
    }

    pub(crate) fn members(&self, identity: &(Harness, String)) -> BTreeSet<(Harness, String)> {
        self.merged
            .get(identity)
            .cloned()
            .unwrap_or_else(|| BTreeSet::from([identity.clone()]))
    }

    pub(crate) fn covers(&self, sub: &Subscription, account: &(Harness, String)) -> bool {
        subscription_account(sub).map_or_else(
            || {
                self.members(account)
                    .iter()
                    .any(|(h, _)| sub.harnesses.contains(h))
            },
            |(harness, key)| self.identity(harness, key).as_ref() == Some(account),
        )
    }

    pub(crate) fn dismissed(&self, prefs: &AppSettings, harness: Harness, key: &str) -> bool {
        let account = self.identity(harness, key);
        prefs.dismissed_plans.iter().flatten().any(|id| {
            id.split_once(':').is_some_and(|(prefix, key)| {
                let member = Harness::parse(prefix);
                member.as_str() == prefix
                    && account.is_some()
                    && self.identity(member, key) == account
            })
        })
    }
}

/// Resolve duplicates submitted by settings clients, including stale suggestion clicks.
pub fn deduplicate_subscriptions(
    store: &Store,
    previous: &[Subscription],
    prefs: &mut AppSettings,
) -> Result<()> {
    let aliases = AccountAliases::for_settings(store, prefs)?;
    normalize_subscriptions(&aliases, previous, prefs);
    Ok(())
}

fn normalize_subscriptions(
    aliases: &AccountAliases,
    previous: &[Subscription],
    prefs: &mut AppSettings,
) {
    let mut winners = BTreeMap::new();
    let mut keep = vec![true; prefs.subscriptions.len()];
    for (index, sub) in prefs.subscriptions.iter().enumerate() {
        let identity = crate::subscription::subscription_account(sub)
            .and_then(|(h, key)| aliases.identity(h, key));
        let rank = billing_rank(sub);
        let age = previous
            .iter()
            .position(|old| old.id == sub.id)
            .unwrap_or(previous.len() + index);
        let group = identity.map_or_else(|| Err(sub.id.clone()), Ok);
        match winners.entry(group) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert((index, rank, age));
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let (old, old_rank, old_age) = *entry.get();
                if rank > old_rank || (rank == old_rank && age < old_age) {
                    keep[old] = false;
                    entry.insert((index, rank, age));
                } else {
                    keep[index] = false;
                }
            }
        }
    }
    let mut keep = keep.into_iter();
    prefs.subscriptions.retain(|_| keep.next() == Some(true));
    for sub in &mut prefs.subscriptions {
        if let Some((harness, key)) = crate::subscription::subscription_account(sub) {
            let resolved = aliases.resolved_key(harness, key);
            if resolved != key {
                sub.id = crate::subscription::plan_id(harness, resolved);
            }
        }
    }
}

pub(crate) fn billing_rank(sub: &Subscription) -> u8 {
    match sub.billing_source {
        Some(BillingSource::Manual) => 2,
        Some(BillingSource::Detected) => 1,
        None => 0,
    }
}

/// Remove the legacy unedited Codex suggestion once a real subscription exists.
pub fn cleanup_codex_default(store: &mut Store) -> Result<Option<AppSettings>> {
    const MARKER: &str = "subscription:codex-default-settings-cleanup";
    if store.kv_get(MARKER)?.unwrap_or(false) {
        return Ok(None);
    }
    let mut prefs = load(store)?;
    if !prefs.subscriptions.iter().any(|sub| {
        matches!(crate::subscription::subscription_account(sub), Some((Harness::Codex, key)) if !key.is_empty() && key != "default")
    }) {
        return Ok(None);
    }
    let original = prefs.subscriptions.len();
    prefs.subscriptions.retain(|sub| {
        sub.id != "codex:default" || sub.billing_day != 1 || sub.billing_source.is_some()
    });
    if original == prefs.subscriptions.len() {
        store.kv_set(MARKER, &true)?;
        return Ok(None);
    }
    store.save_project_settings_with_kv(&prefs, Some((MARKER, &Value::Bool(true))))?;
    Ok(Some(prefs))
}

/// Plan and optional billing date extracted during the local login probe.
#[derive(Clone, Copy)]
pub struct ObservedPlan<'a> {
    pub harness: Harness,
    pub account_key: &'a str,
    pub plan: Option<&'a str>,
    pub billing_date: Option<DateTime<FixedOffset>>,
    pub at_ms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct PlanDates {
    billing_day: u8,
    since_ms: Option<i64>,
}

impl PlanDates {
    pub(crate) fn apply(self, subscription: &mut Subscription) {
        subscription.billing_day = self.billing_day;
        subscription.since_ms = self.since_ms;
        subscription.billing_source = Some(BillingSource::Detected);
    }
}

#[derive(Default, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct PlanDatesState {
    pub(crate) accounts: BTreeMap<String, PlanDates>,
    upgraded: bool,
    #[serde(default)]
    applied_plans: BTreeMap<String, String>,
}

pub(crate) fn plan_dates(store: &Store) -> Result<PlanDatesState> {
    Ok(store.kv_get(PLAN_DATES_KEY)?.unwrap_or_default())
}

/// A plan change can leave Claude's credential file untouched. Match both the
/// subscription start and the previous Pro login, never just an old Max profile.
pub fn known_claude_login(
    store: &Store,
    key: &str,
    provisional: &str,
    stamp: i64,
    since: i64,
) -> Result<bool> {
    if plan_dates(store)?
        .accounts
        .get(&plan_id(Harness::Claude, key))
        .and_then(|dates| dates.since_ms)
        != Some(since)
    {
        return Ok(false);
    }
    let history = store.plan_history()?;
    let matches_login = |account: &str| {
        history
            .for_account(Harness::Claude, account)
            .iter()
            .any(|point| {
                point.at_ms == stamp && point.to_plan == "pro" && point.source == PlanSource::Login
            })
    };
    Ok(matches_login(key)
        || (store.claude_login_was_split(key, provisional, stamp)? && matches_login(provisional)))
}

/// Record the Antigravity CLI's plan and its quota together in the store's snapshot transaction.
pub fn record_google_plan(store: &mut Store, snapshot: QuotaSnapshot) -> ModelResult<()> {
    store.record_quota(snapshot)
}

fn supports_dates(harness: Harness) -> bool {
    matches!(harness, Harness::Claude | Harness::Codex)
}

fn legacy_detected(subscription: &Subscription) -> bool {
    subscription.billing_day == 1
        && [Harness::Claude, Harness::Codex]
            .into_iter()
            .any(|harness| {
                subscription
                    .id
                    .split_once(':')
                    .is_some_and(|(prefix, key)| {
                        prefix == harness.as_str()
                            && key.len() == 16
                            && key.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
            })
}

/// Reconcile plan dates and atomically save any settings changes with the upgrade marker.
/// Call with the shared writer locked. Returns settings only when broadcasting is needed.
pub fn apply_plan_dates(
    store: &mut Store,
    observed: &[ObservedPlan<'_>],
) -> Result<Option<AppSettings>> {
    let mut prefs = load(store)?;
    let before = prefs.subscriptions.clone();
    let heads = store.latest_quota_per_account()?;
    let aliases = AccountAliases::load(store, &prefs, Some(&heads))?;
    normalize_subscriptions(&aliases, &before, &mut prefs);
    let mut state = plan_dates(store)?;
    let mut changed = !state.upgraded;
    if !state.upgraded {
        for sub in &mut prefs.subscriptions {
            if sub.billing_source.is_none() {
                // Preserve the legacy default's edit evidence for B49 cleanup.
                if sub.id == "codex:default" && sub.billing_day == 1 {
                    continue;
                }
                sub.billing_source = Some(if legacy_detected(sub) {
                    BillingSource::Detected
                } else {
                    BillingSource::Manual
                });
                if sub.billing_source == Some(BillingSource::Detected) {
                    if let Some(dates) = state.accounts.get(&sub.id) {
                        dates.apply(sub);
                    }
                }
            }
        }
        state.upgraded = true;
    }

    let observations: Vec<_> = observed
        .iter()
        .filter_map(|entry| {
            Some(PlanObservation {
                harness: entry.harness,
                account_key: entry.account_key.into(),
                vendor: default_vendor(entry.harness).into(),
                plan: entry.plan?.into(),
                at_ms: entry.at_ms,
                source: PlanSource::Login,
            })
        })
        .collect();
    store.record_plans(&observations)?;
    let history = store.plan_history()?;
    for entry in observed
        .iter()
        .filter(|entry| supports_dates(entry.harness))
    {
        let Some(date) = entry.billing_date else {
            continue;
        };
        if entry.account_key == "default" {
            continue;
        }
        let key = aliases.resolved_key(entry.harness, entry.account_key);
        let id = plan_id(entry.harness, key);
        let Some(identity) = aliases.identity(entry.harness, entry.account_key) else {
            continue;
        };
        let timeline = history.for_account(entry.harness, key);
        let dates = PlanDates {
            billing_day: claude_upgrade_day(timeline)
                .unwrap_or_else(|| date.with_timezone(&Local).day().clamp(1, 28) as u8),
            since_ms: (entry.harness == Harness::Claude).then(|| date.timestamp_millis()),
        };
        if state.accounts.get(&id) != Some(&dates) {
            state.accounts.insert(id.clone(), dates);
            changed = true;
        }
        if let Some(sub) = prefs.subscriptions.iter_mut().find(|sub| sub.id == id) {
            if sub.billing_source == Some(BillingSource::Detected)
                && before
                    .iter()
                    .any(|old| old.id == id && old.billing_source.is_none())
            {
                dates.apply(sub);
            }
        } else if !prefs
            .subscriptions
            .iter()
            .any(|sub| aliases.covers(sub, &identity))
            && !aliases.dismissed(&prefs, entry.harness, key)
        {
            let Some(plan) = timeline
                .last()
                .map(|point| point.to_plan.as_str())
                .filter(|plan| match entry.harness {
                    Harness::Claude => matches!(*plan, "pro" | "max" | "max_5x" | "max_20x"),
                    Harness::Codex => *plan != "free",
                    _ => false,
                })
            else {
                continue;
            };
            prefs.subscriptions.push(crate::subscription::suggestion(
                entry.harness,
                plan,
                id,
                Some(dates),
            ));
        }
    }

    let quota_plans = add_quota_subscriptions(&mut prefs, &aliases, &heads, &history, &state);
    for sub in prefs
        .subscriptions
        .iter_mut()
        .filter(|sub| sub.billing_source == Some(BillingSource::Detected))
    {
        let Some((harness, account)) = sub.id.split_once(':') else {
            continue;
        };
        let harness = Harness::parse(harness);
        let timeline = history.for_account(harness, account);
        let upgrade_day = claude_upgrade_day(timeline);
        if let Some(dates) = state.accounts.get_mut(&sub.id) {
            if let Some(day) = upgrade_day {
                changed |= dates.billing_day != day;
                dates.billing_day = day;
            }
            sub.billing_day = dates.billing_day;
            if sub.since_ms.is_none() {
                sub.since_ms = dates.since_ms;
            }
        } else if let Some(day) = upgrade_day {
            sub.billing_day = day;
        }
        if let Some(point) = timeline.last() {
            if state.applied_plans.get(&sub.id) != Some(&point.to_plan) {
                if point.from_plan.is_some() || quota_plans.contains_key(&sub.id) {
                    let quota = quota_plans.get(&sub.id).copied();
                    let plan = quota
                        .and_then(|quota| quota.plan.as_deref())
                        .filter(|plan| plan.eq_ignore_ascii_case(&point.to_plan))
                        .unwrap_or(&point.to_plan);
                    sub.label = detected_plan_label(harness, plan, quota);
                    if let Some(price) = plan_price(&point.vendor, &point.to_plan) {
                        // Editing just the price leaves the billing date on automatic.
                        let custom_price = harness == Harness::Claude
                            && point
                                .from_plan
                                .as_deref()
                                .and_then(|from| plan_price(&point.vendor, from))
                                .is_some_and(|previous| sub.monthly_usd != previous);
                        if !custom_price {
                            sub.monthly_usd = price;
                        }
                    } else if point.vendor == "google" {
                        sub.monthly_usd = 0.0;
                    }
                }
                state
                    .applied_plans
                    .insert(sub.id.clone(), point.to_plan.clone());
                changed = true;
            }
        }
    }

    if before != prefs.subscriptions {
        store.save_project_settings_with_kv(
            &prefs,
            Some((PLAN_DATES_KEY, &serde_json::to_value(&state)?)),
        )?;
        Ok(Some(prefs))
    } else {
        if changed {
            store.kv_set(PLAN_DATES_KEY, &state)?;
        }
        Ok(None)
    }
}

fn add_quota_subscriptions<'a>(
    prefs: &mut AppSettings,
    aliases: &AccountAliases,
    heads: &'a [QuotaSnapshot],
    history: &PlanHistory,
    state: &PlanDatesState,
) -> BTreeMap<String, &'a QuotaSnapshot> {
    let mut quota_plans = BTreeMap::new();
    for head in heads.iter().filter(|head| official_quota_account(head)) {
        let harness = head.harness;
        let key = aliases.resolved_key(harness, &head.account_key);
        let Some(identity) = aliases.identity(harness, key) else {
            continue;
        };
        let id = plan_id(harness, key);
        let quota_plan = head.plan.as_deref();
        quota_plans.insert(id.clone(), head);
        if prefs
            .subscriptions
            .iter()
            .any(|sub| aliases.covers(sub, &identity))
            || aliases.dismissed(prefs, harness, key)
        {
            continue;
        }
        let plan = history
            .for_account(harness, key)
            .last()
            .map(|point| point.to_plan.as_str());
        let plan = match (plan, quota_plan) {
            (Some(plan), Some(label)) if plan.eq_ignore_ascii_case(label) => Some(label),
            (plan, quota_plan) => plan.or(quota_plan),
        };
        let dates = state.accounts.get(&id).copied();
        let mut sub = auto_subscription(harness, id, plan, dates);
        if let Some(plan) = plan {
            sub.label = detected_plan_label(harness, plan, Some(head));
        }
        prefs.subscriptions.push(sub);
    }
    quota_plans
}

fn detected_plan_label(harness: Harness, plan: &str, quota: Option<&QuotaSnapshot>) -> String {
    if default_vendor(harness) == "google" && plan_price("google", plan).is_none() {
        let label = quota
            .filter(|quota| {
                quota
                    .plan
                    .as_deref()
                    .is_some_and(|code| code.eq_ignore_ascii_case(plan))
            })
            .and_then(|quota| quota.account_label.as_deref());
        if let Some(label) = label {
            return label.into();
        }
    }
    plan_label(harness, plan)
}

fn claude_upgrade_day(timeline: &[PlanPoint]) -> Option<u8> {
    if timeline.last()?.vendor != "anthropic" {
        return None;
    }
    timeline.iter().rev().find_map(|point| {
        if !point.restarts_billing() {
            return None;
        }
        let date = DateTime::from_timestamp_millis(point.at_ms)?;
        Some(date.with_timezone(&Local).day().clamp(1, 28) as u8)
    })
}

fn field<T: DeserializeOwned>(object: &Value, name: &str, default: T) -> T {
    T::deserialize(&object[name]).unwrap_or(default)
}

fn entries<T: DeserializeOwned>(value: &Value) -> Vec<T> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| T::deserialize(entry).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscription::{detected_plans, plan_id, suggestion};
    use crate::Ctx;
    use chrono::NaiveDate;
    use tokencup_model::{
        QuotaSink, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind, TimeRange,
    };

    const ACCOUNT: &str = "0000000000000001";

    #[test]
    fn widget_variant_defaults_and_round_trips_independently() {
        use tokencup_model::DashboardVariant;

        let mut store = Store::open_in_memory().unwrap();
        assert_eq!(load(&store).unwrap().widget.variant, None);
        store
            .kv_set(KEY, &serde_json::json!({ "widget": { "opacity": 0.75 } }))
            .unwrap();
        let mut settings = load(&store).unwrap();
        assert_eq!(settings.widget.variant, None);
        assert_eq!(settings.widget.opacity.to_bits(), 0.75f64.to_bits());

        for variant in [
            Some(DashboardVariant::Beta),
            Some(DashboardVariant::Standard),
            None,
        ] {
            settings.widget.variant = variant;
            settings.dashboard_variant = Some(DashboardVariant::Beta);
            save(&mut store, &settings).unwrap();
            let saved = load(&store).unwrap();
            assert_eq!(saved.widget, settings.widget);
            assert_eq!(saved.dashboard_variant, settings.dashboard_variant);
        }
    }

    fn antigravity_quota(key: &str, provider: bool, plan: Option<&str>, at: i64) -> QuotaSnapshot {
        QuotaSnapshot {
            harness: Harness::Antigravity,
            source: QuotaSource::Cli,
            account_key: key.into(),
            account_label: None,
            vendor: Some("google".into()),
            provider_id: provider.then(|| "fixture-provider".into()),
            plan: plan.map(str::to_owned),
            fetched_ms: at,
            windows: vec![QuotaWindow {
                kind: QuotaWindowKind::Weekly,
                label: "Weekly".into(),
                used_percent: 10.0,
                resets_at_ms: None,
                window_minutes: None,
                scope: None,
            }],
            credits_usd: None,
            error: None,
        }
    }

    #[test]
    fn unknown_quota_accounts_enter_payback_and_follow_the_first_plan() {
        const SECOND: &str = "0000000000000002";
        let mut store = Store::open_in_memory().unwrap();
        for snapshot in [
            antigravity_quota(ACCOUNT, false, None, 1),
            antigravity_quota(SECOND, false, None, 2),
            antigravity_quota("default", false, Some("Google AI Ultra"), 2),
            antigravity_quota("fixture-key", true, Some("Google AI Pro"), 2),
        ] {
            store.record_quota(snapshot).unwrap();
        }
        let mut prefs = apply_plan_dates(&mut store, &[]).unwrap().unwrap();
        let roi = crate::subscription_roi(
            &Ctx {
                store: &store,
                settings: &prefs,
                now_ms: 3,
            },
            TimeRange {
                from_ms: 1,
                to_ms: 3,
            },
        )
        .unwrap();
        assert_eq!(roi.len(), 2);
        for row in &roi {
            assert_eq!(row.subscription.label, "Antigravity 订阅");
            assert_eq!(row.subscription.billing_day, 1);
            assert_eq!(
                row.subscription.billing_source,
                Some(BillingSource::Detected)
            );
            assert_eq!(row.subscription.monthly_usd, 0.0);
            assert_eq!(row.price_usd, 0.0);
        }
        assert!(apply_plan_dates(&mut store, &[]).unwrap().is_none());

        let manual = &mut prefs.subscriptions[1];
        manual.label = "Edited plan".into();
        manual.monthly_usd = 7.0;
        manual.billing_source = Some(BillingSource::Manual);
        let manual = manual.clone();
        save(&mut store, &prefs).unwrap();
        for key in [ACCOUNT, SECOND] {
            record_google_plan(
                &mut store,
                antigravity_quota(key, false, Some("g1-pro-tier"), 4),
            )
            .unwrap();
        }
        let history = store.plan_history().unwrap();
        let point = &history.for_account(Harness::Antigravity, ACCOUNT)[0];
        assert_eq!(point.source, PlanSource::QuotaCli);
        assert_eq!(point.at_ms, 4);
        let updated = apply_plan_dates(&mut store, &[]).unwrap().unwrap();
        assert_eq!(updated.subscriptions[0].label, "Google AI Pro");
        assert_eq!(updated.subscriptions[0].monthly_usd, 19.99);
        assert_eq!(updated.subscriptions[1], manual);
        assert!(apply_plan_dates(&mut store, &[]).unwrap().is_none());

        store
            .record_quota(antigravity_quota(ACCOUNT, false, Some("free-tier"), 5))
            .unwrap();
        let mut updated = apply_plan_dates(&mut store, &[]).unwrap().unwrap();
        assert_eq!(updated.subscriptions[0].label, "Google AI（无付费订阅）");
        assert_eq!(updated.subscriptions[0].monthly_usd, 0.0);
        assert!(apply_plan_dates(&mut store, &[]).unwrap().is_none());
        updated.dismissed_plans = Some(vec![updated.subscriptions.remove(0).id]);
        save(&mut store, &updated).unwrap();
        assert!(apply_plan_dates(&mut store, &[]).unwrap().is_none());
    }

    #[test]
    fn quota_auto_add_recognizes_an_existing_default_or_synced_account() {
        let harness = Harness::Antigravity;
        let mut store = Store::open_in_memory().unwrap();
        store
            .record_quota(antigravity_quota("fixture-account", false, None, 1))
            .unwrap();
        let mut prefs = defaults();
        let synced = tokencup_store::devices::account_key_for_sync("fixture-account");
        let mut manual = suggestion(harness, "custom", plan_id(harness, &synced), None);
        manual.billing_source = Some(BillingSource::Manual);
        prefs.subscriptions.push(manual.clone());
        prefs.subscriptions.push(auto_subscription(
            harness,
            plan_id(harness, "default"),
            None,
            None,
        ));
        save(&mut store, &prefs).unwrap();
        let updated = apply_plan_dates(&mut store, &[]).unwrap().unwrap();
        assert_eq!(updated.subscriptions, [manual]);
    }

    #[test]
    fn gemini_account_without_a_plan_enters_payback_at_zero_price() {
        let mut store = Store::open_in_memory().unwrap();
        let mut quota = antigravity_quota(ACCOUNT, false, None, 1);
        quota.harness = Harness::Gemini;
        store.record_quota(quota).unwrap();
        let updated = apply_plan_dates(&mut store, &[]).unwrap().unwrap();
        assert_eq!(updated.subscriptions[0].label, "Gemini 订阅");
        assert_eq!(updated.subscriptions[0].monthly_usd, 0.0);
        assert!(store
            .plan_history()
            .unwrap()
            .for_account(Harness::Gemini, ACCOUNT)
            .is_empty());
    }

    fn observed(harness: Harness, plan: &str, day: u32) -> ObservedPlan<'_> {
        // Construct in local time so the tests also work near the date line.
        let billing_date = NaiveDate::from_ymd_opt(2024, 1, day)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .single()
            .unwrap()
            .fixed_offset();
        ObservedPlan {
            harness,
            account_key: ACCOUNT,
            plan: Some(plan),
            billing_date: Some(billing_date),
            at_ms: billing_date.timestamp_millis(),
        }
    }

    #[test]
    fn official_plans_are_added_once_refreshed_and_respect_dismissal() {
        let mut store = Store::open_in_memory().unwrap();
        let mut claude = observed(Harness::Claude, "max_5x", 29);
        let mut codex = observed(Harness::Codex, "prolite", 30);
        let mut prefs = apply_plan_dates(&mut store, &[claude, codex])
            .unwrap()
            .unwrap();
        let codex_id = plan_id(Harness::Codex, ACCOUNT);
        assert_eq!(prefs.subscriptions.len(), 2);
        assert!(prefs.subscriptions.iter().all(|s| s.billing_day == 28));
        assert_eq!(prefs.subscriptions[1].monthly_usd, 100.0);
        assert_eq!(prefs.subscriptions[0].since_ms, Some(claude.at_ms));
        assert!(prefs.subscriptions[1].since_ms.is_none());
        assert!(apply_plan_dates(&mut store, &[claude, codex])
            .unwrap()
            .is_none());

        prefs.subscriptions.pop();
        prefs.dismissed_plans = Some(vec![codex_id]);
        prefs.subscriptions[0].monthly_usd = 42.0;
        let original_start = prefs.subscriptions[0].since_ms;
        save(&mut store, &prefs).unwrap();
        claude = observed(Harness::Claude, "max_5x", 13);
        codex = observed(Harness::Codex, "prolite", 31);
        let prefs = apply_plan_dates(&mut store, &[claude, codex])
            .unwrap()
            .unwrap();
        assert_eq!(prefs.subscriptions.len(), 1);
        let sub = &prefs.subscriptions[0];
        assert!(sub.billing_day == 13 && sub.since_ms == original_start);
        assert_eq!(sub.billing_source, Some(BillingSource::Detected));
        assert_eq!(sub.monthly_usd, 42.0);
        assert!(apply_plan_dates(&mut store, &[claude, codex])
            .unwrap()
            .is_none());
    }

    #[test]
    fn upgrade_applies_once_and_preserves_manual_values() {
        let mut store = Store::open_in_memory().unwrap();
        let mut prefs = defaults();
        let mut claude = suggestion(
            Harness::Claude,
            "max_5x",
            plan_id(Harness::Claude, ACCOUNT),
            None,
        );
        claude.billing_day = 7;
        claude.since_ms = Some(1);
        let mut codex = suggestion(
            Harness::Codex,
            "prolite",
            plan_id(Harness::Codex, ACCOUNT),
            None,
        );
        codex.since_ms = Some(1);
        let custom = suggestion(Harness::Claude, "pro", "custom".into(), None);
        prefs.subscriptions = vec![claude, codex, custom];
        save(&mut store, &prefs).unwrap();
        let observations = [
            observed(Harness::Claude, "max_5x", 16),
            observed(Harness::Codex, "prolite", 31),
        ];
        let mut prefs = apply_plan_dates(&mut store, &observations)
            .unwrap()
            .unwrap();
        assert_eq!(
            prefs.subscriptions[0].billing_source,
            Some(BillingSource::Manual)
        );
        assert!(
            prefs.subscriptions[0].billing_day == 7 && prefs.subscriptions[0].since_ms == Some(1)
        );
        assert_eq!(
            prefs.subscriptions[1].billing_source,
            Some(BillingSource::Detected)
        );
        assert!(
            prefs.subscriptions[1].billing_day == 28 && prefs.subscriptions[1].since_ms.is_none()
        );
        assert_eq!(
            prefs.subscriptions[2].billing_source,
            Some(BillingSource::Manual)
        );

        prefs.subscriptions[1].billing_source = None;
        prefs.subscriptions[1].billing_day = 1;
        save(&mut store, &prefs).unwrap();
        assert!(apply_plan_dates(&mut store, &observations)
            .unwrap()
            .is_none());
        assert!(load(&store).unwrap() == prefs);
    }

    #[test]
    fn suggestions_get_dates_by_official_account() {
        let mut store = Store::open_in_memory().unwrap();
        let observed = observed(Harness::Claude, "max_5x", 18);
        for key in [ACCOUNT, "0000000000000002"] {
            store
                .record_quota(QuotaSnapshot {
                    harness: Harness::Claude,
                    source: QuotaSource::Api,
                    account_key: key.into(),
                    account_label: None,
                    vendor: None,
                    provider_id: None,
                    plan: Some("max_5x".into()),
                    fetched_ms: 1,
                    windows: vec![],
                    credits_usd: None,
                    error: None,
                })
                .unwrap();
        }
        let prefs = apply_plan_dates(&mut store, &[observed]).unwrap().unwrap();
        let plans = detected_plans(&Ctx {
            store: &store,
            settings: &prefs,
            now_ms: 2,
        })
        .unwrap();
        assert_eq!(plans.len(), 2);
        for plan in plans {
            let sub = plan.suggestion;
            if sub.id == plan_id(Harness::Claude, ACCOUNT) {
                assert!(sub.billing_day == 18 && sub.since_ms.is_some());
                assert_eq!(sub.billing_source, Some(BillingSource::Detected));
            } else {
                assert!(sub.billing_day == 1 && sub.since_ms.is_none());
                assert_eq!(sub.billing_source, None);
            }
        }
    }

    #[test]
    fn claude_upgrade_keeps_an_edited_price_on_an_automatic_subscription() {
        let mut store = Store::open_in_memory().unwrap();
        let mut prefs = apply_plan_dates(&mut store, &[observed(Harness::Claude, "pro", 1)])
            .unwrap()
            .unwrap();
        prefs.subscriptions[0].monthly_usd = 42.;
        save(&mut store, &prefs).unwrap();
        let updated = apply_plan_dates(&mut store, &[observed(Harness::Claude, "max_5x", 6)])
            .unwrap()
            .unwrap();
        assert_eq!(updated.subscriptions[0].monthly_usd, 42.);
        assert!(updated.subscriptions[0].label.ends_with("max_5x"));
    }

    #[test]
    fn claude_upgrades_restart_renewal_and_downgrades_keep_it() {
        let mut store = Store::open_in_memory().unwrap();
        let first = observed(Harness::Claude, "pro", 1);
        let mut prefs = apply_plan_dates(&mut store, &[first]).unwrap().unwrap();
        let since = prefs.subscriptions[0].since_ms;
        let mut manual = prefs.subscriptions[0].clone();
        manual.id = plan_id(Harness::Claude, "0000000000000002");
        manual.billing_source = Some(BillingSource::Manual);
        prefs.subscriptions.push(manual.clone());
        save(&mut store, &prefs).unwrap();
        for (plan, day, billing_day, price) in [
            ("max_5x", 6, 6, 100.0),
            ("max_20x", 24, 24, 200.0),
            ("pro", 28, 24, 20.0),
        ] {
            let mut changed = observed(Harness::Claude, plan, day);
            changed.billing_date = first.billing_date;
            let prefs = apply_plan_dates(
                &mut store,
                &[
                    changed,
                    ObservedPlan {
                        account_key: "0000000000000002",
                        ..changed
                    },
                ],
            )
            .unwrap()
            .unwrap();
            let sub = &prefs.subscriptions[0];
            assert_eq!(sub.billing_day, billing_day);
            assert_eq!(sub.monthly_usd, price);
            assert_eq!(sub.since_ms, since);
            assert!(sub.label.ends_with(plan));
            assert_eq!(prefs.subscriptions[1], manual);
            assert!(apply_plan_dates(&mut store, &[changed]).unwrap().is_none());
        }
    }

    #[test]
    fn quota_only_unknown_plan_change_keeps_other_vendor_dates_and_price() {
        let mut store = Store::open_in_memory().unwrap();
        let harness = Harness::Kimi;
        let mut sub = suggestion(harness, "standard", plan_id(harness, ACCOUNT), None);
        sub.billing_day = 11;
        sub.since_ms = Some(1);
        sub.monthly_usd = 15.0;
        sub.billing_source = Some(BillingSource::Detected);
        let mut prefs = defaults();
        prefs.subscriptions.push(sub);
        save(&mut store, &prefs).unwrap();
        for (plan, fetched_ms) in [("standard", 1), ("future", 2)] {
            store
                .record_quota(QuotaSnapshot {
                    harness,
                    account_key: ACCOUNT.into(),
                    account_label: None,
                    vendor: Some("kimi".into()),
                    provider_id: None,
                    plan: Some(plan.into()),
                    fetched_ms,
                    source: QuotaSource::Api,
                    windows: vec![],
                    credits_usd: None,
                    error: None,
                })
                .unwrap();
        }
        let updated = apply_plan_dates(&mut store, &[]).unwrap().unwrap();
        let sub = &updated.subscriptions[0];
        assert_eq!(
            (sub.billing_day, sub.since_ms, sub.monthly_usd),
            (11, Some(1), 15.0)
        );
        assert!(sub.label.ends_with("future"));
        assert_eq!(
            tokencup_store::plans::plan_direction("kimi", "standard", "future"),
            None
        );
        assert!(apply_plan_dates(&mut store, &[]).unwrap().is_none());
    }
}
#[test]
fn settings_keep_the_edited_subscription_and_clean_legacy_default_once() -> Result<()> {
    let mut store = Store::open_in_memory()?;
    store.record_account_login(Harness::Codex, Some("real"), 10)?;
    let real = crate::subscription::suggestion(Harness::Codex, "pro", "codex:real".into(), None);
    let default =
        crate::subscription::suggestion(Harness::Codex, "prolite", "codex:default".into(), None);
    let mut prefs = defaults();
    prefs.subscriptions = vec![default.clone(), real.clone()];
    save(&mut store, &prefs)?;
    assert_eq!(
        cleanup_codex_default(&mut store)?.unwrap().subscriptions,
        vec![real.clone()]
    );
    assert!(cleanup_codex_default(&mut store)?.is_none());

    let mut edited = real.clone();
    edited.billing_source = Some(BillingSource::Manual);
    edited.billing_day = 12;
    let mut stale = default;
    stale.billing_source = Some(BillingSource::Detected);
    prefs.subscriptions = vec![stale, edited.clone(), real];
    deduplicate_subscriptions(&store, std::slice::from_ref(&edited), &mut prefs)?;
    assert_eq!(prefs.subscriptions, vec![edited]);
    Ok(())
}
