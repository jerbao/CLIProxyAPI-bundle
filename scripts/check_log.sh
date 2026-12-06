#!/usr/bin/env bash
# Usage: check_log.sh <expected proxy version> < proxy.log
set -euo pipefail

expected="$1"
logs="$(cat)"

if ! grep -qF "CLIProxyAPI Version: ${expected}," <<<"$logs"; then
  grep -F 'CLIProxyAPI Version:' <<<"$logs" || tail -20 <<<"$logs"
  echo "smoke failed: proxy does not report version ${expected}" >&2
  exit 1
fi
if ! grep -qF 'plugin registered plugin_id=cliproxy-usage-telemetry' <<<"$logs"; then
  tail -20 <<<"$logs"
  echo "smoke failed: plugin was not registered" >&2
  exit 1
fi
grep -F 'pluginhost: plugin' <<<"$logs"
echo "smoke ok"
