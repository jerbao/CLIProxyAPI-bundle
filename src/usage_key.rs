use aws_lc_rs::constant_time::verify_slices_are_equal;
use serde_json::{Value, json};

pub const ENV: &str = "CLIPROXY_USAGE_KEYS";

/// Comma separated, so a rotation can accept the old and the new key at once.
pub fn parse_keys(raw: Option<&str>) -> Vec<String> {
    raw.unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    verify_slices_are_equal(a, b).is_ok()
}

/// `headers` is the Go `http.Header` of the request: header name to a list of values.
pub fn authorize(headers: &Value, keys: &[String]) -> bool {
    let token = headers
        .as_object()
        .into_iter()
        .flatten()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, values)| values.get(0)?.as_str())
        .and_then(|value| value.strip_prefix("Bearer "));
    let Some(token) = token.filter(|t| !t.is_empty()) else {
        return false;
    };
    // every key is compared, so the time does not tell which one matched
    keys.iter().fold(false, |ok, key| {
        ct_eq(token.as_bytes(), key.as_bytes()) | ok
    })
}

/// `management.register` result. Without keys no route exists, so the path answers 404.
pub fn register_resources(keys: &[String]) -> Value {
    let resources = if keys.is_empty() {
        vec![]
    } else {
        vec![
            json!({"Path": "/usage", "Menu": "", "Description": "Quota windows and usage per account (Bearer CLIPROXY_USAGE_KEYS)."}),
        ]
    };
    json!({"routes": [], "resources": resources})
}

/// The manual refresh route, registered next to `/usage` and under the same key.
pub fn refresh_resource() -> Value {
    json!({"Path": "/usage/refresh", "Menu": "", "Description": "Runs a quota sweep, waits up to 12 s and answers the newest snapshot (Bearer CLIPROXY_USAGE_KEYS)."})
}
