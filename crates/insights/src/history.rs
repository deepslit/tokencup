use std::collections::BTreeMap;

use serde_json::{json, Value};
use tokencup_model::{HistorySource, HistorySourcePref, HistorySourceStatus};
use tokencup_store::{
    history::{Changes, SourceUsage},
    Store,
};

use crate::Result;

pub fn preferences(store: &Store) -> Result<BTreeMap<String, bool>> {
    let saved = store.kv_get::<Value>("settings")?.unwrap_or_default();
    let mut enabled: BTreeMap<_, _> = crate::settings::history_source_prefs(&saved)
        .unwrap_or_default()
        .into_iter()
        .map(|(id, pref)| (id, pref.enabled))
        .collect();
    if let Some(legacy) = saved["readCcSwitch"].as_bool() {
        enabled.insert("cc-switch".into(), legacy);
    }
    Ok(enabled)
}

pub fn set_enabled(store: &mut Store, id: &str, enabled: bool) -> Result<Changes> {
    let mut saved = store
        .kv_get::<Value>("settings")?
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut sources = crate::settings::history_source_prefs(&saved).unwrap_or_default();
    sources.insert(id.into(), HistorySourcePref { enabled });
    if id == "cc-switch" {
        saved["readCcSwitch"] = json!(enabled);
    } else if let Some(legacy) = saved["readCcSwitch"].as_bool() {
        sources.insert("cc-switch".into(), HistorySourcePref { enabled: legacy });
    }
    saved["historySources"] = serde_json::to_value(sources)?;
    store.save_history_settings(id, enabled, &saved)
}

pub fn initial(id: &str, name: &str, rank: u8, enabled: bool) -> HistorySource {
    HistorySource {
        id: id.into(),
        name: name.into(),
        detected: false,
        rank,
        enabled,
        status: if enabled {
            HistorySourceStatus::NothingToImport
        } else {
            HistorySourceStatus::Off
        },
        harnesses: Vec::new(),
        from_ms: None,
        to_ms: None,
        units: 0,
        imported_units: 0,
        duplicate_units: 0,
        unit: if rank >= 5 { "bucket" } else { "session" }.into(),
        imported_events: 0,
        imported_cost_usd: 0.0,
        last_read_ms: None,
        note: None,
    }
}

pub fn update_usage(store: &Store, source: &mut HistorySource) -> Result<()> {
    let SourceUsage {
        harnesses,
        from_ms,
        to_ms,
        units,
        imported_units,
        events,
        cost,
        bucket_only,
    } = store.history_source_usage(&source.id)?;
    source.harnesses = harnesses;
    source.from_ms = from_ms;
    source.to_ms = to_ms;
    source.units = units;
    source.imported_units = imported_units;
    source.duplicate_units = units.saturating_sub(imported_units);
    source.unit = if bucket_only && units > 0 || source.rank >= 5 {
        "bucket"
    } else {
        "session"
    }
    .into();
    source.imported_events = events;
    source.imported_cost_usd = cost;
    if matches!(
        source.status,
        HistorySourceStatus::Imported | HistorySourceStatus::NothingToImport
    ) {
        source.status = if events > 0 {
            HistorySourceStatus::Imported
        } else {
            HistorySourceStatus::NothingToImport
        };
    }
    Ok(())
}
#[test]
fn imported_settings_survive_settings_saves() -> Result<()> {
    let mut store = Store::open_in_memory()?;
    set_enabled(&mut store, "magpie", false)?;
    set_enabled(&mut store, "cc-switch", false)?;
    let mut saved = crate::settings::load(&store)?;
    assert!(!saved.read_cc_switch);
    let sources = saved.history_sources.as_ref().unwrap();
    assert!(!sources["magpie"].enabled);
    assert!(!sources["cc-switch"].enabled);
    saved.language = "en".into();
    crate::settings::save(&mut store, &saved)?;
    assert_eq!(preferences(&store)?.get("magpie"), Some(&false));
    assert_eq!(preferences(&store)?.get("cc-switch"), Some(&false));
    saved.read_cc_switch = true;
    saved
        .history_sources
        .as_mut()
        .unwrap()
        .insert("tokentracker".into(), HistorySourcePref { enabled: false });
    crate::settings::save(&mut store, &saved)?;
    assert_eq!(preferences(&store)?.get("cc-switch"), Some(&true));
    assert_eq!(preferences(&store)?.get("tokentracker"), Some(&false));
    saved.history_sources = None;
    crate::settings::save(&mut store, &saved)?;
    assert_eq!(preferences(&store)?.get("tokentracker"), Some(&false));
    Ok(())
}
