FROM rust:1.97.1-slim-bookworm@sha256:2775a09d208ff0d7c1f50490c45b62db929e87ba1dcbc3f2132ac71a704bcdd3 AS builder
RUN apt-get update && apt-get install -y --no-install-recommends python3 make g++ cmake perl pkg-config
WORKDIR /src

FROM builder AS tools
COPY deploy/agent-daemon/runtimes.py ./
RUN python3 -I runtimes.py

# Bookworm's Openbox session helpers depend on system Python. The executor
# starts only the native window manager, with its default theme and config.
FROM builder AS openbox
RUN apt-get download openbox \
    && dpkg-deb -x openbox_*.deb /openbox \
    && dpkg-deb -W --showformat='${Package}\t${Version}\t${source:Package}\t${source:Version}\n' \
        openbox_*.deb > /openbox.tsv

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
COPY deploy/agent-daemon/rust_notices.py deploy/agent-daemon/
COPY deploy/agent-daemon/notices/*.LICENSE deploy/agent-daemon/notices/
RUN python3 -I deploy/agent-daemon/rust_notices.py

FROM debian:bookworm-slim AS runtime
# dbus-x11 satisfies GTK without systemd. Drop apt and its seccomp dependency
# after installation. Docker applies the Chromium profile on the host.
RUN apt-get update && apt-get install -y --no-install-recommends \
        ca-certificates tini tigervnc-standalone-server xdotool chromium chromium-sandbox dbus-x11 \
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
COPY --from=openbox /openbox.tsv /usr/share/doc/metheus/
COPY apps/bot-screen-executor/chromium-policy.json /etc/chromium/policies/managed/metheus.json
COPY --from=tools /opt/desktop/ /opt/desktop/
COPY --from=build /src/target/release/metheus-agent-daemon /src/target/release/pair-device \
    /src/target/release/metheus-bot-screen-executor /usr/local/bin/
COPY LICENSE /usr/share/doc/metheus/
COPY --from=build /notices/ /usr/share/doc/metheus/
COPY deploy/agent-daemon/notices/ /usr/share/doc/metheus/

FROM builder AS inventory
COPY deploy/agent-daemon/test_notices.py ./
RUN --network=none --mount=from=runtime,target=/image python3 -I test_notices.py

FROM runtime
COPY --from=inventory /src/debian.tsv /usr/share/doc/metheus/
USER metheus
ENV HOME=/home/daemon PATH=/opt/desktop/bin:$PATH LANG=C.UTF-8
EXPOSE 8443
ENTRYPOINT ["tini", "--", "metheus-agent-daemon"]
CMD ["--https-listen", "0.0.0.0:8443", "--tls-cert", "/home/daemon/tls/server.pem", "--no-self-update", "--host-tools", "--bot-screen-executor", "/usr/local/bin/metheus-bot-screen-executor"]
