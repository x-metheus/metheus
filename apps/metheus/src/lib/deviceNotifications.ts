import type { DeviceNotification, NotificationDestination } from "./agentDaemon.ts";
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

// This extends the checked-in IPC bindings until they are regenerated on the integration branch.
export type RoutedNotificationTarget = NotificationTarget & { destination: NotificationDestination };

export function composeDeviceNotification(notification: DeviceNotification, locale: Locale): { title: string; body: string; target: RoutedNotificationTarget | null } {
  const { bot, botName, kind } = notification;
  const destination = kind === "actionable_failure" ? notification.destination ?? "conversation" : "conversation";
  const requestId = kind === "credential_request_required" ? notification.requestId : null;
  const toolId = kind === "actionable_failure" ? notification.toolId ?? null : null;
  const summary = kind === "background_result" ? notification.summary : undefined;
  return {
    title: translate(locale, "native.notification.title", { botName }),
    body: summary ?? translate(locale, destination === "scheduled_tasks" ? "native.notification.scheduledFailure" : bodyKeys[kind]),
    target: bot && (kind === "actionable_failure" || requestId) ? { bot, destination, requestId, toolId } : null,
  };
}
