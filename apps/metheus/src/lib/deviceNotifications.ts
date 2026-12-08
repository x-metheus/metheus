import type { DeviceNotification } from "./agentDaemon.ts";
import { translate } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";
import type { NotificationTarget } from "./generated/bindings.ts";

const bodyKeys = {
  background_result: "native.notification.backgroundResult",
  actionable_failure: "native.notification.actionableFailure",
  approval_required: "native.notification.approvalRequired",
  desktop_approval_required: "native.notification.desktopApprovalRequired",
  credential_request_required: "native.notification.credentialRequestRequired",
} as const;

export function composeDeviceNotification(notification: DeviceNotification, locale: Locale): { title: string; body: string; target: NotificationTarget | null } {
  const { bot, botName, kind } = notification;
  const requestId = "requestId" in notification ? notification.requestId : null;
  const toolId = "toolId" in notification ? notification.toolId ?? null : null;
  const summary = kind === "background_result" ? notification.summary : undefined;
  return {
    title: translate(locale, "native.notification.title", { botName }),
    body: summary ?? translate(locale, bodyKeys[kind]),
    target: bot && (requestId || toolId) ? { bot, requestId, toolId } : null,
  };
}
