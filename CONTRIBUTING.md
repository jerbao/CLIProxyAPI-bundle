# Contributing

This file is the working brief for anyone, human or agent, who continues this project.

## Scope

A native CLIProxyAPI usage plugin in Rust. It runs inside the proxy process; it is not a Hermes plugin.

Out of scope until the owner decides otherwise:

- the telemetry store (database choice, schema, retention);
- joining proxy records with Hermes turns;
- cost calculation (publishing list prices on `/v1/models` for clients is in scope; computing spend is not).

These belong to a later phase. Do not design or implement them here without an explicit decision.

## Host contract (verified against CLIProxyAPI v8.1.17 source)

- **Loading.** The host scans `<plugins.dir>/<goos>/<goarch>/`, then `<plugins.dir>/`. The file name is `<id>-v<version>.so`, and the version must not start with `v` (`internal/pluginhost/platform.go`). It is enabled by `plugins.enabled: true`, which defaults to `false`, plus `plugins.configs.<id>.enabled: true`.
- **ABI.** `cliproxy_plugin_init(host, plugin)` fills `abi_version = 1` and the `call`, `free_buffer` and `shutdown` function pointers. Requests and responses are JSON bytes, and the host frees each response through `free_buffer`.
- **Methods.**
  - `plugin.register` and `plugin.reconfigure` return metadata with `capabilities.usage_plugin: true` and `capabilities.response_interceptor: true`. The response carries `schema_version`; the host refuses a plugin whose value is above its own (`pluginabi.SchemaVersion`, 10 in v8.0.79, 12 in v8.1.17 and v8.1.18). This plugin reports 1, which every host version accepts.
    - The request is `rpcLifecycleRequest` (`internal/pluginhost/rpc_schema.go`): `{"config_yaml": <base64>, "schema_version": N, "multi_auth_providers": bool}`. `config_yaml` is a Go `[]byte`, so it arrives base64-encoded; it holds the whole `plugins.configs.<id>` subtree as YAML, with `enabled` and `priority` added by the host. The plugin reads `pricing` from it; an invalid `pricing` makes registration fail with `invalid_config`.
  - `usage.handle` receives one `pluginapi.UsageRecord` as JSON and returns `{"ok":true,"result":{}}`. The plugin counts it per account (idempotent on the last 4096 `RequestID`s) and updates that account's quota windows from the claude/codex rate-limit headers; a record that is not JSON returns `invalid_record` so the host retries.
  - `management.register` / `management.handle` (capability `management_api`): with `CLIPROXY_USAGE_KEYS` set the plugin declares the resource routes `/usage` and `/usage/refresh` (no `Handler` key, the host fills it). Requests arrive as `ManagementRequest` with Go field names (`Method`, `Path`, `Headers`, `Query`); the answer is `{"StatusCode", "Headers", "Body": <base64>}`. Resource routes are not management-authenticated, so the plugin checks the Bearer key itself.
  - Host callbacks (`host.auth.list`, `host.auth.get`, `host.log`) go through the `CliproxyHostApi` pointer received in `cliproxy_plugin_init`; the host keeps it alive for the life of the process and accepts calls from plugin threads.
  - `response.intercept_after` (`pluginabi.MethodResponseInterceptAfter`, same name in v8.0.79 and v8.1.18) is sent only when `capabilities.response_interceptor` is true. The request is `rpcResponseInterceptRequest`, which embeds `pluginapi.ResponseInterceptRequest` without `json` tags, plus `host_callback_id`. Keys: `Kind`, `RequestID`, `SourceFormat`, `Model`, `RequestedModel`, `Stream`, `RequestHeaders`, `ResponseHeaders`, `OriginalRequest`, `RequestBody`, `Body`, `StatusCode`, `Metadata`, `host_callback_id`. `Kind` is `"model_list"`, `"execution"` or `"count_tokens"` (empty on older hosts). `Body` is base64 (Go `[]byte`).
    - The result is `pluginapi.ResponseInterceptResponse`: `{"Headers": {...}, "Body": <base64>, "ClearHeaders": [...]}`. The host replaces the body only when `Body` is non-empty, so `{}` keeps it. An error envelope or a panic also keeps the body (`callResponseInterceptor`), but a panic fuses the plugin.
    - `model_list` covers `GET /v1/models` (and model detail) in both formats: the handler builds the OpenAI list (`{"object":"list","data":[...]}`) or the Claude list (`{"data":[...],"has_more":...}`) and passes the same `Kind` either way (`sdk/api/handlers/handlers_interceptors.go`).
    - This plugin adds a `pricing` object to every `data[]` item that has none yet, and returns `{}` for every other case (other `Kind`, no price, undecodable body). The price comes from, in order: the `pricing` table in the config (override), the price source by exact id, the price source by the id without a `-YYYYMMDD` suffix.
    - The price source is a models.dev `api.json` (`pricing_source_url`, default `https://models.dev/api.json`; `file://` also works and the smoke uses it). Only the first-party `anthropic` and `openai` providers are read. A thread started at registration downloads it at start and every `pricing_refresh_hours` (default 24), never on the request path; a failed download or parse keeps the previous table and is logged to stderr. Until the first download only the overrides apply. Conversion: USD per 1M to USD per token; `input_cache_write_1h` = 2x `input`; context `tiers` are ignored (base price). Models without `cost` (image models) get no price. Hermes reads `pricing` from `{base_url}/models` for custom endpoints (OpenRouter shape: USD per token as strings, keys `prompt`, `completion`, `input_cache_read`, `input_cache_write`, `input_cache_write_1h`).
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
  - New since v8.0.79: `Detail.Measurements`, an optional `*[]UsageMeasurement{Name, Value *float64, Unit}` with the JSON key `measurements`. It is not read yet; no other `UsageRecord` field changed between the two tags.
- **Retries.** An error returned from `usage.handle` makes the host retry delivery (`internal/pluginhost/usage.go`), so the same record can arrive more than once. Any storage must be idempotent on `RequestID`.
- **Panics.** The host fuses a plugin that panics (`fusePlugin`). This crate also wraps `plugin_call` in `catch_unwind`, because an unwind across `extern "C"` aborts the proxy.

## Rules

- **English only:** code, comments, docs, commit messages.
- **Never store secrets or content.**
  - `APIKey`: never store it raw; at most a hash.
  - `ResponseHeaders`: store only an explicit allowlist.
  - `Failure.Body`: may contain prompt text, so truncate it.
- **Never block the model call.** `usage.handle` must return quickly. If storage is unavailable, return an error so the host retries. Never drop a record silently.
- **No new dependency** where the standard library is enough. JSON, base64 and YAML use `serde_json`, `base64` and `serde_norway`: the host sends `[]byte` fields as base64 and the plugin config as YAML.
  - `serde_json` `preserve_order` (pulls `indexmap` and `foldhash`): the rewritten `/v1/models` body keeps the proxy's key order, with `pricing` appended, so clients that compare bytes or key order see the same body.
  - `ureq` + `rustls` (aws-lc-rs provider): the std has no HTTPS client, and prices are downloaded from `https://models.dev/api.json`. Blocking, no tokio. Build the plugin in the Dockerfile's bookworm stage: aws-lc compiled on a newer host links glibc symbols the proxy image (glibc 2.36) lacks.
- **Keep the FFI layer thin.** Decoding and storage logic go in plain Rust functions with `cargo test` unit tests, not inside `extern "C"` code.
- **Commits:** Conventional Commits.
- **Target version:** keep the target CLIProxyAPI version in `README.md` and `scripts/smoke.sh` in sync. Before bumping, re-read `internal/pluginhost`, `sdk/pluginabi` and `sdk/pluginapi` `UsageRecord` at the new tag and update the contract above. `scripts/smoke.sh` and the Dockerfile read the tag from `CPA_TAG`/`CPA_IMAGE`, so the release workflow tests any tag without a file change.

## Verification before any change is called done

```bash
cargo fmt --check
cargo clippy --release -- -D warnings
make build
python3 scripts/abi_check.py bin/cliproxy-usage-telemetry-v0.2.0.so
scripts/smoke.sh
```

`scripts/smoke.sh` needs a Docker daemon, and it pulls `eceasy/cli-proxy-api:v8.1.17` unless `CPA_IMAGE` is set. It also fails when the proxy reports a version other than the image tag (`CPA_VERSION` overrides it).

## Release workflow

`.github/workflows/release.yml` builds `eceasy/cli-proxy-api:<tag>` plus the `.so` and pushes `<tag>-p<plugin version>` (and `latest` for the newest upstream release) to `ghcr.io/jerbao/cliproxy-bundle` and `harbor.jerb.net/apps/cliproxy-bundle` (robot `robot$github-ci`, secrets `HARBOR_USERNAME` and `HARBOR_PASSWORD`).

- It runs on the self-hosted runner `cliproxy-bundle-ci` for `push` to `main`, a daily `schedule` and `workflow_dispatch`. Never add `pull_request` or `pull_request_target`: the repository is public and the runner sits inside the cluster.
- **The runner has no Docker daemon, so the smoke runs inside BuildKit.** The `Dockerfile` has a `smoke` stage that starts the proxy with the plugin enabled and runs `scripts/check_log.sh` on its log (reported version equals the base tag, plugin registered), then `scripts/check_models.sh` over loopback. The default target mounts a file from that stage, so a failing smoke means no image is produced and nothing is pushed. `make build` and `abi_check.py` are earlier stages of the same Dockerfile. No privilege is needed; the cost is that the proxy runs as root in a BuildKit sandbox without published ports; loopback HTTP inside the stage works. The cluster BuildKit runs with `--oci-worker-no-process-sandbox`, so a background process outlives its step and keeps its port: the stage picks a random port, fails if its own proxy has exited, and kills it at the end.
- `scripts/smoke.sh` (Docker) and the `smoke` stage share `scripts/smoke-config.yaml`, `scripts/check_log.sh`, `scripts/check_models.sh` and `scripts/check_usage.sh`. Change them together. Both run the proxy with `CLIPROXY_USAGE_KEYS=smoke-usage-key`, and `check_usage.sh` requires 401 without the key on both usage routes, then 200 with schema 1 and the three families. `check_models.sh` uses bash `/dev/tcp` (the image has no curl) to GET `/v1/models` in the OpenAI and the Claude format and requires `pricing` on `claude-opus-5-5`, priced from `tests/fixtures/models-dev-sample.json` (a real cut of models.dev, not from the overrides), which the config lists through a never-called `openai-compatibility` upstream.
- Run it by hand: `gh workflow run release.yml -f tag=v8.1.17`.
- **macOS and Windows.** The `native` job builds the plugin on `macos-15-intel`, `macos-latest`, `windows-latest` and `windows-11-arm` (GitHub-hosted, free while the repository is public), downloads the upstream release binary for that OS and runs `scripts/smoke_native.sh`: the same config and the same `check_*.sh` as the image smoke, with relative paths and an empty `auths` directory. The `publish` job attaches the four archives to the GitHub release `<tag>-p<plugin version>`; the `tags` job skips `native` when that release exists. `release` (image) and `publish` run only on `main`, so `gh workflow run release.yml --ref <branch>` tests the four platforms without publishing anything.

## Open questions

1. **Whether the image is faithful.** Partly checked: `eceasy/cli-proxy-api:v8.1.17` reports `Commit: b2e9927`, the commit of the upstream tag `v8.1.17`. The image contents were not compared with a build of that source.
2. **`SessionID`.** Where the proxy takes it from, and whether a client can set it.
3. **Production deployment.** Decided: a combined image (`ghcr.io/jerbao/cliproxy-bundle`), see `docs/superpowers/specs/2026-12-06-auto-update-design.md`.
4. **Overlap with an existing sidecar.** The production deployment runs a private `quota` sidecar next to the proxy. Its overlap with this plugin has not been checked.
5. **Full end-to-end check.** `usage.handle` has been exercised only through `scripts/abi_check.py`. A run that sends a real model call through the proxy and observes the record is still missing.
