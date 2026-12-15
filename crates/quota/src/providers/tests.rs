use std::sync::{Arc, Condvar, Mutex};

use reqwest::header::{HeaderMap, AUTHORIZATION};
use reqwest::Method;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use tokencup_model::{Harness, ProviderInput, QuotaWindowKind};

use super::*;

const SHARED: &str = "synthetic-credential-one";
const OTHER: &str = "synthetic-credential-two";
const KIMI: &str = "https://api.kimi.com/coding/v1";

#[derive(Default)]
pub(super) struct MemorySecrets(Mutex<BTreeMap<String, Secret>>);

impl SecretStore for MemorySecrets {
    fn get(&self, id: &str) -> SecretResult<Option<Secret>> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    fn set(&self, id: &str, key: &str) -> SecretResult<()> {
        self.0
            .lock()
            .unwrap()
            .insert(id.into(), Secret::new(key.into()));
        Ok(())
    }
    fn delete(&self, id: &str) -> SecretResult<()> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}

type Respond = Box<dyn Fn(Method, &str) -> Value + Send + Sync>;

struct StubHttp {
    response: Respond,
    calls: Mutex<usize>,
}

impl StubHttp {
    fn new(response: impl Fn(Method, &str) -> Value + Send + Sync + 'static) -> Self {
        Self {
            response: Box::new(response),
            calls: Mutex::new(0),
        }
    }
    fn count(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

impl QuotaHttp for StubHttp {
    fn request(&self, method: Method, endpoint: &str, headers: HeaderMap) -> Result<Value, String> {
        assert!(headers[AUTHORIZATION].is_sensitive());
        *self.calls.lock().unwrap() += 1;
        Ok((self.response)(method, endpoint))
    }
}

fn fixtures() -> Value {
    serde_json::from_str(include_str!(
        "../../../../fixtures/providers/responses.json"
    ))
    .unwrap()
}

#[test]
fn kimi_default_model_selects_the_direct_api_key_account_before_fetch() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    let config = include_str!("../../../../fixtures/providers/kimi-key-config.toml");
    std::fs::write(&path, config).unwrap();
    let sources = ProviderSources {
        kimi_config: Some(path.clone()),
        ..ProviderSources::default()
    };
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, false);
    let mut data = ProviderData::default();
    let configs = catalog.list(&data);
    let active: Vec<_> = configs
        .iter()
        .filter(|config| config.app == Some(Harness::Kimi) && config.active_in_harness)
        .collect();
    assert_eq!(active.len(), 1);
    let account = account_hash(&["kimi:", SHARED]);
    assert_eq!(active[0].account_key.as_deref(), Some(account.as_str()));

    let http = StubHttp::new(|_, _| fixtures()["kimi"].clone());
    let snapshots = catalog.fetch(&mut data, FetchMode::Sync(None), &http);
    assert_eq!(snapshots.len(), 2);
    assert!(snapshots.iter().any(|s| s.account_key == account));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), config);
    std::fs::write(
        &path,
        config.replace(
            "default_model = \"default.model\"",
            "default_model = \"oauth\"",
        ),
    )
    .unwrap();
    assert!(catalog
        .list(&data)
        .iter()
        .all(|config| !config.active_in_harness));
}

fn provider_data(path: &std::path::Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch("PRAGMA journal_mode=DELETE;
        CREATE TABLE providers (
            id TEXT, app_type TEXT, name TEXT, settings_config TEXT, category TEXT, is_current BOOLEAN,
            meta TEXT DEFAULT '{}', PRIMARY KEY (id, app_type)
        );").unwrap();
    let kimi = "https://api.kimi.com/coding/v1";
    for (id, app, category, active, config) in [
        (
            "one",
            "claude",
            "custom",
            false,
            json!({"env":{"ANTHROPIC_BASE_URL":kimi,"ANTHROPIC_API_KEY":SHARED}}),
        ),
        (
            "two",
            "codex",
            "custom",
            true,
            json!({"auth":{"OPENAI_API_KEY":SHARED},"config":format!(r#"model_provider="active"
[model_providers.inactive]
base_url="https://unknown.invalid"
[model_providers.active]
base_url="{kimi}""#)}),
        ),
        (
            "three",
            "gemini",
            "custom",
            false,
            json!({"env":{"GOOGLE_GEMINI_BASE_URL":kimi,"GEMINI_API_KEY":OTHER}}),
        ),
        ("native", "claude", "official", true, json!({"env":{}})),
        (
            "unsupported",
            "gemini",
            "custom",
            false,
            json!({"env":{"GOOGLE_GEMINI_BASE_URL":"https://unknown.invalid","GEMINI_API_KEY":OTHER}}),
        ),
    ] {
        db.execute("INSERT INTO providers (id, app_type, name, settings_config, category, is_current) VALUES (?1, ?2, ?1, ?3, ?4, ?5)",
            params![id, app, config.to_string(), category, active]).unwrap();
    }
    db.execute("INSERT INTO providers (id, app_type, name, settings_config) VALUES ('broken', 'claude', 'broken', '{')", []).unwrap();
    db
}

#[test]
fn lists_read_only_sqlite_metadata_without_keys_and_deduplicates_at_sync() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("database # fixture.db");
    let writer = provider_data(&path);
    let before = std::fs::read(&path).unwrap();
    let sources = ProviderSources {
        cc_switch_db: Some(path.clone()),
        ..ProviderSources::default()
    };
    let secrets = MemorySecrets::default();
    let mut data = ProviderData::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, true);
    let disabled = ProviderCatalog::new(&sources, &secrets, false);
    assert!(disabled.list(&data).is_empty());
    let list = catalog.list(&data);
    assert_eq!(list.len(), 5);
    for id in ["ccs:claude:one", "ccs:codex:two", "ccs:gemini:three"] {
        let provider = list.iter().find(|provider| provider.id == id).unwrap();
        assert_eq!(provider.kind.as_deref(), Some("kimi"));
        assert!(provider.has_key && provider.quota_supported && !provider.quota_enabled);
        assert!(provider.account_key.is_none());
    }
    let official = list
        .iter()
        .find(|provider| provider.id == "ccs:claude:native")
        .unwrap();
    assert_eq!(official.kind.as_deref(), Some("official_login"));
    assert!(official.quota_supported && !official.has_key);
    let unsupported = list
        .iter()
        .find(|provider| provider.id == "ccs:gemini:unsupported")
        .unwrap();
    assert!(unsupported.has_key && !unsupported.quota_supported);
    let http = StubHttp::new(|_, _| fixtures()["kimi"].clone());
    assert!(catalog.fetch(&mut data, FetchMode::Poll, &http).is_empty());
    let snapshots = catalog.fetch(&mut data, FetchMode::Sync(None), &http);
    assert_eq!(http.count(), 2);
    assert_eq!(snapshots.len(), 2);
    let active = snapshots
        .iter()
        .find(|quota| quota.harness == Harness::Codex)
        .unwrap();
    assert_eq!(active.provider_id.as_deref(), Some("ccs:codex:two"));
    assert_eq!(active.vendor.as_deref(), Some("kimi"));
    assert_eq!(active.account_label.as_deref(), Some("Standard"));
    let list = catalog.list(&data);
    assert_eq!(
        list.iter()
            .find(|provider| provider.id == "ccs:claude:one")
            .unwrap()
            .account_key
            .as_deref(),
        Some(active.account_key.as_str())
    );
    assert_ne!(snapshots[0].account_key, snapshots[1].account_key);
    let serialized = serde_json::to_string(&(list, snapshots, data.states)).unwrap();
    assert!(!serialized.contains(SHARED) && !serialized.contains(OTHER));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(
        writer
            .query_row("SELECT count(*) FROM providers", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        6
    );
}

#[test]
fn missing_database_and_unrecognized_schema_are_empty() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("missing.db");
    let sources = ProviderSources {
        cc_switch_db: Some(path.clone()),
        ..ProviderSources::default()
    };
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, true);
    assert!(catalog.list(&ProviderData::default()).is_empty());
    assert!(!path.exists());
    Connection::open(&path)
        .unwrap()
        .execute("CREATE TABLE providers(id TEXT)", [])
        .unwrap();
    assert!(catalog.list(&ProviderData::default()).is_empty());
}

#[test]
fn cc_switch_discovery_leaves_wal_sidecars_untouched() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fixture.db");
    let writer = provider_data(&path);
    writer.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    writer
        .execute("DELETE FROM providers WHERE id = 'one'", [])
        .unwrap();
    // Make the WAL readable without a second connection setting a new reader mark.
    writer
        .query_row("SELECT count(*) FROM providers", [], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap();
    let before = file_hashes(temp.path());
    let sources = ProviderSources {
        cc_switch_db: Some(path),
        ..ProviderSources::default()
    };
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, true);
    assert_eq!(catalog.list(&ProviderData::default()).len(), 4);
    assert!(file_hashes(temp.path()) == before);
}

#[test]
fn cc_switch_discovery_creates_no_sidecars_and_reads_rows_left_in_the_wal() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fixture.db");
    let writer = provider_data(&path);
    writer.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    drop(writer);
    let sources = ProviderSources {
        cc_switch_db: Some(path.clone()),
        ..ProviderSources::default()
    };
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, true);
    // Checkpointed WAL-mode database, no sidecars.
    let before = file_hashes(temp.path());
    assert_eq!(before.len(), 1);
    assert_eq!(catalog.list(&ProviderData::default()).len(), 5);
    assert!(file_hashes(temp.path()) == before);
    // cc-switch exited without a checkpoint.
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch("PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    writer
        .set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )
        .unwrap();
    writer
        .execute("DELETE FROM providers WHERE id = 'one'", [])
        .unwrap();
    drop(writer);
    let before = file_hashes(temp.path());
    assert_eq!(before.len(), 3);
    assert_eq!(catalog.list(&ProviderData::default()).len(), 4);
    assert!(file_hashes(temp.path()) == before);
}

#[test]
fn manual_credentials_round_trip_and_polling_stops_when_disabled_or_replaced() {
    let sources = ProviderSources::default();
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, true);
    let mut data = ProviderData::default();
    let input = |id, key: Option<&str>| ProviderInput {
        app: None,
        model: None,
        fast_model: None,
        id,
        name: "Manual".into(),
        base_url: KIMI.into(),
        api_key: key.map(str::to_owned),
    };
    let change = catalog.save(&mut data, input(None, Some(SHARED))).unwrap();
    let id = change.id().to_owned();
    change.apply(&secrets).unwrap();
    assert!(id.starts_with("manual:"));
    assert!(catalog.list(&data)[0].has_key);
    for dest in [
        "https://api.deepseek.com/v1",
        "http://api.kimi.com/coding/",
        "https://api.kimi.com:123/coding/",
    ] {
        let mut edited = input(Some(id.clone()), None);
        edited.base_url = dest.into();
        assert!(catalog.save(&mut data, edited).is_err());
        assert_eq!(catalog.list(&data)[0].base_url.as_deref(), Some(KIMI));
    }
    let mut edited = input(Some(id.clone()), None);
    edited.base_url = format!("{KIMI}/v1");
    assert!(catalog.save(&mut data, edited).is_ok());
    catalog
        .save(&mut data, input(Some(id.clone()), None))
        .unwrap()
        .apply(&secrets)
        .unwrap();
    assert!(!serde_json::to_string(&data.manual)
        .unwrap()
        .contains(SHARED));
    let http = StubHttp::new(|_, _| fixtures()["error"].clone());
    assert!(catalog.fetch(&mut data, FetchMode::Poll, &http).is_empty());
    assert!(catalog
        .fetch(&mut data, FetchMode::Sync(Some(&[])), &http)
        .is_empty());
    assert_eq!(http.count(), 0);
    let snapshots = catalog.fetch(
        &mut data,
        FetchMode::Sync(Some(std::slice::from_ref(&id))),
        &http,
    );
    assert_eq!(snapshots.len(), 1);
    let entry = &catalog.list(&data)[0];
    assert!(entry.quota_enabled);
    assert_eq!(entry.last_error, snapshots[0].error);
    assert!(!serde_json::to_string(&snapshots)
        .unwrap()
        .contains("private diagnostic"));
    assert_eq!(catalog.fetch(&mut data, FetchMode::Poll, &http).len(), 1);
    assert_eq!(http.count(), 2);
    catalog.set_quota(&mut data, &id, false).unwrap();
    assert!(catalog.fetch(&mut data, FetchMode::Poll, &http).is_empty());
    catalog.set_quota(&mut data, &id, true).unwrap();
    catalog
        .save(&mut data, input(Some(id.clone()), None))
        .unwrap()
        .apply(&secrets)
        .unwrap();
    assert!(catalog.list(&data)[0].quota_enabled);
    catalog
        .save(&mut data, input(Some(id.clone()), Some(OTHER)))
        .unwrap()
        .apply(&secrets)
        .unwrap();
    assert!(catalog.fetch(&mut data, FetchMode::Poll, &http).is_empty());
    catalog
        .delete(&mut data, id.clone())
        .unwrap()
        .apply(&secrets)
        .unwrap();
    assert!(catalog.list(&data).is_empty());
    assert!(data.states.is_empty() && secrets.get(&id).unwrap().is_none());
}

#[test]
fn claude_settings_and_cc_switch_share_an_account_without_automatic_key_use() {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("fixture.db");
    let _writer = provider_data(&db);
    let settings = temp.path().join("settings.json");
    std::fs::write(
        &settings,
        json!({"env":{"ANTHROPIC_BASE_URL":KIMI,"ANTHROPIC_AUTH_TOKEN":SHARED}}).to_string(),
    )
    .unwrap();
    let sources = ProviderSources {
        cc_switch_db: Some(db),
        claude_settings: vec![settings],
        ..ProviderSources::default()
    };
    let before = file_hashes(temp.path());
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, true);
    let http = StubHttp::new(|_, _| fixtures()["kimi"].clone());
    let mut data = ProviderData::default();
    assert!(catalog.fetch(&mut data, FetchMode::Poll, &http).is_empty());
    let initial = catalog.list(&data);
    assert!(initial.iter().any(|entry| {
        entry.app == Some(Harness::Claude)
            && entry.origin == ProviderOrigin::HarnessConfig
            && entry.active_in_harness
    }));
    assert!(initial
        .iter()
        .filter(|entry| {
            entry.origin == ProviderOrigin::CcSwitch && entry.app == Some(Harness::Claude)
        })
        .all(|entry| !entry.active_in_harness));
    let chosen: Vec<_> = initial
        .into_iter()
        .filter(|p| {
            p.id.starts_with("local:claude:") || p.id == "ccs:claude:one" || p.id == "ccs:codex:two"
        })
        .map(|p| p.id)
        .collect();
    assert_eq!(chosen.len(), 3);
    let snapshots = catalog.fetch(&mut data, FetchMode::Sync(Some(&chosen)), &http);
    assert_eq!(http.count(), 1);
    assert_eq!(snapshots[0].harness, Harness::Claude);
    assert_eq!(snapshots[0].account_key, account_hash(&["kimi:", SHARED]));
    let list = catalog.list(&data);
    assert_eq!(
        list.iter()
            .filter(|entry| {
                chosen.contains(&entry.id)
                    && entry.account_key.as_deref() == Some(snapshots[0].account_key.as_str())
            })
            .count(),
        3
    );
    assert!(file_hashes(temp.path()) == before);
}

#[test]
fn claude_discovery_requires_a_custom_base_and_an_inline_credential() {
    let temp = tempfile::tempdir().unwrap();
    let settings = temp.path().join("settings.json");
    let sources = ProviderSources {
        claude_settings: vec![settings.clone()],
        ..ProviderSources::default()
    };
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, false);
    let data = ProviderData::default();
    for env in [
        json!({"ANTHROPIC_API_KEY": SHARED}),
        json!({"ANTHROPIC_BASE_URL": "https://API.ANTHROPIC.COM:443/v1", "ANTHROPIC_API_KEY": SHARED}),
        json!({"ANTHROPIC_BASE_URL": "https://api.anthropic.com./v1", "ANTHROPIC_API_KEY": SHARED}),
        json!({"ANTHROPIC_BASE_URL": KIMI}),
    ] {
        std::fs::write(&settings, json!({"env": env}).to_string()).unwrap();
        let before = file_hashes(temp.path());
        assert!(catalog.list(&data).is_empty());
        assert!(file_hashes(temp.path()) == before);
    }
    std::fs::write(
        &settings,
        json!({"env": {
            "ANTHROPIC_BASE_URL": KIMI, "ANTHROPIC_API_KEY": OTHER,
            "ANTHROPIC_AUTH_TOKEN": SHARED, "ANTHROPIC_MODEL": SHARED,
        }})
        .to_string(),
    )
    .unwrap();
    let before = file_hashes(temp.path());
    let list = catalog.list(&data);
    assert_eq!(list.len(), 1);
    assert!(list[0].has_key && list[0].active_in_harness);
    assert!(list[0].model.is_none());
    assert!(list[0].account_key.as_deref() == Some(account_hash(&["kimi:", SHARED]).as_str()));
    assert!(file_hashes(temp.path()) == before);
}

#[test]
fn codex_discovery_uses_only_the_selected_provider_and_credentials_in_the_config() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("config.toml");
    let sources = ProviderSources {
        codex_config: Some(path.clone()),
        ..ProviderSources::default()
    };
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, false);
    let mut data = ProviderData {
        auto_domestic: true,
        ..ProviderData::default()
    };
    let http = StubHttp::new(|_, _| fixtures()["kimi"].clone());
    for (inline, env, expected) in [
        ("", SHARED, Some(SHARED)),
        (OTHER, SHARED, Some(OTHER)),
        ("", "", None),
    ] {
        std::fs::write(
            &path,
            format!(
                r#"
model_provider = "selected"
[model_providers.unused]
base_url = "https://unused.example"
experimental_bearer_token = "{SHARED}"
[model_providers.selected]
base_url = "{KIMI}"
env_key = "SYNTHETIC_ENV"
experimental_bearer_token = "{inline}"
[shell_environment_policy.set]
SYNTHETIC_ENV = "{env}"
"#
            ),
        )
        .unwrap();
        let before = file_hashes(temp.path());
        let list = catalog.list(&data);
        assert_eq!(list.len(), 1);
        let entry = &list[0];
        assert_eq!(entry.app, Some(Harness::Codex));
        assert_eq!(entry.origin, ProviderOrigin::HarnessConfig);
        assert!(entry.active_in_harness && !entry.switchable && entry.switch_blocked.is_none());
        assert_eq!(entry.has_key, expected.is_some());
        assert_eq!(entry.quota_supported, expected.is_some());
        assert_eq!(entry.quota_enabled, expected.is_some());
        let hash = expected.map(|value| account_hash(&["kimi:", value]));
        assert!(entry.account_key == hash);
        let quotas = catalog.fetch(&mut data, FetchMode::Refresh, &http);
        assert_eq!(quotas.len(), usize::from(expected.is_some()));
        assert!(quotas.first().map(|quota| quota.account_key.as_str()) == hash.as_deref());
        assert!(file_hashes(temp.path()) == before);
    }
    assert_eq!(http.count(), 2);
}

#[test]
fn cached_discovery_updates_after_a_config_change() {
    let temp = tempfile::tempdir().unwrap();
    let gemini = temp.path().join("gemini-settings.json");
    let codebuddy = temp.path().join("codebuddy-settings.json");
    let qoder = temp.path().join("qoder-settings.json");
    let sources = ProviderSources {
        gemini_settings: Some(gemini.clone()),
        codebuddy_settings: Some(codebuddy.clone()),
        qoder_settings: Some(qoder.clone()),
        ..ProviderSources::default()
    };
    std::fs::write(
        gemini.with_file_name(".env"),
        format!("GOOGLE_GEMINI_BASE_URL={KIMI}\nGEMINI_API_KEY={SHARED}\n"),
    )
    .unwrap();
    std::fs::write(
        codebuddy,
        json!({"env": {
            "CODEBUDDY_BASE_URL": KIMI, "CODEBUDDY_API_KEY": SHARED,
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        &qoder,
        json!({"baseUrl": KIMI, "apiKey": SHARED}).to_string(),
    )
    .unwrap();
    let before = file_hashes(temp.path());
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, false).cached();
    let data = ProviderData::default();
    assert!(sources.refresh_discovery(false));
    let list = catalog.list(&data);
    assert_eq!(list.len(), 3);
    assert!(list
        .iter()
        .all(|entry| entry.active_in_harness && entry.has_key));
    assert!(!sources.refresh_discovery(false));
    assert!(file_hashes(temp.path()) == before);

    std::fs::write(
        gemini,
        json!({"security": {"auth": {"selectedType": "oauth-personal"}}}).to_string(),
    )
    .unwrap();
    std::fs::remove_file(qoder).unwrap();
    assert_eq!(catalog.list(&data).len(), 3);
    assert!(sources.refresh_discovery(false));
    let list = catalog.list(&data);
    assert_eq!(list.len(), 2);
    assert!(list
        .iter()
        .any(|entry| entry.app == Some(Harness::Gemini) && !entry.active_in_harness));
}

fn file_hashes(dir: &std::path::Path) -> BTreeMap<PathBuf, sha2::digest::Output<sha2::Sha256>> {
    use sha2::Digest;

    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = std::fs::read(&path).unwrap();
            (path, sha2::Sha256::digest(bytes))
        })
        .collect()
}

#[test]
#[ignore = "read-only discovery comparison; prints counts and timings only"]
fn local_provider_discovery_counts() {
    let sources = ProviderSources::local();
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, true).cached();
    let data = ProviderData::default();
    let start = std::time::Instant::now();
    sources.refresh_discovery(true);
    println!("discovery us {}", start.elapsed().as_micros());
    let configs = catalog.list(&data);
    for app in Harness::ALL {
        let local = configs
            .iter()
            .filter(|entry| entry.app == Some(app) && entry.origin == ProviderOrigin::HarnessConfig)
            .count();
        let cc_switch = configs
            .iter()
            .filter(|entry| entry.app == Some(app) && entry.origin == ProviderOrigin::CcSwitch)
            .count();
        if local + cc_switch != 0
            || matches!(
                app,
                Harness::Claude
                    | Harness::Codex
                    | Harness::Gemini
                    | Harness::Kimi
                    | Harness::Qoder
                    | Harness::Codebuddy
            )
        {
            println!("counts {} {} {}", app.as_str(), local, cc_switch);
        }
    }
}

#[test]
fn plan_responses_map_to_expected_windows() {
    let body = fixtures();
    for (id, base, used, len, kind) in [
        ("kimi", KIMI, 25.0, 1, QuotaWindowKind::FiveHour),
        (
            "zhipu_cn",
            "https://open.bigmodel.cn/api/paas/v4",
            60.0,
            1,
            QuotaWindowKind::FiveHour,
        ),
        (
            "zhipu_en",
            "https://api.z.ai/api/paas/v4",
            12.0,
            1,
            QuotaWindowKind::Weekly,
        ),
        (
            "minimax_cn",
            "https://api.minimax.cn/anthropic",
            25.0,
            2,
            QuotaWindowKind::FiveHour,
        ),
        (
            "minimax_en",
            "https://api.minimax.io/anthropic",
            1.0,
            1,
            QuotaWindowKind::FiveHour,
        ),
        (
            "mimo_token_plan",
            "https://token-plan-cn.xiaomimimo.com/anthropic",
            75.0,
            1,
            QuotaWindowKind::Other,
        ),
        (
            "opencode_go",
            "https://opencode.ai/inference/go/anthropic",
            45.0,
            3,
            QuotaWindowKind::Other,
        ),
        (
            "ollama_cloud",
            "https://ollama.com/v1",
            40.0,
            1,
            QuotaWindowKind::Monthly,
        ),
        (
            "zenmux",
            "https://zenmux.ai/api/usage",
            25.0,
            2,
            QuotaWindowKind::FiveHour,
        ),
        (
            "volcengine",
            "https://ark.cn-beijing.volces.com/api/coding/v3",
            22.0,
            2,
            QuotaWindowKind::FiveHour,
        ),
    ] {
        let url = clean_url(base).unwrap();
        let plan = Kind::detect(&url).unwrap();
        assert_eq!(plan.id(), id);
        let response = body[id].clone();
        let http = StubHttp::new(move |method, _| {
            assert_eq!(
                method,
                if id == "volcengine" {
                    Method::POST
                } else {
                    Method::GET
                }
            );
            response.clone()
        });
        let key = if id == "volcengine" {
            "synthetic-access:synthetic-secret"
        } else {
            SHARED
        };
        let quota = plan.fetch(&http, &url, key, empty_quota());
        assert!(quota.snapshot.error.is_none(), "{id}");
        assert_eq!(quota.snapshot.windows.len(), len, "{id}");
        assert_eq!(quota.snapshot.windows[0].kind, kind, "{id}");
        assert!(
            (quota.snapshot.windows[0].used_percent - used).abs() < 1e-8,
            "{id}"
        );
        if id == "mimo_token_plan" {
            assert_eq!(
                quota.snapshot.windows[0].resets_at_ms,
                Some(1_893_457_000_000 - 100_000)
            );
        }
    }
    let url = clean_url("https://ollama.com").unwrap();
    let http = StubHttp::new(move |_, _| body["ollama_legacy"].clone());
    let quota = Kind::OllamaCloud.fetch(&http, &url, SHARED, empty_quota());
    assert_eq!(quota.snapshot.windows[0].used_percent, 25.0);
}

fn empty_quota() -> QuotaSnapshot {
    snapshot(Harness::Claude, QuotaSource::Api, None, 0)
}

#[test]
fn balance_responses_keep_usd_units_and_sanitize_errors() {
    for (id, base, amount) in [
        ("deepseek", "https://api.deepseek.com", Some(-2.5)),
        ("stepfun", "https://api.stepfun.com", None),
        ("siliconflow", "https://api.siliconflow.com", Some(10.0)),
        ("siliconflow", "https://api.siliconflow.cn", None),
        ("openrouter", "https://openrouter.ai", Some(-5.0)),
        ("novita", "https://api.novita.ai", Some(12.3)),
        ("mimo", "https://api.xiaomimimo.com", Some(7.5)),
    ] {
        let url = clean_url(base).unwrap();
        let kind = Kind::detect(&url).unwrap();
        assert_eq!(kind.id(), id);
        let http = StubHttp::new(move |_, _| fixtures()[id].clone());
        let quota = kind.fetch(&http, &url, SHARED, empty_quota());
        assert_eq!(quota.snapshot.credits_usd, amount, "{id}");
        assert_eq!(quota.snapshot.error.is_none(), amount.is_some(), "{id}");
        let failure = StubHttp::new(|_, _| fixtures()["error"].clone());
        let quota = kind.fetch(&failure, &url, SHARED, empty_quota());
        assert_eq!(
            quota.snapshot.error.as_deref(),
            Some("Provider returned a balance error"),
            "{id}"
        );
    }
}

#[test]
fn commandcode_and_volcengine_pass_only_their_own_credentials_and_follow_response_shapes() {
    let http = StubHttp::new(|_, endpoint| {
        let url = Url::parse(endpoint).unwrap();
        assert_eq!(url.host_str(), Some("api.commandcode.ai"));
        let body = fixtures();
        match url.path() {
            "/alpha/whoami" => body["commandcode"]["account"].clone(),
            "/alpha/billing/credits" => body["commandcode"]["credits"].clone(),
            "/alpha/billing/subscriptions" => body["commandcode"]["subscription"].clone(),
            "/alpha/usage/summary" => {
                assert_eq!(url.query_pairs().count(), 2);
                body["commandcode"]["summary"].clone()
            }
            _ => Value::Null,
        }
    });
    let quota = Kind::Commandcode.fetch(
        &http,
        &clean_url("https://api.commandcode.ai/provider/v1").unwrap(),
        SHARED,
        empty_quota(),
    );
    assert_eq!(http.count(), 4);
    assert_eq!(quota.snapshot.credits_usd, Some(87.0));
    assert_eq!(quota.snapshot.windows[0].used_percent, 13.0);
    assert_eq!(quota.snapshot.windows[1].used_percent, 20.0);
    let url = clean_url("https://ark.cn-beijing.volces.com/api/plan/v3").unwrap();
    let key = "synthetic-access:synthetic-secret";
    let http = StubHttp::new(|_, endpoint| {
        if endpoint.contains("GetAFPUsage") {
            json!({"Result":{}})
        } else {
            fixtures()["volcengine_coding"].clone()
        }
    });
    let quota = Kind::Volcengine.fetch(&http, &url, key, empty_quota());
    assert_eq!(http.count(), 2);
    assert_eq!(quota.snapshot.windows[0].used_percent, 30.0);
    let http = StubHttp::new(|_, _| fixtures()["volcengine_error"].clone());
    let quota = Kind::Volcengine.fetch(&http, &url, key, empty_quota());
    assert_eq!(http.count(), 1);
    assert_eq!(
        quota.snapshot.error.as_deref(),
        Some("Volcengine rejected the account credentials")
    );
}

#[test]
fn separate_accounts_fetch_concurrently_and_foreign_hosts_cannot_match() {
    for base in [
        "https://api.kimi.com.example.invalid/coding/v1",
        "https://example.invalid/api.kimi.com/coding/v1",
        "https://opencode.ai/inference/goose",
        "http://api.kimi.com/coding/v1",
    ] {
        assert!(Kind::detect(&clean_url(base).unwrap()).is_none());
    }
    assert!(clean_url("https://example.invalid/path?credential=placeholder").is_none());
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("fixture.db");
    let _writer = provider_data(&path);
    let sources = ProviderSources {
        cc_switch_db: Some(path),
        ..ProviderSources::default()
    };
    let secrets = MemorySecrets::default();
    let catalog = ProviderCatalog::new(&sources, &secrets, true);
    let arrived = Arc::new((Mutex::new(0), Condvar::new()));
    let http = StubHttp::new(move |_, _| {
        let (lock, ready) = &*arrived;
        let mut count = lock.lock().unwrap();
        *count += 1;
        ready.notify_all();
        let (_guard, result) = ready
            .wait_timeout_while(count, std::time::Duration::from_secs(2), |count| *count < 2)
            .unwrap();
        assert!(!result.timed_out());
        fixtures()["kimi"].clone()
    });
    let snapshots = catalog.fetch(&mut ProviderData::default(), FetchMode::Sync(None), &http);
    assert_eq!(snapshots.len(), 2);
}
