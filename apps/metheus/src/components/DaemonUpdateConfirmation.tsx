import { useState, type ReactElement } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import type { DaemonUpdate } from "../hooks/use-daemon-update.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

export function DaemonUpdateInstallButton({ update, version }: { update: DaemonUpdate; version: string }) {
  const { locale } = useDisplayLanguage();
  const label = translate(locale, "update.install");
  return <DaemonUpdateConfirmation key={JSON.stringify([update.scope, version])} version={version} label={label}
    onConfirm={() => void update.install(version)}
    trigger={<Button type="button" size="sm" disabled={update.installing}>
      {update.installing && <Spinner data-icon="inline-start" />}{label}
    </Button>} />;
}

export function DaemonUpdateConfirmation({ trigger, version, appVersion, label, onConfirm }: {
  trigger: ReactElement;
  version: string;
  appVersion?: string;
  label: string;
  onConfirm: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(false);
  return <AlertDialog open={open} onOpenChange={setOpen}>
    <AlertDialogTrigger render={trigger} />
    <AlertDialogContent>
      <AlertDialogHeader>
        <AlertDialogTitle>{label}</AlertDialogTitle>
        <AlertDialogDescription>
          {translate(locale, "daemonUpdate.confirmation", { version })}
          {appVersion && <> {translate(locale, "update.combinedConfirmation", { version: appVersion })}</>}
        </AlertDialogDescription>
      </AlertDialogHeader>
      <AlertDialogFooter>
        <AlertDialogCancel>{translate(locale, "conversation.cancel")}</AlertDialogCancel>
        <AlertDialogAction type="button" onClick={() => { setOpen(false); onConfirm(); }}>{label}</AlertDialogAction>
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>;
}
