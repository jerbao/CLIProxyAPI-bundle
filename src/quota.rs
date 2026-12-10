use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

pub const DEFAULT_REFRESH_SECONDS: u64 = 300;
// gemini and antigravity send no quota header, so their accounts are read on their own, faster loop
// shortcut: 60 s is one quota call per gemini account per minute; raise it if Google answers 429 on retrieveUserQuota
pub const DEFAULT_GEMINI_REFRESH_SECONDS: u64 = 60;
pub const MIN_REFRESH_SECONDS: u64 = 60;
const FAMILIES: [&str; 3] = ["claude", "codex", "gemini"];

#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub label: String,
    pub used_percent: f64,
    pub resets_at: Option<String>,
    pub scope: String,
}

impl Window {
    fn to_json(&self) -> Value {
        json!({"label": self.label, "used_percent": self.used_percent,
               "resets_at": self.resets_at, "scope": self.scope})
    }
}

pub fn family_of(provider: &str) -> Option<&'static str> {
    match provider {
        "codex" => Some("codex"),
        "claude" => Some("claude"),
        "gemini" | "gemini-cli" | "antigravity" => Some("gemini"),
        _ => None,
    }
}

/// `sha256(family + ":" + auth_index)[:20]`, the sidecar's id, so Hermes `accountNames` prefixes keep matching.
pub fn account_id(family: &str, auth_index: &str) -> String {
    let digest = aws_lc_rs::digest::digest(
        &aws_lc_rs::digest::SHA256,
        format!("{family}:{auth_index}").as_bytes(),
    );
    digest.as_ref()[..10]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ---- time: no date crate in the tree, so civil-date math (Howard Hinnant's algorithms) ----

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Python `datetime.isoformat()` in UTC: `+00:00`, microseconds only when not zero.
pub fn iso(secs: i64, nanos: u32) -> String {
    let (y, mo, d) = civil_from_days(secs.div_euclid(86400));
    let s = secs.rem_euclid(86400);
    let base = format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}",
        s / 3600,
        s / 60 % 60,
        s % 60
    );
    match nanos / 1000 {
        0 => format!("{base}+00:00"),
        micros => format!("{base}.{micros:06}+00:00"),
    }
}

pub fn iso_from_epoch(value: f64) -> Option<String> {
    // year 1..=9999, the range Python accepts
    if !value.is_finite() || !(-62_135_596_800.0..253_402_300_800.0).contains(&value) {
        return None;
    }
    let micros = (value * 1e6).round() as i64;
    Some(iso(
        micros.div_euclid(1_000_000),
        (micros.rem_euclid(1_000_000) * 1000) as u32,
    ))
}

fn digits(s: &str) -> Option<i64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

/// Seconds and nanoseconds since the epoch for `YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)`; no zone is no time.
pub fn parse_iso(value: &str) -> Option<(i64, u32)> {
    let b = value.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d) = (
        digits(&value[0..4])?,
        digits(&value[5..7])?,
        digits(&value[8..10])?,
    );
    let (h, mi, s) = (
        digits(&value[11..13])?,
        digits(&value[14..16])?,
        digits(&value[17..19])?,
    );
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    let mut rest = &value[19..];
    let mut nanos = 0u32;
    if let Some(frac) = rest.strip_prefix('.') {
        let n = frac.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 || n > 9 {
            return None;
        }
        nanos = (digits(&frac[..n])? * 10i64.pow(9 - n as u32)) as u32;
        rest = &frac[n..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ if rest.len() == 6 && rest.as_bytes()[3] == b':' => {
            let sign = match rest.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let (oh, om) = (digits(&rest[1..3])?, digits(&rest[4..6])?);
            if oh > 23 || om > 59 {
                return None;
            }
            sign * (oh * 3600 + om * 60)
        }
        _ => return None,
    };
    if d > days_in_month(y, mo) {
        return None;
    }
    let secs = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + s - offset;
    Some((secs, nanos))
}

fn days_in_month(y: i64, m: i64) -> i64 {
    days_from_civil(y + i64::from(m == 12), m % 12 + 1, 1) - days_from_civil(y, m, 1)
}

fn reset_time(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Number(n) => iso_from_epoch(n.as_f64()?),
        Value::String(s) if !s.is_empty() => parse_iso(s).map(|(secs, nanos)| iso(secs, nanos)),
        _ => None,
    }
}

// ---- normalization: a port of hermes_kubernetes/quota/normalization.py ----

fn percent(value: Option<&Value>) -> Option<f64> {
    value?.as_f64().filter(|v| (0.0..=100.0).contains(v))
}

fn window(label: String, used: Option<f64>, reset: Option<&Value>, scope: &str) -> Option<Window> {
    Some(Window {
        label,
        used_percent: used?,
        resets_at: reset_time(reset),
        scope: scope.to_owned(),
    })
}

/// Python `str(a or b or default)` for JSON values.
fn label_of(values: &[Option<&Value>], default: &str) -> String {
    for value in values.iter().flatten() {
        match value {
            Value::String(s) if !s.is_empty() => return s.clone(),
            Value::Number(n) if n.as_f64() != Some(0.0) => return n.to_string(),
            Value::Bool(true) => return "True".to_owned(),
            Value::Array(a) if !a.is_empty() => return value.to_string(),
            Value::Object(o) if !o.is_empty() => return value.to_string(),
            _ => {}
        }
    }
    default.to_owned()
}

/// Python `f"{x:g}"` for window lengths in hours; Python switches to exponent form below 1e-4 and from 1e6,
/// sizes no provider window has.
fn fmt_g(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return format!("{}", x as i64);
    }
    let decimals = (5 - x.abs().log10().floor() as i32).max(0) as usize;
    let s = format!("{x:.decimals$}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn hours_label(seconds: Option<f64>) -> String {
    match seconds {
        Some(18000.0) => "5 hours".to_owned(),
        Some(604_800.0) => "7 days".to_owned(),
        Some(s) if s > 0.0 => format!("{} hours", fmt_g(s / 3600.0)),
        _ => "Usage window".to_owned(),
    }
}

fn py_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_cased = false;
    for c in s.chars() {
        if prev_cased {
            out.extend(c.to_lowercase());
        } else {
            out.extend(c.to_uppercase());
        }
        prev_cased = c.is_alphabetic();
    }
    out
}

fn items(value: Option<&Value>) -> impl Iterator<Item = &Map<String, Value>> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
}

fn fraction_used(value: Option<&Value>) -> Option<f64> {
    let f = value?.as_f64().filter(|f| (0.0..=1.0).contains(f))?;
    Some(((1.0 - f) * 100.0 * 1e8).round() / 1e8)
}

/// Python `dict.get(a, dict.get(b))`: a present key wins even when null.
fn get_or<'a>(item: &'a Map<String, Value>, a: &str, b: &str) -> Option<&'a Value> {
    item.get(a).or_else(|| item.get(b))
}

/// Missing, malformed or unsupported data never becomes a fabricated zero.
pub fn normalize(provider: &str, payload: &Value) -> Vec<Window> {
    let Some(payload) = payload.as_object() else {
        return vec![];
    };
    let mut windows = vec![];
    match provider {
        "codex" => {
            let mut groups = vec![(String::new(), payload.get("rate_limit"), "account")];
            for extra in items(payload.get("additional_rate_limits")) {
                let name = label_of(&[extra.get("limit_name")], "Model");
                if let Some(feature) = extra.get("metered_feature").and_then(Value::as_str) {
                    CODEX_LIMITS
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(limit_id(feature), name.clone());
                }
                groups.push((format!("{name} · "), extra.get("rate_limit"), "model"));
            }
            for (prefix, group, scope) in groups {
                let Some(group) = group.and_then(Value::as_object) else {
                    continue;
                };
                for key in ["primary_window", "secondary_window"] {
                    let Some(item) = group.get(key).and_then(Value::as_object) else {
                        continue;
                    };
                    let duration = item.get("limit_window_seconds").and_then(Value::as_f64);
                    let label = format!("{prefix}{}", hours_label(duration));
                    windows.push(window(
                        label,
                        percent(item.get("used_percent")),
                        item.get("reset_at"),
                        scope,
                    ));
                }
            }
        }
        "claude" => {
            let mut labels: Vec<(String, String)> = [
                ("five_hour", "5 hours"),
                ("seven_day", "7 days"),
                ("seven_day_opus", "Opus · 7 days"),
                ("seven_day_sonnet", "Sonnet · 7 days"),
            ]
            .map(|(k, l)| (k.to_owned(), l.to_owned()))
            .into();
            for key in payload.keys() {
                if let Some(rest) = key.strip_prefix("seven_day_")
                    && !labels.iter().any(|(k, _)| k == key)
                {
                    labels.push((
                        key.clone(),
                        format!("{} · 7 days", py_title(&rest.replace('_', " "))),
                    ));
                }
            }
            for (key, label) in labels {
                if let Some(item) = payload.get(&key).and_then(Value::as_object) {
                    let scope = if key.starts_with("seven_day_") {
                        "model"
                    } else {
                        "account"
                    };
                    windows.push(window(
                        label,
                        percent(item.get("utilization")),
                        item.get("resets_at"),
                        scope,
                    ));
                }
            }
        }
        "antigravity" => {
            for group in items(payload.get("groups")) {
                let group_label = label_of(
                    &[group.get("displayName"), group.get("display_name")],
                    "Google",
                );
                for item in items(group.get("buckets")) {
                    let Some(used) =
                        fraction_used(get_or(item, "remainingFraction", "remaining_fraction"))
                    else {
                        continue;
                    };
                    let label = match item.get("window").and_then(Value::as_str) {
                        Some("weekly") => "7 days".to_owned(),
                        Some("5h") => "5 hours".to_owned(),
                        _ => label_of(
                            &[item.get("displayName"), item.get("display_name")],
                            "Quota",
                        ),
                    };
                    windows.push(window(
                        format!("{group_label} · {label}"),
                        Some(used),
                        get_or(item, "resetTime", "reset_time"),
                        "model",
                    ));
                }
            }
        }
        "gemini" => {
            for item in items(payload.get("buckets")) {
                let Some(used) = fraction_used(item.get("remainingFraction")) else {
                    continue;
                };
                let label = format!(
                    "{} · {}",
                    label_of(&[item.get("modelId")], "Gemini"),
                    label_of(&[item.get("tokenType")], "Quota")
                );
                windows.push(window(label, Some(used), item.get("resetTime"), "model"));
            }
        }
        _ => {}
    }
    windows.into_iter().flatten().collect()
}

// ---- account rows and the snapshot ----

/// Sets `state`, `reason`, `resets_at` from the windows already in the row.
fn settle(row: &mut Value) {
    let windows: Vec<&Value> = row["windows"].as_array().into_iter().flatten().collect();
    let exhausted: Vec<&Value> = windows
        .iter()
        .copied()
        .filter(|w| w["scope"] == "account" && w["used_percent"].as_f64() >= Some(100.0))
        .collect();
    let resets: Option<Vec<&str>> = exhausted.iter().map(|w| w["resets_at"].as_str()).collect();
    // every reset is normalized to +00:00, so the string max is the latest time, as in proxy.py
    let resets_at = resets.and_then(|r| r.into_iter().max()).map(str::to_owned);
    let (state, reason) = if !exhausted.is_empty() {
        ("limited", None)
    } else if !windows.is_empty() {
        ("ready", None)
    } else {
        ("unknown", Some("Provider did not report quota windows"))
    };
    let resets_at = if exhausted.is_empty() {
        None
    } else {
        resets_at
    };
    row["state"] = json!(state);
    row["reason"] = json!(reason);
    row["resets_at"] = json!(resets_at);
}

pub fn account_row(
    family: &str,
    auth_index: &str,
    disabled: bool,
    probe: Result<Vec<Window>, String>,
) -> Value {
    let id = account_id(family, auth_index);
    let mut row = json!({"id": id, "label": format!("{} {}", py_title(family), &id[..6]),
                         "state": "unknown", "reason": null, "resets_at": null, "windows": []});
    match (disabled, probe) {
        (true, _) => {
            row["state"] = json!("unavailable");
            row["reason"] = json!("Credential disabled");
        }
        (false, Err(reason)) => {
            // only fixed texts are published: an error string may carry a URL, a header or a token
            let keep = reason.starts_with("Provider quota HTTP ")
                || reason == "Gemini project unavailable";
            row["state"] = json!("unavailable");
            row["reason"] = json!(if keep {
                reason
            } else {
                "Quota query unavailable".to_owned()
            });
        }
        (false, Ok(windows)) => {
            row["windows"] = windows.iter().map(Window::to_json).collect();
            settle(&mut row);
        }
    }
    row
}

pub fn sweep_snapshot(rows: Result<Vec<(String, Value)>, String>, fetched_at: &str) -> Value {
    let Ok(rows) = rows else {
        return json!({"schema": 1, "fetched_at": fetched_at, "providers": {}, "status": "unavailable"});
    };
    let mut providers = Map::new();
    for family in FAMILIES {
        let accounts: Vec<Value> = rows
            .iter()
            .filter(|(f, _)| f == family)
            .map(|(_, row)| row.clone())
            .collect();
        providers.insert(family.to_owned(), json!({"accounts": accounts}));
    }
    json!({"schema": 1, "fetched_at": fetched_at, "providers": providers})
}

/// Replaces one family's accounts in a snapshot; false, changing nothing, when the last full sweep failed.
pub fn apply_family(snapshot: &mut Value, family: &str, rows: Vec<(String, Value)>) -> bool {
    if snapshot.get("status").is_some() {
        return false;
    }
    let accounts: Vec<Value> = rows.into_iter().map(|(_, row)| row).collect();
    snapshot["providers"][family] = json!({"accounts": accounts});
    true
}

/// Reads a `*_refresh_seconds` key from the lifecycle request; `fallback` when absent, at least 60.
fn interval(payload: &[u8], key: &str, fallback: u64) -> Result<u64, String> {
    if payload.is_empty() {
        return Ok(fallback);
    }
    let request: Value = serde_json::from_slice(payload).map_err(|e| e.to_string())?;
    let Some(encoded) = request.get("config_yaml").and_then(Value::as_str) else {
        return Ok(fallback);
    };
    let yaml = STANDARD.decode(encoded).map_err(|e| e.to_string())?;
    let raw: Value = serde_norway::from_slice(&yaml).map_err(|e| e.to_string())?;
    match raw.get(key) {
        None | Some(Value::Null) => Ok(fallback),
        Some(v) => v
            .as_u64()
            .map(|s| s.max(MIN_REFRESH_SECONDS))
            .ok_or_else(|| format!("{key} must be a non-negative integer")),
    }
}

/// Reads `quota_refresh_seconds` from the lifecycle request; default 300, at least 60.
pub fn refresh_seconds(payload: &[u8]) -> Result<u64, String> {
    interval(payload, "quota_refresh_seconds", DEFAULT_REFRESH_SECONDS)
}

/// Reads `gemini_quota_refresh_seconds` from the lifecycle request; default 60, at least 60.
pub fn gemini_refresh_seconds(payload: &[u8]) -> Result<u64, String> {
    interval(
        payload,
        "gemini_quota_refresh_seconds",
        DEFAULT_GEMINI_REFRESH_SECONDS,
    )
}

// ---- live windows from the upstream response headers of one usage record ----

/// metered_feature -> limit_name of the Codex additional limits the sweep has seen; headers name a limit only by id.
static CODEX_LIMITS: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// The id rule of codex-rs `normalize_limit_id`: `codex-bengalfox` and `codex_bengalfox` are the same limit.
fn limit_id(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace('-', "_")
}

fn header<'a>(headers: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .and_then(|(_, v)| v.get(0)?.as_str())
        .map(str::trim)
}

fn number(headers: &Map<String, Value>, name: &str) -> Option<f64> {
    header(headers, name)?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn epoch(headers: &Map<String, Value>, name: &str) -> Option<String> {
    let raw = header(headers, name)?;
    digits(raw).and_then(|s| iso_from_epoch(s as f64))
}

/// Windows read from Anthropic `anthropic-ratelimit-unified-*` headers. Utilization is a fraction (0.23 = 23 %).
fn claude_windows(h: &Map<String, Value>) -> Vec<Window> {
    let mut out = vec![];
    for (key, label) in [("5h", "5 hours"), ("7d", "7 days")] {
        let used = number(h, &format!("anthropic-ratelimit-unified-{key}-utilization"))
            .filter(|u| (0.0..=1.0).contains(u));
        if let Some(used) = used {
            out.push(Window {
                label: label.to_owned(),
                used_percent: (used * 100.0 * 1e8).round() / 1e8,
                resets_at: epoch(h, &format!("anthropic-ratelimit-unified-{key}-reset")),
                scope: "account".to_owned(),
            });
        }
    }
    let rejected = header(h, "anthropic-ratelimit-unified-status")
        .is_some_and(|s| s.eq_ignore_ascii_case("rejected"));
    let claim =
        header(h, "anthropic-ratelimit-unified-representative-claim").map(str::to_lowercase);
    let label = match claim.as_deref() {
        Some("five_hour") => "5 hours",
        Some("seven_day") => "7 days",
        _ => return out,
    };
    if let Some(reset) = epoch(h, "anthropic-ratelimit-unified-reset").filter(|_| rejected) {
        out.retain(|w| w.label != label);
        out.push(Window {
            label: label.to_owned(),
            used_percent: 100.0,
            resets_at: Some(reset),
            scope: "account".to_owned(),
        });
    }
    out
}

/// Windows read from Codex `x-codex-*` headers. The unnamed `x-codex-primary/secondary-*` group is the limit the
/// request was charged to (`x-codex-active-limit`); `x-codex-<ns>-*` is the limit whose metered_feature is `codex_<ns>`.
fn codex_windows(h: &Map<String, Value>) -> Vec<Window> {
    let mut namespaces = BTreeSet::new();
    for key in h.keys().map(|k| k.to_ascii_lowercase()) {
        let Some(rest) = key.strip_prefix("x-codex-") else {
            continue;
        };
        for which in ["primary", "secondary"] {
            let tail = format!("{which}-used-percent");
            if rest == tail {
                namespaces.insert(String::new());
            } else if let Some(ns) = rest.strip_suffix(&format!("-{tail}")) {
                namespaces.insert(ns.to_owned());
            }
        }
    }
    let names = CODEX_LIMITS.lock().unwrap_or_else(|e| e.into_inner());
    let named = |id: &str| names.get(id).map(|n| (format!("{n} · "), "model"));
    let mut out = vec![];
    // the generic group goes first, so a namespace reporting the same limit and window replaces it
    for ns in &namespaces {
        let prefix = if ns.is_empty() {
            "x-codex-".to_owned()
        } else {
            format!("x-codex-{ns}-")
        };
        let owner = if ns.is_empty() {
            match header(h, "x-codex-active-limit").map(limit_id).as_deref() {
                Some("premium" | "codex") => Some((String::new(), "account")),
                // without the active limit this group may be a copy of a namespaced one, so it is dropped
                None | Some("") if namespaces.len() > 1 => None,
                None | Some("") => Some((String::new(), "account")),
                Some(other) => named(other),
            }
        } else {
            // the websocket path names its namespaces after limit_name, so only a name the sweep knows labels them
            named(&limit_id(&format!("codex-{ns}"))).or_else(|| {
                let name = header(h, &format!("{prefix}limit-name"))?;
                names
                    .values()
                    .any(|n| n == name)
                    .then(|| (format!("{name} · "), "model"))
            })
        };
        let Some((label, scope)) = owner else {
            continue;
        };
        for which in ["primary", "secondary"] {
            let Some(used) = number(h, &format!("{prefix}{which}-used-percent"))
                .filter(|v| (0.0..=100.0).contains(v))
            else {
                continue;
            };
            let minutes =
                number(h, &format!("{prefix}{which}-window-minutes")).filter(|m| *m > 0.0);
            let resets_at = epoch(h, &format!("{prefix}{which}-reset-at"));
            // a bare 0 with nothing else is how an absent limit reads
            if used == 0.0 && minutes.is_none() && resets_at.is_none() {
                continue;
            }
            out.push(Window {
                label: format!("{label}{}", hours_label(minutes.map(|m| m * 60.0))),
                used_percent: used,
                resets_at,
                scope: scope.to_owned(),
            });
        }
    }
    out
}

/// Updates the windows of the record's account from its upstream response headers.
/// Only window numbers are kept, never a header. Ok(false) when nothing applies.
pub fn apply_record(snapshot: &mut Value, payload: &[u8]) -> Result<bool, String> {
    let record: Value = serde_json::from_slice(payload).map_err(|e| e.to_string())?;
    let text = |key: &str| record.get(key).and_then(Value::as_str).unwrap_or("");
    let Some(headers) = record.get("ResponseHeaders").and_then(Value::as_object) else {
        return Ok(false);
    };
    let (family, live) = match text("Provider") {
        "claude" => ("claude", claude_windows(headers)),
        "codex" => ("codex", codex_windows(headers)),
        _ => return Ok(false),
    };
    let index = text("AuthIndex");
    if live.is_empty() || index.is_empty() {
        return Ok(false);
    }
    let id = account_id(family, index);
    let Some(row) = snapshot
        .pointer_mut(&format!("/providers/{family}/accounts"))
        .and_then(Value::as_array_mut)
        .and_then(|rows| rows.iter_mut().find(|r| r["id"] == id.as_str()))
    else {
        return Ok(false);
    };
    if row["reason"] == "Credential disabled" {
        return Ok(false);
    }
    let windows = row["windows"]
        .as_array_mut()
        .ok_or("account row has no windows")?;
    for mut w in live {
        match windows.iter_mut().find(|x| x["label"] == w.label.as_str()) {
            Some(old) => {
                // a header without a reset keeps the reset the sweep read
                if w.resets_at.is_none() {
                    w.resets_at = old["resets_at"].as_str().map(str::to_owned);
                }
                *old = w.to_json();
            }
            None => windows.push(w.to_json()),
        }
    }
    settle(row);
    Ok(true)
}

// ---- credential fields the probes need ----

pub fn access_token(credential: &Value) -> Option<&str> {
    [
        credential.get("access_token"),
        credential.get("accessToken"),
        credential.pointer("/token/access_token"),
        credential.pointer("/token/accessToken"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find(|t| !t.trim().is_empty())
    .map(str::trim)
}

/// `chatgpt_account_id` from the `id_token` JWT claim `https://api.openai.com/auth`, else `account_id`.
pub fn codex_account_id(credential: &Value) -> Option<String> {
    let claim = credential
        .get("id_token")
        .and_then(Value::as_str)
        .and_then(|jwt| jwt.split('.').nth(1))
        .and_then(|part| URL_SAFE_NO_PAD.decode(part.trim_end_matches('=')).ok())
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|claims| {
            claims
                .get("https://api.openai.com/auth")?
                .get("chatgpt_account_id")?
                .as_str()
                .map(str::to_owned)
        });
    claim
        .or_else(|| {
            credential
                .get("account_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .filter(|id| !id.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_round_trips_and_matches_python_isoformat() {
        assert_eq!(iso(1_800_000_000, 0), "2027-01-15T08:00:00+00:00");
        assert_eq!(iso(0, 500_000_000), "1970-01-01T00:00:00.500000+00:00");
        assert_eq!(
            parse_iso("2027-01-15T08:00:00.123456789Z"),
            Some((1_800_000_000, 123_456_789))
        );
        assert_eq!(
            parse_iso("2026-12-10T04:00:00+03:00"),
            parse_iso("2026-12-10T01:00:00Z")
        );
        assert_eq!(parse_iso("2026-02-30T00:00:00Z"), None);
        assert_eq!(parse_iso("2026-12-10T01:00:00"), None);
        assert_eq!(
            reset_time(Some(&json!("2024-02-29T23:59:59-01:00"))).as_deref(),
            Some("2024-03-01T00:59:59+00:00")
        );
    }

    #[test]
    fn claude_utilization_headers_update_windows_live() {
        let h = json!({"anthropic-ratelimit-unified-5h-utilization": ["0.23"],
                       "anthropic-ratelimit-unified-5h-reset": ["1800000000"],
                       "anthropic-ratelimit-unified-7d-utilization": ["1.5"]});
        let got = claude_windows(h.as_object().unwrap());
        assert_eq!(got.len(), 1);
        assert_eq!(
            (
                got[0].label.as_str(),
                got[0].used_percent,
                got[0].resets_at.as_deref()
            ),
            ("5 hours", 23.0, Some("2027-01-15T08:00:00+00:00"))
        );
    }

    #[test]
    fn codex_account_id_comes_from_the_id_token_claim() {
        let claims = URL_SAFE_NO_PAD
            .encode(br#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acc-1"}}"#);
        let cred = json!({"id_token": format!("h.{claims}.s"), "account_id": "other"});
        assert_eq!(codex_account_id(&cred).as_deref(), Some("acc-1"));
        assert_eq!(
            codex_account_id(&json!({"account_id": "other"})).as_deref(),
            Some("other")
        );
        assert_eq!(
            access_token(&json!({"token": {"access_token": " t "}})),
            Some("t")
        );
    }
}
