# Agent Daemon on private Linux

Use one dedicated, unprivileged account per trust boundary. Every paired device can change settings. Host file and shell tools are on by default. Bot shell commands run as the daemon user and can access that account’s files, including credentials and browser sessions. To disable the host target, pass `--host-tools=false` or set `METHEUS_HOST_TOOLS=false`.

Use plain HTTP only on a trusted private network. Anyone who can observe traffic can read the device token, conversations and Takeover input. A stolen token can control Bots and run commands on the host. For encryption or Vault credential delivery to a Target Device shell, [enable HTTPS](#optional-https).

## First start on Linux

For a remote Linux host, build from the repository root with the pinned Rust toolchain. On Debian Bookworm, install `tigervnc-standalone-server openbox xdotool chromium chromium-sandbox fonts-dejavu-core fonts-liberation fonts-wqy-zenhei` and allow unprivileged user namespaces for Bot Screens. Install `mise`, `uv` and project Python on the service account’s `PATH` as needed.

```sh
cargo build --locked --release --no-default-features --bins \
  -p metheus-agent-daemon -p metheus-bot-screen-executor
sudo install -m 755 target/release/{metheus-agent-daemon,pair-device,metheus-bot-screen-executor} /usr/local/bin/
sudo install -Dm644 apps/bot-screen-executor/chromium-policy.json /etc/chromium/policies/managed/metheus.json
metheus-agent-daemon --remote-listen 10.0.0.5:8766 \
  --no-self-update --bot-screen-executor /usr/local/bin/metheus-bot-screen-executor
```

Replace `10.0.0.5` with the host’s private IP. The managed policy applies system-wide and blocks the DevTools frontend while allowing the executor’s debugging connection. Omit `--bot-screen-executor` and graphical setup for a chat-only host. See [startup options](../../apps/agent-daemon/README.md) for separate `--tls-key`, Workspace, Vault and environment overrides.

## Docker alternative

Build from the repository root on Linux arm64 or amd64. Keep the hostname and both named volumes stable across replacements.

**Publish only on loopback or a trusted private interface.** The example uses loopback for a desktop on the Docker host. For LAN access, replace `127.0.0.1` with the host’s private IP and restrict inbound traffic to trusted devices. Publishing `-p 8766:8766` can expose the daemon on public interfaces. Docker’s userland proxy can rewrite a public peer address to a private bridge address, so the daemon’s private-address check cannot protect a publicly published port.

```sh
docker build -f deploy/agent-daemon/Dockerfile -t metheus:local .
docker volume create metheus-home
docker volume create metheus-vault
docker run -d --name metheus --hostname metheus --shm-size=1g \
  --cap-drop ALL --security-opt no-new-privileges \
  --security-opt seccomp=deploy/agent-daemon/browser-seccomp.json \
  -p 127.0.0.1:8766:8766 \
  --mount type=volume,src=metheus-home,dst=/home/daemon/.metheus \
  --mount type=volume,src=metheus-vault,dst=/home/daemon/.config/metheus \
  metheus:local
```

The image runs `tini -- metheus-agent-daemon` and serves plain HTTP on `0.0.0.0:8766` inside Docker. Docker arguments replace the entire default flag list. To disable host tools while keeping the other defaults, add `-e METHEUS_HOST_TOOLS=false` before `metheus:local`. The image omits Recall and includes `mise`, `uv` and user-project Python on `PATH`. Name the Agent Workspace explicitly when asking a Bot to use shell or file tools, for example “Run `uv venv --python python3 .venv` in the Agent Workspace.” Persist additional tool caches separately if needed.

Docker reads [browser-seccomp.json](browser-seccomp.json) on the host. It extends the [Moby 27.5.1 default](https://github.com/moby/moby/blob/v27.5.1/profiles/seccomp/default.json) under [Apache-2.0](browser-seccomp.LICENSE) with Chromium’s namespace `clone` and `unshare` flags and `chroot`. Keep the Chromium sandbox enabled and user namespaces available.

## Optional HTTPS

Use a certificate covering the host name or IP the desktop will use. Trust its issuing CA on every device. As the daemon user, combine the PEM chain (leaf first) and matching unencrypted private key outside the checkout.

```sh
install -d -m 700 "$HOME/tls"
(umask 077 && cat /path/fullchain.pem /path/privkey.pem > "$HOME/tls/server.pem")
chmod 400 "$HOME/tls/server.pem"
```

On Linux, append `--tls-cert "$HOME/tls/server.pem"` to the launch command. For Docker, copy the file with `sudo install -o 12000 -g 12000 -m 400 -D "$HOME/tls/server.pem" /etc/metheus/server.pem` and add these options before `metheus:local` in `docker run`.

```sh
  --mount type=bind,src=/etc/metheus/server.pem,dst=/home/daemon/tls/server.pem,readonly \
  -e METHEUS_TLS_CERT=/home/daemon/tls/server.pem
```

The same port now speaks HTTPS only. Use the matching `https://` URL below.

## Pair and operate

1. First start creates Daemon Home (`~/.metheus`) and its Workspace. Check `curl -fsS http://127.0.0.1:8766/health` (or substitute the host’s private address) for `metheus-agent-daemon` and record `instanceId`. Keep the default administrative listener `127.0.0.1:8765` private.
2. As the same user, run `pair-device "My desktop"` or `docker exec metheus pair-device "My desktop"`. The Rust CLI checks daemon identity on loopback. In the desktop’s Remote tab, enter the base URL (for example `http://127.0.0.1:8766` or `http://10.0.0.5:8766`) and one-time code, then configure a provider in Settings and send a message. The desktop keeps its token for reconnects.
3. Open a Bot Screen to start its TigerVNC (`Xtigervnc`) desktop with Openbox and sandboxed Chromium. Each screen listens for VNC connections only on a private Unix socket owned by the daemon user. Closing the screen removes the socket. Leave VNC ports closed. Each Bot keeps sign-ins under `~/.metheus/chromium/<bot-id>/` outside the Workspace. Downloads go to `Downloads/<bot-id>/` inside the Workspace (`~/.metheus/workspace` by default). Both directories must be writable. Takeover pauses Bot computer activity until explicit Handback, including across disconnects.

For startup failures check `docker logs metheus` or service logs, PEM ownership and hostname, and port conflicts. For a missing browser, check the policy, user namespaces, seccomp profile and shared memory. If the executor exits, chat and pairing remain available. Restart the daemon to restore screens.

For replacement, run `docker stop -t 30 metheus`, back up Daemon Home and the separate `~/.config/metheus/vault.key` volume securely, then `docker rm metheus`. Repeat `docker run` with the new image, same mounts and hostname. Verify the same `instanceId` and reopen the paired desktop. Never run two daemons against one home.

Run `bash deploy/agent-daemon/smoke.sh metheus:local` with Docker, curl and jq to exercise a fresh image with a local BusyBox provider fixture. The test monitors the Python executable from startup through shutdown and checks that only the requested Bot shell command uses it.
