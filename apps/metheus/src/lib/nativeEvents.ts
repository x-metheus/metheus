import type { EventCallback, UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWebview, type Webview } from "@tauri-apps/api/webview";

export function subscribeNativeEvent<T>(
  event: (webview: Webview) => { listen: (callback: EventCallback<T>) => Promise<UnlistenFn> },
  receive: (payload: T) => void,
  onError: (error: unknown) => void,
  onListening?: () => void,
): () => void {
  let active = true;
  let unlisten: UnlistenFn | undefined;
  async function listen() {
    try {
      const stop = await event(getCurrentWebview()).listen(({ payload }) => {
        if (active) receive(payload);
      });
      if (!active) {
        stop();
        return;
      }
      unlisten = stop;
      onListening?.();
    } catch (error) {
      if (active) onError(error);
    }
  }
  void listen();
  return () => { active = false; unlisten?.(); };
}
