use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use chrono::DateTime;
use serde_json::Value;
use tokencup_model::{Harness, ModelError, ModelResult, QuotaProvider, QuotaSnapshot, QuotaSource};
use walkdir::WalkDir;

use crate::{
    codex_account_id, codex_credits, codex_window, harness_home, now_ms, seconds_to_ms,
    set_codex_plan, snapshot, window,
};

const TAIL_BYTES: u64 = 256 * 1024;

/// Reads the most recent Codex session quota available from local rollout tails.
pub struct CodexRollout {
    sessions: Option<PathBuf>,
    // Where each rollout without a quota event was read to. API-key sessions
    // never have one, so without this every fetch reads every tail again.
    checked: Mutex<HashMap<PathBuf, u64>>,
}

/// Account-scoped plan evidence from a timestamped rollout event.
pub struct RolloutPlan {
    pub account_key: String,
    pub plan: String,
    pub at_ms: i64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PlanScanStats {
    pub files_scanned: usize,
    pub files_skipped: usize,
    pub traversal_errors: usize,
}

// Bound time spent parsing in each burst, even for large or cached rollouts.
struct ScanPacer(Instant);

impl ScanPacer {
    fn pause_if_due(&mut self) {
        if self.0.elapsed() >= Duration::from_millis(6) {
            std::thread::sleep(Duration::from_millis(40));
            self.0 = Instant::now();
        }
    }
}

impl CodexRollout {
    /// Use the sessions directory beneath the given Codex home.
    pub fn new(codex_home: impl AsRef<Path>) -> Self {
        Self {
            sessions: Some(codex_home.as_ref().join("sessions")),
            checked: Mutex::default(),
        }
    }

    /// One-time history scan, including archived sessions. Keep observations
    /// from overlapping sessions so the caller can merge them chronologically.
    /// Returns None on cancellation. Unreadable files and directories are
    /// counted separately so readable history can still be imported.
    pub fn scan_plan_history(
        &self,
        cancelled: impl Fn() -> bool,
        mut observe: impl FnMut(RolloutPlan),
    ) -> Option<PlanScanStats> {
        self.visit_plan_files(&cancelled, |path, pacer| {
            Ok::<_, std::convert::Infallible>(Some(
                File::open(path).and_then(|file| scan_file(file, pacer, &cancelled, &mut observe)),
            ))
        })
        .ok()
        .flatten()
    }

    /// Resume at completed file revisions. A cancelled file is never staged.
    pub fn resume_plan_history<E>(
        &self,
        cancelled: impl Fn() -> bool,
        mut needed: impl FnMut(&Path, &std::fs::Metadata) -> Result<bool, E>,
        mut stage: impl FnMut(&Path, &std::fs::Metadata, Vec<RolloutPlan>) -> Result<(), E>,
    ) -> Result<Option<PlanScanStats>, E> {
        self.visit_plan_files(&cancelled, |path, pacer| {
            let Ok(metadata) = path.metadata() else {
                return Ok(Some(Err(io::Error::other("Could not stat rollout"))));
            };
            if !needed(path, &metadata)? {
                return Ok(None);
            }
            let mut points = Vec::new();
            let result = File::open(path).and_then(|file| {
                scan_file(file, pacer, &cancelled, &mut |point| points.push(point))
            });
            if matches!(result, Ok(true)) {
                stage(path, &metadata, points)?;
            }
            Ok(Some(result))
        })
    }

    fn visit_plan_files<E>(
        &self,
        cancelled: &impl Fn() -> bool,
        mut scan: impl FnMut(&Path, &mut ScanPacer) -> Result<Option<io::Result<bool>>, E>,
    ) -> Result<Option<PlanScanStats>, E> {
        let mut stats = PlanScanStats::default();
        let Some(home) = self.sessions.as_deref().and_then(Path::parent) else {
            return Ok((!cancelled()).then_some(stats));
        };
        let mut pacer = ScanPacer(Instant::now());
        for (dir, depth) in [("sessions", 4), ("archived_sessions", 1)] {
            let root = home.join(dir);
            for entry in WalkDir::new(root).follow_root_links(false).max_depth(depth) {
                pacer.pause_if_due();
                if cancelled() {
                    return Ok(None);
                }
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        if error.depth() != 0
                            || !error
                                .io_error()
                                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
                        {
                            stats.traversal_errors += 1;
                        }
                        continue;
                    }
                };
                if entry.file_type().is_file() && is_rollout(entry.path()) {
                    match scan(entry.path(), &mut pacer)? {
                        Some(Ok(true)) => stats.files_scanned += 1,
                        Some(Ok(false)) => return Ok(None),
                        Some(Err(_)) => stats.files_skipped += 1,
                        None => {}
                    }
                }
            }
        }
        Ok((!cancelled()).then_some(stats))
    }
}

fn is_rollout(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("rollout-") && name.ends_with(".jsonl"))
}

fn scan_file(
    file: File,
    pacer: &mut ScanPacer,
    cancelled: &impl Fn() -> bool,
    observe: &mut impl FnMut(RolloutPlan),
) -> io::Result<bool> {
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut line = Vec::new();
    let mut session_account = None;
    let mut bytes = 0;
    loop {
        if cancelled() {
            return Ok(false);
        }
        // Amortize clock reads across short lines.
        if bytes >= 64 * 1024 {
            pacer.pause_if_due();
            bytes = 0;
        }
        line.clear();
        let len = reader.read_until(b'\n', &mut line)?;
        if len == 0 {
            return Ok(true);
        }
        bytes += len;
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        if !text.contains("\"plan_type\"") && !text.contains("\"session_meta\"") {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        let payload = &event["payload"];
        if event["type"] == "session_meta" {
            session_account = codex_account_id(payload)
                .or_else(|| codex_account_id(&event))
                .map(|id| crate::account_hash(&[id.trim()]));
            continue;
        }
        let limits = &payload["rate_limits"];
        if event["type"] != "event_msg" || payload["type"] != "token_count" {
            continue;
        }
        let Some((plan, at_ms)) = limits["plan_type"].as_str().zip(
            event["timestamp"]
                .as_str()
                .and_then(|date| DateTime::parse_from_rfc3339(date).ok())
                .map(|date| date.timestamp_millis()),
        ) else {
            continue;
        };
        let plan = plan.trim().to_ascii_lowercase();
        if plan.is_empty() {
            continue;
        }
        let account_key = codex_account_id(limits)
            .or_else(|| codex_account_id(payload))
            .or_else(|| codex_account_id(&event))
            .map(|id| crate::account_hash(&[id.trim()]))
            .or_else(|| session_account.clone())
            .unwrap_or_else(|| "default".into());
        observe(RolloutPlan {
            account_key,
            plan,
            at_ms,
        });
    }
}

impl Default for CodexRollout {
    fn default() -> Self {
        Self {
            sessions: harness_home("CODEX_HOME", ".codex").map(|home| home.join("sessions")),
            checked: Mutex::default(),
        }
    }
}

impl QuotaProvider for CodexRollout {
    fn harness(&self) -> Harness {
        Harness::Codex
    }

    fn is_available(&self) -> bool {
        self.sessions.as_deref().is_some_and(Path::is_dir)
    }

    fn uses_network(&self) -> bool {
        false
    }

    fn fetch(&self) -> ModelResult<Vec<QuotaSnapshot>> {
        let mut checked = self.checked.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(self
            .sessions
            .as_deref()
            .map(|sessions| find_latest(sessions, now_ms(), &mut checked))
            .transpose()?
            .flatten()
            .into_iter()
            .collect())
    }
}

fn find_latest(
    sessions: &Path,
    now: i64,
    checked: &mut HashMap<PathBuf, u64>,
) -> ModelResult<Option<QuotaSnapshot>> {
    if !sessions.exists() {
        return Ok(None);
    }
    let mut read_failed = false;
    let mut files = Vec::new();
    for entry in WalkDir::new(sessions).follow_root_links(false) {
        let Ok(entry) = entry else {
            read_failed = true;
            continue;
        };
        if entry.file_type().is_file() && is_rollout(entry.path()) {
            let metadata = entry.metadata().ok();
            let modified = metadata.as_ref().and_then(|meta| meta.modified().ok());
            files.push((
                modified.unwrap_or(SystemTime::UNIX_EPOCH),
                entry.into_path(),
                metadata.map(|meta| meta.len()),
            ));
        }
    }
    if checked.len() > files.len() {
        let current = files
            .iter()
            .map(|(_, path, _)| path)
            .collect::<HashSet<_>>();
        checked.retain(|path, _| current.contains(path));
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    for (_, path, len) in files {
        let from = checked.get(&path).copied();
        if from.is_some() && from == len {
            continue;
        }
        match read_tail(&path, from.unwrap_or(0)) {
            Ok((tail, end)) => {
                if let Some(mut quota) = parse_tail(&tail, now) {
                    if quota.account_key == "default" {
                        if let Ok(Some(key)) = read_session_account(&path) {
                            quota.account_key = key;
                        }
                    }
                    checked.remove(&path);
                    return Ok(Some(quota));
                }
                checked.insert(path, end);
            }
            Err(_) => read_failed = true,
        }
    }
    if read_failed {
        return Err(ModelError::Io("Could not read Codex rollout files".into()));
    }
    Ok(None)
}

/// The last lines of a file after the line boundary `from`, and the end of its
/// last complete line.
fn read_tail(path: &Path, from: u64) -> io::Result<(Vec<u8>, u64)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    // A shorter file was replaced.
    let from = if from > len { 0 } else { from };
    let start = len.saturating_sub(TAIL_BYTES).max(from);
    // Read one preceding byte to tell whether the tail starts on a line boundary.
    file.seek(SeekFrom::Start(start.saturating_sub(1)))?;
    let mut tail = Vec::new();
    file.take(TAIL_BYTES + u64::from(start > 0))
        .read_to_end(&mut tail)?;
    let end = tail
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(start, |i| start + i as u64 + u64::from(start == 0));
    if start > 0 {
        let boundary = tail
            .iter()
            .position(|&b| b == b'\n')
            .map_or(tail.len(), |i| i + 1);
        tail.drain(..boundary);
    }
    Ok((tail, end))
}

fn read_session_account(path: &Path) -> io::Result<Option<String>> {
    let mut first = Vec::new();
    BufReader::new(File::open(path)?.take(TAIL_BYTES)).read_until(b'\n', &mut first)?;
    Ok(serde_json::from_slice::<Value>(&first)
        .ok()
        .and_then(|event| {
            (event["type"] == "session_meta")
                .then(|| codex_account_id(&event["payload"]).or_else(|| codex_account_id(&event)))
                .flatten()
                .map(|id| crate::account_hash(&[id]))
        }))
}

fn parse_tail(tail: &[u8], now: i64) -> Option<QuotaSnapshot> {
    for line in tail.rsplit(|byte| *byte == b'\n') {
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let payload = &event["payload"];
        let limits = &payload["rate_limits"];
        if event["type"] != "event_msg" || payload["type"] != "token_count" || !limits.is_object() {
            continue;
        }
        let observed = event["timestamp"]
            .as_str()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map_or(now, |date| date.timestamp_millis().min(now));
        let mut quota = snapshot(
            Harness::Codex,
            QuotaSource::SessionLog,
            codex_account_id(limits)
                .or_else(|| codex_account_id(payload))
                .or_else(|| codex_account_id(&event)),
            observed,
        );
        for entry in [&limits["primary"], &limits["secondary"]] {
            let Some(used) = entry["used_percent"].as_f64() else {
                continue;
            };
            let minutes = entry["window_minutes"]
                .as_u64()
                .and_then(|m| u32::try_from(m).ok())
                .filter(|&m| m > 0);
            let reset = entry["resets_at"].as_i64().and_then(seconds_to_ms);
            let used = if reset.is_some_and(|ms| ms <= now) {
                0.0
            } else {
                used
            };
            let (kind, label) = codex_window(minutes);
            quota
                .windows
                .extend(window(kind, label, used, reset, minutes));
        }
        set_codex_plan(&mut quota, &limits["plan_type"]);
        quota.credits_usd = codex_credits(&limits["credits"]);
        if quota.windows.is_empty() && quota.credits_usd.is_none() {
            quota.error = Some("Codex rollout returned no quota windows".into());
        }
        return Some(quota);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tokencup_model::QuotaWindowKind;

    const PAIRED: &[u8] = include_bytes!("../../../fixtures/quota/codex-rollout-paired.jsonl");
    const WEEKLY: &[u8] = include_bytes!("../../../fixtures/quota/codex-rollout-weekly.jsonl");
    const NOW: i64 = 1_893_456_000_000;

    #[test]
    fn reads_latest_complete_quota_event_and_zeroes_past_resets() {
        let quota = parse_tail(PAIRED, NOW).unwrap();
        assert_eq!(quota.windows.len(), 2);
        assert_eq!(quota.windows[0].kind, QuotaWindowKind::FiveHour);
        assert_eq!(quota.windows[0].used_percent, 31.5);
        assert_eq!(quota.windows[0].resets_at_ms, Some(1_893_456_900_000));
        assert_eq!(quota.windows[1].kind, QuotaWindowKind::Weekly);
        assert_eq!(quota.windows[1].used_percent, 0.0);
        assert_eq!(quota.credits_usd, Some(17.25));
    }

    #[test]
    fn single_primary_can_be_weekly() {
        let quota = parse_tail(WEEKLY, NOW).unwrap();
        assert_eq!(quota.source, QuotaSource::SessionLog);
        assert_eq!(quota.fetched_ms, NOW - 300_000);
        assert_eq!(quota.account_label.as_deref(), Some("Pro 100"));
        assert_eq!(quota.windows.len(), 1);
        assert_eq!(quota.windows[0].kind, QuotaWindowKind::Weekly);
        assert_eq!(quota.windows[0].used_percent, 15.0);
        assert_eq!(quota.credits_usd, None);
    }

    #[test]
    fn uses_chatgpt_account_identity_from_the_event_or_session_metadata() {
        let quota = parse_tail(
            br#"{"type":"event_msg","payload":{"type":"token_count","account_id":"fixture-account","rate_limits":{"primary":{"used_percent":10}}}}"#,
            NOW,
        ).unwrap();
        let account = crate::account_hash(&["fixture-account"]);
        assert_eq!(quota.account_key, account);
        assert_eq!(quota.vendor.as_deref(), Some("openai"));

        let home = tempfile::tempdir().unwrap();
        let sessions = home.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        let mut log =
            br#"{"type":"session_meta","payload":{"chatgpt_account_id":"fixture-account"}}"#
                .to_vec();
        log.push(b'\n');
        log.extend(WEEKLY);
        fs::write(sessions.join("rollout-a.jsonl"), log).unwrap();
        let quota = find_latest(&sessions, NOW, &mut HashMap::new())
            .unwrap()
            .unwrap();
        assert_eq!(quota.account_key, account);
    }

    #[test]
    fn scans_files_in_order_and_stops_at_first_quota() {
        let home = tempfile::tempdir().unwrap();
        let provider = CodexRollout::new(home.path());
        assert!(!provider.is_available());
        let dir = home.path().join("sessions/2030/01/01");
        fs::create_dir_all(&dir).unwrap();
        assert!(provider.is_available());
        for (name, data, offset) in [
            ("rollout-a.jsonl", PAIRED, 0),
            ("rollout-b.jsonl", WEEKLY, 1),
            ("rollout-c.jsonl", b"not json", 2),
            ("ignored.jsonl", PAIRED, 3),
        ] {
            let path = dir.join(name);
            fs::write(&path, data).unwrap();
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(offset))
                .unwrap();
        }
        let result = find_latest(&home.path().join("sessions"), NOW, &mut HashMap::new())
            .unwrap()
            .unwrap();
        assert_eq!(result.windows[0].used_percent, 15.0);
    }

    #[test]
    fn streams_plan_history_from_archived_and_active_rollouts() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path();
        let active = root.join("sessions/2024/01/10");
        let archive = root.join("archived_sessions");
        for (dir, date, plan) in [
            (active, "2024-01-10T00:00:00Z", "pro"),
            (archive, "2024-01-01T00:00:00Z", "plus"),
        ] {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("rollout-fixture.jsonl"), format!(
                concat!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"account_id\":\"fixture\"}}}}\n",
                    "{{\"type\":\"event_msg\",\"timestamp\":\"{}\",\"payload\":{{",
                    "\"type\":\"token_count\",\"rate_limits\":{{\"plan_type\":\"{}\"}}}}}}\n",
                    "{{\"type\":\"event_msg\",\"payload\":{{",
                    "\"type\":\"token_count\",\"rate_limits\":{{\"plan_type\":\"ignore_missing_timestamp\"}}}}}}\n",
                ),
                date, plan
            )).unwrap();
        }
        let mut plans = Vec::new();
        let stats = CodexRollout::new(root)
            .scan_plan_history(|| false, |plan| plans.push(plan))
            .unwrap();
        assert_eq!(stats.files_scanned, 2);
        assert_eq!(stats.files_skipped, 0);
        plans.sort_by_key(|point| point.at_ms);
        assert_eq!(plans.len(), 2);
        assert_eq!(plans[0].plan, "plus");
        assert_eq!(plans[1].plan, "pro");
        assert!(plans
            .iter()
            .all(|point| point.account_key == crate::account_hash(&["fixture"])));
    }

    #[test]
    fn stops_plan_history_scan_when_cancelled() {
        let home = tempfile::tempdir().unwrap();
        let sessions = home.path().join("sessions");
        fs::create_dir(&sessions).unwrap();
        let line = concat!(
            "{\"type\":\"event_msg\",\"timestamp\":\"2024-01-01T00:00:00Z\",\"payload\":{",
            "\"type\":\"token_count\",\"rate_limits\":{\"plan_type\":\"plus\"}}}\n",
        );
        fs::write(sessions.join("rollout-fixture.jsonl"), line.repeat(2)).unwrap();
        let seen = std::cell::Cell::new(0);
        let stats = CodexRollout::new(home.path())
            .scan_plan_history(|| seen.get() > 0, |_| seen.set(seen.get() + 1));
        assert!(stats.is_none());
        assert_eq!(seen.get(), 1);
    }

    #[test]
    fn does_not_parse_bytes_before_tail_boundary() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut data = WEEKLY.to_vec();
        data.extend(std::iter::repeat_n(b'x', TAIL_BYTES as usize));
        data.push(b'\n');
        fs::write(file.path(), &data).unwrap();
        assert!(parse_tail(&read_tail(file.path(), 0).unwrap().0, NOW).is_none());

        data.extend(WEEKLY);
        let end = data.len();
        data[end - TAIL_BYTES as usize - 1] = b'\n';
        fs::write(file.path(), &data).unwrap();
        assert_eq!(
            read_tail(file.path(), 0).unwrap().0.len() as u64,
            TAIL_BYTES
        );
        assert!(parse_tail(&read_tail(file.path(), 0).unwrap().0, NOW).is_some());
    }

    #[test]
    fn unknown_duration_uses_a_label_and_invalid_percent_stays_missing() {
        let data = br#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":125,"window_minutes":2880},"secondary":{"window_minutes":300}}}}"#;
        let quota = parse_tail(data, NOW).unwrap();
        assert_eq!(quota.windows.len(), 1);
        assert_eq!(quota.windows[0].kind, QuotaWindowKind::Other);
        assert_eq!(quota.windows[0].label, "2 days");
        assert_eq!(quota.windows[0].used_percent, 100.0);
    }

    #[test]
    fn reads_only_what_was_added_to_files_without_a_quota() {
        use std::io::Write;
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("rollout-fixture.jsonl");
        let empty = b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"rate_limits\":null}}\n";
        fs::write(&path, empty).unwrap();
        let append = |bytes: &[u8]| {
            let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
            file.write_all(bytes).unwrap();
        };
        let mut checked = HashMap::new();
        assert_eq!(find_latest(home.path(), NOW, &mut checked).unwrap(), None);
        assert_eq!(checked[&path], empty.len() as u64);

        // The unfinished line is read again once it is complete.
        let (head, rest) = WEEKLY.split_at(20);
        append(head);
        assert_eq!(find_latest(home.path(), NOW, &mut checked).unwrap(), None);
        assert_eq!(checked[&path], empty.len() as u64);
        let (tail, end) = read_tail(&path, empty.len() as u64).unwrap();
        assert_eq!((tail.as_slice(), end), (head, empty.len() as u64));
        append(rest);
        let quota = find_latest(home.path(), NOW, &mut checked).unwrap();
        assert_eq!(quota.unwrap().windows[0].used_percent, 15.0);
        assert!(checked.is_empty());

        // A replaced, shorter file is read from its start.
        checked.insert(path.clone(), 1 << 30);
        fs::write(&path, WEEKLY).unwrap();
        assert!(find_latest(home.path(), NOW, &mut checked)
            .unwrap()
            .is_some());

        fs::remove_file(&path).unwrap();
        checked.insert(path, 1);
        assert_eq!(find_latest(home.path(), NOW, &mut checked).unwrap(), None);
        assert!(checked.is_empty());
    }
}
