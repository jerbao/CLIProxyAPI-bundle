ARG CPA_TAG
ARG RUST_IMAGE=rust:1.99-bookworm

FROM ${RUST_IMAGE} AS plugin
WORKDIR /src
COPY Cargo.toml Cargo.lock Makefile ./
COPY src src
COPY scripts/abi_check.py scripts/
ARG CARGO_BUILD_JOBS
RUN make build && python3 scripts/abi_check.py bin/cliproxy-usage-telemetry-v*.so

FROM eceasy/cli-proxy-api:${CPA_TAG} AS bundle
COPY --from=plugin /src/bin/cliproxy-usage-telemetry-v*.so /CLIProxyAPI/plugins/linux/amd64/

# The runner has no Docker daemon, so the proxy runs inside the build: BuildKit is the only place to execute it.
FROM bundle AS smoke
ARG CPA_TAG
COPY scripts/smoke-config.yaml /CLIProxyAPI/config.yaml
COPY tests/fixtures/models-dev-sample.json /CLIProxyAPI/models-dev.json
COPY scripts/check_log.sh scripts/check_models.sh scripts/check_usage.sh /usr/local/bin/
# BuildKit runs without a process sandbox: a process left in the background outlives the step and keeps its port,
# so each run takes a random port, requires its own proxy to still be alive, and stops it.
RUN port=$(shuf -i 20000-60000 -n 1); [ -n "${port}" ] || exit 1; \
    sed -i "s/^port: .*/port: ${port}/" /CLIProxyAPI/config.yaml; \
    export CLIPROXY_USAGE_KEYS=smoke-usage-key; \
    ./CLIProxyAPI -config /CLIProxyAPI/config.yaml > /tmp/proxy.log 2>&1 & pid=$!; \
    for _ in $(seq 1 30); do grep -q 'prices refreshed' /tmp/proxy.log && break; sleep 1; done; \
    rc=0; check_log.sh "${CPA_TAG}" < /tmp/proxy.log && check_models.sh "${port}" && check_usage.sh "${port}" || rc=1; \
    kill -0 "${pid}" 2>/dev/null || { tail -20 /tmp/proxy.log; echo "smoke failed: proxy exited" >&2; rc=1; }; \
    kill "${pid}" 2>/dev/null; exit "${rc}"

# Default target. The mount makes the smoke stage a dependency without adding anything to the image,
# so a failing smoke means no image exists to push.
FROM bundle
RUN --mount=type=bind,from=smoke,source=/tmp/proxy.log,target=/mnt/proxy.log true
