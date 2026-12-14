# Chromium on Linux Bot Screens

The executor uses Debian’s Chromium binary at `/usr/lib/chromium/chromium` and runs as an unprivileged user. Chromium needs its namespace sandbox. The `bot-screen-executor` job in [ci-bot-screen.yml](../../.github/workflows/ci-bot-screen.yml) runs `mise run test-linux-graphical`, which sets up Docker seccomp and runs the offline tests on TigerVNC’s `Xtigervnc` with Openbox. Install `tigervnc-standalone-server` on Debian. Each Bot Screen has its own X server and a private RFB Unix socket. Both X11 and RFB TCP listeners are disabled.

On a dedicated Bot Computer, install [chromium-policy.json](chromium-policy.json) before starting the executor. This is a **machine-wide** managed Chromium policy. It applies to other Chromium users on the machine too.

```sh
install -Dm644 apps/bot-screen-executor/chromium-policy.json /etc/chromium/policies/managed/metheus.json
```

The policy blocks the DevTools frontend and internal browser URLs. Setting `DeveloperToolsAvailability` to `2` would also prevent the executor from attaching to a page over the private debugging pipe. If the binary or policy is missing, the executor keeps desktop capture available and reports browser tools as unavailable.

The daemon supplies `METHEUS_DAEMON_HOME` and `METHEUS_WORKSPACE`. Each Bot keeps a persistent profile in `$METHEUS_DAEMON_HOME/chromium/<bot-uuid>` and saves downloads in `$METHEUS_WORKSPACE/Downloads/<bot-uuid>`. Closing the last Chromium window leaves the Bot Screen running. A subsequent explicit screen open or browser navigation starts Chromium again.
