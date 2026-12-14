use std::path::Path;

use serde_json::Value;
use tauri::Url;
use tokencup_model::{Harness, ProviderConfig, ProviderOrigin};
use tokencup_quota::providers::ProviderSources;

pub(super) fn active_routes(
    sources: &ProviderSources,
    configs: &[ProviderConfig],
) -> Vec<(Harness, String)> {
    [
        (Harness::Claude, sources.claude_settings.first()),
        (Harness::Codex, sources.codex_config.as_ref()),
        (Harness::Gemini, sources.gemini_settings.as_ref()),
        (Harness::Kimi, sources.kimi_config.as_ref()),
        (Harness::Qoder, sources.qoder_settings.as_ref()),
        (Harness::Codebuddy, sources.codebuddy_settings.as_ref()),
    ]
    .into_iter()
    .filter_map(|(harness, path)| {
        let path = path?;
        let discovered = configs.iter().find(|config| {
            config.app == Some(harness)
                && config.origin == ProviderOrigin::HarnessConfig
                && config.active_in_harness
        });
        let discovered = discovered.and_then(|config| config.base_url.as_deref());
        let field = match harness {
            Harness::Claude => Some("/env/ANTHROPIC_BASE_URL"),
            Harness::Codebuddy => Some("/env/CODEBUDDY_BASE_URL"),
            Harness::Qoder => Some("/baseUrl"),
            _ => None,
        };
        let configured = field.map_or(Ok(None), |field| json_base_url(path, field));
        let route = match configured {
            Ok(base) => route_for(harness, base.as_deref().or(discovered), configs),
            Err(()) if discovered.is_some() => route_for(harness, discovered, configs),
            Err(()) => "unknown".into(),
        };
        Some((harness, route))
    })
    .collect()
}

fn json_base_url(path: &Path, field: &str) -> Result<Option<String>, ()> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    let doc: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).map_err(|_| ())?;
    Ok(doc
        .pointer(field)
        .and_then(Value::as_str)
        .map(str::to_owned))
}

fn normalized(raw: &str) -> Option<Url> {
    let mut url = Url::parse(raw.trim()).ok()?;
    if !matches!(url.scheme(), "https" | "http")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    let path = url.path().trim_end_matches('/').to_owned();
    url.set_path(&path);
    Some(url)
}

fn route_for(harness: Harness, base: Option<&str>, configs: &[ProviderConfig]) -> String {
    let Some(base) = base.filter(|base| !base.trim().is_empty()) else {
        return "official".into();
    };
    let Some(base) = normalized(base) else {
        return "unknown".into();
    };
    let official = match harness {
        Harness::Claude => Some("api.anthropic.com"),
        Harness::Codex => Some("api.openai.com"),
        _ => None,
    };
    if official.is_some() && base.host_str() == official {
        return "official".into();
    }
    configs
        .iter()
        .filter(|entry| {
            matches!(
                entry.origin,
                ProviderOrigin::Manual | ProviderOrigin::CcSwitch
            ) && entry.app.is_none_or(|app| app == harness)
                && entry.base_url.as_deref().and_then(normalized).as_ref() == Some(&base)
        })
        .min_by_key(|entry| (!entry.active_in_harness, &entry.id))
        .map_or_else(|| "unknown".into(), |entry| entry.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_use_effective_config_and_match_registered_provider_urls() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("settings.json");
        let codex = dir.path().join("config.toml");
        std::fs::write(
            &claude,
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://RELAY.example:443/anthropic/"}}"#,
        )
        .unwrap();
        std::fs::write(
            &codex,
            r#"
model_provider = "relay"
[model_providers.relay]
base_url = "https://relay.example/v1/"
"#,
        )
        .unwrap();
        let mut sources = ProviderSources::default();
        sources.claude_settings.push(claude.clone());
        sources.codex_config = Some(codex);
        let mut configs = tokencup_quota::providers::ProviderCatalog::new(
            &sources,
            &tokencup_quota::providers::OsKeychain,
            false,
        )
        .list(&Default::default());
        for (app, id, url) in [
            ("claude", "relay-claude", "https://relay.example/anthropic"),
            ("codex", "relay-codex", "https://relay.example/v1"),
        ] {
            configs.push(
                serde_json::from_value(serde_json::json!({
                    "id": id, "name": "Fixture relay", "app": app, "origin": "manual",
                    "baseUrl": url, "quotaSupported": false, "hasKey": false,
                    "quotaEnabled": false, "activeInHarness": false
                }))
                .unwrap(),
            );
        }
        let routes = active_routes(&sources, &configs);
        assert!(routes.contains(&(Harness::Claude, String::from("relay-claude"))));
        assert!(routes.contains(&(Harness::Codex, String::from("relay-codex"))));
        std::fs::write(
            &claude,
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://u:p@relay.example/anthropic"}}"#,
        )
        .unwrap();
        assert!(active_routes(&sources, &configs).contains(&(Harness::Claude, "unknown".into())));
        std::fs::write(claude, "{}").unwrap();
        assert!(active_routes(&sources, &configs).contains(&(Harness::Claude, "official".into())));
    }
}
