import { useEffect, useState, useSyncExternalStore, type ReactElement } from "react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { AlertDialog, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { dismissAppUpdate, useAppUi } from "../lib/appUiStore.ts";
import { appReleasesUrl, installAppUpdate, isUpdateProtocolMismatch, watchAppUpdates } from "../lib/appUpdates.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { daemonHealthProtocol, subscribeDaemonHealthProtocol } from "../lib/daemonProtocol.ts";
import { commands, type ConnectionScope, type ReadyUpdate } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemFromError } from "../lib/problems.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function AppUpdateBanner({ remoteScope }: { remoteScope?: ConnectionScope | undefined }) {
  const { locale } = useDisplayLanguage();
  const [ready, setReady] = useState<ReadyUpdate | null>(null);
  const [pending, setPending] = useState<"install" | "releaseNotes">();
  const [problem, setProblem] = useState<DisplayProblem>();
  const dismissed = useAppUi(state => state.dismissedUpdateVersion);
  const getDaemonProtocol = () => remoteScope && daemonHealthProtocol(remoteScope);
  const daemonProtocol = useSyncExternalStore(subscribeDaemonHealthProtocol, getDaemonProtocol, getDaemonProtocol);
  useEffect(() => watchAppUpdates(state => setReady(state.ready), () => {}), []);

  async function runAction(action: NonNullable<typeof pending>, request: () => Promise<unknown>) {
    setProblem(undefined);
    setPending(action);
    try { await request(); }
    catch (error) { setProblem(problemFromError(error)); }
    finally { setPending(undefined); }
  }

  if (!ready || ready.version === dismissed) {
    return problem && <ProblemDisplay problem={problem} className="shrink-0 rounded-none border-x-0 border-t-0" />;
  }
  const { version, protocolVersion } = ready;
  const warning = isUpdateProtocolMismatch(ready, daemonProtocol)
    ? translate(locale, "update.remoteProtocolWarning", { version }) : undefined;
  const busy = pending !== undefined;
  const install = () => void runAction("install", () => installAppUpdate(version, locale, warning));
  const installLabel = translate(locale, "update.installAndRestart");
  const installButton = <Button type="button" size="sm" variant={warning ? "outline" : "default"} disabled={busy}
    onClick={warning ? undefined : install}>
    {pending === "install" && <Spinner data-icon="inline-start" />} {installLabel}
  </Button>;
  const releaseUrl = `${appReleasesUrl}/tag/app-v${encodeURIComponent(version)}`;
  const releaseButton = <Button type="button" size="sm" variant={warning ? "default" : "outline"} disabled={busy}
    onClick={() => void runAction("releaseNotes", () => resultOf(commands.openBrowser(releaseUrl)))}>
    {translate(locale, warning ? "update.upgradeInstructions" : "update.releaseNotes")}
  </Button>;
  return <Alert role="group" className="shrink-0 rounded-none border-x-0 border-t-0">
    <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
      <div role="status">
        <AlertTitle>{translate(locale, "about.updateReady", { version })}</AlertTitle>
        {warning && <AlertDescription>{warning}</AlertDescription>}
      </div>
      <div className="flex flex-wrap gap-2">
        {warning ? <>
          {releaseButton}
          <RemoteInstallConfirmation key={JSON.stringify([remoteScope, version, protocolVersion, daemonProtocol])}
            trigger={installButton} label={installLabel} warning={warning} install={install} />
        </> : <>{installButton}{releaseButton}</>}
        <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => {
          setProblem(undefined);
          dismissAppUpdate(version);
        }}>
          {translate(locale, "update.later")}
        </Button>
      </div>
    </div>
    {problem && <ProblemDisplay problem={problem} variant="inline" />}
  </Alert>;
}

function RemoteInstallConfirmation({ trigger, label, warning, install }: {
  trigger: ReactElement;
  label: string;
  warning: string;
  install: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(false);
  return <AlertDialog open={open} onOpenChange={setOpen}>
    <AlertDialogTrigger render={trigger} />
    <AlertDialogContent>
      <AlertDialogHeader>
        <AlertDialogTitle>{label}</AlertDialogTitle>
        <AlertDialogDescription>{warning}</AlertDialogDescription>
      </AlertDialogHeader>
      <AlertDialogFooter>
        <AlertDialogCancel>{translate(locale, "conversation.cancel")}</AlertDialogCancel>
        <Button type="button" variant="outline" onClick={() => { setOpen(false); install(); }}>{label}</Button>
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>;
}
