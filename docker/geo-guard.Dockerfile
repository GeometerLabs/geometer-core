# syntax=docker/dockerfile:1.7
#
# Multi-stage, multi-architecture container build for `geo-guard`
# (`adapters/boundaries/guard`), the authenticating HTTP tool proxy and MCP
# gateway enforcing pinned Geometer policy bundles with a durable store and
# sequenced evidence ledger.
#
# Build from the repository root (`geometer-core`):
#   docker buildx build \
#     --platform linux/amd64,linux/arm64 \
#     -f docker/geo-guard.Dockerfile \
#     -t ghcr.io/geometerlabs/geo-guard:0.1.0 .
#
# Optional enterprise release build with embedded licence public keys (public
# keys only — never private keys; see `adapters/boundaries/guard/build.rs`):
#   docker buildx build \
#     --secret id=licence_keys,src=/path/to/production-licence-keys.txt \
#     -f docker/geo-guard.Dockerfile .

ARG RUST_VERSION=1.96.1

# -----------------------------------------------------------------------------
# Stage 1: Builder — compiles the exact `geo-guard` binary target with locked
# dependencies and strips debug symbols for a lean runtime layer.
# -----------------------------------------------------------------------------
FROM rust:${RUST_VERSION}-bookworm AS builder

WORKDIR /src

# Copy full Cargo workspace so `Cargo.lock` resolves deterministically under
# `--locked` (including path crates `geo-contracts`, `geo-rules`, `geo-gateway`,
# `geo-evidence`, `geo-mcp-relay`, and `geo-verify`).
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
COPY adapters ./adapters
COPY apps ./apps
COPY tools ./tools

# Compile the release `geo-guard` binary (never enables `test-hooks`).
# When an optional BuildKit secret named `licence_keys` is mounted at
# `/run/secrets/licence_keys`, `adapters/boundaries/guard/build.rs` embeds those
# production public keys; otherwise it uses the committed placeholder (open-source
# build with no lease restriction).
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=secret,id=licence_keys,dst=/run/secrets/licence_keys,required=false \
    set -eux; \
    if [ -s /run/secrets/licence_keys ]; then \
        export GEO_GUARD_LICENCE_KEYS=/run/secrets/licence_keys; \
    fi; \
    cargo build --release --locked --package geo-guard --bin geo-guard; \
    strip /src/target/release/geo-guard; \
    /src/target/release/geo-guard --version

# -----------------------------------------------------------------------------
# Stage 2: Minimal non-root runtime image (UID/GID 10001).
#
# Uses `debian:bookworm-slim` with `ca-certificates` (required by
# `rustls-native-certs` when validating TLS certificates of live upstream
# providers) and zero extra runtime tools. Health checks use the built-in
# `geo-guard health` subcommand directly without needing curl or a shell.
# -----------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

ARG GEO_GUARD_UID=10001
ARG GEO_GUARD_GID=10001

# Install system root CA certificates for TLS verification to upstream providers
# and create the unprivileged `geoguard` user plus config/state directories.
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends ca-certificates; \
    rm -rf /var/lib/apt/lists/*; \
    groupadd --gid "${GEO_GUARD_GID}" --system geoguard; \
    useradd --uid "${GEO_GUARD_UID}" --gid "${GEO_GUARD_GID}" --system \
        --home-dir /var/lib/geo-guard --no-create-home --shell /usr/sbin/nologin geoguard; \
    install -d -o "${GEO_GUARD_UID}" -g "${GEO_GUARD_GID}" -m 0750 /etc/geo-guard /var/lib/geo-guard

# Place binary at `/usr/local/bin/geo-guard` to match Geometer deploy bundles.
COPY --from=builder --chown=0:0 --chmod=0755 /src/target/release/geo-guard /usr/local/bin/geo-guard

LABEL org.opencontainers.image.title="geo-guard" \
      org.opencontainers.image.description="Geometer Guard runtime: authenticating HTTP tool proxy and MCP gateway enforcing pinned policy bundles" \
      org.opencontainers.image.source="https://github.com/GeometerLabs/geometer-core" \
      org.opencontainers.image.licenses="Apache-2.0" \
      org.opencontainers.image.vendor="Geometer Labs"

# Default configuration location; override via `GEO_GUARD_CONFIG` or `--config`.
ENV GEO_GUARD_CONFIG=/etc/geo-guard/guard.toml

# 8080: agent proxy listener
# 8081: unauthenticated health listener (/healthz, /readyz)
# 8082: admin listener (bind loopback 127.0.0.1:8082 by default)
EXPOSE 8080 8081 8082

# `geo-guard run` traps SIGTERM to enter draining state and finish in-flight calls cleanly.
STOPSIGNAL SIGTERM

# Drop all root privileges permanently before executing.
USER 10001:10001

WORKDIR /var/lib/geo-guard

# Built-in readiness probe (zero shell, zero curl): exits 0 only when `/readyz`
# returns HTTP 200 (proxy alive, active policy loaded, tripwires passing, not draining).
HEALTHCHECK --interval=15s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/geo-guard", "health", "127.0.0.1:8081/readyz"]

ENTRYPOINT ["/usr/local/bin/geo-guard"]
CMD ["run", "--config", "/etc/geo-guard/guard.toml"]
