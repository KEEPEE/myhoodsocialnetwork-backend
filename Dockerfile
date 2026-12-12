# syntax=docker/dockerfile:1
# MYHSN-149: self-host image for the MyHoodSocialNetwork node (`myhsn-node`).
#
# Multi-stage build:
#   builder  — Rust toolchain, compiles the release binary.
#   runtime  — small debian-slim image with ONLY the binary; runs as non-root.
#
# The node is a single self-contained binary: fonts for the finance invoice
# PDF are embedded at compile time (include_bytes!), SQLite is bundled
# (rusqlite "bundled"), TLS uses rustls. Nothing else has to be copied.
#
# Build:   docker build -t myhsn-node:latest .
# Run:     see docker-compose.yml / docs/SELF-HOST-EN.md

# --------------------------------------------------------------------------
# Stage 1: builder
# --------------------------------------------------------------------------
FROM rust:1.100.0-slim-bookworm AS builder

# rust:1.100.0-slim-bookworm = same rust 1.100.0 as repo-130 CI (workspace deps need >=1.89
# MSRV), but bookworm-based (glibc 2.36) to match the debian:bookworm-slim runtime below — the
# plain rust:1.100.0-slim tag is trixie (glibc 2.41) and its binary would not run on bookworm.
WORKDIR /build

# Full source copy (.dockerignore keeps target/ and data out of the context).
COPY . .

# The workspace package is named `node`; the binary we ship is `myhsn-node`.
# Default features (module-hello, module-finance) are kept — the binary
# contains every module the distribution ships.
RUN cargo build --release --bin myhsn-node -p node

# --------------------------------------------------------------------------
# Stage 2: runtime (small, non-root)
# --------------------------------------------------------------------------
FROM debian:bookworm-slim AS runtime

# ca-certificates: the node can download the LiveKit addon over HTTPS when
# [calls].mode = "managed" (default mode is "off").
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Non-root user; the node only needs to read its config and write its
# data_dir (mounted volume) — no shell, no package manager in the image.
RUN useradd --system --create-home --uid 10001 --home-dir /home/myhsn myhsn \
    && mkdir -p /data /etc/myhsn \
    && chown -R myhsn:myhsn /data /home/myhsn

COPY --from=builder /build/target/release/myhsn-node /usr/local/bin/myhsn-node

# Config file location (env MYHSN_NODE_CONFIG; see config/node.selfhost.example.toml).
ENV MYHSN_NODE_CONFIG=/etc/myhsn/node.toml \
    RUST_LOG=info

# Default node listen port (config/node.toml listens on 0.0.0.0:8123).
EXPOSE 8123

# SQLite database + ephemeral media blobs live under data_dir (/data in the
# sample self-host config). Declare it as a volume so `docker compose` /
# `docker run -v` persist node state across container recreation.
VOLUME ["/data"]

USER myhsn
WORKDIR /home/myhsn

ENTRYPOINT ["/usr/local/bin/myhsn-node"]