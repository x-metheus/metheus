# Shared Chromium on two Bot Screens (#395)

**Recommendation for #403** — Give one sandboxed Chromium process tree exclusive ownership of the profile. Present each page on its Bot's independent display. Route a popup by its opener and a file request by its originating page and element. Keep the displays independent while a dialog has focus. The experiment below supports this presentation choice for the tested interactions. Production still needs a trusted broker that owns DevTools access, checks ownership and rejects stale or ambiguous routes.

## Run

From the repository root with Docker for Linux containers, Bash, curl, tar and Python 3 available, run

```sh
bash tools/bot-screen-probe/run.sh
```

`MIRROR` can override the Debian package host, for example `https://mirrors.ustc.edu.cn` in the measured run. For repeat runs `PROBE_IMAGE` can name a local image already built from this test Dockerfile. The script removes the container and its own temporary image tag. The build cache remains available.

The dependency build and SHA-256 checked [Moby 27.5.1 profile](https://github.com/moby/moby/blob/v27.5.1/profiles/seccomp/default.json) download require network access. The experiment itself runs with only loopback, no host mounts or published ports, `--cap-drop ALL`, `no-new-privileges` and a 1,500 MiB limit. `run.sh` allows specific namespace flags for `clone` and `unshare` plus `chroot` in this container's seccomp profile. The kernel must support unprivileged user namespaces. A sandbox failure fails the run. This profile is specific to the lab and has not been validated on other hosts.

Use only the disposable container. The fixture accepts synthetic data, the test user controls both X displays, and loopback DevTools is available to other processes in the container. There are no personal accounts, profiles or device credentials in the test.

## Test boundaries

- The loopback site reports the current synthetic account and counts authenticated submissions. This checks cookie sharing and the number of effects in one run. It cannot prove third-party login support or retry safety.
- Each Xvfb desktop receives keyboard, pointer and wheel input. Read back the page's text, scroll position, popup response and selected file contents. This exercises a presentation prototype with a native GTK file chooser. It does not cover Chromium's full browser UI.
- Sample the actual root pixels on each display for page ownership and changing content. This checks the displayed frames at checkpoints. It cannot certify every frame or measure client streaming performance.
- Simulated controllers switch input sources and disconnect a view. Require progress on the peer during popup and file choice in both directions. Daemon Takeover, authentication, pause enforcement and real desktop clients remain integration work.

## Observations

Docker 27.5.1 on Linux arm64 (6.18-kiri), Debian 12, Chromium 156.0.8078.149, Xvfb 21.1.7, GTK 3.24.38. UID 12001. `chrome://sandbox` reported Namespace, PID and network namespaces, Seccomp-BPF and TSYNC enabled. Yama protection was absent. A single browser launched with a fresh profile and two page targets. B started as `guest`, saw `demo` after A signed in once, and signed out. A then saw `guest` on a fresh request.

| Checkpoint | A | B |
| --- | --- | --- |
| Main / popup RGB sampled from the X root | `#bb3311` / `#22aa33` | `#1177aa` / `#ddaa22` |
| Concurrent automated text and wheel | `alpha`, 100 px | `beta`, 100 px |
| Manual A while B operated the popup and chooser | `alphaonetwothree`, 400 px | `betago`, 200 px, popup `blue`, `b.txt` containing `fixture-B` |
| Manual B while A operated the popup and chooser | `alphaonetwothreego`, 500 px, popup `red`, `a.txt` containing `fixture-A` | `betagoonetwothree`, 500 px |
| A's view process disconnected | A's page retained its text | `betagoonetwothreeend`, 600 px |

All three final runs passed in fresh containers. In a separate negative control, presenting B's page on A failed the first A frame check with exit status 1.

Both displays showed a changing page marker without a capture request. Main and popup pixels also encoded the delivered text length. The manual side advanced by `two` and a wheel step while the other popup was open, then by `three` and a wheel step with the chooser open. The server recorded two authenticated effects in order, one per screen, with the matching text, popup result, file name and file contents. The test checks the payloads before printing `PASS`.

## What was live and what was simulated

- `fixture.py` serves `/A` and `/B`. The harness calls the page's synthetic login, account and logout functions through CDP. Chromium shares a real HttpOnly cookie. A page button opens a real `window.open` target. Another sends a real POST to `/submit`. `GET /effects` returns every accepted submission without deduplication.
- `view.py` presents live `Page.startScreencast` PNG frames in GTK windows. `xdotool` delivers X input on each independent display. The view forwards page clicks, wheel and simple letter keys to the corresponding Chromium target. Chromium's file request opens a native GTK chooser supplied by the view. The controller enters the path and confirms it by keyboard. The view passes the selected path to `DOM.setFileInputFiles` on the requesting element. Chromium's own headed file dialog was not used.
- `probe.py` simulates automation with CDP text insertion and scripted graphical actions. For manual turns a second worker sends X key, pointer and wheel events. The switch happens between completed operations. Disconnect terminates only the GTK view. There is no human operator, daemon control protocol, in-flight cancellation, remote transport or client reconnection in this test.
- The view handles the fixture's layout, alphabet and one popup at a time. Static first-frame delivery needs further testing. An earlier static fixture occasionally timed out before a frame appeared. The final fixture animates a marker to exercise continuous delivery. IME, clipboard, browser chrome, permission prompts, downloads, account switching, persistence, hostile processes and the official image require separate verification.
