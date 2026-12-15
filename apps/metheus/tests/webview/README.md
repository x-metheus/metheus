# Conversation scroll and composer regressions

Run `bun --cwd=apps/metheus run dev` from the repository root and open `http://127.0.0.1:7322/tests/webview/conversation.html` in a foreground WebKit window. The page checks that short messages move by the requested scroll distance and prepending history preserves the visible message. It also checks the composer’s focus appearance, line wrapping, button placement, resizing and scrolling. The page reports `PASS` when all checks succeed. These checks need a layout engine because DOM emulators do not measure text or offscreen rows.

# Bot Avatar acceptance on Linux

Run from the repository root with Bun, Python 3, PyGObject, GTK 3, WebKitGTK 4.1 and a graphical session. Allow at least 660 CSS pixels of window height. Leave the window visible with reduced motion off. The harness hides and restores it during the run.

```sh
bun --cwd=apps/metheus install --frozen-lockfile
dbus-run-session -- python apps/metheus/tests/webview/avatar.py
```

The harness builds the desktop `BotAvatar` with production React and the local catalog, injects it into a disposable WebKit context and blocks network loads. It needs no Tauri shell, daemon, pairing or account. Rows use seeded appearances cycling through the catalog. The header is 32 px. A 640 px viewport fits ten 64 px sidebar rows with 52 px avatars. The sidebar normally gives only the selected Bot a live frame. The stress cases give every row a `replying` frame.

## WebView measurements for #489

These figures predate the 52 px sidebar. They measured twenty 32 px rows with 24 px compact avatars, so the visible-row cases below count 20 rows instead of the harness's current 10.

Measured with the application sources at `04cdc223`, Linux 7.3.6-17-omarchy, Ryzen 9 7900X (24 logical CPUs), Bun 1.4.5, Python 3.14, GTK 3.24.52 and WebKitGTK 2.54.3. Both runs used a private D-Bus session and Sway 1.12 with `WLR_BACKENDS=headless`, `WLR_RENDERER=pixman` and one 1280 × 800 Wayland output configured for 60 Hz. These are actual WebView callbacks on a virtual display. They do not measure physical presentation, a full desktop session or other WebView implementations.

After 1.5 s to settle, the harness samples for 5 s without scheduling its own animation frames. Each pair below gives the first and second run. Intervals are differences between successive browser frame timestamps. Callback time measures synchronous JavaScript and SVG writes with `performance.now()`, excluding subsequent layout, paint and composition. Both timestamps had millisecond precision here. A zero callback duration can mean a sub-millisecond update. CPU is the change in Linux `/proc` user and system ticks for the GTK process and its descendants divided by wall time, with 100% equal to one logical CPU. It includes WebKit overhead and excludes the compositor. Other build and test activity varied between runs.

| Case | Changed SVGs | Callbacks | Interval p50 / p95 (ms, both runs) | Callback p95 (ms) | CPU (%) |
| --- | ---: | ---: | ---: | ---: | ---: |
| One active header | 1 | 311, 311 | 16 / 17 | 1, 1 | 27.2, 30.2 |
| 20 visible, one active | 1 | 311, 312 | 16 / 17 | 0, 1 | 29.8, 31.8 |
| 20 visible, all active | 20 | 311, 312 | 16 / 17 | 1, 1 | 40.0, 52.6 |
| 20 visible plus 100 offscreen, all active | 20 | 311, 312 | 16 / 17 | 1, 1 | 40.4, 48.4 |
| 100 offscreen, all active | 0 | 0, 0 | — | — | 0.0, 0.2 |
| 20 visible, all still | 0 | 0, 0 | — | — | 0.0, 0.0 |
| Hidden window, 20 active | 0 | 0, 0 | — | — | 0.0, 0.0 |
| Same window restored | 20 | 312, 312 | 16 / 17 | 1, 1 | 39.2, 42.4 |
| Unmounted | 0 | 0, 0 | — | — | 0.0, 0.0 |

The harness checks SVG changes, `document.hidden` and frame activity. Every inactive case also had **zero pending requests**, including while the window was hidden. The observed p95 callback times met the [design study](../../../../docs/research/bot-avatar-motion.md) target of under 2 ms. Timing and CPU vary with the host, so the harness reports these figures without enforcing a threshold.

## Catalog, simulated motion and workflows

- The [Playground suite](../../../avatar-playground/README.md) passed 36 tests in Chromium 159.0.8154.58, including Preview, Gallery, Motion, all eight recordings, deterministic seek, isolation, overlays and remounts. The Gallery regression covers 104 non-brand style and palette combinations plus the fixed front character at five sizes. A separate check round-tripped 1,113 JSON identities through desktop `botAppearance` using seed `Mia`, each palette alone and each individual choice on 42 axes (126 choices). Pixelbot rejected the overlapping grin and cheek bars.
- With reduced motion on, an offline Gallery sweep rasterized the default identities across 14 styles, 14 states, 16/24/32/48/96 px and light, dark and grayscale views. All 2,940 samples had visible pixels and the 14 states produced distinct rasters within each group. Visual inspection of waiting, attention, blocked, working and replying showed averted versus direct gaze and changes in posture. Fine mouth and eye changes are subtle at 16 px, particularly on the animals and Sprouts. Pixel differences alone cannot establish recognition. Keep the adjacent text and actions.
- The two paths of the front character matched the #470 SVG coordinates, with the round eyes at (404, 630) and (620, 630), radius 45. The separate side mark matched both paths, viewBox and single eye at (723.5, 649.4), radius 39.6 in `1d0f0c89`'s `MetheusLogo.tsx`. The browser tests also compare the rendered front against the reference and play logo clips independently.
- The package built and passed 68 tests including the offline host, stationary backings and attachment fixtures. A separate offline run drove all 14 public `Avatar` instances at 96 px with the shared nine-second `workSequence` and behavior seed `studio`. It interrupted done at 7,300 ms and sent thinking, waiting, replying and attention at 80 ms intervals starting at 7,700 ms. The 60 and 120 Hz simulations agreed at all 541 common SVG checkpoints. Part bounds showed zero instantaneous displacement at the interrupts. The maximum difference between incoming and outgoing 1 ms changes in part bounds at 7,300 ms was 0.013 CSS px. These are deterministic seeks, independent of the WebView figures above.
- Desktop typechecking and the frontend build passed. The package imports React, XML, SVG and validation libraries independently of the desktop. The desktop imports the two local avatar packages without the Playground. The five focused Bun suites (`provider-onboarding`, `conversation-sync`, `conversation-approvals`, `daemon-ipc`, `general-settings-language`) passed 292 tests. They exercise picker creation, retry, cancel, edit, unselected updates and reconnect, the 16/24 px sidebar (now 48/52 px), 32 px header, 16 px marker, still 48 px drawer, 96 px picker, credential controls, provisional replies, waiting, attention and completion through desktop fixtures.
- The daemon `conversation` tests `duties::revised_duties_survive_bot_rename_and_daemon_restart` and `pairing::private_http_pairs_and_reconnects_after_restart_without_admin_routes` passed. The two-client live edit and offline catch-up result comes from #487 at the same application revision. That run used a real daemon and paired desktop harnesses and observed the unselected Bot update without a per-row stream. The WebView benchmark itself supplies activity directly.
