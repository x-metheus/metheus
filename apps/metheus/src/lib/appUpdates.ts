import { resultOf } from "./daemonIpc.ts";
import { commands, events, type ReadyUpdate, type UpdateState } from "./generated/bindings.ts";
import { translate } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";
import { subscribeNativeEvent } from "./nativeEvents.ts";

export const appReleasesUrl = "https://github.com/x-metheus/metheus/releases";

export function isAppUpdateIncompatible(update: ReadyUpdate | null | undefined, daemonProtocol: number | undefined): boolean {
  const required = update?.protocolVersion;
  return required != null && daemonProtocol !== undefined && daemonProtocol !== required;
}

export function readAppUpdateState(): Promise<UpdateState> {
  return resultOf(commands.appUpdateState());
}

export async function checkForAppUpdate(): Promise<void> {
  await resultOf(commands.checkForAppUpdate());
}

export async function installAppUpdate(version: string, locale: Locale, protocolWarning?: string): Promise<void> {
  const restartMessage = translate(locale, "update.confirmRestart");
  await resultOf(commands.installUpdate(version, {
    title: translate(locale, "update.installAndRestart"),
    message: protocolWarning ? `${protocolWarning}\n\n${restartMessage}` : restartMessage,
    manualMessage: translate(locale, "update.confirmRestartManual"),
    cancel: translate(locale, "settings.common.cancel"),
  }));
}

export function syncAutomaticUpdateChecks(enabled: boolean): void {
  void resultOf(commands.setAutomaticUpdateChecks(enabled ? "enabled" : "disabled")).catch(error => {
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
    // Register before reading the snapshot so a transition cannot be missed.
    void readAppUpdateState().then(state => {
      if (active && !receivedEvent) receive(state);
    }, error => {
      if (active && !receivedEvent) onError(error);
    });
  });
  return () => { active = false; stop(); };
}
