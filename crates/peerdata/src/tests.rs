use tokencup_model::{
    Harness, QuotaSink, QuotaSnapshot, QuotaSource, TokenCounts, UsageEvent, UsageSink,
};
use tokencup_store::devices::{session_hash, SummaryRow};

use super::*;

fn event(id: &str, now_ms: i64) -> UsageEvent {
    UsageEvent {
        id: id.into(),
        harness: Harness::Codex,
        session_id: id.into(),
        cwd: None,
        project_id: None,
        git_branch: Some("private-fixture-branch".into()),
        model: "fixture-model".into(),
        ts_ms: now_ms - 1_000,
        tokens: TokenCounts {
            input: 42,
            ..TokenCounts::default()
        },
        cost_usd: Some(0.25),
        latency_ms: None,
        ttft_ms: None,
        timing_estimated: false,
        tool_calls: 0,
        tool_names: Vec::new(),
        is_error: false,
        capture: Default::default(),
        is_subagent: false,
    }
}

fn decode(bytes: &[u8]) -> Delta {
    serde_json::from_slice(&zstd::stream::decode_all(bytes).unwrap()).unwrap()
}

fn encode(delta: &Delta) -> Vec<u8> {
    zstd::stream::encode_all(serde_json::to_vec(delta).unwrap().as_slice(), 1).unwrap()
}

#[test]
fn delta_replay_duplicate_and_forget() {
    let mut a = Store::open_in_memory().unwrap();
    let mut b = Store::open_in_memory().unwrap();
    let opts = BuildOptions::default();
    let mut row = event("session-a", opts.now_ms);
    row.cwd = Some("/b37-fixture/known-project".into());
    a.insert_events(vec![row.clone()]).unwrap();
    let source = local_device(&a).unwrap();
    assert_ne!(source.id, local_device(&b).unwrap().id);
    assert_eq!(source.id, local_device(&a).unwrap().id);
    let full = build_delta(&a, 0, opts.clone()).unwrap();
    assert!(decode(&full).full);
    let initial = apply_delta(&mut b, &source.id, &full).unwrap();
    assert_eq!(initial.changed_rows, 4);
    assert_eq!(
        peer_revision(&b, &source.id).unwrap(),
        Some(initial.revision)
    );

    a.insert_events(vec![row.clone()]).unwrap();
    assert_eq!(local_revision(&a).unwrap(), initial.revision);
    let mut changed = row;
    changed.tokens.input += 1;
    a.insert_events(vec![changed]).unwrap();
    let delta = build_delta(&a, initial.revision, opts).unwrap();
    assert!(!decode(&delta).full);
    assert_eq!(decode(&delta).changes.len(), 3);
    assert!(!apply_delta(&mut b, &source.id, &delta).unwrap().duplicate);
    assert!(apply_delta(&mut b, &source.id, &delta).unwrap().duplicate);
    assert!(apply_delta(&mut b, &source.id, &full).unwrap().duplicate);
    let peers = b.peer_summaries().unwrap();
    assert_eq!(peers[&source.id].sessions[0].usage.tokens[0], 43);
    assert_eq!(
        peers[&source.id].sessions[0].hash,
        session_hash(Harness::Codex, "session-a")
    );

    forget_device(&mut b, &source.id).unwrap();
    assert_eq!(peer_revision(&b, &source.id).unwrap(), None);
    assert!(b.peer_summaries().unwrap().is_empty());
    assert!(apply_delta(&mut b, &source.id, &delta).is_err());
}

#[test]
fn project_redaction_and_quota_projection() {
    let mut a = Store::open_in_memory().unwrap();
    let opts = BuildOptions::default();
    let mut event = event("private-fixture-session-id", opts.now_ms);
    event.cwd = Some("G:/b37-project-fixture/private-fixture-project".into());
    a.insert_events(vec![event]).unwrap();
    let quota = QuotaSnapshot {
        harness: Harness::Codex,
        account_key: "0123456789abcdef".into(),
        account_label: Some("private-fixture-email".into()),
        vendor: Some("openai".into()),
        provider_id: Some("private-fixture-provider".into()),
        plan: Some("pro".into()),
        source: QuotaSource::Api,
        fetched_ms: opts.now_ms,
        windows: Vec::new(),
        credits_usd: None,
        error: None,
    };
    a.record_quota(quota.clone()).unwrap();
    let rev = local_revision(&a).unwrap();
    a.record_quota(quota).unwrap();
    assert_eq!(local_revision(&a).unwrap(), rev);
    let full = decode(&build_delta(&a, 0, opts.clone()).unwrap());
    assert!(full
        .changes
        .iter()
        .any(|c| matches!(c.row, Some(SummaryRow::Project { .. }))));
    let private = build_delta(
        &a,
        0,
        BuildOptions {
            share_project_names: false,
            ..opts
        },
    )
    .unwrap();
    let json = zstd::stream::decode_all(private.as_slice()).unwrap();
    let json_text = std::str::from_utf8(&json).unwrap();
    assert!(!json_text.contains("private-fixture"));
    let private: Delta = serde_json::from_slice(&json).unwrap();
    assert!(private.changes.iter().any(|c| matches!(&c.row,
        Some(SummaryRow::Day(row)) if row.project_id.as_ref().is_some_and(|id| id.len() == 64)
    )));
    assert!(!private
        .changes
        .iter()
        .any(|c| matches!(c.row, Some(SummaryRow::Project { .. }))));
}

#[test]
fn rejects_wrong_id_newer_protocol_and_oversize() {
    let a = Store::open_in_memory().unwrap();
    let mut b = Store::open_in_memory().unwrap();
    let bytes = build_delta(&a, 0, BuildOptions::default()).unwrap();
    let mut delta = decode(&bytes);
    assert!(matches!(
        apply_delta(&mut b, "different", &bytes),
        Err(StoreError::DeviceSummary("wrong device ID"))
    ));
    delta.proto += 1;
    assert!(matches!(
        apply_delta(&mut b, &delta.device.id, &encode(&delta)),
        Err(StoreError::DeviceSummary("unsupported protocol version"))
    ));
    let oversized =
        zstd::stream::encode_all(vec![b' '; MAX_DECODED_BYTES + 1].as_slice(), 1).unwrap();
    assert!(matches!(
        apply_delta(&mut b, &delta.device.id, &oversized),
        Err(StoreError::DeviceSummary("decoded payload exceeds 16 MiB"))
    ));
    assert!(b.peer_summaries().unwrap().is_empty());
}

#[test]
fn login_projection_revises_only_affected_usage() {
    let mut a = Store::open_in_memory().unwrap();
    let opts = BuildOptions::default();
    a.insert_events(vec![event("one", opts.now_ms)]).unwrap();
    let rev = local_revision(&a).unwrap();
    a.record_account_login(
        Harness::Codex,
        Some("0123456789abcdef"),
        opts.now_ms - 2_000,
    )
    .unwrap();
    let delta = decode(&build_delta(&a, rev, opts).unwrap());
    assert_eq!(delta.changes.len(), 4);
    assert_eq!(delta.changes.iter().filter(|c| c.row.is_none()).count(), 2);
    assert!(delta
        .changes
        .iter()
        .any(|c| matches!(&c.row, Some(SummaryRow::Day(row))
        if row.account_key.as_deref() == Some("0123456789abcdef"))));
}

#[test]
fn price_section_round_trips_and_is_ignored_by_legacy_peer() {
    #[derive(serde::Deserialize)]
    struct LegacyDelta {
        proto: u32,
        to_rev: u64,
        changes: Vec<tokencup_store::devices::Change>,
    }

    let mut sender = Store::open_in_memory().unwrap();
    let mut receiver = Store::open_in_memory().unwrap();
    let now = 1_800_000_000_000;
    let subject = local_identity(&sender).unwrap();
    let opts = BuildOptions {
        now_ms: now,
        share_project_names: false,
    };
    sender.insert_events(vec![event("baseline", now)]).unwrap();
    let baseline = build_delta(&sender, 0, opts.clone()).unwrap();
    let old_rev = decode(&baseline).to_rev;
    apply_delta(&mut receiver, &subject.id, &baseline).unwrap();
    let snapshot = serde_json::json!({
        "from_peer": false,
        "snapshot": {
            "rows": { "gpt-6.3-astra": { "input": 8, "output": 32 } },
            "fetchedMs": now, "source": "models_dev",
        },
    });
    let catalog: tokencup_store::prices::Catalog = serde_json::from_value(snapshot).unwrap();
    sender
        .install_prices(Some(&catalog), None, catalog.book(&[]), &[])
        .unwrap();
    let bytes = build_delta(&sender, 0, opts.clone()).unwrap();
    let decoded = decode(&bytes);
    let old: LegacyDelta =
        serde_json::from_slice(&zstd::stream::decode_all(bytes.as_slice()).unwrap()).unwrap();
    assert_eq!(
        (old.proto, old.to_rev, old.changes.len()),
        (decoded.proto, decoded.to_rev, decoded.changes.len())
    );
    assert!(decoded.to_rev > old_rev);
    assert_eq!(decoded.price_snapshot.as_ref(), catalog.snapshot.as_ref());
    let incremental = build_delta(&sender, old_rev, opts.clone()).unwrap();
    let applied = apply_delta(&mut receiver, &subject.id, &incremental).unwrap();
    assert!(applied.price_only);
    assert_eq!(applied.changed_rows, 0);
    assert_eq!(receiver.price_peer_inbox().unwrap(), catalog.snapshot);
    assert!(decode(&build_delta(&sender, decoded.to_rev, opts).unwrap())
        .price_snapshot
        .is_none());
}

#[test]
fn peer_usage_defaults_price_parts_when_reading_an_old_summary() {
    let old = serde_json::json!({ "t": [11, 0, 0, 0, 0, 0], "c": 0.0, "r": 1, "m": 1 });
    let totals: tokencup_store::devices::Usage = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(totals.requests, 1);
    assert_eq!(totals.estimated_cost_usd, 0.0);
    assert_eq!(totals.unpriced_requests, 0);
    assert_eq!(serde_json::to_value(totals).unwrap(), old);
}

#[test]
fn chassis_and_battery_tell_laptops_from_desktops() {
    assert_eq!(chassis_kind(10), Some(DeviceKind::Laptop));
    assert_eq!(chassis_kind(31), Some(DeviceKind::Laptop));
    assert_eq!(chassis_kind(3), Some(DeviceKind::Desktop));
    assert_eq!(chassis_kind(35), Some(DeviceKind::Desktop));
    assert_eq!(chassis_kind(23), Some(DeviceKind::Server));
    assert_eq!(chassis_kind(2), None);

    let dir = tempfile::tempdir().unwrap();
    let supply = |name: &str, kind: &str, scope: Option<&str>| {
        let path = dir.path().join(name);
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("type"), format!("{kind}\n")).unwrap();
        if let Some(scope) = scope {
            std::fs::write(path.join("scope"), format!("{scope}\n")).unwrap();
        }
    };
    assert!(!has_system_battery(&dir.path().join("missing")));
    supply("AC", "Mains", None);
    supply("hid-mouse-battery", "Battery", Some("Device"));
    assert!(!has_system_battery(dir.path()));
    supply("BAT0", "Battery", None);
    assert!(has_system_battery(dir.path()));
}
