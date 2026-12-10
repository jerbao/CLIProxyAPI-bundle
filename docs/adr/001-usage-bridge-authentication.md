# 001 — Usage bridge authentication: a shared key of its own

Status: accepted (2026-12-09, owner; card t_5838663a).

## Context

The Rust plugin publishes account usage on a resource route of the proxy, and the Hermes quota readers read it instead of the sidecar on 8318.

- Resource routes under `/v0/resource/plugins/<id>/` are not management-authenticated: `internal/api/server_management.go:295-311` dispatches them without the management middleware. The plugin receives the request headers, so it can authenticate the caller itself.
- In the Kubernetes deploy, port 8317 is reachable from `nyra/hermes` **and** from `open-webui` (`cli-proxy-api/networkpolicy.yaml`). In the Docker deploy it is published on every interface (`deploy/docker-compose.yml:7`). So the network alone does not keep the usage private.
- The management key is not an option: the owner ruled it out, and reusing it would give the reader every credential operation. In Kubernetes it now also opens remote management (`MANAGEMENT_PASSWORD`, design section 7), which makes sharing it with a reader worse.
- The plugin's own config (`plugins.configs.<id>`) lives in `config.yaml`, which is in Git in the Kubernetes deploy, so it cannot hold a secret.
- The project must run on Linux, macOS and Windows, as a binary or in Docker; Kubernetes is one deploy among them.

## Decision

A shared key of its own, delivered as a plain environment variable on both sides.

- The proxy process gets `CLIPROXY_USAGE_KEYS`, comma separated. Hermes gets `CLIPROXY_USAGE_KEY`, the same value. How the variable is set is the deploy's job: `secretKeyRef` from a SealedSecret in Kubernetes, `deploy/.env` in Docker, the shell, service unit, launchd or Windows environment for a binary, and `~/.hermes/.env` for Hermes outside the cluster.
- The plugin compares in constant time against each accepted key and answers `401 {"error":"unauthorized"}` with no detail on a mismatch. It never logs a key.
- Missing or empty `CLIPROXY_USAGE_KEYS` is fail closed: `management.register` declares no resource route, the plugin logs one warning, and the path answers 404.
- The usage key must differ from the management key.
- Rotation without a broken window, three steps: add the new value to the proxy list (both accepted), switch Hermes to the new value, then drop the old value from the proxy list.

## Alternatives rejected

- **Reuse the management key.** Rejected by the owner; it also grants credential operations to whoever reads usage.
- **No key, network only.** That is the sidecar's posture on 8318, but the new route lives on 8317, which `open-webui` reaches in Kubernetes and the LAN reaches in Docker.
- **mTLS or a per-caller identity.** No certificate authority in this path and no second caller to distinguish.
- **Key in `plugins.configs`.** It would be committed to Git with `config.yaml`.
- **Kubernetes-only delivery** (reading a mounted Secret file). It would not work for the Docker and binary deploys.

## Consequences

- In Kubernetes, two SealedSecrets hold the same value; the three-step rotation is the price of not breaking the read.
- A leaked usage key exposes usage numbers only: account ids are hashed, and the response carries no tokens, emails or file names.
- The plugin carries an authentication check, which is new for this crate; it is covered by unit tests and by the smoke.
