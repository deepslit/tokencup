use std::process::Command;

use reqwest::blocking::Client;
use reqwest::{NoProxy, Proxy, Url};

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProxySettings {
    pub http: Option<Url>,
    pub https: Option<Url>,
    pub all: Option<Url>,
    pub bypass: Option<String>,
}

impl ProxySettings {
    pub fn from_env(mut get: impl FnMut(&str) -> Option<String>) -> Self {
        let mut entry = |key: &str| get(key).or_else(|| get(&key.to_ascii_lowercase()));
        Self {
            http: entry("HTTP_PROXY").and_then(|value| proxy_url(&value)),
            https: entry("HTTPS_PROXY").and_then(|value| proxy_url(&value)),
            all: entry("ALL_PROXY").and_then(|value| proxy_url(&value)),
            bypass: entry("NO_PROXY"),
        }
    }

    pub fn fill(&mut self, fallback: Self) {
        self.http = self.http.take().or(fallback.http);
        self.https = self.https.take().or(fallback.https);
        self.all = self.all.take().or(fallback.all);
        self.bypass = self.bypass.take().or(fallback.bypass);
    }

    pub fn resolved(self) -> Self {
        let env = if std::env::var_os("REQUEST_METHOD").is_some() {
            Self::default() // Preserve reqwest's CGI safeguard for process proxies.
        } else {
            Self::from_env(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
        };
        self.resolve_with(env, system::settings)
    }

    pub fn resolve_with(mut self, env: Self, system: impl FnOnce() -> Self) -> Self {
        // Keep the harness's HTTP-only configuration useful for HTTPS quotas and vice versa.
        self.http = self
            .http
            .or_else(|| self.all.clone().or_else(|| self.https.clone()));
        self.https = self.https.or(self.all).or_else(|| self.http.clone());
        if self.bypass.is_none() {
            self.bypass = env.bypass;
        }
        self.http = self.http.or(env.http).or_else(|| env.all.clone());
        self.https = self.https.or(env.https).or(env.all);
        self.all = None;
        if self.http.is_none() || self.https.is_none() {
            self.fill(system());
        }
        self
    }

    pub fn build_client(self, builder: reqwest::blocking::ClientBuilder) -> Option<Client> {
        let mut builder = builder.no_proxy();
        let bypass = NoProxy::from_string(self.bypass.as_deref().unwrap_or_default());
        for proxy in [self.http.map(Proxy::http), self.https.map(Proxy::https)]
            .into_iter()
            .flatten()
        {
            builder = builder.proxy(proxy.ok()?.no_proxy(bypass.clone()));
        }
        builder.build().ok()
    }

    pub fn apply_to(self, command: &mut Command) {
        self.resolved().apply_resolved_to(command);
    }

    pub fn apply_resolved_to(&self, command: &mut Command) {
        for (key, value) in [
            ("HTTP_PROXY", self.http.as_ref().map(Url::as_str)),
            ("HTTPS_PROXY", self.https.as_ref().map(Url::as_str)),
            ("ALL_PROXY", None),
            ("NO_PROXY", self.bypass.as_deref()),
        ] {
            // Set both spellings for runtimes that prioritize lowercase on Unix.
            for name in [key.to_owned(), key.to_ascii_lowercase()] {
                match value {
                    Some(value) => {
                        command.env(name, value);
                    }
                    None => {
                        command.env_remove(name);
                    }
                }
            }
        }
    }
}

pub fn proxy_url(value: &str) -> Option<Url> {
    let value = value.trim();
    let url = if value.contains("://") {
        Url::parse(value)
    } else {
        Url::parse(&format!("http://{value}"))
    }
    .ok()?;
    (url.host().is_some()
        && matches!(
            url.scheme(),
            "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
        )
        && matches!(url.path(), "" | "/")
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

#[cfg(not(any(windows, target_os = "macos")))]
mod system {
    pub(super) fn settings() -> super::ProxySettings {
        super::ProxySettings::default()
    }
}

#[cfg(any(windows, target_os = "macos"))]
mod system {
    use std::{process::Command, time::Duration};

    use super::{proxy_url, ProxySettings};

    // Read static system proxies after process environment resolution. Reqwest's
    // native system-proxy matcher fills missing schemes before applying ALL_PROXY.
    pub(super) fn settings() -> ProxySettings {
        read_settings().unwrap_or_default()
    }

    fn read_output(command: Command) -> Option<String> {
        let output = crate::run_command(command, Duration::from_secs(2)).ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8(output.stdout).ok()
    }

    #[cfg(windows)]
    fn read_settings() -> Option<ProxySettings> {
        let root = std::env::var_os("SystemRoot")?;
        let mut command = Command::new(std::path::PathBuf::from(root).join("System32/reg.exe"));
        command.args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings",
        ]);
        windows_settings(&read_output(command)?)
    }

    #[cfg(windows)]
    fn windows_settings(output: &str) -> Option<ProxySettings> {
        let setting = |name| {
            output.lines().find_map(|line| {
                let (key, value) = line.trim().split_once(char::is_whitespace)?;
                let (_, value) = value.trim_start().split_once(char::is_whitespace)?;
                (key == name).then(|| value.trim())
            })
        };
        if setting("ProxyEnable")? != "0x1" {
            return None;
        }
        let server = setting("ProxyServer")?;
        let address = |scheme: &str| {
            if !server.contains('=') {
                return proxy_url(server);
            }
            server.split(';').find_map(|entry| {
                let (name, address) = entry.trim().split_once('=')?;
                name.eq_ignore_ascii_case(scheme)
                    .then(|| proxy_url(address))
                    .flatten()
            })
        };
        Some(ProxySettings {
            http: address("http"),
            https: address("https"),
            bypass: setting("ProxyOverride")
                .map(|value| value.replace(';', ",").replace("*.", ".")),
            ..ProxySettings::default()
        })
    }

    #[cfg(target_os = "macos")]
    fn read_settings() -> Option<ProxySettings> {
        let mut command = Command::new("/usr/sbin/scutil");
        command.arg("--proxy");
        Some(mac_settings(&read_output(command)?))
    }

    #[cfg(any(target_os = "macos", test))]
    fn mac_settings(output: &str) -> ProxySettings {
        let setting = |name: &str| {
            output.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                (key.trim() == name).then(|| value.trim())
            })
        };
        let proxy = |scheme: &str| {
            if setting(&format!("{scheme}Enable"))? != "1" {
                return None;
            }
            let mut address = proxy_url("localhost")?;
            address
                .set_host(Some(setting(&format!("{scheme}Proxy"))?))
                .ok()?;
            let port = setting(&format!("{scheme}Port"))?.parse().ok()?;
            address.set_port(Some(port)).ok()?;
            Some(address)
        };
        let exceptions = output
            .split_once("ExceptionsList")
            .and_then(|(_, array)| array.split_once('{')?.1.split_once('}'))
            .map(|(items, _)| {
                items
                    .lines()
                    .filter_map(|line| line.split_once(':').map(|(_, value)| value.trim()))
                    .collect::<Vec<_>>()
                    .join(",")
                    .replace("*.", ".")
            });
        ProxySettings {
            http: proxy("HTTP"),
            https: proxy("HTTPS"),
            bypass: exceptions,
            ..ProxySettings::default()
        }
    }

    #[cfg(all(test, windows))]
    #[test]
    fn reads_enabled_windows_https_proxy_and_exceptions() {
        let settings = "    ProxyEnable    REG_DWORD    0x1\n    ProxyServer    REG_SZ    http=127.0.0.1:8000;https=127.0.0.1:9000\n    ProxyOverride    REG_SZ    *.example.test;<local>";
        let parsed = windows_settings(settings).unwrap();
        assert_eq!(parsed.http.unwrap().port(), Some(8000));
        assert_eq!(parsed.https.unwrap().port(), Some(9000));
        assert_eq!(parsed.bypass.as_deref(), Some(".example.test,<local>"));
        assert!(windows_settings(&settings.replace("0x1", "0x0")).is_none());
    }

    #[cfg(test)]
    #[test]
    fn reads_enabled_macos_https_proxy_and_exceptions() {
        let settings = "<dictionary> {\n  ExceptionsList : <array> {\n    0 : *.example.test\n  }\n  HTTPSEnable : 1\n  HTTPSPort : 9000\n  HTTPSProxy : 127.0.0.1\n}";
        let parsed = mac_settings(settings);
        assert_eq!(parsed.https.unwrap().port(), Some(9000));
        assert_eq!(parsed.bypass.as_deref(), Some(".example.test"));
        assert!(mac_settings(&settings.replace("Enable : 1", "Enable : 0"))
            .https
            .is_none());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_public_client_uses_process_proxy_then_static_system_proxy() {
        let env = ProxySettings::from_env(|name| match name {
            "HTTPS_PROXY" => Some("localhost:8080".into()),
            "NO_PROXY" => Some(".direct.test".into()),
            _ => None,
        });
        let resolved = ProxySettings::default().resolve_with(env, || ProxySettings {
            http: proxy_url("localhost:7000"),
            https: proxy_url("localhost:7443"),
            bypass: Some(".system.test".into()),
            ..ProxySettings::default()
        });
        assert_eq!(resolved.https.as_ref().and_then(Url::port), Some(8080));
        assert_eq!(resolved.http.as_ref().and_then(Url::port), Some(7000));
        assert_eq!(resolved.bypass.as_deref(), Some(".direct.test"));
        assert!(resolved.build_client(Client::builder()).is_some());
    }
}
