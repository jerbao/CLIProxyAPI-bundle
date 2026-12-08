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
COPY scripts/check_log.sh scripts/check_models.sh /usr/local/bin/
RUN ./CLIProxyAPI -config /CLIProxyAPI/config.yaml > /tmp/proxy.log 2>&1 & \
    for _ in $(seq 1 30); do grep -q 'prices refreshed' /tmp/proxy.log && break; sleep 1; done; \
    check_log.sh "${CPA_TAG}" < /tmp/proxy.log && check_models.sh

# Default target. The mount makes the smoke stage a dependency without adding anything to the image,
# so a failing smoke means no image exists to push.
FROM bundle
RUN --mount=type=bind,from=smoke,source=/tmp/proxy.log,target=/mnt/proxy.log true
