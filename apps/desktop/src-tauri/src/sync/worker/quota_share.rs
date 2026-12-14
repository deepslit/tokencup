use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Runtime};
use tokencup_insights::{quota_share, Ctx};
use tokencup_store::quota_share::{thread_cpu_time, with_replay_budget, ShareRevision};
use tokencup_store::StoreResult;

use super::{AppState, ReplayGate, REPLAY_RECHECK, STORAGE_RETRY};
use crate::state::{now_ms, QUOTA_SHARES_UPDATED};

const SNAPSHOTS: u32 = 96;
const CLEANUP_ROWS: u32 = 128;
const WRITER_RECHECK: Duration = Duration::from_millis(50);
const EMIT_INTERVAL: Duration = Duration::from_secs(1);
const STREAM_INTERVAL: Duration = Duration::from_secs(5);

pub(super) struct Work {
    next: Option<Instant>,
    cleanup: Option<Instant>,
    fit_at: Option<Instant>,
    last_seen: Option<ShareRevision>,
    head: Option<i64>,
    history: bool,
    prices_repriced: bool,
    initial_fitting: bool,
    visible: bool,
    emit_pending: bool,
    last_emit: Option<Instant>,
    streaming_until: Option<Instant>,
}

impl Default for Work {
    fn default() -> Self {
        Self {
            next: None,
            cleanup: None,
            fit_at: None,
            last_seen: None,
            head: None,
            history: true,
            prices_repriced: false,
            initial_fitting: false,
            visible: false,
            emit_pending: false,
            last_emit: None,
            streaming_until: None,
        }
    }
}

impl Work {
    pub(super) fn prices_repriced(&mut self) {
        self.prices_repriced = true;
        self.pending();
    }

    pub(super) fn pending(&mut self) {
        if !self.history || self.next.is_none() {
            self.next = Some(Instant::now());
        }
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        if !self.visible {
            return None;
        }
        [self.next, self.fit_at, self.cleanup, self.emit_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    pub(super) fn advance<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        state: &AppState,
        now: Instant,
        ingesting: bool,
        gate: &mut ReplayGate,
    ) {
        self.visible = state.is_usage_visible();
        if !self.visible {
            self.next = None;
            self.fit_at = None;
            self.cleanup = None;
            self.head = None;
            return;
        }
        if self.head.is_none() && self.next.is_none() {
            self.next = Some(now);
        }
        if self.deadline().is_none_or(|at| at > now) {
            return;
        }
        if [self.next, self.fit_at, self.cleanup]
            .into_iter()
            .flatten()
            .any(|at| at <= now)
        {
            self.advance_storage(state, now, ingesting, gate);
        }
        self.publish_due(app, Instant::now().max(now));
    }

    fn advance_storage(
        &mut self,
        state: &AppState,
        now: Instant,
        ingesting: bool,
        gate: &mut ReplayGate,
    ) {
        let Ok(store) = state.writer.try_lock() else {
            self.defer(now, WRITER_RECHECK);
            return;
        };
        #[cfg(windows)]
        let _priority = super::super::writer::priority::SharedWrite::enter();
        let result = (|| -> StoreResult<()> {
            let prefs = state.cached_settings(&store)?;
            let ctx = Ctx {
                store: &store,
                now_ms: now_ms(),
                settings: &prefs,
            };
            let revision = store.quota_rate_revision()?;
            let head = store.quota_rate_snapshot_head()?;
            let mut head_changed = self.head != Some(head);
            let mut peers_changed = self
                .last_seen
                .as_ref()
                .is_none_or(|old| old.peers != revision.peers);
            let mut processed = false;
            let first = self.head.is_none();
            if first {
                if let Some(next) = quota_share::stored_fit_schedule(&ctx, &revision, head)? {
                    head_changed = false;
                    peers_changed = false;
                    self.fit_at = next.map(|at| {
                        now + Duration::from_millis(at.saturating_sub(ctx.now_ms).max(0) as u64)
                    });
                }
            }
            let fit_due = self.fit_at.is_some_and(|at| at <= now);
            let price_evidence = if self.prices_repriced || first {
                quota_share::refresh_repriced_evidence(&ctx)?
            } else {
                false
            };
            self.head = Some(head);
            self.next = None;
            if first
                || self
                    .last_seen
                    .as_ref()
                    .is_some_and(|old| old.snapshot_edits != revision.snapshot_edits)
                || !self.history
            {
                self.history = quota_share::needs_evidence_replay(&ctx, revision.snapshot_edits)?;
            }
            if first && store.legacy_quota_rates_pending()? {
                self.cleanup = Some(now);
            }
            if self.history
                || head_changed
                || peers_changed
                || fit_due
                || self.prices_repriced
                || price_evidence
            {
                let historical = self.history;
                let paced = historical || self.initial_fitting || quota_share::upgrade_due(&ctx)?;
                if historical {
                    self.fit_at = None;
                }
                let started = Instant::now();
                let cpu_start = thread_cpu_time();
                let run = || {
                    let _cpu = crate::cpu::measure(if historical {
                        "quota_rate_evidence"
                    } else {
                        "quota_rate_fit"
                    });
                    quota_share::advance(&ctx, SNAPSHOTS)
                };
                let (progress, retry, divisor) = if paced {
                    let Some(divisor) = gate.divisor(state, now, ingesting) else {
                        self.defer(now, REPLAY_RECHECK);
                        self.next = Some(now + REPLAY_RECHECK);
                        return Ok(());
                    };
                    let (progress, retry) = with_replay_budget(divisor, run);
                    (progress, retry, divisor)
                } else {
                    (Some(run()), None, 1)
                };
                let Some(progress) = progress else {
                    let retry = retry.unwrap_or(now + REPLAY_RECHECK);
                    self.defer(now, retry.saturating_duration_since(now));
                    self.next = Some(retry);
                    return Ok(());
                };
                let progress = progress?;
                self.prices_repriced = false;
                let cpu = cpu_start
                    .zip(thread_cpu_time())
                    .map_or_else(|| started.elapsed(), |(a, b)| b.saturating_sub(a));
                #[cfg(all(test, windows))]
                if historical {
                    super::super::steady_bench::busy::history_batch(started.elapsed(), cpu);
                }
                self.history = quota_share::has_history(&store)?;
                self.initial_fitting =
                    progress.remaining && (self.initial_fitting || (historical && !self.history));
                if progress.remaining {
                    self.next = Some((started + cpu.saturating_mul(divisor)).max(Instant::now()));
                    // A live page can have another page or a fit waiting.
                    self.fit_at = self.next.filter(|_| !self.history);
                } else {
                    self.fit_at = progress.next_fit_ms.map(|at| {
                        now + Duration::from_millis(at.saturating_sub(ctx.now_ms).max(0) as u64)
                    });
                }
                if progress.fitted && cpu >= Duration::from_millis(50) {
                    log::warn!(
                        "Quota rate fit took {:.1} CPU ms",
                        cpu.as_secs_f64() * 1000.0
                    );
                }
                self.emit_pending |= progress.changed;
                processed = true;
            }
            if let Some(old) = &self.last_seen {
                let _cpu = crate::cpu::measure("quota_rate_usage");
                let (revision, affected) = quota_share::visibility(&ctx, old)?;
                self.emit_pending |=
                    affected || revision.fit != old.fit || revision.reading != old.reading;
                if affected && revision.usage != old.usage {
                    self.streaming_until = Some(now + STREAM_INTERVAL);
                }
                self.last_seen = Some(revision);
            } else {
                self.last_seen = Some(store.quota_rate_revision()?);
            }
            if self.cleanup.is_some_and(|at| at <= now) {
                if self.history || processed || ingesting {
                    self.cleanup = Some(
                        self.next
                            .unwrap_or(now + REPLAY_RECHECK)
                            .max(now + WRITER_RECHECK),
                    );
                } else {
                    self.pace_cleanup(&store, state, now, gate)?;
                }
            }
            Ok(())
        })();
        if result.is_err() {
            log::warn!("Could not update quota rates");
            self.head = None;
            self.next = Some(now + STORAGE_RETRY);
            self.defer(now, STORAGE_RETRY);
        }
    }

    fn pace_cleanup(
        &mut self,
        store: &tokencup_store::Store,
        state: &AppState,
        now: Instant,
        gate: &mut ReplayGate,
    ) -> StoreResult<()> {
        let Some(divisor) = gate.divisor(state, now, false) else {
            self.cleanup = Some(now + REPLAY_RECHECK);
            return Ok(());
        };
        if divisor == super::replay_gate::BUSY_DIVISOR {
            self.cleanup = Some(now + REPLAY_RECHECK);
            return Ok(());
        }
        let _cpu = crate::cpu::measure("quota_rate_cleanup");
        let started = Instant::now();
        let before = thread_cpu_time();
        let (remaining, retry) =
            with_replay_budget(divisor, || store.cleanup_legacy_quota_rates(CLEANUP_ROWS));
        let cpu = before
            .zip(thread_cpu_time())
            .map_or_else(|| started.elapsed(), |(a, b)| b.saturating_sub(a));
        self.cleanup = match remaining {
            Some(remaining) => {
                remaining?.then(|| (started + cpu.saturating_mul(divisor)).max(Instant::now()))
            }
            None => Some(retry.unwrap_or(now + REPLAY_RECHECK)),
        };
        Ok(())
    }

    fn defer(&mut self, now: Instant, delay: Duration) {
        for timer in [&mut self.next, &mut self.fit_at, &mut self.cleanup] {
            if timer.is_some_and(|at| at <= now) {
                *timer = Some(now + delay);
            }
        }
    }

    fn emit_deadline(&self) -> Option<Instant> {
        self.last_emit.filter(|_| self.emit_pending).map(|last| {
            let interval = if self
                .streaming_until
                .is_some_and(|until| until > last + EMIT_INTERVAL)
            {
                STREAM_INTERVAL
            } else {
                EMIT_INTERVAL
            };
            last + interval
        })
    }

    fn publish_due<R: Runtime>(&mut self, app: &AppHandle<R>, now: Instant) {
        if !self.emit_pending || self.emit_deadline().is_some_and(|at| now < at) {
            return;
        }
        self.emit_pending = false;
        self.last_emit = Some(now);
        let _cpu = crate::cpu::measure("event_emit");
        let _ = app.emit(QUOTA_SHARES_UPDATED, ());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_streaming_changes_and_keeps_the_trailing_deadline() {
        let now = Instant::now();
        let mut work = Work {
            last_emit: Some(now),
            emit_pending: true,
            ..Work::default()
        };
        assert_eq!(work.emit_deadline(), Some(now + EMIT_INTERVAL));
        work.streaming_until = Some(now + STREAM_INTERVAL);
        assert_eq!(work.emit_deadline(), Some(now + STREAM_INTERVAL));
        work.emit_pending = false;
        assert_eq!(work.emit_deadline(), None);
    }
}
