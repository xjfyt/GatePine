# syntax=docker/dockerfile:1
FROM --platform=$BUILDPLATFORM node:24-bookworm-slim AS console
WORKDIR /console
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --no-audit --no-fund
COPY web/ ./
RUN npm run build && test -s dist/index.html

FROM rust:1.97-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/ src/
COPY plugins/wire/ plugins/wire/
COPY --from=console /console/dist/ web/dist/
# Recompile the app to take the current console, even when CI restores file mtimes.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    touch build.rs && cargo build --locked --release --bin gatepine && cp /app/target/release/gatepine /gatepine

FROM debian:bookworm-slim
LABEL org.opencontainers.image.title="GatePine" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.source="https://github.com/xjfyt/GatePine"
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=builder /gatepine /usr/local/bin/gatepine
COPY LICENSE /usr/share/doc/gatepine/LICENSE
RUN install -d -o 10001 -g 10001 -m 0700 /data /data/certs /data/sites
ENV GATEPINE_ADMIN=0.0.0.0:9080 GATEPINE_DATA_DIR=/data
USER 10001:10001
WORKDIR /data
VOLUME ["/data"]
EXPOSE 9080/tcp 8080/tcp 8443/tcp 9000/tcp 9000/udp
ENTRYPOINT ["/usr/local/bin/gatepine"]
