import { expect } from "bun:test";
import type { Window } from "happy-dom";
import { act } from "react";
import type { ScreenGrant } from "../../src/lib/generated/bindings.ts";
import { installNativeFixture } from "./native-daemon.ts";

// Happy DOM has no canvas renderer. Observe the pixels delivered by the real
// noVNC decoder and the resulting protocol writes at the native boundary.
export function installScreenFixture(baseUrl: string) {
  const pixels: number[][] = [];
  const writes: number[][] = [];
  const views: { bot: string; grant: ScreenGrant | null; signal: AbortSignal }[] = [];
  let deliver: (bytes: ArrayBuffer) => Promise<void>;
  let end: () => void;
  const restore = installNativeFixture({
    baseUrl,
    watchScreen(bot, grant, signal, send) {
      views.push({ bot, grant, signal });
      deliver = send;
      return new Promise<void>(resolve => {
        end = resolve;
        signal.addEventListener("abort", end, { once: true });
      });
    },
    handlers: { write_bot_screen: ({ bytes }) => { writes.push(bytes as number[]); return null; } },
  });
  async function send(bytes: number[]) {
    await act(async () => deliver(Uint8Array.from(bytes).buffer));
  }
  return {
    views, writes, pixels, restore,
    async prepare(browser: Window) {
      Object.defineProperty(browser.HTMLCanvasElement.prototype, "getContext", { configurable: true, value: () => ({
        drawImage() {}, clearRect() {}, getImageData() {},
        putImageData(image: ImageData) { pixels.push(Array.from(image.data)); },
      }) });
      await import("@novnc/novnc");
    },
    async connect() {
      const start = writes.length;
      const version = Array.from(new TextEncoder().encode("RFB 003.008\n"));
      await send(version.slice(0, 5));
      await send(version.slice(5));
      await send([1, 1]); // SecurityTypes = None
      await send([0, 0, 0, 0]);
      // ServerInit, 1280x800, true color, empty desktop name.
      await send([5, 0, 3, 32, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0, 0, 0, 0, 0]);
      expect(writes.slice(start, start + 3)).toEqual([version, [1], [1]]);
      expect(writes.slice(start + 3).map(bytes => bytes[0])).toEqual([0, 2, 3]);
      expect(writes.at(-1)).toEqual([3, 0, 0, 0, 0, 0, 5, 0, 3, 32]);
    },
    async update(red: number) {
      await send([0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, red, 2, 3, 0]);
      expect(pixels.at(-1)).toEqual([red, 2, 3, 255]);
      expect(writes.at(-1)).toEqual([3, 1, 0, 0, 0, 0, 5, 0, 3, 32]);
    },
    close: () => act(async () => end()),
  };
}
