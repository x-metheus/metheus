# Sizing the Bot Computer

The default allows **two active Bot Screens**. This supports simultaneous work and Takeover on different screens. A waiting handback keeps a desktop, tabs and a slot even when no one is viewing it. The 900-second idle default is independent of this limit. At capacity an eligible idle screen can be reclaimed earlier. When all seats are protected, the next open reports `busy` immediately.

Increase `METHEUS_BOT_SCREEN_LIMIT` one step at a time if opens routinely report `busy` and you can reproduce good input latency with spare CPU, RAM and bandwidth at peak load. Test your actual page complexity and number of simultaneous viewers. On a smaller or busy host, reduce it (one slot prevents simultaneous desktops) or reserve more host capacity. Check for competing workloads, swap and CPU throttling when streams stall or stop confirmation fails. Keep the Bot paused until the executor confirms that stopping is safe.

## Replay

Use a local Linux Docker engine with cgroup v2 (`memory.peak` support), loopback port forwarding and Chromium namespace support. Use a host Python 3.9+ environment with Pillow and OpenSSL with `req -addext`. Run from the repository root with the [graphical image](README.md) already built. Avoid competing builds. Repeat on the deployment host and record errors alongside successful runs.

```sh
python3 deploy/agent-daemon/browser-seccomp.py > metheus-browser.json
python3 deploy/agent-daemon/measure_screens.py "$image" metheus-browser.json
python3 deploy/agent-daemon/measure_screens.py "$image" metheus-browser.json --limit 3
```

Each invocation starts a fresh container with an empty desktop profile, anonymous volumes, a temporary TLS certificate, 256 MiB `/dev/shm`, the documented sandbox and a random host loopback port. It removes that container and its volumes on exit. The first command after profile generation leaves `METHEUS_BOT_SCREEN_LIMIT` unset. `--limit` passes an explicit value to the image and tests that many screens (2, 3 or 4). `--seconds` controls the sample window, five seconds by default. The script emits JSON lines and fails on incorrect delivery, a failed transition or unexpected admission. Check the `complete` record before counting a run as successful.

## Reference system

The measured Linux ARM64 image used source `9090636c4a148daf4d3a9eed21602c00e00c0bae`, image ID `sha256:d248df66b49d9b4ea3317fc892981fcbf8fb4601be806b283af5775123fe77d9`, Debian bookworm and Chromium `156.0.8078.149-1~deb12u1`. This was a local release build with cached inputs. The pinned ARM64 Rust builder compiled the locked release daemon offline. Packaging reused the verified Debian and apt layer (including libseccomp2), the Dockerfile's font cache step, and digest-checked mise, uv and Python archives via a local mirror. Runtime scripts, users and entrypoint came from that revision. Registry and download times are excluded.

An Apple M2 host (8 cores, 16 GiB, macOS 26.6.2) ran Docker 27.5.1 on Linux 6.18 with **2 shared vCPUs and 8,406,220,800 bytes of VM memory**. There was no additional per-container CPU or memory cap. Python 3.9.6 and Pillow 11.3.0 clients used Docker's published IPv4 loopback port over HTTPS, with no added delay or rate limit. The measurements cover the actual paired stream, excluding native WebView compositing, WAN delay, third-party sites and model calls.

## Results

Ten fresh containers ran the five-second workload. All five default runs completed, as did three of four runs with `--limit 3` and one with `--limit 4`. Each successful run verified 20 simultaneous rounds of input, queued the next Bot, kept every desktop through disconnect, admitted the waiter on the first handback and verified the other pages after re-entry. The tables give observed minima and maxima across completed runs, including those with competing load. They are short samples, with no percentile or availability guarantee.

| Phase | Two screens, MiB | CPU cores | Egress KiB/s | Three screens, MiB | CPU cores | Egress KiB/s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No desktops | 124–168 | 0.001–0.002 | 0 | 123–127 | 0.001–0.003 | 0 |
| Concurrent cold opens | 263–495 | 0.97–1.40 | 101–149 | 329–335 | 1.40–1.65 | 125–257 |
| Idle terminals | 232–450 | 0.02–0.05 | 0.1–0.2 | 283–286 | 0.03–0.05 | 0.1–0.2 |
| Start Chromium | 525–970 | 1.17–1.53 | 2–8 | 654–688 | 1.49–1.60 | 3–7 |
| Updating pages, no viewers | 611–1068 | 0.26–0.74 | 4–7 | 761–779 | 0.64–1.11 | 5–6 |
| One viewer | 631–1078 | 0.24–0.66 | 428–436 | 788–799 | 0.37–0.70 | 433–435 |
| One viewer per screen | 624–1098 | 0.28–0.77 | 821–896 | 826–853 | 0.47–0.91 | 1249–1307 |
| Simultaneous input | 654–1138 | 0.45–0.94 | 879–897 | 848–883 | 0.65–1.08 | 1320–1329 |
| Waiting for handback | 613–1093 | 0.17–0.38 | 0 | 783–811 | 0.28–0.45 | 0.1 |
| Reclaim and admit | 540–1017 | 1.10–1.34 | 24–48 | 675–828 | 1.16–1.42 | 34–43 |

| Timing or stream metric | Two screens | Three screens | Four screens, single run |
| --- | ---: | ---: | ---: |
| Local image to healthy, ms | 356–618 | 377–711 | 356 |
| Cold open through first frame, ms | 724–1068 | 559–1292 | 764–899 |
| Warm reopen through first frame, ms | 228–529 | 260–525 | 234 |
| Concurrent browser startup, s | 1.71–5.73 | 1.81–3.55 | 2.05 |
| Warm tab startup, s | 0.29–0.88 | 0.44–0.63 | 0.40 |
| Single viewer first page frame, ms | 111–258 | 114–272 | 96 |
| Concurrent viewers first page frame, ms | 17–529 | 40–292 | 50–259 |
| Concurrent viewers, frames/s per client | 3.95–4.09 | 3.91–4.15 | 3.98–4.13 |
| Concurrent SSE payload, KiB/s per client | 405–419 | 386–424 | 403–423 |
| Takeover to stop confirmation, ms | 36–372 | 48–391 | 62–95 |
| Takeover to safe input, ms | 117–558 | 158–934 | 203–308 |
| Re-entry to safe input, ms | 181–493 | 326–791 | 272–456 |
| Handback to replacement thumbnail, s | 0.44–1.60 | 0.59–0.81 | 0.57 |
| Lifetime peak, MiB | 670–1147 | 860–1002 | 1010 |

**Why two.** In the six runs where `docker stats` reported no competing container CPU, two simultaneous controllers used 0.45–0.48 cores during input and needed 117–181 ms for initial safe input. Three used 0.65–0.69 cores and needed 158–262 ms. Four used 0.89 cores, 1804 KiB/s of egress and 203–308 ms. A two-screen limit leaves more room for other Bot work, page complexity and startup bursts while supporting independent concurrent control. Four worked on this simple site. A single run cannot establish a safe maximum. The highest recorded memory charge was on a two-screen run. Page-cache ownership varies across fresh containers, so avoid deriving a per-screen memory increment from these totals. Browser startup and initial painting can also make the first unviewed interval more CPU-intensive than a later viewing interval.

**Contention and failures.** Four runs had other Docker activity. One three-screen run lost a control stream while re-entering after reclamation. The client stopped before typing on that connection. An earlier pilot with the same CPU allocation but a different release revision also saw an unavailable cold open, a browser setup timeout, disconnected viewers and an unconfirmed stop while other tests or builds competed. These failures are reasons to test with realistic host load. The runs kept all production stop checks, sent input once and opened screens concurrently. Host scheduling, other processes and page content can change these costs substantially.

## What the measurements include

- Each Bot gets its own paired HTTPS client. `ready` starts before `docker run` with a local image and ends on `/health`. `cold` times concurrent paired opens on new desktops and the first full 1280 × 800 live JPEG from the start of each open. `warm` repeats one open after another open reclaimed the original desktop. It includes reclaiming the newly idle replacement. Neither case flushes host file caches.
- After the empty desktop sample, the test launches one tab per Bot concurrently in the image's shared sandboxed Chromium. Only tab setup uses the private executor protocol. Browser startup includes the Docker exec calls, version probes and tab creation, through the executor's reply. A container-loopback page per tab updates its visible counter five times a second. First-frame timing for `watch` starts at the paired GET on an already running page and ends at the first JPEG data line. The client checks JPEG dimensions, screen color and changing frames. `sse_KiB_s` counts event bytes after the first JPEG over the observed interval. `tx_KiB_s` measures aggregate non-loopback container egress, including HTTPS overhead and any background traffic.
- `control` starts simultaneous Takeover requests with live viewers. Each client's `stopped_ms` covers POST through the controller's `controlled` confirmation. `safe_ms` continues through receipt and decoding of a fresh control frame. An extra open must report `busy` and leave the Bot idle while all controllers click and enter distinct text at the same time. Each round verifies the actual values posted by all the pages. At five seconds there are 20 rounds, paced by receiving a frame on each screen and verifying delivery. The measured duration can vary.
- All controllers disconnect. Fresh connections must report `paused` while the pages remain open without viewer frames. The extra Bot must still report `idle`. `reclaim and admit` spans handing back one screen, explicitly opening the extra Bot's screen and receiving its first thumbnail. Reopening the first Bot then displaces the idle replacement while the others remain paused. `warm browser` opens another tab on the recreated desktop. Other Bots must re-enter, append text to the same fields and hand back normally.
- The in-container loopback fixture also reads cgroup `cpu.stat` and `memory.current`. Cores are the change in `usage_usec` divided by elapsed microseconds (one fully busy CPU is 1). Memory is a phase-end reading including charged file cache. `peak_MiB` is the container's lifetime high-water mark. The daemon, TLS ingress, fixture, browser, desktops and capture processes all count. Host client CPU and memory are excluded.
