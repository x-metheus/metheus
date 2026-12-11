import type { ReactElement } from "react";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import type { DaemonUpdate } from "../hooks/use-daemon-update.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { ConfirmDialog } from "./ConfirmDialog.tsx";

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
  return <ConfirmDialog trigger={trigger} title={label} description={<>
    {translate(locale, "daemonUpdate.confirmation", { version })}
    {appVersion && <> {translate(locale, "update.combinedConfirmation", { version: appVersion })}</>}
  </>} cancelLabel={translate(locale, "conversation.cancel")} confirmLabel={label} onConfirm={onConfirm} />;
}
