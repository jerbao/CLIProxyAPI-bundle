use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::catch_unwind;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Once, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(test)]
mod gemini_interval_tests;
#[cfg(test)]
mod price_refresh_tests;
mod pricing;
mod quota;
mod refresh;
mod sweep;
#[cfg(test)]
mod usage_bridge_tests;
mod usage_key;
#[cfg(test)]
mod usage_live_tests;
mod usage_store;

const ABI_VERSION: u32 = 1;

const REGISTRATION: &str = concat!(
    r#"{"ok":true,"result":{"schema_version":1,"metadata":{"Name":"cliproxy-usage-telemetry","Version":""#,
    env!("CARGO_PKG_VERSION"),
    r#"","Author":"jerbao","GitHubRepository":"https://github.com/jerbao/cliproxy-usage-telemetry","Logo":"","ConfigFields":[{"Name":"pricing","Type":"object","Default":null,"EnumValues":null,"Description":"Map of model id to OpenRouter-style USD-per-token price strings (prompt, completion, input_cache_read, input_cache_write, input_cache_write_1h), added as `pricing` to matching /v1/models entries. Overrides the price source per model."},{"Name":"pricing_source_url","Type":"string","Default":"https://models.dev/api.json","EnumValues":null,"Description":"models.dev api.json to read anthropic and openai list prices from (https:// or file://)."},{"Name":"pricing_refresh_hours","Type":"integer","Default":24,"EnumValues":null,"Description":"Hours between price downloads."},{"Name":"quota_refresh_seconds","Type":"integer","Default":300,"EnumValues":null,"Description":"Seconds between quota sweeps of every account (minimum 60). Accounts in use are also updated from each response's rate-limit headers."},{"Name":"gemini_quota_refresh_seconds","Type":"integer","Default":60,"EnumValues":null,"Description":"Seconds between quota sweeps of gemini and antigravity accounts (minimum 60), which send no rate-limit headers."}]},"capabilities":{"usage_plugin":true,"response_interceptor":true,"management_api":true}}}"#
);
const ACK: &str = r#"{"ok":true,"result":{}}"#;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
// the Hermes caller gives the refresh 15 s; answer before that with whatever is newest
const MANUAL_WAIT: Duration = Duration::from_secs(12);

#[repr(C)]
pub struct CliproxyBuffer {
    ptr: *mut u8,
    len: usize,
}

type HostCallFn =
    unsafe extern "C" fn(*mut c_void, *const c_char, *const u8, usize, *mut CliproxyBuffer) -> i32;
type HostFreeFn = unsafe extern "C" fn(*mut c_void, usize);
type PluginCall = unsafe extern "C" fn(*const c_char, *const u8, usize, *mut CliproxyBuffer) -> i32;
type PluginFree = unsafe extern "C" fn(*mut c_void, usize);
type PluginShutdown = unsafe extern "C" fn();

#[repr(C)]
pub struct CliproxyHostApi {
    abi_version: u32,
    host_ctx: *mut c_void,
    call: Option<HostCallFn>,
    free_buffer: Option<HostFreeFn>,
}

#[repr(C)]
pub struct CliproxyPluginApi {
    abi_version: u32,
    call: Option<PluginCall>,
    free_buffer: Option<PluginFree>,
    shutdown: Option<PluginShutdown>,
}

fn error(code: &str, message: &str) -> String {
    json!({"ok": false, "error": {"code": code, "message": message}}).to_string()
}

static CONFIG: RwLock<Option<pricing::Config>> = RwLock::new(None);
// last good table from the price source; kept when a refresh fails
static SOURCE: RwLock<Option<pricing::Table>> = RwLock::new(None);
static REFRESHER: Once = Once::new();

// the host keeps its api block alive for the life of the process (loader_unix.go close())
static HOST: AtomicPtr<CliproxyHostApi> = AtomicPtr::new(ptr::null_mut());
static KEYS: RwLock<Vec<String>> = RwLock::new(Vec::new());
static QUOTA_SECONDS: AtomicU64 = AtomicU64::new(quota::DEFAULT_REFRESH_SECONDS);
static GEMINI_SECONDS: AtomicU64 = AtomicU64::new(quota::DEFAULT_GEMINI_REFRESH_SECONDS);
// whether the last full ([0]) and family ([1]) sweep failed, so its loop retries sooner
static FAILED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];
static QUOTA_LOOP: Once = Once::new();
// snapshot and counters have separate locks and are never held together
static SNAPSHOT: LazyLock<RwLock<Value>> =
    LazyLock::new(|| RwLock::new(quota::sweep_snapshot(Err(String::new()), &now_iso())));
static STORE: LazyLock<Mutex<usage_store::Store>> =
    LazyLock::new(|| Mutex::new(usage_store::Store::new()));
static GATE: Mutex<refresh::Gate> = Mutex::new(refresh::Gate::new());
static SWEPT: Condvar = Condvar::new();
static EPOCH: OnceLock<Instant> = OnceLock::new();

fn now_iso() -> String {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    quota::iso(t.as_secs() as i64, t.subsec_nanos())
}

fn clock() -> Duration {
    EPOCH.get_or_init(Instant::now).elapsed()
}

pub(crate) fn agent(timeout: Duration, quota: bool) -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(Arc::new(
                    rustls::crypto::aws_lc_rs::default_provider(),
                ))
                .build(),
        );
    let config = if quota {
        // same as the sidecar: no proxy, no redirect, status codes read by the caller
        config
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
    } else {
        config
    };
    config.build().into()
}

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    if let Some(path) = url.strip_prefix("file://") {
        return std::fs::read(path).map_err(|e| e.to_string());
    }
    let mut response = agent(Duration::from_secs(60), false)
        .get(url)
        .call()
        .map_err(|e| e.to_string())?;
    response
        .body_mut()
        .with_config()
        .limit(64 << 20)
        .read_to_vec()
        .map_err(|e| e.to_string())
}

/// Downloads prices at start and every `pricing_refresh_hours`, or sooner when the source URL changes.
fn refresh_loop() {
    let mut last: Option<(String, Instant)> = None;
    loop {
        let Some(config) = CONFIG.read().unwrap_or_else(|e| e.into_inner()).clone() else {
            thread::sleep(Duration::from_secs(1));
            continue;
        };
        let due = last.as_ref().is_none_or(|(url, at)| {
            *url != config.source_url
                || at.elapsed() >= Duration::from_secs(config.refresh_hours * 3600)
        });
        if !due {
            thread::sleep(Duration::from_secs(60));
            continue;
        }
        let url = config.source_url;
        match fetch(&url).and_then(|body| pricing::table_from_models_dev(&body)) {
            Ok(table) => {
                eprintln!(
                    "cliproxy-usage-telemetry: prices refreshed from {url}: {} models",
                    table.len()
                );
                *SOURCE.write().unwrap_or_else(|e| e.into_inner()) = Some(table);
            }
            Err(e) => eprintln!(
                "cliproxy-usage-telemetry: price refresh from {url} failed, keeping previous prices: {e}"
            ),
        }
        last = Some((url, Instant::now()));
    }
}

/// Calls the host and returns the envelope's `result`.
fn host_call(method: &str, request: &Value) -> Result<Value, String> {
    let host = HOST.load(Ordering::Acquire);
    if host.is_null() {
        return Err("no host api".to_owned());
    }
    let host = unsafe { &*host };
    let call = host.call.ok_or("host api has no call")?;
    let name = CString::new(method).map_err(|e| e.to_string())?;
    let body = request.to_string();
    let mut out = CliproxyBuffer {
        ptr: ptr::null_mut(),
        len: 0,
    };
    let rc = unsafe {
        call(
            host.host_ctx,
            name.as_ptr(),
            body.as_ptr(),
            body.len(),
            &mut out,
        )
    };
    let raw = if out.ptr.is_null() {
        vec![]
    } else {
        let raw = unsafe { std::slice::from_raw_parts(out.ptr, out.len) }.to_vec();
        if let Some(free) = host.free_buffer {
            unsafe { free(out.ptr as *mut c_void, out.len) };
        }
        raw
    };
    if rc != 0 {
        return Err(format!("{method} returned {rc}"));
    }
    let envelope: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    if envelope["ok"] != true {
        let message = envelope["error"]["message"].as_str().unwrap_or("no detail");
        return Err(format!("{method} failed: {message}"));
    }
    Ok(envelope.get("result").cloned().unwrap_or(json!({})))
}

fn host_warn(message: &str) {
    if host_call("host.log", &json!({"level": "warn", "message": message})).is_err() {
        eprintln!("cliproxy-usage-telemetry: {message}");
    }
}

/// Starts a sweep unless one runs or, for a manual request, one just ended; the sweep itself runs on its own thread.
fn trigger_sweep(family: Option<&'static str>, scheduled: bool) -> refresh::Begin {
    let mut gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let begin = if scheduled {
        gate.begin_scheduled()
    } else {
        gate.begin(clock())
    };
    drop(gate);
    if begin == refresh::Begin::Start {
        let spawned = thread::Builder::new()
            .name("cliproxy-quota-sweep".to_owned())
            .spawn(move || {
                let rows = catch_unwind(|| {
                    let agent = agent(PROBE_TIMEOUT, true);
                    let rows = match family {
                        Some(family) => sweep::sweep_family(&host_call, &agent, family),
                        None => sweep::sweep(&host_call, &agent),
                    };
                    if let Err(e) = &rows {
                        // inventory errors come from the host and name no credential
                        host_warn(&format!("quota sweep failed: {e}"));
                    }
                    rows
                })
                .unwrap_or_else(|_| Err(String::new()));
                FAILED[usize::from(family.is_some())]
                    .store(sweep::retry(family.is_none(), &rows), Ordering::Relaxed);
                {
                    let mut snapshot = SNAPSHOT.write().unwrap_or_else(|e| e.into_inner());
                    match (family, rows) {
                        (None, rows) => *snapshot = quota::sweep_snapshot(rows, &now_iso()),
                        // a family sweep refreshes its own accounts only, over a snapshot the last full sweep filled
                        (Some(family), Ok(rows)) => {
                            quota::apply_family(&mut snapshot, family, rows);
                        }
                        (Some(_), Err(_)) => {}
                    }
                }
                finish_sweep();
            });
        if spawned.is_err() {
            finish_sweep();
        }
    }
    begin
}

fn finish_sweep() {
    GATE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .finish(clock());
    SWEPT.notify_all();
}

/// Waits for the running sweep, at most `limit`; returns at once when none runs.
fn wait_sweep(limit: Option<Duration>) {
    let gate = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let running = |g: &mut refresh::Gate| g.running();
    match limit {
        Some(limit) => drop(SWEPT.wait_timeout_while(gate, limit, running)),
        None => drop(SWEPT.wait_while(gate, running)),
    }
}

/// A sweep every `seconds`, measured from the start of the previous one; a long sweep is followed
/// by the next one right after it ends, never overlapping it. A failed sweep (the host has no auth inventory yet
/// right after start) is retried after 5 s, doubling up to the interval.
fn sweep_loop(seconds: &'static AtomicU64, family: Option<&'static str>) {
    let mut retry = Duration::from_secs(5);
    loop {
        let started = Instant::now();
        // the other loop's sweep covers other accounts, so wait it out and run ours
        while trigger_sweep(family, true) == refresh::Begin::Join {
            wait_sweep(None);
        }
        wait_sweep(None);
        let every = Duration::from_secs(seconds.load(Ordering::Relaxed));
        let failed = FAILED[usize::from(family.is_some())].load(Ordering::Relaxed);
        let wait = if failed { retry.min(every) } else { every };
        retry = if failed {
            (retry * 2).min(every)
        } else {
            Duration::from_secs(5)
        };
        thread::sleep(wait.saturating_sub(started.elapsed()));
    }
}

fn usage_body() -> Value {
    let mut body = SNAPSHOT.read().unwrap_or_else(|e| e.into_inner()).clone();
    let store = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let usage: Map<String, Value> = store
        .iter()
        .filter_map(|(key, c)| {
            let family = quota::family_of(&c.provider)?;
            Some((
                quota::account_id(family, key),
                json!({"requests": c.requests, "failed": c.failed,
                       "input_tokens": c.input_tokens, "output_tokens": c.output_tokens,
                       "reasoning_tokens": c.reasoning_tokens, "cached_tokens": c.cached_tokens,
                       "last_request_at": c.last_request_at}),
            ))
        })
        .collect();
    body["usage"] = Value::Object(usage);
    body
}

fn http(status: u16, body: &Value) -> String {
    let result = json!({
        "StatusCode": status,
        "Headers": {"Content-Type": ["application/json"], "Cache-Control": ["no-store"]},
        "Body": STANDARD.encode(body.to_string()),
    });
    format!(r#"{{"ok":true,"result":{result}}}"#)
}

fn serve(payload: &[u8]) -> String {
    let request: Value = serde_json::from_slice(payload).unwrap_or_default();
    let keys = KEYS.read().unwrap_or_else(|e| e.into_inner()).clone();
    if !usage_key::authorize(&request["Headers"], &keys) {
        return http(401, &json!({"error": "unauthorized"}));
    }
    let path = request["Path"].as_str().unwrap_or("");
    // shortcut: a refresh that lands on a running gemini sweep joins it, so claude and codex rows can be quota_refresh_seconds old; wait for that sweep and then run a full one if Hermes complains
    if path.ends_with("/usage/refresh") {
        if trigger_sweep(None, false) != refresh::Begin::Fresh {
            wait_sweep(Some(MANUAL_WAIT));
        }
    } else if !path.ends_with("/usage") {
        return http(404, &json!({"error": "not found"}));
    }
    http(200, &usage_body())
}

fn lifecycle(payload: &[u8]) -> Result<(), String> {
    let config = pricing::config_from_lifecycle(payload)?;
    let seconds = quota::refresh_seconds(payload)?;
    let gemini_seconds = quota::gemini_refresh_seconds(payload)?;
    *CONFIG.write().unwrap_or_else(|e| e.into_inner()) = Some(config);
    QUOTA_SECONDS.store(seconds, Ordering::Relaxed);
    GEMINI_SECONDS.store(gemini_seconds, Ordering::Relaxed);
    let keys = usage_key::parse_keys(std::env::var(usage_key::ENV).ok().as_deref());
    let enabled = !keys.is_empty();
    *KEYS.write().unwrap_or_else(|e| e.into_inner()) = keys;
    REFRESHER.call_once(|| {
        // never on the request path: the first table arrives a few seconds after start
        let _ = thread::Builder::new()
            .name("cliproxy-prices".to_owned())
            .spawn(|| {
                let _ = catch_unwind(refresh_loop);
            });
    });
    if enabled {
        QUOTA_LOOP.call_once(|| {
            // gemini and antigravity send no quota header, so their accounts are read on their own interval
            for (name, seconds, family) in [
                ("cliproxy-quota", &QUOTA_SECONDS, None),
                ("cliproxy-quota-gemini", &GEMINI_SECONDS, Some("gemini")),
            ] {
                let _ = thread::Builder::new().name(name.to_owned()).spawn(move || {
                    let _ = catch_unwind(|| sweep_loop(seconds, family));
                });
            }
        });
    }
    Ok(())
}

fn handle(method: &str, payload: &[u8]) -> (String, i32) {
    match method {
        "plugin.register" | "plugin.reconfigure" => match lifecycle(payload) {
            Ok(()) => (REGISTRATION.to_owned(), 0),
            Err(e) => (error("invalid_config", &e), 1),
        },
        "management.register" => {
            let keys = KEYS.read().unwrap_or_else(|e| e.into_inner()).clone();
            if keys.is_empty() {
                // the host calls this on every route rebuild; one warning is enough
                static WARNED: Once = Once::new();
                WARNED.call_once(|| {
                    host_warn("CLIPROXY_USAGE_KEYS is not set, the usage route is not registered")
                });
            }
            let mut result = usage_key::register_resources(&keys);
            if let Some(resources) = result["resources"].as_array_mut()
                && !resources.is_empty()
            {
                resources.push(usage_key::refresh_resource());
            }
            (format!(r#"{{"ok":true,"result":{result}}}"#), 0)
        }
        "management.handle" => (serve(payload), 0),
        "response.intercept_after" => {
            let config = CONFIG.read().unwrap_or_else(|e| e.into_inner());
            let source = SOURCE.read().unwrap_or_else(|e| e.into_inner());
            let empty = pricing::Table::new();
            let result = match config.as_ref() {
                Some(config) => pricing::intercept(
                    payload,
                    &config.overrides,
                    source.as_ref().unwrap_or(&empty),
                ),
                None => json!({}),
            };
            (format!(r#"{{"ok":true,"result":{result}}}"#), 0)
        }
        "usage.handle" => {
            let counted = STORE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .record(payload);
            match counted {
                Ok(_) => {
                    // the record already parsed, so this only fails on a malformed snapshot: the sweep replaces it
                    let _ = quota::apply_record(
                        &mut SNAPSHOT.write().unwrap_or_else(|e| e.into_inner()),
                        payload,
                    );
                    (ACK.to_owned(), 0)
                }
                Err(e) => (error("invalid_record", &e), 1),
            }
        }
        _ => (error("unknown_method", "unknown method"), 1),
    }
}

/// # Safety
/// `host` must be null or point to a `CliproxyHostApi` that lives as long as the process;
/// `plugin` must be null or point to a writable `CliproxyPluginApi`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cliproxy_plugin_init(
    host: *const CliproxyHostApi,
    plugin: *mut CliproxyPluginApi,
) -> i32 {
    if plugin.is_null() {
        return 1;
    }
    if !host.is_null() {
        HOST.store(host as *mut CliproxyHostApi, Ordering::Release);
    }
    unsafe {
        (*plugin).abi_version = ABI_VERSION;
        (*plugin).call = Some(plugin_call);
        (*plugin).free_buffer = Some(plugin_free);
        (*plugin).shutdown = Some(plugin_shutdown);
    }
    0
}

unsafe extern "C" fn plugin_call(
    method: *const c_char,
    request: *const u8,
    len: usize,
    response: *mut CliproxyBuffer,
) -> i32 {
    // a panic unwinding into the host would abort the proxy process
    let outcome = catch_unwind(|| {
        if method.is_null() {
            return (error("invalid_method", "method is required"), 1);
        }
        let Ok(method) = (unsafe { CStr::from_ptr(method) }).to_str() else {
            return (error("invalid_method", "method is not utf-8"), 1);
        };
        let payload = if request.is_null() || len == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(request, len) }
        };
        handle(method, payload)
    });
    let (text, code) = outcome.unwrap_or_else(|_| (error("plugin_panic", "plugin panicked"), 1));
    unsafe { write_response(response, &text) };
    code
}

unsafe extern "C" fn plugin_free(ptr: *mut c_void, len: usize) {
    if !ptr.is_null() {
        drop(unsafe { Box::from_raw(ptr::slice_from_raw_parts_mut(ptr as *mut u8, len)) });
    }
}

unsafe extern "C" fn plugin_shutdown() {}

unsafe fn write_response(response: *mut CliproxyBuffer, text: &str) {
    if response.is_null() {
        return;
    }
    // a boxed slice has capacity == len, which plugin_free relies on to rebuild it
    let bytes: Box<[u8]> = text.as_bytes().into();
    let len = bytes.len();
    unsafe {
        (*response).ptr = Box::into_raw(bytes) as *mut u8;
        (*response).len = len;
    }
}
