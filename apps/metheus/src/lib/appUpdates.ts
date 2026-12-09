import { resultOf } from "./daemonIpc.ts";
import { commands, events, type UpdateState } from "./generated/bindings.ts";
import { subscribeNativeEvent } from "./nativeEvents.ts";

export async function checkForAppUpdate(): Promise<void> {
  await resultOf(commands.checkForAppUpdate());
}

export function syncAutomaticUpdateChecks(enabled: boolean): void {
  void resultOf(commands.setAutomaticUpdateChecks(enabled)).catch(error => {
    console.warn("Could not sync the automatic update-check preference.", error);
  });
}

export function watchAppUpdates(receive: (state: UpdateState) => void, onError: (error: unknown) => void): () => void {
  let active = true;
  let receivedEvent = false;
  const stop = subscribeNativeEvent(events.updateStateChanged, state => {
    receivedEvent = true;
    receive(state);
  }, onError, () => {
    // Register before reading the snapshot so opening About during a check cannot miss a transition.
    void resultOf(commands.appUpdateState()).then(state => {
      if (active && !receivedEvent) receive(state);
    }, error => {
      if (active && !receivedEvent) onError(error);
    });
  });
  return () => { active = false; stop(); };
}
