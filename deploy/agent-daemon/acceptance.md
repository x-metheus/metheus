# Bot Computer release checks

Use synthetic data and disposable profiles throughout. Follow [deployment and recovery](README.md) for ordinary operation and [source and notice requirements](notices/SOURCES.md) before redistribution. A passing image suite covers the Linux container and the paired protocol. Record each native client separately.

## Recorded results

The current integration uses protocol 11 for Bot Computer, accepts ordinary protocol 10 connections and upgrades Bot Card schema 13 to schema 16. The desktop platforms have different coverage. Record native runs separately from paired HTTPS tests.

### Second review and renderer recovery

The GTK fix landed in `9f3bd459`. The Windows test changes in `74aea6db` left the runtime and desktop sources unchanged. Both migration fixtures used the Bot Card daemon at `37b2ae29` with a graphical test harness.

| Platform and revision | Official Dockerfile image ID (SHA-256) | Daemon SHA-256 |
| --- | --- | --- |
| Linux ARM64 `9f3bd459` | `dac79a40106b807e1067a69d4cab3ce22ee2a68f1bfe5bc95d18b766d1e87dc2` | `0de581536af7677d695b6998680757b7f29805a8907b72022c8467b7580640d2` |
| Linux x86_64 `74aea6db` | `e869e3208909659e31f06779f3e2d28760c2c604dbd4565a08df58a874fc82a7` | `c25b3c88a0fca9eaa4e4cb46222201845a975708b6d53f67bd1bfac5446ef607` |

#### Renderer recovery

On ARM64 at `fc85cedf`, the second Takeover after a renderer crash still returned `stop_unconfirmed`. Twelve isolated repetitions passed, but delaying the final tab close until the next GTK barrier prevented recovery in all three trials. The original failure did not identify which stop condition failed. The executor now waits for GTK to process the close after Chromium confirms target destruction. The first attempt leaves the Bot paused. A fresh explicit Takeover verifies the foreground and input state. Five delayed-close trials passed with the fix.

At `9f3bd459`, all ten ARM64 steps passed, including 22 lifecycle and 14 automation cases. Both cold desktops delivered first frames in 382 ms. Safe control frames arrived in 89 and 94 ms and re-entry took 162 ms. Peak usage reached 679.9 MiB. An asyncio child process warning recurred. Independent database reads verified schema `13 → 16 → 13`, protocol `10 → 11 → 10`, integrity, foreign keys and timeline state. Separate probes covered renderer loss before and during control. Three paired HTTPS trials checked fresh private frames on re-entry, handback and opening another page while a second Bot retained its original control grant and exact page contents.

On x86_64 at `74aea6db`, the original suite stopped in stage five. `Page.crash` timed out without a target crash event, including three isolated attempts. The page stayed active for at least 20 seconds. This prevented the test from reaching the GTK recovery checks. Stages six through ten passed separately. The revised test reads each main frame's process ID from Chromium, checks the renderers are distinct and terminates only the selected renderer through a Linux process descriptor. It requires a real crash event, a paused first attempt, a fresh control grant, rejection of stale input, explicit handback and the other page in the same surviving Chromium process.

#### Client and protocol coverage

- **Linux x86_64.** After verifying identical client inputs across 1,083 Git entries, the `74aea6db` rehearsal reused the `fc85cedf` Tauri client (SHA-256 `545e4b23e78a6d57cdfbdb460a446736f6a384a6700b0949fc7fa342751348ef`). The visible English UI passed pairing, viewing, Takeover, cold Chromium launch, download, terminal copy, attachment preview and save, service approvals, handback and switching to an ordinary daemon. The original device recovered and cancelled a pending open after switching Bots, reopening the drawer and restarting the client. Other devices and superseded tickets could not cancel it. GTK Compose checks matched 108 per-character bytes and 224 whole-line bytes. Two Chinese runs timed out during switching. An isolated repeat passed with 40 matching bytes across download, copy, transfer, preview and save. The delays remain unexplained. Upgrade, downgrade refusal and cold rollback passed with fixture `1ce6ed93761a5d4757b59b12373fdd55190c2a92e45016edeee73d503e52524e`.
- **macOS ARM64.** A visible incognito WKWebView at `9f3bd459` ran the React viewer with the production native proxy, synthetic DOM events, isolated entry points and scripted approvals. The fixture withheld an accepted open reply until the user switched Bots. On return the original device cancelled the request and could still take control of the other screen. The terminal received `metheus-测试` exactly. Watching, handback, Chromium download, attachment bytes and a loopback service passed. Hidden runs covered TLS refusal, disconnect, re-entry, revocation, four per-character commands and 32 mixed Unicode lines.
- **Windows CI.** [All eight checks passed at `74aea6db`](https://github.com/x-metheus/metheus/actions/runs/49066952082). Earlier jobs timed out waiting for a PowerShell child PID, daemon startup or an SSE response. Serial execution alone still produced two startup timeouts. The hosted Windows test harness now allows 45 seconds for the debug daemon's initial `LISTENING` line. Request, SSE and production deadlines are unchanged. All 16 Windows Vault conversation cases passed, including native credential transfer. No launch reached the 15-second reporting threshold in that run. The cause of the earlier stalls remains unresolved.

The full macOS pairing UI, Windows WebView2 workflow, system IME candidate selection and signed packages remain unverified.

### Protocol 11 after the Bot Card merge (`658843fd`)

Both images used the original Dockerfile. In each upgrade rehearsal the old daemon came from `37b2ae29` with a deployment harness for the test desktop. No private schema 10–12 database served as the predecessor.

| Architecture | Candidate image ID (SHA-256) | Migration fixture ID (SHA-256) | Debian packages / Rust registry dependencies |
| --- | --- | --- | --- |
| Linux ARM64 | `cab457df0a506c5f2a879e6c2a27c17d84a693ad2d70e5c4f98efd806eade2fd` | `c496e45be0d32ef81e728b4bdac7abb290ed0c6e3219187454835beeb4eb524d` | 358 / 332 |
| Linux x86_64 | `b1d3c809b19337f9d3766c2f428634fe403d660b0fe72fa151f5bd7c31954ad9` | `55ceb6922278473d836574ee8adca3ad65d0891c4aa8f5c0c689ffd69e28694c` | 360 / 333 |

Both architectures retained pairing, settings, Vault access, files, CLI and browser sign-ins and bookmarks. The old image refused the migrated store with `database_schema_too_new`. After sign-out and credential deletion, the candidate stayed signed out across replacement. Independent database reads showed schema 13 at seed and restart, 16 at upgrade, logout and clearing, and 13 after cold restore. On ARM64, the extra integrity and foreign key checks used SQLite 3.50.4 from the image's uv-managed Python. The system Python's SQLite 3.40.1 could not parse the ordered aggregate in the existing Bot Card view.

The ARM64 image passed all ten serial steps, including 20 lifecycle and 14 automation tests. Two cold desktops delivered first frames in 414 ms each. The first safe control frames arrived in 112 ms each and re-entry took 171 ms. Peak cgroup usage reached 669.3 MiB. The suite logged nonfatal asyncio subprocess warnings. A separate single-renderer crash test then exposed a recovery problem outside the suite. With the shared browser still running, the affected Bot failed to regain control in three attempts while the second Bot continued to work.

| Native client | Observed coverage on `658843fd` |
| --- | --- |
| Linux x86_64 | Tauri 2.12.5 and WebKitGTK 2.54.3, visible English UI on isolated Xvfb. Client SHA-256 `16d2c4fa1c64929d533807f62acd0fd7506e15b9cf58eca5829ab53bbfc26212`. Pairing, viewing, Takeover, handback, cold Chromium launch, approvals, download, terminal copy, attachment preview and save, service start and stop, and switching to an ordinary daemon passed. GTK Compose produced 332 matching bytes. Cancellation passed across Bot switches after receiving the ticket with the drawer open and after reopening it. The image also passed `test.py` and 14 automation cases. |
| macOS 26.6.2 ARM64 | An incognito WKWebView used isolated entry points, bundle ID and profile with the production native proxy. The hidden checks passed TLS rejection, queued cancellation, control, disconnect, re-entry, revocation, four per-character commands and 32 mixed Unicode lines. A visible, nonfocusing window then exercised the React Bot Screen, decoded live and private frames, typed Chinese text, handed back and closed the viewer. A second visible run verified a Chromium download, terminal readback, attachment bytes and loopback service. The harness used synthetic DOM events and scripted approvals. The full pairing UI, system IME and signed app remain unverified. |
| Windows | No Windows host was available for the WebView2 rehearsal. The Windows build and Vault checks do not exercise the remote graphical workflow. |

### Earlier development history

The historical results below predate the Bot Card merge. Their protocol 10 and experimental database versions 10–12 belong to a separate development history. The current daemon refuses those private databases to protect their contents.

### Historical Linux ARM64 container after review

The official Dockerfile at `a1adf0b8` produced image `3c8a59d16c85ccff4393a697446d4fdd4581f09b7b550f90723982178d3181f6` with optimized daemon SHA-256 `981c24cfd8f4c016dc6f51fe1c84ca5e157be0169e1662fe474ecf4093936fec`. The inventory matched ten executor scripts, 358 Debian packages, 329 locked registry dependencies, three MPL source archives and the 1,304-package tool lockfile union. The five MIT author fallbacks still need review before redistribution.

All ten serial steps passed, including the schema 10 to 12 upgrade and cold rollback, 20 lifecycle tests, 14 automation tests and the six paired scenarios. The 18 control grants took 4–61 ms. With two active desktops, both first decoded control frames arrived in 47 ms. Re-entry took 103 ms and peak cgroup memory was 671.1 MiB. A separate run of the capacity script on the same image reported a higher peak of 1,354.3 MiB. Allow for variation when sizing a deployment.

The first run on `637169e4` failed after an idle stop. A late terminal hangup could make cleanup look incomplete. A regression reproduced the failure three times before the fix. `1cb3b8fe` limits foreground restoration to a shell reset and ignores a late hangup only after successful cleanup. The original stop check then passed. The capacity script still expected a queued response without a cancellation ticket. `a1adf0b8` checks both ticket fields, cancels the first request and verifies that reusing its ticket returns HTTP 409 while the next request stays queued. `1cb3b8fe` and `a1adf0b8` produced the same image ID.

A separate upgrade from `c32c398b` exercised schema 11 to 12. Both source versions retained the paired identity, settings, Vault access, desktop files and browser state across replacement. Both rejected an in-place downgrade and restored the earlier state from the matching cold copies.

### Earlier Linux ARM64 checks

The official Dockerfile produced the following local images with Docker Engine 27.5.1. These builds use the same optimized daemon (SHA-256 `c38007f6e5ab030bc7dbfab045d03038600cff8070bb32779db9813e11fb5371`), Chromium `156.0.8078.149-1~deb12u1`, mise `2026.3.10`, uv `0.11.1` and CPython `3.13.12`. The change from `be44b56d` to `c9c82105` affects only the tool notices and source information. No image was published.

| Source | Image ID (SHA-256) | Observed result |
| --- | --- | --- |
| `be44b56d` | `11b13c3492bc100035eee29ac370c5a8c2629f0a4f73f901d1e088ac8c93594d` | Offline work, pairing and chat through graphical loss, protected Vault dispatch, restart, upgrade, downgrade refusal, credential deletion, sign-out and cold rollback passed. |
| `c9c82105` | `815acebe0c534a9eaf49e264c03542ac16a02ce8a7293fa001e391d928185104` | Three-client recovery, 16 lifecycle and nine automation cases, concurrent windows, help, counted submission, both Takeover directions, Scheduled Run and the paired report and loopback workflow passed. Verified 358 Debian packages, 329 normal registry dependencies, three MPL archives and a 1,304-package tool lockfile union. A separate cold browser shortcut probe failed three times with HTTP 503 on key release. |
| `3f9bedc0` | `89bed4228d23e4bf27209e5224436f92ad1a7c8c5e3243c0725bde8c4abda6f1` | The complete serial suite passed after the cold shortcut fix. It included 17 lifecycle and nine automation tests, all six paired scenarios, 18 grants in 3–61 ms, the actual attachment bytes, queued recovery and the two-screen measurement. This predates the terminal Unicode fix. |
| `e69852e4` (tree `272ea5b8`) | `154b2f815455671d51bdd4d476ae0dfbbe4eed9bc86a4b5bc2678b689fa825cb` | After the terminal fix, offline work, all 11 automation tests including committed and mixed Unicode input on a busy terminal, and all six paired scenarios passed. The paired run recorded 18 grants in 4–61 ms. The image inventory matched all ten executor scripts and the notices. This was a targeted rerun. |
| `1951d7a2` | `da5f175d8d3f7c24e713534ea695e9772d8a5a5a5689d90b98fb7cbb6e391e56` | All ten serial checks passed, including 17 lifecycle cases, 12 automation cases, rejection of text without a foreground window and all six paired scenarios. The run recorded 18 control grants in 5–51 ms. On two screens, the first decoded control frames arrived in 51 and 63 ms. Peak memory was 672.1 MiB. |
| `c32c398b` | `43f8b7dfc4f138ef50b6d3448d99827d8f207d8b50e3db3b11d85caf6c262a82` | All ten steps passed with the new terminal fonts, including 17 lifecycle and 13 automation tests. The 18 control grants took 5–56 ms. The first two decoded control frames arrived in 49 and 57 ms. Peak memory was 682.3 MiB. |

The upgrade source was a local schema-10 test image `c061e57f7449feecb8985290ff7ccd6283673b59012f127a522e336958351753` assembled with the old release binary, matching executor files and cached Debian and runtime inputs. During development against an earlier offline candidate, one cold restore timed out waiting for the Chromium account title. The cause was not established. A repeat and the official `be44b56d` run restored the account and bookmark.

The `3f9bedc0` default-capacity sample ran on Linux 6.18 with two shared vCPUs and 8,406,220,800 bytes of VM memory. The cold desktops produced first frames in 313 and 314 ms. With two viewers, the five-second sample used 0.434 cores and transmitted 895.9 KiB/s in aggregate. The first safe control frames arrived in 49 and 55 ms, re-entry took 119 ms and peak memory was 663.2 MiB. Twenty simultaneous input rounds completed. Use these measurements with the [multi-run results](screen-capacity.md). Earlier runs under heavy competing compilation experienced missed frames and unconfirmed stops. The default is two active screens with 900 seconds of continuous idle time before normal reclamation.

### Client evidence at `ceef2fef`

| Platform | Tested scope and outcome |
| --- | --- |
| Linux x86_64 | Metheus 0.1.0, protocol 10, Tauri 2.12.5, WebKitGTK 2.54.3, Docker 29.10.1, Chromium `156.0.8078.149-1~deb12u1`. The official image was `ce8f0702d3bd14fd6b3306c62363da3a8d74add4c59889858316d3ba99e094e1`. A native test build passed pairing, viewing, input and handback. Two extended runs lost control opening cold Chromium with `Ctrl+Alt+B`. With Chromium already open, approvals, loopback start and stop, download, multiword terminal inspection, attachment preview and save, switching to an ordinary daemon and clearing frames passed. The two daemons used one port sequentially. Installation, update and simultaneous live switching remain untested. |
| macOS 26.6.2 ARM64 | Tauri 2.12.5 with system WKWebView and a disposable native IPC harness against offline ARM64 image `e742b7ddb1d73ef68da0976c1b92b9fab06f8e00e5c461bda0c479470f4103e2`. Terminal UTF-8, Chromium download, approved file inspection, attachment bytes, loopback service, connection replacement, revocation and an untrusted CA were exercised. Separate per-character and mixed requests intermittently lost or duplicated Chinese text. The visible app and IME were not exercised. |
| Windows | No native Windows host was available for this workflow. Compilation, Vault CI and ordinary local pairing checks do not establish graphical support. WebView2 pairing to the container, input, download, service, switching and handback remain untested. |

The drawer and IPC subset passed 67 tests with Bun 1.4.5. The paired Conversation suite at `75ad36fd` passed the ordinary and marker-only daemon and lost-executor cases with a deterministic provider. These checks cover disabled states, tool availability and stale data separately from the native runs.

### Native follow-up

On Linux x86_64, two fresh sessions on the `b32a964d` image (`2fef55fb69c0d2104de0d9990592587efa4d89a2cf732176f4307d2f07bbbb44`) passed the original extended workflow with the same client binary. Each used `Ctrl+Alt+B` to start cold Chromium. Both retained control, verified the download, terminal copy, Conversation attachment and saved file byte for byte, exercised the service and switched to an ordinary daemon.

On macOS, the same isolated WKWebView harness on `e69852e4` verified four per-character commands and 64 mixed lines. An earlier check saw only seven of eight lines immediately after handback. At 0.75 CPU the file grew from 147 to 168 bytes without resending any input. Wait for the application to finish writing and compare all bytes. An input receipt only confirms submission. The `c7acbd1d` rerun passed four per-character commands and 32 mixed lines. These checks used a hidden WebView with a test entry point and the production native proxy. The visible client, system IME and signed installers still need separate runs.

Against `1951d7a2` on macOS the harness passed direct and mixed input, handback, connection replacement and revocation, rejection of an untrusted certificate, Chromium download, terminal inspection, attachment preview and the loopback service. The client checked four per-character commands and 32 mixed lines. The harness waited for the output file to appear after observing one early read before file creation.

On Linux x86_64 the `95065366` image (`b907b2d88cf8be5a511f4f101aadf594a0ec109e1c8d70df2ef747be48136177`) passed two more cold runs using the same native client. A third run used GTK Compose in a disposable graphical session. All 332 bytes from four per-character commands and eight whole-line commands matched before and after handback. The terminal still displayed a box for `执`. A separate ARM64 pixel test reproduced the same bitmap for `执`, `测` and `试` on `1951d7a2`. On `c32c398b`, xterm uses DejaVu Sans Mono with WenQuanYi Zen Hei Mono for double-width characters. The test distinguished all three glyphs and confirmed that repeated `执` rendered identically.

A subsequent Linux x86_64 run on `c32c398b` verified three distinct glyphs in the installed executor and in the visible Tauri viewer. GTK Compose produced the expected 332 terminal bytes before and after handback. This covers composed text without exercising a system IME candidate window.

### Historical native checks after review

On Linux x86_64, the `1cb3b8fe` image `0d8a7cda44cdb1447b4c999422d904ad487a5e3dd6aa7b3761aae204da75a657` passed 14 automation tests, pairing, isolation and rollback. The native client was built from identical client inputs at `7db72ec5` with test optimization settings. The visible English UI passed viewing, Takeover, cold Chromium launch, download, terminal copies, approvals, preview, save, service start and stop, handback and ordinary daemon switching. GTK Compose produced 332 matching bytes. Queue cancellation passed across Bot switches with the drawer open, after reopening it and from the viewer. Four exploratory script runs failed. One rapid click did not close the drawer for an unknown reason. Separate press and release passed. Component tests covered the other languages.

On macOS 26.6.2 ARM64, the `a1adf0b8` client sources and container passed a hidden WKWebView rehearsal. The harness replaced the two entry points and used an isolated bundle ID and profile. It exercised the production native proxy, private TLS, decoded viewer and controller frames, explicit handback, disconnect, re-entry and device revocation. With one seat, a second Bot queued and cancelled twice. Reusing the first ticket returned 409 and the original viewer remained active. An incorrect CA prevented Bot creation.

The same run verified Chromium download, terminal readback, attachment preview bytes and the approved loopback service. The terminal file matched four per-character commands and 32 mixed Chinese lines, including repeated ordinary spaces. The console was locked. Visible macOS UI, system IME input, Windows WebView2 and signed packages remain unverified.

## Reproduce the image checks

Use a local Docker Engine with Linux user namespaces, cgroup v2 with `memory.peak`, loopback port publication, OpenSSL with `req -addext`, Python 3.9+ with Pillow and an idle host. Run serially from the repository root. Build for the host CPU. Building requires network access. Use a trusted, clean checkout and keep the generated profile outside the build context. Use the actual Bot Card daemon sources from `37b2ae29` for the schema 13 predecessor. That commit predates the deployment directory. Export the deployment harness separately to provide the graphical runtime for seeding files and browser state. The resulting predecessor is a local migration fixture only. Retain both revisions and image IDs with the evidence.

```sh
scratch=$(mktemp -d)
mkdir "$scratch/old"
git archive 37b2ae29395ed386ecf69c9adfe3469e63efdc20 | tar -xf - -C "$scratch/old"
git archive HEAD deploy/agent-daemon | tar -xf - -C "$scratch/old"
previous=metheus-acceptance:previous
candidate="metheus-acceptance:$(git rev-parse --short HEAD)"
docker build -f "$scratch/old/deploy/agent-daemon/Dockerfile" -t "$previous" "$scratch/old"
docker build -f deploy/agent-daemon/Dockerfile -t "$candidate" .
python3 deploy/agent-daemon/browser-seccomp.py > "$scratch/browser.json"
python3 -B deploy/agent-daemon/acceptance.py "$previous" "$candidate" "$scratch/browser.json"
```

If the old image is already available, set `previous` to its local name and skip exporting and rebuilding it. The suite resolves both images to IDs and stops on the first failure. It creates temporary keys, volumes and containers. Do not supply production mounts. `test.py`, `test_screen_recovery.py` and `measure_screens.py` publish HTTPS only to a random host loopback port. The remaining container checks use `--network=none`. No native display, trust-store changes, real provider or external login is needed. On interruption identify any leftover resources by their unique names before removing them.

| Check | Required observation |
| --- | --- |
| `test_notices.py` | Desktop UID can read project, Debian, Rust, tool and Python materials. Verify MPL archives against the index. Compare the indexes with the locked inputs when updating dependencies. |
| `test_work.py` | Offline Python and project install, shared CLI identity in independent terminals, refresh, logout, expiry, command restrictions and process cleanup. |
| `test_upgrade.py` | Pair once, save settings, use a generated Vault value at a loopback HTTP endpoint and check model and Conversation redaction. Seed a file, CLI, browser login and bookmark. Restart, stop and copy the three volumes separately, replace the image and check all state. Check the active provider and model in settings and the model requested at the fixture endpoint. Verify actual Chromium renderer UID, namespaces, capabilities, seccomp and XCB. |
| Same upgrade run | The old binary refuses the migrated database. Reopen the candidate, delete the credential and sign out of the CLI and site. Recreate with the same volumes. The original handle cannot reach the endpoint, both logins stay cleared and the bookmark still works. Restore the earlier copies with the old image and verify the original credentials in isolation. This deliberate downgrade probe belongs only in disposable tests. |
| `test.py` | HTTPS authentication, preserved protocol 10 pairing, candidate startup without an executor, protocol 11 graphical capabilities, real chat while a display is lost, isolation, single writer, restart and replacement. |
| `test_lifecycle.py`, `test_automation.py`, `test_concurrency.py` | Idle reclamation with independent HTTP service survival, delayed responses, concurrent windows, account changes, native dialogs, interrupted input and counted effects. The lifecycle test advances a controlled clock. |
| `test_takeover.py` | Cold Chromium launch with Ctrl+Alt+B, help, watching, two-way concurrent work, one recorded submission, simultaneous controllers on different screens, disconnect, re-entry, stale input and handback rejection. A webhook Run already in the model loses both tool discovery and direct observation on Takeover. Verify download, file inspection, attachment bytes and a local service. |
| `test_screen_recovery.py` | Lose a paused display after disconnect. With both seats watched, explicit reopen waits. Release one viewer, verify a new grant and frame without repeating the open, reject old input and return control. |
| `measure_screens.py` | Two seats by default, 20 input rounds, queue cancellation, stale-ticket rejection, admission and re-entry. Save the final `complete` record and every failure. See [sizing](screen-capacity.md) for CPU, memory, bandwidth and latency interpretation. |

The paired tests use a local scripted model. Keep the complementary native proxy, daemon and localized drawer checks. Run from a development checkout with its normal dependencies installed.

```sh
cargo test --locked -p metheus-agent-daemon --no-default-features --test conversation -- bot_computer:: computer_control:: scheduled_control::
bun --cwd=apps/metheus test tests/scheduled-tasks-language.test.tsx tests/daemon-ipc.test.ts
```

The Conversation tests cover ordinary and marker-only daemons, a disappearing executor, permission checks and effects that need reconciliation after handback. Some Linux cases require the [separate executor fixtures](README.md#verify-a-build). Record skipped tests. The component tests exercise English, Simplified Chinese, Traditional Chinese and Japanese, connection changes and stale-frame rejection.

## Native desktop rehearsal

Use one disposable OS account per platform with a fresh Metheus profile, empty keychain and no real provider settings. Record OS, architecture, client revision, WebView version, Docker Engine, image ID and protocol. On Linux use a private desktop session with Secret Service, D-Bus and WebKitGTK. On macOS use an unlocked test login and WKWebView. On Windows use a disposable VM or test account with WebView2 and Credential Manager. A build or local pairing smoke alone cannot verify this workflow.

On the Docker host, set `address`, `tls` and the reviewed seccomp path as in [First start](README.md#first-start). Use a private reachable address and a valid certificate for the DNS name. Use isolated storage and restrict egress. Reserve a fresh instance for each client. The model fixture listens only on container loopback. Leave its terminal running.

```sh
docker run -d --rm --name metheus-acceptance \
  --user 0:0 --cap-drop ALL --cap-add SETUID --cap-add SETGID --security-opt no-new-privileges \
  --security-opt "seccomp=$scratch/browser.json" --shm-size 256m \
  -p "$address:8443:8443" --mount "type=bind,src=$tls,dst=/home/daemon/tls,readonly" \
  -v /home/daemon/.metheus -v /home/daemon/.config/metheus -v /home/desktop \
  -e OPENAI_BASE_URL=http://127.0.0.1:5800/v1 "$candidate"
docker exec metheus-acceptance pair-device 'Disposable desktop'
docker exec -i -u nobody -w / metheus-acceptance python3 -Iu - --desktop-fixture < deploy/agent-daemon/test_takeover.py
```

1. Pair the normal client over private HTTPS with the one-time code. In this isolated fixture only, choose OpenAI, `gpt-4.1-mini` and the literal test marker `fixture-provider-key`. This value only satisfies the local script. Never supply an actual key. Use a fresh Bot. Confirm that the drawer shows idle before opening and that simply watching does not pause work.
2. Send one message asking to “Download the report on the Bot Computer, inspect it, attach it here, then serve and read the local project.” The fixture scripts one turn, with up to ten minutes per model step. Approve only the expected Bot Computer actions. Chromium opens `/page` at `127.0.0.1:5800`, checks the synthetic demo identity and downloads `report.txt`. Confirm `cat` targets that download and the attachment is offered to the same Conversation. Save it and verify the UTF-8 bytes of `Metheus-418-核对` with no trailing newline.
3. Check the approved creation of `projects/public/index.html` and `http.server start 18081` in `projects/public`. The next Chromium page inside the Bot Screen must show `Metheus-loopback` at `http://127.0.0.1:18081/`. No port for that service should be published. Wait for the final reply and the fixture's success line. The service lives until explicitly stopped or this container is removed.
4. Take control and wait for the fresh private frame. Switch to the terminal, run `cat` on the approved download path and check its contents. Type `printf '%s' 'metheus-测试' | od -An -tx1` one character at a time, then repeat with a single committed string. Both must yield `6d 65 74 68 65 75 73 2d e6 b5 8b e8 af 95`. Check ordinary spaces and local IME composition separately. Close without handback, confirm the visible pause, reconnect and explicitly hand back. Verify a new observation before any repeat action.
5. Repeat the help, simultaneous control, two-account and interrupted submission checks with `test_takeover.py` and `test_concurrency.py` on the same build. Record separately which interactions also ran via the native UI. Switch the open viewer to an ordinary standalone Agent Daemon using a fresh test home. Confirm a disabled entry with explanation, no retained preview or frame and the same ordinary tools. Check the four Display Languages. Repeat a connection change during an active stream and while a thumbnail is pending. Confirm that an untrusted certificate and a revoked device cannot reconnect.
6. With both seats watched, request a third screen. Switch away from the queued Bot and return on the same connection. Cancel the request and verify that the two active viewers keep receiving frames. Queue it again and release one seat. Verify admission without repeating the open. Check that the cancellation button disappears.
7. Stop the disposable container with `docker stop -t 30 metheus-acceptance`. Its anonymous volumes are removed on exit. Discard the disposable account and test certificates. Keep only sanitized measurements, versions, outcomes and the steps that failed or were skipped.
