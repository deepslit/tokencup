//! Build and apply opaque summaries for a paired-device transport.
//! The transport supplies the authenticated device ID and keeps each peer's
//! acknowledged revision. Pass zero for the initial or recovery snapshot.
//!
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::sync::OnceLock;

use chrono::{Days, NaiveDate, Utc};
use jiff::{tz::TimeZone, Timestamp};
use serde_json::Value;
use tokencup_model::{DeviceKind, SyncSettings};
use tokencup_store::devices::{
    account_key_for_sync, host_name, private_project_id, Allocation, Change, SummaryRow, Usage,
};
use tokencup_store::{Store, StoreError, StoreResult};

pub use tokencup_store::devices::{Applied, Delta, DeviceMeta};
pub const PROTO: u32 = 1;
pub const MAX_DECODED_BYTES: usize = 16 * 1024 * 1024;
const DAY: i64 = 86_400_000;
const HOUR: i64 = 3_600_000;

/// A changed projection policy requires a full snapshot (pass a zero revision).
#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub share_project_names: bool,
    pub now_ms: i64,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            share_project_names: true,
            now_ms: Utc::now().timestamp_millis(),
        }
    }
}

impl BuildOptions {
    pub fn from_settings(settings: &SyncSettings) -> Self {
        Self {
            share_project_names: settings.share_project_names,
            ..Self::default()
        }
    }
}

pub fn local_device(store: &Store) -> StoreResult<DeviceMeta> {
    device_at(store, Utc::now().timestamp_millis())
}

fn device_at(store: &Store, now_ms: i64) -> StoreResult<DeviceMeta> {
    let mut device = local_identity(store)?;
    device.generated_ms = now_ms;
    device.last_event_ms = store.last_summary_event_times()?;
    Ok(device)
}

/// The install identity for discovery and settings. Does not read usage history.
pub fn local_identity(store: &Store) -> StoreResult<DeviceMeta> {
    static ZONE: OnceLock<String> = OnceLock::new();
    let name = store
        .kv_get::<Value>("settings")?
        .and_then(|value| {
            value["sync"]["deviceName"]
                .as_str()
                .map(str::trim)
                .map(str::to_owned)
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| host_name().to_owned());
    let kind = if std::env::var_os("WSL_DISTRO_NAME").is_some()
        || std::env::var_os("WSL_INTEROP").is_some()
    {
        DeviceKind::Wsl
    } else if std::env::var_os("SSH_CONNECTION").is_some() {
        DeviceKind::Server
    } else {
        hardware_kind()
    };
    let time_zone = ZONE
        .get_or_init(|| {
            iana_time_zone::get_timezone()
                .ok()
                .filter(|zone| TimeZone::get(zone).is_ok())
                .unwrap_or_else(|| "UTC".into())
        })
        .clone();
    Ok(DeviceMeta {
        id: store.local_device_id()?,
        name,
        kind,
        time_zone,
        generated_ms: Utc::now().timestamp_millis(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        last_event_ms: BTreeMap::new(),
    })
}

#[cfg(windows)]
fn hardware_kind() -> DeviceKind {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    let mut status = SYSTEM_POWER_STATUS::default();
    // The OS fills a local, writable status structure.
    if unsafe { GetSystemPowerStatus(&mut status) } == 0 || status.BatteryFlag == 255 {
        return DeviceKind::Unknown;
    }
    if status.BatteryFlag & 128 == 0 {
        DeviceKind::Laptop
    } else {
        DeviceKind::Desktop
    }
}

/// Every MacBook has a smart battery and no desktop Mac has one. Hardware doesn't change
/// while the app runs, so the lookup runs once.
#[cfg(target_os = "macos")]
fn hardware_kind() -> DeviceKind {
    use std::ffi::{c_char, c_void};

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> u32;
        fn IOObjectRelease(object: u32) -> i32;
    }
    static KIND: OnceLock<DeviceKind> = OnceLock::new();
    *KIND.get_or_init(|| {
        // SAFETY: port 0 is kIOMainPortDefault. IOServiceGetMatchingService consumes the
        // matching dictionary, and the returned service is released here.
        unsafe {
            let matching = IOServiceMatching(c"AppleSmartBattery".as_ptr());
            if matching.is_null() {
                return DeviceKind::Desktop;
            }
            match IOServiceGetMatchingService(0, matching) {
                0 => DeviceKind::Desktop,
                service => {
                    IOObjectRelease(service);
                    DeviceKind::Laptop
                }
            }
        }
    })
}

/// The firmware's chassis type, else a system battery. Both are world-readable sysfs files.
#[cfg(target_os = "linux")]
fn hardware_kind() -> DeviceKind {
    static KIND: OnceLock<DeviceKind> = OnceLock::new();
    *KIND.get_or_init(|| {
        std::fs::read_to_string("/sys/class/dmi/id/chassis_type")
            .ok()
            .and_then(|code| code.trim().parse().ok())
            .and_then(chassis_kind)
            .unwrap_or_else(|| {
                if has_system_battery(std::path::Path::new("/sys/class/power_supply")) {
                    DeviceKind::Laptop
                } else {
                    DeviceKind::Unknown
                }
            })
    })
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn hardware_kind() -> DeviceKind {
    DeviceKind::Unknown
}

/// SMBIOS chassis types. Others (docking station, expansion chassis…) say nothing.
#[cfg(any(target_os = "linux", test))]
fn chassis_kind(code: u8) -> Option<DeviceKind> {
    match code {
        8..=11 | 14 | 30..=32 => Some(DeviceKind::Laptop),
        3..=7 | 13 | 15 | 16 | 24 | 35 | 36 => Some(DeviceKind::Desktop),
        17 | 23 | 25 | 28 | 29 => Some(DeviceKind::Server),
        _ => None,
    }
}

/// A battery that powers the system, not a mouse or headset battery (scope "Device").
#[cfg(any(target_os = "linux", test))]
fn has_system_battery(power_supply: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(power_supply) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let read = |name| std::fs::read_to_string(entry.path().join(name)).unwrap_or_default();
        read("type").trim() == "Battery" && read("scope").trim() != "Device"
    })
}

/// Materialize pending changes on a writable store before reporting its revision.
pub fn local_revision(store: &Store) -> StoreResult<u64> {
    store.local_summary_revision()
}

pub fn peer_revision(store: &Store, device_id: &str) -> StoreResult<Option<u64>> {
    store.peer_revision(device_id)
}

fn device_date(device: &DeviceMeta) -> StoreResult<NaiveDate> {
    let tz = TimeZone::get(&device.time_zone)
        .map_err(|_| StoreError::DeviceSummary("invalid time zone"))?;
    let instant = Timestamp::from_millisecond(device.generated_ms)
        .map_err(|_| StoreError::DeviceSummary("invalid generation time"))?;
    instant
        .to_zoned(tz)
        .date()
        .to_string()
        .parse()
        .map_err(|_| StoreError::DeviceSummary("invalid generation date"))
}

fn window_start(device: &DeviceMeta, days: u64) -> StoreResult<String> {
    device_date(device)?
        .checked_sub_days(Days::new(days))
        .map(|day| day.to_string())
        .ok_or(StoreError::DeviceSummary("invalid retention date"))
}

fn project_labels(
    store: &Store,
    changes: &mut Vec<Change>,
    full: bool,
    first_day: &str,
    first_session: i64,
    since_rev: u64,
) -> StoreResult<()> {
    let mut projects = BTreeMap::<String, u64>::new();
    for change in changes.iter() {
        let project = match &change.row {
            Some(SummaryRow::Day(row)) => row.project_id.as_ref(),
            Some(SummaryRow::Session(row)) => row.project_id.as_ref(),
            _ => None,
        };
        if let Some(id) = project {
            let rev = projects.entry(id.clone()).or_default();
            *rev = (*rev).max(change.rev);
        }
    }
    let mut selected = Vec::with_capacity(changes.len());
    for change in changes.drain(..) {
        if let Some(SummaryRow::Project { id, .. }) = &change.row {
            if projects.remove(id).is_none()
                && (full
                    || !store.local_project_in_summary_window(
                        id,
                        first_day,
                        first_session,
                        i64::MAX as u64,
                    )?)
            {
                continue;
            }
        }
        selected.push(change);
    }
    if !full {
        for (id, rev) in projects {
            if store.local_project_in_summary_window(&id, first_day, first_session, since_rev)? {
                continue;
            }
            if let Some(mut label) = store.local_project_change(&id)? {
                label.rev = rev;
                selected.push(label);
            }
        }
    }
    *changes = selected;
    Ok(())
}

fn prepare_rows(changes: &mut Vec<Change>, share: bool, first_session_day: &str) {
    changes.retain_mut(|change| {
        let (project, account) = match change.row.as_mut() {
            Some(SummaryRow::Day(row)) => {
                if row.date.as_str() < first_session_day {
                    let mut total = Usage::default();
                    for allocation in row.usage.drain(..) {
                        total.add(allocation.1);
                    }
                    row.usage.push(Allocation(None, total));
                }
                (row.project_id.as_mut(), row.account_key.as_mut())
            }
            Some(SummaryRow::Hour(row)) => (None, row.account_key.as_mut()),
            Some(SummaryRow::Session(row)) => (row.project_id.as_mut(), None),
            Some(SummaryRow::Project { .. }) => return share,
            Some(SummaryRow::Quota(row)) => (None, Some(&mut row.account_key)),
            Some(SummaryRow::Plan { account_key, .. }) => (None, Some(account_key)),
            None => (None, None),
        };
        if let Some(project) = project.filter(|_| !share) {
            *project = private_project_id(project);
        }
        if let Some(account) = account {
            if let std::borrow::Cow::Owned(hashed) = account_key_for_sync(account) {
                *account = hashed;
            }
        }
        true
    });
}

/// Build from an up-to-date summary on a writable store.
pub fn build_delta(store: &Store, since_rev: u64, opts: BuildOptions) -> StoreResult<Vec<u8>> {
    build_delta_with(store, since_rev, |_| Ok(opts))
}

/// Read the projection options in the same transaction as the advertised revision.
pub fn build_delta_with(
    store: &Store,
    since_rev: u64,
    options: impl FnOnce(&Store) -> StoreResult<BuildOptions>,
) -> StoreResult<Vec<u8>> {
    let delta = store.with_local_summary_at(
        || {
            let opts = options(store)?;
            Ok((opts.now_ms, opts))
        },
        |opts| {
            let device = device_at(store, opts.now_ms)?;
            let first_day = window_start(&device, 369)?;
            let first_session = opts.now_ms.saturating_sub(30 * DAY);
            let (to_rev, full, mut changes) = store.local_summary_changes(
                since_rev,
                &first_day,
                opts.now_ms.saturating_sub(48 * HOUR).div_euclid(HOUR) * HOUR,
                first_session,
            )?;
            let settings: Option<Value> = store.kv_get("settings")?;
            let share = opts.share_project_names
                && settings.as_ref().is_none_or(|settings| {
                    settings["sync"]["shareProjectNames"]
                        .as_bool()
                        .unwrap_or(true)
                });
            if share {
                project_labels(
                    store,
                    &mut changes,
                    full,
                    &first_day,
                    first_session,
                    since_rev,
                )?;
            }
            prepare_rows(&mut changes, share, &window_start(&device, 30)?);
            Ok(Delta {
                proto: PROTO,
                device,
                from_rev: if full { 0 } else { since_rev },
                to_rev,
                full,
                changes,
                price_snapshot: store.price_snapshot_since(if full { 0 } else { since_rev })?,
            })
        },
    )?;
    let raw = serde_json::to_vec(&delta)?;
    if raw.len() > MAX_DECODED_BYTES {
        return Err(StoreError::DeviceSummary("decoded payload exceeds 16 MiB"));
    }
    Ok(zstd::stream::encode_all(raw.as_slice(), 1)?)
}

pub fn apply_delta(store: &mut Store, device_id: &str, bytes: &[u8]) -> StoreResult<Applied> {
    let mut decoder = zstd::stream::read::Decoder::new(bytes)?;
    decoder.window_log_max(24)?;
    let mut raw = Vec::new();
    decoder
        .take((MAX_DECODED_BYTES + 1) as u64)
        .read_to_end(&mut raw)?;
    if raw.len() > MAX_DECODED_BYTES {
        return Err(StoreError::DeviceSummary("decoded payload exceeds 16 MiB"));
    }
    #[derive(serde::Deserialize)]
    struct Version {
        proto: u32,
    }
    if serde_json::from_slice::<Version>(&raw)
        .map_err(|_| StoreError::DeviceSummary("invalid protocol envelope"))?
        .proto
        != PROTO
    {
        return Err(StoreError::DeviceSummary("unsupported protocol version"));
    }
    let delta: Delta = serde_json::from_slice(&raw)
        .map_err(|_| StoreError::DeviceSummary("invalid protocol payload"))?;
    if delta.device.id != device_id || device_id == store.local_device_id()? {
        return Err(StoreError::DeviceSummary("wrong device ID"));
    }
    if delta.to_rev > i64::MAX as u64
        || delta.from_rev > delta.to_rev
        || (delta.full && delta.from_rev != 0)
        || delta
            .changes
            .iter()
            .any(|row| row.rev <= delta.from_rev || row.rev > delta.to_rev)
    {
        return Err(StoreError::DeviceSummary("invalid revision"));
    }
    let mut keys = HashSet::new();
    if delta.changes.iter().any(|change| !keys.insert(&change.key)) {
        return Err(StoreError::DeviceSummary("duplicate row key"));
    }
    let day = window_start(&delta.device, 369)?;
    store.store_peer_delta(delta, &day)
}

pub fn forget_device(store: &mut Store, device_id: &str) -> StoreResult<()> {
    store.forget_peer(device_id)
}

pub fn overlapping_sessions(
    store: &Store,
    now_ms: i64,
) -> StoreResult<std::collections::BTreeMap<String, u32>> {
    store.overlapping_peer_sessions(now_ms)
}

#[cfg(test)]
mod tests;
