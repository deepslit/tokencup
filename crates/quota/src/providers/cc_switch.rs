// Portions derived from cc-switch (https://github.com/farion1231/cc-switch),
// Copyright (c) 2025 Jason Young, MIT License. See THIRD_PARTY_NOTICES.md.

use std::path::{Path, PathBuf};

use reqwest::Url;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use tokencup_model::Harness;
use toml::Value;

use super::{clean_url, Entry, Kind, Secret, Source};

pub(super) struct CcSwitch {
    path: PathBuf,
}

impl CcSwitch {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub(super) fn entries(&self) -> Vec<Entry> {
        self.read(read_entries).unwrap_or_default()
    }

    pub(super) fn secret(&self, entry: &Entry, app: &str, id: &str) -> Option<Secret> {
        let paths = super::discovery::cc_switch_paths(&self.path);
        let stamp = || {
            paths
                .each_ref()
                .map(|path| super::discovery::FileStamp::read(path))
        };
        let before = stamp();
        let secret = self.read_secret(entry, app, id)?;
        (stamp() == before).then_some(secret)
    }

    fn read_secret(&self, entry: &Entry, app: &str, id: &str) -> Option<Secret> {
        let (base, key) = expressions();
        let sql = format!("{SELECT} SELECT {base}, {key}, config, plan_url, plan_key, ak, sk, category FROM projected WHERE app_type = ? AND id = ?");
        let raw = self.read(|conn| {
            conn.query_row(&sql, params![app, id], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?.map(Secret::new),
                    row.get::<_, Option<String>>(2)?.map(Secret::new),
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?.map(Secret::new),
                    row.get::<_, Option<String>>(5)?.map(Secret::new),
                    row.get::<_, Option<String>>(6)?.map(Secret::new),
                    row.get::<_, Option<String>>(7)?,
                ))
            })
            .optional()
        })??;
        let (base, key, config, plan_url, plan_key, ak, sk, category) = raw;
        let parsed = config
            .as_ref()
            .and_then(|config| toml::from_str::<Value>(config).ok());
        let base = base
            .as_deref()
            .or_else(|| toml_field(app, parsed.as_ref()?, "base_url"));
        let normal_url = base.and_then(clean_url);
        let override_url = zenmux_url(normal_url.as_ref(), plan_url.as_deref(), plan_key.is_some());
        let fetch_url = override_url.as_ref().or(normal_url.as_ref());
        if entry.endpoint() != fetch_url || category.as_deref() == Some("official") {
            return None;
        }
        match entry.kind() {
            Some(Kind::Volcengine) => {
                Some(Secret::new(format!("{}:{}", ak?.as_str(), sk?.as_str())))
            }
            Some(Kind::Zenmux) if override_url.is_some() => plan_key,
            _ => key
                .and_then(|key| resolve_key(app, key))
                .or_else(|| toml_secret(app, parsed.as_ref()?)),
        }
    }

    fn read<T>(&self, query: impl Fn(&Connection) -> rusqlite::Result<T>) -> Option<T> {
        #[cfg(windows)]
        if let Some(result) = self.read_live_wal(&query) {
            return Some(result);
        }
        // A regular read-only WAL connection can still create or write sidecars.
        // The immutable fallback reads the last checkpoint without opening those files for writes.
        open_read_only(&self.path, "mode=ro&immutable=1")
            .and_then(|conn| query(&conn))
            .ok()
    }

    #[cfg(windows)]
    fn read_live_wal<T>(&self, query: &impl Fn(&Connection) -> rusqlite::Result<T>) -> Option<T> {
        use std::os::windows::fs::OpenOptionsExt;

        use rusqlite::config::DbConfig;

        // Hold existing sidecars open without FILE_SHARE_DELETE. SQLite's WAL
        // layer can open them but cannot create replacements during the read.
        const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;
        let sidecar = |suffix: &str| {
            let mut name = self.path.as_os_str().to_owned();
            name.push(suffix);
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ_WRITE)
                .open(PathBuf::from(name))
        };
        let _wal = sidecar("-wal").ok()?;
        let _shm = sidecar("-shm").ok()?;
        let conn = open_read_only(&self.path, "mode=ro&readonly_shm=1").ok()?;
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .ok()?;
        conn.busy_timeout(std::time::Duration::ZERO).ok()?;
        query(&conn).ok()
    }
}

fn open_read_only(path: &Path, parameters: &str) -> rusqlite::Result<Connection> {
    let uri = std::path::absolute(path)
        .ok()
        .and_then(|absolute| Url::from_file_path(absolute).ok())
        .map(|mut uri| {
            uri.set_query(Some(parameters));
            uri
        })
        .ok_or(rusqlite::Error::InvalidPath(path.to_owned()))?;
    Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
}

// Keep credential projections inside SQLite. Listing sends only presence bits
// across the SQLite interface, apart from the TOML carrier needed for its base URL.
const SELECT: &str = "
WITH projected AS (
    SELECT id, app_type, name, is_current, category, settings_config,
        CASE WHEN app_type IN ('codex', 'grokbuild') THEN json_extract(settings_config, '$.config') END AS config,
        CASE WHEN json_valid(meta) THEN nullif(trim(json_extract(meta, '$.usage_script.baseUrl')), '') END AS plan_url,
        CASE WHEN json_valid(meta) THEN nullif(trim(json_extract(meta, '$.usage_script.apiKey')), '') END AS plan_key,
        CASE WHEN json_valid(meta) THEN nullif(trim(json_extract(meta, '$.usage_script.accessKeyId')), '') END AS ak,
        CASE WHEN json_valid(meta) THEN nullif(trim(json_extract(meta, '$.usage_script.secretAccessKey')), '') END AS sk
    FROM providers WHERE json_valid(settings_config)
)";

fn expressions() -> (String, String) {
    let mut base = String::from("CASE app_type");
    let mut key = String::from("CASE app_type");
    for (apps, urls, keys) in [
        (
            &["claude", "claude-desktop", "claude_desktop"][..],
            &["env.ANTHROPIC_BASE_URL"][..],
            &[
                "env.ANTHROPIC_AUTH_TOKEN",
                "env.ANTHROPIC_API_KEY",
                "env.OPENROUTER_API_KEY",
                "env.GOOGLE_API_KEY",
            ][..],
        ),
        (&["codex"], &[], &["auth.OPENAI_API_KEY"]),
        (
            &["gemini", "agy"],
            &["env.GOOGLE_GEMINI_BASE_URL"],
            &["env.GEMINI_API_KEY", "env.GOOGLE_API_KEY"],
        ),
        (&["qoder", "openclaw"], &["baseUrl"], &["apiKey"]),
        (&["hermes"], &["base_url"], &["api_key"]),
        (
            &["pi", "omp"],
            &["baseUrl", "models[0].baseUrl", "base_url"],
            &["apiKey"],
        ),
        (
            &["copilot"],
            &["provider.baseUrl", "env.COPILOT_PROVIDER_BASE_URL"],
            &[
                "provider.apiKey",
                "provider.bearerToken",
                "env.COPILOT_PROVIDER_API_KEY",
            ],
        ),
        (
            &["dsh", "opencode", "mcode", "zcode"],
            &["options.baseURL"],
            &["options.apiKey"],
        ),
        (&["kimi"], &["provider.base_url"], &["provider.api_key"]),
        (
            &["workbuddy", "codebuddy"],
            &["url", "models[0].url"],
            &["apiKey", "models[0].apiKey"],
        ),
    ] {
        for app in apps {
            base.push_str(&format!(" WHEN '{app}' THEN {}", coalesce(urls)));
            key.push_str(&format!(" WHEN '{app}' THEN {}", coalesce(keys)));
        }
    }
    (base + " END", key + " END")
}

fn coalesce(fields: &[&str]) -> String {
    let terms = fields.iter().map(|field| {
        format!("CASE WHEN json_type(settings_config, '$.{field}') = 'text' THEN nullif(trim(json_extract(settings_config, '$.{field}')), '') END")
    }).collect::<Vec<_>>();
    match terms.len() {
        0 => "NULL".into(),
        1 => terms.join(""),
        _ => format!("coalesce({})", terms.join(",")),
    }
}

fn read_entries(conn: &Connection) -> rusqlite::Result<Vec<Entry>> {
    let (base, key) = expressions();
    let model = "CASE app_type
          WHEN 'claude' THEN trim(json_extract(settings_config, '$.env.ANTHROPIC_MODEL'))
          WHEN 'claude-desktop' THEN trim(json_extract(settings_config, '$.env.ANTHROPIC_MODEL'))
          WHEN 'claude_desktop' THEN trim(json_extract(settings_config, '$.env.ANTHROPIC_MODEL'))
          WHEN 'gemini' THEN trim(json_extract(settings_config, '$.env.GEMINI_MODEL')) END";
    let fast_model = "CASE WHEN app_type IN ('claude', 'claude-desktop', 'claude_desktop')
        THEN trim(json_extract(settings_config, '$.env.ANTHROPIC_DEFAULT_HAIKU_MODEL')) END";
    let redact = |value: &str| {
        format!(
            "CASE WHEN instr({value}, coalesce({key}, char(0))) = 0 THEN nullif({value}, '') END"
        )
    };
    let sql = format!(
        "{SELECT} SELECT id, app_type, name, is_current, category, {base}, ({key}) IS NOT NULL,
        config, plan_url, plan_key IS NOT NULL, ak IS NOT NULL AND sk IS NOT NULL, {}, {}
        FROM projected ORDER BY app_type, id",
        redact(model),
        redact(fast_model)
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| {
        let id = row.get::<_, String>(0)?;
        let app = row.get::<_, String>(1)?;
        let raw_base = row.get::<_, Option<String>>(5)?;
        let raw_toml = row.get::<_, Option<String>>(7)?.map(Secret::new);
        let toml = raw_toml
            .as_ref()
            .and_then(|raw| toml::from_str::<Value>(raw).ok());
        let raw_base = raw_base
            .as_deref()
            .or_else(|| toml_field(&app, toml.as_ref()?, "base_url"));
        let url = raw_base.and_then(clean_url);
        let zenmux_key = row.get::<_, bool>(9)?;
        let override_url = zenmux_url(
            url.as_ref(),
            row.get::<_, Option<String>>(8)?.as_deref(),
            zenmux_key,
        );
        let harness = harness(&app);
        let detected = url.as_ref().and_then(Kind::detect);
        let has_key = match detected {
            Some(Kind::Volcengine) => row.get::<_, bool>(10)? || row.get::<_, bool>(6)?,
            Some(Kind::Zenmux) if override_url.is_some() => zenmux_key,
            _ => {
                row.get::<_, bool>(6)?
                    || toml
                        .as_ref()
                        .is_some_and(|config| toml_has_key(&app, config))
            }
        };
        let official =
            row.get::<_, Option<String>>(4)?.as_deref() == Some("official") || raw_base.is_none();
        let mut entry = Entry::external(
            Source::CcSwitch {
                app: app.clone(),
                id: id.clone(),
            },
            format!("ccs:{app}:{id}"),
            row.get(2)?,
            (harness != Harness::Unknown).then_some(harness),
            url,
            override_url,
            row.get(3)?,
            has_key,
            official,
        );
        entry.model = row.get::<_, Option<String>>(11)?.or_else(|| {
            let doc = toml.as_ref()?;
            let model = toml_field(&app, doc, "model")?;
            (!toml_field(&app, doc, "experimental_bearer_token")
                .is_some_and(|key| model.contains(key)))
            .then(|| model.to_owned())
        });
        entry.fast_model = row.get(12)?;
        Ok(entry)
    })?;
    Ok(rows.filter_map(Result::ok).collect())
}

fn harness(app: &str) -> Harness {
    match app {
        "agy" => Harness::Antigravity,
        "claude-desktop" | "claude_desktop" => Harness::Claude,
        _ => Harness::parse(app),
    }
}

fn zenmux_url(base: Option<&Url>, usage: Option<&str>, has_key: bool) -> Option<Url> {
    if base.and_then(Kind::detect) != Some(Kind::Zenmux) || !has_key {
        return None;
    }
    usage
        .and_then(clean_url)
        .filter(|url| Kind::detect(url) == Some(Kind::Zenmux))
}

fn toml_field<'a>(app: &str, doc: &'a Value, name: &str) -> Option<&'a str> {
    let value = match app {
        "codex" => doc
            .get("model_provider")
            .and_then(|provider| {
                doc.get("model_providers")?
                    .get(provider.as_str()?)?
                    .get(name)
            })
            .or_else(|| doc.get(name)),
        "grokbuild" => doc
            .get("model")?
            .get(doc.get("models")?.get("default")?.as_str()?)?
            .get(name),
        _ => None,
    };
    value?.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn toml_has_key(app: &str, doc: &Value) -> bool {
    match app {
        "codex" => toml_field(app, doc, "experimental_bearer_token").is_some(),
        "grokbuild" => toml_field(app, doc, "api_key")
            .or_else(|| toml_field(app, doc, "env_key"))
            .is_some(),
        _ => false,
    }
}

fn toml_secret(app: &str, doc: &Value) -> Option<Secret> {
    match app {
        "codex" => {
            toml_field(app, doc, "experimental_bearer_token").map(|key| Secret::new(key.into()))
        }
        "grokbuild" => toml_field(app, doc, "api_key")
            .map(|key| Secret::new(key.into()))
            .or_else(|| env_secret(toml_field(app, doc, "env_key")?)),
        _ => None,
    }
}

fn env_secret(name: &str) -> Option<Secret> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return None;
    }
    std::env::var(name)
        .ok()
        .filter(|key| !key.trim().is_empty())
        .map(Secret::new)
}

fn resolve_key(app: &str, key: Secret) -> Option<Secret> {
    match app {
        "qoder" => {
            if let Some(name) = key.strip_prefix("{env:").and_then(|s| s.strip_suffix('}')) {
                return env_secret(name);
            }
        }
        "pi" | "omp" => {
            if let Some(name) = key.strip_prefix('$') {
                return env_secret(name.trim_start_matches('{').trim_end_matches('}'));
            }
        }
        _ => {}
    }
    Some(key)
}
