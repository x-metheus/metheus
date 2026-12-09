import { useEffect, useState, useSyncExternalStore, type ReactElement } from "react";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { AlertDialog, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger } from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { dismissAppUpdate, useAppUi } from "../lib/appUiStore.ts";
import { appReleasesUrl, installAppUpdate, isUpdateProtocolMismatch, watchAppUpdates } from "../lib/appUpdates.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { daemonHealthProtocol, subscribeDaemonHealthProtocol } from "../lib/daemonProtocol.ts";
import { commands, type ConnectionScope, type ReadyUpdate, type UpdateState } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemFromError } from "../lib/problems.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function AppUpdateBanner({ remoteScope, onDaemonStarted }: {
  remoteScope?: ConnectionScope | undefined;
  onDaemonStarted?: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const [state, setState] = useState<UpdateState>();
  const [pending, setPending] = useState<"install" | "releaseNotes" | "retry" | "start" | "dismiss">();
  const [problem, setProblem] = useState<DisplayProblem>();
  const dismissed = useAppUi(state => state.dismissedUpdateVersion);
  const getDaemonProtocol = () => remoteScope && daemonHealthProtocol(remoteScope);
  const daemonProtocol = useSyncExternalStore(subscribeDaemonHealthProtocol, getDaemonProtocol, getDaemonProtocol);
  useEffect(() => watchAppUpdates(setState, () => {}), []);

  async function runAction(action: NonNullable<typeof pending>, request: () => Promise<unknown>) {
    setProblem(undefined);
    setPending(action);
    try { await request(); }
    catch (error) { setProblem(problemFromError(error)); }
    finally { setPending(undefined); }
  }

  const recovery = state?.recovery;
  const failedVersion = recovery?.failedVersion;
  const ready = state?.ready;
  const retryUpdate = ready && ready.version === failedVersion ? ready : undefined;
  const showReady = ready && ready.version !== dismissed && !retryUpdate;
  const busy = pending !== undefined;

  function warningFor(update: ReadyUpdate | null | undefined) {
    return update && isUpdateProtocolMismatch(update, daemonProtocol)
      ? translate(locale, "update.remoteProtocolWarning", { version: update.version }) : undefined;
  }
  const retryWarning = warningFor(retryUpdate);
  const readyWarning = warningFor(ready);

  function releaseActions(update: ReadyUpdate, action: "install" | "retry", warning: string | undefined) {
    const { version, protocolVersion } = update;
    const install = () => void runAction(action, () => installAppUpdate(version, locale, warning));
    const label = translate(locale, action === "retry" ? "conversation.retry" : "update.installAndRestart");
    const installButton = <Button type="button" size="sm" variant={warning ? "outline" : "default"} disabled={busy}
      onClick={warning ? undefined : install}>
      {pending === action && <Spinner data-icon="inline-start" />} {label}
    </Button>;
    const releaseUrl = `${appReleasesUrl}/tag/app-v${encodeURIComponent(version)}`;
    const releaseButton = <Button type="button" size="sm" variant={warning ? "default" : "outline"} disabled={busy}
      onClick={() => void runAction("releaseNotes", () => resultOf(commands.openBrowser(releaseUrl)))}>
      {translate(locale, warning ? "update.upgradeInstructions" : "update.releaseNotes")}
    </Button>;
    return warning ? <>
      {releaseButton}
      <RemoteInstallConfirmation key={JSON.stringify([remoteScope, version, protocolVersion, daemonProtocol])}
        trigger={installButton} label={label} warning={warning} install={install} />
    </> : <>{installButton}{action === "install" && releaseButton}</>;
  }

  return <>
    {recovery && <Alert role="group" className="shrink-0 rounded-none border-x-0 border-t-0">
      <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="grid gap-1" role="status">
          {failedVersion && <AlertTitle>{translate(locale, "update.didNotApply", { version: failedVersion })}</AlertTitle>}
          {retryWarning && <AlertDescription>{retryWarning}</AlertDescription>}
          {recovery.manualDaemonStopped && <AlertTitle>{translate(locale, "update.daemonStopped")}</AlertTitle>}
        </div>
        <div className="flex flex-wrap gap-2">
          {failedVersion && (retryUpdate ? releaseActions(retryUpdate, "retry", retryWarning) :
            <Button type="button" size="sm" disabled={busy} onClick={() => setProblem({ code: "shell_update_unavailable" })}>
              {translate(locale, "conversation.retry")}
            </Button>)}
          {recovery.manualDaemonStopped && <Button type="button" size="sm" disabled={busy}
            onClick={() => void runAction("start", async () => {
              await resultOf(commands.resolveInstallRecovery("start"));
              onDaemonStarted?.();
            })}>
            {pending === "start" && <Spinner data-icon="inline-start" />} {translate(locale, "update.startDaemon")}
          </Button>}
          <Button type="button" size="sm" variant="ghost" disabled={busy}
            onClick={() => void runAction("dismiss", () => resultOf(commands.resolveInstallRecovery("dismiss")))}>
            {pending === "dismiss" && <Spinner data-icon="inline-start" />} {translate(locale, "update.dismissRecovery")}
          </Button>
        </div>
      </div>
    </Alert>}
    {showReady && <Alert role="group" className="shrink-0 rounded-none border-x-0 border-t-0">
      <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div role="status">
          <AlertTitle>{translate(locale, "about.updateReady", { version: ready.version })}</AlertTitle>
          {readyWarning && <AlertDescription>{readyWarning}</AlertDescription>}
        </div>
        <div className="flex flex-wrap gap-2">
          {releaseActions(ready, "install", readyWarning)}
          <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => {
            setProblem(undefined);
            dismissAppUpdate(ready.version);
          }}>
            {translate(locale, "update.later")}
          </Button>
        </div>
      </div>
    </Alert>}
    {problem && <ProblemDisplay problem={problem} className="shrink-0 rounded-none border-x-0 border-t-0" />}
  </>;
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
