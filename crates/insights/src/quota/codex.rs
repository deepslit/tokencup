use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokencup_model::{Harness, QuotaSnapshot, QuotaSource, QuotaWindow, QuotaWindowKind};
use tokencup_store::Store;

use super::Observation;
use crate::Result;

const ANONYMOUS: &str = "default";
pub(super) const HISTORY_MS: i64 = 24 * 60 * 60 * 1_000;

pub(super) fn official(snapshot: &QuotaSnapshot) -> bool {
    snapshot.harness == Harness::Codex && snapshot.provider_id.is_none()
}

pub(super) fn same_window(a: &QuotaWindow, b: &QuotaWindow) -> bool {
    let kind = window_kind(a);
    kind == window_kind(b) && (*kind != QuotaWindowKind::Other || a.label == b.label)
}

fn window_kind(window: &QuotaWindow) -> &QuotaWindowKind {
    // Older rollout parsers used Other for durations the API classified as Daily or Monthly.
    match (&window.kind, window.window_minutes) {
        (QuotaWindowKind::Other, Some(1440)) => &QuotaWindowKind::Daily,
        (QuotaWindowKind::Other, Some(43200)) => &QuotaWindowKind::Monthly,
        (kind, _) => kind,
    }
}

#[derive(Default)]
pub(crate) struct Cache(Mutex<CacheState>);

#[derive(Default)]
struct CacheState {
    generation: u64,
    value: Option<Cached>,
}

struct Cached {
    heads: Vec<QuotaSnapshot>,
    since: i64,
    accounts: Arc<Accounts>,
}

impl Cache {
    pub(crate) fn invalidate(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.generation = state.generation.wrapping_add(1);
        state.value = None;
    }

    pub(super) fn load(
        &self,
        store: &Store,
        heads: &[QuotaSnapshot],
        since: i64,
    ) -> Result<Arc<Accounts>> {
        let heads = heads.iter().filter(|s| official(s));
        let generation = {
            let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(previous) = state
                .value
                .as_ref()
                .filter(|previous| previous.since <= since && heads.clone().eq(&previous.heads))
            {
                return Ok(previous.accounts.clone());
            }
            state.generation
        };
        let heads: Vec<_> = heads.cloned().collect();
        let accounts = Arc::new(Accounts::load(store, &heads, since)?);
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.generation == generation {
            state.value = Some(Cached {
                heads,
                since,
                accounts: accounts.clone(),
            });
        }
        Ok(accounts)
    }
}

pub(super) struct Accounts {
    pub(super) observations: Vec<Observation>,
    pub history: BTreeMap<String, Vec<QuotaSnapshot>>,
}

impl Accounts {
    pub fn load(store: &Store, latest: &[QuotaSnapshot], since: i64) -> Result<Self> {
        let mut histories = BTreeMap::new();
        for head in latest.iter().filter(|snapshot| official(snapshot)) {
            let history = store
                .quota_history(Harness::Codex, &head.account_key, i64::MIN)?
                .into_iter()
                .filter(official)
                .collect::<Vec<_>>();
            histories.insert(head.account_key.clone(), history);
        }

        // Rollout logs without an identity follow the most recently observed API login.
        // With multiple known accounts this is our proxy for the account running Codex.
        let active = histories
            .iter()
            .filter(|(key, _)| key.as_str() != ANONYMOUS)
            .filter_map(|(key, history)| {
                let api = history
                    .iter()
                    .rev()
                    .find(|s| s.source == QuotaSource::Api)?;
                Some((api.fetched_ms, key))
            })
            .max()
            .map(|(_, key)| key.clone());
        if let Some(active) = active {
            if let Some(mut anonymous) = histories.remove(ANONYMOUS) {
                // A failed API fetch without an identity supplies no quota or account information.
                anonymous.retain(|s| s.source == QuotaSource::SessionLog || s.error.is_none());
                histories.entry(active).or_default().extend(anonymous);
            }
        }

        let mut observations = Vec::new();
        for (key, history) in &mut histories {
            // At the same timestamp prefer API data for overlapping windows. Stable ordering
            // preserves the store's insertion order within each source.
            history.sort_by_key(|s| (s.fetched_ms, s.source == QuotaSource::Api));
            let head = history.last().cloned();
            history.retain(|entry| entry.error.is_none());
            if let Some(head) = head {
                observations.push(Observation::new(&head, merge(key, history)));
            }
            let start = history.partition_point(|s| s.fetched_ms < since);
            history.drain(..start);
            history.shrink_to_fit();
        }
        Ok(Self {
            observations,
            history: histories,
        })
    }
}

fn merge(key: &str, history: &[QuotaSnapshot]) -> Option<QuotaSnapshot> {
    let data = history.last()?;
    let api = history
        .iter()
        .rev()
        .filter(|s| s.source == QuotaSource::Api && s.account_key == key);
    let mut merged = api.clone().next().unwrap_or(data).clone();
    if let Some(label) = api.clone().find_map(|s| s.account_label.as_ref()) {
        merged.account_label = Some(label.clone());
    }
    if let Some(plan) = api.clone().find_map(|s| s.plan.as_ref()) {
        merged.plan = Some(plan.clone());
    }
    merged.account_key = key.into();
    merged.fetched_ms = data.fetched_ms;
    merged.credits_usd = data.credits_usd;
    merged.windows.clear();
    for entry in history {
        for window in &entry.windows {
            let mut latest = window.clone();
            latest.kind = window_kind(window).clone();
            if let Some(existing) = merged
                .windows
                .iter_mut()
                .find(|seen| same_window(seen, window))
            {
                *existing = latest;
            } else {
                merged.windows.push(latest);
            }
        }
    }
    Some(merged)
}
