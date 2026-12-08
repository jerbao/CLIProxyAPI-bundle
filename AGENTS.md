# AGENTS.md

Native CLIProxyAPI usage plugin in Rust. It runs inside the proxy process; it is not a Hermes plugin.

Read [CONTRIBUTING.md](CONTRIBUTING.md) first. It holds the verified host contract (ABI, methods, `UsageRecord` fields, retry on error), the open questions and the verification commands.

## Rules

- English only: code, comments, docs, commit messages.
- Never store `APIKey`, full `ResponseHeaders` or an untruncated `Failure.Body`.
- Never block the model call. Return an error so the host retries; never drop a record silently. Any storage must be idempotent on `RequestID`.
- No new dependency where the standard library is enough.
- Keep the FFI layer thin. Decoding and storage logic goes in plain Rust functions with `cargo test` tests, not inside `extern "C"` code.
- Conventional Commits.
- Do not commit or push unless the owner asks.

## Verify before calling anything done

```bash
cargo fmt --check
cargo clippy --release -- -D warnings
make build
python3 scripts/abi_check.py bin/cliproxy-usage-telemetry-v0.2.0.so
scripts/smoke.sh
```

`scripts/smoke.sh` needs Docker and pulls `eceasy/cli-proxy-api:v8.1.17` unless `CPA_IMAGE` is set. CI has no Docker daemon and runs the same check as the `smoke` stage of the `Dockerfile` (see CONTRIBUTING.md, Release workflow).

## Out of scope

The telemetry store, joining with Hermes turns and cost calculation are a later phase. Do not design or implement them without an explicit decision from the owner.
