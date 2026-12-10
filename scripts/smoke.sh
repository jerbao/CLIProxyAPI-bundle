#!/usr/bin/env bash
# Loads the plugin into the real CLIProxyAPI image, then checks the version the proxy reports and that the host registers the plugin.
# Needs a local Docker daemon. CI has none: there the same check runs as the `smoke` stage of the Dockerfile.
# CPA_IMAGE:   image to run (default: the upstream image, with the built .so mounted over /CLIProxyAPI/plugins).
# CPA_BUNDLED: set to 1 when CPA_IMAGE already contains the plugin (the combined image); nothing is mounted.
# CPA_VERSION: expected proxy version; defaults to the image tag without a -p<plugin version> suffix.
set -euo pipefail

image="${CPA_IMAGE:-eceasy/cli-proxy-api:v8.1.17}"
expected="${CPA_VERSION:-${image##*:}}"
expected="${expected%%-p*}"
root="$(cd "$(dirname "$0")/.." && pwd)"
work="$root/.smoke"
name="cpa-smoke-$$"

rm -rf "$work"
mkdir -p "$work"
cp "$root/scripts/smoke-config.yaml" "$work/config.yaml"

# :z relabels the bind mounts so SELinux hosts let the container read them
mounts=(-v "$work/config.yaml:/CLIProxyAPI/config.yaml:ro,z" -v "$root/tests/fixtures/models-dev-sample.json:/CLIProxyAPI/models-dev.json:ro,z")
if [[ "${CPA_BUNDLED:-}" != 1 ]]; then
  so="$(ls "$root"/bin/cliproxy-usage-telemetry-v*.so)"
  mkdir -p "$work/plugins/linux/amd64"
  cp "$so" "$work/plugins/linux/amd64/"
  mounts+=(-v "$work/plugins:/CLIProxyAPI/plugins:ro,z")
fi

trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
# the usage key is an env var, never config.yaml (docs/adr/001-usage-bridge-authentication.md)
docker run -d --name "$name" -e CLIPROXY_USAGE_KEYS=smoke-usage-key "${mounts[@]}" \
  "$image" ./CLIProxyAPI -config /CLIProxyAPI/config.yaml >/dev/null

for _ in $(seq 1 30); do
  docker logs "$name" 2>&1 | grep -qF 'prices refreshed' && break
  sleep 1
done
docker logs "$name" 2>&1 | "$root/scripts/check_log.sh" "$expected"
docker exec -i "$name" bash -s < "$root/scripts/check_models.sh"
docker exec -i "$name" bash -s < "$root/scripts/check_usage.sh"
