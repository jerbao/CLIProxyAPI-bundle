// Operator decision 2026-12-10: gemini/antigravity send no quota header, so they get their own interval and sweep.
use crate::quota::{apply_family, gemini_refresh_seconds, refresh_seconds};
use crate::sweep::{sweep, sweep_family};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::Duration;

fn payload(yaml: &str) -> Vec<u8> {
    json!({"config_yaml": STANDARD.encode(yaml)})
        .to_string()
        .into_bytes()
}

fn gemini(yaml: &str) -> Result<u64, String> {
    gemini_refresh_seconds(&payload(yaml))
}

#[test]
fn gemini_interval_defaults_to_60() {
    assert_eq!(gemini_refresh_seconds(b""), Ok(60));
    assert_eq!(gemini_refresh_seconds(b"{}"), Ok(60));
    assert_eq!(gemini("other: 1\n"), Ok(60));
    assert_eq!(gemini("gemini_quota_refresh_seconds: null\n"), Ok(60));
    assert_eq!(gemini("gemini_quota_refresh_seconds:\n"), Ok(60));
}

#[test]
fn gemini_interval_uses_the_configured_value() {
    assert_eq!(gemini("gemini_quota_refresh_seconds: 120\n"), Ok(120));
    assert_eq!(gemini("gemini_quota_refresh_seconds: 60\n"), Ok(60));
    assert_eq!(gemini("gemini_quota_refresh_seconds: 61\n"), Ok(61));
}

#[test]
fn gemini_interval_below_60_is_raised_to_60() {
    for low in [59, 30, 0] {
        assert_eq!(
            gemini(&format!("gemini_quota_refresh_seconds: {low}\n")),
            Ok(60),
            "{low}"
        );
    }
}

#[test]
fn gemini_interval_rejects_non_integers() {
    for bad in ["fast", "-5", "1.5", "true", "[60]"] {
        assert!(
            gemini(&format!("gemini_quota_refresh_seconds: {bad}\n")).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn gemini_and_claude_codex_intervals_are_independent() {
    let only_main = payload("quota_refresh_seconds: 900\n");
    assert_eq!(refresh_seconds(&only_main), Ok(900));
    assert_eq!(gemini_refresh_seconds(&only_main), Ok(60));
    let only_gemini = payload("gemini_quota_refresh_seconds: 120\n");
    assert_eq!(refresh_seconds(&only_gemini), Ok(300));
    assert_eq!(gemini_refresh_seconds(&only_gemini), Ok(120));
    let both = payload("quota_refresh_seconds: 600\ngemini_quota_refresh_seconds: 90\n");
    assert_eq!(refresh_seconds(&both), Ok(600));
    assert_eq!(gemini_refresh_seconds(&both), Ok(90));
}

fn account(id: &str) -> Value {
    json!({"id": id, "state": "unknown", "windows": []})
}

fn full_snapshot() -> Value {
    json!({"schema": 1, "fetched_at": "2026-12-10T01:00:00+00:00", "providers": {
        "claude": {"accounts": [account("c1")]},
        "codex": {"accounts": [account("x1")]},
        "gemini": {"accounts": [account("g1"), account("g2")]}}})
}

#[test]
fn apply_family_swaps_only_that_family() {
    let mut snap = full_snapshot();
    let before = snap.clone();
    let rows = vec![("gemini".to_owned(), account("g3"))];
    assert!(apply_family(&mut snap, "gemini", rows));
    assert_eq!(
        snap["providers"]["gemini"]["accounts"],
        json!([account("g3")])
    );
    assert_eq!(snap["schema"], before["schema"]);
    assert_eq!(snap["fetched_at"], before["fetched_at"]);
    assert_eq!(snap["providers"]["claude"], before["providers"]["claude"]);
    assert_eq!(snap["providers"]["codex"], before["providers"]["codex"]);
    assert!(snap.get("status").is_none());
}

#[test]
fn apply_family_with_no_rows_empties_the_family() {
    let mut snap = full_snapshot();
    assert!(apply_family(&mut snap, "gemini", vec![]));
    assert_eq!(snap["providers"]["gemini"]["accounts"], json!([]));
    assert_eq!(
        snap["providers"]["claude"]["accounts"],
        json!([account("c1")])
    );
}

#[test]
fn apply_family_refuses_a_failed_full_sweep_snapshot() {
    let mut snap =
        json!({"schema": 1, "fetched_at": "t", "providers": {}, "status": "unavailable"});
    let before = snap.clone();
    let rows = vec![("gemini".to_owned(), account("g3"))];
    assert!(!apply_family(&mut snap, "gemini", rows));
    assert_eq!(snap, before);
}

fn agent() -> ureq::Agent {
    crate::agent(Duration::from_secs(1), false)
}

// Every credential read answers without a project or a token, so no probe reaches the network.
fn inventory() -> Value {
    json!({"files": [
        {"auth_index": "cl", "provider": "claude"},
        {"auth_index": "co", "type": "codex"},
        {"auth_index": "ge", "provider": "gemini"},
        {"auth_index": "gc", "provider": "gemini-cli"},
        {"auth_index": "ag", "provider": "antigravity"},
        {"auth_index": "gd", "provider": "gemini", "disabled": true},
        {"auth_index": "", "provider": "gemini"},
        {"auth_index": "un", "provider": "openai-compatibility"}]})
}

fn run(only: Option<&str>) -> (Vec<String>, Vec<(String, Value)>) {
    let gets = Mutex::new(vec![]);
    let host = |method: &str, request: &Value| match method {
        "host.auth.list" => Ok(inventory()),
        "host.auth.get" => {
            gets.lock()
                .unwrap()
                .push(request["auth_index"].as_str().unwrap().to_owned());
            Ok(json!({"json": {"access_token": "t"}}))
        }
        other => Err(format!("unexpected {other}")),
    };
    let rows = match only {
        Some(family) => sweep_family(&host, &agent(), family),
        None => sweep(&host, &agent()),
    }
    .unwrap();
    let mut gets = gets.into_inner().unwrap();
    gets.sort();
    (gets, rows)
}

#[test]
fn sweep_family_gemini_reads_only_gemini_family_accounts() {
    let (gets, rows) = run(Some("gemini"));
    assert_eq!(gets, ["ag", "gc", "ge"]);
    assert!(rows.iter().all(|(f, _)| f == "gemini"));
    // ge, gc, ag probed; gd disabled; empty index and unknown provider dropped
    assert_eq!(rows.len(), 4);
    let reasons: Vec<_> = rows
        .iter()
        .map(|(_, r)| r["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons
            .iter()
            .filter(|r| **r == "Credential disabled")
            .count(),
        1
    );
    assert_eq!(
        reasons
            .iter()
            .filter(|r| **r == "Gemini project unavailable")
            .count(),
        3
    );
}

#[test]
fn sweep_family_claude_and_codex_never_read_gemini_accounts() {
    let (gets, rows) = run(Some("claude"));
    assert_eq!(gets, ["cl"]);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "claude");
    let (gets, rows) = run(Some("codex"));
    assert_eq!(gets, ["co"]);
    assert_eq!(rows[0].0, "codex");
}

#[test]
fn sweep_family_unknown_family_probes_nothing() {
    let (gets, rows) = run(Some("openai"));
    assert!(gets.is_empty());
    assert!(rows.is_empty());
}

#[test]
fn full_sweep_still_probes_every_family() {
    let (gets, rows) = run(None);
    assert_eq!(gets, ["ag", "cl", "co", "gc", "ge"]);
    let mut families: Vec<_> = rows.iter().map(|(f, _)| f.as_str()).collect();
    families.sort();
    families.dedup();
    assert_eq!(families, ["claude", "codex", "gemini"]);
    assert_eq!(rows.len(), 6);
}
