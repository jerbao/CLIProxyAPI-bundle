#!/bin/sh
# Boots the binary on a temp SQLite dir and checks the nyra plugin contract.
set -eu

bin="${1:-/app/gpt-load}"
port="${PORT:-3911}"
data="$(mktemp -d)"
admin="smoke-admin-$$"
base="http://127.0.0.1:$port"
pid=""

stop() { [ -n "$pid" ] && kill "$pid" 2>/dev/null && wait "$pid" 2>/dev/null || true; pid=""; }
trap 'stop; rm -rf "$data"' EXIT

start() {
  DATA_DIR="$data" AUTH_KEY="$admin" PORT="$port" GPTLOAD_PLUGIN_NYRA_ACCESS_KEY_IDS="${1:-}" "$bin" >"$data/log" 2>&1 &
  pid=$!
  i=0
  until [ "$(curl -s -o /dev/null -w '%{http_code}' "$base/health")" = 200 ]; do
    i=$((i + 1))
    [ "$i" -le 60 ] || { echo "smoke: server did not start"; cat "$data/log"; exit 1; }
    sleep 1
  done
}

create_key() {
  curl -fsS -X POST "$base/api/access-keys" -H "Authorization: Bearer $admin" \
    -H "Idempotency-Key: $(cat /proc/sys/kernel/random/uuid)" -H 'Content-Type: application/json' \
    -d "{\"name\":\"$1\"}"
}

expect() {
  [ "$2" = "$3" ] || { echo "smoke: $1: got $2, want $3"; exit 1; }
  echo "smoke: $1 -> $2"
}

start ""
listed="$(create_key smoke-listed)"
other="$(create_key smoke-other)"
listed_id="$(echo "$listed" | jq -r .data.id)"
listed_key="$(echo "$listed" | jq -r .data.key)"
other_key="$(echo "$other" | jq -r .data.key)"
stop

start "$listed_id"
code() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
expect health "$(code "$base/health")" 200
expect usage-no-key "$(code "$base/plugins/nyra/usage")" 401
expect usage-unlisted-key "$(code -H "Authorization: Bearer $other_key" "$base/plugins/nyra/usage")" 403
expect usage-listed-key "$(code -H "Authorization: Bearer $listed_key" "$base/plugins/nyra/usage")" 200
shape="$(curl -fsS -H "Authorization: Bearer $listed_key" "$base/plugins/nyra/usage" |
  jq -c '[.schema, (.providers | keys)]')"
expect usage-shape "$shape" '[1,["claude","codex","gemini"]]'
expect models "$(code -H "Authorization: Bearer $listed_key" "$base/v1/models")" 200
stop

start ""
expect routes-disabled "$(code -H "Authorization: Bearer $listed_key" "$base/plugins/nyra/usage")" 404
echo "smoke: ok"
