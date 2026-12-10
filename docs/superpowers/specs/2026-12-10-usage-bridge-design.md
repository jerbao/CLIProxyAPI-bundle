# Usage bridge: the Rust plugin publishes the read, Hermes reads it

Status: approved by the owner on 2026-12-09 (Kanban `cliproxyapi-bundle` t_5838663a, decision card t_00f2a265). No code in this change.

Repository: `jerbao/CLIProxyAPI-bundle`. The plugin id, the library name and the `plugins.configs` key stay `cliproxy-usage-telemetry`.

## Goal

1. The `quota` container (Hermes image) leaves the proxy pod.
2. The Hermes quota provider `cli_proxy` and the native model picker read the same numbers from the Rust plugin instead of the sidecar.
3. The proxy pod no longer restarts when the Hermes image changes.
4. Nothing that reaches the proxy port without the usage key can read the usage.
5. The bridge does not depend on Kubernetes: it works wherever the proxy loads native plugins (Linux, macOS, Windows; binary or Docker). Kubernetes is one deploy among them.

## Owner's decisions (2026-12-09)

- Option A: the Rust plugin keeps usage per account and publishes the read; the Hermes provider reads it; login through Hermes stays out; authentication is a shared key of its own, not the management key.
- D1: publish `claude`, `codex` **and** `gemini`.
- D2: in the Kubernetes deploy, the management key reaches the proxy through `MANAGEMENT_PASSWORD` instead of the init container that runs the Hermes image. The owner accepts that management then accepts remote clients that hold the key.
- The project must not depend on Kubernetes.

## Measured facts this design relies on (2026-12-09/10)

Host contract, read from the CLIProxyAPI v8.1.19 source in `/home/nyra/mesh-worktrees/bancada/cpa-src/cpa`:

- **Resource routes are unauthenticated and GET only.** `internal/api/server_management.go:295-311` dispatches `/v0/resource/plugins/...` to `pluginHost.ServeResourceHTTP` without the management middleware; `internal/pluginhost/management.go:296-338` matches one exact path, passes `Headers` and `Query`, and returns the plugin's status, headers and body.
- **A plugin declares them itself.** `management.register` returns `{"routes":[],"resources":[{"Path":"/usage","Menu":"","Description":"..."}]}` (`internal/pluginhost/management.go:103-119`, `:170-226`; the Rust example is `examples/plugin/host-callback/rust/src/lib.rs`). Paths with `:`, `*` or `..` are rejected, so there are no path parameters. The host fills the handler in (`internal/pluginhost/rpc_client.go:989-1007`), so the plugin must not send a `Handler` key.
- **Wire keys are Go field names.** `ManagementRequest`/`ManagementResponse` have no JSON tags (`sdk/pluginapi/types.go:1995-2020`), so the plugin reads `Method`, `Path`, `Headers`, `Query` and writes `StatusCode`, `Headers`, `Body`; `Body` is a Go `[]byte`, so it is base64 in JSON (the Rust example sends base64).
- **`host.auth.get` returns the raw credential file.** `internal/pluginhost/auth_callbacks.go:70-95` reads the file behind `auth_index` and returns it as `json`. For codex and claude it is the same token the sidecar uses today: `api-call` resolves `$TOKEN$` from `metadata.access_token` without refreshing (`internal/api/handlers/management/api_tools.go:273-295`, `:769-801`).
- **Antigravity tokens are kept fresh by the proxy, not by `api-call` alone.** `api-call` refreshes antigravity on demand (`api_tools.go:277-280`), which the plugin cannot do. But the proxy's own refresh loop renews antigravity 30 minutes before expiry (`sdk/auth/antigravity.go:31-34`, `sdk/auth/refresh_registry.go:12`, `sdk/cliproxy/auth/auto_refresh_loop.go:513-524`) and persists the result to the credential file (`sdk/cliproxy/auth/conductor_refresh.go:2380-2395`), so `host.auth.get` normally returns a valid token.
- **`gemini` credentials are not loaded by the core.** `internal/watcher/synthesizer/file.go:118-120,244-246` maps type `gemini` to `gemini-cli` and skips it unless a plugin parses it. In practice the `gemini` family is antigravity accounts. The sidecar maps `gemini`, `gemini-cli` and `antigravity` to the `gemini` family (`hermes_kubernetes/quota/proxy.py:11-17`).
- **`host.auth.get_runtime` has no token.** It returns a `HostAuthFileEntry` (`auth_callbacks.go:97-116`, fields at `sdk/pluginapi/types.go:1103-1147`): index, provider, status, disabled, email, `project_id`. No secret.
- **`host.http.do` does not substitute `$TOKEN$`.** It sends the headers the plugin supplies (`internal/pluginhost/host_callbacks.go:207-225`). The plugin does not need it: it already does HTTPS itself with `ureq` + `rustls` (`src/lib.rs:48-70`).
- **Host callbacks work from a plugin thread** on every platform. Unix: `internal/pluginhost/host_callbacks_unix.go:24-60` resolves the host from the pointer captured at init and builds its own context. Windows: `internal/pluginhost/loader_windows.go:242-282` does the same through `syscall.NewCallback`.
- **`auth_index` is the same value on both paths.** It is a stable index derived from a seed (`sdk/cliproxy/auth/types.go:774-793`); management exposes `auth.Index` (`internal/api/handlers/management/auth_files.go:697`) and so does the plugin host (`auth_callbacks.go:715`).
- **Codex account id claim.** `chatgpt_account_id` lives under `https://api.openai.com/auth` in the `id_token` (`internal/auth/codex/jwt_parser.go:15-58`, base64url without padding at `:79-94`). The plugin decodes it with the `base64` crate it already depends on.
- **Usage delivery is synchronous and retried.** `internal/pluginhost/usage.go:33-70`: the host waits for `usage.handle` and retries on error, so the handler must stay fast and idempotent on `RequestID` (CONTRIBUTING.md).
- **`MANAGEMENT_PASSWORD` turns remote management on.** `internal/api/handlers/management/handler.go:77-87` sets `allowRemoteOverride` when the variable is set; `:444` then stops answering 403 to non-local clients, and `:491` accepts the env value with a constant-time compare. Without the key a remote client gets 401 (`:477-479`), and 5 failures ban that IP from management for 30 minutes (`:419-420`, `:448-460`). `internal/api/server.go:286-290` registers the management routes when the variable is set, even with `secret-key: ""`. The ban and the key apply only to `/v0/management` and `/v8/management` (`server_management.go:28-29`, `server_management_v8.go:19-22`), not to inference.

Portability, read from the same source:

- The host loads native plugins on Linux and macOS with cgo (`internal/pluginhost/loader_unix.go:1`, build tag `cgo && (linux || darwin || freebsd)`) and on Windows without cgo (`loader_windows.go:1`). Builds without cgo on other systems have no plugin support (`loader_unsupported.go:1`).
- The extension follows the OS: `.so`, `.dylib`, `.dll` (`internal/pluginhost/platform.go:103-111`), looked up under `<plugins.dir>/<goos>/<goarch>/` or directly in `<plugins.dir>/` (`platform.go:120-128`).
- Upstream release binaries are built with `CGO_ENABLED=1` for darwin amd64/arm64 and windows amd64/arm64 (`.github/workflows/release.yaml:98-132,176`), plus Linux glibc builds; only the `linux-*-no-plugin` assets lack plugin support (`:370-380`).
- The crate is a `cdylib` with no Unix-only code (`Cargo.toml:11`; no `cfg(unix)`, `cfg(target_os)` or `std::os` in `src/`). Its one native build dependency is `aws-lc-sys 0.47.0` (through `rustls`), which builds on macOS and Windows; on Windows x86/x86-64 it needs NASM or `AWS_LC_SYS_PREBUILT_NASM=1` (`aws-lc-sys-0.47.0/README.md:64-78`).

Live cluster (`kubectl`, read only):

- The plugin is registered: `pluginhost: plugin registered plugin_id=cliproxy-usage-telemetry version=0.2.0`.
- The pod has three containers: `cli-proxy-api`, `quota` and `panel`; the init container `management-config` and the `quota` container both run `harbor.jerb.net/hermes/hermes-kubernetes@sha256:662def6e...`.
- `GET /v1/usage` on 8318 returns `{"schema":1,"fetched_at":...,"providers":{"codex":{"accounts":[1]},"claude":{"accounts":[6]},"gemini":{"accounts":[]}}}`; a successful payload has no `status` key. Account ids look like `502e84378297f3ceb9a6`.
- The Hermes config maps names by id prefix: `accountNames: {1a43ea: Pessoal, 502e84: Interjato, b15013: Pharma Ervas}`, and `enabledProviders` lists `proxy-claude` and `proxy-codex` only.
- `quota_providers/cli_proxy.py` reads `claude` and `codex` only, needs `schema == 1` and a `fetched_at` at most 300 s old, and gives up after 5 s. It rejects a `proxy_usage.url` that has a path and sends no credential.
- A second reader lives in the Hermes image: `hermes_kubernetes/quota/inventory.py:92-136` attaches the same payload to the native model picker, with a 2 s timeout, a 120 s cache, and the `proxy_usage.providers` slug map (`cli-proxy-openai: codex`, `cli-proxy-google: gemini`, `cli-proxy-anthropic: claude`). `hermes-pessoal/scripts/checks/proxy_usage.py` exercises it and asserts that management answers 403 to a pod IP (`:54-62`).
- Port 8317 is open to `nyra/hermes` and to `open-webui`; port 8318 is open to `nyra/hermes` only (`cli-proxy-api/networkpolicy.yaml`). Nothing else reaches the pod: the default-deny policy covers the namespace, and the only other ingress is the panel's 8080 from `cliproxy-panel-auth` (`panel-networkpolicy.yaml`).
- The panel talks to `/v8/management` over `127.0.0.1:8317` with the key from `/quota-key/key` (`cli-proxy-api/panel/app.py:4,118`, `panel-patch.yaml`) and never writes the config.

## Design

### 1. What the plugin publishes

One resource route, `GET /v0/resource/plugins/cliproxy-usage-telemetry/usage`, declared through the `management_api` capability plus `management.register`. It answers the body the sidecar answers, so the parsing on the Hermes side does not change:

```json
{"schema": 1,
 "fetched_at": "2026-12-10T01:14:46.294627+00:00",
 "providers": {
   "claude": {"accounts": [{"id": "d11c2030993e0dd4ba6c", "label": "Claude d11c20",
                           "state": "limited", "reason": null, "resets_at": "...",
                           "windows": [{"label": "5 hours", "used_percent": 100.0,
                                        "resets_at": "...", "scope": "account"}]}]},
   "codex":  {"accounts": []},
   "gemini": {"accounts": []}},
 "usage": {"d11c2030993e0dd4ba6c": {"requests": 12, "failed": 0, "input_tokens": 1, "output_tokens": 2,
                                    "cached_tokens": 3, "last_request_at": "..."}}}
```

- `providers` keeps the sidecar's field names and semantics: `id`, `label`, `state` (`ready`, `limited`, `unavailable`, `unknown`), `reason`, `resets_at`, `windows[{label, used_percent, resets_at, scope}]` (`hermes_kubernetes/quota/proxy.py:93-141`, `normalization.py`). `state` is `limited` when an account-scope window is at 100 %, and the account `resets_at` is the latest reset among those windows (`proxy.py:113-118`).
- Families follow the sidecar: provider `codex` → `codex`, `claude` → `claude`, `gemini`, `gemini-cli` and `antigravity` → `gemini` (`proxy.py:11-17`). All three families are always present, empty when there is no account.
- Account ids stay `sha256(family + ":" + auth_index)` truncated to 20 hex characters (`proxy.py:98-100`), so the `accountNames` prefixes in the Hermes config keep matching. The hash comes from `aws_lc_rs::digest::digest(&digest::SHA256, …)` (`aws-lc-rs-1.19.0/src/digest.rs:195-202`): `aws-lc-rs 1.19.0` is already in `Cargo.lock` through `rustls`, so the change only declares it as a direct dependency and adds no crate to the lock.
- `usage` is additive and ignored by today's readers. The window numbers still come from the providers, which are authoritative.
- `Cache-Control: no-store`, `Content-Type: application/json`.

### 2. Where usage is stored

In memory, inside the plugin, for the life of the process:

- `usage.handle` parses the record with `serde_json`, then inserts it under `AuthIndex` (falling back to `AuthID`). It answers `{"ok":true,"result":{}}` and never does I/O, because the host waits for it and retries on error.
- Idempotency: a bounded set of the last 4096 `RequestID`s. A repeated id is acknowledged and not counted twice.
- Per account it keeps counters only: requests, failed, input/output/reasoning/cached tokens, last request time. No per-record history, no `APIKey`, no `ResponseHeaders`, no `Failure.Body` (AGENTS.md).
- No file, no SQLite, no write to the auths directory. A restart loses the counters; the quota windows, which is what Hermes shows, are unaffected.

Why not disk: nothing reads history, the Kubernetes pod is `Recreate` with a single replica, a second writer on the auths volume is a risk with no consumer behind it, and memory needs no path that differs between Linux, macOS and Windows.

### 3. Quota windows without the management key

A background thread, started at registration like the price refresher, refreshes a snapshot every `plugins.configs.cliproxy-usage-telemetry.quota_refresh_seconds` (default 300 s, minimum 60 s; owner, 2026-12-10). The interval counts from the start of a sweep; a sweep that takes longer than the interval is followed by the next one right after it ends, never overlapping it. A failed sweep (the host has no auth inventory for the first moments after start) is retried after 5 s, doubling up to the interval; so is a full sweep that found no account, because the host lists no auth file until it has loaded them. The 300 s only matter for accounts nobody uses: accounts in use are updated live from their response headers (below).

A second thread sweeps only the gemini and antigravity accounts every `gemini_quota_refresh_seconds` (default 60 s, minimum 60 s; owner, 2026-12-10), because they send no quota header. It probes those accounts alone and replaces only `providers.gemini.accounts` in the snapshot, keeping the `fetched_at` of the last full sweep; it writes nothing over a snapshot the last full sweep marked `unavailable`. Only one sweep runs at a time, whichever thread or the manual refresh asked first, so the gemini sweep and the full sweep never overlap.

1. `host.auth.list` for the inventory (provider, `auth_index`, disabled, `project_id`).
2. `host.auth.get` per account for the credential JSON; the token is used for that one request and never stored or logged.
3. The provider call with `ureq`, same URLs, headers and bodies as `hermes_kubernetes/quota/proxy.py:50-91`:
   - codex: `GET https://chatgpt.com/backend-api/wham/usage`, `ChatGPT-Account-ID` from the `id_token` claim, `User-Agent: codex-cli`;
   - claude: `GET https://api.anthropic.com/api/oauth/usage`, `anthropic-beta: oauth-2025-04-20`, `User-Agent: claude-code/2.1.0`;
   - gemini / gemini-cli: `POST https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota` with `{"project": project_id}`;
   - antigravity: `POST https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary` with the same body and `User-Agent: antigravity/cli/1.0.13 (aidev_client; os_type=linux; arch=amd64)`.
   A gemini or antigravity account without `project_id` is `unavailable` with reason `Gemini project unavailable`, as today.
4. The same normalization as `normalization.py`, ported to Rust for the four providers, including the "no fabricated zero" rule.

The plugin never refreshes a token. If the file's token is rejected (for example an antigravity refresh that failed), the account is `unavailable` with reason `Provider quota HTTP 401`, the same reason format as today; the proxy's own refresh loop fixes the file and the next sweep recovers.

The GET serves the last snapshot, so it stays far inside the readers' 5 s and 2 s timeouts. On a failed inventory the snapshot is replaced by `{"schema":1,"fetched_at":now,"providers":{},"status":"unavailable"}`, exactly like the sidecar, so an old success never looks current; a failed probe only marks its own account.

All accounts of a sweep are probed in parallel, each with a 10 s cap, so a sweep lasts about one probe. The snapshot has its own lock and the usage counters have theirs; the two never nest, and a probe holds neither, so a probe never delays `usage.handle`.

**Live windows from response headers** (owner, 2026-12-10). Each `usage.handle` reads the rate-limit headers the host passes in `ResponseHeaders` and updates that account's windows in the snapshot at once. Only the window numbers are kept, never a header (AGENTS.md). What reaches the plugin, read from the CLIProxyAPI v8.1.19 source:

- The host copies the upstream response headers of the attempt into every usage record (`internal/runtime/executor/helps/usage_helpers.go:705`, `logging.GetResponseHeaders`; set by `RecordAPIResponseMetadata` in the claude, codex, gemini and antigravity executors, e.g. `claude_executor_execute.go:353`, `codex_executor_execute.go:275`, `antigravity_executor_execute.go:453`) and delivers them unchanged (`internal/pluginhost/usage.go:48`). The Codex websocket path folds its `codex.rate_limits` event into the same `X-Codex-*` headers (`helps/codex_quota.go:65`).
- claude: `anthropic-ratelimit-unified-5h-utilization` / `-7d-utilization` (fraction, 0.23 = 23 %) with `-5h-reset` / `-7d-reset` (epoch seconds) set the `5 hours` / `7 days` windows; `anthropic-ratelimit-unified-status: rejected` with `-representative-claim: five_hour|seven_day` and `-reset` sets that window to 100 % (the account becomes `limited`).
- codex: `x-codex-primary-*` and `x-codex-secondary-*` (`used-percent`, `window-minutes`, `reset-at`) are the limit the request was charged to, named by `x-codex-active-limit`: `premium` or `codex` sets the account windows; another id (`codex_bengalfox`) sets the `<limit_name> · <hours>` model windows of the additional limit whose `metered_feature` the sweep read with that id; no active limit sets the account windows only when no other namespace is present, otherwise the group is dropped as a possible copy. `x-codex-<ns>-*` sets the model windows of the limit whose `metered_feature` is `codex_<ns>` (ids compared like codex-rs `normalize_limit_id`: lowercase, `-` as `_`); the websocket spelling `x-codex-additional-<limit name>-*` is matched by its `-limit-name` against the names the sweep read. A limit the sweep has not seen yet waits for it, so a label is never invented. Same limit and length give the same label, so a namespace and the charged copy update one window. A bare `0` with neither length nor reset is no data. Source of the rules: tbphp/gpt-load `internal/subscription/providers/codex/observation.go` (MIT) and codex-rs `codex-api/src/rate_limits.rs`; no account with an additional limit was measured (the only Codex account, plan free, sends `X-Codex-Active-Limit: premium` and no namespace).
- gemini / antigravity: their executors pass every upstream header to the plugin too, but neither the host nor the sidecar knows a Google quota header (the host reads quota headers only for claude, codex and devin, `sdk/cliproxy/auth/quota_signals.go:18-24`), and no live Google response was measured. These accounts follow the sweep only, on the gemini loop.

**Manual refresh.** `GET /v0/resource/plugins/cliproxy-usage-telemetry/usage/refresh`, same key (resource routes accept GET only, `internal/pluginhost/management.go:212`). It starts a sweep and answers the snapshot when the sweep ends, waiting at most 12 s (the Hermes caller times out at 15 s inside a 20 s budget); past that it answers the newest snapshot it has, with its real `fetched_at`, and the sweep keeps running. A sweep that ended less than 10 s ago is served as is; a running sweep is joined, never doubled.

### 4. Authentication

See `docs/adr/001-usage-bridge-authentication.md`. In short:

- The plugin reads `CLIPROXY_USAGE_KEYS` (comma separated, so rotation can accept two values) from the proxy's process environment. It is a plain env var on every platform; how it gets there is the deploy's job (section 8).
- Hermes reads `CLIPROXY_USAGE_KEY`, the same value, through its usual env lookup.
- The plugin compares in constant time against each accepted key, answers `401 {"error":"unauthorized"}` with no detail on a mismatch, and never logs a key.
- **Fail closed:** if `CLIPROXY_USAGE_KEYS` is missing or empty, `management.register` declares no resource route and the plugin logs one warning through `host.log`. The paths then answer 404 and nothing is readable. With the key, `/usage` and `/usage/refresh` are both registered and both need it.
- The key is not in `plugins.configs`: that subtree lives in `config.yaml`, which is in Git in the Kubernetes deploy.
- The usage key must differ from the management key (`MANAGEMENT_PASSWORD`). A leaked usage key reads numbers; a leaked management key reads and changes credentials.

### 5. Hermes side

Two readers change in the same way: the path comes from config and the request carries the key. Nothing else moves.

`quota_providers/cli_proxy.py` (hermes-pessoal, quota plugin):

- `proxy_usage.url` becomes the proxy origin: `http://cli-proxy-api.cli-proxy-api.svc.cluster.local:8317` in the cluster, `http://127.0.0.1:8317` next to a local proxy.
- A new `proxy_usage.path` (default `/v1/usage`, the sidecar's) is appended instead of the fixed suffix, because the host fixes the route under `/v0/resource/plugins/<id>/`.
- The request carries `Authorization: Bearer <CLIPROXY_USAGE_KEY>`, read with `get_env_value_prefer_dotenv` like the sibling providers. `urlopen_no_redirect` already accepts a `Request` with headers (`quota_providers/base.py:26`).
- Parsing, the 5 s timeout, the 300 s freshness check and the failure reasons stay as they are. It keeps reading `claude` and `codex` only; `gemini` in the payload is for the second reader.

`hermes_kubernetes/quota/inventory.py` (hermes-kubernetes, shipped in the Hermes image):

- `valid_url` keeps requiring an origin, and the path comes from `proxy_usage.path`; `provider_usage` and `apply_usage` pass `token=` to `request_json`, which already builds the `Authorization` header (`quota/proxy.py:25-38`).
- `proxy_usage.providers` stays as it is, so `cli-proxy-google` gets its `gemini` source back.

`hermes-pessoal/scripts/checks/proxy_usage.py` follows the same path and key. Its management assertion changes, because remote management is now on (D2):

- Today: a request to `/v0/management/auth-files` from the Hermes pod must answer 403.
- New: the same request **without a key** must answer 401, never 200. It must also send no key at all, never a wrong one, so it cannot be mistaken for a guess.
- Side effect to keep in mind: each run is one failed attempt from the Hermes pod IP, and 5 of them in a row ban that IP from management for 30 minutes (`handler.go:419-420`). Inference is not affected, and Hermes does not call management. The check therefore must not run in a tight loop.

### 6. Migration without a gap (Kubernetes deploy)

1. Ship the plugin with the route, the probes and the store; the release workflow publishes the image and the manifests pin the digest. The pod restarts (`Recreate`), and the sidecar still answers 8318 meanwhile.
2. Add the usage key on both sides, then ship the Hermes change (`inventory.py`, plus `cli_proxy.py` in hermes-pessoal) and flip `proxy_usage.url` and `path` in `policy.yaml` in the same rollout. Until the plugin has the key it publishes nothing, so the flip cannot read an open endpoint by accident.
3. Compare before removing anything: the account id sets from 8318 and from the new route must be equal per family, the labels must still resolve through `accountNames`, the windows must match for the same accounts, and the native picker must still show quota rows for `cli-proxy-openai`, `cli-proxy-anthropic` and, once an account exists, `cli-proxy-google`.
4. Only then remove the `quota` container, Service `cli-proxy-quota:8318`, the 8318 NetworkPolicy rule and the old `proxy_usage.url`, and switch management to `MANAGEMENT_PASSWORD` (section 7), with the check from section 5 updated in the same change.

### 7. The proxy pod stops following the Hermes image

After step 4 the pod would still use the Hermes image once: the init container `management-config` from the `proxy-quota` component, which writes the management key into a runtime `config.yaml` (`hermes-kubernetes` `deploy/optional/proxy-quota/deployment.yaml` at `02a3b8dc`).

Decided (D2): drop the component and give the proxy container `MANAGEMENT_PASSWORD` from the existing Secret `cli-proxy-quota` (key `key`) through `env.valueFrom.secretKeyRef`.

- The proxy command goes back to `-config /CLIProxyAPI/conf/config.yaml`, the read-only ConfigMap; the `management-config` emptyDir and the init container disappear.
- The panel keeps working unchanged: it still reads `/quota-key/key`, and that value is now `MANAGEMENT_PASSWORD`, which the proxy accepts from any client (`handler.go:491`). The `quota-key` Secret volume, which the component used to create, moves into `panel-patch.yaml`.
- Management writes to `config.yaml` (`PUT /v8/management/config`) would now fail on the read-only mount. Nothing uses them: the panel only calls OAuth and credential routes (`panel/app.py:403-556`).
- `config.yaml` keeps `secret-key: ""` and `disable-control-panel: true`; its comment about the quota component changes to say that `MANAGEMENT_PASSWORD` enables management.

Who can reach management after this, measured on the manifests: the panel over loopback (as today), and over the network only the pods that already reach 8317, `nyra/hermes` and `open-webui`, now with the key instead of a flat 403. Nothing outside that set reaches the pod (default-deny plus the two ingress policies), so the change does not widen who can connect; it widens what a connected client can do if it holds the key.

After that, `cli-proxy-api/kustomization.yaml` has no `hermes-personal` image and no `proxy-quota` component. Proof: `grep -c hermes-personal cli-proxy-api/kustomization.yaml` returns 0, and `kubectl -n cli-proxy-api get deploy cli-proxy-api -o jsonpath='{.spec.template.spec.containers[*].image}{.spec.template.spec.initContainers[*].image}'` lists only the bundle and the panel's python image.

### 8. Portability: the bridge without Kubernetes

Nothing in sections 1-5 depends on Kubernetes. Per platform, the bridge needs a proxy build with plugin support, the plugin library for that OS, and one env var on each side.

| Deploy | Proxy | Plugin file | `CLIPROXY_USAGE_KEYS` on the proxy | `CLIPROXY_USAGE_KEY` on Hermes |
|---|---|---|---|---|
| Kubernetes | bundle image | inside the image | `secretKeyRef` from a SealedSecret | `secretKeyRef` from a SealedSecret |
| Docker (`deploy/docker-compose.yml`) | bundle image | inside the image | `environment:` from `deploy/.env` | `~/.hermes/.env` |
| Linux binary | upstream glibc release | `plugins/linux/<arch>/*.so` | shell or service unit env | `~/.hermes/.env` |
| macOS binary | upstream darwin release (cgo) | `plugins/darwin/<arch>/*.dylib` | shell or launchd env | `~/.hermes/.env` |
| Windows binary | upstream windows release | `plugins\windows\<arch>\*.dll` | user or service env | `%USERPROFILE%\.hermes\.env` |

- `proxy_usage.url` is the proxy origin as Hermes sees it (`http://127.0.0.1:8317` when both run on one machine).
- `MANAGEMENT_PASSWORD` is a Kubernetes deploy choice (section 7), not part of the bridge. The Docker deploy publishes 8317 on every interface (`deploy/docker-compose.yml:7`), so setting it there would open management to the LAN; the Docker and binary deploys keep management off unless the owner sets it on purpose.
- The image ships `linux/amd64`; the release workflow builds the `.dylib` and `.dll` natively for darwin and windows amd64/arm64, loads each into the upstream release binary of that OS, and attaches them to the GitHub release `<tag>-p<plugin version>` (CONTRIBUTING.md, Release workflow). On Windows x86-64 `aws-lc-sys` uses its prebuilt NASM (`prebuilt-nasm` in `Cargo.toml`).

## Error handling

- Missing usage key: no route (fail closed), one warning, no secret in the log.
- Wrong usage key: 401 without detail.
- Provider probe failure: that account becomes `state: unavailable` with a short reason; a failed sweep replaces the whole snapshot.
- Expired or rejected token: `unavailable` with `Provider quota HTTP <status>`; the plugin never refreshes.
- A credential with no file behind it: `host.auth.get` fails and the account is reported unavailable, never guessed.
- The plugin never blocks a model call: `usage.handle` only touches memory.

## Testing

- Rust unit tests (`cargo test`): constant-time compare, key parsing and the fail-closed branch, the account id against known vectors from `proxy.py`, the normalization port for codex, claude, gemini and antigravity against the cases in `hermes_kubernetes/tests/quota/test_usage.py`, idempotency on a repeated `RequestID`, snapshot replacement on failure.
- `scripts/abi_check.py` and the existing smoke stay mandatory. The smoke config gains `CLIPROXY_USAGE_KEYS`, and a check asserts 401 without the header, 200 with it, and a body with `schema: 1` and the three families.
- One end-to-end run before step 4 of the migration: a real model call through the proxy, then the same account seen in both endpoints.
- After step 4: `proxy_usage.py` passes with the 401 assertion, and the panel still lists credentials.

## Not doing

- `quota.fetch` for the CPA management panel.
- Token refresh inside the plugin.
- Persisted usage history, cost calculation, joining with Hermes turns.
- Login through Hermes.
- macOS and Windows release artifacts in this change (follow-up).

## Decisions

- **D1 — families.** Publish `claude`, `codex` and `gemini` (with `gemini-cli` and `antigravity` folded into `gemini`). Owner, 2026-12-09.
- **D2 — management key in Kubernetes.** `MANAGEMENT_PASSWORD` from the existing Secret; the init container and its Hermes image leave the pod. Remote management with the key is accepted by the owner. Owner, 2026-12-09.
- **D3 — account id.** `sha256(family + ":" + auth_index)[:20]` with `aws-lc-rs`, already in the lock; no new crate.
- **D4 — key delivery.** A plain env var on both sides; `secretKeyRef` from SealedSecrets is the Kubernetes form, not part of the design.
- **D5 — fail closed by not registering the route** (404), instead of registering it and answering 503.
- **D6 — response shape.** Keep schema 1 and add `usage`; no change to the parsers beyond the path and the header.
