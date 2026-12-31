# syntax=docker/dockerfile:1
# Build with repository root as context. The adjacent ignore file is an allowlist.
FROM rust:1.97-bookworm AS builder
WORKDIR /plugins
COPY plugins/ ./
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo build --locked --release --package gatepine-plugin-examples \
        --bin gatepine-auth --bin gatepine-meter --bin gatepine-plugin

FROM debian:bookworm-slim
LABEL org.opencontainers.image.title="GatePine local plugin examples" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.source="https://github.com/xjfyt/GatePine"
COPY --from=builder /plugins/target/release/gatepine-auth /plugins/target/release/gatepine-meter /plugins/target/release/gatepine-plugin /usr/local/bin/
COPY LICENSE /usr/share/doc/gatepine-plugins/LICENSE
# Named volumes at the parents inherit these private children on first use.
RUN install -d -o 10001 -g 10001 -m 0700 /run/gatepine/sockets /state/meter
USER 10001:10001
