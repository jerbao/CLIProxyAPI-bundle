// Contract tests for the usage bridge (docs/superpowers/specs/2026-12-10-usage-bridge-design.md).
// Quota vectors were measured by running hermes_kubernetes.quota.{proxy,normalization} (hermes-kubernetes c821393).
use crate::quota::{
    Window, account_id, account_row, family_of, normalize, refresh_seconds, sweep_snapshot,
};
use crate::usage_key::{authorize, ct_eq, parse_keys, register_resources};
use crate::usage_store::{MAX_REQUEST_IDS, Store};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

// ---- store ----

fn record(id: &str, index: Option<&str>, auth_id: Option<&str>) -> Value {
    let mut r = json!({
        "RequestID": id,
        "Provider": "codex",
        "Failed": false,
        "RequestedAt": "2026-12-10T01:00:00Z",
        "Detail": {"InputTokens": 10, "OutputTokens": 5, "ReasoningTokens": 2,
                   "CachedTokens": 3, "TotalTokens": 15},
    });
    if let Some(i) = index {
        r["AuthIndex"] = json!(i);
    }
    if let Some(i) = auth_id {
        r["AuthID"] = json!(i);
    }
    r
}

fn put(store: &mut Store, r: &Value) -> Result<bool, String> {
    store.record(r.to_string().as_bytes())
}

#[test]
fn store_counts_per_auth_index() {
    let mut s = Store::new();
    assert_eq!(
        put(&mut s, &record("r1", Some("idx1"), Some("file1.json"))),
        Ok(true)
    );
    assert_eq!(
        put(&mut s, &record("r2", Some("idx1"), Some("file1.json"))),
        Ok(true)
    );
    assert_eq!(put(&mut s, &record("r3", Some("idx2"), None)), Ok(true));
    let c = s.get("idx1").unwrap();
    assert_eq!(
        (
            c.requests,
            c.failed,
            c.input_tokens,
            c.output_tokens,
            c.reasoning_tokens,
            c.cached_tokens
        ),
        (2, 0, 20, 10, 4, 6)
    );
    assert_eq!(s.get("idx2").unwrap().requests, 1);
    assert!(
        s.get("file1.json").is_none(),
        "AuthID must not be a second key when AuthIndex exists"
    );
}

#[test]
fn store_falls_back_to_auth_id_without_auth_index() {
    let mut s = Store::new();
    put(&mut s, &record("r1", None, Some("file1.json"))).unwrap();
    let mut empty_index = record("r2", Some(""), Some("file1.json"));
    empty_index["AuthIndex"] = json!("");
    put(&mut s, &empty_index).unwrap();
    assert_eq!(s.get("file1.json").unwrap().requests, 2);
}

#[test]
fn store_counts_failed_and_keeps_latest_request_time() {
    let mut s = Store::new();
    let mut a = record("r1", Some("idx1"), None);
    a["RequestedAt"] = json!("2026-12-10T01:00:00Z");
    let mut b = record("r2", Some("idx1"), None);
    b["Failed"] = json!(true);
    b["Failure"] = json!({"StatusCode": 429, "Body": "x"});
    b["RequestedAt"] = json!("2026-12-10T02:00:00Z");
    put(&mut s, &a).unwrap();
    put(&mut s, &b).unwrap();
    let c = s.get("idx1").unwrap();
    assert_eq!((c.requests, c.failed), (2, 1));
    assert_eq!(c.last_request_at.as_deref(), Some("2026-12-10T02:00:00Z"));
}

#[test]
fn store_repeated_request_id_is_acknowledged_not_counted_twice() {
    let mut s = Store::new();
    let r = record("same", Some("idx1"), None);
    assert_eq!(put(&mut s, &r), Ok(true));
    assert_eq!(put(&mut s, &r), Ok(false));
    assert_eq!(put(&mut s, &r), Ok(false));
    let c = s.get("idx1").unwrap();
    assert_eq!((c.requests, c.input_tokens), (1, 10));
}

#[test]
fn store_request_id_set_is_bounded_at_4096_and_evicts_oldest() {
    assert_eq!(MAX_REQUEST_IDS, 4096);
    let mut s = Store::new();
    for n in 0..MAX_REQUEST_IDS + 1 {
        put(&mut s, &record(&format!("r{n}"), Some("idx1"), None)).unwrap();
    }
    assert_eq!(s.seen_len(), MAX_REQUEST_IDS);
    // newest id is still remembered, the oldest one was evicted
    assert_eq!(
        put(
            &mut s,
            &record(&format!("r{MAX_REQUEST_IDS}"), Some("idx1"), None)
        ),
        Ok(false)
    );
    assert_eq!(put(&mut s, &record("r0", Some("idx1"), None)), Ok(true));
    assert_eq!(s.seen_len(), MAX_REQUEST_IDS);
}

#[test]
fn store_rejects_invalid_json_so_the_host_retries() {
    let mut s = Store::new();
    assert!(s.record(b"not json").is_err());
    assert!(s.record(b"").is_err());
}

#[test]
fn store_never_keeps_api_key_response_headers_or_failure_body() {
    let mut s = Store::new();
    let mut r = record("r1", Some("idx1"), Some("file1.json"));
    r["APIKey"] = json!("sk-SECRET-API-KEY");
    r["Failed"] = json!(true);
    r["Failure"] = json!({"StatusCode": 500, "Body": "SECRET-PROMPT-BODY"});
    r["ResponseHeaders"] = json!({"Set-Cookie": ["SECRET-COOKIE"], "X-Request-Id": ["SECRET-HDR"]});
    put(&mut s, &r).unwrap();
    let dump = format!("{s:?} {:?}", s.get("idx1"));
    for secret in [
        "SECRET-API-KEY",
        "SECRET-PROMPT-BODY",
        "SECRET-COOKIE",
        "SECRET-HDR",
    ] {
        assert!(!dump.contains(secret), "store holds {secret}");
    }
}

// ---- usage key ----

#[test]
fn keys_parse_comma_separated_and_ignore_empty_entries() {
    assert_eq!(parse_keys(Some("k1,k2")), ["k1", "k2"]);
    assert_eq!(parse_keys(Some(" k1 ,, ,k2,")), ["k1", "k2"]);
    assert_eq!(parse_keys(Some("only")), ["only"]);
}

#[test]
fn keys_missing_or_empty_env_yields_no_keys() {
    assert!(parse_keys(None).is_empty());
    assert!(parse_keys(Some("")).is_empty());
    assert!(parse_keys(Some(" , ,")).is_empty());
}

#[test]
fn constant_time_compare_semantics() {
    assert!(ct_eq(b"secret", b"secret"));
    assert!(!ct_eq(b"secret", b"secreT"));
    assert!(!ct_eq(b"secret", b"secre"));
    assert!(!ct_eq(b"secret", b"secrets"));
    assert!(!ct_eq(b"", b"x"));
    assert!(ct_eq(b"", b""));
}

fn bearer(token: &str) -> Value {
    json!({"Authorization": [format!("Bearer {token}")]})
}

#[test]
fn authorize_accepts_any_listed_key_for_rotation() {
    let keys = parse_keys(Some("old,new"));
    assert!(authorize(&bearer("old"), &keys));
    assert!(authorize(&bearer("new"), &keys));
    assert!(!authorize(&bearer("older"), &keys));
    assert!(!authorize(&bearer("ol"), &keys));
}

#[test]
fn authorize_rejects_missing_header_other_schemes_and_empty_token() {
    let keys = parse_keys(Some("k1"));
    assert!(!authorize(&json!({}), &keys));
    assert!(!authorize(&json!({"Authorization": []}), &keys));
    assert!(!authorize(&json!({"Authorization": ["Basic k1"]}), &keys));
    assert!(!authorize(&json!({"Authorization": ["k1"]}), &keys));
    assert!(!authorize(&bearer(""), &keys));
}

#[test]
fn authorize_fails_closed_with_no_keys_even_for_empty_token() {
    assert!(!authorize(&bearer(""), &[]));
    assert!(!authorize(&bearer("anything"), &[]));
}

#[test]
fn route_is_not_registered_without_keys() {
    let reg = register_resources(&parse_keys(None));
    assert_eq!(reg["resources"], json!([]));
    assert_eq!(reg["routes"], json!([]));
    assert_eq!(register_resources(&parse_keys(Some(""))), reg);
}

#[test]
fn route_is_registered_with_keys_and_the_host_fills_the_handler() {
    let reg = register_resources(&parse_keys(Some("k1")));
    assert_eq!(reg["routes"], json!([]));
    let resources = reg["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0]["Path"], "/usage");
    assert!(resources[0].get("Handler").is_none());
}

// ---- account id ----

#[test]
fn account_id_matches_proxy_py_vectors() {
    // sha256(family + ":" + auth_index).hexdigest()[:20]
    assert_eq!(account_id("codex", "a"), "de8a458cb1127d0d35eb");
    assert_eq!(account_id("claude", "b"), "323ec665f1c4c0879e87");
    assert_eq!(account_id("gemini", "c"), "d17fb95841e0940ac45e");
    assert_eq!(account_id("gemini", "google"), "25f7fc9fa66c9a039beb");
    assert_eq!(account_id("claude", "d11c2030"), "d0c1010445aa5e662951");
}

#[test]
fn families_fold_gemini_cli_and_antigravity_into_gemini() {
    assert_eq!(family_of("codex"), Some("codex"));
    assert_eq!(family_of("claude"), Some("claude"));
    assert_eq!(family_of("gemini"), Some("gemini"));
    assert_eq!(family_of("gemini-cli"), Some("gemini"));
    assert_eq!(family_of("antigravity"), Some("gemini"));
    assert_eq!(family_of("openai-compatibility"), None);
    assert_eq!(family_of(""), None);
}

// ---- normalization ----

fn w(label: &str, used: f64, reset: Option<&str>, scope: &str) -> Window {
    Window {
        label: label.to_owned(),
        used_percent: used,
        resets_at: reset.map(str::to_owned),
        scope: scope.to_owned(),
    }
}

#[test]
fn codex_windows_labels_scopes_and_extra_limits() {
    let payload = json!({
        "rate_limit": {
            "primary_window": {"limit_window_seconds": 18000, "used_percent": 23.5, "reset_at": 1800000000},
            "secondary_window": {"limit_window_seconds": 604800, "used_percent": 4,
                                 "reset_at": "2027-01-15T08:00:00Z"}},
        "additional_rate_limits": [
            {"limit_name": "Spark", "rate_limit": {"primary_window":
                {"limit_window_seconds": 10800, "used_percent": 50}}},
            "not an object"]
    });
    assert_eq!(
        normalize("codex", &payload),
        vec![
            w(
                "5 hours",
                23.5,
                Some("2027-01-15T08:00:00+00:00"),
                "account"
            ),
            w("7 days", 4.0, Some("2027-01-15T08:00:00+00:00"), "account"),
            w("Spark · 3 hours", 50.0, None, "model"),
        ]
    );
}

#[test]
fn codex_unknown_duration_is_a_generic_window() {
    let payload = json!({"rate_limit": {"primary_window": {"used_percent": 7}}});
    assert_eq!(
        normalize("codex", &payload),
        vec![w("Usage window", 7.0, None, "account")]
    );
}

#[test]
fn codex_zero_percent_is_kept_when_reported() {
    let payload = json!({"rate_limit": {"primary_window":
        {"limit_window_seconds": 604800, "used_percent": 0, "reset_at": 1800000000}}});
    let got = normalize("codex", &payload);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].label.as_str(), got[0].used_percent),
        ("7 days", 0.0)
    );
}

#[test]
fn claude_windows_include_optional_model_windows_only_when_reported() {
    let payload = json!({
        "five_hour": {"utilization": 100, "resets_at": "2026-12-10T05:00:00Z"},
        "seven_day": {"utilization": 40.5, "resets_at": null},
        "seven_day_opus": {"utilization": 10},
        "seven_day_fable": {"utilization": 15},
        "seven_day_other": null
    });
    assert_eq!(
        normalize("claude", &payload),
        vec![
            w(
                "5 hours",
                100.0,
                Some("2026-12-10T05:00:00+00:00"),
                "account"
            ),
            w("7 days", 40.5, None, "account"),
            w("Opus · 7 days", 10.0, None, "model"),
            w("Fable · 7 days", 15.0, None, "model"),
        ]
    );
    let base = json!({"five_hour": {"utilization": 20}, "seven_day": {"utilization": 40}});
    let labels: Vec<_> = normalize("claude", &base)
        .into_iter()
        .map(|x| x.label)
        .collect();
    assert_eq!(labels, ["5 hours", "7 days"]);
}

#[test]
fn claude_fractional_percentage_is_not_scaled() {
    let got = normalize("claude", &json!({"five_hour": {"utilization": 0.5}}));
    assert_eq!(got[0].used_percent, 0.5);
}

#[test]
fn gemini_buckets_become_used_percent_from_remaining_fraction() {
    let payload = json!({"buckets": [
        {"modelId": "flash", "tokenType": "REQUESTS", "remainingFraction": 0.3,
         "resetTime": "2026-12-11T00:00:00Z"},
        {"remainingFraction": 0.5},
        {"modelId": "a", "remainingFraction": 1},
        {"modelId": "b", "remainingFraction": 0}]});
    assert_eq!(
        normalize("gemini", &payload),
        vec![
            w(
                "flash · REQUESTS",
                70.0,
                Some("2026-12-11T00:00:00+00:00"),
                "model"
            ),
            w("Gemini · Quota", 50.0, None, "model"),
            w("a · Quota", 0.0, None, "model"),
            w("b · Quota", 100.0, None, "model"),
        ]
    );
}

#[test]
fn antigravity_summary_uses_weekly_and_five_hour_buckets() {
    let payload = json!({"groups": [{"displayName": "Gemini Models", "buckets": [
        {"window": "weekly", "remainingFraction": 0.8, "resetTime": "2026-10-18T12:00:00Z"},
        {"window": "5h", "remainingFraction": 0.9},
        {"window": "5h", "remainingFraction": null}]}]});
    assert_eq!(
        normalize("antigravity", &payload),
        vec![
            w(
                "Gemini Models · 7 days",
                20.0,
                Some("2026-10-18T12:00:00+00:00"),
                "model"
            ),
            w("Gemini Models · 5 hours", 10.0, None, "model"),
        ]
    );
}

#[test]
fn antigravity_accepts_snake_case_keys_and_defaults_labels() {
    let payload = json!({"groups": [{"display_name": "G", "buckets": [
        {"display_name": "Daily", "remaining_fraction": 0.25, "reset_time": "2026-10-18T12:00:00Z"},
        {"remaining_fraction": 1}]}]});
    assert_eq!(
        normalize("antigravity", &payload),
        vec![
            w(
                "G · Daily",
                75.0,
                Some("2026-10-18T12:00:00+00:00"),
                "model"
            ),
            w("G · Quota", 0.0, None, "model"),
        ]
    );
    let bare = json!({"groups": [{"buckets": [{"window": "5h", "remainingFraction": 0.5}]}]});
    assert_eq!(normalize("antigravity", &bare)[0].label, "Google · 5 hours");
}

#[test]
fn no_fabricated_zero_for_missing_malformed_or_out_of_range_values() {
    assert!(normalize("codex", &json!({"rate_limit": {"primary_window": {}}})).is_empty());
    assert!(
        normalize(
            "codex",
            &json!({"rate_limit": {"primary_window": {"used_percent": "5"}}})
        )
        .is_empty()
    );
    assert!(
        normalize(
            "codex",
            &json!({"rate_limit": {"primary_window": {"used_percent": 101}}})
        )
        .is_empty()
    );
    assert!(
        normalize(
            "codex",
            &json!({"rate_limit": {"primary_window": {"used_percent": -1}}})
        )
        .is_empty()
    );
    assert!(normalize("codex", &json!({"rate_limit": null})).is_empty());
    assert!(normalize("claude", &json!({"five_hour": {"utilization": true}})).is_empty());
    assert!(normalize("claude", &json!({"five_hour": {}})).is_empty());
    assert!(normalize("claude", &json!({"five_hour": {"utilization": 100.5}})).is_empty());
    let buckets = json!({"buckets": [{"remainingFraction": 1.2}, {"remainingFraction": -0.1},
                                     {"remainingFraction": "0.5"}, {"remainingFraction": null}, {}]});
    assert!(normalize("gemini", &buckets).is_empty());
    assert!(
        normalize(
            "antigravity",
            &json!({"groups": [{"buckets": [{"window": "5h"}]}]})
        )
        .is_empty()
    );
}

#[test]
fn non_object_payload_and_unsupported_provider_give_no_windows() {
    for p in ["codex", "claude", "gemini", "antigravity"] {
        assert!(normalize(p, &json!([])).is_empty(), "{p}");
        assert!(normalize(p, &json!("x")).is_empty(), "{p}");
        assert!(normalize(p, &Value::Null).is_empty(), "{p}");
    }
    assert!(normalize("unknown", &json!({"five_hour": {"utilization": 1}})).is_empty());
}

#[test]
fn unparseable_reset_time_becomes_null_not_an_error() {
    let payload = json!({"five_hour": {"utilization": 1, "resets_at": "tomorrow"}});
    assert_eq!(
        normalize("claude", &payload),
        vec![w("5 hours", 1.0, None, "account")]
    );
}

// ---- account row ----

#[test]
fn account_row_shape_and_ready_state() {
    let id = account_id("claude", "idx-secret-xyz");
    let row = account_row(
        "claude",
        "idx-secret-xyz",
        false,
        Ok(vec![w("5 hours", 20.0, None, "account")]),
    );
    assert_eq!(row["id"], id.as_str());
    assert_eq!(row["label"], format!("Claude {}", &id[..6]).as_str());
    assert_eq!(row["state"], "ready");
    assert!(row["reason"].is_null());
    assert!(row["resets_at"].is_null());
    assert_eq!(
        row["windows"],
        json!([{"label": "5 hours", "used_percent": 20.0, "resets_at": null, "scope": "account"}])
    );
    assert!(
        !row.to_string().contains("idx-secret-xyz"),
        "raw auth_index must not be published"
    );
}

#[test]
fn account_is_limited_by_account_scope_window_at_100_with_latest_reset() {
    let row = account_row(
        "codex",
        "a",
        false,
        Ok(vec![
            w(
                "5 hours",
                100.0,
                Some("2026-12-10T05:00:00+00:00"),
                "account",
            ),
            w(
                "7 days",
                100.0,
                Some("2026-12-14T05:00:00+00:00"),
                "account",
            ),
            w(
                "Spark · 3 hours",
                100.0,
                Some("2030-01-01T00:00:00+00:00"),
                "model",
            ),
        ]),
    );
    assert_eq!(row["state"], "limited");
    assert_eq!(row["resets_at"], "2026-12-14T05:00:00+00:00");
}

#[test]
fn model_scope_window_at_100_does_not_limit_the_account() {
    let row = account_row(
        "claude",
        "a",
        false,
        Ok(vec![
            w("5 hours", 10.0, None, "account"),
            w(
                "Opus · 7 days",
                100.0,
                Some("2026-12-14T05:00:00+00:00"),
                "model",
            ),
        ]),
    );
    assert_eq!(row["state"], "ready");
    assert!(row["resets_at"].is_null());
}

#[test]
fn limited_account_without_a_reset_on_every_exhausted_window_has_null_resets_at() {
    let row = account_row(
        "claude",
        "a",
        false,
        Ok(vec![
            w(
                "5 hours",
                100.0,
                Some("2026-12-10T05:00:00+00:00"),
                "account",
            ),
            w("7 days", 100.0, None, "account"),
        ]),
    );
    assert_eq!(row["state"], "limited");
    assert!(row["resets_at"].is_null());
}

#[test]
fn account_without_windows_is_unknown_with_a_reason() {
    let row = account_row("gemini", "a", false, Ok(vec![]));
    assert_eq!(row["state"], "unknown");
    assert_eq!(row["reason"], "Provider did not report quota windows");
    assert_eq!(row["windows"], json!([]));
}

#[test]
fn disabled_credential_is_unavailable_whatever_the_probe_said() {
    let row = account_row(
        "codex",
        "a",
        true,
        Ok(vec![w("5 hours", 1.0, None, "account")]),
    );
    assert_eq!(row["state"], "unavailable");
    assert_eq!(row["reason"], "Credential disabled");
    assert_eq!(row["windows"], json!([]));
}

#[test]
fn probe_failure_keeps_only_the_http_status_reason() {
    let row = account_row(
        "claude",
        "a",
        false,
        Err("Provider quota HTTP 401".to_owned()),
    );
    assert_eq!(
        (row["state"].as_str(), row["reason"].as_str()),
        (Some("unavailable"), Some("Provider quota HTTP 401"))
    );
    let row = account_row(
        "claude",
        "a",
        false,
        Err("tcp error with Bearer sk-LEAK".to_owned()),
    );
    assert_eq!(row["state"], "unavailable");
    assert_eq!(row["reason"], "Quota query unavailable");
    assert!(!row.to_string().contains("sk-LEAK"));
}

// ---- snapshot ----

#[test]
fn snapshot_always_lists_claude_codex_gemini_and_has_no_status_on_success() {
    let codex = account_row(
        "codex",
        "a",
        false,
        Ok(vec![w("5 hours", 5.0, None, "account")]),
    );
    let snap = sweep_snapshot(
        Ok(vec![("codex".to_owned(), codex.clone())]),
        "2026-12-10T01:14:46+00:00",
    );
    assert_eq!(snap["schema"], 1);
    assert_eq!(snap["fetched_at"], "2026-12-10T01:14:46+00:00");
    assert!(snap.get("status").is_none());
    assert_eq!(snap["providers"]["codex"]["accounts"], json!([codex]));
    assert_eq!(snap["providers"]["claude"], json!({"accounts": []}));
    assert_eq!(snap["providers"]["gemini"], json!({"accounts": []}));
    assert_eq!(snap["providers"].as_object().unwrap().len(), 3);
}

#[test]
fn snapshot_with_no_accounts_still_has_the_three_families() {
    let snap = sweep_snapshot(Ok(vec![]), "t");
    let providers = snap["providers"].as_object().unwrap();
    for f in ["claude", "codex", "gemini"] {
        assert_eq!(providers[f], json!({"accounts": []}), "{f}");
    }
}

#[test]
fn snapshot_groups_rows_by_family_in_inventory_order() {
    let a = account_row("gemini", "1", false, Ok(vec![]));
    let b = account_row("gemini", "2", false, Ok(vec![]));
    let snap = sweep_snapshot(
        Ok(vec![
            ("gemini".to_owned(), a.clone()),
            ("gemini".to_owned(), b.clone()),
        ]),
        "t",
    );
    assert_eq!(snap["providers"]["gemini"]["accounts"], json!([a, b]));
}

#[test]
fn failed_sweep_replaces_the_snapshot_with_unavailable() {
    let snap = sweep_snapshot(
        Err("inventory failed".to_owned()),
        "2026-12-10T01:20:00+00:00",
    );
    assert_eq!(
        snap,
        json!({"schema": 1, "fetched_at": "2026-12-10T01:20:00+00:00", "providers": {}, "status": "unavailable"})
    );
}

// ---- quota refresh interval ----

fn lifecycle(yaml: &str) -> Vec<u8> {
    json!({"config_yaml": STANDARD.encode(yaml)})
        .to_string()
        .into_bytes()
}

#[test]
fn refresh_interval_defaults_to_300_seconds() {
    assert_eq!(refresh_seconds(b""), Ok(300));
    assert_eq!(refresh_seconds(&lifecycle("enabled: true\n")), Ok(300));
    assert_eq!(
        refresh_seconds(&lifecycle("quota_refresh_seconds: null\n")),
        Ok(300)
    );
    assert_eq!(refresh_seconds(br#"{"schema_version":1}"#), Ok(300));
}

#[test]
fn refresh_interval_is_read_from_quota_refresh_seconds() {
    assert_eq!(
        refresh_seconds(&lifecycle("quota_refresh_seconds: 90\n")),
        Ok(90)
    );
    assert_eq!(
        refresh_seconds(&lifecycle("quota_refresh_seconds: 600\n")),
        Ok(600)
    );
    assert_eq!(
        refresh_seconds(&lifecycle("quota_refresh_seconds: 60\n")),
        Ok(60)
    );
}

#[test]
fn refresh_interval_below_60_becomes_60() {
    assert_eq!(
        refresh_seconds(&lifecycle("quota_refresh_seconds: 59\n")),
        Ok(60)
    );
    assert_eq!(
        refresh_seconds(&lifecycle("quota_refresh_seconds: 30\n")),
        Ok(60)
    );
    assert_eq!(
        refresh_seconds(&lifecycle("quota_refresh_seconds: 0\n")),
        Ok(60)
    );
}

#[test]
fn refresh_interval_that_is_not_a_non_negative_integer_is_an_error() {
    for bad in ["\"fast\"", "-5", "1.5", "true", "[60]"] {
        assert!(
            refresh_seconds(&lifecycle(&format!("quota_refresh_seconds: {bad}\n"))).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn refresh_interval_ignores_the_pricing_keys() {
    let yaml = "pricing_refresh_hours: 1\nquota_refresh_seconds: 90\n";
    assert_eq!(refresh_seconds(&lifecycle(yaml)), Ok(90));
}
