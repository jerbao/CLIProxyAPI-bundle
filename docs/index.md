# Docs

- [ADR 001 — usage bridge authentication](adr/001-usage-bridge-authentication.md): the plugin's usage route is protected by a shared key of its own, a plain env var on the proxy and on Hermes, on any platform.
- [Usage bridge design](superpowers/specs/2026-12-10-usage-bridge-design.md): the Rust plugin publishes account usage and quota windows for claude, codex and gemini; the Hermes readers use it, the `quota` sidecar leaves the proxy pod, and management in Kubernetes moves to `MANAGEMENT_PASSWORD`. Runs on Linux, macOS and Windows, with or without Kubernetes.
