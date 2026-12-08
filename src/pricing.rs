use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

pub type Table = Map<String, Value>;

pub const DEFAULT_SOURCE_URL: &str = "https://models.dev/api.json";
// first-party providers only; resellers on models.dev list the same ids at their own prices
const SOURCE_PROVIDERS: [&str; 2] = ["anthropic", "openai"];

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub overrides: Table,
    pub source_url: String,
    pub refresh_hours: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            overrides: Table::new(),
            source_url: DEFAULT_SOURCE_URL.to_owned(),
            refresh_hours: 24,
        }
    }
}

/// Reads the plugin's `config_yaml` (base64 YAML inside the lifecycle request).
pub fn config_from_lifecycle(payload: &[u8]) -> Result<Config, String> {
    let mut config = Config::default();
    if payload.is_empty() {
        return Ok(config);
    }
    let request: Value = serde_json::from_slice(payload).map_err(|e| e.to_string())?;
    let Some(encoded) = request.get("config_yaml").and_then(Value::as_str) else {
        return Ok(config);
    };
    let yaml = STANDARD.decode(encoded).map_err(|e| e.to_string())?;
    let raw: Value = serde_norway::from_slice(&yaml).map_err(|e| e.to_string())?;
    match raw.get("pricing") {
        None | Some(Value::Null) => {}
        Some(Value::Object(table)) => config.overrides = table.clone(),
        Some(_) => return Err("pricing must be a map of model id to prices".to_owned()),
    }
    match raw.get("pricing_source_url") {
        None | Some(Value::Null) => {}
        Some(Value::String(url)) if !url.is_empty() => config.source_url = url.clone(),
        Some(_) => return Err("pricing_source_url must be a non-empty string".to_owned()),
    }
    match raw.get("pricing_refresh_hours") {
        None | Some(Value::Null) => {}
        Some(v) => match v.as_u64() {
            Some(h) if h > 0 => config.refresh_hours = h,
            _ => return Err("pricing_refresh_hours must be a positive integer".to_owned()),
        },
    }
    Ok(config)
}

/// Builds the price table from a models.dev `api.json`: `anthropic` and `openai` models that have a `cost`.
pub fn table_from_models_dev(json: &[u8]) -> Result<Table, String> {
    let doc: Value = serde_json::from_slice(json).map_err(|e| e.to_string())?;
    let mut table = Table::new();
    for provider in SOURCE_PROVIDERS {
        let models = doc
            .pointer(&format!("/{provider}/models"))
            .and_then(Value::as_object)
            .ok_or_else(|| format!("models.dev document has no {provider}.models"))?;
        for (id, model) in models {
            if let Some(price) = model.get("cost").and_then(openrouter_price) {
                table.entry(id.clone()).or_insert(price);
            }
        }
    }
    if table.is_empty() {
        return Err("models.dev document has no priced model".to_owned());
    }
    Ok(table)
}

/// models.dev `cost` (USD per 1M tokens) to OpenRouter `pricing` (USD per token, as strings).
/// Context `tiers` are ignored: the top-level numbers are the base price.
fn openrouter_price(cost: &Value) -> Option<Value> {
    let usd = |k: &str| cost.get(k).and_then(Value::as_f64);
    let input = usd("input")?;
    let mut price = Map::new();
    let mut put = |k: &str, v: Option<f64>| {
        if let Some(v) = v {
            price.insert(k.to_owned(), json!(per_token(v)));
        }
    };
    put("prompt", Some(input));
    put("completion", Some(usd("output")?));
    put("input_cache_read", usd("cache_read"));
    put("input_cache_write", usd("cache_write"));
    // 1h cache writes bill at 2x the input price
    put("input_cache_write_1h", Some(input * 2.0));
    Some(Value::Object(price))
}

// 12 decimals keeps every list price exact and drops float noise (0.2 / 1e6 = 2.0000000000000002e-7)
fn per_token(per_million: f64) -> String {
    let s = format!("{:.12}", per_million / 1e6);
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Override first, then the source by exact id, then the source without a `-YYYYMMDD` suffix.
fn price_for<'a>(id: &str, overrides: &'a Table, source: &'a Table) -> Option<&'a Value> {
    overrides.get(id).or_else(|| source.get(id)).or_else(|| {
        let (base, date) = id.rsplit_once('-')?;
        (date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))
            .then(|| source.get(base))
            .flatten()
    })
}

/// Returns the `result` of a `response.intercept_after` call. `{}` keeps the host's body.
pub fn intercept(payload: &[u8], overrides: &Table, source: &Table) -> Value {
    let body = (!overrides.is_empty() || !source.is_empty())
        .then(|| priced_body(payload, overrides, source))
        .flatten();
    match body {
        Some(body) => json!({ "Body": STANDARD.encode(body) }),
        None => json!({}),
    }
}

fn priced_body(payload: &[u8], overrides: &Table, source: &Table) -> Option<Vec<u8>> {
    let request: Value = serde_json::from_slice(payload).ok()?;
    if request.get("Kind")?.as_str()? != "model_list" {
        return None;
    }
    let body = STANDARD.decode(request.get("Body")?.as_str()?).ok()?;
    let mut catalog: Value = serde_json::from_slice(&body).ok()?;
    let mut changed = false;
    for model in catalog.get_mut("data")?.as_array_mut()? {
        let Some(model) = model.as_object_mut() else {
            continue;
        };
        // an upstream price wins over ours
        if model.contains_key("pricing") {
            continue;
        }
        let Some(price) = model
            .get("id")
            .and_then(Value::as_str)
            .and_then(|id| price_for(id, overrides, source))
        else {
            continue;
        };
        model.insert("pricing".to_owned(), price.clone());
        changed = true;
    }
    changed.then(|| serde_json::to_vec(&catalog).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn table() -> Table {
        let yaml = "enabled: true\npricing:\n  claude-opus-5-5:\n    prompt: \"0.000004\"\n    completion: \"0.00002\"\n";
        let req = json!({ "config_yaml": STANDARD.encode(yaml), "schema_version": 12 });
        config_from_lifecycle(req.to_string().as_bytes())
            .unwrap()
            .overrides
    }

    fn call(kind: &str, body: &Value, table: &Table) -> Value {
        let req =
            json!({ "Kind": kind, "Body": STANDARD.encode(body.to_string()), "StatusCode": 200 });
        intercept(req.to_string().as_bytes(), table, &Table::new())
    }

    fn decoded(result: &Value) -> Value {
        serde_json::from_slice(&STANDARD.decode(result["Body"].as_str().unwrap()).unwrap()).unwrap()
    }

    #[test]
    fn prices_known_models_in_both_list_formats() {
        let claude = json!({ "data": [{ "id": "claude-opus-5-5", "type": "model" }, { "id": "other" }], "has_more": false });
        let openai =
            json!({ "object": "list", "data": [{ "id": "claude-opus-5-5", "object": "model" }] });
        for body in [claude, openai] {
            let out = decoded(&call("model_list", &body, &table()));
            assert_eq!(out["data"][0]["pricing"]["prompt"], "0.000004");
            assert_eq!(out["data"][0]["id"], "claude-opus-5-5");
            assert!(
                out["data"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .skip(1)
                    .all(|m| m.get("pricing").is_none())
            );
        }
    }

    #[test]
    fn leaves_body_to_host_otherwise() {
        let body = json!({ "data": [{ "id": "claude-opus-5-5" }] });
        assert_eq!(call("execution", &body, &table()), json!({}));
        assert_eq!(
            call("model_list", &json!({ "data": [{ "id": "x" }] }), &table()),
            json!({})
        );
        assert_eq!(call("model_list", &body, &Table::new()), json!({}));
        let priced = json!({ "data": [{ "id": "claude-opus-5-5", "pricing": { "prompt": "1" } }] });
        assert_eq!(call("model_list", &priced, &table()), json!({}));
        assert_eq!(intercept(b"not json", &table(), &Table::new()), json!({}));
        let bad = json!({ "Kind": "model_list", "Body": STANDARD.encode("[1]") });
        assert_eq!(
            intercept(bad.to_string().as_bytes(), &table(), &Table::new()),
            json!({})
        );
    }

    #[test]
    fn lifecycle_config() {
        assert_eq!(table().len(), 1);
        assert_eq!(config_from_lifecycle(b"").unwrap(), Config::default());
        let no_pricing = json!({ "config_yaml": STANDARD.encode("enabled: true\n") });
        assert_eq!(
            config_from_lifecycle(no_pricing.to_string().as_bytes()).unwrap(),
            Config::default()
        );
        for wrong in [
            "pricing: [1]\n",
            "pricing_source_url: 5\n",
            "pricing_refresh_hours: 0\n",
        ] {
            let req = json!({ "config_yaml": STANDARD.encode(wrong) });
            assert!(
                config_from_lifecycle(req.to_string().as_bytes()).is_err(),
                "{wrong}"
            );
        }
        let set = json!({ "config_yaml": STANDARD.encode("pricing_source_url: file:///x.json\npricing_refresh_hours: 6\n") });
        let c = config_from_lifecycle(set.to_string().as_bytes()).unwrap();
        assert_eq!(
            (c.source_url.as_str(), c.refresh_hours),
            ("file:///x.json", 6)
        );
    }

    #[test]
    fn models_dev_sample() {
        let source =
            table_from_models_dev(include_bytes!("../tests/fixtures/models-dev-sample.json"))
                .unwrap();
        assert_eq!(
            source["claude-opus-5-5"],
            json!({ "prompt": "0.000004", "completion": "0.00002", "input_cache_read": "0.0000002", "input_cache_write": "0.000005", "input_cache_write_1h": "0.000008" })
        );
        // tiered: base price only
        assert_eq!(source["gpt-5.5"]["prompt"], "0.000005");
        assert!(!source.contains_key("gpt-image-2"));
        assert!(!source.contains_key("ling-3.1-flash-free"));
        let empty = Table::new();
        assert!(price_for("claude-opus-4-5-20251101", &empty, &source).is_some());
        assert!(price_for("claude-opus-4-5-2025110", &empty, &source).is_none());
        let over = json!({ "claude-opus-5-5": { "prompt": "1" } });
        let over = over.as_object().unwrap();
        assert_eq!(
            price_for("claude-opus-5-5", over, &source).unwrap()["prompt"],
            "1"
        );
        assert!(table_from_models_dev(b"{}").is_err());
        assert!(table_from_models_dev(b"not json").is_err());
    }

    #[test]
    fn per_token_is_exact() {
        for (m, t) in [
            (4.0, "0.000004"),
            (0.2, "0.0000002"),
            (0.075, "0.000000075"),
            (6.25, "0.00000625"),
            (0.0, "0"),
        ] {
            assert_eq!(per_token(m), t);
        }
    }

    const KEYS: [&str; 5] = [
        "prompt",
        "completion",
        "input_cache_read",
        "input_cache_write",
        "input_cache_write_1h",
    ];

    fn full_table() -> Table {
        let mut yaml = String::from("pricing:\n  claude-opus-5-5:\n");
        for (i, k) in KEYS.iter().enumerate() {
            yaml += &format!("    {k}: \"0.0000{}\"\n", i + 1);
        }
        let req = json!({ "config_yaml": STANDARD.encode(yaml) });
        config_from_lifecycle(req.to_string().as_bytes())
            .unwrap()
            .overrides
    }

    fn assert_full_price(model: &Value) {
        let price = model["pricing"].as_object().unwrap();
        assert_eq!(price.len(), 5);
        for (i, k) in KEYS.iter().enumerate() {
            assert_eq!(price[*k], format!("0.0000{}", i + 1), "{k}");
        }
    }

    #[test]
    fn openai_shape_gets_all_five_price_keys() {
        let body = json!({ "object": "list", "data": [{ "id": "claude-opus-5-5", "object": "model", "owned_by": "anthropic" }] });
        let out = decoded(&call("model_list", &body, &full_table()));
        assert_full_price(&out["data"][0]);
        assert_eq!(out["object"], "list");
        assert_eq!(out["data"][0]["owned_by"], "anthropic");
    }

    #[test]
    fn claude_shape_gets_all_five_price_keys() {
        let body = json!({ "data": [{ "id": "claude-opus-5-5", "type": "model", "display_name": "Opus", "created_at": "2026-01-01T00:00:00Z" }], "has_more": false, "first_id": "a", "last_id": "b" });
        let out = decoded(&call("model_list", &body, &full_table()));
        assert_full_price(&out["data"][0]);
        let mut expected = body.clone();
        expected["data"][0]["pricing"] = out["data"][0]["pricing"].clone();
        assert_eq!(out, expected);
    }

    #[test]
    fn unknown_model_untouched_while_known_one_is_priced() {
        let other = json!({ "id": "not-in-table", "object": "model", "extra": [1, 2] });
        let body =
            json!({ "data": [other.clone(), { "id": "claude-opus-5-5" }, 7, { "no_id": true }] });
        let out = decoded(&call("model_list", &body, &full_table()));
        assert_eq!(out["data"][0], other);
        assert_full_price(&out["data"][1]);
        assert_eq!(out["data"][2], 7);
        assert_eq!(out["data"][3], json!({ "no_id": true }));
    }

    #[test]
    fn other_kinds_return_empty_result() {
        let body = json!({ "data": [{ "id": "claude-opus-5-5" }] });
        for kind in ["execution", "count_tokens", ""] {
            assert_eq!(call(kind, &body, &full_table()), json!({}), "{kind}");
        }
        let no_kind = json!({ "Body": STANDARD.encode(body.to_string()) });
        assert_eq!(
            intercept(no_kind.to_string().as_bytes(), &full_table(), &Table::new()),
            json!({})
        );
    }

    #[test]
    fn bad_input_returns_empty_result_without_panic() {
        let t = full_table();
        let enc = |s: &str| json!({ "Kind": "model_list", "Body": STANDARD.encode(s) }).to_string();
        for payload in [
            String::new(),
            "not json".to_owned(),
            "[]".to_owned(),
            r#"{"Kind":"model_list"}"#.to_owned(),
            r#"{"Kind":"model_list","Body":"!!not-base64!!"}"#.to_owned(),
            r#"{"Kind":"model_list","Body":5}"#.to_owned(),
            enc("not json"),
            enc(""),
            enc("{}"),
            enc(r#"{"object":"list"}"#),
            enc(r#"{"data":null}"#),
            enc(r#"{"data":{"id":"claude-opus-5-5"}}"#),
        ] {
            assert_eq!(
                intercept(payload.as_bytes(), &t, &Table::new()),
                json!({}),
                "{payload}"
            );
        }
    }

    #[test]
    fn empty_table_returns_empty_result() {
        let body = json!({ "data": [{ "id": "claude-opus-5-5" }] });
        assert_eq!(call("model_list", &body, &Table::new()), json!({}));
    }

    #[test]
    fn priced_item_keeps_key_order_with_pricing_last() {
        let t = full_table();
        let keys = |v: &Value| -> Vec<String> { v.as_object().unwrap().keys().cloned().collect() };
        // raw text on purpose: json! would sort the keys when preserve_order is off
        let cases = [
            (
                r#"{"object":"list","data":[{"id":"claude-opus-5-5","owned_by":"anthropic","object":"model","created":1}]}"#,
                vec!["object", "data"],
                vec!["id", "owned_by", "object", "created", "pricing"],
            ),
            (
                r#"{"has_more":false,"data":[{"type":"model","id":"claude-opus-5-5","max_tokens":9,"display_name":"Opus","owned_by":"anthropic","created_at":"x","object":"model","max_input_tokens":8}],"last_id":"b","first_id":"a"}"#,
                vec!["has_more", "data", "last_id", "first_id"],
                vec![
                    "type",
                    "id",
                    "max_tokens",
                    "display_name",
                    "owned_by",
                    "created_at",
                    "object",
                    "max_input_tokens",
                    "pricing",
                ],
            ),
        ];
        for (body, top, item) in cases {
            let req = json!({ "Kind": "model_list", "Body": STANDARD.encode(body) });
            let out = decoded(&intercept(req.to_string().as_bytes(), &t, &Table::new()));
            assert_eq!(keys(&out), top);
            assert_eq!(keys(&out["data"][0]), item);
            let price: Vec<_> = keys(&out["data"][0]["pricing"]);
            assert_eq!(price, KEYS, "pricing keys keep the table's order");
        }
    }

    #[test]
    fn existing_upstream_pricing_is_not_overwritten() {
        let upstream = json!({ "prompt": "9", "weird": true });
        let body = json!({ "data": [{ "id": "claude-opus-5-5", "pricing": upstream }, { "id": "claude-opus-5-5" }] });
        let out = decoded(&call("model_list", &body, &full_table()));
        assert_eq!(out["data"][0]["pricing"], upstream);
        assert_full_price(&out["data"][1]);
        // only items that already carry pricing: nothing to change
        let only = json!({ "data": [{ "id": "claude-opus-5-5", "pricing": null }] });
        assert_eq!(call("model_list", &only, &full_table()), json!({}));
    }
}
