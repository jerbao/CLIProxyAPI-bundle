# Pendências

- [x] 2026-12-08 src/pricing.rs:62: the /v1/models body rewritten by the plugin comes out with keys sorted alphabetically (serde_json without preserve_order). limit: clients that compare bytes or depend on key order see a difference. trigger: a client or test breaks on the order of /v1/models. origin: t_0281f5a2 (uncommitted). card: t_ab88f9e1 resolved: 2026-12-08 ac7b24f (serde_json preserve_order).
- [ ] 2026-12-08 src/lib.rs:58: the price fetch uses the rustls ring provider, deprecated in rustls 0.23.48, because aws-lc-rs links glibc 2.38 symbols that the proxy image (glibc 2.36) lacks. limit: a future rustls may remove ring and break the build. trigger: a rustls upgrade fails to build, or the proxy image reaches glibc >= 2.38. origin: fe6f78c. card: t_bfd8316f
