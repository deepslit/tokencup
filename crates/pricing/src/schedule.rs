use std::collections::BTreeMap;

use tokencup_model::Harness;

pub const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
const MIN_ATTEMPT_MS: i64 = 10 * 60 * 1_000;
const RETRY_MS: i64 = 2 * 60 * 60 * 1_000;

#[derive(Default)]
pub struct Schedule {
    pub last_attempt_ms: Option<i64>,
    pending: BTreeMap<(Harness, String), Pending>,
}

struct Pending {
    until_ms: i64,
    next_ms: i64,
}

impl Schedule {
    pub fn observe(&mut self, harness: Harness, model: String, first_ms: i64, now: i64) {
        let until_ms = first_ms.min(now).saturating_add(DAY_MS);
        if until_ms > now {
            self.pending.entry((harness, model)).or_insert(Pending {
                until_ms,
                next_ms: now,
            });
        }
    }

    pub fn retain(&mut self, mut unlisted: impl FnMut(Harness, &str) -> bool) {
        self.pending
            .retain(|(harness, model), _| unlisted(*harness, model));
    }

    pub fn next(&self, now: i64, online: bool) -> Option<i64> {
        if !online {
            return None;
        }
        let Some(last) = self.last_attempt_ms else {
            return Some(now);
        };
        let min = last.saturating_add(MIN_ATTEMPT_MS);
        let daily = last.saturating_add(DAY_MS);
        Some(
            self.pending
                .values()
                .map(|pending| (pending.next_ms.max(min), pending.until_ms))
                .filter(|(next, until)| *next < *until && now < *until)
                .map(|(next, _)| next)
                .fold(daily, i64::min),
        )
    }

    /// Models still in the first day's retry window. Keep private IDs out of
    /// the public catalog fallback decision. No model IDs leave the device.
    pub fn pending_public(&self, now: i64) -> impl Iterator<Item = (Harness, &str)> {
        self.pending
            .iter()
            .filter(move |((_, model), pending)| {
                pending.until_ms > now && crate::PriceTable::vendor(model).is_some()
            })
            .map(|((harness, model), _)| (*harness, model.as_str()))
    }

    pub fn attempted(&mut self, now: i64) {
        self.last_attempt_ms = Some(now);
        self.pending.retain(|_, pending| pending.until_ms > now);
        for pending in self.pending.values_mut() {
            pending.next_ms = now.saturating_add(RETRY_MS);
        }
    }
}
