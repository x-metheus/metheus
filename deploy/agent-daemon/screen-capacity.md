# Sizing the Bot Computer

## Replay

Use a local Linux Docker engine with cgroup v2 (`memory.peak` support), loopback port forwarding and Chromium namespace support. Use a host Python 3.9+ environment with Pillow and OpenSSL with `req -addext`. Run from the repository root with the [graphical image](README.md) already built. Avoid competing builds. Repeat on the deployment host and record errors alongside successful runs.

```sh
python3 deploy/agent-daemon/browser-seccomp.py > metheus-browser.json
python3 deploy/agent-daemon/measure_screens.py "$image" metheus-browser.json
python3 deploy/agent-daemon/measure_screens.py "$image" metheus-browser.json --limit 3
```

Each invocation starts a fresh container with an empty desktop profile, anonymous volumes, a temporary TLS certificate, 256 MiB `/dev/shm`, the documented sandbox and a random host loopback port. It removes that container and its volumes on exit. The first command after profile generation leaves `METHEUS_BOT_SCREEN_LIMIT` unset. `--limit` passes an explicit value to the image and tests that many screens (2, 3 or 4). `--seconds` controls the sample window, five seconds by default. The script emits JSON lines and fails on incorrect delivery, a failed transition or unexpected admission. Check the `complete` record before counting a run as successful.

## What the measurements include

- Each Bot gets its own paired HTTPS client. `ready` starts before `docker run` with a local image and ends on `/health`. `cold` times concurrent paired opens on new desktops and the first full 1280 × 800 live JPEG from the start of each open. `warm` repeats one open after pressure reclaimed the original desktop. It includes eviction of the newly idle replacement. Neither case flushes host file caches.
- After the empty desktop sample, the test launches one tab per Bot concurrently in the image's shared sandboxed Chromium. Only tab setup uses the private executor protocol. Browser startup includes the Docker exec calls, version probes and tab creation, through the executor's reply. A container-loopback page per tab updates its visible counter five times a second. First-frame timing for `watch` starts at the paired GET on an already running page and ends at the first JPEG data line. The client checks JPEG dimensions, screen color and changing frames. `sse_KiB_s` counts event bytes after the first JPEG over the observed interval. `tx_KiB_s` measures aggregate non-loopback container egress, including HTTPS overhead and any background traffic.
- `control` starts simultaneous Takeover requests with live viewers. Each client's `stopped_ms` covers POST through the controller's `controlled` confirmation. `safe_ms` continues through receipt and decoding of a fresh control frame. A queued extra open must stay queued while all controllers click and enter distinct text at the same time. Each round verifies the actual values posted by all the pages. At five seconds there are 20 rounds, paced by receiving a frame on each screen and verifying delivery. The measured duration can vary.
- All controllers disconnect. Fresh connections must report `paused` while the pages remain open without viewer frames. The extra Bot must still report `queued`. `reclaim and admit` spans handing back one screen, confirming it went idle, automatic admission and the queued Bot's first thumbnail. Reopening the first Bot then displaces the idle replacement while the others remain paused. `warm browser` opens another tab on the recreated desktop. Other Bots must re-enter, append text to the same fields and hand back normally.
- The in-container loopback fixture also reads cgroup `cpu.stat` and `memory.current`. Cores are the change in `usage_usec` divided by elapsed microseconds (one fully busy CPU is 1). Memory is a phase-end reading including charged file cache. `peak_MiB` is the container's lifetime high-water mark. The daemon, TLS ingress, fixture, browser, desktops and capture processes all count. Host client CPU and memory are excluded.
