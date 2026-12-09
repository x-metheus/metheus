import { useState, useSyncExternalStore, type ReactElement } from "react";
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { appReleasesUrl, isAppUpdateIncompatible } from "../lib/appUpdates.ts";
import { daemonHealthProtocol, subscribeDaemonHealthProtocol } from "../lib/daemonProtocol.ts";
import type { ConnectionScope, ReadyUpdate } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../lib/i18n/locale.ts";

type RemoteUpdateWarning = { text: string; confirmationKey: string };

export function useRemoteUpdateWarning(scope: ConnectionScope | undefined, update: ReadyUpdate | null | undefined): RemoteUpdateWarning | undefined {
  const { locale } = useDisplayLanguage();
  const getProtocol = () => scope && daemonHealthProtocol(scope);
  const protocol = useSyncExternalStore(subscribeDaemonHealthProtocol, getProtocol, getProtocol);
  return remoteUpdateWarning(scope, update, protocol, locale);
}

export function remoteUpdateWarning(scope: ConnectionScope | undefined, update: ReadyUpdate | null | undefined,
  protocol: number | undefined, locale: Locale): RemoteUpdateWarning | undefined {
  if (!scope || !update || !isAppUpdateIncompatible(update, protocol)) return;
  return {
    text: translate(locale, "update.remoteProtocolWarning", { version: update.version }),
    confirmationKey: JSON.stringify([scope, protocol, update.version, update.minDaemonProtocol]),
  };
}

export function UpdateInstallActions({ version, warning, label, disabled, installing, size, showReleaseNotes, onInstall, onOpenRelease }: {
  version: string;
  warning: RemoteUpdateWarning | undefined;
  label: string;
  disabled: boolean;
  installing: boolean;
  size?: "sm";
  showReleaseNotes?: boolean;
  onInstall: (warning?: string) => void;
  onOpenRelease: (url: string) => void;
}) {
  const { locale } = useDisplayLanguage();
  const install = () => onInstall(warning?.text);
  const installButton = <Button type="button" size={size} variant={warning ? "outline" : "default"} disabled={disabled}
    onClick={warning ? undefined : install}>
    {installing && <Spinner data-icon="inline-start" />} {label}
  </Button>;
  const releaseButton = <Button type="button" size={size} variant={warning ? "default" : "outline"} disabled={disabled}
    onClick={() => onOpenRelease(`${appReleasesUrl}/tag/app-v${encodeURIComponent(version)}`)}>
    {translate(locale, warning ? "update.upgradeInstructions" : "update.releaseNotes")}
  </Button>;
  return warning ? <>
    {releaseButton}
    <RemoteInstallConfirmation key={warning.confirmationKey} trigger={installButton} label={label} warning={warning.text} install={install} />
  </> : <>{installButton}{showReleaseNotes && releaseButton}</>;
}

export function RemoteInstallConfirmation({ trigger, label, warning, install, onDismiss }: {
  trigger?: ReactElement;
  label: string;
  warning: string;
  install: () => void;
  onDismiss?: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(trigger === undefined);
  return <AlertDialog open={open} onOpenChange={next => {
    setOpen(next);
    if (!next) onDismiss?.();
  }}>
    {trigger && <AlertDialogTrigger render={trigger} />}
    <AlertDialogContent>
      <AlertDialogHeader>
        <AlertDialogTitle>{label}</AlertDialogTitle>
        <AlertDialogDescription>{warning}</AlertDialogDescription>
      </AlertDialogHeader>
      <AlertDialogFooter>
        <AlertDialogCancel>{translate(locale, "conversation.cancel")}</AlertDialogCancel>
        <AlertDialogAction type="button" variant="outline" onClick={() => { setOpen(false); install(); }}>{label}</AlertDialogAction>
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>;
}
