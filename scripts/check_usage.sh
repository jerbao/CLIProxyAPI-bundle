#!/usr/bin/env bash
# GETs the usage route without and with the key: 401, then 200 with schema 1 and the claude, codex and gemini families.
# Uses bash /dev/tcp because the proxy image has no curl; runs inside the proxy container or the smoke stage.
set -euo pipefail

port="${1:-8317}"
route=/v0/resource/plugins/cliproxy-usage-telemetry/usage
auth="Authorization: Bearer ${CLIPROXY_USAGE_KEYS%%,*}"$'\r\n'

get() {
  exec 3<>"/dev/tcp/127.0.0.1/$port"
  printf 'GET %s HTTP/1.0\r\nHost: localhost\r\n%s\r\n' "$1" "$2" >&3
  cat <&3
  exec 3<&-
}

for path in "$route" "$route/refresh"; do
  status="$(get "$path" "" | head -1)"
  if [[ "$status" != *" 401 "* ]]; then
    echo "check_usage: $path without the key must be 401, got: $status" >&2
    exit 1
  fi
  echo "check_usage: $path no key -> $status"
done

# the first sweep runs before the host has its auth inventory and is retried 5 s later
for _ in $(seq 1 30); do
  reply="$(get "$route" "$auth")"
  body="$(sed '1,/^\r*$/d' <<<"$reply")"
  grep -q '"providers":{"' <<<"$body" && break
  sleep 1
done
status="$(head -1 <<<"$reply")"
if [[ "$status" != *" 200 "* ]] || ! grep -q '"schema":1' <<<"$body"; then
  echo "check_usage: key must be 200 with schema 1, got: $status $body" >&2
  exit 1
fi
for family in claude codex gemini; do
  if ! grep -q "\"$family\":{\"accounts\":" <<<"$body"; then
    echo "check_usage: no $family family: $body" >&2
    exit 1
  fi
done
echo "check_usage: key -> $status $body"

status="$(get "$route/refresh" "$auth" | head -1)"
if [[ "$status" != *" 200 "* ]]; then
  echo "check_usage: refresh with the key must be 200, got: $status" >&2
  exit 1
fi
echo "check_usage: refresh with key -> $status"
