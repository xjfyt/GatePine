# syntax=docker/dockerfile:1
FROM --platform=$BUILDPLATFORM node:24-bookworm-slim AS console
WORKDIR /console
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --no-audit --no-fund
COPY web/ ./
RUN npm run build && test -s dist/index.html

FROM rust:1.97-bookworm AS builder
ARG TARGETARCH
WORKDIR /app
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/ src/
COPY plugins/wire/ plugins/wire/
COPY --from=console /console/dist/ web/dist/
# Recompile the app to take the current console, even when CI restores file mtimes.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,id=gatepine-target-${TARGETARCH},target=/app/target \
    touch build.rs && cargo build --locked --release --bin gatepine && cp /app/target/release/gatepine /gatepine

# Opt-in runtime. Keep the same target-platform build, loader and CA bundle.
FROM debian:bookworm-slim AS compact-files
COPY --from=builder /gatepine /rootfs/usr/local/bin/gatepine
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /rootfs/etc/ssl/certs/ca-certificates.crt
COPY --from=builder /usr/share/doc/ca-certificates/copyright /rootfs/usr/share/doc/ca-certificates/copyright
COPY LICENSE /rootfs/usr/share/doc/gatepine/LICENSE
RUN --mount=type=bind,from=builder,source=/var/lib/dpkg,target=/build-db <<'EOF'
set -eu
case "$(dpkg --print-architecture)" in
    amd64) lib=/lib/x86_64-linux-gnu; loader=/lib64/ld-linux-x86-64.so.2 ;;
    arm64) lib=/lib/aarch64-linux-gnu; loader=/lib/ld-linux-aarch64.so.1 ;;
    *) echo "compact supports Linux amd64 and arm64" >&2; exit 1 ;;
esac
cp -L --parents "$loader" "$lib/libc.so.6" "$lib/libm.so.6" "$lib/libgcc_s.so.1" \
    "$lib/libnss_dns.so.2" "$lib/libnss_files.so.2" "$lib/libresolv.so.2" \
    /etc/nsswitch.conf /etc/host.conf /etc/os-release /rootfs/
cp -L /usr/share/zoneinfo/Etc/UTC /rootfs/etc/localtime
cp -a /usr/share/common-licenses /rootfs/usr/share/
for package in base-files libc6 libgcc-s1 tzdata; do
    cp -L --parents "/usr/share/doc/$package/copyright" /rootfs/
done
manifest=/rootfs/usr/share/doc/gatepine/runtime-packages
dpkg-query -W base-files libc6 libgcc-s1 tzdata > "$manifest"
dpkg-query --admindir=/build-db -W ca-certificates >> "$manifest"
install -d -o 10001 -g 10001 -m 0700 /rootfs/data /rootfs/data/certs /rootfs/data/sites
# Fail the build if new dynamic dependencies are missing from the runtime.
chroot --userspec=10001:10001 /rootfs /usr/local/bin/gatepine --version
EOF

FROM scratch AS compact
LABEL org.opencontainers.image.title="GatePine" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.source="https://github.com/xjfyt/GatePine"
COPY --from=compact-files /rootfs/ /
ENV GATEPINE_ADMIN=0.0.0.0:9080 GATEPINE_DATA_DIR=/data
USER 10001:10001
WORKDIR /data
VOLUME ["/data"]
EXPOSE 9080/tcp 8080/tcp 8443/tcp 9000/tcp 9000/udp
ENTRYPOINT ["/usr/local/bin/gatepine"]

# Leave the existing Debian runtime as the default target.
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
