use std::ffi::{CStr, c_char, c_void};
use std::panic::catch_unwind;
use std::ptr;
use std::sync::{Arc, Once, RwLock};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(test)]
mod price_refresh_tests;
mod pricing;

const ABI_VERSION: u32 = 1;

const REGISTRATION: &str = concat!(
    r#"{"ok":true,"result":{"schema_version":1,"metadata":{"Name":"cliproxy-usage-telemetry","Version":""#,
    env!("CARGO_PKG_VERSION"),
    r#"","Author":"jerbao","GitHubRepository":"https://github.com/jerbao/cliproxy-usage-telemetry","Logo":"","ConfigFields":[{"Name":"pricing","Type":"object","Default":null,"EnumValues":null,"Description":"Map of model id to OpenRouter-style USD-per-token price strings (prompt, completion, input_cache_read, input_cache_write, input_cache_write_1h), added as `pricing` to matching /v1/models entries. Overrides the price source per model."},{"Name":"pricing_source_url","Type":"string","Default":"https://models.dev/api.json","EnumValues":null,"Description":"models.dev api.json to read anthropic and openai list prices from (https:// or file://)."},{"Name":"pricing_refresh_hours","Type":"integer","Default":24,"EnumValues":null,"Description":"Hours between price downloads."}]},"capabilities":{"usage_plugin":true,"response_interceptor":true}}}"#
);
const ACK: &str = r#"{"ok":true,"result":{}}"#;

#[repr(C)]
pub struct CliproxyBuffer {
    ptr: *mut u8,
    len: usize,
}

type PluginCall = unsafe extern "C" fn(*const c_char, *const u8, usize, *mut CliproxyBuffer) -> i32;
type PluginFree = unsafe extern "C" fn(*mut c_void, usize);
type PluginShutdown = unsafe extern "C" fn();

#[repr(C)]
pub struct CliproxyPluginApi {
    abi_version: u32,
    call: Option<PluginCall>,
    free_buffer: Option<PluginFree>,
    shutdown: Option<PluginShutdown>,
}

fn error(code: &str, message: &str) -> String {
    serde_json::json!({"ok": false, "error": {"code": code, "message": message}}).to_string()
}

static CONFIG: RwLock<Option<pricing::Config>> = RwLock::new(None);
// last good table from the price source; kept when a refresh fails
static SOURCE: RwLock<Option<pricing::Table>> = RwLock::new(None);
static REFRESHER: Once = Once::new();

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    if let Some(path) = url.strip_prefix("file://") {
        return std::fs::read(path).map_err(|e| e.to_string());
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        // ring instead of aws-lc-rs: aws-lc needs cmake and, built on a newer host, glibc 2.38 symbols the proxy image lacks.
        // Post-quantum key exchange (the deprecation reason) does not matter for reading public prices.
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(Arc::new(
                    #[allow(deprecated)]
                    rustls::crypto::ring::default_provider(),
                ))
                .build(),
        )
        .build()
        .into();
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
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

fn handle(method: &str, payload: &[u8]) -> (String, i32) {
    match method {
        "plugin.register" | "plugin.reconfigure" => match pricing::config_from_lifecycle(payload) {
            Ok(config) => {
                *CONFIG.write().unwrap_or_else(|e| e.into_inner()) = Some(config);
                REFRESHER.call_once(|| {
                    // never on the request path: the first table arrives a few seconds after start
                    let _ = thread::Builder::new()
                        .name("cliproxy-prices".to_owned())
                        .spawn(|| {
                            let _ = catch_unwind(refresh_loop);
                        });
                });
                (REGISTRATION.to_owned(), 0)
            }
            Err(e) => (error("invalid_config", &e), 1),
        },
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
                None => serde_json::json!({}),
            };
            (format!(r#"{{"ok":true,"result":{result}}}"#), 0)
        }
        // shortcut: acknowledges and discards the record; storage is out of scope until the telemetry store is designed
        "usage.handle" => (ACK.to_owned(), 0),
        _ => (error("unknown_method", "unknown method"), 1),
    }
}

/// # Safety
/// `plugin` must be null or point to a writable `CliproxyPluginApi`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cliproxy_plugin_init(
    _host: *const c_void,
    plugin: *mut CliproxyPluginApi,
) -> i32 {
    if plugin.is_null() {
        return 1;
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
