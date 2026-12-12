import type { BotApproval, TransferLocation } from "./generated/daemonApi.ts";
import { translate } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";

function location(locale: Locale, place: TransferLocation) {
  switch (place.kind) {
    case "computer": return translate(locale, "conversation.approval.computer");
    case "workspace": return translate(locale, "conversation.approval.workspace");
    case "device": return translate(locale, "conversation.approval.device", { name: JSON.stringify(place.name) });
  }
}

export function approvalTargetLabel(locale: Locale, { target, display, tool }: BotApproval) {
  if (display?.kind === "transfer") {
    const sources = display.sources.map(source => location(locale, source));
    return `${new Intl.ListFormat(locale).format(sources)} → ${location(locale, display.destination)}`;
  }
  if (typeof target !== "string") {
    return translate(locale, "conversation.approval.daemonHost", { id: target.id });
  }
  if (target === "bot_computer" && tool.startsWith("bot_computer_")) return translate(locale, "conversation.approval.computer");
  const legacyId = /^Agent Daemon host \(([\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12})\)$/i.exec(target)?.[1];
  return legacyId ? translate(locale, "conversation.approval.daemonHost", { id: legacyId }) : target;
}

export function approvalOperation(locale: Locale, { display, operation, target, tool }: BotApproval): string {
  if (display) {
    switch (display.kind) {
      case "read": case "attach": case "edit":
        return translate(locale, `conversation.approval.${display.kind}`, { path: JSON.stringify(display.path) });
      case "write":
        return translate(locale, "conversation.approval.write", { path: JSON.stringify(display.path), bytes: display.bytes.toLocaleString(locale) });
      case "shell": case "install":
        return translate(locale, `conversation.approval.${display.kind}`, { cwd: JSON.stringify(display.cwd), command: JSON.stringify(display.command) });
      case "serve": case "wsgi":
        return translate(locale, `conversation.approval.${display.kind}`, { cwd: JSON.stringify(display.cwd), port: String(display.port), command: display.command });
      case "unserve":
        return translate(locale, "conversation.approval.unserve", { port: String(display.port), command: display.command });
      case "transfer": return operation;
    }
  }
  // Native input uses stable operation IDs. Keep older free-form descriptions
  // and external argument data intact when no structured details are available.
  if (target === "bot_computer" && tool.startsWith("bot_computer_")) {
    switch (operation) {
      case "list_window_titles": return translate(locale, "conversation.approval.windows");
      case "inspect_controls": return translate(locale, "conversation.approval.controls");
      case "capture_screen": return translate(locale, "conversation.approval.capture");
      case "click_button": return translate(locale, "conversation.approval.click");
      case "append_text": return translate(locale, "conversation.approval.append");
    }
  }
  return operation;
}
