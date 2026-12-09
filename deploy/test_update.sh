#!/usr/bin/env bash
# Usage: ./test_update.sh
# Drives update.sh against a throwaway local registry with three published tags:
#   v8.1.17-p0.1.0          the real bundle: must go in and pin its digest in .env
#   v8.1.18-p0.1.0          same v8.1.17 binary under a v8.1.18 tag: the smoke must
#                           reject it and leave the running stack untouched
#   v8.1.17-p0.1.0-nohealth smoke passes, but the image runs `sleep infinity`: the
#                           stack must roll back to the previous digest
# Needs a Docker daemon, free host ports 5000/8317/8085/1455/54545/51121/11451 and
# a clean deploy/ (no .env, no config.yaml, no cli-proxy-api container): the test
# owns those paths and removes what it creates.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/.." && pwd)"
cd "$here"

repo="localhost:5000/cliproxy-bundle"
base="bundle-test:v8.1.17-p0.1.0"
good_tag="v8.1.17-p0.1.0"
bad_tag="v8.1.18-p0.1.0"
nohealth_tag="v8.1.17-p0.1.0-nohealth"
reg="cpa-test-registry-$$"
health="${HEALTH_URL:-http://127.0.0.1:8317/healthz}"
work="$(mktemp -d)"

fail() { echo "FAIL: $*" >&2; exit 1; }
pass() { echo "ok: $*"; }

# Compose resolves ${BUNDLE_REF} from the environment before .env, so an inherited
# BUNDLE_REF would make update.sh write .env and then deploy the old image anyway:
# export a junk one so every scenario fails if update.sh stops unsetting it.
export BUNDLE_REF="localhost:5000/cliproxy-bundle@sha256:0000000000000000000000000000000000000000000000000000000000000000"
unset CLI_PROXY_CONFIG_PATH CLI_PROXY_AUTH_PATH CLI_PROXY_LOG_PATH

cleanup() {
  docker compose down >/dev/null 2>&1 || true
  docker ps -aq --filter "name=cpa-smoke-" | xargs -r docker rm -f >/dev/null 2>&1 || true
  docker rm -f "$reg" >/dev/null 2>&1 || true
  docker run --rm -v "$here:/d:z" alpine:3 rm -rf /d/auths /d/logs >/dev/null 2>&1 || true
  rm -f .env config.yaml
  for t in "$good_tag" "$bad_tag" "$nohealth_tag"; do docker rmi "$repo:$t" >/dev/null 2>&1 || true; done
  rm -rf "$work"
}
env_digest() { sed -n 's/^BUNDLE_REF=.*@//p' .env 2>/dev/null || true; }
container_digest() { docker inspect --format '{{.Config.Image}}' cli-proxy-api 2>/dev/null | sed 's/.*@//' || true; }
container_id() { docker inspect --format '{{.Id}}' cli-proxy-api 2>/dev/null || true; }
container_started() { docker inspect --format '{{.State.StartedAt}}' cli-proxy-api 2>/dev/null || true; }
container_running() { docker inspect --format '{{.State.Running}}' cli-proxy-api 2>/dev/null || true; }
health_code() { curl -s -o /dev/null -w '%{http_code}' "$health" || true; }
tag_digest() { docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$repo:$1" | grep -F "$repo@" | head -1 | sed 's/.*@//'; }

run_update() {
  local rc=0
  BUNDLE_REPO="$repo" ./update.sh "$1" || rc=$?
  echo "update.sh $1 -> exit $rc"
  return "$rc"
}

if command -v ss >/dev/null 2>&1; then
  for p in 5000 8317 8085 1455 54545 51121 11451; do
    if ss -ltn 2>/dev/null | grep -q ":$p\$"; then fail "host port $p is in use"; fi
  done
fi
if [[ -e .env || -e config.yaml || -e auths || -e logs ]]; then fail "deploy/ is not clean: remove .env, config.yaml, auths/ and logs/ first"; fi
if docker inspect cli-proxy-api >/dev/null 2>&1; then fail "container cli-proxy-api already exists"; fi

trap cleanup EXIT

echo "== setup =="
docker image inspect "$base" >/dev/null 2>&1 || docker build --build-arg CPA_TAG=v8.1.17 -t "$base" "$root"
docker run -d --name "$reg" -p 5000:5000 registry:2 >/dev/null
for _ in $(seq 1 30); do curl -fsS http://127.0.0.1:5000/v2/ >/dev/null 2>&1 && break; sleep 1; done
curl -fsS http://127.0.0.1:5000/v2/ >/dev/null || fail "local registry did not come up"

# Same v8.1.17 binary in all three: the LABEL/CMD only make the manifests distinct, so a
# digest that does not move is evidence that update.sh left the stack alone.
mkdir -p "$work/bad" "$work/nohealth"
printf 'FROM %s\nLABEL test.variant=smoke-fail\n' "$base" >"$work/bad/Dockerfile"
printf 'FROM %s\nLABEL test.variant=nohealth\nCMD ["sleep","infinity"]\n' "$base" >"$work/nohealth/Dockerfile"
docker build -t "$repo:$bad_tag" "$work/bad" >/dev/null
docker build -t "$repo:$nohealth_tag" "$work/nohealth" >/dev/null
docker tag "$base" "$repo:$good_tag"
for t in "$good_tag" "$bad_tag" "$nohealth_tag"; do docker push "$repo:$t" >/dev/null; done

good_digest="$(tag_digest "$good_tag")"
bad_digest="$(tag_digest "$bad_tag")"
nohealth_digest="$(tag_digest "$nohealth_tag")"
echo "published digests:"
echo "  $good_tag     $good_digest"
echo "  $bad_tag     $bad_digest"
echo "  $nohealth_tag $nohealth_digest"
[[ -n "$good_digest" && -n "$bad_digest" && -n "$nohealth_digest" ]] || fail "a tag has no repo digest"
if [[ "$good_digest" == "$bad_digest" || "$good_digest" == "$nohealth_digest" ]]; then
  fail "the three tags share a digest: the 'digest did not move' checks would prove nothing"
fi

echo
echo "== 2. good tag goes in =="
echo "before: .env digest=$(env_digest || echo none) container digest=$(container_digest || echo none)"
run_update "$good_tag" || fail "update.sh $good_tag exited non-zero on a healthy image"
after_env="$(env_digest)"
echo "after:  .env digest=$after_env container digest=$(container_digest)"
[[ "$after_env" == "$good_digest" ]] || fail ".env pins $after_env, expected $good_digest"
[[ "$(container_digest)" == "$good_digest" ]] || fail "container runs $(container_digest), expected $good_digest"
[[ "$(container_running)" == true ]] || fail "container is not running"
[[ "$(health_code)" == 200 ]] || fail "$health answered $(health_code), expected 200"
pass "$good_tag pinned in .env, container running, $health 200"

echo
echo "== 3. tag whose binary does not match: smoke must reject it, stack untouched =="
before_env="$(env_digest)"; before_cd="$(container_digest)"
before_id="$(container_id)"; before_started="$(container_started)"
echo "before: .env digest=$before_env container digest=$before_cd id=${before_id:0:12} started=$before_started"
if run_update "$bad_tag"; then fail "update.sh $bad_tag exited 0 on a binary that reports v8.1.17"; fi
after_env="$(env_digest)"; after_cd="$(container_digest)"
after_id="$(container_id)"; after_started="$(container_started)"
echo "after:  .env digest=$after_env container digest=$after_cd id=${after_id:0:12} started=$after_started"
[[ "$after_env" == "$before_env" ]] || fail ".env digest moved: $before_env -> $after_env"
[[ "$after_cd" == "$before_cd" ]] || fail "container image moved: $before_cd -> $after_cd"
[[ "$after_id" == "$before_id" ]] || fail "container was recreated"
[[ "$after_started" == "$before_started" ]] || fail "container was restarted"
pass "$bad_tag rejected, .env and container unchanged (rejected digest was $bad_digest)"

echo
echo "== 4. smoke passes but /healthz never answers: must roll back =="
before_env="$(env_digest)"; before_cd="$(container_digest)"
echo "before: .env digest=$before_env container digest=$before_cd"
if run_update "$nohealth_tag"; then fail "update.sh $nohealth_tag exited 0 without /healthz"; fi
after_env="$(env_digest)"; after_cd="$(container_digest)"
echo "after:  .env digest=$after_env container digest=$after_cd running=$(container_running) health=$(health_code)"
[[ "$after_cd" == "$before_cd" ]] || fail "rollback left the container on $after_cd, expected $before_cd"
[[ "$after_env" == "$before_env" ]] || fail ".env digest is $after_env after rollback, expected $before_env"
[[ "$(container_running)" == true ]] || fail "container is not running after rollback"
[[ "$(health_code)" == 200 ]] || fail "$health answered $(health_code) after rollback, expected 200"
pass "$nohealth_tag rolled back to $before_cd, container running, $health 200"

echo
echo "all scenarios passed"
