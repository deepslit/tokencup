use std::path::{Path, PathBuf};

use reqwest::Url;
use serde_json::Value;
use tokencup_model::Harness;

use super::{api_key_account, clean_url, entry_account, Entry, Kind, Secret, Source};
use crate::account_hash;
use crate::net::{dotenv, read_jsonc, text};

#[derive(Clone)]
pub(super) struct ConfigFile {
    pub app: Harness,
    pub path: PathBuf,
    pub primary: bool,
}

struct Configured {
    profile: Option<String>,
    url: Url,
    key: Option<Secret>,
    active: bool,
}

impl ConfigFile {
    pub fn dotenv_path(&self) -> Option<PathBuf> {
        (self.app == Harness::Gemini).then(|| self.path.with_file_name(".env"))
    }

    pub fn entries(&self) -> Vec<Entry> {
        self.read()
            .into_iter()
            .filter_map(|config| {
                let Configured {
                    profile,
                    url,
                    key,
                    active,
                } = config;
                if key
                    .as_ref()
                    .is_some_and(|key| url.as_str().contains(key.trim()))
                {
                    return None;
                }
                let fingerprint = key.as_ref().map(|key| {
                    Kind::detect(&url).map_or_else(
                        || entry_account(url.host_str().unwrap_or_default(), key),
                        |kind| api_key_account(kind, key),
                    )
                });
                let identity = if self.app == Harness::Kimi {
                    account_hash(&[profile.as_deref().unwrap_or_default()])
                } else {
                    account_hash(&[
                        &self.path.to_string_lossy(),
                        profile.as_deref().unwrap_or_default(),
                    ])
                };
                Some(Entry::external(
                    Source::Harness {
                        file: self.clone(),
                        profile,
                        fingerprint,
                    },
                    format!("local:{}:{identity}", self.app.as_str()),
                    format!("{} settings", self.app.display_name()),
                    Some(self.app),
                    Some(url),
                    None,
                    active && self.primary,
                    key.is_some(),
                    false,
                ))
            })
            .collect()
    }

    pub fn secret(&self, profile: Option<&str>, endpoint: Option<&Url>) -> Option<Secret> {
        self.read()
            .into_iter()
            .find(|config| config.profile.as_deref() == profile && Some(&config.url) == endpoint)?
            .key
    }

    fn read(&self) -> Vec<Configured> {
        match self.app {
            Harness::Codex => codex(&self.path).into_iter().collect(),
            Harness::Kimi => kimi(&self.path),
            _ => env_config(self).into_iter().collect(),
        }
    }
}

fn read_toml(path: &Path) -> Option<Value> {
    let raw = Secret::new(std::fs::read_to_string(path).ok()?);
    toml::from_str(raw.trim_start_matches('\u{feff}')).ok()
}

fn codex(path: &Path) -> Option<Configured> {
    let doc = read_toml(path)?;
    let profile = text(&doc["model_provider"])?;
    let provider = &doc["model_providers"][profile];
    let url = text(&provider["base_url"]).and_then(clean_url)?;
    let key = text(&provider["experimental_bearer_token"]).or_else(|| {
        let name = text(&provider["env_key"])?;
        text(&doc["shell_environment_policy"]["set"][name])
    });
    Some(Configured {
        profile: Some(profile.into()),
        url,
        key: key.map(|key| Secret::new(key.into())),
        active: true,
    })
}

fn kimi(path: &Path) -> Vec<Configured> {
    let Some(doc) = read_toml(path) else {
        return Vec::new();
    };
    let active =
        text(&doc["default_model"]).and_then(|model| text(&doc["models"][model]["provider"]));
    doc["providers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, provider)| {
            if provider["oauth"].is_object() {
                return None;
            }
            let url = text(&provider["base_url"]).and_then(clean_url)?;
            let key = text(&provider["api_key"])?;
            Some(Configured {
                profile: Some(name.clone()),
                url,
                key: Some(Secret::new(key.into())),
                active: active == Some(name),
            })
        })
        .collect()
}

fn env_config(file: &ConfigFile) -> Option<Configured> {
    let doc = read_jsonc(&file.path).unwrap_or_default();
    let env = |name: &str| text(&doc["env"][name]);
    let pair = match file.app {
        Harness::Claude => env_pair(
            env,
            "ANTHROPIC_BASE_URL",
            &["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"],
        )
        .filter(|(url, _)| {
            url.host_str().map(|host| host.trim_end_matches('.')) != Some("api.anthropic.com")
        }),
        Harness::Gemini => gemini_pair(file, env),
        Harness::Codebuddy => env_pair(env, "CODEBUDDY_BASE_URL", &["CODEBUDDY_API_KEY"]),
        Harness::Qoder => {
            let url = text(&doc["baseUrl"]).and_then(clean_url)?;
            let key = text(&doc["apiKey"])?;
            // The cc-switch format also allows an environment reference in this field.
            (!key.starts_with("{env:")).then(|| (url, Secret::new(key.into())))
        }
        _ => None,
    }?;
    let active = match file.app {
        Harness::Gemini => matches!(
            text(&doc["security"]["auth"]["selectedType"]),
            None | Some("gemini-api-key")
        ),
        // A configured CodeBuddy platform login or helper takes priority.
        Harness::Codebuddy => {
            env("CODEBUDDY_AUTH_TOKEN").is_none() && text(&doc["apiKeyHelper"]).is_none()
        }
        _ => true,
    };
    Some(Configured {
        profile: None,
        url: pair.0,
        key: Some(pair.1),
        active,
    })
}

fn env_pair<'a>(
    get: impl Fn(&str) -> Option<&'a str>,
    base: &str,
    keys: &[&str],
) -> Option<(Url, Secret)> {
    let url = get(base).and_then(clean_url)?;
    let key = keys
        .iter()
        .filter_map(|name| get(name))
        .map(str::trim)
        .find(|value| !value.is_empty())?;
    Some((url, Secret::new(key.into())))
}

fn gemini_pair<'a>(
    file: &ConfigFile,
    env: impl Fn(&str) -> Option<&'a str>,
) -> Option<(Url, Secret)> {
    const BASE: &str = "GOOGLE_GEMINI_BASE_URL";
    const KEYS: &[&str] = &["GEMINI_API_KEY", "GOOGLE_API_KEY"];
    env_pair(env, BASE, KEYS).or_else(|| {
        let raw = Secret::new(std::fs::read_to_string(file.dotenv_path()?).ok()?);
        let lines = dotenv::lines(raw.trim_start_matches('\u{feff}'));
        env_pair(
            |name| {
                lines.iter().rev().find_map(|line| {
                    let (key, value) = line.assignment?;
                    // Ignore unresolved shell substitutions. Use the parsed line boundary
                    // so a quoted value spanning multiple lines is never treated as an API key.
                    (name == key && line.raw.lines().count() == 1 && !value.starts_with('$'))
                        .then_some(value)
                })
            },
            BASE,
            KEYS,
        )
    })
}
