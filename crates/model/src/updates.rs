use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum UpdateState {
    Unavailable,
    Idle,
    Checking,
    Available,
    Downloading,
    Installing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum UpdateError {
    Network,
    Signature,
    Invalid,
    Install,
    Busy,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateStatus {
    pub state: UpdateState,
    pub current_version: String,
    #[ts(optional = nullable)]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Record<string, string>")]
    pub notes: Option<std::collections::BTreeMap<String, String>>,
    #[ts(optional = nullable, type="number | null")]
    pub published_ms: Option<i64>,
    pub skipped: bool,
    pub can_install: bool,
    #[ts(optional = nullable)]
    pub progress: Option<f64>,
    #[ts(optional = nullable, type="number | null")]
    pub checked_ms: Option<i64>,
    #[ts(optional = nullable)]
    pub error: Option<UpdateError>,
}
