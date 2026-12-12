FROM rust:1.97.1-bookworm@sha256:0e2bcaef56d041a486784e54104a81aebe0da44bd03019bd70bc0401e42e4a97 AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY apps/agent-daemon apps/agent-daemon
COPY apps/metheus/src-tauri/Cargo.toml apps/metheus/src-tauri/Cargo.toml
# Cargo resolves the desktop workspace member, but does not build it.
RUN mkdir apps/metheus/src-tauri/src && touch apps/metheus/src-tauri/src/main.rs
RUN cargo build --locked --release --no-default-features -p metheus-agent-daemon
COPY deploy/agent-daemon/rust_notices.py deploy/agent-daemon/
COPY deploy/agent-daemon/notices/*.LICENSE deploy/agent-daemon/notices/
RUN python3 -I deploy/agent-daemon/rust_notices.py

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates haproxy python3 \
        python3-pyatspi at-spi2-core libseccomp2 \
        xvfb openbox xterm xfonts-base fonts-dejavu-core dbus-daemon xdotool python3-xlib python3-tk python3-pil \
        chromium chromium-sandbox gir1.2-gtk-3.0 python3-gi fonts-wqy-zenhei \
    && rm -rf /var/lib/apt/lists/*
# Layer export can truncate directory timestamps to seconds. Build the cache
# at that precision so simultaneous first opens need not rescan system fonts.
RUN find /usr/share/fonts /usr/local/share/fonts -type d -exec sh -c 'touch -d "@$(stat -c %Y "$1")" "$1"' _ {} \; \
    && fc-cache -f
COPY deploy/agent-daemon/runtimes.py /tmp/runtimes.py
RUN python3 -I /tmp/runtimes.py && rm /tmp/runtimes.py
RUN useradd -u 12000 -U -d /home/daemon -s /usr/sbin/nologin metheus \
    && useradd -u 12001 -U -d /home/desktop -s /bin/bash desktop \
    && install -d -m 1777 /tmp/.X11-unix \
    && install -d -m 0700 -o desktop -g desktop /home/desktop \
    && install -d -m 0700 -o metheus -g metheus /home/daemon /home/daemon/tls \
        /home/daemon/.metheus /home/daemon/.config/metheus /home/daemon/tmp \
    && umask 077 && printf 'self_update = false\n' > /home/daemon/.metheus/config.toml \
    && chown metheus:metheus /home/daemon/.metheus/config.toml
COPY deploy/agent-daemon/application.py /usr/local/lib/metheus/
COPY deploy/agent-daemon/haproxy.cfg /etc/metheus/haproxy.cfg
COPY deploy/agent-daemon/work.py deploy/agent-daemon/loopback.py /usr/local/lib/metheus/
COPY deploy/agent-daemon/serve.py deploy/agent-daemon/screens.py deploy/agent-daemon/lifecycle.py deploy/agent-daemon/display.py /usr/local/lib/metheus/
COPY deploy/agent-daemon/browser.py deploy/agent-daemon/browser_view.py deploy/agent-daemon/browser_actions.py /usr/local/lib/metheus/
COPY --from=build /src/target/release/metheus-agent-daemon /usr/local/bin/
COPY deploy/agent-daemon/pair-device /usr/local/bin/
COPY LICENSE /usr/share/doc/metheus/
COPY --from=build /notices/ /usr/share/doc/metheus/
COPY deploy/agent-daemon/notices/ /usr/share/doc/metheus/
RUN dpkg-query -W -f='${Package}\t${Version}\t${source:Package}\t${source:Version}\n' > /usr/share/doc/metheus/debian.tsv
# Preserve daemon-only deployments. The documented graphical bootstrap starts
# as UID 0 with SETUID/SETGID only and drops both before serving requests.
USER metheus
ENV HOME=/home/daemon TMPDIR=/home/daemon/tmp \
    METHEUS_BOT_COMPUTER=official \
    METHEUS_BOT_COMPUTER_SOCKET=/home/daemon/bot-computer.sock
EXPOSE 8443
ENTRYPOINT ["python3", "-I", "/usr/local/lib/metheus/serve.py"]
