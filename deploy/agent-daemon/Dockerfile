FROM rust:1.97.1-slim-bookworm@sha256:2775a09d208ff0d7c1f50490c45b62db929e87ba1dcbc3f2132ac71a704bcdd3 AS builder
RUN apt-get update && apt-get install -y --no-install-recommends curl make g++ cmake perl pkg-config \
    && ! command -v python3
WORKDIR /src

FROM builder AS tools
ARG TARGETARCH
# Keep the Bot's tools outside the persistent home. Verify each release before extraction.
RUN <<'EOF'
set -eu
case "$TARGETARCH" in
    arm64)
        arch=aarch64
        mise_arch=arm64
        mise_sha=a35e582652881e3ac524b58ee628756723bb9347c3cded9e6252292e8a925db2
        uv_sha=1340e62da1ee3c1109764340e1247e8a1a232c30dde4a0f0548976dcaa90f06d
        python_sha=e90de3ba83ab6cc4068bdd5fafcd6be9ebc8acf88dd720dfe6f9db166fd908dc
        ;;
    amd64)
        arch=x86_64
        mise_arch=x64
        mise_sha=49594965d3df2023a1080e4f67be8cb2ec8d54ebbe13ac24d2ecfc5b179aa010
        uv_sha=7c0c8069053e6e99e5911ff32b916be571f3419cd8e11bd28fb7da2c7dcaa553
        python_sha=bf44c6afeabc8926086eaf00fcc98fadece6e74194989231186225e31e57773f
        ;;
    *) echo "Unsupported architecture: $TARGETARCH" >&2; exit 1 ;;
esac
download() {
    curl --fail --location --proto '=https' --retry 3 -o archive.tar.gz "https://github.com/$1"
    echo "$2  archive.tar.gz" | sha256sum -c -
}
mkdir -p /opt/desktop/bin
download "jdx/mise/releases/download/v2026.3.10/mise-v2026.3.10-linux-$mise_arch.tar.gz" "$mise_sha"
tar -xzf archive.tar.gz -C /opt/desktop/bin --strip-components=2 mise/bin/mise
download "astral-sh/uv/releases/download/0.11.1/uv-$arch-unknown-linux-gnu.tar.gz" "$uv_sha"
tar -xzf archive.tar.gz -C /opt/desktop/bin --strip-components=1 "uv-$arch-unknown-linux-gnu/uv"
download "astral-sh/python-build-standalone/releases/download/20260320/cpython-3.13.12%2B20260320-$arch-unknown-linux-gnu-install_only_stripped.tar.gz" "$python_sha"
tar -xzf archive.tar.gz -C /opt/desktop
EOF

# Bookworm's Openbox session helpers depend on system Python. The executor
# starts only the native window manager, with its default theme and config.
FROM builder AS openbox
RUN apt-get download openbox && dpkg-deb -x openbox_*.deb /openbox

FROM builder AS build
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY apps/agent-daemon apps/agent-daemon
COPY apps/bot-screen-executor apps/bot-screen-executor
COPY apps/metheus/src-tauri/Cargo.toml apps/metheus/src-tauri/Cargo.toml
# Cargo resolves the desktop workspace member, but does not build it.
RUN mkdir apps/metheus/src-tauri/src && touch apps/metheus/src-tauri/src/main.rs
RUN cargo build --locked --release --no-default-features --bins \
    -p metheus-agent-daemon -p metheus-bot-screen-executor

FROM debian:bookworm-slim
# dbus-x11 satisfies GTK without systemd. Drop apt and its seccomp dependency
# after installation. Docker applies the Chromium profile on the host.
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates tini xvfb xdotool chromium chromium-sandbox dbus-x11 \
        libobrender32v5 libobt2v5 libstartup-notification0 libsm6 libxcursor1 libxi6 \
        fonts-dejavu-core fonts-liberation fonts-wqy-zenhei \
    && rm -rf /var/lib/apt/lists/* \
    && dpkg --purge apt libseccomp2
# Layer export can truncate directory timestamps to seconds. Build the cache
# at that precision so simultaneous first opens need not rescan system fonts.
RUN find /usr/share/fonts /usr/local/share/fonts -type d -exec sh -c 'touch -d "@$(stat -c %Y "$1")" "$1"' _ {} \; \
    && fc-cache -f
RUN useradd -u 12000 -U -d /home/daemon -s /bin/bash metheus \
    && install -d -m 1777 /tmp/.X11-unix \
    && install -d -m 0700 -o metheus -g metheus /home/daemon /home/daemon/tls \
        /home/daemon/.metheus /home/daemon/.config /home/daemon/.config/metheus
COPY --from=openbox /openbox/usr/bin/openbox /usr/bin/
COPY --from=openbox /openbox/etc/xdg/openbox/*.xml /etc/xdg/openbox/
COPY --from=openbox /openbox/usr/share/themes/Clearlooks /usr/share/themes/Clearlooks/
COPY --from=openbox /openbox/usr/share/doc/openbox/copyright /usr/share/doc/openbox/
COPY apps/bot-screen-executor/chromium-policy.json /etc/chromium/policies/managed/metheus.json
COPY --from=tools /opt/desktop/ /opt/desktop/
COPY --from=build /src/target/release/metheus-agent-daemon /src/target/release/pair-device \
    /src/target/release/metheus-bot-screen-executor /usr/local/bin/
COPY LICENSE /usr/share/doc/metheus/
USER metheus
ENV HOME=/home/daemon PATH=/opt/desktop/bin:/opt/desktop/python/bin:$PATH LANG=C.UTF-8
EXPOSE 8443
ENTRYPOINT ["tini", "--", "metheus-agent-daemon"]
CMD ["--https-listen", "0.0.0.0:8443", "--tls-cert", "/home/daemon/tls/server.pem", "--no-self-update", "--host-tools", "--bot-screen-executor", "/usr/local/bin/metheus-bot-screen-executor"]
