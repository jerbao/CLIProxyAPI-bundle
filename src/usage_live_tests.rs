// Operator decision 2026-12-10: Anthropic rate-limit headers feed the snapshot; manual refresh is rate limited.
// Header names/values follow hermes-agent agent/credential_pool_model_cooldowns.py:24-43 (status, representative-claim, reset in epoch seconds).
use crate::quota::{Window, account_id, account_row, apply_record, sweep_snapshot};
use crate::refresh::{Begin, Gate, MANUAL_MIN_AGE};
use serde_json::{Value, json};
use std::time::Duration;

const RESET_EPOCH: i64 = 1_800_000_000;
const RESET_ISO: &str = "2027-01-15T08:00:00+00:00";

fn w(label: &str, used: f64, scope: &str) -> Window {
    Window {
        label: label.to_owned(),
        used_percent: used,
        resets_at: None,
        scope: scope.to_owned(),
    }
}

fn snapshot() -> Value {
    let row = account_row(
        "claude",
        "idx1",
        false,
        Ok(vec![
            w("5 hours", 20.0, "account"),
            w("7 days", 40.0, "account"),
        ]),
    );
    let other = account_row(
        "claude",
        "idx2",
        false,
        Ok(vec![w("5 hours", 1.0, "account")]),
    );
    sweep_snapshot(
        Ok(vec![
            ("claude".to_owned(), row),
            ("claude".to_owned(), other),
        ]),
        "2026-12-10T01:00:00+00:00",
    )
}

fn row<'a>(snap: &'a Value, index: &str) -> &'a Value {
    let id = account_id("claude", index);
    snap["providers"]["claude"]["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id.as_str())
        .unwrap()
}

fn record(headers: Value) -> Vec<u8> {
    json!({"RequestID": "r1", "Provider": "claude", "AuthIndex": "idx1", "ResponseHeaders": headers})
        .to_string()
        .into_bytes()
}

fn rejected(claim: &str) -> Value {
    json!({
        "Anthropic-Ratelimit-Unified-Status": ["rejected"],
        "Anthropic-Ratelimit-Unified-Representative-Claim": [claim],
        "Anthropic-Ratelimit-Unified-Reset": [RESET_EPOCH.to_string()],
        "Content-Type": ["application/json"],
    })
}

#[test]
fn rejected_five_hour_header_limits_the_account_with_the_reset() {
    let mut snap = snapshot();
    assert_eq!(
        apply_record(&mut snap, &record(rejected("five_hour"))),
        Ok(true)
    );
    let r = row(&snap, "idx1");
    assert_eq!(r["state"], "limited");
    assert_eq!(r["resets_at"], RESET_ISO);
    let windows = r["windows"].as_array().unwrap();
    let five = windows.iter().find(|x| x["label"] == "5 hours").unwrap();
    assert_eq!(
        *five,
        json!({"label": "5 hours", "used_percent": 100.0, "resets_at": RESET_ISO, "scope": "account"})
    );
    assert_eq!(windows.len(), 2, "same label is replaced, not duplicated");
    let seven = windows.iter().find(|x| x["label"] == "7 days").unwrap();
    assert_eq!(seven["used_percent"], 40.0);
}

#[test]
fn rejected_seven_day_header_limits_through_the_seven_day_window() {
    let mut snap = snapshot();
    assert_eq!(
        apply_record(&mut snap, &record(rejected("seven_day"))),
        Ok(true)
    );
    let r = row(&snap, "idx1");
    assert_eq!(r["state"], "limited");
    assert_eq!(r["resets_at"], RESET_ISO);
    let windows = r["windows"].as_array().unwrap();
    let seven = windows.iter().find(|x| x["label"] == "7 days").unwrap();
    assert_eq!(
        (seven["used_percent"].clone(), seven["resets_at"].clone()),
        (json!(100.0), json!(RESET_ISO))
    );
    let five = windows.iter().find(|x| x["label"] == "5 hours").unwrap();
    assert_eq!(five["used_percent"], 20.0);
}

#[test]
fn rejected_header_adds_the_window_when_the_sweep_did_not_report_it() {
    let row = account_row(
        "claude",
        "idx1",
        false,
        Ok(vec![w("7 days", 40.0, "account")]),
    );
    let mut snap = sweep_snapshot(Ok(vec![("claude".to_owned(), row)]), "t");
    assert_eq!(
        apply_record(&mut snap, &record(rejected("five_hour"))),
        Ok(true)
    );
    let r = self::row(&snap, "idx1");
    let windows = r["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 2);
    let five = windows.iter().find(|x| x["label"] == "5 hours").unwrap();
    assert_eq!(
        (five["used_percent"].clone(), five["resets_at"].clone()),
        (json!(100.0), json!(RESET_ISO))
    );
    assert_eq!(r["state"], "limited");
}

#[test]
fn header_only_touches_the_account_of_the_record() {
    let mut snap = snapshot();
    apply_record(&mut snap, &record(rejected("five_hour"))).unwrap();
    assert_eq!(row(&snap, "idx2")["state"], "ready");
}

#[test]
fn header_names_are_matched_case_insensitively() {
    let mut snap = snapshot();
    let headers = json!({
        "anthropic-ratelimit-unified-status": ["rejected"],
        "anthropic-ratelimit-unified-representative-claim": ["five_hour"],
        "anthropic-ratelimit-unified-reset": [RESET_EPOCH.to_string()],
    });
    assert_eq!(apply_record(&mut snap, &record(headers)), Ok(true));
    assert_eq!(row(&snap, "idx1")["state"], "limited");
}

#[test]
fn header_values_are_never_stored_in_the_snapshot() {
    let mut snap = snapshot();
    let mut headers = rejected("five_hour");
    headers["Set-Cookie"] = json!(["SECRET-COOKIE"]);
    headers["Anthropic-Ratelimit-Unified-Overage-Reason"] = json!(["SECRET-REASON"]);
    apply_record(&mut snap, &record(headers)).unwrap();
    let dump = snap.to_string().to_lowercase();
    for banned in [
        "secret-cookie",
        "secret-reason",
        "ratelimit-unified",
        "rejected",
        "representative",
    ] {
        assert!(!dump.contains(banned), "snapshot holds {banned}");
    }
}

#[test]
fn absent_headers_leave_the_snapshot_untouched() {
    let before = snapshot();
    for rec in [
        json!({"RequestID": "r1", "Provider": "claude", "AuthIndex": "idx1"}),
        json!({"RequestID": "r1", "Provider": "claude", "AuthIndex": "idx1", "ResponseHeaders": null}),
        json!({"RequestID": "r1", "Provider": "claude", "AuthIndex": "idx1", "ResponseHeaders": {}}),
        json!({"RequestID": "r1", "Provider": "claude", "AuthIndex": "idx1",
               "ResponseHeaders": {"Content-Type": ["application/json"]}}),
    ] {
        let mut snap = before.clone();
        assert_eq!(
            apply_record(&mut snap, rec.to_string().as_bytes()),
            Ok(false)
        );
        assert_eq!(snap, before);
    }
}

#[test]
fn unknown_account_or_malformed_headers_leave_the_snapshot_untouched() {
    let before = snapshot();
    let mut snap = before.clone();
    let stranger = json!({"RequestID": "r1", "Provider": "claude", "AuthIndex": "nobody",
                          "ResponseHeaders": rejected("five_hour")});
    assert_eq!(
        apply_record(&mut snap, stranger.to_string().as_bytes()),
        Ok(false)
    );
    for bad in [
        json!({"Anthropic-Ratelimit-Unified-Status": ["rejected"]}),
        json!({"Anthropic-Ratelimit-Unified-Status": ["rejected"],
               "Anthropic-Ratelimit-Unified-Representative-Claim": ["five_hour"],
               "Anthropic-Ratelimit-Unified-Reset": ["soon"]}),
        json!({"Anthropic-Ratelimit-Unified-Status": ["rejected"],
               "Anthropic-Ratelimit-Unified-Representative-Claim": ["overage"],
               "Anthropic-Ratelimit-Unified-Reset": [RESET_EPOCH.to_string()]}),
    ] {
        let mut s = before.clone();
        assert_eq!(apply_record(&mut s, &record(bad)), Ok(false));
        assert_eq!(s, before);
    }
    assert_eq!(snap, before);
}

#[test]
fn invalid_record_json_is_an_error_so_the_host_retries() {
    let mut snap = snapshot();
    assert!(apply_record(&mut snap, b"not json").is_err());
}

// ---- manual refresh gate (controllable clock: the caller passes the time) ----

fn secs(s: f64) -> Duration {
    Duration::from_secs_f64(s)
}

#[test]
fn manual_refresh_minimum_age_is_10_seconds() {
    assert_eq!(MANUAL_MIN_AGE, secs(10.0));
}

#[test]
fn first_request_starts_a_sweep() {
    let mut g = Gate::new();
    assert_eq!(g.begin(secs(0.0)), Begin::Start);
}

#[test]
fn sweep_finished_less_than_10s_ago_serves_the_current_snapshot() {
    let mut g = Gate::new();
    assert_eq!(g.begin(secs(100.0)), Begin::Start);
    g.finish(secs(105.0));
    assert_eq!(g.begin(secs(105.0)), Begin::Fresh);
    assert_eq!(g.begin(secs(114.999)), Begin::Fresh);
}

#[test]
fn sweep_finished_10s_ago_or_more_starts_a_new_one() {
    let mut g = Gate::new();
    g.begin(secs(100.0));
    g.finish(secs(105.0));
    assert_eq!(g.begin(secs(115.0)), Begin::Start);
}

#[test]
fn age_counts_from_the_end_of_the_sweep_not_from_its_start() {
    let mut g = Gate::new();
    g.begin(secs(0.0));
    g.finish(secs(60.0));
    assert_eq!(g.begin(secs(65.0)), Begin::Fresh);
}

#[test]
fn request_during_a_running_sweep_joins_it_and_never_starts_a_second() {
    let mut g = Gate::new();
    assert_eq!(g.begin(secs(0.0)), Begin::Start);
    for t in [0.0, 1.0, 50.0, 500.0] {
        assert_eq!(g.begin(secs(t)), Begin::Join, "t={t}");
    }
}

#[test]
fn joining_does_not_depend_on_how_old_the_previous_sweep_was() {
    let mut g = Gate::new();
    g.begin(secs(0.0));
    g.finish(secs(1.0));
    assert_eq!(g.begin(secs(500.0)), Begin::Start);
    assert_eq!(g.begin(secs(501.0)), Begin::Join);
}

#[test]
fn after_the_sweep_finishes_requests_stop_joining() {
    let mut g = Gate::new();
    g.begin(secs(0.0));
    assert_eq!(g.begin(secs(1.0)), Begin::Join);
    g.finish(secs(2.0));
    assert_eq!(g.begin(secs(3.0)), Begin::Fresh);
}

#[test]
fn a_failed_sweep_that_finished_also_counts_as_recent() {
    // finish() is called on success and failure alike: the failure snapshot is the current one
    let mut g = Gate::new();
    g.begin(secs(0.0));
    g.finish(secs(2.0));
    assert_eq!(g.begin(secs(3.0)), Begin::Fresh);
}

#[test]
fn scheduled_full_sweep_starts_right_after_the_gemini_sweep_finishes() {
    let mut g = Gate::new();
    assert_eq!(g.begin_scheduled(), Begin::Start);
    assert_eq!(g.begin_scheduled(), Begin::Join);
    g.finish(secs(100.0));
    // t+1s is inside MANUAL_MIN_AGE: begin() would answer Fresh here
    assert_eq!(g.begin_scheduled(), Begin::Start);
}

#[test]
fn scheduled_begin_during_a_running_sweep_joins_without_changing_state() {
    let mut g = Gate::new();
    assert_eq!(g.begin_scheduled(), Begin::Start);
    for _ in 0..3 {
        assert_eq!(g.begin_scheduled(), Begin::Join);
        assert!(g.running());
    }
    g.finish(secs(1.0));
    assert!(!g.running());
    assert_eq!(g.begin_scheduled(), Begin::Start);
}

#[test]
fn manual_begin_still_serves_fresh_within_min_age_after_a_scheduled_sweep() {
    let mut g = Gate::new();
    assert_eq!(g.begin_scheduled(), Begin::Start);
    g.finish(secs(100.0));
    assert_eq!(g.begin(secs(101.0)), Begin::Fresh);
}

// ---- Codex headers (codex-rs/codex-api/src/rate_limits.rs: used-percent, window-minutes, reset-at in epoch seconds) ----

fn codex_snapshot() -> Value {
    let row = account_row(
        "codex",
        "cx1",
        false,
        Ok(vec![
            w("5 hours", 20.0, "account"),
            w("7 days", 40.0, "account"),
        ]),
    );
    let other = account_row(
        "codex",
        "cx2",
        false,
        Ok(vec![w("5 hours", 1.0, "account")]),
    );
    sweep_snapshot(
        Ok(vec![("codex".to_owned(), row), ("codex".to_owned(), other)]),
        "2026-12-10T01:00:00+00:00",
    )
}

fn codex_row<'a>(snap: &'a Value, index: &str) -> &'a Value {
    let id = account_id("codex", index);
    snap["providers"]["codex"]["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == id.as_str())
        .unwrap()
}

fn codex_record(headers: Value) -> Vec<u8> {
    json!({"RequestID": "c1", "Provider": "codex", "AuthIndex": "cx1", "ResponseHeaders": headers})
        .to_string()
        .into_bytes()
}

fn window_of<'a>(r: &'a Value, label: &str) -> &'a Value {
    r["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["label"] == label)
        .unwrap_or_else(|| panic!("no window {label}"))
}

#[test]
fn codex_primary_and_secondary_headers_become_account_windows() {
    let mut snap = codex_snapshot();
    let headers = json!({
        "X-Codex-Primary-Used-Percent": ["62.5"],
        "X-Codex-Primary-Window-Minutes": ["300"],
        "X-Codex-Primary-Reset-At": [RESET_EPOCH.to_string()],
        "X-Codex-Secondary-Used-Percent": ["8"],
        "X-Codex-Secondary-Window-Minutes": ["10080"],
        "X-Codex-Secondary-Reset-At": [(RESET_EPOCH + 86400).to_string()],
    });
    assert_eq!(apply_record(&mut snap, &codex_record(headers)), Ok(true));
    let r = codex_row(&snap, "cx1");
    assert_eq!(
        *window_of(r, "5 hours"),
        json!({"label": "5 hours", "used_percent": 62.5, "resets_at": RESET_ISO, "scope": "account"})
    );
    assert_eq!(
        *window_of(r, "7 days"),
        json!({"label": "7 days", "used_percent": 8.0, "resets_at": "2027-01-16T08:00:00+00:00", "scope": "account"})
    );
    assert_eq!(
        r["windows"].as_array().unwrap().len(),
        2,
        "labels are replaced, not duplicated"
    );
    assert_eq!(r["state"], "ready");
}

#[test]
fn codex_header_at_100_percent_limits_the_account_until_its_reset() {
    let mut snap = codex_snapshot();
    let headers = json!({
        "x-codex-primary-used-percent": ["100"],
        "x-codex-primary-window-minutes": ["300"],
        "x-codex-primary-reset-at": [RESET_EPOCH.to_string()],
    });
    assert_eq!(apply_record(&mut snap, &codex_record(headers)), Ok(true));
    let r = codex_row(&snap, "cx1");
    assert_eq!(r["state"], "limited");
    assert_eq!(r["resets_at"], RESET_ISO);
    assert_eq!(window_of(r, "7 days")["used_percent"], 40.0);
}

#[test]
fn codex_window_minutes_label_the_window_like_the_quota_endpoint() {
    for (minutes, label) in [("180", "3 hours"), ("90", "1.5 hours")] {
        let mut snap = codex_snapshot();
        let headers = json!({
            "x-codex-primary-used-percent": ["30"],
            "x-codex-primary-window-minutes": [minutes],
        });
        assert_eq!(
            apply_record(&mut snap, &codex_record(headers)),
            Ok(true),
            "{minutes}"
        );
        assert_eq!(
            window_of(codex_row(&snap, "cx1"), label)["used_percent"],
            30.0,
            "{minutes}"
        );
    }
    let mut snap = codex_snapshot();
    let headers =
        json!({"x-codex-primary-used-percent": ["30"], "x-codex-primary-reset-at": ["soon"]});
    assert_eq!(apply_record(&mut snap, &codex_record(headers)), Ok(true));
    let w = window_of(codex_row(&snap, "cx1"), "Usage window");
    assert_eq!(
        (w["used_percent"].clone(), w["resets_at"].clone()),
        (json!(30.0), Value::Null)
    );
}

#[test]
fn codex_zero_percent_without_window_or_reset_is_no_data() {
    let before = codex_snapshot();
    let mut snap = before.clone();
    let headers = json!({"x-codex-primary-used-percent": ["0"]});
    assert_eq!(apply_record(&mut snap, &codex_record(headers)), Ok(false));
    assert_eq!(snap, before);
}

#[test]
fn codex_zero_percent_with_a_window_is_kept() {
    let mut snap = codex_snapshot();
    let headers = json!({
        "x-codex-primary-used-percent": ["0"],
        "x-codex-primary-window-minutes": ["300"],
    });
    assert_eq!(apply_record(&mut snap, &codex_record(headers)), Ok(true));
    assert_eq!(
        window_of(codex_row(&snap, "cx1"), "5 hours")["used_percent"],
        0.0
    );
}

#[test]
fn codex_missing_or_invalid_percent_leaves_the_snapshot_untouched() {
    let before = codex_snapshot();
    for headers in [
        json!({}),
        json!({"Content-Type": ["application/json"]}),
        json!({"x-codex-primary-window-minutes": ["300"], "x-codex-primary-reset-at": ["1800000000"]}),
        json!({"x-codex-primary-used-percent": ["lots"], "x-codex-primary-window-minutes": ["300"]}),
        json!({"x-codex-primary-used-percent": ["NaN"], "x-codex-primary-window-minutes": ["300"]}),
        json!({"x-codex-primary-used-percent": ["101"], "x-codex-primary-window-minutes": ["300"]}),
        json!({"x-codex-primary-used-percent": ["-1"], "x-codex-primary-window-minutes": ["300"]}),
        json!({"x-codex-secondary-used-percent": [""], "x-codex-secondary-window-minutes": ["10080"]}),
    ] {
        let mut snap = before.clone();
        assert_eq!(
            apply_record(&mut snap, &codex_record(headers.clone())),
            Ok(false),
            "{headers}"
        );
        assert_eq!(snap, before, "{headers}");
    }
}

#[test]
fn codex_headers_touch_only_the_account_of_the_record_and_never_a_claude_one() {
    let mut snap = codex_snapshot();
    let headers =
        json!({"x-codex-primary-used-percent": ["77"], "x-codex-primary-window-minutes": ["300"]});
    apply_record(&mut snap, &codex_record(headers.clone())).unwrap();
    assert_eq!(
        window_of(codex_row(&snap, "cx2"), "5 hours")["used_percent"],
        1.0
    );
    let mut unknown = codex_snapshot();
    let stranger = json!({"RequestID": "c1", "Provider": "codex", "AuthIndex": "nobody", "ResponseHeaders": headers});
    let before = unknown.clone();
    assert_eq!(
        apply_record(&mut unknown, stranger.to_string().as_bytes()),
        Ok(false)
    );
    assert_eq!(unknown, before);
}

#[test]
fn codex_header_values_are_never_stored_in_the_snapshot() {
    let mut snap = codex_snapshot();
    let headers = json!({
        "x-codex-primary-used-percent": ["50"],
        "x-codex-primary-window-minutes": ["300"],
        "x-codex-promo-message": ["SECRET-PROMO"],
        "x-codex-credits-balance": ["SECRET-BALANCE"],
        "Set-Cookie": ["SECRET-COOKIE"],
    });
    apply_record(&mut snap, &codex_record(headers)).unwrap();
    let dump = snap.to_string().to_lowercase();
    for banned in [
        "secret-promo",
        "secret-balance",
        "secret-cookie",
        "x-codex",
        "promo",
        "credits",
    ] {
        assert!(!dump.contains(banned), "snapshot holds {banned}");
    }
}
