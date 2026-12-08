use std::ffi::{CStr, c_char, c_void};
use std::panic::catch_unwind;
use std::ptr;
use std::sync::RwLock;

mod pricing;

const ABI_VERSION: u32 = 1;

const REGISTRATION: &str = concat!(
    r#"{"ok":true,"result":{"schema_version":1,"metadata":{"Name":"cliproxy-usage-telemetry","Version":""#,
    env!("CARGO_PKG_VERSION"),
    r#"","Author":"jerbao","GitHubRepository":"https://github.com/jerbao/cliproxy-usage-telemetry","Logo":"","ConfigFields":[{"Name":"pricing","Type":"object","Default":null,"EnumValues":null,"Description":"Map of model id to OpenRouter-style USD-per-token price strings (prompt, completion, input_cache_read, input_cache_write, input_cache_write_1h), added as `pricing` to matching /v1/models entries."}]},"capabilities":{"usage_plugin":true,"response_interceptor":true}}}"#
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

static PRICING: RwLock<Option<pricing::Table>> = RwLock::new(None);

fn handle(method: &str, payload: &[u8]) -> (String, i32) {
    match method {
        "plugin.register" | "plugin.reconfigure" => match pricing::table_from_lifecycle(payload) {
            Ok(table) => {
                *PRICING.write().unwrap_or_else(|e| e.into_inner()) = Some(table);
                (REGISTRATION.to_owned(), 0)
            }
            Err(e) => (error("invalid_config", &e), 1),
        },
        "response.intercept_after" => {
            let table = PRICING.read().unwrap_or_else(|e| e.into_inner());
            let result = match table.as_ref() {
                Some(table) => pricing::intercept(payload, table),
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
