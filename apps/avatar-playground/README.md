# Avatar Playground

Run from the repository root with Bun. The Playground uses the local React renderer in `packages/avatar` and the character catalog and independent logo in `apps/metheus-avatars`. It needs no desktop app, daemon or network connection after installation.

```sh
bun --cwd=apps/avatar-playground install --frozen-lockfile
bun --cwd=apps/avatar-playground run dev --host 127.0.0.1
```

Open the local URL Vite prints. Repeat the install after changing a local dependency so Bun refreshes its file copies.

- **Preview** sets the canvas size, theme and identity. Lock a palette or part before changing the seed or rerolling. Use **Inspect parts** to isolate a part or follow its pivots, attachments and trails.
- **Gallery** compares registered styles or designed palettes at the same playhead. **All States** shows still expressions for the current identity. Pick one actual pixel size or **All sizes** to check 16, 24, 32, 48 and 96 px together.
- **Motion** selects one of eight recordings. Choose an event to pause there, scrub or step, then press **Play**. Enable **Loop range**, move to each boundary and click **In** or **Out**. **Replay** starts at In when looping. Changing **State** or triggering **Done** replaces subsequent events. Select a recording to restore its original sequence.

`src/controls.tsx` and `useAppearance.ts` keep the same identity and inspector across views. Reuse the Base UI shadcn controls in `src/components/ui`, `Playback` for the shared `AvatarClock`, and `Inspection` for guides over the rendered SVG. The logo has its own controls and timing.

## Checks

For measured frame times, CPU and visibility checks, see the [Linux WebView harness and acceptance results](../metheus/tests/webview/README.md).

Playwright builds the app and starts a temporary local server. Use system Chromium, set `CHROMIUM_PATH`, or install Chromium with `bun --cwd=apps/avatar-playground run playwright install chromium`.

```sh
bun --cwd=packages/avatar install --frozen-lockfile
bun --cwd=packages/avatar test ./test/clock.test.ts
AVATAR_TEST_PORT=16476 bun --cwd=apps/avatar-playground run test
```
