//! Multi-device sync (docs/design/MULTI-DEVICE.md). Contract 0.13.0.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Hardware / runtime hint for a device's icon. Best effort, detected locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DeviceKind {
    Desktop,
    Laptop,
    Server,
    Wsl,
    Unknown,
}

/// Where a device stands relative to this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DeviceLink {
    /// This device.
    Local,
    /// Paired: its summaries are merged into every view.
    Paired,
    /// Seen on the network (mDNS) or added by address, not paired yet.
    Discovered,
}

/// One row of 设置 → 多设备同步 and of the device filter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DeviceInfo {
    /// Stable random id of the install (UUID). Never a hardware id.
    pub id: String,
    /// Display name, the host name unless the user renamed it.
    pub name: String,
    pub kind: DeviceKind,
    pub link: DeviceLink,
    /// Reachable now (an open connection or a fresh mDNS announcement).
    pub online: bool,
    /// Last successful exchange of summaries (epoch ms). Null for local / never synced.
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub last_sync_ms: Option<i64>,
    /// Last time the device was seen on the network (epoch ms).
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub last_seen_ms: Option<i64>,
    /// Host name or address it was reached at, for display only (e.g. "WORK-LAPTOP.local").
    #[serde(default)]
    #[ts(optional = nullable)]
    pub address: Option<String>,
    #[serde(default)]
    #[ts(optional = nullable)]
    pub app_version: Option<String>,
    /// IANA time zone of the device (its "today" ends at its own midnight).
    #[serde(default)]
    #[ts(optional = nullable)]
    pub time_zone: Option<String>,
    /// Short public-key fingerprint shown on both sides while pairing.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub fingerprint: Option<String>,
    /// Bytes exchanged with this peer since the app started.
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub bytes_sent: Option<u64>,
    #[serde(default)]
    #[ts(optional = nullable, as = "Option<f64>")]
    pub bytes_received: Option<u64>,
    /// The peer reports sessions this device also has (two collectors read one log dir); counted once.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub overlapping_sessions: Option<u32>,
    /// Short reason when the last exchange failed (e.g. "版本不兼容", "已在对方取消配对").
    #[serde(default)]
    #[ts(optional = nullable)]
    pub last_error: Option<String>,
}

/// Code shown on this device while it waits for another device to pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PairingCode {
    /// 6 digits.
    pub code: String,
    #[ts(type = "number")]
    pub expires_ms: i64,
}

/// Which devices (and, since 0.17.0, which subscription) a read command covers.
/// Null / absent = every paired device plus this one, no subscription filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DeviceScope {
    /// Device ids to include. Empty = all.
    #[serde(default)]
    pub devices: Vec<String>,
    /// Only usage this subscription is credited with, by the same rule as payback
    /// (docs/design/SUBSCRIPTION-VIEW.md). Subscription id from `AppSettings.subscriptions`;
    /// null = no filter; an unknown id gives empty results.
    #[serde(default)]
    #[ts(optional)]
    pub subscription: Option<String>,
    /// Since 0.20.0: only usage of this model (exact normalized name, as in `ModelStats.model`).
    #[serde(default)]
    #[ts(optional)]
    pub model: Option<String>,
    /// Since 0.20.0: only usage of this project id.
    #[serde(default)]
    #[ts(optional)]
    pub project_id: Option<String>,
}

/// 设置 → 多设备同步. Absent = sync off with defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SyncSettings {
    /// Master switch. Off: no socket, no mDNS. Default false.
    pub enabled: bool,
    /// This device's display name; null = host name.
    #[serde(default)]
    #[ts(optional = nullable)]
    pub device_name: Option<String>,
    /// Send project names to paired devices (false = hashed ids only). Default true.
    #[serde(default = "default_true")]
    pub share_project_names: bool,
    /// Widget totals cover all devices (false = this device only). Default true.
    #[serde(default = "default_true")]
    pub widget_all_devices: bool,
    /// Accept connections from any network, not only private LAN / Tailscale ranges. Default false.
    #[serde(default)]
    pub allow_any_network: bool,
    /// Host names or `host:port` to reach peers that mDNS cannot find (VPN, Tailscale, blocked multicast).
    #[serde(default)]
    pub manual_addresses: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for SyncSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            device_name: None,
            share_project_names: true,
            widget_all_devices: true,
            allow_any_network: false,
            manual_addresses: Vec::new(),
        }
    }
}
