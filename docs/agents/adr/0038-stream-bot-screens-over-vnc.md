# Stream Bot Screens over VNC through the Agent Daemon

## Status

Accepted. Builds on [ADR 0034](0034-pause-bot-computer-automation-during-takeover.md) and [ADR 0027](0027-proxy-daemon-traffic-through-tauri-ipc.md).

## Decision

Full JPEG frames over SSE gave about four frames a second and slow, jerky **Takeover**. Each **Bot Screen** instead runs its own TigerVNC Xvnc as its X server, listening only on a private Unix socket. The **Agent Daemon** relays the standard RFB stream to paired devices over their existing connection, and the desktop app renders it with a bundled noVNC. RFB replaces both the JPEG stream and XTEST input injection. Its client input is limited to key, pointer and clipboard messages, so the daemon can enforce ADR 0034 while relaying. The daemon forwards input only from the current **Takeover** holder, and only after it has established that the **Bot**'s automation has stopped. Single screenshots remain for the model's screenshot tool and the drawer thumbnail.

## Considered Options

- **KasmVNC.** Rejected. Its protocol is not standard RFB, so the daemon cannot filter input in transit. It also brings its own web server and password file, and WebRTC does not work in the Linux WebView.
- **Selkies.** Deferred. Video encoding needs WebCodecs support that the macOS and Linux WebViews lack, software encoding costs CPU, and its single-session design would have to be reworked for per-Bot screens and daemon authorization. Revisit if users need to watch video-like content.
- **Improving the JPEG stream.** Rejected because it would reinvent RFB.
