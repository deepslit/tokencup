use std::path::{Component, Path, PathBuf};

use reqwest::blocking::Client;
use serde_json::Value;
use tokencup_model::Harness;

use super::{client_builder, dotenv, read_jsonc, text};
use crate::harness_home;

use tokencup_net::proxy::proxy_url;
pub(crate) use tokencup_net::proxy::ProxySettings;

pub(crate) trait QuotaProxy {
    fn client(self) -> Option<Client>;
}

impl QuotaProxy for ProxySettings {
    fn client(self) -> Option<Client> {
        self.resolved().build_client(client_builder())
    }
}

fn from_json(env: &Value) -> ProxySettings {
    ProxySettings::from_env(|key| text(&env[key]).map(str::to_owned))
}

pub(crate) fn settings(
    harness: Option<Harness>,
    config_dir: Option<&Path>,
    profile: Option<&str>,
) -> ProxySettings {
    let Some(harness) = harness else {
        return ProxySettings::default();
    };
    if harness == Harness::Omp && config_dir.is_none() {
        return omp_proxy().unwrap_or_default();
    }
    let default_dir;
    let dir = match config_dir {
        Some(dir) => dir,
        None => {
            default_dir = harness_dir(harness);
            let Some(dir) = default_dir.as_deref() else {
                return ProxySettings::default();
            };
            dir
        }
    };
    match harness {
        Harness::Codex | Harness::Grokbuild => shell_policy_proxy(dir),
        Harness::Kimi => kimi_proxy(&read_toml(dir).unwrap_or_default(), profile),
        Harness::Gemini | Harness::Antigravity => google_proxy(dir),
        Harness::Copilot => {
            let config = read_jsonc(&dir.join("settings.json")).unwrap_or_default();
            ProxySettings {
                all: text(&config["proxyUrl"]).and_then(proxy_url),
                ..Default::default()
            }
        }
        Harness::Dsh | Harness::Omp => dotenv_proxy(dir),
        Harness::Opencode => {
            let config = read_jsonc(&dir.join("service.json")).unwrap_or_default();
            from_json(&config["env"])
        }
        Harness::Pi => {
            let config = read_jsonc(&dir.join("settings.json")).unwrap_or_default();
            ProxySettings {
                all: text(&config["httpProxy"]).and_then(proxy_url),
                ..Default::default()
            }
        }
        Harness::Zcode => {
            let config = read_jsonc(&dir.join("v2/setting.json")).unwrap_or_default();
            ProxySettings {
                all: text(&config["httpProxy"]).and_then(proxy_url),
                bypass: text(&config["httpProxyNoProxy"]).map(|value| value.replace("*.", ".")),
                ..Default::default()
            }
        }
        _ => json_proxy(dir),
    }
}

fn harness_dir(harness: Harness) -> Option<PathBuf> {
    let (env, dir) = match harness {
        Harness::Claude => ("CLAUDE_CONFIG_DIR", ".claude"),
        Harness::Codex => ("CODEX_HOME", ".codex"),
        Harness::Kimi => ("KIMI_CODE_HOME", ".kimi-code"),
        Harness::Gemini => {
            return harness_home("GEMINI_CLI_HOME", "").map(|dir| dir.join(".gemini"))
        }
        Harness::Antigravity => ("TOKENCUP_AGY_HOME", ".gemini/antigravity-cli"),
        Harness::Codebuddy => ("CODEBUDDY_CONFIG_DIR", ".codebuddy"),
        Harness::Copilot => ("COPILOT_HOME", ".copilot"),
        Harness::Grokbuild => ("GROK_HOME", ".grok"),
        Harness::Dsh => ("DSH_HOME", ".dsh"),
        Harness::Opencode => {
            return harness_home("XDG_CONFIG_HOME", ".config").map(|dir| dir.join("opencode"))
        }
        Harness::Qoder => ("QODER_CONFIG_DIR", ".qoder"),
        Harness::Workbuddy => ("WORKBUDDY_CONFIG_DIR", ".workbuddy"),
        Harness::Pi => ("PI_CODING_AGENT_DIR", ".pi/agent"),
        Harness::Zcode => ("ZCODE_HOME", ".zcode"),
        _ => return None,
    };
    harness_home(env, dir)
}

fn omp_proxy() -> Option<ProxySettings> {
    let root = dirs::home_dir()?.join(
        std::env::var("PI_CONFIG_DIR")
            .ok()
            .filter(|value| !value.is_empty())
            .as_deref()
            .unwrap_or(".omp"),
    );
    let profile = std::env::var("OMP_PROFILE")
        .or_else(|_| std::env::var("PI_PROFILE"))
        .ok();
    let profile = profile
        .as_deref()
        .map(str::trim)
        .filter(|name| !matches!(*name, "" | "default"));
    let (root, agent) = if let Some(profile) = profile {
        let mut parts = Path::new(profile).components();
        if !matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        ) {
            return None;
        }
        let root = root.join("profiles").join(profile);
        let agent = root.join("agent");
        (root, agent)
    } else {
        let agent = std::env::var_os("PI_CODING_AGENT_DIR")
            .filter(|dir| !dir.is_empty())
            .map_or_else(|| root.join("agent"), PathBuf::from);
        (root, agent)
    };
    let mut settings = dotenv_proxy(&agent);
    settings.fill(dotenv_proxy(&root));
    Some(settings)
}

fn json_proxy(dir: &Path) -> ProxySettings {
    let config = read_jsonc(&dir.join("settings.json")).unwrap_or_default();
    from_json(&config["env"])
}

fn google_proxy(dir: &Path) -> ProxySettings {
    let mut settings = json_proxy(dir);
    settings.fill(dotenv_proxy(dir));
    settings
}

fn dotenv_proxy(dir: &Path) -> ProxySettings {
    let Ok(raw) = std::fs::read_to_string(dir.join(".env")) else {
        return ProxySettings::default();
    };
    let raw = zeroize::Zeroizing::new(raw);
    let lines = dotenv::lines(raw.trim_start_matches('\u{feff}'));
    ProxySettings::from_env(|key| {
        lines
            .iter()
            .rev()
            .filter_map(|line| line.assignment)
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

pub(crate) fn read_toml(dir: &Path) -> Option<Value> {
    let contents = zeroize::Zeroizing::new(std::fs::read_to_string(dir.join("config.toml")).ok()?);
    toml::from_str(&contents).ok()
}

fn shell_policy_proxy(dir: &Path) -> ProxySettings {
    let config = read_toml(dir).unwrap_or_default();
    let mut settings = from_json(&config["shell_environment_policy"]["set"]);
    settings.fill(from_json(&config["shell_environment_policy"]["env"]));
    settings.fill(from_json(&config["env"]));
    settings
}

pub(crate) fn kimi_proxy(config: &Value, profile: Option<&str>) -> ProxySettings {
    let profile = profile.or_else(|| {
        let model = text(&config["default_model"])?;
        text(&config["models"][model]["provider"])
    });
    let mut settings = profile.map_or_else(ProxySettings::default, |profile| {
        from_json(&config["providers"][profile]["env"])
    });
    settings.fill(from_json(&config["env"]));
    settings
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::process::Command;
    use std::time::Duration;

    use super::*;

    #[test]
    fn claude_resolves_config_env_and_ignores_unrelated_or_missing_settings() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        assert!(json_proxy(dir.path()).https.is_none());
        std::fs::write(&settings, r#"{"env":{"UNRELATED":"value"}}"#).unwrap();
        assert!(json_proxy(dir.path()).https.is_none());
        std::fs::write(
            &settings,
            r#"{"env":{"HTTP_PROXY":"http://127.0.0.1:8000","HTTPS_PROXY":" http://127.0.0.1:9000 ","ALL_PROXY":"http://127.0.0.1:7000"}}"#,
        )
        .unwrap();
        assert_eq!(json_proxy(dir.path()).https.unwrap().port(), Some(9000));
        std::fs::write(
            &settings,
            r#"{"env":{"HTTPS_PROXY":" ","ALL_PROXY":"http://127.0.0.1:7000"}}"#,
        )
        .unwrap();
        assert_eq!(
            json_proxy(dir.path()).resolved().https.unwrap().port(),
            Some(7000)
        );
    }

    #[test]
    fn codex_resolves_explicit_shell_policy_assignments() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        std::fs::write(&config, "[shell_environment_policy]\ninherit = 'all'").unwrap();
        assert!(shell_policy_proxy(dir.path()).https.is_none());
        std::fs::write(
            &config,
            "[shell_environment_policy.set]\nHTTPS_PROXY = 'http://127.0.0.1:9000'\nALL_PROXY = 'http://127.0.0.1:8000'",
        )
        .unwrap();
        assert_eq!(
            shell_policy_proxy(dir.path()).https.unwrap().port(),
            Some(9000)
        );
    }

    #[test]
    fn honors_harness_then_process_then_system_proxies() {
        let configured = from_json(&serde_json::json!({
            "http_proxy": "127.0.0.1:8000",
            "NO_PROXY": ".harness.test"
        }));
        let process = || {
            from_json(&serde_json::json!({
                "HTTPS_PROXY": "127.0.0.1:9000",
                "ALL_PROXY": "127.0.0.1:9100",
                "NO_PROXY": ".process.test"
            }))
        };
        let system = || {
            from_json(&serde_json::json!({
                "HTTPS_PROXY": "127.0.0.1:7000",
                "HTTP_PROXY": "127.0.0.1:7100",
            }))
        };
        let harness = configured.resolve_with(process(), || panic!("unexpected OS lookup"));
        assert_eq!(harness.https.unwrap().port(), Some(8000));
        assert_eq!(harness.bypass.as_deref(), Some(".harness.test"));
        let process =
            ProxySettings::default().resolve_with(process(), || panic!("unexpected OS lookup"));
        assert_eq!(process.https.unwrap().port(), Some(9000));
        assert_eq!(process.http.unwrap().port(), Some(9100));
        assert_eq!(process.bypass.as_deref(), Some(".process.test"));
        let system = ProxySettings::default().resolve_with(ProxySettings::default(), system);
        assert_eq!(system.https.unwrap().port(), Some(7000));
        assert_eq!(system.http.unwrap().port(), Some(7100));
    }

    #[test]
    fn reads_google_settings_and_applies_only_proxy_variables_to_the_child() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            r#"{// comment
            "env": {"HTTPS_PROXY": "127.0.0.1:9000", "UNRELATED": "synthetic"}
        }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join(".env"),
            "export http_proxy='127.0.0.1:8000' # comment\nNO_PROXY=.fixture.test",
        )
        .unwrap();
        let mut command = Command::new("agy");
        settings(Some(Harness::Antigravity), Some(dir.path()), None).apply_to(&mut command);
        let get = |key| {
            command
                .get_envs()
                .find(|(name, _)| name.eq_ignore_ascii_case(key))
                .and_then(|(_, value)| value)
                .and_then(std::ffi::OsStr::to_str)
        };
        assert_eq!(get("HTTPS_PROXY"), Some("http://127.0.0.1:9000/"));
        assert_eq!(get("HTTP_PROXY"), Some("http://127.0.0.1:8000/"));
        assert_eq!(get("NO_PROXY"), Some(".fixture.test"));
        assert_eq!(get("UNRELATED"), None);
    }

    #[test]
    fn kimi_uses_the_named_profile_and_resolves_the_default_model_for_api_keys() {
        let config = toml::from_str(
            r#"
            default_model = "native"
            [models.native]
            provider = "first"
            [providers.first.env]
            HTTPS_PROXY = "127.0.0.1:8000"
            [providers.second.env]
            HTTPS_PROXY = "127.0.0.1:9000"
            [env]
            NO_PROXY = ".fixture.test"
        "#,
        )
        .unwrap();
        assert_eq!(kimi_proxy(&config, None).https.unwrap().port(), Some(8000));
        let second = kimi_proxy(&config, Some("second"));
        assert_eq!(second.https.unwrap().port(), Some(9000));
        assert_eq!(second.bypass.as_deref(), Some(".fixture.test"));
    }

    #[test]
    fn configured_clients_route_through_their_local_proxy() {
        for harness in [
            Harness::Claude,
            Harness::Codex,
            Harness::Gemini,
            Harness::Kimi,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = format!("http://{}", proxy.local_addr().unwrap());
            std::fs::write(
                dir.path().join("settings.json"),
                serde_json::to_vec(
                    &serde_json::json!({"env":{"HTTPS_PROXY":address,"NO_PROXY":"unused.test"}}),
                )
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                dir.path().join("config.toml"),
                format!("[shell_environment_policy.set]\nHTTPS_PROXY = '{address}'\nNO_PROXY = 'unused.test'\n[env]\nHTTPS_PROXY = '{address}'\nNO_PROXY = 'unused.test'"),
            )
            .unwrap();
            let request = settings(Some(harness), Some(dir.path()), None)
                .client()
                .unwrap()
                .get("https://127.0.0.1:0/usage")
                .timeout(Duration::from_secs(2));
            let server = std::thread::scope(|scope| {
                let response = scope.spawn(move || request.send());
                proxy.set_nonblocking(true).unwrap();
                let start = std::time::Instant::now();
                let mut stream = loop {
                    match proxy.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(start.elapsed() < Duration::from_secs(2));
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("{error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut lines = BufReader::new(&mut stream).lines();
                assert_eq!(
                    lines.next().unwrap().unwrap(),
                    "CONNECT 127.0.0.1:0 HTTP/1.1"
                );
                assert!(lines.any(|line| line.unwrap().is_empty()));
                stream
                    .write_all(b"HTTP/1.1 403 Forbidden\r\nConnection: close\r\n\r\n")
                    .unwrap();
                response.join().unwrap()
            });
            assert!(server.unwrap_err().is_connect());
        }
    }
}
