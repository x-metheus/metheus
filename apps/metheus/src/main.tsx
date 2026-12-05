import { startApp } from "./app.tsx";
import { desktopTimelineCache } from "./lib/indexedTimelineCache.ts";
import { getShell } from "./lib/shell.ts";

try {
  const shell = getShell();
  for (const [capability, methods] of [
    [shell.service, ["baseUrl", "deviceToken", "status", "certificateUntrusted", "store", "clear"]],
    [shell.pairing, ["onRequest"]],
    [shell.browser, ["open"]],
    [shell.attachments, ["save"]],
    [shell.updates, ["check", "download", "restart"]],
    [shell.agentDaemon, ["ensure", "setAutostart", "pairingCode"]],
  ] as const) {
    if (!capability || methods.some(method => typeof Reflect.get(capability, method) !== "function")) {
      throw new Error("The native shell is broken.");
    }
  }
  const serviceUrl = shell.service.baseUrl();
  const paired = shell.service.deviceToken() && !shell.service.status().revoked;
  void desktopTimelineCache.removeUnpairedDaemons(paired ? serviceUrl : undefined).catch(error => {
    console.warn("Could not remove cached Conversations for unpaired daemons.", error);
  });
  startApp();
} catch {
  const message = document.createElement("p");
  message.setAttribute("role", "alert");
  message.textContent = "Metheus could not start because its native shell is unavailable or broken. Close and reopen the app. If the problem continues, reinstall Metheus.";
  document.getElementById("root")!.replaceChildren(message);
}
