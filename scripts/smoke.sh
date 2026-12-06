#!/usr/bin/env bash
# Loads the built plugin into the real CLIProxyAPI image and checks that the host registers it.
set -euo pipefail

image="${CPA_IMAGE:-eceasy/cli-proxy-api:v8.0.79}"
root="$(cd "$(dirname "$0")/.." && pwd)"
so="$(ls "$root"/bin/cliproxy-usage-telemetry-v*.so)"
work="$root/.smoke"
name="cpa-smoke-$$"

rm -rf "$work"
mkdir -p "$work/plugins/linux/amd64"
cp "$so" "$work/plugins/linux/amd64/"
cat > "$work/config.yaml" <<'EOF'
port: 8317
debug: true
api-keys:
  - smoke-local-key
plugins:
  enabled: true
  dir: /CLIProxyAPI/plugins
  configs:
    cliproxy-usage-telemetry:
      enabled: true
EOF

trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
# :z relabels the bind mounts so SELinux hosts let the container read them
docker run -d --name "$name" \
  -v "$work/config.yaml:/CLIProxyAPI/config.yaml:ro,z" \
  -v "$work/plugins:/CLIProxyAPI/plugins:ro,z" \
  "$image" ./CLIProxyAPI -config /CLIProxyAPI/config.yaml >/dev/null

for _ in $(seq 1 30); do
  logs="$(docker logs "$name" 2>&1)"
  if [[ "$logs" == *"plugin registered plugin_id=cliproxy-usage-telemetry"* ]]; then
    grep 'pluginhost: plugin' <<<"$logs"
    echo "smoke ok"
    exit 0
  fi
  sleep 1
done
tail -20 <<<"$logs"
echo "smoke failed: plugin was not registered" >&2
exit 1
