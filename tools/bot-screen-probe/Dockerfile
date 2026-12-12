# Disposable test dependencies only. The probe runs offline as an ordinary user.
ARG BASE=rust:1.97.1-slim-bookworm
FROM ${BASE}
ARG MIRROR=https://deb.debian.org
RUN sed -i "s|http://deb.debian.org|${MIRROR}|g" /etc/apt/sources.list.d/debian.sources \
    && apt-get -o Acquire::Retries=2 -o APT::Update::Error-Mode=any update -qq \
    && DEBIAN_FRONTEND=noninteractive apt-get install --no-install-recommends -y \
        chromium chromium-sandbox dbus-x11 gir1.2-gtk-3.0 python3-gi python3-websocket \
        xauth xdotool xvfb \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 12001 probe \
    && install -d -m 1777 /tmp/.X11-unix
USER probe
WORKDIR /home/probe
