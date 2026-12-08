use crate::pricing::{Table, config_from_lifecycle, intercept, table_from_models_dev};
use crate::{fetch, handle};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const SAMPLE: &[u8] = include_bytes!("../tests/fixtures/models-dev-sample.json");

fn source() -> Table {
    table_from_models_dev(SAMPLE).unwrap()
}

fn overrides(yaml: &str) -> Table {
    let req = json!({ "config_yaml": STANDARD.encode(yaml) });
    config_from_lifecycle(req.to_string().as_bytes())
        .unwrap()
        .overrides
}

fn model_list(ids: &[&str]) -> Vec<u8> {
    let data: Vec<Value> = ids.iter().map(|id| json!({ "id": id })).collect();
    let body = json!({ "data": data }).to_string();
    json!({ "Kind": "model_list", "Body": STANDARD.encode(body) })
        .to_string()
        .into_bytes()
}

/// `{}` (host keeps its body) or the `data` array the plugin returned.
fn priced(result: &Value) -> Option<Vec<Value>> {
    let body = STANDARD.decode(result.get("Body")?.as_str()?).ok()?;
    let doc: Value = serde_json::from_slice(&body).ok()?;
    doc["data"].as_array().cloned()
}

fn price_of(ids: &[&str], over: &Table, src: &Table, id: &str) -> Option<Value> {
    let result = intercept(&model_list(ids), over, src);
    priced(&result)?
        .into_iter()
        .find(|m| m["id"] == id)?
        .get("pricing")
        .cloned()
}

#[test]
fn opus_5_5_maps_to_the_five_per_token_prices() {
    assert_eq!(
        source()["claude-opus-5-5"],
        json!({
            "prompt": "0.000004",
            "completion": "0.00002",
            "input_cache_read": "0.0000002",
            "input_cache_write": "0.000005",
            "input_cache_write_1h": "0.000008",
        })
    );
}

#[test]
fn dated_id_falls_back_to_undated_id_of_the_same_provider_only() {
    let src = source();
    let none = Table::new();
    // claude-opus-4-5 (anthropic) and gpt-5.5 (openai) exist only undated in the fixture
    let ids = [
        "claude-opus-4-5-20251101",
        "gpt-5.5-20260101",
        "ling-3.1-flash-free-20260101",
        "ling-3.1-flash-free",
    ];
    let result = intercept(&model_list(&ids), &none, &src);
    let data = priced(&result).unwrap();
    assert_eq!(data[0]["pricing"]["prompt"], "0.000005");
    assert_eq!(data[1]["pricing"]["prompt"], "0.000005");
    // ling-3.1-flash-free exists only under opencode: not a source provider
    assert!(data[2].get("pricing").is_none());
    assert!(data[3].get("pricing").is_none());
}

#[test]
fn context_tiers_use_the_base_price() {
    let p = source()["gpt-5.5"].clone();
    // tiers/context_over_200k in the fixture say input 10, output 45, cache_read 1
    assert_eq!(p["prompt"], "0.000005");
    assert_eq!(p["completion"], "0.00003");
    assert_eq!(p["input_cache_read"], "0.0000005");
}

#[test]
fn config_override_beats_source_and_adds_models_the_source_lacks() {
    let src = source();
    let over = overrides(
        "pricing:\n  claude-opus-5-5:\n    prompt: \"0.0001\"\n  my-private-model:\n    prompt: \"0.0002\"\n    completion: \"0.0003\"\n",
    );
    let ids = ["claude-opus-5-5", "claude-opus-4-5", "my-private-model"];
    let data = priced(&intercept(&model_list(&ids), &over, &src)).unwrap();
    assert_eq!(data[0]["pricing"], json!({ "prompt": "0.0001" }));
    assert_eq!(data[1]["pricing"]["prompt"], "0.000005");
    assert_eq!(
        data[2]["pricing"],
        json!({ "prompt": "0.0002", "completion": "0.0003" })
    );
}

#[test]
fn model_without_cost_has_no_pricing() {
    let src = source();
    assert!(!src.contains_key("gpt-image-2"));
    assert_eq!(
        price_of(
            &["gpt-image-2", "gpt-5.5"],
            &Table::new(),
            &src,
            "gpt-image-2"
        ),
        None
    );
}

#[test]
fn bad_source_is_an_error_not_an_empty_table() {
    assert!(table_from_models_dev(b"{ not json").is_err());
    assert!(table_from_models_dev(b"").is_err());
    assert!(fetch("file:///nonexistent/models-dev.json").is_err());
}

fn lifecycle(url: &str) -> Vec<u8> {
    let yaml = format!("pricing_source_url: {url}\n");
    json!({ "config_yaml": STANDARD.encode(yaml) })
        .to_string()
        .into_bytes()
}

fn opus_pricing() -> Option<Value> {
    let (reply, _) = handle(
        "response.intercept_after",
        &model_list(&["claude-opus-5-5"]),
    );
    let reply: Value = serde_json::from_str(&reply).unwrap();
    priced(&reply["result"])?[0].get("pricing").cloned()
}

fn wait_for(what: &str, secs: u64, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

// One test owns the process-wide CONFIG/SOURCE statics and the refresh thread.
// The loop sleeps 60s between checks, so the failed refresh is observed after up to ~60s.
#[test]
fn failed_refresh_keeps_last_table_and_no_table_leaves_models_alone() {
    // no config, no table: the host body is untouched
    assert_eq!(opus_pricing(), None);

    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/models-dev-sample.json"
    );
    let (reply, code) = handle("plugin.register", &lifecycle(&format!("file://{fixture}")));
    assert_eq!(code, 0, "{reply}");
    wait_for("first table", 20, || opus_pricing().is_some());
    let good = opus_pricing().unwrap();
    assert_eq!(good["prompt"], "0.000004");

    // the next refresh reads a FIFO, so the test sees the attempt: it hands over invalid JSON
    let fifo = std::env::temp_dir().join(format!("models-dev-{}.fifo", std::process::id()));
    let _ = std::fs::remove_file(&fifo);
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let (reply, code) = handle(
        "plugin.reconfigure",
        &lifecycle(&format!("file://{}", fifo.display())),
    );
    assert_eq!(code, 0, "{reply}");
    let path = fifo.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::Write;
        let ok = std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .and_then(|mut f| f.write_all(b"{ not json"))
            .is_ok();
        let _ = tx.send(ok);
    });
    let served = rx.recv_timeout(Duration::from_secs(90));
    let _ = std::fs::remove_file(&fifo);
    assert_eq!(served, Ok(true), "refresh never read the new source");

    // the refresh thread parses the bytes, fails, logs and keeps the table
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(opus_pricing(), Some(good));
}
