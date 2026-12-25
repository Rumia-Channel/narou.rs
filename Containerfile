# syntax=docker/dockerfile:1.7
#
# narou.rs OCI image (Docker / BuildKit / rootless Podman).
#
# Build (defaults to the GPL variant with the embedded browser EPUB engine):
#   podman build -t ghcr.io/rumia-channel/narou-rs:local .
#   docker build -f Containerfile -t ghcr.io/rumia-channel/narou-rs:local .
#
# Variants:
#   --build-arg VARIANT=gpl       (default) links AozoraEpub3_Lite (GPL-3.0-only),
#                                 builds transfer + browser EPUB WASM and embeds both.
#   --build-arg VARIANT=standard  BSD-2-Clause build without the GPL engine;
#                                 embeds transfer WASM only, browser EPUB stays unavailable.
#   --build-arg FEATURES='lite,...' overrides the cargo feature list; it must stay
#                                 consistent with VARIANT (lite/worker-runtime = GPL).
#   --build-arg RELEASE_BUILD=1   marks the binary as a release build (clean version).
#   --build-arg VERSION=0.7.6 REVISION=<sha> LICENSES=GPL-3.0-only  OCI labels.
#
# The build stage compiles for the target platform selected by --platform (buildx /
# podman) or the host architecture for a plain `podman build`. Cross-architecture
# builds therefore run the target-architecture Rust/Node toolchain (under QEMU when
# the builder is emulated); the CI workflow runs each architecture natively instead.

ARG RUST_IMAGE=rust:1-bookworm
ARG NODE_IMAGE=node:24-bookworm-slim
ARG RUNTIME_IMAGE=debian:stable-slim
ARG VARIANT=gpl
ARG FEATURES=
ARG RELEASE_BUILD=0
ARG VERSION=0.0.0-dev
ARG REVISION=unknown
ARG LICENSES=GPL-3.0-only

# Only the node binary is taken from the official Node image; it is used to run
# scripts/build-*-wasm.mjs and the artifact manifest checks.
FROM ${NODE_IMAGE} AS node

FROM ${RUST_IMAGE} AS builder
ARG VARIANT=gpl
ARG FEATURES=
ARG RELEASE_BUILD=0
ARG TARGETARCH

WORKDIR /app
ENV CARGO_NET_RETRY=10 \
    CARGO_HTTP_MULTIPLEXING=false \
    CARGO_INCREMENTAL=0

COPY --from=node /usr/local/bin/node /usr/local/bin/node

# Install wasm-bindgen-cli at the version locked in Cargo.lock. This layer only
# depends on Cargo.lock, so Docker/Podman layer caches keep it across source edits.
COPY Cargo.lock /app/Cargo.lock
RUN set -eu; \
    version="$(tr -d '\r' < /app/Cargo.lock | sed -n '/^name = "wasm-bindgen"$/{n;s/^version = "\(.*\)"$/\1/p;}' | head -n1)"; \
    test -n "${version}"; \
    echo "Installing wasm-bindgen-cli ${version}"; \
    cargo install wasm-bindgen-cli --version "${version}" --locked

# Fetch every dependency (including git and vendored path crates) in a layer that
# only changes when a manifest or the lockfile changes.
# cargo fetch only needs manifest parsing, but cargo still requires every declared
# target entry file to exist, so copy the manifests, target entry points and the
# vendored path crates (vendor/) before fetching.
COPY Cargo.toml Cargo.lock /app/
COPY src/lib.rs src/main.rs /app/src/
COPY src/bin/ /app/src/bin/
COPY worker_entry/Cargo.toml /app/worker_entry/Cargo.toml
COPY worker_entry/src/lib.rs /app/worker_entry/src/lib.rs
COPY relay/Cargo.toml /app/relay/Cargo.toml
COPY relay/src/lib.rs relay/src/main.rs /app/relay/src/
COPY transfer_wasm/Cargo.toml /app/transfer_wasm/Cargo.toml
COPY transfer_wasm/src/lib.rs /app/transfer_wasm/src/lib.rs
COPY epub_wasm/Cargo.toml /app/epub_wasm/Cargo.toml
COPY epub_wasm/src/lib.rs /app/epub_wasm/src/lib.rs
COPY vendor/ /app/vendor/
RUN rustup target add wasm32-unknown-unknown \
 && cargo fetch --locked

COPY . .

# Build the WASM artifacts and then the Linux release binaries. The cargo target
# directory is a per-architecture BuildKit cache mount; only the finished binaries,
# resources and notices are copied out into the image layer.
RUN --mount=type=cache,id=narou-target-${TARGETARCH:-native},target=/app/target \
    set -eu; \
    case "${VARIANT}" in gpl|standard) ;; *) echo "VARIANT must be gpl or standard (got '${VARIANT}')" >&2; exit 2 ;; esac; \
    if [ -n "${FEATURES}" ]; then features="${FEATURES}"; \
    elif [ "${VARIANT}" = "gpl" ]; then features="lite"; \
    else features=""; fi; \
    case " ${features} " in \
      *" worker-runtime "*|*" lite "*) features_gpl=1 ;; \
      *) features_gpl=0 ;; \
    esac; \
    if [ "${VARIANT}" = "gpl" ] && [ "${features_gpl}" != "1" ]; then echo "VARIANT=gpl requires the lite feature (FEATURES='${features}')" >&2; exit 2; fi; \
    if [ "${VARIANT}" = "standard" ] && [ "${features_gpl}" = "1" ]; then echo "VARIANT=standard must not enable lite/worker-runtime (FEATURES='${features}'); use VARIANT=gpl" >&2; exit 2; fi; \
    echo "Building narou.rs: variant=${VARIANT} features=${features:-<default>} arch=${TARGETARCH:-$(dpkg --print-architecture)} release_build=${RELEASE_BUILD}"; \
    node scripts/build-transfer-wasm.mjs --install-bindgen --assert-lean; \
    node scripts/build-transfer-wasm.mjs --verify; \
    if [ "${features_gpl}" = "1" ]; then \
      node scripts/build-epub-wasm.mjs --install-bindgen; \
      node scripts/build-epub-wasm.mjs --verify; \
    fi; \
    export NAROU_RS_REQUIRE_TRANSFER_ARTIFACTS=1; \
    if [ "${features_gpl}" = "1" ]; then export NAROU_RS_REQUIRE_EPUB_ARTIFACTS=1; else export NAROU_RS_REQUIRE_EPUB_ARTIFACTS=0; fi; \
    if [ "${RELEASE_BUILD}" = "1" ]; then export NAROU_RS_RELEASE_BUILD=1; fi; \
    set -- --locked --release --bin narou_rs --bin narou_rs_backup --bin narou_rs_login --bin narou_rs_mcp; \
    if [ -n "${features}" ]; then set -- "$@" --features "${features}"; fi; \
    cargo build "$@"; \
    rm -rf /out; \
    mkdir -p /out/bin /out/docs; \
    for bin in narou_rs narou_rs_backup narou_rs_login narou_rs_mcp; do install -m 0755 "target/release/${bin}" "/out/bin/${bin}"; done; \
    cp -R webnovel /out/bin/webnovel; \
    cp -R preset /out/bin/preset; \
    rm -f /out/bin/preset/AozoraEpub3.ini /out/bin/preset/custom_chuki_tag.txt; \
    cp LICENSE README.md /out/docs/; \
    if [ "${features_gpl}" = "1" ]; then cp Third-Party-License.md /out/docs/Third-Party-License.md; \
    else cp Third-Party-License-non-GPL.md /out/docs/Third-Party-License.md; fi; \
    printf '%s\n' "${VARIANT}" > /out/variant; \
    test -x /out/bin/narou_rs; \
    test -f /out/bin/webnovel/ncode.syosetu.com.yaml; \
    test -f /out/bin/preset/AozoraEpub3.ini.default; \
    echo "narou.rs ${VARIANT} build staged in /out"

FROM ${RUNTIME_IMAGE} AS runtime
ARG VARIANT=gpl
ARG VERSION=0.0.0-dev
ARG REVISION=unknown
ARG LICENSES=GPL-3.0-only

LABEL org.opencontainers.image.title="narou.rs" \
      org.opencontainers.image.description="narou.rs native web server and CLI (Japanese web-novel manager and EPUB converter)" \
      org.opencontainers.image.source="https://github.com/Rumia-Channel/narou.rs" \
      org.opencontainers.image.url="https://github.com/Rumia-Channel/narou.rs" \
      org.opencontainers.image.documentation="https://github.com/Rumia-Channel/narou.rs/blob/develop/docs/container.md" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.licenses="${LICENSES}" \
      org.opencontainers.image.base.name="docker.io/library/debian:stable-slim" \
      io.github.narou-rs.variant="${VARIANT}"

# Runtime tools: CA certificates for HTTPS (reqwest/curl) and curl + wget because
# the native HTTP client falls back to them for sites that require a browser-like
# transfer. tzdata lets operators select TZ=Asia/Tokyo; the Rust code embeds its
# own chrono-tz database. No compilers or source trees are shipped.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl wget tzdata \
 && rm -rf /var/lib/apt/lists/*

# Non-root runtime user (numeric UID/GID 10001) and the writable/persistent
# directories. /opt/narou-rs stays root-owned and read-only to the runtime user.
RUN set -eu; \
    groupadd --gid 10001 narou; \
    useradd --uid 10001 --gid 10001 --no-create-home --home-dir /data --shell /usr/sbin/nologin narou; \
    install -d -o 10001 -g 10001 -m 0750 /data /data/library /config /cache; \
    chown 10001:10001 /tmp; \
    chmod 1777 /tmp; \
    install -d -o 0 -g 0 -m 0755 /opt/narou-rs /opt/narou-rs/bin /opt/narou-rs/docs

# Layout: /opt/narou-rs/bin holds the four binaries plus webnovel/ and preset/ next
# to narou_rs (the binary resolves its resources from the directory of the real
# executable). /usr/local/bin holds symlinks so `narou_rs`, `narou_rs_backup`,
# `narou_rs_login` and `narou_rs_mcp` are on PATH. Web UI assets and the WASM
# artifacts are compiled into narou_rs; no runtime target/ directory is required.
COPY --from=builder /out/bin/ /opt/narou-rs/bin/
COPY --from=builder /out/docs/ /opt/narou-rs/docs/
RUN set -eu; \
    for bin in narou_rs narou_rs_backup narou_rs_login narou_rs_mcp; do \
      ln -s "/opt/narou-rs/bin/${bin}" "/usr/local/bin/${bin}"; \
    done; \
    chmod -R a+rX,go-w /opt/narou-rs; \
    test -x /usr/local/bin/narou_rs; \
    test -f /opt/narou-rs/bin/webnovel/ncode.syosetu.com.yaml; \
    test -f /opt/narou-rs/bin/preset/AozoraEpub3.ini.default

# Image defaults for the server profile. No credentials, tokens or S3 keys are
# baked in: real deployments pass S3_* and NAROU_WEB_PASSWORD (or a password file)
# at run time. Without S3 configuration the server profile fails closed; set
# NAROU_RS_CONTENT_BACKEND=sqlite and NAROU_RS_ASSET_BACKEND=local for a local-only
# test instance. Binding 0.0.0.0 without Basic credentials is refused unless
# NAROU_ALLOW_NO_PASSWORD=1 is set explicitly for an authenticated reverse proxy.
ENV NAROU_RS_PROFILE=server \
    NAROU_RS_BIND=0.0.0.0 \
    NAROU_RS_PORT=8080 \
    NAROU_RS_LIBRARY=/data/library \
    NAROU_RS_CONFIG_DIR=/config \
    NAROU_RS_CACHE_DIR=/cache \
    NAROU_RS_TMP_DIR=/tmp \
    TMPDIR=/tmp \
    HOME=/data \
    LANG=C.UTF-8 \
    NAROU_RS_DISABLE_SELF_UPDATE=1

EXPOSE 8080
VOLUME ["/data", "/config", "/cache", "/tmp"]
STOPSIGNAL SIGTERM
USER 10001:10001
WORKDIR /data/library

# Liveness only: /healthz does not touch storage. Readiness (/readyz) and build
# information (/version) are unauthenticated too and are checked by CI/deployment
# probes. Override HEALTHCHECK if NAROU_RS_PORT is changed at run time.
HEALTHCHECK --interval=15s --timeout=5s --start-period=30s --retries=5 \
  CMD curl -fsS --noproxy '*' --max-time 4 "http://127.0.0.1:${NAROU_RS_PORT:-8080}/healthz" >/dev/null || exit 1

# exec-form CMD: narou_rs becomes PID 1 and receives SIGTERM directly for graceful
# shutdown. `docker run IMAGE narou_rs --version` or `... narou_rs_backup --help`
# runs the helper commands explicitly.
CMD ["narou_rs", "web", "--no-browser"]
