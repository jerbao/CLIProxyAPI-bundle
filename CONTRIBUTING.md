# Contributing

This file is the working brief for anyone, human or agent, who continues this project.

## Scope

A native CLIProxyAPI usage plugin in Rust. It runs inside the proxy process; it is not a Hermes plugin.

Out of scope until the owner decides otherwise:

- the telemetry store (database choice, schema, retention);
- joining proxy records with Hermes turns;
- cost calculation.

These belong to a later phase. Do not design or implement them here without an explicit decision.

## Host contract (verified against CLIProxyAPI v8.0.79 source)

- **Loading.** The host scans `<plugins.dir>/<goos>/<goarch>/`, then `<plugins.dir>/`. The file name is `<id>-v<version>.so`, and the version must not start with `v` (`internal/pluginhost/platform.go`). It is enabled by `plugins.enabled: true`, which defaults to `false`, plus `plugins.configs.<id>.enabled: true`.
- **ABI.** `cliproxy_plugin_init(host, plugin)` fills `abi_version = 1` and the `call`, `free_buffer` and `shutdown` function pointers. Requests and responses are JSON bytes, and the host frees each response through `free_buffer`.
- **Methods.**
  - `plugin.register` and `plugin.reconfigure` return metadata with `capabilities.usage_plugin: true`.
  - `usage.handle` receives one `pluginapi.UsageRecord` as JSON and returns `{"ok":true,"result":{}}`.
  - Any error envelope is `{"ok":false,"error":{"code":"...","message":"..."}}`.
- **The record.** It is `sdk/pluginapi` `type UsageRecord`. The fields have no `json` tags, so the JSON keys are the Go field names (`"TraceID"`, `"Latency"`). `time.Duration` is an integer number of nanoseconds, and `time.Time` is RFC 3339.
  - Identity: `RequestID`, `TraceID`, `SelectionID`, `SessionID`, `ParentSessionID`, `Source`.
  - Route: `Provider`, `BaseURL`, `ExecutorType`, `Model`, `Alias`, `ResponseModel`, `AuthID`, `AuthIndex`, `AuthType`.
  - Client: `APIKey`, `IsNativeKey`, `AccessProvider`.
  - Request: `ReasoningEffort`, `ServiceTier`, `EffectiveServiceTier`, `ResponseServiceTier`, `Generate`, `Stream`.
  - Timing: `RequestedAt`, `Latency`, `TTFT`.
  - Failure: `Failed`, `Failure{StatusCode, Body}`.
  - Tokens: `Detail{InputTokens, OutputTokens, ReasoningTokens, CachedTokens, CacheReadTokens, CacheCreationTokens, TotalTokens}`, plus optional fields that may be `null`: `CacheCreation5mTokens`, `CacheCreation1hTokens`, and per-modality counts.
  - `ResponseHeaders`.
- **Retries.** An error returned from `usage.handle` makes the host retry delivery (`internal/pluginhost/usage.go`), so the same record can arrive more than once. Any storage must be idempotent on `RequestID`.
- **Panics.** The host fuses a plugin that panics (`fusePlugin`). This crate also wraps `plugin_call` in `catch_unwind`, because an unwind across `extern "C"` aborts the proxy.

## Rules

- **English only:** code, comments, docs, commit messages.
- **Never store secrets or content.**
  - `APIKey`: never store it raw; at most a hash.
  - `ResponseHeaders`: store only an explicit allowlist.
  - `Failure.Body`: may contain prompt text, so truncate it.
- **Never block the model call.** `usage.handle` must return quickly. If storage is unavailable, return an error so the host retries. Never drop a record silently.
- **No new dependency** where the standard library is enough. JSON parsing will need one crate (`serde_json`); choose deliberately.
- **Keep the FFI layer thin.** Decoding and storage logic go in plain Rust functions with `cargo test` unit tests, not inside `extern "C"` code.
- **Commits:** Conventional Commits.
- **Target version:** keep the target CLIProxyAPI version in `README.md` and `scripts/smoke.sh` in sync. The latest upstream release is newer than v8.0.79; re-verify the contract above before bumping.

## Verification before any change is called done

```bash
cargo fmt --check
cargo clippy --release -- -D warnings
make build
python3 scripts/abi_check.py bin/cliproxy-usage-telemetry-v0.1.0.so
scripts/smoke.sh
```

`scripts/smoke.sh` needs Docker, and it pulls `eceasy/cli-proxy-api:v8.0.79` unless `CPA_IMAGE` is set.

## Open questions

1. **Whether the image is faithful.** It is unknown whether `eceasy/cli-proxy-api:v8.0.79` is a faithful build of `router-for-me/CLIProxyAPI` at that tag. The plugin loads in it, but the contract above was read from the upstream source.
2. **`SessionID`.** Where the proxy takes it from, and whether a client can set it.
3. **Production deployment.** How the `.so` reaches the production pod: an init container, a volume, or a custom image.
4. **Overlap with an existing sidecar.** The production deployment runs a private `quota` sidecar next to the proxy. Its overlap with this plugin has not been checked.
5. **Full end-to-end check.** `usage.handle` has been exercised only through `scripts/abi_check.py`. A run that sends a real model call through the proxy and observes the record is still missing.
