#!/usr/bin/env bash
# GETs /v1/models in the OpenAI and the Claude format and requires a `pricing` object on the priced smoke model.
# Uses bash /dev/tcp because the proxy image has no curl; runs inside the proxy container or the smoke stage.
set -euo pipefail

port="${1:-8317}"

get_models() {
  exec 3<>"/dev/tcp/127.0.0.1/$port"
  printf 'GET /v1/models HTTP/1.0\r\nHost: localhost\r\nAuthorization: Bearer smoke-local-key\r\n%s\r\n' "$1" >&3
  cat <&3
  exec 3<&-
}

for format in openai claude; do
  extra=""
  [[ "$format" == claude ]] && extra=$'Anthropic-Version: 2023-06-01\r\nUser-Agent: claude-cli/1.0\r\n'
  body="$(get_models "$extra" | sed '1,/^\r*$/d')"
  if ! grep -qE '"id":"claude-opus-5-5"[^}]*"pricing":\{[^}]*"input_cache_write_1h":"0.000008"' <<<"$body"; then
    echo "check_models: $format /v1/models has no pricing for claude-opus-5-5: $body" >&2
    exit 1
  fi
  echo "check_models: $format ok"
done
