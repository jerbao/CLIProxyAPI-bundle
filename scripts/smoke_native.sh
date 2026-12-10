#!/usr/bin/env bash
# Runs an upstream CLIProxyAPI release binary with the built plugin on this machine and applies the smoke checks.
# Usage: smoke_native.sh <expected proxy version> <proxy binary> <plugin file> <goos>/<goarch>
set -euo pipefail

expected="$1"
proxy="$2"
plugin="$3"
platform="$4"
root="$(cd "$(dirname "$0")/.." && pwd)"
work="$root/.smoke"

rm -rf "$work"
# an empty auth dir of its own: without one the host cannot list credentials and the plugin publishes no family
mkdir -p "$work/plugins/$platform" "$work/auths"
cp "$plugin" "$work/plugins/$platform/"
cp "$proxy" "$work/"
cp "$root/tests/fixtures/models-dev-sample.json" "$work/models-dev.json"
# relative paths, because the proxy runs from $work: they resolve the same against the working directory and the config file
sed -e 's#^  dir: .*#  dir: plugins#' -e 's#file:///CLIProxyAPI/models-dev.json#file://models-dev.json#' \
  "$root/scripts/smoke-config.yaml" > "$work/config.yaml"
printf 'oauth:\n  auth-dir: auths\n' >> "$work/config.yaml"

cd "$work"
export CLIPROXY_USAGE_KEYS=smoke-usage-key
"./$(basename "$proxy")" -config config.yaml > proxy.log 2>&1 &
pid=$!
stop() {
  local rc=$?
  kill "$pid" 2>/dev/null || true
  [[ $rc == 0 ]] || tail -40 proxy.log
  exit "$rc"
}
trap stop EXIT

for _ in $(seq 1 30); do
  grep -qF 'prices refreshed' proxy.log && break
  sleep 1
done
"$root/scripts/check_log.sh" "$expected" < proxy.log
"$root/scripts/check_models.sh"
"$root/scripts/check_usage.sh"
kill -0 "$pid" 2>/dev/null || { echo "smoke failed: proxy exited" >&2; exit 1; }
