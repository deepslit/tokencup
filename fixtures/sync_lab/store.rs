//! Storage adapter shared by the sync lab and its year-of-data test.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use crate::{NetError, Result, SummaryStore};
use tokencup_model::{Harness, TokenCounts, UsageEvent, UsageSink};
use tokencup_peerdata as peerdata;
use tokencup_store::Store;

const ACKS: &str = "synclab:acks";
const SEED_DAYS: &str = "synclab:seed-days";
const DAY_MS: i64 = 86_400_000;
const SERIES_PER_DAY: usize = 12;

pub struct SyntheticStore {
    store: Mutex<Store>,
    #[cfg(test)]
    wall_time: std::sync::atomic::AtomicI64,
}

impl SyntheticStore {
    pub fn open(path: &Path, days: u16, now_ms: i64) -> Result<Self> {
        let mut store = Store::open(path).map_err(|_| NetError::Summary)?;
        let seeded = store
            .kv_get::<u16>(SEED_DAYS)
            .map_err(|_| NetError::Summary)?;
        match seeded {
            Some(existing) if existing != days => return Err(NetError::Summary),
            Some(_) => (),
            None => {
                let events = (0..days)
                    .flat_map(|day| {
                        (0..SERIES_PER_DAY).map(move |series| event(day, series, now_ms))
                    })
                    .collect();
                store.insert_events(events).map_err(|_| NetError::Summary)?;
                store
                    .kv_set(
                        "settings",
                        &serde_json::json!({"sync": {"deviceName": "Synthetic"}}),
                    )
                    .map_err(|_| NetError::Summary)?;
                store
                    .kv_set(SEED_DAYS, &days)
                    .map_err(|_| NetError::Summary)?;
            }
        }
        Ok(Self {
            store: Mutex::new(store),
            #[cfg(test)]
            wall_time: std::sync::atomic::AtomicI64::new(now_ms),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Store>> {
        self.store.lock().map_err(|_| NetError::Summary)
    }

    pub fn id(&self) -> Result<String> {
        self.lock()?
            .local_device_id()
            .map_err(|_| NetError::Summary)
    }

    pub fn received(&self, peer: &str) -> Result<u64> {
        peerdata::peer_revision(&*self.lock()?, peer)
            .map(Option::unwrap_or_default)
            .map_err(|_| NetError::Summary)
    }

    #[cfg(test)]
    pub fn change_at(&self, wall_ms: i64) -> Result<()> {
        self.wall_time
            .store(wall_ms, std::sync::atomic::Ordering::Relaxed);
        let mut change = event(0, SERIES_PER_DAY, wall_ms);
        change.id = format!("synthetic-clock-{wall_ms}");
        change.session_id.clone_from(&change.id);
        self.lock()?
            .insert_events(vec![change])
            .map(|_| ())
            .map_err(|_| NetError::Summary)
    }
}

impl SummaryStore for SyntheticStore {
    fn local_revision(&self) -> Result<u64> {
        peerdata::local_revision(&*self.lock()?).map_err(|_| NetError::Summary)
    }

    fn delta_since(&self, _: &str, since_rev: u64) -> Result<Vec<u8>> {
        let options = peerdata::BuildOptions {
            #[cfg(test)]
            now_ms: self.wall_time.load(std::sync::atomic::Ordering::Relaxed),
            ..peerdata::BuildOptions::default()
        };
        peerdata::build_delta(&*self.lock()?, since_rev, options).map_err(|_| NetError::Summary)
    }

    fn apply(&self, peer: &str, bytes: &[u8]) -> Result<u64> {
        peerdata::apply_delta(&mut *self.lock()?, peer, bytes)
            .map(|applied| applied.revision)
            .map_err(|_| NetError::Summary)
    }

    fn forget(&self, peer: &str) -> Result<()> {
        let mut store = self.lock()?;
        peerdata::forget_device(&mut store, peer).map_err(|_| NetError::Summary)?;
        let mut acks = acknowledgements(&store)?;
        acks.remove(peer);
        store.kv_set(ACKS, &acks).map_err(|_| NetError::Summary)
    }

    fn acked(&self, peer: &str) -> Result<u64> {
        Ok(acknowledgements(&*self.lock()?)?
            .get(peer)
            .copied()
            .unwrap_or(0))
    }

    fn set_acked(&self, peer: &str, rev: u64) -> Result<()> {
        let mut store = self.lock()?;
        let mut acks = acknowledgements(&store)?;
        let ack = acks.entry(peer.to_owned()).or_default();
        *ack = (*ack).max(rev);
        store.kv_set(ACKS, &acks).map_err(|_| NetError::Summary)
    }
}

fn acknowledgements(store: &Store) -> Result<BTreeMap<String, u64>> {
    store
        .kv_get(ACKS)
        .map(Option::unwrap_or_default)
        .map_err(|_| NetError::Summary)
}

fn event(day: u16, series: usize, now_ms: i64) -> UsageEvent {
    let id = format!("synthetic-{day}-{series}");
    let count = u64::from(day) * 101 + series as u64 * 17;
    UsageEvent {
        session_id: id.clone(),
        id,
        harness: [Harness::Claude, Harness::Codex, Harness::Gemini][series % 3],
        cwd: None,
        project_id: None,
        git_branch: None,
        model: format!("synthetic-model-{series}"),
        ts_ms: now_ms - i64::from(day) * DAY_MS,
        tokens: TokenCounts {
            input: count + 43,
            output: count / 2 + 5,
            ..TokenCounts::default()
        },
        cost_usd: Some(count as f64 / 100_000.0),
        latency_ms: Some(640),
        ttft_ms: None,
        timing_estimated: false,
        tool_calls: 0,
        tool_names: Vec::new(),
        is_error: false,
        capture: Default::default(),
        is_subagent: false,
    }
}
