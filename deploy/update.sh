#!/usr/bin/env bash
# Usage: ./update.sh <tag>   e.g. ./update.sh v8.1.18-p0.2.0
# Pulls the tag, smokes it, switches the stack to its digest, and returns to the previous digest if the new one does not come up.
# BUNDLE_REPO overrides the image repository; HEALTH_URL the health endpoint.
set -euo pipefail
# Compose prefers the shell over .env; the digest this script pins in .env must win.
unset BUNDLE_REF

tag="${1:?usage: update.sh <tag>}"
repo="${BUNDLE_REPO:-ghcr.io/jerbao/cliproxy-bundle}"
health="${HEALTH_URL:-http://127.0.0.1:8317/healthz}"
cd "$(dirname "$0")"
[[ -f config.yaml ]] || { cp config.example.yaml config.yaml; echo "config.yaml created from config.example.yaml: set api-keys before exposing the port" >&2; }

docker pull "$repo:$tag" >/dev/null
new="$(docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$repo:$tag" | grep -F "$repo@" | head -1)"
[[ -n "$new" ]] || { echo "no repo digest for $repo:$tag" >&2; exit 1; }

smoke() {
  local expected="${tag%%-p*}" work name log
  work="$(mktemp -d)"; name="cpa-smoke-$$"
  cp config.example.yaml "$work/config.yaml"
  docker run -d --name "$name" -v "$work/config.yaml:/CLIProxyAPI/config.yaml:ro,z" "$new" \
    ./CLIProxyAPI -config /CLIProxyAPI/config.yaml >/dev/null
  for _ in $(seq 1 30); do docker logs "$name" 2>&1 | grep -qF 'plugin registered' && break; sleep 1; done
  log="$(docker logs "$name" 2>&1)"
  docker rm -f "$name" >/dev/null; rm -rf "$work"
  grep -qF "CLIProxyAPI Version: ${expected}," <<<"$log" && grep -qF 'plugin registered plugin_id=cliproxy-usage-telemetry' <<<"$log"
}
smoke || { echo "smoke failed for $new; running stack untouched" >&2; exit 1; }

old="$(sed -n 's/^BUNDLE_REF=//p' .env 2>/dev/null || true)"
[[ -n "$old" ]] || old="$(docker inspect --format '{{.Image}}' cli-proxy-api 2>/dev/null || true)"
echo "before: ${old:-none}"

up() { echo "BUNDLE_REF=$1" > .env; docker compose up -d >/dev/null; }
healthy() {
  for _ in $(seq 1 60); do
    curl -fsS "$health" >/dev/null 2>&1 && docker compose logs --no-log-prefix 2>&1 | grep -qF 'plugin registered' && return 0
    sleep 1
  done
  return 1
}

if up "$new" && healthy; then echo "after:  $new"; exit 0; fi
echo "update failed, returning to ${old:-none}" >&2
docker compose logs --no-log-prefix --tail 20 >&2 || true
[[ -n "$old" ]] || { docker compose down; rm -f .env; exit 1; }
up "$old"; healthy && echo "rolled back: $old" >&2
exit 1
