# Official Agent Daemon container

Build one Linux image from a trusted Metheus checkout. It runs a standalone Agent Daemon and an HTTPS frontend. Closing the desktop app leaves the daemon running. A private executor starts an independent Bot Screen with Openbox and a terminal on demand. The viewer runs in the paired desktop app. The image omits the local Recall model.

See [release checks and platform evidence](acceptance.md), [measured defaults](screen-capacity.md) and [third-party notices and source retrieval](notices/SOURCES.md). The built image keeps the notices under `/usr/share/doc/metheus`.

## First start

Use Docker Engine, a private network such as a VPN, and a DNS name with a certificate trusted by the desktop. Keep the host and the Docker socket private. Allow only your clients to reach the chosen address and port. Never publish this service to the public internet. Docker's default port publication listens on all interfaces, so specify the host's private IPv4 address explicitly.

From the repository root, build and tag the image. These commands assume a Linux Docker host and a clean checkout. Record the revision for upgrades and recovery.

```sh
image="metheus-agent-daemon:$(git rev-parse --short HEAD)"
docker build -f deploy/agent-daemon/Dockerfile -t "$image" .
docker volume create metheus-home
docker volume create metheus-vault
docker volume create metheus-desktop
python3 deploy/agent-daemon/browser-seccomp.py > metheus-browser.json
```

Chromium needs a Linux kernel with unprivileged user namespaces. Inspect `browser-seccomp.py` and the generated profile before use. It checks a pinned Moby 27.5.1 default profile and allows specific namespace flags for `clone` and `unshare`, plus `chroot`, for this container only. These allowances apply to desktop programs too. Reassess the baseline on Engine upgrades. Use an appropriate host security policy. If namespaces are blocked, leave the browser unavailable. Do not disable Chromium’s sandbox, seccomp or the host’s security protections.

Provision the certificate chain and its unencrypted private key outside the repository. Use PEM files issued for your private DNS name. Replace the example address and paths with your own. A private CA must be trusted by every client. Do not disable certificate verification.

```sh
address=100.64.10.20
tls=/srv/metheus/tls
sudo install -d -o 12000 -g 12000 -m 0700 "$tls"
sudo sh -c 'umask 077; cat "$1" "$2" > "$3/server.pem"' sh /path/fullchain.pem /path/privkey.pem "$tls"
sudo chown 12000:12000 "$tls/server.pem"
sudo chmod 0400 "$tls/server.pem"
```

The bind mount must be readable by container UID 12000. Adjust host ownership for user namespace mapping if applicable. Mount just this directory. Use the same `start_metheus` function, address, certificate directory and volume names on each replacement.

```sh
start_metheus() {
  docker volume inspect "${2:-metheus-home}" "${3:-metheus-vault}" "${4:-metheus-desktop}" >/dev/null || return 1
  docker run -d --name metheus --restart unless-stopped \
    --user 0:0 --cap-drop ALL --cap-add SETUID --cap-add SETGID --security-opt no-new-privileges \
    --security-opt "seccomp=$PWD/metheus-browser.json" --shm-size 256m \
    -p "$address:8443:8443" \
    --mount "type=volume,src=${2:-metheus-home},dst=/home/daemon/.metheus" \
    --mount "type=volume,src=${3:-metheus-vault},dst=/home/daemon/.config/metheus" \
    --mount "type=volume,src=${4:-metheus-desktop},dst=/home/desktop" \
    --mount "type=bind,src=$tls,dst=/home/daemon/tls,readonly" \
    "$1"
}
start_metheus "$image"
curl --fail https://daemon.example.net:8443/health
```

The previous daemon-only invocation still runs as `metheus` with no executor. To enable Bot Screens, create the third volume and use the startup flags above. PID 1 uses only `SETUID` and `SETGID` at startup to launch the executor as `desktop` and permanently switch itself to `metheus` before starting the daemon and frontend. Keep `no-new-privileges`. Never run with `--privileged`. Docker host operators should specify `docker exec -u desktop -w /home/desktop` and a clean environment for ordinary shell work. In this mode Docker exec defaults to the bootstrap identity. `pair-device` drops to `metheus` automatically.

Use your certificate's DNS name in place of `daemon.example.net`. Check that `service` is `metheus-agent-daemon` and record `instanceId`. Only `8443/tcp` is published. The daemon binds `127.0.0.1:8765` inside the container. The frontend supplies a fresh private HTTPS proof on each boot, replaces client-supplied proofs and streams HTTP responses including SSE. The existing one-time pairing code, per-device bearer token and protocol version checks apply. Health remains public to the private network. Treat every paired desktop as trusted with daemon settings.

## Pair and reconnect

On the Docker host, choose a recognizable name for each device and run the following command in a private terminal.

```sh
docker exec metheus pair-device "Work laptop"
```

Enter `https://daemon.example.net:8443` with your own hostname and the printed code in the desktop app's remote connection flow. The code expires after ten minutes and works once. The helper checks the local instance and uses its operator token on the same connection. Keep that token inside the container. Do not put the code in a URL, shell argument, issue or log.

In desktop Settings, configure a model provider. Open a Bot, send a message and wait for its reply. Quit the app and check the same `/health` URL. Reopen the app to see the existing Conversation. The desktop keeps its device credential in the OS keychain. Issue a fresh code only for a new pairing.

## Storage and process boundaries

| Resource | Contract |
| --- | --- |
| `metheus-home` | `/home/daemon/.metheus` contains Daemon Home, including the lock, instance identity, operator token, database, Agent Workspace and `config.toml`. Use a local filesystem with working locks and one writer. |
| `metheus-vault` | `/home/daemon/.config/metheus` receives `vault.key` on first secret write. Keep this volume and its backups separate from Daemon Home. |
| `metheus` | The daemon and TLS frontend run as UID 12000. Keep `/home/daemon` private and do not delegate this identity to a desktop process. |
| `metheus-desktop` | UID 12001 (`desktop`) owns `/home/desktop`. It holds shared working files, user software and settings. This account has no sudo or daemon credentials. Keep this volume separate from the daemon and Vault volumes. |

The image declares `METHEUS_BOT_COMPUTER=official` and binds `METHEUS_BOT_COMPUTER_SOCKET=/home/daemon/bot-computer.sock` for the [private executor protocol](../../crates/daemon-core/src/bot_computer.rs). The declaration only enables probing. The desktop and daemon both support ordinary requests from protocol 10 onwards. Bot Computer requires protocol 11 or newer on both sides. Without a responding executor, current paired clients see `temporarily_unavailable` on `GET /bots/{bot}/capabilities`. Chat remains usable. Keep the socket outside persistent storage and inaccessible to `desktop`.

Start with empty named volumes so Docker copies the image's initial permissions and configuration. Keep `self_update = false`, the default listener port and the default Linux Vault key location. Do not pass secrets in Docker environment variables or command arguments. Keep Agent Workspace host tools off unless you explicitly trust commands with daemon-account access. Loopback is shared within the container. Future control services must authenticate callers or use private Unix sockets. Do not publish management, display or browser debugging ports.

## Files, commands and Conversation attachments

Ask the Bot to read `statement.txt`, run `python job.py` and attach `result.txt` on the Bot Computer. Each step uses the shared `desktop` account and works without opening a screen. Use paths relative to `/home/desktop`. The file tools read and replace regular UTF-8 files up to 64 KiB, refuse symlinks and parent traversal, and edit a unique text match. To send a file back, approve the attachment by name. The reply can carry UTF-8 text up to 64 KiB or a validated PNG, JPEG, GIF or WebP up to 1 MiB and 2048 pixels per side. Attachment bytes go directly to the Conversation.

Bot Approval Rules apply to ordinary file reads and changes inside an existing `projects/<name>/` tree. A reviewed read can proceed when no rule matches. Writes, edits and project installs need a matching Allow without asking rule or confirmation in Chat. Paths containing a hidden component, changes outside these project trees, arbitrary scripts and account-wide runtime changes require one-time confirmation. Run all only bypasses review on the Daemon host. Transfers between environments and sending attachments each require separate consent.

For a new Python dependency directory use `uv pip install --target .packages idna==3.10` with `cwd` set to `projects/demo`. This exact form accepts one package name, an exact version or a local wheel filename. The executor uses the image's uv and Python directly, ignores user configuration and installs only binary wheels into a fresh directory. Local wheels up to 64 MiB install without an index. A pre-existing `.packages` directory or symlink blocks the install. The Bot can then request `PYTHONPATH=.packages python job.py` in the same directory. Running the script requires confirmation.

Other commands run in a fresh Bash process with the requested working directory, no display and no sudo. Review the command, directory and shared-account impact before approving. Never put secrets in a command or print credentials. The command and its output can be visible in approval history and model requests respectively. Closing the client leaves approved work on the daemon. Short commands have 30 seconds and 32 KiB of combined output. Check the exit code and inspect the result before repeating interrupted work. Background children are cleaned up when a command ends. Cancelling the running tool closes its private request and stops its descendants, including detached sessions.

Non-graphical commands and project installs inherit a Linux seccomp filter. They can use TCP, including loopback, and local socket pairs. They cannot create Unix-domain sockets, including X11, D-Bus and browser profile connections. Tools that require a Unix socket, such as a local SSH agent, may fail in these commands. Graphical terminal programs can use the display and are supervised for the lifetime of the terminal. The shared Linux account still requires trust between Bots and their programs.

The image pins mise 2026.3.10, uv 0.11.1 and uv-managed CPython 3.13.12 for Linux arm64 and amd64. Image builds require access to the upstream releases. Terminals and commands share the same offline interpreter in `/opt/desktop`. Try `mise exec -- uv run --offline --no-project python -V`. New tools and dependencies may require connectivity. Use `uv venv` in the project, `mise install` for additional runtimes and `~/.local/bin` for persistent user tools. To install additional Python versions, set `UV_PYTHON_INSTALL_DIR="$HOME/.local/share/uv/python"` for the relevant uv commands. The baked inventory is read-only. Account-wide settings such as `mise use -g` affect other Bots and require explicit approval. Leave system packages and administration to the deployer.

### Run project HTTP services on loopback

Put only public files under a dedicated project directory, for example `projects/report/public/index.html`. Ask the Bot to run `http.server start 18080` with `cwd` set to `projects/report/public` on the Bot Computer. Approve the directory and port in Chat. Other work on the same computer can read these files, including later changes. Never serve credentials or private data.

Verify from a separate approved command such as `python -c 'import urllib.request; print(urllib.request.urlopen("http://127.0.0.1:18080/", timeout=2).status)'`. The listener stays up when viewers disconnect, the screen is reclaimed or the user takes control. During Takeover the paused Bot must wait for handback before issuing commands. Ask the same Bot to run `http.server stop 18080` and confirm the stop in Chat. Start again if needed after a container restart.

Use a native Linux image for your CPU architecture. Emulation can prevent processes from loading seccomp filters. If the kernel rejects a required filter, the executor refuses to run the dynamic service. Do not disable isolation to work around this error.

For a dynamic service, put a single `wsgi.py` in a dedicated directory such as `projects/counter`. Ask the Bot to run `http.server wsgi 18080` there. Approve the application and port in Chat. For example, this WSGI application returns a different count on each request.

```python
visits = 0

def application(environ, start_response):
    global visits
    visits += 1
    start_response('200 OK', [('Content-Type', 'text/plain')])
    return [f"{environ['PATH_INFO']} visit {visits}".encode()]
```

Open `http://127.0.0.1:18080/demo` in the container browser or use the same verification and stop commands as for static files. Other Bots can make requests too. Use only public data. The application runs one request at a time in system Python with in-memory state. Stop and start again to pick up edits. The worker reads a regular `wsgi.py` of at most 1 MiB (no symlinks or hard links), binds loopback and installs a Linux seccomp allowlist before compiling or running the source. Only preloaded modules such as `json` and `urllib.parse` are available. There is no filesystem access, outbound connection, subprocess or desktop access. The process has a 128 MiB address space limit. If isolation is unavailable, startup fails and static serving remains available.

All three commands are built into `bot_computer_shell` and accept a port from 1024 to 65535. `http.server start` serves regular files under an existing `projects/<name>` tree. It serves `index.html` for a trailing slash, skips hidden paths and links, and runs no project code. Ordinary Bash commands, including programs named `http.server`, remain subject to command cleanup and Takeover.

### Sharing command-line tools and accounts

Install a trusted executable once in `~/.local/bin` on the Bot Computer. Both the terminal and approved commands search that directory. Use **Takeover** to sign in there with the tool's own interactive flow. Keep secrets out of Chat, command arguments and output. Metheus does not import your paired device's login. Use a status command that shows only the account name before sensitive reads or writes. If the account changed, stop and confirm which account to use. If authorization expired, sign in again on the Bot Computer.

The desktop volume keeps user-installed tools, files, settings and eligible file-based logins across restarts. Global changes, account switches and logout affect other Bots using the same profile. A running client may cache the previous identity. Concurrent refresh, token rotation, expiry and revocation depend on the tool and provider. A login held only in memory or tied to a session keyring may need to be repeated.

Start each task in its own project directory, for example `projects/invoices` and `projects/orders`. Use a fresh tool session and avoid options that resume the most recent task across projects. Keep dependencies in each project's `.packages` or virtual environment. Each Takeover starts a fresh Bash without reading profiles or startup files. Its default history file lasts for the lifetime of that Bot Screen. Changing `HISTFILE` can override this separation. Each Bot keeps its own Conversation, Observational Memory and Scheduled Tasks. UserMemory still applies across Bots. Separate screens prevent accidental input conflicts, but all these processes can read the same account's files, including saved credentials and tool histories. Run only software you trust with that access.

## Bot Screens

Open **Bot Screen and Scheduled Tasks** in the current Bot's toolbar to check its status. Choose **Open screen** to start or reuse that Bot's desktop and preview it every two seconds. If the request queues, the panel checks the status periodically. If an open times out, choose **Check again** to refresh the status. Once the desktop is active, choose **Open screen** again to begin previewing it. **Stop preview** leaves the desktop running until normal reclamation. Hiding the preview, switching Bots or changing the connection discards the image. A paused Bot supplies no preview.

Creating a Bot or checking capabilities starts no display. Each screen has a dedicated X server with TCP disabled, a fresh authorization cookie, a window manager, a session bus and a terminal. The terminal starts in the shared home. This separates focus, clipboard, pointer and windows during normal use. Programs running as the same Linux user can still interfere with one another. No browser debugging service, remote display listener or unauthenticated input route is started.

Each desktop is reclaimed after 900 continuous idle seconds. Set `-e METHEUS_BOT_SCREEN_IDLE_SECONDS=300` on `docker run` for a five-minute timeout. The default limit is **two active Bot Screens** per container. A Bot waiting for handback still occupies its slot. Set `-e METHEUS_BOT_SCREEN_LIMIT=3` to allow three on a host with sufficient CPU and memory. See [screen measurements and replay instructions](screen-capacity.md) before increasing it. Both settings take positive 32-bit integers. Invalid values disable the executor. At capacity the executor reclaims the oldest eligible idle desktop before its deadline or queues an open if all screens are busy. Closing a display disconnects its graphical clients. Keep independent services outside the graphical session.

The daemon passes a listening descriptor to the executor. Only the daemon can connect through the private path. Use one newline-delimited JSON request per connection with `version` 1, the daemon-selected `bot` UUID and `op`. `probe` returns `screen` (`idle`, `active`, `queued` or `lost`) and an opaque `revision`. Every other operation requires that Bot's current revision. `open` starts or reuses the screen. `windows` also starts an idle screen for graphical work. `close` releases one screen. A failed display or window manager invalidates the revision. Observations then fail until explicit reopen. Re-probe after each lifecycle or control change and discard stale work.

An open requested by `open` or `windows` can return `screen: queued` with `reason: screen_limit`. The executor keeps one queue position per Bot in arrival order. A paired `POST /bots/{bot}/computer/open` that queues returns a `queue` object with `request` and `revision`. If the response is lost or the user switches Bots, `GET /bots/{bot}/capabilities` on the same paired device recovers its pending ticket. Other devices cannot retrieve or cancel that ticket. Repeated opens by the same device reuse its ticket while it waits. Use **Cancel request** in the drawer or viewer to send that object to `POST /bots/{bot}/computer/cancel`. The private `cancel_open` operation checks the paired device, request and revision together. Withdrawing one request preserves other requests and graphical work. Once a slot is assigned, withdrawal cannot close the screen. Poll `probe` for `active` with the same revision. Only desktop startup is deferred. Recheck authorization and request any observation afresh. The private `cancel` operation withdraws a pending recovery open and rotates the revision. If admission already completed it fails without closing anything. Probes never start a desktop or refresh its idle deadline.

Before watching or running longer graphical work, send `retain` on an active screen with `kind` equal to `viewer` or `work` and a fresh `lease` UUID per user of the screen. Require `status: available` and `screen: active` at the expected revision. A lease protects against closure and grants no observation or input rights. Send `release` with the same lease and current revision when finished, including on disconnect. Releasing it twice is harmless. The final release starts a new idle interval. A stop revokes viewers and cancels queued opens. A retained task must confirm it has stopped and release its lease before a fresh stop can succeed. Takeover and pending handback protect the screen until successful resume.

The drawer's **Watch live** action uses paired `GET /bots/{bot}/computer/watch` over the existing HTTPS and native SSE path. Each `frame` carries an independent 1280 × 800 JPEG in `jpeg` (base64, at most 1 MiB before encoding). Identical samples send an `unchanged` heartbeat. The viewer requests up to four samples per second, with no replay cursor. Closing, hiding or switching away drops the stream. Reconnecting checks the current screen again. Watching never registers a controller or sends keyboard, pointer or clipboard events.

The private streaming exception to the single-request rule is `retain` with `kind: viewer`, `stream: true` and a unique lease. Only after confirmation can the daemon pull `frame` requests with that same Bot, revision and lease on the socket. A disconnect, stalled consumer, failure or control change releases the lease. The capture helper reads only on request and exits after the last viewer leaves.

`thumbnail` samples an existing active screen only while observation is allowed. It returns a base64 JPEG of 320 × 200 pixels, up to 45 KiB before encoding. Preview requests never reserve a slot, acquire a lease or reset the idle deadline. If takeover begins during capture, the executor discards the frame.

For protocol 11 and later, authenticated `GET /bots/{bot}/capabilities` includes `screen` when the graphical executor reports its state. Earlier builds may omit this field. Only paired devices can call `POST /bots/{bot}/computer/open` or `GET /bots/{bot}/computer/thumbnail`. Both use the current Bot and accept no display selector. A thumbnail response includes `jpeg` only on success. Read-only responses contain no control credentials.

### Take control and hand back

Database schema 16 extends the Bot Card schema (13) with pauses, help requests and handback recovery. The daemon refuses private Bot Computer test databases numbered 10–12 with `database_private_computer_schema` because their migration history differs from the Bot Card release. Keep those experimental volumes separate. Never change the schema number by hand. After handback, the daemon retains a recovery marker until it commits the inspection requirements for interrupted Runs and queued Triggers. A restart during that interval resumes those checks without requiring a second handback.

Choose **Take control** in the live viewer. Wait for confirmation and a fresh picture before typing. Click the screen to send keyboard input. Keyboard shortcuts operate on the remote desktop. Closing the viewer, changing Bots, hiding the window or disconnecting leaves the Bot paused. In the drawer, choose **Re-enter** to regain control or **Hand back** to end the pause. If the desktop was lost, **Restart screen** starts a new desktop and requires a new stop confirmation. It cannot recover the original windows.

A browser verification or an account that cannot be confirmed pauses the affected step. The Bot can also request help with a visual step using `bot_computer_request_help`. The Conversation shows the reason and offers **Take control** or **Cancel work**. The request keeps the original screen active while you decide. It opens no viewer and takes no screenshots. A socket-bound `retain` with `kind` equal to `help` and `stream` set to `true` holds that screen without frame access. Disconnect, screen loss or Takeover releases the hold. Other work can continue until you choose **Take control**. That choice pauses computer work across this Bot and uses the same stop confirmation as the live viewer. **Cancel work** ends the blocked work without repeating the action. A daemon restart expires outstanding requests and preserves any existing control pause. Check the Conversation for interrupted work and the drawer for pending handback.

The `computer_help` Timeline item carries `help.id`, `help.reason` and `help.status`. Send `action` equal to `assist` with `request` equal to the pending ID on the control connection, or send `POST /bots/{bot}/computer/cancel` with only `request` to cancel. Both require a paired device. An expired request or a replaced desktop cannot authorize a new session.

If you disconnect after clicking a button that opened a site prompt, choose **Re-enter** to answer the same prompt. Resolve it before handing back. If the executor cannot verify the foreground prompt or account for pending input, the Bot stays paused.

The paired `GET /bots/{bot}/computer/controller` stream supplies `control` events. Only the current owner receives frames on that same stream after the stop is confirmed. The original `GET /bots/{bot}/computer/control` remains status-only. Send `POST` to `/bots/{bot}/computer/control` with the stream's current `connection`, `revision` and `action`. Transitions (`takeover`, `assist`, `reopen`, `handback`) return 202 while pending. `input` carries committed `text`. `event` carries a keyboard, pointer or wheel event in `event`. Coordinates are 1280 × 800 desktop pixels, mouse buttons are numbered 1 through 3 and wheel deltas are signed steps. A 204 response acknowledges input delivery. Never replay an input after a timeout, lost acknowledgement or change of control. Ordinary live viewing and thumbnails remain suspended until handback.

The private `control_frame` request needs the stopped revision and returns a single JPEG. The pause itself protects the screen from reclamation. The executor implements the daemon's `stop`, `input` and `resume` handshake for its own observations, keyboard and pointer input. It rejects a stop without a verifiable active target, preserves the pause and requires a fresh control transition. An explicit open may recreate a missing target without resuming automation. The browser waits for the owning GTK input queue, releases held page input and verifies its Chromium targets before acknowledging a stop. Takeover stops the Bot's bounded commands and resets its interactive shell, including scripts, coding agents and detached descendants. Each command and terminal has its own Linux child subreaper. The executor waits for confirmation that no children remain before checking input and focus. The terminal window stays open with a fresh Bash prompt in the shared home. Save work first when possible. Unsaved shell state and running programs launched from that terminal can be lost. If cleanup closes the foreground application or changes the focused window, Takeover stays paused. Retry Takeover to confirm the new target. Re-entering after a disconnect also resets the shell. Direct handback preserves text already delivered to the terminal and requires a fresh response from its supervisor or a confirmed clean exit.

If cleanup cannot be confirmed, `stop_unconfirmed` leaves the Bot paused and refuses human input. Retry Takeover once the executor responds. If a supervisor died before confirming cleanup, restart the container and open the screen again. Verify any uncertain effects before repeating a command.

### Chromium on a Bot Screen

Press Ctrl+Alt+B on the desired screen to open a tab. Ctrl+L selects the address, Ctrl+T opens another tab and Ctrl+W closes one. Use the arrows and Reload for navigation. Ctrl+D toggles a bookmark, Ctrl+Shift+B toggles the bookmark bar and Alt+1 through Alt+9 open visible bookmarks. A popup appears as a tab on its opener’s screen. The native chooser selects regular files in the desktop home outside the browser profile. Downloads go to `~/Downloads/<Bot UUID>/` without overwriting existing names. Site dialogs and one-time text clipboard permissions are local to the requesting tab. Other device permissions and the full headed Chromium interface are unsupported. Never assume that a tab still has the same signed-in user after another Bot used the site.

One ordinary-user Chromium owns `~/.local/share/metheus/chromium` on the desktop volume. The executor checks Chromium’s namespace and seccomp sandbox before navigating. It uses inherited connected sockets with no debugging listener. It starts no browser on a probe or ordinary desktop open. Cookies, site data, bookmarks and the bookmark bar setting are shared and persistent. Sessions can expire or depend on a particular live tab. Keep this volume private, use only one writer, and stop the container gracefully before replacement so Chromium can flush data and release its profile lock. After an abrupt shutdown check for another live writer before recovery. Never work around a profile lock by starting a second writer.

The private `browser` operation opens a new tab on the selected Bot’s screen with an optional HTTP(S) `url`. The default is `about:blank`. Apply the same admission, revision, lease and pause checks as for `windows`. A queued request defers only screen startup. Recheck before requesting browser work again. `probe` can include `browser` equal to `active`, `idle`, `unavailable` or `lost` after use. A failed launch returns `temporarily_unavailable` with `browser` equal to `unavailable`. Inspect container namespace support and profile ownership. Browser loss requires an explicit fresh open. Never redirect input to the terminal or a personal browser. A failed browser input drain leaves the Bot paused. After Chromium exits, retry Takeover to verify the disabled loss notice and release held input. Old input stays invalid. Hand back control explicitly and reopen the browser to create a fresh tab.

### Structured browser work

A live executor advertises `browser_actions` on `probe`. The Bot can discover `bot_computer_browser_pages`, `bot_computer_browser_open`, `bot_computer_browser_read`, `bot_computer_browser_fill`, `bot_computer_browser_upload`, `bot_computer_browser_click` and `bot_computer_browser_download` individually. They work with a text-only model. Each requires its own decision. Moving information from another environment also requires transfer approval. No debugging methods, JavaScript, selectors or screen identifiers are accepted.

Open an HTTP(S) page or list existing tabs. Opening a page uses the shared Chromium sign-in and needs separate approval. For explicitly approved public content, including a local HTTP service, call `bot_computer_browser_read` with just the returned `page` and `url`. This repeats a GET without credentials or referrer and extracts text from the response without running its scripts. It returns no controls or signed-in DOM data. Only use it for public, read-only URLs. Redirects, URLs with hidden queries or fragments, service-worker-controlled pages, challenges and responses other than HTML or plain text up to 1 MiB require assistance. A script-rendered app can yield incomplete text.

For a signed-in read or any form action supply `page`, `url`, the expected `account` and a known `identity_path`. The path must be read-only and same-origin with no signed-in redirect. A plain-text response such as `demo` at `/identity` must also agree with any current-user markers on the document. Without a marker, only use a site whose sign-in cookie changes when accounts switch. The executor compares a keyed in-memory digest of the applicable cookies from before `browser_open` with the current session and refuses missing or changed cookies. Cookie contents and digests stay out of tool results and logs. This check cannot detect a server changing the account behind an unchanged cookie before the first read. Use Takeover for such sites or if the sign-in mechanism is unknown. A signed-in HTML account page such as `/settings` also works when both the visible document and a fresh account response have a matching current-user marker. Supported markers are the content of a `user-login` or `current-user` meta tag, a `data-current-user` attribute, or the exact text of an element with ID `account-email` or `current-user`. All markers must agree exactly after trimming. The account page must distinguish a credential-free request, which may return HTML without a populated marker, deny access or redirect to login. Never use an arbitrary public profile, a body mention or an editable field as proof of identity. Only use a trusted account path and expected identifier confirmed for that site. The executor checks the live session before reading or acting and checks again before releasing sensitive results. A document already bound to another identity requires fresh navigation. If the site cannot verify identity, needs a visual check or presents a challenge, stop and offer Takeover or cancellation. Human viewing remains available independently of model input support.

Pages on one Bot Screen can work in parallel while another page waits for a response or a desktop application processes input. Each page orders its own checks, interaction and verification. A browser prompt, a transient HTML dialog or an unavailable control can invalidate an earlier selection. Changes to cookies applicable to the page or identity URL during an identity check also invalidate that check, including benign session rotation. Inspect the current page and account again before proceeding. These checks cannot make a third-party submission atomic with an account change.

A signed-in read provides up to 64 single-use controls in the main document. Read again after each input. Upload requires explicit approval for one home-relative regular file up to 1 MiB under `projects/<name>/` or directly in `Downloads/<Bot UUID>/` for this Bot. Hidden path components, symbolic links, hard links and other roots are rejected. A page can send the file as soon as it is selected. A same-origin link download reports the completed home-relative path. Inspect a downloaded text file with `bot_computer_read`, then request `bot_computer_attach` to include it in the Conversation reply. The attachment limits of those tools apply. A click alone cannot establish business success. Check the receipt on the site before requesting another submission. After handback list pages and inspect again. Unconfirmed submissions require reconciliation and fresh approval.

### Scheduled browser work

A Scheduled Task can use its Bot’s Chromium without an open viewer or a connected desktop client. Name the execution target in the saved instructions. For a normal Run that checks a public notice, a narrowly scoped **Allow without asking** rule could say “Allow Scheduled Tasks on the Bot Computer to open `https://example.org/notice` in shared Chromium and read that URL anonymously.” Opening the page can run scripts and send shared cookies. Use only a trusted site. The daemon reviews opening and anonymous reading separately. A missing, uncertain or conflicting rule requires confirmation. The plan, webhook data and **Run all** setting cannot grant this access on their own.

Read-only Runs can list and inspect existing pages with approval. They cannot navigate, enter data, download, upload, write files or run commands. Listing pages, accessing signed-in content and acting on a form still require individual approval. Scheduled Tasks can never run shell commands on a paired desktop. If the Bot is paused, a verification step needs help or the executor is unavailable, check the original Bot Screen and the last confirmed result before continuing.

## Restart, replace and recover

`docker restart -t 30 metheus` keeps all three volumes. Open applications and live screens are lost. Recheck `/health` and open the same connection in the desktop. The previous `instanceId`, device authorization and Conversations should still be present. Renew the PEM file before expiry and restart to reload it.

Stop before taking an offline backup. Back up each whole volume, including SQLite journal files, with your encrypted volume backup system. Preserve numeric owners and modes. Keep the Vault backup in a separate security domain and record the image revision with both backups. Daemon Home alone still contains the operator token, model provider keys and private Conversations.

Record the previous image ID, the three actual volume names, TLS location, image architecture and screen settings. Keep the previous image locally or save a verified copy. Pause inbound triggers and finish or cancel outstanding work before stopping. Build the new revision before stopping the original. Run the replacement with the same three volumes and certificate as above.

```sh
previous=$(docker inspect --format '{{.Image}}' metheus)
home_volume=$(docker inspect --format '{{range .Mounts}}{{if eq .Destination "/home/daemon/.metheus"}}{{.Name}}{{end}}{{end}}' metheus)
vault_volume=$(docker inspect --format '{{range .Mounts}}{{if eq .Destination "/home/daemon/.config/metheus"}}{{.Name}}{{end}}{{end}}' metheus)
desktop_volume=$(docker inspect --format '{{range .Mounts}}{{if eq .Destination "/home/desktop"}}{{.Name}}{{end}}{{end}}' metheus)
docker volume inspect "${home_volume:?}" "${vault_volume:?}" "${desktop_volume:?}" --format '{{.Name}}'
```

Verify the three names against the current deployment, especially after a rollback. Stop here if any lookup fails. Keep the variables in the same shell for the replacement.

```sh
next="metheus-agent-daemon:$(git rev-parse --short HEAD)"
docker build -f deploy/agent-daemon/Dockerfile -t "$next" .
docker stop -t 30 metheus
docker inspect --format '{{.State.Running}} {{.State.ExitCode}}' metheus
```

Confirm shutdown and investigate a forced termination. With the service stopped, take and verify all three encrypted backups as one recovery point. Include hidden files, extended attributes, symlinks and journal sidecars. Test restoration to isolated storage with no network access. Retain the certificate and key separately. Continue only after recording the backup identifiers and verifying access to the old image.

```sh
docker volume inspect "${home_volume:?}" "${vault_volume:?}" "${desktop_volume:?}" >/dev/null &&
  docker rm metheus &&
  start_metheus "$next" "${home_volume:?}" "${vault_volume:?}" "${desktop_volume:?}"
curl --fail https://daemon.example.net:8443/health
```

Never run a second deployment against those volumes. On failure check `docker logs metheus` locally. A lock failure means another writer may still be using the home. Stop it and retry. Do not remove `daemon.lock`. If the identity changes, stop immediately and check the mounted volumes before pairing again. If a migration fails, restore the matching pre-upgrade backups into fresh volumes and start the old image against those copies. Keep the failed volumes offline for diagnosis. Do not point an older binary at a migrated database.

For rollback, stop the replacement, keep its offline volumes and restore the matching pre-upgrade set to **new** volume names using your backup system. For example, after restoring to `restore-home`, `restore-vault` and `restore-desktop`, use the following commands with the original image ID. Keep ingress and outbound access restricted during recovery. An older backup can resurrect deleted secrets, revoked pairings, pending work and old website sessions. Reconcile those changes before reconnecting clients or allowing scheduled work. Account for any external actions since the backup before resuming a Run.

```sh
docker stop -t 30 metheus
docker rm metheus
start_metheus "$previous" restore-home restore-vault restore-desktop
curl --fail https://daemon.example.net:8443/health
```

For either path, check the original identity, existing device pairing, provider settings, an approved use of a known test Vault credential, files, bookmarks and current browser and CLI identities. Verify a Conversation reply, a newly opened terminal and any pending handback. Keep using the restored names for future starts and backups. Deleted credentials must stay absent on current storage. A backup made before deletion requires explicit cleanup. Browser expiry, tab-only state, keyring-bound sessions and active windows or processes cannot be recovered reliably. User-installed software under the desktop home survives restart, but a changed ABI, interpreter, external dependency or image layout can require reinstalling it after replacement. Changes outside mounted storage are lost.

If Vault access fails, verify the separate key volume and ownership first. Restore the original `vault.key` with directory mode `0700` and file mode `0600`. A new key cannot decrypt existing secrets. Lost keys require replacing the affected secret values. Avoid restoring revoked access from old backups.

## Operating Linux applications

`probe` advertises `application: true` for the native executor. Each application operation can start its Bot's idle screen. The daemon checks the Bot, screen revision and approval for each operation. The deferred `bot_computer_controls` tool uses `controls` to inspect up to 64 accessible fields, labels and buttons. Text-only models can use these controls. `bot_computer_screenshot` requires model image input support and separate approval. It uses `screenshot` for a full PNG on the owning screen. Human previews are independent of model capabilities.

The executor uses the screen's own AT-SPI bus and X11 connection. In Linux GTK tests, direct AT-SPI editing worked for Chinese text without the delayed focus restoration observed when cancelling a driver that changes focus. The image ships no Cua artifacts. `bot_computer_type_text` uses `type_text` with `element` and `text` to append up to 1,024 characters, checking each character against the field. `bot_computer_click` uses `click` with `element` for a single foreground button click. It checks the target under an X server grab, waits for the application's `_NET_WM_PING` response and checks for a changed toggle state. A covered window, ambiguous window identity, modal blocker or missing protocol can prevent input. Applications without accessible controls need human assistance.

Native control handles are opaque. The executor checks the entire handle against the current screen. To recognize a repeat after fresh inspection, the daemon uses a stable fingerprint of the application, role and accessible name, scoped to the Bot. Text input also includes the exact text in the effect fingerprint. Controls with the same label and role in one application can therefore require an extra confirmation.

Inspect again after input. An `uncertain` result can mean a button already submitted the form. Check the application and ask before repeating the operation. On cancellation the executor stops issuing characters, waits for pending input and checks held keys, buttons and focus. A lost acknowledgement leaves control paused. If the screen cannot confirm cleanup, preserve any work before restarting the container and reopening the desktop.

## Verify a build

For the serial release suite, an isolated desktop rehearsal and known gaps, see [acceptance.md](acceptance.md). The individual checks below can also be run independently.

Run `python3 deploy/agent-daemon/test_work.py IMAGE` for the offline terminal and non-graphical executor test. It starts a disposable instance with networking disabled and checks user privileges, file operations, Python, control revisions and child cleanup. A local CLI fixture generates synthetic credentials in a fresh desktop volume. Two terminals and fresh commands exercise shared sign-in, concurrent refresh, restart, account switching, expiry, logout and project-local dependencies. No third-party service is involved. Append `--conversation` on a Unix development host to run the paired Conversation fixture through that Linux executor over a private test socket. It verifies per-Bot context and results, approval, execution after disconnect, download of the generated artifact and separate confirmations for starting, fetching from and stopping static and WSGI services.

Exercise Takeover with two real interactive terminals, a detached coding task, command cancellation, an independent loopback service and a stalled terminal in a disposable container.

```sh
docker run --rm --init --network none --user desktop --cap-drop ALL \
  --security-opt no-new-privileges -w /home/desktop \
  --mount "type=bind,src=$PWD/deploy/agent-daemon/test_automation.py,dst=/tests/test_automation.py,readonly" \
  --mount "type=bind,src=$PWD/deploy/agent-daemon/test_application.py,dst=/tests/test_application.py,readonly" \
  --mount "type=bind,src=$PWD/deploy/agent-daemon/test_lifecycle.py,dst=/tests/test_lifecycle.py,readonly" \
  --mount "type=bind,src=$PWD/deploy/agent-daemon/test_screens.py,dst=/tests/test_screens.py,readonly" \
  --entrypoint env "$image" -i HOME=/home/desktop LANG=C.UTF-8 PATH=/usr/local/bin:/usr/bin:/bin \
  PYTHONPATH=/usr/local/lib/metheus python3 -B /tests/test_automation.py -v
```

Run the application fixture in a disposable image with no personal data. It checks two real GTK sessions, screenshots, stale and obscured controls, a modal, interrupted typing and a lost input acknowledgement.

```sh
docker run --rm --init --network none --user desktop -w /home/desktop \
  --mount "type=bind,src=$PWD/deploy/agent-daemon/test_application.py,dst=/tests/test_application.py,readonly" \
  --mount "type=bind,src=$PWD/deploy/agent-daemon/test_screens.py,dst=/tests/test_screens.py,readonly" \
  --entrypoint env "$image" -i HOME=/home/desktop USER=desktop LOGNAME=desktop \
  SHELL=/bin/bash LANG=C.UTF-8 PATH=/usr/local/bin:/usr/bin:/bin python3 -B /tests/test_application.py
```

From the repository root, use a local Docker engine with host loopback port forwarding, Python 3.9 or later and OpenSSL with `req -addext` support. The test creates disposable certificates, a loopback model fixture, a randomly published host loopback port and three isolated volumes. It checks paired HTTPS, streaming replies, control transitions, desktop account isolation, Daemon Home locking, restart and container recreation. The included `test_screens.py` drives two real terminals and modal dialogs concurrently, checks clipboard and pixels on each display, and kills one display while typing on the other. During the paired test each dialog updates a text counter every 100 ms. Two clients sample 12 changed frames concurrently, then one reconnects while the other task continues unattended. The test reports time from request to first JPEG, frame rate and SSE payload bandwidth before TLS overhead. It also decodes every frame and checks the expected color on each screen. Pass a second local image to exercise replacement with a different build. Without it the test recreates from the same image.

```sh
python3 deploy/agent-daemon/test.py "$image" "$next"

# The lifecycle checks launch sandboxed Chromium. Use the profile from First start.
docker run --rm --init --network none --user desktop -w /home/desktop \
  --cap-drop ALL --security-opt no-new-privileges --shm-size 256m \
  --security-opt "seccomp=$PWD/metheus-browser.json" \
  --mount "type=bind,src=$PWD/deploy/agent-daemon/test_lifecycle.py,dst=/tests/test_lifecycle.py,readonly" \
  --entrypoint env "$image" -i HOME=/home/desktop LANG=C.UTF-8 PATH=/usr/local/bin:/usr/bin:/bin \
  PYTHONPATH=/usr/local/lib/metheus python3 -B /tests/test_lifecycle.py -v
```

Run the concurrency fixture in a fresh container. A loopback site and a GTK ledger hold responses while the other windows work. It checks account changes, control replacement, dialogs, input destinations, counted submissions and Takeover with another Bot still running.

```sh
docker run --rm --init --network none --user desktop -w /home/desktop \
  --cap-drop ALL --security-opt no-new-privileges --shm-size 256m \
  --security-opt "seccomp=$PWD/metheus-browser.json" \
  --mount "type=bind,src=$PWD/deploy/agent-daemon,dst=/tests,readonly" \
  --entrypoint env "$image" -i HOME=/home/desktop USER=desktop SHELL=/bin/bash \
  LANG=C.UTF-8 PATH=/usr/local/bin:/usr/bin:/bin python3 -B /tests/test_concurrency.py
```

### Paired Takeover under load

From the repository root, run `python3 deploy/agent-daemon/test_takeover.py IMAGE metheus-browser.json` with a local image, Docker, Python 3.9 or later, OpenSSL and the browser seccomp profile generated above. The test starts six disposable containers with external networking disabled, no published ports and fresh synthetic credentials. All clients pair through the image's HTTPS listener. A loopback Chat Completions server supplies tool calls and checks the actual model requests. The test uses real approvals, the image's sandboxed browser and a desktop script started from each paired terminal. It needs no local display or model subscription.

The first run opens cold Chromium with Ctrl+Alt+B during Takeover and checks navigation and handback. The second requests assistance on a cold verification page as soon as the Conversation offers it. The next two exchange the roles of the person and the automated Bot. A counted form submission, a pending account check, a Subagent command and a partially typed field establish the interruption points. While one screen is controlled, the other pastes, completes a popup and chooses a real file. The test checks the resulting page values, paired JPEGs, clipboard contents, model input, stale approvals and continued HTTP service. Both controllers then type at once and one disconnects. The script prints each confirmed Takeover and checked outcome. A timeout or unconfirmed stop fails the run.

The last two runs check a real webhook-triggered Scheduled Task interrupted by Takeover and a downloaded report returned as an attachment alongside an approved loopback service. The image test races Takeover against screenshot delivery after the approval event. The paired protocol exposes no intermediate capture event. Run `cargo test --locked -p metheus-agent-daemon --no-default-features --test conversation only_current_screenshots_reach_an_image_model` for the complementary test that holds the executor reply until control has changed.

### Browser and handback checks

For an offline structured browser test run `python3 deploy/agent-daemon/test_browser_actions.py CONTAINER --conversation` from the repository root with a disposable graphical container. It uses the synthetic loopback site on port 8703 and a temporary Unix relay to exercise the paired Conversation against the Linux executor. Omit `--conversation` for the private protocol tests alone.

On a fresh disposable container use `--handback` to drive a paired controller and the same site through a human submission, a rejection and a deliberately lost acknowledgement. The site counts actual POST requests, including rejected attempts. The test checks that the Bot reads each receipt after handback and that declining a repeat sends no further submission.

For browser verification, use only a disposable graphical container with synthetic data and no concurrent clients. `python3 deploy/agent-daemon/test_browser.py CONTAINER` drives real X input on two screens against the loopback fixture. It uses TCP 8703 inside the container and synthetic files `A.txt`, `B.txt` in its disposable desktop home. Run `seed` as a second argument on a clean volume, stop gracefully, replace the container with the same storage and run `restored` to check persistent authentication and bookmarks. Use `input` to exercise simultaneous Takeover with Chinese and English text, Ctrl+A, pointer and wheel input. Each side uses a prompt while the other disconnects and re-enters. Additional modes `dialog`, `loss` and `fence` exercise prompts, a killed browser and a suspended view respectively. Use fresh containers for disruptive modes. `blocked` expects a host policy preventing the sandbox from starting.

This checks the desktop protocol directly. It does not drive a native desktop UI or verify a production VPN, certificate issuer or model provider.
