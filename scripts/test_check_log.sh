#!/usr/bin/env bash
# Negative tests for check_log.sh: it must reject a wrong version and a missing plugin registration. No Docker needed.
set -uo pipefail
cd "$(dirname "$0")" || exit 1

ver='CLIProxyAPI Version: v8.1.17, Commit: x'
reg='pluginhost: plugin registered plugin_id=cliproxy-usage-telemetry'

ok=$(printf '%s\n%s\n' "$ver" "$reg" | ./check_log.sh v8.1.17 2>&1) || { echo "FAIL: good log rejected"; exit 1; }
grep -qF 'smoke ok' <<<"$ok" || { echo "FAIL: no 'smoke ok'"; exit 1; }

printf '%s\n%s\n' "$ver" "$reg" | ./check_log.sh v8.1.16 >/dev/null 2>&1 && { echo "FAIL: version mismatch accepted"; exit 1; }
err=$(printf '%s\n' "$ver" | ./check_log.sh v8.1.17 2>&1 >/dev/null) && { echo "FAIL: missing plugin accepted"; exit 1; }
grep -qF 'plugin was not registered' <<<"$err" || { echo "FAIL: wrong reason for missing plugin: $err"; exit 1; }
err=$(printf '%s\n' "$reg" | ./check_log.sh v8.1.17 2>&1 >/dev/null) && { echo "FAIL: missing version line accepted"; exit 1; }
grep -qF 'does not report version' <<<"$err" || { echo "FAIL: wrong reason for version: $err"; exit 1; }
echo "check_log tests ok"
