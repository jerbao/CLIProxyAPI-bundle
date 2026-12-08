# Pendências

- [ ] 2026-12-08 src/pricing.rs:62: the /v1/models body rewritten by the plugin comes out with keys sorted alphabetically (serde_json without preserve_order). limit: clients that compare bytes or depend on key order see a difference. trigger: a client or test breaks on the order of /v1/models. origin: t_0281f5a2 (uncommitted). card: t_ab88f9e1
