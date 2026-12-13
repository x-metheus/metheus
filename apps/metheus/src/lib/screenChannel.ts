import { Channel } from "@tauri-apps/api/core";
import { assertActiveScope, resultOf } from "./daemonIpc.ts";
import { commands, type CancellationHandle, type ScreenGrant } from "./generated/bindings.ts";

// noVNC's raw channel interface. RFB is server-first, so the first native
// delivery also tells us the upgrade succeeded and the writer is registered.
export class ScreenChannel {
  binaryType = "arraybuffer";
  protocol = "rfb";
  readyState = "connecting";
  onopen: (() => void) | null = null;
  onmessage: ((event: { data: ArrayBuffer }) => void) | null = null;
  onclose: ((event: { wasClean: boolean }) => void) | null = null;
  onerror: (() => void) | null = null;
  readonly #stop = new AbortController();
  readonly signal = this.#stop.signal;
  #handle?: CancellationHandle;
  #pending = 0;
  #written = Promise.resolve();

  send(bytes: Uint8Array) {
    const handle = this.#handle;
    if (!handle || !bytes.length || bytes.length > 65536 || this.#pending >= 128) return this.close();
    // Websock reuses the backing buffer as soon as send returns.
    const copy = Array.from(bytes);
    this.#pending++;
    this.#written = this.#written.then(async () => {
      this.signal.throwIfAborted();
      await resultOf(commands.writeBotScreen(handle, copy));
      this.#pending--;
    }).catch(() => this.close());
  }

  close() {
    if (this.signal.aborted) return;
    this.readyState = "closed";
    this.#stop.abort();
    queueMicrotask(() => this.onclose?.({ wasClean: true }));
  }

  async stream(handle: CancellationHandle, bot: string, grant: ScreenGrant | null) {
    const frames = new Channel<ArrayBuffer>();
    let sequence = 0;
    const receive = async (data: ArrayBuffer) => {
      await assertActiveScope(handle);
      this.signal.throwIfAborted();
      if (!this.#handle) {
        this.#handle = handle;
        this.readyState = "open";
        this.onopen?.();
      }
      this.onmessage?.({ data });
      this.signal.throwIfAborted();
      // Native delivery can resume before the acknowledgment promise settles.
      const delivered = sequence;
      sequence = (sequence + 1) >>> 0;
      await resultOf(commands.acknowledgeDaemonStream(handle, delivered));
    };
    frames.onmessage = data => { void receive(data).catch(() => this.close()); };
    try {
      return await commands.watchBotScreen(handle, bot, grant, frames);
    } finally {
      frames.onmessage = () => {};
    }
  }
}
