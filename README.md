# cliproxy-usage-telemetry

A native usage plugin for [CLIProxyAPI](https://github.com/router-for-me/CLIProxyAPI), written in Rust.

CLIProxyAPI hands every model call to its usage plugins as a `UsageRecord`: latency, time to first token, failure status, token counts (including 5-minute and 1-hour cache writes), model, provider and credential. This plugin is meant to keep those records for usage analysis.

**Status:** the plugin publishes model prices on `GET /v1/models` and, behind `CLIPROXY_USAGE_KEYS`, per-account quota windows and usage counters on `GET /v0/resource/plugins/cliproxy-usage-telemetry/usage` (design: `docs/superpowers/specs/2026-12-10-usage-bridge-design.md`). Counters live in memory only. See [CONTRIBUTING.md](CONTRIBUTING.md) for the host contract and the open questions.

## Compatibility

Built and tested against CLIProxyAPI **v8.1.17** (`eceasy/cli-proxy-api:v8.1.17`, Debian 12, glibc 2.36). The release workflow rebuilds and re-tests the pair for each new upstream tag and publishes `ghcr.io/jerbao/cliproxy-bundle:<tag>-p<plugin version>` (the proxy with the plugin already in `/CLIProxyAPI/plugins/linux/amd64/`). The library needs glibc 2.34 or newer.

For macOS (amd64, arm64) and Windows (amd64, arm64), each GitHub release `<tag>-p<plugin version>` carries `cliproxy-usage-telemetry-v<version>-<os>-<arch>.tar.gz`, built on that OS and loaded into the upstream `CLIProxyAPI_<version>_<os>_<arch>` release binary before it is published. Extract it next to the proxy binary; it lands in `plugins/<os>/<arch>/`.

## Build

Requires Rust 1.85+ (edition 2024).

```bash
make build
```

Output: `bin/cliproxy-usage-telemetry-v<version>.so`.

## Install

Copy the library into the proxy's plugin directory, under `<plugins.dir>/linux/amd64/` or directly in `<plugins.dir>/`, and enable it:

```yaml
plugins:
  enabled: true
  dir: plugins
  configs:
    cliproxy-usage-telemetry:
      enabled: true
```

The proxy logs `pluginhost: plugin registered plugin_id=cliproxy-usage-telemetry` on startup.

It also adds list prices to `GET /v1/models`, read from [models.dev](https://models.dev/api.json) at start and every 24 h (needs HTTPS egress). Optional keys under `plugins.configs.cliproxy-usage-telemetry`: `pricing_source_url`, `pricing_refresh_hours`, and `pricing` (per-model overrides, USD per token, for models the source does not cover).

With `CLIPROXY_USAGE_KEYS` set in the proxy's environment (comma separated, so a rotation can accept two keys), it publishes quota windows and usage per account at `GET /v0/resource/plugins/cliproxy-usage-telemetry/usage` and runs a sweep on demand at `.../usage/refresh`; both need `Authorization: Bearer *** Without the variable neither route exists (404). Quotas are read from the providers every `quota_refresh_seconds` (default 300, minimum 60) and, for claude and codex accounts in use, from the rate-limit headers of each response; gemini and antigravity accounts, which send no such header, are read every `gemini_quota_refresh_seconds` (default 60, minimum 60). Design: `docs/superpowers/specs/2026-12-10-usage-bridge-design.md`.

## Docker install and update

```bash
git clone https://github.com/jerbao/CLIProxyAPI-bundle && cd CLIProxyAPI-bundle/deploy && ./update.sh v8.1.20-p0.3.0
```

The same command installs and updates; pass the new tag to update. The first run creates `config.yaml` from `config.example.yaml` (plugin enabled): set `api-keys` in it.

`update.sh` pulls the tag, runs a smoke on it in a throwaway container, records the running digest, pins the new digest in `deploy/.env`, runs `docker compose up -d`, and waits for `/healthz` and the `plugin registered` log line. If the smoke fails the running container is not touched; if the new container does not come up, the recorded digest is brought back and the script exits 1.

## Checks

```bash
cargo clippy --release -- -D warnings
python3 scripts/abi_check.py bin/cliproxy-usage-telemetry-v0.3.0.so   # drives the C ABI directly
scripts/smoke.sh                                                       # loads it into the real proxy image (Docker), checks the reported version
```

## License

MIT. The C ABI layout follows `examples/plugin/usage/rust` from CLIProxyAPI, also MIT.