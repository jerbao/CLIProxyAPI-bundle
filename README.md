# cliproxy-usage-telemetry

A native usage plugin for [CLIProxyAPI](https://github.com/router-for-me/CLIProxyAPI), written in Rust.

CLIProxyAPI hands every model call to its usage plugins as a `UsageRecord`: latency, time to first token, failure status, token counts (including 5-minute and 1-hour cache writes), model, provider and credential. This plugin is meant to keep those records for usage analysis.

**Status:** skeleton. The plugin loads, registers and acknowledges every record, but does not store anything yet. See [CONTRIBUTING.md](CONTRIBUTING.md) for the plan and the open questions.

## Compatibility

Built and tested against CLIProxyAPI **v8.1.17** (`eceasy/cli-proxy-api:v8.1.17`, Debian 12, glibc 2.36). The release workflow rebuilds and re-tests the pair for each new upstream tag and publishes `ghcr.io/jerbao/cliproxy-bundle:<tag>-p<plugin version>` (the proxy with the plugin already in `/CLIProxyAPI/plugins/linux/amd64/`). The library needs glibc 2.34 or newer.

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

## Checks

```bash
cargo clippy --release -- -D warnings
python3 scripts/abi_check.py bin/cliproxy-usage-telemetry-v0.2.0.so   # drives the C ABI directly
scripts/smoke.sh                                                       # loads it into the real proxy image (Docker), checks the reported version
```

## License

MIT. The C ABI layout follows `examples/plugin/usage/rust` from CLIProxyAPI, also MIT.
